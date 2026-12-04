//! The precomputed part of the lighting.
//!
//! Patches and the paths light takes between them, each fixture group's soft direct light, and the multi-bounce
//! response to each group, to the sky and to sunlit ground outside.
use crate::{
    home::{Kind, Object},
    lighting::{
        COUNT_BITS, Chart, MAX_LAYERS,
        atlas::{Atlas, Entry, patch_span},
        encode_direction,
    },
    parallel,
    render::{
        geometry::grid::{self, Grid, Query, Shape},
        light::photometry::LIGHT_RANGE,
    },
    scene::{FAR, lighting, rotate_z},
};
use core::{
    array::from_fn,
    f32::consts::{PI, TAU},
};
use isthmus::glam::{UVec2, Vec2, Vec3, vec2, vec3};
use std::collections::HashMap;

/// Paths per patch; their hits are fixed, so bouncing light needs no rays.
pub const PATHS: usize = 64;
/// A path that leaves the house upward, through a window.
pub const SKY: u32 = u32::MAX - 1;
/// A path that leaves the house downward, to the ground outside.
pub const GROUND: u32 = u32::MAX - 2;
/// A path that ends somewhere without a cached sample.
pub const LOST: u32 = u32::MAX;
/// Sky radiance per unit of `Sun::sky`; it integrates to 0.85π on an open horizontal receiver.
pub const SKY_RADIANCE: f32 = 0.85;
/// Diffuse reflectance of the ground outside.
pub const GROUND_ALBEDO: f32 = 0.2;

/// The ray grids every bake and runtime query uses.
#[derive(Clone, Copy)]
pub struct Space<'grid> {
    pub objects: &'grid [Object],
    pub shapes: &'grid [Shape],
    pub grid: Grid,
    pub cells: &'grid [u32],
    pub candidates: &'grid [u32],
}

impl Space<'_> {
    pub fn cast(self, origin: Vec3, direction: Vec3, limit: f32) -> (f32, u32) {
        grid::cast::<false, true>(
            self.grid,
            self.cells,
            self.candidates,
            self.shapes,
            Query::Shadow,
            origin,
            direction,
            0.0,
            limit,
        )
    }

    /// How far along a ray the nearest wall, floor or other analytic surface is, without marching any model.
    pub fn cast_walls(self, origin: Vec3, direction: Vec3, limit: f32) -> f32 {
        grid::cast::<false, false>(
            self.grid,
            self.cells,
            self.candidates,
            self.shapes,
            Query::Shadow,
            origin,
            direction,
            0.0,
            limit,
        )
        .0
    }

    pub fn blocked(self, origin: Vec3, direction: Vec3, limit: f32) -> bool {
        grid::cast::<true, true>(
            self.grid,
            self.cells,
            self.candidates,
            self.shapes,
            Query::Shadow,
            origin,
            direction,
            0.0,
            limit,
        )
        .0 < FAR
    }
}

/// A small deterministic generator, so bakes are reproducible.
pub struct Random(u32);

impl Random {
    pub const fn new(seed: u32) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9) | 1)
    }

    pub fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / 16_777_216.0
    }
}

/// A cosine-weighted direction about `normal` from a stratified pair.
pub fn cosine(normal: Vec3, sample: Vec2) -> Vec3 {
    let tangent = if normal.z.abs() < 0.9 { normal.cross(Vec3::Z) } else { normal.cross(Vec3::X) }.normalize();
    let bitangent = normal.cross(tangent);
    let radius = sample.x.sqrt();
    let angle = sample.y * TAU;
    (tangent * (radius * angle.cos()) + bitangent * (radius * angle.sin()) + normal * (1.0 - sample.x).sqrt())
        .normalize()
}

/// Stratified sample `index` of `count`, jittered.
pub fn stratum(index: usize, count: usize, random: &mut Random) -> Vec2 {
    let side = (count as f32).sqrt().ceil() as usize;
    vec2(((index % side) as f32 + random.unit()) / side as f32, ((index / side) as f32 + random.unit()) / side as f32)
}

/// Patches: groups of neighbouring entries on one face layer, the unit bounced light is solved on.
pub struct Patches {
    pub of_entry: Vec<u32>,
    pub albedo: Vec<Vec3>,
    /// Entries in each patch.
    pub counts: Vec<u32>,
    /// Mean depth of each patch along its face's axis.
    pub depth: Vec<f32>,
    /// The patches around each one on the same face layer, row by row from (-1, -1); `u32::MAX` where none.
    pub neighbours: Vec<[u32; 8]>,
}

