//! Lares listener and subscriptions for plan clients.
use crate::protocol::{
    Command, History, Snapshot, Update, decode, encode,
    socket::{LOCAL_ADDRESS, Socket, access_token, invalid},
    tracks::Track,
};
use home::Home;
use home_assistant::{Config, TIMEOUT};
use lighting::controller::Lighting;
use radar::Frame;
use std::{
    env,
    io::{self, Write as _},
    path::PathBuf,
    sync::Arc,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::timeout,
};
use tracing::debug;

mod home;
mod home_assistant;
mod lighting;
mod radar;

const STATE_FILE: &str = "state.postcard";

pub async fn bind() -> io::Result<TcpListener> {
    TcpListener::bind(env::var("LARES_LISTEN_ADDR").as_deref().unwrap_or(LOCAL_ADDRESS)).await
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

pub async fn serve(listener: TcpListener) -> io::Result<()> {
    let token = access_token()?.map(Arc::from);
    if !listener.local_addr()?.ip().is_loopback() && token.is_none() {
        return Err(invalid("a non-loopback Lares listener requires LARES_ACCESS_TOKEN or LARES_ACCESS_TOKEN_FILE"));
    }
    serve_with(listener, Config::load()?, radar::subscribe(), token, state_path()).await
}

async fn serve_with(
    listener: TcpListener,
    config: Option<Config>,
    radar: watch::Receiver<Frame>,
    token: Option<Arc<str>>,
    state_path: Option<PathBuf>,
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
        let subscriber = publish(stream, feeds, commands.clone(), token.clone());
        tokio::spawn(async move {
            if let Err(error) = subscriber.await {
                debug!(%error, "Lares subscriber disconnected");
            }
        });
    }
}

type Feeds = (watch::Receiver<Home>, watch::Receiver<History>, watch::Receiver<Frame>);
/// What a subscriber is sent, borrowed from the latest state.
type Outgoing<'state> = Update<&'state Snapshot, &'state History, &'state [Track]>;

async fn publish(
    stream: TcpStream,
    (mut home, mut history, mut tracks): Feeds,
    commands: mpsc::Sender<Command>,
    token: Option<Arc<str>>,
) -> io::Result<()> {
    let mut socket = timeout(TIMEOUT, Socket::accept(stream, "/", token.as_deref())).await??;
    // A new subscriber starts with the current snapshot, then the graphs, then the current tracks.
    home.mark_changed();
    history.mark_changed();
    tracks.mark_changed();
    loop {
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
                encode(&Outgoing::Presence(&tracks.borrow_and_update().tracks))?
            }
            frame = socket.next() => {
                let Some(frame) = frame? else { return Ok(()) };
                let Ok(command) = decode(&frame) else { return socket.reject().await };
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
