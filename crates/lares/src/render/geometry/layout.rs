//! Floors and walls cut directly in the plan plane.
use crate::{
    floor_plan,
    floor_plan::model::{Kind, Object, Room, Side},
    render::{EXTERIOR_WALL_THICKNESS, WALL_HEIGHT, WALL_THICKNESS},
};
use isthmus::glam::{Vec2, Vec4, vec2, vec3};
use isthmus_2d::Rect;

pub fn origin(rooms: &[Room]) -> Vec2 {
    floor_plan::origin(rooms.iter().flat_map(|room| room.outline.iter().map(|&point| room.position + point)))
}

/// Authored plans have y up; the rendered world has it down the screen, centred on the plan.
pub fn world(point: Vec2, origin: Vec2) -> Vec2 {
    (point - origin) * vec2(1.0, -1.0)
}

pub fn place(room: &Room, item: Object, origin: Vec2) -> Object {
    Object { pos: world(room.position + item.pos.truncate(), origin).extend(item.pos.z + item.size.z * 0.5), ..item }
}

pub fn footprint(item: &Object) -> Rect {
    Rect::from_center_size(item.pos.truncate(), item.size.truncate())
}

/// Distances from a plant to the nearby faces in -X, -Y, +X and +Y.
pub fn plant_clearance(center: Vec2, radius: f32, obstacles: &[Rect]) -> Vec4 {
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

/// Merges overlapping regions, where later ones win and `None` cuts. Rectangles cover the area that is left, while
/// only its boundary gets side faces.
fn wall_runs(regions: &[(Rect, Option<Kind>)]) -> (Vec<Object>, Vec<Object>) {
    let edges = |axis: usize| {
        let mut edges: Vec<_> = regions.iter().flat_map(|(rect, _)| [rect.min[axis], rect.max[axis]]).collect();
        edges.sort_by(f32::total_cmp);
        // Different rooms can author the same edge with slightly different float arithmetic.
        edges.dedup_by(|a, b| (*a - *b).abs() < 0.000_1);
        edges
    };
    let [xs, ys] = [0, 1].map(edges);
    let (width, height) = (xs.len() - 1, ys.len() - 1);
    let mut occupied = vec![None; width * height];
    for (row, y) in ys.windows(2).enumerate() {
        for (col, x) in xs.windows(2).enumerate() {
            let center = vec2(x[0].midpoint(x[1]), y[0].midpoint(y[1]));
            occupied[row * width + col] =
                regions.iter().rev().find(|(rect, _)| rect.contains(center)).and_then(|(_, kind)| *kind);
        }
    }

    let faces = wall_faces([&xs, &ys], &occupied);
    let mut runs = Vec::new();
    for index in 0..occupied.len() {
        let Some(kind) = occupied[index] else { continue };
        let (row, col) = (index / width, index % width);
        let right = col + occupied[index..][..width - col].iter().take_while(|&&cell| cell == Some(kind)).count();
        let mut bottom = row;
        for cells in occupied.chunks_exact_mut(width).skip(row) {
            let span = &mut cells[col..right];
            if !span.iter().all(|&cell| cell == Some(kind)) {
                break;
            }
            span.fill(None);
            bottom += 1;
        }
        let run = Rect::new(vec2(xs[col], ys[row]), vec2(xs[right], ys[bottom]));
        runs.push(Object::new(kind, run.center().extend(0.0), run.size().extend(WALL_HEIGHT)));
    }
    (runs, faces)
}

fn wall_faces(edges: [&[f32]; 2], occupied: &[Option<Kind>]) -> Vec<Object> {
    let width = edges[0].len() - 1;
    let mut faces = Vec::new();
    for axis in 0..2 {
        let (planes, along) = (edges[axis], edges[1 - axis]);
        for (plane, &coordinate) in planes.iter().enumerate() {
            let filled = |fixed: usize, run: usize| {
                occupied[if axis == 0 { run * width + fixed } else { fixed * width + run }].is_some()
            };
            let edges = (0..along.len() - 1).map(|run| {
                let before = plane > 0 && filled(plane - 1, run);
                let after = plane + 1 < planes.len() && filled(plane, run);
                i32::from(before) - i32::from(after)
            });
            let mut start = 0;
            let mut direction = 0;
            for (run, next) in edges.chain([0]).enumerate() {
                if next == direction {
                    continue;
                }
                if direction != 0 {
                    let middle = f32::midpoint(along[start], along[run]);
                    let mut center = vec2(coordinate, middle);
                    let mut facing = Vec2::X * direction as f32;
                    if axis == 1 {
                        (center, facing) = (vec2(middle, coordinate), Vec2::Y * direction as f32);
                    }
                    let size = vec3(0.0, along[run] - along[start], WALL_HEIGHT);
                    faces.push(Object { axis: facing, ..Object::new(Kind::WallFace, center.extend(0.0), size) });
                }
                start = run;
                direction = next;
            }
        }
    }
    faces
}

/// Which way a placed door turns to open.
pub fn swing(room: &Room, door: Object, origin: Vec2) -> f32 {
    let probe = world(door.pos.truncate() + door.axis.perp() * 0.18, Vec2::ZERO) + origin;
    if contains(room, probe) == room.opens_outward { -1.0 } else { 1.0 }
}

/// The floors, walls and wall faces of the plan.
#[expect(clippy::float_cmp, reason = "Room edges are authored axis-aligned")]
pub fn compile(rooms: &[Room], origin: Vec2) -> (Vec<Object>, Vec<Object>, Vec<Object>) {
    let (mut floors, mut interior, mut exterior) = (Vec::new(), Vec::new(), Vec::new());
    for room in rooms {
        for (a, b) in edges(&room.outline) {
            assert!((a.x == b.x) != (a.y == b.y), "room edges must be horizontal or vertical and nonzero");
            let side = edge_side(a, b);
            if !room.walls.contains(&side) {
                continue;
            }
            let center = room.position + a.midpoint(b);
            let inward = [Vec2::X, Vec2::Y, Vec2::NEG_X, Vec2::NEG_Y][side as usize];
            let outside = center - inward * vec2(1.0, -1.0) * (WALL_THICKNESS + 0.01);
            let outdoors = !rooms.iter().any(|other| contains(other, outside));
            let extra = if outdoors { EXTERIOR_WALL_THICKNESS - WALL_THICKNESS } else { 0.0 };
            let size = (b - a).abs() + Vec2::splat(WALL_THICKNESS) + inward.abs() * extra;
            let rect = Rect::from_center_size(world(center, origin) - inward * extra * 0.5, size);
            if outdoors {
                exterior.push((rect, Some(Kind::ExteriorWall)));
            } else {
                interior.push((rect, Some(Kind::Box)));
            }
        }
        let mut ys: Vec<_> = room.outline.iter().map(|p| p.y).collect();
        ys.sort_by(f32::total_cmp);
        ys.dedup();
        for band in ys.windows(2) {
            let y = f32::midpoint(band[0], band[1]);
            let crossings = edges(&room.outline).filter(|(a, b)| (a.y > y) != (b.y > y));
            let mut xs: Vec<_> = crossings.map(|(a, _)| a.x).collect();
            xs.sort_by(f32::total_cmp);
            for span in xs.as_chunks::<2>().0 {
                let center = world(room.position + vec2(f32::midpoint(span[0], span[1]), y), origin);
                let size = vec3(span[1] - span[0], band[1] - band[0], 0.0);
                floors.push(Object::new(room.floor, center.extend(0.0), size));
            }
        }
    }
    exterior.extend(
        rooms.iter().flat_map(|room| corner_blocks(room, rooms, origin)).map(|rect| (rect, Some(Kind::ExteriorWall))),
    );
    let cuts = rooms.iter().flat_map(|room| {
        room.cuts
            .iter()
            .map(|cut| (Rect::from_center_size(world(room.position + cut.center(), origin), cut.size()), None))
    });
    let (walls, faces) = wall_runs(&interior.into_iter().chain(exterior).chain(cuts).collect::<Vec<_>>());
    (floors, walls, faces)
}

/// The full square where two exterior wall runs meet, including their outside notch.
fn corner_blocks<'plan>(room: &'plan Room, rooms: &'plan [Room], origin: Vec2) -> impl Iterator<Item = Rect> + 'plan {
    let outline = &room.outline;
    let count = outline.len();
    let walled = move |a, b| room.walls.contains(&edge_side(a, b));
    let open_air = move |point| !rooms.iter().any(|other| contains(other, room.position + point));
    (0..count).filter_map(move |index| {
        let (before, corner, after) =
            (outline[(index + count - 1) % count], outline[index], outline[(index + 1) % count]);
        let (arrive, leave) = ((corner - before).normalize(), (after - corner).normalize());
        // Only outside corners leave a notch.
        if arrive.perp_dot(leave) <= 0.0 || !walled(before, corner) || !walled(corner, after) {
            return None;
        }
        let (first, second) = (-arrive.perp(), -leave.perp());
        let reach = WALL_THICKNESS + 0.01;
        // Probes sit just off each wall, away from the corner, so a neighbour sharing the wall is found.
        let probes = [
            corner - arrive * 0.05 + first * reach,
            corner + leave * 0.05 + second * reach,
            corner + (first + second) * reach,
        ];
        probes.into_iter().all(open_air).then(|| {
            let center = corner + (first + second) * ((EXTERIOR_WALL_THICKNESS - WALL_THICKNESS) * 0.5);
            Rect::from_center_size(world(room.position + center, origin), Vec2::splat(EXTERIOR_WALL_THICKNESS))
        })
    })
}

fn contains(room: &Room, point: Vec2) -> bool {
    floor_plan::contains(&room.outline, point - room.position)
}

/// Which side of its room an axis-aligned edge walls.
#[expect(clippy::float_cmp, reason = "Axis alignment is an exact authoring invariant")]
fn edge_side(a: Vec2, b: Vec2) -> Side {
    match (a.x == b.x, b.y > a.y, b.x > a.x) {
        (true, true, _) => Side::Right,
        (true, false, _) => Side::Left,
        (false, _, true) => Side::Bottom,
        (false, _, false) => Side::Top,
    }
}

fn edges(outline: &[Vec2]) -> impl Iterator<Item = (Vec2, Vec2)> {
    outline.iter().copied().zip(outline.iter().copied().cycle().skip(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        floor_plan::model,
        render::{
            OPENING_HEAD,
            surface::{HEIGHT_SCALE, Layer, Mark},
        },
    };
    use std::slice::from_ref;

    fn square_room() -> Room {
        Room::new(Vec2::ZERO, &[vec2(-2.0, -2.0), vec2(2.0, -2.0), vec2(2.0, 2.0), vec2(-2.0, 2.0)], Kind::Floorboards)
    }

    #[test]
    fn wall_faces() {
        let interior = Rect::new(vec2(-1.0, 0.0), vec2(0.0, 0.2));
        let exterior = Rect::new(vec2(0.0, 0.0), vec2(1.0, 0.2));
        let (walls, faces) = wall_runs(&[(interior, Some(Kind::Box)), (exterior, Some(Kind::ExteriorWall))]);
        assert_eq!(walls.len(), 2);
        assert_eq!(faces.len(), 4);
        assert_eq!(faces.iter().filter(|face| (face.size.y - 2.0).abs() < 0.0001).count(), 2);
    }

    #[test]
    fn plant_corner() {
        let walls = [
            Rect::from_center_size(vec2(-0.25, 0.0), vec2(0.10, 1.0)),
            Rect::from_center_size(vec2(0.0, 0.43), vec2(1.0, 0.10)),
        ];
        let clearance = plant_clearance(Vec2::ZERO, 0.35, &walls);
        assert!((clearance.x - 0.20).abs() < 0.0001);
        assert!((clearance.w - 0.38).abs() < 0.0001);
        assert_eq!([clearance.y, clearance.z], [f32::MAX; 2]);
    }

    #[test]
    fn wall_openings() {
        let room = square_room().window(vec2(0.0, -2.0), 0.0, 1.2, 0.9).door(vec2(-2.0, 0.0), 90.0, 0.8, None);
        let (_, walls, _) = compile(&[room], Vec2::ZERO);
        let blocked = |point| walls.iter().any(|wall| footprint(wall).contains(point));
        for point in [vec2(0.0, 2.13), vec2(-2.13, 0.0), vec2(1.0, 1.92), vec2(1.0, 2.18)] {
            assert!(!blocked(point), "opening blocked at {point:?}");
        }
        for point in [vec2(1.0, 2.13), vec2(-2.13, 2.13), vec2(1.0, 1.96)] {
            assert!(blocked(point), "wall unexpectedly open at {point:?}");
        }
    }

    #[test]
    fn window_fit() {
        let room = square_room().window(vec2(0.0, -2.0), 0.0, 1.2, 0.9);
        let (_, walls, _) = compile(from_ref(&room), Vec2::ZERO);
        let [sill, pane] = Mark::new(place(&room, room.furniture[0], Vec2::ZERO), Layer::Furniture).window();
        let wall = walls.iter().find(|wall| wall.pos.x > 0.7 && wall.pos.y > 2.0 && wall.size.x > 1.0).unwrap();
        let bounds = footprint(wall);
        let sill_bounds = Rect::from(sill.quad);
        let pane_bounds = Rect::from(pane.quad);

        assert!((sill_bounds.min.y - bounds.min.y).abs() < 0.001);
        assert!((sill_bounds.max.y - bounds.max.y).abs() < 0.001);
        assert!(pane_bounds.min.y > sill_bounds.min.y && pane_bounds.max.y < sill_bounds.max.y);
        assert!((pane.base - sill.top).abs() < f32::EPSILON && pane.top > pane.base);
        assert!((pane.top - OPENING_HEAD * HEIGHT_SCALE).abs() < 0.001);
        assert!(!sill.blocks_light() && !pane.blocks_light());
    }

    #[test]
    fn kitchen_fit() {
        let rooms = model::rooms();
        let origin = origin(&rooms);
        let (_, walls, _) = compile(&rooms, origin);
        let kitchen = &rooms[floor_plan::RoomId::Kitchen as usize];
        let placed = |kind| {
            let items = kitchen.furniture.iter().filter(move |item| item.kind == kind);
            items
                .map(|&item| Rect::from(Mark::new(place(kitchen, item, origin), Layer::Furniture).quad))
                .collect::<Vec<_>>()
        };
        let uppers = placed(Kind::KitchenUpper);
        let [left, right, back_left, back_right] = uppers.as_slice() else { panic!("four kitchen upper runs") };
        for (side, back) in [(left, back_left), (right, back_right)] {
            let join = side.intersection(*back).size();
            assert!(join.x > 0.29 && join.y.abs() < 0.001);
        }
        let window = placed(Kind::Window)[0];
        assert!(back_left.max.x < window.min.x && back_right.min.x > window.max.x);
        for (upper, wall) in uppers.iter().flat_map(|upper| walls.iter().map(move |wall| (upper, wall))) {
            assert!(upper.intersection(footprint(wall)).size().min_element() < 0.001);
        }
    }
}
