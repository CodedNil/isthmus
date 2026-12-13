//! Client state and pointer gestures shared by desktop and Android: click, hold, and drag a device slider.
use self::presence::Presence;
use crate::{
    protocol::{Command, DeviceId, Fan, LevelAction},
    render::{
        geometry::camera::Perspective,
        overlay::{CardPress, Detail, Overlays, climate_controls, dimmer::LightDimmer},
        scene::Scene,
    },
};
use isthmus::glam::{Vec2, vec2};
use isthmus_2d::Rect;
use std::{
    mem,
    time::{Duration, Instant},
};

pub mod calibration;
pub mod connection;
pub mod forecast;
pub mod platform;
pub mod presence;
mod runtime;
#[cfg(test)]
mod tests;

const LIGHT_HOLD: Duration = Duration::from_millis(320);
const LIGHT_DRAG_THRESHOLD: f32 = 8.0;
const DIMMER_OPEN: f32 = 0.34;
const DIMMER_CLOSE: f32 = 0.30;

#[derive(Default)]
enum Gesture {
    #[default]
    Idle,
    Heater,
    TowerOscillation,
    Detail(Detail),
    Chart(Rect),
    Level(LightPress),
}

#[derive(Clone, Copy)]
struct LightPress {
    fixture: usize,
    device: DeviceId,
    origin: Vec2,
    dimmable: bool,
    threshold: f32,
    touch_history: Option<Detail>,
    /// Time at which a stationary hold opens the history or slider.
    deadline: Option<Instant>,
}

struct LightSlider {
    fixture: usize,
    released: Option<Instant>,
    style: LightDimmer,
    grab: Vec2,
    /// `None` for a fan's auto setting.
    initial_level: Option<f32>,
    speed_steps: Option<u8>,
    level: Option<f32>,
    opened: Instant,
    moved: Instant,
    impulse: f32,
}

pub struct App {
    pub calibration: calibration::Calibration,
    pub presence: Presence,
    pub scene: Scene,
    view: Perspective,
    pub overlays: Overlays,
    gesture: Gesture,
    pointer: Vec2,
    hovering: bool,
    slider: Option<LightSlider>,
    commands: Vec<Command>,
}

impl App {
    pub fn new(scene: Scene, viewport: Vec2) -> Self {
        Self {
            calibration: calibration::Calibration::default(),
            presence: Presence::default(),
            view: Perspective::fit(scene.bounds, viewport),
            scene,
            overlays: Overlays::default(),
            gesture: Gesture::default(),
            pointer: Vec2::ZERO,
            hovering: false,
            slider: None,
            commands: Vec::new(),
        }
    }

    pub fn resize(&mut self, viewport: Vec2) {
        if self.view.viewport != viewport {
            self.view = Perspective::fit(self.scene.bounds, viewport);
            self.calibration.release();
            self.gesture = Gesture::Idle;
            self.slider = None;
            self.overlays.dismiss();
        }
    }

    /// Advances moving objects and overlays.
    pub fn advance(&mut self, now: Instant, dt: f32) {
        self.calibration.tick(now, &mut self.commands);
        self.advance_slider(now);
        let pointer = (self.hovering && !self.is_pressing() && !self.calibration.open()).then_some(self.pointer);
        let (view, dt) = (self.view, dt.clamp(0.0, 0.1));
        self.scene.advance_movers(pointer.map(|pointer| view.sightline(pointer)), &self.presence, dt);
        self.overlays.advance(&self.scene, view, pointer, dt);
        self.overlays.dimmer =
            self.slider.as_ref().map_or_else(LightDimmer::default, |slider| slider.render(&self.scene, view, now));
    }

    pub fn pointer_moved(&mut self, position: Vec2) {
        if self.calibration.open() {
            self.pointer = position;
            self.calibration.point(self.view, &self.scene, position);
            return;
        }
        let now = Instant::now();
        self.advance_slider(now);
        self.hovering = true;
        if let Gesture::Level(press) = self.gesture {
            let delta = (position - press.origin).abs();
            let threshold = press.threshold;
            let dragged = delta.y >= threshold && delta.y >= delta.x;
            if self.slider.is_none() && press.dimmable && dragged {
                self.open_slider(press, press.origin.y, now);
            }
            if self.cancel_distant_slider(position) {
                self.pointer = position;
                return;
            }
            if let Some(slider) = &mut self.slider
                && (slider.level != slider.initial_level
                    || delta.y >= threshold
                    || (slider.speed_steps.is_some() && delta.x >= threshold))
            {
                slider.move_to(position, now);
            }
        }
        if let Gesture::Chart(plot) = self.gesture {
            self.overlays.scrub(plot, position);
        }
        self.pointer = position;
    }

