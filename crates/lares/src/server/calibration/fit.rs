//! Fit a radar's planar alignment and posture measurements from labelled observations.
use super::{Evidence, SessionData};
use crate::{
    floor_plan::RoomId,
    protocol::{calibration::Posture, tracks::Sensor},
};
use glam::{Vec2, vec2};

const POSTURES: [Posture; 3] = [Posture::Standing, Posture::Sitting, Posture::Lying];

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
        self.center + self.forward.perp() * raw.x + self.forward * raw.y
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
            let (alignment, spread) = weighted().fold((Vec2::ZERO, 0.0), |(sum, spread), (pair, weight)| {
                let a = pair.base - source;
                let b = pair.target - target;
                (sum + weight * vec2(a.dot(b), a.perp_dot(b)), spread + weight * a.length_squared())
            });
            // A stationary mark can refine the origin. A spread of landmarks is needed for angle and scale.
            let multiplier = if samples.len() >= 3 && spread / total >= 0.30 {
                let measured = (alignment + Vec2::X * 0.25) / (spread + 0.25);
                let angle = measured.to_angle().clamp(-1.1, 1.1);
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
}

impl Fit {
    pub(super) fn train(sensor: Sensor, sessions: &[SessionData]) -> Self {
        let mount = Projection::mounted(sensor);
        let points = || sessions.iter().flat_map(|session| &session.points).filter(|point| point.sensor == sensor);
        let pairs: Vec<_> = points()
            .filter_map(|point| {
                Some(Pair { base: mount.project(point.raw), target: point.label?.position, weight: point.weight })
            })
            .collect();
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
        Self { mount, alignment, residuals, postures, delay }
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

pub(super) fn validation_score(
    fits: &[Fit; 3],
    observations: &[Evidence],
    room: impl Fn(Vec2) -> Option<RoomId>,
) -> Option<f32> {
    let mut errors = observations
        .iter()
        .filter_map(|point| {
            let target = point.label?.position;
            let mapped = fits[point.sensor as usize].map(point.raw);
            // A wrong room matters more than a small position error.
            let boundary = if room(target) == room(mapped) { 0.0 } else { 1.0 };
            Some(mapped.distance(target).min(3.0) + boundary)
        })
        .collect::<Vec<_>>();
    (!errors.is_empty()).then(|| {
        errors.sort_by(f32::total_cmp);
        0.55 * errors[errors.len() / 2] + 0.45 * errors[errors.len() * 4 / 5]
    })
}
