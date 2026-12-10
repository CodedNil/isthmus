//! Analytic soft shadows with tile-binned lights and blockers.
use super::{
    illumination::{self, Blocker, Grid, Map, Slice, Source, TILE, load},
    rays::{EMPTY, rounded_span, slab, slabs, span_intersection, span_union},
    sun::Sun,
};
use crate::render::surface::{HEIGHT_SCALE, granite::specular, projection::Surface};
use isthmus_2d::prelude::*;

/// Reject a tile when all rays to the emitter cross the wall.
fn blocks_tile(tile: Rect, source: Rect, wall: Rect) -> bool {
    for axis in 0..2 {
        let plane = f32::midpoint(wall.min[axis], wall.max[axis]);
        if !(tile.max[axis] < plane && source.min[axis] > plane || source.max[axis] < plane && tile.min[axis] > plane) {
            continue;
        }
        let mut near: f32 = 1.0;
        let mut far: f32 = 0.0;
        for start in [tile.min[axis], tile.max[axis]] {
            for end in [source.min[axis], source.max[axis]] {
                let fraction = (plane - start) / (end - start);
                near = near.min(fraction);
                far = far.max(fraction);
            }
        }
        let tangent = 1 - axis;
        let low =
            tile.min[tangent].lerp(source.min[tangent], near).min(tile.min[tangent].lerp(source.min[tangent], far));
        let high =
            tile.max[tangent].lerp(source.max[tangent], near).max(tile.max[tangent].lerp(source.max[tangent], far));
        if low > wall.min[tangent] + 0.002 && high < wall.max[tangent] - 0.002 {
            return true;
        }
    }
    false
}

const PATH_WORDS: usize = 3;
const WINDOW_REACH: f32 = 5.4;

fn source_active(source: &Source) -> bool {
    source.half_width > 0.0 || source.color.max_element() > 0.0
}

pub fn activity_changed(old: &[Source], new: &[Source]) -> bool {
    old.iter().map(source_active).ne(new.iter().map(source_active))
}

fn path_at(paths: Slice<'_, u32>, offset: usize) -> UVec3 {
    uvec3(load(paths, offset), load(paths, offset + 1), load(paths, offset + 2))
}

/// Tile and source records are triples; the much larger blocker lists store single indices.
pub fn paths(map: Map, sources: &[Source], walls: &[(Blocker, Rect, bool)]) -> Vec<u32> {
    let tile_count = (map.tiles.x * map.tiles.y) as usize;
    let mut paths = vec![0; tile_count * PATH_WORDS];
    let emitters: Vec<_> = sources
        .iter()
        .map(|source| {
            let radius = if source.half_width > 0.0 { 0.20 } else { source.radius };
            let half = source.outward.perp().abs() * source.half_width + (radius + 0.08);
            Rect::from_center_size(source.center, half * 2.0)
        })
        .collect();
    let tile_half = Vec2::splat(TILE * 0.5);
    let tile_radius = tile_half.length();
    let static_walls: Vec<_> = walls.iter().filter_map(|&(_, wall, fixed)| fixed.then_some(wall)).collect();
    let mut candidates = Vec::with_capacity(walls.len());
    for tile_index in 0..tile_count {
        let xy = uvec2(tile_index as u32 % map.tiles.x, tile_index as u32 / map.tiles.x);
        let point = map.origin + (xy.as_vec2() + 0.5) * TILE;
        let tile = Rect::from_center_size(point, tile_half * 2.0);
        let begin = paths.len();
        for (index, (source, &emitter)) in sources.iter().zip(&emitters).enumerate() {
            let distance = (source.center - point).length_squared();
            let range = if source.half_width > 0.0 { WINDOW_REACH } else { 3.2 };
            if distance > (range + tile_radius).powi(2)
                || (source.center - point).dot(source.outward) < -tile_radius
                || static_walls.iter().any(|&wall| blocks_tile(tile, emitter, wall))
            {
                continue;
            }
            paths.extend([index as u32, 0, 0]);
        }
        let end = paths.len();
        let header = tile_index * PATH_WORDS;
        paths[header..header + PATH_WORDS].copy_from_slice(&[begin as u32, end as u32, 0]);
        for slot in (begin..end).step_by(PATH_WORDS) {
            let emitter = emitters[paths[slot] as usize];
            let center = (emitter.min + emitter.max) * 0.5;
            let half = emitter.size() * 0.5;
            let across = (center - point).normalize_or_zero().perp();
            let width = tile_half.max(half).dot(across.abs());
            let source = sources[paths[slot] as usize];
            let lowest = source.height - source.half_height;
            candidates.clear();
            for (index, &(blocker, wall, _)) in walls.iter().enumerate() {
                // Rays climb to the emitter, so a low blocker only matters near the receiver.
                let climb = (blocker.heights.y / lowest + 0.02).min(1.0);
                let passed = Rect::new(tile.min.lerp(emitter.min, climb), tile.max.lerp(emitter.max, climb));
                let bounds = tile.union(passed);
                let offset = wall.center() - point;
                let half = wall.size() * 0.5;
                // The wall around a window is behind the plane its rays end on.
                let behind = (wall.center() - source.center).dot(source.outward) >= half.dot(source.outward.abs());
                if behind && source.half_width > 0.0 {
                    continue;
                }
                if !wall.intersection(bounds).is_empty() && offset.dot(across).abs() <= width + half.dot(across.abs()) {
                    candidates.push((offset.length_squared(), index as u32));
                }
            }
            candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            paths[slot + 1] = paths.len() as u32;
            paths.extend(candidates.iter().map(|&(_, index)| index));
            paths[slot + 2] = paths.len() as u32;
        }
    }
    paths
}

