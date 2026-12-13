//! Lares listener and subscriptions for plan clients.
use crate::protocol::{
    Command, History, Snapshot, Update, decode, encode,
    socket::{LOCAL_ADDRESS, Socket, access_token, invalid},
    tracks::{PresenceTiming, Track},
};
use home::Home;
use home_assistant::{Config, TIMEOUT};
use jiff::Timestamp;
use lighting::controller::Lighting;
use radar::Frame;
use std::{
    env,
    io::{self, Write as _},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::spawn_blocking,
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};
use tracing::debug;

mod calibration;
mod home;
mod home_assistant;
mod lighting;
mod radar;

const STATE_FILE: &str = "state.postcard";

pub async fn bind() -> io::Result<TcpListener> {
    TcpListener::bind(env::var("LARES_LISTEN_ADDR").as_deref().unwrap_or(LOCAL_ADDRESS)).await
}

#[cfg(feature = "client")]
pub async fn bind_development() -> io::Result<TcpListener> {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

    // UDP connect selects the route and source address without sending a packet.
    let address = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|socket| {
            socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
            socket.local_addr()
        })
        .map_or(Ipv4Addr::LOCALHOST, |address| match address.ip() {
            IpAddr::V4(ip) if ip.is_private() => ip,
            _ => Ipv4Addr::LOCALHOST,
        });
    let port = LOCAL_ADDRESS.parse::<SocketAddr>().expect("default Lares socket address").port();
    match TcpListener::bind((address, port)).await {
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => TcpListener::bind((address, 0)).await,
        result => result,
    }
}

fn state_path() -> Option<PathBuf> {
    if let Some(file) = env::var_os("LARES_STATE_FILE") {
        return (!file.is_empty()).then(|| PathBuf::from(file));
    }
    if let Some(directory) = env::var_os("STATE_DIRECTORY") {
        return Some(PathBuf::from(directory).join(STATE_FILE));
    }
    let state = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))?;
    Some(state.join("lares").join(STATE_FILE))
}

pub fn replay_calibration() -> io::Result<()> {
    let state = state_path().ok_or_else(|| invalid("Calibration persistence is disabled"))?;
    calibration::replay_journal(&state)
}

pub async fn serve(listener: TcpListener, service: bool) -> io::Result<()> {
    let address = listener.local_addr()?;
    let token = if cfg!(debug_assertions) {
        None
    } else {
        let token = access_token()?.map(Arc::from);
        if token.is_none() && (service || !address.ip().is_loopback()) {
            return Err(invalid("the Lares server requires LARES_ACCESS_TOKEN or LARES_ACCESS_TOKEN_FILE"));
        }
        token
    };
    let path = state_path();
    let calibration_path = path.clone();
    let (calibration, model) = spawn_blocking(move || calibration::Store::open(calibration_path.as_deref()))
        .await
        .map_err(io::Error::other)??;
    let (model, changes) = watch::channel(model);
    let config = Config::load()?;
    tracing::info!(%address, "Lares server listening");
    serve_with(listener, config, radar::subscribe(changes), token, path, (Arc::new(calibration), model)).await
}

async fn serve_with(
    listener: TcpListener,
    config: Option<Config>,
    radar: watch::Receiver<Frame>,
    token: Option<Arc<str>>,
    state_path: Option<PathBuf>,
    calibration: Calibration,
) -> io::Result<()> {
    let (latest, subscription) = watch::channel(Home::default());
    let (graphs, graph_subscription) = watch::channel(History::default());
    let (commands, incoming) = mpsc::channel(32);
    if let Some(config) = config {
        let mut lighting = Lighting::new(&config.aliases)?;
        if let Some(path) = state_path {
            lighting.load_state(path);
            latest.send_modify(|home| lighting.restore_history(&mut home.snapshot));
        }
        let outputs = home_assistant::Outputs { state: latest.clone(), history: graphs.clone() };
        tokio::spawn(home_assistant::follow(config, lighting, outputs, incoming, radar.clone()));
    } else {
        debug!("Home Assistant bridge is waiting for an access token at startup");
    }
    loop {
        let (stream, _) = listener.accept().await?;
        let feeds = (subscription.clone(), graph_subscription.clone(), radar.clone());
        let subscriber = publish(stream, feeds, commands.clone(), token.clone(), calibration.clone());
        tokio::spawn(async move {
            if let Err(error) = subscriber.await {
                debug!(%error, "Lares subscriber disconnected");
            }
        });
    }
}

