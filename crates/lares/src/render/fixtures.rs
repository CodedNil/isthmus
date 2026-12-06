//! Recessed bowls and the details on kitchen appliance cases.
use super::style::{Mark, coverage, grain};
use crate::home::Kind;
use isthmus::prelude::*;
use isthmus_2d::{Quad, Sdf as _, Shape};

fn rounded(p: Vec2, size: Vec2, radius: f32) -> f32 {
    Shape::rounded_rect(Quad::new(Vec2::ZERO, size, Vec2::X), radius).distance_at(p)
}

fn mask(p: Vec2, size: Vec2, radius: f32, pixel: f32) -> f32 {
    coverage(rounded(p, size, radius), pixel)
}

fn rim(distance: f32, width: f32, pixel: f32) -> f32 {
    coverage(distance.abs() - width, pixel)
}

pub fn purifier_vents(color: Vec3, along: f32, band_height: f32, pixel: f32) -> Vec3 {
    let rows = band_height / 0.006;
    let grid = vec2(along / 0.006 + 0.5 * rows.floor(), rows).fract_gl() - 0.5;
    let holes = coverage((grid.length() - 0.32) * 0.006, pixel) * (1.0 - pixel * 115.0).clamp(0.0, 1.0);
    color * (0.86 - holes * 0.40)
}

fn tap(p: Vec2, shift: Vec2, color: Vec3, length: f32, metal: Vec3, pixel: f32) -> Vec3 {
    let mount = coverage(p.length() - 0.018, pixel);
    let body = Shape::segment(Vec2::ZERO, Vec2::Y * length, 0.011).distance_at(p - shift);
    let sheen = 1.14 - (p.x / 0.022).abs().min(0.5);
    color.lerp(metal * 0.74, mount).lerp(metal * sheen, coverage(body, pixel))
}

/// Shades the slope between the rim and basin floor.
fn bowl(point: Vec2, shift: Vec2, size: Vec2, radii: Vec2, slope: f32, pixel: f32) -> (f32, f32, Vec2, Vec2) {
    let radius = if point.y < 0.0 { radii.x } else { radii.y };
    let edge = coverage(rounded(point, size, radius), pixel);
    let lower = point + shift;
    if edge <= 0.0 {
        return (0.0, 0.0, Vec2::ZERO, lower);
    }
    let floor_distance = rounded(lower, size - Vec2::splat(slope * 2.0), (radius - slope).max(0.009));
    let wall = (0.5 + floor_distance / slope).clamp(0.0, 1.0);
    if wall <= 0.0 {
        return (edge, 0.0, Vec2::ZERO, lower);
    }
    let normal_at = point + shift * (1.0 - wall);
    let dx = rounded(normal_at + Vec2::X * 0.002, size, radius) - rounded(normal_at - Vec2::X * 0.002, size, radius);
    let dy = rounded(normal_at + Vec2::Y * 0.002, size, radius) - rounded(normal_at - Vec2::Y * 0.002, size, radius);
    (edge, wall, vec2(dx, dy).normalize_or_zero() * (wall * edge), lower)
}

pub fn ceramic(mark: Mark, p: Vec2, distance: f32, lean: Vec2, pixel: f32) -> (Vec3, Vec4) {
    let q = mark.quad;
    let local_lean = vec2(lean.dot(q.axis), lean.dot(q.axis.perp()));
    let (center, size, radii, slope, depth) = match mark.kind {
        Kind::Bath => (vec2(0.0, 0.024), q.size - vec2(0.125, 0.235), vec2(0.115, 0.197), 0.092, 0.068),
        Kind::PedestalSink => (vec2(0.0, 0.028), q.size * vec2(0.80, 0.64), vec2(0.074, 0.137), 0.047, 0.037),
        Kind::Toilet => (vec2(0.0, 0.018), q.size * vec2(0.77, 0.79), Vec2::splat(q.size.x * 0.36), 0.057, 0.052),
        _ => (vec2(0.0, 0.035), q.size * vec2(0.83, 0.66), vec2(0.075, 0.146), 0.045, 0.035),
    };
    let (opening, wall, slope_normal, floor) = bowl(p - center, local_lean * depth, size, radii, slope, pixel);
    let rim_light = coverage(distance + 0.004, pixel) * coverage(-distance - 0.016, pixel);
    let porcelain = mark.color * (0.99 + rim_light * 0.11);
    let interior = porcelain * (0.80 - 0.24 * wall + slope_normal.dot(vec2(-0.14, 0.19)));
    let color = if mark.kind == Kind::Toilet {
        let depth = mask(floor - Vec2::Y * 0.018, size * vec2(0.59, 0.64), size.x * 0.28, pixel);
        let water = vec3(0.29, 0.42, 0.43) * (0.86 + 0.18 * (floor.y / size.y));
        porcelain.lerp(interior.lerp(water, depth), opening)
    } else {
        let (back, length) = if mark.kind == Kind::Bath { (0.465, 0.060) } else { (0.36, 0.050) };
        tap(
            p + Vec2::Y * (q.size.y * back),
            local_lean * 0.016,
            porcelain.lerp(interior, opening),
            length,
            vec3(0.46, 0.51, 0.53),
            pixel,
        )
    };
    let finish = (q.axis * slope_normal.x + q.axis.perp() * slope_normal.y).extend(1.0).normalize().extend(0.46);
    (color, finish)
}

