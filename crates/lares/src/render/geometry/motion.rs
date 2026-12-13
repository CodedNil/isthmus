//! Hinged doors and the desk chair that rolls in under whoever sits in it.
use crate::{
    client::presence::Presence,
    floor_plan::model::{Kind, Object},
    protocol::{DeviceId, Door, calibration::Posture},
    render::surface::HEIGHT_SCALE,
};
use isthmus_2d::prelude::*;

const CHAIR_REACH: f32 = 0.45;
const FULL_TURN: f32 = 85.0;
const AJAR: f32 = 23.0 / FULL_TURN;

pub struct Mover {
    pub index: usize,
    rest: Object,
    /// Where a door's hinge is; the chair slides instead.
    hinge: Option<Vec2>,
    /// Radians turned on the way to the moved pose.
    turn: f32,
    chair_position: Vec2,
    amount: f32,
    target: f32,
    contact_open: bool,
    hold: f32,
}

impl Mover {
    /// `swing` is the direction a door opens in, and `None` for objects that stay put.
    pub fn new(index: usize, object: Object, swing: f32) -> Option<Self> {
        let (hinge, turn) = match object.kind {
            Kind::Door | Kind::EntryDoor => {
                (Some(object.pos.truncate() - object.axis * (object.size.x * 0.5)), swing * FULL_TURN)
            }
            Kind::Chair => (None, 0.0),
            _ => return None,
        };
        Some(Self {
            index,
            rest: object,
            hinge,
            turn: turn.to_radians(),
            chair_position: object.pos.truncate(),
            amount: 0.0,
            contact_open: false,
            target: 0.0,
            hold: 0.0,
        })
    }

    pub fn pose(&self, amount: f32) -> Object {
        let Some(hinge) = self.hinge else { return self.rest };
        let axis = Vec2::from_angle(self.turn * amount).rotate(self.rest.axis);
        let pos = hinge + axis * (self.rest.size.x * 0.5);
        Object { pos: pos.extend(self.rest.pos.z), axis, ..self.rest }
    }

    pub fn reach(&self) -> f32 {
        if self.hinge.is_none() { CHAIR_REACH } else { self.rest.pos.distance(self.pose(1.0).pos) }
    }

    /// The endpoint used for the diffuse light field while the visible object moves.
    pub fn target_pose(&self) -> Object {
        self.pose(self.target)
    }

    pub fn lighting_gap(&self) -> f32 {
        self.gap_at(self.amount)
    }

    pub fn target_gap(&self) -> f32 {
        self.gap_at(self.target)
    }

    fn gap_at(&self, amount: f32) -> f32 {
        ((self.turn.abs() * amount).sin() * self.rest.size.x - self.rest.size.y * 0.5).max(0.0)
    }

    pub const fn contact(&self) -> Option<Door> {
        match self.rest.device {
            Some(DeviceId::Door(door)) => Some(door),
            _ => None,
        }
    }

    /// Distance from a sightline to the top of a door, both closed and where it is now.
    pub fn pointer_distance(&self, ground: Vec2, sweep: Vec2) -> Option<f32> {
        self.hinge?;
        if self.contact().is_some() {
            return None;
        }
        let point = ground - sweep * ((self.rest.pos.z + self.rest.size.z * 0.5) * HEIGHT_SCALE);
        let distance = |door: Object| {
            let half = door.axis * (door.size.x * 0.5);
            Shape::segment(door.pos.truncate() - half, door.pos.truncate() + half, 0.0).distance_at(point)
        };
        Some(distance(self.rest).min(distance(self.pose(self.amount))))
    }

    // Test against the fixed opening, so the swinging leaf can't push a track out of range.
    fn at_door(&self, presence: &Presence) -> bool {
        let axis = self.rest.axis;
        let half = self.rest.size.x * 0.5;
        presence.confirmed().any(|(person, posture)| {
            let offset = person.position - self.rest.pos.truncate();
            let along = offset.dot(axis);
            let depth = offset.dot(axis.perp());
            if along.abs() > half + 0.10 || depth.abs() > 0.9 {
                return false;
            }
            if depth.abs() <= 0.32 {
                return true;
            }
            posture != Some(Posture::Lying)
                && person.facing.is_some_and(|heading| {
                    let normal = heading.dot(axis.perp());
                    if normal * depth.signum() > -0.65 {
                        return false;
                    }
                    (along - depth * heading.dot(axis) / normal).abs() <= half
                })
        })
    }

