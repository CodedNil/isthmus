//! Sparse candidate grid: cells certified by each object's SDF, with Chebyshev skip distances through empty space.
//!
//! A ray walks the grid front to back. Empty cells store how many cells around them are empty too, so the ray leaps
//! out of that whole cube at once. Occupied cells list only the objects whose surface can pass through them, and
//! each is marched only across the cell, so the first cell with a hit ends the walk.
use crate::{
    home::{Kind, Material, Object},
    render::WALL_HEIGHT,
    scene::{self, Distance, FAR, trace::Ray},
};
use isthmus::prelude::*;

/// Edge length of one cell, in metres.
pub const CELL: f32 = 0.04;
/// Set on empty cells; the low byte holds the Chebyshev distance to the nearest occupied cell.
pub const EMPTY: u32 = 1 << 31;

#[derive(Clone, Copy, ShaderData)]
pub struct Grid {
    pub origin: Vec3,
    pub size: UVec3,
}

/// What a ray needs of an object: a third the size of [`Object`], so walking the grid loads little.
#[derive(Clone, Copy, ShaderData)]
pub struct Shape {
    pub pos: Vec3,
    pub rotation: Vec2,
    pub size: Vec3,
    /// Half-size of the object's box in its own frame.
    pub extent: Vec3,
    pub kind: Kind,
}

impl Shape {
    pub fn of(item: Object) -> Self {
        Self { pos: item.pos, rotation: item.rotation, size: item.size, extent: item.local_extent(), kind: item.kind }
    }

    pub const fn object(self) -> Object {
        Object { rotation: self.rotation, ..Object::new(self.kind, self.pos, self.size, Material::Wood) }
    }

    const fn is_light(self) -> bool {
        matches!(self.kind, Kind::Downlight | Kind::Lamp)
    }
}

/// Whether an object is a procedural model, marched through its SDF, rather than an analytic surface.
pub const fn procedural(kind: Kind) -> bool {
    !matches!(kind, Kind::Box | Kind::Ceiling | Kind::GlassPane | Kind::Leaf | Kind::ShieldLeaf | Kind::Stem)
}

/// Which surfaces a query sees.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Query {
    /// The camera: glass panes are hit, for the caller to cross, and the cutaway hides ceilings from above.
    View,
    /// A camera inside the rooms, which sees ceilings: built like the view grid, with them.
    Eye,
    /// Light transport: emitters and glass let light through.
    Shadow,
}

impl Grid {
    fn cell_of(self, point: Vec3) -> UVec3 {
        ((point - self.origin) / CELL)
            .floor()
            .max_num(Vec3::ZERO)
            .min_num((self.size - UVec3::ONE).as_vec3())
            .as_uvec3()
    }

    pub const fn index(self, cell: UVec3) -> usize {
        (cell.x + self.size.x * (cell.y + self.size.y * cell.z)) as usize
    }

    fn max(self) -> Vec3 {
        self.origin + self.size.as_vec3() * CELL
    }
}

/// Whether a query skips an object entirely.
fn hidden(item: Shape, query: Query, origin: Vec3) -> bool {
    match query {
        Query::View | Query::Eye => matches!(item.kind, Kind::Ceiling | Kind::Downlight) && origin.z > WALL_HEIGHT,
        Query::Shadow => item.is_light() || item.kind == Kind::GlassPane,
    }
}

/// The nearest surface of one object along the ray inside `[enter, exit]`.
#[inline(never)]
pub fn object_hit<const PROCEDURAL: bool>(
    item: Shape,
    origin: Vec3,
    direction: Vec3,
    enter: f32,
    exit: f32,
    pixel_angle: f32,
) -> f32 {
    let local = scene::unrotate_z(origin - item.pos, item.rotation);
    let ray = scene::unrotate_z(direction, item.rotation);
    let extent = item.extent;
    let (near, far) = Ray::new(local, ray).bounds(-extent, extent);
    let enter = enter.max_num(near);
    let exit = exit.min_num(far);
    if enter > exit {
        return FAR;
    }
    // Architectural boxes are their own bounds, so the slab entry is the hit.
    if matches!(item.kind, Kind::Box | Kind::Ceiling | Kind::GlassPane) {
        return if near >= enter && near <= exit { near } else { FAR };
    }
    match item.kind {
        Kind::Leaf | Kind::ShieldLeaf => {
            scene::trace::leaf(local, ray, item.size, enter, exit, item.kind == Kind::ShieldLeaf)
        }
        Kind::Stem => scene::trace::stem(local, ray, item.size),
        _ if PROCEDURAL => scene::intersect_local(item.object(), local, ray, enter, exit, pixel_angle),
        _ => FAR,
    }
}

