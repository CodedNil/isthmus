//! Wood figure sampled in metres on the plan and in each piece's local coordinates.
use super::style::{coverage, grain, hash};
use core::f32::consts::TAU;
use isthmus::prelude::*;

fn streaks(p: Vec2, frequency: Vec2, pixel: f32) -> f32 {
    grain(p * frequency, 1.0, pixel * frequency.max_element())
}

/// Growth bands, open pores, and the across-grain slope left by sanding.
fn figure(p: Vec2, pixel: f32) -> Vec3 {
    let sweep = streaks(p + 1.6, vec2(2.1, 8.0), pixel);
    let wave = (p.x * 9.1 + p.y * 6.7).sin() * 0.008;
    let curve = p + Vec2::Y * (sweep * 0.035 + wave);
    let growth = curve.y * 42.0 + streaks(p - 3.8, vec2(2.4, 16.0), pixel) * 0.62;
    let band = (growth.fract_gl() - 0.5).abs();
    let latewood = coverage(band - 0.075, pixel * 42.0) * (1.0 - pixel * 68.0).clamp(0.0, 1.0);
    let vessels = streaks(curve - 4.7, vec2(38.0, 211.0), pixel);
    let pores = (vessels - 0.09).max(0.0) * 2.3;
    let ribs = (growth * TAU).sin() * (1.0 - pixel * 79.0).clamp(0.0, 1.0);
    let body = streaks(curve, vec2(1.6, 34.0), pixel) * 0.55 + sweep * 0.20;
    vec3(body + (0.16 - latewood) * 0.27 - pores * 0.24, ribs * 0.8 + vessels, pores * 0.55 + latewood * 0.45)
}

pub(super) fn furniture(p: Vec2, axis: Vec2, pale: bool, pixel: f32) -> (f32, Vec4) {
    let detail = figure(p, pixel);
    let (contrast, base, relief) = if pale { (0.25, 0.58, 0.022) } else { (0.43, 0.45, 0.052) };
    let slope = axis.perp() * (detail.y * relief);
    let normal = slope.extend(1.0).normalize();
    let roughness = base + detail.z * 0.19 + (pixel * 3.0).min(0.05);
    (1.0 + detail.x * contrast, normal.extend(roughness))
}

fn joint(column: f32, row: f32) -> f32 {
    column * 1.22 + (hash(vec2(column, row) + 38.1) - 0.5) * 0.57
}

/// A ragged branch root with a darker broken centre and stain following the surrounding fibers.
fn knot(offset: Vec2, id: Vec2, strength: f32, pixel: f32) -> Vec2 {
    if offset.x.abs() > 0.26 || offset.y.abs() > 0.093 {
        return Vec2::ZERO;
    }
    let turn = (hash(id - 11.6) - 0.5) * 0.96;
    let radius = vec2(0.013 + hash(id - 42.9) * 0.040, 0.008 + hash(id + 7.3) * 0.022);
    let root = Vec2::from_angle(turn).rotate(offset) / radius;
    let split = grain(offset + id, 79.0, pixel);
    let chips = grain(offset - id, 154.0, pixel);
    let across = root.y + root.x * root.x / (1.0 + root.x.abs()) * 0.14;
    let edge = vec2(root.x + 0.42 * split, across + 0.62 * split).length();
    let fracture = coverage(edge - 0.63 + (split + chips) * 0.38, pixel / radius.min_element());

    let side = if strength > 0.73 { 1.0 } else { -1.0 };
    let trail = vec2((root.x - side * 0.93) * 0.32, across * 0.81 + split * 0.77).length();
    let stain = (1.0 - trail * 0.75 + split * 0.24).clamp(0.0, 1.0).powi(2) * (0.69 + 0.60 * chips);
    let scatter = (1.0 - edge * 0.33).clamp(0.0, 1.0).powi(2);
    let deflection = scatter * offset.y / (offset.y.abs() + 0.011) * radius.y * 1.24;
    vec2(deflection, (fracture * 0.47 + stain * 0.35) * strength)
}

pub(super) fn floorboards(color: Vec3, p: Vec2, lean: Vec2, pixel: f32) -> (Vec3, f32) {
    let width = 0.17;
    let row = (p.y / width).floor();
    let x = p.x + hash(vec2(row, -17.0)) * 1.22;
    let column = (x / 1.22).floor();
    let left = joint(column, row);
    let right = joint(column + 1.0, row);
    let (column, left, right) = if x < left {
        (column - 1.0, joint(column - 1.0, row), left)
    } else if x > right {
        (column + 1.0, right, joint(column + 2.0, row))
    } else {
        (column, left, right)
    };
    let y = p.y - row * width;
    let edge = (x - left).min(right - x).min(y.min(width - y));
    let seam = coverage(edge - 0.0011, pixel);
    let id = vec2(column, row);
    let tone = hash(id);

    let seed = hash(id + vec2(63.1, 17.3));
    let defect = if seed > 0.56 {
        let centre = vec2(left.lerp(right, 0.08 + hash(id + 21.7) * 0.84), 0.018 + hash(id - 12.8) * 0.134);
        knot(vec2(x, y) - centre, id, seed, pixel)
    } else {
        Vec2::ZERO
    };
    let fibers = vec2(x - left + tone * 9.1, y + defect.x + seed * 3.7);
    let detail = figure(fibers, pixel);
    let shade = 1.0 + (tone - 0.5) * 0.11 + detail.x * 0.19 - seam * 0.22;
    let albedo = (color * shade).lerp(color * vec3(0.37, 0.32, 0.28), defect.y * 0.51);
    let normal = vec3(0.0, detail.y * 0.027, 1.0).normalize();
    let roughness = 0.53 + tone * 0.073 + detail.z * 0.16 + seam * 0.12;
    // A broad satin lobe rides the existing diffuse lighting on the large floor area.
    let view = (-lean).extend(1.0).normalize();
    let half = (view + vec3(-0.31, 0.20, 0.93)).normalize();
    let lobe = normal.dot(half).max(0.0).powi(14);
    let sheen = lobe * (1.0 - roughness) * (0.047 + detail.y * 0.011) * (1.0 - seam);
    (albedo, sheen)
}
