//! A perspective camera pointed straight down at the floor plan.
use isthmus_2d::prelude::*;

const FOCAL_FACTOR: f32 = 1.35;

#[derive(Clone, Copy, PartialEq, ShaderData)]
pub struct Perspective {
    target: Vec2,
    metres_per_pixel: f32,
    /// Height of the camera above the floor.
    height: f32,
}

impl Perspective {
    pub fn new(target: Vec2, metres_per_pixel: f32, viewport: Vec2) -> Self {
        Self { target, metres_per_pixel, height: metres_per_pixel * viewport.max_element().max(1.0) * FOCAL_FACTOR }
    }

    /// Plan point beneath the fragment, the height sweep along its sightline, and local antialiasing width.
    pub fn sightline(self, offset: Vec2) -> (Vec2, Vec2, f32) {
        let ground = offset * self.metres_per_pixel;
        (self.target + ground, ground / self.height, self.metres_per_pixel)
    }

    pub fn project(self, point: Vec2) -> (Vec2, f32) {
        self.project_at(point, 0.0)
    }

    pub(super) fn project_rect(self, rect: Rect, size: Vec2) -> Rect {
        Rect::new(size * 0.5 + self.project(rect.min).0, size * 0.5 + self.project(rect.max).0)
    }

    pub fn project_at(self, point: Vec2, height: f32) -> (Vec2, f32) {
        let offset = point - self.target;
        let scale = (self.metres_per_pixel * (1.0 - height / self.height)).recip();
        (offset * scale, scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_projection() {
        let viewport = vec2(1200.0, 900.0);
        let view = Perspective::new(vec2(1.2, -1.0), 0.009, viewport);
        let screen = vec2(120.0, -310.0);
        let (world, ..) = view.sightline(screen);
        assert!(view.project(world).0.distance(screen) < 0.001);
        let (north, north_sweep, north_scale) = view.sightline(-Vec2::Y * 300.0);
        let (south, south_sweep, south_scale) = view.sightline(Vec2::Y * 300.0);
        assert!(((north + south) * 0.5).distance(view.target) < 0.001);
        assert!((north_scale - south_scale).abs() < f32::EPSILON);
        assert!((north_sweep + south_sweep).length() < 0.001);
        assert_eq!(view.sightline(Vec2::ZERO).1, Vec2::ZERO);
    }
}
