//! Render and inspect time-stamped readings without filling unavailable intervals.
use super::{Frame, draw_text, fit_line};
use crate::{protocol::HistorySample, render::surface::coverage};
use isthmus_2d::prelude::*;

pub const MISSING: f32 = f32::MIN;

#[derive(Clone, Copy)]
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
        Some(Self::from_rect(panel))
    }

    pub fn anchored(anchor: Vec2, viewport: Vec2, gap: f32) -> Option<Self> {
        if viewport.x < 160.0 || viewport.y < 120.0 {
            return None;
        }
        let extent = vec2(328.0, 208.0).min(viewport - 18.0);
        Some(Self::from_rect(beside(anchor, extent, viewport, gap)))
    }

    fn from_rect(panel: Rect) -> Self {
        let plot = Rect::new(panel.min + vec2(14.0, 52.0), panel.max - vec2(14.0, 28.0));
        Self { panel, plot }
    }
}

pub fn probe(plot: Rect, point: Vec2) -> f32 {
    plot.uv(point).x.clamp(0.0, 1.0)
}

/// Put a card beside the anchor, using the roomier side on small screens.
pub fn beside(anchor: Vec2, extent: Vec2, viewport: Vec2, gap: f32) -> Rect {
    let inset = Vec2::splat(8.0);
    let fits = viewport - inset - extent;
    let right = anchor.x + gap;
    let left = anchor.x - gap - extent.x;
    let below = anchor.y + gap;
    let above = anchor.y - gap - extent.y;
    let position = if right <= fits.x || left >= inset.x {
        vec2(
            if right <= fits.x && (left < inset.x || anchor.x <= viewport.x * 0.5) { right } else { left },
            anchor.y - 22.0,
        )
    } else {
        let y = if below <= fits.y || (above < inset.y && anchor.y < viewport.y * 0.5) { below } else { above };
        vec2(anchor.x - extent.x * 0.5, y)
    };
    let min = position.clamp(inset, fits.max(inset));
    Rect::new(min, min + extent)
}

pub fn card_hover(anchor: Vec2, card: Rect, point: Vec2) -> bool {
    let edge = anchor.clamp(card.min, card.max);
    let bridge = edge - anchor;
    let fraction = ((point - anchor).dot(bridge) / bridge.length_squared().max(1.0)).clamp(0.0, 1.0);
    card.expanded(5.0).contains(point) || (fraction > 0.0 && point.distance(anchor + bridge * fraction) <= 6.0)
}

const INK: Vec3 = vec3(0.96, 0.98, 0.97);
const MUTED: Vec3 = vec3(0.80, 0.88, 0.86);

pub fn heading(frame: &mut Frame<'_>, panel: Rect, title: &str, value: &str, opacity: f32) {
    let row = panel.expanded(-14.0);
    text_row(frame, row, panel.min.y + 20.0, title, value, opacity, 20.0, INK);
}

pub fn body(frame: &mut Frame<'_>, area: Rect, y: f32, left: &str, right: &str, opacity: f32) {
    text_row(frame, area, y, left, right, opacity, 16.0, INK);
}

pub fn labels(frame: &mut Frame<'_>, area: Rect, y: f32, left: &str, right: &str, opacity: f32) {
    text_row(frame, area, y, left, right, opacity, 14.0, MUTED);
}

fn text_row(frame: &mut Frame<'_>, area: Rect, y: f32, left: &str, right: &str, opacity: f32, size: f32, ink: Vec3) {
    let width = area.size().x;
    let gap = 10.0;
    let right_width = if right.is_empty() { 0.0 } else { Line::new(right, size, 680.0).text.width.min(width * 0.45) };
    let left_width = if right.is_empty() { width } else { width - right_width - gap };
    let color = ink.extend(opacity);
    if !left.is_empty() {
        let weight = if size >= 20.0 { 720.0 } else { 580.0 };
        draw_text(frame, fit_line(left, size, weight, left_width).at(vec2(area.min.x, y)), color);
    }
    if !right.is_empty() {
        draw_text(frame, fit_line(right, size, 680.0, right_width).right(vec2(area.max.x, y)), color);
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

/// A moving average of each run of readings, as points of time and value separated by `MISSING` gaps.
pub fn curve(history: &[HistorySample]) -> Vec<Vec2> {
    const HALF_WINDOW: f32 = 20.0 / 1440.0;
    const INTERVAL: f32 = 5.0 / 1440.0;
    let samples: Vec<_> = history.iter().map(|sample| vec2(sample.time, sample.value.unwrap_or(MISSING))).collect();
    let mut curve = Vec::new();
    let mut samples = samples.as_slice();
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
                for (index, sample) in run.iter().enumerate().skip(start).take_while(|(_, sample)| sample.x < to) {
                    let next = run.get(index + 1).map_or(end, |next| next.x);
                    area += sample.y * (next.min(to) - sample.x.max(from));
                }
                curve.push(vec2(time, if to > from { area / (to - from) } else { run[start].y }));
            }
        }
        curve.extend(rest.first());
        samples = rest.get(1..).unwrap_or_default();
    }
    curve
}

