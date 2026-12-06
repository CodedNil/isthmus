use crate::{
    app::camera::Camera,
    net::{Command, LevelAction, LevelCommand, Purifier},
    presence::Presence,
    render::{Globals, LightDimmer, PowerGraph, Scene, air_quality, heater, monitor, weather::WeatherCondition},
};
use isthmus::glam::Vec2;
use std::{
    mem,
    time::{Duration, Instant},
};
#[cfg(not(target_os = "android"))]
pub use wayland::{run, run_with_background};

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

fn approach(value: &mut f32, target: f32, step: f32) {
    *value += (target - *value).clamp(-step, step);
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
    fixture: usize,
    released: Option<Instant>,
    bottom: f32,
    length: f32,
    grab: Vec2,
    rail_x: f32,
    radius: f32,
    auto_left: f32,
    initial_level: Option<f32>,
    level: Option<f32>,
    opened: Instant,
    moved: Instant,
    impulse: f32,
}

impl LightSlider {
    fn momentum(&self, now: Instant) -> f32 {
        self.impulse * (-now.saturating_duration_since(self.moved).as_secs_f32() * 8.5).exp()
    }

    fn handle(&self) -> Vec2 {
        let shift = if self.level.is_none() { self.auto_left } else { 0.0 };
        Vec2::new(self.rail_x - shift, self.bottom - self.level.unwrap_or_default() * self.length)
    }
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
    air_quality: air_quality::Hover,
    monitor: monitor::Overlay,
    room_glow_revision: u64,
    light_press: Option<LightPress>,
    closing_dimmer: Option<LightSlider>,
    heater_press: bool,
    commands: Vec<Command>,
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
            air_quality: air_quality::Hover::default(),
            monitor: monitor::Overlay::default(),
            room_glow_revision: 0,
            light_press: None,
            closing_dimmer: None,
            heater_press: false,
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
                let cursor = position - slider.grab;
                let level = ((slider.bottom - cursor.y) / slider.length).clamp(0.0, 1.0);
                let left = cursor.x <= slider.rail_x - slider.auto_left * 0.52;
                let level = if slider.auto_left == 0.0 {
                    Some(level)
                } else {
                    (!(left && (slider.level.is_none() || level < 0.065))).then(|| Purifier::snap(level))
                };
                let travel = level.unwrap_or_default() - slider.level.unwrap_or_default();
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
        let dt = dt.clamp(0.0, 0.1);
        let pointer = (active && !self.power_pinned).then_some(self.pointer);
        let over_monitor = self.monitor.advance(&self.scene, camera, viewport, pointer, dt);
        let active = active && !over_monitor;
        let graph = if active { self.power_graph(viewport) } else { None };
        let inside_panel = graph.as_ref().is_some_and(|graph| graph.panel.expanded(5.0).contains(self.pointer));
        let power_room = self.scene.power_meter.map(|(_, room)| room);
        let hovered = if inside_panel {
            power_room
        } else if active {
            self.scene.room_at(camera.sightline(self.pointer - viewport * 0.5).0)
        } else {
            None
        };
        let mut glow_changed = false;
        for (index, room) in self.scene.room_regions.iter_mut().enumerate() {
            let step = if hovered == Some(index) { dt / 0.43 } else { -dt / 0.52 };
            let next = (room.glow + step).clamp(0.0, 1.0);
            glow_changed |= room.glow.to_bits() != next.to_bits();
            room.glow = next;
        }
        self.room_glow_revision = self.room_glow_revision.wrapping_add(u64::from(glow_changed));

        let over_meter = self.scene.energy.watts.is_some() && hovered.is_some() && hovered == power_room;
        let over_readout = self.power_pinned || active && (inside_panel || over_meter);
        if active && let Some(graph) = graph.filter(|graph| graph.plot.expanded(5.0).contains(self.pointer)) {
            self.power_probe = graph.time_at(self.pointer);
        } else if !self.power_pinned {
            self.power_probe = -1.0;
        }
        approach(&mut self.power_hover, f32::from(u8::from(over_readout)), dt / 0.24);

