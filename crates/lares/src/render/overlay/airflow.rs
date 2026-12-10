//! Animated plumes from the heater, purifiers, and tower fan.
use super::{Frame, Overlays};
use crate::{
    floor_plan::model::Kind,
    protocol::{DeviceId, Purifier},
    render::{
        geometry::camera::Perspective,
        scene::Scene,
        surface::{HEIGHT_SCALE, Layer, Mark},
    },
};
use isthmus_2d::prelude::*;

/// The plumes in pixels: which one, its mouth, its direction and reach, and its bounds.
fn jets(scene: &Scene, camera: Perspective, levels: Vec4, yaw: f32) -> impl Iterator<Item = (usize, Vec2, Vec2, Rect)> {
    // In `Scene::airflow` order.
    let sources = [
        DeviceId::Heater,
        DeviceId::Purifier(Purifier::Lounge),
        DeviceId::Purifier(Purifier::Bedroom),
        DeviceId::TowerFan,
    ];
    sources.into_iter().enumerate().filter(move |(index, _)| levels[*index] > 0.0).filter_map(move |(index, device)| {
        let object = scene.objects[scene.device(device)?];
        let forward = match device {
            DeviceId::Purifier(Purifier::Lounge) => vec2(0.8, -0.6),
            DeviceId::TowerFan => object.axis.perp().rotate(Vec2::from_angle(yaw)),
            _ => object.axis,
        };
        let (offset, height, reach) = match device {
            DeviceId::Heater => (object.size.x * 0.45, (object.pos.z + object.size.z * 0.22) * HEIGHT_SCALE, 0.55),
            DeviceId::TowerFan => (object.size.x * 0.46, (object.pos.z + object.size.z * 0.22) * HEIGHT_SCALE, 1.20),
            _ => {
                let body = Mark::new(object, Layer::Furniture)
                    .parts()
                    .find(|part| matches!(part.kind, Kind::PurifierDrum | Kind::StandingPurifier))?;
                (body.quad.size.x * 0.5, f32::midpoint(body.base, body.top), 0.65)
            }
        };
        let outlet = object.pos.truncate() + forward * offset;
        let mouth = camera.project(outlet, height).0;
        let flow = camera.project(outlet + forward * reach, height + 0.10 * HEIGHT_SCALE).0 - mouth;
        let bounds = Rect::new(mouth.min(mouth + flow), mouth.max(mouth + flow)).expanded(flow.length() * 0.30 + 1.0);
        Some((index, mouth, flow, bounds))
    })
}

pub fn draw(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, overlays: &Overlays, yaw: f32) {
    for (index, mouth, flow, bounds) in jets(scene, camera, overlays.airflow, yaw) {
        let mouth: Vec2 = mouth;
        let flow: Vec2 = flow;
        let strength: f32 = overlays.airflow[index];
        let warm: bool = index == 0;
        let phase: f32 = if warm { 0.0 } else { overlays.airflow_phase[index - 1] };
        frame.shader("airflow").with((mouth, flow, strength, warm, phase)).bounds(bounds).paint(|frame, surface| {
            let local = surface.pixel - mouth;
            let length = flow.length().max(1.0);
            let along = local.dot(flow) / (length * length);
            let across = flow.perp_dot(local) / length;
            let extent = if warm { 1.0 } else { (0.36 + strength * 0.29) / 0.65 };
            let taper = (along / extent).smoothstep(0.0, 0.13) * (1.0 - (along / extent).smoothstep(0.36, 1.0));
            let travel = if warm { frame.time * 13.0 } else { phase };
            let mut air = 0.0;
            for index in -1..=1 {
                let lane = index as f32;
                let phase = along * 14.0 - travel + lane * 2.1;
                let wave = phase.sin() * (0.012 + along * 0.038);
                let center = length * (lane * (0.038 + along * 0.13) + wave);
                let width = (length * (0.027 + along * 0.028)).max(0.8);
                let strand = 1.0 - (across - center).abs().smoothstep(0.0, width * 2.4);
                air += strand * (0.35 + 0.65 * (phase * 0.63).cos().smoothstep(-1.0, 1.0));
            }
            let (tint, fade) = if warm {
                (vec3(1.0, 0.63, 0.31), strength.smoothstep(0.0, 1.0) * 0.38)
            } else {
                (vec3(0.67, 0.89, 1.0), strength.sqrt() * 0.30)
            };
            tint.extend(taper * air.min(1.0) * fade)
        });
    }
}
