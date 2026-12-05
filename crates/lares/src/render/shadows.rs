//! Analytic soft shadows from architectural blockers. Each tile stores only sources and walls
//! whose paths can reach it. The final shade evaluates those paths at the actual receiver point.
use super::{
    Sun,
    granite::specular,
    illumination::{self, Blocker, Map, Source, TILE, slab},
    projection::Surface,
    style::HEIGHT_SCALE,
};
use isthmus::prelude::*;
use isthmus_2d::Rect;

/// A wall can reject an entire tile when every ray from the tile to the source crosses
/// the wall's middle plane inside its span.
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

/// Each tile holds a range of source entries. A source entry holds its index and a range of wall indices.
pub fn paths(map: Map, sources: &[Source], walls: &[(Blocker, Rect, bool)]) -> Vec<UVec3> {
    let mut paths = vec![UVec3::ZERO; (map.tiles.x * map.tiles.y) as usize];
    let emitters: Vec<_> = sources
        .iter()
        .map(|source| {
            let radius = if source.half_width > 0.0 { 0.20 } else { source.radius };
            let half = source.outward.perp().abs() * source.half_width + (radius + 0.08);
            Rect::from_center_size(source.center, half * 2.0)
        })
        .collect();
    let tile_half = Vec2::splat(TILE * 0.5);
    let mut candidates = Vec::with_capacity(walls.len());
    for tile_index in 0..paths.len() {
        let xy = uvec2(tile_index as u32 % map.tiles.x, tile_index as u32 / map.tiles.x);
        let point = map.origin + (xy.as_vec2() + 0.5) * TILE;
        let tile = Rect::from_center_size(point, tile_half * 2.0);
        let begin = paths.len();
        for (index, (source, &emitter)) in sources.iter().zip(&emitters).enumerate() {
            let distance = (source.center - point).length_squared();
            let range = if source.half_width > 0.0 { 5.4 } else { 3.2 };
            if distance > (range + tile_half.length()).powi(2)
                || (source.center - point).dot(source.outward) < -tile_half.length()
                || walls.iter().any(|&(_, wall, static_wall)| static_wall && blocks_tile(tile, emitter, wall))
            {
                continue;
            }
            paths.push(uvec3(index as u32, 0, 0));
        }
        let end = paths.len();
        paths[tile_index] = uvec3(begin as u32, end as u32, 0);
        for slot in begin..end {
            let emitter = emitters[paths[slot].x as usize];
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
            paths[slot].y = paths.len() as u32;
            paths.extend(candidates.iter().map(|&(_, index)| uvec3(index, 0, 0)));
            paths[slot].z = paths.len() as u32;
        }
    }
    paths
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

fn visibility(point: Vec3, target: Vec3, radius: f32, path: UVec3, paths: &[UVec3], blockers: &[Blocker]) -> f32 {
    if path.y == path.z {
        return 1.0;
    }
    let ray = target - point;
    let length = ray.truncate().length();
    let end = length - (radius * 0.5).min(0.10);
    if end <= 0.002 {
        for slot in path.y..path.z {
            let block = blockers[paths[slot as usize].x as usize];
            if illumination::intersect(block, point, ray).0 < 1.0 {
                return 0.0;
            }
        }
        return 1.0;
    }
    let direction = ray / length;
    let spread = radius / length;
    let mut covered = vec2(spread, -spread);
    let mut separate = false;
    for slot in path.y..path.z {
        let blocker = blockers[paths[slot as usize].x as usize];
        let interval =
            wall_interval(blocker, point, direction, end, spread).clamp(Vec2::splat(-spread), Vec2::splat(spread));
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

    // Resolve the union when blockers arrive out of order or leave multiple openings.
    // The connected case above handles most receivers without revisiting the walls.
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
            let blocker = blockers[paths[slot as usize].x as usize];
            let interval = wall_interval(blocker, point, direction, end, spread);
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

/// For nearly vertical rays the horizontal direction is ill-defined. Estimate
/// the emitter disc's coverage in the blocker footprint at the ray's height.
fn overhead_visibility(point: Vec3, ray: Vec3, radius: f32, path: UVec3, paths: &[UVec3], blockers: &[Blocker]) -> f32 {
    let mut covered: f32 = 0.0;
    let ground = ray.truncate();
    for slot in path.y..path.z {
        let block = blockers[paths[slot as usize].x as usize];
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
    paths: &[UVec3],
    blockers: &[Blocker],
) -> f32 {
    let reach = ray.truncate().length();
    let blend = reach.smoothstep(source.radius, source.radius * 2.0);
    let overhead =
        if blend < 1.0 { overhead_visibility(receiver, ray, source.radius, path, paths, blockers) } else { 1.0 };
    if blend <= 0.0 {
        return overhead;
    }
    let target = source.center.extend(source.height);
    let offset = (ray.truncate().normalize_or_zero() * (source.radius * 0.62)).extend(0.0);
    let center = visibility(receiver, target, source.radius, path, paths, blockers);
    let near = visibility(receiver, target - offset, source.radius * 0.78, path, paths, blockers);
    let far = visibility(receiver, target + offset, source.radius * 0.78, path, paths, blockers);
    overhead.lerp(center * 0.50 + (near + far) * 0.25, blend)
}

fn window(
    receiver: Vec3,
    normal: Vec3,
    source: Source,
    sun: Sun,
    path: UVec3,
    paths: &[UVec3],
    blockers: &[Blocker],
) -> Vec3 {
    let point = receiver.truncate();
    let delta = point - source.center;
    let depth = -delta.dot(source.outward);
    if depth <= 0.0 || delta.length_squared() > 29.0 {
        return Vec3::ZERO;
    }
    let tangent = source.outward.perp();
    let across = delta.dot(tangent);
    let portal = source.center + tangent * across.clamp(-source.half_width, source.half_width);
    let sky = sun.sky / (sun.sky.max_element() + 28.0);
    let incoming = (portal.extend(source.height) - receiver).normalize_or_zero();
    let facing_sky = (normal.dot(incoming) * 0.72 + 0.28).clamp(0.0, 1.0);
    let diffuse = sky
        * facing_sky
        * (depth / (depth + 0.12))
        * (0.75 / (0.65 + point.distance_squared(portal)))
        * visibility(receiver, portal.extend(source.height), 0.20, path, paths, blockers);

    let horizontal = sun.direction.truncate();
    let facing = horizontal.dot(source.outward);
    if facing <= 0.001 || sun.direction.z <= 0.0 {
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
    let beam = sun.radiance / (sun.radiance.max_element() + 360.0);
    diffuse
        + beam
            * (2.4 * aperture * falloff * normal.dot(sun.direction).max(0.0))
            * visibility(receiver, (source.center + landing).extend(z), 0.065, path, paths, blockers)
}

pub fn incident(
    map: Map,
    paths: &[UVec3],
    blockers: &[Blocker],
    sources: &[Source],
    point: Vec3,
    normal: Vec3,
    sun: Sun,
) -> Vec3 {
    let surface = Surface { receiver: point.truncate(), height: point.z * HEIGHT_SCALE, normal, ..Surface::EMPTY };
    evaluate(map, paths, blockers, sources, surface, Vec3::Z, sun).0
}

pub fn evaluate(
    map: Map,
    paths: &[UVec3],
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
    let bounds = paths[tile as usize];
    let normal = surface.finish.truncate();
    let reflected = normal * (2.0 * normal.dot(view)) - view;
    let height = surface.height / HEIGHT_SCALE;
    let receiver = point.extend(height + surface.normal.z * 0.004);
    let glossy = surface.finish.w > 0.0;
    let mut diffuse = Vec3::ZERO;
    let mut reflection = Vec3::ZERO;
    for slot in bounds.x..bounds.y {
        let path = paths[slot as usize];
        let source = sources[path.x as usize];
        if source.half_width > 0.0 {
            diffuse += window(receiver, surface.normal, source, sun, path, paths, blockers);
            if !glossy {
                continue;
            }
            let delta = source.center - point;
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
                    * (strength * area * 1.6)
                    * visibility(receiver, aperture.extend(z), 0.14, path, paths, blockers);
            }
        } else if source.color.max_element() > 0.0 {
            let target = source.center.extend(source.height);
            let ray = target - receiver;
            let distance = ray.length_squared();
            let direction = ray.normalize_or_zero();
            let fade = (1.0 - ray.truncate().length_squared() / 10.24).max(0.0);
            let beam = if source.beam_exponent > 0.0 { direction.z.max(0.0).powf(source.beam_exponent) } else { 1.0 };
            let diffuse_weight = surface.normal.dot(direction).max(0.0);
            let highlight = if glossy { specular(surface.finish, view, direction) } else { 0.0 };
            if beam * fade > 0.0001 && (diffuse_weight > 0.0 || highlight > 0.001) {
                let visible = electric_visibility(receiver, ray, source, path, paths, blockers);
                let irradiance = source.color * (visible * fade * beam / (distance + 0.42));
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

    fn blocker(mark: Mark) -> Blocker {
        Blocker { quad: mark.light_footprint(), radius: mark.radius, heights: vec2(0.0, 2.4), albedo: mark.color }
    }

    #[test]
    fn an_overhead_bulb_softens_the_shadow_at_a_furniture_edge() {
        let mark =
            Mark::new(Object::new(Kind::Bed, vec3(0.0, 0.0, 0.35), vec3(1.0, 1.0, 0.7), Material::Wood), FURNITURE);
        let block = Blocker { heights: vec2(0.0, 0.7), ..blocker(mark) };
        let visibility = |x| {
            overhead_visibility(vec3(x, 0.0, 0.0), vec3(0.0, 0.0, 2.4), 0.22, uvec3(0, 0, 1), &[UVec3::ZERO], &[block])
        };
        assert!(visibility(0.40) < 0.001);
        assert!((visibility(0.50) - 0.5).abs() < 0.001);
        assert!((0.5..1.0).contains(&visibility(0.53)));
        assert!(visibility(0.60) > 0.999);
    }

    #[test]
    fn a_tile_is_hidden_only_if_the_whole_source_is_behind_the_wall() {
        let tile = Rect::from_center_size(Vec2::ZERO, Vec2::splat(0.48));
        let source = Rect::from_center_size(vec2(2.0, 0.1), Vec2::splat(0.6));
        let wall = Rect::from_center_size(vec2(1.0, 0.0), vec2(0.08, 1.5));
        assert!(blocks_tile(tile, source, wall));
        assert!(!blocks_tile(tile, source, Rect::from_center_size(vec2(1.0, -0.17), vec2(0.08, 0.6))));
    }

    #[test]
    fn an_area_source_has_a_continuous_penumbra_and_ignores_walls_behind_it() {
        let wall = Mark::new(Object::new(Kind::Box, vec3(1.0, 0.0, 0.0), vec3(0.08, 1.0, 2.4), Material::Paint), WALL);
        let path = UVec3::new(0, 0, 1);
        let at = |y: f32, target: f32| {
            visibility(vec3(0.0, y, 0.0), vec3(target, 0.0, 0.0), 0.2, path, &[UVec3::ZERO], &[blocker(wall)])
        };
        assert!(at(0.0, 2.0) < 0.001);
        let penumbra = at(1.0, 2.0);
        assert!(penumbra > 0.20 && penumbra < 0.80);
        assert!(at(1.50, 2.0) > 0.999);
        assert!(at(0.0, 0.85) > 0.999);
    }

    #[test]
    fn a_closed_door_and_both_jambs_cover_the_same_emitter() {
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
        let indices = [UVec3::ZERO, UVec3::new(1, 0, 0), UVec3::new(2, 0, 0)];
        let visible =
            |count| visibility(Vec3::ZERO, vec3(2.0, 0.0, 0.0), 0.2, UVec3::new(0, 0, count), &indices, &blockers);
        assert!(visible(2) > 0.4);
        assert!(visible(3) < 0.001);
    }

    #[test]
    fn a_low_obstacle_shadows_a_low_source_but_not_a_ceiling_source() {
        let mark =
            Mark::new(Object::new(Kind::Box, vec3(1.0, 0.0, 0.0), vec3(0.20, 1.0, 0.24), Material::Wood), FURNITURE);
        let block = Blocker { heights: vec2(0.0, 0.24), ..blocker(mark) };
        let path = uvec3(0, 0, 1);
        let visibility_at =
            |height| visibility(Vec3::ZERO, vec3(2.0, 0.0, height), 0.2, path, &[UVec3::ZERO], &[block]);
        assert!(visibility_at(0.10) < 0.001);
        assert!(visibility_at(2.40) > 0.999);
    }

    #[test]
    fn circular_shadow_uses_the_tangent_instead_of_the_box_corner() {
        let span = circle_interval(Vec2::X, 0.50, 0.002, 2.0);
        let tangent = 0.5 / 0.75f32.sqrt();
        assert!(span.distance(vec2(-tangent, tangent)) < 0.0001);
    }
}
