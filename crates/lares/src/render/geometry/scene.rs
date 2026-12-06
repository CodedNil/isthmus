//! Authored rooms, runtime furniture poses and controllable light sources.
use super::{layout, motion::Mover};
use crate::{
    home::{Kind, Object, Room},
    net::{EnergyReadings, Snapshot, outdoor::Forecast},
    render::{
        Perspective, Sun, SunSettings,
        light::photometry,
        style::{FURNITURE, Mark},
    },
};
use isthmus::glam::{FloatExt as _, Vec2, Vec3};
use isthmus_2d::Rect;
use std::sync::Arc;

struct ControlledLight {
    entity: &'static str,
    index: usize,
    default_color: Vec3,
    dimmable: Option<bool>,
    level: f32,
    color: Vec3,
}

pub struct Scene {
    pub(crate) room_regions: Vec<RoomRegion>,
    pub(crate) room_glows: Vec<f32>,
    pub(crate) floors: Vec<Object>,
    pub(crate) walls: Vec<Object>,
    pub(crate) wall_faces: Vec<Object>,
    pub(crate) opening_walls: Vec<Object>,
    pub(crate) objects: Vec<Object>,
    pub(crate) bounds: (Vec2, Vec2),
    pub(crate) entrance: Option<Vec2>,
    pub(crate) forecast: Option<Arc<Forecast>>,
    pub(crate) power_meter: Option<Vec2>,
    pub energy: EnergyReadings,
    pub(crate) power_history: Option<Vec<Option<f32>>>,
    light_entities: Vec<ControlledLight>,
    movers: Vec<Mover>,
    pub(crate) lighting_revision: u64,
    pub(crate) geometry_revision: u64,
    pub sun: Sun,
    sun_settings: SunSettings,
    clock: f64,
}

pub struct RoomRegion {
    pub outline: Vec<Vec2>,
    pub bounds: Rect,
}

impl RoomRegion {
    pub fn rounded_outline(&self) -> impl Iterator<Item = Vec2> + '_ {
        let count = self.outline.len();
        self.outline.iter().enumerate().flat_map(move |(index, &corner)| {
            let before = self.outline[(index + count - 1) % count] - corner;
            let after = self.outline[(index + 1) % count] - corner;
            let trim = 0.195f32.min(before.length().min(after.length()) * 0.35);
            let start = corner + before.normalize_or_zero() * trim;
            let end = corner + after.normalize_or_zero() * trim;
            (0..=5).map(move |step| {
                let t = step as f32 / 5.0;
                start.lerp(corner, t).lerp(corner.lerp(end, t), t)
            })
        })
    }
}

