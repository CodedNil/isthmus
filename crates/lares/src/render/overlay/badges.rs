//! Collection-date labels and manual lighting lock indicators.
use super::{Frame, draw_text};
use crate::{
    protocol::{DeviceId, LightGroup, LightOverride},
    render::{
        geometry::camera::Perspective,
        scene::Scene,
        surface::{Layer, Mark, coverage},
    },
};
use isthmus_2d::prelude::*;

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
    for (bin, days) in (0..).zip(scene.home.bin_days) {
        let (Some(bin), Some(days)) = (scene.device(DeviceId::Bin(bin)), days) else { continue };
        let bin = Mark::new(scene.objects[bin], Layer::Furniture);
        let (center, scale) = camera.project(bin.quad.center, bin.top);
        let width = bin.quad.size.x * scale;
        let line = Line::new(&days.to_string(), (width * 0.62).clamp(9.0, 42.0), 750.0);
        draw_text(frame, line.centered(center), vec4(0.94, 0.97, 1.0, 1.0));
    }
}

pub fn overrides(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
    if !scene.home.connected {
        return;
    }
    for (group, state) in LightGroup::ALL.into_iter().zip(scene.home.light_overrides) {
        let Some(state) = state else { continue };
        let Some(fixture) = scene.device(DeviceId::Light(group)) else { continue };
        let (light, radius) = scene.marker(camera, fixture);
        let size: f32 = (radius * 1.15).clamp(6.5, 10.0);
        let center: Vec2 = light + vec2(1.0, -1.0) * (radius * 0.72 + size * 0.52);
        let tint: Vec3 = match state {
            LightOverride::On => vec3(1.0, 0.87, 0.60),
            LightOverride::Off => vec3(0.76, 0.85, 0.98),
        };
        frame.shader("light override lock").with((center, size, tint)).shape(|_| Shape::circle(center, size)).paint(
            |_, surface| {
                let p = (surface.pixel - center) / size;
                let pixel = size.recip();
                let arch = ((p - vec2(0.0, -0.17)).length() - 0.27).abs() - 0.066;
                let shackle = coverage(arch.max(p.y + 0.15), pixel);
                let body = Shape::rounded_rect(Quad::from(vec2(0.76, 0.54)), 0.10);
                let body = coverage(body.distance_at(p - vec2(0.0, 0.17)), pixel);
                let keyhole = coverage(p.distance(vec2(0.0, 0.17)) - 0.083, pixel);
                vec3(0.06, 0.085, 0.10).lerp(tint, shackle.max(body * (1.0 - keyhole))).extend(0.97)
            },
        );
    }
}
