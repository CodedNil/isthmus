//! The plan receives light and radar updates over one WebSocket.
use super::{
    Packet, Snapshot, access_token, server_address,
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
    pub commands: mpsc::Sender<Packet>,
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
        if let Some(host) = &self.tls_host {
            Socket::connect_tls(&self.authority, host, "/", token).await
        } else {
            Socket::connect_at(&self.authority, "/", token).await
        }
    }
}

pub(crate) fn subscribe() -> Connection {
    let (lights, light_updates) = watch::channel(Snapshot::default());
    let (tracks, track_updates) = watch::channel(Vec::new());
    let (commands, mut incoming) = mpsc::channel(16);
    tokio::spawn(async move {
        let endpoint = match Endpoint::load() {
            Ok(endpoint) => endpoint,
            Err(error) => {
                warn!(%error, "could not configure the Lares server connection");
                return;
            }
        };
        let mut last_failure = None;
        while !lights.is_closed() {
            let result = tokio::select! {
                () = lights.closed() => return,
                result = follow(&endpoint, &lights, &tracks, &mut incoming) => result,
            };
            let failure = result.err().map(|error| error.to_string());
            if failure != last_failure
                && let Some(error) = &failure
            {
                warn!(server = %endpoint.authority, %error, "Lares server connection failed");
            }
            last_failure = failure;
            lights.send_replace(Snapshot::default());
            tracks.send_replace(Vec::new());
            tokio::select! {
                () = lights.closed() => return,
                () = sleep(Duration::from_secs(2)) => {}
            }
        }
    });
    Connection { lights: light_updates, tracks: track_updates, commands }
}

async fn follow(
    endpoint: &Endpoint,
    lights: &watch::Sender<Snapshot>,
    tracks: &watch::Sender<Vec<Track>>,
    incoming: &mut mpsc::Receiver<Packet>,
) -> io::Result<()> {
    let Socket { mut reader, mut writer } = timeout(Duration::from_secs(5), endpoint.connect()).await??;
    while incoming.try_recv().is_ok() {}
    loop {
        let read = reader.message();
        tokio::pin!(read);
        let packet = loop {
            tokio::select! {
                message = &mut read => break message?,
                Some(command) = incoming.recv() => {
                    let known = match &command {
                        Packet::LevelCommand(device) => lights.borrow().adjustable(&device.group),
                        Packet::StopHeater => lights.borrow().heater.heating(),
                        Packet::Snapshot(_) | Packet::Presence { .. } => false,
                    };
                    if known {
                        writer.frame(1, &serde_json::to_vec(&command)?).await?;
                    }
                }
            }
        };
        match packet {
            Message::Text(text) => match serde_json::from_str::<Packet>(&text)? {
                Packet::Snapshot(snapshot) => {
                    lights.send_replace(snapshot);
                }
                Packet::Presence { tracks: current } => {
                    tracks.send_replace(current);
                }
                Packet::LevelCommand(_) | Packet::StopHeater => {
                    return Err(io::Error::from(io::ErrorKind::InvalidData));
                }
            },
            Message::Ping(data) => writer.frame(10, &data).await?,
            Message::Pong => {}
            Message::Close(data) => return writer.frame(8, &data).await,
        }
    }
}

pub async fn list_lights() -> io::Result<()> {
    let Connection { lights: mut state, .. } = subscribe();
    timeout(Duration::from_secs(20), async {
        loop {
            state.changed().await.map_err(io::Error::other)?;
            let snapshot = state.borrow_and_update().clone();
            if snapshot.connected {
                let mut output = io::stdout().lock();
                for (id, light) in &snapshot.lights {
                    writeln!(output, "{id}\t{}", light.name.as_deref().unwrap_or_default())?;
                }
                return Ok(());
            }
        }
    })
    .await?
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
