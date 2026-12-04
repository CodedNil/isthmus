//! The live view: one primary ray per pixel, then shading from the unified light cache.
//!
//! The primary pass stores each pixel's first surface. Shading reads it back and, only where a neighbour shows a
//! different object or a step in depth, traces four subpixel rays instead, so silhouettes are antialiased within the
//! frame while flat interiors cost one cached lookup.
use crate::{
    home::{Kind, Material, Object},
    lighting::{
        self, Chart,
        volume::{self as distance, Field},
    },
    render::{
        Globals, WALL_HEIGHT,
        geometry::grid::{self, Grid, Query, Shape},
        light::photometry,
    },
    scene::{
        FAR, Hit, background, bounds_normal, decor, furniture, lighting as shading, materials, object_normal_samples,
        rotate_z, trace, unrotate_z, visible_material,
    },
};
use core::f32::consts::PI;
use isthmus::prelude::*;

/// Object IDs fit below this; higher bits of a record's code carry the glass axis and the mirror flag.
pub const OBJECT_BITS: u32 = 13;
const GLASS: u32 = 1 << OBJECT_BITS;
const REFLECTED: u32 = 4 << OBJECT_BITS;

/// The first surface along one primary path.
#[derive(Clone, Copy)]
pub struct Primary {
    pub object: u32,
    pub point: Vec3,
    /// Direction of the path's last segment, after any mirror.
    pub direction: Vec3,
    /// Length of the whole path, for texture filtering.
    pub travelled: f32,
    /// Axis of the glass pane crossed last, 1 to 3, or 0.
    pub glass: u32,
    pub reflected: bool,
    pub miss: bool,
}

fn ray(globals: Globals, pixel: Vec2, size: Vec2) -> Vec3 {
    let ndc = pixel / size * 2.0 - 1.0;
    (globals.forward + globals.right * ndc.x - globals.up * ndc.y).normalize()
}

/// Primary depth is distance from the eye over this range.
pub const DEPTH_RANGE: f32 = 256.0;

/// The glass axis a ray crossing a pane at `local` records.
fn glass_axis(item: Shape, local: Vec3) -> u32 {
    let normal = rotate_z(bounds_normal(local, item.size), item.rotation).abs();
    if normal.x > 0.5 {
        1
    } else if normal.y > 0.5 {
        2
    } else {
        3
    }
}

/// Follows a path through glass and, when `PROCEDURAL`, every model and at most one mirror. Analytic paths see only
/// architecture and plants; models are drawn over them by [`model`].
#[inline(never)]
pub fn follow<const PROCEDURAL: bool>(
    globals: Globals,
    space: Grid,
    cells: &[u32],
    candidates: &[u32],
    shapes: &[Shape],
    origin: Vec3,
    direction: Vec3,
    mut result: Primary,
) -> Primary {
    let mut origin = origin;
    let mut direction = direction;
    let mut crossing = 0;
    while crossing < 6 {
        crossing += 1;
        let (distance, object) = grid::cast::<false, PROCEDURAL>(
            space,
            cells,
            candidates,
            shapes,
            Query::View,
            origin,
            direction,
            globals.pixel_angle,
            FAR,
        );
        if distance >= FAR {
            break;
        }
        let item = shapes[object as usize];
        let point = origin + direction * distance;
        let local = unrotate_z(point - item.pos, item.rotation);
        if item.kind == Kind::GlassPane {
            result.glass = glass_axis(item, local);
            let (_, exit) =
                trace::Ray::new(local, unrotate_z(direction, item.rotation)).bounds(-item.size * 0.5, item.size * 0.5);
            result.travelled += exit + 0.0005;
            origin += direction * (exit + 0.0005);
            continue;
        }
        if PROCEDURAL
            && !result.reflected
            && item.kind == Kind::Mirror
            && furniture::mirror::<Hit>(local, item.size).material == Material::Mirror
        {
            let normal = rotate_z(vec3(0.0, if local.y >= 0.012 { 1.0 } else { -1.0 }, 0.0), item.rotation);
            direction -= normal * (2.0 * direction.dot(normal));
            origin = point + normal * 0.002;
            result.travelled += distance;
            result.reflected = true;
            continue;
        }
        result.object = object;
        result.point = point;
        result.direction = direction;
        result.travelled += distance;
        result.miss = false;
        break;
    }
    result
}

