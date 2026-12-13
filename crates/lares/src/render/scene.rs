//! Authored rooms, runtime furniture poses and controllable light sources.
use super::geometry::{layout, motion::Mover};
use crate::{
    client::{forecast::Forecast, presence::Presence},
    floor_plan::{
        self, RoomId,
        model::{Kind, Object, Room},
    },
    protocol::{AirSensor, DeviceId, Fan, History, LightGroup, Snapshot, equipment::Device},
    render::{
        geometry::camera::Perspective,
        light::{photometry, sun::Sun},
        overlay::{history, power},
        surface::{Layer, Mark, projection},
    },
};
use isthmus::glam::{Vec2, Vec3, Vec4};
use isthmus_2d::{Quad, Rect};
use std::sync::Arc;

/// An object that stands for a live device. A light also keeps the output its fixture fades toward.
struct Fixture {
    object: usize,
    target: Vec4,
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
    /// Physical pixels per Android dp. Zero for a mouse.
    pub touch_scale: f32,
    pub movers: Vec<Mover>,
    fixtures: Vec<Fixture>,
    pub home: Snapshot,
    pub history: History,
    /// The smoothed plot of each sensor's history, in `AirSensor` order.
    pub air_curves: [Vec<Vec2>; AirSensor::COUNT],
    pub power: power::Trace,
    pub equipment_power: [power::Trace; Device::ALL.len()],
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
        let mut fixtures = Vec::new();
        for room in rooms {
            for &item in &room.furniture {
                let object = layout::place(room, item, origin);
                if item.device.is_some() {
                    let target = item.emission_color.extend(0.0);
                    fixtures.push(Fixture { object: objects.len(), target });
                }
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
            fixtures,
            home: Snapshot::default(),
            history: History::default(),
            air_curves: Default::default(),
            power: power::Trace::default(),
            equipment_power: Default::default(),
            forecast: None,
            touch_scale: 0.0,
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

    /// The object that stands for a device.
    pub fn device(&self, device: DeviceId) -> Option<usize> {
        self.fixtures().find(|&index| self.objects[index].device == Some(device))
    }

    /// Every object that stands for a device, in plan order.
    fn fixtures(&self) -> impl Iterator<Item = usize> + '_ {
        self.fixtures.iter().map(|fixture| fixture.object)
    }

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
            let contact_open = mover.contact().and_then(|door| self.home.doors_open[door as usize]);
            if let Some(pose) = mover.advance(hovered == Some(index), contact_open, presence, dt) {
                self.objects[mover.index] = pose;
                self.geometry_revision += 1;
            }
        }
    }

    pub fn settle_initial_doors(&mut self, presence: &Presence) {
        for mover in &mut self.movers {
            if let Some(open) = mover.contact().and_then(|door| self.home.doors_open[door as usize])
                && let Some(pose) = mover.advance(false, Some(open), presence, 1.0)
            {
                self.objects[mover.index] = pose;
                self.geometry_revision += 1;
            }
        }
    }

    pub fn light_fixtures(&self) -> impl Iterator<Item = usize> + '_ {
        self.fixtures().filter(|&index| self.bulb_group(index).is_some())
    }

    pub fn bulb_group(&self, fixture: usize) -> Option<LightGroup> {
        match self.objects.get(fixture)?.device? {
            DeviceId::Light(group) => Some(group),
            _ => None,
        }
    }

    pub fn bulb_at(&self, view: Perspective, pointer: Vec2) -> Option<usize> {
        self.nearest(view, pointer, self.light_fixtures().map(|index| (index, ()))).map(|(index, ())| index)
    }

    pub fn lit_bulbs(&self) -> impl Iterator<Item = (usize, &Object)> {
        self.light_fixtures().filter_map(|index| {
            let bulb = &self.objects[index];
            (bulb.emission > 0.001).then_some((index, bulb))
        })
    }

    /// The windows, then the controlled fixtures.
    pub fn light_sources(&self) -> impl Iterator<Item = (Object, Vec4)> {
        let windows = self.objects.iter().filter(|item| item.kind == Kind::Window).map(|&item| (item, Vec4::ZERO));
        windows.chain(self.fixtures.iter().filter_map(|fixture| {
            self.bulb_group(fixture.object)?;
            Some((self.objects[fixture.object], fixture.target))
        }))
    }

    pub fn with_target_light(&self, index: usize, mut object: Object) -> Object {
        if self.bulb_group(index).is_some()
            && let Some(fixture) = self.fixtures.iter().find(|fixture| fixture.object == index)
        {
            object.emission = fixture.target.w;
            object.emission_color = fixture.target.truncate();
        }
        object
    }

    /// What pressing an object would control: its device, and whether it takes a level.
    pub fn control(&self, index: usize) -> Option<(DeviceId, bool)> {
        let device = self.objects[index].device?;
        let dimmable = match device {
            DeviceId::Light(group) => self.home.light(group)?.dimmable,
            DeviceId::Purifier(_) | DeviceId::TowerFan => true,
            _ => return None,
        };
        self.home.controllable(device).then_some((device, dimmable))
    }

    /// The object, device and dimmability of the control under the cursor.
    pub fn control_at(&self, view: Perspective, cursor: Vec2) -> Option<(usize, DeviceId, bool)> {
        let controls = self.fixtures().filter_map(|index| Some((index, self.control(index)?)));
        let (index, (device, dimmable)) = self.nearest(view, cursor, controls)?;
        Some((index, device, dimmable))
    }

    /// How far the pointer is from an object's hit area, if it is inside it. Purifiers are hit by their
    /// drawn shape, which is large and irregular; everything else by a disc around its marker.
    pub fn hit(&self, view: Perspective, index: usize, pointer: Vec2) -> Option<f32> {
        let (center, radius) = self.marker(view, index);
        let distance = center.distance(pointer);
        let inside = if matches!(self.objects[index].device, Some(DeviceId::Purifier(_))) {
            let (point, lean, pixel) = view.sightline(pointer);
            let mark = Mark::new(self.objects[index], Layer::Furniture);
            mark.parts().any(|part| projection::paint(part, point, lean, pixel).alpha >= 0.5)
        } else {
            let minimum = if self.bulb_group(index).is_some() { 24.0 * self.touch_scale } else { 0.0 };
            distance <= radius.max(13.0).max(minimum)
        };
        inside.then_some(distance)
    }

    fn nearest<T>(
        &self,
        view: Perspective,
        pointer: Vec2,
        candidates: impl Iterator<Item = (usize, T)>,
    ) -> Option<(usize, T)> {
        candidates
            .filter_map(|(index, value)| Some((self.hit(view, index, pointer)?, index, value)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, index, value)| (index, value))
    }

    pub fn furniture_face(&self, view: Perspective, index: usize) -> Quad {
        let mark = Mark::new(self.objects[index], Layer::Furniture);
        let axis = view.direction(mark.quad.axis);
        if matches!(mark.kind, Kind::Washer | Kind::Dishwasher) {
            let front = mark.quad.point(Vec2::Y * (mark.quad.size.y * 0.5));
            let (top, _) = view.project(front, mark.top);
            let (base, scale) = view.project(front, mark.base);
            let height = (base - top).dot(axis.perp()).abs();
            Quad::new((top + base) * 0.5, Vec2::new(mark.quad.size.x * scale, height), axis)
        } else {
            let (center, scale) = view.project(mark.quad.center, mark.top);
            Quad::new(center, mark.quad.size * scale, axis)
        }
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
        self.home.clone_from(snapshot);
        for fixture in &mut self.fixtures {
            let Some(DeviceId::Light(group)) = self.objects[fixture.object].device else { continue };
            let light = snapshot.light(group);
            let object = &mut self.objects[fixture.object];
            // A power-on report can arrive before the dimmer level.
            if light.is_some_and(|light| light.awaiting_brightness) {
                continue;
            }
            fixture.target.w = light.and_then(|light| light.level).unwrap_or_default();
            if let Some(light) = light.filter(|_| fixture.target.w > 0.0) {
                let color = match (light.kelvin, light.rgb) {
                    (None, Some(rgb)) => photometry::linear_srgb(rgb),
                    (kelvin, _) => photometry::indoor_white(f32::from(kelvin.unwrap_or(2700))),
                };
                fixture.target = color.extend(fixture.target.w);
                if object.emission <= 0.0 {
                    object.emission_color = color;
                }
            } else if light.is_none() && object.emission > 0.0 {
                object.emission = 0.0;
                self.lighting_revision += 1;
            }
        }
    }

    pub fn sync_history(&mut self, history: &History) {
        for ((curve, old), new) in self.air_curves.iter_mut().zip(&self.history.air).zip(&history.air) {
            if old != new {
                *curve = history::curve(new.as_deref().unwrap_or_default());
            }
        }
        if self.history.power != history.power {
            self.power = power::Trace::smoothed(history.power.as_deref().unwrap_or_default());
        }
        for ((trace, old), new) in self.equipment_power.iter_mut().zip(&self.history.devices).zip(&history.devices) {
            if old != new {
                *trace = power::Trace::new(new.as_deref().unwrap_or_default());
            }
        }
        self.history.clone_from(history);
    }

    /// Fades each fixture toward its reported output, returning whether any has further to go.
    pub fn advance_lights(&mut self, elapsed: f32) -> bool {
        let blend = 1.0 - (-elapsed * 28.0).exp();
        let mut changed = false;
        let mut fading = false;
        for fixture in &self.fixtures {
            let object = &mut self.objects[fixture.object];
            if !matches!(object.device, Some(DeviceId::Light(_))) {
                continue;
            }
            let current = object.emission_color.extend(object.emission);
            let near = (current - fixture.target).abs().max_element() < 0.002;
            let next = if near { fixture.target } else { current.lerp(fixture.target, blend) };
            changed |= current != next;
            fading |= fixture.target != next;
            (object.emission_color, object.emission) = (next.truncate(), next.w);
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
    use crate::floor_plan::model;
    use isthmus::glam::vec2;

    #[test]
    fn door_hinges() {
        let rooms = model::rooms();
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
