//! SDF models, their materials and the queries rays make of them.
#[cfg(test)]
use crate::render::geometry::acceleration::{BRANCH, Node};
use crate::{
    home::{Kind, Material, Object},
    render::{WALL_HEIGHT, light::sun::Sun},
    scene::models::{decor, domestic, furniture, kitchen, utilities},
};
use isthmus::prelude::*;

pub mod lighting;
pub mod materials;
mod models {
    pub mod decor;
    pub mod domestic;
    pub mod furniture;
    pub mod kitchen;
    pub mod utilities;
}
pub mod trace;
pub mod view;
#[derive(Clone, Copy)]
pub struct Hit {
    distance: f32,
    pub(crate) material: Material,
    pub(crate) tint: Vec3,
}

// Models share geometry; only the final surface query evaluates appearance.
pub trait Sample: Copy {
    fn new(distance: f32, surface: impl FnOnce() -> (Material, Vec3)) -> Self;
    fn distance(self) -> f32;
    fn subtract(self, distance: f32) -> Self;
    fn union(self, other: Self) -> Self {
        if other.distance() < self.distance() { other } else { self }
    }
}

#[derive(Clone, Copy)]
pub struct Distance(pub(crate) f32);

impl Sample for Distance {
    fn new(distance: f32, _: impl FnOnce() -> (Material, Vec3)) -> Self {
        Self(distance)
    }

    fn distance(self) -> f32 {
        self.0
    }

    fn subtract(self, distance: f32) -> Self {
        Self(self.0.max_num(-distance))
    }
}

impl Sample for Hit {
    fn new(distance: f32, surface: impl FnOnce() -> (Material, Vec3)) -> Self {
        let (material, tint) = surface();
        Self { distance, material, tint }
    }

    fn distance(self) -> f32 {
        self.distance
    }

    fn subtract(self, distance: f32) -> Self {
        Self { distance: self.distance.max_num(-distance), ..self }
    }
}

#[inline(never)]
pub fn cylinder(p: Vec3, radius: f32, height: f32) -> f32 {
    extrude(vec2(p.xy().length() - radius, p.z.abs() - height * 0.5))
}

/// Exact distance to the intersection of two independent slabs.
pub fn extrude(d: Vec2) -> f32 {
    d.max_num(Vec2::ZERO).length() + d.max_element().min_num(0.0)
}

#[inline(never)]
pub fn render_furniture<S: Sample>(kind: Kind, local: Vec3, size: Vec3) -> S {
    match kind {
        Kind::GlassPane => S::new(box_sdf(local, size), || (Material::Ceramic, Vec3::ONE)),
        Kind::Box => S::new(box_sdf(local, size), || (Material::Paint, WALL_COLOR)),
        Kind::Downlight => lighting::downlight(local, size),
        Kind::Lamp => lighting::lamp(local, size),
        Kind::Bed => domestic::bed(local, size),
        Kind::TowerFan | Kind::RoundSpeaker => domestic::accessory(kind, local, size),
        Kind::Dresser | Kind::Nightstand | Kind::Wardrobe | Kind::Vanity => domestic::cabinet(kind, local, size),
        Kind::Sofa => domestic::sofa(local, size),
        Kind::Pillow => domestic::pillow(local, size),
        Kind::Ottoman => domestic::ottoman(local, size),
        Kind::Rug => domestic::rug(local, size),
        Kind::Chair => furniture::chair(local, size),
        Kind::DiningChair => furniture::dining_chair(local, size),
        Kind::ShoeStorage => furniture::shoe_storage(local, size),
        Kind::DisplayShelf => furniture::shelf(local, size),
        Kind::WallSwords => furniture::swords(local, size),
        Kind::Mirror => furniture::mirror(local, size),
        Kind::PosterBlue => furniture::poster(local, size, false),
        Kind::Pegboard => furniture::pegboard(local, size),
        Kind::Poster | Kind::PosterNight => furniture::poster(local, size, kind == Kind::PosterNight),
        Kind::Table => furniture::table(local, size),
        Kind::Workstation => furniture::workstation(local, size),
        Kind::Bath
        | Kind::Shower
        | Kind::Sink
        | Kind::Toilet
        | Kind::TowelRail
        | Kind::BathMat
        | Kind::ExtractorVent
        | Kind::WasteBin => utilities::bath_model(kind, local, size),
        Kind::Kettle => kitchen::kettle(local, size),
        Kind::EntryDoor => kitchen::entry_door(local, size),
        Kind::KitchenSink => kitchen::sink(local, size),
        Kind::KitchenPanel => {
            S::new(rounded_box(local, size, 0.003), || (Material::MapleHorizontal, vec3(0.98, 0.98, 0.96)))
        }
        Kind::KnifeBlock => kitchen::knife_block(local, size),
        Kind::Microwave => kitchen::microwave(local, size),
        Kind::CookerHood => kitchen::hood(local, size),
        Kind::Splashback => kitchen::splashback(local, size),
        Kind::Blind => kitchen::blind(local, size),
        Kind::TrailingPlant => decor::hanging_planter(local, size),
        Kind::Counter => kitchen::counter(local, size),
        Kind::Ceiling => S::new(box_sdf(local, size), || (Material::Paint, vec3(0.92, 0.91, 0.89))),
        Kind::DrawerUnit => kitchen::drawers(local, size),
        Kind::AirFryer => kitchen::air_fryer(local, size),
        Kind::Cupboard | Kind::Fridge => kitchen::cabinet(kind, local, size),
        Kind::Oven => kitchen::oven(local, size),
        Kind::Plant | Kind::Blossom | Kind::Palm | Kind::SillPlant | Kind::Alocasia => decor::plant(kind, local, size),
        Kind::Leaf | Kind::ShieldLeaf | Kind::Petal | Kind::Stem => decor::blade(kind, local, size),
        Kind::SillArrangement => decor::sill_arrangement(local, size),
        Kind::SideTable => domestic::side_table(local, size),
        Kind::WallArt => decor::wall_art(local, size),
        Kind::Appliance | Kind::Radiator | Kind::Window | Kind::Curtain | Kind::LinenStack => {
            utilities::utility_model(kind, local, size)
        }
    }
}

