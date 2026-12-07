//! Animated plumes from the heater and purifiers.
use super::Frame;
use crate::{
    home::Kind,
    render::{
        Perspective, Scene,
        surface::{FURNITURE, HEIGHT_SCALE, Mark},
    },
};
use isthmus::prelude::*;
use isthmus_2d::Rect;

struct Jet {
    mouth: Vec2,
    flow: Vec2,
    bounds: Rect,
    strength: f32,
    warm: bool,
}

fn jets(scene: &Scene, camera: Perspective, viewport: Vec2, levels: Vec3) -> impl Iterator<Item = (usize, Jet)> + '_ {
    [scene.heater, scene.purifiers[0], scene.purifiers[1]].into_iter().enumerate().filter_map(move |(index, object)| {
        let level = levels[index];
        if level <= 0.0 {
            return None;
        }
        let object = scene.objects.get(object?)?;
        let warm = object.kind == Kind::DeskHeater;
        let forward = if object.kind == Kind::PurifierTable { vec2(0.8, -0.6) } else { object.rotation.yx() };
        let (offset, height) = if warm {
            (object.size.x * 0.45, (object.pos.z + object.size.z * 0.22) * HEIGHT_SCALE)
        } else {
            let body = Mark::new(*object, FURNITURE)
                .parts()
                .find(|part| matches!(part.kind, Kind::PurifierDrum | Kind::StandingPurifier))?;
            (body.quad.size.x * 0.5, f32::midpoint(body.base, body.top))
        };
        let outlet = object.pos.truncate() + forward * offset;
        let reach = if warm { 0.55 } else { 0.65 };
        let mouth = camera.project_at(outlet, height).0 + viewport * 0.5;
        let tip = camera.project_at(outlet + forward * reach, height + 0.10 * HEIGHT_SCALE).0 + viewport * 0.5;
        let flow = tip - mouth;
        let bounds = Rect::new(mouth.min(tip), mouth.max(tip))
            .expanded(flow.length() * 0.30 + 1.0)
            .intersection(Rect::new(Vec2::ZERO, viewport));
        (!bounds.is_empty()).then_some((index, Jet { mouth, flow, bounds, strength: level, warm }))
    })
}

pub(in crate::render) fn draw(
    frame: &mut Frame<'_>,
    scene: &Scene,
    camera: Perspective,
    viewport: Vec2,
    levels: Vec3,
    phases: Vec2,
) {
    for (index, jet) in jets(scene, camera, viewport, levels) {
        let Jet { mouth, flow, bounds, strength, warm } = jet;
        let mouth: Vec2 = mouth;
        let flow: Vec2 = flow;
        let strength: f32 = strength;
        let warm: bool = warm;
        let phase: f32 = if warm { 0.0 } else { phases[index - 1] };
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

pub fn visible_levels(scene: &Scene, camera: Perspective, viewport: Vec2, levels: Vec3) -> Vec3 {
    let mut visible = Vec3::ZERO;
    for (index, jet) in jets(scene, camera, viewport, levels) {
        visible[index] = jet.strength;
    }
    visible
}
