//! The same presence tracker runs on live reports and labelled recordings.
use super::{
    Confirmation, Frame, Observation, ReportState, STALE,
    filter::{Motion, REACQUIRE_SECONDS},
};
use crate::{
    floor_plan::RoomId,
    protocol::{
        calibration::Posture,
        tracks::{Detection, Sensor, Track},
    },
    server::calibration::Model,
};
use glam::{Vec2, vec2};
use std::time::Duration;
use tokio::time::Instant;

// Bounded log-odds. With no learned clutter, two independent reports confirm a track.
const PRESENT: f32 = 0.4;
const HOLD: f32 = -0.4;
const MAX_SCORE: f32 = 4.0;
const MIN_INTERVAL: Duration = Duration::from_millis(120);
const JOIN_WINDOW: Duration = Duration::from_millis(300);

pub(in crate::server) struct Tracker {
    people: Vec<Person>,
    latest: [Option<Instant>; 3],
    complete: [bool; 3],
    next_id: u32,
    origin: Vec2,
}

#[derive(Clone, Copy)]
struct Support {
    id: u32,
    seen: Instant,
    delay: Duration,
}

struct Person {
    track: Track,
    motion: Motion,
    last: (Sensor, Instant),
    support: [Option<Support>; 3],
    score: f32,
}

impl Tracker {
    pub(in crate::server) const fn new(origin: Vec2) -> Self {
        Self { people: Vec::new(), latest: [None; 3], complete: [false; 3], next_id: 0, origin }
    }

    pub(super) const fn online(&self, sensor: Sensor) -> bool {
        self.latest[sensor as usize].is_some()
    }

    pub(super) fn reset_calibration(&mut self) {
        self.people.clear();
        self.latest.fill(None);
        self.complete.fill(false);
    }

    pub(in crate::server) fn report(&mut self, report: &Observation, model: &Model) {
        let Observation { sensor, seen, delay, state, tracks } = report;
        let (sensor, seen, delay) = (*sensor, *seen, *delay);
        let index = sensor as usize;
        if self.latest[index].is_some_and(|last| last >= seen) {
            return;
        }
        if *state == ReportState::Offline {
            self.latest[index] = None;
            self.complete[index] = false;
            for person in &mut self.people {
                person.support[index] = None;
            }
            return;
        }
        let previous = self.latest[index].replace(seen);
        let complete = *state == ReportState::Complete;
        self.complete[index] = complete;
        self.people.retain(|person| seen.saturating_duration_since(person.last.1) < STALE * 2);

        let incoming: Vec<_> = tracks
            .iter()
            .map(|track| {
                let raw = vec2(track.x, track.y);
                (track, raw, model.map(sensor, raw), model.noise(sensor, raw))
            })
            .collect();

        // Position comes first. A firmware ID is a tie-breaker and can recover a
        // large discontinuity only through Motion's two-report outlier check.
        let mut pairs = Vec::new();
        for (person_index, person) in self.people.iter().enumerate() {
            let dt = seen.saturating_duration_since(person.last.1).as_secs_f32();
            let prediction = person.motion.position + (person.motion.velocity * dt.min(0.65)).clamp_length_max(0.65);
            let from = self.origin + person.motion.position * vec2(1.0, -1.0);
            for (hit, &(track, _, position, noise)) in incoming.iter().enumerate() {
                let same_id = person.support[index].is_some_and(|support| {
                    support.id == track.id
                        && seen.saturating_duration_since(support.seen).as_secs_f32() <= REACQUIRE_SECONDS
                });
                let error = prediction - position;
                let distance = error.length();
                let jitter = noise.along(error);
                let to = self.origin + position * vec2(1.0, -1.0);
                let reachable = RoomId::at(from) == RoomId::at(to) || RoomId::opening(from, to).is_some();
                let near = dt <= REACQUIRE_SECONDS
                    && (person.score >= PRESENT
                        || same_id
                        || (person.last.0 != sensor && dt <= 0.30 && person.score >= -1.5))
                    && reachable
                    && distance <= if same_id { 1.15 } else { 0.33 + 0.35 * dt.min(1.2) + 0.25 * jitter };
                if near || same_id {
                    let cost = if near {
                        distance / (0.6 + jitter) - if same_id { 0.24 } else { 0.0 }
                    } else {
                        10.0 + distance
                    };
                    pairs.push((cost, person_index, hit));
                }
            }
        }
        pairs.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then((a.1, a.2).cmp(&(b.1, b.2))));
        let mut assigned = vec![false; self.people.len()];
        let mut used = vec![false; incoming.len()];
        for (cost, i, j) in pairs.iter().copied() {
            if assigned[i] || used[j] {
                continue;
            }
            // Don't swap two plausible people based on a near tie between IDs.
            if cost < 10.0
                && pairs
                    .iter()
                    .any(|&(other, alt, hit)| alt != i && hit == j && !assigned[alt] && (other - cost).abs() < 0.12)
            {
                used[j] = true;
                continue;
            }
            assigned[i] = true;
            used[j] = true;
            let (track, _, position, noise) = incoming[j];
            let person = &mut self.people[i];
            let elapsed = seen.saturating_duration_since(person.last.1);
            let changed_sensor = person.last.0 != sensor;
            let closely_timed = elapsed < MIN_INTERVAL;
            if closely_timed && !changed_sensor {
                continue;
            }
            let gap = Some(person.last.1) != previous || elapsed > Duration::from_millis(1350) || changed_sensor;
            let was_pending = !person.motion.usable();
            if closely_timed {
                // Two views of almost the same instant are corroboration.
                person.motion.position = person.motion.position.midpoint(position);
            } else {
                if gap {
                    person.motion.interrupt();
                }
                person.motion = person.motion.update(position, elapsed.as_secs_f32(), noise);
            }
            if !person.motion.usable() {
                // The filter holds a jump privately until another return agrees.
                person.last = (sensor, seen);
                continue;
            }
            if gap || closely_timed {
                person.motion.previous = None;
                person.motion.consistent = false;
            }
            // A re-established ID must earn confidence at the new position.
            if was_pending && person.track.position.distance(person.motion.position) > 1.6 {
                person.score = PRESENT;
            } else {
                let gain = 1.25
                    + 0.35 * f32::from(person.motion.consistent)
                    + 0.25 * f32::from(changed_sensor && elapsed <= JOIN_WINDOW);
                person.score = (person.score + gain).min(MAX_SCORE);
            }
            let height = track.height_bounds();
            let posture = model.posture(sensor, height);
            person.track.position = person.motion.position;
            person.track.height = height;
            person.track.posture = if changed_sensor && elapsed <= JOIN_WINDOW {
                agreement(person.track.posture, posture)
            } else {
                posture
            };
            person.last = (sensor, seen);
            person.support[index] = Some(Support { id: track.id, seen, delay });
        }

