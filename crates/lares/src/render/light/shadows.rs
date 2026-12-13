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
const AREA_PATH: u32 = 1 << 31;
const WINDOW_REACH: f32 = 5.4;

fn source_active(source: &Source) -> bool {
    source.half_width > 0.0 || source.color.max(source.direct_color).max_element() > 0.0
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
            if candidates.iter().any(|&(_, index)| walls[index as usize].0.moving) {
                paths[slot] |= AREA_PATH;
            }
            paths[slot + 1] = paths.len() as u32;
            paths.extend(candidates.iter().map(|&(_, index)| index));
            paths[slot + 2] = paths.len() as u32;
        }
    }
    paths
}

/// Which moving blockers can affect each receiver bin, through any of its light paths.
pub fn moving_shadows(map: Map, paths: &[u32], movers: &[u32]) -> impl Iterator<Item = u32> {
    let count = (map.tiles.x * map.tiles.y) as usize;
    paths[..count * PATH_WORDS].as_chunks::<PATH_WORDS>().0.iter().map(move |header| {
        paths[header[0] as usize..header[1] as usize].as_chunks::<PATH_WORDS>().0.iter().fold(0, |bits, path| {
            paths[path[1] as usize..path[2] as usize]
                .iter()
                .fold(bits, |bits, &blocker| bits | movers[blocker as usize])
        })
    })
}