const fn unseen(direction: Vec3) -> Primary {
    Primary { object: 0, point: Vec3::ZERO, direction, travelled: 0.0, glass: 0, reflected: false, miss: true }
}

/// The architecture and plants a pixel's ray sees first, with its depth.
pub fn analytic(
    globals: Globals,
    space: Grid,
    cells: &[u32],
    candidates: &[u32],
    shapes: &[Shape],
    pixel: Vec2,
    size: Vec2,
) -> (Vec4, f32) {
    let direction = ray(globals, pixel, size);
    let hit = follow::<false>(globals, space, cells, candidates, shapes, globals.eye, direction, unseen(direction));
    // A miss still writes its record, just behind everything.
    let depth = if hit.miss { 0.999_999 } else { (hit.travelled / DEPTH_RANGE).min_num(0.999_99) };
    (encode(globals, hit, pixel, size), depth)
}

/// One model seen through a pixel: its record and depth, or a depth above 1 where the ray misses it.
#[inline(never)]
pub fn model(globals: Globals, shapes: &[Shape], glass: &[u32], index: u32, pixel: Vec2, size: Vec2) -> (Vec4, f32) {
    let direction = ray(globals, pixel, size);
    let item = shapes[index as usize];
    let t = grid::object_hit::<true>(item, globals.eye, direction, 0.0, FAR, globals.pixel_angle);
    if t >= FAR {
        return (Vec4::ZERO, 2.0);
    }
    // Panes in front tint the model, as when the traversal crosses them.
    let mut hit =
        Primary { object: index, point: globals.eye + direction * t, direction, travelled: t, ..unseen(direction) };
    hit.miss = false;
    let mut pane = 0;
    while pane < glass.len() {
        let item = shapes[glass[pane] as usize];
        let crossing = grid::object_hit::<false>(item, globals.eye, direction, 0.0, t, 0.0);
        if crossing < t {
            hit.glass = glass_axis(item, unrotate_z(globals.eye + direction * crossing - item.pos, item.rotation));
        }
        pane += 1;
    }
    (encode(globals, hit, pixel, size), (t / DEPTH_RANGE).min_num(1.0))
}

/// The mirror seen through a pixel, with what it reflects traced through the whole scene.
#[inline(never)]
pub fn mirror(
    globals: Globals,
    space: Grid,
    cells: &[u32],
    candidates: &[u32],
    shapes: &[Shape],
    index: u32,
    pixel: Vec2,
    size: Vec2,
) -> (Vec4, f32) {
    let direction = ray(globals, pixel, size);
    let item = shapes[index as usize];
    let t = grid::object_hit::<true>(item, globals.eye, direction, 0.0, FAR, globals.pixel_angle);
    if t >= FAR {
        return (Vec4::ZERO, 2.0);
    }
    let point = globals.eye + direction * t;
    let local = unrotate_z(point - item.pos, item.rotation);
    let depth = (t / DEPTH_RANGE).min_num(1.0);
    let mut hit = Primary { object: index, point, direction, travelled: t, ..unseen(direction) };
    hit.miss = false;
    if furniture::mirror::<Hit>(local, item.size).material != Material::Mirror {
        return (encode(globals, hit, pixel, size), depth);
    }
    let normal = rotate_z(vec3(0.0, if local.y >= 0.012 { 1.0 } else { -1.0 }, 0.0), item.rotation);
    let reflected = direction - normal * (2.0 * direction.dot(normal));
    let start = Primary { reflected: true, travelled: t, ..unseen(reflected) };
    // Analytic surfaces only; models seen in the mirror are drawn over it by [`reflected_model`].
    let path = follow::<false>(globals, space, cells, candidates, shapes, point + normal * 0.002, reflected, start);
    let depth = mirrored_depth(t, if path.miss { FAR } else { path.travelled - t });
    (encode(globals, path, pixel, size), depth)
}

