//! The compiled scene: its objects, a BVH for CPU tools, the moving objects and the state of every light source.
use crate::{
    home::{Kind, Object, Room},
    render::{
        geometry::{
            layout,
            motion::{MOVERS, Mover},
            plants,
        },
        light::sun::{Sun, SunSettings},
    },
};
use isthmus::{
    ShaderData,
    glam::{UVec4, Vec3},
};

#[derive(Clone, Copy, ShaderData)]
pub struct Node {
    pub min: Vec3,
    pub max: Vec3,
    pub skip: u32,
    pub object: u32,
}

pub const BRANCH: u32 = u32::MAX;

pub struct Scene {
    signature: u64,
    pub objects: Vec<Object>,
    pub nodes: Vec<Node>,
    pub lights: Vec<u32>,
    /// The object reflected rays follow, or 0 when the home has no mirror.
    pub mirror: u32,
    /// Changes whenever a light source or a moving object changes, so the cache is recomposed.
    pub lighting_revision: u64,
    light_entities: Vec<(&'static str, u32)>,
    movers: Vec<Mover>,
    pub radius: f32,
    pub sun: Sun,
    pub sun_settings: SunSettings,
    clock: f64,
}

impl Scene {
    /// Cheap geometry fingerprint that needs no tracing.
    pub fn geometry_signature(rooms: &[Room]) -> u64 {
        source_signature(rooms)
    }

    pub const fn signature(&self) -> u64 {
        self.signature
    }

    /// Builds the scene for an explicit clock, so previews and tests are deterministic.
    pub fn new_at(rooms: &[Room], unix_seconds: f64, sun_settings: SunSettings) -> Self {
        let sun = Sun::at_utc(unix_seconds, sun_settings);
        let (objects, nodes, light_entities) = geometry(rooms);
        let radius = nodes.first().map_or(0.0, |node| node.min.abs().max(node.max.abs()).length());
        let lights: Vec<u32> = (0..objects.len() as u32).filter(|&i| objects[i as usize].is_light()).collect();
        let mirror = objects.iter().position(|item| item.kind == Kind::Mirror).unwrap_or(0) as u32;
        let movers: Vec<_> = objects
            .iter()
            .enumerate()
            .filter(|(_, object)| object.is_dynamic())
            .zip(rooms.iter().flat_map(|room| &room.motions))
            .map(|((index, object), motion)| Mover::new(index, object, motion))
            .collect();
        assert!(movers.len() <= MOVERS, "at most {MOVERS} objects can move");
        Self {
            signature: source_signature(rooms),
            sun,
            sun_settings,
            clock: unix_seconds,
            objects,
            nodes,
            lights,
            mirror,
            lighting_revision: 0,
            light_entities,
            movers,
            radius,
        }
    }

    /// The scene's bounds.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        self.nodes.first().map_or((Vec3::ZERO, Vec3::ONE), |node| (node.min, node.max))
    }

    /// Each fixture's object index with the entity that controls it.
    pub fn light_entity_list(&self) -> Vec<(&'static str, u32)> {
        self.light_entities.clone()
    }

    /// Sets an entity's output in [0, 1] on every fixture in its group, including bounced light.
    pub fn set_light_state(&mut self, entity_id: &str, brightness: f32) -> bool {
        self.set_light_states(&[(entity_id, brightness)])
    }

    /// Applies several entity changes with one recomposition of the cache.
    pub fn set_light_states(&mut self, states: &[(&str, f32)]) -> bool {
        let mut found = false;
        let mut changed = false;
        for &(entity_id, brightness) in states {
            let brightness = if brightness.is_finite() { brightness.clamp(0.0, 1.0) } else { 0.0 };
            for &(entity, index) in &self.light_entities {
                if entity == entity_id {
                    changed |= self.objects[index as usize].emission.to_bits() != brightness.to_bits();
                    self.objects[index as usize].emission = brightness;
                    found = true;
                }
            }
        }
        if changed {
            self.lighting_revision = self.lighting_revision.wrapping_add(1);
        }
        found
    }

