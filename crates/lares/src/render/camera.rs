//! A perspective camera pointed straight down at the floor plan.
use isthmus_2d::prelude::*;

const MAX_FIT_SCALE: f32 = 1.45;
const FOCAL_FACTOR: f32 = 1.35;

#[derive(Clone, Copy, PartialEq)]
pub struct Camera {
    pub target: Vec2,
    /// Vertical span in metres at the plan's native aspect ratio.
    pub distance: f32,
    plan_aspect: f32,
    max_distance: f32,
}

impl Camera {
    pub fn fit(bounds: Rect) -> Self {
        let size = bounds.size();
        let distance = size.y * 1.27;
        Self { target: bounds.center(), distance, plan_aspect: size.x / size.y, max_distance: distance * MAX_FIT_SCALE }
    }

    pub fn perspective(self, viewport: Vec2) -> Perspective {
        let scale = self.distance / viewport.y.max(1.0).min(viewport.x.max(1.0) / self.plan_aspect);
        let height = scale * viewport.max_element().max(1.0) * FOCAL_FACTOR;
        Perspective { target: self.target, scale, height, viewport }
    }

    pub fn pan(&mut self, from: Vec2, to: Vec2, viewport: Vec2) {
        self.target += (from - to) * self.perspective(viewport).scale;
    }

    pub fn zoom(&mut self, amount: f32) {
        self.distance = (self.distance * (amount * 0.12).exp()).clamp(1.0, self.max_distance);
    }
}

/// The camera over a viewport, between pixels and metres on the plan.
#[derive(Clone, Copy, PartialEq, ShaderData)]
pub struct Perspective {
    target: Vec2,
    /// Metres per pixel on the floor.
    scale: f32,
    /// Height of the camera above the floor.
    height: f32,
    pub viewport: Vec2,
}

impl Perspective {
    /// Plan point beneath the pixel, the height sweep along its sightline, and local antialiasing width.
    pub fn sightline(self, pixel: Vec2) -> (Vec2, Vec2, f32) {
        let ground = (pixel - self.viewport * 0.5) * self.scale;
        (self.target + ground, ground / self.height, self.scale)
    }

    /// The pixel over a plan point at some height, and the pixels per metre there.
    pub fn project(self, point: Vec2, height: f32) -> (Vec2, f32) {
        let scale = (self.scale * (1.0 - height / self.height)).recip();
        (self.viewport * 0.5 + (point - self.target) * scale, scale)
    }

    pub fn project_rect(self, rect: Rect) -> Rect {
        Rect::new(self.project(rect.min, 0.0).0, self.project(rect.max, 0.0).0)
    }

    pub const fn screen(self) -> Rect {
        Rect::new(Vec2::ZERO, self.viewport)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_and_pan() {
        let viewport = vec2(820.0, 1280.0);
        let mut camera = Camera::fit(Rect::new(vec2(-5.0, -3.0), vec2(6.0, 4.0)));
        let (from, to) = (vec2(250.0, 890.0), vec2(370.0, 829.0));
        let view = camera.perspective(viewport);
        let (anchor, sweep, _) = view.sightline(from);
        assert!(view.project(anchor, 0.0).0.distance(from) < 0.001);
        assert!(sweep.x < 0.0 && sweep.y > 0.0);
        assert_eq!(view.sightline(viewport * 0.5).1, Vec2::ZERO);
        camera.pan(from, to, viewport);
        assert!(camera.perspective(viewport).sightline(to).0.distance(anchor) < 0.001);
    }
}