pub fn reading_at(history: &[HistorySample], time: f32) -> Option<f32> {
    history[..history.partition_point(|sample| sample.time <= time)].last()?.value
}

pub fn time_label(time: f32) -> String {
    time_label_for(time, 1440.0)
}

pub fn time_label_for(time: f32, window_minutes: f32) -> String {
    let minutes = ((1.0 - time) * window_minutes).round() as u32;
    match minutes {
        0 => "Now".into(),
        1..60 => format!("{minutes}m ago"),
        _ => format!("{}h {:02}m ago", minutes / 60, minutes % 60),
    }
}

/// Shared stroke and underfill for both regular power buckets and sparse air readings.
pub fn trace_ink(uv_y: f32, height: f32, y: f32, slope: f32, half_width: f32, fill: f32) -> f32 {
    let distance = (uv_y - y) * height;
    let line = coverage(distance.abs() / (1.0 + slope * slope).sqrt() - half_width, 1.0);
    line.max(coverage(-distance, 1.0) * (1.0 - uv_y) * fill)
}

/// A line at the inspected time, or nothing when it is negative.
pub fn cursor(x: f32, width: f32, probe: f32) -> f32 {
    if probe >= 0.0 { coverage((x - probe).abs() * width - 0.55, 1.0) } else { 0.0 }
}

pub fn draw(
    frame: &mut Frame<'_>,
    curve: &[Vec2],
    chart: Rect,
    range: Vec2,
    tint: Vec3,
    opacity: f32,
    inspected: Option<f32>,
) {
    let probe: f32 = inspected.unwrap_or(-1.0);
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
            let grid = coverage((uv.y - grid_y).abs() * size.y - 0.45, 1.0) * 0.14;
            let y = 0.96 - (value - range.x) / span * 0.92;
            let trace = if value > MISSING { trace_ink(uv.y, size.y, y, slope, 0.85, 0.22) } else { 0.0 };
            tint.extend(grid.max(cursor(time, size.x, probe) * 0.60).max(trace) * opacity)
        },
    );
}

pub fn panel(frame: &mut Frame<'_>, rect: Rect, opacity: f32) {
    let panel: Quad = rect.into();
    let height = panel.size.y;
    let corner: f32 = if height < 80.0 { 8.0 } else { (height * 0.045).clamp(2.5, 17.0) };
    frame
        .shader("power graph panel")
        .with((panel, opacity, corner))
        .shape(|_| Shape::rounded_rect(panel, corner))
        .paint(|_, surface| {
            let local = panel.local(surface.pixel) / panel.size;
            vec3(0.051, 0.071, 0.077).lerp(vec3(0.087, 0.114, 0.114), 0.5 - local.y).extend(opacity)
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_trace() {
        let samples = [(0.0, Some(4.0)), (0.25, Some(14.0)), (0.255, Some(4.0)), (0.5, None), (0.75, Some(-12.0))];
        let curve = curve(&samples.map(|(time, value)| HistorySample { time, value }));
        let peak = curve[sample_end(&curve, 0.25) - 1].y;
        assert!((4.0..8.0).contains(&peak));
        assert_eq!(curve[sample_end(&curve, 0.6) - 1].y.to_bits(), MISSING.to_bits());
        assert!((curve[sample_end(&curve, 0.75) - 1].y + 12.0).abs() < 0.001);
    }
}
