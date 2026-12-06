//! Floors and walls cut directly in the plan plane.
use crate::{
    home::{Kind, Material, Object, Room, Walls},
    render::{EXTERIOR_WALL_THICKNESS, WALL_HEIGHT, WALL_THICKNESS},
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
pub fn plant_clearance(center: Vec2, radius: f32, obstacles: impl IntoIterator<Item = Rect>) -> Vec4 {
    let mut clearance = Vec4::splat(f32::MAX);
    for obstacle in obstacles {
        let near = obstacle.min - center;
        let far = obstacle.max - center;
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

/// Resolve the footprint once. Rectangles cover its area, while only its boundary gets side faces.
fn wall_runs(interior: &[Rect], exterior: &[Rect], cuts: &[Rect]) -> (Vec<Object>, Vec<Object>) {
    let regions = || {
        interior
            .iter()
            .map(|rect| (rect, Some(Kind::Box)))
            .chain(exterior.iter().map(|rect| (rect, Some(Kind::ExteriorWall))))
            .chain(cuts.iter().map(|rect| (rect, None)))
    };
    let edges = |axis: usize| {
        let mut edges: Vec<_> = regions().flat_map(|(rect, _)| [rect.min[axis], rect.max[axis]]).collect();
        edges.sort_by(f32::total_cmp);
        // Different rooms can author the same edge with slightly different float arithmetic.
        edges.dedup_by(|a, b| (*a - *b).abs() < 0.000_1);
        edges
    };
    let xs = edges(0);
    let ys = edges(1);
    let centers = |edges: &[f32]| edges.windows(2).map(|edge| f32::midpoint(edge[0], edge[1])).collect::<Vec<_>>();
    let (cx, cy) = (centers(&xs), centers(&ys));
    let width = cx.len();
    let mut occupied = vec![None; width * cy.len()];
    for (rect, kind) in regions() {
        let start = cx.partition_point(|&x| x <= rect.min.x);
        let end = cx.partition_point(|&x| x < rect.max.x);
        if start >= end {
            continue;
        }
        let first_row = cy.partition_point(|&y| y <= rect.min.y);
        let last_row = cy.partition_point(|&y| y < rect.max.y);
        for row in first_row..last_row {
            occupied[row * width + start..row * width + end].fill(kind);
        }
    }

    let faces = wall_faces([&xs, &ys], &occupied);
    let mut runs = Vec::new();
    for row in 0..ys.len().saturating_sub(1) {
        let mut col = 0;
        while col < width {
            let cell = occupied[row * width + col];
            let Some(kind) = cell else {
                col += 1;
                continue;
            };
            let mut right = col + 1;
            while right < width && occupied[row * width + right] == Some(kind) {
                right += 1;
            }
            let mut next_row = row;
            while next_row + 1 < ys.len() {
                let span = &mut occupied[next_row * width + col..next_row * width + right];
                if span.iter().any(|&cell| cell != Some(kind)) {
                    break;
                }
                span.fill(None);
                next_row += 1;
            }
            let min = vec2(xs[col], ys[row]);
            let max = vec2(xs[right], ys[next_row]);
            runs.push(Object::new(
                kind,
                ((min + max) * 0.5).extend(0.0),
                (max - min).extend(WALL_HEIGHT),
                Material::Paint,
            ));
            col = right;
        }
    }
    (runs, faces)
}

fn wall_faces(edges: [&[f32]; 2], occupied: &[Option<Kind>]) -> Vec<Object> {
    let width = edges[0].len().saturating_sub(1);
    let mut faces = Vec::new();
    for axis in 0..2 {
        let (planes, along) = (edges[axis], edges[1 - axis]);
        for (plane, &coordinate) in planes.iter().enumerate() {
            let filled = |fixed: usize, run: usize| {
                let index = if axis == 0 { run * width + fixed } else { fixed * width + run };
                occupied[index].is_some()
            };
            let mut start = 0;
            let mut direction = 0;
            for run in 0..along.len() {
                let next = if run + 1 < along.len() {
                    let before = plane > 0 && filled(plane - 1, run);
                    let after = plane + 1 < planes.len() && filled(plane, run);
                    i32::from(before) - i32::from(after)
                } else {
                    0
                };
                if next == direction {
                    continue;
                }
                if direction != 0 {
                    let mut center = Vec2::ZERO;
                    center[axis] = coordinate;
                    center[1 - axis] = f32::midpoint(along[start], along[run]);
                    let mut normal = Vec2::ZERO;
                    normal[axis] = direction as f32;
                    faces.push(Object {
                        rotation: vec2(normal.y, normal.x),
                        ..Object::new(
                            Kind::WallFace,
                            center.extend(0.0),
                            Vec3::new(0.0, along[run] - along[start], WALL_HEIGHT),
                            Material::Paint,
                        )
                    });
                }
                start = run;
                direction = next;
            }
        }
    }
    faces
}

pub fn inward_turn(room: &Room, door: Object, origin: Vec2) -> f32 {
    let inward = vec2(-door.rotation.x, door.rotation.y);
    let probe = world(door.pos.truncate() + inward * 0.18, Vec2::ZERO) + origin;
    if contains(room, probe) { 1.0 } else { -1.0 }
}

pub fn compile(rooms: &[Room], origin: Vec2) -> (Vec<Object>, Vec<Object>, Vec<Object>) {
    let cuts: Vec<_> = rooms
        .iter()
        .flat_map(|room| {
            room.cuts.iter().map(|&cut| Rect::from_center_size(world(room.position + cut.center(), origin), cut.size()))
        })
        .collect();
    let (mut floors, mut interior_walls, mut exterior_walls) = (Vec::new(), Vec::new(), Vec::new());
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
            let rect = Rect::from_center_size(center - inward * extra * 0.5, size);
            let walls = if exterior { &mut exterior_walls } else { &mut interior_walls };
            walls.push(rect);
        });
    }
    exterior_walls.extend(rooms.iter().flat_map(|room| corner_blocks(room, rooms, origin)));
    let (walls, faces) = wall_runs(&interior_walls, &exterior_walls, &cuts);
    (floors, walls, faces)
}

