//! Temporal inference over the radar reports already in the calibration journal.
use self::network::{Embedding, Network};
use super::{Model, Recording};
use crate::{
    floor_plan::RoomId,
    protocol::{
        calibration::{NeuralFrame, NeuralTrack, NeuralValidation, Person, Posture, Readiness},
        tracks::{RadarTrack, Sensor},
    },
    server::radar::{Coverage, Observation, ReportState},
};
use glam::{Vec2, Vec3, vec3};
pub(in crate::server) use network::Signature;
pub(in crate::server) use online::Learner;
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::{sync::watch, task::spawn_blocking, time::Instant};
use tracing::{info, warn};
pub(in crate::server) use trajectory::Forecast;

mod network;
mod online;
mod training;
mod trajectory;

const SECONDS: usize = 12;
const STEPS: usize = 16;
const INPUT: usize = 17;

#[derive(Clone, Copy)]
struct Sequence {
    steps: [[f32; INPUT]; STEPS],
    len: usize,
    sensor: Sensor,
}

impl Sequence {
    fn measurement(&self, back: usize) -> Option<Vec3> {
        let row = self.steps[self.len.checked_sub(back + 1)?];
        (row[6] > 0.0 && row[3] * SECONDS as f32 <= 2.0).then(|| vec3(row[7] * 6., row[8] * 6., row[9] * 3.))
    }
}

#[derive(Clone)]
struct Rest {
    sensor: Sensor,
    center: Vec3,
    person: Person,
}

pub(in crate::server) const QUERY_INTERVAL: Duration = Duration::from_millis(100);
const QUERY_STEPS: u32 = 9;
pub(in crate::server) const QUERY_AGE: Duration = QUERY_INTERVAL.saturating_mul(QUERY_STEPS);
pub(in crate::server) const RECENT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(in crate::server) struct History {
    reports: [VecDeque<Observation>; 3],
}

#[derive(Clone, Copy)]
struct Candidate<'history> {
    sensor: Sensor,
    seen: Instant,
    fresh: bool,
    track: &'history RadarTrack,
}

struct Example {
    input: Sequence,
    target: Option<Person>,
    weight: f32,
}

#[derive(Clone)]
pub(in crate::server) struct Snapshot {
    decoder: Option<Arc<trajectory::Decoder>>,
    rests: Vec<Rest>,
    pub(super) held_out: Vec<Arc<Recording>>,
    network: Network,
    validation: Option<NeuralValidation>,
    trained: [bool; 3],
    moving: [bool; 3],
}

#[derive(Clone)]
pub(in crate::server) struct Estimate {
    pub sensor: Sensor,
    pub id: u32,
    pub seen: Instant,
    pub fresh: bool,
    elapsed: f32,
    pub height: Option<Vec2>,
    pub track: NeuralTrack,
    pub rest: Option<Person>,
    pub stationary: bool,
    pub state: Embedding,
}

impl Snapshot {
    fn resting(&self, input: &Sequence, track: &NeuralTrack) -> Option<Person> {
        let now = input.measurement(0)?;
        let previous = input.measurement(1)?;
        if now.distance(previous) > 0.42 {
            return None;
        }
        let mut nearby = self.rests.iter().filter(|r| {
            r.sensor == input.sensor && now.distance(r.center) < 0.42 && previous.distance(r.center) < 0.42
        });
        let first = nearby.next()?.person;
        if nearby.any(|r| {
            r.person.label.position.distance(first.label.position) > 0.3
                || r.person.label.posture != first.label.posture
        }) {
            return None;
        }
        (track.position.distance(first.label.position) < 1.0
            && track.posture[first.label.posture as usize].is_some_and(|p| p >= 0.45))
        .then_some(first)
    }

    pub(super) const fn validation(&self) -> Option<NeuralValidation> {
        self.validation
    }

    pub(in crate::server) fn untrained(&self) -> [bool; 3] {
        self.trained.map(|trained| !trained)
    }

    const fn horizon(&self) -> Duration {
        if self.decoder.is_some() { RECENT } else { QUERY_AGE }
    }

    pub(in crate::server) fn advance_time(&self, estimate: &mut Estimate, now: Instant) -> bool {
        let age = now.saturating_duration_since(estimate.seen);
        if self.moving[estimate.sensor as usize] {
            estimate.elapsed = age.min(self.horizon()).as_secs_f32();
        }
        age <= RECENT
    }

