//! Authored rooms, runtime furniture poses and controllable light sources.
use super::{layout, motion::Mover};
use crate::{
    floor_plan::{self, RoomId},
    home::{Kind, Object, Room},
    net::{AirMonitor, AirSensor, Fan, Purifier, Snapshot, TOWER_FAN, outdoor::Forecast},
    presence::Presence,
    render::{
        camera::Perspective,
        light::{photometry, sun::Sun},
        overlay::{history, power},
        surface::{Layer, Mark},
    },
};
use isthmus::glam::{Vec2, Vec3, Vec4};
use isthmus_2d::Rect;
use std::sync::Arc;

struct ControlledLight {
    entity: &'static str,
    index: usize,
    dimmable: Option<bool>,
    level: f32,
    color: Vec3,
}

pub struct Scene {
    /// In `RoomId` order for the real plan.
    pub rooms: Vec<RoomRegion>,
    pub floors: Vec<Object>,
    pub walls: Vec<Object>,
    pub wall_faces: Vec<Object>,
    pub opening_walls: Vec<Object>,
    pub objects: Vec<Object>,
    pub bounds: Rect,
    pub movers: Vec<Mover>,
    lights: Vec<ControlledLight>,
    pub home: Snapshot,
    pub air_monitors: [Option<usize>; AirMonitor::ALL.len()],
    /// The smoothed plot of each sensor's history, in `AirSensor` order.
    pub air_curves: [Vec<Vec2>; AirSensor::COUNT],
    pub power: power::Trace,
    pub forecast: Option<Arc<Forecast>>,
    pub lighting_revision: u64,
    pub geometry_revision: u64,
    pub sun: Sun,
    clock: f64,
}

pub struct RoomRegion {
    outline: Vec<Vec2>,
    /// The outline with softened corners, closed by repeating its first point.
    pub rounded: Vec<Vec2>,
    pub bounds: Rect,
}

impl RoomRegion {
    fn new(outline: Vec<Vec2>) -> Self {
        let count = outline.len();
        let mut rounded = Vec::with_capacity(count * 6 + 1);
        for (index, &corner) in outline.iter().enumerate() {
            let before = outline[(index + count - 1) % count] - corner;
            let after = outline[(index + 1) % count] - corner;
            let trim = 0.195f32.min(before.length().min(after.length()) * 0.35);
            let start = corner + before.normalize() * trim;
            let end = corner + after.normalize() * trim;
            rounded.extend((0..=5).map(|step| {
                let t = step as f32 / 5.0;
                start.lerp(corner, t).lerp(corner.lerp(end, t), t)
            }));
        }
        rounded.push(rounded[0]);
        let bounds = outline.iter().fold(Rect::EMPTY, |bounds, &point| bounds.union(Rect::new(point, point)));
        Self { outline, rounded, bounds }
    }
}

impl Scene {
    pub fn new(rooms: &[Room], unix_seconds: f64) -> Self {
        let origin = layout::origin(rooms);
        let (floors, walls, wall_faces) = layout::compile(rooms, origin);
        let mut objects = Vec::new();
        let mut movers = Vec::new();
        let mut lights = Vec::new();
        let mut air_monitors = [None; AirMonitor::ALL.len()];
        for room in rooms {
            let first = objects.len();
            if let Some((monitor, index)) = room.air_monitor {
                air_monitors[monitor as usize] = Some(first + index);
            }
            lights.extend(room.lights.iter().map(|&(index, entity)| ControlledLight {
                entity,
                index: first + index,
                dimmable: None,
                level: 0.0,
                color: room.furniture[index].emission_color,
            }));
            for &item in &room.furniture {
                let object = layout::place(room, item, origin);
                movers.extend(Mover::new(objects.len(), object, layout::swing(room, object, origin)));
                objects.push(object);
            }
        }
        Self {
            rooms: rooms
                .iter()
                .map(|room| {
                    let corners = room.outline.iter();
                    RoomRegion::new(corners.map(|&point| layout::world(room.position + point, origin)).collect())
                })
                .collect(),
            bounds: floors.iter().chain(&walls).fold(Rect::EMPTY, |bounds, item| bounds.union(layout::footprint(item))),
            floors,
            walls,
            wall_faces,
            opening_walls: rooms
                .iter()
                .flat_map(|room| room.opening_walls.iter().map(move |&wall| layout::place(room, wall, origin)))
                .collect(),
            objects,
            movers,
            lights,
            home: Snapshot::default(),
            air_monitors,
            air_curves: Default::default(),
            power: power::Trace::default(),
            forecast: None,
            lighting_revision: 0,
            geometry_revision: 0,
            sun: Sun::at_utc(unix_seconds),
            clock: unix_seconds,
        }
    }

