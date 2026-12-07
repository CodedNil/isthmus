//! The plan receives light and radar updates over one WebSocket.
use super::{
    Command, Snapshot, Update, access_token, server_address,
    tracks::Track,
    websocket::{Message, Socket, invalid},
};
use reqwest::Url;
use std::{
    io::{self, Write},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, timeout},
};
use tracing::warn;

pub(crate) struct Connection {
    pub lights: watch::Receiver<Snapshot>,
    pub tracks: watch::Receiver<Vec<Track>>,
    pub commands: mpsc::Sender<Command>,
}

struct Endpoint {
    authority: String,
    tls_host: Option<String>,
    token: Option<String>,
}

impl Endpoint {
    fn load() -> io::Result<Self> {
        let address = server_address();
        let mut endpoint = Self::parse(&address)?;
        endpoint.token = access_token().map_err(|error| {
            io::Error::new(error.kind(), format!("could not load the Lares access token ({error})"))
        })?;
        Ok(endpoint)
    }

    fn parse(address: &str) -> io::Result<Self> {
        let (url, bare_port) = if address.contains("://") {
            (Url::parse(address), None)
        } else {
            let port = address.rsplit_once(':').and_then(|(_, port)| port.parse().ok()).unwrap_or(8765);
            (Url::parse(&format!("ws://{address}")), Some(port))
        };
        let url = url.map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let host = url.host_str().ok_or_else(|| invalid("LARES_SERVER_ADDR needs a host"))?;
        if !matches!(url.scheme(), "ws" | "wss")
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(invalid("LARES_SERVER_ADDR needs a host:port or a ws:// or wss:// URL at the root path"));
        }
        let port = bare_port.or_else(|| url.port_or_known_default()).expect("WebSocket schemes have default ports");
        Ok(Self {
            authority: format!("{host}:{port}"),
            tls_host: (url.scheme() == "wss").then(|| host.to_owned()),
            token: None,
        })
    }

    async fn connect(&self) -> io::Result<Socket> {
        let token = self.token.as_deref();
        match self.tls_host.as_deref() {
            Some(host) => Socket::connect_tls(&self.authority, host, "/", token).await,
            None => Socket::connect_at(&self.authority, "/", token).await,
        }
    }
}

pub(crate) fn subscribe() -> Connection {
    let (lights, light_updates) = watch::channel(Snapshot::default());
    let (tracks, track_updates) = watch::channel(Vec::new());
    let (commands, mut incoming) = mpsc::channel(16);
    tokio::spawn(async move {
        let Ok(endpoint) =
            Endpoint::load().inspect_err(|error| warn!(%error, "could not configure the Lares server connection"))
        else {
            return;
        };
        let reconnect = async {
            let mut last_failure = None;
            loop {
                let failure =
                    follow(&endpoint, &lights, &tracks, &mut incoming).await.err().map(|error| error.to_string());
                if let Some(error) = failure.as_ref().filter(|_| failure != last_failure) {
                    warn!(server = %endpoint.authority, %error, "Lares server connection failed");
                }
                last_failure = failure;
                lights.send_replace(Snapshot::default());
                tracks.send_replace(Vec::new());
                sleep(Duration::from_secs(2)).await;
            }
        };
        tokio::select! { () = lights.closed() => {}, () = reconnect => {} }
    });
    Connection { lights: light_updates, tracks: track_updates, commands }
}

async fn follow(
    endpoint: &Endpoint,
    lights: &watch::Sender<Snapshot>,
    tracks: &watch::Sender<Vec<Track>>,
    incoming: &mut mpsc::Receiver<Command>,
) -> io::Result<()> {
    let mut socket = timeout(Duration::from_secs(5), endpoint.connect()).await??;
    while incoming.try_recv().is_ok() {}
    loop {
        let packet = tokio::select! {
            message = socket.message() => message?,
            Some(command) = incoming.recv() => {
                let known = match &command {
                    Command::LevelCommand(device) => lights.borrow().adjustable(&device.group),
                    Command::StopHeater => lights.borrow().heater.heating(),
                };
                if known {
                    socket.json(&command).await?;
                }
                continue;
            }
        };
        match packet {
            Message::Text(text) => match serde_json::from_str::<Update>(&text)? {
                Update::Snapshot(snapshot) => {
                    lights.send_replace(snapshot);
                }
                Update::Presence { tracks: current } => {
                    tracks.send_replace(current);
                }
            },
            Message::Ping => socket.flush().await?,
            Message::Pong => {}
            Message::Close => return socket.flush().await,
        }
    }
}

pub async fn list_lights() -> io::Result<()> {
    let Connection { lights: mut state, .. } = subscribe();
    let snapshot = timeout(Duration::from_secs(20), state.wait_for(|snapshot| snapshot.connected))
        .await?
        .map_err(io::Error::other)?;
    let mut output = io::stdout().lock();
    for (id, light) in &snapshot.lights {
        writeln!(output, "{id}\t{}", light.name.as_deref().unwrap_or_default())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Endpoint;
    use std::io::ErrorKind;

    #[test]
    fn server_address() {
        for (input, authority, tls_host) in [
            ("example.test", "example.test:8765", None),
            ("example.test:80", "example.test:80", None),
            ("ws://[::1]:8765", "[::1]:8765", None),
            ("wss://example.test", "example.test:443", Some("example.test")),
            ("wss://example.test:8443/", "example.test:8443", Some("example.test")),
        ] {
            let endpoint = Endpoint::parse(input).unwrap();
            assert_eq!(endpoint.authority, authority);
            assert_eq!(endpoint.tls_host.as_deref(), tls_host);
        }
        for input in ["https://example.test", "ws://token@example.test", "wss://example.test/proxy"] {
            assert!(matches!(Endpoint::parse(input), Err(error) if error.kind() == ErrorKind::InvalidData));
        }
    }
}
