//! Room temperature badges and synchronized air quality history charts.
use super::{Frame, Readout, draw_text, fit_line, history};
use crate::{
    protocol::{AirMetric, AirMonitor, AirSensor, DeviceId, HistorySample},
    render::{geometry::camera::Perspective, scene::Scene},
};
use AirMetric::{CarbonDioxide, Humidity, Particles, Temperature, Voc};
use isthmus_2d::prelude::*;

fn metrics(monitor: AirMonitor) -> [(AirMetric, &'static str, Vec3); 4] {
    let (gas, label) = if monitor == AirMonitor::Lounge { (CarbonDioxide, "CO₂") } else { (Voc, "VOC") };
    [
        (Particles, "PM2.5", vec3(0.56, 0.92, 0.85)),
        (Temperature, "Temp", vec3(1.0, 0.75, 0.54)),
        (Humidity, "Humidity", vec3(0.56, 0.80, 1.0)),
        (gas, label, vec3(0.84, 0.76, 1.0)),
    ]
}

pub(super) struct Layout {
    pub sensor: Vec2,
    radius: f32,
    pub panel: Option<Rect>,
}

impl Layout {
    pub(super) fn new(scene: &Scene, camera: Perspective, monitor: AirMonitor) -> Option<Self> {
        let size = camera.viewport;
        let (sensor, radius) = scene.marker(camera, scene.device(DeviceId::AirMonitor(monitor))?);
        let radius = (radius * 1.6).clamp(18.0, 26.0) * 1.25;
        let panel = (size.x >= 238.0 && size.y >= 260.0).then(|| {
            let extent = (size - vec2(20.0, 84.0)).min(vec2(460.0, 318.0));
            let gap = radius + 4.0;
            let below = size.y - sensor.y;
            let y = if below >= extent.y + gap + 10.0 || below > sensor.y {
                sensor.y + gap
            } else {
                sensor.y - gap - extent.y
            };
            let min = vec2(sensor.x - extent.x * 0.5, y).clamp(Vec2::splat(10.0), size - extent - 10.0);
            Rect::new(min, min + extent)
        });
        Some(Self { sensor, radius, panel })
    }
}

pub(super) fn badge_at(scene: &Scene, camera: Perspective, pointer: Vec2, pad: f32) -> Option<AirMonitor> {
    AirMonitor::ALL
        .into_iter()
        .filter_map(|monitor| {
            let layout = Layout::new(scene, camera, monitor)?;
            let distance = pointer.distance(layout.sensor);
            (layout.panel.is_some() && distance <= layout.radius + pad).then_some((monitor, distance))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(monitor, _)| monitor)
}

/// The four metrics' cells in the panel, each with the plot inside it.
fn cells(panel: Rect) -> [(Rect, Rect); 4] {
    let extent = (panel.size() - vec2(38.0, 66.0)) * 0.5;
    [vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 1.0)].map(|index| {
        let min = panel.min + vec2(12.0, 40.0) + index * (extent + 14.0);
        let cell = Rect::new(min, min + extent);
        (cell, Rect::new(min + Vec2::Y * 23.0, cell.max - Vec2::Y * 13.0))
    })
}

pub(super) fn plots(panel: Rect) -> [Rect; 4] {
    cells(panel).map(|(_, plot)| plot)
}

fn panel(scene: &Scene, camera: Perspective, monitor: AirMonitor) -> Option<Rect> {
    Layout::new(scene, camera, monitor)?.panel
}

fn reading_text(metric: AirMetric, reading: Option<f32>) -> String {
    let Some(value) = reading else { return "—".into() };
    match metric {
        Temperature => format!("{value:.1} °C"),
        Humidity => format!("{value:.0}%"),
        Voc => format!("{value:.0}"),
        CarbonDioxide => format!("{value:.0} ppm"),
        Particles => format!("{value:.0} µg/m³"),
    }
}

fn scale(metric: AirMetric, current: Option<f32>, history: Option<&[HistorySample]>) -> Vec2 {
    let past = history.into_iter().flatten().filter_map(|sample| sample.value);
    let (low, high) =
        past.chain(current).fold((f32::MAX, f32::MIN), |(low, high), value| (low.min(value), high.max(value)));
    if low > high {
        return vec2(0.0, 1.0);
    }
    match metric {
        Temperature => vec2((low - 0.5).floor(), (high + 0.5).ceil()),
        Humidity => vec2((low - 2.0).floor().max(0.0), (high + 2.0).ceil().min(100.0)),
        Voc => vec2(((low / 10.0).floor() * 10.0 - 10.0).max(0.0), (high / 10.0).ceil() * 10.0 + 10.0),
        CarbonDioxide => vec2(((low / 100.0).floor() * 100.0 - 100.0).max(0.0), (high / 100.0).ceil() * 100.0 + 100.0),
        Particles => vec2(0.0, ((high / 5.0).ceil() * 5.0).max(5.0)),
    }
}

pub fn draw_badges(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
    for room in AirMonitor::ALL {
        let Some(Layout { sensor, radius, .. }) = Layout::new(scene, camera, room) else { continue };
        let center: Vec2 = sensor;
        let radius: f32 = radius;
        let temperature = scene.home.air(AirSensor::Monitor(room, Temperature));
        let label = temperature.map_or_else(|| "—".into(), |value| format!("{value:.1}°"));
        frame
            .shader("air temperature badge")
            .with((center, radius))
            .shape(|_| Shape::circle(center, radius))
            .fill(vec4(0.078, 0.12, 0.12, 0.97));
        let label = fit_line(&label, radius * 0.70, 740.0, radius * 1.68);
        draw_text(frame, label.centered(center), vec4(1.0, 0.83, 0.65, 1.0));
    }
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, monitor: AirMonitor, readout: Readout) {
    let panel = panel(scene, camera, monitor);
    let ink = vec3(0.87, 0.94, 0.91);
    let muted = vec3(0.60, 0.72, 0.70);
    let opacity = readout.opacity();
    let probe = readout.probe;
    if let Some(panel) = panel.filter(|_| opacity > 0.0) {
        history::panel(frame, panel, opacity);
        let title = match monitor {
            AirMonitor::Bedroom => "Bedroom air",
            AirMonitor::Kitchen => "Kitchen air",
            AirMonitor::Lounge => "Lounge air",
        };
        let time = probe.map_or_else(|| "Last 24 h".into(), history::time_label);
        history::heading(frame, panel, title, &time, opacity);

        for ((metric, label, tint), (cell, chart)) in metrics(monitor).into_iter().zip(cells(panel)) {
            let sensor = AirSensor::Monitor(monitor, metric);
            let (current, history) = (scene.home.air(sensor), scene.history.air[sensor.index()].as_deref());
            let samples = history.unwrap_or_default();
            let range = scale(metric, current, history);
            history::draw(frame, &scene.air_curves[sensor.index()], chart, range, tint, opacity, probe);

            let value = probe.map_or(current, |probe| history::reading_at(samples, probe));
            let footer = if samples.iter().any(|sample| sample.value.is_some()) {
                format!("{:.0}–{:.0}", range.x, range.y)
            } else if history.is_none() {
                "Loading…".into()
            } else {
                "No readings".into()
            };
            let width = cell.size().x;
            let label = fit_line(label, 15.0, 670.0, width * 0.46);
            let value = fit_line(&reading_text(metric, value), 15.0, 740.0, width * 0.50);
            let footer = fit_line(&footer, 13.0, 560.0, width);
            draw_text(frame, label.at(cell.min + Vec2::Y * 8.0), ink.extend(opacity));
            draw_text(frame, value.right(vec2(cell.max.x, cell.min.y + 8.0)), tint.extend(opacity));
            draw_text(frame, footer.at(vec2(cell.min.x, cell.max.y - 2.0)), muted.extend(opacity));
        }
    }
}
