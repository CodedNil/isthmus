use crate::{
    app::camera::Camera,
    net::{LightAction, LightCommand},
    presence::Presence,
    render::{Globals, LightDimmer, PowerGraph, Scene, weather::WeatherCondition},
};
use isthmus::glam::Vec2;
use std::time::{Duration, Instant};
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

const LIGHT_HOLD: Duration = Duration::from_millis(320);
const LIGHT_DRAG_THRESHOLD: f32 = 8.0;
const DIMMER_OPEN: f32 = 0.34;
const DIMMER_CLOSE: f32 = 0.30;

struct LightPress {
    fixture: usize,
    group: &'static str,
    dimmable: bool,
    origin: Vec2,
    deadline: Instant,
    slider: Option<LightSlider>,
}

struct LightSlider {
    bottom: f32,
    length: f32,
    grab_offset: f32,
    initial_level: f32,
    level: f32,
    opened: Instant,
    moved: Instant,
    impulse: f32,
}

impl LightSlider {
    fn momentum(&self, now: Instant) -> f32 {
        self.impulse * (-now.saturating_duration_since(self.moved).as_secs_f32() * 8.5).exp()
    }
}

struct ClosingDimmer {
    fixture: usize,
    slider: LightSlider,
    released: Instant,
}

pub struct App {
    pub presence: Presence,
    pub scene: Scene,
    pub camera: Camera,
    dragging: Option<(Vec2, Camera)>,
    pointer: Vec2,
    viewport: Vec2,
    hovering: bool,
    power_hover: f32,
    power_probe: f32,
    power_pinned: bool,
    room_glow_revision: u64,
    light_press: Option<LightPress>,
    closing_dimmer: Option<ClosingDimmer>,
    commands: Vec<LightCommand>,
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
            viewport: Vec2::ZERO,
            hovering: false,
            power_hover: 0.0,
            power_probe: -1.0,
            power_pinned: false,
            room_glow_revision: 0,
            light_press: None,
            closing_dimmer: None,
            commands: Vec::new(),
            motion,
        }
    }

    pub fn pointer_moved(&mut self, position: Vec2, viewport: Vec2) {
        let now = Instant::now();
        self.advance_light_press(now);
        self.viewport = viewport;
        self.hovering = true;
        if let Some(press) = &self.light_press
            && press.slider.is_none()
        {
            let delta = position - press.origin;
            if delta.y.abs() >= LIGHT_DRAG_THRESHOLD && delta.y.abs() >= delta.x.abs() {
                self.open_light_slider(press.origin.y, now);
            }
        }
        self.pointer = position;
        if let Some(press) = &mut self.light_press {
            if let Some(slider) = &mut press.slider {
                let level = ((slider.bottom - position.y + slider.grab_offset) / slider.length).clamp(0.0, 1.0);
                let travel = level - slider.level;
                if travel.abs() > 0.001 {
                    slider.impulse = (slider.momentum(now) + travel * 7.0).clamp(-1.0, 1.0);
                    slider.moved = now;
                }
                slider.level = level;
            }
            return;
        }
        if let Some((origin, mut camera)) = self.dragging {
            camera.pan(origin, position, viewport);
            self.camera = camera;
        }
    }

    pub(crate) const fn pointer_left(&mut self) {
        self.hovering = false;
    }

    pub(crate) fn advance_hover(&mut self, dt: f32, viewport: Vec2) {
        let active = self.hovering && !self.is_dragging();
        let camera = self.camera.perspective(viewport);
        let (ground, ..) = camera.sightline(self.pointer - viewport * 0.5);
        let graph = self.power_graph(viewport);
        let inside_panel = graph.as_ref().is_some_and(|graph| graph.panel.expanded(5.0).contains(self.pointer));
        let hovered = active
            .then(|| {
                let point = if inside_panel { self.scene.power_meter.unwrap_or(ground) } else { ground };
                self.scene.room_at(point)
            })
            .flatten();
        let dt = dt.clamp(0.0, 0.1);
        let mut glow_changed = false;
        for (room, glow) in self.scene.room_glows.iter_mut().enumerate() {
            let next = if hovered == Some(room) { (*glow + dt / 0.43).min(1.0) } else { (*glow - dt / 0.52).max(0.0) };
            glow_changed |= glow.to_bits() != next.to_bits();
            *glow = next;
        }
        self.room_glow_revision = self.room_glow_revision.wrapping_add(u64::from(glow_changed));

        let power_room = self.scene.power_meter.and_then(|anchor| self.scene.room_at(anchor));
        let over_meter = self.scene.energy.watts.is_some() && hovered.is_some() && hovered == power_room;
        let over_readout = self.power_pinned || active && (inside_panel || over_meter);
        if active && let Some(graph) = graph.filter(|graph| graph.plot.expanded(5.0).contains(self.pointer)) {
            self.power_probe = graph.time_at(self.pointer);
        } else if !self.power_pinned {
            self.power_probe = -1.0;
        }
        let target = f32::from(u8::from(over_readout));
        let step = dt / 0.24;
        self.power_hover += (target - self.power_hover).clamp(-step, step);
    }

    fn over_power_room(&self) -> bool {
        self.scene.energy.watts.is_some()
            && self.scene.power_meter.is_some_and(|anchor| {
                let camera = self.camera.perspective(self.viewport);
                let (point, ..) = camera.sightline(self.pointer - self.viewport * 0.5);
                let room = self.scene.room_at(point);
                room.is_some() && room == self.scene.room_at(anchor)
            })
    }

    fn power_graph(&self, viewport: Vec2) -> Option<PowerGraph> {
        let t = self.power_hover;
        (t > 0.0)
            .then(|| PowerGraph::new(&self.scene, self.camera.perspective(viewport), viewport, t * t * (3.0 - 2.0 * t)))
            .flatten()
    }

    /// Moves each moving object to its destination while its trigger holds, and back when it stops.
    pub fn advance_motion(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 0.1);
        let hovered = (self.hovering && !self.is_dragging()).then_some(self.viewport).and_then(|viewport| {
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
        self.dragging.is_some() || self.light_press.is_some()
    }

    pub fn pointer_pressed(&mut self) {
        self.begin_press(Instant::now());
    }

    fn light_at_pointer(&self) -> Option<(usize, &'static str, bool)> {
        self.scene.light_at(self.camera.perspective(self.viewport), self.pointer - self.viewport * 0.5)
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn hovering_light(&self) -> bool {
        self.hovering && self.dragging.is_none() && self.light_at_pointer().is_some()
    }

    fn begin_press(&mut self, now: Instant) {
        if self.is_dragging() {
            return;
        }
        if let Some(graph) = self.power_graph(self.viewport).filter(|graph| graph.panel.contains(self.pointer)) {
            self.power_pinned = true;
            self.power_probe = graph.time_at(self.pointer);
            return;
        }
        if self.over_power_room() {
            self.power_pinned = true;
            self.power_probe = -1.0;
            return;
        }
        self.power_pinned = false;
        self.light_press = self.light_at_pointer().map(|(fixture, group, dimmable)| LightPress {
            fixture,
            group,
            dimmable,
            origin: self.pointer,
            deadline: now + LIGHT_HOLD,
            slider: None,
        });
        if self.light_press.is_none() {
            self.pointer_pan();
        } else {
            self.closing_dimmer = None;
        }
    }

    pub(crate) const fn pointer_pan(&mut self) {
        self.light_press = None;
        self.dragging = Some((self.pointer, self.camera));
    }

    pub fn pointer_released(&mut self) {
        self.finish_press(Instant::now(), true);
    }

    pub(crate) fn pointer_cancelled(&mut self) {
        self.finish_press(Instant::now(), false);
    }

    fn finish_press(&mut self, now: Instant, commit: bool) {
        self.dragging = None;
        let Some(press) = self.light_press.take() else { return };
        let action = if let Some(slider) = press.slider {
            let change = (slider.level.to_bits() != slider.initial_level.to_bits())
                .then_some(LightAction::Brightness(slider.level));
            self.closing_dimmer = Some(ClosingDimmer { fixture: press.fixture, slider, released: now });
            change
        } else {
            ((!press.dimmable || now < press.deadline)
                && self.pointer.distance_squared(press.origin) < LIGHT_DRAG_THRESHOLD.powi(2))
            .then_some(LightAction::Toggle)
        };
        if commit && let Some(action) = action {
            self.commands.push(LightCommand { group: press.group.to_owned(), action });
        }
    }

    pub(crate) fn light_deadline(&self) -> Option<Instant> {
        self.light_press.as_ref().filter(|press| press.dimmable && press.slider.is_none()).map(|press| press.deadline)
    }

    pub(crate) fn advance_light_press(&mut self, now: Instant) {
        if self.light_deadline().is_some_and(|deadline| now >= deadline) {
            self.open_light_slider(self.pointer.y, now);
        }
        if self
            .closing_dimmer
            .as_ref()
            .is_some_and(|closing| now.saturating_duration_since(closing.released).as_secs_f32() >= DIMMER_CLOSE)
        {
            self.closing_dimmer = None;
        }
    }

    fn open_light_slider(&mut self, grab_y: f32, now: Instant) {
        let Some(press) = &mut self.light_press else { return };
        if !press.dimmable {
            return;
        }
        let view = self.camera.perspective(self.viewport);
        let (center, _) = self.scene.light_marker(view, press.fixture);
        let center_y = center.y + self.viewport.y * 0.5;
        let level = self.scene.objects[press.fixture].emission.clamp(0.0, 1.0);
        let length = (self.viewport.y * 0.23)
            .clamp(96.0, 220.0)
            .min((center_y - 16.0) / (1.0 - level).max(0.001))
            .min((self.viewport.y - center_y - 16.0) / level.max(0.001))
            .max(32.0);
        press.slider = Some(LightSlider {
            bottom: center_y + level * length,
            length,
            grab_offset: grab_y - center_y,
            initial_level: level,
            level,
            opened: now,
            moved: now,
            impulse: 0.0,
        });
    }

    pub fn scrolled(&mut self, amount: f32) {
        if self.light_press.is_some() {
            return;
        }
        self.camera.zoom(amount);
        if self.dragging.is_some() {
            self.dragging = Some((self.pointer, self.camera));
        }
    }

    pub fn globals(&self, size: Vec2) -> Globals {
        self.globals_at(size, Instant::now())
    }

    pub(crate) fn globals_at(&self, size: Vec2, now: Instant) -> Globals {
        let camera = self.camera.perspective(size);
        let slider = self
            .light_press
            .as_ref()
            .and_then(|press| press.slider.as_ref().map(|slider| (press.fixture, slider, now, 0.0)))
            .or_else(|| {
                let closing = self.closing_dimmer.as_ref()?;
                let progress = now.saturating_duration_since(closing.released).as_secs_f32() / DIMMER_CLOSE;
                (progress < 1.0).then_some((closing.fixture, &closing.slider, closing.released, progress))
            });
        let dimmer = slider.map_or_else(LightDimmer::default, |(fixture, slider, opened_until, closing)| {
            let light = self.scene.objects[fixture];
            let (center, radius) = self.scene.light_marker(camera, fixture);
            let anchor = center + size * 0.5;
            LightDimmer {
                fixture: light.pos.truncate(),
                anchor,
                handle: Vec2::new(anchor.x, slider.bottom - slider.level * slider.length),
                track: Vec2::new(slider.bottom - slider.length, slider.bottom),
                marker_radius: radius,
                radius: (radius * 1.14).clamp(11.0, 24.0),
                emission: light.emission_color * slider.level,
                phase: now.saturating_duration_since(slider.opened).as_secs_f32(),
                opening: (opened_until.saturating_duration_since(slider.opened).as_secs_f32() / DIMMER_OPEN).min(1.0),
                closing,
                momentum: slider.momentum(now),
            }
        });
        Globals {
            camera,
            sun: self.scene.sun,
            dimmer,
            power_hover: self.power_hover,
            power_probe: self.power_probe,
            weather: WeatherCondition::default(),
            weather_time: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        app::*,
        home::{self, Material, Object, Room},
        net::{Light, Snapshot},
        render::SunSettings,
    };

    #[test]
    fn hovering_the_cupboard_floor_opens_the_power_overlay() {
        let mut app = App::from_scene(Scene::new_at(&home::rooms(), 0.0, SunSettings::default()));
        let size = Vec2::new(1100.0, 700.0);
        let (projected, scale) = app.camera.perspective(size).project(app.scene.power_meter.unwrap());
        app.scene.energy.watts = Some(389.0);
        app.pointer_moved(projected + size * 0.5 + Vec2::new(0.52, 0.34) * scale, size);
        app.advance_hover(0.06, size);
        let opening = app.globals(size).power_hover;
        assert!((0.0..1.0).contains(&opening));
        let meter = app.scene.room_at(app.scene.power_meter.unwrap()).unwrap();
        assert!(app.scene.room_glows[meter] > 0.0);
        let plot = app.power_graph(size).unwrap().plot;
        app.pointer_moved(plot.center(), size);
        app.advance_hover(0.02, size);
        assert!((app.globals(size).power_probe - 0.5).abs() < 0.01);
        app.pointer_moved(projected + size * 0.5 + Vec2::Y * (0.35 * scale), size);
        app.advance_hover(0.06, size);
        assert!(app.globals(size).power_hover > opening);
        app.pointer_left();
        app.advance_hover(0.1, size);
        app.advance_hover(0.1, size);
        assert!(app.globals(size).power_hover <= f32::EPSILON);
        assert!(app.scene.room_glows[meter] <= f32::EPSILON);
    }

    #[test]
    fn the_old_room_keeps_fading_after_the_pointer_enters_another() {
        let rooms = [
            Room::new(Vec2::new(-2.0, 0.0), Vec2::splat(2.0), Material::Paint),
            Room::new(Vec2::new(2.0, 0.0), Vec2::splat(2.0), Material::Paint),
        ];
        let mut app = App::from_scene(Scene::new_at(&rooms, 0.0, SunSettings::default()));
        let size = Vec2::new(1000.0, 600.0);
        let camera = app.camera.perspective(size);
        app.pointer_moved(size * 0.5 + camera.project(rooms[0].position).0, size);
        app.advance_hover(0.1, size);
        let old_glow = app.scene.room_glows[0];
        app.pointer_moved(size * 0.5 + camera.project(rooms[1].position).0, size);
        app.advance_hover(0.05, size);
        assert!((0.0..old_glow).contains(&app.scene.room_glows[0]));
        assert!(app.scene.room_glows[1] > 0.0);
    }

    #[test]
    fn tapping_the_power_graph_selects_a_time_without_panning() {
        let mut app = App::from_scene(Scene::new_at(&home::rooms(), 0.0, SunSettings::default()));
        let size = Vec2::new(1000.0, 600.0);
        let (offset, scale) = app.camera.perspective(size).project(app.scene.power_meter.unwrap());
        app.scene.energy.watts = Some(510.0);
        let readout = size * 0.5 + offset - Vec2::Y * (0.18 * scale);
        app.pointer_moved(readout, size);
        app.pointer_left();
        app.pointer_pressed();
        app.pointer_released();
        for _ in 0..3 {
            app.advance_hover(0.1, size);
        }
        let plot = app.power_graph(size).unwrap().plot;
        app.pointer_moved(plot.min + plot.size() * Vec2::new(0.75, 0.5), size);
        app.pointer_left();
        app.pointer_pressed();
        app.pointer_released();
        app.advance_hover(0.1, size);
        assert!(!app.is_dragging());
        assert!((app.globals(size).power_probe - 0.75).abs() < 0.01);
    }

    fn point_at_bulb(app: &mut App) -> (usize, Vec2) {
        let viewport = Vec2::new(1200.0, 800.0);
        let index = app.scene.light_entity_list()[0].1 as usize;
        let (center, _) = app.scene.light_marker(app.camera.perspective(viewport), index);
        app.pointer_moved(center + viewport * 0.5, viewport);
        (index, viewport)
    }

    fn room_lights(level: f32) -> Snapshot {
        let mut snapshot = Snapshot { connected: true, ..Snapshot::default() };
        snapshot.lights.insert("light.room".into(), Light {
            name: None,
            level: Some(level),
            awaiting_brightness: false,
            kelvin: None,
            rgb: None,
            dimmable: true,
        });
        snapshot
    }

    fn sync_room(app: &mut App, level: f32) {
        app.scene.sync_home(&room_lights(level));
        app.scene.advance_lights(1.0);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn light_hover_tracks_control_availability_at_the_pointer() {
        let room =
            Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).downlights("light.room", &[(0.0, 0.0)]);
        let mut app = App::from_scene(Scene::new_at(&[room], 0.0, SunSettings::default()));
        point_at_bulb(&mut app);
        assert!(!app.hovering_light());
        sync_room(&mut app, 0.0);
        assert!(app.hovering_light());
        app.pointer_left();
        assert!(!app.hovering_light());
        point_at_bulb(&mut app);
        app.scene.sync_home(&Snapshot::default());
        assert!(!app.hovering_light());
    }

    #[test]
    fn confirmed_light_changes_fade_from_the_current_brightness() {
        let room =
            Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).downlights("light.room", &[(0.0, 0.0)]);
        let mut scene = Scene::new_at(&[room], 0.0, SunSettings::default());
        let index = scene.light_entity_list()[0].1 as usize;
        scene.sync_home(&room_lights(1.0));
        assert!(scene.objects[index].emission < 0.001);
        assert!(scene.advance_lights(0.025));
        let rising = scene.objects[index].emission;
        assert!((0.4..0.6).contains(&rising));
        scene.sync_home(&room_lights(0.0));
        assert!(scene.advance_lights(0.025));
        assert!((0.0..rising).contains(&scene.objects[index].emission));
        assert!(!scene.advance_lights(1.0));
        assert!(scene.objects[index].emission < 0.001);
    }

    #[test]
    fn an_on_report_without_brightness_does_not_flash_full_power() {
        let room =
            Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).downlights("light.room", &[(0.0, 0.0)]);
        let mut scene = Scene::new_at(&[room], 0.0, SunSettings::default());
        let index = scene.light_entity_list()[0].1 as usize;
        let mut pending = room_lights(0.0);
        let light = pending.lights.get_mut("light.room").unwrap();
        light.level = None;
        light.awaiting_brightness = true;

        scene.sync_home(&room_lights(0.0));
        scene.sync_home(&pending);
        scene.advance_lights(0.056);
        assert!(scene.objects[index].emission < 0.001);

        let dimmed = 29.0 / 255.0;
        scene.sync_home(&room_lights(dimmed));
        let mut previous = 0.0;
        for _ in 0..16 {
            scene.advance_lights(0.016);
            let level = scene.objects[index].emission;
            assert!((previous..=dimmed).contains(&level));
            previous = level;
        }
        assert!((scene.objects[index].emission - dimmed).abs() < 0.001);
    }

    #[test]
    fn tapping_sends_one_group_toggle_without_changing_the_scene() {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards)
            .downlights("light.room", &[(0.0, 0.0), (0.5, 0.0)])
            .downlights(None, &[(-0.5, 0.0)]);
        let mut app = App::from_scene(Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default()));
        let (first, _) = point_at_bulb(&mut app);
        let second = app.scene.light_entity_list()[1].1 as usize;
        assert_eq!(app.scene.light_entity_list().len(), 2);
        assert_eq!(app.scene.light_sources().count(), 2);

        let now = Instant::now();
        app.begin_press(now);
        app.finish_press(now + Duration::from_millis(60), true);
        assert!(app.commands.is_empty(), "controls are disabled before a snapshot");
        sync_room(&mut app, 0.5);
        app.begin_press(now);
        app.finish_press(now + Duration::from_millis(60), true);
        assert_eq!(app.commands.len(), 1);
        assert_eq!(app.commands[0].group, "light.room");
        assert_eq!(app.commands[0].action, LightAction::Toggle);
        assert!((app.scene.objects[first].emission - 0.5).abs() < 0.001);
        assert!((app.scene.objects[second].emission - 0.5).abs() < 0.001);
        assert!(app.scene.objects[second + 1].emission.abs() < 0.001);

        app.scene.sync_home(&Snapshot::default());
        assert!(app.scene.objects[first].emission.abs() < 0.001);
        app.begin_press(now);
        app.finish_press(now + Duration::from_millis(60), true);
        assert_eq!(app.commands.len(), 1, "controls are disabled after disconnect");
    }

    #[test]
    fn a_quick_vertical_drag_dims_the_group_without_panning() {
        let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards)
            .downlights("light.room", &[(0.0, 0.0), (0.5, 0.0)]);
        let mut app = App::from_scene(Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default()));
        sync_room(&mut app, 0.5);
        let (first, viewport) = point_at_bulb(&mut app);
        let second = app.scene.light_entity_list()[1].1 as usize;
        let origin = app.pointer;
        let camera = app.camera;
        let now = Instant::now() + Duration::from_secs(1);
        app.begin_press(now);
        app.pointer_moved(origin + Vec2::new(10.0, 1.0), viewport);
        assert!(!app.globals(viewport).dimmer.active());
        app.pointer_moved(origin - Vec2::Y * 40.0, viewport);
        let dimmer = app.globals(viewport).dimmer;
        assert!(dimmer.active() && app.camera == camera);
        let level = 0.5 + 40.0 / (dimmer.track.y - dimmer.track.x);
        assert!((app.scene.objects[first].emission - 0.5).abs() < 0.001);
        assert!((app.scene.objects[second].emission - 0.5).abs() < 0.001);
        app.finish_press(now + Duration::from_millis(60), true);
        assert!(matches!(app.commands[0].action, LightAction::Brightness(value) if (value - level).abs() < 0.001));
        sync_room(&mut app, level);
        assert!((app.scene.objects[first].emission - level).abs() < 0.001);
    }

    #[test]
    fn holding_a_bulb_anchors_the_slider_to_its_current_level() {
        let room =
            Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).downlights("light.room", &[(0.0, 0.0)]);
        let mut app = App::from_scene(Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default()));
        sync_room(&mut app, 0.5);
        let (index, viewport) = point_at_bulb(&mut app);
        let origin = app.pointer;
        let now = Instant::now();
        app.begin_press(now);
        assert!(!app.globals(viewport).dimmer.active());
        app.advance_light_press(now + LIGHT_HOLD);
        let dimmer = app.globals(viewport).dimmer;
        assert!(dimmer.active() && dimmer.handle.distance(origin) < 0.001);
        let travel = (dimmer.track.y - dimmer.track.x) * 0.25;
        app.pointer_moved(origin - Vec2::Y * travel, viewport);
        assert!((app.scene.objects[index].emission - 0.5).abs() < 0.001);
        assert!(app.globals(viewport).dimmer.handle.distance(origin - Vec2::Y * travel) < 0.001);
        let released = now + LIGHT_HOLD + Duration::from_secs_f32(DIMMER_OPEN);
        app.finish_press(released, true);
        let exiting = app.globals_at(viewport, released + Duration::from_secs_f32(DIMMER_CLOSE * 0.5)).dimmer;
        assert!(exiting.active() && (exiting.closing - 0.5).abs() < 0.001);
        assert!(exiting.handle.distance(origin - Vec2::Y * travel) < 0.001);
        assert!(!app.globals_at(viewport, released + Duration::from_secs_f32(DIMMER_CLOSE + 0.01)).dimmer.active());
        assert!((app.scene.objects[index].emission - 0.5).abs() < 0.001);

        assert!(matches!(app.commands[0].action, LightAction::Brightness(value) if (value - 0.75).abs() < 0.001));
        sync_room(&mut app, 0.32);
        app.begin_press(now);
        app.advance_light_press(now + LIGHT_HOLD);
        app.pointer_moved(origin + Vec2::Y * 300.0, viewport);
        sync_room(&mut app, 0.42);
        app.finish_press(now + LIGHT_HOLD, false);
        assert_eq!(app.commands.len(), 1);
        assert!((app.scene.objects[index].emission - 0.42).abs() < 0.001);
    }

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
        assert_eq!(app.scene.geometry_revision, 1);
        for _ in 0..3 {
            app.advance_motion(0.10);
        }
        let open = app.scene.objects[index];
        assert!(open.pos.distance(closed.pos) > 0.10);
        assert!(hinge(open).distance(hinge(closed)) < 0.0001);
        assert_eq!(app.scene.geometry_revision, 3);
        app.pointer_left();
        for _ in 0..3 {
            app.advance_motion(0.10);
        }
        assert!(app.scene.objects[index].pos.distance(closed.pos) < 0.0001);
        assert_eq!(app.scene.geometry_revision, 6);
        assert_eq!(app.scene.lighting_revision, 0);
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
