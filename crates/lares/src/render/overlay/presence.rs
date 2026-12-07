//! Room hover wash and tracked occupants, drawn over the lit plan.
use super::{Frame, smooth};
use crate::{
    presence::Ghost,
    render::{
        Globals, WALL_HEIGHT,
        geometry::scene::Scene,
        surface::{HEIGHT_SCALE, coverage},
    },
};
use isthmus::prelude::*;
use isthmus_2d::{Quad, Rect, Sdf as _, Shape};

pub(in crate::render) fn rooms(
    frame: &mut Frame<'_>,
    scene: &Scene,
    globals: Globals,
    size: Vec2,
    room_vertices: &[Vec2],
    room_ranges: &[UVec2],
) {
    for (index, room) in scene.room_regions.iter().enumerate() {
        let glow = room.glow;
        if glow <= 0.0 {
            continue;
        }
        let room_range: UVec2 = room_ranges[index];
        let strength: f32 = smooth(glow);
        let min = size * 0.5 + globals.camera.project(room.bounds.min).0;
        let max = size * 0.5 + globals.camera.project(room.bounds.max).0;
        frame
            .shader("room hover wash")
            .with((room_vertices, room_range, strength))
            .bounds(Rect::new(min, max).expanded(7.0))
            .paint(|frame, surface| {
                let (point, _, pixel) = frame.globals.camera.sightline(surface.pixel - frame.screen_size * 0.5);
                let mut nearest = f32::MAX;
                let mut inside = false;
                for index in room_range.x..room_range.y {
                    let start = room_vertices[index as usize];
                    let end = room_vertices[index as usize + 1];
                    let edge = Shape::segment(start, end, 0.0).distance_at(point);
                    nearest = nearest.min(edge);
                    if (start.y > point.y) != (end.y > point.y) {
                        let x = start.x + (point.y - start.y) * (end.x - start.x) / (end.y - start.y);
                        inside = inside != (x > point.x);
                    }
                }
                let distance = nearest / pixel;
                let halo = (1.0 - distance / (3.0 + strength * 6.0)).clamp(0.0, 1.0);
                let line = coverage(distance - 0.45, 1.0) * 0.10;
                let wash = if inside {
                    let inner = (1.0 - distance / (8.0 + strength * 28.0)).clamp(0.0, 1.0);
                    0.042 + inner * inner * 0.038
                } else {
                    0.0
                };
                vec3(0.79, 0.96, 0.90).extend((wash + line + halo * halo * 0.075) * strength)
            });
    }
}

pub(in crate::render) fn people(frame: &mut Frame<'_>, people: &[Ghost], globals: Globals, size: Vec2) {
    for person in people {
        let (projected, scale) = globals.camera.project(person.position);
        if !scale.is_finite() || scale <= 0.0 || !projected.is_finite() {
            continue;
        }
        let center: Vec2 = size * 0.5 + projected;
        let footprint: Vec2 = person.profile * (0.54 * scale);
        let opacity: f32 = person.opacity;
        let dot_strength: f32 = if person.height_bounds.is_some() { 0.20 } else { 0.94 };
        frame
            .shader("plan presence")
            .with((center, footprint, opacity, dot_strength))
            .bounds(Rect::from_center_size(center, footprint + 4.0))
            .paint(|_frame, surface| {
                let radius = footprint.min_element() * 0.5;
                let d = Shape::rounded_rect(Quad::new(center, footprint, Vec2::X), radius).distance_at(surface.pixel);
                let ring = coverage(d.abs() - 1.10, 1.0);
                let dot = coverage(d + radius * 0.67, 1.0);
                vec3(0.57, 0.96, 0.84).extend(opacity * (ring * 0.79 + dot * dot_strength))
            });
        if let Some(height) = person.height_bounds {
            let height = height.min(Vec2::splat(WALL_HEIGHT));
            let (low, _) = globals.camera.project_at(person.position, height.x * HEIGHT_SCALE);
            let (high, scale) = globals.camera.project_at(person.position, height.y * HEIGHT_SCALE);
            let start: Vec2 = size * 0.5 + low;
            let tip: Vec2 = size * 0.5 + high;
            let width: f32 = (0.105 * scale).max(2.0);
            let cap_size: Vec2 = person.profile * (width * 2.0);
            let bounds = Rect::new(center.min(start).min(tip), center.max(start).max(tip))
                .expanded(cap_size.max_element() * 0.5 + 2.0);
            frame.shader("presence height").with((center, start, tip, width, cap_size, opacity)).bounds(bounds).paint(
                |_, surface| {
                    let distance = |a: Vec2, b: Vec2| {
                        let axis = b - a;
                        let t = ((surface.pixel - a).dot(axis) / axis.length_squared().max(0.001)).clamp(0.0, 1.0);
                        (surface.pixel - a - axis * t).length()
                    };
                    let guide = coverage(distance(center, start) - width * 0.16, 1.0) * 0.32;
                    let body = coverage(distance(start, tip) - width * 0.44, 1.0) * 0.51;
                    let marker = Shape::rounded_rect(Quad::new(tip, cap_size, Vec2::X), cap_size.min_element() * 0.5);
                    let cap = coverage(marker.distance_at(surface.pixel), 1.0) * 0.86;
                    vec3(0.57, 0.96, 0.84).extend(guide.max(body).max(cap) * opacity)
                },
            );
        }
    }
}
