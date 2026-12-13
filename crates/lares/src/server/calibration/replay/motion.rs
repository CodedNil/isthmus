//! Replay at a fixed cadence so models that publish more frequently get no extra votes.
use super::{Coverage, Frame, Run, TICK};
use crate::protocol::calibration::PEOPLE;
use glam::Vec2;
use serde::Serialize;
use std::array;
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct Motion {
    previous: [Option<Point>; PEOPLE],
    lag: [f32; 16],
    stationary: Vec<f32>,
    jumps: Vec<f32>,
    velocity_changes: Vec<f32>,
    starts: Vec<u32>,
    stops: Vec<u32>,
    switches: u32,
    duplicates: u32,
    handoffs: Vec<f32>,
    sensors: [Option<Instant>; 3],
    samples: u32,
    missed: u32,
}
struct Point {
    id: u32,
    label: Vec2,
    position: Vec2,
    velocity: Vec2,
    moving: bool,
    transition: Option<Instant>,
}

#[derive(Default, Debug, Serialize)]
pub(in crate::server::calibration) struct Metrics {
    lag_ms: Option<usize>,
    jitter_m: Option<f32>,
    max_step_m: Option<f32>,
    velocity_change_mps: Option<f32>,
    starts_ms: Option<u32>,
    stops_ms: Option<u32>,
    identity_switches: u32,
    duplicate_ms: u32,
    sensor_change_error_m: Option<f32>,
    missed_samples: u32,
    samples: u32,
}

impl Motion {
    pub(super) fn record(&mut self, run: &Run, frame: &Frame, at: Instant) {
        let labels = run.marks_at(at);
        let count = labels.iter().flatten().count();
        self.duplicates += u32::from(count > 0 && frame.tracks.len() > count);
        let sensors = frame.coverage.map(|c| match c {
            Coverage::Tracking(t) => Some(t),
            _ => None,
        });
        let changed = self.sensors.iter().zip(sensors).any(|(a, b)| a.is_some() != b.is_some());
        self.sensors = sensors;
        let mut taken = vec![false; frame.tracks.len()];
        for (slot, mark) in labels.iter().enumerate() {
            let old = self.previous[slot].take();
            let Some(person) = mark else { continue };
            self.samples += 1;
            let label = person.label.position;
            let nearest = frame
                .tracks
                .iter()
                .enumerate()
                .filter(|(i, _)| !taken[*i])
                .map(|(i, t)| (i, t, t.position.distance(label)))
                .min_by(|a, b| a.2.total_cmp(&b.2));
            let Some((i, track, error)) = nearest.filter(|(_, _, d)| *d < 1.25) else {
                self.missed += 1;
                continue;
            };
            taken[i] = true;
            if changed && old.is_some() {
                self.handoffs.push(error);
            }
            let mut point = Point {
                id: track.id,
                label,
                position: track.position,
                velocity: Vec2::ZERO,
                moving: false,
                transition: None,
            };
            if let Some(old) = old {
                self.switches += u32::from(track.id != old.id);
                let step = point.position - old.position;
                self.jumps.push(step.length());
                point.velocity = step / TICK.as_secs_f32();
                self.velocity_changes.push((point.velocity - old.velocity).length());
                point.moving = label.distance(old.label) > 0.025;
                if !point.moving {
                    self.stationary.push(step.length());
                }
                if point.moving && at >= run.labels[0].0 + TICK * 15 {
                    let past: [Option<Vec2>; 16] =
                        array::from_fn(|j| run.marks_at(at - TICK * j as u32)[slot].map(|m| m.label.position));
                    if past.iter().all(Option::is_some) {
                        for (sum, p) in self.lag.iter_mut().zip(past) {
                            *sum += point.position.distance_squared(p.unwrap());
                        }
                    }
                }
                point.transition = if old.moving == point.moving { old.transition } else { Some(at) };
                if let Some(start) = point.transition
                    && (point.velocity.length() > 0.25) == point.moving
                {
                    let times = if point.moving { &mut self.starts } else { &mut self.stops };
                    times.push((at - start).as_millis() as u32);
                    point.transition = None;
                }
            }
            self.previous[slot] = Some(point);
        }
    }

    pub(super) fn finish(mut self) -> Metrics {
        fn mean(v: &[f32]) -> Option<f32> {
            (!v.is_empty()).then(|| v.iter().sum::<f32>() / v.len() as f32)
        }
        fn median(v: &mut [u32]) -> Option<u32> {
            v.sort_unstable();
            v.get(v.len() / 2).copied()
        }
        Metrics {
            lag_ms: self
                .lag
                .iter()
                .any(|&v| v > 0.)
                .then(|| self.lag.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).unwrap().0 * 100),
            jitter_m: mean(&self.stationary),
            max_step_m: self.jumps.into_iter().max_by(f32::total_cmp),
            velocity_change_mps: mean(&self.velocity_changes),
            starts_ms: median(&mut self.starts),
            stops_ms: median(&mut self.stops),
            identity_switches: self.switches,
            duplicate_ms: self.duplicates * 100,
            sensor_change_error_m: mean(&self.handoffs),
            missed_samples: self.missed,
            samples: self.samples,
        }
    }
}
