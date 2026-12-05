//! Floors and walls cut directly in the plan plane.
use crate::{
    home::{Kind, Material, Object, Room, Walls},
    render::{DOOR_HEIGHT, EXTERIOR_WALL_THICKNESS, WALL_HEIGHT, WALL_THICKNESS},
};
use isthmus::glam::{Vec2, Vec3, Vec4, vec2};
use isthmus_2d::Rect;

pub fn origin(rooms: &[Room]) -> Vec2 {
    let vertices = rooms.iter().flat_map(|r| r.outline.iter().map(|p| r.position + *p));
    let min = vertices.clone().fold(Vec2::splat(f32::MAX), Vec2::min);
    let max = vertices.fold(Vec2::splat(f32::MIN), Vec2::max);
    if min.x <= max.x { (min + max) * 0.5 } else { Vec2::ZERO }
}

pub fn world(point: Vec2, origin: Vec2) -> Vec2 {
    (point - origin) * vec2(1.0, -1.0)
}

pub fn place(room: &Room, item: Object, origin: Vec2) -> Object {
    Object { pos: world(room.position + item.pos.truncate(), origin).extend(item.pos.z + item.size.z * 0.5), ..item }
}

/// Distances from a plant to the nearby faces in -X, -Y, +X and +Y.
pub fn plant_clearance(center: Vec2, radius: f32, walls: &[Object]) -> Vec4 {
    let mut clearance = Vec4::splat(f32::MAX);
    for wall in walls {
        let half = wall.size.truncate() * 0.5;
        let near = wall.pos.truncate() - center - half;
        let far = wall.pos.truncate() - center + half;
        for axis in 0..2 {
            let tangent = 1 - axis;
            if near[tangent] >= radius || far[tangent] <= -radius {
                continue;
            }
            if near[axis] >= 0.0 {
                clearance[axis + 2] = clearance[axis + 2].min(near[axis]);
            } else if far[axis] <= 0.0 {
                clearance[axis] = clearance[axis].min(-far[axis]);
            }
        }
    }
    clearance
}

const fn solid(center: Vec3, size: Vec3, material: Material) -> Object {
    Object::new(Kind::Box, center, size, material)
}

/// Partition the wall and cut edges into cells, then merge occupied cells into wall runs.
fn wall_runs(walls: &[Rect], cuts: &[Rect]) -> Vec<Object> {
    let edges = |axis: usize| {
        let mut edges: Vec<_> = walls.iter().chain(cuts).flat_map(|rect| [rect.min[axis], rect.max[axis]]).collect();
        edges.sort_by(f32::total_cmp);
        // Different rooms can author the same edge with slightly different float arithmetic.
        edges.dedup_by(|a, b| (*a - *b).abs() < 0.000_1);
        edges
    };
    let xs = edges(0);
    let ys = edges(1);
    let width = xs.len().saturating_sub(1);
    let contains = |rect: &Rect, point: Vec2| point.cmpgt(rect.min).all() && point.cmplt(rect.max).all();
    let mut occupied = Vec::with_capacity(width * ys.len().saturating_sub(1));
    for y in ys.windows(2) {
        for x in xs.windows(2) {
            let center = vec2(f32::midpoint(x[0], x[1]), f32::midpoint(y[0], y[1]));
            occupied
                .push(walls.iter().any(|wall| contains(wall, center)) && !cuts.iter().any(|cut| contains(cut, center)));
        }
    }

    let mut runs = Vec::new();
    for row in 0..ys.len().saturating_sub(1) {
        let mut col = 0;
        while col < width {
            if !occupied[row * width + col] {
                col += 1;
                continue;
            }
            let mut right = col + 1;
            while right < width && occupied[row * width + right] {
                right += 1;
            }
            let mut next_row = row;
            while next_row + 1 < ys.len() {
                let span = &mut occupied[next_row * width + col..next_row * width + right];
                if span.iter().any(|inside| !inside) {
                    break;
                }
                span.fill(false);
                next_row += 1;
            }
            let min = vec2(xs[col], ys[row]);
            let max = vec2(xs[right], ys[next_row]);
            runs.push(solid(((min + max) * 0.5).extend(0.0), (max - min).extend(WALL_HEIGHT), Material::Paint));
            col = right;
        }
    }
    runs
}

pub fn doors(room: &Room, origin: Vec2) -> impl Iterator<Item = Object> + '_ {
    room.doors.iter().map(move |door| {
        let center = world(room.position + door.position, origin);
        Object {
            rotation: vec2(door.axis.y, door.axis.x),
            ..Object::new(
                Kind::Door,
                center.extend(DOOR_HEIGHT * 0.5),
                vec2(door.width, 0.044).extend(DOOR_HEIGHT),
                Material::Wood,
            )
        }
    })
}

