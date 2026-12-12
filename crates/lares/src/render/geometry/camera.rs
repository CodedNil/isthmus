//! A fixed perspective that fits the floor plan to the window.
use crate::render::surface::WALL_TOP;
use isthmus_2d::prelude::*;

const FOCAL_FACTOR: f32 = 1.7;

#[derive(Clone, Copy, PartialEq, ShaderData)]
pub struct Perspective {
    center: Vec2,
    origin: Vec2,
    /// The plan's positive x axis on screen, quarter-turned in portrait.
    axis: Vec2,
    /// Metres per pixel on the floor.
    scale: f32,
    height: f32,
    pub viewport: Vec2,
}

impl Perspective {
    pub fn fit(bounds: Rect, viewport: Vec2) -> Self {
        Self::fit_with_footer(bounds, viewport, 0.0)
    }

    pub fn fit_with_footer(bounds: Rect, viewport: Vec2, footer: f32) -> Self {
        let viewport = viewport.max(Vec2::ONE);
        let size = bounds.size().max(Vec2::splat(0.01));
        let rotated = viewport.y > viewport.x;
        let axis = if rotated { Vec2::NEG_Y } else { Vec2::X };
        let size_on_screen = if rotated { vec2(size.y, size.x) } else { size };
        let short_side = viewport.min_element();
        let edge = (short_side * 0.035).min(32.0);
        // Leave room above the walls for both forecast rows even while weather is loading.
        let top = if viewport.x >= 270.0 && viewport.y >= 240.0 { edge + 74.0 } else { edge };
        let available = (viewport - vec2(2.0 * edge, top + edge + footer)).max(Vec2::ONE);
        let height = WALL_TOP + size.max_element() * FOCAL_FACTOR;
        let scale = (size_on_screen / available).max_element() / (1.0 - WALL_TOP / height);
        let origin = vec2(viewport.x * 0.5, top + available.y * 0.5);
        Self { center: bounds.center(), origin, axis, scale, height, viewport }
    }

    /// Plan point beneath the pixel, the height sweep along its sightline, and local antialiasing width.
    pub fn sightline(self, pixel: Vec2) -> (Vec2, Vec2, f32) {
        let offset = (pixel - self.origin) * self.scale;
        let ground = vec2(offset.dot(self.axis), offset.dot(self.axis.perp()));
        (self.center + ground, ground / self.height, self.scale)
    }

    pub fn direction(self, offset: Vec2) -> Vec2 {
        self.axis * offset.x + self.axis.perp() * offset.y
    }

    /// The pixel over a plan point at some height, and the pixels per metre there.
    pub fn project(self, point: Vec2, height: f32) -> (Vec2, f32) {
        let scale = (self.scale * (1.0 - height / self.height)).recip();
        (self.origin + self.direction(point - self.center) * scale, scale)
    }

    pub fn project_rect(self, rect: Rect, height: f32) -> Rect {
        let a = self.project(rect.min, height).0;
        let b = self.project(rect.max, height).0;
        Rect::new(a.min(b), a.max(b))
    }

    /// Orients a footprint's dimensions to match the plan.
    pub fn footprint(self, size: Vec2) -> Vec2 {
        self.direction(size).abs()
    }

    pub const fn screen(self) -> Rect {
        Rect::new(Vec2::ZERO, self.viewport)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_and_rotates_with_the_viewport() {
        let bounds = Rect::new(vec2(-5.0, -3.0), vec2(6.0, 4.0));
        for (viewport, axis) in [
            (vec2(1280.0, 820.0), Vec2::X),
            (vec2(820.0, 1280.0), Vec2::NEG_Y),
            (vec2(820.0, 820.0), Vec2::X),
            (vec2(390.0, 844.0), Vec2::NEG_Y),
            (vec2(844.0, 390.0), Vec2::X),
        ] {
            let view = Perspective::fit(bounds, viewport);
            let roof = view.project_rect(bounds, WALL_TOP);
            assert!(view.screen().contains(roof.min) && view.screen().contains(roof.max));
            assert!(roof.min.y >= 80.0);
            assert!((roof.center().x - viewport.x * 0.5).abs() < 0.001);
            let from = view.project(bounds.center(), WALL_TOP).0;
            let to = view.project(bounds.center() + Vec2::X, WALL_TOP).0;
            assert!((to - from).normalize().distance(axis) < 0.001);

            let pixel = viewport * vec2(0.31, 0.67);
            let (ground, sweep, _) = view.sightline(pixel);
            for height in [0.0, WALL_TOP] {
                assert!(view.project(ground - sweep * height, height).0.distance(pixel) < 0.001);
            }
        }
    }
}
