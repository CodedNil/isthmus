//! Authored rooms, runtime furniture poses and controllable light sources.
use super::{layout, motion::Mover};
use crate::{
    home::{Kind, Object, Room},
    render::{Sun, SunSettings},
};
use isthmus::glam::{Vec2, Vec3};

pub struct Scene {
    pub(crate) floors: Vec<Object>,
    pub(crate) walls: Vec<Object>,
    pub(crate) objects: Vec<Object>,
    pub(crate) bounds: (Vec2, Vec2),
    light_entities: Vec<(&'static str, usize)>,
    movers: Vec<Mover>,
    pub(crate) lighting_revision: u64,
    pub(crate) geometry_revision: u64,
    pub sun: Sun,
    sun_settings: SunSettings,
    clock: f64,
}

impl Scene {
    pub fn new_at(rooms: &[Room], unix_seconds: f64, sun_settings: SunSettings) -> Self {
        let origin = layout::origin(rooms);
        let (floors, walls) = layout::compile(rooms, origin);
        let mut objects = Vec::new();
        let mut movers = Vec::new();
        let mut light_entities = Vec::new();
        for room in rooms {
            let first = objects.len();
            objects.extend(room.furniture.iter().map(|&item| layout::place(room, item, origin)));
            for motion in &room.motions {
                let index = first + motion.furniture;
                movers.push(Mover::new(index, &objects[index], motion));
            }
            for (offset, &item) in room.furniture.iter().enumerate() {
                if matches!(item.kind, Kind::Door | Kind::EntryDoor)
                    && !room.motions.iter().any(|m| m.furniture == offset)
                {
                    let index = first + offset;
                    let door = objects[index];
                    movers.push(Mover::door(index, door, layout::inward_turn(room, door, origin)));
                }
            }
            for door in layout::doors(room, origin) {
                movers.push(Mover::door(objects.len(), door, layout::inward_turn(room, door, origin)));
                objects.push(door);
            }
            for light in &room.lights {
                light_entities.push((light.entity_id, objects.len()));
                objects.push(layout::place(room, light.fixture, origin));
            }
        }
        let bounds =
            floors.iter().chain(&walls).fold((Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)), |(a, b), item| {
                let (p, r) = (item.pos.truncate(), item.size.truncate() * 0.5);
                (a.min(p - r), b.max(p + r))
            });
        Self {
            bounds: if floors.is_empty() { (-Vec2::ONE, Vec2::ONE) } else { bounds },
            floors,
            walls,
            objects,
            movers,
            light_entities,
            lighting_revision: 0,
            geometry_revision: 0,
            sun: Sun::at_utc(unix_seconds, sun_settings),
            sun_settings,
            clock: unix_seconds,
        }
    }

    pub fn movers(&self) -> &[Mover] {
        &self.movers
    }

    pub(crate) fn move_object(&mut self, index: usize, progress: f32) {
        let mover = &self.movers[index];
        if mover.apply(&mut self.objects, progress) {
            self.geometry_revision = self.geometry_revision.wrapping_add(1);
            let item = self.objects[mover.index()];
            // Direct shadows follow the moving leaf. Refresh the cached bounce when it settles.
            let settled = !mover.hinged() || progress <= 0.0 || progress >= 1.0;
            if settled && (matches!(item.kind, Kind::Door | Kind::EntryDoor | Kind::Window) || item.is_light()) {
                self.lighting_revision = self.lighting_revision.wrapping_add(1);
            }
        }
    }

    pub fn set_motion(&mut self, entity_id: &str, progress: f32) -> bool {
        let mut found = false;
        for index in 0..self.movers.len() {
            if self.movers[index].entity_id == entity_id {
                self.move_object(index, progress);
                found = true;
            }
        }
        found
    }

    pub fn light_entity_list(&self) -> Vec<(&'static str, u32)> {
        self.light_entities.iter().map(|&(entity, index)| (entity, index as u32)).collect()
    }

    pub fn set_light_state(&mut self, entity_id: &str, brightness: f32) -> bool {
        self.set_light_states(&[(entity_id, brightness)])
    }

    pub fn set_light_states(&mut self, states: &[(&str, f32)]) -> bool {
        let (mut found, mut changed) = (false, false);
        for &(entity, brightness) in states {
            let brightness = if brightness.is_finite() { brightness.clamp(0.0, 1.0) } else { 0.0 };
            for &(_, index) in self.light_entities.iter().filter(|&&(name, _)| name == entity) {
                let light = &mut self.objects[index];
                changed |= light.emission.to_bits() != brightness.to_bits();
                light.emission = brightness;
                found = true;
            }
        }
        self.lighting_revision = self.lighting_revision.wrapping_add(u64::from(changed));
        found
    }

    pub fn set_light_color(&mut self, entity_id: &str, color: Vec3) -> bool {
        let color = if color.is_finite() { color.max(Vec3::ZERO) } else { Vec3::ZERO };
        let mut found = false;
        for &(_, index) in self.light_entities.iter().filter(|&&(entity, _)| entity == entity_id) {
            let light = &mut self.objects[index];
            self.lighting_revision = self.lighting_revision.wrapping_add(u64::from(light.emission_color != color));
            light.emission_color = color;
            found = true;
        }
        found
    }

    pub fn update_time(&mut self, unix_seconds: f64) {
        // In thirty seconds the sun moves less than a texel in the world-space light field.
        if unix_seconds.is_finite() && (unix_seconds - self.clock).abs() >= 30.0 {
            self.set_time(unix_seconds);
        }
    }

    pub fn set_time(&mut self, unix_seconds: f64) {
        if unix_seconds.is_finite() {
            self.clock = unix_seconds;
            let sun = Sun::at_utc(unix_seconds, self.sun_settings);
            let moved = sun.radiance.max_element() > 0.0 && self.sun.direction != sun.direction;
            if moved || (self.sun.radiance, self.sun.sky) != (sun.radiance, sun.sky) {
                self.lighting_revision = self.lighting_revision.wrapping_add(1);
            }
            self.sun = sun;
        }
    }
}