impl Scene {
    pub fn new_at(rooms: &[Room], unix_seconds: f64, sun_settings: SunSettings) -> Self {
        let origin = layout::origin(rooms);
        let room_regions: Vec<_> = rooms
            .iter()
            .filter(|room| !room.outline.is_empty())
            .map(|room| {
                let outline: Vec<_> =
                    room.outline.iter().map(|&point| layout::world(room.position + point, origin)).collect();
                let bounds = outline
                    .iter()
                    .copied()
                    .fold(Rect::new(Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)), |bounds, point| {
                        Rect::new(bounds.min.min(point), bounds.max.max(point))
                    });
                RoomRegion { outline, bounds }
            })
            .collect();
        let (floors, walls, wall_faces) = layout::compile(rooms, origin);
        let opening_walls = rooms
            .iter()
            .flat_map(|room| room.opening_walls.iter().map(move |&wall| layout::place(room, wall, origin)))
            .collect();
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
            for (offset, &door) in objects[first..].iter().enumerate() {
                if matches!(door.kind, Kind::Door | Kind::EntryDoor)
                    && !room.motions.iter().any(|m| m.furniture == offset)
                {
                    movers.push(Mover::door(first + offset, door, layout::inward_turn(room, door, origin)));
                }
            }
            for door in &room.doors {
                let leaf = layout::place(room, door.leaf, origin);
                let turn = layout::inward_turn(room, leaf, origin);
                movers.push(Mover::door(objects.len(), leaf, if door.outward { -turn } else { turn }));
                objects.push(leaf);
            }
            for light in &room.lights {
                if let Some(entity) = light.entity_id {
                    light_entities.push(ControlledLight {
                        entity,
                        index: objects.len(),
                        default_color: light.fixture.emission_color,
                        dimmable: None,
                        level: light.fixture.emission,
                        color: light.fixture.emission_color,
                    });
                }
                objects.push(layout::place(room, light.fixture, origin));
            }
        }
        let bounds =
            floors.iter().chain(&walls).fold((Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)), |(a, b), item| {
                let (p, r) = (item.pos.truncate(), item.size.truncate() * 0.5);
                (a.min(p - r), b.max(p + r))
            });
        let entrance = objects.iter().find(|item| item.kind == Kind::EntryDoor).map(|item| item.pos.truncate());
        Self {
            room_glows: vec![0.0; room_regions.len()],
            room_regions,
            bounds: if floors.is_empty() { (-Vec2::ONE, Vec2::ONE) } else { bounds },
            entrance,
            forecast: None,
            floors,
            walls,
            wall_faces,
            opening_walls,
            objects,
            power_meter: rooms.iter().find(|room| room.power_meter).map(|room| layout::world(room.position, origin)),
            energy: EnergyReadings::default(),
            power_history: None,
            movers,
            light_entities,
            lighting_revision: 0,
            geometry_revision: 0,
            sun: Sun::at_utc(unix_seconds, sun_settings),
            sun_settings,
            clock: unix_seconds,
        }
    }

    pub(crate) fn room_at(&self, point: Vec2) -> Option<usize> {
        self.room_regions.iter().position(|room| layout::contains_outline(&room.outline, point))
    }

    pub fn movers(&self) -> &[Mover] {
        &self.movers
    }

    pub(crate) fn move_object(&mut self, index: usize, progress: f32) {
        let mover = &mut self.movers[index];
        if mover.apply(&mut self.objects, progress) {
            self.geometry_revision = self.geometry_revision.wrapping_add(1);
            let item = self.objects[mover.index()];
            if item.kind == Kind::Window || item.is_light() {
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
        self.light_entities.iter().map(|light| (light.entity, light.index as u32)).collect()
    }

    pub(crate) fn light_sources(&self) -> impl Iterator<Item = &Object> {
        let windows = self.objects.iter().filter(|item| item.kind == Kind::Window);
        windows.chain(self.light_entities.iter().map(|light| &self.objects[light.index]))
    }

    pub(crate) fn light_at(&self, view: Perspective, cursor: Vec2) -> Option<(usize, &'static str, bool)> {
        self.light_entities
            .iter()
            .filter_map(|light| {
                let dimmable = light.dimmable?;
                let (center, radius) = self.light_marker(view, light.index);
                let distance = (center - cursor).length_squared();
                (distance <= radius.max(13.0).powi(2)).then_some(((light.index, light.entity, dimmable), distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(light, _)| light)
    }

    pub(crate) fn light_marker(&self, view: Perspective, index: usize) -> (Vec2, f32) {
        let mark = Mark::new(self.objects[index], FURNITURE);
        let (center, scale) = view.project_at(mark.quad.center, mark.top);
        (center, mark.radius * scale)
    }

    pub fn set_light_state(&mut self, entity_id: &str, brightness: f32) -> bool {
        let (mut found, mut changed) = (false, false);
        let brightness = if brightness.is_finite() { brightness.clamp(0.0, 1.0) } else { 0.0 };
        for light in self.light_entities.iter_mut().filter(|light| light.entity == entity_id) {
            let fixture = &mut self.objects[light.index];
            changed |= fixture.emission.to_bits() != brightness.to_bits();
            fixture.emission = brightness;
            light.level = brightness;
            found = true;
        }
        self.lighting_revision = self.lighting_revision.wrapping_add(u64::from(changed));
        found
    }

    pub(crate) fn sync_home(&mut self, snapshot: &Snapshot) {
        self.energy = snapshot.energy;
        self.power_history.clone_from(&snapshot.power_history);
        let mut changed = false;
        for control in &mut self.light_entities {
            let light = snapshot.light(control.entity);
            let fixture = &mut self.objects[control.index];
            control.dimmable = light.map(|light| light.dimmable);
            // A power-on report can arrive before the dimmer level.
            if light.is_some_and(|light| light.awaiting_brightness) {
                continue;
            }
            control.level = light.and_then(|light| light.level).unwrap_or_default();
            if let Some(light) = light.filter(|_| control.level > 0.0) {
                control.color = light.kelvin.map_or_else(
                    || light.rgb.map_or(control.default_color, photometry::linear_srgb),
                    |kelvin| photometry::indoor_white(f32::from(kelvin)),
                );
                if fixture.emission <= 0.0 {
                    fixture.emission_color = control.color;
                }
            } else if light.is_none() {
                changed |= fixture.emission > 0.0;
                fixture.emission = 0.0;
            }
        }
        self.lighting_revision = self.lighting_revision.wrapping_add(u64::from(changed));
    }

    pub(crate) fn advance_lights(&mut self, elapsed: f32) -> bool {
        let blend = 1.0 - (-elapsed * 28.0).exp();
        let mut changed = false;
        let mut fading = false;
        for control in &self.light_entities {
            let fixture = &mut self.objects[control.index];
            let level = if (fixture.emission - control.level).abs() < 0.002 {
                control.level
            } else {
                fixture.emission.lerp(control.level, blend)
            };
            let color = if (fixture.emission_color - control.color).abs().max_element() < 0.002 {
                control.color
            } else {
                fixture.emission_color.lerp(control.color, blend)
            };
            changed |= fixture.emission.to_bits() != level.to_bits() || fixture.emission_color != color;
            fading |= control.level.to_bits() != level.to_bits() || control.color != color;
            fixture.emission = level;
            fixture.emission_color = color;
        }
        self.lighting_revision = self.lighting_revision.wrapping_add(u64::from(changed));
        fading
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home;
    use isthmus::glam::vec2;

    #[test]
    fn bathroom_sink_and_vanity_share_an_outline_flush_with_the_wall() {
        let scene = Scene::new_at(&home::rooms(), 0.0, SunSettings::default());
        let fixture = |kind| Mark::new(*scene.objects.iter().find(|item| item.kind == kind).unwrap(), FURNITURE);
        let sink = fixture(Kind::Sink);
        let vanity = fixture(Kind::Vanity);
        assert_eq!(sink.quad.center, vanity.quad.center);
        assert_eq!(sink.quad.axis, vanity.quad.axis);
        assert_eq!(sink.quad.size, vanity.quad.size);
        assert!((sink.radius - vanity.radius).abs() < 0.0001);
        assert!((sink.base - vanity.top).abs() < 0.0001);
        let center = sink.quad.center;
        let wall_face = scene
            .walls
            .iter()
            .filter(|wall| wall.pos.y > center.y && (wall.pos.x - center.x).abs() < wall.size.x * 0.5)
            .map(|wall| wall.pos.y - wall.size.y * 0.5)
            .min_by(f32::total_cmp)
            .unwrap();
        assert!((wall_face - center.y - sink.quad.size.y * 0.5).abs() < 0.0001);
    }

    #[test]
    fn room_doors_swing_from_the_correct_jambs() {
        let rooms = home::rooms();
        let origin = layout::origin(&rooms);
        let mut scene = Scene::new_at(&rooms, 0.0, SunSettings::default());
        let closed = scene.objects.clone();
        assert!(scene.set_motion("door", 1.0));

        for (name, location, axis, direction) in [
            ("bedroom", vec2(3.6, 0.4), Vec2::Y, Vec2::X),
            ("spare room", vec2(3.1, 1.05), Vec2::X, Vec2::NEG_Y),
            ("ensuite", vec2(1.9, -2.25), Vec2::NEG_Y, Vec2::NEG_X),
            ("boiler room", vec2(1.5, -0.05), Vec2::NEG_X, Vec2::NEG_Y),
        ] {
            let center = layout::world(location, origin);
            let index = closed
                .iter()
                .position(|door| door.kind == Kind::Door && door.pos.truncate().distance(center) < 0.001)
                .unwrap_or_else(|| panic!("missing {name} door"));
            let pivot = |door: Object| door.pos.truncate() - vec2(door.rotation.y, door.rotation.x) * door.size.x * 0.5;
            let jamb = center - axis * closed[index].size.x * 0.5;
            let open = scene.objects[index];
            assert!(pivot(closed[index]).distance(jamb) < 0.001, "{name} closed hinge");
            assert!(pivot(open).distance(jamb) < 0.001, "{name} open hinge");
            assert!((open.pos.truncate() - center).dot(direction) > 0.10, "{name} swing direction");
        }
    }
}
