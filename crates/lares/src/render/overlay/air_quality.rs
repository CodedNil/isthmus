//! Hover history for the STARKVIND particle sensors.
use super::{
    Frame, Readout,
    history::{self, Panel},
};
use crate::{
    protocol::{AirSensor, DeviceId, Purifier},
    render::{geometry::camera::Perspective, scene::Scene},
};
use isthmus_2d::prelude::*;

pub(super) fn layout(scene: &Scene, fan: Purifier, camera: Perspective) -> Option<(Vec2, Panel)> {
    let face = scene.furniture_face(camera, scene.device(DeviceId::Purifier(fan))?);
    let bounds = Rect::from(face);
    let gap = bounds.size().max_element() * 0.5 + 8.0;
    Some((face.center, Panel::anchored(face.center, camera.viewport, gap)?))
}

fn reading_text(value: f32) -> String {
    format!("{value:.0} µg/m³")
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, fan: Purifier, readout: Readout) {
    let opacity = readout.opacity();
    if opacity <= 0.0 {
        return;
    }
    let Some((_, graph)) = layout(scene, fan, camera) else {
        return;
    };
    history::panel(frame, graph.panel, opacity);

    let sensor = AirSensor::Purifier(fan).index();
    let (current, history) = (scene.home.air[sensor], &scene.history.air[sensor]);
    let samples = history.as_deref().unwrap_or_default();
    let readings = Purifier::ALL.into_iter().flat_map(|fan| {
        let index = AirSensor::Purifier(fan).index();
        let past = scene.history.air[index].iter().flatten().filter_map(|sample| sample.value);
        scene.home.air[index].into_iter().chain(past)
    });
    let ceiling = (readings.fold(15.0f32, f32::max) / 5.0).ceil() * 5.0;
    let (curve, range) = (&scene.air_curves[sensor], vec2(0.0, ceiling));
    history::draw(frame, curve, graph.plot, range, vec3(0.48, 0.87, 0.94), opacity, readout.probe);

    let value = readout.probe.map_or(current, |probe| history::reading_at(samples, probe));
    let time = readout.probe.map_or_else(|| "Last 24 h".into(), history::time_label);
    let caption = if samples.iter().any(|sample| sample.value.is_some()) {
        time.as_str()
    } else if history.is_none() {
        "Loading history…"
    } else {
        "No readings"
    };
    let state = scene.home.fans[fan as usize];
    let title = match fan {
        Purifier::Lounge => "Lounge PM2.5",
        Purifier::Bedroom => "Bedroom PM2.5",
    };
    let reading = value.map_or_else(|| "—".into(), reading_text);
    history::heading(frame, graph.panel, title, &reading, opacity);
    history::labels(frame, graph.plot, graph.plot.min.y - 10.0, &format!("{ceiling:.0} µg/m³"), "", opacity);
    let status = if state.replace_filter {
        "Replace filter".into()
    } else {
        match state.level {
            Some(level) if state.auto || level > 0.0 => {
                format!("{} {:.0}%", if state.auto { "Auto" } else { "Fan" }, level * 100.0)
            }
            Some(_) => "Fan off".into(),
            None if state.auto => "Auto".into(),
            None => String::new(),
        }
    };
    history::labels(frame, graph.plot, graph.plot.max.y + 14.0, caption, &status, opacity);
}
