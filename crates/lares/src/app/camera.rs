use crate::render::Perspective;
use isthmus::glam::Vec2;

const MIN_DISTANCE: f32 = 1.0;
const MAX_FIT_SCALE: f32 = 1.45;

#[derive(Clone, Copy, PartialEq)]
pub struct Camera {
    pub target: Vec2,
    /// Vertical span in metres at the plan's native aspect ratio.
    pub distance: f32,
    plan_aspect: f32,
    max_distance: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self { target: Vec2::ZERO, distance: 10.0, plan_aspect: 1.0, max_distance: 10.0 * MAX_FIT_SCALE }
    }
}

impl Camera {
    pub fn fit((min, max): (Vec2, Vec2)) -> Self {
        let size = (max - min).max(Vec2::ONE);
        let distance = size.y * 1.27;
        Self {
            target: (min + max) * 0.5,
            distance,
            plan_aspect: size.x / size.y,
            max_distance: distance * MAX_FIT_SCALE,
        }
    }

    pub fn perspective(self, viewport: Vec2) -> Perspective {
        let metres_per_pixel = self.distance / viewport.y.max(1.0).min(viewport.x.max(1.0) / self.plan_aspect);
        Perspective::new(self.target, metres_per_pixel, viewport)
    }

    pub fn pan(&mut self, from: Vec2, to: Vec2, viewport: Vec2) {
        self.target = self.perspective(viewport).sightline(from - to).0;
    }

    pub fn zoom(&mut self, amount: f32) {
        self.distance = (self.distance * (amount * 0.12).exp()).clamp(MIN_DISTANCE, self.max_distance);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panning_keeps_the_grabbed_floor_point_under_the_pointer() {
        let mut camera = Camera::default();
        let viewport = Vec2::new(820.0, 1280.0);
        let from = Vec2::new(250.0, 890.0);
        let to = Vec2::new(370.0, 829.0);
        let (anchor, ..) = camera.perspective(viewport).sightline(from - viewport * 0.5);
        camera.pan(from, to, viewport);
        let (current, ..) = camera.perspective(viewport).sightline(to - viewport * 0.5);
        assert!(current.distance(anchor) < 0.001);
    }
}
