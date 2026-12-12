//! Room hover wash and tracked occupants, drawn over the lit plan.
use super::{Frame, Overlays, smooth};
use crate::{
    client::presence::Ghost,
    render::{
        WALL_HEIGHT,
        geometry::camera::Perspective,
        scene::Scene,
        surface::{HEIGHT_SCALE, coverage},
    },
};
use isthmus_2d::prelude::*;

pub fn rooms(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, overlays: &Overlays) {
    for (room, glow) in scene.rooms.iter().zip(overlays.room_glow).filter(|(_, glow)| *glow > 0.0) {
        let outline: &[Vec2] = &room.rounded;
        let strength: f32 = smooth(glow);
        let bounds = camera.project_rect(room.bounds, 0.0).expanded(7.0);
        frame.shader("room hover wash").with((outline, strength)).bounds(bounds).paint(|frame, surface| {
            let (point, _, pixel) = frame.globals.camera.sightline(surface.pixel);
            let mut nearest = f32::MAX;
            let mut inside = false;
            for index in 1..outline.len() {
                let start = outline[index - 1];
                let end = outline[index];
                nearest = nearest.min(Shape::segment(start, end, 0.0).distance_at(point));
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

pub fn people(frame: &mut Frame<'_>, camera: Perspective, people: &[Ghost]) {
    for person in people {
        let (projected, scale) = camera.project(person.position, 0.0);
        let center: Vec2 = projected;
        let footprint: Vec2 = camera.footprint(person.profile) * (0.54 * scale);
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
            let height = height.min(Vec2::splat(WALL_HEIGHT)) * HEIGHT_SCALE;
            let (high, scale) = camera.project(person.position, height.y);
            let start: Vec2 = camera.project(person.position, height.x).0;
            let tip: Vec2 = high;
            let width: f32 = (0.105 * scale).max(2.0);
            let cap_size: Vec2 = camera.footprint(person.profile) * (width * 2.0);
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

pub fn calibration_mark(frame: &mut Frame<'_>, center: Vec2, radius: f32, tint: Vec4) {
    frame
        .shader("calibration marker")
        .with((center, radius, tint))
        .bounds(Rect::from_center_size(center, Vec2::splat(radius * 2.0 + 7.0)))
        .paint(|_, surface| {
            let distance = (surface.pixel - center).length();
            let outer = coverage(distance - radius - 1.6, 1.0);
            let ring = coverage(distance - radius, 1.0);
            let inside = coverage(distance - radius + 2.8, 1.0);
            let center = coverage(distance - radius * 0.44, 1.0);
            let dark = vec3(0.08, 0.10, 0.11);
            dark.lerp(tint.truncate(), (ring - inside + center).min(1.0)).extend(outer * tint.w)
        });
}
