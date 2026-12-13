//! Analytic intersection of a 2D cap and the sides swept from its footprint.
use super::{
    HEIGHT_SCALE, Layer, Mark, cloth::woven, coverage, fixture_lens, fixtures, granite::sample, object_color,
    radiator_flutes, wood::furniture,
};
use crate::{
    floor_plan::model::Kind,
    render::light::{
        illumination::TEXEL,
        rays::{rounded_span, slab},
    },
};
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
    pub door_axis: Vec2,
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
        door_axis: Vec2::ZERO,
    };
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
    (coverage(contour, pixel), height.clamp(mark.base, mark.top), base_point, normal)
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
    let coverage = coverage(vertical.max(lateral), pixel);
    let world_normal = q.axis * normal.x + q.axis.perp() * normal.y;
    let height = span.y / speed;
    (coverage, height.clamp(mark.base, mark.top), q.point(front), world_normal)
}

fn facing_light(normal: Vec2) -> f32 {
    normal.dot(vec2(-0.49, -0.87)) * 0.19 + 0.75
}

fn wall_paint(mark: Mark, height: f32, orientation: f32, pixel: f32) -> (Vec3, Vec3) {
    let trim = coverage(height - 0.017, pixel);
    let paint = (mark.color * 0.91).lerp(vec3(0.89, 0.86, 0.80), trim);
    let brightness = (0.82 + 0.18 * (height - mark.base) / (mark.top - mark.base)) * orientation;
    let response = paint * (0.42 * brightness);
    (paint * (0.40 * brightness) + vec3(0.18, 0.22, 0.25) * response, response)
}

fn upright_purifier(mark: Mark, point: Vec2, lean: Vec2, pixel: f32) -> Surface {
    let q = mark.quad;
    let middle = f32::midpoint(mark.base, mark.top);
    let into_drum = |p: Vec3| vec3(p.y, p.z, p.x);
    let origin = into_drum(q.local(point - lean * middle).extend(0.0));
    let step = into_drum((-vec2(lean.dot(q.axis), lean.dot(q.axis.perp())) * HEIGHT_SCALE).extend(1.0));
    let radial_ray = step.truncate();
    let radial_start = origin.truncate();
    let radius = q.size.y * 0.5;
    let half_depth = q.size.x * 0.5;
    let axial = slab(origin.z, step.z, -half_depth - pixel * 0.5, half_depth + pixel * 0.5);
    if axial.x > axial.y {
        return Surface::EMPTY;
    }
    let speed_squared = radial_ray.length_squared();
    let closest = -radial_start.dot(radial_ray) / speed_squared;
    let radial_min = (radial_start + radial_ray * closest).length_squared();
    let nearest = (radial_start + radial_ray * closest.clamp(axial.x, axial.y)).length();
    let half_span = ((radius * radius - radial_min).max(0.0) / speed_squared).sqrt();
    let axial_gap = (origin.z + step.z * closest).abs() - step.z.abs() * half_span - half_depth;
    let alpha = coverage((nearest - radius).max(axial_gap), pixel);
    if alpha <= 0.0 {
        return Surface::EMPTY;
    }
    let outer = closest + half_span;
    let t = outer.clamp(axial.x, axial.y);
    let height = (middle + t * HEIGHT_SCALE).clamp(mark.base, mark.top);
    let radial = radial_start + radial_ray * t;
    let face = outer >= axial.y;
    let normal = if face {
        (q.axis * step.z.signum()).extend(0.0)
    } else {
        (q.axis.perp() * radial.x).extend(radial.y).normalize_or_zero()
    };
    let along = radial.x.atan2(radial.y) * radius;
    let rim = fixtures::purifier_vents(mark.color, along, origin.z + step.z * t, pixel);
    let fabric = vec3(0.52, 0.48, 0.44) * woven(radial, pixel, 0.0065);
    let trim = coverage(radial.length() - radius + 0.013, pixel);
    let albedo = if face { mark.color.lerp(fabric, trim) } else { rim };
    let response = albedo * 0.62;
    let color = albedo * (0.26 + 0.09 * normal.z.max(0.0)) + vec3(0.18, 0.22, 0.25) * response;
    Surface { color, response, normal, height, alpha, receiver: point - lean * height, ..Surface::EMPTY }
}

fn intersect(mark: Mark, point: Vec2, lean: Vec2, pixel: f32) -> Intersection {
    let cap_point = point - lean * mark.top;
    let distance = mark.distance(cap_point);
    let edge_pixel = if mark.layer == Layer::Rug { pixel.max(0.0055) } else { pixel };
    let cap = coverage(distance, edge_pixel);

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
    Intersection { cap, side, side_height, foot, normal, distance }
}

struct Intersection {
    cap: f32,
    side: f32,
    side_height: f32,
    foot: Vec2,
    normal: Vec2,
    distance: f32,
}

/// Height and coverage of solid geometry, without evaluating its lighting or material.
pub fn occlusion(mark: Mark, point: Vec2, lean: Vec2, pixel: f32) -> Vec2 {
    let hit = intersect(mark, point, lean, pixel);
    let height = if hit.cap >= hit.side { mark.top } else { hit.side_height };
    vec2(height, (hit.cap + hit.side).min(1.0))
}

