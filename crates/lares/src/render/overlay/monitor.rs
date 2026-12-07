//! The bedroom VINDSTYRKA readout and synchronized history charts.
use super::{Frame, Overlays, Readout, draw_text, fit_line, history};
use crate::{
    home::Kind,
    net::{AirSensor, SensorReading},
    render::{camera::Perspective, scene::Scene, surface::coverage},
};
use isthmus_2d::prelude::*;

/// Each metric with its label, short label and colour.
const METRICS: [(AirSensor, &str, &str, Vec3); 4] = [
    (AirSensor::Particles, "PM2.5", "PM2.5", vec3(0.56, 0.92, 0.85)),
    (AirSensor::Temperature, "Temperature", "Temp", vec3(1.0, 0.75, 0.54)),
    (AirSensor::Humidity, "Humidity", "Humidity", vec3(0.56, 0.80, 1.0)),
    (AirSensor::Voc, "VOC index", "VOC index", vec3(0.84, 0.76, 1.0)),
];

struct Layout {
    sensor: Vec2,
    readout: Rect,
    panel: Option<Rect>,
}

impl Layout {
    fn new(scene: &Scene, camera: Perspective) -> Option<Self> {
        let size = camera.viewport;
        let (sensor, radius) = scene.marker(camera, scene.locate(Kind::AirMonitor)?);
        if size.min_element() < 100.0 || !camera.screen().contains(sensor) {
            return None;
        }
        let extent = vec2((size.x * 0.265).clamp(216.0, 264.0), 62.0).min(size - 16.0);
        let half = extent * 0.5;
        let side = if size.x - sensor.x >= extent.x + 20.0 { 1.0 } else { -1.0 };
        let offset = radius.clamp(6.0, 20.0) + 12.0;
        let center = (sensor + vec2(side * (half.x + offset), -7.0)).clamp(half + 8.0, size - half - 8.0);
        let readout = Rect::from_center_size(center, extent);
        let panel = (size.x >= 238.0 && size.y >= 260.0).then(|| {
            let extent = (size - vec2(20.0, 84.0)).min(vec2(460.0, 318.0));
            let below = size.y - readout.max.y;
            let y = if below >= extent.y + 16.0 || below > readout.min.y {
                readout.max.y + 8.0
            } else {
                readout.min.y - extent.y - 8.0
            };
            let min = vec2(readout.min.x, y).clamp(Vec2::splat(10.0), size - extent - 10.0);
            Rect::new(min, min + extent)
        });
        Some(Self { sensor, readout, panel })
    }

