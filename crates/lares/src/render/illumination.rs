//! Diffuse lighting through the extruded floor plan.
use super::{
    Sun, WALL_HEIGHT, shadows,
    style::{FLOOR, Mark},
};
use core::f32::consts::TAU;
use isthmus::prelude::*;
use isthmus_2d::Quad;

pub const TEXEL: f32 = 0.085;
pub const TILE: f32 = 0.48;
const RAY_BIAS: f32 = 0.003;
const RAY_RANGE: f32 = 4.5;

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

    pub fn indices(self, bins: &[UVec2], point: Vec2) -> UVec2 {
        let tile = self.tile(point);
        if tile == u32::MAX { UVec2::ZERO } else { bins[tile as usize] }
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

#[derive(Clone, Copy, PartialEq, ShaderData)]
pub struct Source {
    pub center: Vec2,
    /// Exterior normal for window apertures; zero for electric fixtures.
    pub outward: Vec2,
    pub half_width: f32,
    pub height: f32,
    pub half_height: f32,
    pub radius: f32,
    /// Cosine exponent for a downward spotlight; zero for an omnidirectional source.
    pub beam_exponent: f32,
    pub color: Vec3,
}

#[derive(Clone, Copy, ShaderData)]
pub struct Blocker {
    pub quad: Quad,
    pub heights: Vec2,
    pub radius: f32,
    pub albedo: Vec3,
}

/// Softens material reflectance for indirect light.
pub fn reflectance(color: Vec3) -> Vec3 {
    color.lerp(color.sqrt(), 0.45)
}

pub fn slab(point: f32, ray: f32, low: f32, high: f32) -> Vec2 {
    if ray.abs() < 0.000_001 {
        return if point >= low && point <= high { vec2(f32::MIN, f32::MAX) } else { vec2(f32::MAX, f32::MIN) };
    }
    let a = (low - point) / ray;
    let b = (high - point) / ray;
    vec2(a.min(b), a.max(b))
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

pub(super) fn rounded_span(point: Vec2, direction: Vec2, core: Vec2, radius: f32) -> Vec2 {
    if core == Vec2::ZERO {
        let across = point.perp_dot(direction);
        let remainder = radius * radius - across * across;
        if remainder < 0.0 {
            return vec2(f32::MAX, f32::MIN);
        }
        let center = point.dot(direction);
        let reach = remainder.sqrt();
        return vec2(center - reach, center + reach);
    }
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

pub(super) fn intersect<const ANY_HIT: bool>(blocker: Blocker, start: Vec3, ray: Vec3) -> (f32, Vec3) {
    let q = blocker.quad;
    let point = q.local(start.truncate());
    let xy = vec2(ray.truncate().dot(q.axis), ray.truncate().dot(q.axis.perp()));
    let half = q.size * 0.5;
    let radius = blocker.radius;
    let core = half - radius;
    let x = slab(point.x, xy.x, -half.x, half.x);
    let y = slab(point.y, xy.y, -half.y, half.y);
    let z = slab(start.z, ray.z, blocker.heights.x, blocker.heights.y);
    let mut span = vec2(x.x.max(y.x), x.y.min(y.y));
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
fn trace<const ANY_HIT: bool>(
    map: Map,
    blockers: &[Blocker],
    bins: &[UVec2],
    indices: &[u32],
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
    for _ in 0..20 {
        let point = start.truncate() + xy * (travel + 0.000_2);
        let cell = ((point - map.origin) / TILE).floor();
        let tile = map.tile_at(cell);
        let range = if tile == u32::MAX { UVec2::ZERO } else { bins[tile as usize] };
        for index in range.x..range.y {
            let blocker = blockers[indices[index as usize] as usize];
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

pub(super) fn footprint_distance(blocker: Blocker, point: Vec2) -> f32 {
    let edge = blocker.quad.local(point).abs() - blocker.quad.size * 0.5 + blocker.radius;
    edge.max(Vec2::ZERO).length() + edge.max_element().min(0.0) - blocker.radius
}

pub(super) fn probe_height(map: Map, blockers: &[Blocker], bins: &[UVec2], indices: &[u32], point: Vec2) -> f32 {
    let range = map.indices(bins, point);
    let mut height: f32 = 0.0;
    for index in range.x..range.y {
        let block = blockers[indices[index as usize] as usize];
        if block.heights.x < 0.15 && footprint_distance(block, point) < 0.0 {
            height = height.max(block.heights.y);
        }
    }
    height
}

fn floor_albedo(map: Map, marks: &[Mark], bins: &[UVec2], indices: &[u32], point: Vec2) -> Vec3 {
    let range = map.indices(bins, point);
    for index in range.x..range.y {
        let mark = marks[indices[index as usize] as usize];
        if mark.layer != FLOOR {
            break;
        }
        if (point - mark.quad.center).abs().cmple(mark.quad.size * 0.5).all() {
            return reflectance(mark.color);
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

/// Traces bounce lighting and near-field occlusion together.
pub fn transport(
    map: Map,
    blockers: &[Blocker],
    blocker_bins: &[UVec2],
    blocker_indices: &[u32],
    marks: &[Mark],
    bins: &[UVec2],
    indices: &[u32],
    paths: &[u32],
    sources: &[Source],
    heights: &Image,
    sun: Sun,
    point: Vec2,
) -> Vec4 {
    const PATHS: u32 = 24;
    if floor_albedo(map, marks, bins, indices, point) == Vec3::ZERO {
        return Vec4::ZERO;
    }
    let height = map.probe_height(heights, point);
    if height >= WALL_HEIGHT - RAY_BIAS {
        return Vec4::ZERO;
    }
    let start = point.extend(height + RAY_BIAS);
    let mut irradiance = Vec3::ZERO;
    let mut occlusion = 0.0;
    let rotation = super::style::hash(((point - map.origin) / TEXEL).floor());
    for i in 0..PATHS {
        let seed = i as f32 + 0.5;
        // Stratify rays over the hemisphere and weight by projected area.
        let elevation = seed / PATHS as f32;
        let mut direction = hemisphere_ray(Vec3::Z, vec2(elevation, (seed * 0.618_034 + rotation).fract_gl()));
        let mut from = start;
        let mut throughput = Vec3::splat(2.0 * elevation);
        for bounce in 0..3 {
            let plane = if direction.z > 0.0 { WALL_HEIGHT } else { 0.0 };
            let plane_distance = (plane - from.z) / direction.z;
            let (distance, mut normal, mut albedo) = trace::<false>(
                map,
                blockers,
                blocker_bins,
                blocker_indices,
                from,
                direction,
                plane_distance.min(RAY_RANGE),
            );
            if bounce == 0 {
                occlusion += 2.0 * elevation * (1.0 - distance / 0.48).max(0.0).powi(2);
            }
            let hit = from + direction * distance;
            if normal == Vec3::ZERO {
                if plane_distance >= RAY_RANGE {
                    break;
                }
                albedo = floor_albedo(map, marks, bins, indices, hit.truncate());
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
            irradiance += throughput * shadows::incident(map, paths, blockers, sources, from, normal, sun);
            let sequence = seed + (bounce + 1) as f32 * 13.37;
            let sample = (vec2(0.754_878, 0.569_840) * sequence + rotation).fract_gl();
            direction = hemisphere_ray(normal, vec2(sample.x.sqrt(), sample.y));
        }
    }
    (irradiance * (1.65 / PATHS as f32)).extend(1.0 - occlusion / PATHS as f32)
}

/// Filters nearby probes across visible surfaces.
pub fn filter(
    map: Map,
    blockers: &[Blocker],
    bins: &[UVec2],
    indices: &[u32],
    heights: &Image,
    cache: &Image,
    point: Vec2,
) -> Vec4 {
    let center = cache.sample_raw(map.uv(point));
    if center.w == 0.0 {
        return center;
    }
    let height = map.probe_height(heights, point);
    let from = point.extend(height + RAY_BIAS);
    let mut value = center;
    let mut weight = 1.0;
    for y in -4i32..=4 {
        for x in -4i32..=4 {
            let radius_squared = x * x + y * y;
            if radius_squared == 0 || radius_squared > 18 {
                continue;
            }
            let delta = vec2(x as f32, y as f32) * TEXEL;
            let target = point + delta;
            let sample = cache.sample_raw(map.uv(target));
            if sample.w <= 0.0 {
                continue;
            }
            let difference = map.probe_height(heights, target) - height;
            if difference.abs() > 0.09
                || trace::<true>(map, blockers, bins, indices, from, delta.extend(difference), 1.0).0 < 1.0
            {
                continue;
            }
            let sample_weight = (1.0 - radius_squared as f32 / 19.0).powi(2);
            value += sample * sample_weight;
            weight += sample_weight;
        }
    }
    value / weight
}

/// Interpolates probes visible from the receiver.
pub fn sample(
    map: Map,
    blockers: &[Blocker],
    bins: &[UVec2],
    indices: &[u32],
    heights: &Image,
    cache: &Image,
    point: Vec3,
) -> Vec4 {
    let range = map.indices(bins, point.truncate());
    let mut edge = 1.42 * TEXEL;
    for index in range.x..range.y {
        let block = blockers[indices[index as usize] as usize];
        let z = (block.heights.x - point.z).max(point.z - block.heights.y);
        if z < 0.11 {
            edge = edge.min(footprint_distance(block, point.truncate()));
        }
    }
    let smooth = cache.sample_raw(map.uv(point.truncate()));
    if edge >= 1.42 * TEXEL {
        return smooth;
    }
    let grid = (point.truncate() - map.origin) / TEXEL - 0.5;
    let cell = grid.round();
    let fraction = grid - cell;
    let mut value = Vec4::ZERO;
    let mut weight = 0.0;
    for y in -1i32..=1 {
        for x in -1i32..=1 {
            let corner = vec2(x as f32, y as f32);
            let center = map.origin + (cell + corner + 0.5) * TEXEL;
            let delta = center - point.truncate();
            let irradiance = cache.sample_raw(map.uv(center));
            if irradiance.w <= 0.0 {
                continue;
            }
            // Trace to the stored probe height to avoid contact artifacts.
            let height = map.probe_height(heights, center) + RAY_BIAS;
            let dz = height - point.z;
            if trace::<true>(map, blockers, bins, indices, point, delta.extend(dz), 1.0).0 < 1.0 {
                continue;
            }
            let distance = (fraction - corner).abs();
            let shoulder = (Vec2::splat(1.5) - distance).max(Vec2::ZERO);
            let axis = Vec2::select(
                distance.cmplt(Vec2::splat(0.5)),
                Vec2::splat(0.75) - distance * distance,
                shoulder * shoulder * 0.5,
            );
            let blend = axis.x * axis.y;
            value += irradiance * blend;
            weight += blend;
        }
    }
    let visible = if weight > 0.0 { value / weight } else { Vec4::W };
    visible.lerp(smooth, (edge / TEXEL - 0.7).clamp(0.0, 0.72) / 0.72)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prism_intersection() {
        let block = Blocker {
            quad: Quad::new(Vec2::ZERO, Vec2::ONE, Vec2::X),
            radius: 0.0,
            heights: vec2(0.70, 0.90),
            albedo: Vec3::ONE,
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
