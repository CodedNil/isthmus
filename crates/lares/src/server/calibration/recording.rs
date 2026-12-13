//! Persist raw radar events and labelled people on one clock.
use crate::{
    protocol::{
        calibration::{Label, Marks, PEOPLE, Person, Posture},
        tracks::Sensor,
    },
    server::radar::{Coverage, Observation, ReportState, decode_event},
};
use glam::Vec2;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{array, sync::Arc, time::Duration};
use tokio::time::Instant;

pub(super) struct Run {
    pub(super) until: Instant,
    pub(super) labels: Vec<(Instant, Marks)>,
    pub(super) observations: Vec<Observation>,
    pub(super) last: [Option<Instant>; 3],
    pub(super) origin: Vec2,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Recording {
    duration_ms: u32,
    marks: Vec<RecordedMarks>,
    observations: Vec<RecordedObservation>,
}

// Disk records have named fields and no dependency on model, feature, or wire layout.
#[derive(Deserialize, Serialize)]
struct RecordedMarks {
    elapsed_ms: u32,
    people: Vec<RecordedPerson>,
}

#[derive(Deserialize, Serialize)]
struct RecordedPerson {
    slot: usize,
    position: Vec2,
    posture: Posture,
    #[serde(skip_serializing_if = "Option::is_none")]
    facing: Option<Vec2>,
}

#[derive(Deserialize, Serialize)]
struct RecordedObservation {
    elapsed_ms: u32,
    delay_ms: u16,
    sensor: Sensor,
    #[serde(flatten)]
    capture: Capture,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Capture {
    Shelly { event: Value },
    EmptyLease,
    Offline,
}

impl Recording {
    pub(super) fn timeline(&self, origin: Vec2) -> Run {
        let start = Instant::now();
        let elapsed = |ms| start + Duration::from_millis(u64::from(ms));
        let mut run = Run {
            until: elapsed(self.duration_ms),
            labels: self
                .marks
                .iter()
                .map(|mark| {
                    let mut people = Marks::default();
                    for person in &mark.people {
                        if let Some(slot) = people.get_mut(person.slot) {
                            *slot = Some(Person {
                                label: Label { position: person.position, posture: person.posture },
                                facing: person.facing,
                            });
                        }
                    }
                    (elapsed(mark.elapsed_ms), people)
                })
                .collect(),
            observations: self
                .observations
                .iter()
                .map(|report| {
                    let (tracks, state) = match &report.capture {
                        Capture::Shelly { event } => decode_event(event),
                        Capture::EmptyLease => (Vec::new(), ReportState::Complete),
                        Capture::Offline => (Vec::new(), ReportState::Offline),
                    };
                    Observation {
                        sensor: report.sensor,
                        seen: elapsed(report.elapsed_ms),
                        delay: Duration::from_millis(u64::from(report.delay_ms)),
                        state,
                        event: None,
                        tracks,
                    }
                })
                .collect(),
            last: [None; 3],
            origin,
        };
        run.observations.sort_by_key(|report| report.seen);
        run
    }
}

impl Run {
    pub(super) fn finish(self) -> Recording {
        let start = self.labels[0].0;
        let elapsed = |at: Instant| at.saturating_duration_since(start).as_millis() as u32;
        Recording {
            duration_ms: elapsed(
                Instant::now().min(self.until).max(self.observations.last().map_or(start, |report| report.seen)),
            ),
            marks: self
                .labels
                .into_iter()
                .map(|(at, marks)| RecordedMarks {
                    elapsed_ms: elapsed(at),
                    people: marks
                        .into_iter()
                        .enumerate()
                        .filter_map(|(slot, mark)| {
                            let mark = mark?;
                            Some(RecordedPerson {
                                slot,
                                position: mark.label.position,
                                posture: mark.label.posture,
                                facing: mark.facing,
                            })
                        })
                        .collect(),
                })
                .collect(),
            observations: self
                .observations
                .into_iter()
                .map(|report| RecordedObservation {
                    elapsed_ms: elapsed(report.seen),
                    delay_ms: report.delay.as_millis() as u16,
                    sensor: report.sensor,
                    capture: report.event.map_or_else(
                        || match report.state {
                            ReportState::Offline => Capture::Offline,
                            ReportState::Complete | ReportState::Partial => Capture::EmptyLease,
                        },
                        |event| Capture::Shelly { event: Arc::unwrap_or_clone(event) },
                    ),
                })
                .collect(),
        }
    }

    pub(super) fn sample(&mut self, observations: &[Observation]) {
        for reading in observations {
            let last = &mut self.last[reading.sensor as usize];
            if last.is_some_and(|seen| seen >= reading.seen)
                || reading.seen < self.labels[0].0
                || reading.seen > self.until
            {
                continue;
            }
            *last = Some(reading.seen);
            if self.observations.len() < 1800 {
                self.observations.push(reading.clone());
            }
        }
    }

    pub(super) fn sample_empty(&mut self, coverage: [Coverage; 3], now: Instant) {
        for (sensor, state) in Sensor::ALL.into_iter().zip(coverage) {
            // Shelly can leave an explicitly empty state in force between events.
            // Sample only that live lease, at its reported one-second cadence.
            if matches!(state, Coverage::Empty(until) if now < until)
                && self.last[sensor as usize]
                    .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(950))
            {
                self.sample(&[Observation {
                    sensor,
                    seen: now,
                    tracks: Vec::new(),
                    delay: Duration::ZERO,
                    state: ReportState::Complete,
                    event: None,
                }]);
            }
        }
    }

    pub(super) fn marks_at(&self, at: Instant) -> Marks {
        let Some(index) = self.labels.partition_point(|(seen, _)| *seen <= at).checked_sub(1) else {
            return [None; PEOPLE];
        };
        array::from_fn(|slot| self.person_at(index, slot, at))
    }

    fn person_at(&self, index: usize, slot: usize, at: Instant) -> Option<Person> {
        let (start, marks) = self.labels[index];
        let mut person = marks[slot]?;
        if let Some(&(end, following)) = self.labels.get(index + 1)
            && let Some(next) = following[slot]
            && person.label.posture == next.label.posture
            && end > start
            && end.duration_since(start) < Duration::from_millis(500)
        {
            let t = at.duration_since(start).as_secs_f32() / end.duration_since(start).as_secs_f32();
            person.label.position = person.label.position.lerp(next.label.position, t);
        }
        Some(person)
    }

    pub(super) fn has_reports(&self) -> bool {
        let occupied = self.labels.iter().any(|(_, marks)| marks.iter().any(Option::is_some));
        // Simultaneous views of one instant aren't repeated evidence.
        let mut last = None;
        let mut samples = 0;
        for report in &self.observations {
            if report.state != ReportState::Complete
                || (occupied
                    && (report.tracks.is_empty()
                        || !self.marks_at(report.seen - report.delay).iter().any(Option::is_some)))
            {
                continue;
            }
            if last.is_none_or(|at| report.seen.saturating_duration_since(at) >= Duration::from_millis(400)) {
                last = Some(report.seen);
                samples += 1;
                if samples == 3 {
                    return true;
                }
            }
        }
        false
    }
}
