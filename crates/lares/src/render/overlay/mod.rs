//! Map overlays and their shared labels and history cards.
use super::Frame;
use isthmus::prelude::*;
use isthmus_2d::{Line, Text};

pub(crate) mod air_quality;
pub(crate) mod airflow;
pub(super) mod badges;
pub(crate) mod dimmer;
pub(super) mod forecast;
pub(crate) mod heater;
pub(crate) mod history;
pub(crate) mod monitor;
pub(super) mod power;
pub(super) mod presence;

pub(super) fn draw_text(frame: &mut Frame<'_>, text: Text<'_>, color: Vec4) {
    frame.shader("plan text").with(text).shape(|_| text).fill(color);
}

pub(super) fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn fit_line(text: &str, size: f32, weight: f32, width: f32) -> Line {
    let line = Line::new(text, size, weight);
    if line.text.width > width { Line::new(text, size * width / line.text.width, weight) } else { line }
}