/// Builds per-tile activity masks without rebuilding any shadow paths.
pub fn active_headers(map: Map, paths: &[u32], sources: &[Source]) -> Vec<u32> {
    let active: Vec<_> = sources.iter().map(source_active).collect();
    let end = (map.tiles.x * map.tiles.y) as usize * PATH_WORDS;
    let mut headers = paths[..end].to_vec();
    for header in headers.as_chunks_mut::<PATH_WORDS>().0 {
        let range = header[0] as usize..header[1] as usize;
        if range.len() / PATH_WORDS <= u32::BITS as usize {
            header[2] = range
                .step_by(PATH_WORDS)
                .enumerate()
                .fold(0, |mask, (bit, offset)| mask | (u32::from(active[paths[offset] as usize]) << bit));
        }
    }
    headers
}

/// Apparent width of the clipped rectangle as seen from the receiver.
fn wall_interval(blocker: Blocker, point: Vec3, direction: Vec3, end: f32, spread: f32) -> Vec2 {
    let clip = slab(point.z, direction.z, blocker.heights.x, blocker.heights.y);
    let near = clip.x.max(0.002);
    let end = end.min(clip.y);
    if end <= near {
        return EMPTY;
    }
    let quad = blocker.quad;
    let point = point.truncate();
    let direction = direction.truncate();
    let across = direction.perp();
    let project = |p: Vec2| vec2(p.dot(direction), p.dot(across));
    let center = project(quad.center - point);
    let x = project(quad.axis * (quad.size.x * 0.5));
    let y = project(quad.axis.perp() * (quad.size.y * 0.5));
    let extent = x.abs() + y.abs();
    if center.x + extent.x < near
        || center.x - extent.x > end
        || center.y.abs() > extent.y + spread * (center.x + extent.x).min(end)
    {
        return EMPTY;
    }

    let radius = blocker.radius;
    if radius <= 0.0 {
        return rectangle_interval(center, x, y, near, end);
    }
    let core = quad.size * 0.5 - radius;
    if core.max_element() <= 0.0001 {
        return circle_interval(center, radius, near, end);
    }
    let axis = project(quad.axis);
    let side = project(quad.axis.perp());
    let a = axis * core.x;
    let b = side * core.y;
    let horizontal = rectangle_interval(center, x, b, near, end);
    let vertical = rectangle_interval(center, a, y, near, end);
    let mut bounds = span_union(horizontal, vertical);
    for i in 0..4 {
        let sx = (i & 1) as f32 * 2.0 - 1.0;
        let sy = (i >> 1) as f32 * 2.0 - 1.0;
        let corner = circle_interval(center + a * sx + b * sy, radius, near, end);
        bounds = span_union(bounds, corner);
    }
    bounds
}

