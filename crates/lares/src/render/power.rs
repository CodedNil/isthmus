use super::{Frame, Globals, Perspective, Scene, draw_text, fit_line, style};
use crate::net::{EnergyReadings, POWER_BUCKETS};
use isthmus::prelude::*;
use isthmus_2d::{Line, Quad, Rect, Shape, Text};
use std::array;

pub(super) const POWER_MISSING: f32 = f32::MIN;

pub struct PowerGraph {
    pub panel: Rect,
    pub plot: Rect,
}

impl PowerGraph {
    pub fn floor_bounds(scene: &Scene, camera: Perspective, viewport: Vec2) -> Option<Rect> {
        let (anchor, room) = scene.power_meter?;
        let room = &scene.room_regions[room];
        let inset = (camera.project(anchor).1 * 0.06).max(2.0);
        let min = viewport * 0.5 + camera.project(room.bounds.min).0 + inset;
        let max = viewport * 0.5 + camera.project(room.bounds.max).0 - inset;
        Some(Rect::new(min, max))
    }

    pub fn new(floor: Rect, viewport: Vec2, progress: f32) -> Option<Self> {
        if viewport.x < 160.0 || viewport.y < 120.0 {
            return None;
        }
        let extent = floor.size().max(vec2(328.0, 208.0)).min(viewport - 18.0);
        let half = extent * 0.5;
        let center = floor.center().clamp(half + 8.0, viewport - half - 8.0);
        let panel = Rect::from_center_size(center, extent * (0.965 + 0.035 * progress));
        let plot =
            Rect::new(panel.min + panel.size() * vec2(0.065, 0.265), panel.min + panel.size() * vec2(0.935, 0.86));
        Some(Self { panel, plot })
    }

    pub(super) fn draw_panel(&self, frame: &mut Frame<'_>, opacity: f32) {
        let panel_size = self.panel.size();
        let panel: Quad = Quad::new(self.panel.center(), panel_size, Vec2::X);
        let corner: f32 = (panel_size.y * 0.045).clamp(2.5, 17.0);
        frame
            .shader("power graph panel")
            .with((panel, opacity, corner))
            .shape(|_| Shape::rounded_rect(panel, corner))
            .paint(|_, surface| {
                let local = panel.local(surface.pixel) / panel.size;
                vec3(0.067, 0.092, 0.098).lerp(vec3(0.112, 0.148, 0.143), 0.5 - local.y).extend(opacity * 0.97)
            });
    }

    pub fn time_at(&self, point: Vec2) -> f32 {
        ((point.x - self.plot.min.x) / self.plot.size().x).clamp(0.0, 1.0)
    }
}

pub(super) struct PowerTrace {
    pub watts: [f32; POWER_BUCKETS],
    pub range: Vec2,
}

impl PowerTrace {
    pub(super) fn from_history(history: &[Option<f32>]) -> Option<Self> {
        history.iter().flatten().next()?;
        let (low, high) =
            history.iter().flatten().fold((0.0f32, 100.0f32), |(low, high), &watts| (low.min(watts), high.max(watts)));
        let watts = array::from_fn(|index| {
            let Some(center) = history.get(index).copied().flatten() else { return POWER_MISSING };
            let before = index.checked_sub(1).and_then(|index| history[index]).unwrap_or(center);
            let after = history.get(index + 1).copied().flatten().unwrap_or(center);
            center * 0.5 + (before + after) * 0.25
        });
        Some(Self { watts, range: vec2((low / 100.0).floor(), (high / 100.0).ceil()) * 100.0 })
    }
}

pub(super) fn draw(
    frame: &mut Frame<'_>,
    scene: &Scene,
    globals: Globals,
    size: Vec2,
    power_samples: &[f32],
    power_range: Option<Vec2>,
) {
    if scene.energy != EnergyReadings::default()
        && let Some(floor) = PowerGraph::floor_bounds(scene, globals.camera, size)
        && (!floor.intersection(Rect::new(Vec2::ZERO, size)).is_empty() || globals.power_hover > 0.0)
    {
        let progress = globals.power_hover;
        let opacity: f32 = progress * progress * (3.0 - 2.0 * progress);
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
                draw_text(frame, line.at(Vec2::ZERO).centered(center), color.extend(1.0 - opacity));
            }
        }
        if opacity > 0.0
            && let Some(graph) = PowerGraph::new(floor, size, opacity)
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
                        let axis = if probe >= 0.0 {
                            style::coverage((uv.x - probe).abs() * chart_size.x - 0.55, 1.0) * 0.70
                        } else {
                            0.0
                        };
                        let grid = (style::coverage(grid - 0.42, 1.0) * 0.25).max(axis);
                        let x = uv.x * (POWER_BUCKETS - 1) as f32;
                        let index = (x as usize).min(POWER_BUCKETS - 2);
                        let a = power_samples[index];
                        let b = power_samples[index + 1];
                        if a <= POWER_MISSING || b <= POWER_MISSING {
                            return vec4(0.50, 0.65, 0.64, grid * opacity);
                        }
                        let t = x - index as f32;
                        let span = vertical_range.y - vertical_range.x;
                        let y = 1.0 - (a.lerp(b, t) - vertical_range.x) / span;
                        let distance = (uv.y - y) * chart_size.y;
                        let slope = (b - a) * chart_size.y * (POWER_BUCKETS - 1) as f32 / (span * chart_size.x);
                        let line_distance = distance.abs() / (1.0 + slope * slope).sqrt();
                        let reveal = ((opacity - uv.x) * chart_size.x + 0.5).clamp(0.0, 1.0);
                        let stroke = style::coverage(line_distance - 1.2, 1.0) * reveal;
                        let fill = style::coverage(-distance, 1.0) * (1.0 - uv.y) * 0.52 * reveal;
                        vec4(0.49, 0.91, 0.77, grid.max(stroke).max(fill) * opacity)
                    });
            }
            let label = match (&scene.power_history, power_range) {
                (_, Some(_)) => "24-hour power",
                (None, None) => "Loading power history…",
                _ => "Power history unavailable",
            };
            let ceiling = power_range.map_or_else(String::new, |range| format!("{:.0} W", range.y));
            let inspected = (probe >= 0.0 && power_range.is_some()).then(|| {
                let x = probe * (POWER_BUCKETS - 1) as f32;
                let index = (x as usize).min(POWER_BUCKETS - 2);
                let (a, b) = (power_samples[index], power_samples[index + 1]);
                let watts = (a > POWER_MISSING && b > POWER_MISSING).then(|| a.lerp(b, x - index as f32));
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
                let text: Text = if right { line.at(Vec2::ZERO).right(position) } else { line.at(position) };
                let color: Vec4 = vec4(0.82, 0.91, 0.87, opacity);
                draw_text(frame, text, color);
            }
        }
    }
}
