//! Sliding furniture and doors that swing around their hinges.
use crate::{
    home::{Motion, Object, Trigger},
    presence::Presence,
    render::style::{FURNITURE, Mark},
};
use core::f32::consts::{PI, TAU};
use isthmus::glam::{Vec2, Vec3, vec2, vec3};
use std::sync::Arc;

/// What a moving object's trigger can look at.
pub struct Inputs<'presence> {
    pub presence: &'presence Presence,
    /// Where the object would end up, on the floor plan.
    pub destination: Vec2,
}

impl Inputs<'_> {
    /// Whether someone stands within `radius` metres of where the object would end up.
    pub fn occupied(&self, radius: f32) -> bool {
        self.presence.occupied(self.destination, radius)
    }
}

/// One moving object, and the two poses it eases between.
pub struct Mover {
    pub entity_id: &'static str,
    index: usize,
    rest: (Vec3, f32),
    moved: (Vec3, f32),
    trigger: Option<Trigger>,
    delay: f32,
    duration: f32,
    hinge: Option<Hinge>,
    progress: f32,
}

struct Hinge {
    pivot: Vec2,
    half_width: f32,
    height: f32,
}

impl Mover {
    /// Binds a room's motion to the object compiled for it; offsets are authored in room axes, where Y is flipped.
    pub fn new(index: usize, object: &Object, motion: &Motion) -> Self {
        let offset = vec3(motion.offset.x, -motion.offset.y, motion.offset.z);
        Self {
            entity_id: motion.entity_id,
            index,
            rest: (object.pos, object.rotation.x.atan2(object.rotation.y)),
            moved: (object.pos + offset, motion.rotation.to_radians()),
            trigger: Some(Arc::clone(&motion.trigger)),
            delay: motion.delay,
            duration: motion.duration,
            hinge: None,
            progress: f32::NAN,
        }
    }

    pub fn door(index: usize, object: Object, direction: f32) -> Self {
        let axis = vec2(object.rotation.y, object.rotation.x);
        let half_width = object.size.x * 0.5;
        let pivot = object.pos.truncate() - axis * half_width;
        let angle = axis.to_angle();
        let open = angle + direction * 23.0f32.to_radians();
        let position = (pivot + Vec2::from_angle(open) * half_width).extend(object.pos.z);
        Self {
            entity_id: "door",
            index,
            rest: (object.pos, angle),
            moved: (position, open),
            trigger: None,
            delay: 0.0,
            duration: 0.29,
            hinge: Some(Hinge { pivot, half_width, height: Mark::new(object, FURNITURE).top }),
            progress: f32::NAN,
        }
    }

    pub const fn hinged(&self) -> bool {
        self.hinge.is_some()
    }

    pub fn pointer_distance(&self, object: &Object, ground: Vec2, sweep: Vec2) -> Option<f32> {
        let hinge = self.hinge.as_ref()?;
        let point = ground - sweep * hinge.height;
        let distance = |center: Vec2, axis: Vec2| {
            let offset = point - center;
            let along = offset.dot(axis).clamp(-hinge.half_width, hinge.half_width);
            (offset - axis * along).length()
        };
        let closed = distance(self.rest.0.truncate(), Vec2::from_angle(self.rest.1));
        let current = distance(object.pos.truncate(), vec2(object.rotation.y, object.rotation.x));
        Some(closed.min(current))
    }

    pub const fn index(&self) -> usize {
        self.index
    }

    /// Where the object ends up, on the floor plan.
    pub fn reach(&self) -> f32 {
        self.rest.0.truncate().distance(self.moved.0.truncate())
    }

    pub fn destination(&self) -> Vec2 {
        self.moved.0.truncate()
    }

    /// Whether the object should be at its destination right now.
    pub fn wanted(&self, presence: &Presence) -> bool {
        self.trigger.as_ref().is_some_and(|trigger| trigger(&Inputs { presence, destination: self.destination() }))
    }

    /// Seconds the trigger must hold before the object moves.
    pub const fn delay(&self) -> f32 {
        self.delay
    }

    /// Seconds the slide takes.
    pub const fn duration(&self) -> f32 {
        self.duration
    }

    /// Places the object `progress` of the way from its authored pose to the moved one, easing at both ends,
    /// and returns whether that changed anything.
    pub fn apply(&mut self, objects: &mut [Object], progress: f32) -> bool {
        let t = progress.clamp(0.0, 1.0);
        if self.progress.to_bits() == t.to_bits() {
            return false;
        }
        self.progress = t;
        let eased = t * t * (3.0 - 2.0 * t);
        // The shortest way round, so nothing spins the long way.
        let turn = (self.moved.1 - self.rest.1 + PI).rem_euclid(TAU) - PI;
        let (sin, cos) = (self.rest.1 + turn * eased).sin_cos();
        let pos = self.hinge.as_ref().map_or_else(
            || self.rest.0.lerp(self.moved.0, eased),
            |hinge| (hinge.pivot + vec2(cos, sin) * hinge.half_width).extend(self.rest.0.z),
        );
        let rotation = vec2(sin, cos);
        let object = &mut objects[self.index];
        let changed = object.pos != pos || object.rotation != rotation;
        (object.pos, object.rotation) = (pos, rotation);
        changed
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        home::{Kind, Material, Room},
        render::{Scene, light::sun::SunSettings},
    };
    use isthmus::glam::{Vec2, vec2, vec3};

    fn scene() -> Scene {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Paint)
            .furniture(Kind::Chair, (0.0, 0.5, 0.0), (0.7, 0.7, 1.3), 170.0)
            .moves("chair", (0.4, -0.2, 0.0), -170.0, |_| false);
        Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default())
    }

    #[test]
    fn objects_slide_to_their_moved_pose_by_name_and_back() {
        let mut scene = scene();
        let chair = scene.movers()[0].index();
        let rest = scene.objects[chair];
        assert!(!scene.set_motion("missing", 1.0));
        assert!(scene.set_motion("chair", 1.0));
        let moved = scene.objects[chair];
        // Authored room offsets flip Y, like positions do.
        assert!((moved.pos - rest.pos - vec3(0.4, 0.2, 0.0)).length() < 1.0e-5);
        assert!(
            (moved.rotation - vec2((-170.0f32).to_radians().sin(), (-170.0f32).to_radians().cos())).length() < 1.0e-5
        );
        assert!((scene.movers()[0].destination() - moved.pos.truncate()).length() < 1.0e-5);
        scene.set_motion("chair", 0.0);
        assert!((scene.objects[chair].pos - rest.pos).length() < 1.0e-6);
        assert!((scene.objects[chair].rotation - rest.rotation).length() < 1.0e-5);
    }

    #[test]
    fn turns_take_the_short_way() {
        let mut scene = scene();
        let chair = scene.movers()[0].index();
        // 170° to -170° is a 20° turn through 180°, not 340° back through zero.
        scene.set_motion("chair", 0.5);
        let angle = scene.objects[chair].rotation.x.atan2(scene.objects[chair].rotation.y).to_degrees();
        assert!(angle.abs() > 175.0, "halfway is {angle}°");
    }
}
