//! Ray intervals for projected caps and light blockers.
use isthmus::prelude::*;

pub(in crate::render) const EMPTY: Vec2 = vec2(f32::MAX, f32::MIN);

pub(in crate::render) fn slabs(point: Vec2, ray: Vec2, half: Vec2) -> (Vec2, Vec2) {
    (slab(point.x, ray.x, -half.x, half.x), slab(point.y, ray.y, -half.y, half.y))
}

pub(in crate::render) const fn span_intersection(a: Vec2, b: Vec2) -> Vec2 {
    vec2(a.x.max(b.x), a.y.min(b.y))
}

pub(in crate::render) const fn span_union(a: Vec2, b: Vec2) -> Vec2 {
    vec2(a.x.min(b.x), a.y.max(b.y))
}

pub(in crate::render) fn slab(point: f32, ray: f32, low: f32, high: f32) -> Vec2 {
    if ray.abs() < 0.000_001 {
        return if point >= low && point <= high { vec2(f32::MIN, f32::MAX) } else { EMPTY };
    }
    let a = (low - point) / ray;
    let b = (high - point) / ray;
    vec2(a.min(b), a.max(b))
}

/// Interval cut from the line `point - direction * t` by a box about the origin.
fn box_span(point: Vec2, direction: Vec2, half: Vec2) -> Vec2 {
    let signs = vec2(if direction.x < 0.0 { -1.0 } else { 1.0 }, if direction.y < 0.0 { -1.0 } else { 1.0 });
    let axis = direction.abs().max(Vec2::splat(0.000_001)) * signs;
    let a = (point - half) / axis;
    let b = (point + half) / axis;
    let low = a.min(b).max_element();
    let high = a.max(b).min_element();
    if low <= high { vec2(low, high) } else { EMPTY }
}

fn circle_span(point: Vec2, direction: Vec2, radius: f32) -> Vec2 {
    let across = point.perp_dot(direction);
    let remainder = radius * radius - across * across;
    if remainder < 0.0 {
        return EMPTY;
    }
    let center = point.dot(direction);
    let reach = remainder.sqrt();
    vec2(center - reach, center + reach)
}

pub(in crate::render) fn rounded_span(point: Vec2, direction: Vec2, core: Vec2, radius: f32) -> Vec2 {
    if core == Vec2::ZERO {
        return circle_span(point, direction, radius);
    }
    // A round rectangle is the union of two crossed strips and four corner circles.
    let x = box_span(point, direction, core + Vec2::X * radius);
    let y = box_span(point, direction, core + Vec2::Y * radius);
    let mut span = span_union(x, y);
    for i in 0..4 {
        let corner = core * vec2((i & 1) as f32, (i >> 1) as f32).mul_add(Vec2::splat(2.0), Vec2::NEG_ONE);
        let arc = circle_span(point - corner, direction, radius);
        span = span_union(span, arc);
    }
    span
}
