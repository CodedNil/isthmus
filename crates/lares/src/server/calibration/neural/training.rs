//! Label whole report windows. Seed on unambiguous counts, then assign by learned positions.
use super::{
    Example, History, Network, Posture, QUERY_INTERVAL, QUERY_STEPS, Rest, Sequence, Signature, Snapshot,
    trajectory::{Decoder, Sample},
};
use crate::{
    floor_plan::RoomId,
    protocol::{
        calibration::{PEOPLE, Person, Readiness},
        tracks::Sensor,
    },
    server::{
        calibration::{Recording, replay},
        radar::{Observation, ReportState},
    },
};
use glam::{Vec2, Vec3, vec2};
use std::{array, mem, sync::Arc, thread, time::Duration};
use tokio::time::Instant;

const CLIPS: usize = 20;
const REPORTS: usize = 96;
const EPOCHS: usize = 360;
const AVERAGE_FROM: usize = EPOCHS * 3 / 4;
// A solo recording usually contains many more real returns than reflections.
const NEGATIVE_WEIGHT: f32 = 6.0;
type Targets = [Option<Person>; PEOPLE];
type TrainingClip<'clip> = (&'clip [Window], [f32; 3]);

struct Window {
    sensor: Sensor,
    seen: Instant,
    targets: Targets,
    queries: Vec<(Duration, Targets)>,
    future: Vec<(f32, Targets)>,
    candidates: Vec<Candidate>,
    solo: Option<usize>,
}

struct Candidate {
    id: u32,
    height: Option<Vec2>,
    input: Sequence,
}

impl Window {
    fn has_motion(&self) -> bool {
        self.queries.iter().any(|(_, marks)| {
            self.targets.iter().zip(marks).any(|(first, last)| {
                first.zip(*last).is_some_and(|(first, last)| {
                    first.label.position.distance_squared(last.label.position) > 0.05 * 0.05
                })
            })
        })
    }

    fn assign(&self, network: Option<&Network>) -> [Option<usize>; PEOPLE] {
        let mut slots = [None; PEOPLE];
        if let Some(index) = self.solo {
            if let Some(slot) = self.targets.iter().position(Option::is_some) {
                slots[slot] = Some(index);
            }
        } else if let Some(network) = network {
            let positions: Vec<_> =
                self.candidates.iter().map(|candidate| network.predict(&candidate.input).0.position).collect();
            for (slot, target) in self.targets.iter().enumerate() {
                let Some(person) = target else { continue };
                let point = person.label.position;
                let Some((index, &position)) = positions
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.distance_squared(point).total_cmp(&b.distance_squared(point)))
                else {
                    continue;
                };
                let distance = point.distance(position);
                if distance < 1.15
                    && positions
                        .iter()
                        .enumerate()
                        .all(|(other, p)| index == other || p.distance(point) >= distance + 0.18)
                    && self.targets.iter().enumerate().all(|(other, mark)| {
                        other == slot || mark.is_none_or(|p| p.label.position.distance(position) >= distance + 0.18)
                    })
                {
                    slots[slot] = Some(index);
                }
            }
        }
        slots
    }

    fn samples(&self, network: Option<&Network>, recency: f32) -> impl Iterator<Item = Example> + '_ {
        let assigned = self.assign(network);
        let complete = assigned.iter().flatten().count() == self.targets.iter().flatten().count();
        self.candidates.iter().enumerate().filter_map(move |(index, candidate)| {
            let label = assigned.iter().position(|&slot| slot == Some(index)).and_then(|slot| self.targets[slot]);
            (label.is_some() || complete).then_some(Example {
                input: candidate.input,
                target: label,
                weight: recency * if self.candidates.len() > 1 { 0.65 } else { 1.0 },
            })
        })
    }
}

fn solo_index(last: &mut Option<(u32, Instant, usize)>, report: &Observation, marks: Targets) -> Option<usize> {
    let previous = last.take();
    if report.state != ReportState::Complete || marks.iter().flatten().count() != 1 {
        return None;
    }
    let slot = marks.iter().position(Option::is_some)?;
    let index = if report.tracks.len() == 1 {
        0
    } else {
        let (id, seen, old_slot) = previous?;
        if slot != old_slot || report.seen.max(seen) - report.seen.min(seen) > super::RECENT {
            return None;
        }
        report.tracks.iter().position(|t| t.id == id)?
    };
    *last = Some((report.tracks[index].id, report.seen, slot));
    Some(index)
}

