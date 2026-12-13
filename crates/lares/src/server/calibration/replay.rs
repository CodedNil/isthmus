//! A recording stores what the radar actually reported, including explicit misses.
use super::{Fit, Model, SessionData, cell, room};
use crate::{
    floor_plan::RoomId,
    protocol::{
        calibration::{Label, Posture, ReplayMetrics},
        tracks::{RadarTrack, Sensor},
    },
    server::radar::{Observation, ReportState, tracker::Tracker},
};
use glam::{Vec2, vec2};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::time::Instant;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Report {
    pub(super) elapsed_ms: u32,
    pub(super) delay_ms: u16,
    pub(super) sensor: Sensor,
    pub(super) state: ReportState,
    pub(super) label: Label,
    pub(super) tracks: Vec<RadarTrack>,
}

impl Report {
    pub(super) fn new(report: &Observation, start: Instant, label: Label) -> Self {
        Self {
            elapsed_ms: report.seen.saturating_duration_since(start).as_millis() as u32,
            delay_ms: report.delay.as_millis() as u16,
            sensor: report.sensor,
            state: report.state,
            label,
            tracks: report.tracks.clone(),
        }
    }

    fn observe(&self, start: Instant) -> Observation {
        Observation {
            sensor: self.sensor,
            seen: start + Duration::from_millis(u64::from(self.elapsed_ms)),
            delay: Duration::from_millis(u64::from(self.delay_ms)),
            state: self.state,
            tracks: self.tracks.clone(),
        }
    }

    fn nearest(&self, fit: &Fit) -> Option<Vec2> {
        self.tracks
            .iter()
            .map(|track| fit.map(vec2(track.x, track.y)))
            .min_by(|a, b| a.distance_squared(self.label.position).total_cmp(&b.distance_squared(self.label.position)))
    }

    pub(super) fn hit(&self, fit: &Fit) -> Option<bool> {
        if self.state != ReportState::Complete {
            return None;
        }
        let distance = self.nearest(fit).map_or(f32::INFINITY, |position| position.distance(self.label.position));
        // An ambiguous return near the expected person isn't a useful label.
        if distance <= 0.85 {
            Some(true)
        } else if distance >= 1.35 {
            Some(false)
        } else {
            None
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Detectability(Vec<Vec<Patch>>);

#[derive(Clone)]
struct Patch {
    label: Label,
    room: RoomId,
    rate: f32,
    weight: f32,
}

impl Detectability {
    pub(super) fn train(sensor: Sensor, fit: &Fit, sessions: &[Arc<SessionData>], origin: Vec2) -> Self {
        let mut recordings = Vec::new();
        for session in sessions {
            let mut marks = BTreeMap::<_, (Label, u16, u16)>::new();
            for frame in session.replay.iter().filter(|frame| frame.sensor == sensor) {
                let (Some(hit), Some(region)) = (frame.hit(fit), room(frame.label.position, origin)) else { continue };
                let label = frame.label;
                let entry =
                    marks.entry((cell(label.position), label.posture as u8, region as u8)).or_insert((label, 0, 0));
                entry.0.position += (label.position - entry.0.position) / f32::from(entry.2 + 1);
                entry.1 += u16::from(hit);
                entry.2 += 1;
            }
            let patches: Vec<_> = marks
                .into_values()
                .filter_map(|(label, hits, total)| {
                    Some(Patch {
                        label,
                        room: room(label.position, origin)?,
                        rate: f32::from(hits) / f32::from(total),
                        weight: (f32::from(total) / 3.0).min(1.0),
                    })
                })
                .collect();
            if !patches.is_empty() {
                recordings.push(patches);
            }
        }
        Self(recordings)
    }

    pub(super) fn at(&self, position: Vec2, posture: Option<Posture>, origin: Vec2) -> Option<f32> {
        let region = room(position, origin)?;
        let mut hits = 0.0;
        let mut total = 0.0;
        let mut recency = 1.0;
        for patches in self.0.iter().rev() {
            let mut local_hits = 0.0;
            let mut local_total = 0.0;
            for patch in patches.iter().filter(|patch| patch.room == region) {
                let distance = patch.label.position.distance(position);
                if distance >= 1.20 {
                    continue;
                }
                let posture_weight =
                    if posture.is_none_or(|posture| posture == patch.label.posture) { 1.0 } else { 0.15 };
                let weight = (1.0 - distance / 1.20).powi(2) * posture_weight * patch.weight;
                local_hits += patch.rate * weight;
                local_total += weight;
            }
            // Nearby marks in a single recording are correlated evidence.
            hits += recency * local_hits / local_total.max(1.0);
            total += recency * local_total.min(1.0);
            if local_total >= 0.10 {
                recency = (recency * 0.88f32).max(0.20);
            }
        }
        (total >= 1.25).then(|| (0.65 + hits) / (1.3 + total))
    }
}

pub(super) struct Replay {
    pub(super) metrics: ReplayMetrics,
    pub(super) points: Vec<[Vec2; 3]>,
}

pub(super) fn run(reports: &[Report], model: &Model, before: Option<&Model>, origin: Vec2) -> Replay {
    let start = Instant::now();
    let mut tracker = Tracker::new(origin);
    let mut replay = Replay { metrics: ReplayMetrics::default(), points: Vec::new() };
    let mut error = 0.0;
    let mut last_check = None;
    for (index, recorded) in reports.iter().enumerate() {
        let current = recorded.observe(start);
        tracker.report(&current, model);

        // Evaluate once per time slice, after all near-simultaneous reports.
        if recorded.state != ReportState::Complete
            || reports.get(index + 1).is_some_and(|next| {
                next.state == ReportState::Complete && next.elapsed_ms.saturating_sub(recorded.elapsed_ms) <= 80
            })
            || last_check.is_some_and(|last| recorded.elapsed_ms - last < 450)
        {
            continue;
        }
        last_check = Some(recorded.elapsed_ms);
        let label = recorded.label.position;
        let frame = tracker.frame(current.seen, model);
        let region = room(label, origin);
        let nearest = frame
            .tracks
            .iter()
            .min_by(|a, b| a.position.distance_squared(label).total_cmp(&b.position.distance_squared(label)));
        if let Some(before) = before
            && let Some(track) = nearest
            && let Some(raw) = recorded.nearest(&before.fits[recorded.sensor as usize])
            && raw.distance(label) < 2.25
            && track.position.distance(label) < 2.25
        {
            replay.points.push([label, raw, track.position]);
        }
        if recorded.elapsed_ms < 900 {
            continue;
        }
        replay.metrics.frames += 1;
        let matched =
            nearest.filter(|track| track.position.distance(label) < 1.25 && room(track.position, origin) == region);
        if let Some(track) = matched {
            error += track.position.distance(label);
        } else {
            replay.metrics.missed += 1;
        }
        replay.metrics.wrong_room += u16::from(
            frame.tracks.iter().any(|track| room(track.position, origin).is_some_and(|actual| Some(actual) != region)),
        );
        replay.metrics.extra += u16::from(frame.tracks.len() > usize::from(matched.is_some()));
    }
    let matches = replay.metrics.frames - replay.metrics.missed;
    replay.metrics.error = error / f32::from(matches.max(1));
    replay
}
