//! Analytic soft shadows from architectural blockers. Each tile stores only sources and walls
//! whose paths can reach it. The final shade evaluates those paths at the actual receiver point.
use super::{
    Sun,
    granite::specular,
    illumination::{Map, Source, TILE},
    projection::Surface,
    style::{Mark, WALL},
};
use isthmus::prelude::*;
use isthmus_2d::{Quad, Rect};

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
pub fn paths(map: Map, sources: &[Source], marks: &[(Mark, f32)]) -> Vec<UVec3> {
    let mut paths = vec![UVec3::ZERO; (map.tiles.x * map.tiles.y) as usize];
    let walls: Vec<_> = marks
        .iter()
        .enumerate()
        .filter(|(_, (mark, _))| mark.blocks_light())
        .map(|(i, (mark, reach))| {
            let bounds = if *reach >= 0.0 {
                Rect::from_center_size(mark.quad.center, Vec2::splat(mark.quad.size.length() + 2.0 * reach))
            } else {
                Rect::from(mark.light_footprint())
            };
            (i as u32, bounds)
        })
        .collect();
    let tile_half = Vec2::splat(TILE * 0.5);
    for y in 0..map.tiles.y {
        for x in 0..map.tiles.x {
            let point = map.origin + (vec2(x as f32, y as f32) + 0.5) * TILE;
            let tile = Rect::new(point - tile_half, point + tile_half);
            let begin = paths.len();
            for (index, source) in sources.iter().enumerate() {
                let range = if source.half_width > 0.0 { 5.4 } else { 3.2 };
                let delta = source.center - point;
                if delta.length() > range + tile_half.length() || delta.dot(source.outward) < -tile_half.length() {
                    continue;
                }
                // Include the whole window aperture, soft emitter, and endpoint bias.
                let reach = Vec2::splat(source.half_width + 0.30);
                let emitter = Rect::new(source.center - reach, source.center + reach);
                if walls.iter().any(|&(index, wall)| {
                    let (mark, reach) = marks[index as usize];
                    reach < 0.0 && mark.layer == WALL && blocks_tile(tile, emitter, wall)
                }) {
                    continue;
                }
                paths.push(UVec3::new(index as u32, 0, 0));
            }
            let end = paths.len();
            paths[(y * map.tiles.x + x) as usize] = UVec3::new(begin as u32, end as u32, 0);
            for slot in begin..end {
                let source = sources[paths[slot].x as usize];
                let delta = source.center - point;
                let direction = delta.normalize_or_zero();
                let across = direction.perp();
                let pad = tile_half.length().max(source.half_width + 0.30);
                let bounds = Rect::new(point.min(source.center), point.max(source.center)).expanded(pad);
                let wall_start = paths.len() as u32;
                for &(index, wall) in &walls {
                    let center = (wall.min + wall.max) * 0.5;
                    let half = (wall.max - wall.min) * 0.5;
                    if wall.min.cmple(bounds.max).all()
                        && wall.max.cmpge(bounds.min).all()
                        && (center - point).dot(across).abs() <= pad + half.dot(across.abs())
                    {
                        paths.push(UVec3::new(index, 0, 0));
                    }
                }
                paths[slot].y = wall_start;
                paths[slot].z = paths.len() as u32;
            }
        }
    }
    paths
}

/// Projects a wall edge onto the apparent width of the emitter, clipping at the receiver and source.
fn edge(a: Vec2, b: Vec2, end: f32) -> Vec2 {
    let lo = 0.002;
    if a.x.max(b.x) < lo || a.x.min(b.x) > end {
        return vec2(f32::MAX, f32::MIN);
    }
    let from = if a.x < lo || a.x > end { (a.x.clamp(lo, end) - a.x) / (b.x - a.x) } else { 0.0 };
    let to = if b.x < lo || b.x > end { (b.x.clamp(lo, end) - a.x) / (b.x - a.x) } else { 1.0 };
    let first = a.lerp(b, from);
    let last = a.lerp(b, to);
    let slopes = vec2(first.y / first.x.max(lo), last.y / last.x.max(lo));
    vec2(slopes.min_element(), slopes.max_element())
}

fn wall_interval(quad: Quad, point: Vec2, direction: Vec2, end: f32, spread: f32) -> Vec2 {
    let across = direction.perp();
    let half = quad.size * 0.5;
    let relative = quad.center - point;
    let project = |p: Vec2| vec2(p.dot(direction), p.dot(across));
    let center = project(relative);
    let x = project(quad.axis * half.x);
    let y = project(quad.axis.perp() * half.y);
    let extent = x.abs() + y.abs();
    if center.x + extent.x < 0.002
        || center.x - extent.x > end
        || center.y.abs() > extent.y + spread * (center.x + extent.x).min(end)
    {
        return vec2(f32::MAX, f32::MIN);
    }
    let a = center - x - y;
    let b = center + x - y;
    let c = center + x + y;
    let d = center - x + y;
    if center.x - extent.x >= 0.002 && center.x + extent.x <= end {
        let angles = vec4(a.y / a.x, b.y / b.x, c.y / c.x, d.y / d.x);
        return vec2(angles.min_element(), angles.max_element());
    }
    let ab = edge(a, b, end);
    let bc = edge(b, c, end);
    let cd = edge(c, d, end);
    let da = edge(d, a, end);
    vec2(ab.x.min(bc.x).min(cd.x).min(da.x), ab.y.max(bc.y).max(cd.y).max(da.y))
}