fn windows(recording: &Recording) -> Vec<Window> {
    let run = recording.timeline(RoomId::plan_origin());
    let mut history = History::default();
    let mut frames = Vec::new();
    let stride = run.observations.len().div_ceil(REPORTS).max(1);
    let mut seen = [0usize; 3];
    // Follow an unambiguous object through a labelled solo interval in
    // either direction. Only the labels use future reports, never the inputs.
    let mut ids = [None; 3];

    let mut next = [run.until; 3];
    let until: Vec<_> = run
        .observations
        .iter()
        .rev()
        .map(|report| {
            let future = solo_index(&mut ids[report.sensor as usize], report, run.marks_at(report.seen));
            let next = &mut next[report.sensor as usize];
            (mem::replace(next, report.seen), future)
        })
        .collect();
    ids.fill(None);
    for (report, (until, future)) in run.observations.iter().zip(until.into_iter().rev()) {
        history.record(report);
        let index = report.sensor as usize;
        let marks = run.marks_at(report.seen);
        let past = solo_index(&mut ids[index], report, marks);
        let solo = match (past, future) {
            (Some(a), Some(b)) if a != b => None,
            (a, b) => a.or(b),
        };
        seen[index] += 1;
        if report.state != ReportState::Complete || !seen[index].is_multiple_of(stride) || report.tracks.is_empty() {
            continue;
        }
        if run.labels.first().is_none_or(|(start, _)| report.seen < *start) {
            continue;
        }
        let targets = marks;
        // Query only times for which the label is available and this report
        // would still have been the newest one from this sensor.
        let queries = (1..=QUERY_STEPS)
            .map(|step| QUERY_INTERVAL * step)
            .take_while(|age| report.seen + *age < until)
            .map(|age| (age, run.marks_at(report.seen + age)))
            .collect();
        let candidates = history
            .candidates(report.sensor, report.seen)
            .filter(|candidate| candidate.fresh)
            .map(|candidate| Candidate {
                id: candidate.track.id,
                height: candidate.track.height_bounds(),
                input: history.input(&candidate),
            })
            .collect();
        let future = (1..=20)
            .map(|step| QUERY_INTERVAL * step)
            .take_while(|&age| report.seen + age <= run.until)
            .map(|age| (age.as_secs_f32(), run.marks_at(report.seen + age)))
            .collect();
        frames.push(Window { future, solo, sensor: report.sensor, seen: report.seen, targets, queries, candidates });
    }
    frames
}

fn resting_places(clip: &[Window]) -> Vec<Rest> {
    Sensor::ALL
        .into_iter()
        .filter_map(|sensor| {
            let mut samples = Vec::new();
            let mut person = None;
            for w in clip.iter().filter(|w| w.sensor == sensor) {
                let index = w.solo?;
                let mark = *w.targets.iter().flatten().next()?;
                let first = person.get_or_insert(mark);
                if mark.label.posture == Posture::Standing || mark.label != first.label {
                    return None;
                }
                samples.push(w.candidates[index].input.measurement(0)?);
            }
            if samples.len() < 5 {
                return None;
            }
            let center = samples.iter().copied().sum::<Vec3>() / samples.len() as f32;
            if samples.iter().any(|p| p.distance(center) > 0.5) {
                return None;
            }
            Some(Rest { sensor, center, person: person? })
        })
        .collect()
}

pub(super) fn shuffle(indices: &mut [usize], seed: &mut usize) {
    for index in (1..indices.len()).rev() {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        indices.swap(index, *seed % (index + 1));
    }
}