/// The primary pass's record: where the path ends as seen from the eye, and a code naming the object, glass axis and
/// mirror, or -1 for a miss. A mirrored path stores the point it appears at behind the mirror, along the eye's ray.
pub fn encode(globals: Globals, primary: Primary, pixel: Vec2, size: Vec2) -> Vec4 {
    if primary.miss {
        return vec4(0.0, 0.0, 0.0, -1.0);
    }
    let code = primary.object | (primary.glass * GLASS) | if primary.reflected { REFLECTED } else { 0 };
    let point =
        if primary.reflected { globals.eye + ray(globals, pixel, size) * primary.travelled } else { primary.point };
    point.extend(code as f32)
}

/// Rebuilds a stored primary path, reflecting it in the mirror if it was reflected.
pub fn decode(globals: Globals, objects: &[Object], mirror: u32, record: Vec4) -> Primary {
    let code = record.w.max(0.0) as u32;
    let delta = record.truncate() - globals.eye;
    let travelled = delta.length();
    let mut direction = delta / travelled.max(1.0e-6);
    let mut point = record.truncate();
    let reflected = code & REFLECTED != 0;
    if reflected {
        let item = objects[mirror as usize];
        let local = unrotate_z(globals.eye - item.pos, item.rotation);
        let along = unrotate_z(direction, item.rotation);
        let plane = if along.y < 0.0 { 0.015 } else { 0.009 };
        let distance = (plane - local.y) / along.y;
        let normal = rotate_z(vec3(0.0, if along.y < 0.0 { 1.0 } else { -1.0 }, 0.0), item.rotation);
        direction -= normal * (2.0 * direction.dot(normal));
        point = globals.eye + delta / travelled.max(1.0e-6) * distance + direction * (travelled - distance);
    }
    Primary {
        object: code & (GLASS - 1),
        point,
        direction,
        travelled,
        glass: (code >> OBJECT_BITS) & 3,
        reflected,
        miss: record.w < 0.0,
    }
}

/// Subpixel offsets of the extra edge samples, around the stored centre sample.
pub const fn subsample(index: u32) -> Vec2 {
    match index {
        0 => vec2(-0.36, -0.21),
        1 => vec2(0.36, -0.21),
        _ => vec2(0.0, 0.42),
    }
}