/// Use the same intersections as the desktop renderer, but fetch baked detail
/// in object coordinates so moving doors and chairs carry their textures.
pub fn paint_cached(mark: Mark, point: Vec2, lean: Vec2, pixel: f32, materials: &Image) -> Surface {
    if mark.kind == Kind::WallFace {
        return wall_face(mark, point, lean, pixel);
    }
    let Intersection { mut cap, side, side_height, foot, normal, distance } = intersect(mark, point, lean, pixel);
    if cap + side <= 0.0 {
        return Surface::EMPTY;
    }
    let receiver = point - lean * mark.top;
    let uv = mark.material_uv.xy() + mark.quad.local(receiver) * mark.material_uv.zw();
    let detail = materials.sample_raw(uv);
    let lens = matches!(mark.kind, Kind::Lamp | Kind::Downlight);
    let glass = mark.kind == Kind::GlassPane;
    cap *= if lens {
        1.0
    } else if glass {
        0.83
    } else {
        detail.w
    };
    let alpha = cap + side;
    if alpha <= 0.0 {
        return Surface::EMPTY;
    }
    let top = cap >= side;
    let albedo = (detail.truncate() * cap + mark.color * (side * facing_light(normal))) / alpha;
    let response = if lens || glass {
        Vec3::ZERO
    } else if mark.layer == Layer::Rug {
        albedo
    } else {
        albedo * 0.68
    };
    let color = if lens {
        fixture_lens(mark.radius, mark.emission, distance, pixel)
    } else if glass {
        vec3(0.38, 0.54, 0.56)
    } else {
        albedo * (if mark.layer == Layer::Rug { 0.0 } else { 0.25 }) + vec3(0.18, 0.22, 0.25) * response
    };
    Surface {
        color,
        response,
        alpha: alpha.min(1.0),
        receiver: if top { receiver } else { foot + normal * 0.014 },
        normal: if top { Vec3::Z } else { normal.extend(0.0) },
        height: if top { mark.top } else { side_height },
        thin_cap: top && mark.solid && mark.quad.size.min_element() < TEXEL,
        door_axis: if matches!(mark.kind, Kind::Door | Kind::EntryDoor) { mark.quad.axis } else { Vec2::ZERO },
        ..Surface::EMPTY
    }
}

