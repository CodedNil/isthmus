//! Draw the tower fan's rotating head independently of the cached room lighting.
use super::Frame;
use crate::{
    home::Kind,
    render::{camera::Perspective, scene::Scene, surface::coverage},
};
use core::f32::consts::{FRAC_PI_4, TAU};
use isthmus_2d::prelude::*;

/// The 519S sweeps through 90°. Home Assistant reports the switch, so the visual uses its own phase.
pub fn angle(time: f32, strength: f32) -> f32 {
    (time * (TAU / 8.0)).sin() * FRAC_PI_4 * strength
}

fn control(scene: &Scene, camera: Perspective) -> Option<(Vec2, f32, bool)> {
    let oscillating = scene.home.tower_oscillation()?;
    let (center, radius) = scene.marker(camera, scene.locate(Kind::TowerFan)?);
    let toward_middle = if center.x > camera.viewport.x * 0.5 { -1.0 } else { 1.0 };
    let button = 13.0;
    let position = center + Vec2::X * toward_middle * (radius.max(13.0) + button + 7.0);
    Some((position, button, oscillating))
}

pub fn oscillation_at(scene: &Scene, camera: Perspective, pointer: Vec2) -> Option<bool> {
    let (center, radius, oscillating) = control(scene, camera)?;
    (center.distance(pointer) <= radius + 3.0).then_some(oscillating)
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, yaw: f32) {
    let Some(index) = scene.locate(Kind::TowerFan) else { return };
    let (point, size) = scene.marker(camera, index);
    let center: Vec2 = point;
    let radius: f32 = size;
    let direction: Vec2 = camera.direction(scene.objects[index].axis.perp().rotate(Vec2::from_angle(yaw)));
    let running: bool = scene.home.tower_fan.running();
    frame
        .shader("tower fan head")
        .with((center, radius, direction, running))
        .bounds(Rect::from_center_size(center, Vec2::splat(radius * 2.0 + 2.0)))
        .paint(|_, surface| {
            let offset = (surface.pixel - center) / radius;
            let p = vec2(offset.dot(direction.perp()), offset.dot(direction));
            let pixel = radius.recip();
            let panel = Shape::rounded_rect(Quad::new(vec2(0.0, -0.15), vec2(0.85, 0.42), Vec2::X), 0.15);
            let display = coverage(panel.distance_at(p), pixel);
            let lamp = coverage(p.distance(vec2(0.24, -0.15)) - 0.065, pixel) * display;
            let vent =
                coverage((p.length() - 0.75).abs() - 0.078, pixel) * p.normalize_or_zero().y.smoothstep(0.52, 0.79);
            let color = if running { vec3(0.46, 0.84, 0.87) } else { vec3(0.32, 0.38, 0.39) };
            vec3(0.20, 0.25, 0.26).lerp(color, (lamp + vent).min(1.0)).extend(display.max(vent * 0.9))
        });

    if let Some((position, size, oscillating)) = control(scene, camera) {
        let center: Vec2 = position;
        let radius: f32 = size;
        let active: bool = oscillating;
        frame
            .shader("tower oscillation button")
            .with((center, radius, active))
            .shape(|_| Shape::circle(center, radius))
            .paint(|_, surface| {
                let rim = coverage((surface.distance + 0.9).abs() - 0.55, 1.0);
                let tint = if active { vec3(0.27, 0.72, 0.76) } else { vec3(0.30, 0.36, 0.39) };
                let local = (surface.pixel - center) / radius;
                let shaft = Shape::segment(vec2(-0.46, 0.0), vec2(0.46, 0.0), 0.05).distance_at(local);
                let tips = Shape::segment(vec2(0.25, 0.21), vec2(0.49, 0.0), 0.05).distance_at(local.abs());
                let arrow = coverage(shaft.min(tips), radius.recip());
                let ink = if active { vec3(0.65, 0.95, 0.97) } else { vec3(0.69, 0.77, 0.77) };
                vec3(0.078, 0.12, 0.14).lerp(tint, rim).lerp(ink, arrow).extend(0.97)
            });
    }
}
