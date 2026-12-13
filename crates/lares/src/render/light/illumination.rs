//! Diffuse lighting through the extruded floor plan.
use super::{
    rays::{rounded_span, slab, slabs, span_intersection},
    shadows::{Lights, probe_visibility},
};
use crate::render::{WALL_HEIGHT, surface};
use core::f32::consts::{SQRT_2, TAU};
use isthmus_2d::prelude::*;

// Diffuse lighting varies more slowly than the geometry, which has its own render resolution.
pub const TEXEL: f32 = if cfg!(feature = "android") { 0.12 } else { 0.085 };
pub const TILE: f32 = 0.24;
const RAY_BIAS: f32 = 0.003;
const PATHS: u32 = if cfg!(feature = "android") { 6 } else { 24 };
pub const CONTACT_REACH: f32 = 0.34;
const RAY_RANGE: f32 = 4.5;
/// A diagonal ray crosses a tile edge on each axis.
const MAX_STEPS: u32 = (RAY_RANGE / TILE * SQRT_2) as u32 + 2;

#[derive(Clone, Copy, ShaderData)]
pub struct Map {
    pub origin: Vec2,
    pub size: Vec2,
    pub tiles: UVec2,
    pub probes: UVec2,
}

impl Map {
    pub fn uv(self, point: Vec2) -> Vec2 {
        (point - self.origin) / self.size
    }

    pub fn tile(self, point: Vec2) -> u32 {
        self.tile_at((point - self.origin) / TILE)
    }

    fn tile_at(self, offset: Vec2) -> u32 {
        if offset.min_element() < 0.0 || offset.x >= self.tiles.x as f32 || offset.y >= self.tiles.y as f32 {
            u32::MAX
        } else {
            let tile = offset.as_uvec2();
            tile.y * self.tiles.x + tile.x
        }
    }

    fn probe_height(self, heights: &Image, point: Vec2) -> f32 {
        let cell = ((point - self.origin) / TEXEL).floor().as_ivec2();
        if cell.cmpge(IVec2::ZERO).all() && cell.cmplt(self.probes.as_ivec2()).all() {
            heights.texel(cell).x
        } else {
            0.0
        }
    }
}

// GPU builds select the last alias as the shader extractor walks this module.
#[cfg(not(target_arch = "spirv"))]
pub type Slice<'data, T> = &'data [T];
#[cfg(target_arch = "spirv")]
pub type Slice<'data, T> = isthmus::__private::ShaderSlice<'data, T>;

#[expect(clippy::missing_const_for_fn, reason = "shader slice loads are runtime operations")]
pub fn load<T: ShaderData>(slice: Slice<'_, T>, index: usize) -> T {
    #[cfg(not(target_arch = "spirv"))]
    {
        slice[index]
    }
    #[cfg(target_arch = "spirv")]
    {
        slice.load(index)
    }
}

/// The packed tile ranges and item index shared by floor, mark and blocker queries.
#[derive(Clone, Copy)]
pub struct Grid<'data, T: ShaderData> {
    pub items: Slice<'data, T>,
    tiles: Slice<'data, u32>,
}

impl<'data, T: ShaderData> Grid<'data, T> {
    pub const fn new(items: Slice<'data, T>, tiles: Slice<'data, u32>) -> Self {
        Self { items, tiles }
    }

    pub fn index(self, slot: u32) -> u32 {
        load(self.tiles, slot as usize)
    }

    pub fn get(self, index: u32) -> T {
        load(self.items, index as usize)
    }

    pub fn item(self, slot: u32) -> T {
        self.get(self.index(slot))
    }

    const fn len(self) -> usize {
        self.items.len()
    }

