//! Direct map controls for the desk heater and tower fan.
use super::{Frame, draw_text};
use crate::{
    protocol::DeviceId,
    render::{geometry::camera::Perspective, scene::Scene, surface::coverage},
};
use core::f32::consts::{FRAC_PI_4, TAU};
use isthmus_2d::prelude::*;

fn power_button((center, radius): (Vec2, f32)) -> (Vec2, f32) {
    (center - Vec2::Y * (radius * 0.40).max(5.0), (radius * 0.31).clamp(6.5, 26.0))
}

pub fn heater_button_at(scene: &Scene, camera: Perspective, pointer: Vec2) -> bool {
    scene.home.heater.heating()
        && scene.device(DeviceId::Heater).is_some_and(|heater| {
            let (button, radius) = power_button(scene.marker(camera, heater));
            pointer.distance(button) <= radius.max(11.0)
        })
}

pub fn draw_heater(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
    let heater = scene.home.heater;
    let Some(watts) = heater.watts.filter(|&watts| heater.powered && watts >= 2.0) else { return };
    let Some(heater) = scene.device(DeviceId::Heater) else { return };
    let cap = scene.marker(camera, heater);
    let (center, radius) = cap;
    let heating = scene.home.heater.heating();
    let line = Line::new(&format!("{watts:.0} W"), (radius * 0.47).clamp(9.0, 32.0), 700.0);
    let label = center + Vec2::Y * if heating { (radius * 0.30).max(6.0) } else { 0.0 };
    draw_text(frame, line.centered(label), vec4(1.0, 0.91, 0.77, 1.0));
    if heating {
        let button = power_button(cap);
        let button_pos: Vec2 = button.0;
        let button_radius: f32 = button.1;
        frame
            .shader("heater shutoff")
            .with((button_pos, button_radius))
            .shape(|_| Shape::circle(button_pos, button_radius))
            .paint(|_, surface| {
                let p = (surface.pixel - button_pos) / button_radius;
                let rim = coverage(-surface.distance - 1.0, 1.0);
                let ring = (p.length() - 0.43).abs() - 0.071;
                let gap = (0.24 - p.x.abs()).min(-p.y);
                let stem = Shape::segment(vec2(0.0, -0.56), vec2(0.0, -0.11), 0.075).distance_at(p);
                let icon = coverage(ring.max(gap).min(stem), button_radius.recip());
                vec3(0.22, 0.13, 0.10).lerp(vec3(0.56, 0.31, 0.18), rim).lerp(vec3(1.0, 0.84, 0.66), icon).extend(1.0)
            });
    }
}

/// The 519S sweeps through 90°. Home Assistant reports the switch, so the visual uses its own phase.
pub fn tower_angle(time: f32, strength: f32) -> f32 {
    (time * (TAU / 8.0)).sin() * FRAC_PI_4 * strength
}

fn control(scene: &Scene, camera: Perspective) -> Option<(Vec2, f32, bool)> {
    let oscillating = scene.home.tower_oscillation()?;
    let (center, radius) = scene.marker(camera, scene.device(DeviceId::TowerFan)?);
    let toward_middle = if center.x > camera.viewport.x * 0.5 { -1.0 } else { 1.0 };
    let button = 13.0;
    let position = center + Vec2::X * toward_middle * (radius.max(13.0) + button + 7.0);
    Some((position, button, oscillating))
}

pub fn oscillation_at(scene: &Scene, camera: Perspective, pointer: Vec2) -> Option<bool> {
    let (center, radius, oscillating) = control(scene, camera)?;
    (center.distance(pointer) <= radius + 3.0).then_some(oscillating)
}

pub fn draw_tower_fan(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, yaw: f32) {
    let Some(index) = scene.device(DeviceId::TowerFan) else { return };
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
