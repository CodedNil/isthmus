//! The plan receives light and radar updates over one WebSocket.
use super::{
    Command, LOCAL_ADDRESS, LevelCommand, Snapshot, Update, access_token,
    tracks::Track,
    websocket::{Socket, invalid},
};
use reqwest::Url;
use std::{
    env,
    io::{self, Write},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, timeout},
};
use tracing::warn;

pub struct Connection {
    pub lights: watch::Receiver<Snapshot>,
    pub tracks: watch::Receiver<Vec<Track>>,
    pub commands: mpsc::Sender<Command>,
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

pub fn subscribe() -> Connection {
    let (lights, light_updates) = watch::channel(Snapshot::default());
    let (tracks, track_updates) = watch::channel(Vec::new());
    let (commands, mut incoming) = mpsc::channel(16);
    tokio::spawn(async move {
        let address = env::var("LARES_SERVER_ADDR").unwrap_or_else(|_| LOCAL_ADDRESS.to_owned());
        let configured = endpoint(&address).and_then(|url| Ok((url, access_token()?)));
        let Ok((url, token)) =
            configured.inspect_err(|error| warn!(%error, "could not configure the Lares server connection"))
        else {
            return;
        };
        let reconnect = async {
            let mut last_failure = None;
            loop {
                let failure = follow(&url, token.as_deref(), &lights, &tracks, &mut incoming).await;
                let failure = failure.err().map(|error| error.to_string());
                if let Some(error) = failure.as_ref().filter(|_| failure != last_failure) {
                    warn!(server = %url, %error, "Lares server connection failed");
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
    url: &str,
    token: Option<&str>,
    lights: &watch::Sender<Snapshot>,
    tracks: &watch::Sender<Vec<Track>>,
    incoming: &mut mpsc::Receiver<Command>,
) -> io::Result<()> {
    let mut socket = timeout(Duration::from_secs(5), Socket::connect(url, token)).await??;
    while incoming.try_recv().is_ok() {}
    loop {
        tokio::select! {
            text = socket.next() => {
                let Some(text) = text? else { return Ok(()) };
                match serde_json::from_str(&text)? {
                    Update::Snapshot(snapshot) => drop(lights.send_replace(snapshot)),
                    Update::Presence(current) => drop(tracks.send_replace(current)),
                }
            }
            Some(command) = incoming.recv() => {
                let available = {
                    let home = lights.borrow();
                    match &command {
                        Command::StopHeater => home.heater.heating(),
                        Command::SetTowerOscillation(oscillating) => {
                            home.tower_oscillation().is_some_and(|current| current != *oscillating)
                        }
                        Command::Level(LevelCommand { group, .. }) => home.fan(group)
                            .map_or_else(|| home.light(group).is_some(), |(fan, _)| fan.available()),
                    }
                };
                if available {
                    socket.json(&command).await?;
                }
            }
        }
    }
}

#[cfg(not(target_os = "android"))]
pub async fn list_lights() -> io::Result<()> {
    let mut state = subscribe().lights;
    let snapshot = timeout(Duration::from_secs(20), state.wait_for(|snapshot| snapshot.connected))
        .await?
        .map_err(io::Error::other)?;
    let mut output = io::stdout().lock();
    for (id, light) in &snapshot.lights {
        writeln!(output, "{id}\t{}", light.name.as_deref().unwrap_or_default())?;
    }
    drop(snapshot);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::endpoint;
    use std::io::ErrorKind;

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
