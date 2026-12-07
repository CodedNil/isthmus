//! Furniture and door motion driven by pointer hover or tracked presence.
use super::{App, approach};

/// How far a moving object is between its authored pose (0) and its moved one (1).
#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    amount: f32,
    dwell: f32,
}

impl App {
    /// Moves each moving object to its destination while its trigger holds, and back when it stops.
    pub fn advance_motion(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 0.1);
        let hovered = (self.hovering && !self.is_dragging()).then_some(self.viewport).and_then(|viewport| {
            let (ground, sweep, pixel) = self.camera.perspective(viewport).sightline(self.pointer - viewport * 0.5);
            let radius = (pixel * 13.0).clamp(0.15, 0.30);
            self.scene
                .movers()
                .iter()
                .enumerate()
                .filter_map(|(index, mover)| {
                    mover
                        .pointer_distance(&self.scene.objects[mover.index()], ground, sweep)
                        .map(|distance| (index, distance))
                })
                .filter(|&(_, distance)| distance <= radius)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(index, _)| index)
        });
        for (index, progress) in self.motion.iter_mut().enumerate() {
            let mover = &self.scene.movers()[index];
            let wanted = if mover.hinged() { hovered == Some(index) } else { mover.wanted(&self.presence) };
            progress.dwell = if wanted { progress.dwell + dt } else { 0.0 };
            let target = if wanted && progress.dwell >= mover.delay() { 1.0 } else { 0.0 };
            approach(&mut progress.amount, target, dt / mover.duration());
            self.scene.move_object(index, progress.amount);
        }
    }
}