/// Display colour of one primary path's surface.
#[inline(never)]
pub fn surface(
    globals: Globals,
    objects: &[Object],
    charts: &[Chart],
    headers: &[u32],
    layers: &[u32],
    light: &[u32],
    hit: Primary,
    // Light reflected by polished stone and tile, from `reflection`; zero elsewhere.
    reflection: Vec4,
    // Light straight from fixtures and the sun, from `direct_light`: irradiance, and its direction's bits.
    direct: Vec4,
    // Whether the direct pass traced `direct`; otherwise the cache's direct light is used.
    traced: u32,
    time: f32,
) -> Vec3 {
    if hit.miss {
        return background(globals.eye, globals.sun, globals.exposure, globals.white_balance);
    }
    let item = objects[hit.object as usize];
    let point = hit.point;
    let direction = hit.direction;
    let local = unrotate_z(point - item.pos, item.rotation);
    let normal = object_normal_samples(item, local, globals.normal_samples);
    let world_normal = rotate_z(normal, item.rotation);
    let mut surface = visible_material(item, local);
    // Cut wall tops are drawn flat; a downlight seen from above shows whether it is on.
    let section_cap = globals.eye.z > WALL_HEIGHT
        && point.z >= WALL_HEIGHT - 0.001
        && world_normal.z > 0.5
        && matches!(item.kind, Kind::Box | Kind::Downlight);
    if section_cap && item.kind == Kind::Downlight {
        return if item.emission > 0.0 {
            shading::display(item.emission_color * item.emission * 2.0, 0.95)
        } else {
            Vec3::splat(0.12)
        };
    }
    if section_cap || item.exterior.dot(world_normal) > 0.5 {
        return shading::display(surface.tint.powf(2.2) * 0.85, 0.95);
    }
    let facing = match hit.glass {
        1 => direction.x.abs(),
        2 => direction.y.abs(),
        _ => direction.z.abs(),
    };
    let fresnel = if hit.glass != 0 { 0.078 + 0.922 * (1.0 - facing).powf(5.0) } else { 0.0 };
    let transmission = if hit.glass == 0 { Vec3::ONE } else { vec3(0.985, 0.995, 0.990) * (1.0 - fresnel) };
    let fixture = item.is_light();
    if surface.material == Material::Emissive && (!fixture || item.emission > 0.0) {
        let emission = if fixture {
            let luminance = if item.kind == Kind::Downlight {
                photometry::GU10_PEAK_CANDELA / (PI * (item.size.x * 0.225).powi(2) * photometry::UNITS)
            } else {
                470.0 / (4.0 * PI * PI * 0.065 * 0.065 * photometry::UNITS)
            };
            item.emission_color * item.emission * luminance
        } else {
            furniture::wallpaper(local, time) * 2.0
        };
        return shading::display(emission * transmission * globals.white_balance, globals.exposure);
    }
    if fixture && surface.material == Material::Emissive {
        (surface.material, surface.tint) = (Material::Ceramic, vec3(0.85, 0.83, 0.78));
    }
    let texture_point = if item.kind == Kind::Box { point } else { local };
    let local_view = unrotate_z(-direction, item.rotation);
    let footprint = hit.travelled * globals.pixel_angle;
    let mut material =
        materials::sample_group::<0>(surface.material, surface.tint, texture_point, normal, local_view, footprint);
    if item.kind == Kind::ShieldLeaf {
        material.gradient += decor::leaf_veins(local, item.size, footprint);
        material.roughness = 0.33;
        material.coat = 0.12;
        material.coat_roughness = 0.28;
    }
    material.tangent = rotate_z(material.tangent, item.rotation);
    let bumped =
        materials::bump(normal, material.gradient, if surface.material == Material::Shag { 1.1 } else { 0.25 });
    let bumped = if surface.material == Material::Shag { (bumped * 0.40 + Vec3::Z * 0.60).normalize() } else { bumped };
    let bumped = rotate_z(bumped, item.rotation);
    let mut incident = lighting::incident(charts[hit.object as usize], headers, layers, light, local, normal);
    if incident.direction == Vec3::ZERO {
        incident.direction = world_normal;
    }
    let mut color = Vec3::ZERO;
    // The cache lights pile at its top; roots deep among the fibres see less of that light.
    let pile = if surface.material == Material::Shag {
        let depth = ((local.z + item.size.z * 0.5) / (item.size.z + 0.04)).clamp_num(0.0, 1.0);
        0.3 + 0.7 * depth * depth * (3.0 - 2.0 * depth)
    } else {
        1.0
    };
    incident.direct *= pile;
    // Fixtures and the sun: traced per pixel by the direct pass when it runs, otherwise from the light cache.
    let (arriving, toward) = if traced != 0 {
        (direct.truncate() * pile, lighting::decode_direction(direct.w.to_bits()))
    } else {
        (incident.direct, incident.direction)
    };
    if arriving.max_element() > 0.0 {
        let radiance = arriving / world_normal.dot(toward).max_num(0.05);
        color += shading::direct(material, bumped, -direction, toward, radiance);
    }
    let indirect = incident.indirect * (pile / PI);
    color += shading::shade(material, bumped, -direction, 0.0, indirect, globals.sun, reflection);
    let glass_light = indirect * (fresnel * 0.5);
    shading::display((color * transmission + glass_light) * globals.white_balance, globals.exposure)
}