pub fn inward_turn(room: &Room, door: Object, origin: Vec2) -> f32 {
    let inward = vec2(-door.rotation.x, door.rotation.y);
    let probe = world(door.pos.truncate() + inward * 0.18, Vec2::ZERO) + origin;
    if contains(room, probe) { 1.0 } else { -1.0 }
}

pub fn compile(rooms: &[Room], origin: Vec2) -> (Vec<Object>, Vec<Object>) {
    let cuts: Vec<_> = rooms
        .iter()
        .flat_map(|room| {
            room.openings.iter().filter_map(move |opening| {
                let half = opening.size.z * 0.5;
                (opening.pos.z - half < 1.4 && opening.pos.z + half > 1.4).then(|| {
                    Rect::from_center_size(
                        world(room.position + opening.pos.truncate(), origin),
                        opening.size.truncate(),
                    )
                })
            })
        })
        .collect();
    let (mut floors, mut walls) = (Vec::new(), Vec::new());
    for room in rooms {
        footprint(room, |min, max, side| {
            let authored_center = room.position + (min + max) * 0.5;
            let center = world(authored_center, origin);
            let size = (max - min).abs();
            let Some(side) = side else {
                floors.push(solid(center.extend(0.0), size.extend(0.0), room.floor));
                return;
            };
            if !room.walls.contains(Walls::from_bits_retain(1 << side)) {
                return;
            }
            let inward = [Vec2::X, Vec2::Y, Vec2::NEG_X, Vec2::NEG_Y][side as usize];
            let outside = authored_center - inward * vec2(1.0, -1.0) * (WALL_THICKNESS + 0.01);
            let exterior = !rooms.iter().any(|other| contains(other, outside));
            let extra = if exterior { EXTERIOR_WALL_THICKNESS - WALL_THICKNESS } else { 0.0 };
            let size = size + Vec2::splat(WALL_THICKNESS) + inward.abs() * extra;
            walls.push(Rect::from_center_size(center - inward * extra * 0.5, size));
        });
        walls.extend(corner_blocks(room, rooms, origin));
    }
    (floors, wall_runs(&walls, &cuts))
}

/// Exterior walls grow outward only, which leaves a square missing at each outside corner; this fills it.
fn corner_blocks(room: &Room, rooms: &[Room], origin: Vec2) -> Vec<Rect> {
    let outline = &room.outline;
    let count = outline.len();
    let area: f32 = (0..count).map(|i| outline[i].perp_dot(outline[(i + 1) % count])).sum();
    // The outward side of an edge, in authored axes.
    let outward =
        |direction: Vec2| if area > 0.0 { vec2(direction.y, -direction.x) } else { vec2(-direction.y, direction.x) };
    let walled = |a: Vec2, b: Vec2| room.walls.contains(Walls::from_bits_retain(1 << edge_side(a, b)));
    let open_air = |point: Vec2| !rooms.iter().any(|other| contains(other, room.position + point));
    let mut blocks = Vec::new();
    for index in 0..count {
        let (before, corner, after) =
            (outline[(index + count - 1) % count], outline[index], outline[(index + 1) % count]);
        let (arrive, leave) = ((corner - before).normalize(), (after - corner).normalize());
        // Only outside corners leave a notch.
        if arrive.perp_dot(leave) * area.signum() <= 0.0 || !walled(before, corner) || !walled(corner, after) {
            continue;
        }
        let (first, second) = (outward(arrive), outward(leave));
        let reach = WALL_THICKNESS + 0.01;
        // Probes sit just off each wall, away from the corner, so a neighbour sharing the wall is found.
        let (back, forward) = (corner - arrive * 0.05, corner + leave * 0.05);
        if !open_air(back + first * reach)
            || !open_air(forward + second * reach)
            || !open_air(corner + (first + second) * reach)
        {
            continue;
        }
        let extra = EXTERIOR_WALL_THICKNESS - WALL_THICKNESS;
        let center = corner + (first + second) * (EXTERIOR_WALL_THICKNESS * 0.5);
        blocks.push(Rect::from_center_size(world(room.position + center, origin), Vec2::splat(extra)));
    }
    blocks
}

