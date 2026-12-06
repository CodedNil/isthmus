//! Analytic soft shadows with tile-binned lights and blockers.
use super::{
    Sun,
    granite::specular,
    illumination::{self, Blocker, Map, Source, TILE, slab},
    projection::Surface,
    style::HEIGHT_SCALE,
};
use isthmus::prelude::*;
use isthmus_2d::Rect;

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

#[expect(clippy::missing_const_for_fn, reason = "shader slice loads are runtime operations")]
fn path_at(paths: &[u32], offset: usize) -> UVec3 {
    uvec3(paths[offset], paths[offset + 1], paths[offset + 2])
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
            let half = (emitter.max - emitter.min) * 0.5;
            let across = (center - point).normalize_or_zero().perp();
            let width = tile_half.max(half).dot(across.abs());
            let bounds = Rect::new(tile.min.min(emitter.min), tile.max.max(emitter.max));
            candidates.clear();
            for (index, &(_, wall, _)) in walls.iter().enumerate() {
                let offset = (wall.min + wall.max) * 0.5 - point;
                let half = (wall.max - wall.min) * 0.5;
                if wall.min.cmple(bounds.max).all()
                    && wall.max.cmpge(bounds.min).all()
                    && offset.dot(across).abs() <= width + half.dot(across.abs())
                {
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
        return vec2(f32::MAX, f32::MIN);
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
        return vec2(f32::MAX, f32::MIN);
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
    let mut bounds = vec2(horizontal.x.min(vertical.x), horizontal.y.max(vertical.y));
    for i in 0..4 {
        let sx = (i & 1) as f32 * 2.0 - 1.0;
        let sy = (i >> 1) as f32 * 2.0 - 1.0;
        let corner = circle_interval(center + a * sx + b * sy, radius, near, end);
        bounds = vec2(bounds.x.min(corner.x), bounds.y.max(corner.y));
    }
    bounds
}

fn circle_interval(center: Vec2, radius: f32, near: f32, end: f32) -> Vec2 {
    let low = (center.x - radius).max(near);
    let high = (center.x + radius).min(end);
    if low >= high {
        return vec2(f32::MAX, f32::MIN);
    }
    let rim = |x: f32| (radius * radius - (x - center.x).powi(2)).max(0.0).sqrt();
    let a = vec2(center.y - rim(low), center.y + rim(low)) / low;
    let b = vec2(center.y - rim(high), center.y + rim(high)) / high;
    let mut bounds = vec2(a.x.min(b.x), a.y.max(b.y));
    let distance = center.length_squared();
    let r2 = radius * radius;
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
        return vec2(f32::MAX, f32::MIN);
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
    let x = slab(local.x, local_ray.x, -half.x, half.x);
    let y = slab(local.y, local_ray.y, -half.y, half.y);
    let mut span = vec2(x.x.max(y.x).max(0.002), x.y.min(y.y).min(end));
    if span.x >= span.y {
        return vec2(f32::MAX, f32::MIN);
    }
    if blocker.radius > 0.0 {
        let rounded = illumination::rounded_span(local, -local_ray, half - blocker.radius, blocker.radius);
        span = vec2(span.x.max(rounded.x), span.y.min(rounded.y));
        if span.x >= span.y {
            return vec2(f32::MAX, f32::MIN);
        }
    }
    let heights = blocker.heights - point.z;
    let a = heights / span.x;
    let b = heights / span.y;
    let slopes = (vec2(a.x.min(b.x), a.y.max(b.y)) - direction.z).clamp(Vec2::splat(-spread), Vec2::splat(spread));
    if blocker.radius <= 0.0 {
        return slopes;
    }
    // Taper each strip near a rounded silhouette so lateral samples blend together.
    let middle = point.truncate() + ray * f32::midpoint(span.x, span.y);
    let coverage = (-illumination::footprint_distance(blocker, middle)).smoothstep(0.0, 0.09);
    Vec2::splat(f32::midpoint(slopes.x, slopes.y)).lerp(slopes, coverage)
}

fn visibility<const VERTICAL: bool>(
    point: Vec3,
    target: Vec3,
    radius: f32,
    path: UVec3,
    paths: &[u32],
    blockers: &[Blocker],
) -> f32 {
    if path.y == path.z {
        return 1.0;
    }
    let ray = target - point;
    let length = ray.truncate().length();
    let end = length - (radius * 0.5).min(0.10);
    if end <= 0.002 {
        for slot in path.y..path.z {
            let block = blockers[paths[slot as usize] as usize];
            if illumination::intersect::<true>(block, point, ray).0 < 1.0 {
                return 0.0;
            }
        }
        return 1.0;
    }
    let direction = ray / length;
    let spread = radius / length;
    let interval_at = |slot: u32| {
        let blocker = blockers[paths[slot as usize] as usize];
        if VERTICAL {
            vertical_interval(blocker, point, direction, end, spread)
        } else {
            wall_interval(blocker, point, direction, end, spread)
        }
    };
    let mut covered = vec2(spread, -spread);
    let mut separate = false;
    for slot in path.y..path.z {
        let interval = interval_at(slot).clamp(Vec2::splat(-spread), Vec2::splat(spread));
        if interval.x >= interval.y {
            continue;
        }
        if covered.x > covered.y || interval.x <= covered.y && interval.y >= covered.x {
            covered = vec2(covered.x.min(interval.x), covered.y.max(interval.y));
        } else {
            separate = true;
        }
        if covered.x <= -spread && covered.y >= spread {
            return 0.0;
        }
    }
    if !separate {
        return 1.0 - (covered.y - covered.x).max(0.0) / (2.0 * spread);
    }

    // Resolve disconnected blocker intervals exactly.
    let mut cursor = -spread;
    let mut open = 0.0;
    // Each iteration passes at least one interval endpoint or reaches the emitter edge.
    for _ in 0..=(2 * (path.z - path.y)) {
        if cursor >= spread {
            break;
        }
        let mut furthest = cursor;
        let mut next = spread;
        for slot in path.y..path.z {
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
fn overhead_visibility(point: Vec3, ray: Vec3, radius: f32, path: UVec3, paths: &[u32], blockers: &[Blocker]) -> f32 {
    let mut covered: f32 = 0.0;
    let ground = ray.truncate();
    for slot in path.y..path.z {
        let block = blockers[paths[slot as usize] as usize];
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

fn electric_visibility(
    receiver: Vec3,
    ray: Vec3,
    source: Source,
    path: UVec3,
    paths: &[u32],
    blockers: &[Blocker],
) -> f32 {
    if path.y == path.z {
        return 1.0;
    }
    let reach = ray.truncate().length();
    let blend = reach.smoothstep(source.radius, source.radius * 2.0);
    let overhead =
        if blend < 1.0 { overhead_visibility(receiver, ray, source.radius, path, paths, blockers) } else { 1.0 };
    if blend <= 0.0 {
        return overhead;
    }
    let target = source.center.extend(source.height);
    let offset = (ray.truncate().normalize_or_zero() * (source.radius * 0.62)).extend(0.0);
    // Use one ray evaluator in the compiled shader for the three aperture samples.
    let mut center = 0.0;
    let mut sides = 0.0;
    for index in 0..3 {
        let (position, radius) = if index == 0 {
            (target, source.radius)
        } else {
            let position = if index == 1 { target - offset } else { target + offset };
            (position, source.radius * 0.78)
        };
        let coverage = visibility::<false>(receiver, position, radius, path, paths, blockers);
        if index == 0 {
            center = coverage;
        } else {
            sides += coverage;
        }
    }
    overhead.lerp(center * 0.50 + sides * 0.25, blend)
}

fn window(
    receiver: Vec3,
    normal: Vec3,
    source: Source,
    sun: Sun,
    path: UVec3,
    paths: &[u32],
    blockers: &[Blocker],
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
    let sky = sun.sky / (sun.sky.max_element() + 28.0);
    let mut sky_visibility = 0.0;
    for tap in -1..=1 {
        let along = tap as f32 * 0.774_597 * source.half_width;
        let target = (source.center + tangent * along).extend(source.height);
        let incoming = (target - receiver).normalize_or_zero();
        let facing = (normal.dot(incoming) * 0.72 + 0.28).clamp(0.0, 1.0);
        if facing > 0.0 {
            let weight = if tap == 0 { 4.0 / 9.0 } else { 5.0 / 18.0 };
            sky_visibility +=
                weight * facing * visibility::<true>(receiver, target, source.half_height, path, paths, blockers);
        }
    }
    let diffuse = sky * sky_visibility * (depth / (depth + 0.12)) * (0.75 / (0.65 + point.distance_squared(portal)));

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
            * visibility::<false>(receiver, (source.center + landing).extend(z), 0.065, path, paths, blockers)
}

pub fn incident(
    map: Map,
    paths: &[u32],
    blockers: &[Blocker],
    sources: &[Source],
    point: Vec3,
    normal: Vec3,
    sun: Sun,
) -> Vec3 {
    let surface = Surface { receiver: point.truncate(), height: point.z * HEIGHT_SCALE, normal, ..Surface::EMPTY };
    lighting::<false>(map, paths, blockers, sources, surface, Vec3::Z, sun).0
}

pub fn evaluate(
    map: Map,
    paths: &[u32],
    blockers: &[Blocker],
    sources: &[Source],
    surface: Surface,
    view: Vec3,
    sun: Sun,
) -> (Vec3, Vec3) {
    lighting::<true>(map, paths, blockers, sources, surface, view, sun)
}

fn lighting<const REFLECTIONS: bool>(
    map: Map,
    paths: &[u32],
    blockers: &[Blocker],
    sources: &[Source],
    surface: Surface,
    view: Vec3,
    sun: Sun,
) -> (Vec3, Vec3) {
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
        let source = sources[path.x as usize];
        if source.half_width > 0.0 {
            if sun.sky.max_element() <= 0.0 && sun.radiance.max_element() <= 0.0 {
                continue;
            }
            let delta = source.center - point;
            let fade = 1.0 - delta.length_squared().smoothstep(4.45f32.powi(2), WINDOW_REACH.powi(2));
            if fade <= 0.0 {
                continue;
            }
            diffuse += window(receiver, surface.normal, source, sun, path, paths, blockers) * fade;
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
                    * visibility::<false>(receiver, aperture.extend(z), 0.14, path, paths, blockers);
            }
        } else if source.color.max_element() > 0.0 {
            let target = source.center.extend(source.height);
            let ray = target - receiver;
            let fade = (1.0 - ray.truncate().length_squared() / 10.24).max(0.0);
            if fade <= 0.0001 || (source.beam_exponent > 0.0 && ray.z <= 0.0) {
                continue;
            }
            let direction = ray.normalize_or_zero();
            let beam = if source.beam_exponent > 0.0 { direction.z.max(0.0).powf(source.beam_exponent) } else { 1.0 };
            let diffuse_weight = surface.normal.dot(direction).max(0.0);
            let highlight = if glossy { specular(surface.finish, view, direction) } else { 0.0 };
            if beam * fade > 0.0001 && (diffuse_weight > 0.0 || highlight > 0.001) {
                let visible = electric_visibility(receiver, ray, source, path, paths, blockers);
                let irradiance = source.color * (visible * fade * beam / (ray.length_squared() + 0.42));
                diffuse += irradiance * diffuse_weight;
                reflection += irradiance * (0.179 * highlight);
            }
        }
    }
    (diffuse, reflection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        home::{Kind, Material, Object},
        render::style::{FURNITURE, Mark, WALL},
    };
    use isthmus_2d::Quad;

    #[test]
    fn source_masks() {
        let map = Map { origin: Vec2::ZERO, size: Vec2::ONE, tiles: UVec2::ONE, probes: UVec2::ONE };
        let paths = [3, 12, 0, 0, 12, 12, 2, 12, 12, 1, 12, 12];
        let lamp = |level| Source {
            center: Vec2::ZERO,
            outward: Vec2::ZERO,
            half_width: 0.0,
            height: 2.0,
            half_height: 0.0,
            radius: 0.22,
            beam_exponent: 0.0,
            color: Vec3::splat(level),
        };
        let on = [lamp(1.0), lamp(1.0), lamp(0.0)];
        let switched = [lamp(0.0), lamp(0.0), lamp(1.0)];
        assert_eq!(active_headers(map, &paths, &on), [3, 12, 0b101]);
        assert_eq!(active_headers(map, &paths, &switched), [3, 12, 0b010]);
        assert!(activity_changed(&on, &switched));
        assert!(!activity_changed(&on, &[lamp(0.5), lamp(1.0), lamp(0.0)]));
    }

    fn blocker(mark: Mark) -> Blocker {
        Blocker { quad: mark.light_footprint(), radius: mark.radius, heights: vec2(0.0, 2.4), albedo: mark.color }
    }

    #[test]
    fn overhead_shadow() {
        let mark =
            Mark::new(Object::new(Kind::Bed, vec3(0.0, 0.0, 0.35), vec3(1.0, 1.0, 0.7), Material::Wood), FURNITURE);
        let block = Blocker { heights: vec2(0.0, 0.7), ..blocker(mark) };
        let visibility =
            |x| overhead_visibility(vec3(x, 0.0, 0.0), vec3(0.0, 0.0, 2.4), 0.22, uvec3(0, 0, 1), &[0], &[block]);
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
        let wall = Mark::new(Object::new(Kind::Box, vec3(1.0, 0.0, 0.0), vec3(0.08, 1.0, 2.4), Material::Paint), WALL);
        let path = UVec3::new(0, 0, 1);
        let at = |y: f32, target: f32| {
            visibility::<false>(vec3(0.0, y, 0.0), vec3(target, 0.0, 0.0), 0.2, path, &[0], &[blocker(wall)])
        };
        assert!(at(0.0, 2.0) < 0.001);
        let penumbra = at(1.0, 2.0);
        assert!(penumbra > 0.20 && penumbra < 0.80);
        assert!(at(1.50, 2.0) > 0.999);
        assert!(at(0.0, 0.85) > 0.999);
    }

    #[test]
    fn closed_door() {
        let jamb =
            |y| Mark::new(Object::new(Kind::Box, vec3(1.0, y, 0.0), vec3(0.10, 1.0, 2.4), Material::Paint), WALL);
        let door = Mark::new(
            Object {
                rotation: Vec2::X,
                ..Object::new(Kind::Door, vec3(1.0, 0.0, 1.0), vec3(0.10, 0.044, 2.0), Material::Wood)
            },
            FURNITURE,
        );
        let blockers = [jamb(0.55), jamb(-0.55), door].map(blocker);
        let indices = [0, 1, 2];
        let visible = |count| {
            visibility::<false>(Vec3::ZERO, vec3(2.0, 0.0, 0.0), 0.2, UVec3::new(0, 0, count), &indices, &blockers)
        };
        assert!(visible(2) > 0.4);
        assert!(visible(3) < 0.001);
    }

    #[test]
    fn low_blocker() {
        let mark =
            Mark::new(Object::new(Kind::Box, vec3(1.0, 0.0, 0.0), vec3(0.20, 1.0, 0.24), Material::Wood), FURNITURE);
        let block = Blocker { heights: vec2(0.0, 0.24), ..blocker(mark) };
        let path = uvec3(0, 0, 1);
        let visibility_at = |height| visibility::<false>(Vec3::ZERO, vec3(2.0, 0.0, height), 0.2, path, &[0], &[block]);
        assert!(visibility_at(0.10) < 0.001);
        assert!(visibility_at(2.40) > 0.999);
    }

    #[test]
    fn circular_shadow() {
        let span = circle_interval(Vec2::X, 0.50, 0.002, 2.0);
        let tangent = 0.5 / 0.75f32.sqrt();
        assert!(span.distance(vec2(-tangent, tangent)) < 0.0001);

        let table = Blocker {
            quad: Quad::new(Vec2::X, Vec2::splat(0.5), Vec2::X),
            heights: vec2(0.0, 0.48),
            radius: 0.25,
            albedo: Vec3::ONE,
        };
        let aperture = Source {
            center: Vec2::X * 2.0,
            outward: Vec2::X,
            half_width: 0.28,
            half_height: 0.5,
            height: 1.0,
            radius: 0.0,
            beam_exponent: 0.0,
            color: Vec3::ZERO,
        };
        let sky = Sun { direction: Vec3::X, radiance: Vec3::ZERO, sky: Vec3::splat(28.0) };
        let clear = window(Vec3::ZERO, Vec3::Z, aperture, sky, uvec3(0, 0, 0), &[], &[]);
        let shade_at = |height| {
            let table = Blocker { heights: vec2(0.0, height), ..table };
            window(Vec3::ZERO, Vec3::Z, aperture, sky, uvec3(0, 0, 1), &[0], &[table]).x
        };
        let shaded = shade_at(0.48);
        assert!(shaded > 0.0 && shaded < clear.x * 0.5);
        assert!(shade_at(0.47) > shaded && shaded > shade_at(0.49));
    }
}