/// Whether the record changes object, or bends, across the pixel between two opposite neighbours.
fn discontinuous(before: Vec4, record: Vec4, after: Vec4) -> bool {
    if (record.w < 0.0) != (before.w < 0.0) || (record.w < 0.0) != (after.w < 0.0) {
        return true;
    }
    if record.w < 0.0 {
        return false;
    }
    // Inside a mirror, the reflected picture is not antialiased; the mirror's own outline is.
    let reflected = |r: Vec4| (r.w as u32) & REFLECTED != 0;
    if reflected(record) && reflected(before) && reflected(after) {
        return false;
    }
    // Codes are whole numbers, exact in a float.
    let code = |r: Vec4| r.w as u32;
    if code(record) != code(before) || code(record) != code(after) {
        return true;
    }
    // A plane seen at any angle has no second difference; a fold or a step does.
    let bend = before.truncate() + after.truncate() - record.truncate() * 2.0;
    let span = before.truncate().distance(after.truncate());
    bend.length() > 0.004 + span * 0.25
}

/// Whether the pixel at `texel` straddles an edge, from its record and its four neighbours'.
pub fn edge(records: &Image, texel: IVec2, size: Vec2) -> bool {
    let limit = size.as_ivec2() - IVec2::ONE;
    let record = records.texel(texel);
    discontinuous(
        records.texel((texel - IVec2::X).max(IVec2::ZERO)),
        record,
        records.texel((texel + IVec2::X).min(limit)),
    ) || discontinuous(
        records.texel((texel - IVec2::Y).max(IVec2::ZERO)),
        record,
        records.texel((texel + IVec2::Y).min(limit)),
    )
}

fn neighbour_texel(texel: IVec2, index: u32, limit: IVec2) -> IVec2 {
    let offset = match index {
        0 => IVec2::ZERO,
        1 => -IVec2::X,
        2 => IVec2::X,
        3 => -IVec2::Y,
        _ => IVec2::Y,
    };
    (texel + offset).clamp(IVec2::ZERO, limit)
}

/// Whether `object` is what the pixel at `texel` or one of its four neighbours sees first.
pub fn nearby(records: &Image, texel: IVec2, size: Vec2, object: u32) -> bool {
    let limit = size.as_ivec2() - IVec2::ONE;
    let mut neighbour = 0;
    while neighbour < 5 {
        let record = records.texel(neighbour_texel(texel, neighbour, limit));
        if record.w >= 0.0 && (record.w as u32) & (GLASS - 1) == object {
            return true;
        }
        neighbour += 1;
    }
    false
}

/// An edge subsample's analytic surface: the nearest of those the pixel and its neighbours see, with its depth.
#[inline(never)]
pub fn analytic_edge(
    globals: Globals,
    shapes: &[Shape],
    centres: &Image,
    texel: IVec2,
    pixel: Vec2,
    size: Vec2,
) -> (Vec4, f32) {
    let direction = ray(globals, pixel, size);
    let limit = size.as_ivec2() - IVec2::ONE;
    let mut hit = unseen(direction);
    let mut nearest = FAR;
    let mut neighbour = 0;
    while neighbour < 5 {
        let record = centres.texel(neighbour_texel(texel, neighbour, limit));
        neighbour += 1;
        if record.w < 0.0 {
            continue;
        }
        let object = (record.w as u32) & (GLASS - 1);
        let item = shapes[object as usize];
        if grid::procedural(item.kind) {
            continue;
        }
        let t = grid::object_hit::<false>(item, globals.eye, direction, 0.0, nearest, globals.pixel_angle);
        if t < nearest {
            nearest = t;
            hit = Primary { object, point: globals.eye + direction * t, direction, travelled: t, ..unseen(direction) };
            hit.miss = false;
            hit.glass = ((record.w as u32) >> OBJECT_BITS) & 3;
        }
    }
    // A miss still writes its record, just behind everything.
    let depth = if hit.miss { 0.999_999 } else { (hit.travelled / DEPTH_RANGE).min_num(0.999_99) };
    (encode(globals, hit, pixel, size), depth)
}