    fn over_readout(&self, pointer: Vec2, pad: f32) -> bool {
        self.readout.expanded(pad).contains(pointer) || pointer.distance_squared(self.sensor) <= 121.0
    }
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

fn probe_at(panel: Rect, cursor: Vec2) -> Option<f32> {
    cells(panel).into_iter().find(|(_, plot)| plot.contains(cursor)).map(|(_, plot)| plot.uv(cursor).x)
}

/// Returns whether the pointer is over the card.
pub fn advance(readout: &mut Readout, scene: &Scene, camera: Perspective, pointer: Option<Vec2>, dt: f32) -> bool {
    let layout = Layout::new(scene, camera);
    let panel = layout.as_ref().and_then(|layout| layout.panel);
    let inside = pointer.zip(layout).is_some_and(|(pointer, layout)| {
        layout.over_readout(pointer, 4.0)
            || (readout.amount > 0.0 && panel.is_some_and(|panel| panel.expanded(6.0).contains(pointer)))
    });
    readout.fade(panel.is_some() && (inside || readout.pinned), dt / 0.22);
    if pointer.is_some() || !readout.pinned {
        readout.probe = panel.zip(pointer).and_then(|(panel, pointer)| probe_at(panel, pointer));
    }
    inside
}

#[cfg(not(target_os = "android"))]
pub fn interactive(readout: Readout, scene: &Scene, camera: Perspective, pointer: Vec2) -> bool {
    Layout::new(scene, camera).is_some_and(|layout| {
        layout
            .panel
            .is_some_and(|panel| layout.over_readout(pointer, 0.0) || readout.amount > 0.0 && panel.contains(pointer))
    })
}

/// Pins or unpins the charts, returning whether the press landed on them.
pub fn press(readout: &mut Readout, scene: &Scene, camera: Perspective, pointer: Vec2) -> bool {
    let layout = Layout::new(scene, camera);
    let Some((layout, panel)) = layout.and_then(|layout| layout.panel.map(|panel| (layout, panel))) else {
        readout.pinned = false;
        return false;
    };
    let over_readout = layout.over_readout(pointer, 0.0);
    let over_panel = readout.amount > 0.0 && panel.contains(pointer);
    readout.pinned = if over_readout { !readout.pinned } else { over_panel };
    if over_readout || over_panel {
        readout.probe = probe_at(panel, pointer).filter(|_| !over_readout);
    }
    over_readout || over_panel
}

fn reading_text(sensor: AirSensor, reading: Option<f32>) -> String {
    let Some(value) = reading else { return "—".into() };
    match sensor {
        AirSensor::Temperature => format!("{value:.1} °C"),
        AirSensor::Humidity => format!("{value:.0}%"),
        AirSensor::Voc => format!("{value:.0}"),
        _ => format!("{value:.0} µg/m³"),
    }
}

fn scale(sensor: AirSensor, reading: &SensorReading) -> Vec2 {
    let past = reading.history.iter().flatten().filter_map(|sample| sample.value);
    let (low, high) =
        past.chain(reading.current).fold((f32::MAX, f32::MIN), |(low, high), value| (low.min(value), high.max(value)));
    if low > high {
        return vec2(0.0, 1.0);
    }
    match sensor {
        AirSensor::Temperature => vec2((low - 0.5).floor(), (high + 0.5).ceil()),
        AirSensor::Humidity => vec2((low - 2.0).floor().max(0.0), (high + 2.0).ceil().min(100.0)),
        AirSensor::Voc => vec2(((low / 10.0).floor() * 10.0 - 10.0).max(0.0), (high / 10.0).ceil() * 10.0 + 10.0),
        _ => vec2(0.0, ((high / 5.0).ceil() * 5.0).max(5.0)),
    }
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, overlays: &Overlays) {
    let Some(Layout { sensor, readout: card, panel }) = Layout::new(scene, camera) else { return };
    let ink = vec3(0.87, 0.94, 0.91);
    let muted = vec3(0.60, 0.72, 0.70);
    let opacity = overlays.monitor.opacity();
    let probe = overlays.monitor.probe;
    if let Some(panel) = panel.filter(|_| opacity > 0.0) {
        history::panel(frame, panel, opacity);
        let width = panel.size().x;
        let title = fit_line("Bedroom air history", 16.0, 740.0, width * 0.53);
        let time = probe.map_or_else(|| "Last 24 hours".into(), history::time_label);
        let time = fit_line(&time, 12.0, 580.0, width * 0.35);
        draw_text(frame, title.at(panel.min + vec2(12.0, 16.0)), ink.extend(opacity));
        draw_text(frame, time.right(vec2(panel.max.x - 12.0, panel.min.y + 16.0)), muted.extend(opacity));

        for ((sensor, label, _, tint), (cell, chart)) in METRICS.into_iter().zip(cells(panel)) {
            let reading = &scene.home.air[sensor as usize];
            let samples = reading.history.as_deref().unwrap_or_default();
            let range = scale(sensor, reading);
            history::draw(frame, &scene.air_curves[sensor as usize], chart, range, tint, opacity, probe);

            let value = probe.map_or(reading.current, |probe| history::reading_at(samples, probe));
            let footer = match samples.iter().filter(|sample| sample.value.is_some()).count() {
                0 if reading.history.is_none() => "Loading history…".into(),
                0 => "No recorded readings".into(),
                1 => "1 recorded value".into(),
                _ => {
                    let unit = match sensor {
                        AirSensor::Temperature => " °C",
                        AirSensor::Humidity => " %",
                        AirSensor::Voc => "",
                        _ => " µg/m³",
                    };
                    format!("{:.0} to {:.0}{unit}", range.x, range.y)
                }
            };
            let width = cell.size().x;
            let label = fit_line(label, 12.0, 670.0, width * 0.53);
            let value = fit_line(&reading_text(sensor, value), 12.0, 740.0, width * 0.42);
            let footer = fit_line(&footer, 10.0, 560.0, width);
            draw_text(frame, label.at(cell.min + Vec2::Y * 8.0), ink.extend(opacity));
            draw_text(frame, value.right(vec2(cell.max.x, cell.min.y + 8.0)), tint.extend(opacity));
            draw_text(frame, footer.at(vec2(cell.min.x, cell.max.y - 2.0)), muted.extend(opacity));
        }
    }

    let pin: Vec2 = sensor;
    let edge: Vec2 = pin.clamp(card.min, card.max);
    let leader = Rect::new(pin.min(edge), pin.max(edge)).expanded(4.0);
    frame.shader("air monitor leader").with((pin, edge)).bounds(leader).paint(|_, surface| {
        let stem = Shape::segment(pin, edge, 0.65).distance_at(surface.pixel);
        let dot = surface.pixel.distance(pin) - 2.4;
        vec3(0.56, 0.92, 0.85).extend(coverage(stem.min(dot), 1.0) * 0.77)
    });
    history::panel(frame, card, 1.0);
    let heading = fit_line("Bedroom air", 12.0, 730.0, card.size().x - 24.0);
    draw_text(frame, heading.at(card.min + vec2(11.0, 11.0)), ink.extend(1.0));
    let step = (card.size().x - 20.0) * 0.25;
    for (index, (sensor, _, label, tint)) in METRICS.into_iter().enumerate() {
        let x = card.min.x + 11.0 + index as f32 * step;
        let value = reading_text(sensor, scene.home.air[sensor as usize].current);
        for (text, y, size, weight, color) in [(label, 28.0, 10.0, 600.0, muted), (&value, 47.0, 15.0, 740.0, tint)] {
            draw_text(frame, fit_line(text, size, weight, step - 5.0).at(vec2(x, card.min.y + y)), color.extend(1.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{home, render::camera::Camera};

    #[test]
    fn pin_and_scrub() {
        let scene = Scene::new(&home::rooms(), 0.0);
        let camera = Camera::fit(scene.bounds).perspective(vec2(1000.0, 660.0));
        let layout = Layout::new(&scene, camera).unwrap();
        let mut readout = Readout::default();
        assert!(press(&mut readout, &scene, camera, layout.sensor));
        advance(&mut readout, &scene, camera, None, 0.22);
        assert!(readout.amount > 0.99);
        let (_, chart) = cells(layout.panel.unwrap())[3];
        assert!(press(&mut readout, &scene, camera, chart.center()));
        advance(&mut readout, &scene, camera, None, 0.1);
        assert!((readout.probe.unwrap() - 0.5).abs() < 0.001);
        assert!(!press(&mut readout, &scene, camera, Vec2::ZERO));
        advance(&mut readout, &scene, camera, None, 0.22);
        assert!(readout.amount < 0.001);
    }
}