type Feeds = (watch::Receiver<Home>, watch::Receiver<History>, watch::Receiver<Frame>);
type Calibration = (Arc<calibration::Store>, watch::Sender<calibration::Model>);
/// What a subscriber is sent, borrowed from the latest state.
type Outgoing<'state> = Update<&'state Snapshot, &'state History, &'state [Track]>;

async fn publish(
    stream: TcpStream,
    (mut home, mut history, mut tracks): Feeds,
    commands: mpsc::Sender<Command>,
    token: Option<Arc<str>>,
    (store, model): Calibration,
) -> io::Result<()> {
    let mut socket = timeout(TIMEOUT, Socket::accept(stream, "/", token.as_deref())).await??;
    // A new subscriber starts with the current snapshot, then the graphs, then the current tracks.
    home.mark_changed();
    history.mark_changed();
    tracks.mark_changed();
    let mut calibration = calibration::Session::default();
    let mut sample_empty = interval(Duration::from_secs(1));
    sample_empty.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let deadline = calibration.deadline();
        let update = tokio::select! {
            biased;
            changed = home.changed() => {
                changed.map_err(io::Error::other)?;
                encode(&Outgoing::Snapshot(&home.borrow_and_update().snapshot))?
            }
            changed = history.changed() => {
                changed.map_err(io::Error::other)?;
                encode(&Outgoing::History(&history.borrow_and_update()))?
            }
            changed = tracks.changed() => {
                changed.map_err(io::Error::other)?;
                let frame = tracks.borrow_and_update();
                calibration.sample(&frame.observations);
                let timing = frame.timed_report.map(|(sensor, received)| {
                    let timing = PresenceTiming {
                        sensor,
                        received_to_publish_ms: received.elapsed().as_millis() as u32,
                        published_unix_ms: Timestamp::now().as_millisecond(),
                    };
                    tracing::info!(
                        ?sensor, timing.received_to_publish_ms, tracks = frame.tracks.len(), "Presence published"
                    );
                    timing
                });
                encode(&Outgoing::Presence(&frame.tracks, frame.readiness, timing))?
            }
            _ = sample_empty.tick(), if deadline.is_some() => {
                let frame = tracks.borrow();
                calibration.sample(&frame.observations);
                calibration.sample_empty(frame.coverage, Instant::now());
                drop(frame);
                continue;
            }
            () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                let predictor = tracks.borrow().predictor.clone();
                let Some(status) = calibration.finish(predictor).await else { continue };
                encode(&Outgoing::Calibration(status))?
            }
            frame = socket.next() => {
                let Some(frame) = frame? else { return Ok(()) };
                let Ok(command) = decode(&frame) else { return socket.reject().await };
                if let Command::Calibration(action) = command {
                    let predictor = tracks.borrow().predictor.clone();
                    let Some(status) = calibration.action(action, &store, &model, predictor).await else { continue };
                    let update = encode(&Outgoing::Calibration(status))?;
                    timeout(TIMEOUT, socket.binary(update)).await??;
                    continue;
                }
                if home.borrow().snapshot.connected {
                    commands.try_send(command).map_err(io::Error::other)?;
                }
                continue;
            }
        };
        timeout(TIMEOUT, socket.binary(update)).await??;
    }
}

/// Prints every Home Assistant light, for choosing the entities in `LARES_LIGHT_MAP`.
pub async fn list_lights() -> io::Result<()> {
    let config = Config::load()?.ok_or_else(|| invalid("listing lights requires HA_ACCESS_TOKEN"))?;
    let lights = home_assistant::list_lights(&config).await?;
    let mut output = io::stdout().lock();
    for (entity, name) in lights {
        writeln!(output, "{entity}\t{name}")?;
    }
    Ok(())
}