pub fn patches(atlas: &Atlas, objects: &[Object]) -> Patches {
    let key = |entry: &Entry, cell: UVec2| (entry.object, entry.face, cell.x, cell.y, entry.layer);
    let mut index: HashMap<(u32, u32, u32, u32, u32), u32> = HashMap::new();
    let mut of_entry = Vec::with_capacity(atlas.entries.len());
    let mut first = Vec::new();
    let mut albedo: Vec<Vec3> = Vec::new();
    let mut depth: Vec<f32> = Vec::new();
    let mut counts: Vec<u32> = Vec::new();
    for entry in &atlas.entries {
        let span = patch_span(objects[entry.object as usize]);
        let id = *index.entry(key(entry, entry.texel / span)).or_insert_with(|| {
            first.push((*entry, entry.texel / span));
            albedo.push(Vec3::ZERO);
            depth.push(0.0);
            counts.push(0);
            counts.len() as u32 - 1
        });
        albedo[id as usize] += entry.albedo;
        depth[id as usize] += entry.depth;
        counts[id as usize] += 1;
        of_entry.push(id);
    }
    for ((albedo, depth), &count) in albedo.iter_mut().zip(&mut depth).zip(&counts) {
        *albedo /= count as f32;
        *depth /= count as f32;
    }
    let neighbours = first
        .iter()
        .map(|(entry, cell)| {
            let mut around = [u32::MAX; 8];
            let mut slot = 0;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let (x, y) = (cell.x as i32 + dx, cell.y as i32 + dy);
                    if x >= 0 && y >= 0 {
                        around[slot] =
                            index.get(&key(entry, UVec2::new(x as u32, y as u32))).copied().unwrap_or(u32::MAX);
                    }
                    slot += 1;
                }
            }
            around
        })
        .collect();
    Patches { of_entry, albedo, counts, depth, neighbours }
}

/// Where every entry sits: its object, face, texel and layer, recovered from the chart headers.
pub fn placements(charts: &[Chart], headers: &[u32]) -> Vec<(u32, u32, UVec2, u32)> {
    let mut placed = Vec::new();
    for (object, chart) in charts.iter().enumerate() {
        if chart.base == u32::MAX {
            continue;
        }
        for face in 0..6 {
            let (offset, shape) = chart.face(face / 2, face % 2 == 1);
            for y in 0..shape.y {
                for x in 0..shape.x {
                    let header = headers[(offset + x + shape.x * y) as usize];
                    let start = (header >> COUNT_BITS) as usize;
                    for layer in 0..header & MAX_LAYERS {
                        if placed.len() <= start + layer as usize {
                            placed.resize(start + layer as usize + 1, (0, 0, UVec2::ZERO, 0));
                        }
                        placed[start + layer as usize] = (object as u32, face, UVec2::new(x, y), layer);
                    }
                }
            }
        }
    }
    placed
}

/// The patches each entry blends its bounced light from, with bilinear weights over the patch grid.
pub fn taps(
    objects: &[Object],
    charts: &[Chart],
    placed: &[(u32, u32, UVec2, u32)],
    depths: &[f32],
    patch_of: &[u32],
    patch_depth: &[f32],
    neighbours: &[[u32; 8]],
) -> Vec<[(u32, f32); 4]> {
    parallel::map(placed.len(), |entry| {
        let (object, _, texel, _) = placed[entry];
        let span = patch_span(objects[object as usize]);
        let spacing = charts[object as usize].spacing;
        let own = patch_of[entry];
        let own_cell = (texel / span).as_ivec2();
        let cell = (texel.as_vec2() + 0.5) / span as f32 - 0.5;
        let base = cell.floor();
        let fraction = cell - base;
        let mut taps = [(u32::MAX, 0.0); 4];
        let mut total = 0.0;
        for (corner, tap) in taps.iter_mut().enumerate() {
            let step = vec2((corner & 1) as f32, (corner >> 1) as f32);
            let offset = (base + step).as_ivec2() - own_cell;
            let patch = if offset.x == 0 && offset.y == 0 {
                own
            } else {
                let slot = ((offset.y + 1) * 3 + offset.x + 1) as usize;
                neighbours[own as usize][if slot > 4 { slot - 1 } else { slot }]
            };
            // A patch across a step in depth belongs to another surface.
            if patch == u32::MAX
                || (patch_depth[patch as usize] - depths[entry]).abs() > spacing * span as f32 * 1.5 + 0.01
            {
                continue;
            }
            let w = (Vec2::ONE - (step - fraction).abs()).element_product();
            *tap = (patch, w);
            total += w;
        }
        if total < 1.0e-4 {
            return [(own, 1.0), (u32::MAX, 0.0), (u32::MAX, 0.0), (u32::MAX, 0.0)];
        }
        taps.map(|(patch, w)| (patch, w / total))
    })
}