pub(super) fn fit(recordings: &[Arc<Recording>]) -> (Option<Snapshot>, Readiness) {
    let clips = &recordings[recordings.len().saturating_sub(CLIPS)..];
    let frames: Vec<_> = clips.iter().map(|clip| windows(clip)).collect();
    let support: Vec<[bool; 3]> = frames
        .iter()
        .map(|group| {
            Sensor::ALL.map(|sensor| {
                group.iter().any(|window| window.sensor == sensor && window.assign(None).iter().any(Option::is_some))
            })
        })
        .collect();
    let mut counts = Sensor::ALL.map(|sensor| support.iter().filter(|group| group[sensor as usize]).count());
    let mut readiness = Readiness { solo_clips: counts.map(|count| count as u8), ..Readiness::default() };
    let mut held = vec![false; frames.len()];
    let mut reserve = if frames.len() >= 6 { 2 } else { usize::from(frames.len() >= 4) };
    // Prefer shorter repeats. Never reserve the only example of a place/posture
    // for a sensor, even if it has many examples elsewhere.
    let mut order: Vec<_> = (0..frames.len().saturating_sub(2)).collect();
    order.sort_by_key(|&i| frames[i].len());
    for index in order {
        let support = &support[index];
        if reserve == 0 {
            break;
        }
        let covered = frames[index].iter().all(|window| {
            window.targets.iter().flatten().all(|person| {
                frames.iter().enumerate().any(|(i, other)| {
                    i != index
                        && !held[i]
                        && other.iter().any(|w| {
                            w.sensor == window.sensor
                                && w.candidates.len() == 1
                                && w.targets.iter().flatten().any(|p| {
                                    p.label.posture == person.label.posture
                                        && p.label.position.distance_squared(person.label.position) < 0.5 * 0.5
                                })
                        })
                })
            })
        });
        if !covered || frames[index].is_empty() {
            continue;
        }
        let enough_clips = counts.iter().sum::<usize>() - support.iter().filter(|&&yes| yes).count() >= 2;
        if enough_clips && support.iter().zip(counts).all(|(&found, count)| !found || count >= 2) {
            held[index] = true;
            reserve -= 1;
            for (count, found) in counts.iter_mut().zip(support) {
                *count -= usize::from(*found);
            }
        }
    }
    if support.iter().zip(&held).filter(|(clip, held)| !**held && clip.iter().any(|&found| found)).count() < 2 {
        return (None, readiness);
    }
    let trained = counts.map(|count| count > 0);
    let mut newer = [0i32; 3];
    let mut train: Vec<TrainingClip<'_>> = frames
        .iter()
        .zip(&held)
        .zip(&support)
        .rev()
        .filter_map(|((clip, held), support)| {
            if *held {
                return None;
            }
            let recency = newer.map(|count| 0.85f32.powi(count).max(0.30));
            for (count, &has_example) in newer.iter_mut().zip(support) {
                *count += i32::from(has_example);
            }
            Some((clip.as_slice(), recency))
        })
        .collect();
    train.reverse();
    let training_windows = || train.iter().flat_map(|(clip, _)| clip.iter());
    let labels = || training_windows().flat_map(|window| window.targets.into_iter().flatten());
    let postures = array::from_fn(|index| labels().any(|person| person.label.posture as usize == index));
    let facing = labels().any(|person| person.facing.is_some());
    let presence = training_windows().any(|window| {
        window.targets.iter().all(Option::is_none) || (window.solo.is_some() && window.candidates.len() > 1)
    });
    let moving = Sensor::ALL.map(|sensor| {
        trained[sensor as usize] && training_windows().any(|window| window.sensor == sensor && window.has_motion())
    });
    let mut network = Network::new(presence, postures, facing);
    let mut seed = 83usize;
    let mut pool = Vec::new();
    let mut average = network.clone();
    for epoch in 0..EPOCHS {
        if [0, 8, 16, 22].contains(&epoch) {
            pool.clear();
            pool.extend(train.iter().flat_map(|(clip, recency)| {
                let samples: Vec<_> = clip
                    .iter()
                    .filter(|window| trained[window.sensor as usize])
                    .flat_map(|window| {
                        window.samples((epoch >= 8).then_some(&network), recency[window.sensor as usize])
                    })
                    .collect();
                let stride = samples.len().div_ceil(REPORTS).max(1);
                let weight = 32.0 / samples.len().div_ceil(stride).max(32) as f32;
                samples.into_iter().step_by(stride).map(move |example| Example {
                    weight: example.weight * weight * if example.target.is_none() { NEGATIVE_WEIGHT } else { 1.0 },
                    ..example
                })
            }));
        }
        let mut order: Vec<_> = (0..pool.len()).collect();
        shuffle(&mut order, &mut seed);
        let rate = 0.009 / (1.0 + epoch as f32 * 0.08);
        for index in order {
            let example = &pool[index];
            if (epoch + index).is_multiple_of(5) && example.input.len > 1 {
                // Train on both full histories and reports after a gap. The
                // newest measurement must still locate someone on its own.
                let mut input = example.input;
                input.steps[0] = input.steps[input.len - 1];
                input.steps[0][13..].fill(0.);
                input.len = 1;
                network.train(&Example { input, ..*example }, rate);
            } else {
                network.train(example, rate);
            }
        }
        if epoch >= AVERAGE_FROM {
            average.blend_encoder(&network, 1. / (epoch - AVERAGE_FROM + 1) as f32);
        }
        thread::yield_now();
    }
    network = average;
    train_tracks(&mut network, &train, trained, moving);
    let held_out = clips.iter().zip(held).filter(|(_, held)| *held).map(|(clip, _)| Arc::clone(clip)).collect();
    let rests = train.iter().flat_map(|(clip, _)| resting_places(clip)).collect();
    let decoder = fit_trajectory(&network, &train, trained);
    let mut snapshot = Snapshot { decoder, rests, network, validation: None, trained, moving, held_out };
    snapshot.validation = replay::validate(snapshot.held_out.iter().map(AsRef::as_ref), &snapshot);
    readiness.ready = trained;
    (Some(snapshot), readiness)
}

