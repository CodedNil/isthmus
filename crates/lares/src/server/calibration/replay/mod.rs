//! Replay held-out reports through the live tracker and lighting controller without sending commands.
use super::{
    Recording, Run,
    neural::{History, Snapshot},
};
use crate::{
    floor_plan::RoomId,
    protocol::{
        Light, LightGroup,
        calibration::{LightingReplay, NeuralValidation},
    },
    server::{
        home::Home,
        lighting::{
            ZONES,
            controller::{Conditions, Lighting},
        },
        radar::{Coverage, Frame, Identities, ReportState},
    },
};
use glam::vec2;
use jiff::Timestamp;
use std::{array, collections::BTreeMap, time::Duration};
use tokio::time::Instant;

mod motion;

const TICK: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Score {
    arrivals: u32,
    missed: u32,
    false_ons: u32,
    delay_ms: Vec<i32>,
}

struct Policy {
    lighting: Lighting,
    home: Home,
    on: [bool; ZONES.len()],
    arrivals: [Vec<Option<i32>>; ZONES.len()],
    false_ons: u32,
}

#[derive(Clone, Copy)]
struct Visit {
    from: Instant,
    to: Instant,
}

impl Policy {
    fn new(start: Instant, visits: &[Vec<Visit>; ZONES.len()]) -> Option<Self> {
        let aliases = BTreeMap::new();
        let mut lighting = Lighting::new(&aliases).ok()?;
        let mut home = Home::new(&aliases);
        for zone in ZONES {
            set_light(&mut home, zone, false);
        }
        lighting.reconnect(Conditions::replay_dark(), &home, start);
        Some(Self {
            lighting,
            home,
            on: [false; ZONES.len()],
            arrivals: array::from_fn(|index| vec![None; visits[index].len()]),
            false_ons: 0,
        })
    }

    fn tick(&mut self, frame: &Frame, now: Instant, visits: &[Vec<Visit>; ZONES.len()]) {
        // Replay with darkness and immediate simulated acknowledgements.
        let dark_hour = Timestamp::from_second(1_767_311_400).expect("a valid winter timestamp");
        for switch in self.lighting.decide_at(&self.home, frame, now, dark_hour) {
            let (zone, on) = switch.group_power();
            let index = zone as usize;
            self.on[index] = on;
            set_light(&mut self.home, zone, on);
            let actual = visits[index].iter().position(|visit| now >= visit.from && now < visit.to);
            if on {
                if let Some(actual) = actual {
                    let time = now.duration_since(visits[index][actual].from).as_millis() as i32;
                    self.arrivals[index][actual].get_or_insert(time);
                } else {
                    self.false_ons += 1;
                }
            }
        }
        for (index, on) in self.on.into_iter().enumerate() {
            if on && let Some(visit) = visits[index].iter().position(|visit| now >= visit.from && now < visit.to) {
                self.arrivals[index][visit].get_or_insert(0);
            }
        }
    }

    fn score(self, score: &mut Score) {
        score.false_ons += self.false_ons;
        for delay in self.arrivals.into_iter().flatten() {
            score.arrivals += 1;
            if let Some(delay) = delay {
                score.delay_ms.push(delay);
            } else {
                score.missed += 1;
            }
        }
    }
}

fn set_light(home: &mut Home, zone: LightGroup, on: bool) {
    let light =
        Light { level: Some(f32::from(on)), dimmable: true, awaiting_brightness: false, kelvin: None, rgb: None };
    home.set_light(zone.entity(), Some(light));
}

fn visits(run: &Run, start: Instant) -> [Vec<Visit>; ZONES.len()] {
    let mut zones: [Vec<Visit>; ZONES.len()] = array::from_fn(|_| Vec::new());
    let mut active = [None; ZONES.len()];
    let mut tick = start;
    while tick <= run.until {
        let mut occupied = [false; ZONES.len()];
        for person in run.marks_at(tick).into_iter().flatten() {
            if let Some(zone) = LightGroup::locate(run.origin + person.label.position * vec2(1.0, -1.0)) {
                occupied[zone as usize] = true;
            }
        }
        for index in 0..ZONES.len() {
            if occupied[index] {
                active[index].get_or_insert(tick);
            } else if let Some(from) = active[index].take()
                && tick.duration_since(from) >= TICK * 3
            {
                zones[index].push(Visit { from, to: tick });
            }
        }
        tick += TICK;
    }
    for (visits, active) in zones.iter_mut().zip(active) {
        if let Some(from) = active
            && tick.duration_since(from) >= TICK * 3
        {
            visits.push(Visit { from, to: tick });
        }
    }
    zones
}

#[derive(Default)]
struct Quality {
    distances: Vec<f32>,
    missed: u32,
    extra: u32,
    posture: [u32; 2],
    facing: Vec<f32>,
}