    pub fn advance(
        &mut self,
        hovered: bool,
        contact_open: Option<bool>,
        presence: &Presence,
        dt: f32,
    ) -> Option<Object> {
        if self.hinge.is_none() {
            let rest = self.rest.pos.truncate();
            let position = presence
                .confirmed()
                .filter(|(_, posture)| *posture == Some(Posture::Sitting))
                .map(|(person, _)| person.position)
                .filter(|p| p.distance(rest) <= CHAIR_REACH)
                .min_by(|a, b| a.distance_squared(rest).total_cmp(&b.distance_squared(rest)))
                .unwrap_or(rest);
            if position == self.chair_position {
                return None;
            }
            self.chair_position = position;
            // Only the visible chair and its contact shadow follow the already smoothed track.
            return Some(Object { pos: position.extend(self.rest.pos.z), ..self.rest });
        }

        self.contact_open = contact_open.unwrap_or(self.contact_open);
        let sensed = self.contact().is_some();
        let closed = sensed && !self.contact_open;
        self.hold = if closed {
            0.0
        } else if self.at_door(presence) {
            0.55
        } else {
            (self.hold - dt).max(0.0)
        };
        let target = if self.hold > 0.0 || (!sensed && hovered) {
            1.0
        } else if self.contact_open {
            AJAR
        } else {
            0.0
        };
        let step = if self.amount.max(target) <= AJAR { dt * AJAR / 0.29 } else { dt / 0.36 };
        let amount = self.amount + (target - self.amount).clamp(-step, step);
        let changed = self.target.to_bits() != target.to_bits() || self.amount.to_bits() != amount.to_bits();
        self.target = target;
        self.amount = amount;
        changed.then(|| self.pose(amount))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::tracks::Track;

    #[test]
    fn door_lighting_follows_the_actual_opening() {
        let object = Object::new(Kind::Door, vec3(0.5, 0.0, 0.9), vec3(1.0, 0.04, 1.8));
        let mut door = Mover::new(0, object, 1.0).unwrap();
        let presence = Presence::default();
        assert!(door.advance(true, None, &presence, 0.003).is_some_and(|pose| pose != door.target_pose()));
        assert!(door.target_pose() == door.pose(1.0));
        assert!(door.lighting_gap() < f32::EPSILON);
        assert!(door.advance(true, None, &presence, 0.08).is_some());
        assert!(door.lighting_gap() > 0.0 && door.lighting_gap() < door.target_gap());
        assert!(door.advance(true, None, &presence, 0.05).is_some_and(|pose| pose != door.target_pose()));
        assert!(door.target_pose() == door.pose(1.0));
        assert!(door.advance(false, None, &presence, 0.0).is_some());
        assert!(door.target_pose() == door.pose(0.0));
    }

    fn person(position: Vec2, posture: Posture, facing: Option<Vec2>) -> Presence {
        let mut presence = Presence::default();
        presence.ingest(&[Track {
            id: 1,
            position,
            height: None,
            posture: Some(posture),
            facing,
            provisional: false,
            uncertainty: 0.2,
        }]);
        presence
    }

    #[test]
    fn chair_only_follows_nearby_seated_people() {
        let object = Object::new(Kind::Chair, vec3(0.0, 0.0, 0.65), vec3(0.62, 0.66, 1.30));
        let mut chair = Mover::new(0, object, 1.0).unwrap();
        let at = vec2(0.13, -0.12);
        let mut update = |point, posture| chair.advance(false, None, &person(point, posture, None), 0.016);
        assert!(update(at, Posture::Standing).is_none());
        assert!(update(Vec2::X, Posture::Sitting).is_none());
        for pos in [at, at * 2.0] {
            assert_eq!(update(pos, Posture::Sitting).unwrap().pos, pos.extend(object.pos.z));
        }
        assert!(update(at, Posture::Lying).unwrap() == object);
        assert!(chair.target_pose() == object);
    }

    #[test]
    fn door_opens_for_approach_stays_open_in_the_gap_then_closes() {
        let object = Object::new(Kind::Door, vec3(0.0, 0.0, 0.9), vec3(0.9, 0.04, 1.8));
        let mut door = Mover::new(0, object, 1.0).unwrap();
        let approach = |heading| person(vec2(0.0, 0.75), Posture::Standing, Some(heading));
        assert!(door.advance(false, None, &approach(Vec2::Y), 1.0).is_none());
        let full = door.advance(false, None, &approach(Vec2::NEG_Y), 1.0).unwrap();
        assert!(full.axis.y > 0.99);
        let passing = person(Vec2::ZERO, Posture::Standing, None);
        assert!(door.advance(false, None, &passing, 1.0).is_none());
        assert!(door.advance(false, None, &Presence::default(), 0.2).is_none());
        assert!(door.advance(false, None, &Presence::default(), 1.0).unwrap() == object);

        let sensed = Object { device: Some(DeviceId::Door(Door::Bedroom)), ..object };
        let mut door = Mover::new(0, sensed, 1.0).unwrap();
        assert!(door.advance(false, Some(false), &passing, 1.0).is_none());
        let partial = door.advance(false, Some(true), &Presence::default(), 1.0).unwrap();
        assert!(partial.axis.y > 0.0 && partial.axis.y < full.axis.y);
        assert_eq!(door.advance(false, None, &passing, 1.0).unwrap().axis, full.axis);
        assert!(door.advance(false, Some(false), &passing, 1.0).unwrap() == sensed);
    }
}