/// Nearest hit along a ray, and the object hit; `limit` bounds the search. `ANY_HIT` returns the first hit found.
#[inline(never)]
pub fn cast<const ANY_HIT: bool, const PROCEDURAL: bool>(
    grid: Grid,
    cells: &[u32],
    candidates: &[u32],
    objects: &[Shape],
    query: Query,
    origin: Vec3,
    direction: Vec3,
    pixel_angle: f32,
    limit: f32,
) -> (f32, u32) {
    let ray = Ray::new(origin, direction);
    let (start, end) = ray.bounds(grid.origin, grid.max());
    let end = end.min_num(limit);
    let mut t = start;
    let margin = CELL * 0.02;
    let mut steps = 0;
    while t <= end && steps < 768 {
        steps += 1;
        let cell = grid.cell_of(origin + direction * (t + CELL * 0.0005));
        let low = grid.origin + cell.as_vec3() * CELL;
        let value = cells[grid.index(cell)];
        if value & EMPTY != 0 {
            // Every cell within this Chebyshev radius is empty, so the ray leaves the whole cube.
            let reach = ((value & 255).max(1) - 1) as f32 * CELL;
            let (_, mut exit) = ray.bounds(low - reach, low + CELL + reach);
            // A ray falling at 45° or steeper may also drop through the empty pyramid below the cell.
            let layers = (value >> 8) & 255;
            if layers > 0 && direction.z < 0.0 && direction.x.abs().max_num(direction.y.abs()) <= -direction.z {
                exit = exit.max_num((low.z - (layers - 1) as f32 * CELL - origin.z) / direction.z);
            }
            t = exit.max_num(t + CELL * 0.001);
            continue;
        }
        let (_, exit) = ray.bounds(low, low + CELL);
        let mut nearest = FAR;
        let mut object = 0;
        let count = candidates[value as usize];
        let mut index = 0;
        while index < count {
            let id = candidates[value as usize + 1 + index as usize];
            index += 1;
            let item = objects[id as usize];
            if hidden(item, query, origin) || (!PROCEDURAL && procedural(item.kind)) {
                continue;
            }
            let hit = object_hit::<PROCEDURAL>(
                item,
                origin,
                direction,
                (t - margin).max_num(start),
                (exit + margin).min_num(nearest),
                pixel_angle,
            );
            if hit < nearest && hit <= end {
                nearest = hit;
                object = id;
                if ANY_HIT {
                    return (nearest, object);
                }
            }
        }
        if nearest < FAR {
            return (nearest, object);
        }
        t = exit.max_num(t + CELL * 0.001);
    }
    (FAR, 0)
}

/// The objects listed in the cell holding `point`, or `None` outside the grid or in an empty cell.
pub fn candidates_at<'list>(grid: Grid, cells: &[u32], candidates: &'list [u32], point: Vec3) -> Option<&'list [u32]> {
    let cell = (point - grid.origin) / CELL;
    if cell.cmplt(Vec3::ZERO).any() || cell.cmpge(grid.size.as_vec3()).any() {
        return None;
    }
    let value = cells[grid.index(cell.as_uvec3())];
    if value & EMPTY != 0 {
        return None;
    }
    let start = value as usize + 1;
    Some(&candidates[start..start + candidates[value as usize] as usize])
}

/// Whether two points see each other, with a 1 mm guard at each end.
pub fn visible(grid: Grid, cells: &[u32], candidates: &[u32], objects: &[Shape], from: Vec3, to: Vec3) -> bool {
    let delta = to - from;
    let length = delta.length();
    length <= 0.002
        || cast::<true, true>(
            grid,
            cells,
            candidates,
            objects,
            Query::Shadow,
            from,
            delta / length,
            0.0,
            length - 0.001,
        )
        .0 >= FAR
}