/// Builds per-tile activity masks without rebuilding any shadow paths.
pub fn active_headers(map: Map, paths: &[u32], sources: &[Source], daylight: bool) -> Vec<u32> {
    let active: Vec<_> =
        sources.iter().map(|source| if source.half_width > 0.0 { daylight } else { source_active(source) }).collect();
    let end = (map.tiles.x * map.tiles.y) as usize * PATH_WORDS;
    let mut headers = paths[..end].to_vec();
    for header in headers.as_chunks_mut::<PATH_WORDS>().0 {
        let range = header[0] as usize..header[1] as usize;
        if range.len() / PATH_WORDS <= u32::BITS as usize {
            header[2] = range.step_by(PATH_WORDS).enumerate().fold(0, |mask, (bit, offset)| {
                mask | (u32::from(active[(paths[offset] & !AREA_PATH) as usize]) << bit)
            });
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
    footprint_interval(blocker, point.truncate(), direction.truncate(), near, end, spread)
}

fn footprint_interval(blocker: Blocker, point: Vec2, direction: Vec2, near: f32, end: f32, spread: f32) -> Vec2 {
    let quad = blocker.quad;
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

/// Soften the transition as a live leaf crosses a short ray to a fixed probe.
pub(super) fn probe_visibility(blocker: Blocker, point: Vec3, ray: Vec3, aperture: f32) -> f32 {
    let length = ray.truncate().length();
    if length <= 0.002 {
        return 1.0;
    }
    let spread = aperture / length;
    let interval =
        wall_interval(blocker, point, ray / length, length, spread).clamp(Vec2::splat(-spread), Vec2::splat(spread));
    1.0 - ((interval.y - interval.x) / (2.0 * spread)).clamp(0.0, 1.0)
}

/// Project the footprint crossings onto a vertical strip of the aperture.
fn vertical_interval(blocker: Blocker, point: Vec3, direction: Vec3, end: f32, spread: f32, area: bool) -> Vec2 {
    let quad = blocker.quad;
    let local = quad.local(point.truncate());
    let mut ray = direction.truncate();
    let lateral = if area {
        let lateral = footprint_interval(blocker, point.truncate(), ray, 0.002, end, spread)
            .clamp(Vec2::splat(-spread), Vec2::splat(spread));
        if lateral.x >= lateral.y {
            return EMPTY;
        }
        ray += ray.perp() * f32::midpoint(lateral.x, lateral.y);
        lateral
    } else {
        EMPTY
    };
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
    if area {
        // Keep the horizontal intervals on a common axis so the leaf and jambs
        // can cover one aperture together. The vertical span accounts for light over the leaf.
        let coverage = ((slopes.y - slopes.x) / (2.0 * spread)).clamp(0.0, 1.0);
        return Vec2::splat(f32::midpoint(lateral.x, lateral.y)).lerp(lateral, coverage);
    }
    if blocker.radius <= 0.0 {
        return slopes;
    }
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
    area: bool,
}

impl Occluders<'_> {
    fn get(self, slot: u32) -> Blocker {
        load(self.blockers, load(self.paths, slot as usize) as usize)
    }
}

fn visibility(point: Vec3, target: Vec3, radius: f32, occluders: Occluders<'_>, vertical: bool) -> f32 {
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
        if vertical && (!occluders.area || blocker.moving) {
            vertical_interval(blocker, point, direction, end, spread, occluders.area)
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

#[derive(Clone, Copy)]
struct LightRay {
    target: Vec3,
    radius: f32,
    diffuse: Vec3,
    reflection: Vec3,
    vertical: bool,
}

impl LightRay {
    const NONE: Self =
        Self { target: Vec3::ZERO, radius: 0.0, diffuse: Vec3::ZERO, reflection: Vec3::ZERO, vertical: false };
}

fn window_sun(receiver: Vec3, normal: Vec3, source: Source, sun: Sun) -> LightRay {
    let delta = receiver.truncate() - source.center;
    let depth = -delta.dot(source.outward);
    if depth <= 0.0 {
        return LightRay::NONE;
    }
    let tangent = source.outward.perp();
    let horizontal = sun.direction.truncate();
    let facing = horizontal.dot(source.outward);
    let incidence = normal.dot(sun.direction).max(0.0);
    if facing <= 0.001 || sun.direction.z <= 0.0 || incidence == 0.0 || sun.radiance.max_element() <= 0.0 {
        return LightRay::NONE;
    }
    let along = depth / facing;
    let landing = delta + horizontal * along;
    let margin = source.half_width - landing.dot(tangent).abs();
    let z = receiver.z + along * sun.direction.z;
    let headroom = source.half_height - (z - source.height).abs();
    if margin < -0.08 || headroom < -0.07 {
        return LightRay::NONE;
    }
    let aperture = ((margin + 0.06) / 0.12).clamp(0.0, 1.0);
    let falloff = ((headroom + 0.07) / 0.14).clamp(0.0, 1.0);
    if aperture * falloff == 0.0 {
        return LightRay::NONE;
    }
    let beam = sun.radiance / (sun.radiance.max_element() + 360.0);
    LightRay {
        target: (source.center + landing).extend(z),
        radius: 0.065,
        diffuse: beam * (2.4 * aperture * falloff * incidence),
        ..LightRay::NONE
    }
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
        self.illuminate::<false>(surface, Vec3::Z, true).0
    }

    pub fn illuminate<const REFLECTIONS: bool>(self, surface: Surface, view: Vec3, target: bool) -> (Vec3, Vec3) {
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
            let source = load(sources, (path.x & !AREA_PATH) as usize);
            let color = if REFLECTIONS && !target { source.direct_color } else { source.color };
            let occluders = Occluders {
                span: path.yz(),
                paths,
                blockers: geometry.items,
                area: REFLECTIONS && path.x & AREA_PATH != 0,
            };
            let mut rays = [LightRay::NONE; 5];
            let count;
            if source.half_width > 0.0 {
                if sun.sky.max_element() <= 0.0 && sun.radiance.max_element() <= 0.0 {
                    continue;
                }
                let delta = source.center - point;
                let fade = 1.0 - delta.length_squared().smoothstep(4.45f32.powi(2), WINDOW_REACH.powi(2));
                if fade <= 0.0 {
                    continue;
                }
                let tangent = source.outward.perp();
                let depth = delta.dot(source.outward);
                if depth > 0.0 {
                    let across = (-delta.dot(tangent)).clamp(-source.half_width, source.half_width);
                    let portal = source.center + tangent * across;
                    let falloff = (depth / (depth + 0.12)) * (0.75 / (0.65 + point.distance_squared(portal)));
                    let sky = sun.sky * (falloff / (sun.sky.max_element() + 28.0));
                    let detailed = REFLECTIONS && sky.max_element() > 0.03;
                    let taps = i32::from(detailed);
                    for tap in -taps..=taps {
                        let along = tap as f32 * 0.774_597 * source.half_width;
                        let target = (source.center + tangent * along).extend(source.height);
                        let incoming = (target - receiver).normalize_or_zero();
                        let facing = (surface.normal.dot(incoming) * 0.72 + 0.28).clamp(0.0, 1.0);
                        if facing <= 0.0 {
                            continue;
                        }
                        let weight = match (detailed, tap) {
                            (false, _) => 1.0,
                            (true, 0) => 4.0 / 9.0,
                            (true, _) => 5.0 / 18.0,
                        };
                        rays[(tap + taps) as usize] = LightRay {
                            target,
                            radius: source.half_height,
                            diffuse: sky * (weight * facing * fade),
                            vertical: true,
                            ..LightRay::NONE
                        };
                    }
                    let mut beam = window_sun(receiver, surface.normal, source, sun);
                    beam.diffuse *= fade;
                    rays[3] = beam;
                    if glossy && sun.sky.max_element() > 0.0 {
                        let reach = depth / reflected.truncate().dot(source.outward).max(0.055);
                        let along = ((reflected.truncate() * reach - delta).dot(tangent))
                            .clamp(-source.half_width, source.half_width);
                        let aperture = source.center + tangent * along;
                        let z = (height + reflected.z * reach)
                            .clamp(source.height - source.half_height, source.height + source.half_height);
                        let ray = (aperture - point).extend(z - height);
                        let direction = ray.normalize_or_zero();
                        let sheen = reflected.dot(direction).max(0.0).powi(12) * 0.10;
                        let strength = specular(surface.finish, view, direction) + sheen;
                        if strength > 0.001 {
                            let sky = sun.sky / (sun.sky.max_element() + 28.0);
                            let area =
                                (source.half_width * source.half_height / (0.14 + ray.length_squared())).min(0.88);
                            rays[4] = LightRay {
                                target: aperture.extend(z),
                                radius: 0.14,
                                reflection: sky * (strength * area * 1.6 * fade),
                                ..LightRay::NONE
                            };
                        }
                    }
                }
                count = 5;
            } else if color.max_element() > 0.0 {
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
                let attenuation = fade * beam / (ray.length_squared() + 0.42);
                let irradiance = color * attenuation;
                let strength = irradiance.max_element() * (diffuse_weight + highlight);
                if (REFLECTIONS && strength <= 0.002) || (!REFLECTIONS && attenuation * diffuse_weight <= 0.000_15) {
                    continue;
                }
                if occluders.span.x == occluders.span.y {
                    diffuse += irradiance * diffuse_weight;
                    reflection += irradiance * highlight;
                    continue;
                }
                let reach = ray.truncate().length();
                let blend = reach.smoothstep(source.radius, source.radius * 2.0);
                if blend < 1.0 {
                    let overhead = overhead_visibility(receiver, ray, source.radius, occluders) * (1.0 - blend);
                    diffuse += irradiance * (diffuse_weight * overhead);
                    reflection += irradiance * (highlight * overhead);
                }
                if blend <= 0.0 {
                    continue;
                }
                let detailed = REFLECTIONS && strength > 0.02;
                count = if detailed { 3 } else { 1 };
                let offset = (ray.truncate().normalize_or_zero() * (source.radius * 0.62)).extend(0.0);
                let mut index = 0;
                while index < count {
                    let side = if index == 0 { 0.0 } else { index as f32 * 2.0 - 3.0 };
                    let (radius, weight) = match (detailed, index) {
                        (false, _) => (1.0, 1.0),
                        (true, 0) => (1.0, 0.50),
                        (true, _) => (0.78, 0.25),
                    };
                    let energy = irradiance * (weight * blend);
                    rays[index] = LightRay {
                        target: target + offset * side,
                        radius: source.radius * radius,
                        diffuse: energy * diffuse_weight,
                        reflection: energy * highlight,
                        vertical: true,
                    };
                    index += 1;
                }
            } else {
                continue;
            }
            // Windows, reflections and electric lights share one shadow evaluation path.
            let mut index = 0;
            while index < count {
                let ray = rays[index];
                if ray.radius > 0.0 {
                    let visible = visibility(receiver, ray.target, ray.radius, occluders, ray.vertical);
                    diffuse += ray.diffuse * visible;
                    reflection += ray.reflection * visible;
                }
                index += 1;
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
        let paths = [3, 12, 0, 0, 12, 12, 2, 12, 12, 1 | AREA_PATH, 12, 12];
        let lamp = |level| Source { radius: 0.22, color: Vec3::splat(level), ..Source::default() };
        let on = [lamp(1.0), lamp(1.0), lamp(0.0)];
        let switched = [lamp(0.0), lamp(0.0), lamp(1.0)];
        assert_eq!(active_headers(map, &paths, &on, false), [3, 12, 0b101]);
        assert_eq!(active_headers(map, &paths, &switched, false), [3, 12, 0b010]);
        assert!(activity_changed(&on, &switched));
        assert!(!activity_changed(&on, &[lamp(0.5), lamp(1.0), lamp(0.0)]));
    }

    fn blocker(center: Vec2, size: Vec2, height: f32) -> Blocker {
        let quad = Quad::new(center, size, Vec2::X);
        Blocker { quad, radius: 0.0, heights: vec2(0.0, height), albedo: Vec3::ONE, moving: false }
    }

    fn occluders(blockers: &[Blocker]) -> Occluders<'_> {
        Occluders {
            span: uvec2(0, blockers.len() as u32),
            paths: &[0, 1, 2],
            blockers,
            area: blockers.iter().any(|block| block.moving),
        }
    }

    #[test]
    fn area_penumbra() {
        let wall = blocker(Vec2::X, vec2(0.08, 1.0), 2.4);
        let at =
            |y: f32, target: f32| visibility(vec3(0.0, y, 0.0), vec3(target, 0.0, 0.0), 0.2, occluders(&[wall]), false);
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
        let blockers = [jamb(0.55), jamb(-0.55), Blocker { quad: door.light_footprint(), moving: true, ..jamb(0.0) }];
        let visible = |count| visibility(Vec3::ZERO, vec3(2.0, 0.0, 0.0), 0.2, occluders(&blockers[..count]), false);
        assert!(visible(2) > 0.4);
        assert!(visible(3) < 0.001);
        let res = |y| visibility(vec3(0.0, y, 0.0), vec3(2.0, y, 1.5), 0.2, occluders(&blockers), true);
        for y in [-0.055, -0.045, 0.0, 0.045, 0.055] {
            assert!(res(y) < 0.001, "light through the closed jamb at {y}");
        }
    }

    #[test]
    fn moving_leaf_softens_the_edge_in_both_light_fields() {
        let leaf = Blocker { moving: true, ..blocker(vec2(0.50, 0.0), vec2(0.04, 1.0), 2.0) };
        let near = |y| vec3(0.0, y, 0.0);
        let direct = |y: f32| visibility(near(y), vec3(1.0, y, 1.5), 0.16, occluders(&[leaf]), true);
        let bounce = |y: f32| probe_visibility(leaf, near(y), Vec3::X, 0.16);
        for (blocked, edge, clear) in
            [(direct(0.35), direct(0.50), direct(0.65)), (bounce(0.35), bounce(0.50), bounce(0.65))]
        {
            assert!(blocked < 0.001 && clear > 0.999);
            assert!((0.35..0.65).contains(&edge));
        }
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
            let light = visibility(Vec3::ZERO, Vec3::X * 2.0, 0.4, occluders(&blockers[..count]), false);
            assert!((light - expected).abs() < 0.0001);
        }
    }
}
