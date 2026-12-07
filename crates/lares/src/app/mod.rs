//! Client state and render inputs shared by desktop and Android.
use self::{
    camera::Camera,
    controls::{Gesture, LightSlider},
    motion::Progress,
};
use crate::{
    net::Command,
    presence::Presence,
    render::{Globals, Scene, air_quality, monitor, weather::WeatherCondition},
};
use isthmus::glam::Vec2;
use std::time::Instant;
#[cfg(not(target_os = "android"))]
pub use wayland::{run, run_with_background};

#[cfg(target_os = "android")]
mod android;
pub mod camera;
mod controls;
mod motion;
mod overlays;
pub(crate) mod runtime;
#[cfg(test)]
mod tests;
#[cfg(not(target_os = "android"))]
mod wayland;

fn approach(value: &mut f32, target: f32, step: f32) {
    *value += (target - *value).clamp(-step, step);
}

pub struct App {
    pub presence: Presence,
    pub scene: Scene,
    pub camera: Camera,
    gesture: Gesture,
    pointer: Vec2,
    viewport: Vec2,
    hovering: bool,
    power_hover: f32,
    power_probe: f32,
    power_pinned: bool,
    air_quality: air_quality::Hover,
    monitor: monitor::Overlay,
    room_glow_revision: u64,
    closing_dimmer: Option<LightSlider>,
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
            gesture: Gesture::default(),
            pointer: Vec2::ZERO,
            viewport: Vec2::ZERO,
            hovering: false,
            power_hover: 0.0,
            power_probe: -1.0,
            power_pinned: false,
            air_quality: air_quality::Hover::default(),
            monitor: monitor::Overlay::default(),
            room_glow_revision: 0,
            closing_dimmer: None,
            commands: Vec::new(),
            motion,
        }
    }

    pub fn globals(&self, size: Vec2) -> Globals {
        self.globals_at(size, Instant::now())
    }

    pub(crate) fn globals_at(&self, size: Vec2, now: Instant) -> Globals {
        let camera = self.camera.perspective(size);
        Globals {
            camera,
            sun: self.scene.sun,
            dimmer: self.dimmer_at(camera, size, now),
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