/// For each patch, where its paths end: another patch, or the sky, the ground or nowhere.
pub fn paths(atlas: &Atlas, patches: &Patches, space: Space<'_>) -> Vec<u32> {
    let mut members: Vec<Vec<u32>> = vec![Vec::new(); patches.counts.len()];
    for (entry, &patch) in patches.of_entry.iter().enumerate() {
        members[patch as usize].push(entry as u32);
    }
    let groups = parallel::map(patches.counts.len(), |patch| {
        let members = &members[patch];
        let mut random = Random::new(patch as u32 + 1);
        let mut links = [LOST; PATHS];
        for (path, link) in links.iter_mut().enumerate() {
            let member = members[path % members.len()];
            let entry = &atlas.entries[member as usize];
            let direction = cosine(entry.normal, stratum(path, PATHS, &mut random));
            let origin = entry.position + entry.normal * 0.003;
            let (distance, object) = space.cast(origin, direction, FAR);
            *link = if distance >= FAR {
                if direction.z >= 0.0 { SKY } else { GROUND }
            } else {
                super::find(
                    &atlas.charts,
                    &atlas.headers,
                    |e| atlas.entries[e].depth,
                    space.objects,
                    object,
                    origin + direction * distance,
                )
                // A hit on a surface facing away means the path began inside a neighbour; it is dropped, as
                // is a hit with no cached surface, so neither darkens the patch.
                .filter(|&entry| atlas.entries[entry as usize].normal.dot(direction) <= 0.0)
                .map_or(LOST, |entry| patches.of_entry[entry as usize])
            };
        }
        links
    });
    groups.into_iter().flatten().collect()
}

/// Unoccluded fraction of short cosine rays: contact shadow finer than a patch.
pub fn occlusion(atlas: &Atlas, space: Space<'_>) -> Vec<f32> {
    const RAYS: usize = 16;
    const REACH: f32 = 0.30;
    parallel::map(atlas.entries.len(), |slot| {
        let entry = &atlas.entries[slot];
        let mut random = Random::new(slot as u32 ^ 0x5bd1_e995);
        let origin = entry.position + entry.normal * 0.003;
        let open = (0..RAYS)
            .filter(|&ray| !space.blocked(origin, cosine(entry.normal, stratum(ray, RAYS, &mut random)), REACH))
            .count();
        open as f32 / RAYS as f32
    })
}

/// Direct irradiance from one unit-brightness white fixture, with its emitter's soft shadow.
pub fn fixture_light(
    space: Space<'_>,
    light: Object,
    walls: &Walls,
    position: Vec3,
    normal: Vec3,
    random: &mut Random,
) -> (f32, Vec3) {
    let light = Object { emission: 1.0, emission_color: Vec3::ONE, ..light };
    let (direction, radiance, distance) = lighting::incident(light, position, Vec2::ZERO);
    let cosine = normal.dot(direction);
    if radiance.x <= 0.0 || cosine <= 0.0 || distance >= LIGHT_RANGE {
        return (0.0, direction);
    }
    let source = lighting::source(light);
    let radius = lighting::radius(light);
    let origin = position + normal * 0.002;
    let sample = |index: usize, count: usize, random: &mut Random| {
        let s = stratum(index, count, random);
        let offset = vec2(s.x.sqrt() * (s.y * TAU).cos(), s.x.sqrt() * (s.y * TAU).sin()) * radius;
        let target = source + vec3(offset.x, offset.y, 0.0);
        let delta = target - origin;
        let length = delta.length();
        u32::from(!space.blocked(origin, delta / length, length - 0.004))
    };
    if walls.hide(origin) {
        return (0.0, direction);
    }
    // Four rays settle most samples; a split result is refined to sixteen for the penumbra.
    let first: u32 = (0..4).map(|index| sample(index, 4, random)).sum();
    let visibility = if first == 0 || first == 4 {
        first as f32 / 4.0
    } else {
        (first + (0..12).map(|index| sample(index, 12, random)).sum::<u32>()) as f32 / 16.0
    };
    (radiance.x * cosine * visibility, direction)
}