/// Point-in-polygon classification in authored coordinates, including notches.
fn contains(room: &Room, point: Vec2) -> bool {
    let point = point - room.position;
    let mut inside = false;
    for (a, b) in room.outline.iter().zip(room.outline.iter().cycle().skip(1)) {
        if (a.y > point.y) != (b.y > point.y) && point.x < (b.x - a.x) * (point.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
    }
    inside
}

/// Which side of its room an axis-aligned edge walls, numbered as in `Walls`.
#[expect(clippy::float_cmp, reason = "Axis alignment is an exact authoring invariant")]
fn edge_side(a: Vec2, b: Vec2) -> u32 {
    if a.x == b.x {
        if b.y > a.y { 2 } else { 0 }
    } else if b.x > a.x {
        3
    } else {
        1
    }
}

/// Floors are horizontal strips of the polygon and walls follow its edges; outlines must be orthogonal.
#[expect(clippy::float_cmp, reason = "Axis alignment is an exact authoring invariant")]
fn footprint(room: &Room, mut emit: impl FnMut(Vec2, Vec2, Option<u32>)) {
    let edges: Vec<_> = room.outline.iter().copied().zip(room.outline.iter().copied().cycle().skip(1)).collect();
    for &(a, b) in &edges {
        assert!((a.x == b.x) != (a.y == b.y), "room edges must be horizontal or vertical and nonzero");
        let side = edge_side(a, b);
        emit(a, b, Some(side));
    }
    let mut ys: Vec<_> = room.outline.iter().map(|p| p.y).collect();
    ys.sort_by(f32::total_cmp);
    ys.dedup();
    for band in ys.windows(2) {
        let y = f32::midpoint(band[0], band[1]);
        let mut xs: Vec<_> = edges
            .iter()
            .filter(|(a, b)| a.x == b.x && a.y.min(b.y) < y && a.y.max(b.y) > y)
            .map(|(a, _)| a.x)
            .collect();
        xs.sort_by(f32::total_cmp);
        for span in xs.as_chunks::<2>().0 {
            emit(vec2(span[0], band[0]), vec2(span[1], band[1]), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        home,
        render::style::{FURNITURE, Mark},
    };
    use isthmus_2d::{Quad, Rect, Sdf as _, Shape};
    use std::slice::from_ref;

    #[test]
    fn plant_clearance_keeps_both_faces_of_a_corner() {
        let walls = [
            solid(vec2(-0.25, 0.0).extend(0.0), vec2(0.10, 1.0).extend(WALL_HEIGHT), Material::Paint),
            solid(vec2(0.0, 0.43).extend(0.0), vec2(1.0, 0.10).extend(WALL_HEIGHT), Material::Paint),
        ];
        let clearance = plant_clearance(Vec2::ZERO, 0.35, &walls);
        assert!((clearance.x - 0.20).abs() < 0.0001);
        assert!((clearance.w - 0.38).abs() < 0.0001);
        assert_eq!([clearance.y, clearance.z], [f32::MAX; 2]);
    }

    #[test]
    fn walls_have_open_doorways_and_windows_and_filled_exterior_corners() {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards)
            .window(vec2(0.0, -2.0), 0.0)
            .door(vec2(-2.0, 0.0), 90.0);
        let (_, walls) = compile(&[room], Vec2::ZERO);
        let blocked = |point| {
            walls.iter().any(|wall| {
                Shape::rectangle(Quad::new(wall.pos.truncate(), wall.size.truncate(), Vec2::X)).contains(point)
            })
        };
        assert!(!blocked(vec2(0.0, 2.13)));
        assert!(!blocked(vec2(-2.13, 0.0)));
        assert!(blocked(vec2(1.0, 2.13)));
        assert!(blocked(vec2(-2.13, 2.13)));
    }

    #[test]
    fn the_window_sill_matches_the_wall_and_the_pane_sits_on_it() {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Paint).window(vec2(0.0, -2.0), 0.0);
        let (_, walls) = compile(from_ref(&room), Vec2::ZERO);
        let [sill, pane] = Mark::new(place(&room, room.furniture[0], Vec2::ZERO), FURNITURE).window();
        let wall = walls.iter().find(|wall| wall.pos.x > 0.7 && wall.pos.y > 2.0 && wall.size.x > 1.0).unwrap();
        let bounds = Rect::from_center_size(wall.pos.truncate(), wall.size.truncate());
        let sill_bounds = Rect::from(sill.quad);
        let pane_bounds = Rect::from(pane.quad);

        assert!((sill_bounds.min.y - bounds.min.y).abs() < 0.001);
        assert!((sill_bounds.max.y - bounds.max.y).abs() < 0.001);
        assert!(pane_bounds.min.y > sill_bounds.min.y && pane_bounds.max.y < sill_bounds.max.y);
        assert!((pane.base - sill.top).abs() < f32::EPSILON && pane.top > pane.base);
        assert!(!sill.blocks_light() && !pane.blocks_light());
    }

    #[test]
    fn kitchen_walls_clear_the_fridge_footprint() {
        let rooms = home::rooms();
        let origin = origin(&rooms);
        let fridge = rooms
            .iter()
            .find_map(|room| {
                room.furniture.iter().find(|item| item.kind == Kind::Fridge).map(|&item| place(room, item, origin))
            })
            .expect("kitchen fridge");
        let footprint = Rect::from(Quad::new(
            fridge.pos.truncate(),
            fridge.size.truncate(),
            vec2(fridge.rotation.y, fridge.rotation.x),
        ))
        .expanded(-0.01);
        let (_, walls) = compile(&rooms, origin);
        assert!(walls.iter().all(|wall| {
            let bounds = Rect::from_center_size(wall.pos.truncate(), wall.size.truncate());
            !footprint.min.max(bounds.min).cmplt(footprint.max.min(bounds.max)).all()
        }));
    }
}
