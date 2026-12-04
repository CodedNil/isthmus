//! A sampled signed distance field of the whole house, for cone-traced visibility.
//!
//! Every surface the lights and sky can be shadowed by is folded into one regular volume of distances. A ray marched
//! through it learns not only whether it is blocked but how near it passed to everything on the way, so a single ray
//! toward a light gives that light's soft shadow, umbra and penumbra, at any distance; wide cones for bounced light
//! read the same distances. Triangle ray tracers need many rays for what one march here gives.
//!
//! Near the surface a cone leaves, where contact shadows are decided and the volume is too coarse, distances are
//! exact, from the objects in the grid; walls and ceilings are exact everywhere, so thin slabs never leak.
use crate::{
    home::{Kind, Object},
    render::geometry::grid::{self, CELL, Grid, Shape},
    scene::{Distance, box_sdf, render_furniture, stem_radius, unrotate_z},
};
#[cfg(not(target_arch = "spirv"))]
use crate::{parallel, scene::lighting::source};
use isthmus::prelude::*;

/// Where the volume lies and how finely it is sampled.
#[derive(Clone, Copy, Default, ShaderData)]
pub struct Field {
    pub origin: Vec3,
    pub size: UVec3,
    /// Spacing between samples, in metres.
    pub spacing: f32,
}

/// Distances are stored as 16-bit integers of this many steps per metre, two to a word.
const STEPS_PER_METRE: f32 = 20_000.0;
/// Distances farther than this are clamped; nothing marches through empty space in steps any longer.
const REACH: f32 = 1.5;
/// How far cones read exact distances before switching to the volume.
const NEAR: f32 = 0.16;

/// The signed distance from `local`, in the object's frame, to an object that casts shadows.
pub fn object_distance(item: Object, local: Vec3) -> f32 {
    if matches!(item.kind, Kind::Box | Kind::Ceiling) {
        box_sdf(local, item.size)
    } else if matches!(item.kind, Kind::Leaf | Kind::ShieldLeaf) {
        // Leaves are traced as thin curved sheets; their bounds at paper thickness stand in.
        box_sdf(local, vec3(item.size.x, item.size.y, 0.004))
    } else if item.kind == Kind::Stem {
        let along = ((local + item.size * 0.5).dot(item.size) / item.size.length_squared().max_num(1.0e-12))
            .max_num(0.0)
            .min_num(1.0);
        (local + item.size * 0.5 - item.size * along).length() - stem_radius(item.size)
    } else {
        render_furniture::<Distance>(item.kind, local, item.size).0
    }
}

/// The distance stored for one sample.
fn stored(words: &[u32], index: u32) -> f32 {
    let word = words[(index >> 1) as usize];
    // The upper half is shifted down with its sign; the lower half is first shifted up to the sign bit.
    let half = if index & 1 == 0 { ((word << 16) as i32) >> 16 } else { (word as i32) >> 16 };
    half as f32 / STEPS_PER_METRE
}

/// The distance at a point, trilinearly interpolated.
pub fn sample(field: Field, words: &[u32], point: Vec3) -> f32 {
    let cell = ((point - field.origin) / field.spacing).max(Vec3::ZERO);
    let base = cell.floor().as_uvec3().min(field.size - UVec3::splat(2));
    let f = (cell - base.as_vec3()).clamp(Vec3::ZERO, Vec3::ONE);
    let (row, layer) = (field.size.x, field.size.x * field.size.y);
    let first = base.z * layer + base.y * row + base.x;
    let mut planes = [0.0f32; 2];
    let mut z = 0;
    while z < 2 {
        let at = first + z * layer;
        let near = stored(words, at) + (stored(words, at + 1) - stored(words, at)) * f.x;
        let far = stored(words, at + row) + (stored(words, at + row + 1) - stored(words, at + row)) * f.x;
        planes[z as usize] = near + (far - near) * f.y;
        z += 1;
    }
    planes[0] + (planes[1] - planes[0]) * f.z
}