    fn cancel_distant_slider(&mut self, point: Vec2) -> bool {
        let Some(slider) = &self.slider else { return false };
        if self.scene.touch_scale <= 0.0 || slider.released.is_some() || slider.speed_steps.is_some() {
            return false;
        }
        let rail = slider.style;
        let nearest = vec2(rail.rail_x, point.y.clamp(rail.track.x, rail.track.y));
        if point.distance(nearest) <= 64.0 * self.scene.touch_scale {
            return false;
        }
        self.gesture = Gesture::Idle;
        self.overlays.dismiss();
        self.slider = None;
        true
    }

    pub const fn pointer_left(&mut self) {
        self.hovering = false;
    }

    pub const fn is_pressing(&self) -> bool {
        !matches!(self.gesture, Gesture::Idle) || self.calibration.dragging()
    }

    #[cfg(not(target_os = "android"))]
    fn hovering_control(&self) -> bool {
        let view = self.view;
        self.hovering
            && (climate_controls::heater_button_at(&self.scene, view, self.pointer)
                || climate_controls::oscillation_at(&self.scene, view, self.pointer).is_some()
                || self.scene.control_at(view, self.pointer).is_some()
                || matches!(
                    Detail::at(&self.scene, view, self.pointer),
                    Some(Detail::Monitor(_) | Detail::Equipment(_) | Detail::Power)
                ))
    }

    pub fn press(&mut self, now: Instant, touch: bool) {
        if self.is_pressing() {
            return;
        }
        let (view, pointer) = (self.view, self.pointer);
        if self.calibration.press(view, &self.scene, pointer, &mut self.commands) {
            self.overlays.dismiss();
            self.slider = None;
            return;
        }
        match self.overlays.press_card(&self.scene, view, pointer) {
            Some(CardPress::Scrub(plot)) => {
                self.gesture = Gesture::Chart(plot);
                return;
            }
            Some(CardPress::Pin) => return,
            None => {}
        }
        let detail = Detail::at(&self.scene, view, pointer);
        if self.overlays.readout.pinned {
            let same_control =
                detail == self.overlays.detail && matches!(detail, Some(Detail::Light(_) | Detail::Purifier(_)));
            if detail != self.overlays.detail || same_control {
                self.overlays.dismiss();
            }
            if same_control {
                return;
            }
        }
        if let Some(detail @ (Detail::Monitor(_) | Detail::Power)) = detail {
            self.overlays.toggle(detail);
        } else if climate_controls::heater_button_at(&self.scene, view, pointer) {
            self.gesture = Gesture::Heater;
        } else if climate_controls::oscillation_at(&self.scene, view, pointer).is_some() {
            self.gesture = Gesture::TowerOscillation;
        } else if let Some(detail @ Detail::Equipment(_)) = detail {
            self.gesture = Gesture::Detail(detail);
        } else if let Some((fixture, device, dimmable)) = self.scene.control_at(view, pointer) {
            let touch_history =
                detail.filter(|detail| touch && matches!(detail, Detail::Light(_) | Detail::Purifier(_)));
            let threshold = LIGHT_DRAG_THRESHOLD * self.scene.touch_scale.max(1.0);
            let deadline = (dimmable || touch_history.is_some()).then_some(now + LIGHT_HOLD);
            self.gesture = Gesture::Level(LightPress {
                fixture,
                device,
                origin: pointer,
                dimmable,
                threshold,
                touch_history,
                deadline,
            });
            self.slider = None;
        } else if let Some(detail) = detail.filter(|_| self.scene.home.connected) {
            self.overlays.toggle(detail);
        }
    }