        if complete {
            for (person, matched) in self.people.iter_mut().zip(assigned) {
                if !matched {
                    let label = person.track.position;
                    let probability = model.detectability(sensor, label, person.track.posture);
                    // Untrained overlap contributes no negative evidence. Prior
                    // reports from this sensor justify a conservative default.
                    if probability.is_some() || person.support[index].is_some() {
                        let p = probability.unwrap_or(0.50);
                        person.score = (person.score + (1.0 - p).ln()).max(-4.0);
                    }
                }
            }
        }
        for ((track, raw, position, noise), used) in incoming.into_iter().zip(used) {
            if used {
                continue;
            }
            self.next_id = self.next_id.wrapping_add(1);
            let height = track.height_bounds();
            let mut support = [None; 3];
            support[index] = Some(Support { id: track.id, seen, delay });
            self.people.push(Person {
                track: Track { id: self.next_id, position, height, posture: model.posture(sensor, height) },
                motion: Motion::new(position, noise),
                last: (sensor, seen),
                support,
                score: -0.75 - model.clutter(sensor, raw),
            });
        }
    }

    pub(in crate::server) fn frame(&self, now: Instant, model: &Model) -> Frame {
        let mut frame = Frame::default();
        for person in &self.people {
            let position = person.track.position;
            // For an established person, a fresh match can supply evidence.
            // A prediction or an uncertain track can never start a lighting visit.
            if person.score < HOLD {
                continue;
            }
            let recent = Sensor::ALL
                .into_iter()
                .filter_map(|sensor| {
                    let index = sensor as usize;
                    let support = person.support[index]?;
                    (Some(support.seen) == self.latest[index] && now.saturating_duration_since(support.seen) < STALE)
                        .then_some((sensor, support))
                })
                .max_by_key(|(_, support)| support.seen);
            if let Some((sensor, support)) = recent.filter(|_| person.score >= PRESENT) {
                let seen = support.seen;
                let detection = Detection { sensor, position };
                frame.tracks.push(person.track.clone());
                frame.seen.push((seen, detection));
                if person.last == (sensor, seen) {
                    let motion = person.motion;
                    if let Some(previous) = motion.previous {
                        frame.confirmed.push(Confirmation { seen, detection, previous });
                    }
                    if motion.consistent && now.saturating_duration_since(seen) <= JOIN_WINDOW {
                        let horizon = (0.2 + (support.delay + model.delay(sensor)).as_secs_f32()).min(0.45);
                        let forecast = position + (motion.velocity * horizon).clamp_length_max(0.65);
                        frame.anticipated.push((seen, Detection { sensor, position: forecast }, position));
                    }
                }
            } else {
                let (sensor, seen) = person.last;
                let index = sensor as usize;
                // Reserve extra time only if a real, complete report missed
                // a person at a spot where this sensor has learned poor coverage.
                if person.support[index].is_some()
                    && self.complete[index]
                    && self.latest[index].is_some_and(|latest| latest > seen)
                    && model.detectability(sensor, position, person.track.posture).is_some_and(|p| p < 0.50)
                {
                    let until = seen + Duration::from_secs(8);
                    if now < until {
                        frame.held.push((until, position));
                    }
                }
            }
        }
        frame
    }
}