fn fit_trajectory(network: &Network, train: &[TrainingClip<'_>], trained: [bool; 3]) -> Option<Arc<Decoder>> {
    let mut samples = Vec::new();
    let mut pairs = Vec::new();
    let mut other: [Vec<Signature>; 3] = array::from_fn(|_| Vec::new());
    for (clip, _) in train {
        let mut positive: [Vec<Signature>; 3] = array::from_fn(|_| Vec::new());
        let mut previous: [[Option<Signature>; 3]; PEOPLE] = [[None; 3]; PEOPLE];
        for window in clip.iter().filter(|w| trained[w.sensor as usize]) {
            let slots = window.assign(Some(network));
            let mut report = Vec::new();
            for (i, candidate) in window.candidates.iter().enumerate() {
                let (track, state) = network.predict(&candidate.input);
                let current = Signature {
                    sensor: window.sensor,
                    id: candidate.id,
                    seen: window.seen,
                    position: track.position,
                    height: candidate.height,
                    state,
                    elapsed: 0.,
                    uncertainty: track.uncertainty,
                };
                let assigned = slots.iter().position(|idx| *idx == Some(i));
                if slots.iter().flatten().count() == window.targets.iter().flatten().count() {
                    report.push((current, assigned.is_some()));
                }
                if let Some(slot) = assigned {
                    let person = window.targets[slot].unwrap();
                    // A lone return is not necessarily the labelled person. Reject a
                    // gross mismatch only when both other radars support the label.
                    let supported = previous[slot]
                        .iter()
                        .flatten()
                        .filter(|s| {
                            s.sensor != current.sensor
                                && current.seen.duration_since(s.seen) <= super::RECENT
                                && s.position.distance(person.label.position) < 1.25
                        })
                        .count();
                    if supported == 2 && current.position.distance(person.label.position) > 2.0 {
                        samples.push(Sample::new(network, &[current], Vec::new(), false, Vec2::ZERO));
                        previous[slot][window.sensor as usize] = None;
                        continue;
                    }
                    positive[window.sensor as usize].push(current);
                    previous[slot][window.sensor as usize] = Some(current);
                    let sources: Vec<_> = previous[slot]
                        .iter()
                        .flatten()
                        .copied()
                        .filter(|s| current.seen.duration_since(s.seen) <= super::RECENT)
                        .collect();
                    let future = window
                        .future
                        .iter()
                        .filter_map(|(t, marks)| Some((*t, marks[slot]?.label.position - person.label.position)))
                        .collect();
                    samples.push(Sample::new(
                        network,
                        &sources,
                        future,
                        true,
                        person.label.position - network.fuse(&sources).1.position,
                    ));
                } else if slots.iter().flatten().count() == window.targets.iter().flatten().count() {
                    samples.push(Sample::new(network, &[current], Vec::new(), false, Vec2::ZERO));
                }
            }
            for &(a, real) in &report {
                for &(b, valid) in &report {
                    if a.id != b.id && (valid || real) {
                        pairs.push((a, b, real));
                    }
                }
            }
        }
        // Synthetic two-person reports from independent solo recordings. Use
        // the same radar and separated locations, with both orderings valid.
        for (views, bank) in positive.into_iter().zip(&mut other) {
            for a in views.iter().step_by(4) {
                if let Some(b) = bank.iter().rev().find(|b| b.position.distance(a.position) > 2.) {
                    pairs.extend([(*a, *b, true), (*b, *a, true)]);
                }
            }
            bank.extend(views);
        }
    }
    if samples.len() < 6 {
        return None;
    }
    Some(Arc::new(Decoder::fit(&samples, &pairs)))
}

fn train_tracks(network: &mut Network, train: &[TrainingClip<'_>], trained: [bool; 3], moving: [bool; 3]) {
    let mut pairs = Vec::new();
    let mut fusion = Vec::new();
    let mut motion = Vec::new();
    for (clip, recency) in train {
        let mut previous: [[Option<Signature>; 3]; PEOPLE] = [[None; 3]; PEOPLE];
        for window in clip.iter().filter(|window| trained[window.sensor as usize]) {
            let sensor = window.sensor as usize;
            let weight = recency[sensor];
            for (slot, index) in window.assign(Some(network)).into_iter().enumerate() {
                let Some(index) = index else { continue };
                let candidate = &window.candidates[index];
                let (track, state) = network.predict(&candidate.input);
                let current = Signature {
                    sensor: window.sensor,
                    id: candidate.id,
                    seen: window.seen,
                    position: track.position,
                    height: candidate.height,
                    state,
                    elapsed: 0.0,
                    uncertainty: track.uncertainty,
                };
                for (other, sources) in previous.iter().enumerate() {
                    for old in sources.iter().flatten() {
                        let age = current.seen.saturating_duration_since(old.seen);
                        if age > Duration::from_millis(2200) {
                            continue;
                        }
                        if other == slot {
                            pairs.push((*old, current, true, weight));
                            if old.sensor != current.sensor && age <= Duration::from_millis(1000) {
                                let direction = Vec2::from_angle((pairs.len() % 11) as f32 * 0.57);
                                pairs.push((
                                    *old,
                                    Signature { position: current.position + direction * 0.48, ..current },
                                    true,
                                    weight,
                                ));
                            }
                            // A radar may reuse its local ID for a distinct person.
                            let shift = if pairs.len().is_multiple_of(2) { vec2(2.4, 1.0) } else { vec2(-2.4, -1.0) };
                            pairs.push((
                                *old,
                                Signature { position: current.position + shift, ..current },
                                false,
                                weight,
                            ));
                        } else {
                            pairs.push((*old, current, false, weight));
                        }
                    }
                }
                previous[slot][sensor] = Some(current);
                if let Some(person) = window.targets[slot] {
                    if moving[sensor] {
                        for &(elapsed, marks) in &window.queries {
                            if let Some(target) = marks[slot] {
                                let displacement = target.label.position - person.label.position;
                                motion.push((state, elapsed.as_secs_f32(), displacement, weight));
                            }
                        }
                    }
                    let mut sources = [current; 3];
                    let mut len = 0;
                    for &source in previous[slot].iter().flatten() {
                        if current.seen.saturating_duration_since(source.seen) <= super::RECENT {
                            sources[len] = source;
                            len += 1;
                        }
                    }
                    if len >= 2 {
                        fusion.push((sources, len, person, weight));
                    }
                }
            }
        }
    }
    let mut order: Vec<_> = (0..pairs.len()).collect();
    let mut votes: Vec<_> = (0..fusion.len()).collect();
    let mut changes: Vec<_> = (0..motion.len()).collect();
    let mut seed = 113usize;
    for epoch in 0..16 {
        shuffle(&mut order, &mut seed);
        shuffle(&mut votes, &mut seed);
        shuffle(&mut changes, &mut seed);
        let rate = 0.10 / (1.0 + epoch as f32 * 0.20);
        for &index in &order {
            let (a, b, same, weight) = pairs[index];
            network.train_link(a, b, same, rate * weight);
        }
        for &index in &votes {
            let (sources, len, target, weight) = fusion[index];
            network.train_fusion(&sources[..len], target, rate * weight);
        }
        for &index in &changes {
            let (state, elapsed, displacement, weight) = motion[index];
            network.train_motion(&state, elapsed, displacement, 0.25 * rate * weight);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::QUERY_AGE, *};
    use crate::{
        protocol::{
            calibration::{Label, Posture},
            tracks::RadarTrack,
        },
        server::{
            calibration::Run,
            radar::{Frame, Identities, Observation, test_event},
        },
    };
    use std::slice;

    #[test]
    fn solo_labels_can_resolve_early_reflections_without_future_inputs() {
        let start = Instant::now();
        let labels = [
            Some(Person { label: Label { position: Vec2::ZERO, posture: Posture::Standing }, facing: None }),
            None,
            None,
            None,
        ];
        let report = |i, ids: &[u32]| {
            let tracks: Vec<_> =
                ids.iter().map(|&id| RadarTrack { id, x: id as f32, y: 1., ..RadarTrack::default() }).collect();
            Observation {
                sensor: Sensor::Lounge,
                seen: start + Duration::from_secs(i),
                event: Some(test_event(&tracks)),
                tracks,
                delay: Duration::ZERO,
                state: ReportState::Complete,
            }
        };
        let recording = Run {
            until: start + Duration::from_secs(6),
            labels: vec![(start, labels)],
            observations: vec![
                report(0, &[1, 2]),
                report(1, &[2]),
                report(2, &[2, 3]),
                report(3, &[3]),
                report(4, &[]),
                report(5, &[1, 3]),
            ],
            last: [None; 3],
            origin: RoomId::plan_origin(),
        }
        .finish();
        let frames = windows(&recording);
        assert_eq!(frames[0].solo, Some(1));
        assert_eq!(frames[0].candidates[1].input.len, 1);
        assert_eq!(frames[2].solo, None, "contradictory IDs are ambiguous");
        assert_eq!(frames[4].solo, None, "a gap terminates continuity");
    }
    #[test]
    fn elapsed_queries_learn_where_a_walking_person_is_now() {
        let start = Instant::now();
        let position = |tenths: u32| vec2(-2.0, -2.0 + tenths as f32 * 0.06);
        let at = |tenths| start + QUERY_INTERVAL * tenths;
        let clip_with = |second: u32| {
            Arc::new(
                Run {
                    labels: (0..=89)
                        .map(|t| {
                            (at(t), [
                                Some(Person {
                                    label: Label { position: position(t), posture: Posture::Standing },
                                    facing: None,
                                }),
                                None,
                                None,
                                None,
                            ])
                        })
                        .collect(),
                    observations: (0..=80)
                        .step_by(10)
                        .map(|t| {
                            let t = if t == 10 { second } else { t };
                            let track =
                                RadarTrack { id: 1, x: position(t).x, y: position(t).y + 3.0, ..RadarTrack::default() };
                            Observation {
                                sensor: Sensor::Kitchen,
                                seen: at(t),
                                delay: Duration::ZERO,
                                state: ReportState::Complete,
                                event: Some(test_event(slice::from_ref(&track))),
                                tracks: vec![track],
                            }
                        })
                        .collect(),
                    last: [None; 3],
                    origin: RoomId::plan_origin(),
                    until: at(90),
                }
                .finish(),
            )
        };
        let clip = clip_with(10);
        let windows = windows(&clip);
        let (age, label) = windows[0].queries.last().unwrap();
        assert_eq!(*age, QUERY_AGE);
        assert!(label[0].unwrap().label.position.distance(position(9)) < 0.0001);
        assert_eq!(self::windows(&clip_with(3))[0].queries.len(), 2);

        let snapshot = fit(&[Arc::clone(&clip), Arc::clone(&clip), Arc::clone(&clip)]).0.unwrap();
        let mut history = History::default();
        let mut ids = Identities::default();
        let run = clip.timeline(RoomId::plan_origin());
        let mut frame = Frame::default();
        for report in run.observations.iter().take(6) {
            history.record(report);
            frame = Frame::default();
            ids.publish(&snapshot, snapshot.estimates(&history, report.seen), report.seen, &mut frame);
        }
        let seen = frame.people[0].seen;
        let id = frame.tracks[0].id;
        let at_report = frame.people[0].detection.position;
        assert_eq!(snapshot.next_query(&history, seen, true), Some(seen + QUERY_INTERVAL));
        ids.refresh(&snapshot, seen + QUERY_AGE, &mut frame);
        assert_eq!(frame.people[0].seen, seen);
        assert_eq!(frame.people[0].detection.position, at_report);
        assert_eq!(frame.tracks[0].id, id);
        assert!(frame.tracks[0].position.y > at_report.y, "{at_report:?} → {:?}", frame.tracks[0].position);
    }

    #[test]
    fn repeated_new_calibrations_override_one_sensor_without_discarding_old_clips() {
        let start = Instant::now();
        let origin = RoomId::plan_origin();
        let old = vec2(-4.15, -1.2);
        let remounted = vec2(-3.8, 1.2);
        let sensor = Sensor::Kitchen;
        let clip = |position| {
            let track = RadarTrack { id: 4, x: 0.6, y: 1.8, ..RadarTrack::default() };
            Arc::new(
                Run {
                    until: start + Duration::from_secs(14),
                    labels: vec![(start, [
                        Some(Person { label: Label { position, posture: Posture::Lying }, facing: Some(Vec2::Y) }),
                        None,
                        None,
                        None,
                    ])],
                    observations: (1..=13)
                        .map(|seconds| Observation {
                            sensor,
                            seen: start + Duration::from_secs(seconds),
                            event: Some(test_event(slice::from_ref(&track))),
                            tracks: vec![track.clone()],
                            delay: Duration::ZERO,
                            state: ReportState::Complete,
                        })
                        .collect(),
                    last: [None; 3],
                    origin,
                }
                .finish(),
            )
        };
        let original = clip(old);
        let newer = clip(remounted);
        let predict = |clips: &[Arc<Recording>]| {
            let model = fit(clips).0.unwrap();
            let run = original.timeline(origin);
            let mut history = History::default();
            for report in &run.observations {
                history.record(report);
            }
            let seen = run.observations.last().unwrap().seen;
            let estimate = &model.estimates(&history, seen)[0].track;
            assert!(estimate.facing.is_some_and(|heading| heading.dot(Vec2::Y) > 0.9));
            assert!(estimate.posture[Posture::Lying as usize].is_some_and(|confidence| confidence >= 0.70));
            estimate.position
        };
        // A known resting location requires consecutive stable observations.
        // Moving out of the calibrated region must release the constraint.
        let stable = fit(&[Arc::clone(&original), Arc::clone(&original)]).0.unwrap();
        let run = original.timeline(origin);
        let mut history = History::default();
        for (i, report) in run.observations.iter().take(3).enumerate() {
            let mut report = report.clone();
            if i == 2 {
                report.tracks[0].x += 0.75;
            }
            history.record(&report);
            let estimate = &stable.estimates(&history, report.seen)[0];
            assert_eq!(estimate.rest.is_some(), i == 1);
        }
        let mut split = vec![Arc::clone(&original); 2];
        split.extend(vec![Arc::clone(&newer); 4]);
        let snapshot = fit(&split).0.unwrap();
        assert!(snapshot.held_out.iter().filter(|clip| Arc::ptr_eq(clip, &original)).count() <= 1);
        let mut clips = vec![Arc::clone(&original); 6];
        assert!(predict(&clips).distance(old) < 0.45);
        clips.push(Arc::clone(&newer));
        let isolated = predict(&clips);
        assert!(isolated.distance(old) < isolated.distance(remounted));
        clips.extend([Arc::clone(&newer), Arc::clone(&newer), newer]);
        let repeated = predict(&clips);
        assert!(repeated.distance(remounted) < repeated.distance(old), "{repeated:?}");
    }

    #[test]
    fn learns_coordinates_and_cross_sensor_identity_then_replays_real_lighting() {
        let start = Instant::now();
        let origin = RoomId::plan_origin();
        let kitchen = vec2(-4.2 - origin.x, origin.y - 1.5);
        let clips: Vec<_> = (0..6)
            .map(|clip| {
                let position = kitchen + Vec2::Y * (clip % 2) as f32 * 0.24;
                let observations = (1..=12)
                    .flat_map(|second| {
                        [Sensor::Kitchen, Sensor::Lounge]
                            .into_iter()
                            .filter(move |&sensor| clip != 1 || sensor != Sensor::Kitchen)
                            .map(move |sensor| {
                                let x = if sensor == Sensor::Kitchen { -3.0 } else { 2.0 };
                                let id = if sensor == Sensor::Kitchen { 41 } else { 82 };
                                let offset = if sensor == Sensor::Kitchen { 0 } else { 100 };
                                let track = RadarTrack {
                                    id,
                                    x,
                                    y: 3.0 + (clip % 2) as f32 * 0.24,
                                    z: 1.2,
                                    minz: Some(0.4),
                                    maxz: Some(1.65),
                                };
                                let event = Some(test_event(slice::from_ref(&track)));
                                Observation {
                                    sensor,
                                    seen: start + Duration::from_millis(second * 1000 + offset),
                                    tracks: vec![track],
                                    delay: Duration::ZERO,
                                    state: ReportState::Complete,
                                    event,
                                }
                            })
                    })
                    .collect();
                Arc::new(
                    Run {
                        until: start + Duration::from_secs(13),
                        labels: vec![(start, [
                            Some(Person { label: Label { position, posture: Posture::Standing }, facing: None }),
                            None,
                            None,
                            None,
                        ])],
                        observations,
                        last: [None; 3],
                        origin,
                    }
                    .finish(),
                )
            })
            .collect();
        let (snapshot, readiness) = fit(&clips);
        assert_eq!(readiness.solo_clips, [5, 6, 0]);
        let snapshot = snapshot.unwrap();
        let validation = snapshot.validation().unwrap();
        assert_eq!(validation.recordings, 2);
        let error = validation.position_error.unwrap();
        assert!(error < 0.35, "held-out position error {error}");
        let result = validation.lighting;
        assert_eq!((result.arrivals, result.missed, result.false_ons), (2, 0, 0), "{result:?}");

        let timeline = clips[0].timeline(origin);
        let (cold, cold_readiness) = fit(&clips[..2]);
        let cold = cold.unwrap();
        assert_eq!(cold_readiness.solo_clips, [1, 2, 0]);
        let mut history = History::default();
        let mut ids = Identities::default();
        let mut first = None;
        for (index, report) in timeline.observations.iter().enumerate() {
            history.record(report);
            let now = report.seen;
            let mut frame = Frame::default();
            let estimates = cold.estimates(&history, now);
            if report.sensor == Sensor::Lounge {
                assert_eq!(estimates.len(), 2);
            }
            ids.publish(&cold, estimates, now, &mut frame);
            assert!(frame.tracks.len() <= 1, "one person got duplicate IDs");
            if index < 2 {
                assert!(frame.tracks[0].provisional, "a confident report should show before independent confirmation");
                assert!(frame.people.is_empty(), "a provisional ghost cannot drive lighting");
            } else {
                assert!(!frame.tracks[0].provisional, "an independent report confirms the same track");
            }
            for track in frame.tracks {
                assert_eq!(*first.get_or_insert(track.id), track.id);
            }
        }
        assert!(first.is_some());

        // Even overlapping predictions must not collapse two objects in the
        // same radar report into one stable ID.
        let mut crowded = Identities::default();
        let mut history = History::default();
        let mut frame = Frame::default();
        for report in timeline.observations.iter().filter(|report| report.sensor == Sensor::Kitchen) {
            let mut report = report.clone();
            let mut second = report.tracks[0].clone();
            second.id += 1;
            report.tracks.push(second);
            history.record(&report);
            frame = Frame::default();
            crowded.publish(&cold, cold.estimates(&history, report.seen), report.seen, &mut frame);
        }
        assert_eq!(frame.tracks.len(), 2);
        assert_ne!(frame.tracks[0].id, frame.tracks[1].id);
    }

    // Combine two static, independently labelled runs at the raw report level.
    // A second person has a separate local ID even if the original radars reused one.
    fn overlap(a: &Recording, b: &Recording) -> Option<Recording> {
        let origin = RoomId::plan_origin();
        let mut left = a.timeline(origin);
        let right = b.timeline(origin);
        let single = |run: &Run| {
            let &(start, marks) = run.labels.first()?;
            if run.labels.len() != 1 || marks.iter().flatten().count() != 1 {
                return None;
            }
            Some((start, *marks.iter().flatten().next()?))
        };
        let (start, first) = single(&left)?;
        let (other, second) = single(&right)?;
        if first.label.position.distance(second.label.position) < 2.0 {
            return None;
        }
        left.labels = vec![(start, [Some(first), Some(second), None, None])];
        left.until = left.until.min(start + (right.until - other));
        left.observations.retain_mut(|r| {
            if r.seen > left.until || r.state != ReportState::Complete {
                return false;
            }
            let at = other + (r.seen - start);
            let nearest = right
                .observations
                .iter()
                .filter(|s| s.sensor == r.sensor && s.state == ReportState::Complete)
                .min_by_key(|s| s.seen.max(at) - s.seen.min(at));
            let Some(s) = nearest.filter(|s| s.seen.max(at) - s.seen.min(at) <= Duration::from_millis(750)) else {
                return false;
            };
            r.tracks.extend(s.tracks.iter().cloned().map(|mut t| {
                t.id ^= 1 << 31;
                t
            }));
            r.event = Some(test_event(&r.tracks));
            true
        });
        Some(left.finish())
    }

    #[test]
    #[expect(clippy::print_stderr, reason = "local replay report for --nocapture")]
    #[ignore = "requires LARES_REPLAY pointing to a calibration journal"]
    fn journal_replay() {
        use std::{env, fs};
        let Ok(path) = env::var("LARES_REPLAY") else { return };
        let recordings: Vec<Recording> = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let clips: Vec<_> = recordings.into_iter().map(Arc::new).collect();
        let (snapshot, ready) = fit(&clips);
        let snapshot = snapshot.unwrap();
        eprintln!("support {ready:?}");
        let mut baseline = snapshot.clone();
        baseline.decoder = None;
        for (i, a) in snapshot.held_out.iter().enumerate() {
            for b in &snapshot.held_out[..i] {
                if let Some(mixed) = overlap(a, b) {
                    eprintln!("synthetic pair {:?}", replay::validate([&mixed].into_iter(), &snapshot));
                }
            }
        }
        for (i, clip) in clips.iter().enumerate() {
            let held = snapshot.held_out.iter().any(|c| Arc::ptr_eq(c, clip));
            let run = clip.timeline(RoomId::plan_origin());
            if run.labels.len() == 1 {
                let mut history = History::default();
                let mut ids = Identities::default();
                let mut previous: Option<(u32, Vec2)> = None;
                let mut travel = 0.;
                let mut peak = 0f32;
                for r in &run.observations {
                    history.record(r);
                    let mut frame = Frame::default();
                    ids.publish(&snapshot, snapshot.estimates(&history, r.seen), r.seen, &mut frame);
                    if let [t] = frame.tracks.as_slice() {
                        if let Some((id, pos)) = previous
                            && t.id == id
                        {
                            let step = pos.distance(t.position);
                            travel += step;
                            peak = peak.max(step);
                        }
                        previous = Some((t.id, t.position));
                    }
                }
                eprintln!("still {i} travel={travel:.3} peak={peak:.3}");
            }
            let (score, motion) = replay::diagnostics(clip, &snapshot).unwrap();
            let (_, before) = replay::diagnostics(clip, &baseline).unwrap();
            eprintln!("before {i} {before:?}");
            eprintln!("motion {i} {motion:?}");
            eprintln!(
                "clip {i} held={held} error={:.3} missed={:.2} extra={:.2} posture={:.2} light={:?}",
                score.position_error.unwrap_or(-1.),
                score.missed_rate.unwrap_or(-1.),
                score.false_positive_rate.unwrap_or(-1.),
                score.posture_accuracy.unwrap_or(-1.),
                score.lighting
            );
        }
    }
}
