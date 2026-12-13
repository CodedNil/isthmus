//! Fuse radar observations that the recurrent model assigns to the same person.
use super::{Frame, TrackedPresence};
use crate::{
    protocol::{
        calibration::Posture,
        tracks::{Detection, Track},
    },
    server::calibration::neural::{Estimate, History, QUERY_AGE, RECENT, Signature, Snapshot},
};
use glam::Vec2;
use std::time::Duration;
use tokio::time::Instant;

const INDEPENDENT: Duration = Duration::from_millis(120);
const HANDOFF: Duration = Duration::from_millis(2200);

#[derive(Default)]
pub(in crate::server) struct Identities {
    people: Vec<Person>,
    next_id: u32,
}

struct Person {
    id: u32,
    started: Instant,
    updated: Instant,
    sources: [Option<Estimate>; 3],
    active: [bool; 3],
    previous: Option<Vec2>,
    position: Vec2,
    memory: Option<Signature>,
}

impl Person {
    fn active(&self) -> impl Iterator<Item = &Estimate> {
        self.sources.iter().zip(self.active).filter_map(|(source, active)| source.as_ref().filter(|_| active))
    }

    fn contains(&self, estimate: &Estimate) -> bool {
        self.sources[estimate.sensor as usize]
            .as_ref()
            .is_some_and(|source| source.id == estimate.id && source.seen == estimate.seen)
    }

    fn affinity(&self, model: &Snapshot, estimate: &Estimate) -> f32 {
        self.sources
            .iter()
            .flatten()
            .filter(|source| estimate.seen.saturating_duration_since(source.seen) <= HANDOFF)
            .map(|source| model.association(source.signature(), estimate.signature()))
            .chain(
                self.memory
                    .filter(|state| estimate.seen.saturating_duration_since(state.seen) <= HANDOFF)
                    .map(|state| model.association(state, estimate.signature())),
            )
            .fold(f32::NEG_INFINITY, f32::max)
    }

    fn remember(&mut self, estimate: Estimate) {
        let index = estimate.sensor as usize;
        if !self.contains(&estimate) {
            if estimate.seen.saturating_duration_since(self.updated) >= INDEPENDENT
                || (self.previous.is_none() && estimate.seen.saturating_duration_since(self.started) >= INDEPENDENT)
            {
                self.previous = Some(self.position);
            }
            self.updated = self.updated.max(estimate.seen);
        }
        self.active[index] = true;
        self.sources[index] = Some(estimate);
    }
}

impl Identities {
    pub(in crate::server) fn publish(
        &mut self,
        model: &Snapshot,
        mut estimates: Vec<Estimate>,
        now: Instant,
        frame: &mut Frame,
    ) {
        self.people.retain(|person| now.saturating_duration_since(person.updated) <= HANDOFF);
        self.people.iter_mut().for_each(|person| person.active = [false; 3]);
        estimates.sort_unstable_by_key(|estimate| estimate.seen);
        for estimate in estimates {
            let existing = self.people.iter().position(|person| person.contains(&estimate));
            if !estimate.fresh {
                if let Some(person) = existing.map(|index| &self.people[index])
                    && person.previous.is_some()
                {
                    frame.held.push((estimate.seen + RECENT, person.position));
                }
                continue;
            }
            let source = estimate.sensor as usize;
            let matched = existing.or_else(|| {
                self.people
                    .iter()
                    .enumerate()
                    .filter(|(_, person)| {
                        !person.active[source]
                            && person.sources[source].as_ref().is_none_or(|sample| sample.seen < estimate.seen)
                    })
                    .map(|(slot, person)| (slot, person.affinity(model, &estimate)))
                    .filter(|&(_, score)| score > 0.0)
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(slot, _)| slot)
            });
            let slot = matched.unwrap_or_else(|| {
                self.next_id = self.next_id.wrapping_add(1);
                self.people.push(Person {
                    id: self.next_id,
                    started: estimate.seen,
                    updated: estimate.seen,
                    sources: [None, None, None],
                    active: [false; 3],
                    position: estimate.track.position,
                    memory: None,
                    previous: None,
                });
                self.people.len() - 1
            });
            self.people[slot].remember(estimate);
        }

