//! Client state and pointer gestures shared by desktop and Android: pan, click, and drag a light or purifier slider.
use crate::{
    net::{Command, LevelAction, LevelCommand, Purifier},
    presence::Presence,
    render::{
        camera::{Camera, Perspective},
        overlay::{Overlays, dimmer::LightDimmer, heater, monitor, power},
        scene::Scene,
    },
};
use isthmus::glam::{Vec2, vec2};
use std::{
    mem,
    time::{Duration, Instant},
};

#[cfg(target_os = "android")]
mod android;
mod runtime;
#[cfg(test)]
mod tests;
#[cfg(not(target_os = "android"))]
pub mod wayland;

const LIGHT_HOLD: Duration = Duration::from_millis(320);
const LIGHT_DRAG_THRESHOLD: f32 = 8.0;
const DIMMER_OPEN: f32 = 0.34;
const DIMMER_CLOSE: f32 = 0.30;

#[derive(Default)]
enum Gesture {
    #[default]
    Idle,
    Pan(Vec2, Camera),
    Heater,
    Level(LightPress),
}

#[derive(Clone, Copy)]
struct LightPress {
    fixture: usize,
    group: &'static str,
    origin: Vec2,
    /// When holding still opens the slider, for devices that have one.
    deadline: Option<Instant>,
}

struct LightSlider {
    fixture: usize,
    released: Option<Instant>,
    style: LightDimmer,
    grab: Vec2,
    /// `None` for a purifier's auto setting.
    initial_level: Option<f32>,
    level: Option<f32>,
    opened: Instant,
    moved: Instant,
    impulse: f32,
}

pub struct App {
    pub presence: Presence,
    pub scene: Scene,
    pub camera: Camera,
    pub overlays: Overlays,
    gesture: Gesture,
    pointer: Vec2,
    viewport: Vec2,
    hovering: bool,
    slider: Option<LightSlider>,
    commands: Vec<Command>,
}

impl App {
    pub fn new(scene: Scene) -> Self {
        Self {
            presence: Presence::default(),
            camera: Camera::fit(scene.bounds),
            scene,
            overlays: Overlays::default(),
            gesture: Gesture::default(),
            pointer: Vec2::ZERO,
            viewport: Vec2::ONE,
            hovering: false,
            slider: None,
            commands: Vec::new(),
        }
    }

    fn view(&self) -> Perspective {
        self.camera.perspective(self.viewport)
    }

    /// Animates everything that responds to the pointer.
    pub fn advance(&mut self, now: Instant, dt: f32) {
        self.advance_slider(now);
        let pointer = (self.hovering && !self.is_dragging()).then_some(self.pointer);
        let (view, dt) = (self.view(), dt.clamp(0.0, 0.1));
        self.scene.advance_movers(pointer.map(|pointer| view.sightline(pointer)), &self.presence, dt);
        self.overlays.advance(&self.scene, view, pointer, dt);
        self.overlays.dimmer =
            self.slider.as_ref().map_or_else(LightDimmer::default, |slider| slider.render(&self.scene, view, now));
    }

    pub fn pointer_moved(&mut self, position: Vec2, viewport: Vec2) {
        let now = Instant::now();
        self.advance_slider(now);
        self.viewport = viewport;
        self.hovering = true;
        match self.gesture {
            Gesture::Pan(origin, initial) => {
                self.camera = initial;
                self.camera.pan(origin, position, viewport);
            }
            Gesture::Level(press) => {
                let delta = (position - press.origin).abs();
                let dragged = delta.y >= LIGHT_DRAG_THRESHOLD && delta.y >= delta.x;
                if self.slider.is_none() && press.deadline.is_some() && dragged {
                    self.slider = Some(LightSlider::open(&self.scene, self.view(), press, press.origin.y, now));
                }
                if let Some(slider) = &mut self.slider {
                    slider.move_to(position, now);
                }
            }
            _ => {}
        }
        self.pointer = position;
    }

    pub const fn pointer_left(&mut self) {
        self.hovering = false;
    }

    pub const fn is_dragging(&self) -> bool {
        matches!(self.gesture, Gesture::Pan(..) | Gesture::Level(_))
    }

    #[cfg(not(target_os = "android"))]
    fn hovering_control(&self) -> bool {
        let view = self.view();
        self.hovering
            && !matches!(self.gesture, Gesture::Pan(..))
            && (heater::hit_button(&self.scene, view, self.pointer)
                || self.scene.control_at(view, self.pointer).is_some()
                || monitor::interactive(self.overlays.monitor, &self.scene, view, self.pointer))
    }

    pub fn press(&mut self, now: Instant) {
        if self.is_dragging() {
            return;
        }
        let (view, pointer) = (self.view(), self.pointer);
        if monitor::press(&mut self.overlays.monitor, &self.scene, view, pointer) {
            self.overlays.power.pinned = false;
        } else if heater::hit_button(&self.scene, view, pointer) {
            self.gesture = Gesture::Heater;
        } else if power::press(&mut self.overlays.power, &self.scene, view, pointer) {
            self.gesture = Gesture::Idle;
        } else if let Some((fixture, group, dimmable)) = self.scene.control_at(view, pointer) {
            let deadline = dimmable.then_some(now + LIGHT_HOLD);
            self.gesture = Gesture::Level(LightPress { fixture, group, origin: pointer, deadline });
            self.slider = None;
        } else {
            self.begin_pan();
        }
    }

    pub const fn begin_pan(&mut self) {
        self.gesture = Gesture::Pan(self.pointer, self.camera);
    }

