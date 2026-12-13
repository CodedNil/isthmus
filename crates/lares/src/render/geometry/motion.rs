//! Hinged doors and the desk chair that rolls in under whoever sits in it.
use crate::{
    client::presence::Presence,
    floor_plan::model::{Kind, Object},
    protocol::{DeviceId, Door},
    render::surface::HEIGHT_SCALE,
};
use isthmus_2d::prelude::*;

pub struct Mover {
    pub index: usize,
    rest: Object,
    /// Where a door's hinge is; the chair slides instead.
    hinge: Option<Vec2>,
    /// Radians turned on the way to the moved pose.
    turn: f32,
    /// Seconds someone has been at the chair or pointing at the door.
    dwell: f32,
    /// How far the object is from its authored pose (0) to its moved one (1).
    amount: f32,
    contact_open: bool,
    moving_open: bool,
}

impl Mover {
    /// `swing` is the direction a door opens in, and `None` for objects that stay put.
    pub fn new(index: usize, object: Object, swing: f32) -> Option<Self> {
        let (hinge, turn) = match object.kind {
            Kind::Door | Kind::EntryDoor => {
                (Some(object.pos.truncate() - object.axis * (object.size.x * 0.5)), swing * 23.0)
            }
            Kind::Chair => (None, -4.0),
            _ => return None,
        };
        Some(Self {
            index,
            rest: object,
            hinge,
            turn: turn.to_radians(),
            dwell: 0.0,
            amount: 0.0,
            contact_open: false,
            moving_open: false,
        })
    }

    pub fn pose(&self, amount: f32) -> Object {
        let eased = amount * amount * (3.0 - 2.0 * amount);
        let axis = Vec2::from_angle(self.turn * eased).rotate(self.rest.axis);
        let pos = self.hinge.map_or_else(
            || self.rest.pos.truncate() + Vec2::X * (0.08 * eased),
            |hinge| hinge + axis * (self.rest.size.x * 0.5),
        );
        Object { pos: pos.extend(self.rest.pos.z), axis, ..self.rest }
    }

    pub fn reach(&self) -> f32 {
        self.rest.pos.distance(self.pose(1.0).pos)
    }

    /// The endpoint used for the diffuse light field while the visible object moves.
    pub fn target_pose(&self) -> Object {
        self.pose(self.endpoint())
    }

    pub fn lighting_gap(&self) -> f32 {
        self.gap_at(self.amount)
    }

    pub fn target_gap(&self) -> f32 {
        self.gap_at(self.endpoint())
    }

    fn gap_at(&self, amount: f32) -> f32 {
        let motion = amount.smoothstep(0.0, 1.0);
        if self.hinge.is_some() {
            // Light starts leaking after the free edge clears the leaf's thickness.
            ((self.turn.abs() * motion).sin() * self.rest.size.x - self.rest.size.y * 0.5).max(0.0)
        } else {
            motion
        }
    }

    pub const fn endpoint(&self) -> f32 {
        if self.moving_open { 1.0 } else { 0.0 }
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

    /// Moves toward the moved pose while wanted, and back when not, returning the new pose if it changed.
    pub fn advance(
        &mut self,
        hovered: bool,
        contact_open: Option<bool>,
        presence: &Presence,
        dt: f32,
    ) -> Option<Object> {
        let (wanted, delay, duration) = if self.hinge.is_some() {
            // A missing reading leaves the door at its last confirmed target.
            self.contact_open = contact_open.unwrap_or(self.contact_open);
            let open = if self.contact().is_some() { self.contact_open } else { hovered };
            (open, 0.0, 0.29)
        } else {
            // A passer-by does not set it off.
            (presence.occupied(self.pose(1.0).pos.truncate(), 0.45), 1.5, 1.2)
        };
        self.dwell = if wanted { self.dwell + dt } else { 0.0 };
        let moving_open = wanted && self.dwell >= delay;
        let retargeted = self.moving_open != moving_open;
        self.moving_open = moving_open;
        let step = if self.moving_open { dt } else { -dt } / duration;
        let amount = (self.amount + step).clamp(0.0, 1.0);
        let moved = self.amount.to_bits() != amount.to_bits();
        self.amount = amount;
        (moved || retargeted).then(|| self.pose(amount))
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
        assert!(door.advance(true, None, &presence, 0.015).is_some_and(|pose| pose != door.target_pose()));
        assert!(door.target_pose() == door.pose(1.0));
        assert!(door.lighting_gap() < f32::EPSILON);
        assert!(door.advance(true, None, &presence, 0.08).is_some());
        assert!(door.lighting_gap() > 0.0 && door.lighting_gap() < door.target_gap());
        assert!(door.advance(true, None, &presence, 0.05).is_some_and(|pose| pose != door.target_pose()));
        assert!(door.target_pose() == door.pose(1.0));
        assert!(door.advance(false, None, &presence, 0.0).is_some());
        assert!(door.target_pose() == door.pose(0.0));
    }

    #[test]
    fn the_chair_waits_for_someone_to_settle() {
        let object = Object::new(Kind::Chair, vec3(0.0, 0.0, 0.65), vec3(0.62, 0.66, 1.30));
        let mut chair = Mover::new(0, object, 1.0).unwrap();
        let mut presence = Presence::default();
        assert!(chair.advance(true, None, &presence, 0.1).is_none(), "the pointer does not move it");
        presence.ingest(&[Track {
            id: 1,
            position: object.pos.truncate(),
            height: None,
            posture: None,
            facing: None,
            provisional: false,
            uncertainty: 0.2,
        }]);
        assert!(chair.advance(false, None, &presence, 1.4).is_none());
        let moved = chair.advance(false, None, &presence, 1.3).unwrap();
        assert!((moved.pos - object.pos - Vec3::X * 0.08).length() < 1.0e-5);
        assert!((moved.axis.to_angle().to_degrees() + 4.0).abs() < 1.0e-3);
        assert!((chair.pose(0.0).pos - object.pos).length() < 1.0e-6);
    }
}
