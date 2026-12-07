//! Map badges for the recycling and general-waste collection dates.
use super::{Frame, draw_text};
use crate::{
    net::BinDays,
    render::{Globals, surface::Mark},
};
use isthmus::prelude::*;
use isthmus_2d::{Line, Rect};

pub(in crate::render) fn collections(
    frame: &mut Frame<'_>,
    days: BinDays,
    globals: Globals,
    size: Vec2,
    collection_bins: &[Option<Mark>; 2],
) {
    for (bin, days) in collection_bins.iter().zip([days.blue, days.black]) {
        let (Some(bin), Some(days)) = (bin, days) else { continue };
        let (center, scale) = globals.camera.project_at(bin.quad.center, bin.top);
        let center = size * 0.5 + center;
        let width = bin.quad.size.x * scale;
        if Rect::new(Vec2::ZERO, size).expanded(width).contains(center) {
            let label = days.to_string();
            let line = Line::new(&label, (width * 0.62).clamp(9.0, 42.0), 750.0);
            draw_text(frame, line.centered(center), vec4(0.94, 0.97, 1.0, 1.0));
        }
    }
}
