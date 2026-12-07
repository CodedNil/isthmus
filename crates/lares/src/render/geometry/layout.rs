//! Floors and walls cut directly in the plan plane.
use crate::{
    floor_plan,
    home::{Kind, Material, Object, Room, Walls},
    render::{EXTERIOR_WALL_THICKNESS, WALL_HEIGHT, WALL_THICKNESS},
};
use isthmus::glam::{Vec2, Vec4, vec2};
use isthmus_2d::Rect;

pub fn origin(rooms: &[Room]) -> Vec2 {
    Vec2::from_array(floor_plan::origin(
        rooms.iter().flat_map(|r| r.outline.iter().map(|p| (r.position + *p).to_array())),
    ))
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
    let [xs, ys] = [0, 1].map(edges);
    let centers = |edges: &[f32]| edges.windows(2).map(|edge| f32::midpoint(edge[0], edge[1])).collect::<Vec<_>>();
    let (cx, cy) = (centers(&xs), centers(&ys));
    let width = cx.len();
    let mut occupied = vec![None; width * cy.len()];
    let cells =
        |centers: &[f32], min, max| centers.partition_point(|&x| x <= min)..centers.partition_point(|&x| x < max);
    for (rect, kind) in regions() {
        let cols = cells(&cx, rect.min.x, rect.max.x);
        if !cols.is_empty() {
            for row in cells(&cy, rect.min.y, rect.max.y) {
                occupied[row * width + cols.start..row * width + cols.end].fill(kind);
            }
        }
    }

    let faces = wall_faces([&xs, &ys], &occupied);
    let mut runs = Vec::new();
    for row in 0..cy.len() {
        let start = row * width;
        let mut col = 0;
        while let Some((skip, kind)) =
            occupied[start + col..start + width].iter().enumerate().find_map(|(skip, cell)| Some((skip, (*cell)?)))
        {
            col += skip;
            let right =
                col + occupied[start + col..start + width].iter().take_while(|&&cell| cell == Some(kind)).count();
            let mut next_row = row;
            for row_cells in occupied.chunks_exact_mut(width).skip(row) {
                let span = &mut row_cells[col..right];
                if !span.iter().all(|&cell| cell == Some(kind)) {
                    break;
                }
                span.fill(None);
                next_row += 1;
            }
            let (min, max) = (vec2(xs[col], ys[row]), vec2(xs[right], ys[next_row]));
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
            let edges = (0..along.len().saturating_sub(1)).map(|run| {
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
                    let (center, rotation) = if axis == 0 {
                        (vec2(coordinate, middle), vec2(0.0, direction as f32))
                    } else {
                        (vec2(middle, coordinate), vec2(direction as f32, 0.0))
                    };
                    faces.push(Object {
                        rotation,
                        ..Object::new(
                            Kind::WallFace,
                            center.extend(0.0),
                            vec2(0.0, along[run] - along[start]).extend(WALL_HEIGHT),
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

#[expect(clippy::float_cmp, reason = "Room edges are authored axis-aligned")]
pub fn compile(rooms: &[Room], origin: Vec2) -> (Vec<Object>, Vec<Object>, Vec<Object>) {
    let cuts: Vec<_> = rooms
        .iter()
        .flat_map(|room| {
            room.cuts.iter().map(|&cut| Rect::from_center_size(world(room.position + cut.center(), origin), cut.size()))
        })
        .collect();
    let (mut floors, mut interior_walls, mut exterior_walls) = (Vec::new(), Vec::new(), Vec::new());
    for room in rooms {
        for (a, b) in edges(&room.outline) {
            assert!((a.x == b.x) != (a.y == b.y), "room edges must be horizontal or vertical and nonzero");
            let side = edge_side(a, b);
            let authored_center = room.position + (a + b) * 0.5;
            let center = world(authored_center, origin);
            let size = (b - a).abs();
            if !room.walls.contains(Walls::from_bits_retain(1 << side)) {
                continue;
            }
            let inward = [Vec2::X, Vec2::Y, Vec2::NEG_X, Vec2::NEG_Y][side as usize];
            let outside = authored_center - inward * vec2(1.0, -1.0) * (WALL_THICKNESS + 0.01);
            let exterior = !rooms.iter().any(|other| contains(other, outside));
            let extra = if exterior { EXTERIOR_WALL_THICKNESS - WALL_THICKNESS } else { 0.0 };
            let size = size + Vec2::splat(WALL_THICKNESS) + inward.abs() * extra;
            let rect = Rect::from_center_size(center - inward * extra * 0.5, size);
            let walls = if exterior { &mut exterior_walls } else { &mut interior_walls };
            walls.push(rect);
        }
        let mut ys: Vec<_> = room.outline.iter().map(|p| p.y).collect();
        ys.sort_by(f32::total_cmp);
        ys.dedup();
        let mut xs = Vec::new();
        for band in ys.windows(2) {
            xs.clear();
            xs.extend(crossings(&room.outline, f32::midpoint(band[0], band[1])));
            xs.sort_by(f32::total_cmp);
            for span in xs.as_chunks::<2>().0 {
                let min = vec2(span[0], band[0]);
                let max = vec2(span[1], band[1]);
                let center = world(room.position + (min + max) * 0.5, origin);
                floors.push(Object::new(Kind::Box, center.extend(0.0), (max - min).extend(0.0), room.floor));
            }
        }
    }
    exterior_walls.extend(rooms.iter().flat_map(|room| corner_blocks(room, rooms, origin)));
    let (walls, faces) = wall_runs(&interior_walls, &exterior_walls, &cuts);
    (floors, walls, faces)
}

/// The full square where two exterior wall runs meet, including their outside notch.
fn corner_blocks<'plan>(room: &'plan Room, rooms: &'plan [Room], origin: Vec2) -> impl Iterator<Item = Rect> + 'plan {
    let outline = &room.outline;
    let count = outline.len();
    let area: f32 = edges(outline).map(|(a, b)| a.perp_dot(b)).sum();
    let outward = move |v: Vec2| if area > 0.0 { vec2(v.y, -v.x) } else { vec2(-v.y, v.x) };
    let walled = move |a, b| room.walls.contains(Walls::from_bits_retain(1 << edge_side(a, b)));
    let open_air = move |point| !rooms.iter().any(|other| contains(other, room.position + point));
    (0..count).filter_map(move |index| {
        let (before, corner, after) =
            (outline[(index + count - 1) % count], outline[index], outline[(index + 1) % count]);
        let (arrive, leave) = ((corner - before).normalize(), (after - corner).normalize());
        // Only outside corners leave a notch.
        if arrive.perp_dot(leave) * area.signum() <= 0.0 || !walled(before, corner) || !walled(corner, after) {
            return None;
        }
        let (first, second) = (outward(arrive), outward(leave));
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

fn crossings(outline: &[Vec2], y: f32) -> impl Iterator<Item = f32> + '_ {
    edges(outline).filter(move |(a, b)| (a.y > y) != (b.y > y)).map(|(a, _)| a.x)
}

fn contains(room: &Room, point: Vec2) -> bool {
    contains_outline(&room.outline, point - room.position)
}

pub fn contains_outline(outline: &[Vec2], point: Vec2) -> bool {
    floor_plan::contains(outline.iter().map(Vec2::to_array), point.to_array())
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

fn edges(outline: &[Vec2]) -> impl Iterator<Item = (Vec2, Vec2)> + Clone + '_ {
    let vertices = outline.iter().copied();
    vertices.clone().zip(vertices.cycle().skip(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        home,
        render::{
            WINDOW_HEAD,
            surface::{FURNITURE, HEIGHT_SCALE, Mark},
        },
    };
    use isthmus_2d::{Quad, Rect, Sdf as _, Shape};
    use std::slice::from_ref;

    #[test]
    fn wall_faces() {
        let interior = Rect::new(vec2(-1.0, 0.0), vec2(0.0, 0.2));
        let exterior = Rect::new(vec2(0.0, 0.0), vec2(1.0, 0.2));
        let (walls, faces) = wall_runs(&[interior], &[exterior], &[]);
        assert_eq!(walls.len(), 2);
        assert_eq!(faces.len(), 4);
        assert_eq!(faces.iter().filter(|face| (face.size.y - 2.0).abs() < 0.0001).count(), 2);
    }

    #[test]
    fn plant_corner() {
        let walls = [
            Object::new(Kind::Box, vec2(-0.25, 0.0).extend(0.0), vec2(0.10, 1.0).extend(WALL_HEIGHT), Material::Paint),
            Object::new(Kind::Box, vec2(0.0, 0.43).extend(0.0), vec2(1.0, 0.10).extend(WALL_HEIGHT), Material::Paint),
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
    fn wall_openings() {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards)
            .window(vec2(0.0, -2.0), 0.0)
            .door(vec2(-2.0, 0.0), 90.0);
        let (_, walls, _) = compile(&[room], Vec2::ZERO);
        let blocked = |point| {
            walls.iter().any(|wall| {
                Shape::rectangle(Quad::new(wall.pos.truncate(), wall.size.truncate(), Vec2::X)).contains(point)
            })
        };
        for point in [vec2(0.0, 2.13), vec2(-2.13, 0.0), vec2(1.0, 1.92), vec2(1.0, 2.18)] {
            assert!(!blocked(point), "opening blocked at {point:?}");
        }
        for point in [vec2(1.0, 2.13), vec2(-2.13, 2.13), vec2(1.0, 1.96)] {
            assert!(blocked(point), "wall unexpectedly open at {point:?}");
        }
    }

    #[test]
    fn window_fit() {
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
    fn kitchen_fit() {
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
        let [left, right, back_left, back_right] = uppers.as_slice() else { panic!("four kitchen upper runs") };
        for (side, back) in [(left, back_left), (right, back_right)] {
            let join = side.intersection(*back).size();
            assert!(join.x > 0.29 && join.y.abs() < 0.001);
        }
        let kitchen =
            rooms.iter().find(|room| room.furniture.iter().any(|item| item.kind == Kind::KitchenSink)).unwrap();
        let window = kitchen.furniture.iter().find(|item| item.kind == Kind::Window).unwrap();
        let center = place(kitchen, *window, origin).pos.x;
        assert!(back_left.max.x < center - window.size.x * 0.5);
        assert!(back_right.min.x > center + window.size.x * 0.5);
        assert!(uppers.iter().all(|upper| walls.iter().all(|wall| {
            let footprint = Rect::from_center_size(wall.pos.truncate(), wall.size.truncate());
            upper.intersection(footprint).size().min_element() < 0.001
        })));
    }
}