    pub(in crate::server) fn next_query(&self, history: &History, now: Instant, tracking: bool) -> Option<Instant> {
        if !tracking {
            return None;
        }
        let next = now + QUERY_INTERVAL;
        Sensor::ALL
            .into_iter()
            .filter(|&sensor| self.moving[sensor as usize])
            .filter_map(|sensor| history.reports[sensor as usize].back())
            .filter(|report| !report.tracks.is_empty())
            .map(|report| report.seen + self.horizon())
            .any(|until| next <= until)
            .then_some(next)
    }

    pub(in crate::server) fn estimates(&self, history: &History, now: Instant) -> Vec<Estimate> {
        let mut candidates: Vec<_> = Sensor::ALL
            .into_iter()
            .filter(|&sensor| self.trained[sensor as usize])
            .flat_map(|sensor| {
                history.candidates(sensor, now).map(move |candidate| {
                    let elapsed = if self.moving[sensor as usize] {
                        now.saturating_duration_since(candidate.seen).min(self.horizon())
                    } else {
                        Duration::ZERO
                    };
                    let input = history.input(&candidate);
                    let (track, state) = self.network.predict(&input);
                    Estimate {
                        rest: self.resting(&input, &track),
                        stationary: input
                            .measurement(0)
                            .zip(input.measurement(1))
                            .is_some_and(|(a, b)| a.distance(b) < 0.25),
                        sensor,
                        id: candidate.track.id,
                        seen: candidate.seen,
                        fresh: candidate.fresh,
                        elapsed: elapsed.as_secs_f32(),
                        height: candidate.track.height_bounds(),
                        track,
                        state,
                    }
                })
            })
            // A predicted reflection must not acquire a person ID or influence fusion.
            .collect();
        if let Some(decoder) = &self.decoder
            && candidates.len() > 1
        {
            let signatures: Vec<_> = candidates.iter().map(Estimate::signature).collect();
            candidates.retain(|a| {
                !signatures
                    .iter()
                    .any(|b| b.sensor == a.sensor && b.id != a.id && decoder.reflection(&a.signature(), b))
            });
        }
        candidates.retain(|e| e.track.presence.is_none_or(|p| p >= 0.5));
        candidates
    }

    pub(in crate::server) fn association(&self, previous: Signature, current: Signature) -> f32 {
        self.network.association(previous, current)
    }

    pub(in crate::server) fn fuse(&self, sources: &[Signature]) -> (NeuralTrack, Signature) {
        self.network.fuse(sources)
    }

    pub(in crate::server) fn trajectory(&self, sources: &[Signature]) -> Option<Forecast> {
        self.decoder.as_ref().map(|d| d.predict(&self.network, sources))
    }

    pub(super) fn preview(&self, recording: &Recording) -> NeuralFrame {
        let run = recording.timeline(RoomId::plan_origin());
        let mut history = History::default();
        let mut tracks = Vec::new();
        let stride = run.observations.len().div_ceil(16).max(1);
        for (index, report) in run.observations.iter().enumerate() {
            history.record(report);
            if index % stride == 0 {
                tracks.extend(
                    self.estimates(&history, report.seen)
                        .into_iter()
                        .filter(|estimate| estimate.fresh)
                        .map(|estimate| estimate.track),
                );
            }
        }
        NeuralFrame { tracks, validation: self.validation }
    }
}

impl History {
    pub(in crate::server) fn online(&self, sensor: Sensor) -> bool {
        self.reports[sensor as usize].back().is_some_and(|report| report.state != ReportState::Offline)
    }

    pub(in crate::server) fn record(&mut self, report: &Observation) -> bool {
        let rows = &mut self.reports[report.sensor as usize];
        if rows.back().is_some_and(|previous| previous.seen >= report.seen) {
            return false;
        }
        while rows.front().is_some_and(|first| {
            rows.len() >= STEPS
                || report.seen.saturating_duration_since(first.seen) >= Duration::from_secs(SECONDS as u64)
        }) {
            rows.pop_front();
        }
        rows.push_back(report.clone());
        true
    }

    pub(in crate::server) fn sample_empty(&mut self, coverage: [Coverage; 3], now: Instant) {
        for (sensor, state) in Sensor::ALL.into_iter().zip(coverage) {
            if matches!(state, Coverage::Empty(until) if now < until)
                && self.reports[sensor as usize]
                    .back()
                    .is_none_or(|report| now.saturating_duration_since(report.seen) >= Duration::from_millis(950))
            {
                self.record(&Observation {
                    sensor,
                    seen: now,
                    delay: Duration::ZERO,
                    state: ReportState::Complete,
                    event: None,
                    tracks: Vec::new(),
                });
            }
        }
    }

