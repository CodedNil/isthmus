//! Pointer gestures: pan, click, and hold or drag a light or purifier slider.
use super::{App, camera::Camera};
use crate::{
    net::{Command, LevelAction, LevelCommand, Purifier},
    render::{LightDimmer, Perspective, Scene, heater},
};
use isthmus::glam::Vec2;
use std::{
    mem,
    time::{Duration, Instant},
};

pub(super) const LIGHT_HOLD: Duration = Duration::from_millis(320);
const LIGHT_DRAG_THRESHOLD: f32 = 8.0;
pub(super) const DIMMER_OPEN: f32 = 0.34;
pub(super) const DIMMER_CLOSE: f32 = 0.30;

#[derive(Default)]
pub(super) enum Gesture {
    #[default]
    Idle,
    Pan(Vec2, Camera),
    Heater,
    Level(LightPress),
}

#[derive(Clone, Copy)]
pub(super) struct LightPress {
    fixture: usize,
    group: &'static str,
    origin: Vec2,
    deadline: Option<Instant>,
}

impl LightPress {
    fn vertical_drag(self, position: Vec2) -> bool {
        let delta = (position - self.origin).abs();
        self.deadline.is_some() && delta.y >= LIGHT_DRAG_THRESHOLD && delta.y >= delta.x
    }
}

pub(super) struct LightSlider {
    fixture: usize,
    released: Option<Instant>,
    style: LightDimmer,
    length: f32,
    grab: Vec2,
    initial_level: Option<f32>,
    level: Option<f32>,
    opened: Instant,
    moved: Instant,
    impulse: f32,
}

impl App {
    pub fn pointer_moved(&mut self, position: Vec2, viewport: Vec2) {
        let now = Instant::now();
        self.advance_light_press(now);
        self.viewport = viewport;
        self.hovering = true;
        match self.gesture {
            Gesture::Pan(origin, initial) => {
                self.camera = initial;
                self.camera.pan(origin, position, viewport);
            }
            Gesture::Level(press) => {
                if self.slider.is_none() && press.vertical_drag(position) {
                    self.open_slider(press, press.origin.y, now);
                }
                if let Some(slider) = &mut self.slider {
                    slider.move_to(position, now);
                }
            }
            _ => {}
        }
        self.pointer = position;
    }

    pub(crate) const fn pointer_left(&mut self) {
        self.hovering = false;
    }

    pub const fn is_dragging(&self) -> bool {
        matches!(self.gesture, Gesture::Pan(..) | Gesture::Level(_))
    }

    pub fn pointer_pressed(&mut self) {
        self.begin_press(Instant::now());
    }

    fn control_at_pointer(&self) -> Option<(usize, &'static str, bool)> {
        self.scene.control_at(self.camera.perspective(self.viewport), self.pointer - self.viewport * 0.5)
    }

    pub(super) fn over_heater_button(&self) -> bool {
        heater::hit_button(&self.scene, self.camera.perspective(self.viewport), self.viewport, self.pointer)
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn hovering_control(&self) -> bool {
        self.hovering
            && !matches!(self.gesture, Gesture::Pan(..))
            && (self.over_heater_button()
                || self.control_at_pointer().is_some()
                || self.monitor.interactive(
                    &self.scene,
                    self.camera.perspective(self.viewport),
                    self.viewport,
                    self.pointer,
                ))
    }

    pub(super) fn begin_press(&mut self, now: Instant) {
        if self.is_dragging() {
            return;
        }
        if self.monitor.press(&self.scene, self.camera.perspective(self.viewport), self.viewport, self.pointer) {
            self.power_pinned = false;
            return;
        }
        if self.over_heater_button() {
            self.gesture = Gesture::Heater;
        } else if self.pin_power_readout() {
            self.gesture = Gesture::Idle;
        } else if let Some((fixture, group, dimmable)) = self.control_at_pointer() {
            self.gesture = Gesture::Level(LightPress {
                fixture,
                group,
                origin: self.pointer,
                deadline: dimmable.then_some(now + LIGHT_HOLD),
            });
            self.slider = None;
        } else {
            self.pointer_pan();
        }
    }

    pub(crate) const fn pointer_pan(&mut self) {
        if matches!(self.gesture, Gesture::Level(_)) {
            self.slider = None;
        }
        self.gesture = Gesture::Pan(self.pointer, self.camera);
    }

    pub fn pointer_released(&mut self) {
        self.finish_press(Instant::now(), true);
    }

    pub(crate) fn pointer_cancelled(&mut self) {
        self.finish_press(Instant::now(), false);
    }

    pub(super) fn finish_press(&mut self, now: Instant, commit: bool) {
        let press = match mem::take(&mut self.gesture) {
            Gesture::Level(press) => press,
            Gesture::Heater if commit && self.over_heater_button() => {
                self.commands.push(Command::StopHeater);
                return;
            }
            _ => return,
        };
        let action = if let Some(slider) = &mut self.slider {
            slider.released = Some(now);
            (slider.level != slider.initial_level).then(|| slider.level.map_or(LevelAction::Auto, LevelAction::Set))
        } else {
            (press.deadline.is_none_or(|deadline| now < deadline)
                && self.pointer.distance_squared(press.origin) < LIGHT_DRAG_THRESHOLD.powi(2))
            .then_some(LevelAction::Toggle)
        };
        if commit && let Some(action) = action {
            self.commands.push(Command::LevelCommand(LevelCommand { group: press.group.to_owned(), action }));
        }
    }

    pub(crate) fn light_deadline(&self) -> Option<Instant> {
        self.pending_slider().map(|(_, deadline)| deadline)
    }

    fn pending_slider(&self) -> Option<(LightPress, Instant)> {
        let Gesture::Level(press) = self.gesture else { return None };
        press.deadline.filter(|_| self.slider.is_none()).map(|deadline| (press, deadline))
    }

    pub(crate) fn advance_light_press(&mut self, now: Instant) {
        if let Some((press, deadline)) = self.pending_slider()
            && now >= deadline
        {
            self.open_slider(press, self.pointer.y, now);
        }
        let _ = self.slider.take_if(|slider| slider.closing(now) >= 1.0);
    }

    fn open_slider(&mut self, press: LightPress, grab_y: f32, now: Instant) {
        let camera = self.camera.perspective(self.viewport);
        self.slider = Some(LightSlider::open(&self.scene, camera, self.viewport, press, grab_y, now));
    }

    pub fn scrolled(&mut self, amount: f32) {
        if matches!(self.gesture, Gesture::Level(_)) {
            return;
        }
        self.camera.zoom(amount);
        if matches!(self.gesture, Gesture::Pan(..)) {
            self.pointer_pan();
        }
    }

    pub(super) fn dimmer_at(&self, camera: Perspective, size: Vec2, now: Instant) -> LightDimmer {
        self.slider.as_ref().map_or_else(LightDimmer::default, |slider| slider.render(&self.scene, camera, size, now))
    }
}

impl LightSlider {
    fn momentum(&self, now: Instant) -> f32 {
        self.impulse * (-now.saturating_duration_since(self.moved).as_secs_f32() * 8.5).exp()
    }

