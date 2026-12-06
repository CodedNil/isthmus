//! The bedroom VINDSTYRKA readout and synchronized history charts.
use super::{Frame, Globals, Perspective, Scene, draw_text, fit_line, history, style};
use crate::net::{AirMetric, HistorySample};
use isthmus::prelude::*;
use isthmus_2d::{Rect, Sdf as _, Shape};

#[derive(Clone, Copy, PartialEq, ShaderData)]
pub struct Overlay {
    amount: f32,
    probe: f32,
    pinned: bool,
}

impl Default for Overlay {
    fn default() -> Self {
        Self { amount: 0.0, probe: -1.0, pinned: false }
    }
}

struct Layout {
    sensor: Vec2,
    readout: Rect,
    panel: Option<Rect>,
}

impl Layout {
    fn new(scene: &Scene, camera: Perspective, size: Vec2) -> Option<Self> {
        let (point, radius) = scene.control_marker(camera, scene.air_monitor?);
        let sensor = point + size * 0.5;
        if size.min_element() < 100.0 || !Rect::new(Vec2::ZERO, size).contains(sensor) {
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
            let x = readout.min.x.clamp(10.0, size.x - extent.x - 10.0);
            let below = size.y - readout.max.y;
            let y = if below >= extent.y + 16.0 || below > readout.min.y {
                readout.max.y + 8.0
            } else {
                readout.min.y - extent.y - 8.0
            };
            let min = vec2(x, y.clamp(10.0, size.y - extent.y - 10.0));
            Rect::new(min, min + extent)
        });
        Some(Self { sensor, readout, panel })
    }
}

fn cells(panel: Rect) -> [Rect; 4] {
    let extent = (panel.size() - vec2(38.0, 66.0)) * 0.5;
    let start = panel.min + vec2(12.0, 40.0);
    AirMetric::ALL.map(|metric| {
        let index = metric as u32;
        let offset = vec2((index % 2) as f32, (index / 2) as f32) * (extent + 14.0);
        Rect::new(start + offset, start + offset + extent)
    })
}

fn plot(cell: Rect) -> Rect {
    Rect::new(cell.min + vec2(0.0, 23.0), cell.max - vec2(0.0, 13.0))
}

fn probe_at(panel: Rect, cursor: Vec2) -> Option<f32> {
    cells(panel).into_iter().map(plot).find(|chart| chart.contains(cursor)).map(|chart| chart.uv(cursor).x)
}

