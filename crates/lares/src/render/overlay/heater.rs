//! Desk heater airflow, power display and shutoff control.
use super::{Frame, draw_text};
use crate::render::{Perspective, Scene, surface::coverage};
use isthmus::prelude::*;
use isthmus_2d::{Line, Rect, Sdf as _, Shape};

fn cap(scene: &Scene, camera: Perspective, viewport: Vec2) -> Option<(Vec2, f32)> {
    let (center, radius) = scene.control_marker(camera, scene.heater?);
    Some((center + viewport * 0.5, radius))
}

fn power_button(center: Vec2, radius: f32) -> (Vec2, f32) {
    (center - Vec2::Y * (radius * 0.40).max(5.0), (radius * 0.31).clamp(6.5, 26.0))
}

pub fn hit_button(scene: &Scene, camera: Perspective, viewport: Vec2, pointer: Vec2) -> bool {
    scene.heater_active()
        && cap(scene, camera, viewport).is_some_and(|(center, radius)| {
            let (button, radius) = power_button(center, radius);
            pointer.distance_squared(button) <= radius.max(11.0).powi(2)
        })
}

pub fn controls(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, viewport: Vec2) {
    let Some(watts) = scene
        .heater_state
        .filter(|heater| heater.powered)
        .and_then(|heater| heater.watts)
        .filter(|&watts| watts >= 2.0)
    else {
        return;
    };
    let Some((center, radius)) = cap(scene, camera, viewport) else { return };
    if Rect::from_center_size(center, Vec2::splat(radius.max(14.0) * 2.0))
        .intersection(Rect::new(Vec2::ZERO, viewport))
        .is_empty()
    {
        return;
    }
    let heating = scene.heater_active();
    let reading = format!("{watts:.0} W");
    let line = Line::new(&reading, (radius * 0.47).clamp(9.0, 32.0), 700.0);
    let label = center + Vec2::Y * if heating { (radius * 0.30).max(6.0) } else { 0.0 };
    draw_text(frame, line.centered(label), vec4(1.0, 0.91, 0.77, 1.0));
    if heating {
        let (button_pos, button_radius) = power_button(center, radius);
        let button_pos: Vec2 = button_pos;
        let button_radius: f32 = button_radius;
        frame
            .shader("heater shutoff")
            .with((button_pos, button_radius))
            .shape(|_| Shape::circle(button_pos, button_radius))
            .paint(|_, surface| {
                let p = (surface.pixel - button_pos) / button_radius;
                let pixel = button_radius.recip();
                let rim = coverage(-surface.distance - 1.0, 1.0);
                let ring = (p.length() - 0.43).abs() - 0.071;
                let gap = (0.24 - p.x.abs()).min(-p.y);
                let stem = Shape::segment(vec2(0.0, -0.56), vec2(0.0, -0.11), 0.075).distance_at(p);
                let icon = coverage(ring.max(gap).min(stem), pixel);
                vec3(0.22, 0.13, 0.10).lerp(vec3(0.56, 0.31, 0.18), rim).lerp(vec3(1.0, 0.84, 0.66), icon).extend(1.0)
            });
    }
}
