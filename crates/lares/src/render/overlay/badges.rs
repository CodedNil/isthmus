//! Map badges for the recycling and general-waste collection dates.
use super::{Frame, draw_text};
use crate::{
    home::Kind,
    render::{
        camera::Perspective,
        scene::Scene,
        surface::{FURNITURE, Mark},
    },
};
use isthmus_2d::prelude::*;

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
    for (bin, days) in [Kind::BlueBin, Kind::BlackBin].into_iter().zip(scene.home.bin_days) {
        let (Some(bin), Some(days)) = (scene.locate(bin), days) else { continue };
        let bin = Mark::new(scene.objects[bin], FURNITURE);
        let (center, scale) = camera.project(bin.quad.center, bin.top);
        let width = bin.quad.size.x * scale;
        if camera.screen().expanded(width).contains(center) {
            let line = Line::new(&days.to_string(), (width * 0.62).clamp(9.0, 42.0), 750.0);
            draw_text(frame, line.centered(center), vec4(0.94, 0.97, 1.0, 1.0));
        }
    }
}