const WALL_COLOR: Vec3 = vec3(0.86, 0.84, 0.8);
const MIN_HIT_DISTANCE: f32 = 0.0002;
const NORMAL_OFFSET: f32 = 0.0002;
pub const FAR: f32 = 1000.0;

pub fn unrotate_z(point: Vec3, rotation: Vec2) -> Vec3 {
    let (sin, cos) = (rotation.x, rotation.y);
    vec3(point.x * cos + point.y * sin, -point.x * sin + point.y * cos, point.z)
}

pub fn rotate_z(point: Vec3, rotation: Vec2) -> Vec3 {
    unrotate_z(point, vec2(-rotation.x, rotation.y))
}

/// Half-width of a lens leaf, or of a notched shield leaf.
pub fn leaf_profile(x: f32, length: f32, width: f32, shield: bool) -> f32 {
    let t = (x / length).clamp_num(-1.0, 1.0);
    width
        * if shield { ((0.935 - 0.31 * t - 0.625 * t * t) / 0.973_44).max_num(0.0) } else { (1.0 - t * t).max_num(0.0) }
}

pub fn leaf_height(x: f32, y: f32, length: f32, width: f32, shield: bool) -> f32 {
    -0.18 * x * x / length + if shield { 0.32 * y * y / width } else { 0.32 * y.abs() }
}

pub fn box_sdf(point: Vec3, size: Vec3) -> f32 {
    let offset = point.abs() - size * 0.5;
    offset.max_num(Vec3::ZERO).length() + offset.max_element().min_num(0.0)
}

#[inline(never)]
pub fn rounded_box(point: Vec3, size: Vec3, radius: f32) -> f32 {
    let radius = radius.min_num(size.min_element() * 0.5);
    let offset = point.abs() - size * 0.5 + radius;
    offset.max_num(Vec3::ZERO).length() + offset.max_element().min_num(0.0) - radius
}

#[inline(never)]
pub fn capsule(point: Vec3, start: Vec3, end: Vec3, radius: f32) -> f32 {
    let axis = end - start;
    let along = ((point - start).dot(axis) / axis.length_squared().max_num(1.0e-6)).max_num(0.0).min_num(1.0);
    (point - start - axis * along).length() - radius
}

pub fn stem_radius(size: Vec3) -> f32 {
    (size.length() * 0.018).max_num(0.001).min_num(0.004)
}

#[inline(never)]
pub fn taper(point: Vec3, start: Vec3, end: Vec3, start_radius: f32, end_radius: f32) -> f32 {
    let axis = end - start;
    let along = ((point - start).dot(axis) / axis.length_squared().max_num(1.0e-6)).max_num(0.0).min_num(1.0);
    let radius_delta = end_radius - start_radius;
    let distance = (point - start - axis * along).length() - (start_radius + radius_delta * along);
    // The varying radius pushes the Lipschitz constant above one, so the bound is renormalized.
    distance / (1.0 + radius_delta * radius_delta / axis.length_squared().max_num(1.0e-6)).sqrt()
}

pub fn blend(a: f32, b: f32, amount: f32) -> f32 {
    let k = amount.max_num(1.0e-5);
    let t = (1.0 - (a - b).abs() / k).max_num(0.0).min_num(1.0);
    a.min_num(b) - k * t * t * 0.25
}