pub fn stainless(mark: Mark, point: Vec2, lean: Vec2, pixel: f32) -> (Vec3, Vec4, f32) {
    let q = mark.quad;
    let p = q.local(point);
    let local_lean = vec2(lean.dot(q.axis), lean.dot(q.axis.perp()));
    let deck = vec2(0.16, 0.049);
    let border = rounded(p - deck, vec2(1.21, 0.34), 0.026);
    let sink = coverage(border, pixel);
    if sink <= 0.0 {
        return (Vec3::ZERO, Vec4::ZERO, 0.0);
    }

    let steel = vec3(0.38, 0.41, 0.42);
    let brushing = grain(p * vec2(1.0, 5.0), 33.0, pixel * 5.0);
    let drainer = mask(p - vec2(-0.237, 0.058), vec2(0.366, 0.27), 0.032, pixel);
    let groove = ((p.y / 0.044 + 0.5).fract_gl() - 0.5) * 0.044;
    let ridge = rim(groove, 0.005, pixel);
    let glimmer = rim(groove + 0.007, 0.0024, pixel);
    let mut color = steel
        * (0.89
            + 0.15 * brushing
            + rim(border + 0.006, 0.002, pixel) * 0.36
            + drainer * (glimmer * 0.31 - ridge * 0.28));
    let mut slope_normal = Vec2::ZERO;

    for index in 0..2 {
        let (x, width, radius) = if index == 0 { (0.067, 0.172, 0.043) } else { (0.469, 0.53, 0.048) };
        let center = vec2(x, 0.058);
        let size = vec2(width, 0.285);
        let (opening, wall, slope, _) = bowl(p - center, local_lean * 0.032, size, Vec2::splat(radius), 0.037, pixel);
        let aluminum = steel * (0.64 - 0.36 * wall + slope.dot(vec2(-0.14, 0.28)) + 0.095 * brushing);
        color = color.lerp(aluminum, opening);
        slope_normal += slope;
    }
    color = tap(p - vec2(0.181, 0.038), local_lean * 0.025, color, 0.062, vec3(0.085, 0.09, 0.092), pixel);
    let normal = (q.axis * slope_normal.x + q.axis.perp() * slope_normal.y).extend(1.0).normalize();
    (color, normal.extend(0.42), sink)
}

