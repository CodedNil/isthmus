use super::{Perspective, Scene};
use isthmus::glam::{Vec2, vec2};
use isthmus_2d::Rect;

pub struct PowerGraph {
    pub panel: Rect,
    pub plot: Rect,
}

impl PowerGraph {
    pub fn floor_bounds(scene: &Scene, camera: Perspective, viewport: Vec2) -> Option<Rect> {
        let anchor = scene.power_meter?;
        let room = &scene.room_regions[scene.room_at(anchor)?];
        let inset = (camera.project(anchor).1 * 0.06).max(2.0);
        let min = viewport * 0.5 + camera.project(room.bounds.min).0 + inset;
        let max = viewport * 0.5 + camera.project(room.bounds.max).0 - inset;
        Some(Rect::new(min, max))
    }

    pub fn new(scene: &Scene, camera: Perspective, viewport: Vec2, progress: f32) -> Option<Self> {
        if viewport.x < 160.0 || viewport.y < 120.0 {
            return None;
        }
        let floor = Self::floor_bounds(scene, camera, viewport)?;
        let extent = floor.size().max(vec2(328.0, 208.0)).min(viewport - 18.0);
        let half = extent * 0.5;
        let center = floor.center().clamp(half + 8.0, viewport - half - 8.0);
        let panel = Rect::from_center_size(center, extent * (0.965 + 0.035 * progress));
        let plot =
            Rect::new(panel.min + panel.size() * vec2(0.065, 0.265), panel.min + panel.size() * vec2(0.935, 0.86));
        Some(Self { panel, plot })
    }

    pub fn time_at(&self, point: Vec2) -> f32 {
        ((point.x - self.plot.min.x) / self.plot.size().x).clamp(0.0, 1.0)
    }
}