    pub fn range(self, tile: u32) -> UVec2 {
        if tile == u32::MAX {
            UVec2::ZERO
        } else {
            let header = tile as usize * 2;
            uvec2(load(self.tiles, header), load(self.tiles, header + 1))
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, ShaderData)]
pub struct Source {
    pub center: Vec2,
    /// Exterior normal for window apertures; zero for electric fixtures.
    pub outward: Vec2,
    pub half_width: f32,
    pub height: f32,
    pub half_height: f32,
    pub radius: f32,
    /// Cosine exponent of the downward beam.
    pub beam_exponent: f32,
    /// Target output for cached diffuse transport.
    pub color: Vec3,
    /// The fixture's animated output for direct lighting.
    pub direct_color: Vec3,
}

#[derive(Clone, Copy, ShaderData)]
pub struct Blocker {
    pub quad: Quad,
    pub heights: Vec2,
    pub radius: f32,
    pub albedo: Vec3,
    pub moving: bool,
}

pub fn reflectance(color: Vec3) -> Vec3 {
    color.lerp(color.sqrt(), 0.45)
}

pub fn intersect<const ANY_HIT: bool>(blocker: Blocker, start: Vec3, ray: Vec3) -> (f32, Vec3) {
    let q = blocker.quad;
    let point = q.local(start.truncate());
    let xy = vec2(ray.truncate().dot(q.axis), ray.truncate().dot(q.axis.perp()));
    let half = q.size * 0.5;
    let radius = blocker.radius;
    let core = half - radius;
    let (x, y) = slabs(point, xy, half);
    let z = slab(start.z, ray.z, blocker.heights.x, blocker.heights.y);
    let mut span = span_intersection(x, y);
    if span.x.max(z.x) >= span.y.min(z.y) {
        return (f32::MAX, Vec3::ZERO);
    }
    if radius > 0.0 {
        let speed = xy.length();
        if speed > 0.000_001 {
            span = rounded_span(point, -xy / speed, core, radius) / speed;
        } else if (point.abs() - core).max(Vec2::ZERO).length_squared() > radius * radius {
            return (f32::MAX, Vec3::ZERO);
        }
    }
    let enter = span.x.max(z.x);
    if enter < 0.0 || enter >= span.y.min(z.y) {
        return (f32::MAX, Vec3::ZERO);
    }
    let normal = if ANY_HIT {
        Vec3::ZERO
    } else if z.x >= span.x {
        Vec3::Z * -ray.z.signum()
    } else {
        let hit = point + xy * enter;
        let corner = if radius > 0.0 {
            hit - hit.clamp(-core, core)
        } else if x.x > y.x {
            vec2(-xy.x.signum(), 0.0)
        } else {
            vec2(0.0, -xy.y.signum())
        };
        (q.axis * corner.x + q.axis.perp() * corner.y).normalize_or_zero().extend(0.0)
    };
    (enter, normal)
}

/// Traverse tiles in ray order and stop as soon as the closest prism is resolved.
fn trace<const ANY_HIT: bool, const STATIC: bool>(
    map: Map,
    grid: Grid<'_, Blocker>,
    start: Vec3,
    ray: Vec3,
    limit: f32,
) -> (f32, Vec3, Vec3) {
    let mut best = limit;
    let mut normal = Vec3::ZERO;
    let mut albedo = Vec3::ZERO;
    let xy = ray.truncate();
    let step = Vec2::select(xy.cmpgt(Vec2::ZERO), Vec2::ONE, Vec2::ZERO);
    let travels = xy.abs().cmpgt(Vec2::splat(0.000_001));
    let inverse = Vec2::select(travels, xy, Vec2::splat(0.000_001)).recip();
    let mut travel = 0.0;
    for _ in 0..MAX_STEPS {
        let point = start.truncate() + xy * (travel + 0.000_2);
        let cell = ((point - map.origin) / TILE).floor();
        let tile = map.tile_at(cell);
        let range = grid.range(tile);
        for index in range.x..range.y {
            let blocker = grid.item(index);
            if STATIC && blocker.moving {
                continue;
            }
            let end = start.z + ray.z * best;
            if blocker.heights.x > start.z.max(end) || blocker.heights.y < start.z.min(end) {
                continue;
            }
            let (distance, facing) = intersect::<ANY_HIT>(blocker, start, ray);
            if distance < best {
                if ANY_HIT {
                    return (distance, facing, blocker.albedo);
                }
                best = distance;
                normal = facing;
                albedo = blocker.albedo;
            }
        }
        let edge = map.origin + (cell + step) * TILE;
        let crossing = (edge - start.truncate()) * inverse;
        let next = Vec2::select(travels, crossing, Vec2::splat(f32::MAX)).min_element();
        if next >= best {
            break;
        }
        travel = next;
    }
    (best, normal, albedo)
}

pub fn footprint_distance(blocker: Blocker, point: Vec2) -> f32 {
    let edge = blocker.quad.local(point).abs() - blocker.quad.size * 0.5 + blocker.radius;
    edge.max(Vec2::ZERO).length() + edge.max_element().min(0.0) - blocker.radius
}

fn probe_height(map: Map, grid: Grid<'_, Blocker>, point: Vec2) -> f32 {
    let range = grid.range(map.tile(point));
    let mut height: f32 = 0.0;
    for index in range.x..range.y {
        let block = grid.item(index);
        if !block.moving && block.heights.x < 0.15 && footprint_distance(block, point) < 0.0 {
            height = height.max(block.heights.y);
        }
    }
    height
}

#[derive(Clone, Copy, ShaderData)]
pub struct Floor {
    pub center: Vec2,
    pub half: Vec2,
    pub reflectance: Vec3,
}

fn floor_albedo(map: Map, floors: Grid<'_, Floor>, point: Vec2) -> Vec3 {
    let range = floors.range(map.tile(point));
    for index in range.x..range.y {
        let index = floors.index(index);
        if index as usize >= floors.len() {
            break;
        }
        let floor = floors.get(index);
        if (point - floor.center).abs().cmple(floor.half).all() {
            return floor.reflectance;
        }
    }
    Vec3::ZERO
}

fn hemisphere_ray(normal: Vec3, sample: Vec2) -> Vec3 {
    let tangent = if normal.z.abs() > 0.9 { Vec3::X } else { Vec3::Z };
    let bitangent = normal.cross(tangent);
    let azimuth = Vec2::from_angle(sample.y * TAU) * (1.0 - sample.x * sample.x).max(0.0).sqrt();
    tangent * azimuth.x + bitangent * azimuth.y + normal * sample.x
}

fn probe_ray(seed: f32, rotation: f32) -> Vec3 {
    hemisphere_ray(Vec3::Z, vec2(seed / PATHS as f32, (seed * 0.618_034 + rotation).fract_gl()))
}

/// Height and ambient occlusion of each fixed probe. Furniture in motion contributes
/// a contact shadow at the receiver, so it leaves no holes in the stored field.
pub fn probe_anchor(map: Map, grid: Grid<'_, Blocker>, point: Vec2) -> Vec2 {
    let height = probe_height(map, grid, point);
    if height >= WALL_HEIGHT - RAY_BIAS {
        return vec2(height, 0.0);
    }
    let start = point.extend(height + RAY_BIAS);
    let rotation = surface::hash(((point - map.origin) / TEXEL).floor());
    let mut occlusion = 0.0;
    for i in 0..PATHS {
        let seed = i as f32 + 0.5;
        let direction = probe_ray(seed, rotation);
        let distance = trace::<false, true>(map, grid, start, direction, 0.48).0;
        occlusion += (2.0 * seed / PATHS as f32) * (1.0 - distance / 0.48).max(0.0).powi(2);
    }
    vec2(height, 1.0 - occlusion / PATHS as f32)
}

/// Traces bounced irradiance through the target geometry.
pub fn transport(lights: Lights<'_>, floors: Grid<'_, Floor>, heights: &Image, has_light: bool, point: Vec2) -> Vec4 {
    const BOUNCES: u32 = if cfg!(feature = "android") { 2 } else { 3 };
    let Lights { map, geometry, .. } = lights;
    if floor_albedo(map, floors, point) == Vec3::ZERO {
        return Vec4::ZERO;
    }
    let cell = ((point - map.origin) / TEXEL).as_ivec2();
    let anchor = heights.texel(cell);
    if !has_light || anchor.x >= WALL_HEIGHT - RAY_BIAS {
        return Vec4::W * anchor.y;
    }
    let start = point.extend(anchor.x + RAY_BIAS);
    let mut irradiance = Vec3::ZERO;
    let rotation = surface::hash(cell.as_vec2());
    for i in 0..PATHS {
        let seed = i as f32 + 0.5;
        let mut direction = probe_ray(seed, rotation);
        let mut from = start;
        let mut throughput = Vec3::splat(2.0 * seed / PATHS as f32);
        for bounce in 0..BOUNCES {
            let plane = if direction.z > 0.0 { WALL_HEIGHT } else { 0.0 };
            let plane_distance = (plane - from.z) / direction.z;
            let limit = plane_distance.min(RAY_RANGE);
            let (distance, mut normal, mut albedo) = trace::<false, false>(map, geometry, from, direction, limit);
            let hit = from + direction * distance;
            if normal == Vec3::ZERO {
                if plane_distance >= RAY_RANGE {
                    break;
                }
                albedo = floor_albedo(map, floors, hit.truncate());
                if direction.z > 0.0 {
                    normal = Vec3::NEG_Z;
                    if albedo != Vec3::ZERO {
                        albedo = vec3(0.80, 0.77, 0.71);
                    }
                } else {
                    normal = Vec3::Z;
                }
            }
            throughput *= albedo;
            if throughput.max_element() < 0.012 {
                break;
            }
            from = hit + normal * RAY_BIAS;
            irradiance += throughput * lights.incident(from, normal);
            let sequence = seed + (bounce + 1) as f32 * 13.37;
            let sample = (vec2(0.754_878, 0.569_840) * sequence + rotation).fract_gl();
            direction = hemisphere_ray(normal, vec2(sample.x.sqrt(), sample.y));
        }
    }
    (irradiance * (1.65 / PATHS as f32)).extend(anchor.y)
}

/// Reconstruct lighting near an obstruction from the probes the surface can see.
fn gather(map: Map, grid: Grid<'_, Blocker>, heights: &Image, cache: &Image, point: Vec3, moving: UVec2) -> Vec4 {
    let site = (point.truncate() - map.origin) / TEXEL - 0.5;
    let cell = site.round();
    let fraction = site - cell;
    let mut value = Vec4::ZERO;
    let mut weight = 0.0;
    for y in -1..=1 {
        for x in -1..=1 {
            let corner = vec2(x as f32, y as f32);
            let probe = (cell + corner).as_ivec2();
            if probe.cmplt(IVec2::ZERO).any() || probe.cmpge(map.probes.as_ivec2()).any() {
                continue;
            }
            let target = map.origin + (probe.as_vec2() + 0.5) * TEXEL;
            let sample = cache.texel(probe);
            if sample.w <= 0.0 {
                continue;
            }
            let dz = heights.texel(probe).x + RAY_BIAS - point.z;
            let ray = (target - point.truncate()).extend(dz);
            if trace::<true, true>(map, grid, point, ray, 1.0).0 < 1.0 {
                continue;
            }
            let distance = (fraction - corner).abs();
            let shoulder = (Vec2::splat(1.5) - distance).max(Vec2::ZERO);
            let axis = Vec2::select(
                distance.cmplt(Vec2::splat(0.5)),
                Vec2::splat(0.75) - distance * distance,
                shoulder * shoulder * 0.5,
            );
            let mut openness: f32 = 1.0;
            for offset in moving.x..moving.y {
                let blocker = grid.item(offset);
                if blocker.moving {
                    openness = openness.min(probe_visibility(blocker, point, ray, 0.65 * TEXEL));
                }
            }
            let blend = axis.x * axis.y * sample.w.clamp(0.0, 1.0);
            // Keep the support of a probe whose path is being covered. Renormalizing
            // by live visibility alone would make a tiny opening as bright as a wide one.
            value += (sample.truncate() * openness).extend(sample.w) * blend;
            weight += blend;
        }
    }
    let support = weight.max(0.08);
    (value + Vec4::W * (support - weight)) / support
}

// Sixty neighbors fit in four 15-bit masks, stored exactly in the float attachment.
fn filter_bit(index: u32) -> UVec4 {
    let lane = UVec4::splat(index / 15).cmpeq(uvec4(0, 1, 2, 3));
    UVec4::select(lane, UVec4::splat(1 << (index % 15)), UVec4::ZERO)
}

pub fn filter_visibility(
    map: Map,
    grid: Grid<'_, Blocker>,
    floors: Grid<'_, Floor>,
    heights: &Image,
    point: Vec2,
) -> Vec4 {
    let height = map.probe_height(heights, point);
    if height >= WALL_HEIGHT - RAY_BIAS || floor_albedo(map, floors, point) == Vec3::ZERO {
        return Vec4::ZERO;
    }
    let origin = point.extend(height + RAY_BIAS);
    let mut mask = UVec4::ZERO;
    let mut index = 0;
    for y in -4..=4 {
        for x in -4..=4 {
            let r2 = x * x + y * y;
            if r2 == 0 || r2 > 18 {
                continue;
            }
            let delta = vec2(x as f32, y as f32) * TEXEL;
            let dz = map.probe_height(heights, point + delta) - height;
            if dz.abs() <= 0.09 && trace::<true, true>(map, grid, origin, delta.extend(dz), 1.0).0 >= 1.0 {
                mask |= filter_bit(index);
            }
            index += 1;
        }
    }
    mask.as_vec4()
}

// The cached visibility mask only includes static walls. Test the current
// door leaf before blending probes, including probes inside the leaf itself.
fn crosses_leaf(grid: Grid<'_, Blocker>, range: UVec2, point: Vec2, delta: Vec2) -> bool {
    for i in range.x..range.y {
        let block = grid.item(i);
        if block.moving && block.heights.y > 1.8 && block.heights.x < 0.1 {
            let q = block.quad;
            let dir = vec2(delta.dot(q.axis), delta.dot(q.axis.perp()));
            let (x, y) = slabs(q.local(point), dir, q.size * 0.5);
            let span = span_intersection(x, y);
            if span.x.max(0.0) < span.y.min(1.0) {
                return true;
            }
        }
    }
    false
}

pub fn filter(map: Map, grid: Grid<'_, Blocker>, visibility: &Image, cache: &Image, cell: IVec2) -> Vec4 {
    let center = cache.texel(cell);
    if center.w == 0.0 {
        return center;
    }
    let point = map.origin + (cell.as_vec2() + 0.5) * TEXEL;
    let tile = grid.range(map.tile(point));
    let mut range = uvec2(tile.y, tile.x);
    for i in tile.x..tile.y {
        let block = grid.item(i);
        if block.moving && block.heights.y > 1.8 && block.heights.x < 0.1 {
            range = uvec2(range.x.min(i), i + 1);
        }
    }
    // Occlusion (alpha) is static, only bounced radiance follows doors.
    let mut occlusion = center.w;
    let mut total = 1.0;
    let mask = visibility.texel(cell).as_uvec4();
    let mut value = center;
    let mut weight = 1.0;
    let mut index = 0;
    for y in -4..=4 {
        for x in -4..=4 {
            let r2 = x * x + y * y;
            if r2 == 0 || r2 > 18 {
                continue;
            }
            let visible = (mask & filter_bit(index)).max_element() != 0;
            index += 1;
            if !visible {
                continue;
            }
            let probe = cell + ivec2(x, y);
            if probe.cmplt(IVec2::ZERO).any() || probe.cmpge(map.probes.as_ivec2()).any() {
                continue;
            }
            let sample = cache.texel(probe);
            if sample.w > 0.0 {
                let blend = (1.0 - r2 as f32 / 19.0).powi(2);
                occlusion += sample.w * blend;
                total += blend;
                if range.x >= range.y || !crosses_leaf(grid, range, point, vec2(x as f32, y as f32) * TEXEL) {
                    value += sample * blend;
                    weight += blend;
                }
            }
        }
    }
    let rgb = if crosses_leaf(grid, range, point, Vec2::ZERO) { Vec3::ZERO } else { value.truncate() / weight };
    rgb.extend(occlusion / total)
}

pub fn sample(map: Map, grid: Grid<'_, Blocker>, heights: &Image, cache: &Image, point: Vec3) -> Vec4 {
    let range = grid.range(map.tile(point.truncate()));
    let mut edge = 1.42 * TEXEL;
    let mut contact = 0.0f32;
    let mut moving = UVec2::new(range.y, range.x);
    let mut receiver = point.truncate();
    for index in range.x..range.y {
        let block = grid.item(index);
        let z = (block.heights.x - point.z).max(point.z - block.heights.y);
        if !block.moving && z >= 0.11 {
            continue;
        }
        let distance = footprint_distance(block, point.truncate());
        if block.moving {
            moving = uvec2(moving.x.min(index), index + 1);
            // Keep the bilinear footprint on this side of the door.
            if block.heights.y > 1.8 && block.heights.x < 0.1 && distance < TEXEL {
                let normal = block.quad.axis.perp();
                let side = (point.truncate() - block.quad.center).dot(normal);
                receiver += normal * side.signum() * (TEXEL - side.abs()).max(0.0);
            }
            let shade = (1.0 - distance.smoothstep(0.0, CONTACT_REACH)) * (1.0 - z.smoothstep(0.0, 0.18));
            contact = contact.max(shade * 0.38);
        }
        if z < 0.11 {
            edge = edge.min(distance);
        }
    }
    let mut bounce = cache.sample_raw(map.uv(receiver));
    // The phone already filters occlusion in the probe pass. Avoid tracing nine additional rays per fragment.
    if !cfg!(feature = "android") && edge < 1.42 * TEXEL {
        let visible = gather(map, grid, heights, cache, point, moving);
        bounce = visible.lerp(bounce, edge.smoothstep(0.7 * TEXEL, 1.42 * TEXEL));
    }
    bounce * (1.0 - contact)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtering_cannot_mix_across_a_closed_leaf_or_through_its_interior() {
        let leaf = Blocker {
            quad: Quad::new(Vec2::ZERO, vec2(0.8, 0.044), Vec2::X),
            heights: vec2(0.0, 2.05),
            radius: 0.0,
            albedo: Vec3::ONE,
            moving: true,
        };
        let blockers = [leaf];
        let grid = Grid::new(&blockers, &[0]);
        let range = uvec2(0, 1);
        assert!(crosses_leaf(grid, range, Vec2::ZERO, Vec2::ZERO));
        assert!(crosses_leaf(grid, range, vec2(0.1, -0.12), Vec2::Y * 0.24));
        assert!(!crosses_leaf(grid, range, vec2(0.1, 0.12), Vec2::Y * 0.24));
        assert!(!crosses_leaf(grid, range, vec2(0.5, -0.12), Vec2::Y * 0.24));
    }

    #[test]
    fn prism_intersection() {
        let block = Blocker {
            quad: Quad::new(Vec2::ZERO, Vec2::ONE, Vec2::X),
            radius: 0.0,
            heights: vec2(0.70, 0.90),
            albedo: Vec3::ONE,
            moving: false,
        };
        let (distance, normal) = intersect::<false>(block, Vec3::Z, Vec3::NEG_Z);
        assert!((distance - 0.10).abs() < 0.0001);
        assert_eq!(normal, Vec3::Z);
        assert_eq!(intersect::<true>(block, vec3(-1.0, 0.0, 0.50), Vec3::X).0, f32::MAX);
        let round = Blocker { radius: 0.5, ..block };
        assert_eq!(intersect::<true>(round, vec3(0.45, 0.45, 1.0), Vec3::NEG_Z).0, f32::MAX);
        let (distance, normal) = intersect::<false>(round, vec3(-1.0, 0.3, 0.80), Vec3::X);
        assert!((distance - 0.60).abs() < 0.0001);
        assert!(normal.distance(vec3(-0.80, 0.60, 0.0)) < 0.0001);
    }
}
