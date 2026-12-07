//! Electricity readings on the meter cupboard's floor, which open into a 24-hour graph.
use super::{
    Frame, Overlays, Readout, draw_text, fit_line,
    history::{self, MISSING, Panel},
};
use crate::{
    floor_plan::RoomId,
    net::{EnergyReadings, POWER_BUCKETS},
    render::{camera::Perspective, scene::Scene, surface::coverage},
};
use isthmus_2d::prelude::*;

/// The smoothed history, and the watts at the bottom and top of its graph if there is any.
#[derive(Default)]
pub struct Trace {
    samples: Vec<f32>,
    range: Option<Vec2>,
}

impl Trace {
    pub fn new(history: &[Option<f32>]) -> Self {
        if history.iter().all(Option::is_none) {
            return Self::default();
        }
        let at = |index: usize| history.get(index).copied().flatten();
        let samples = history.iter().enumerate().map(|(index, center)| {
            center.map_or(MISSING, |center| {
                let before = index.checked_sub(1).and_then(at).unwrap_or(center);
                center * 0.5 + (before + at(index + 1).unwrap_or(center)) * 0.25
            })
        });
        let (low, high) =
            history.iter().flatten().fold((0.0f32, 100.0f32), |(low, high), &watts| (low.min(watts), high.max(watts)));
        Self { samples: samples.collect(), range: Some(vec2((low / 100.0).floor(), (high / 100.0).ceil()) * 100.0) }
    }
}

fn floor(scene: &Scene, camera: Perspective) -> Option<Rect> {
    let floor = camera.project_rect(scene.meter_room()?.bounds);
    Some(floor.expanded(-(camera.project(Vec2::ZERO, 0.0).1 * 0.06).max(2.0)))
}

/// Where the graph is while it is open.
pub fn graph(scene: &Scene, camera: Perspective, readout: Readout) -> Option<Panel> {
    let floor = floor(scene, camera).filter(|_| readout.amount > 0.0)?;
    Panel::new(floor, camera.viewport, readout.opacity())
}

/// Pins the graph if the press landed on it or the meter cupboard, and unpins it otherwise.
pub fn press(readout: &mut Readout, scene: &Scene, camera: Perspective, pointer: Vec2) -> bool {
    if let Some(graph) = graph(scene, camera, *readout).filter(|graph| graph.panel.contains(pointer)) {
        *readout = Readout { pinned: true, probe: Some(graph.time_at(pointer)), ..*readout };
    } else {
        let room = scene.room_at(camera.sightline(pointer).0);
        readout.pinned = scene.home.energy.watts.is_some() && room == Some(RoomId::EntranceStorage as usize);
        readout.probe = readout.probe.filter(|_| !readout.pinned);
    }
    readout.pinned
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, overlays: &Overlays) {
    let energy = scene.home.energy;
    let Some(floor) = floor(scene, camera).filter(|_| energy != EnergyReadings::default()) else { return };
    let opacity: f32 = overlays.power.opacity();
    if opacity < 1.0 && !floor.is_empty() && !floor.intersection(camera.screen()).is_empty() {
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
    let Some(Panel { panel, plot }) = graph(scene, camera, overlays.power) else { return };
    history::panel(frame, panel, opacity);
    let power_samples: &[f32] = &scene.power.samples;
    let chart: Rect = plot;
    let probe: f32 = overlays.power.probe.unwrap_or(-1.0);
    if let Some(range) = scene.power.range {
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
                let grid = (coverage(grid - 0.42, 1.0) * 0.25).max(axis);
                let (a, b, t) = segment(power_samples, uv.x);
                if a <= MISSING || b <= MISSING {
                    return vec4(0.50, 0.65, 0.64, grid * opacity);
                }
                let span = vertical_range.y - vertical_range.x;
                let y = 1.0 - (a.lerp(b, t) - vertical_range.x) / span;
                let slope = (b - a) * size.y * (POWER_BUCKETS - 1) as f32 / (span * size.x);
                let reveal = ((opacity - uv.x) * size.x + 0.5).clamp(0.0, 1.0);
                let trace = history::trace_ink(uv.y, size.y, y, slope, 1.2, 0.52) * reveal;
                vec4(0.49, 0.91, 0.77, grid.max(trace) * opacity)
            });
    }
    let label = match (&scene.home.power_history, scene.power.range) {
        (_, Some(_)) => "24-hour power",
        (None, None) => "Loading power history…",
        _ => "Power history unavailable",
    };
    let ceiling = watts(scene.power.range.map(|range| range.y), "");
    let (current, clock, start) = match overlays.power.probe {
        Some(probe) if scene.power.range.is_some() => {
            let (a, b, t) = segment(power_samples, probe);
            let reading = (a > MISSING && b > MISSING).then(|| a.lerp(b, t));
            let minutes = ((1.0 - probe) * 24.0 * 60.0).round() as u32;
            (watts(reading, "No reading"), format!("{} h {:02} m ago", minutes / 60, minutes % 60), "")
        }
        _ => (watts(energy.watts, ""), "Now".into(), "−24 h"),
    };
    let size = panel.size();
    let title = (size.y * 0.089).clamp(9.0, 30.0);
    let tick = (size.y * 0.066).clamp(8.0, 24.0);
    for (label, y, font, weight, right) in [
        (label, 0.115, title, 650.0, false),
        (&current, 0.115, title, 700.0, true),
        (&ceiling, 0.225, tick, 550.0, false),
        (start, 0.927, tick, 550.0, false),
        (&clock, 0.927, tick, 550.0, true),
    ] {
        let line = Line::new(label, font, weight);
        if !label.is_empty() && line.text.width <= size.x * if font > tick { 0.60 } else { 0.85 } {
            let at = panel.point(vec2(if right { 0.935 } else { 0.065 }, y));
            let text = if right { line.right(at) } else { line.at(at) };
            draw_text(frame, text, vec4(0.82, 0.91, 0.87, opacity));
        }
    }
}

fn watts(value: Option<f32>, missing: &str) -> String {
    value.map_or_else(|| missing.into(), |value| format!("{value:.0} W"))
}

/// Adjacent buckets and the fraction between them, shared by the plot and hover readout.
fn segment(samples: &[f32], time: f32) -> (f32, f32, f32) {
    let x = time * (POWER_BUCKETS - 1) as f32;
    let index = (x as usize).min(POWER_BUCKETS - 2);
    (samples[index], samples[index + 1], x - index as f32)
}
