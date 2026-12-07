//! The local Shelly live tracking stream.
use super::{
    tracks::{RadarTrack, Sensor, Track, fuse_timed},
    websocket::{Message, Socket},
};
use serde::Deserialize as _;
use serde_json::Value;
use std::{env, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, interval, sleep, timeout},
};

pub(super) const STALE: Duration = Duration::from_secs(5);
// The Shelly lease is 60 s; renew at 40 s and stop trusting it before it can lapse.
const RENEW: Duration = Duration::from_secs(40);
const LEASE_WATCHDOG: Duration = Duration::from_secs(50);
const LIVE_TRACK: &[u8] = br#"{"id":1,"src":"lares","method":"Presence.LiveTrack"}"#;

/// Clear data on disconnect, never report a departed person from a lost radar.
#[derive(Default)]
struct Sample {
    tracks: Vec<RadarTrack>,
    seen: Option<Instant>,
    known: bool,
    empty_until: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) enum Coverage {
    #[default]
    Unknown,
    Empty(Instant),
    Tracking(Instant),
}

impl Coverage {
    pub(super) fn known(self, now: Instant) -> bool {
        match self {
            Self::Unknown => false,
            Self::Empty(until) => now < until,
            Self::Tracking(seen) => now.saturating_duration_since(seen) < STALE,
        }
    }
}

impl Sample {
    fn stamp(&mut self, now: Instant, leased_until: Option<Instant>) {
        self.seen = Some(now);
        self.empty_until =
            if self.known && self.tracks.is_empty() { leased_until.filter(|&until| until > now) } else { None };
    }

    fn renew_empty(&mut self, now: Instant, until: Instant) -> bool {
        if !self.known || !self.tracks.is_empty() {
            return false;
        }
        let continuous = self.empty_until.map_or_else(
            || self.seen.is_some_and(|seen| now.saturating_duration_since(seen) < STALE),
            |previous| previous > now,
        );
        // A delayed ACK after coverage expired cannot fabricate new vacancy.
        if continuous {
            self.empty_until = Some(until);
        } else {
            *self = Self::default();
        }
        true
    }