/// Builds the grid of what `query` can see. Objects that move are listed everywhere they can reach.
///
/// The view grid leaves out ceilings: the camera looks straight down, so it never sees them, and
/// keeping them would fill the cells under the roof and stop every ray's leap through the rooms.
pub fn build(objects: &[Object], min: Vec3, max: Vec3, query: Query) -> (Grid, Vec<u32>, Vec<u32>) {
    build_with(objects, min, max, query, true)
}

/// [`build`], leaving out procedural models unless `models`; the camera draws those over their own bounds.
pub fn build_with(objects: &[Object], min: Vec3, max: Vec3, query: Query, models: bool) -> (Grid, Vec<u32>, Vec<u32>) {
    use crate::parallel;
    let origin = min - CELL;
    let size = ((max + CELL - origin) / CELL).ceil().as_uvec3().max(UVec3::ONE);
    let grid = Grid { origin, size };
    let radius = CELL * 0.5 * 3.0f32.sqrt();
    // Each object marks the cells its surface can pass through, judged by its distance bound at the cell centre.
    let marks: Vec<Vec<u32>> = parallel::map(objects.len(), |id| {
        let item = objects[id];
        let left_out = match query {
            Query::View => item.kind == Kind::Ceiling,
            Query::Eye => false,
            Query::Shadow => hidden(Shape::of(item), query, Vec3::ZERO),
        };
        if left_out || (!models && procedural(item.kind)) {
            return Vec::new();
        }
        let half = item.extent();
        let (sin, cos) = (item.rotation.x.abs(), item.rotation.y.abs());
        let extent = vec3(cos * half.x + sin * half.y, sin * half.x + cos * half.y, half.z);
        let low = grid.cell_of(item.pos - extent);
        let high = grid.cell_of(item.pos + extent);
        let mut cells = Vec::new();
        for z in low.z..=high.z {
            for y in low.y..=high.y {
                for x in low.x..=high.x {
                    let cell = uvec3(x, y, z);
                    let centre = origin + (cell.as_vec3() + 0.5) * CELL;
                    let keep = item.is_dynamic() || {
                        let local = scene::unrotate_z(centre - item.pos, item.rotation);
                        let distance = if matches!(item.kind, Kind::Box | Kind::Ceiling | Kind::GlassPane) {
                            scene::box_sdf(local, item.size)
                        } else {
                            scene::render_furniture::<Distance>(item.kind, local, item.size).0
                        };
                        // Interior bounds are loose, so only cells deep inside a solid are left out.
                        distance <= radius * 1.25 + 0.002 && distance >= -radius * 3.0
                    };
                    if keep {
                        cells.push(grid.index(cell) as u32);
                    }
                }
            }
        }
        cells
    });
    let total = size.x as usize * size.y as usize * size.z as usize;
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); total];
    for (id, cells) in marks.iter().enumerate() {
        for &cell in cells {
            lists[cell as usize].push(id as u32);
        }
    }
    // Chebyshev distance to the nearest occupied cell, by breadth-first search over the 26 neighbours.
    let mut distance = vec![u8::MAX; total];
    let mut frontier: Vec<usize> = (0..total).filter(|&cell| !lists[cell].is_empty()).collect();
    for &cell in &frontier {
        distance[cell] = 0;
    }
    let (sx, sy, sz) = (size.x as i32, size.y as i32, size.z as i32);
    let mut level = 0u8;
    while !frontier.is_empty() && level < 254 {
        level += 1;
        let mut next = Vec::new();
        for &cell in &frontier {
            let (x, y, z) = ((cell as i32) % sx, (cell as i32 / sx) % sy, cell as i32 / (sx * sy));
            for dz in -1..=1 {
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let (nx, ny, nz) = (x + dx, y + dy, z + dz);
                        if nx < 0 || ny < 0 || nz < 0 || nx >= sx || ny >= sy || nz >= sz {
                            continue;
                        }
                        let neighbour = (nx + sx * (ny + sy * nz)) as usize;
                        if distance[neighbour] == u8::MAX {
                            distance[neighbour] = level;
                            next.push(neighbour);
                        }
                    }
                }
            }
        }
        frontier = next;
    }
    // Layers of the empty pyramid under each cell, widening by a cell per layer: a cell whose neighbours are empty
    // extends the shallowest pyramid of the nine cells beneath it.
    let mut layers = vec![0u8; total];
    for z in 0..sz {
        for y in 0..sy {
            for x in 0..sx {
                let cell = (x + sx * (y + sy * z)) as usize;
                if distance[cell] < 2 {
                    continue;
                }
                let mut below = u8::MAX;
                if z > 0 {
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            let (nx, ny) = ((x + dx).clamp(0, sx - 1), (y + dy).clamp(0, sy - 1));
                            below = below.min(layers[(nx + sx * (ny + sy * (z - 1))) as usize]);
                        }
                    }
                }
                layers[cell] = below.saturating_add(1);
            }
        }
    }
    let mut candidates = Vec::new();
    let cells = lists
        .iter()
        .zip(distance.iter().zip(&layers))
        .map(|(list, (&distance, &layers))| {
            if list.is_empty() {
                EMPTY | u32::from(distance) | (u32::from(layers) << 8)
            } else {
                let at = candidates.len() as u32;
                candidates.push(list.len() as u32);
                candidates.extend_from_slice(list);
                at
            }
        })
        .collect();
    (grid, cells, candidates)
}

