//! Desk heater power display and shutoff control.
use super::{Frame, draw_text};
use crate::{
    home::Kind,
    render::{camera::Perspective, scene::Scene, surface::coverage},
};
use isthmus_2d::prelude::*;

fn power_button((center, radius): (Vec2, f32)) -> (Vec2, f32) {
    (center - Vec2::Y * (radius * 0.40).max(5.0), (radius * 0.31).clamp(6.5, 26.0))
}

pub fn hit_button(scene: &Scene, camera: Perspective, pointer: Vec2) -> bool {
    scene.home.heater.heating()
        && scene.locate(Kind::DeskHeater).is_some_and(|heater| {
            let (button, radius) = power_button(scene.marker(camera, heater));
            pointer.distance(button) <= radius.max(11.0)
        })
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
    let heater = scene.home.heater;
    let Some(watts) = heater.watts.filter(|&watts| heater.powered && watts >= 2.0) else { return };
    let Some(heater) = scene.locate(Kind::DeskHeater) else { return };
    let cap = scene.marker(camera, heater);
    let (center, radius) = cap;
    if !camera.screen().expanded(radius.max(14.0)).contains(center) {
        return;
    }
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
