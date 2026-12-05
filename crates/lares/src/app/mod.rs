use crate::{
    app::camera::Camera,
    presence::Presence,
    render::{Globals, Scene},
};
use isthmus::glam::Vec2;
#[cfg(not(target_os = "android"))]
pub use wayland::run;

#[cfg(target_os = "android")]
mod android;
pub mod camera;
pub(crate) mod runtime;
#[cfg(not(target_os = "android"))]
mod wayland;

/// How far a moving object is between its authored pose (0) and its moved one (1).
#[derive(Clone, Copy, Default)]
struct Progress {
    amount: f32,
    dwell: f32,
}

pub struct App {
    pub presence: Presence,
    pub scene: Scene,
    pub camera: Camera,
    dragging: Option<(Vec2, Camera)>,
    pointer: Vec2,
    hover_viewport: Option<Vec2>,
    /// One per object in `scene.movers()`.
    motion: Vec<Progress>,
}

impl App {
    pub fn from_scene(scene: Scene) -> Self {
        let camera = Camera::fit(scene.bounds);
        let motion = vec![Progress::default(); scene.movers().len()];
        Self {
            presence: Presence::default(),
            scene,
            camera,
            dragging: None,
            pointer: Vec2::ZERO,
            hover_viewport: None,
            motion,
        }
    }

    pub fn pointer_moved(&mut self, position: Vec2, viewport: Vec2) {
        self.pointer = position;
        self.hover_viewport = Some(viewport);
        if let Some((origin, mut camera)) = self.dragging {
            camera.pan(origin, position, viewport);
            self.camera = camera;
        }
    }

    pub(crate) const fn pointer_left(&mut self) {
        self.hover_viewport = None;
    }

    /// Moves each moving object to its destination while its trigger holds, and back when it stops.
    pub fn advance_motion(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 0.1);
        let hovered = self.hover_viewport.filter(|_| self.dragging.is_none()).and_then(|viewport| {
            let (ground, sweep, pixel) = self.camera.perspective(viewport).sightline(self.pointer - viewport * 0.5);
            let radius = (pixel * 13.0).clamp(0.15, 0.30);
            self.scene
                .movers()
                .iter()
                .enumerate()
                .filter_map(|(index, mover)| {
                    mover
                        .pointer_distance(&self.scene.objects[mover.index()], ground, sweep)
                        .map(|distance| (index, distance))
                })
                .filter(|&(_, distance)| distance <= radius)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(index, _)| index)
        });
        for (index, progress) in self.motion.iter_mut().enumerate() {
            let mover = &self.scene.movers()[index];
            let wanted = if mover.hinged() { hovered == Some(index) } else { mover.wanted(&self.presence) };
            progress.dwell = if wanted { progress.dwell + dt } else { 0.0 };
            let target = if wanted && progress.dwell >= mover.delay() { 1.0 } else { 0.0 };
            let step = dt / mover.duration();
            progress.amount += (target - progress.amount).clamp(-step, step);
            self.scene.move_object(index, progress.amount);
        }
    }

    pub const fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    pub const fn pointer_pressed(&mut self) {
        self.dragging = Some((self.pointer, self.camera));
    }

    pub const fn pointer_released(&mut self) {
        self.dragging = None;
    }

    pub fn scrolled(&mut self, amount: f32) {
        self.camera.zoom(amount);
        if self.is_dragging() {
            self.pointer_pressed();
        }
    }

    pub fn globals(&self, size: Vec2) -> Globals {
        Globals { camera: self.camera.perspective(size), sun: self.scene.sun }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        app::*,
        home::{Material, Object, Room},
        render::SunSettings,
    };

    #[test]
    fn hovering_opens_a_door_around_its_hinge_and_leaving_closes_it() {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).door(Vec2::new(2.0, 0.0), 90.0);
        let mut app = App::from_scene(Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default()));
        let index = app.scene.movers()[0].index();
        let closed = app.scene.objects[index];
        let hinge =
            |door: Object| door.pos.truncate() - Vec2::new(door.rotation.y, door.rotation.x) * door.size.x * 0.5;
        app.camera.target = closed.pos.truncate();
        let viewport = Vec2::new(1600.0, 900.0);
        app.pointer_moved(viewport * 0.5, viewport);
        app.advance_motion(0.10);
        assert_eq!(app.scene.lighting_revision, 0);
        for _ in 0..3 {
            app.advance_motion(0.10);
        }
        let open = app.scene.objects[index];
        assert!(open.pos.distance(closed.pos) > 0.10);
        assert!(hinge(open).distance(hinge(closed)) < 0.0001);
        assert_eq!(app.scene.lighting_revision, 1);
        app.pointer_left();
        for _ in 0..3 {
            app.advance_motion(0.10);
        }
        assert!(app.scene.objects[index].pos.distance(closed.pos) < 0.0001);
        assert_eq!(app.scene.lighting_revision, 2);
    }

    #[test]
    fn dragging_stays_anchored_across_duplicate_events_and_zoom() {
        let scene = Scene::new_at(&[], 1_782_043_200.0, SunSettings::default());
        let mut app = App::from_scene(scene);
        let viewport = Vec2::new(1600.0, 900.0);
        let origin = Vec2::new(800.0, 450.0);
        let initial = app.camera;
        app.pointer_moved(origin, viewport);
        app.pointer_pressed();
        for step in 0..1000 {
            app.pointer_moved(origin + Vec2::new(step as f32 * 0.13, 17.0), viewport);
        }
        let endpoint = origin + Vec2::new(129.87, 17.0);
        let mut expected = initial;
        expected.pan(origin, endpoint, viewport);
        assert!(app.camera.target.distance(expected.target) < 0.00001);
        let held = app.camera;
        for _ in 0..100 {
            app.pointer_moved(endpoint, viewport);
        }
        assert!(app.camera == held);
        app.scrolled(-1.0);
        let zoomed = app.camera;
        app.pointer_moved(endpoint, viewport);
        assert!(app.camera == zoomed);
        app.pointer_released();
        app.pointer_moved(origin, viewport);
        assert!(app.camera == zoomed);
    }
}