    fn coverage(&self) -> Coverage {
        match self.seen {
            Some(seen) if self.known && !self.tracks.is_empty() => Coverage::Tracking(seen),
            Some(_) if self.known => self.empty_until.map_or(Coverage::Unknown, Coverage::Empty),
            _ => Coverage::Unknown,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Frame {
    pub(super) tracks: Vec<Track>,
    pub(super) seen: Vec<Instant>,
    pub(super) coverage: [Coverage; 3],
}

async fn run(authority: String, latest: watch::Sender<Sample>) {
    while !latest.is_closed() {
        tokio::select! {
            () = latest.closed() => break,
            () = stream(&authority, &latest) => latest.send_replace(Sample::default()),
        };
        sleep(Duration::from_secs(3)).await;
    }
}

async fn stream(authority: &str, latest: &watch::Sender<Sample>) {
    let Ok(Ok(Socket { mut reader, mut writer })) =
        timeout(Duration::from_secs(4), Socket::connect(authority, "/rpc")).await
    else {
        return;
    };
    let mut renew = interval(RENEW);
    let mut watchdog = interval(Duration::from_secs(1));
    let mut last_evidence = Instant::now();
    let mut requested_at = last_evidence;
    let mut leased_until = None;
    loop {
        let message = tokio::select! {
            _ = renew.tick() => {
                requested_at = Instant::now();
                if writer.frame(1, LIVE_TRACK).await.is_err() {
                    return;
                }
                continue;
            }
            _ = watchdog.tick() => {
                if last_evidence.elapsed() >= LEASE_WATCHDOG {
                    return;
                }
                latest.send_if_modified(|sample| {
                    if !sample.tracks.is_empty() && sample.seen.is_some_and(|seen| seen.elapsed() >= STALE) {
                        *sample = Sample::default();
                        true
                    } else {
                        false
                    }
                });
                continue;
            }
            message = reader.message() => message,
        };
        match message {
            Ok(Message::Text(text)) => match packet(&text) {
                Packet::Lease => {
                    last_evidence = Instant::now();
                    let until = requested_at + LEASE_WATCHDOG;
                    if until <= last_evidence {
                        return;
                    }
                    leased_until = Some(until);
                    latest.send_if_modified(|sample| sample.renew_empty(last_evidence, until));
                }
                Packet::Unavailable => return,
                Packet::Sample(mut sample) => {
                    let seen = Instant::now();
                    if sample.known || !sample.tracks.is_empty() {
                        last_evidence = seen;
                    }
                    sample.stamp(seen, leased_until);
                    latest.send_replace(sample);
                }
                Packet::Other => {}
            },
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

enum Packet {
    Lease,
    Unavailable,
    Sample(Sample),
    Other,
}

fn packet(text: &str) -> Packet {
    let Ok(value) = serde_json::from_str::<Value>(text) else { return Packet::Other };
    if value["id"] == 1 {
        if value.get("error").is_some() {
            return Packet::Unavailable;
        }
        // RPC responses appear as result on the wire, or params on some revisions.
        if value.get("result").or_else(|| value.get("params")).is_some() && value.get("method").is_none() {
            return Packet::Lease;
        }
    }
    if value["method"] == "NotifyStatus" {
        let presence = &value["params"]["presence"];
        if presence["errors"].as_array().is_some_and(|errors| !errors.is_empty())
            || presence["enable"] == false
            || presence.get("live_track").is_some_and(Value::is_null)
        {
            return Packet::Unavailable;
        }
    }
    parse_tracks(&value).map_or(Packet::Other, Packet::Sample)
}

fn parse_tracks(value: &Value) -> Option<Sample> {
    if value.get("method")?.as_str()? != "NotifyEvent" {
        return None;
    }
    let event = value.get("params")?.get("events")?.as_array()?.iter().rev().find(|event| {
        event["component"] == "presence" && matches!(event["event"].as_str(), Some("track" | "no_track"))
    })?;
    if event["event"] == "no_track" {
        return Some(Sample { known: true, ..Sample::default() });
    }
    let Some(objects) = event["object"].as_array() else { return Some(Sample::default()) };
    let tracks: Vec<_> = objects
        .iter()
        .take(10)
        .filter_map(|value| RadarTrack::deserialize(value).ok())
        .filter(RadarTrack::in_range)
        .collect();
    Some(Sample { known: objects.len() == tracks.len(), tracks, ..Sample::default() })
}

fn receiver(sensor: Sensor) -> watch::Receiver<Sample> {
    let key = match sensor {
        Sensor::Kitchen => "LARES_RADAR_KITCHEN_ADDR",
        Sensor::Lounge => "LARES_RADAR_LOUNGE_ADDR",
        Sensor::Bedroom => "LARES_RADAR_BEDROOM_ADDR",
    };
    let authority =
        env::var(key).ok().filter(|address| !address.is_empty()).unwrap_or_else(|| sensor.authority().to_owned());
    let (latest, updates) = watch::channel(Sample::default());
    tokio::spawn(run(authority, latest));
    updates
}

pub(super) fn subscribe() -> watch::Receiver<Frame> {
    let [mut kitchen, mut lounge, mut bedroom] = Sensor::ALL.map(receiver);
    let (latest, updates) = watch::channel(Frame::default());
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
            let frame = {
                let samples = [kitchen.borrow_and_update(), lounge.borrow_and_update(), bedroom.borrow_and_update()];
                let samples = samples.each_ref().map(|sample| &**sample);
                let (tracks, seen) = fuse_timed(samples.map(|sample| (sample.tracks.as_slice(), sample.seen)))
                    .into_iter()
                    .filter_map(|(track, seen)| Some((track, seen?)))
                    .unzip();
                Frame { tracks, seen, coverage: samples.map(Sample::coverage) }
            };
            latest.send_replace(frame);
        }
    });
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(message: &str) -> Option<Sample> {
        if let Packet::Sample(sample) = packet(message) { Some(sample) } else { None }
    }

    #[test]
    fn leases_require_acknowledgement_or_track_data() {
        assert!(matches!(packet(r#"{"id":1,"result":null}"#), Packet::Lease));
        assert!(matches!(packet(r#"{"id":1,"params":null}"#), Packet::Lease));
        assert!(matches!(packet(r#"{"id":1,"error":{"code":-103,"message":"unavailable"}}"#), Packet::Unavailable));
        assert!(matches!(
            packet(r#"{"method":"NotifyStatus","params":{"presence":{"live_track":null}}}"#),
            Packet::Unavailable
        ));
        assert!(matches!(
            packet(r#"{"method":"NotifyStatus","params":{"presence":{"errors":["driver"]}}}"#),
            Packet::Unavailable
        ));
        assert!(matches!(packet(r#"{"method":"NotifyStatus","params":{"sys":{"uptime":100}}}"#), Packet::Other));
    }

    #[test]
    fn explicit_empty_is_valid_only_with_a_current_lease() {
        let now = Instant::now();
        let event = r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"no_track"}]}}"#;
        let mut empty = sample(event).unwrap();
        empty.stamp(now, None);
        assert!(!empty.coverage().known(now));
        empty.renew_empty(now, now + LEASE_WATCHDOG);
        let renewed = now + RENEW;
        assert!(empty.coverage().known(renewed));
        empty.renew_empty(renewed, renewed + LEASE_WATCHDOG);
        let expired = renewed + LEASE_WATCHDOG;
        assert!(!empty.coverage().known(expired));
        empty.renew_empty(expired, expired + LEASE_WATCHDOG);
        assert!(!empty.coverage().known(expired), "a late ACK must not fabricate vacancy");
    }

    #[test]
    fn radar_events() {
        let message = r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"track","object":[{"id":3,"x":0.27,"y":5.04,"z":-0.09,"minz":0.70,"maxz":0.82}]}]}}"#;
        let parsed = sample(message).unwrap();
        assert!(parsed.known);
        let tracks = parsed.tracks;
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, 3);
        assert_eq!(tracks[0].y, 5.04);
        let [min, max] = tracks[0].height_bounds().unwrap();
        assert!((min - 0.70).abs() < 0.001 && (max - 0.82).abs() < 0.001);
        assert!(
            sample(
                r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"track","object":[]}]}}"#
            )
            .unwrap()
            .tracks
            .is_empty()
        );
        assert!(sample(r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"no_track","ts":1796491228.56}]}}"#)
            .unwrap()
            .tracks.is_empty());
        assert!(sample(r#"{"method":"NotifyStatus","params":{}}"#).is_none());
        assert!(sample("truncated").is_none());
    }
}