fn agreement(a: Option<Posture>, b: Option<Posture>) -> Option<Posture> {
    match (a, b) {
        (Some(a), Some(b)) if a != b => None,
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{floor_plan::world, protocol::tracks::RadarTrack};

    fn hit(sensor: Sensor, seen: Instant, id: u32, position: Vec2) -> Observation {
        let mount = sensor.mount();
        let offset = position - mount.center();
        Observation {
            sensor,
            seen,
            delay: Duration::ZERO,
            state: ReportState::Complete,
            tracks: vec![RadarTrack {
                id,
                x: offset.dot(mount.forward().perp()),
                y: offset.dot(mount.forward()),
                ..RadarTrack::default()
            }],
        }
    }

    #[test]
    fn handoffs_keep_identity_but_walls_separate_close_people() {
        let model = Model::default();
        let origin = RoomId::plan_origin();
        let mut tracker = Tracker::new(origin);
        let now = Instant::now();
        let p = |x, y| world(vec2(x, y), origin);
        let kitchen = Sensor::Kitchen;
        let lounge = Sensor::Lounge;
        let reports = [
            hit(kitchen, now, 10, p(-4.2, 0.25)),
            hit(kitchen, now + Duration::from_secs(1), 10, p(-4.2, 0.08)),
            hit(lounge, now + Duration::from_millis(1250), 70, p(-4.2, -0.14)),
            hit(lounge, now + Duration::from_millis(2200), 71, p(-4.2, -0.36)),
        ];
        tracker.report(&reports[0], &model);
        assert!(tracker.frame(reports[0].seen, &model).tracks.is_empty());
        tracker.report(&reports[1], &model);
        let id = tracker.frame(reports[1].seen, &model).tracks[0].id;
        for report in &reports[2..] {
            tracker.report(report, &model);
            let frame = tracker.frame(report.seen, &model);
            assert_eq!(frame.tracks.len(), 1);
            assert_eq!(frame.tracks[0].id, id);
            assert_eq!(frame.anticipated, []);
        }

        let mut tracker = Tracker::new(origin);
        let hall = p(1.0, 0.15);
        let bedroom = p(1.0, -0.15);
        for step in 0..2 {
            let time = now + Duration::from_secs(step);
            let left = hit(lounge, time, 1, hall);
            let right = hit(Sensor::Bedroom, time + Duration::from_millis(50), 1, bedroom);
            tracker.report(&left, &model);
            tracker.report(&right, &model);
        }
        assert_eq!(tracker.frame(now + Duration::from_secs(2), &model).tracks.len(), 2);
    }

    #[test]
    fn only_coherent_motion_forecasts_and_a_ghost_cannot_supply_evidence() {
        let model = Model::default();
        let mut tracker = Tracker::new(RoomId::plan_origin());
        let sensor = Sensor::Lounge;
        let mount = sensor.mount();
        let start = Instant::now();
        for index in 0..3 {
            let seen = start + Duration::from_secs(index);
            let position = mount.center() + mount.forward() * (1.0 + index as f32);
            tracker.report(&hit(sensor, seen, 1, position), &model);
            assert_eq!(tracker.frame(seen, &model).anticipated.len(), usize::from(index == 2));
        }
        let seen = start + Duration::from_secs(3);
        tracker.report(&hit(sensor, seen, 1, mount.center() + mount.forward() * 12.0), &model);
        let frame = tracker.frame(seen, &model);
        assert_eq!(frame.seen, []);
        assert_eq!(frame.anticipated, []);
    }
}