    /// Ends a press, acting on it unless it was cancelled.
    pub fn release(&mut self, now: Instant, commit: bool) {
        if self.calibration.open() {
            self.calibration.release();
            return;
        }
        if commit {
            self.advance_slider(now);
        } else if self.is_pressing() {
            self.overlays.dismiss();
        }
        let press = match mem::take(&mut self.gesture) {
            Gesture::Level(press) => press,
            Gesture::Detail(detail) if commit && Detail::at(&self.scene, self.view, self.pointer) == Some(detail) => {
                self.overlays.toggle(detail);
                return;
            }
            Gesture::Heater if commit && climate_controls::heater_button_at(&self.scene, self.view, self.pointer) => {
                self.commands.push(Command::StopHeater);
                return;
            }
            Gesture::TowerOscillation if commit => {
                if let Some(oscillating) = climate_controls::oscillation_at(&self.scene, self.view, self.pointer) {
                    self.commands.push(Command::SetTowerOscillation(!oscillating));
                }
                return;
            }
            _ => return,
        };
        let action = if let Some(slider) = &mut self.slider {
            slider.released = Some(now);
            if commit
                && slider.level == slider.initial_level
                && self.pointer.distance(press.origin) < press.threshold
                && let Some(detail @ Detail::Light(_)) = press.touch_history
            {
                self.overlays.pin(detail);
                self.slider = None;
                return;
            }
            if press.touch_history.is_some() {
                self.overlays.dismiss();
            }
            (slider.level != slider.initial_level).then(|| slider.level.map_or(LevelAction::Auto, LevelAction::Set))
        } else {
            let held = press.deadline.is_some_and(|deadline| now >= deadline);
            (!held && self.pointer.distance(press.origin) < press.threshold).then_some(LevelAction::Toggle)
        };
        if let Some(action) = action.filter(|_| commit) {
            self.commands.push(Command::Level(press.device, action));
        }
    }

    /// When a held press will open its slider.
    fn slider_deadline(&self) -> Option<Instant> {
        let Gesture::Level(press) = self.gesture else { return None };
        press.deadline.filter(|_| {
            self.slider.is_none() && (!self.overlays.readout.pinned || self.overlays.detail != press.touch_history)
        })
    }

    fn open_slider(&mut self, press: LightPress, grab_y: f32, now: Instant) {
        if let Some(detail @ Detail::Light(_)) = press.touch_history {
            self.overlays.pin(detail);
        } else {
            self.overlays.dismiss();
        }
        self.slider = Some(LightSlider::open(&self.scene, self.view, press, grab_y, now));
    }

    fn advance_slider(&mut self, now: Instant) {
        if let Gesture::Level(press) = self.gesture
            && self.slider_deadline().is_some_and(|deadline| now >= deadline)
        {
            if let Some(detail) = press.touch_history
                && !(press.dimmable && matches!(detail, Detail::Light(_)))
            {
                self.overlays.pin(detail);
            } else {
                self.open_slider(press, self.pointer.y, now);
            }
        }
        self.slider = self.slider.take().filter(|slider| slider.closing(now) < 1.0);
    }
}

impl LightSlider {
    /// Opens around the fixture with the handle where it is, so that it does not jump under the pointer.
    fn open(scene: &Scene, view: Perspective, press: LightPress, grab_y: f32, now: Instant) -> Self {
        let (center, radius) = scene.marker(view, press.fixture);
        let viewport = view.viewport;
        let fan = scene.home.fan(press.device);
        let level = fan.map_or(scene.objects[press.fixture].emission, |(fan, steps)| {
            Fan::snap(fan.level.unwrap_or_default(), steps)
        });
        let initial_level = (!fan.is_some_and(|(fan, _)| fan.auto)).then(|| level.clamp(0.0, 1.0));
        let level = initial_level.unwrap_or_default();
        let (radius, auto_left) = if fan.is_some() {
            (16.0, 48.0)
        } else {
            ((radius * 1.14).clamp(11.0, 24.0).max(12.0 * scene.touch_scale), 0.0)
        };
        let shift = if initial_level.is_none() { auto_left } else { 0.0 };
        let min_x = auto_left + 24.0;
        let rail_x =
            if fan.is_some() { (center.x + shift).clamp(min_x, (viewport.x - 24.0).max(min_x)) } else { center.x };
        let length = (viewport.y * 0.23)
            .clamp(96.0, 220.0 * scene.touch_scale.max(1.0))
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
                ticks: fan.map_or(4.0, |(_, steps)| f32::from(steps)),
                ..LightDimmer::default()
            },
            grab: vec2(press.origin.x - rail_x + shift, grab_y - center.y),
            initial_level,
            speed_steps: fan.map(|(_, steps)| steps),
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
        let level = if let Some(steps) = self.speed_steps {
            // The auto notch is off the bottom of the rail, so it can only be entered from there.
            let left = cursor.x <= rail_x - auto_left * 0.52;
            (!(left && (self.level.is_none() || height < 0.065))).then(|| Fan::snap(height, steps))
        } else {
            Some(height)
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
