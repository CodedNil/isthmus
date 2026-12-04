//! Builds the layered surface charts by peeling each object's SDF along its six axis directions.
use crate::{
    home::{Kind, Object},
    lighting::{COUNT_BITS, Chart, MAX_LAYERS, plane},
    parallel,
    render::{
        WALL_HEIGHT,
        geometry::grid::{self, Grid},
    },
    scene::{self, Distance, FAR},
};
use isthmus::glam::{UVec2, Vec2, Vec3, uvec2, vec3};

/// Texel spacing for an object, in metres.
pub fn spacing(item: Object) -> f32 {
    match item.kind {
        // Ceilings are only seen by bounced light, which is smooth.
        Kind::Ceiling => 0.08,
        Kind::Leaf | Kind::ShieldLeaf | Kind::Petal => (item.size.x.max(item.size.y) / 8.0).clamp(0.008, 0.02),
        Kind::Stem => 0.012,
        _ => 0.02,
    }
}

/// Whether an object has a chart: glass transmits, and fittings in the ceiling are seen only as emitters.
pub const fn charted(item: Object) -> bool {
    !matches!(item.kind, Kind::GlassPane | Kind::Downlight)
}

/// Texels this many wide make one patch, the unit bounced light is solved on.
pub fn patch_span(item: Object) -> u32 {
    (0.10 / spacing(item)).round().max(1.0) as u32
}

/// One cached surface sample.
#[derive(Clone, Copy)]
pub struct Entry {
    pub object: u32,
    /// Face index: axis * 2 + negative.
    pub face: u32,
    pub texel: UVec2,
    pub layer: u32,
    pub depth: f32,
    pub position: Vec3,
    pub normal: Vec3,
    pub albedo: Vec3,
}

pub struct Atlas {
    pub charts: Vec<Chart>,
    pub headers: Vec<u32>,
    pub entries: Vec<Entry>,
}

impl Atlas {
    /// Depths of every entry, as the GPU reads them.
    pub fn layers(&self) -> Vec<u32> {
        self.entries.iter().map(|entry| entry.depth.to_bits()).collect()
    }
}

fn distance(item: Object, local: Vec3) -> f32 {
    if matches!(item.kind, Kind::Box | Kind::Ceiling) {
        scene::box_sdf(local, item.size)
    } else {
        scene::render_furniture::<Distance>(item.kind, local, item.size).0
    }
}

const fn axis_vector(axis: u32) -> Vec3 {
    if axis == 0 {
        Vec3::X
    } else if axis == 1 {
        Vec3::Y
    } else {
        Vec3::Z
    }
}

pub(crate) const fn from_plane(uv: Vec2, depth: f32, axis: u32) -> Vec3 {
    if axis == 0 {
        vec3(depth, uv.x, uv.y)
    } else if axis == 1 {
        vec3(uv.x, depth, uv.y)
    } else {
        vec3(uv.x, uv.y, depth)
    }
}

/// Surfaces met along a line through the object toward `-direction`, that face `direction`.
fn peel(item: Object, axis: u32, negative: bool, uv: Vec2) -> Vec<(Vec3, Vec3)> {
    let sign = if negative { -1.0 } else { 1.0 };
    let extent = item.local_extent();
    let reach = if axis == 0 {
        extent.x
    } else if axis == 1 {
        extent.y
    } else {
        extent.z
    } + 0.01;
    let direction = -axis_vector(axis) * sign;
    let origin = from_plane(uv, reach * sign, axis);
    let length = reach * 2.0;
    let mut found = Vec::new();
    if matches!(item.kind, Kind::Box | Kind::Ceiling) {
        let point = from_plane(uv, item.size.dot(axis_vector(axis)) * 0.5 * sign, axis);
        found.push((point, axis_vector(axis) * sign));
        return found;
    }
    let mut start = 0.0;
    for _ in 0..8 {
        let hit = scene::trace::march(origin, direction, start, length, 0.0, |p| distance(item, p));
        if hit >= FAR {
            break;
        }
        let point = origin + direction * hit;
        let normal = scene::object_normal(item, point);
        let along = normal.dot(-direction);
        let (_, depth_component) = plane(normal.abs(), axis);
        if along > 0.0 && depth_component + 1.0e-4 >= normal.abs().max_element() {
            found.push((point, normal));
            if found.len() as u32 == MAX_LAYERS {
                break;
            }
        }
        // Passes through the solid to look for the next surface behind it.
        let mut t = hit + 0.002;
        for _ in 0..96 {
            let d = distance(item, origin + direction * t);
            if d > 0.0005 || t > length {
                break;
            }
            t += (-d).max(0.0015);
        }
        if t > length {
            break;
        }
        start = t;
    }
    found
}

