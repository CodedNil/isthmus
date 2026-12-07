use super::{
    Frame, draw_text, fit_line,
    history::{self, Panel},
    smooth,
};
use crate::{
    net::{EnergyReadings, POWER_BUCKETS},
    render::{Globals, Perspective, Renderer, Scene, surface::coverage},
};
use isthmus::{Resident, prelude::*};
use isthmus_2d::{Line, Rect, Text};

const POWER_MISSING: f32 = f32::MIN;

impl Panel {
    pub fn floor_bounds(scene: &Scene, camera: Perspective, viewport: Vec2) -> Option<Rect> {
        let (anchor, room) = scene.power_meter?;
        let room = &scene.room_regions[room];
        let inset = (camera.project(anchor).1 * 0.06).max(2.0);
        let min = viewport * 0.5 + camera.project(room.bounds.min).0 + inset;
        let max = viewport * 0.5 + camera.project(room.bounds.max).0 - inset;
        Some(Rect::new(min, max))
    }
}

/// The visible chart caches one resident series per history revision.
pub(in crate::render) struct PowerPlot {
    samples: Resident<f32>,
    revision: Option<u64>,
    range: Option<Vec2>,
}

impl PowerPlot {
    pub(in crate::render) fn new(renderer: &mut Renderer) -> Self {
        Self { samples: renderer.resident(vec![POWER_MISSING; POWER_BUCKETS]), revision: None, range: None }
    }

    pub(in crate::render) fn refresh(&mut self, scene: &Scene, opacity: f32) {
        if opacity.is_nan() || opacity <= 0.0 || self.revision == Some(scene.power_revision) {
            return;
        }
        self.revision = Some(scene.power_revision);
        self.range = scene.power_history.as_deref().and_then(|history| {
            history.iter().flatten().next()?;
            let (low, high) = history
                .iter()
                .flatten()
                .fold((0.0f32, 100.0f32), |(low, high), &watts| (low.min(watts), high.max(watts)));
            self.samples.update(0..POWER_BUCKETS, |samples| {
                for (index, sample) in samples.iter_mut().enumerate() {
                    *sample = match history.get(index).copied().flatten() {
                        Some(center) => {
                            let before = index.checked_sub(1).and_then(|index| history[index]).unwrap_or(center);
                            let after = history.get(index + 1).copied().flatten().unwrap_or(center);
                            center * 0.5 + (before + after) * 0.25
                        }
                        None => POWER_MISSING,
                    };
                }
            });
            Some(vec2((low / 100.0).floor(), (high / 100.0).ceil()) * 100.0)
        });
    }

    pub(in crate::render) fn draw(&self, frame: &mut Frame<'_>, scene: &Scene, globals: Globals, size: Vec2) {
        draw(frame, scene, globals, size, &self.samples, self.range);
    }
}

/// Adjacent buckets and the fraction between them, shared by the plot and hover readout.
fn segment(samples: &[f32], time: f32) -> (f32, f32, f32) {
    let x = time * (POWER_BUCKETS - 1) as f32;
    let index = (x as usize).min(POWER_BUCKETS - 2);
    (samples[index], samples[index + 1], x - index as f32)
}