/// The full square where two exterior wall runs meet, including their outside notch.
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
        let offset = (EXTERIOR_WALL_THICKNESS - WALL_THICKNESS) * 0.5;
        let center = corner + (first + second) * offset;
        blocks
            .push(Rect::from_center_size(world(room.position + center, origin), Vec2::splat(EXTERIOR_WALL_THICKNESS)));
    }
    blocks
}

fn crossings(room: &Room, y: f32) -> impl Iterator<Item = f32> + '_ {
    edges(room).filter(move |(a, b)| (a.y > y) != (b.y > y)).map(|(a, _)| a.x)
}

fn contains(room: &Room, point: Vec2) -> bool {
    contains_outline(&room.outline, point - room.position)
}

pub fn contains_outline(outline: &[Vec2], point: Vec2) -> bool {
    outline
        .iter()
        .zip(outline.iter().cycle().skip(1))
        .filter(|&(a, b)| (a.y > point.y) != (b.y > point.y) && a.x > point.x)
        .count()
        % 2
        != 0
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

fn edges(room: &Room) -> impl Iterator<Item = (Vec2, Vec2)> + Clone + '_ {
    let vertices = room.outline.iter().copied();
    vertices.clone().zip(vertices.cycle().skip(1))
}

/// Floors are horizontal strips of the polygon and walls follow its edges; outlines must be orthogonal.
#[expect(clippy::float_cmp, reason = "Axis alignment is an exact authoring invariant")]
fn footprint(room: &Room, mut emit: impl FnMut(Vec2, Vec2, Option<u32>)) {
    for (a, b) in edges(room) {
        assert!((a.x == b.x) != (a.y == b.y), "room edges must be horizontal or vertical and nonzero");
        let side = edge_side(a, b);
        emit(a, b, Some(side));
    }
    let mut ys: Vec<_> = room.outline.iter().map(|p| p.y).collect();
    ys.sort_by(f32::total_cmp);
    ys.dedup();
    for band in ys.windows(2) {
        let y = f32::midpoint(band[0], band[1]);
        let mut xs: Vec<_> = crossings(room, y).collect();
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
        render::{
            WINDOW_HEAD,
            style::{FURNITURE, HEIGHT_SCALE, Mark, WALL_TOP},
        },
    };
    use isthmus_2d::{Quad, Rect, Sdf as _, Shape};
    use std::slice::from_ref;

    #[test]
    fn shared_wall_edges_do_not_generate_internal_faces() {
        let interior = Rect::new(vec2(-1.0, 0.0), vec2(0.0, 0.2));
        let exterior = Rect::new(vec2(0.0, 0.0), vec2(1.0, 0.2));
        let (walls, faces) = wall_runs(&[interior], &[exterior], &[]);
        assert_eq!(walls.len(), 2);
        assert_eq!(faces.len(), 4);
        assert_eq!(faces.iter().filter(|face| (face.size.y - 2.0).abs() < 0.0001).count(), 2);
    }

    #[test]
    fn plant_clearance_keeps_both_faces_of_a_corner() {
        let walls = [
            solid(vec2(-0.25, 0.0).extend(0.0), vec2(0.10, 1.0).extend(WALL_HEIGHT), Material::Paint),
            solid(vec2(0.0, 0.43).extend(0.0), vec2(1.0, 0.10).extend(WALL_HEIGHT), Material::Paint),
        ];
        let clearance = plant_clearance(
            Vec2::ZERO,
            0.35,
            walls.map(|wall| Rect::from_center_size(wall.pos.truncate(), wall.size.truncate())),
        );
        assert!((clearance.x - 0.20).abs() < 0.0001);
        assert!((clearance.w - 0.38).abs() < 0.0001);
        assert_eq!([clearance.y, clearance.z], [f32::MAX; 2]);
    }

    #[test]
    fn walls_have_open_doorways_and_windows_and_filled_exterior_corners() {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards)
            .window(vec2(0.0, -2.0), 0.0)
            .door(vec2(-2.0, 0.0), 90.0);
        let (_, walls, _) = compile(&[room], Vec2::ZERO);
        let blocked = |point| {
            walls.iter().any(|wall| {
                Shape::rectangle(Quad::new(wall.pos.truncate(), wall.size.truncate(), Vec2::X)).contains(point)
            })
        };
        assert!(!blocked(vec2(0.0, 2.13)));
        assert!(!blocked(vec2(-2.13, 0.0)));
        assert!(blocked(vec2(1.0, 2.13)));
        assert!(blocked(vec2(-2.13, 2.13)));
        assert!(blocked(vec2(1.0, 1.96)));
        assert!(!blocked(vec2(1.0, 1.92)));
        assert!(!blocked(vec2(1.0, 2.18)));
    }

    #[test]
    fn the_window_sill_matches_the_wall_and_the_pane_sits_on_it() {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Paint).window(vec2(0.0, -2.0), 0.0);
        let (_, walls, _) = compile(from_ref(&room), Vec2::ZERO);
        let [sill, pane] = Mark::new(place(&room, room.furniture[0], Vec2::ZERO), FURNITURE).window();
        let wall = walls.iter().find(|wall| wall.pos.x > 0.7 && wall.pos.y > 2.0 && wall.size.x > 1.0).unwrap();
        let bounds = Rect::from_center_size(wall.pos.truncate(), wall.size.truncate());
        let sill_bounds = Rect::from(sill.quad);
        let pane_bounds = Rect::from(pane.quad);

        assert!((sill_bounds.min.y - bounds.min.y).abs() < 0.001);
        assert!((sill_bounds.max.y - bounds.max.y).abs() < 0.001);
        assert!(pane_bounds.min.y > sill_bounds.min.y && pane_bounds.max.y < sill_bounds.max.y);
        assert!((pane.base - sill.top).abs() < f32::EPSILON && pane.top > pane.base);
        assert!((pane.top - WINDOW_HEAD * HEIGHT_SCALE).abs() < 0.001);
        assert!(!sill.blocks_light() && !pane.blocks_light());
    }

    #[test]
    fn built_in_storage_aligns_with_the_ceiling() {
        let rooms = home::rooms();
        let origin = origin(&rooms);
        for room in &rooms {
            for &item in &room.furniture {
                let clearance = match item.kind {
                    Kind::Wardrobe | Kind::Cupboard => 0.0,
                    Kind::Fridge | Kind::KitchenUpper => 0.08,
                    _ => continue,
                };
                let mark = Mark::new(place(room, item, origin), FURNITURE);
                assert!((WALL_TOP - mark.top - clearance * HEIGHT_SCALE).abs() < 0.001);
            }
        }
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
        let (_, walls, _) = compile(&rooms, origin);
        assert!(walls.iter().all(|wall| {
            let bounds = Rect::from_center_size(wall.pos.truncate(), wall.size.truncate());
            !footprint.min.max(bounds.min).cmplt(footprint.max.min(bounds.max)).all()
        }));
    }

    #[test]
    fn kitchen_uppers_meet_without_intersecting_walls_or_each_other() {
        let rooms = home::rooms();
        let origin = origin(&rooms);
        let (_, walls, _) = compile(&rooms, origin);
        let uppers: Vec<_> = rooms
            .iter()
            .flat_map(|room| {
                room.furniture
                    .iter()
                    .filter(|item| item.kind == Kind::KitchenUpper)
                    .map(move |&item| Rect::from(Mark::new(place(room, item, origin), FURNITURE).quad))
            })
            .collect();
        let [left, back, right] = uppers.as_slice() else { panic!("three kitchen upper runs") };
        for side in [left, right] {
            let join = side.intersection(*back).size();
            assert!(join.x > 0.29 && join.y.abs() < 0.001);
        }
        assert!(uppers.iter().all(|upper| walls.iter().all(|wall| {
            let footprint = Rect::from_center_size(wall.pos.truncate(), wall.size.truncate());
            upper.intersection(footprint).size().min_element() < 0.001
        })));
    }
}