/// One group's direct light: (entry, irradiance, direction) for every entry it reaches.
pub fn group_light(atlas: &Atlas, space: Space<'_>, fixtures: &[u32]) -> Vec<(u32, f32, u32)> {
    let walls: Vec<Walls> =
        fixtures.iter().map(|&fixture| Walls::new(space, space.objects[fixture as usize])).collect();
    let lit = parallel::map(atlas.entries.len(), |slot| {
        let entry = &atlas.entries[slot];
        let mut random = Random::new(slot as u32 * 7 + fixtures[0]);
        let mut total = 0.0;
        let mut direction = Vec3::ZERO;
        for (&fixture, walls) in fixtures.iter().zip(&walls) {
            let light = space.objects[fixture as usize];
            if light.pos.distance(entry.position) >= LIGHT_RANGE {
                continue;
            }
            let (value, toward) = fixture_light(space, light, walls, entry.position, entry.normal, &mut random);
            total += value;
            direction += toward * value;
        }
        (total > 1.0e-5).then(|| (slot as u32, total, encode_direction(direction.normalize_or(entry.normal))))
    });
    lit.into_iter().flatten().collect()
}

/// Solves bounced light: irradiance arriving at each patch from other patches, given the irradiance `direct`
/// already arriving and the radiance of the sky and ground. Returns only the bounced part.
pub fn bounce(patches: &Patches, links: &[u32], direct: &[Vec3], sky: Vec3, ground: Vec3, rounds: usize) -> Vec<Vec3> {
    bounce_with(&patches.albedo, links, direct, sky, ground, rounds)
}

/// [`bounce`], given each patch's albedo.
pub fn bounce_with(
    albedo: &[Vec3],
    links: &[u32],
    direct: &[Vec3],
    sky: Vec3,
    ground: Vec3,
    rounds: usize,
) -> Vec<Vec3> {
    let mut indirect = vec![Vec3::ZERO; direct.len()];
    for _ in 0..rounds {
        indirect = parallel::map(direct.len(), |patch| {
            let (mut sum, mut valid) = (Vec3::ZERO, 0u32);
            for &link in &links[patch * PATHS..(patch + 1) * PATHS] {
                valid += u32::from(link != LOST);
                sum += match link {
                    SKY => sky * PI,
                    GROUND => ground * PI,
                    LOST => Vec3::ZERO,
                    other => albedo[other as usize] * (direct[other as usize] + indirect[other as usize]),
                };
            }
            // Lost paths are not darkness: the patch's light is the mean over the paths that are valid.
            if valid == 0 { Vec3::ZERO } else { sum / valid as f32 }
        });
    }
    indirect
}

/// Patch averages of per-entry irradiance.
pub fn patch_average(patches: &Patches, values: &[(u32, f32)]) -> Vec<Vec3> {
    let mut sums = vec![0.0f32; patches.counts.len()];
    for &(entry, value) in values {
        sums[patches.of_entry[entry as usize] as usize] += value;
    }
    sums.iter().zip(&patches.counts).map(|(&sum, &count)| Vec3::splat(sum / count as f32)).collect()
}

/// A 3×3 filter over each face layer of the atlas, which never mixes surfaces at different depths.
pub fn smooth_entries(
    values: &[f32],
    charts: &[Chart],
    headers: &[u32],
    placed: &[(u32, u32, UVec2, u32)],
    depths: &[f32],
) -> Vec<f32> {
    parallel::map(values.len(), |entry| {
        let (object, face, texel, _) = placed[entry];
        let chart = charts[object as usize];
        let (offset, shape) = chart.face(face / 2, face % 2 == 1);
        let tolerance = chart.spacing * 1.5 + 0.004;
        let mut sum = values[entry] * 4.0;
        let mut weight = 4.0;
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                let (x, y) = (texel.x as i32 + dx, texel.y as i32 + dy);
                if (dx == 0 && dy == 0) || x < 0 || y < 0 || x >= shape.x as i32 || y >= shape.y as i32 {
                    continue;
                }
                let header = headers[(offset + x as u32 + shape.x * y as u32) as usize];
                let start = header >> COUNT_BITS;
                for other in start..start + (header & MAX_LAYERS) {
                    if (depths[other as usize] - depths[entry]).abs() < tolerance {
                        let w = if dx == 0 || dy == 0 { 2.0 } else { 1.0 };
                        sum += values[other as usize] * w;
                        weight += w;
                        break;
                    }
                }
            }
        }
        sum / weight
    })
}

