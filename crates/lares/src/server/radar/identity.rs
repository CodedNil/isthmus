//! Fuse radar observations that the recurrent model assigns to the same person.
use super::{Frame, MAX_OBJECTS, TrackedPresence};
use crate::{
    protocol::{
        calibration::Posture,
        tracks::{Detection, Track},
    },
    server::calibration::neural::{Estimate, Forecast, QUERY_AGE, RECENT, Signature, Snapshot},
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
    forecast: Option<Forecast>,
    displayed: Option<(Instant, Vec2)>,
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

// Maximum-weight one-to-one assignment. One bit per object in the radar
// report (at most ten), so the cost stays bounded even during a handoff.
fn assign(count: usize, rows: impl Iterator<Item = [f32; MAX_OBJECTS]>) -> [Option<usize>; MAX_OBJECTS] {
    let mut best = vec![(f32::NEG_INFINITY, [None; MAX_OBJECTS]); 1 << count];
    best[0].0 = 0.0;
    for (slot, scores) in rows.enumerate() {
        for mask in (0..best.len()).rev() {
            let (total, chosen) = best[mask];
            if !total.is_finite() {
                continue;
            }
            for (i, &score) in scores[..count].iter().enumerate() {
                let next = mask | (1 << i);
                if next != mask && score > 0.0 && total + score > best[next].0 {
                    best[next] = (total + score, chosen);
                    best[next].1[i] = Some(slot);
                }
            }
        }
    }
    best.into_iter().max_by(|a, b| a.0.total_cmp(&b.0)).unwrap().1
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
        estimates.sort_unstable_by_key(|e| (e.seen, e.sensor as usize));
        let mut incoming = estimates.into_iter().peekable();
        while let Some(first) = incoming.peek() {
            let source = first.sensor as usize;
            let seen = first.seen;
            let mut group = Vec::new();
            while let Some(estimate) = incoming.next_if(|e| e.sensor as usize == source && e.seen == seen) {
                if let Some(person) = self.people.iter_mut().find(|p| p.contains(&estimate)) {
                    if estimate.fresh {
                        person.remember(estimate);
                    } else if person.previous.is_some() {
                        frame.held.push((estimate.seen + RECENT, person.position));
                    }
                } else if estimate.fresh {
                    group.push(estimate);
                }
            }
            for chunk in group.chunks(MAX_OBJECTS) {
                let matches = assign(
                    chunk.len(),
                    self.people.iter().map(|person| {
                        let mut scores = [0.; MAX_OBJECTS];
                        if !person.active[source] && person.sources[source].as_ref().is_none_or(|s| s.seen < seen) {
                            for (score, estimate) in scores.iter_mut().zip(chunk) {
                                *score = person.affinity(model, estimate);
                                if *score > 0.
                                    && person.sources[source]
                                        .as_ref()
                                        .is_some_and(|s| s.id == estimate.id && seen.duration_since(s.seen) <= HANDOFF)
                                {
                                    *score += 1.0;
                                }
                            }
                        }
                        scores
                    }),
                );
                for (estimate, matched) in chunk.iter().cloned().zip(matches) {
                    let slot = matched.unwrap_or_else(|| {
                        self.next_id = self.next_id.wrapping_add(1);
                        self.people.push(Person {
                            id: self.next_id,
                            started: estimate.seen,
                            updated: estimate.seen,
                            sources: [None, None, None],
                            active: [false; 3],
                            position: estimate.track.position,
                            forecast: None,
                            displayed: None,
                            memory: None,
                            previous: None,
                        });
                        self.people.len() - 1
                    });
                    self.people[slot].remember(estimate);
                }
            }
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

    pub(in crate::server) fn refresh(&mut self, model: &Snapshot, now: Instant, frame: &mut Frame) {
        // Only a fresh radar frame may associate observations or confirm a person.
        // The clock changes the query time for measurements we already own.
        for person in &mut self.people {
            for (active, source) in person.active.iter_mut().zip(&mut person.sources) {
                if *active
                    && let Some(estimate) = source
                    && !model.advance_time(estimate, now)
                {
                    *active = false;
                    person.forecast = None;
                }
            }
        }
        frame.tracks.clear();
        frame.people.clear();
        self.render(model, now, false, frame);
    }

    fn render(&mut self, model: &Snapshot, now: Instant, observed: bool, frame: &mut Frame) {
        for person in &mut self.people {
            let provisional = person.previous.is_none();
            let Some(latest) = person.active().max_by_key(|sample| sample.seen).cloned() else { continue };
            let seen = latest.seen;
            let sensor = latest.sensor;
            let height = latest.height;
            let mut sources = [latest.signature(); 3];
            let mut length = 0;
            for sample in person.active() {
                sources[length] = sample.signature();
                length += 1;
            }
            let (mut track, mut memory) = model.fuse(&sources[..length]);
            // A timer evaluates the cached trajectory, never counts as evidence.
            if observed || person.forecast.is_none() {
                person.forecast = model.trajectory(&sources[..length]);
            }
            if let Some(forecast) = person.forecast {
                if length == 1
                    && (forecast.real < 0.25 || forecast.real < 0.5 && track.presence.is_some_and(|p| p < 0.85))
                {
                    continue;
                }
                let t = now.saturating_duration_since(seen).min(RECENT).as_secs_f32();
                let (delta, error) = forecast.query(t, track.position - memory.position);
                track.position = memory.position + delta;
                track.uncertainty = track.uncertainty.hypot(error);
            }
            // A stationary radar signature can constrain the fused result.
            // Release immediately on movement or disagreement between sensors.
            if let Some(rest) = latest.rest
                && person.active().all(|e| {
                    e.track.position.distance(rest.label.position) < 1.0
                        && e.rest.is_none_or(|r| r.label.position.distance(rest.label.position) < 0.3)
                })
            {
                let target = rest.label.position;
                memory.position = target + (memory.position - target).clamp_length_max(0.8) * 0.12;
                track.position = memory.position;
                track.posture[rest.label.posture as usize] = Some(1.0);
            }
            // Suppress jitter only with fresh evidence of a stationary target.
            // Query ticks must not integrate the same observation repeatedly.
            if latest.stationary
                && let Some(last) = person.memory
                && seen.saturating_duration_since(last.seen) <= RECENT
                && latest.rest.is_none_or(|r| last.position.distance(r.label.position) < 0.12)
            {
                let delta = memory.position - last.position;
                let motion = track.position - memory.position;
                // Let the network's uncertainty damp small, low-confidence shifts.
                let gain = (delta.length() / (0.75 + track.uncertainty)).clamp(0.14, 1.0);
                if seen == last.seen {
                    memory.position = last.position;
                } else {
                    memory.position = last.position + gain * delta;
                }
                track.position = memory.position + motion * gain;
            }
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
            // Bound visible corrections without delaying observed lighting decisions.
            let mut position = track.position;
            if let Some((at, last)) = person.displayed
                && person.forecast.is_some()
            {
                let dt = now.saturating_duration_since(at).as_secs_f32();
                position = last + (position - last).clamp_length_max(2.6 * dt);
            }
            person.displayed = Some((now, position));
            frame.tracks.push(Track {
                id: person.id,
                position,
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn assignment_preserves_both_tracks_when_first_detection_is_ambiguous() {
        let mut a = [0.; MAX_OBJECTS];
        a[..2].copy_from_slice(&[5., 4.]);
        let mut b = [0.; MAX_OBJECTS];
        b[0] = 3.;
        assert_eq!(assign(2, [a, b].into_iter())[..2], [Some(1), Some(0)]);
        a.swap(0, 1);
        b.swap(0, 1);
        assert_eq!(assign(2, [a, b].into_iter())[..2], [Some(0), Some(1)]);
    }
}