    fn move_to(&mut self, position: Vec2, now: Instant) {
        let cursor = position - self.grab;
        let level = ((self.style.track.y - cursor.y) / self.length).clamp(0.0, 1.0);
        let left = cursor.x <= self.style.rail_x - self.style.auto_left * 0.52;
        let level = if self.style.auto_left == 0.0 {
            Some(level)
        } else {
            (!(left && (self.level.is_none() || level < 0.065))).then(|| Purifier::snap(level))
        };
        let travel = level.unwrap_or_default() - self.level.unwrap_or_default();
        if travel.abs() > 0.001 {
            self.impulse = (self.momentum(now) + travel * 7.0).clamp(-1.0, 1.0);
            self.moved = now;
        }
        self.level = level;
    }

    fn open(scene: &Scene, camera: Perspective, viewport: Vec2, press: LightPress, grab_y: f32, now: Instant) -> Self {
        let (projected, radius) = scene.control_marker(camera, press.fixture);
        let center = projected + viewport * 0.5;
        let fan = Purifier::from_entity(press.group);
        let auto = fan.is_some_and(|fan| scene.purifier_in_auto(fan));
        let initial_level = (!auto).then(|| scene.control_level(press.fixture, fan));
        let level = initial_level.unwrap_or_default();
        let (radius, auto_left, shift, rail_x) = if fan.is_some() {
            let radius = 16.0;
            let auto_left = 16.0 + 2.0 * radius;
            let shift = if auto { auto_left } else { 0.0 };
            let min_x = auto_left + 24.0;
            (radius, auto_left, shift, (center.x + shift).clamp(min_x, (viewport.x - 24.0).max(min_x)))
        } else {
            ((radius * 1.14).clamp(11.0, 24.0), 0.0, 0.0, center.x)
        };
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
                track: Vec2::new(bottom - length, bottom),
                rail_x,
                radius,
                auto_left,
                ..Default::default()
            },
            length,
            grab: Vec2::new(press.origin.x - rail_x + shift, grab_y - center.y),
            initial_level,
            level: initial_level,
            opened: now,
            moved: now,
            impulse: 0.0,
        }
    }

    fn closing(&self, now: Instant) -> f32 {
        self.released.map_or(0.0, |released| now.saturating_duration_since(released).as_secs_f32() / DIMMER_CLOSE)
    }

    fn render(&self, scene: &Scene, camera: Perspective, size: Vec2, now: Instant) -> LightDimmer {
        let closing = self.closing(now);
        if closing >= 1.0 {
            return LightDimmer::default();
        }
        let level = self.level.unwrap_or_default();
        let auto = self.level.is_none();
        let shift = if auto { self.style.auto_left } else { 0.0 };
        LightDimmer {
            anchor: scene.control_marker(camera, self.fixture).0 + size * 0.5,
            handle: Vec2::new(self.style.rail_x - shift, self.style.track.y - level * self.length),
            auto,
            emission: scene.objects[self.fixture].emission_color * level,
            phase: now.saturating_duration_since(self.opened).as_secs_f32(),
            opening: (self.released.unwrap_or(now).saturating_duration_since(self.opened).as_secs_f32() / DIMMER_OPEN)
                .min(1.0),
            closing,
            momentum: self.momentum(now),
            ..self.style
        }
    }
}