/// A 3×3 filter over the patch grid of each face layer, for bounced light, which is smooth.
pub fn smooth_patches(values: &[Vec3], neighbours: &[[u32; 8]], depth: &[f32]) -> Vec<Vec3> {
    parallel::map(values.len(), |patch| {
        let mut sum = values[patch] * 4.0;
        let mut weight = 4.0;
        for (slot, &other) in neighbours[patch].iter().enumerate() {
            if other != u32::MAX && (depth[other as usize] - depth[patch]).abs() < 0.15 {
                let w = if matches!(slot, 1 | 3 | 4 | 6) { 2.0 } else { 1.0 };
                sum += values[other as usize] * w;
                weight += w;
            }
        }
        sum / weight
    })
}

/// Sky and ground light arriving at each patch straight through the windows.
///
/// Per unit radiance of each: the sky above the horizon and the ground below it. Sampling the window openings
/// directly, as area lights, makes this smooth where paths would rarely find a window.
pub fn portals(atlas: &Atlas, patches: &Patches, space: Space<'_>) -> (Vec<f32>, Vec<f32>) {
    const SAMPLES: usize = 32;
    let windows: Vec<Object> = space.objects.iter().copied().filter(|item| item.kind == Kind::Window).collect();
    let mut sums = vec![(Vec3::ZERO, Vec3::ZERO); patches.counts.len()];
    for (entry, &patch) in patches.of_entry.iter().enumerate() {
        sums[patch as usize].0 += atlas.entries[entry].position;
        sums[patch as usize].1 += atlas.entries[entry].normal;
    }
    let light = parallel::map(patches.counts.len(), |patch| {
        let position = sums[patch].0 / patches.counts[patch] as f32;
        let normal = sums[patch].1.normalize_or(Vec3::Z);
        let origin = position + normal * 0.004;
        let mut random = Random::new(patch as u32 ^ 0x2545_f491);
        let (mut sky, mut ground) = (0.0, 0.0);
        for window in &windows {
            let outward = window.exterior.normalize_or(Vec3::Y);
            let toward = window.pos - origin;
            if toward.dot(outward) <= 0.0 || toward.length() > 12.0 || normal.dot(toward) <= -0.3 * toward.length() {
                continue;
            }
            let area = window.size.x * window.size.z;
            for sample in 0..SAMPLES {
                let s = stratum(sample, SAMPLES, &mut random);
                let local = vec3((s.x - 0.5) * window.size.x, window.size.y * 0.5 + 0.01, (s.y - 0.5) * window.size.z);
                let point = window.pos + rotate_z(local, window.rotation);
                let delta = point - origin;
                let distance = delta.length();
                let direction = delta / distance;
                let cosine = normal.dot(direction);
                let through = direction.dot(outward);
                if cosine <= 0.0 || through <= 0.0 || space.blocked(origin, direction, distance) {
                    continue;
                }
                let weight = cosine * through * area / (distance * distance * SAMPLES as f32);
                if direction.z >= 0.0 {
                    sky += weight;
                } else {
                    ground += weight;
                }
            }
        }
        (sky, ground)
    });
    light.into_iter().unzip()
}

/// Texels along each side of a [`Walls`] cube face.
const WALL_RESOLUTION: usize = 96;

/// Depth maps of the architecture around an emitter.
///
/// How far architecture stands from five points on an emitter (its centre and four rim points) in every
/// direction: cube maps of wall and floor depth, so whether a surface is walled off from a fixture is a lookup
/// rather than five rays per surface sample.
pub struct Walls {
    points: [Vec3; 5],
    depth: Vec<f32>,
}

