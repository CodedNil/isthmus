//! Electricity readings on the meter cupboard's floor, which open into a 24-hour graph.
use super::{
    Frame, Readout, draw_text, fit_line,
    history::{self, MISSING, Panel},
};
use crate::{
    protocol::EnergyReadings,
    render::{geometry::camera::Perspective, scene::Scene, surface::coverage},
};
use isthmus_2d::prelude::*;

/// The smoothed history, and the watts at the bottom and top of its graph if there is any.
#[derive(Default)]
pub struct Trace {
    samples: Vec<f32>,
    range: Option<Vec2>,
}

impl Trace {
    pub const fn available(&self) -> bool {
        self.range.is_some()
    }

    pub fn reading(&self, time: f32) -> Option<f32> {
        let (a, b, t) = segment(&self.samples, time);
        (a > MISSING && b > MISSING).then(|| a.lerp(b, t))
    }

    pub fn smoothed(history: &[Option<f32>]) -> Self {
        let mut trace = Self::new(history);
        for (index, (reading, sample)) in history.iter().zip(&mut trace.samples).enumerate() {
            let Some(center) = reading else { continue };
            let before = history[..index].iter().rev();
            let after = history[index + 1..].iter();
            let mut sum = center * 5.0;
            let mut weight = 5.0;
            for (value, w) in before.zip([4.0, 3.0, 2.0, 1.0]).take_while(|(value, _)| value.is_some()) {
                sum += value.unwrap_or(*center) * w;
                weight += w;
            }
            for (value, w) in after.zip([4.0, 3.0, 2.0, 1.0]).take_while(|(value, _)| value.is_some()) {
                sum += value.unwrap_or(*center) * w;
                weight += w;
            }
            *sample = sum / weight;
        }
        trace
    }

    pub fn new(history: &[Option<f32>]) -> Self {
        if history.len() < 2 || history.iter().all(Option::is_none) {
            return Self::default();
        }
        let samples = history.iter().map(|value| value.unwrap_or(MISSING)).collect();
        let (low, high) =
            history.iter().flatten().fold((0.0f32, 100.0f32), |(low, high), &watts| (low.min(watts), high.max(watts)));
        Self { samples, range: Some(vec2((low / 100.0).floor(), (high / 100.0).ceil()) * 100.0) }
    }
}

fn floor(scene: &Scene, camera: Perspective) -> Option<Rect> {
    let floor = camera.project_rect(scene.meter_room()?.bounds, 0.0);
    Some(floor.expanded(-(camera.project(Vec2::ZERO, 0.0).1 * 0.06).max(2.0)))
}

/// Where the graph is while it is open.
pub fn graph(scene: &Scene, camera: Perspective, readout: Readout) -> Option<Panel> {
    let floor = floor(scene, camera)?;
    Panel::new(floor, camera.viewport, readout.opacity())
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, readout: Readout) {
    let energy = scene.home.energy;
    let Some(floor) = floor(scene, camera).filter(|_| energy != EnergyReadings::default()) else { return };
    let opacity: f32 = readout.opacity();
    if opacity < 1.0 && !floor.is_empty() {
        let usage = energy.today_kwh.map_or_else(|| "— kWh".into(), |v| format!("{v:.1} kWh"));
        let cost = energy.today_gbp.map_or_else(|| "£—".into(), |v| format!("£{v:.2}"));
        let mut readings = vec![watts(energy.watts, "— W")];
        let available = floor.size() * 0.91;
        if available.y >= 54.0 {
            readings.extend([usage, cost]);
        } else if available.y >= 29.0 {
            let summary = format!("{usage} · {cost}");
            let fits = Line::new(&summary, 9.0, 550.0).text.width <= available.x;
            readings.push(if fits { summary } else { usage });
        }
        let slot = available.y / readings.len() as f32;
        for (index, label) in readings.iter().enumerate() {
            let (size, weight, color) =
                if index == 0 { (0.86, 700.0, vec3(1.0, 0.88, 0.71)) } else { (0.73, 550.0, vec3(0.90, 0.86, 0.80)) };
            let y = floor.center().y - available.y * 0.5 + (index as f32 + 0.5) * slot;
            let line = fit_line(label, slot * size, weight, available.x);
            draw_text(frame, line.centered(vec2(floor.center().x, y)), color.extend(1.0 - opacity));
        }
    }
    let Some(Panel { panel, plot }) = graph(scene, camera, readout).filter(|_| opacity > 0.0) else { return };
    history::panel(frame, panel, opacity);
    let probe = readout.probe.unwrap_or(-1.0);
    draw_trace(frame, plot, &scene.power, opacity, probe);
    let (reading, time) = readout.probe.filter(|_| scene.power.available()).map_or_else(
        || (energy.watts, "Last 24 h".into()),
        |probe| (scene.power.reading(probe), history::time_label(probe)),
    );
    history::heading(frame, panel, "Power", &watts(reading, "—"), opacity);
    let caption = match (&scene.history.power, scene.power.available()) {
        (_, true) => "5 min · smoothed",
        (None, false) => "Loading history…",
        (Some(_), false) => "No readings",
    };
    let ceiling = watts(scene.power.range.map(|range| range.y), "");
    history::labels(frame, plot, plot.min.y - 10.0, &ceiling, "", opacity);
    history::labels(frame, plot, plot.max.y + 14.0, caption, &time, opacity);
}

pub fn draw_trace(frame: &mut Frame<'_>, plot: Rect, trace: &Trace, opacity: f32, probe: f32) {
    let power_samples: &[f32] = &trace.samples;
    let chart: Rect = plot;
    if let Some(range) = trace.range {
        let vertical_range: Vec2 = range;
        frame
            .shader("power graph trace")
            .with((power_samples, chart, vertical_range, opacity, probe))
            .bounds(chart)
            .paint(|_, surface| {
                let uv = chart.uv(surface.pixel).clamp(Vec2::ZERO, Vec2::ONE);
                let size = chart.size();
                let grid = ((uv.y * 3.0 + 0.5).fract_gl() - 0.5).abs() * size.y / 3.0;
                let axis = history::cursor(uv.x, size.x, probe) * 0.70;
                let grid = (coverage(grid - 0.42, 1.0) * 0.17).max(axis);
                let (a, b, t) = segment(power_samples, uv.x);
                if a <= MISSING || b <= MISSING {
                    return vec4(0.50, 0.65, 0.64, grid * opacity);
                }
                let span = vertical_range.y - vertical_range.x;
                let y = 1.0 - (a.lerp(b, t) - vertical_range.x) / span;
                let slope = (b - a) * size.y * (power_samples.len() - 1) as f32 / (span * size.x);
                let reveal = ((opacity - uv.x) * size.x + 0.5).clamp(0.0, 1.0);
                let trace = history::trace_ink(uv.y, size.y, y, slope, 0.85, 0.23) * reveal;
                vec4(0.49, 0.91, 0.77, grid.max(trace) * opacity)
            });
    }
}

fn watts(value: Option<f32>, missing: &str) -> String {
    value.map_or_else(|| missing.into(), |value| format!("{value:.0} W"))
}

/// Adjacent buckets and the fraction between them, shared by the plot and hover readout.
fn segment(samples: &[f32], time: f32) -> (f32, f32, f32) {
    let x = time * (samples.len() - 1) as f32;
    let index = (x as usize).min(samples.len() - 2);
    (samples[index], samples[index + 1], x - index as f32)
}