fn circle_interval(center: Vec2, radius: f32, near: f32, end: f32) -> Vec2 {
    let low = (center.x - radius).max(near);
    let high = (center.x + radius).min(end);
    if low >= high {
        return EMPTY;
    }
    let r2 = radius * radius;
    let slopes_at = |x: f32| {
        let rim = (r2 - (x - center.x).powi(2)).max(0.0).sqrt();
        vec2(center.y - rim, center.y + rim) / x
    };
    let mut bounds = span_union(slopes_at(low), slopes_at(high));
    let distance = center.length_squared();
    if distance > r2 {
        let base = center * (1.0 - r2 / distance);
        let offset = center.perp() * (radius * (distance - r2).sqrt() / distance);
        for i in 0..2 {
            let tip = base + offset * (i as f32 * 2.0 - 1.0);
            if tip.x >= low && tip.x <= high {
                let slope = tip.y / tip.x;
                bounds = vec2(bounds.x.min(slope), bounds.y.max(slope));
            }
        }
    }
    bounds
}

fn rectangle_interval(center: Vec2, x: Vec2, y: Vec2, near: f32, end: f32) -> Vec2 {
    let extent = x.abs() + y.abs();
    if center.x + extent.x <= near || center.x - extent.x >= end {
        return EMPTY;
    }
    let along = center.x + vec4(-x.x - y.x, x.x - y.x, x.x + y.x, y.x - x.x);
    let offset = center.y + vec4(-x.y - y.y, x.y - y.y, x.y + y.y, y.y - x.y);
    if center.x - extent.x >= near && center.x + extent.x <= end {
        let slope = offset / along;
        return vec2(slope.min_element(), slope.max_element());
    }

    // Clip all four edges longitudinally. A vertical edge keeps its two original endpoints.
    let next = along.yzwx();
    let delta = next - along;
    let nonzero = delta.abs().cmpgt(Vec4::splat(f32::EPSILON));
    let rise = (offset.yzwx() - offset) / Vec4::select(nonzero, delta, Vec4::ONE);
    let first = along.clamp(Vec4::splat(near), Vec4::splat(end));
    let last = next.clamp(Vec4::splat(near), Vec4::splat(end));
    let a = (offset + rise * (first - along)) / first;
    let b = (offset.yzwx() + rise * (last - next)) / last;
    let valid = along.max(next).cmpge(Vec4::splat(near)) & along.min(next).cmple(Vec4::splat(end));
    vec2(
        Vec4::select(valid, a.min(b), Vec4::splat(f32::MAX)).min_element(),
        Vec4::select(valid, a.max(b), Vec4::splat(f32::MIN)).max_element(),
    )
}

/// Project the footprint crossings onto a vertical strip of the aperture.
fn vertical_interval(blocker: Blocker, point: Vec3, direction: Vec3, end: f32, spread: f32) -> Vec2 {
    let quad = blocker.quad;
    let local = quad.local(point.truncate());
    let ray = direction.truncate();
    let local_ray = vec2(ray.dot(quad.axis), ray.dot(quad.axis.perp()));
    let half = quad.size * 0.5;
    let (x, y) = slabs(local, local_ray, half);
    let mut span = span_intersection(span_intersection(x, y), vec2(0.002, end));
    if span.x >= span.y {
        return EMPTY;
    }
    // Reject prisms outside the whole aperture wedge before intersecting rounded corners.
    let low = span * (direction.z - spread) + point.z;
    let high = span * (direction.z + spread) + point.z;
    if low.min_element() > blocker.heights.y + 0.000_01 || high.max_element() < blocker.heights.x - 0.000_01 {
        return EMPTY;
    }
    if blocker.radius > 0.0 {
        let rounded = rounded_span(local, -local_ray, half - blocker.radius, blocker.radius);
        span = span_intersection(span, rounded);
        if span.x >= span.y {
            return EMPTY;
        }
    }
    let heights = blocker.heights - point.z;
    let a = heights / span.x;
    let b = heights / span.y;
    let slopes = (span_union(a, b) - direction.z).clamp(Vec2::splat(-spread), Vec2::splat(spread));
    if blocker.radius <= 0.0 {
        return slopes;
    }
    // Taper each strip near a rounded silhouette so lateral samples blend together.
    let middle = point.truncate() + ray * f32::midpoint(span.x, span.y);
    let coverage = (-illumination::footprint_distance(blocker, middle)).smoothstep(0.0, 0.09);
    Vec2::splat(f32::midpoint(slopes.x, slopes.y)).lerp(slopes, coverage)
}