fn visibility(point: Vec2, target: Vec2, radius: f32, path: UVec3, paths: &[UVec3], marks: &[Mark]) -> f32 {
    let ray = target - point;
    let length = ray.length();
    let end = length - (radius * 0.5).min(0.10);
    if end <= 0.002 {
        return 1.0;
    }
    let direction = ray / length;
    let spread = radius / length;
    let mut covered = vec2(spread, -spread);
    let mut separate = false;
    for slot in path.y..path.z {
        let quad = marks[paths[slot as usize].x as usize].light_footprint();
        let interval =
            wall_interval(quad, point, direction, end, spread).clamp(Vec2::splat(-spread), Vec2::splat(spread));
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
            let quad = marks[paths[slot as usize].x as usize].light_footprint();
            let interval = wall_interval(quad, point, direction, end, spread);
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

fn window(point: Vec2, source: Source, sun: Sun, path: UVec3, paths: &[UVec3], marks: &[Mark]) -> Vec3 {
    let delta = point - source.center;
    let depth = -delta.dot(source.outward);
    if depth <= 0.0 || delta.length_squared() > 29.0 {
        return Vec3::ZERO;
    }
    let tangent = source.outward.perp();
    let across = delta.dot(tangent);
    let portal = source.center + tangent * across.clamp(-source.half_width, source.half_width);
    let sky = sun.sky / (sun.sky.max_element() + 28.0);
    let diffuse = sky
        * (depth / (depth + 0.12))
        * (0.75 / (0.65 + point.distance_squared(portal)))
        * visibility(point, portal, 0.20, path, paths, marks);

    let horizontal = sun.direction.truncate();
    let facing = horizontal.dot(source.outward);
    if facing <= 0.001 || sun.direction.z <= 0.0 {
        return diffuse;
    }
    let along = depth / facing;
    let landing = delta + horizontal * along;
    let margin = source.half_width - landing.dot(tangent).abs();
    let max_depth = (1.85 / sun.direction.z).min(6.0);
    if margin < -0.08 || along > max_depth {
        return diffuse;
    }
    let aperture = ((margin + 0.06) / 0.12).clamp(0.0, 1.0);
    let falloff = ((max_depth - along) * 1.6).clamp(0.0, 1.0);
    let beam = sun.radiance / (sun.radiance.max_element() + 360.0);
    diffuse
        + beam
            * (2.4 * aperture * falloff * facing.sqrt())
            * visibility(point, source.center + landing, 0.065, path, paths, marks)
}

pub fn direct(map: Map, paths: &[UVec3], marks: &[Mark], sources: &[Source], point: Vec2, sun: Sun) -> Vec3 {
    let tile = map.tile(point);
    if tile >= map.tiles.x * map.tiles.y {
        return Vec3::ZERO;
    }
    let bounds = paths[tile as usize];
    let mut color = Vec3::ZERO;
    for slot in bounds.x..bounds.y {
        let path = paths[slot as usize];
        let source = sources[path.x as usize];
        if source.half_width > 0.0 {
            color += window(point, source, sun, path, paths, marks);
        } else if source.color.max_element() > 0.0 {
            let distance = point.distance_squared(source.center);
            let fade = (1.0 - distance / 10.24).clamp(0.0, 1.0);
            if fade > 0.0 {
                let attenuation = fade * fade / (distance + 0.42);
                color +=
                    source.color * attenuation * visibility(point, source.center, source.radius, path, paths, marks);
            }
        }
    }
    color
}

pub fn reflection(
    map: Map,
    paths: &[UVec3],
    marks: &[Mark],
    sources: &[Source],
    surface: Surface,
    view: Vec3,
    sun: Sun,
) -> Vec3 {
    let point = surface.receiver;
    let tile = map.tile(point);
    if tile >= map.tiles.x * map.tiles.y {
        return Vec3::ZERO;
    }
    let bounds = paths[tile as usize];
    let normal = surface.finish.truncate();
    let reflected = normal * (2.0 * normal.dot(view)) - view;
    let height = surface.height / 0.19;
    let mut color = Vec3::ZERO;
    for slot in bounds.x..bounds.y {
        let path = paths[slot as usize];
        let source = sources[path.x as usize];
        if source.half_width > 0.0 {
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
                color += sky * (strength * area * 1.6) * visibility(point, aperture, 0.14, path, paths, marks);
            }
        } else if source.color.max_element() > 0.0 && source.height > height {
            let delta = (source.center - point).extend(source.height - height);
            let strength = specular(surface.finish, view, delta.normalize_or_zero());
            if strength > 0.001 {
                let irradiance = source.color * (0.68 / (delta.length_squared() + 0.38));
                color += irradiance * strength * visibility(point, source.center, source.radius, path, paths, marks);
            }
        }
    }
    color
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        home::{Kind, Material, Object},
        render::style::{FURNITURE, WALL},
    };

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
        let at = |y: f32, target: f32| visibility(vec2(0.0, y), vec2(target, 0.0), 0.2, path, &[UVec3::ZERO], &[wall]);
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
        let marks = [jamb(0.55), jamb(-0.55), door];
        let indices = [UVec3::ZERO, UVec3::new(1, 0, 0), UVec3::new(2, 0, 0)];
        let visible = |count| visibility(Vec2::ZERO, vec2(2.0, 0.0), 0.2, UVec3::new(0, 0, count), &indices, &marks);
        assert!(visible(2) > 0.4);
        assert!(visible(3) < 0.001);
    }
}
