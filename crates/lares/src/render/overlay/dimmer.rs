//! An animated slider shared by lights and purifiers.
use super::{Frame, draw_text, smooth};
use crate::render::surface::coverage;
use core::f32::consts::PI;
use isthmus::prelude::*;
use isthmus_2d::{Line, Rect, Sdf as _, Shape};

#[derive(Clone, Copy, Default, PartialEq, ShaderData)]
pub(crate) struct LightDimmer {
    pub anchor: Vec2,
    pub handle: Vec2,
    pub track: Vec2,
    pub rail_x: f32,
    pub auto_left: f32,
    pub auto: bool,
    pub radius: f32,
    pub emission: Vec3,
    pub phase: f32,
    pub opening: f32,
    pub closing: f32,
    pub momentum: f32,
}

impl LightDimmer {
    pub fn fan(self) -> bool {
        self.auto_left > 0.0
    }

    pub fn active(self) -> bool {
        self.radius > 0.0
    }
}

fn layer(under: Vec4, color: Vec3, opacity: f32) -> Vec4 {
    let alpha = opacity.clamp(0.0, 1.0);
    under * (1.0 - alpha) + (color * alpha).extend(alpha)
}

pub(in crate::render) fn paint(dimmer: LightDimmer, point: Vec2) -> Vec4 {
    let opening = dimmer.opening;
    let closing = dimmer.closing;
    let reveal = (1.0 - (1.0 - opening).powi(4)) * (1.0 - smooth(closing));
    let recoil = (opening * PI).sin() * (1.0 - opening) * (1.0 - closing);
    let center = dimmer.anchor.lerp(dimmer.handle, reveal * (1.0 - closing));
    let momentum = dimmer.momentum * reveal;
    let activity = momentum.abs();
    let cap = dimmer.radius;
    let radius = cap * (0.72 + reveal * 0.28 + recoil * 0.29);
    let (gold, ivory, bronze) = if dimmer.fan() {
        (vec3(0.46, 0.87, 1.0), vec3(0.87, 0.98, 1.0), vec3(0.15, 0.43, 0.57))
    } else {
        (vec3(1.0, 0.72, 0.37), vec3(1.0, 0.93, 0.76), vec3(0.65, 0.32, 0.12))
    };
    let relative = point - center;
    let reach = relative.y / cap;
    let wave = (reach.abs() * -0.30).exp();
    let ripple = (reach * 1.85 - dimmer.phase * 9.0).sin();
    let bow = (momentum * 4.5 * ripple + recoil * 6.0) * wave;
    let rail_point = point - vec2(bow, 0.0);
    let rail_x = center.x.lerp(dimmer.rail_x, reveal);
    let top = vec2(rail_x, center.y.lerp(dimmer.track.x, reveal));
    let bottom = vec2(rail_x, center.y.lerp(dimmer.track.y, reveal));
    let width = cap * (1.52 + recoil * 0.42 - activity * 0.11) * reveal.sqrt();
    let stem = Shape::segment(top, bottom, width);
    let notch_end = bottom - Vec2::X * dimmer.auto_left * reveal;
    let notch = Shape::segment(bottom, notch_end, width * 0.80);
    let outline = |p| stem.distance_at(p).min(notch.distance_at(p));
    let rail = outline(rail_point);
    let hot_edge = (reach.abs() * -0.45).exp();

    // Long shadows and a warm fringe separate the glass from the floor plan.
    let shadow = outline(rail_point - vec2(0.0, 4.0));
    let mut color = layer(Vec4::ZERO, vec3(0.06, 0.037, 0.026), 0.52 * reveal * (-shadow.max(0.0) * 0.18).exp());
    let halo = (-rail.max(0.0) / (cap * 0.69)).exp() * reveal;
    color = layer(color, gold, halo * (0.057 + activity * hot_edge * 0.16));

    let cross = (rail_point.x - rail_x) / (width * 0.5).max(1.0);
    let glass = vec3(0.096, 0.108, 0.104) + Vec3::splat(0.044 * (1.0 - cross.abs()).max(0.0));
    let cover = coverage(rail, 1.0) * reveal;
    color = layer(color, glass, cover * 0.96);
    let rim = coverage((rail + 0.70).abs() - 0.58, 1.0) * cover;
    let reflection = (0.44 - cross * 0.34 + 0.13 * (reach + dimmer.phase * 2.8).cos()).clamp(0.1, 0.84);
    color = layer(color, bronze.lerp(ivory, reflection), rim * 0.67);

    // The lit portion has a moving meniscus, depth and a reflected stripe.
    let inside = if dimmer.auto { 0.0 } else { coverage(stem.distance_at(rail_point) + 2.3, 1.0) * reveal };
    let meniscus = relative.y - cap * 0.13 * (cross * cross - 0.40) - momentum * ripple * 2.5 * wave;
    let fill = coverage(-meniscus, 1.3) * inside;
    let flowing = (1.0 - (reach * 0.17 + cross * 0.33 - dimmer.phase * 0.64).fract_gl() * 2.0).abs();
    let depth = 0.43 + 0.30 * hot_edge + 0.10 * flowing * flowing + 0.10 * activity;
    let glass_stripe = (-((cross + 0.36) * 3.3).powi(2)).exp() * 0.13;
    color = layer(color, bronze.lerp(gold, depth + glass_stripe), fill * 0.95);
    let lip = coverage(meniscus.abs() - 0.68, 1.4) * inside;
    color = layer(color, ivory, lip * 0.66);
    if dimmer.fan() {
        let track = coverage(notch.distance_at(rail_point) + 2.0, 1.0) * reveal;
        let node = coverage((point.distance(notch_end) - width * 0.21).abs() - 0.65, 1.0);
        color = layer(color, gold, track * if dimmer.auto { 0.55 } else { 0.12 } + node * reveal * 0.28);
    }

    let ticks = if dimmer.fan() { 10.0 } else { 4.0 };
    let gauge = ((point.y - top.y) / (bottom.y - top.y).max(1.0) * ticks).clamp(0.0, ticks);
    let gauge_y = top.y + gauge.round() * (bottom.y - top.y) / ticks;
    let tick = coverage((point.y - gauge_y).abs() - 0.65, 1.0)
        * coverage(((point.x - rail_x).abs() - width * 0.5 - 3.9).abs() - 1.4, 1.0);
    color = layer(color, ivory, tick * reveal * reveal * 0.52);

    // A few directionally biased sparks trail the bulb and fade as it settles.
    let burst = recoil * 2.5 + activity * 0.82;
    for index in 0..9 {
        let seed = index as f32;
        let life = (dimmer.phase * 1.58 + seed * 0.618_034).fract_gl();
        let angle = seed * 2.399_963 + life * 0.57;
        let drift = (radius + cap * (0.38 + life * 1.65)) * vec2(angle.cos(), angle.sin() * 0.72)
            + Vec2::Y * momentum * life * 25.0;
        let envelope = (life * PI).sin().powi(2);
        let distance = (relative - drift).length();
        let spark = coverage(distance - (0.70 + envelope * 0.66), 1.0);
        color = layer(color, gold, burst * envelope * (spark * 0.85 + (-distance * 0.57).exp() * 0.58));
    }

    let pulse = coverage((relative.length() - radius - cap * opening * 1.05).abs() - 0.72, 1.6);
    color = layer(color, gold, pulse * recoil * 1.6);
    let thumb_point = relative * vec2(1.0 + activity * 0.13, 1.0 - activity * 0.19);
    let thumb = thumb_point.length() - radius;
    let local = thumb_point / radius.max(0.5);
    let bevel = coverage((thumb + 1.3).abs() - 0.76, 1.2);
    let facing = (0.46 - local.x * 0.38 - local.y * 0.43).clamp(0.0, 1.0);
    let inner = coverage(thumb + radius * 0.29, 1.0);
    let glaze = (-((local - vec2(-0.34, -0.42)) * vec2(2.9, 4.3)).length_squared()).exp();
    let tint = (0.65 + dimmer.emission.max_element() * 0.25).clamp(0.65, 0.95);
    let glint = tint * ivory * (glaze * 0.36 + facing * bevel * 0.49);
    let thumb_color = bronze.lerp(ivory * tint, inner * (facing * 0.29 + 0.43)) + glint;
    let aura = (-thumb.max(0.0) * 0.19).exp() * reveal;
    color = layer(color, gold, aura * (0.14 + activity * 0.17));
    color = layer(color, thumb_color, coverage(thumb, 1.0) * reveal);
    (color.truncate() / color.w.max(0.001)).extend(color.w)
}

pub(in crate::render) fn draw(frame: &mut Frame<'_>, dimmer: LightDimmer) {
    if dimmer.active() {
        let margin = dimmer.radius * 3.2 + 32.0;
        let bounds = Rect::new(
            vec2(
                (dimmer.rail_x - dimmer.auto_left).min(dimmer.anchor.x) - margin,
                dimmer.track.x.min(dimmer.anchor.y) - margin,
            ),
            vec2(dimmer.rail_x.max(dimmer.anchor.x) + margin, dimmer.track.y.max(dimmer.anchor.y) + margin),
        );
        frame.shader("level slider").bounds(bounds).paint(|frame, surface| paint(frame.globals.dimmer, surface.pixel));
        if dimmer.fan() {
            let opacity = dimmer.opening.smoothstep(0.2, 0.95) * (1.0 - dimmer.closing);
            let center = vec2(dimmer.rail_x - dimmer.auto_left, dimmer.track.y - dimmer.radius - 8.0);
            let line = Line::new("AUTO", (dimmer.radius * 0.65).max(10.0), 750.0);
            draw_text(frame, line.centered(center), vec4(0.78, 0.95, 1.0, opacity));
        }
    }
}