/// Only the blockers relevant to this particular tile and emitter.
#[derive(Clone, Copy)]
struct Occluders<'data> {
    span: UVec2,
    paths: Slice<'data, u32>,
    blockers: Slice<'data, Blocker>,
}

impl Occluders<'_> {
    fn get(self, slot: u32) -> Blocker {
        load(self.blockers, load(self.paths, slot as usize) as usize)
    }
}

fn visibility<const VERTICAL: bool>(point: Vec3, target: Vec3, radius: f32, occluders: Occluders<'_>) -> f32 {
    if occluders.span.x == occluders.span.y {
        return 1.0;
    }
    let ray = target - point;
    let length = ray.truncate().length();
    let end = length - (radius * 0.5).min(0.10);
    if end <= 0.002 {
        for slot in occluders.span.x..occluders.span.y {
            let block = occluders.get(slot);
            if illumination::intersect::<true>(block, point, ray).0 < 1.0 {
                return 0.0;
            }
        }
        return 1.0;
    }
    let direction = ray / length;
    let spread = radius / length;
    let interval_at = |slot: u32| {
        let blocker = occluders.get(slot);
        if VERTICAL {
            vertical_interval(blocker, point, direction, end, spread)
        } else {
            wall_interval(blocker, point, direction, end, spread)
        }
    };
    let mut first = EMPTY;
    let mut second = EMPTY;
    for slot in occluders.span.x..occluders.span.y {
        let interval = interval_at(slot).clamp(Vec2::splat(-spread), Vec2::splat(spread));
        if interval.x >= interval.y {
            continue;
        }
        // Keep the common one- and two-interval unions in registers. Revisit the blockers only
        // when there is a third disconnected interval.
        if first.x > first.y || overlaps(first, interval) {
            first = span_union(first, interval);
        } else if second.x > second.y || overlaps(second, interval) {
            second = span_union(second, interval);
        } else {
            return disconnected_visibility(spread, occluders.span, interval_at);
        }
        if overlaps(first, second) {
            first = span_union(first, second);
            second = EMPTY;
        }
        if first.x <= -spread && first.y >= spread {
            return 0.0;
        }
    }
    let blocked = (first.y - first.x).max(0.0) + (second.y - second.x).max(0.0);
    1.0 - blocked / (2.0 * spread)
}

const fn overlaps(a: Vec2, b: Vec2) -> bool {
    a.x <= b.y && b.x <= a.y
}

fn disconnected_visibility(spread: f32, slots: UVec2, interval_at: impl Fn(u32) -> Vec2) -> f32 {
    // Resolve disconnected blocker intervals exactly.
    let mut cursor = -spread;
    let mut open = 0.0;
    // Each iteration passes at least one interval endpoint or reaches the emitter edge.
    for _ in 0..=(2 * (slots.y - slots.x)) {
        if cursor >= spread {
            break;
        }
        let mut furthest = cursor;
        let mut next = spread;
        for slot in slots.x..slots.y {
            let interval = interval_at(slot);
            if interval.y <= cursor || interval.x >= spread {
                continue;
            }
            if interval.x <= cursor {
                furthest = furthest.max(interval.y);
            } else {
                next = next.min(interval.x);
            }
        }
        if furthest > cursor {
            cursor = furthest;
        } else {
            open += next - cursor;
            cursor = next;
        }
    }
    (open / (2.0 * spread)).clamp(0.0, 1.0)
}

