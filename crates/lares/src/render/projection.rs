//! Analytic intersection of a 2D cap and the sides swept from its footprint.
use super::{
    cloth::woven,
    granite::sample,
    style::{self, Mark, RUG, WALL},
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
    pub height: f32,
    pub finish: Vec4,
}

impl Surface {
    pub const EMPTY: Self = Self {
        color: Vec3::ZERO,
        alpha: 0.0,
        height: -1.0,
        response: Vec3::ZERO,
        receiver: Vec2::ZERO,
        finish: Vec4::ZERO,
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

/// Interval cut from the line `point - direction * t` by a box about the origin.
fn box_span(point: Vec2, direction: Vec2, half: Vec2) -> Vec2 {
    let signs = vec2(if direction.x < 0.0 { -1.0 } else { 1.0 }, if direction.y < 0.0 { -1.0 } else { 1.0 });
    let axis = direction.abs().max(Vec2::splat(0.000_001)) * signs;
    let a = (point - half) / axis;
    let b = (point + half) / axis;
    let low = a.min(b).max_element();
    let high = a.max(b).min_element();
    if low <= high { vec2(low, high) } else { vec2(f32::MAX, f32::MIN) }
}

fn rounded_span(point: Vec2, direction: Vec2, core: Vec2, radius: f32) -> Vec2 {
    // A round rectangle is the union of two crossed strips and four corner circles.
    let x = box_span(point, direction, core + Vec2::X * radius);
    let y = box_span(point, direction, core + Vec2::Y * radius);
    let mut span = vec2(x.x.min(y.x), x.y.max(y.y));
    for i in 0..4 {
        let corner = core * vec2((i & 1) as f32, (i >> 1) as f32).mul_add(Vec2::splat(2.0), Vec2::NEG_ONE);
        let delta = point - corner;
        let across = delta.perp_dot(direction);
        let remainder = radius * radius - across * across;
        if remainder >= 0.0 {
            let center = delta.dot(direction);
            let reach = remainder.sqrt();
            span.x = span.x.min(center - reach);
            span.y = span.y.max(center + reach);
        }
    }
    span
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

pub fn paint(mark: Mark, point: Vec2, lean: Vec2, pixel: f32) -> Surface {
    let cap_point = point - lean * mark.top;
    let distance = mark.distance(cap_point);
    let mut cap = style::coverage(distance, pixel);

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
            let trim = style::coverage(side_height - 0.017, pixel);
            let paint = (mark.color * 0.91).lerp(vec3(0.89, 0.86, 0.80), trim);
            let brightness = (0.82 + 0.18 * height) * orientation;
            side_response = paint * (0.42 * brightness);
            paint * (0.40 * brightness) + ambient * side_response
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
                let cloth_point = vec2(along, side_height / 0.19);
                let channel = if mark.kind == Kind::Headboard {
                    let edge = ((height * 4.0).fract_gl() - 0.5).abs();
                    0.83 + 0.19 * (1.0 - 2.0 * edge).sqrt()
                } else {
                    1.0
                };
                mark.color * channel * woven(cloth_point, pixel, 0.0096)
            } else if matches!(mark.kind, Kind::Counter | Kind::KitchenSink) {
                let slab = style::coverage(mark.top - side_height - 0.009, pixel);
                vec3(0.66, 0.48, 0.28).lerp(mark.color, slab)
            } else if mark.kind == Kind::Workstation && normal.dot(mark.quad.axis.perp()) > 0.5 {
                let along = mark.quad.local(foot).x;
                let flutes = (0.5 + 0.5 * (along * 450.0).sin()) * (1.0 - pixel * 145.0).clamp(0.0, 1.0);
                mark.color * (1.0 - 0.24 * flutes)
            } else if mark.kind == Kind::TowerFan {
                let forward = normal.dot(mark.quad.axis.perp());
                let grille = style::coverage((0.75 - forward) * 0.09, pixel)
                    * style::coverage(((height - 0.56).abs() - 0.32) * 0.19, pixel);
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
                let height = side_height / 0.19;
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
    Surface {
        color: (cap_color * cap + side_color * side) / alpha,
        response: (cap_response * cap + side_response * side) / alpha,
        receiver: if cap >= side { cap_point } else { foot + normal * 0.014 },
        alpha: alpha.min(1.0),
        height: if cap >= side { mark.top } else { side_height },
        finish: if side > cap { Vec4::ZERO } else { finish },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::{Material, Object};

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
