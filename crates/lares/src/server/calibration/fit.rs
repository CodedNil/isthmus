//! Fit a radar's planar alignment and posture measurements from labelled observations.
use super::SessionData;
use crate::{
    protocol::{calibration::Posture, tracks::Sensor},
    server::radar::filter::Noise,
};
use glam::{Vec2, vec2};
use std::{collections::BTreeMap, sync::Arc};

const POSTURES: [Posture; 3] = [Posture::Standing, Posture::Sitting, Posture::Lying];
const DEFAULT_NOISE: Vec2 = vec2(0.20, 0.08); // metres of range and radians of bearing

#[derive(Clone, Copy)]
struct Projection {
    center: Vec2,
    forward: Vec2,
}

impl Projection {
    fn mounted(sensor: Sensor) -> Self {
        let mount = sensor.mount();
        Self { center: mount.center(), forward: mount.forward() }
    }

    fn project(self, raw: Vec2) -> Vec2 {
        self.center + self.offset(raw)
    }

    fn offset(self, raw: Vec2) -> Vec2 {
        self.forward.perp() * raw.x + self.forward * raw.y
    }
}

#[derive(Clone, Copy)]
struct Alignment {
    multiplier: Vec2,
    shift: Vec2,
}

impl Default for Alignment {
    fn default() -> Self {
        Self { multiplier: Vec2::X, shift: Vec2::ZERO }
    }
}

impl Alignment {
    fn map(self, position: Vec2) -> Vec2 {
        self.multiplier.rotate(position) + self.shift
    }

    fn fit(samples: &[Pair], mount: Vec2) -> Self {
        let mut fit = Self::default();
        for pass in 0..5 {
            let weighted = || {
                samples.iter().map(move |pair| {
                    let residual = fit.map(pair.base).distance(pair.target);
                    let weight = if pass == 0 { pair.weight } else { pair.weight * 0.45 / residual.max(0.45) };
                    (pair, weight)
                })
            };
            let (source, target, total) =
                weighted().fold((Vec2::ZERO, Vec2::ZERO, 0.0), |(source, target, sum), (pair, weight)| {
                    (source + pair.base * weight, target + pair.target * weight, sum + weight)
                });
            if total <= 0.0 {
                break;
            }
            let (source, target) = (source / total, target / total);
            let (alignment, source_spread, target_spread) =
                weighted().fold((Vec2::ZERO, 0.0, 0.0), |(sum, source_spread, target_spread), (pair, weight)| {
                    let a = pair.base - source;
                    let b = pair.target - target;
                    (
                        sum + weight * vec2(a.dot(b), a.perp_dot(b)),
                        source_spread + weight * a.length_squared(),
                        target_spread + weight * b.length_squared(),
                    )
                });
            // A stationary mark can refine the origin. A spread of landmarks is needed for angle and scale.
            let multiplier = if samples.len() >= 3 && source_spread.min(target_spread) / total >= 0.30 {
                let measured = (alignment + Vec2::X * 0.25) / (source_spread + 0.25);
                let angle = measured.to_angle();
                Vec2::from_angle(angle) * measured.length().clamp(0.70, 1.35)
            } else {
                Vec2::X
            };
            let shift = target - multiplier.rotate(source);
            let confidence = total / (total + 0.35);
            let mount_delta = (multiplier.rotate(mount) + shift - mount).clamp_length_max(2.0) * confidence;
            fit = Self { multiplier, shift: mount + mount_delta - multiplier.rotate(mount) };
        }
        fit
    }
}

#[derive(Clone, Copy)]
struct Pair {
    base: Vec2,
    target: Vec2,
    weight: f32,
}

fn pairs(mount: Projection, sensor: Sensor, sessions: &[Arc<SessionData>]) -> Vec<Pair> {
    let mut age = 0i32;
    let mut pairs = Vec::new();
    for session in sessions.iter().rev() {
        let start = pairs.len();
        pairs.extend(session.points.iter().filter(|point| point.sensor == sensor).filter_map(|point| {
            Some(Pair {
                base: mount.project(point.raw),
                target: point.label?.position,
                weight: point.weight * 0.92f32.powi(age).max(0.25),
            })
        }));
        age += i32::from(pairs.len() > start);
    }
    pairs
}