/// Estimate near-vertical coverage over the emitter disc.
fn overhead_visibility(point: Vec3, ray: Vec3, radius: f32, occluders: Occluders<'_>) -> f32 {
    let mut covered: f32 = 0.0;
    let ground = ray.truncate();
    for slot in occluders.span.x..occluders.span.y {
        let block = occluders.get(slot);
        let span = slab(point.z, ray.z, block.heights.x, block.heights.y).clamp(Vec2::ZERO, Vec2::ONE);
        if span.x >= span.y {
            continue;
        }
        let closest = ((block.quad.center - point.truncate()).dot(ground) / ground.length_squared().max(0.000_001))
            .clamp(span.x, span.y);
        let coverage = |fraction: f32| {
            let distance = illumination::footprint_distance(block, point.truncate() + ground * fraction);
            let spread = (radius * fraction).max(0.002);
            1.0 - distance.smoothstep(-spread, spread)
        };
        covered = covered.max(coverage(span.x).max(coverage(closest)).max(coverage(span.y)));
    }
    1.0 - covered
}

/// Takes three samples across the emitter for a detailed shadow, or one for faint light and for bounces, which are
/// averaged over many receivers.
fn electric_visibility(receiver: Vec3, ray: Vec3, source: Source, occluders: Occluders<'_>, detailed: bool) -> f32 {
    if occluders.span.x == occluders.span.y {
        return 1.0;
    }
    let reach = ray.truncate().length();
    let blend = reach.smoothstep(source.radius, source.radius * 2.0);
    let overhead = if blend < 1.0 { overhead_visibility(receiver, ray, source.radius, occluders) } else { 1.0 };
    if blend <= 0.0 {
        return overhead;
    }
    let target = source.center.extend(source.height);
    let offset = (ray.truncate().normalize_or_zero() * (source.radius * 0.62)).extend(0.0);
    let mut visible = 0.0;
    for index in 0..if detailed { 3 } else { 1 } {
        let side = if index == 0 { 0.0 } else { index as f32 * 2.0 - 3.0 };
        let (radius, weight) = match (detailed, index) {
            (false, _) => (1.0, 1.0),
            (true, 0) => (1.0, 0.50),
            (true, _) => (0.78, 0.25),
        };
        visible += weight * visibility::<false>(receiver, target + offset * side, source.radius * radius, occluders);
    }
    overhead.lerp(visible, blend)
}

fn window<const DETAIL: bool>(
    receiver: Vec3,
    normal: Vec3,
    source: Source,
    sun: Sun,
    occluders: Occluders<'_>,
) -> Vec3 {
    let point = receiver.truncate();
    let delta = point - source.center;
    let depth = -delta.dot(source.outward);
    if depth <= 0.0 {
        return Vec3::ZERO;
    }
    let tangent = source.outward.perp();
    let across = delta.dot(tangent).clamp(-source.half_width, source.half_width);
    let portal = source.center + tangent * across;
    let falloff = (depth / (depth + 0.12)) * (0.75 / (0.65 + point.distance_squared(portal)));
    let sky = sun.sky * (falloff / (sun.sky.max_element() + 28.0));
    let detailed = DETAIL && sky.max_element() > 0.03;
    let mut sky_visibility = 0.0;
    let taps = i32::from(detailed);
    for tap in -taps..=taps {
        let along = tap as f32 * 0.774_597 * source.half_width;
        let target = (source.center + tangent * along).extend(source.height);
        let incoming = (target - receiver).normalize_or_zero();
        let facing = (normal.dot(incoming) * 0.72 + 0.28).clamp(0.0, 1.0);
        if facing > 0.0 {
            let weight = match (detailed, tap) {
                (false, _) => 1.0,
                (true, 0) => 4.0 / 9.0,
                (true, _) => 5.0 / 18.0,
            };
            sky_visibility += weight * facing * visibility::<true>(receiver, target, source.half_height, occluders);
        }
    }
    let diffuse = sky * sky_visibility;

    let horizontal = sun.direction.truncate();
    let facing = horizontal.dot(source.outward);
    let incidence = normal.dot(sun.direction).max(0.0);
    if facing <= 0.001 || sun.direction.z <= 0.0 || incidence == 0.0 || sun.radiance.max_element() <= 0.0 {
        return diffuse;
    }
    let along = depth / facing;
    let landing = delta + horizontal * along;
    let margin = source.half_width - landing.dot(tangent).abs();
    let z = receiver.z + along * sun.direction.z;
    let headroom = source.half_height - (z - source.height).abs();
    if margin < -0.08 || headroom < -0.07 {
        return diffuse;
    }
    let aperture = ((margin + 0.06) / 0.12).clamp(0.0, 1.0);
    let falloff = ((headroom + 0.07) / 0.14).clamp(0.0, 1.0);
    if aperture * falloff == 0.0 {
        return diffuse;
    }
    let beam = sun.radiance / (sun.radiance.max_element() + 360.0);
    diffuse
        + beam
            * (2.4 * aperture * falloff * incidence)
            * visibility::<false>(receiver, (source.center + landing).extend(z), 0.065, occluders)
}

