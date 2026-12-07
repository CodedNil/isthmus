//! The perspective floor plan and its world-space 2D light field.
pub use geometry::scene::Scene;
use isthmus::prelude::*;
pub use light::sun::{self, Sun, SunSettings};
pub(crate) use overlay::{air_quality, airflow, dimmer::LightDimmer, heater, history::Panel as PowerGraph, monitor};
pub use perspective::Perspective;
pub use plan::View;
use weather::WeatherCondition;

pub(crate) mod geometry {
    pub mod layout;
    pub mod motion;
    pub(super) mod rays;
    pub mod scene;
}

pub(crate) mod light;
mod overlay;
mod perspective;
mod plan;
mod surface;
pub(crate) mod weather;

pub const WALL_HEIGHT: f32 = 2.4;
pub const WALL_THICKNESS: f32 = 0.1;
pub const EXTERIOR_WALL_THICKNESS: f32 = 0.20;
pub const DOOR_HEIGHT: f32 = 2.05;
pub const WINDOW_SILL: f32 = 0.9;
pub const WINDOW_HEAD: f32 = 2.05;

#[derive(Clone, Copy, ShaderData)]
pub struct Globals {
    pub camera: Perspective,
    pub sun: Sun,
    pub(crate) dimmer: LightDimmer,
    pub(crate) power_hover: f32,
    pub(crate) power_probe: f32,
    pub(crate) air_quality: air_quality::Hover,
    pub(crate) monitor: monitor::Overlay,
    pub(crate) weather: WeatherCondition,
    pub(crate) weather_time: f32,
    pub(crate) airflow: Vec3,
    pub(crate) airflow_phase: Vec2,
}

isthmus::program!(Globals);