    /// Ends a press, acting on it unless it was cancelled.
    pub fn release(&mut self, now: Instant, commit: bool) {
        let press = match mem::take(&mut self.gesture) {
            Gesture::Level(press) => press,
            Gesture::Heater if commit && heater::hit_button(&self.scene, self.view(), self.pointer) => {
                self.commands.push(Command::StopHeater);
                return;
            }
            _ => return,
        };
        let action = if let Some(slider) = &mut self.slider {
            slider.released = Some(now);
            (slider.level != slider.initial_level).then(|| slider.level.map_or(LevelAction::Auto, LevelAction::Set))
        } else {
            let held = press.deadline.is_some_and(|deadline| now >= deadline);
            (!held && self.pointer.distance(press.origin) < LIGHT_DRAG_THRESHOLD).then_some(LevelAction::Toggle)
        };
        if let Some(action) = action.filter(|_| commit) {
            self.commands.push(Command::Level(LevelCommand { group: press.group.to_owned(), action }));
        }
    }

    /// When a held press will open its slider.
    fn slider_deadline(&self) -> Option<Instant> {
        let Gesture::Level(press) = self.gesture else { return None };
        press.deadline.filter(|_| self.slider.is_none())
    }

    fn advance_slider(&mut self, now: Instant) {
        if let Gesture::Level(press) = self.gesture
            && self.slider_deadline().is_some_and(|deadline| now >= deadline)
        {
            self.slider = Some(LightSlider::open(&self.scene, self.view(), press, self.pointer.y, now));
        }
        self.slider = self.slider.take().filter(|slider| slider.closing(now) < 1.0);
    }

    pub fn scrolled(&mut self, amount: f32) {
        if matches!(self.gesture, Gesture::Level(_)) {
            return;
        }
        self.camera.zoom(amount);
        if matches!(self.gesture, Gesture::Pan(..)) {
            self.begin_pan();
        }
    }
}

impl LightSlider {
    /// Opens around the fixture with the handle where it is, so that it does not jump under the pointer.
    fn open(scene: &Scene, view: Perspective, press: LightPress, grab_y: f32, now: Instant) -> Self {
        let (center, radius) = scene.marker(view, press.fixture);
        let viewport = view.viewport;
        let fan = Purifier::from_entity(press.group).map(|fan| scene.home.fans[fan as usize]);
        let level = fan.map_or(scene.objects[press.fixture].emission, |fan| fan.level.unwrap_or_default());
        let initial_level = (!fan.is_some_and(|fan| fan.auto)).then(|| level.clamp(0.0, 1.0));
        let level = initial_level.unwrap_or_default();
        let (radius, auto_left) = if fan.is_some() { (16.0, 48.0) } else { ((radius * 1.14).clamp(11.0, 24.0), 0.0) };
        let shift = if initial_level.is_none() { auto_left } else { 0.0 };
        let min_x = auto_left + 24.0;
        let rail_x =
            if fan.is_some() { (center.x + shift).clamp(min_x, (viewport.x - 24.0).max(min_x)) } else { center.x };
        let length = (viewport.y * 0.23)
            .clamp(96.0, 220.0)
            .min((center.y - 16.0) / (1.0 - level).max(0.001))
            .min((viewport.y - center.y - 16.0) / level.max(0.001))
            .max(32.0);
        let bottom = center.y + level * length;
        Self {
            fixture: press.fixture,
            released: None,
            style: LightDimmer {
                track: vec2(bottom - length, bottom),
                rail_x,
                radius,
                auto_left,
                ..LightDimmer::default()
            },
            grab: vec2(press.origin.x - rail_x + shift, grab_y - center.y),
            initial_level,
            level: initial_level,
            opened: now,
            moved: now,
            impulse: 0.0,
        }
    }

    fn momentum(&self, now: Instant) -> f32 {
        self.impulse * (-now.saturating_duration_since(self.moved).as_secs_f32() * 8.5).exp()
    }

    fn move_to(&mut self, position: Vec2, now: Instant) {
        let LightDimmer { track, rail_x, auto_left, .. } = self.style;
        let cursor = position - self.grab;
        let height = ((track.y - cursor.y) / (track.y - track.x)).clamp(0.0, 1.0);
        let level = if auto_left == 0.0 {
            Some(height)
        } else {
            // The auto notch is off the bottom of the rail, so it can only be entered from there.
            let left = cursor.x <= rail_x - auto_left * 0.52;
            (!(left && (self.level.is_none() || height < 0.065))).then(|| Purifier::snap(height))
        };
        let travel = level.unwrap_or_default() - self.level.unwrap_or_default();
        if travel.abs() > 0.001 {
            self.impulse = (self.momentum(now) + travel * 7.0).clamp(-1.0, 1.0);
            self.moved = now;
        }
        self.level = level;
    }

    fn closing(&self, now: Instant) -> f32 {
        self.released.map_or(0.0, |released| now.saturating_duration_since(released).as_secs_f32() / DIMMER_CLOSE)
    }

    fn render(&self, scene: &Scene, view: Perspective, now: Instant) -> LightDimmer {
        let LightDimmer { track, rail_x, auto_left, .. } = self.style;
        let level = self.level.unwrap_or_default();
        let shift = if self.level.is_none() { auto_left } else { 0.0 };
        let opening = self.released.unwrap_or(now).saturating_duration_since(self.opened).as_secs_f32() / DIMMER_OPEN;
        LightDimmer {
            anchor: scene.marker(view, self.fixture).0,
            handle: vec2(rail_x - shift, track.y - level * (track.y - track.x)),
            auto: self.level.is_none(),
            emission: scene.objects[self.fixture].emission_color * level,
            phase: now.saturating_duration_since(self.opened).as_secs_f32(),
            opening: opening.min(1.0),
            closing: self.closing(now),
            momentum: self.momentum(now),
            ..self.style
        }
    }
}