pub fn appliance_cap(mark: Mark, p: Vec2, distance: f32, pixel: f32) -> (Vec3, Vec4) {
    let q = mark.quad;
    let edge = rim(distance + 0.005, 0.002, pixel);
    let brushed = grain(p * vec2(1.0, 3.5), 42.0, pixel * 3.5);
    let mut color = mark.color * (0.89 + 0.16 * edge + 0.14 * brushed - 0.11 * p.y / q.size.y);
    match mark.kind {
        Kind::AirFryer => {
            let panel = mask(p - vec2(0.0, 0.080), vec2(0.34, 0.068), 0.023, pixel);
            let display = mask(p - vec2(0.0, 0.086), vec2(0.107, 0.026), 0.006, pixel);
            let copper = rim(distance + 0.004, 0.0018, pixel);
            let pull = mask(p - vec2(-0.060, 0.121), vec2(0.025, 0.022), 0.005, pixel);
            color = color
                .lerp(vec3(0.025, 0.030, 0.034), panel)
                .lerp(vec3(0.115, 0.144, 0.153), display)
                .lerp(vec3(0.54, 0.33, 0.17), copper * 0.72 + pull * (1.0 - copper * 0.72));
        }
        Kind::Kettle => {
            let r = (p + vec2(0.0, 0.005)).length();
            let body = 0.92 + 0.15 * (1.0 - p.length() / 0.16).clamp(0.0, 1.0);
            let lid = coverage(r - 0.071, pixel);
            let inset = coverage(r - 0.065, pixel);
            let knob = coverage(r - 0.017, pixel);
            let spout = Shape::segment(vec2(0.0, 0.082), vec2(0.0, 0.108), 0.012).distance_at(p);
            color = (color * body)
                .lerp(vec3(0.28, 0.26, 0.23), lid)
                .lerp(mark.color * 1.08, inset)
                .lerp(vec3(0.29, 0.31, 0.30), coverage(spout, pixel))
                .lerp(vec3(0.17, 0.16, 0.14), knob);
        }
        Kind::Toaster => {
            let trim = mask(p, vec2(0.244, 0.134), 0.024, pixel);
            let slot_point = vec2(p.x, p.y.abs() - 0.032);
            let slots = mask(slot_point, vec2(0.195, 0.030), 0.014, pixel);
            let inner = mask(slot_point - vec2(0.0, 0.002), vec2(0.181, 0.020), 0.009, pixel);
            color = color
                .lerp(vec3(0.24, 0.27, 0.28), trim)
                .lerp(vec3(0.095, 0.10, 0.105), slots)
                .lerp(vec3(0.022, 0.024, 0.028), inner);
        }
        _ => {
            let metal = mask(p + vec2(0.0, 0.013), q.size - vec2(0.022, 0.054), 0.010, pixel);
            let front = coverage((q.size.y * 0.44 - p.y) - 0.013, pixel);
            color = vec3(0.27, 0.30, 0.32).lerp(color, metal).lerp(vec3(0.07, 0.084, 0.09), front * 0.76);
        }
    }
    (color, vec4(0.0, 0.0, 1.0, 0.49))
}

pub fn appliance_side(mark: Mark, foot: Vec2, normal: Vec2, height: f32, pixel: f32) -> Vec3 {
    let q = mark.quad;
    let span = mark.top - mark.base;
    let p = vec2(q.local(foot).x, height * span);
    let front = coverage((0.72 - normal.dot(q.axis.perp())) * 0.06, pixel);
    match mark.kind {
        Kind::AirFryer => {
            let drawer = mask(p - vec2(0.0, span * 0.38), vec2(0.331, span * 0.63), 0.009, pixel);
            let pull = mask(p - vec2(-0.060, span * 0.36), vec2(0.019, span * 0.54), 0.004, pixel);
            let copper = rim(p.y - span * 0.94, 0.0015, pixel);
            mark.color
                .lerp(vec3(0.034, 0.040, 0.044), front)
                .lerp(vec3(0.115, 0.12, 0.125), drawer * front)
                .lerp(vec3(0.61, 0.36, 0.17), copper.max(pull * front))
        }
        Kind::Microwave => {
            let glass = mask(p - vec2(-0.046, span * 0.50), vec2(0.30, span * 0.78), 0.008, pixel);
            let handle = mask(p - vec2(0.086, span * 0.52), vec2(0.014, span * 0.63), 0.005, pixel);
            let pad = mask(p - vec2(0.162, span * 0.50), vec2(0.082, span * 0.76), 0.006, pixel);
            let keys = mask(p - vec2(0.162, span * 0.38), vec2(0.052, span * 0.26), 0.002, pixel);
            let display = mask(p - vec2(0.162, span * 0.72), vec2(0.046, span * 0.11), 0.0015, pixel);
            let reflection = (0.85 + p.y / span * 0.62 - p.x * 0.72).clamp(0.0, 1.5);
            mark.color
                .lerp(vec3(0.088, 0.11, 0.13) * reflection, glass * front)
                .lerp(vec3(0.60, 0.63, 0.63), handle * front)
                .lerp(vec3(0.055, 0.065, 0.069), pad * front)
                .lerp(vec3(0.18, 0.20, 0.20), keys * front)
                .lerp(vec3(0.19, 0.39, 0.33), display * front)
        }
        Kind::Kettle => {
            let base = coverage((height - 0.17) * span, pixel);
            let shoulder = 0.92 + 0.13 * normal.dot(vec2(-0.6, -0.8));
            mark.color.lerp(vec3(0.105, 0.11, 0.11), base) * shoulder
        }
        _ => {
            let base = coverage((height - 0.17) * span, pixel);
            let lever = mask(p - vec2(0.091, span * 0.67), vec2(0.029, span * 0.17), 0.003, pixel);
            let dial = coverage((p - vec2(0.091, span * 0.35)).length() - 0.006, pixel);
            mark.color.lerp(vec3(0.10, 0.11, 0.12), base.max(lever.max(dial) * front))
        }
    }
}