pub fn scaled_box(local: Vec3, size: Vec3, center: Vec3, extent: Vec3, radius: f32) -> f32 {
    rounded_box(local - center * size, size * extent, radius * size.min_element())
}

pub fn background(origin: Vec3, sun: Sun, exposure: f32, white_balance: Vec3) -> Vec3 {
    if origin.z < WALL_HEIGHT {
        return lighting::display(sun.sky * white_balance * 1.5, exposure);
    }
    // Beyond the plan is unlit context.
    vec3(0.72, 0.77, 0.82)
}

/// The BVH walk: an exhaustive oracle that tests check the grid against.
#[cfg(test)]
#[inline(never)]
fn walk<const SHADOW: bool, const CUTAWAY: bool, const ANY_HIT: bool>(
    origin: Vec3,
    direction: Vec3,
    nodes: &[Node],
    objects: &[Object],
    pixel_angle: f32,
    limit: f32,
) -> (f32, u32) {
    let bounds_ray = trace::Ray::new(origin, direction);
    let mut index = 0;
    let mut nearest = limit;
    let mut object = 0;
    while index < nodes.len() {
        let node = nodes[index];
        let (enter, exit) = bounds_ray.bounds(node.min, node.max);
        if enter > exit || enter >= nearest {
            index = node.skip as usize;
            continue;
        }
        index += 1;
        if node.object == BRANCH {
            continue;
        }
        let item = objects[node.object as usize];
        if (matches!(item.kind, Kind::Ceiling | Kind::Downlight) && CUTAWAY && !SHADOW && origin.z > WALL_HEIGHT)
            || (SHADOW && item.is_light())
            // Baked shadow depth (the only walk with no early-out) leaves out what moves; rays handle it live.
            || (SHADOW && !CUTAWAY && !ANY_HIT && item.is_dynamic())
            || (item.kind == Kind::GlassPane && (SHADOW || !CUTAWAY))
        {
            continue;
        }
        // Architectural boxes are their own leaf bounds, so the slab test is the hit.
        let hit = if matches!(item.kind, Kind::Box | Kind::Ceiling) && item.rotation == Vec2::Y {
            if enter > 0.0 { enter } else { exit }
        } else {
            intersect(item, origin, direction, enter, exit.min_num(nearest), pixel_angle)
        };
        if hit < nearest {
            if ANY_HIT {
                return (hit, node.object);
            }
            nearest = hit;
            object = node.object;
        }
    }
    (nearest, object)
}

/// The oracle's nearest hit, or for shadows 1 when unblocked and 0 when blocked.
#[cfg(test)]
#[inline(never)]
pub fn cast<const SHADOW: bool, const CUTAWAY: bool>(
    origin: Vec3,
    direction: Vec3,
    nodes: &[Node],
    objects: &[Object],
    pixel_angle: f32,
    limit: f32,
) -> (f32, u32) {
    let hit = walk::<SHADOW, CUTAWAY, SHADOW>(origin, direction, nodes, objects, pixel_angle, limit);
    (if SHADOW { if hit.0 < limit { 0.0 } else { 1.0 } } else { hit.0 }, hit.1)
}

#[cfg(test)]
#[inline(never)]
fn intersect(item: Object, origin: Vec3, direction: Vec3, enter: f32, exit: f32, pixel_angle: f32) -> f32 {
    let local = unrotate_z(origin - item.pos, item.rotation);
    let ray = unrotate_z(direction, item.rotation);
    intersect_local(item, local, ray, enter, exit, pixel_angle)
}

/// Per-object intersection with the ray already in the object's frame.
#[inline(never)]
pub fn intersect_local(item: Object, local: Vec3, ray: Vec3, enter: f32, exit: f32, pixel_angle: f32) -> f32 {
    match item.kind {
        Kind::GlassPane => {
            let (near, far) = trace::Ray::new(local, ray).bounds(-item.size * 0.5, item.size * 0.5);
            if near <= far { near } else { FAR }
        }
        Kind::Leaf | Kind::ShieldLeaf => trace::leaf(local, ray, item.size, enter, exit, item.kind == Kind::ShieldLeaf),
        Kind::Stem => trace::stem(local, ray, item.size),
        _ => trace::march(local, ray, enter, exit, pixel_angle, |p| {
            render_furniture::<Distance>(item.kind, p, item.size).0
        }),
    }
}

#[inline(never)]
fn bounds_normal(local: Vec3, size: Vec3) -> Vec3 {
    let face = (local.abs() - size * 0.5).abs();
    if face.z <= face.x && face.z <= face.y {
        vec3(0.0, 0.0, if local.z >= 0.0 { 1.0 } else { -1.0 })
    } else if face.x <= face.y {
        vec3(if local.x >= 0.0 { 1.0 } else { -1.0 }, 0.0, 0.0)
    } else {
        vec3(0.0, if local.y >= 0.0 { 1.0 } else { -1.0 }, 0.0)
    }
}