impl Quality {
    fn record(&mut self, run: &Run, frame: &Frame, seen: Instant) {
        let mut considered = vec![false; frame.tracks.len()];
        for person in run.marks_at(seen).into_iter().flatten() {
            let label = person.label;
            let nearest = frame
                .tracks
                .iter()
                .enumerate()
                .filter(|(i, _)| !considered[*i])
                .map(|(i, track)| (i, track.position.distance(label.position)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((i, distance)) = nearest.filter(|(_, distance)| *distance < 1.25) {
                considered[i] = true;
                let track = &frame.tracks[i];
                self.distances.push(distance);
                if let Some(posture) = track.posture {
                    self.posture[0] += u32::from(posture == label.posture);
                    self.posture[1] += 1;
                }
                if let Some((predicted, actual)) = track.facing.zip(person.facing) {
                    self.facing.push(predicted.dot(actual).clamp(-1.0, 1.0).acos().to_degrees());
                }
            } else {
                self.missed += 1;
            }
        }
        self.extra += considered.into_iter().filter(|&matched| !matched).count() as u32;
    }
}

pub(super) fn validate<'recordings>(
    clips: impl Iterator<Item = &'recordings Recording>,
    network: &Snapshot,
) -> Option<NeuralValidation> {
    evaluate(clips, network, None)
}

pub(super) fn diagnostics(clip: &Recording, network: &Snapshot) -> Option<(NeuralValidation, motion::Metrics)> {
    let mut motion = motion::Motion::default();
    let scores = evaluate([clip].into_iter(), network, Some(&mut motion))?;
    Some((scores, motion.finish()))
}

fn evaluate<'recordings>(
    clips: impl Iterator<Item = &'recordings Recording>,
    network: &Snapshot,
    mut motion: Option<&mut motion::Motion>,
) -> Option<NeuralValidation> {
    let mut score = Score::default();
    let mut quality = Quality::default();
    let mut recordings = 0;
    for clip in clips {
        let run = clip.timeline(RoomId::plan_origin());
        let Some(&(start, _)) = run.labels.first() else { continue };
        let visits = visits(&run, start);
        let mut policy = Policy::new(start, &visits)?;
        let mut history = History::default();
        let mut identities = Identities::default();
        let mut reports = run.observations.iter().peekable();
        let mut coverage = [Coverage::Unknown; 3];
        let mut frame = Frame { untrained: network.untrained(), ..Frame::default() };
        let mut timer = start;
        let mut query = None;
        loop {
            let tick = reports.peek().map_or(timer, |report| timer.min(report.seen.max(start)));
            let tick = query.map_or(tick, |query: Instant| tick.min(query));
            if tick > run.until {
                break;
            }
            let periodic = timer <= tick;
            if periodic {
                timer += TICK;
            }
            let mut updated = false;
            while reports.peek().is_some_and(|report| report.seen <= tick) {
                let Some(report) = reports.next() else { break };
                updated = true;
                history.record(report);
                coverage[report.sensor as usize] = match report.state {
                    ReportState::Complete if report.tracks.is_empty() => {
                        Coverage::Empty(report.seen + Duration::from_secs(2))
                    }
                    ReportState::Complete => Coverage::Tracking(report.seen),
                    ReportState::Partial | ReportState::Offline => Coverage::Unknown,
                };
            }
            if updated {
                frame = Frame { coverage, untrained: network.untrained(), ..Frame::default() };
                let estimates = network.estimates(&history, tick);
                identities.publish(network, estimates, tick, &mut frame);
            } else if query == Some(tick) {
                identities.refresh(network, tick, &mut frame);
            }
            if updated || query == Some(tick) {
                quality.record(&run, &frame, tick);
                query = network.next_query(&history, tick, !frame.people.is_empty());
            }
            if periodic && let Some(stats) = motion.as_deref_mut() {
                stats.record(&run, &frame, tick);
            }
            policy.tick(&frame, tick, &visits);
        }
        policy.score(&mut score);
        recordings += 1;
    }
    if recordings == 0 {
        return None;
    }
    let samples = quality.distances.len() as u32;
    let rate = |part, total| (total != 0).then(|| part as f32 / total as f32);
    Some(NeuralValidation {
        recordings,
        position_error: (!quality.distances.is_empty()).then(|| quality.distances.iter().sum::<f32>() / samples as f32),
        missed_rate: rate(quality.missed, quality.missed + samples),
        false_positive_rate: rate(quality.extra, quality.extra + samples),
        posture_accuracy: rate(quality.posture[0], quality.posture[1]),
        facing_error_degrees: (!quality.facing.is_empty())
            .then(|| quality.facing.iter().sum::<f32>() / quality.facing.len() as f32),
        lighting: {
            score.delay_ms.sort_unstable();
            LightingReplay {
                arrivals: score.arrivals,
                missed: score.missed,
                false_ons: score.false_ons,
                median_delay_ms: score.delay_ms.get(score.delay_ms.len() / 2).copied(),
            }
        },
    })
}
