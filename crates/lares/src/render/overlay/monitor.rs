//! Room temperature badges and synchronized air quality history charts.
use super::{Frame, Overlays, Readout, draw_text, fit_line, history};
use crate::{
    net::{AirMetric, AirMonitor, AirSensor, SensorReading},
    render::{camera::Perspective, scene::Scene},
};
use AirMetric::{CarbonDioxide, Humidity, Particles, Temperature, Voc};
use isthmus_2d::prelude::*;

fn metrics(monitor: AirMonitor) -> [(AirMetric, &'static str, Vec3); 4] {
    let (gas, label) = if monitor == AirMonitor::Lounge { (CarbonDioxide, "CO₂") } else { (Voc, "VOC index") };
    [
        (Particles, "PM2.5", vec3(0.56, 0.92, 0.85)),
        (Temperature, "Temperature", vec3(1.0, 0.75, 0.54)),
        (Humidity, "Humidity", vec3(0.56, 0.80, 1.0)),
        (gas, label, vec3(0.84, 0.76, 1.0)),
    ]
}

struct Layout {
    sensor: Vec2,
    radius: f32,
    panel: Option<Rect>,
}

impl Layout {
    fn new(scene: &Scene, camera: Perspective, monitor: AirMonitor) -> Option<Self> {
        let size = camera.viewport;
        let (sensor, radius) = scene.marker(camera, scene.air_monitors[monitor as usize]?);
        let radius = (radius * 1.6).clamp(18.0, 26.0);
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

fn badge_at(scene: &Scene, camera: Perspective, pointer: Vec2, pad: f32) -> Option<AirMonitor> {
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

fn probe_at(panel: Rect, cursor: Vec2) -> Option<f32> {
    cells(panel).into_iter().find(|(_, plot)| plot.contains(cursor)).map(|(_, plot)| plot.uv(cursor).x)
}

fn panel(scene: &Scene, camera: Perspective, monitor: AirMonitor) -> Option<Rect> {
    Layout::new(scene, camera, monitor)?.panel
}

/// Returns whether the pointer is over a badge or its history panel.
pub fn advance(
    (monitor, readout): &mut (AirMonitor, Readout),
    scene: &Scene,
    camera: Perspective,
    pointer: Option<Vec2>,
    dt: f32,
) -> bool {
    let badge = pointer.and_then(|pointer| badge_at(scene, camera, pointer, 4.0));
    if let Some(badge) = badge.filter(|_| !readout.pinned)
        && badge != *monitor
    {
        *monitor = badge;
        *readout = Readout::default();
    }
    let panel = panel(scene, camera, *monitor);
    let inside = badge.is_some()
        || (readout.amount > 0.0
            && panel.zip(pointer).is_some_and(|(panel, pointer)| panel.expanded(6.0).contains(pointer)));
    readout.fade(panel.is_some() && (inside || readout.pinned), dt / 0.22);
    if pointer.is_some() || !readout.pinned {
        readout.probe = panel.zip(pointer).and_then(|(panel, pointer)| probe_at(panel, pointer));
    }
    inside
}

#[cfg(not(target_os = "android"))]
pub fn interactive(
    (monitor, readout): (AirMonitor, Readout),
    scene: &Scene,
    camera: Perspective,
    pointer: Vec2,
) -> bool {
    badge_at(scene, camera, pointer, 0.0).is_some()
        || (readout.amount > 0.0 && panel(scene, camera, monitor).is_some_and(|panel| panel.contains(pointer)))
}

/// Pins or unpins the charts, returning whether the press landed on them.
pub fn press(
    (monitor, readout): &mut (AirMonitor, Readout),
    scene: &Scene,
    camera: Perspective,
    pointer: Vec2,
) -> bool {
    if let Some(badge) = badge_at(scene, camera, pointer, 0.0) {
        if badge != *monitor {
            *monitor = badge;
            *readout = Readout::default();
        }
        readout.pinned = !readout.pinned;
        readout.probe = None;
        return true;
    }
    let panel = panel(scene, camera, *monitor).filter(|panel| readout.amount > 0.0 && panel.contains(pointer));
    readout.pinned = panel.is_some();
    if let Some(panel) = panel {
        readout.probe = probe_at(panel, pointer);
    }
    readout.pinned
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

fn scale(metric: AirMetric, reading: &SensorReading) -> Vec2 {
    let past = reading.history.iter().flatten().filter_map(|sample| sample.value);
    let (low, high) =
        past.chain(reading.current).fold((f32::MAX, f32::MIN), |(low, high), value| (low.min(value), high.max(value)));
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

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, overlays: &Overlays) {
    let (monitor, readout) = overlays.monitor;
    for room in AirMonitor::ALL {
        let Some(Layout { sensor, radius, .. }) = Layout::new(scene, camera, room) else { continue };
        let center: Vec2 = sensor;
        let radius: f32 = radius;
        let temperature = scene.home.air_reading(AirSensor::Monitor(room, Temperature)).current;
        let label = temperature.map_or_else(|| "—".into(), |value| format!("{value:.1}°"));
        frame
            .shader("air temperature badge")
            .with((center, radius))
            .shape(|_| Shape::circle(center, radius))
            .fill(vec4(0.078, 0.12, 0.12, 0.97));
        let label = fit_line(&label, radius * 0.70, 740.0, radius * 1.68);
        draw_text(frame, label.centered(center), vec4(1.0, 0.83, 0.65, 1.0));
    }

    let panel = panel(scene, camera, monitor);
    let ink = vec3(0.87, 0.94, 0.91);
    let muted = vec3(0.60, 0.72, 0.70);
    let opacity = readout.opacity();
    let probe = readout.probe;
    if let Some(panel) = panel.filter(|_| opacity > 0.0) {
        history::panel(frame, panel, opacity);
        let width = panel.size().x;
        let title = match monitor {
            AirMonitor::Bedroom => "Bedroom air history",
            AirMonitor::Kitchen => "Kitchen air history",
            AirMonitor::Lounge => "Lounge air history",
        };
        let title = fit_line(title, 16.0, 740.0, width * 0.53);
        let time = probe.map_or_else(|| "Last 24 hours".into(), history::time_label);
        let time = fit_line(&time, 12.0, 580.0, width * 0.35);
        draw_text(frame, title.at(panel.min + vec2(12.0, 16.0)), ink.extend(opacity));
        draw_text(frame, time.right(vec2(panel.max.x - 12.0, panel.min.y + 16.0)), muted.extend(opacity));

        for ((metric, label, tint), (cell, chart)) in metrics(monitor).into_iter().zip(cells(panel)) {
            let sensor = AirSensor::Monitor(monitor, metric);
            let reading = scene.home.air_reading(sensor);
            let samples = reading.history.as_deref().unwrap_or_default();
            let range = scale(metric, reading);
            history::draw(frame, &scene.air_curves[sensor.index()], chart, range, tint, opacity, probe);

            let value = probe.map_or(reading.current, |probe| history::reading_at(samples, probe));
            let footer = match samples.iter().filter(|sample| sample.value.is_some()).count() {
                0 if reading.history.is_none() => "Loading history…".into(),
                0 => "No recorded readings".into(),
                1 => "1 recorded value".into(),
                _ => {
                    let unit = match metric {
                        Temperature => " °C",
                        Humidity => " %",
                        Voc => "",
                        CarbonDioxide => " ppm",
                        Particles => " µg/m³",
                    };
                    format!("{:.0} to {:.0}{unit}", range.x, range.y)
                }
            };
            let width = cell.size().x;
            let label = fit_line(label, 12.0, 670.0, width * 0.53);
            let value = fit_line(&reading_text(metric, value), 12.0, 740.0, width * 0.42);
            let footer = fit_line(&footer, 10.0, 560.0, width);
            draw_text(frame, label.at(cell.min + Vec2::Y * 8.0), ink.extend(opacity));
            draw_text(frame, value.right(vec2(cell.max.x, cell.min.y + 8.0)), tint.extend(opacity));
            draw_text(frame, footer.at(vec2(cell.min.x, cell.max.y - 2.0)), muted.extend(opacity));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home;

    #[test]
    fn pin_and_scrub() {
        let scene = Scene::new(&home::rooms(), 0.0);
        let camera = Perspective::fit(scene.bounds, vec2(1000.0, 660.0));
        let layout = Layout::new(&scene, camera, AirMonitor::Lounge).unwrap();
        let mut readout = (AirMonitor::Bedroom, Readout::default());
        assert!(advance(&mut readout, &scene, camera, Some(layout.sensor), 0.22));
        assert_eq!(readout.0, AirMonitor::Lounge);
        assert!(readout.1.amount > 0.99);
        assert!(press(&mut readout, &scene, camera, layout.sensor));
        advance(&mut readout, &scene, camera, None, 0.22);
        assert!(readout.1.amount > 0.99);
        let (_, chart) = cells(layout.panel.unwrap())[3];
        assert!(press(&mut readout, &scene, camera, chart.center()));
        advance(&mut readout, &scene, camera, None, 0.1);
        assert!((readout.1.probe.unwrap() - 0.5).abs() < 0.001);
        assert!(!press(&mut readout, &scene, camera, Vec2::ZERO));
        advance(&mut readout, &scene, camera, None, 0.22);
        assert!(readout.1.amount < 0.001);
    }
}