        let pointer = (active && !self.power_pinned && !inside_panel).then_some(self.pointer);
        self.air_quality.advance(&self.scene, camera, viewport, pointer, dt);
    }

    fn over_power_room(&self) -> bool {
        self.scene.energy.watts.is_some()
            && self.scene.power_meter.is_some_and(|(_, room)| {
                let camera = self.camera.perspective(self.viewport);
                let (point, ..) = camera.sightline(self.pointer - self.viewport * 0.5);
                self.scene.room_at(point) == Some(room)
            })
    }

    fn power_graph(&self, viewport: Vec2) -> Option<PowerGraph> {
        let t = self.power_hover;
        if t <= 0.0 {
            return None;
        }
        let floor = PowerGraph::floor_bounds(&self.scene, self.camera.perspective(viewport), viewport)?;
        PowerGraph::new(floor, viewport, t * t * (3.0 - 2.0 * t))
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
            approach(&mut progress.amount, target, dt / mover.duration());
            self.scene.move_object(index, progress.amount);
        }
    }

    pub const fn is_dragging(&self) -> bool {
        self.dragging.is_some() || self.light_press.is_some()
    }

    pub fn pointer_pressed(&mut self) {
        self.begin_press(Instant::now());
    }

    fn control_at_pointer(&self) -> Option<(usize, &'static str, bool)> {
        self.scene.control_at(self.camera.perspective(self.viewport), self.pointer - self.viewport * 0.5)
    }

    fn over_heater_button(&self) -> bool {
        heater::hit_button(&self.scene, self.camera.perspective(self.viewport), self.viewport, self.pointer)
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn hovering_control(&self) -> bool {
        self.hovering
            && self.dragging.is_none()
            && (self.over_heater_button()
                || self.control_at_pointer().is_some()
                || self.monitor.interactive(
                    &self.scene,
                    self.camera.perspective(self.viewport),
                    self.viewport,
                    self.pointer,
                ))
    }

    fn begin_press(&mut self, now: Instant) {
        if self.is_dragging() {
            return;
        }
        if self.monitor.press(&self.scene, self.camera.perspective(self.viewport), self.viewport, self.pointer) {
            self.power_pinned = false;
            return;
        }
        self.heater_press = self.over_heater_button();
        if self.heater_press {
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
        self.light_press = self.control_at_pointer().map(|(fixture, group, dimmable)| LightPress {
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
        self.heater_press = false;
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
        if mem::take(&mut self.heater_press) && commit && self.over_heater_button() {
            self.commands.push(Command::StopHeater);
        }
        let Some(press) = self.light_press.take() else { return };
        let action = if let Some(mut slider) = press.slider {
            let change = (slider.level != slider.initial_level)
                .then(|| slider.level.map_or(LevelAction::Auto, LevelAction::Set));
            slider.released = Some(now);
            self.closing_dimmer = Some(slider);
            change
        } else {
            ((!press.dimmable || now < press.deadline)
                && self.pointer.distance_squared(press.origin) < LIGHT_DRAG_THRESHOLD.powi(2))
            .then_some(LevelAction::Toggle)
        };
        if commit && let Some(action) = action {
            self.commands.push(Command::LevelCommand(LevelCommand { group: press.group.to_owned(), action }));
        }
    }

    pub(crate) fn light_deadline(&self) -> Option<Instant> {
        self.light_press.as_ref().filter(|press| press.dimmable && press.slider.is_none()).map(|press| press.deadline)
    }

    pub(crate) fn advance_light_press(&mut self, now: Instant) {
        if self.light_deadline().is_some_and(|deadline| now >= deadline) {
            self.open_light_slider(self.pointer.y, now);
        }
        if let Some(released) = self.closing_dimmer.as_ref().and_then(|slider| slider.released)
            && now.saturating_duration_since(released).as_secs_f32() >= DIMMER_CLOSE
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
        let (projected, radius) = self.scene.control_marker(view, press.fixture);
        let center = projected + self.viewport * 0.5;
        let fan = Purifier::from_entity(press.group);
        let radius = if fan.is_some() { 16.0 } else { (radius * 1.14).clamp(11.0, 24.0) };
        let auto = fan.is_some_and(|fan| self.scene.purifier_in_auto(fan));
        let initial_level = (!auto).then(|| self.scene.control_level(press.fixture, fan));
        let level = initial_level.unwrap_or_default();
        let auto_left = if fan.is_some() { 16.0 + 2.0 * radius } else { 0.0 };
        let shift = if auto { auto_left } else { 0.0 };
        let rail_x = if fan.is_some() {
            let min_x = auto_left + 24.0;
            (center.x + shift).clamp(min_x, (self.viewport.x - 24.0).max(min_x))
        } else {
            center.x
        };
        let length = (self.viewport.y * 0.23)
            .clamp(96.0, 220.0)
            .min((center.y - 16.0) / (1.0 - level).max(0.001))
            .min((self.viewport.y - center.y - 16.0) / level.max(0.001))
            .max(32.0);
        press.slider = Some(LightSlider {
            fixture: press.fixture,
            released: None,
            bottom: center.y + level * length,
            length,
            grab: Vec2::new(press.origin.x - rail_x + shift, grab_y - center.y),
            rail_x,
            radius,
            auto_left,
            initial_level,
            level: initial_level,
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
        let slider = self.light_press.as_ref().and_then(|press| press.slider.as_ref()).or(self.closing_dimmer.as_ref());
        let dimmer = slider
            .and_then(|slider| {
                let closing = slider
                    .released
                    .map_or(0.0, |released| now.saturating_duration_since(released).as_secs_f32() / DIMMER_CLOSE);
                (closing < 1.0).then(|| LightDimmer {
                    anchor: self.scene.control_marker(camera, slider.fixture).0 + size * 0.5,
                    handle: slider.handle(),
                    track: Vec2::new(slider.bottom - slider.length, slider.bottom),
                    rail_x: slider.rail_x,
                    auto_left: slider.auto_left,
                    auto: slider.level.is_none(),
                    radius: slider.radius,
                    emission: self.scene.objects[slider.fixture].emission_color * slider.level.unwrap_or_default(),
                    phase: now.saturating_duration_since(slider.opened).as_secs_f32(),
                    opening: (slider.released.unwrap_or(now).saturating_duration_since(slider.opened).as_secs_f32()
                        / DIMMER_OPEN)
                        .min(1.0),
                    closing,
                    momentum: slider.momentum(now),
                })
            })
            .unwrap_or_default();
        Globals {
            camera,
            sun: self.scene.sun,
            dimmer,
            power_hover: self.power_hover,
            power_probe: self.power_probe,
            air_quality: self.air_quality,
            monitor: self.monitor,
            weather: WeatherCondition::default(),
            weather_time: 0.0,
            airflow: self.scene.airflow(),
            airflow_phase: Vec2::ZERO,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        app::*,
        home::{self, Material, Object, Room},
        net::{Heater, Light, Snapshot},
        render::SunSettings,
    };

    fn test_scene(rooms: &[Room]) -> Scene {
        Scene::new_at(rooms, 0.0, SunSettings::default())
    }

    fn full_plan() -> App {
        App::from_scene(test_scene(&home::rooms()))
    }

    fn light_room(positions: &[(f32, f32)]) -> Room {
        Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).downlights("light.room", positions)
    }

    fn hold(app: &mut App, origin: Vec2, size: Vec2, now: Instant) -> LightDimmer {
        app.pointer_moved(origin, size);
        app.begin_press(now);
        app.advance_light_press(now + LIGHT_HOLD);
        app.globals_at(size, now + LIGHT_HOLD).dimmer
    }

    fn light_request(app: &App) -> &LevelCommand {
        let Command::LevelCommand(request) = &app.commands[0] else { panic!("expected light command") };
        request
    }

    #[test]
    fn heater_button() {
        let mut app = full_plan();
        let size = Vec2::new(1100.0, 700.0);
        app.scene.heater_state = Some(Heater { powered: true, watts: Some(861.0) });
        let heater = app.scene.objects[app.scene.heater.unwrap()];
        let (center, _) = app.camera.perspective(size).project(heater.pos.truncate());
        app.pointer_moved(center + size * 0.5 - Vec2::Y * 5.0, size);
        app.pointer_pressed();
        app.pointer_cancelled();
        assert!(app.commands.is_empty());
        app.pointer_pressed();
        app.pointer_released();
        assert!(matches!(&app.commands[..], [Command::StopHeater]));
        app.scene.heater_state = Some(Heater { powered: true, watts: Some(0.6) });
        assert!(!app.over_heater_button());
    }

    #[test]
    fn purifier_slider() {
        for fan in Purifier::ALL {
            let mut app = full_plan();
            let viewport = Vec2::new(1100.0, 700.0);
            app.scene.sync_home(&Snapshot {
                connected: true,
                purifiers: [Some(0.2), Some(0.2)],
                ..Snapshot::default()
            });
            let index = app.scene.purifiers[fan as usize].unwrap();
            let (origin, _) = app.scene.control_marker(app.camera.perspective(viewport), index);
            let origin = origin + viewport * 0.5;
            let now = Instant::now();
            let dimmer = hold(&mut app, origin, viewport, now);
            assert!(dimmer.active() && dimmer.fan() && (dimmer.radius - 16.0).abs() < 0.001);
            app.pointer_moved(origin - Vec2::Y * (dimmer.track.y - dimmer.track.x) * 0.46, viewport);
            app.finish_press(now + LIGHT_HOLD, true);
            assert_eq!(light_request(&app).group, fan.entity());
            assert_eq!(light_request(&app).action, LevelAction::Set(0.7));
            assert!((app.scene.airflow()[1 + fan as usize] - 0.2).abs() < 0.001);

            app.commands.clear();
            let dimmer = hold(&mut app, origin, viewport, now);
            let left = origin - Vec2::X * dimmer.auto_left;
            app.pointer_moved(left, viewport);
            assert!(!app.globals(viewport).dimmer.auto);
            app.pointer_moved(Vec2::new(left.x, dimmer.track.y), viewport);
            assert!(app.globals(viewport).dimmer.auto);
            app.finish_press(now + LIGHT_HOLD, true);
            assert_eq!(light_request(&app).action, LevelAction::Auto);

            app.commands.clear();
            let mut auto = [false; 2];
            auto[fan as usize] = true;
            app.scene.sync_home(&Snapshot {
                connected: true,
                purifiers: [Some(0.2), Some(0.2)],
                purifier_auto: auto,
                ..Snapshot::default()
            });
            let dimmer = hold(&mut app, origin, viewport, now);
            assert!(dimmer.auto && dimmer.handle.x < dimmer.rail_x);
            app.finish_press(now + LIGHT_HOLD, true);
            assert!(app.commands.is_empty());
        }
    }

    #[test]
    fn power_hover() {
        let mut app = full_plan();
        let size = Vec2::new(1100.0, 700.0);
        let (projected, scale) = app.camera.perspective(size).project(app.scene.power_meter.unwrap().0);
        app.scene.energy.watts = Some(389.0);
        app.pointer_moved(projected + size * 0.5 + Vec2::new(0.52, 0.34) * scale, size);
        app.advance_hover(0.06, size);
        let opening = app.globals(size).power_hover;
        assert!((0.0..1.0).contains(&opening));
        let meter = app.scene.power_meter.unwrap().1;
        assert!(app.scene.room_regions[meter].glow > 0.0);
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
        assert!(app.scene.room_regions[meter].glow <= f32::EPSILON);
    }

    #[test]
    fn room_crossfade() {
        let rooms = [
            Room::new(Vec2::new(-2.0, 0.0), Vec2::splat(2.0), Material::Paint),
            Room::new(Vec2::new(2.0, 0.0), Vec2::splat(2.0), Material::Paint),
        ];
        let mut app = App::from_scene(Scene::new_at(&rooms, 0.0, SunSettings::default()));
        let size = Vec2::new(1000.0, 600.0);
        let camera = app.camera.perspective(size);
        app.pointer_moved(size * 0.5 + camera.project(rooms[0].position).0, size);
        app.advance_hover(0.1, size);
        let old_glow = app.scene.room_regions[0].glow;
        app.pointer_moved(size * 0.5 + camera.project(rooms[1].position).0, size);
        app.advance_hover(0.05, size);
        assert!((0.0..old_glow).contains(&app.scene.room_regions[0].glow));
        assert!(app.scene.room_regions[1].glow > 0.0);
    }

    #[test]
    fn graph_scrub() {
        let mut app = full_plan();
        let size = Vec2::new(1000.0, 600.0);
        let (offset, scale) = app.camera.perspective(size).project(app.scene.power_meter.unwrap().0);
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
        let (center, _) = app.scene.control_marker(app.camera.perspective(viewport), index);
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
    fn light_cursor() {
        let room = light_room(&[(0.0, 0.0)]);
        let mut app = App::from_scene(test_scene(&[room]));
        point_at_bulb(&mut app);
        assert!(!app.hovering_control());
        sync_room(&mut app, 0.0);
        assert!(app.hovering_control());
        app.pointer_left();
        assert!(!app.hovering_control());
        point_at_bulb(&mut app);
        app.scene.sync_home(&Snapshot::default());
        assert!(!app.hovering_control());
    }

    #[test]
    fn light_fade() {
        let room = light_room(&[(0.0, 0.0)]);
        let mut scene = test_scene(&[room]);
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
    fn missing_brightness() {
        let room = light_room(&[(0.0, 0.0)]);
        let mut scene = test_scene(&[room]);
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
    fn group_toggle() {
        let room = light_room(&[(0.0, 0.0), (0.5, 0.0)]).downlights(None, &[(-0.5, 0.0)]);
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
        assert_eq!(light_request(&app).group, "light.room");
        assert_eq!(light_request(&app).action, LevelAction::Toggle);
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
    fn dimmer_drag() {
        let room = light_room(&[(0.0, 0.0), (0.5, 0.0)]);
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
        assert!(matches!(light_request(&app).action, LevelAction::Set(value) if (value - level).abs() < 0.001));
        sync_room(&mut app, level);
        assert!((app.scene.objects[first].emission - level).abs() < 0.001);
    }

    #[test]
    fn dimmer_anchor() {
        let room = light_room(&[(0.0, 0.0)]);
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

        assert!(matches!(light_request(&app).action, LevelAction::Set(value) if (value - 0.75).abs() < 0.001));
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
    fn door_hover() {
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
    fn drag_anchor() {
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