impl Walls {
    pub fn new(space: Space<'_>, light: Object) -> Self {
        let source = lighting::source(light);
        let radius = lighting::radius(light);
        let points = from_fn(|index| {
            if index == 4 {
                source
            } else {
                source + (vec2((index & 1) as f32 * 2.0 - 1.0, (index >> 1) as f32 * 2.0 - 1.0) * radius).extend(0.0)
            }
        });
        let texels = 6 * WALL_RESOLUTION * WALL_RESOLUTION;
        let depth = parallel::map(5 * texels, |slot| {
            let (point, texel) = (slot / texels, slot % texels);
            let direction = cube_direction(texel);
            space.cast_walls(points[point], direction, LIGHT_RANGE)
        });
        Self { points, depth }
    }

    /// Whether architecture certainly hides every one of the emitter's five points from `position`. Each map is
    /// read at the 3×3 texels around the direction, taking the farthest wall, so only clear cases count.
    pub fn hide(&self, position: Vec3) -> bool {
        const MARGIN: f32 = 0.03;
        let texels = 6 * WALL_RESOLUTION * WALL_RESOLUTION;
        self.points.iter().enumerate().all(|(point, &origin)| {
            let delta = position - origin;
            let distance = delta.length();
            let (face, x, y) = cube_texel(delta / distance);
            let mut farthest = 0.0f32;
            for dy in -1..=1i32 {
                for dx in -1..=1i32 {
                    let (tx, ty) = (x as i32 + dx, y as i32 + dy);
                    // Texels past the face edge are left to the neighbours that are inside it, conservatively.
                    if tx < 0 || ty < 0 || tx >= WALL_RESOLUTION as i32 || ty >= WALL_RESOLUTION as i32 {
                        return false;
                    }
                    let index = face * WALL_RESOLUTION * WALL_RESOLUTION + ty as usize * WALL_RESOLUTION + tx as usize;
                    farthest = farthest.max(self.depth[point * texels + index]);
                }
            }
            distance > farthest + MARGIN
        })
    }
}

/// The direction through the centre of a cube map texel.
fn cube_direction(texel: usize) -> Vec3 {
    let face = texel / (WALL_RESOLUTION * WALL_RESOLUTION);
    let within = texel % (WALL_RESOLUTION * WALL_RESOLUTION);
    let uv = (vec2((within % WALL_RESOLUTION) as f32, (within / WALL_RESOLUTION) as f32) + 0.5)
        / WALL_RESOLUTION as f32
        * 2.0
        - 1.0;
    let sign = if face.is_multiple_of(2) { 1.0 } else { -1.0 };
    match face / 2 {
        0 => vec3(sign, uv.x, uv.y),
        1 => vec3(uv.x, sign, uv.y),
        _ => vec3(uv.x, uv.y, sign),
    }
    .normalize()
}

/// The cube face and texel a direction falls in.
fn cube_texel(direction: Vec3) -> (usize, usize, usize) {
    let magnitude = direction.abs();
    let (axis, major, uv) = if magnitude.x >= magnitude.y && magnitude.x >= magnitude.z {
        (0, direction.x, vec2(direction.y, direction.z))
    } else if magnitude.y >= magnitude.z {
        (1, direction.y, vec2(direction.x, direction.z))
    } else {
        (2, direction.z, vec2(direction.x, direction.y))
    };
    let face = axis * 2 + usize::from(major < 0.0);
    let scaled = ((uv / major.abs() * 0.5 + 0.5) * WALL_RESOLUTION as f32).floor();
    let texel = scaled.clamp(Vec2::ZERO, Vec2::splat(WALL_RESOLUTION as f32 - 1.0)).as_uvec2();
    (face, texel.x as usize, texel.y as usize)
}
#[cfg(test)]
mod tests {
    use crate::lighting::bake::*;

    #[test]
    fn cosine_directions_stay_in_the_hemisphere_and_average_to_the_normal() {
        let mut random = Random::new(3);
        for normal in [Vec3::Z, Vec3::X, vec3(0.3, -0.5, 0.8).normalize()] {
            let mut mean = Vec3::ZERO;
            for index in 0..256 {
                let direction = cosine(normal, stratum(index, 256, &mut random));
                assert!(direction.dot(normal) >= -1.0e-5);
                mean += direction;
            }
            assert!((mean / 256.0).normalize().dot(normal) > 0.99);
        }
    }
}
