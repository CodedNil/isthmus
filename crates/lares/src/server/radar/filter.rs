//! A robust constant-velocity filter for the firmware's target reports.
use glam::{Mat2, Vec2};

pub(in crate::server) const REACQUIRE_SECONDS: f32 = 2.5;

#[derive(Clone, Copy)]
pub(in crate::server) struct Noise(Mat2);

impl Noise {
    pub(in crate::server) fn new(radial: Vec2, deviation: Vec2) -> Self {
        let basis = Mat2::from_cols(radial, radial.perp());
        Self(basis * Mat2::from_diagonal(deviation * deviation) * basis.transpose())
    }

    pub(in crate::server) fn along(self, direction: Vec2) -> f32 {
        let axis = direction.normalize_or(Vec2::X);
        axis.dot(self.0 * axis).sqrt()
    }
}

#[derive(Clone, Copy)]
pub(in crate::server) struct Motion {
    pub position: Vec2,
    pub velocity: Vec2,
    pub consistent: bool,
    pub previous: Option<Vec2>,
    measured: Vec2,
    step: Vec2,
    // The position, position/velocity, and velocity blocks of the covariance.
    covariance: [Mat2; 3],
    pending: Option<Vec2>,
    held_for: f32,
    walking: bool,
}

impl Motion {
    pub(in crate::server) const fn usable(&self) -> bool {
        self.pending.is_none()
    }

    pub(in crate::server) const fn interrupt(&mut self) {
        self.velocity = Vec2::ZERO;
        self.step = Vec2::ZERO;
        self.pending = None;
        self.held_for = 0.0;
        self.walking = false;
    }

    pub(in crate::server) const fn new(position: Vec2, noise: Noise) -> Self {
        Self {
            position,
            velocity: Vec2::ZERO,
            consistent: false,
            previous: None,
            measured: position,
            step: Vec2::ZERO,
            covariance: [noise.0, Mat2::ZERO, noise.0],
            pending: None,
            held_for: 0.0,
            walking: false,
        }
    }

    pub(in crate::server) fn update(mut self, measured: Vec2, dt: f32, noise: Noise) -> Self {
        if !(0.12..=REACQUIRE_SECONDS).contains(&dt) {
            return Self::new(measured, noise);
        }

        let dt = (dt + self.held_for).min(REACQUIRE_SECONDS);
        let step = measured - self.measured;
        let prediction = self.position + self.velocity * dt;
        let error = measured - prediction;
        // Hold one implausible report. A second report near it can re-establish an
        // ID that the firmware reassigned, without inventing a path between them.
        if error.length() > 1.6 * dt + 3.0 * noise.along(error) {
            if let Some(pending) = self.pending.filter(|pending| pending.distance(measured) <= 0.50) {
                let mut fresh = Self::new(measured, noise);
                fresh.previous = Some(pending);
                return fresh;
            }
            self.pending = Some(measured);
            self.held_for = dt;
            self.previous = None;
            self.step = Vec2::ZERO;
            self.consistent = false;
            return self;
        }

        let step_noise = noise.along(step);
        let moving = step.length() >= (2.2 * step_noise).max(0.25);
        let consistent = moving
            && self.step.length() >= (2.2 * noise.along(self.step)).max(0.25)
            && step.dot(self.step) > 0.80 * step.length() * self.step.length();
        let walking = moving && (consistent || self.walking || step.length() >= (4.0 * step_noise).max(0.65));

        let (position, velocity, covariance) = if walking && !self.walking {
            // A clear departure should show up on the first usable report.
            (measured, step / dt, [noise.0, Mat2::ZERO, noise.0])
        } else {
            let persistence = if walking { 1.0 } else { 0.25 };
            let velocity = self.velocity * persistence;
            let prediction = self.position + velocity * dt;
            let innovation = measured - prediction;
            let q = Mat2::IDENTITY * if walking { 0.40 } else { 0.006 };
            let [p, cross, v] = self.covariance;
            let cross = cross * persistence;
            let v = v * persistence * persistence;
            let p = p + dt * (cross + cross.transpose() + dt * v) + q * dt.powi(4) * 0.25;
            let cross = cross + dt * v + q * dt.powi(3) * 0.5;
            let v = v + q * dt * dt;
            let limit = if walking { 0.60 } else { 2.2 * noise.along(innovation) };
            let r = noise.0 * (innovation.length() / limit).max(1.0).powi(2);
            let precision = (p + r).inverse();
            let gain = p * precision;
            let speed_gain = cross.transpose() * precision;
            let position_covariance = p - gain * p;
            let speed_covariance = v - speed_gain * cross;
            (prediction + gain * innovation, velocity + speed_gain * innovation, [
                (position_covariance + position_covariance.transpose()) * 0.5,
                cross - gain * cross,
                (speed_covariance + speed_covariance.transpose()) * 0.5,
            ])
        };

        Self {
            position,
            velocity: velocity.clamp_length_max(3.3),
            consistent: walking && consistent,
            previous: (dt >= 0.35 && self.pending.is_none()).then_some(self.position),
            measured,
            step,
            covariance,
            pending: None,
            held_for: 0.0,
            walking,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::vec2;

    #[test]
    fn stationary_jitter_and_one_ghost_do_not_move_the_track() {
        let noise = Noise::new(Vec2::X, Vec2::splat(0.20));
        let mut estimate = Motion::new(vec2(0.12, -0.12), noise);
        for i in 0..20 {
            let error = if i % 2 == 0 { -0.16 } else { 0.16 };
            estimate = estimate.update(vec2(error, -error), 1.0, noise);
            assert!(!estimate.consistent);
        }
        assert!(estimate.position.length() < 0.10);
        let ghost = estimate.update(vec2(5.0, -5.0), 1.0, noise);
        assert_eq!(ghost.position, estimate.position);
        assert!(ghost.previous.is_none());
        let next = ghost.update(Vec2::ZERO, 1.0, noise);
        assert!(next.position.length() < 0.10);
        assert!(!next.consistent);
    }

    #[test]
    fn suppresses_the_noisier_axis_more_after_settling() {
        let radial = vec2(0.6, 0.8);
        let noise = Noise::new(radial, vec2(0.08, 0.40));
        let mut estimate = Motion::new(Vec2::ZERO, noise);
        for _ in 0..10 {
            estimate = estimate.update(Vec2::ZERO, 1.0, noise);
        }
        let range_error = estimate.update(0.15 * radial, 1.0, noise);
        let bearing_error = estimate.update(0.15 * radial.perp(), 1.0, noise);
        assert!(range_error.position.length() > 2.0 * bearing_error.position.length());
        assert!(range_error.position.dot(radial.perp()).abs() < 0.001);
    }
}