/// Linear colour of one extra edge sample: the shaded colour of the pixel or neighbour that shows the same surface at
/// the closest point, or failing that the neighbour nearest in depth.
pub fn sample_color(globals: Globals, centres: &Image, colors: &Image, texel: IVec2, size: Vec2, record: Vec4) -> Vec3 {
    let limit = size.as_ivec2() - IVec2::ONE;
    let mut best = 0;
    let mut score = FAR;
    let mut neighbour = 0;
    while neighbour < 5 {
        let other = centres.texel(neighbour_texel(texel, neighbour, limit));
        let cost = if record.w < 0.0 || other.w < 0.0 {
            if record.w < 0.0 && other.w < 0.0 { 0.0 } else { FAR * 0.5 }
        } else {
            let separation = other.truncate().distance(record.truncate());
            separation + if other.w as u32 == record.w as u32 { 0.0 } else { 100.0 }
        };
        if cost < score {
            score = cost;
            best = neighbour;
        }
        neighbour += 1;
    }
    let _ = globals;
    colors.texel(neighbour_texel(texel, best, limit)).truncate()
}

/// One model seen in the mirror through a pixel, at the depth of its mirror image, or a depth above 1 where the pixel
/// does not show it reflected.
#[inline(never)]
pub fn reflected_model(
    globals: Globals,
    shapes: &[Shape],
    mirror: u32,
    index: u32,
    pixel: Vec2,
    size: Vec2,
) -> (Vec4, f32) {
    let direction = ray(globals, pixel, size);
    let item = shapes[mirror as usize];
    let local = unrotate_z(globals.eye - item.pos, item.rotation);
    let along = unrotate_z(direction, item.rotation);
    let plane = if along.y < 0.0 { 0.015 } else { 0.009 };
    let distance = (plane - local.y) / along.y;
    let point = local + along * distance;
    if distance <= 0.0 || furniture::mirror::<Hit>(point, item.size).material != Material::Mirror {
        return (Vec4::ZERO, 2.0);
    }
    let normal = rotate_z(vec3(0.0, if along.y < 0.0 { 1.0 } else { -1.0 }, 0.0), item.rotation);
    let reflected = direction - normal * (2.0 * direction.dot(normal));
    let origin = globals.eye + direction * distance + normal * 0.002;
    let t = grid::object_hit::<true>(shapes[index as usize], origin, reflected, 0.0, FAR, globals.pixel_angle);
    if t >= FAR {
        return (Vec4::ZERO, 2.0);
    }
    let mut hit = Primary {
        object: index,
        point: origin + reflected * t,
        direction: reflected,
        travelled: distance + t,
        reflected: true,
        ..unseen(reflected)
    };
    hit.miss = false;
    (encode(globals, hit, pixel, size), mirrored_depth(distance, t))
}

/// The depth of something seen in a mirror `mirror` metres away, `beyond` metres past it. Reflections are pressed into
/// the five millimetres behind the glass, in order, so the wall the mirror hangs on never hides them.
fn mirrored_depth(mirror: f32, beyond: f32) -> f32 {
    ((mirror + 0.005 * beyond / (1.0 + beyond)) / DEPTH_RANGE).min_num(0.999_99)
}

