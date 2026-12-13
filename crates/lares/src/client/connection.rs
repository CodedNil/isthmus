//! The plan receives live state, graphs and radar tracks as postcard frames over one WebSocket.
use crate::protocol::{
    Command, History, Snapshot, Update,
    calibration::{Readiness, Status},
    decode,
    socket::{Socket, invalid},
    tracks::{PresenceTiming, Track},
};
use jiff::Timestamp;
use reqwest::Url;
use std::{
    io,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time::{interval, sleep, timeout},
};
use tracing::warn;
#[cfg(not(target_os = "android"))]
use {
    crate::protocol::socket::{LOCAL_ADDRESS, access_token},
    std::{env, net::SocketAddr},
};

#[derive(Default)]
pub struct PresenceUpdate {
    pub tracks: Vec<Track>,
    pub readiness: Readiness,
    pub timing: Option<PresenceArrival>,
}

#[derive(Clone, Copy)]
pub struct PresenceArrival {
    pub timing: PresenceTiming,
    pub received: Instant,
    pub approximate_transport_ms: Option<i64>,
}

pub struct Connection {
    pub calibration: watch::Receiver<Status>,
    pub home: watch::Receiver<Snapshot>,
    pub history: watch::Receiver<History>,
    pub tracks: watch::Receiver<PresenceUpdate>,
    pub commands: mpsc::Sender<Command>,
    #[cfg(any(target_os = "android", test))]
    pub status: watch::Receiver<ConnectionStatus>,
    #[cfg(any(target_os = "android", test))]
    destination: watch::Sender<Option<Destination>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionStatus {
    Waiting,
    Connecting,
    Online,
    Failed(String),
}

#[derive(Clone)]
pub struct Destination {
    url: String,
    token: Option<String>,
}

impl Destination {
    pub fn new(address: &str, token: Option<String>) -> io::Result<Self> {
        if token.as_ref().is_some_and(|token| token.len() > 1024 || !token.bytes().all(|b| b.is_ascii_graphic())) {
            return Err(invalid("Enter the access token without spaces"));
        }
        Ok(Self { url: endpoint(address)?, token })
    }
}

#[cfg(any(target_os = "android", test))]
impl Connection {
    pub fn connect(&self, destination: Destination) {
        drop(self.destination.send_replace(Some(destination)));
    }
}

/// The sending halves of a connection's channels.
struct Feeds {
    calibration: watch::Sender<Status>,
    status: watch::Sender<ConnectionStatus>,
    home: watch::Sender<Snapshot>,
    history: watch::Sender<History>,
    tracks: watch::Sender<PresenceUpdate>,
}

impl Feeds {
    fn clear(&self) {
        self.home.send_replace(Snapshot::default());
        self.history.send_replace(History::default());
        self.tracks.send_replace(PresenceUpdate::default());
        drop(self.calibration.send_replace(Status::Idle));
    }
}

/// The server's URL with its port, which defaults to 8765 for a bare host.
fn endpoint(address: &str) -> io::Result<String> {
    let bare = !address.contains("://");
    let url = Url::parse(&if bare { format!("ws://{address}") } else { address.to_owned() })
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let (scheme, authority) = (url.scheme(), url.authority());
    let root = format!("{scheme}://{authority}/");
    if !matches!(scheme, "ws" | "wss") || authority.contains('@') || url.as_str() != root {
        return Err(invalid("LARES_SERVER_ADDR needs a host:port or a ws:// or wss:// URL at the root path"));
    }
    let explicit = address.rsplit_once(':').and_then(|(_, port)| port.parse().ok());
    let port = if bare { explicit.unwrap_or(8765) } else { url.port_or_known_default().unwrap_or_default() };
    Ok(format!("{scheme}://{}:{port}/", url.host_str().unwrap_or_default()))
}

#[cfg(not(target_os = "android"))]
pub fn subscribe(local: Option<SocketAddr>) -> Connection {
    let address = local.map_or_else(
        || env::var("LARES_SERVER_ADDR").unwrap_or_else(|_| LOCAL_ADDRESS.to_owned()),
        |address| format!("ws://{address}/"),
    );
    let token = if cfg!(debug_assertions) && local.is_some() { Ok(None) } else { access_token() };
    let configured = token.and_then(|token| Destination::new(&address, token));
    spawn(configured.inspect_err(|error| warn!(%error, "could not configure the Lares server connection")).ok(), true)
}

pub fn spawn(configured: Option<Destination>, managed: bool) -> Connection {
    let (home, home_updates) = watch::channel(Snapshot::default());
    let (history, history_updates) = watch::channel(History::default());
    let (tracks, track_updates) = watch::channel(PresenceUpdate::default());
    let (calibration, calibration_updates) = watch::channel(Status::Idle);
    let initial = if configured.is_some() { ConnectionStatus::Connecting } else { ConnectionStatus::Waiting };
    let (status, status_updates) = watch::channel(initial);
    let (destination, mut chosen) = watch::channel(configured);
    #[cfg(not(any(target_os = "android", test)))]
    drop((status_updates, destination));
    let feeds = Feeds { calibration, status, home, history, tracks };
    let (commands, mut incoming) = mpsc::channel(16);
    tokio::spawn(async move {
        let reconnect = async {
            let mut last_failure = None;
            loop {
                let selected = chosen.borrow_and_update().clone();
                let Some(Destination { url, token }) = selected else {
                    if chosen.changed().await.is_err() {
                        break;
                    }
                    continue;
                };
                feeds.status.send_replace(ConnectionStatus::Connecting);
                let result = tokio::select! {
                    result = follow(&url, token.as_deref(), &feeds, &mut incoming) => result,
                    result = chosen.changed(), if !managed => {
                        if result.is_err() { break; }
                        feeds.clear();
                        continue;
                    }
                };
                let failure = result.map_or_else(|error| error.to_string(), |()| "The server disconnected".into());
                if last_failure.as_ref() != Some(&failure) {
                    warn!(server = %url, error = %failure, "Lares server connection failed");
                }
                last_failure = Some(failure.clone());
                feeds.clear();
                feeds.status.send_replace(ConnectionStatus::Failed(failure));
                if managed {
                    sleep(Duration::from_secs(2)).await;
                } else if chosen.changed().await.is_err() {
                    break;
                }
            }
        };
        tokio::select! { () = feeds.home.closed() => {}, () = reconnect => {} }
    });
    Connection {
        home: home_updates,
        history: history_updates,
        tracks: track_updates,
        commands,
        calibration: calibration_updates,
        #[cfg(any(target_os = "android", test))]
        status: status_updates,
        #[cfg(any(target_os = "android", test))]
        destination,
    }
}

async fn follow(
    url: &str,
    token: Option<&str>,
    feeds: &Feeds,
    incoming: &mut mpsc::Receiver<Command>,
) -> io::Result<()> {
    let mut socket = timeout(Duration::from_secs(5), Socket::connect(url, token)).await??;
    let first = timeout(Duration::from_secs(5), socket.next())
        .await??
        .ok_or_else(|| invalid("The server closed before sending its snapshot"))?;
    let Update::Snapshot(snapshot) = decode::<Update>(&first)? else {
        return Err(invalid("The server did not send a Lares snapshot"));
    };
    feeds.home.send_replace(snapshot);
    feeds.status.send_replace(ConnectionStatus::Online);
    while incoming.try_recv().is_ok() {}
    let mut heartbeat = interval(Duration::from_secs(15));
    loop {
        tokio::select! {
            frame = socket.next() => {
                let Some(frame) = frame? else { return Ok(()) };
                match decode(&frame)? {
                    Update::Snapshot(snapshot) => drop(feeds.home.send_replace(snapshot)),
                    Update::History(history) => drop(feeds.history.send_replace(history)),
                    Update::Presence(tracks, readiness, timing) => {
                        let timing = timing.map(|timing| {
                            let approximate_transport_ms = Timestamp::now()
                                .as_millisecond()
                                .checked_sub(timing.published_unix_ms)
                                .filter(|delta| (0..=5000).contains(delta));
                            PresenceArrival {
                                timing,
                                received: Instant::now(),
                                approximate_transport_ms,
                            }
                        });
                        drop(feeds.tracks.send_replace(PresenceUpdate { tracks, readiness, timing }));
                    }
                    Update::Calibration(status) => drop(feeds.calibration.send_replace(status)),
                }
            }
            _ = heartbeat.tick() => timeout(Duration::from_secs(5), socket.heartbeat()).await??,
            Some(command) = incoming.recv() => {
                let available = {
                    let home = feeds.home.borrow();
                    match command {
                        Command::StopHeater => home.heater.heating(),
                        Command::SetTowerOscillation(oscillating) => {
                            home.tower_oscillation().is_some_and(|current| current != oscillating)
                        }
                        Command::Level(device, _) => home.controllable(device),
                        Command::Calibration(_) => true,
                    }
                };
                if available {
                    socket.frame(&command).await?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::endpoint;
    use std::io::ErrorKind;

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn connects_to_the_embedded_listener() {
        use super::{History, Snapshot, Socket, Track, Update, subscribe};
        use std::{net::Ipv4Addr, time::Duration};
        use tokio::{net::TcpListener, sync::oneshot, time::timeout};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut connection = subscribe(Some(listener.local_addr().unwrap()));
        let (received, wait) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = Socket::accept(stream, "/", None).await.unwrap();
            let snapshot = Snapshot { connected: true, ..Snapshot::default() };
            socket.frame(&Update::<_, History, Vec<Track>>::Snapshot(snapshot)).await.unwrap();
            wait.await.unwrap();
        });
        timeout(Duration::from_secs(2), connection.home.changed()).await.unwrap().unwrap();
        assert!(connection.home.borrow().connected);
        received.send(()).unwrap();
        server.await.unwrap();
    }

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn an_unmanaged_connection_accepts_a_new_address_after_failure() {
        use super::{ConnectionStatus, Destination, History, Snapshot, Socket, Track, Update, spawn};
        use std::time::Duration;
        use tokio::{net::TcpListener, sync::oneshot, time::timeout};

        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        let mut connection = spawn(Some(Destination::new(&address.to_string(), None).unwrap()), false);
        let deadline = Duration::from_secs(2);
        let failed = |state: &ConnectionStatus| matches!(state, ConnectionStatus::Failed(_));
        drop(timeout(deadline, connection.status.wait_for(failed)).await.unwrap().unwrap());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (disconnect, keep_open) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = Socket::accept(stream, "/", None).await.unwrap();
            socket.frame(&Update::<_, History, Vec<Track>>::Snapshot(Snapshot::default())).await.unwrap();
            keep_open.await.unwrap();
        });
        connection.connect(Destination::new(&address.to_string(), None).unwrap());
        drop(
            timeout(deadline, connection.status.wait_for(|state| *state == ConnectionStatus::Online))
                .await
                .unwrap()
                .unwrap(),
        );
        disconnect.send(()).unwrap();
        drop(timeout(deadline, connection.status.wait_for(failed)).await.unwrap().unwrap());
        server.await.unwrap();
    }

    #[test]
    fn server_address() {
        for (input, url) in [
            ("example.test", "ws://example.test:8765/"),
            ("example.test:80", "ws://example.test:80/"),
            ("ws://[::1]:8765", "ws://[::1]:8765/"),
            ("wss://example.test", "wss://example.test:443/"),
            ("wss://example.test:8443/", "wss://example.test:8443/"),
        ] {
            assert_eq!(endpoint(input).unwrap(), url);
        }
        for input in ["https://example.test", "ws://token@example.test", "wss://example.test/proxy"] {
            assert!(matches!(endpoint(input), Err(error) if error.kind() == ErrorKind::InvalidData));
        }
    }
}