/// Builds every chart. `grid` is the light grid, used to drop samples buried inside other objects.
pub fn build(objects: &[Object], light: (Grid, &[u32], &[u32])) -> Atlas {
    let mut charts = vec![Chart { base: u32::MAX, ..Chart::default() }; objects.len()];
    let mut slots = 0u32;
    for (index, &item) in objects.iter().enumerate() {
        if !charted(item) {
            continue;
        }
        let spacing = spacing(item);
        let extent = item.local_extent();
        let size = ((extent * 2.0) / spacing).ceil().max(Vec3::ONE).as_uvec3();
        let origin = -(size.as_vec3() * spacing) * 0.5 + spacing * 0.5;
        let chart = Chart { origin, spacing, size, base: slots };
        slots += chart.slots();
        charts[index] = chart;
    }
    // Faces are peeled in parallel, one (object, face) at a time.
    let jobs: Vec<(u32, u32)> = (0..objects.len() as u32)
        .filter(|&index| charts[index as usize].base != u32::MAX)
        .flat_map(|index| (0..6).map(move |face| (index, face)))
        .collect();
    let (space, cells, candidates) = light;
    let peeled: Vec<Vec<(u32, Vec<Entry>)>> = parallel::map(jobs.len(), |job| {
        let (index, face) = jobs[job];
        let item = objects[index as usize];
        let chart = charts[index as usize];
        let (axis, negative) = (face / 2, face % 2 == 1);
        let (offset, shape) = chart.face(axis, negative);
        let (origin, _) = plane(chart.origin, axis);
        let mut texels = Vec::new();
        for y in 0..shape.y {
            for x in 0..shape.x {
                let uv = origin + uvec2(x, y).as_vec2() * chart.spacing;
                let mut layers = Vec::new();
                for (layer, (local, normal)) in peel(item, axis, negative, uv).into_iter().enumerate() {
                    let mut world_normal = scene::rotate_z(normal, item.rotation);
                    let mut position = item.pos + scene::rotate_z(local, item.rotation);
                    // Pile is lit as the fuzzy surface it reads as: from the top of the pile, facing up, so loose
                    // fibres do not shadow their own samples.
                    if matches!(item.kind, Kind::Rug | Kind::BathMat) {
                        world_normal = Vec3::Z;
                        position.z = position.z.max(item.pos.z + item.local_extent().z);
                    }
                    // Cut wall tops and outer faces are drawn flat, never lit.
                    let cap = position.z >= WALL_HEIGHT - 0.001 && world_normal.z > 0.5 && item.kind == Kind::Box;
                    if cap || item.exterior.dot(world_normal) > 0.5 {
                        continue;
                    }
                    if buried(objects, space, cells, candidates, index, position + world_normal * 0.003) {
                        continue;
                    }
                    let albedo = scene::diffuse_albedo(item, local, normal, chart.spacing * 2.0);
                    layers.push(Entry {
                        object: index,
                        face,
                        texel: uvec2(x, y),
                        layer: layer as u32,
                        depth: plane(local, axis).1,
                        position,
                        normal: world_normal,
                        albedo,
                    });
                }
                if !layers.is_empty() {
                    texels.push((offset + x + shape.x * y, layers));
                }
            }
        }
        texels
    });
    let mut headers = vec![0u32; slots as usize];
    let mut entries = Vec::new();
    for texels in peeled {
        for (slot, layers) in texels {
            headers[slot as usize] = ((entries.len() as u32) << COUNT_BITS) | layers.len() as u32;
            entries.extend(layers);
        }
    }
    Atlas { charts, headers, entries }
}

/// Whether a point lies inside an object other than `owner`.
fn buried(objects: &[Object], space: Grid, cells: &[u32], candidates: &[u32], owner: u32, point: Vec3) -> bool {
    let Some(list) = grid::candidates_at(space, cells, candidates, point) else { return false };
    list.iter().any(|&id| {
        let item = objects[id as usize];
        id != owner
            && item.kind != Kind::GlassPane
            && !item.is_light()
            && distance(item, scene::unrotate_z(point - item.pos, item.rotation)) < -0.001
    })
}
