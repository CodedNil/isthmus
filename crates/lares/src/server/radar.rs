//! The local Shelly live tracking stream.
use crate::protocol::{
    socket::Socket,
    tracks::{Detection, RadarTrack, Track, fuse},
};
use jiff::Timestamp;
use serde::Deserialize as _;
use serde_json::{Value, json};
use std::{env, process, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, interval, sleep, timeout},
};

pub(super) const STALE: Duration = Duration::from_secs(5);
// The Shelly lease is 60 s; renew at 40 s and stop trusting it before it can lapse.
const RENEW: Duration = Duration::from_secs(40);
const LEASE_WATCHDOG: Duration = Duration::from_secs(50);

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
        self.empty_until = leased_until.filter(|&until| self.known && self.tracks.is_empty() && until > now);
    }

    fn renew_empty(&mut self, now: Instant, until: Instant) -> bool {
        if !self.known || !self.tracks.is_empty() {
            return false;
        }
        // A delayed ACK after coverage expired cannot fabricate new vacancy.
        let deadline = self.empty_until.or_else(|| self.seen.map(|seen| seen + STALE));
        if deadline.is_some_and(|deadline| now < deadline) {
            self.empty_until = Some(until);
        } else {
            *self = Self::default();
        }
        true
    }

    fn coverage(&self) -> Coverage {
        match (self.known, self.seen, self.tracks.is_empty()) {
            (true, Some(seen), false) => Coverage::Tracking(seen),
            (true, Some(_), true) => self.empty_until.map_or(Coverage::Unknown, Coverage::Empty),
            _ => Coverage::Unknown,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Frame {
    pub(super) tracks: Vec<Track>,
    pub(super) seen: Vec<(Instant, Detection)>,
    pub(super) coverage: [Coverage; 3],
}

type Samples = watch::Sender<[Sample; 3]>;

async fn run(authority: String, index: usize, latest: Samples) {
    while !latest.is_closed() {
        tokio::select! {
            () = latest.closed() => break,
            _ = stream(&authority, index, &latest) => latest.send_modify(|samples| samples[index] = Sample::default()),
        }
        sleep(Duration::from_secs(3)).await;
    }
}

async fn stream(authority: &str, index: usize, latest: &Samples) -> Option<()> {
    let url = format!("ws://{authority}/rpc");
    let mut socket = timeout(Duration::from_secs(4), Socket::connect(&url, None)).await.ok()?.ok()?;
    // Shelly sends notifications to only one socket for a given RPC source name.
    let source = format!("lares-{}-{}", process::id(), Timestamp::now().as_nanosecond());
    let mut renew = interval(RENEW);
    let mut watchdog = interval(Duration::from_secs(1));
    let mut last_evidence = Instant::now();
    let mut requested_at = last_evidence;
    let mut leased_until = None;
    loop {
        let text = tokio::select! {
            _ = renew.tick() => {
                requested_at = Instant::now();
                socket.json(&json!({"id": 1, "src": source, "method": "Presence.LiveTrack"})).await.ok()?;
                continue;
            }
            _ = watchdog.tick() => {
                if last_evidence.elapsed() >= LEASE_WATCHDOG {
                    return None;
                }
                latest.send_if_modified(|samples| {
                    let sample = &mut samples[index];
                    let stale = !sample.tracks.is_empty() && sample.seen.is_some_and(|seen| seen.elapsed() >= STALE);
                    if stale {
                        *sample = Sample::default();
                    }
                    stale
                });
                continue;
            }
            text = socket.next() => text.ok()??,
        };
        let seen = Instant::now();
        match packet(&text) {
            Packet::Lease => {
                let until = requested_at + LEASE_WATCHDOG;
                if until <= seen {
                    return None;
                }
                last_evidence = seen;
                leased_until = Some(until);
                latest.send_if_modified(|samples| samples[index].renew_empty(seen, until));
            }
            Packet::Unavailable => return None,
            Packet::Sample(mut sample) => {
                if sample.known || !sample.tracks.is_empty() {
                    last_evidence = seen;
                }
                sample.stamp(seen, leased_until);
                latest.send_modify(move |samples| samples[index] = sample);
            }
            Packet::Other => {}
        }
    }
}

enum Packet {
    Lease,
    Unavailable,
    Sample(Sample),
    Other,
}

fn packet(text: impl AsRef<[u8]>) -> Packet {
    let Ok(value) = serde_json::from_slice::<Value>(text.as_ref()) else { return Packet::Other };
    // An RPC acknowledgement on its own says nothing about occupancy.
    if value["id"] == 1 {
        if value.get("error").is_some() {
            return Packet::Unavailable;
        }
        if value.get("method").is_none() && (value.get("result").is_some() || value.get("params").is_some()) {
            return Packet::Lease;
        }
    }
    match value["method"].as_str() {
        Some("NotifyEvent") => parse_tracks(&value["params"]["events"]).map_or(Packet::Other, Packet::Sample),
        Some("NotifyStatus") if unavailable(&value["params"]["presence"]) => Packet::Unavailable,
        _ => Packet::Other,
    }
}

fn unavailable(presence: &Value) -> bool {
    presence["errors"].as_array().is_some_and(|errors| !errors.is_empty())
        || presence["enable"] == false
        || presence.get("live_track").is_some_and(Value::is_null)
}

fn parse_tracks(events: &Value) -> Option<Sample> {
    let event = events.as_array()?.iter().rfind(|event| {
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

pub(super) fn subscribe() -> watch::Receiver<Frame> {
    let (samples, mut changes) = watch::channel(Default::default());
    // In `Sensor` order.
    for (index, (key, default)) in [
        ("LARES_RADAR_KITCHEN_ADDR", "192.168.0.133:80"),
        ("LARES_RADAR_LOUNGE_ADDR", "192.168.0.145:80"),
        ("LARES_RADAR_BEDROOM_ADDR", "192.168.0.234:80"),
    ]
    .into_iter()
    .enumerate()
    {
        let authority = env::var(key).ok().filter(|address| !address.is_empty()).unwrap_or_else(|| default.into());
        tokio::spawn(run(authority, index, samples.clone()));
    }
    drop(samples);
    let (latest, updates) = watch::channel(Frame::default());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                result = changes.changed() => if result.is_err() { break },
                () = latest.closed() => break,
            }
            // Coalesce near-simultaneous radar frames into one animation update.
            sleep(Duration::from_millis(50)).await;
            let samples = changes.borrow_and_update();
            let (tracks, seen) = fuse(samples.each_ref().map(|sample| (sample.tracks.as_slice(), sample.seen)))
                .into_iter()
                .filter_map(|(track, (seen, detection))| Some((track, (seen?, detection))))
                .unzip();
            latest.send_replace(Frame { tracks, seen, coverage: samples.each_ref().map(Sample::coverage) });
        }
    });
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec2;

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
        assert!(tracks[0].height_bounds().unwrap().abs_diff_eq(Vec2::new(0.70, 0.82), 0.001));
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