#[inline(never)]
pub fn object_normal(item: Object, local: Vec3) -> Vec3 {
    object_normal_samples(item, local, 4)
}

#[inline(never)]
pub fn object_normal_samples(item: Object, local: Vec3, samples: u32) -> Vec3 {
    if matches!(item.kind, Kind::Box | Kind::Ceiling | Kind::GlassPane) {
        bounds_normal(local, item.size)
    } else if matches!(item.kind, Kind::Leaf | Kind::ShieldLeaf) {
        decor::leaf_normal(local, item.size, item.kind == Kind::ShieldLeaf)
    } else if item.kind == Kind::Stem {
        let along = ((local + item.size * 0.5).dot(item.size) / item.size.length_squared().max_num(1.0e-12))
            .max_num(0.0)
            .min_num(1.0);
        (local + item.size * 0.5 - item.size * along).normalize()
    } else {
        trace::normal(local, samples, |p| render_furniture::<Distance>(item.kind, p, item.size).0)
    }
}

/// The filtered diffuse reflectance at a point, for light transport; `normal` is in the object's frame.
pub fn diffuse_albedo(item: Object, local: Vec3, normal: Vec3, footprint: f32) -> Vec3 {
    let surface = visible_material(item, local);
    if surface.material == Material::Emissive {
        return vec3(0.85, 0.83, 0.78).powf(2.2);
    }
    let texture_point = if item.kind == Kind::Box { item.pos + rotate_z(local, item.rotation) } else { local };
    let sampled =
        materials::sample_group::<0>(surface.material, surface.tint, texture_point, normal, normal, footprint);
    (sampled.albedo * (1.0 - sampled.metallic)).clamp_num(Vec3::ZERO, Vec3::splat(0.95))
}

pub fn visible_material(item: Object, local: Vec3) -> Hit {
    let mut surface = surface_at(item, local);
    if item.kind == Kind::PosterBlue {
        surface.tint = vec3(
            surface.tint.z * 0.72,
            surface.tint.x * 0.72 + surface.tint.y * 0.28,
            surface.tint.x * 0.55 + surface.tint.z * 0.60,
        );
    }
    if item.kind == Kind::Stem && item.material == Material::Foliage {
        (surface.material, surface.tint) = (Material::Foliage, vec3(0.25, 0.38, 0.12));
    }
    surface
}

/// Architectural boxes have a uniform finish; furniture evaluates its model.
#[inline(never)]
pub fn surface_at(item: Object, local: Vec3) -> Hit {
    if item.kind == Kind::Box {
        let tint = if item.material == Material::Paint { WALL_COLOR } else { Vec3::ONE };
        Hit::new(0.0, || (item.material, tint))
    } else {
        let mut hit = render_furniture::<Hit>(item.kind, local, item.size);
        if item.kind == Kind::Pillow {
            hit.material = item.material;
            hit.tint = if item.material == Material::Knit { vec3(0.34, 0.45, 0.48) } else { domestic::BLUE };
        }
        if item.kind == Kind::Blossom && item.material == Material::Ceramic && hit.material == Material::Ceramic {
            hit.tint = vec3(0.94, 0.93, 0.89);
        }
        if item.kind == Kind::Petal && item.material == Material::Ceramic {
            hit.tint = vec3(0.96, 0.95, 0.89);
        }
        if item.kind == Kind::Leaf && item.material == Material::VariegatedFoliage {
            let margin = (local.y.abs() / (item.size.y * 0.5)).clamp_num(0.0, 1.0);
            let patches = materials::noise(local.xy() * 65.0);
            let cream = ((margin - 0.47) * 3.5 + (patches - 0.5) * 1.1).clamp_num(0.0, 1.0);
            hit.tint = vec3(0.25, 0.37, 0.21).lerp(vec3(0.90, 0.89, 0.76), cream);
        }
        if item.kind == Kind::Stem && item.material == Material::Paint {
            hit.material = Material::Paint;
            hit.tint = vec3(0.34, 0.16, 0.14);
        }
        if item.material == Material::MarbledFoliage {
            if item.kind == Kind::Leaf {
                let q = decor::leaf_frame(local, item.size);
                let patches = materials::noise(q.xy() * 34.0 + vec2(q.x * 7.0, 0.0));
                let marble = ((patches - 0.48) * 3.0).clamp_num(0.0, 0.65);
                hit.tint = vec3(0.16, 0.32, 0.17).lerp(vec3(0.66, 0.76, 0.47), marble);
                hit.material = Material::MarbledFoliage;
            } else if item.kind == Kind::Stem {
                hit.tint = vec3(0.35, 0.17, 0.16);
            }
        }
        hit
    }
}