    pub fn room_at(&self, point: Vec2) -> Option<usize> {
        self.rooms.iter().position(|room| floor_plan::contains(&room.outline, point))
    }

    /// The cupboard with the electricity meter.
    pub fn meter_room(&self) -> Option<&RoomRegion> {
        self.rooms.get(RoomId::EntranceStorage as usize)
    }

    pub fn locate(&self, kind: Kind) -> Option<usize> {
        self.objects.iter().position(|item| item.kind == kind)
    }

    pub fn purifier(&self, fan: Purifier) -> Option<usize> {
        self.locate(match fan {
            Purifier::Lounge => Kind::PurifierTable,
            Purifier::Bedroom => Kind::StandingPurifier,
        })
    }

    /// Swings the door under the pointer and settles the desk chair. `pointer` is a sightline through the plan.
    pub fn advance_movers(&mut self, pointer: Option<(Vec2, Vec2, f32)>, presence: &Presence, dt: f32) {
        let hovered = pointer.and_then(|(ground, sweep, pixel)| {
            let doors = self.movers.iter().enumerate();
            doors
                .filter_map(|(index, mover)| Some((index, mover.pointer_distance(ground, sweep)?)))
                .filter(|(_, distance)| *distance <= (pixel * 13.0).clamp(0.15, 0.30))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(index, _)| index)
        });
        for (index, mover) in self.movers.iter_mut().enumerate() {
            if let Some(pose) = mover.advance(hovered == Some(index), presence, dt) {
                self.objects[mover.index] = pose;
                self.geometry_revision += 1;
            }
        }
    }

    pub fn light_fixtures(&self) -> impl Iterator<Item = usize> {
        self.lights.iter().map(|light| light.index)
    }

    pub fn bulb_group(&self, fixture: usize) -> Option<&'static str> {
        self.lights
            .iter()
            .find(|light| light.index == fixture && self.objects[fixture].kind == Kind::Downlight)
            .map(|light| light.entity)
    }

    pub fn bulb_at(&self, view: Perspective, pointer: Vec2) -> Option<usize> {
        self.lights
            .iter()
            .filter(|light| self.objects[light.index].kind == Kind::Downlight)
            .filter_map(|light| {
                let (center, radius) = self.marker(view, light.index);
                let distance = center.distance(pointer);
                (distance <= radius.max(13.0)).then_some((light.index, distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(index, _)| index)
    }

    pub fn lit_bulbs(&self) -> impl Iterator<Item = (usize, &Object)> {
        self.light_fixtures().filter_map(|index| {
            let bulb = &self.objects[index];
            (bulb.kind == Kind::Downlight && bulb.emission > 0.001).then_some((index, bulb))
        })
    }

    /// The windows, then the controlled fixtures.
    pub fn light_sources(&self) -> impl Iterator<Item = &Object> {
        let windows = self.objects.iter().filter(|item| item.kind == Kind::Window);
        windows.chain(self.light_fixtures().map(|index| &self.objects[index]))
    }

    /// The object, entity and dimmability of the control under the cursor.
    pub fn control_at(&self, view: Perspective, cursor: Vec2) -> Option<(usize, &'static str, bool)> {
        let lights = self.lights.iter().filter_map(|light| Some((light.index, light.entity, light.dimmable?)));
        let fans = Purifier::ALL.into_iter().filter(|&fan| self.home.fans[fan as usize].available());
        let tower = self.home.tower_fan.available().then(|| self.locate(Kind::TowerFan)).flatten();
        lights
            .chain(tower.map(|index| (index, TOWER_FAN, true)))
            .chain(fans.filter_map(|fan| Some((self.purifier(fan)?, fan.entity(), true))))
            .filter_map(|control| {
                let (center, radius) = self.marker(view, control.0);
                let distance = center.distance(cursor);
                (distance <= radius.max(13.0)).then_some((control, distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(control, _)| control)
    }

    /// Where the top of an object is drawn, and its radius in pixels.
    pub fn marker(&self, view: Perspective, index: usize) -> (Vec2, f32) {
        let mark = Mark::new(self.objects[index], Layer::Furniture);
        let (center, scale) = view.project(mark.quad.center, mark.top);
        let radius = if mark.kind == Kind::StandingPurifier { mark.quad.size.x * 0.5 } else { mark.radius };
        (center, radius * scale)
    }

    /// Airflow from the heater, both purifiers, and the tower fan.
    pub fn airflow(&self) -> Vec4 {
        let speed = |fan: Fan| fan.level.unwrap_or(if fan.auto { 0.33 } else { 0.0 });
        let [lounge, bedroom] = self.home.fans.map(speed);
        Vec4::new(f32::from(u8::from(self.home.heater.heating())), lounge, bedroom, speed(self.home.tower_fan))
    }

    pub fn sync_home(&mut self, snapshot: &Snapshot) {
        for ((curve, old), new) in self.air_curves.iter_mut().zip(self.home.air_readings()).zip(snapshot.air_readings())
        {
            if old.history != new.history {
                *curve = history::curve(new.history.as_deref().unwrap_or_default());
            }
        }
        if self.home.power_history != snapshot.power_history {
            self.power = power::Trace::new(snapshot.power_history.as_deref().unwrap_or_default());
        }
        self.home.clone_from(snapshot);
        for control in &mut self.lights {
            let light = snapshot.light(control.entity);
            let fixture = &mut self.objects[control.index];
            control.dimmable = light.map(|light| light.dimmable);
            // A power-on report can arrive before the dimmer level.
            if light.is_some_and(|light| light.awaiting_brightness) {
                continue;
            }
            control.level = light.and_then(|light| light.level).unwrap_or_default();
            if let Some(light) = light.filter(|_| control.level > 0.0) {
                control.color = match (light.kelvin, light.rgb) {
                    (None, Some(rgb)) => photometry::linear_srgb(rgb),
                    (kelvin, _) => photometry::indoor_white(f32::from(kelvin.unwrap_or(2700))),
                };
                if fixture.emission <= 0.0 {
                    fixture.emission_color = control.color;
                }
            } else if light.is_none() && fixture.emission > 0.0 {
                fixture.emission = 0.0;
                self.lighting_revision += 1;
            }
        }
    }

    /// Fades each fixture toward its reported output, returning whether any has further to go.
    pub fn advance_lights(&mut self, elapsed: f32) -> bool {
        let blend = 1.0 - (-elapsed * 28.0).exp();
        let mut changed = false;
        let mut fading = false;
        for control in &self.lights {
            let fixture = &mut self.objects[control.index];
            let current = fixture.emission_color.extend(fixture.emission);
            let target = control.color.extend(control.level);
            let near = (current - target).abs().max_element() < 0.002;
            let next = if near { target } else { current.lerp(target, blend) };
            changed |= current != next;
            fading |= target != next;
            (fixture.emission_color, fixture.emission) = (next.truncate(), next.w);
        }
        self.lighting_revision += u64::from(changed);
        fading
    }

    pub fn update_time(&mut self, unix_seconds: f64) {
        // In thirty seconds the sun moves less than a texel in the world-space light field.
        if (unix_seconds - self.clock).abs() >= 30.0 {
            self.clock = unix_seconds;
            let sun = Sun::at_utc(unix_seconds);
            let moved = sun.radiance != Vec3::ZERO && sun.direction != self.sun.direction;
            self.lighting_revision += u64::from(moved || (sun.radiance, sun.sky) != (self.sun.radiance, self.sun.sky));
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
    fn door_hinges() {
        let rooms = home::rooms();
        let origin = layout::origin(&rooms);
        let scene = Scene::new(&rooms, 0.0);
        for (name, location, axis, direction) in [
            ("bedroom", vec2(3.6, 0.4), Vec2::Y, Vec2::X),
            ("spare room", vec2(3.1, 1.05), Vec2::X, Vec2::NEG_Y),
            ("ensuite", vec2(1.9, -2.25), Vec2::NEG_Y, Vec2::NEG_X),
            ("boiler room", vec2(1.5, -0.05), Vec2::NEG_X, Vec2::NEG_Y),
        ] {
            let center = layout::world(location, origin);
            let mover = scene.movers.iter().find(|mover| mover.pose(0.0).pos.truncate().distance(center) < 0.001);
            let [closed, open] = [0.0, 1.0].map(|amount| mover.expect(name).pose(amount));
            let pivot = |door: Object| door.pos.truncate() - door.axis * door.size.x * 0.5;
            let jamb = center - axis * closed.size.x * 0.5;
            assert!(pivot(closed).distance(jamb) < 0.001, "{name} closed hinge");
            assert!(pivot(open).distance(jamb) < 0.001, "{name} open hinge");
            assert!((open.pos.truncate() - center).dot(direction) > 0.10, "{name} swing direction");
        }
    }
}
