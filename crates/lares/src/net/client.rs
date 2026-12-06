//! The plan receives light and radar updates over one local WebSocket.
use super::{
    Packet, Snapshot, server_address,
    tracks::Track,
    websocket::{Message, Socket},
};
use std::{
    io::{self, Write},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, timeout},
};

pub(crate) struct Connection {
    pub lights: watch::Receiver<Snapshot>,
    pub tracks: watch::Receiver<Vec<Track>>,
    pub commands: mpsc::Sender<Packet>,
}

pub(crate) fn subscribe() -> Connection {
    let (lights, light_updates) = watch::channel(Snapshot::default());
    let (tracks, track_updates) = watch::channel(Vec::new());
    let (commands, mut incoming) = mpsc::channel(16);
    tokio::spawn(async move {
        let address = server_address();
        while !lights.is_closed() {
            tokio::select! {
                () = lights.closed() => return,
                _ = follow(&address, &lights, &tracks, &mut incoming) => {}
            }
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
    address: &str,
    lights: &watch::Sender<Snapshot>,
    tracks: &watch::Sender<Vec<Track>>,
    incoming: &mut mpsc::Receiver<Packet>,
) -> io::Result<()> {
    let Socket { mut reader, mut writer } =
        timeout(Duration::from_secs(5), Socket::connect(address, "/lights")).await??;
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
                        _ => false,
                    };
                    if known {
                        writer.frame(1, &serde_json::to_vec(&command)?).await?;
                    }
                }
            }
        };
        match packet {
            Message::Text(text) => match serde_json::from_str::<Packet>(&text)? {
                Packet::Lights(snapshot) => {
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