/// Lights and the geometry they illuminate in one render query.
#[derive(Clone, Copy)]
pub struct Lights<'data> {
    pub map: Map,
    pub geometry: Grid<'data, Blocker>,
    pub paths: Slice<'data, u32>,
    pub sources: Slice<'data, Source>,
    pub sun: Sun,
}

impl Lights<'_> {
    pub fn incident(self, point: Vec3, normal: Vec3) -> Vec3 {
        let surface = Surface { receiver: point.truncate(), height: point.z * HEIGHT_SCALE, normal, ..Surface::EMPTY };
        self.illuminate::<false>(surface, Vec3::Z).0
    }

    pub fn illuminate<const REFLECTIONS: bool>(self, surface: Surface, view: Vec3) -> (Vec3, Vec3) {
        let Self { map, geometry, paths, sources, sun } = self;
        let point = surface.receiver;
        let tile = map.tile(point);
        if tile == u32::MAX {
            return (Vec3::ZERO, Vec3::ZERO);
        }
        let bounds = path_at(paths, tile as usize * PATH_WORDS);
        let use_mask = bounds.y - bounds.x <= u32::BITS * PATH_WORDS as u32;
        let mut active = bounds.z;
        let mut next = bounds.x;
        let normal = surface.finish.truncate();
        let reflected = normal * (2.0 * normal.dot(view)) - view;
        let height = surface.height / HEIGHT_SCALE;
        let receiver = point.extend(height + surface.normal.z * 0.004);
        let glossy = REFLECTIONS && surface.finish.w > 0.0;
        let mut diffuse = Vec3::ZERO;
        let mut reflection = Vec3::ZERO;
        while next < bounds.y {
            let slot = if use_mask {
                if active == 0 {
                    break;
                }
                let bit = active.trailing_zeros();
                active &= active - 1;
                bounds.x + bit * PATH_WORDS as u32
            } else {
                next
            };
            next = slot + PATH_WORDS as u32;
            let path = path_at(paths, slot as usize);
            let source = load(sources, path.x as usize);
            let occluders = Occluders { span: path.yz(), paths, blockers: geometry.items };
            if source.half_width > 0.0 {
                if sun.sky.max_element() <= 0.0 && sun.radiance.max_element() <= 0.0 {
                    continue;
                }
                let delta = source.center - point;
                let fade = 1.0 - delta.length_squared().smoothstep(4.45f32.powi(2), WINDOW_REACH.powi(2));
                if fade <= 0.0 {
                    continue;
                }
                diffuse += window::<REFLECTIONS>(receiver, surface.normal, source, sun, occluders) * fade;
                if !glossy {
                    continue;
                }
                let depth = delta.dot(source.outward);
                if depth <= 0.0 || sun.sky.max_element() <= 0.0 {
                    continue;
                }
                // Sample the closest part of the window to the mirror ray, softened by surface roughness.
                let reach = depth / reflected.truncate().dot(source.outward).max(0.055);
                let across = source.outward.perp();
                let along =
                    ((reflected.truncate() * reach - delta).dot(across)).clamp(-source.half_width, source.half_width);
                let aperture = source.center + across * along;
                let z = (height + reflected.z * reach)
                    .clamp(source.height - source.half_height, source.height + source.half_height);
                let ray = (aperture - point).extend(z - height);
                let direction = ray.normalize_or_zero();
                let sheen = reflected.dot(direction).max(0.0).powi(12) * 0.10;
                let strength = specular(surface.finish, view, direction) + sheen;
                if strength > 0.001 {
                    let sky = sun.sky / (sun.sky.max_element() + 28.0);
                    let area = (source.half_width * source.half_height / (0.14 + ray.length_squared())).min(0.88);
                    reflection += sky
                        * (strength * area * 1.6 * fade)
                        * visibility::<false>(receiver, aperture.extend(z), 0.14, occluders);
                }
            } else if source.color.max_element() > 0.0 {
                let target = source.center.extend(source.height);
                let ray = target - receiver;
                let fade = (1.0 - ray.truncate().length_squared() / 10.24).max(0.0);
                if fade <= 0.0001 || ray.z <= 0.0 {
                    continue;
                }
                let direction = ray.normalize_or_zero();
                let beam = direction.z.max(0.0).powf(source.beam_exponent);
                let diffuse_weight = surface.normal.dot(direction).max(0.0);
                let highlight = if glossy { 0.179 * specular(surface.finish, view, direction) } else { 0.0 };
                let irradiance = source.color * (fade * beam / (ray.length_squared() + 0.42));
                // Below these levels the light, then the shape of its shadow, is less than one display step.
                let strength = irradiance.max_element() * (diffuse_weight + highlight);
                if strength > 0.002 {
                    let detailed = REFLECTIONS && strength > 0.02;
                    let visible = electric_visibility(receiver, ray, source, occluders, detailed);
                    diffuse += irradiance * (visible * diffuse_weight);
                    reflection += irradiance * (visible * highlight);
                }
            }
        }
        (diffuse, reflection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        floor_plan::model::{Kind, Object},
        render::surface::{Layer, Mark},
    };

    #[test]
    fn source_masks() {
        let map = Map { origin: Vec2::ZERO, size: Vec2::ONE, tiles: UVec2::ONE, probes: UVec2::ONE };
        let paths = [3, 12, 0, 0, 12, 12, 2, 12, 12, 1, 12, 12];
        let lamp = |level| Source { radius: 0.22, color: Vec3::splat(level), ..Source::default() };
        let on = [lamp(1.0), lamp(1.0), lamp(0.0)];
        let switched = [lamp(0.0), lamp(0.0), lamp(1.0)];
        assert_eq!(active_headers(map, &paths, &on), [3, 12, 0b101]);
        assert_eq!(active_headers(map, &paths, &switched), [3, 12, 0b010]);
        assert!(activity_changed(&on, &switched));
        assert!(!activity_changed(&on, &[lamp(0.5), lamp(1.0), lamp(0.0)]));
    }

    fn blocker(center: Vec2, size: Vec2, height: f32) -> Blocker {
        let quad = Quad::new(center, size, Vec2::X);
        Blocker { quad, radius: 0.0, heights: vec2(0.0, height), albedo: Vec3::ONE }
    }

    fn occluders(blockers: &[Blocker]) -> Occluders<'_> {
        Occluders { span: uvec2(0, blockers.len() as u32), paths: &[0, 1, 2], blockers }
    }

    #[test]
    fn overhead_shadow() {
        let block = Blocker { radius: 0.052, ..blocker(Vec2::ZERO, Vec2::ONE, 0.7) };
        let visibility = |x| overhead_visibility(vec3(x, 0.0, 0.0), vec3(0.0, 0.0, 2.4), 0.22, occluders(&[block]));
        assert!(visibility(0.40) < 0.001);
        assert!((visibility(0.50) - 0.5).abs() < 0.001);
        assert!((0.5..1.0).contains(&visibility(0.53)));
        assert!(visibility(0.60) > 0.999);
    }

    #[test]
    fn tile_occlusion() {
        let tile = Rect::from_center_size(Vec2::ZERO, Vec2::splat(0.48));
        let source = Rect::from_center_size(vec2(2.0, 0.1), Vec2::splat(0.6));
        let wall = Rect::from_center_size(vec2(1.0, 0.0), vec2(0.08, 1.5));
        assert!(blocks_tile(tile, source, wall));
        assert!(!blocks_tile(tile, source, Rect::from_center_size(vec2(1.0, -0.17), vec2(0.08, 0.6))));
    }

    #[test]
    fn area_penumbra() {
        let wall = blocker(Vec2::X, vec2(0.08, 1.0), 2.4);
        let at = |y: f32, target: f32| {
            visibility::<false>(vec3(0.0, y, 0.0), vec3(target, 0.0, 0.0), 0.2, occluders(&[wall]))
        };
        assert!(at(0.0, 2.0) < 0.001);
        let penumbra = at(1.0, 2.0);
        assert!(penumbra > 0.20 && penumbra < 0.80);
        assert!(at(1.50, 2.0) > 0.999);
        assert!(at(0.0, 0.85) > 0.999);
    }

    #[test]
    fn closed_door() {
        let jamb = |y| blocker(vec2(1.0, y), vec2(0.10, 1.0), 2.4);
        let leaf = Object::new(Kind::Door, vec3(1.0, 0.0, 1.0), vec3(0.10, 0.044, 2.0));
        let door = Mark::new(Object { axis: Vec2::Y, ..leaf }, Layer::Furniture);
        let blockers = [jamb(0.55), jamb(-0.55), Blocker { quad: door.light_footprint(), ..jamb(0.0) }];
        let visible = |count| visibility::<false>(Vec3::ZERO, vec3(2.0, 0.0, 0.0), 0.2, occluders(&blockers[..count]));
        assert!(visible(2) > 0.4);
        assert!(visible(3) < 0.001);
    }

    #[test]
    fn disconnected_shadows_preserve_every_gap() {
        let blockers = [-0.14, 0.0, 0.14].map(|y| blocker(vec2(1.0, y), vec2(0.04, 0.03), 2.4));
        let spread = 0.20;
        for count in 1..=blockers.len() {
            let blocked = blockers[..count]
                .iter()
                .map(|&block| wall_interval(block, Vec3::ZERO, Vec3::X, 1.90, spread))
                .map(|interval| interval.y - interval.x)
                .sum::<f32>();
            let expected = 1.0 - blocked / (2.0 * spread);
            let light = visibility::<false>(Vec3::ZERO, Vec3::X * 2.0, 0.4, occluders(&blockers[..count]));
            assert!((light - expected).abs() < 0.0001);
        }
    }

    #[test]
    fn low_blocker() {
        let block = Blocker { radius: 0.023, ..blocker(Vec2::X, vec2(0.20, 1.0), 0.24) };
        let visibility_at = |height| visibility::<false>(Vec3::ZERO, vec3(2.0, 0.0, height), 0.2, occluders(&[block]));
        assert!(visibility_at(0.10) < 0.001);
        assert!(visibility_at(2.40) > 0.999);
    }

    #[test]
    fn circular_shadow() {
        let span = circle_interval(Vec2::X, 0.50, 0.002, 2.0);
        let tangent = 0.5 / 0.75f32.sqrt();
        assert!(span.distance(vec2(-tangent, tangent)) < 0.0001);

        let aperture = Source {
            center: Vec2::X * 2.0,
            outward: Vec2::X,
            half_width: 0.28,
            half_height: 0.5,
            height: 1.0,
            ..Source::default()
        };
        let sky = Sun { direction: Vec3::X, radiance: Vec3::ZERO, sky: Vec3::splat(28.0) };
        let clear = window::<true>(Vec3::ZERO, Vec3::Z, aperture, sky, occluders(&[]));
        let shade_at = |height| {
            let table = Blocker { radius: 0.25, ..blocker(Vec2::X, Vec2::splat(0.5), height) };
            window::<true>(Vec3::ZERO, Vec3::Z, aperture, sky, occluders(&[table])).x
        };
        let shaded = shade_at(0.48);
        assert!(shaded > 0.0 && shaded < clear.x * 0.5);
        assert!(shade_at(0.47) > shaded && shaded > shade_at(0.49));
    }
}
