//! Hover history for the STARKVIND particle sensors.
use super::{Frame, Globals, Perspective, PowerGraph, Scene, draw_text, fit_line, history};
use crate::net::Purifier;
use isthmus::prelude::*;
use isthmus_2d::Rect;

#[derive(Clone, Copy, Default, PartialEq, ShaderData)]
pub struct Hover {
    slot: u32,
    amount: f32,
    probe: f32,
}

fn anchor(scene: &Scene, fan: Purifier, camera: Perspective, size: Vec2) -> Option<(Vec2, f32)> {
    let (center, radius) = scene.control_marker(camera, scene.purifiers[fan as usize]?);
    Some((center + size * 0.5, radius.max(13.0)))
}

fn layout(center: Vec2, radius: f32, size: Vec2, opacity: f32) -> Option<PowerGraph> {
    let width = (size.x - 18.0).min(328.0);
    let side = if center.x <= size.x * 0.5 { 1.0 } else { -1.0 };
    let center = center + Vec2::X * side * (radius + width * 0.5 + 7.0);
    PowerGraph::new(Rect::from_center_size(center, Vec2::ZERO), size, opacity)
}

impl Hover {
    fn opacity(self) -> f32 {
        self.amount * self.amount * (3.0 - 2.0 * self.amount)
    }

    pub(crate) fn advance(&mut self, scene: &Scene, camera: Perspective, size: Vec2, pointer: Option<Vec2>, dt: f32) {
        let over_fan = pointer.and_then(|point| {
            Purifier::ALL.into_iter().find(|&fan| {
                anchor(scene, fan, camera, size).is_some_and(|(center, radius)| center.distance(point) <= radius)
            })
        });
        if let Some(fan) = over_fan {
            self.slot = fan as u32;
        }
        let fan = Purifier::ALL[self.slot as usize];
        let center = anchor(scene, fan, camera, size);
        let graph = center.and_then(|(center, radius)| layout(center, radius, size, self.opacity()));
        let keep = self.amount > 0.0
            && pointer.zip(graph.as_ref()).zip(center).is_some_and(|((point, graph), (center, radius))| {
                let near = point.y >= center.y - radius && point.y <= center.y + radius;
                let edge = center.x.clamp(graph.panel.min.x, graph.panel.max.x);
                graph.panel.expanded(5.0).contains(point)
                    || near && (edge.min(center.x) - radius..=edge.max(center.x) + radius).contains(&point.x)
            });
        let step = dt / 0.24;
        self.amount =
            (self.amount + if graph.is_some() && (over_fan.is_some() || keep) { step } else { -step }).clamp(0.0, 1.0);
        self.probe = pointer
            .zip(graph)
            .filter(|(point, graph)| graph.plot.contains(*point))
            .map_or(-1.0, |(point, graph)| graph.time_at(point));
    }
}

fn reading_text(value: f32) -> String {
    format!("{value:.0} µg/m³")
}