impl Overlay {
    pub(crate) fn advance(
        &mut self,
        scene: &Scene,
        camera: Perspective,
        size: Vec2,
        pointer: Option<Vec2>,
        dt: f32,
    ) -> bool {
        let layout = Layout::new(scene, camera, size);
        let panel = layout.as_ref().and_then(|layout| layout.panel);
        let inside = pointer.zip(layout.as_ref()).is_some_and(|(pointer, layout)| {
            layout.readout.expanded(4.0).contains(pointer)
                || pointer.distance_squared(layout.sensor) <= 11.0f32.powi(2)
                || (self.amount > 0.0 && panel.is_some_and(|panel| panel.expanded(6.0).contains(pointer)))
        });
        let open = panel.is_some() && (inside || self.pinned);
        let step = dt / 0.22;
        self.amount = (self.amount + if open { step } else { -step }).clamp(0.0, 1.0);
        if let Some(pointer) = pointer {
            self.probe = panel.and_then(|panel| probe_at(panel, pointer)).unwrap_or(-1.0);
        } else if !self.pinned {
            self.probe = -1.0;
        }
        inside
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn interactive(self, scene: &Scene, camera: Perspective, size: Vec2, pointer: Vec2) -> bool {
        Layout::new(scene, camera, size).is_some_and(|layout| {
            layout.panel.is_some_and(|panel| {
                layout.readout.contains(pointer)
                    || pointer.distance_squared(layout.sensor) <= 121.0
                    || self.amount > 0.0 && panel.contains(pointer)
            })
        })
    }

    pub(crate) fn press(&mut self, scene: &Scene, camera: Perspective, size: Vec2, pointer: Vec2) -> bool {
        let Some(layout) = Layout::new(scene, camera, size) else {
            self.pinned = false;
            return false;
        };
        if layout.readout.contains(pointer) || pointer.distance_squared(layout.sensor) <= 11.0f32.powi(2) {
            self.pinned = layout.panel.is_some() && !self.pinned;
            self.probe = -1.0;
            return layout.panel.is_some();
        }
        if self.amount > 0.0
            && let Some(panel) = layout.panel.filter(|panel| panel.contains(pointer))
        {
            self.pinned = true;
            self.probe = probe_at(panel, pointer).unwrap_or(-1.0);
            return true;
        }
        self.pinned = false;
        false
    }
}

const fn appearance(metric: AirMetric) -> (&'static str, &'static str, Vec3) {
    match metric {
        AirMetric::Particles => ("PM2.5", "µg/m³", vec3(0.56, 0.92, 0.85)),
        AirMetric::Temperature => ("Temperature", "°C", vec3(1.0, 0.75, 0.54)),
        AirMetric::Humidity => ("Humidity", "%", vec3(0.56, 0.80, 1.0)),
        AirMetric::Voc => ("VOC index", "", vec3(0.84, 0.76, 1.0)),
    }
}

fn reading_text(metric: AirMetric, reading: Option<f32>) -> String {
    let Some(value) = reading else { return "—".into() };
    match metric {
        AirMetric::Particles => format!("{value:.0} µg/m³"),
        AirMetric::Temperature => format!("{value:.1} °C"),
        AirMetric::Humidity => format!("{value:.0}%"),
        AirMetric::Voc => format!("{value:.0}"),
    }
}

fn scale(metric: AirMetric, history: &[HistorySample], current: Option<f32>) -> Vec2 {
    let (low, high) = current
        .into_iter()
        .chain(history.iter().filter_map(|sample| sample.value))
        .fold((f32::MAX, f32::MIN), |(low, high), value| (low.min(value), high.max(value)));
    if low > high {
        return vec2(0.0, 1.0);
    }
    match metric {
        AirMetric::Particles => vec2(0.0, ((high / 5.0).ceil() * 5.0).max(5.0)),
        AirMetric::Temperature => vec2((low - 0.5).floor(), (high + 0.5).ceil()),
        AirMetric::Humidity => vec2((low - 2.0).floor().max(0.0), (high + 2.0).ceil().min(100.0)),
        AirMetric::Voc => vec2(((low / 10.0).floor() * 10.0 - 10.0).max(0.0), (high / 10.0).ceil() * 10.0 + 10.0),
    }
}

pub(super) fn draw(frame: &mut Frame<'_>, scene: &Scene, globals: Globals, size: Vec2) {
    let Some(layout) = Layout::new(scene, globals.camera, size) else { return };
    let ink = vec3(0.87, 0.94, 0.91);
    let muted = vec3(0.60, 0.72, 0.70);
    let amount = globals.monitor.amount;
    let opacity = amount * amount * (3.0 - 2.0 * amount);
    if opacity > 0.0
        && let Some(panel) = layout.panel
    {
        history::panel(frame, panel, opacity);
        let probe = globals.monitor.probe;
        let time = if probe >= 0.0 { history::time_label(probe) } else { "Last 24 hours".into() };
        let origin = panel.min + vec2(12.0, 16.0);
        let title = fit_line("Bedroom air history", 16.0, 740.0, panel.size().x * 0.53);
        let time = fit_line(&time, 12.0, 580.0, panel.size().x * 0.35);
        draw_text(frame, title.at(origin), ink.extend(opacity));
        draw_text(frame, time.at(Vec2::ZERO).right(vec2(panel.max.x - 12.0, origin.y)), muted.extend(opacity));

        for (metric, cell) in AirMetric::ALL.into_iter().zip(cells(panel)) {
            let data = &scene.bedroom_air[metric as usize];
            let samples = data.history.as_deref().unwrap_or_default();
            let (label, unit, tint) = appearance(metric);
            let chart = plot(cell);
            let range = scale(metric, samples, data.current);
            history::draw(frame, &scene.bedroom_air_curves[metric as usize], chart, range, tint, opacity, probe);

            let value = if probe >= 0.0 { history::reading_at(samples, probe) } else { data.current };
            let label = fit_line(label, 12.0, 670.0, cell.size().x * 0.53);
            let value = fit_line(&reading_text(metric, value), 12.0, 740.0, cell.size().x * 0.42);
            draw_text(frame, label.at(cell.min + Vec2::Y * 8.0), ink.extend(opacity));
            draw_text(frame, value.at(Vec2::ZERO).right(vec2(cell.max.x, cell.min.y + 8.0)), tint.extend(opacity));

            let count = samples.iter().filter(|sample| sample.value.is_some()).count();
            let footer = match count {
                0 if data.history.is_none() => "Loading history…".into(),
                0 => "No recorded readings".into(),
                1 => "1 recorded value".into(),
                _ if unit.is_empty() => format!("{:.0} to {:.0}", range.x, range.y),
                _ => format!("{:.0} to {:.0} {unit}", range.x, range.y),
            };
            let footer = fit_line(&footer, 10.0, 560.0, cell.size().x);
            draw_text(frame, footer.at(vec2(cell.min.x, cell.max.y - 2.0)), muted.extend(opacity));
        }
    }

    let card = layout.readout;
    let pin: Vec2 = layout.sensor;
    let edge: Vec2 = pin.clamp(card.min, card.max);
    let leader = Rect::new(pin.min(edge), pin.max(edge)).expanded(4.0);
    frame.shader("air monitor leader").with((pin, edge)).bounds(leader).paint(|_, surface| {
        let stem = Shape::segment(pin, edge, 0.65).distance_at(surface.pixel);
        let dot = surface.pixel.distance(pin) - 2.4;
        vec3(0.56, 0.92, 0.85).extend(style::coverage(stem.min(dot), 1.0) * 0.77)
    });
    history::panel(frame, card, 1.0);
    let heading = fit_line("Bedroom air", 12.0, 730.0, card.size().x - 24.0);
    draw_text(frame, heading.at(card.min + vec2(11.0, 11.0)), ink.extend(1.0));
    let step = (card.size().x - 20.0) * 0.25;
    for metric in AirMetric::ALL {
        let (label, _, tint) = appearance(metric);
        let label = if matches!(metric, AirMetric::Temperature) { "Temp" } else { label };
        let x = card.min.x + 11.0 + metric as usize as f32 * step;
        let label = fit_line(label, 10.0, 600.0, step - 5.0);
        let value = reading_text(metric, scene.bedroom_air[metric as usize].current);
        let value = fit_line(&value, 15.0, 740.0, step - 5.0);
        draw_text(frame, label.at(vec2(x, card.min.y + 28.0)), muted.extend(1.0));
        draw_text(frame, value.at(vec2(x, card.min.y + 47.0)), tint.extend(1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{home, render::SunSettings};

    #[test]
    fn pin_and_scrub() {
        let scene = Scene::new_at(&home::rooms(), 0.0, SunSettings::default());
        let size = vec2(1000.0, 660.0);
        let camera = Perspective::new(Vec2::ZERO, 0.015, size);
        let layout = Layout::new(&scene, camera, size).unwrap();
        let mut overlay = Overlay::default();
        assert!(overlay.press(&scene, camera, size, layout.sensor));
        overlay.advance(&scene, camera, size, None, 0.22);
        assert!(overlay.amount > 0.99);
        let panel = layout.panel.unwrap();
        let chart = plot(cells(panel)[AirMetric::Voc as usize]);
        assert!(overlay.press(&scene, camera, size, chart.center()));
        overlay.advance(&scene, camera, size, None, 0.1);
        assert!((overlay.probe - 0.5).abs() < 0.001);
        assert!(!overlay.press(&scene, camera, size, Vec2::ZERO));
        overlay.advance(&scene, camera, size, None, 0.22);
        assert!(overlay.amount < 0.001);
    }
}
