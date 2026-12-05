//! Analytic intersection of a 2D cap and the sides swept from its footprint.
use super::{
    cloth::woven,
    fixtures,
    granite::sample,
    illumination::{TEXEL, rounded_span},
    style::{self, HEIGHT_SCALE, Mark, RUG, WALL},
    wood::furniture,
};
use crate::home::Kind;
use isthmus::prelude::*;

#[derive(Clone, Copy)]
pub struct Surface {
    pub color: Vec3,
    pub alpha: f32,
    pub response: Vec3,
    pub receiver: Vec2,
    pub normal: Vec3,
    pub height: f32,
    pub finish: Vec4,
    pub thin_cap: bool,
}

impl Surface {
    pub const EMPTY: Self = Self {
        color: Vec3::ZERO,
        alpha: 0.0,
        height: -1.0,
        response: Vec3::ZERO,
        receiver: Vec2::ZERO,
        normal: Vec3::Z,
        finish: Vec4::ZERO,
        thin_cap: false,
    };

    pub fn lit(self, light: Vec3) -> Vec3 {
        self.color + self.response * light
    }
}

/// Intersects the sightline with the vertical face swept from one front-facing footprint edge.
fn face(mark: Mark, point: Vec2, lean: Vec2, axis: Vec2, half: Vec2, pixel: f32) -> (f32, f32, Vec2, Vec2) {
    let step = lean.dot(axis);
    if step.abs() < 0.002 || mark.top - mark.base < 0.009 {
        return (0.0, 0.0, point, axis);
    }
    let normal = -step.signum() * axis;
    let tangent = axis.perp();
    let center = mark.quad.center;
    let height = ((point - center).dot(axis) + step.signum() * half.x) / step;
    let base_point = point - lean * height;
    let across = (base_point - center).dot(tangent);
    let vertical = ((mark.base - height).max(height - mark.top)) * step.abs();
    let lateral = (across.abs() - half.y) * step.abs() / lean.length();
    // At a grazing angle the two side edges nearly coincide. Keep their AA inside the swept bounds.
    let tangent_step = lean.dot(tangent);
    let left = (mark.base * tangent_step).min(mark.top * tangent_step) - half.y;
    let right = (mark.base * tangent_step).max(mark.top * tangent_step) + half.y;
    let along = (point - center).dot(tangent);
    let contour = vertical.max(lateral).max(left - along).max(along - right);
    (style::coverage(contour, pixel), height.clamp(mark.base, mark.top), base_point, normal)
}

fn curved_side(mark: Mark, point: Vec2, sweep: Vec2, pixel: f32) -> (f32, f32, Vec2, Vec2) {
    let speed = sweep.length();
    if speed < 0.001 || mark.top - mark.base < 0.009 {
        return (0.0, 0.0, point, Vec2::ZERO);
    }
    let q = mark.quad;
    let local = q.local(point);
    let direction = vec2(sweep.dot(q.axis), sweep.dot(q.axis.perp())) / speed;
    let across = direction.perp();
    let radius = mark.radius.min(q.size.min_element() * 0.5);
    let core = q.size * 0.5 - radius;
    let extent = core.dot(across.abs()) + radius;
    let lateral = across.dot(local).abs() - extent;
    let span = rounded_span(local, direction, core, radius + pixel * 0.5);
    if span.x > span.y {
        return (0.0, 0.0, point, Vec2::ZERO);
    }
    let front = local - direction * span.y;
    let normal = (front - front.clamp(-core, core)).normalize_or_zero();
    let vertical = (mark.base * speed - span.y).max(span.x - mark.top * speed) * normal.dot(direction).abs().max(0.12);
    let coverage = style::coverage(vertical.max(lateral), pixel);
    let world_normal = q.axis * normal.x + q.axis.perp() * normal.y;
    let height = span.y / speed;
    (coverage, height.clamp(mark.base, mark.top), q.point(front), world_normal)
}