    fn candidates(&self, sensor: Sensor, now: Instant) -> impl Iterator<Item = Candidate<'_>> {
        let reports = &self.reports[sensor as usize];
        let latest = reports.back().map(|report| report.seen);
        reports
            .iter()
            .rev()
            .take_while(move |report| {
                report.state != ReportState::Offline && now.saturating_duration_since(report.seen) <= RECENT
            })
            .find(|report| !report.tracks.is_empty())
            .into_iter()
            .flat_map(move |report| {
                report.tracks.iter().map(move |track| Candidate {
                    sensor,
                    seen: report.seen,
                    fresh: latest == Some(report.seen),
                    track,
                })
            })
    }

    fn input(&self, candidate: &Candidate<'_>) -> Sequence {
        let now = candidate.seen;
        let reports = &self.reports[candidate.sensor as usize];
        let recent = reports
            .iter()
            .rev()
            .filter(|report| {
                now.checked_duration_since(report.seen).is_some_and(|age| age <= Duration::from_secs(SECONDS as u64))
            })
            .take_while(|report| report.state != ReportState::Offline)
            .take(STEPS);
        let mut steps = [[0.0; INPUT]; STEPS];
        let mut len = 0;
        for (row, report) in steps.iter_mut().zip(recent) {
            let elapsed = now.saturating_duration_since(report.seen);
            row[0] = f32::from(report.state == ReportState::Complete);
            row[1] = f32::from(report.state == ReportState::Offline);
            row[2] = f32::from(report.state == ReportState::Partial);
            row[3] = (elapsed + report.delay).as_secs_f32() / SECONDS as f32;
            row[4] = report.tracks.len() as f32 / 10.0;
            row[5] = f32::from(report.seen == candidate.seen);
            if let Some(track) = report.tracks.iter().find(|track| track.id == candidate.track.id) {
                let height = track.height_bounds();
                row[6] = 1.0;
                row[7] = (track.x / 6.0).clamp(-2.0, 2.0);
                row[8] = (track.y / 6.0).clamp(-2.0, 2.0);
                row[9] = (track.z / 3.0).clamp(-1.0, 1.0);
                row[10] = height.map_or(0.0, |bounds| bounds.x / 3.0);
                row[11] = height.map_or(0.0, |bounds| bounds.y / 3.0);
                row[12] = f32::from(height.is_some());
            }
            len += 1;
        }
        steps[..len].reverse();
        // Supply relative motion as well as absolute coordinates. A missing
        // report breaks the pair so reacquisition cannot masquerade as a jump.
        for i in 1..len {
            let previous = steps[i - 1];
            let row = &mut steps[i];
            if previous[6] > 0. && row[6] > 0. {
                row[13] = 1.;
                row[14] = (row[7] - previous[7]) * 3.;
                row[15] = (row[8] - previous[8]) * 3.;
                row[16] = row[9] - previous[9];
            }
        }
        Sequence { steps, len, sensor: candidate.sensor }
    }
}

pub(super) fn fit(model: &Model) -> Option<Snapshot> {
    training::fit(&model.recordings).0
}

impl Estimate {
    pub(in crate::server) const fn signature(&self) -> Signature {
        Signature {
            sensor: self.sensor,
            id: self.id,
            seen: self.seen,
            position: self.track.position,
            height: self.height,
            state: self.state,
            elapsed: self.elapsed,
            uncertainty: self.track.uncertainty,
        }
    }
}

#[derive(Clone, Default)]
pub(in crate::server) struct TrainingState {
    pub model: Option<Arc<Snapshot>>,
    pub readiness: Readiness,
}

pub(in crate::server) fn subscribe(mut source: watch::Receiver<Model>) -> watch::Receiver<TrainingState> {
    let (latest, receiver) = watch::channel(TrainingState::default());
    tokio::spawn(async move {
        source.mark_changed();
        loop {
            tokio::select! {
                update = source.changed() => if update.is_err() { break },
                () = latest.closed() => break,
            }
            let model = source.borrow_and_update().clone();
            match spawn_blocking(move || training::fit(&model.recordings)).await {
                Ok((candidate, readiness)) if !source.has_changed().unwrap_or(true) => {
                    if let Some(candidate) = &candidate {
                        info!(validation = ?candidate.validation, "Lares neural presence model trained");
                    }
                    drop(latest.send_replace(TrainingState { model: candidate.map(Arc::new), readiness }));
                }
                Ok(_) => {}
                Err(error) => warn!(%error, "Lares neural training failed"),
            }
        }
    });
    receiver
}
