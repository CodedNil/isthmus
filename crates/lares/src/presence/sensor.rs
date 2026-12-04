//! The local Shelly live tracking stream.
use crate::presence::{Snapshot, Track};
use futures_util::{SinkExt as _, StreamExt as _};
use serde::Deserialize as _;
use serde_json::{Value, json};
use std::{
    error::Error,
    time::{Duration, Instant},
};
use tokio::{
    sync::watch,
    time::{interval, sleep, timeout},
};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::debug;

const FIRST: &str = "ws://192.168.0.133/rpc";
const STALE: Duration = Duration::from_secs(5);

/// Keeps one sensor connection alive, publishing every update to `latest`.
#[expect(clippy::infinite_loop, reason = "the sensor is reconnected for as long as the app runs")]
async fn run(url: &'static str, latest: watch::Sender<Snapshot>) {
    loop {
        if let Err(error) = stream(url, &latest).await {
            debug!(url, %error, "presence sensor stream ended");
        }
        latest.send_replace(Snapshot::empty(false));
        sleep(Duration::from_secs(3)).await;
    }
}

async fn stream(url: &str, latest: &watch::Sender<Snapshot>) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (mut sensor, _) = timeout(Duration::from_secs(4), connect_async(url)).await??;
    latest.send_replace(Snapshot::empty(true));
    let mut renew = interval(Duration::from_secs(40));
    let mut watchdog = interval(Duration::from_secs(1));
    let mut received = Instant::now();
    loop {
        tokio::select! {
            _ = renew.tick() => {
                // LiveTrack is a temporary subscription, so it is renewed.
                sensor.send(Message::Text(json!({"id":1,"src":"lares","method":"Presence.LiveTrack"}).to_string().into())).await?;
            }
            _ = watchdog.tick() => {
                if received.elapsed() >= Duration::from_secs(15) {
                    return Err("Shelly tracking stream timed out".into());
                }
                if received.elapsed() >= STALE && !latest.borrow().stale {
                    latest.send_replace(Snapshot::empty(true));
                }
            }
            message = sensor.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    if let Some(tracks) = parse_tracks(text.as_ref()) {
                        received = Instant::now();
                        latest.send_replace(Snapshot { connected: true, stale: false, tracks });
                    }
                }
                Some(Ok(Message::Ping(bytes))) => sensor.send(Message::Pong(bytes)).await?,
                Some(Ok(Message::Close(_))) | None => return Err("Shelly connection closed".into()),
                Some(Err(error)) => return Err(error.into()),
                _ => {}
            }
        }
    }
}

fn parse_tracks(text: &str) -> Option<Vec<Track>> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value.get("method")?.as_str()? != "NotifyEvent" {
        return None;
    }
    let event = value.get("params")?.get("events")?.as_array()?.iter().rev().find(|event| {
        event.get("component").and_then(Value::as_str) == Some("presence")
            && event.get("event").and_then(Value::as_str) == Some("track")
    })?;
    let objects = event.get("object")?.as_array()?;
    Some(
        objects
            .iter()
            .take(10)
            .filter_map(|value| Track::deserialize(value).ok())
            .filter(|track| {
                track.x.is_finite()
                    && track.y.is_finite()
                    && track.z.is_finite()
                    && track.x.abs() <= 20.0
                    && (0.0..=20.0).contains(&track.y)
            })
            .collect(),
    )
}

fn receiver(url: &'static str) -> watch::Receiver<Snapshot> {
    let (latest, updates) = watch::channel(Snapshot::empty(false));
    tokio::spawn(run(url, latest));
    updates
}

pub fn subscribe() -> watch::Receiver<Snapshot> {
    let mut first = receiver(FIRST);
    let mut lounge = receiver("ws://192.168.0.145/rpc");
    let (latest, updates) = watch::channel(Snapshot::empty(false));
    tokio::spawn(async move {
        loop {
            let changed = tokio::select! {
                result = first.changed() => result,
                result = lounge.changed() => result,
            };
            if changed.is_err() || latest.is_closed() {
                break;
            }
            // Coalesce near-simultaneous radar frames into one animation update.
            sleep(Duration::from_millis(50)).await;
            latest.send_replace(super::fuse(&first.borrow_and_update(), &lounge.borrow_and_update()));
        }
    });
    updates
}

#[cfg(test)]
mod tests {
    use crate::presence::sensor::*;
    #[test]
    fn live_events_clear_absent_people_and_ignore_other_notifications() {
        let message = r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"track","object":[{"id":3,"x":0.27,"y":5.04,"z":-0.09,"minz":0.70,"maxz":0.82}]}]}}"#;
        let tracks = parse_tracks(message).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, 3);
        assert_eq!(tracks[0].y, 5.04);
        assert!(
            parse_tracks(
                r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"track","object":[]}]}}"#
            )
            .unwrap()
            .is_empty()
        );
        assert!(parse_tracks(r#"{"method":"NotifyStatus","params":{}}"#).is_none());
        assert!(parse_tracks("truncated").is_none());
    }
}
