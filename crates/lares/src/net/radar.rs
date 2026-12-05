//! The local Shelly live tracking stream.
use super::{
    tracks::{Sensor, Track, fuse},
    websocket::{Message, Socket},
};
use serde::Deserialize as _;
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::{
    sync::watch,
    time::{interval, sleep, timeout},
};

const STALE: Duration = Duration::from_secs(5);
const LIVE_TRACK: &[u8] = br#"{"id":1,"src":"lares","method":"Presence.LiveTrack"}"#;

async fn run(authority: &'static str, latest: watch::Sender<Vec<Track>>) {
    while !latest.is_closed() {
        tokio::select! {
            () = latest.closed() => break,
            () = stream(authority, &latest) => latest.send_replace(Vec::new()),
        };
        sleep(Duration::from_secs(3)).await;
    }
}

async fn stream(authority: &str, latest: &watch::Sender<Vec<Track>>) {
    let Ok(Ok(Socket { mut reader, mut writer })) =
        timeout(Duration::from_secs(4), Socket::connect(authority, "/rpc")).await
    else {
        return;
    };
    let mut renew = interval(Duration::from_secs(40));
    let mut watchdog = interval(Duration::from_secs(1));
    let mut last_message = Instant::now();
    let mut last_track = last_message;
    loop {
        let next = reader.message();
        tokio::pin!(next);
        let packet = loop {
            tokio::select! {
                _ = renew.tick() => {
                    if writer.frame(1, LIVE_TRACK).await.is_err() {
                        return;
                    }
                }
                _ = watchdog.tick() => {
                    if last_message.elapsed() >= Duration::from_secs(50) {
                        return;
                    }
                    if last_track.elapsed() >= STALE && !latest.borrow().is_empty() {
                        latest.send_replace(Vec::new());
                    }
                }
                message = &mut next => break message,
            }
        };
        match packet {
            Ok(Message::Text(text)) => {
                last_message = Instant::now();
                if let Some(tracks) = parse_tracks(&text) {
                    last_track = last_message;
                    latest.send_replace(tracks);
                }
            }
            Ok(Message::Ping(bytes)) => {
                if writer.frame(10, &bytes).await.is_err() {
                    return;
                }
            }
            Ok(Message::Pong) => {}
            Ok(Message::Close(_)) | Err(_) => return,
        }
    }
}

fn parse_tracks(text: &str) -> Option<Vec<Track>> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value.get("method")?.as_str()? != "NotifyEvent" {
        return None;
    }
    let event = value.get("params")?.get("events")?.as_array()?.iter().rev().find(|event| {
        event["component"] == "presence" && matches!(event["event"].as_str(), Some("track" | "no_track"))
    })?;
    if event["event"] == "no_track" {
        return Some(Vec::new());
    }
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

fn receiver(url: &'static str) -> watch::Receiver<Vec<Track>> {
    let (latest, updates) = watch::channel(Vec::new());
    tokio::spawn(run(url, latest));
    updates
}

pub fn subscribe() -> watch::Receiver<Vec<Track>> {
    let [mut kitchen, mut lounge, mut bedroom] = Sensor::ALL.map(|sensor| receiver(sensor.authority()));
    let (latest, updates) = watch::channel(Vec::new());
    tokio::spawn(async move {
        loop {
            let changed = tokio::select! {
                result = kitchen.changed() => result,
                result = lounge.changed() => result,
                result = bedroom.changed() => result,
                () = latest.closed() => break,
            };
            if changed.is_err() {
                break;
            }
            // Coalesce near-simultaneous radar frames into one animation update.
            sleep(Duration::from_millis(50)).await;
            latest.send_replace(fuse([
                &kitchen.borrow_and_update(),
                &lounge.borrow_and_update(),
                &bedroom.borrow_and_update(),
            ]));
        }
    });
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_events_clear_absent_people_and_ignore_other_notifications() {
        let message = r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"track","object":[{"id":3,"x":0.27,"y":5.04,"z":-0.09,"minz":0.70,"maxz":0.82}]}]}}"#;
        let tracks = parse_tracks(message).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, 3);
        assert_eq!(tracks[0].y, 5.04);
        let [min, max] = tracks[0].height_bounds().unwrap();
        assert!((min - 0.70).abs() < 0.001 && (max - 0.82).abs() < 0.001);
        assert!(
            parse_tracks(
                r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"track","object":[]}]}}"#
            )
            .unwrap()
            .is_empty()
        );
        assert!(parse_tracks(r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"no_track","ts":1796491228.56}]}}"#)
            .unwrap()
            .is_empty());
        assert!(parse_tracks(r#"{"method":"NotifyStatus","params":{}}"#).is_none());
        assert!(parse_tracks("truncated").is_none());
    }
}