/// A persistent change needs independent landmarks that predict each other's positions.
/// Nearby repeats can help the estimate without counting as new landmarks.
pub(super) fn active_start(sensor: Sensor, sessions: &[Arc<SessionData>]) -> usize {
    let mount = Projection::mounted(sensor);
    let mut active = 0;
    for end in 1..sessions.len() {
        let fresh = pairs(mount, sensor, &sessions[end..=end]);
        if fresh.is_empty() {
            continue;
        }
        let prior = pairs(mount, sensor, &sessions[active..end]);
        let baseline = Alignment::fit(&prior, mount.center);
        let mut errors: Vec<_> = fresh.iter().map(|p| baseline.map(p.base).distance(p.target)).collect();
        errors.sort_by(f32::total_cmp);
        if errors[errors.len() / 2] < 0.55 {
            continue;
        }

        for split in (active + 1..=end)
            .rev()
            .filter(|&index| sessions[index].points.iter().any(|point| point.sensor == sensor && point.label.is_some()))
            .take(4)
        {
            let recent = pairs(mount, sensor, &sessions[split..=end]);
            let mut landmarks: Vec<Pair> = Vec::new();
            for pair in recent {
                if landmarks.iter().all(|other| pair.target.distance(other.target) >= 0.55) {
                    landmarks.push(pair);
                    if landmarks.len() == 12 {
                        break;
                    }
                }
            }
            if landmarks.len() < 4 {
                continue;
            }
            let older = pairs(mount, sensor, &sessions[active..split]);
            if older.len() < 3 {
                continue;
            }
            let old = Alignment::fit(&older, mount.center);
            let mut before = Vec::new();
            let mut after = Vec::new();
            for (index, pair) in landmarks.iter().enumerate() {
                let training: Vec<_> =
                    landmarks.iter().enumerate().filter_map(|(i, &point)| (i != index).then_some(point)).collect();
                let updated = Alignment::fit(&training, mount.center);
                before.push(old.map(pair.base).distance(pair.target));
                after.push(updated.map(pair.base).distance(pair.target));
            }
            before.sort_by(f32::total_cmp);
            after.sort_by(f32::total_cmp);
            let check = landmarks.len() * 3 / 4;
            if before[landmarks.len() / 2] >= 0.70 && after[check] <= 0.45 && after[check] < 0.55 * before[check] {
                active = split;
                break;
            }
        }
    }
    active
}

fn measurement_noise(sensor: Sensor, sessions: &[Arc<SessionData>]) -> Vec2 {
    let mut recordings = Vec::new();
    for session in sessions
        .iter()
        .rev()
        .filter(|session| session.points.iter().any(|point| point.sensor == sensor && point.label.is_some()))
        .take(12)
    {
        let mut marks = BTreeMap::<_, Vec<Vec2>>::new();
        for point in session.points.iter().filter(|point| point.sensor == sensor) {
            if let Some(label) = point.label {
                let mark = (label.position * 20.0).round().as_ivec2().to_array();
                marks.entry((mark, label.posture as usize)).or_default().push(point.raw);
            }
        }
        let mut spreads = Vec::new();
        for measurements in marks.values().filter(|measurements| measurements.len() >= 3) {
            let axis = measurements[0].normalize_or(Vec2::Y);
            // Use a common bearing reference so points near ±π share a single cluster.
            let mut polar: Vec<_> =
                measurements.iter().map(|raw| vec2(raw.length(), axis.perp_dot(*raw).atan2(axis.dot(*raw)))).collect();
            let center = coordinate_median(&mut polar);
            if center.x < 0.35 {
                continue;
            }
            for report in &mut polar {
                *report = (*report - center).abs();
            }
            let spread = coordinate_median(&mut polar) / 0.6745;
            spreads.push(spread.clamp(vec2(0.06, 0.025), vec2(0.50, 0.25)));
        }
        if !spreads.is_empty() {
            recordings.push(coordinate_median(&mut spreads));
        }
    }
    if recordings.is_empty() {
        return DEFAULT_NOISE;
    }
    let count = recordings.len() as f32;
    DEFAULT_NOISE.lerp(coordinate_median(&mut recordings), count / (count + 2.0))
}

#[derive(Clone, Copy)]
struct PostureEstimate {
    center: Vec2,
    spread: Vec2,
}

impl PostureEstimate {
    fn fit(mut heights: Vec<Vec2>) -> Option<Self> {
        if heights.len() < 2 {
            return None;
        }
        let center = coordinate_median(&mut heights);
        for height in &mut heights {
            *height = (*height - center).abs();
        }
        let spread = coordinate_median(&mut heights).clamp(Vec2::splat(0.12), Vec2::splat(0.42));
        Some(Self { center, spread })
    }

