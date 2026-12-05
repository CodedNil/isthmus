//! Filtered textile detail for upholstered furniture and bedding.
use super::style::{coverage, hash};
use core::f32::consts::{FRAC_PI_2, TAU};
use isthmus::prelude::*;
use isthmus_2d::{Sdf as _, Shape};

pub const FRINGE_REACH: f32 = 0.053;

pub fn woven(point: Vec2, pixel: f32, pitch: f32) -> f32 {
    let thread = point / pitch + (point.yx() * vec2(41.0, 35.0)).sin() * 0.12;
    let warp = (thread.x * TAU).cos();
    let weft = (thread.y * TAU).cos();
    let crossing = (thread.x * TAU * 0.5).cos() * (thread.y * TAU * 0.5).cos();
    let detail = (1.0 - pixel / pitch * 1.75).clamp(0.0, 1.0);
    let dye = (point.x * 21.0 + point.y * 16.0).sin() * (point.y * 26.0 - point.x * 9.0).cos() * 0.013;
    1.0 + dye + (warp * 0.036 + weft * 0.045 + crossing * 0.056) * detail
}

pub fn knit(point: Vec2, pixel: f32) -> f32 {
    let stitch = point / vec2(0.013, 0.016) + (point.yx() * 31.0).sin() * 0.06;
    let column = stitch.x.fract_gl() - 0.5;
    let row = (stitch.y + column.abs() * 0.94).fract_gl() - 0.5;
    let ridges = (0.68 - column.abs() * 1.1 - row.abs() * 1.65).clamp(0.0, 1.0);
    let detail = (1.0 - pixel / 0.008).clamp(0.0, 1.0);
    let dye = (point.y * 27.0 + point.x * 19.0).sin() * 0.018;
    1.0 + dye + (ridges - 0.24) * 0.50 * detail
}

pub fn drape(uv: Vec2) -> f32 {
    let edge = ((uv.x.abs() - 0.23) * 3.55).clamp(0.0, 1.0);
    let folds = (uv.y * 39.0 + uv.x * 5.5 + (uv.y * 12.2).sin() * 0.72).sin();
    let broad = (uv.x * 13.1 + uv.y * 3.9).cos();
    1.0 + edge * (folds * 0.10 + broad * 0.055) + broad * 0.034
}

fn fibre(along: f32, cross: f32, length: f32, width: f32, pixel: f32) -> f32 {
    let tip = along / length;
    let end = (1.0 - tip * tip).max(0.0);
    let edge = (cross.abs() - width * end).max(along.abs() - length);
    let cover = coverage(edge, pixel + 0.085);
    cover * cover * (0.53 + end * 0.47)
}

/// Softly lit groups of curved fibres. Sample neighbouring groups so their tips can overlap.
pub fn pile(point: Vec2, pixel: f32, shag: bool) -> f32 {
    let pitch = if shag { 0.069 } else { 0.036 };
    let contrast = if shag { 0.21 } else { 0.12 };
    let footprint = pixel / pitch;
    let detail = (1.0 - footprint * 2.10).clamp(0.0, 1.0);
    if detail <= 0.0 {
        return 1.0;
    }
    let p = point.rotate(vec2(0.8, 0.6)) / pitch;
    let first = (p - 0.5).floor();
    let mut lights: f32 = 0.0;
    let mut shade: f32 = 0.0;
    for y in 0..2 {
        for x in 0..2 {
            let cell = first + vec2(x as f32, y as f32);
            let seed = hash(cell + 4.9);
            let variation = vec2(hash(cell - 2.5), hash(cell + 17.4));
            let offset = p - cell - (variation * 0.29 + 0.355);
            let axis = Vec2::from_angle(seed * TAU);
            let along = offset.dot(axis);
            let cross = offset.dot(axis.perp()) - along * along * (variation.x - 0.5) * 2.2;
            let length = 0.33 + seed * 0.15;
            let width = 0.115 + variation.y * 0.065;
            let a = fibre(along, cross, length, width, footprint);
            let b = fibre(along + 0.076, cross - 0.14, length * 0.79, width * 0.71, footprint);
            let c = fibre(along - 0.065, cross + 0.13, length * 0.68, width * 0.66, footprint);
            let backing = fibre(along + 0.026, cross + 0.055, length + 0.05, width + 0.13, footprint);
            lights = lights.max(a * (0.62 + seed * 0.38)).max(b * 0.74).max(c * 0.61);
            shade = shade.max(backing * (0.74 + variation.y * 0.26));
        }
    }
    1.0 + (lights - shade * 0.62) * detail * contrast
}

/// Irregular yarn ends along the rounded rug edge, with gaps between the tufts.
pub fn fringe(point: Vec2, half: Vec2, radius: f32, distance: f32) -> f32 {
    let core = half - radius;
    let edge = point.abs() - core;
    let width = 2.0 * core.x;
    let height = 2.0 * core.y;
    let quarter = radius * FRAC_PI_2;
    let right = width + quarter;
    let bottom = right + height + quarter;
    let left = bottom + width + quarter;
    let along = if edge.min_element() > 0.0 {
        let curve = radius * edge.y.atan2(edge.x);
        if point.x > 0.0 {
            if point.y > 0.0 { bottom - quarter + curve } else { right - curve }
        } else if point.y > 0.0 {
            left - curve
        } else {
            left + height + curve
        }
    } else if edge.x > edge.y {
        if point.x > 0.0 { right + point.y + core.y } else { left + core.y - point.y }
    } else if point.y > 0.0 {
        bottom + core.x - point.x
    } else {
        point.x + core.x
    };

    let perimeter = left + height + quarter;
    let count = (perimeter / 0.022).round().max(1.0);
    let pitch = perimeter / count;
    let position = along / pitch;
    let sample = vec2(0.0, distance);
    let mut contour = distance;
    for neighbour in 0..3 {
        let cell = position.floor() + neighbour as f32 - 1.0;
        let id = vec2(cell - (cell / count).floor() * count, 33.75);
        let offset = hash(id + 10.6);
        let strand = hash(id - 7.93);
        if strand > 0.13 {
            let length = 0.011 + 0.014 * strand * (1.0 + strand);
            let bend = (hash(id + 19.3) - 0.5) * 0.026;
            let curl = (hash(id - 2.7) - 0.5) * 0.017;
            let root = vec2((cell + 0.22 + 0.56 * offset - position) * pitch, -0.004);
            let first = root + vec2(bend * 0.75, length * 0.37);
            let second = root + vec2(bend + curl * 0.35, length * 0.72);
            let tip = root + vec2(bend * 0.48 + curl, length);
            let width = 0.010 + offset * 0.006;
            let fluff = if curl < 0.0 { 1.0 } else { -1.0 };
            let tuft = tip + vec2(fluff * width * 0.38, -length * 0.14);
            contour = contour
                .min(Shape::segment(root, first, width).distance_at(sample))
                .min(Shape::segment(first, second, width * 0.94).distance_at(sample))
                .min(Shape::segment(second, tip, width * 0.73).distance_at(sample))
                .min(Shape::segment(first, tuft, width * 0.59).distance_at(sample));
        }
    }
    contour
}
