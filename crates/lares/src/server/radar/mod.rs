//! The local Shelly live tracking stream.
pub(super) use self::identity::Identities;
use super::calibration::{Model, neural};
use crate::protocol::{
    calibration::Readiness,
    socket::Socket,
    tracks::{Detection, RadarTrack, Sensor, Track},
};
use glam::Vec2;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{env, process, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, interval, interval_at, sleep, sleep_until, timeout},
};

mod identity;

pub(super) const STALE: Duration = Duration::from_secs(5);
// The Shelly lease is 60 s; renew at 40 s and stop trusting it before it can lapse.
// Offset live tracking requests so radars with overlapping views can report between each other's updates.
const SENSOR_PHASE: Duration = Duration::from_millis(333);
const RENEW: Duration = Duration::from_secs(40);
const LEASE_WATCHDOG: Duration = Duration::from_secs(50);

/// Clear data on disconnect, never report a departed person from a lost radar.
#[derive(Default)]
struct Sample {
    event: Option<Arc<Value>>,
    tracks: Vec<RadarTrack>,
    seen: Option<Instant>,
    known: bool,
    empty_until: Option<Instant>,
    delay: Duration,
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

#[derive(Default)]
pub(super) struct Frame {
    pub(super) tracks: Vec<Track>,
    pub(super) timed_report: Option<(Sensor, Instant)>,
    pub(super) people: Vec<TrackedPresence>,
    pub(super) coverage: [Coverage; 3],
    pub(super) observations: Vec<Observation>,
    pub(super) held: Vec<(Instant, Vec2)>,
    pub(super) untrained: [bool; 3],
    pub(super) readiness: Readiness,
    pub(super) predictor: Option<Arc<neural::Snapshot>>,
}

#[derive(Debug)]
pub(super) struct TrackedPresence {
    pub(super) seen: Instant,
    pub(super) detection: Detection,
    pub(super) previous: Option<Vec2>,
    pub(super) estimate: Option<(Vec2, f32)>,
}

#[derive(Clone, Debug)]
pub(super) struct Observation {
    pub(super) sensor: Sensor,
    pub(super) seen: Instant,
    pub(super) tracks: Vec<RadarTrack>,
    pub(super) delay: Duration,
    pub(super) state: ReportState,
    pub(super) event: Option<Arc<Value>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum ReportState {
    Complete,
    Partial,
    Offline,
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
    let mut renew = interval_at(Instant::now() + SENSOR_PHASE * index as u32, RENEW);
    let timing = env::var_os("LARES_PRESENCE_TIMING").is_some();
    let mut last_report: Option<Instant> = None;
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
                if timing {
                    let gap_ms = last_report.replace(seen).map(|previous| seen.duration_since(previous).as_millis());
                    tracing::info!(
                        sensor = ?Sensor::ALL[index], ?gap_ms, sensor_age_ms = sample.delay.as_millis(),
                        points = sample.tracks.len(), "Radar report received"
                    );
                }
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
        if value.get("method").is_none() && value.get("result").is_some_and(Value::is_null) {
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
    let (tracks, state) = decode_event(event);
    let delay = event["ts"].as_f64().map_or(Duration::ZERO, |time| {
        let age = Timestamp::now().as_millisecond() as f64 / 1000.0 - time;
        Duration::from_secs_f64(if (0.0..=0.5).contains(&age) { age } else { 0.0 })
    });
    Some(Sample {
        event: Some(Arc::new(event.clone())),
        known: state == ReportState::Complete,
        tracks,
        delay,
        ..Sample::default()
    })
}

const MAX_OBJECTS: usize = 10;

pub(super) fn decode_event(event: &Value) -> (Vec<RadarTrack>, ReportState) {
    if event["event"] == "no_track" {
        return (Vec::new(), ReportState::Complete);
    }
    let Some(objects) = event["object"].as_array() else { return (Vec::new(), ReportState::Partial) };
    let tracks: Vec<_> = objects
        .iter()
        .take(MAX_OBJECTS)
        .filter_map(|value| RadarTrack::deserialize(value).ok())
        .filter(RadarTrack::in_range)
        .collect();
    let state = if objects.len() == tracks.len() { ReportState::Complete } else { ReportState::Partial };
    (tracks, state)
}

#[cfg(test)]
pub(super) fn test_event(tracks: &[RadarTrack]) -> Arc<Value> {
    Arc::new(json!({ "component": "presence", "event": "track", "object": tracks }))
}

pub(super) fn subscribe(calibration: watch::Receiver<Model>) -> watch::Receiver<Frame> {
    let mut predictor = neural::subscribe(calibration);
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
        let mut identities = Identities::default();
        let mut history = neural::History::default();
        let mut learner = neural::Learner::default();
        let mut query: Option<Instant> = None;
        let timing = env::var_os("LARES_PRESENCE_TIMING").is_some();
        loop {
            let report = tokio::select! {
                biased;
                result = changes.changed() => { if result.is_err() { break } true }
                result = predictor.changed() => { if result.is_err() { break } true }
                () = latest.closed() => break,
                () = sleep_until(query.unwrap_or_else(Instant::now)), if query.is_some() => false,
            };
            if !report {
                let now = Instant::now();
                let snapshot = latest.borrow().predictor.clone();
                query = None;
                if let Some(snapshot) = snapshot {
                    let mut update = Frame::default();
                    identities.refresh(&snapshot, now, &mut update);
                    query = snapshot.next_query(&history, now, !update.people.is_empty());
                    latest.send_modify(|frame| {
                        frame.tracks = update.tracks;
                        frame.people = update.people;
                        frame.timed_report = None;
                    });
                }
                continue;
            }
            let neural::TrainingState { model: predictor, readiness } = predictor.borrow_and_update().clone();
            let predictor = learner.current(predictor).await;
            let samples = changes.borrow_and_update();
            let coverage = samples.each_ref().map(Sample::coverage);
            let mut observations = Vec::new();
            for (sensor, sample) in Sensor::ALL.into_iter().zip(samples.iter()) {
                if let Some(seen) = sample.seen {
                    observations.push(Observation {
                        sensor,
                        seen,
                        delay: sample.delay,
                        state: if sample.known { ReportState::Complete } else { ReportState::Partial },
                        event: sample.event.clone(),
                        tracks: sample.tracks.clone(),
                    });
                } else if history.online(sensor) {
                    observations.push(Observation {
                        sensor,
                        seen: Instant::now(),
                        delay: Duration::ZERO,
                        state: ReportState::Offline,
                        event: None,
                        tracks: Vec::new(),
                    });
                }
            }
            drop(samples);
            observations.sort_unstable_by_key(|report| report.seen);
            let mut timed_report = None;
            for report in &observations {
                if history.record(report) && timing && report.event.is_some() {
                    timed_report = Some((report.sensor, report.seen));
                }
            }
            let now = Instant::now();
            history.sample_empty(coverage, now);
            let untrained = predictor.as_ref().map_or([true; 3], |snapshot| snapshot.untrained());
            let mut frame = Frame { timed_report, coverage, observations, untrained, readiness, ..Frame::default() };
            if let Some(snapshot) = &predictor {
                let estimates = snapshot.estimates(&history, now);
                identities.publish(snapshot, estimates, now, &mut frame);
                learner.observe(&history, now, matches!(&frame.tracks[..], [track] if !track.provisional));
            }
            query =
                predictor.as_ref().and_then(|snapshot| snapshot.next_query(&history, now, !frame.people.is_empty()));
            frame.predictor = predictor;
            latest.send_replace(frame);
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
        assert!(matches!(packet(r#"{"id":1,"params":null}"#), Packet::Other));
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
        assert_eq!(
            sample(
                r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"track","object":[]}]}}"#
            )
            .unwrap()
            .tracks,
            []
        );
        assert_eq!(sample(r#"{"method":"NotifyEvent","params":{"events":[{"component":"presence","event":"no_track","ts":1796491228.56}]}}"#)
            .unwrap()
            .tracks, []);
        assert!(sample(r#"{"method":"NotifyStatus","params":{}}"#).is_none());
        assert!(sample("truncated").is_none());
    }
}