    fn distance(self, height: Vec2) -> f32 {
        ((height - self.center) / self.spread).length()
    }
}

#[derive(Clone)]
pub(super) struct Fit {
    mount: Projection,
    alignment: Alignment,
    residuals: Vec<Pair>,
    postures: [Option<PostureEstimate>; 3],
    delay: f32,
    noise: Vec2,
}

impl Fit {
    pub(super) fn train(sensor: Sensor, sessions: &[Arc<SessionData>]) -> Self {
        let mount = Projection::mounted(sensor);
        let pairs = pairs(mount, sensor, sessions);
        let alignment = Alignment::fit(&pairs, mount.center);
        let residuals = pairs
            .into_iter()
            .map(|pair| {
                let global = alignment.map(pair.base);
                Pair { target: (pair.target - global).clamp_length_max(0.65), ..pair }
            })
            .collect();
        // Each session contributes at most one robust height measurement per posture. Repeating one
        // standing location for a minute shouldn't drown out lying or sitting from a different session.
        let postures = POSTURES.map(|posture| {
            let heights = sessions
                .iter()
                .filter_map(|session| {
                    let mut heights: Vec<_> = session
                        .points
                        .iter()
                        .filter_map(|point| {
                            (point.sensor == sensor && point.label?.posture == posture)
                                .then_some(point.height)
                                .flatten()
                        })
                        .collect();
                    (!heights.is_empty()).then(|| coordinate_median(&mut heights))
                })
                .collect();
            PostureEstimate::fit(heights)
        });
        let mut delays: Vec<_> = sessions.iter().filter_map(|session| session.delay[sensor as usize]).collect();
        delays.sort_by(f32::total_cmp);
        let delay = delays.get(delays.len() / 2).copied().unwrap_or_default();
        Self { mount, alignment, residuals, postures, delay, noise: measurement_noise(sensor, sessions) }
    }

    pub(super) fn map(&self, raw: Vec2) -> Vec2 {
        let base = self.mount.project(raw);
        let mut estimate = Vec2::ZERO;
        for _ in 0..2 {
            let (sum, weight) = self.residuals.iter().fold((Vec2::ZERO, 1.0), |(sum, weight), pair| {
                let distance = pair.base.distance(base);
                let influence = (1.0 - distance / 1.5).max(0.0).powi(2);
                let w = influence * pair.weight * 0.24 / pair.target.distance(estimate).max(0.24);
                (sum + pair.target * w, weight + w)
            });
            estimate = sum / weight;
        }
        self.alignment.map(base) + estimate.clamp_length_max(0.45)
    }

    pub(super) const fn matching_radius(&self) -> f32 {
        if self.residuals.is_empty() { 3.0 } else { 2.2 }
    }

    pub(super) fn height_cost(&self, posture: Posture, height: Option<Vec2>) -> f32 {
        height
            .zip(self.postures[posture as usize])
            .map_or(0.0, |(height, model)| 0.06 * model.distance(height).min(5.0))
    }

    pub(super) fn posture(&self, height: Vec2) -> Option<Posture> {
        let mut choices = POSTURES
            .into_iter()
            .filter_map(|posture| Some((self.postures[posture as usize]?.distance(height), posture)))
            .collect::<Vec<_>>();
        choices.sort_unstable_by(|left, right| left.0.total_cmp(&right.0));
        let [(best, posture), (second, _), ..] = choices.as_slice() else { return None };
        (*best <= 2.8 && second - best >= 0.7).then_some(*posture)
    }

    pub(super) fn noise(&self, raw: Vec2) -> Noise {
        let offset = self.mount.offset(raw);
        let radial = self.alignment.multiplier.rotate(offset).normalize_or(self.mount.forward);
        let deviation = vec2(self.noise.x, self.noise.y * raw.length().min(12.0)) * self.alignment.multiplier.length();
        Noise::new(radial, deviation.clamp(vec2(0.06, 0.09), vec2(0.55, 0.70)))
    }

    pub(super) const fn delay(&self) -> f32 {
        self.delay
    }
}

pub(super) fn coordinate_median(values: &mut [Vec2]) -> Vec2 {
    let middle = values.len() / 2;
    values.sort_unstable_by(|a, b| a.x.total_cmp(&b.x));
    let x = values[middle].x;
    values.sort_unstable_by(|a, b| a.y.total_cmp(&b.y));
    vec2(x, values[middle].y)
}