    /// Sets an entity's linear RGB colour, including its cached bounces.
    pub fn set_light_color(&mut self, entity_id: &str, color: Vec3) -> bool {
        let color = if color.is_finite() { color.max(Vec3::ZERO) } else { Vec3::ZERO };
        let mut found = false;
        let mut changed = false;
        for &(entity, index) in &self.light_entities {
            if entity == entity_id {
                let light = &mut self.objects[index as usize];
                changed |= light.emission_color != color;
                light.emission_color = color;
                found = true;
            }
        }
        if changed {
            self.lighting_revision = self.lighting_revision.wrapping_add(1);
        }
        found
    }

    /// The objects that move at runtime, in authored order.
    pub fn movers(&self) -> &[Mover] {
        &self.movers
    }

    /// Where the moving objects are in `objects`; unused slots hold `u32::MAX`.
    pub fn dynamic_objects(&self) -> UVec4 {
        let mut slots = [u32::MAX; MOVERS];
        for (slot, mover) in slots.iter_mut().zip(&self.movers) {
            *slot = mover.index();
        }
        UVec4::from_array(slots)
    }

    /// Slides a moving object between its authored pose (0) and its moved one (1). Returns whether any object has
    /// that name.
    pub fn set_motion(&mut self, entity_id: &str, progress: f32) -> bool {
        let mut found = false;
        for mover in &self.movers {
            if mover.entity_id == entity_id {
                found = true;
                mover.apply(&mut self.objects, progress);
            }
        }
        found
    }

    /// Moves the sun to the clock; the light cache follows when the sun has moved far enough.
    pub fn update_time(&mut self, unix_seconds: f64) {
        if !unix_seconds.is_finite() {
            return;
        }
        if self.clock as i64 != unix_seconds as i64 {
            self.sun = Sun::at_utc(unix_seconds, self.sun_settings);
        }
        self.clock = unix_seconds;
    }

    /// Jumps to a time, for captures.
    pub fn set_time(&mut self, unix_seconds: f64) {
        if !unix_seconds.is_finite() {
            return;
        }
        self.clock = unix_seconds;
        self.lighting_revision = self.lighting_revision.wrapping_add(1);
        self.sun = Sun::at_utc(unix_seconds, self.sun_settings);
    }
}

