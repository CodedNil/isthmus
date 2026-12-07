//! Hover history for the STARKVIND particle sensors.
use super::{
    Frame, Overlays, Readout, draw_text, fit_line,
    history::{self, Panel},
};
use crate::{
    net::Purifier,
    render::{camera::Perspective, scene::Scene},
};
use isthmus_2d::prelude::*;

fn anchor(scene: &Scene, fan: Purifier, camera: Perspective) -> Option<(Vec2, f32)> {
    let (center, radius) = scene.marker(camera, scene.purifier(fan)?);
    Some((center, radius.max(13.0)))
}

/// The card beside a purifier, on the side with more room.
fn layout((center, radius): (Vec2, f32), viewport: Vec2, opacity: f32) -> Option<Panel> {
    let side = if center.x <= viewport.x * 0.5 { 1.0 } else { -1.0 };
    let center = center + Vec2::X * side * (radius + (viewport.x - 18.0).min(328.0) * 0.5 + 7.0);
    Panel::new(Rect::new(center, center), viewport, opacity)
}

pub fn advance(
    (fan, readout): &mut (Purifier, Readout),
    scene: &Scene,
    camera: Perspective,
    pointer: Option<Vec2>,
    dt: f32,
) {
    let over_fan = pointer.and_then(|point| {
        Purifier::ALL
            .into_iter()
            .find(|&fan| anchor(scene, fan, camera).is_some_and(|(center, radius)| center.distance(point) <= radius))
    });
    *fan = over_fan.unwrap_or(*fan);
    let anchor = anchor(scene, *fan, camera);
    let graph = anchor.and_then(|anchor| layout(anchor, camera.viewport, readout.opacity()));
    // Stay open while the pointer crosses from the fan to its card.
    let keep = readout.amount > 0.0
        && pointer.zip(graph).zip(anchor).is_some_and(|((point, graph), (center, radius))| {
            let edge = vec2(center.x.clamp(graph.panel.min.x, graph.panel.max.x), center.y);
            graph.panel.expanded(5.0).contains(point)
                || Rect::new(center.min(edge), center.max(edge)).expanded(radius).contains(point)
        });
    readout.fade(graph.is_some() && (over_fan.is_some() || keep), dt / 0.24);
    readout.probe =
        pointer.zip(graph).filter(|(point, graph)| graph.plot.contains(*point)).map(|(p, graph)| graph.time_at(p));
}

fn reading_text(value: f32) -> String {
    format!("{value:.0} µg/m³")
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, overlays: &Overlays) {
    let (fan, readout) = overlays.purifier;
    let opacity = readout.opacity();
    if opacity <= 0.0 {
        return;
    }
    let Some(graph) = anchor(scene, fan, camera).and_then(|anchor| layout(anchor, camera.viewport, opacity)) else {
        return;
    };
    history::panel(frame, graph.panel, opacity);

    let sensor = fan.sensor() as usize;
    let reading = &scene.home.air[sensor];
    let samples = reading.history.as_deref().unwrap_or_default();
    let readings = scene.home.air[..2].iter().flat_map(|reading| {
        let past = reading.history.iter().flatten().filter_map(|sample| sample.value);
        reading.current.into_iter().chain(past)
    });
    let ceiling = (readings.fold(15.0f32, f32::max) / 5.0).ceil() * 5.0;
    let (curve, range) = (&scene.air_curves[sensor], vec2(0.0, ceiling));
    history::draw(frame, curve, graph.plot, range, vec3(0.48, 0.87, 0.94), opacity, readout.probe);

    let caption = readout.probe.map_or_else(
        || {
            match samples.iter().filter(|sample| sample.value.is_some()).count() {
                0 if reading.history.is_none() => "Loading history…",
                0 => "No readings in the last 24 hours",
                1 => "1 recorded value in the last 24 hours",
                _ => "Last 24 hours",
            }
            .to_owned()
        },
        |probe| {
            let value = history::reading_at(samples, probe).map_or_else(|| "No reading".into(), reading_text);
            format!("{value} · {}", history::time_label(probe))
        },
    );
    let state = scene.home.fans[fan as usize];
    let status = match state.level {
        Some(level) if state.auto || level > 0.0 => {
            format!("{} · {:.0}%", if state.auto { "Auto" } else { "Fan" }, level * 100.0)
        }
        Some(_) => "Fan off".into(),
        None if state.auto => "Auto · speed unavailable".into(),
        None => "Fan unavailable".into(),
    };
    let title = match fan {
        Purifier::Lounge => "Lounge PM2.5",
        Purifier::Bedroom => "Bedroom PM2.5",
    };
    let extent = graph.panel.size();
    let label_size = (extent.y * 0.062).clamp(8.0, 13.0);
    let title_size = (extent.y * 0.082).clamp(9.0, 17.0);
    let ink = vec3(0.83, 0.94, 0.92);
    let current = reading.current.map_or_else(|| "Unavailable".into(), reading_text);
    for (text, right, y, size, weight, width, color) in [
        (title, false, 0.086, title_size, 690.0, 0.48, ink),
        (&current, true, 0.086, title_size, 750.0, 0.48, vec3(0.55, 0.93, 0.95)),
        (&caption, false, 0.186, label_size, 570.0, 0.75, ink),
        (&format!("0–{ceiling:.0}"), true, 0.186, label_size, 570.0, 0.22, ink),
        (&status, false, 0.935, label_size, 570.0, 0.48, ink),
        (
            if state.replace_filter { "Replace filter" } else { "" },
            true,
            0.935,
            label_size,
            630.0,
            0.48,
            vec3(1.0, 0.76, 0.47),
        ),
    ] {
        if !text.is_empty() {
            let line = fit_line(text, size, weight, graph.plot.size().x * width);
            let y = graph.panel.min.y + extent.y * y;
            let text = if right { line.right(vec2(graph.plot.max.x, y)) } else { line.at(vec2(graph.plot.min.x, y)) };
            draw_text(frame, text, color.extend(opacity));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{home, render::camera::Camera};

    #[test]
    fn chart_hover() {
        let scene = Scene::new(&home::rooms(), 0.0);
        let camera = Camera::fit(scene.bounds).perspective(vec2(1200.0, 800.0));
        let fan = anchor(&scene, Purifier::Bedroom, camera).unwrap();
        let mut hover = (Purifier::Lounge, Readout::default());
        advance(&mut hover, &scene, camera, Some(fan.0), 0.24);
        assert!(hover.0 == Purifier::Bedroom && hover.1.opacity() > 0.99);
        let graph = layout(fan, camera.viewport, hover.1.opacity()).unwrap();
        advance(&mut hover, &scene, camera, Some(graph.plot.center()), 0.1);
        assert!((hover.1.probe.unwrap() - 0.5).abs() < 0.001);
        advance(&mut hover, &scene, camera, None, 0.24);
        assert!(hover.1.opacity() < 0.001);
    }
}