fn draw(
    frame: &mut Frame<'_>,
    scene: &Scene,
    globals: Globals,
    size: Vec2,
    power_samples: &[f32],
    power_range: Option<Vec2>,
) {
    if scene.energy != EnergyReadings::default()
        && let Some(floor) = Panel::floor_bounds(scene, globals.camera, size)
        && (!floor.intersection(Rect::new(Vec2::ZERO, size)).is_empty() || globals.power_hover > 0.0)
    {
        let opacity: f32 = smooth(globals.power_hover);
        if opacity < 1.0 && !floor.is_empty() {
            let watts = scene.energy.watts.map_or_else(|| "— W".into(), |v| format!("{v:.0} W"));
            let usage = scene.energy.today_kwh.map_or_else(|| "— kWh".into(), |v| format!("{v:.1} kWh"));
            let cost = scene.energy.today_gbp.map_or_else(|| "£—".into(), |v| format!("£{v:.2}"));
            let mut readings = vec![watts];
            let available = floor.size() * vec2(0.91, 0.91);
            if available.y >= 54.0 {
                readings.extend([usage, cost]);
            } else if available.y >= 29.0 {
                let summary = format!("{usage} · {cost}");
                if Line::new(&summary, 9.0, 550.0).text.width <= available.x {
                    readings.push(summary);
                } else {
                    readings.push(usage);
                }
            }
            let slot = available.y / readings.len() as f32;
            let top = floor.center().y - available.y * 0.5;
            for (index, label) in readings.into_iter().enumerate() {
                let (font_size, weight) = if index == 0 { (slot * 0.86, 700.0) } else { (slot * 0.73, 550.0) };
                let line = fit_line(&label, font_size, weight, available.x);
                let center = vec2(floor.center().x, top + (index as f32 + 0.5) * slot);
                let color = if index == 0 { vec3(1.0, 0.88, 0.71) } else { vec3(0.90, 0.86, 0.80) };
                draw_text(frame, line.centered(center), color.extend(1.0 - opacity));
            }
        }
        if opacity > 0.0
            && let Some(graph) = Panel::new(floor, size, opacity)
        {
            let panel_size = graph.panel.size();
            graph.draw_panel(frame, opacity);
            let origin = graph.panel.min;
            let pad = panel_size.x * 0.065;
            let chart_min: Vec2 = graph.plot.min;
            let chart_size: Vec2 = graph.plot.size();
            let probe: f32 = globals.power_probe;
            if let Some(range) = power_range {
                let vertical_range: Vec2 = range;
                frame
                    .shader("power graph trace")
                    .with((power_samples, chart_min, chart_size, vertical_range, opacity, probe))
                    .bounds(graph.plot)
                    .paint(|_, surface| {
                        let uv = ((surface.pixel - chart_min) / chart_size).clamp(Vec2::ZERO, Vec2::ONE);
                        let grid = ((uv.y * 3.0 + 0.5).fract_gl() - 0.5).abs() * chart_size.y / 3.0;
                        let axis = history::cursor(uv.x, chart_size.x, probe) * 0.70;
                        let grid = (coverage(grid - 0.42, 1.0) * 0.25).max(axis);
                        let (a, b, t) = segment(power_samples, uv.x);
                        if a <= POWER_MISSING || b <= POWER_MISSING {
                            return vec4(0.50, 0.65, 0.64, grid * opacity);
                        }
                        let span = vertical_range.y - vertical_range.x;
                        let y = 1.0 - (a.lerp(b, t) - vertical_range.x) / span;
                        let slope = (b - a) * chart_size.y * (POWER_BUCKETS - 1) as f32 / (span * chart_size.x);
                        let reveal = ((opacity - uv.x) * chart_size.x + 0.5).clamp(0.0, 1.0);
                        let trace = history::trace_ink(uv.y, chart_size.y, y, slope, 1.2, 0.52) * reveal;
                        vec4(0.49, 0.91, 0.77, grid.max(trace) * opacity)
                    });
            }
            let label = match (&scene.power_history, power_range) {
                (_, Some(_)) => "24-hour power",
                (None, None) => "Loading power history…",
                _ => "Power history unavailable",
            };
            let ceiling = power_range.map_or_else(String::new, |range| format!("{:.0} W", range.y));
            let inspected = (probe >= 0.0 && power_range.is_some()).then(|| {
                let (a, b, t) = segment(power_samples, probe);
                let watts = (a > POWER_MISSING && b > POWER_MISSING).then(|| a.lerp(b, t));
                let minutes = ((1.0 - probe) * 24.0 * 60.0).round() as u32;
                let time = format!("{} h {:02} m ago", minutes / 60, minutes % 60);
                (watts.map_or_else(|| "No reading".into(), |watts| format!("{watts:.0} W")), time)
            });
            let current = inspected.as_ref().map_or_else(
                || scene.energy.watts.map_or_else(String::new, |watts| format!("{watts:.0} W")),
                |(watts, _)| watts.clone(),
            );
            let title_size = (panel_size.y * 0.089).clamp(9.0, 30.0);
            let tick_size = (panel_size.y * 0.066).clamp(8.0, 24.0);
            let right = panel_size.x - pad;
            let title_y = panel_size.y * 0.115;
            let footer_y = panel_size.y * 0.927;
            let labels = [
                (label, origin + vec2(pad, title_y), title_size, 650.0, false),
                (current.as_str(), origin + vec2(right, title_y), title_size, 700.0, true),
                (ceiling.as_str(), origin + vec2(pad, panel_size.y * 0.225), tick_size, 550.0, false),
                (if inspected.is_some() { "" } else { "−24 h" }, origin + vec2(pad, footer_y), tick_size, 550.0, false),
                (
                    inspected.as_ref().map_or("Now", |(_, time)| time),
                    origin + vec2(right, footer_y),
                    tick_size,
                    550.0,
                    true,
                ),
            ];
            for (label, position, size, weight, right) in labels {
                if label.is_empty() {
                    continue;
                }
                let line = Line::new(label, size, weight);
                if line.text.width > panel_size.x * if size > tick_size { 0.60 } else { 0.85 } {
                    continue;
                }
                let text: Text = if right { line.right(position) } else { line.at(position) };
                let color: Vec4 = vec4(0.82, 0.91, 0.87, opacity);
                draw_text(frame, text, color);
            }
        }
    }
}