fn source_signature(rooms: &[Room]) -> u64 {
    let mut words = Vec::new();
    // Quantized so baked assets tolerate sub-micron trigonometric differences.
    let scalar = |value: f32| (f64::from(value) * 100_000.0).round() as i32 as u32;
    let object = |item: Object, words: &mut Vec<u32>| {
        words.extend([item.kind as u32, item.material as u32]);
        words.extend(item.pos.to_array().into_iter().map(scalar));
        words.extend(item.size.to_array().into_iter().map(scalar));
        words.extend(item.rotation.to_array().into_iter().map(scalar));
        words.extend(item.exterior.to_array().into_iter().map(scalar));
    };
    for room in rooms {
        words.extend(room.position.to_array().into_iter().map(scalar));
        words.extend([room.walls.bits(), room.floor as u32, room.outline.len() as u32]);
        for point in &room.outline {
            words.extend(point.to_array().into_iter().map(scalar));
        }
        words.push(room.openings.len() as u32);
        for opening in &room.openings {
            words.extend(opening.pos.to_array().into_iter().map(scalar));
            words.extend(opening.size.to_array().into_iter().map(scalar));
        }
        words.push(room.furniture.len() as u32);
        for &item in &room.furniture {
            object(item, &mut words);
        }
        words.push(room.lights.len() as u32);
        for light in &room.lights {
            object(light.fixture, &mut words);
            words.push(light.entity_id.len() as u32);
            words.extend(light.entity_id.bytes().map(u32::from));
        }
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in env!("LARES_SCENE_VERSION").bytes().chain(words.into_iter().flat_map(u32::to_le_bytes)) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn geometry(rooms: &[Room]) -> (Vec<Object>, Vec<Node>, Vec<(&'static str, u32)>) {
    let objects = plants::compile(&layout::compile(rooms));
    let mut names = rooms.iter().flat_map(|room| room.lights.iter().map(|light| light.entity_id));
    // Fixture bindings follow their objects through the BVH reordering.
    let entities: Vec<_> = objects.iter().map(|o| if o.is_light() { names.next() } else { None }).collect();
    let mut leaves: Vec<_> = objects
        .iter()
        .copied()
        .enumerate()
        .map(|(index, object)| {
            let half = object.extent();
            let (sin, cos) = (object.rotation.x.abs(), object.rotation.y.abs());
            let extent = Vec3::new(cos * half.x + sin * half.y, sin * half.x + cos * half.y, half.z);
            Node { min: object.pos - extent, max: object.pos + extent, skip: 0, object: index as u32 }
        })
        .collect();
    let mut nodes = Vec::with_capacity(leaves.len() * 2);
    if cfg!(test) && !leaves.is_empty() {
        build(&mut leaves, &mut nodes);
    } else if !leaves.is_empty() {
        // Rays walk the grids; only tests walk the hierarchy, so the app keeps just its root for the bounds.
        let min = leaves.iter().fold(Vec3::splat(f32::MAX), |v, n| v.min(n.min));
        let max = leaves.iter().fold(Vec3::splat(f32::MIN), |v, n| v.max(n.max));
        nodes.push(Node { min, max, skip: 1, object: BRANCH });
    }
    // Object IDs keep authored order so baked responses and light slots match baked assets.
    let light_entities =
        entities.iter().enumerate().filter_map(|(index, &name)| name.map(|name| (name, index as u32))).collect();
    (objects, nodes, light_entities)
}

fn build(leaves: &mut [Node], nodes: &mut Vec<Node>) {
    let slot = nodes.len();
    if leaves.len() == 1 {
        nodes.push(Node { skip: (slot + 1) as u32, ..leaves[0] });
        return;
    }
    let min = leaves.iter().fold(Vec3::splat(f32::MAX), |v, n| v.min(n.min));
    let max = leaves.iter().fold(Vec3::splat(f32::MIN), |v, n| v.max(n.max));
    nodes.push(Node { min, max, skip: 0, object: BRANCH });
    // Surface-area heuristic, so large floors are not grouped with tiny foliage.
    let area = |min: Vec3, max: Vec3| {
        let extent = max - min;
        extent.x * extent.y + extent.y * extent.z + extent.z * extent.x
    };
    let sort = |items: &mut [Node], axis| {
        items.sort_unstable_by(|a, b| (a.min[axis] + a.max[axis]).total_cmp(&(b.min[axis] + b.max[axis])));
    };
    let mut best = (f32::MAX, 0, leaves.len() / 2);
    for axis in 0..3 {
        sort(leaves, axis);
        let mut bounds = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        let prefix: Vec<_> = leaves
            .iter()
            .map(|node| {
                bounds = (bounds.0.min(node.min), bounds.1.max(node.max));
                area(bounds.0, bounds.1)
            })
            .collect();
        bounds = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for middle in (1..leaves.len()).rev() {
            let node = leaves[middle];
            bounds = (bounds.0.min(node.min), bounds.1.max(node.max));
            let cost = prefix[middle - 1] * middle as f32 + area(bounds.0, bounds.1) * (leaves.len() - middle) as f32;
            if cost < best.0 {
                best = (cost, axis, middle);
            }
        }
    }
    sort(leaves, best.1);
    let (left, right) = leaves.split_at_mut(best.2);
    // Tall geometry first gives overhead rays an early hit.
    let height = |items: &[Node]| items.iter().fold(f32::MIN, |height, node| height.max(node.max.z));
    let (near, far) = if height(left) >= height(right) { (left, right) } else { (right, left) };
    build(near, nodes);
    build(far, nodes);
    nodes[slot].skip = nodes.len() as u32;
}