pub fn paint(mark: Mark, point: Vec2, lean: Vec2, pixel: f32) -> Surface {
    if mark.kind == Kind::StandingPurifier {
        return upright_purifier(mark, point, lean, pixel);
    }
    if mark.kind == Kind::WallFace {
        return wall_face(mark, point, lean, pixel);
    }
    let cap_point = point - lean * mark.top;
    let Intersection { mut cap, mut side, side_height, foot, normal, distance } = intersect(mark, point, lean, pixel);
    if cap + side <= 0.0 {
        return Surface::EMPTY;
    }
    let span = mark.top - mark.base;
    let ambient = vec3(0.18, 0.22, 0.25);
    let (side_color, side_response) = if side > 0.0 {
        let orientation = facing_light(normal);
        let height = (side_height - mark.base) / span;
        let q = mark.quad;
        let local = q.local(foot);
        let facing = normal.dot(q.axis.perp());
        let along = if normal.dot(q.axis).abs() > 0.5 { local.y } else { local.x };
        let world_height = side_height / HEIGHT_SCALE;
        if mark.layer == Layer::Wall {
            wall_paint(mark, side_height, orientation, pixel)
        } else if mark.kind == Kind::GlassPane {
            let relative = (local / q.size).abs();
            let along = if q.size.x > q.size.y { relative.x } else { relative.y };
            let trim = ((along - 0.46) * 30.0).clamp(0.0, 1.0).max(((height - 0.94) * 24.0).clamp(0.0, 1.0));
            side *= 0.17 + trim * 0.65;
            (vec3(0.19, 0.35, 0.39).lerp(vec3(0.38, 0.56, 0.58), trim) * orientation, vec3(0.05, 0.09, 0.10))
        } else {
            let brightness = (0.74 + height * 0.26) * orientation;
            let albedo = match mark.kind {
                Kind::Sofa
                | Kind::SofaCushion
                | Kind::Ottoman
                | Kind::Bed
                | Kind::Bedcover
                | Kind::BedPillow
                | Kind::Headboard
                | Kind::ChairBack => {
                    let channel = if mark.kind == Kind::Headboard {
                        let edge = ((height * 4.0).fract_gl() - 0.5).abs();
                        0.83 + 0.19 * (1.0 - 2.0 * edge).sqrt()
                    } else {
                        1.0
                    };
                    mark.color * channel * woven(vec2(along, world_height), pixel, 0.0096)
                }
                kind if fixtures::is_appliance(kind) => fixtures::appliance_side(mark, foot, normal, height, pixel),
                Kind::Bath => {
                    let lip = coverage((0.88 - height) * span, pixel);
                    mark.color * (0.87 + height * 0.11 + lip * 0.17)
                }
                Kind::Counter | Kind::KitchenSink => {
                    let slab = coverage(mark.top - side_height - 0.009, pixel);
                    vec3(0.66, 0.48, 0.28).lerp(mark.color, slab)
                }
                Kind::Workstation if facing > 0.5 => {
                    let flutes = (0.5 + 0.5 * (local.x * 450.0).sin()) * (1.0 - pixel * 145.0).clamp(0.0, 1.0);
                    mark.color * (1.0 - 0.24 * flutes)
                }
                Kind::Radiator => {
                    let grille = radiator_flutes(local.x, pixel) * facing.abs();
                    mark.color * (0.96 - grille * 0.24)
                }
                Kind::DeskHeater => {
                    let front = normal.dot(mark.quad.axis).max(0.0);
                    let slot = ((world_height / 0.014).fract_gl() - 0.5).abs();
                    let grille = front * coverage((slot - 0.18) * 0.014, pixel);
                    mark.color * (1.0 - 0.72 * grille)
                }
                Kind::PurifierDrum => {
                    let along = local.x.atan2(local.y) * mark.radius;
                    let vent = coverage((0.12 - height.min(1.0 - height)) * span, pixel);
                    mark.color.lerp(fixtures::purifier_vents(mark.color, along, world_height, pixel), vent)
                }
                Kind::DisplayShelf => {
                    let rail = ((height * 4.0 + 0.5).fract_gl() - 0.5).abs();
                    let trim = coverage((rail - 0.09) * span * 0.25, pixel);
                    mark.color.lerp(vec3(0.20, 0.105, 0.048), facing.max(0.0) * trim)
                }
                _ if mark.is_wood() => {
                    if mark.kind == Kind::DiningChairBack && facing.abs() > 0.5 {
                        let slat = ((local.x / (q.size.x * 0.24) + 0.5).fract_gl() - 0.5).abs();
                        let slats = coverage((slat - 0.14) * q.size.x * 0.24, pixel);
                        let frame = coverage((0.40 - (local.x / q.size.x).abs()) * q.size.x, pixel);
                        let rail = coverage((0.86 - height) * span, pixel);
                        side *= slats.max(frame).max(rail);
                    }
                    let coordinates =
                        if mark.is_maple() { vec2(world_height, along) } else { vec2(along, world_height) };
                    let (shade, _) = furniture(coordinates + q.center * 0.37, q.axis, mark.is_maple(), pixel);
                    mark.color * shade
                }
                _ => mark.color,
            };
            (albedo * (ambient * 0.54 + 0.20) * brightness, albedo * (0.54 * brightness))
        }
    } else {
        (Vec3::ZERO, Vec3::ZERO)
    };
    let (cap_color, cap_response, finish) = if cap <= 0.0 {
        (Vec3::ZERO, Vec3::ZERO, Vec4::ZERO)
    } else if mark.layer == Layer::Wall {
        (mark.color * 0.58, Vec3::ZERO, Vec4::ZERO)
    } else if mark.kind == Kind::GlassPane {
        cap *= 0.83;
        (vec3(0.38, 0.54, 0.56), Vec3::ZERO, Vec4::ZERO)
    } else if matches!(mark.kind, Kind::Downlight | Kind::Lamp) {
        (fixture_lens(mark.radius, mark.emission, distance, pixel), Vec3::ZERO, Vec4::ZERO)
    } else if matches!(mark.kind, Kind::Counter | Kind::KitchenSink) {
        let (albedo, granite, sheen) = sample(mark, cap_point, distance, lean, pixel);
        (albedo * (ambient * 0.73 + 0.25) + sheen * (ambient * 0.38), albedo * 0.73 + sheen * 0.57, granite)
    } else {
        let (detail, finish) = object_color(mark, cap_point, distance, lean, pixel);
        cap *= detail.w;
        let albedo = detail.truncate();
        let (color, response) = if mark.layer == Layer::Rug {
            (albedo * ambient, albedo)
        } else if mark.is_maple() {
            (albedo * (ambient * 0.73 + 0.31), albedo * 0.39)
        } else {
            (albedo * (ambient * 0.73 + 0.25), albedo * 0.73)
        };
        (color, response, finish)
    };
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
        door_axis: if matches!(mark.kind, Kind::Door | Kind::EntryDoor) { mark.quad.axis } else { Vec2::ZERO },
    }
}

fn wall_face(mark: Mark, point: Vec2, lean: Vec2, pixel: f32) -> Surface {
    let axis = mark.quad.axis;
    if lean.dot(axis) >= -0.002 {
        return Surface::EMPTY;
    }
    let (alpha, height, foot, _) = face(mark, point, lean, axis, vec2(0.0, mark.quad.size.y * 0.5), pixel);
    let (color, response) = wall_paint(mark, height, facing_light(axis), pixel);
    Surface {
        color,
        response,
        receiver: foot + axis * 0.014,
        normal: axis.extend(0.0),
        alpha,
        height,
        ..Surface::EMPTY
    }
}