/// The exact distance to shadow casters in the grid cell containing `point`.
///
/// Without `models`, this checks walls and ceilings and leaves other objects to the volume. With models, a cell holding nothing is
/// at least half a cell from anything, and distances are capped there, since a neighbouring cell's objects may be
/// nearer than this cell's.
pub fn exact(grid: Grid, cells: &[u32], candidates: &[u32], shapes: &[Shape], point: Vec3, models: bool) -> f32 {
    let unknown = if models { CELL * 0.5 } else { f32::MAX };
    let mut nearest = unknown;
    let cell = (point - grid.origin) / CELL;
    if cell.cmplt(Vec3::ZERO).any() || cell.cmpge(grid.size.as_vec3()).any() {
        return unknown;
    }
    let value = cells[grid.index(cell.as_uvec3())];
    if value & grid::EMPTY != 0 {
        return unknown;
    }
    let count = candidates[value as usize];
    let mut index = 0;
    while index < count {
        let shape = shapes[candidates[(value + 1 + index) as usize] as usize];
        index += 1;
        let architecture = matches!(shape.kind, Kind::Box | Kind::Ceiling);
        let casts = !matches!(shape.kind, Kind::GlassPane | Kind::Downlight | Kind::Lamp);
        if casts && (models || architecture) {
            nearest = nearest.min_num(object_distance(shape.object(), unrotate_z(point - shape.pos, shape.rotation)));
        }
    }
    nearest
}

/// How much of a disc of `radius`, centred `length` away along `direction`, `origin` sees.
///
/// The cone from the point to the disc is marched once, and wherever a surface comes within the cone's width there, it shades the share of
/// the cone it covers. An area light's full soft shadow, from one ray.
pub fn cone(
    field: Field,
    words: &[u32],
    grid: Grid,
    cells: &[u32],
    candidates: &[u32],
    shapes: &[Shape],
    origin: Vec3,
    direction: Vec3,
    length: f32,
    radius: f32,
) -> f32 {
    let mut t = 0.004;
    let mut open = 1.0f32;
    let mut steps = 0;
    while t < length - radius && steps < 256 {
        steps += 1;
        let point = origin + direction * t;
        let near = t < NEAR;
        // Far from everything the volume is accurate enough; exact distances are read only near surfaces.
        let coarse = sample(field, words, point);
        let d = if coarse > 0.06 {
            coarse
        } else if near {
            exact(grid, cells, candidates, shapes, point, true)
        } else {
            coarse.min_num(exact(grid, cells, candidates, shapes, point, false))
        };
        let width = (radius * t / length).max_num(0.001);
        open = open.min_num(((d + width) / (2.0 * width)).clamp_num(0.0, 1.0));
        if open <= 0.0 {
            return 0.0;
        }
        t += d.abs().max_num(width * 0.5).max_num(if near { 0.002 } else { field.spacing * 0.25 });
    }
    open * open * (3.0 - 2.0 * open)
}

/// The volume as built on the CPU: its extent and packed distances, ready to upload.
#[cfg(not(target_arch = "spirv"))]
pub struct Volume {
    pub field: Field,
    pub words: Vec<u32>,
}

#[cfg(not(target_arch = "spirv"))]
impl Volume {
    /// Samples the scene every `spacing` metres over the light grid's bounds. Objects are found through the grid,
    /// from the sample's own cell and its neighbours; empty space far from anything takes the search radius.
    pub fn build(objects: &[Object], light: (Grid, &[u32], &[u32]), spacing: f32) -> Self {
        let (grid, cells, candidates) = light;
        let extent = grid.size.as_vec3() * CELL;
        let size = (extent / spacing).ceil().as_uvec3() + UVec3::ONE;
        let origin = grid.origin;
        let reach = (spacing / CELL).ceil() as i32 + 1;
        let count = (size.x * size.y * size.z) as usize;
        let distances = parallel::map(count, |index| {
            let index = index as u32;
            let at = uvec3(index % size.x, (index / size.x) % size.y, index / (size.x * size.y));
            let point = origin + at.as_vec3() * spacing;
            let mut nearest = REACH;
            let mut seen: Vec<u32> = Vec::new();
            for dz in -reach..=reach {
                for dy in -reach..=reach {
                    for dx in -reach..=reach {
                        let probe = point + vec3(dx as f32, dy as f32, dz as f32) * CELL;
                        let Some(list) = grid::candidates_at(grid, cells, candidates, probe) else { continue };
                        for &id in list {
                            if seen.contains(&id) {
                                continue;
                            }
                            seen.push(id);
                            let item = objects[id as usize];
                            if item.kind == Kind::GlassPane || item.is_light() {
                                continue;
                            }
                            nearest = nearest.min(object_distance(item, unrotate_z(point - item.pos, item.rotation)));
                        }
                    }
                }
            }
            // Beyond the neighbourhood searched, nothing nearer is known than the search radius; in empty cells
            // the grid knows how many cells away the nearest occupied one is, a bound that reaches much further.
            let cell = ((point - grid.origin) / CELL).max(Vec3::ZERO).as_uvec3().min(grid.size - UVec3::ONE);
            let value = cells[grid.index(cell)];
            let empty = if value & grid::EMPTY != 0 { ((value & 255).max(1) - 1) as f32 * CELL } else { 0.0 };
            nearest.min((reach as f32 * CELL).max(empty))
        });
        let quantised = |distance: f32| (distance * STEPS_PER_METRE).round().clamp(-32_767.0, 32_767.0) as i16 as u16;
        let words = distances
            .chunks(2)
            .map(|pair| {
                let high = pair.get(1).copied().unwrap_or(REACH);
                u32::from(quantised(pair[0])) | (u32::from(quantised(high)) << 16)
            })
            .collect();
        Self { field: Field { origin, size, spacing }, words }
    }
}