fn wall_paint(mark: Mark, height: f32, orientation: f32, pixel: f32) -> (Vec3, Vec3) {
    let trim = style::coverage(height - 0.017, pixel);
    let paint = (mark.color * 0.91).lerp(vec3(0.89, 0.86, 0.80), trim);
    let brightness = (0.82 + 0.18 * (height - mark.base) / (mark.top - mark.base)) * orientation;
    let response = paint * (0.42 * brightness);
    (paint * (0.40 * brightness) + vec3(0.18, 0.22, 0.25) * response, response)
}

pub fn paint(mark: Mark, point: Vec2, lean: Vec2, pixel: f32) -> Surface {
    if mark.kind == Kind::WallFace {
        let normal = mark.quad.axis;
        if lean.dot(normal) >= -0.002 {
            return Surface::EMPTY;
        }
        let (alpha, height, foot, _) = face(mark, point, lean, normal, vec2(0.0, mark.quad.size.y * 0.5), pixel);
        let orientation = normal.dot(vec2(-0.49, -0.87)) * 0.19 + 0.75;
        let (color, response) = wall_paint(mark, height, orientation, pixel);
        return Surface {
            color,
            response,
            receiver: foot + normal * 0.014,
            normal: normal.extend(0.0),
            alpha,
            height,
            ..Surface::EMPTY
        };
    }
    let cap_point = point - lean * mark.top;
    let distance = mark.distance(cap_point);
    let edge_pixel = if mark.layer == RUG { pixel.max(0.0055) } else { pixel };
    let mut cap = style::coverage(distance, edge_pixel);

    // Loose decor can use a raised SDF cap alone. Thick furniture and walls also show their front faces.
    let (mut side, mut side_height, mut foot, mut normal) = (0.0, 0.0, point, Vec2::ZERO);
    let span = mark.top - mark.base;
    if mark.solid && cap < 1.0 && distance <= lean.length() * span + pixel {
        (side, side_height, foot, normal) = if mark.radius > 0.0 {
            curved_side(mark, point, lean, pixel)
        } else {
            let axis = mark.quad.axis;
            let half = mark.quad.size * 0.5;
            let a = face(mark, point, lean, axis, half, pixel);
            let b = face(mark, point, lean, axis.perp(), half.yx(), pixel);
            if a.0 > b.0 { a } else { b }
        };
    }
    if mark.layer == WALL && mark.blocks_light() {
        cap = 0.0;
    }

    if cap + side <= 0.0 {
        return Surface::EMPTY;
    }
    let ambient = vec3(0.18, 0.22, 0.25);
    let mut side_response = Vec3::ZERO;
    let side_color = if side > 0.0 {
        let orientation = normal.dot(vec2(-0.49, -0.87)) * 0.19 + 0.75;
        let height = (side_height - mark.base) / (mark.top - mark.base);
        if mark.layer == WALL {
            let (color, response) = wall_paint(mark, side_height, orientation, pixel);
            side_response = response;
            color
        } else if mark.kind == Kind::GlassPane {
            let q = mark.quad;
            let relative = (q.local(foot) / q.size).abs();
            let along = if q.size.x > q.size.y { relative.x } else { relative.y };
            let trim = ((along - 0.46) * 30.0).clamp(0.0, 1.0).max(((height - 0.94) * 24.0).clamp(0.0, 1.0));
            side *= 0.17 + trim * 0.65;
            side_response = vec3(0.05, 0.09, 0.10);
            vec3(0.19, 0.35, 0.39).lerp(vec3(0.38, 0.56, 0.58), trim) * orientation
        } else {
            let brightness = (0.74 + height * 0.26) * orientation;
            let albedo = if matches!(
                mark.kind,
                Kind::Sofa
                    | Kind::SofaCushion
                    | Kind::Ottoman
                    | Kind::Bed
                    | Kind::Bedcover
                    | Kind::BedPillow
                    | Kind::Headboard
                    | Kind::ChairBack
            ) {
                let q = mark.quad;
                let p = q.local(foot);
                let along = if normal.dot(q.axis).abs() > 0.5 { p.y } else { p.x };
                let cloth_point = vec2(along, side_height / HEIGHT_SCALE);
                let channel = if mark.kind == Kind::Headboard {
                    let edge = ((height * 4.0).fract_gl() - 0.5).abs();
                    0.83 + 0.19 * (1.0 - 2.0 * edge).sqrt()
                } else {
                    1.0
                };
                mark.color * channel * woven(cloth_point, pixel, 0.0096)
            } else if matches!(mark.kind, Kind::AirFryer | Kind::Kettle | Kind::Microwave | Kind::Toaster) {
                fixtures::appliance_side(mark, foot, normal, height, pixel)
            } else if mark.kind == Kind::Bath {
                let lip = style::coverage((0.88 - height) * span, pixel);
                mark.color * (0.87 + height * 0.11 + lip * 0.17)
            } else if matches!(mark.kind, Kind::Counter | Kind::KitchenSink) {
                let slab = style::coverage(mark.top - side_height - 0.009, pixel);
                vec3(0.66, 0.48, 0.28).lerp(mark.color, slab)
            } else if mark.kind == Kind::Workstation && normal.dot(mark.quad.axis.perp()) > 0.5 {
                let along = mark.quad.local(foot).x;
                let flutes = (0.5 + 0.5 * (along * 450.0).sin()) * (1.0 - pixel * 145.0).clamp(0.0, 1.0);
                mark.color * (1.0 - 0.24 * flutes)
            } else if mark.kind == Kind::Radiator {
                let q = mark.quad;
                let front = normal.dot(q.axis.perp()).abs();
                let grille = style::radiator_flutes(q.local(foot).x, pixel) * front;
                mark.color * (0.96 - grille * 0.24)
            } else if mark.kind == Kind::TowerFan {
                let forward = normal.dot(mark.quad.axis.perp());
                let grille = style::coverage((0.75 - forward) * 0.09, pixel)
                    * style::coverage(((height - 0.56).abs() - 0.32) * HEIGHT_SCALE, pixel);
                let slat = ((mark.quad.local(foot).x / 0.009).fract_gl() - 0.5).abs() * 0.009;
                let slot = style::coverage(slat - 0.0016, pixel);
                mark.color.lerp(vec3(0.50, 0.54, 0.54), grille * (0.42 + slot * 0.58))
            } else if mark.is_wood() {
                let q = mark.quad;
                let local = q.local(foot);
                let along = if normal.dot(q.axis).abs() > 0.5 { local.y } else { local.x };
                if mark.kind == Kind::DiningChairBack && normal.dot(q.axis.perp()).abs() > 0.5 {
                    let slat = ((local.x / (q.size.x * 0.24) + 0.5).fract_gl() - 0.5).abs();
                    let slats = style::coverage((slat - 0.14) * q.size.x * 0.24, pixel);
                    let frame = style::coverage((0.40 - (local.x / q.size.x).abs()) * q.size.x, pixel);
                    let rail = style::coverage((0.86 - height) * (mark.top - mark.base), pixel);
                    side *= slats.max(frame).max(rail);
                }
                let height = side_height / HEIGHT_SCALE;
                let coordinates = if mark.is_maple() { vec2(height, along) } else { vec2(along, height) };
                let (shade, _) = furniture(coordinates + q.center * 0.37, q.axis, mark.is_maple(), pixel);
                mark.color * shade
            } else {
                mark.color
            };
            side_response = albedo * (0.54 * brightness);
            albedo * (ambient * 0.54 + 0.20) * brightness
        }
    } else {
        Vec3::ZERO
    };
    let mut cap_color = Vec3::ZERO;
    let mut cap_response = Vec3::ZERO;
    let mut finish = Vec4::ZERO;
    if cap > 0.0 {
        if mark.layer == WALL {
            // Full-height wall cuts are composited together in the plan pass.
            cap_color = mark.color * 0.58;
        } else if mark.kind == Kind::GlassPane {
            cap_color = vec3(0.38, 0.54, 0.56);
            cap *= 0.83;
        } else if matches!(mark.kind, Kind::Downlight | Kind::Lamp) {
            cap_color = style::fixture(mark, distance, pixel);
        } else if mark.is_stone() {
            let (albedo, granite, sheen) = sample(mark, cap_point, distance, lean, pixel);
            finish = granite;
            cap_color = albedo * (ambient * 0.73 + 0.25) + sheen * (ambient * 0.38);
            cap_response = albedo * 0.73 + sheen * 0.57;
        } else {
            let (detail, varnish) = style::object_color(mark, cap_point, distance, lean, pixel);
            cap *= detail.w;
            finish = varnish;
            let albedo = detail.truncate();
            if mark.layer == RUG {
                cap_color = albedo * ambient;
                cap_response = albedo;
            } else if mark.is_maple() {
                cap_color = albedo * (ambient * 0.73 + 0.31);
                cap_response = albedo * 0.39;
            } else {
                cap_color = albedo * (ambient * 0.73 + 0.25) + mark.emission * 0.37;
                cap_response = albedo * 0.73;
            }
        }
    }
    let alpha = cap + side;
    if alpha <= 0.0 {
        return Surface::EMPTY;
    }
    let top = cap >= side;
    Surface {
        color: (cap_color * cap + side_color * side) / alpha,
        response: (cap_response * cap + side_response * side) / alpha,
        receiver: if top { cap_point } else { foot + normal * 0.014 },
        normal: if top { Vec3::Z } else { normal.extend(0.0) },
        alpha: alpha.min(1.0),
        height: if top { mark.top } else { side_height },
        finish: if top { finish } else { Vec4::ZERO },
        thin_cap: top && mark.solid && mark.quad.size.min_element() < TEXEL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        home::{Material, Object},
        render::style::FURNITURE,
    };

    #[test]
    fn a_swinging_door_uses_smooth_bounce_only_on_its_thin_cap() {
        for angle in [-0.48f32, 0.0, 0.48] {
            let (sin, cos) = angle.sin_cos();
            let door = Object {
                rotation: vec2(sin, cos),
                ..Object::new(Kind::Door, vec3(0.0, 0.0, 1.025), vec3(0.8, 0.044, 2.05), Material::Wood)
            };
            let mark = Mark::new(door, FURNITURE);
            let across = mark.quad.axis.perp();
            let lean = across * 0.30;
            let cap = paint(mark, lean * mark.top, lean, 0.001);
            let edge = -across * (mark.quad.size.y * 0.5);
            let side = paint(mark, edge + lean * f32::midpoint(mark.base, mark.top), lean, 0.001);
            assert!(cap.alpha > 0.99 && cap.thin_cap);
            assert!(side.alpha > 0.99 && !side.thin_cap);
        }
    }

    #[test]
    fn rounded_sides_follow_the_curve_and_use_its_normal() {
        let mut table = Mark::new(Object::new(Kind::SideTable, Vec3::ZERO, vec3(0.8, 0.8, 1.0), Material::Wood), 2);
        table.top = 0.45;
        let sweep = Vec2::X * 0.65;
        let (alpha, height, foot, normal) = curved_side(table, vec2(-0.06, 0.26), sweep, 0.001);
        assert!(alpha > 0.99 && height > 0.0 && height < table.top);
        assert!(table.distance(foot).abs() < 0.001);
        assert!(normal.x < -0.5 && normal.y > 0.5);
        assert!(curved_side(table, vec2(-0.06, 0.45), sweep, 0.001).0 < 0.001);
    }

    #[test]
    fn the_sightline_picks_the_facing_side() {
        let wall = Mark::new(Object::new(Kind::Box, Vec3::ZERO, vec3(0.2, 2.0, 2.4), Material::Paint), WALL);
        let half = wall.quad.size * 0.5;
        let sample = |x: f32, tilt: f32| face(wall, vec2(x, 0.0), Vec2::X * tilt, Vec2::X, half, 0.001);
        let left = sample(-0.02, 0.5);
        let right = sample(0.02, -0.5);
        assert!(left.0 > 0.99 && left.3 == Vec2::NEG_X);
        assert!(right.0 > 0.99 && right.3 == Vec2::X);
        assert!((left.1 - right.1).abs() < 0.001);
        assert!(sample(-0.02, 0.0).0 < 0.001);
    }
}