/// Radiance reflected by polished stone and glazed tile: one ray through the whole scene, lit from the light cache
/// where it lands. The weight is zero where the ray leaves the house, so the cached surroundings stand in.
#[inline(never)]
pub fn glossy(
    globals: Globals,
    space: Grid,
    cells: &[u32],
    candidates: &[u32],
    shapes: &[Shape],
    objects: &[Object],
    charts: &[Chart],
    headers: &[u32],
    layers: &[u32],
    light: &[u32],
    point: Vec3,
    normal: Vec3,
    direction: Vec3,
) -> Vec4 {
    let reflected = direction - normal * (2.0 * direction.dot(normal));
    let origin = point + normal * 0.002;
    let (distance, object) = grid::cast::<false, true>(
        space,
        cells,
        candidates,
        shapes,
        Query::Shadow,
        origin,
        reflected,
        globals.pixel_angle,
        FAR,
    );
    if distance >= FAR {
        return Vec4::ZERO;
    }
    let item = objects[object as usize];
    let local = unrotate_z(origin + reflected * distance - item.pos, item.rotation);
    let local_normal = object_normal_samples(item, local, 4);
    let incident = lighting::incident(charts[object as usize], headers, layers, light, local, local_normal);
    let albedo = super::diffuse_albedo(item, local, local_normal, 0.02);
    (albedo * (incident.indirect + incident.direct) / PI).extend(1.0)
}

/// Whether a material is polished enough to show a traced reflection.
const fn glossy_material(material: Material) -> bool {
    matches!(material, Material::Stone | Material::GlazedTile | Material::BathroomTile)
}

/// The traced reflection a pixel's surface shows, or zero if it is not polished. Kept out of [`surface`] so the
/// reflection and the rest of shading compile as two smaller shaders, side by side, with identical results.
#[inline(never)]
pub fn reflection(
    globals: Globals,
    space: Grid,
    cells: &[u32],
    candidates: &[u32],
    shapes: &[Shape],
    objects: &[Object],
    charts: &[Chart],
    headers: &[u32],
    layers: &[u32],
    light: &[u32],
    hit: Primary,
) -> Vec4 {
    if hit.miss {
        return Vec4::ZERO;
    }
    let item = objects[hit.object as usize];
    let local = unrotate_z(hit.point - item.pos, item.rotation);
    let surface = visible_material(item, local);
    if !glossy_material(surface.material) || item.is_light() {
        return Vec4::ZERO;
    }
    let normal = object_normal_samples(item, local, globals.normal_samples);
    let world_normal = rotate_z(normal, item.rotation);
    // Surfaces `surface` draws flat show no reflection either.
    let section_cap = globals.eye.z > WALL_HEIGHT
        && hit.point.z >= WALL_HEIGHT - 0.001
        && world_normal.z > 0.5
        && matches!(item.kind, Kind::Box | Kind::Downlight);
    if section_cap || item.exterior.dot(world_normal) > 0.5 {
        return Vec4::ZERO;
    }
    let texture_point = if item.kind == Kind::Box { hit.point } else { local };
    let local_view = unrotate_z(-hit.direction, item.rotation);
    let footprint = hit.travelled * globals.pixel_angle;
    // Each glossy material is sampled by name, so no other material's code is built into this shader.
    let sample =
        |material| materials::sample_group::<0>(material, surface.tint, texture_point, normal, local_view, footprint);
    let material = match surface.material {
        Material::Stone => sample(Material::Stone),
        Material::GlazedTile => sample(Material::GlazedTile),
        _ => sample(Material::BathroomTile),
    };
    let bumped = rotate_z(materials::bump(normal, material.gradient, 0.25), item.rotation);
    glossy(
        globals,
        space,
        cells,
        candidates,
        shapes,
        objects,
        charts,
        headers,
        layers,
        light,
        hit.point,
        bumped,
        hit.direction,
    )
}

