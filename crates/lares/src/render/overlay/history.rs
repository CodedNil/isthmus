//! Render and inspect time-stamped readings without filling unavailable intervals.
use super::Frame;
use crate::{net::HistorySample, render::surface::coverage};
use isthmus::prelude::*;
use isthmus_2d::{Quad, Rect, Shape};

const MISSING: f32 = f32::MIN;

/// Current sensor reading and its lazily refreshed plot points.
#[derive(Default)]
pub(in crate::render) struct Series {
    pub current: Option<f32>,
    pub history: Option<Vec<HistorySample>>,
    pub curve: Vec<Vec2>,
}

impl Series {
    pub(in crate::render) fn sync(&mut self, current: Option<f32>, history: &Option<Vec<HistorySample>>) {
        self.current = current;
        if self.history != *history {
            self.history.clone_from(history);
            self.curve = curve(history.as_deref().unwrap_or_default());
        }
    }

    pub(in crate::render) fn samples(&self) -> &[HistorySample] {
        self.history.as_deref().unwrap_or_default()
    }
}

pub struct Panel {
    pub panel: Rect,
    pub plot: Rect,
}

impl Panel {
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

    pub(in crate::render) fn draw_panel(&self, frame: &mut Frame<'_>, opacity: f32) {
        panel(frame, self.panel, opacity);
    }

    pub fn time_at(&self, point: Vec2) -> f32 {
        ((point.x - self.plot.min.x) / self.plot.size().x).clamp(0.0, 1.0)
    }
}

fn sample_end(samples: &[Vec2], time: f32) -> usize {
    let (mut start, mut end) = (0, samples.len());
    while start < end {
        let middle = start + (end - start) / 2;
        if samples[middle].x <= time {
            start = middle + 1;
        } else {
            end = middle;
        }
    }
    start
}

fn smooth_samples(samples: &[Vec2]) -> Vec<Vec2> {
    const HALF_WINDOW: f32 = 20.0 / 1440.0;
    const INTERVAL: f32 = 5.0 / 1440.0;
    let mut curve = Vec::new();
    let mut samples = samples;
    while !samples.is_empty() {
        let count = samples.iter().position(|sample| sample.y <= MISSING).unwrap_or(samples.len());
        let (run, rest) = samples.split_at(count);
        if let Some(first) = run.first() {
            let end = rest.first().map_or(1.0, |gap| gap.x);
            let steps = ((end - first.x) / INTERVAL).ceil() as u32;
            for step in 0..=steps {
                let time = if step == steps { end } else { first.x + step as f32 * INTERVAL };
                let from = (time - HALF_WINDOW).max(first.x);
                let to = (time + HALF_WINDOW).min(end);
                let start = sample_end(run, from).saturating_sub(1);
                let mut area = 0.0;
                for (index, sample) in run.iter().enumerate().skip(start) {
                    if sample.x >= to {
                        break;
                    }
                    let next = run.get(index + 1).map_or(end, |next| next.x);
                    area += sample.y * (next.min(to) - sample.x.max(from));
                }
                let value = if to > from { area / (to - from) } else { run[start].y };
                curve.push(vec2(time, value));
            }
        }
        let Some((gap, remaining)) = rest.split_first() else { break };
        curve.push(*gap);
        samples = remaining;
    }
    curve
}

fn curve(history: &[HistorySample]) -> Vec<Vec2> {
    let samples: Vec<_> = history.iter().map(|sample| vec2(sample.time, sample.value.unwrap_or(MISSING))).collect();
    smooth_samples(&samples)
}

pub(in crate::render) fn reading_at(history: &[HistorySample], time: f32) -> Option<f32> {
    let end = history.partition_point(|sample| sample.time <= time);
    end.checked_sub(1).and_then(|index| history[index].value)
}

pub(in crate::render) fn time_label(time: f32) -> String {
    let minutes = ((1.0 - time) * 1440.0).round() as u32;
    if minutes == 0 { "Now".into() } else { format!("{}h {:02}m ago", minutes / 60, minutes % 60) }
}

/// Shared stroke and underfill for both regular power buckets and sparse air readings.
pub(super) fn trace_ink(uv_y: f32, height: f32, y: f32, slope: f32, half_width: f32, fill: f32) -> f32 {
    let distance = (uv_y - y) * height;
    let line = coverage(distance.abs() / (1.0 + slope * slope).sqrt() - half_width, 1.0);
    line.max(coverage(-distance, 1.0) * (1.0 - uv_y) * fill)
}

pub(super) fn cursor(x: f32, width: f32, probe: f32) -> f32 {
    if probe >= 0.0 { coverage((x - probe).abs() * width - 0.55, 1.0) } else { 0.0 }
}

pub(in crate::render) fn draw(
    frame: &mut Frame<'_>,
    curve: &[Vec2],
    chart: Rect,
    range: Vec2,
    tint: Vec3,
    opacity: f32,
    probe: f32,
) {
    frame.shader("history curve").with((curve, chart, range, tint, opacity, probe)).bounds(chart).paint(
        |_, surface| {
            let uv = chart.uv(surface.pixel);
            let size = chart.size();
            let time = uv.x;
            let split = sample_end(curve, time);
            let value = if split > 0 { curve[split - 1].y } else { MISSING };
            let span = (range.y - range.x).max(0.001);
            let (value, slope) = if value > MISSING && split < curve.len() && curve[split].y > MISSING {
                let next = curve[split];
                let from = curve[split - 1].x;
                let change = (next.y - value) / (next.x - from);
                (value + (time - from) * change, change * 0.92 * size.y / (span * size.x))
            } else {
                (value, 0.0)
            };
            let grid_y = ((uv.y - 0.04) * 2.17).round().clamp(0.0, 2.0) / 2.17 + 0.04;
            let grid = coverage((uv.y - grid_y).abs() * size.y - 0.45, 1.0) * 0.22;
            let cursor = cursor(time, size.x, probe) * 0.60;
            let y = 0.96 - (value - range.x) / span * 0.92;
            let trace = if value > MISSING { trace_ink(uv.y, size.y, y, slope, 0.75, 0.40) } else { 0.0 };
            tint.extend(grid.max(cursor).max(trace) * opacity)
        },
    );
}

pub(in crate::render) fn panel(frame: &mut Frame<'_>, rect: Rect, opacity: f32) {
    let panel: Quad = Quad::new(rect.center(), rect.size(), Vec2::X);
    let height = rect.size().y;
    let corner: f32 = if height < 80.0 { 8.0 } else { (height * 0.045).clamp(2.5, 17.0) };
    frame
        .shader("power graph panel")
        .with((panel, opacity, corner))
        .shape(|_| Shape::rounded_rect(panel, corner))
        .paint(|_, surface| {
            let local = panel.local(surface.pixel) / panel.size;
            vec3(0.067, 0.092, 0.098).lerp(vec3(0.112, 0.148, 0.143), 0.5 - local.y).extend(opacity * 0.97)
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_trace() {
        let samples = [vec2(0.0, 4.0), vec2(0.25, 14.0), vec2(0.255, 4.0), vec2(0.5, MISSING), vec2(0.75, -12.0)];
        let curve = smooth_samples(&samples);
        let peak = curve[sample_end(&curve, 0.25) - 1].y;
        assert!((4.0..8.0).contains(&peak));
        assert_eq!(curve[sample_end(&curve, 0.6) - 1].y.to_bits(), MISSING.to_bits());
        assert!((curve[sample_end(&curve, 0.75) - 1].y + 12.0).abs() < 0.001);
    }
}