pub(super) fn draw(frame: &mut Frame<'_>, scene: &Scene, globals: Globals, size: Vec2) {
    let hover = globals.air_quality;
    let opacity: f32 = hover.opacity();
    if opacity <= 0.0 {
        return;
    }
    let fan = Purifier::ALL[hover.slot as usize];
    let Some((center, radius)) = anchor(scene, fan, globals.camera, size) else { return };
    let Some(graph) = layout(center, radius, size, opacity) else { return };
    graph.draw_panel(frame, opacity);

    let reading = &scene.particulates[fan as usize];
    let extent = graph.panel.size();
    let left = graph.plot.min.x;
    let right = graph.plot.max.x;
    let top = graph.panel.min.y;
    let ink = vec4(0.83, 0.94, 0.92, opacity);
    let accent = vec4(0.55, 0.93, 0.95, opacity);
    let title = match fan {
        Purifier::Lounge => "Lounge PM2.5",
        Purifier::Bedroom => "Bedroom PM2.5",
    };
    let current = reading.current.map_or_else(|| "Unavailable".into(), reading_text);
    let label_size = (extent.y * 0.062).clamp(8.0, 13.0);
    let title_size = (extent.y * 0.082).clamp(9.0, 17.0);
    let title_y = top + extent.y * 0.086;
    let caption_y = top + extent.y * 0.186;
    let half_width = graph.plot.size().x * 0.48;
    let title = fit_line(title, title_size, 690.0, half_width);
    let current = fit_line(&current, title_size, 750.0, half_width);
    draw_text(frame, title.at(vec2(left, title_y)), ink);
    draw_text(frame, current.at(Vec2::ZERO).right(vec2(right, title_y)), accent);

    let common_max = scene
        .particulates
        .iter()
        .flat_map(|reading| {
            reading.current.into_iter().chain(reading.history.iter().flatten().filter_map(|sample| sample.value))
        })
        .fold(15.0f32, f32::max);
    let ceiling: f32 = (common_max / 5.0).ceil() * 5.0;
    let history = reading.history.as_deref().unwrap_or_default();
    let curve = history::curve(history);
    history::draw(frame, &curve, graph.plot, vec2(0.0, ceiling), vec3(0.48, 0.87, 0.94), opacity, hover.probe);

    let inspected = (hover.probe >= 0.0).then(|| {
        let value = history::reading_at(history, hover.probe).map_or_else(|| "No reading".into(), reading_text);
        format!("{value} · {}", history::time_label(hover.probe))
    });
    let count = history.iter().filter(|sample| sample.value.is_some()).count();
    let caption = inspected.as_deref().unwrap_or_else(|| match count {
        0 if reading.history.is_none() => "Loading history…",
        0 => "No readings in the last 24 hours",
        1 => "1 recorded value in the last 24 hours",
        _ => "Last 24 hours",
    });
    let caption = fit_line(caption, label_size, 570.0, graph.plot.size().x * 0.75);
    let scale = format!("0–{ceiling:.0}");
    let scale = fit_line(&scale, label_size, 570.0, graph.plot.size().x * 0.22);
    draw_text(frame, caption.at(vec2(left, caption_y)), ink);
    draw_text(frame, scale.at(Vec2::ZERO).right(vec2(right, caption_y)), ink);

    let speed = scene.purifier_speed(fan);
    let fan_status = match (scene.purifier_in_auto(fan), speed) {
        (true, Some(level)) => format!("Auto · {:.0}%", level * 100.0),
        (true, None) => "Auto · speed unavailable".into(),
        (false, Some(level)) if level > 0.0 => format!("Fan · {:.0}%", level * 100.0),
        (false, Some(_)) => "Fan off".into(),
        (false, None) => "Fan unavailable".into(),
    };
    let footer = top + extent.y * 0.935;
    let status = fit_line(&fan_status, label_size, 570.0, half_width);
    draw_text(frame, status.at(vec2(left, footer)), ink);
    if reading.replace_filter {
        let filter = fit_line("Replace filter", label_size, 630.0, half_width);
        draw_text(frame, filter.at(Vec2::ZERO).right(vec2(right, footer)), vec4(1.0, 0.76, 0.47, opacity));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{home, render::SunSettings};

    #[test]
    fn chart_hover() {
        let scene = Scene::new_at(&home::rooms(), 0.0, SunSettings::default());
        let size = vec2(1200.0, 800.0);
        let camera = Perspective::new(Vec2::ZERO, 0.015, size);
        let (center, radius) = anchor(&scene, Purifier::Bedroom, camera, size).unwrap();
        let mut hover = Hover::default();
        hover.advance(&scene, camera, size, Some(center), 0.24);
        assert_eq!(hover.slot, Purifier::Bedroom as u32);
        assert!(hover.opacity() > 0.99);
        let graph = layout(center, radius, size, hover.opacity()).unwrap();
        hover.advance(&scene, camera, size, Some(graph.plot.center()), 0.1);
        assert!((hover.probe - 0.5).abs() < 0.001);
        hover.advance(&scene, camera, size, None, 0.24);
        assert!(hover.opacity() < 0.001);
    }
}