/// The irradiance straight from every lit fixture and the sun at the pixel's surface, each shadowed by one cone
/// through the distance field, with its dominant direction's bits in the last component for specular shading.
pub fn direct_light(
    globals: Globals,
    objects: &[Object],
    grid: Grid,
    cells: &[u32],
    candidates: &[u32],
    shapes: &[Shape],
    field: Field,
    volume: &[u32],
    fixtures: &[u32],
    walls: &[u32],
    hit: Primary,
) -> Vec4 {
    if hit.miss {
        return Vec4::ZERO;
    }
    let item = objects[hit.object as usize];
    let local = unrotate_z(hit.point - item.pos, item.rotation);
    let normal = rotate_z(object_normal_samples(item, local, globals.normal_samples), item.rotation);
    let position = hit.point + normal * 0.002;
    let luminance = vec3(0.2126, 0.7152, 0.0722);
    let (mut irradiance, mut toward_sum) = (Vec3::ZERO, Vec3::ZERO);
    // Every reachable fixture's unshadowed light first: the faint ones are not traced.
    let mut total = 0.0;
    let mut index = 0u32;
    while (index as usize) < fixtures.len() {
        index += 1;
        let (_, arriving, _) = unshadowed(objects, fixtures, walls, index - 1, position, normal);
        total += arriving.dot(luminance);
    }
    // Fixtures giving under 3% of the pixel's light share the shadowing of those traced, weighted by their light.
    let (mut faint, mut faint_toward, mut traced, mut open_sum) = (Vec3::ZERO, Vec3::ZERO, 0.0, 0.0);
    let mut index = 0u32;
    while (index as usize) < fixtures.len() {
        index += 1;
        let (toward, arriving, length) = unshadowed(objects, fixtures, walls, index - 1, position, normal);
        let share = arriving.dot(luminance);
        if share <= 0.0 {
            continue;
        }
        if share < total * 0.03 {
            faint += arriving;
            faint_toward += toward * share;
            continue;
        }
        let radius = shading::radius(objects[fixtures[(index - 1) as usize] as usize]);
        let open = distance::cone(field, volume, grid, cells, candidates, shapes, position, toward, length, radius);
        irradiance += arriving * open;
        toward_sum += toward * (share * open);
        (traced, open_sum) = (traced + share, open_sum + share * open);
    }
    let shading = if traced > 0.0 { open_sum / traced } else { 1.0 };
    irradiance += faint * shading;
    toward_sum += faint_toward * shading;
    let sun = globals.sun;
    let cosine = normal.dot(sun.direction);
    if sun.direction.z > 0.0 && cosine > 0.0 {
        // The sun's disc, 0.53° across, seen over the house's span.
        const SPAN: f32 = 30.0;
        let open = distance::cone(
            field,
            volume,
            grid,
            cells,
            candidates,
            shapes,
            position,
            sun.direction,
            SPAN,
            SPAN * 0.004_65,
        );
        let arriving = sun.radiance * (cosine * open);
        irradiance += arriving;
        toward_sum += sun.direction * arriving.dot(luminance);
    }
    let toward = toward_sum.normalize_or(normal);
    irradiance.extend(f32::from_bits(lighting::encode_direction(toward)))
}

/// The light a fixture would give a surface if nothing shadowed it, with its direction and distance; zero when the
/// fixture is off, the surface faces away, it lies outside a downlight's beam (under two millionths of its peak) or
/// walls certainly hide it.
pub fn unshadowed(
    objects: &[Object],
    fixtures: &[u32],
    walls: &[u32],
    slot: u32,
    position: Vec3,
    normal: Vec3,
) -> (Vec3, Vec3, f32) {
    let fixture = objects[fixtures[slot as usize] as usize];
    if fixture.emission <= 0.0 {
        return (Vec3::Z, Vec3::ZERO, 0.0);
    }
    let (toward, radiance, length) = shading::incident(fixture, position, Vec2::ZERO);
    let cosine = normal.dot(toward);
    let beam = fixture.kind != Kind::Downlight || toward.z > 0.3;
    if cosine <= 0.0 || radiance.max_element() <= 0.0 || !beam {
        return (toward, Vec3::ZERO, length);
    }
    if distance::walled(walls, slot, shading::source(fixture), shading::radius(fixture), position) {
        return (toward, Vec3::ZERO, length);
    }
    (toward, radiance * cosine, length)
}