#[cfg(test)]
mod tests {
    use crate::{
        home,
        render::{Scene, SunSettings, geometry::grid::*},
        scene,
    };
    #[test]
    fn grid_hits_match_the_bvh_for_view_and_shadow_rays() {
        let scene = Scene::new_at(&home::rooms(), 1_782_043_200.0, SunSettings::default());
        let min = scene.nodes[0].min;
        let max = scene.nodes[0].max;
        let view = build(&scene.objects, min, max, Query::View);
        let light = build(&scene.objects, min, max, Query::Shadow);
        let shapes: Vec<Shape> = scene.objects.iter().map(|&item| Shape::of(item)).collect();
        let mut state = 0x1234_5678u32;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as f32 / u32::MAX as f32
        };
        let mut mismatches = 0;
        let total = 4000;
        for sample in 0..total {
            let origin = min + (max - min) * vec3(random(), random(), random() * 0.9);
            let mut direction = vec3(random() - 0.5, random() - 0.5, random() - 0.5).normalize();
            let shadow = sample % 2 == 0;
            // The camera always looks down, and the view grid has no ceilings.
            if !shadow {
                direction.z = -direction.z.abs().max(0.3);
                direction = direction.normalize();
            }
            // Rays that start inside a solid have no well-defined first surface.
            let inside = scene.objects.iter().any(|item| {
                let local = scene::unrotate_z(origin - item.pos, item.rotation);
                local.abs().cmplt(item.local_extent()).all()
                    && scene::render_furniture::<Distance>(item.kind, local, item.size).0 < 0.001
            });
            if inside {
                continue;
            }
            let (expected, _) = if shadow {
                scene::cast::<true, false>(origin, direction, &scene.nodes, &scene.objects, 0.0, 3.0)
            } else {
                scene::cast::<false, true>(origin, direction, &scene.nodes, &scene.objects, 0.0, FAR)
            };
            let query = if shadow { Query::Shadow } else { Query::View };
            let limit = if shadow { 3.0 } else { FAR };
            let (grid, cells, candidates) = if shadow { &light } else { &view };
            let (actual, _) =
                cast::<false, true>(*grid, cells, candidates, &shapes, query, origin, direction, 0.0, limit);
            let agree = if shadow {
                (expected > 0.0) == (actual >= FAR)
            } else {
                (expected - actual).abs() < 0.003 || (expected >= FAR && actual >= FAR)
            };
            if !agree {
                mismatches += 1;
            }
        }
        assert!(mismatches * 200 < total, "{mismatches}/{total} rays disagree with the BVH");
    }
}