/// Texels along each side of a light's wall map.
pub const WALL_MAP: u32 = 32;

/// The cube face and texel a direction falls in.
fn cube_texel(direction: Vec3) -> (u32, u32, u32) {
    let magnitude = direction.abs();
    let (axis, major, uv) = if magnitude.x >= magnitude.y && magnitude.x >= magnitude.z {
        (0, direction.x, vec2(direction.y, direction.z))
    } else if magnitude.y >= magnitude.z {
        (1, direction.y, vec2(direction.x, direction.z))
    } else {
        (2, direction.z, vec2(direction.x, direction.y))
    };
    let face = axis * 2 + u32::from(major < 0.0);
    let scaled = ((uv / major.abs() * 0.5 + 0.5) * WALL_MAP as f32).floor();
    let texel = scaled.clamp(Vec2::ZERO, Vec2::splat(WALL_MAP as f32 - 1.0)).as_uvec2();
    (face, texel.x, texel.y)
}

/// The direction through the centre of a wall map texel.
pub fn cube_direction(texel: u32) -> Vec3 {
    let face = texel / (WALL_MAP * WALL_MAP);
    let within = texel % (WALL_MAP * WALL_MAP);
    let uv = (vec2((within % WALL_MAP) as f32, (within / WALL_MAP) as f32) + 0.5) / WALL_MAP as f32 * 2.0 - 1.0;
    let sign = if face.is_multiple_of(2) { 1.0 } else { -1.0 };
    let direction = if face / 2 == 0 {
        vec3(sign, uv.x, uv.y)
    } else if face / 2 == 1 {
        vec3(uv.x, sign, uv.y)
    } else {
        vec3(uv.x, uv.y, sign)
    };
    direction.normalize()
}

/// Whether walls and ceilings certainly hide a light, centred at `source` with `radius`, from `position`.
///
/// Each light's map holds the distance to the nearest wall in every direction from its centre; the farthest of the 3×3
/// texels around the direction, plus the emitter's radius and a margin, must still fall short of the point.
pub fn walled(maps: &[u32], slot: u32, source: Vec3, radius: f32, position: Vec3) -> bool {
    let delta = position - source;
    let distance = delta.length();
    let (face, x, y) = cube_texel(delta / distance);
    if x == 0 || y == 0 || x + 1 >= WALL_MAP || y + 1 >= WALL_MAP {
        return false;
    }
    let base = (slot * 6 + face) * WALL_MAP * WALL_MAP;
    let mut farthest = 0.0f32;
    let mut dy = 0;
    while dy < 3 {
        let mut dx = 0;
        while dx < 3 {
            let index = base + (y + dy - 1) * WALL_MAP + x + dx - 1;
            farthest = farthest.max_num(f32::from_bits(maps[index as usize]));
            dx += 1;
        }
        dy += 1;
    }
    distance > farthest + radius + 0.05
}

/// Each fixture's wall map, in the order of `fixtures`, as distances' bits.
#[cfg(not(target_arch = "spirv"))]
pub fn wall_maps(objects: &[Object], light: (Grid, &[u32], &[u32]), fixtures: &[u32]) -> Vec<u32> {
    let (grid, cells, candidates) = light;
    let shapes: Vec<Shape> = objects.iter().map(|&item| Shape::of(item)).collect();
    let texels = 6 * WALL_MAP * WALL_MAP;
    parallel::map(fixtures.len() * texels as usize, |index| {
        let (slot, texel) = (index / texels as usize, index as u32 % texels);
        let source = source(objects[fixtures[slot] as usize]);
        let hit = grid::cast::<false, false>(
            grid,
            cells,
            candidates,
            &shapes,
            grid::Query::Shadow,
            source,
            cube_direction(texel),
            0.0,
            1000.0,
        );
        hit.0.min(1000.0).to_bits()
    })
}