        // A second instrument can acquire someone after an earlier frame
        // split the tracks. Reconcile disjoint reports while keeping the older ID.
        let mut left = 0;
        while left < self.people.len() {
            let mut right = left + 1;
            while right < self.people.len() {
                let a = &self.people[left];
                let b = &self.people[right];
                let disjoint = a.active.into_iter().zip(b.active).all(|(a, b)| !(a && b));
                let match_score = a
                    .active()
                    .flat_map(|first| {
                        b.active().map(move |second| {
                            if first.seen <= second.seen {
                                model.association(first.signature(), second.signature())
                            } else {
                                model.association(second.signature(), first.signature())
                            }
                        })
                    })
                    .fold(f32::NEG_INFINITY, f32::max);
                if disjoint && match_score > 0.0 {
                    let merged = self.people.remove(right);
                    let keep = &mut self.people[left];
                    keep.started = keep.started.min(merged.started);
                    keep.previous = keep.previous.or(merged.previous);
                    for (index, source) in merged.sources.into_iter().enumerate() {
                        if merged.active[index]
                            && let Some(source) = source
                        {
                            keep.remember(source);
                        }
                    }
                } else {
                    right += 1;
                }
            }
            left += 1;
        }

        self.render(model, now, true, frame);
    }

    pub(in crate::server) fn refresh(&mut self, model: &Snapshot, history: &History, now: Instant, frame: &mut Frame) {
        // Only a fresh radar frame may associate observations or confirm a person.
        // The clock changes the query time for measurements we already own.
        self.people.iter_mut().for_each(|person| person.active = [false; 3]);
        for estimate in model.estimates(history, now).into_iter().filter(|estimate| estimate.fresh) {
            if let Some(person) = self.people.iter_mut().find(|person| person.contains(&estimate)) {
                let sensor = estimate.sensor as usize;
                person.active[sensor] = true;
                person.sources[sensor] = Some(estimate);
            }
        }
        frame.tracks.clear();
        frame.people.clear();
        self.render(model, now, false, frame);
    }

    fn render(&mut self, model: &Snapshot, now: Instant, observed: bool, frame: &mut Frame) {
        for person in &mut self.people {
            let provisional = person.previous.is_none();
            let Some(latest) = person.active().max_by_key(|sample| sample.seen) else { continue };
            let seen = latest.seen;
            let sensor = latest.sensor;
            let height = latest.height;
            let mut sources = [latest.signature(); 3];
            let mut length = 0;
            for sample in person.active() {
                sources[length] = sample.signature();
                length += 1;
            }
            let (track, memory) = model.fuse(&sources[..length]);
            if observed && !provisional && person.memory.is_none_or(|last| last.seen != seen) {
                person.memory = Some(memory);
                person.position = memory.position;
            }
            if track.presence.is_some_and(|score| score < 0.5) {
                continue;
            }
            if provisional
                && track.presence.map_or(track.uncertainty > 0.40, |score| score < 0.75 || track.uncertainty > 0.55)
            {
                continue;
            }
            let posture = [Posture::Standing, Posture::Sitting, Posture::Lying]
                .into_iter()
                .zip(track.posture)
                .filter_map(|(posture, score)| Some((posture, score?)))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .and_then(|(posture, score)| (score >= 0.70).then_some(posture));
            frame.tracks.push(Track {
                id: person.id,
                position: track.position,
                height,
                posture,
                facing: track.facing,
                provisional,
                uncertainty: track.uncertainty,
            });
            let Some(previous) = person.previous else { continue };
            let age = now.saturating_duration_since(seen);
            frame.people.push(TrackedPresence {
                seen,
                detection: Detection { sensor, position: person.position },
                previous: Some(previous),
                estimate: (!observed && age <= QUERY_AGE).then(|| {
                    // The learned error is the starting point. Require a
                    // little more room around the estimate as the evidence ages.
                    (track.position, track.uncertainty.hypot(0.35 * age.as_secs_f32()))
                }),
            });
        }
    }
}
