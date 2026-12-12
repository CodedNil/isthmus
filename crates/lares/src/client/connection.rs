//! The plan receives live state, graphs and radar tracks as postcard frames over one WebSocket.
use crate::protocol::{
    Command, History, Snapshot, Update, decode,
    socket::{LOCAL_ADDRESS, Socket, access_token, invalid},
    tracks::Track,
};
use reqwest::Url;
use std::{env, io, net::SocketAddr, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::{interval, sleep, timeout},
};
use tracing::warn;

pub struct Connection {
    pub home: watch::Receiver<Snapshot>,
    pub history: watch::Receiver<History>,
    pub tracks: watch::Receiver<Vec<Track>>,
    pub commands: mpsc::Sender<Command>,
}

/// The sending halves of a connection's channels.
struct Feeds {
    home: watch::Sender<Snapshot>,
    history: watch::Sender<History>,
    tracks: watch::Sender<Vec<Track>>,
}

impl Feeds {
    fn clear(&self) {
        self.home.send_replace(Snapshot::default());
        self.history.send_replace(History::default());
        self.tracks.send_replace(Vec::new());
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

pub fn subscribe(local: Option<SocketAddr>) -> Connection {
    let (home, home_updates) = watch::channel(Snapshot::default());
    let (history, history_updates) = watch::channel(History::default());
    let (tracks, track_updates) = watch::channel(Vec::new());
    let feeds = Feeds { home, history, tracks };
    let (commands, mut incoming) = mpsc::channel(16);
    tokio::spawn(async move {
        let url = local.map_or_else(
            || endpoint(&env::var("LARES_SERVER_ADDR").unwrap_or_else(|_| LOCAL_ADDRESS.to_owned())),
            |address| Ok(format!("ws://{address}/")),
        );
        let configured = url.and_then(|url| Ok((url, access_token()?)));
        let Ok((url, token)) =
            configured.inspect_err(|error| warn!(%error, "could not configure the Lares server connection"))
        else {
            return;
        };
        let reconnect = async {
            let mut last_failure = None;
            loop {
                let failure = follow(&url, token.as_deref(), &feeds, &mut incoming).await;
                let failure = failure.err().map(|error| error.to_string());
                if let Some(error) = failure.as_ref().filter(|_| failure != last_failure) {
                    warn!(server = %url, %error, "Lares server connection failed");
                }
                last_failure = failure;
                feeds.clear();
                sleep(Duration::from_secs(2)).await;
            }
        };
        tokio::select! { () = feeds.home.closed() => {}, () = reconnect => {} }
    });
    Connection { home: home_updates, history: history_updates, tracks: track_updates, commands }
}

async fn follow(
    url: &str,
    token: Option<&str>,
    feeds: &Feeds,
    incoming: &mut mpsc::Receiver<Command>,
) -> io::Result<()> {
    let mut socket = timeout(Duration::from_secs(5), Socket::connect(url, token)).await??;
    while incoming.try_recv().is_ok() {}
    let mut heartbeat = interval(Duration::from_secs(15));
    loop {
        tokio::select! {
            frame = socket.next() => {
                let Some(frame) = frame? else { return Ok(()) };
                match decode(&frame)? {
                    Update::Snapshot(snapshot) => drop(feeds.home.send_replace(snapshot)),
                    Update::History(history) => drop(feeds.history.send_replace(history)),
                    Update::Presence(current) => drop(feeds.tracks.send_replace(current)),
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
