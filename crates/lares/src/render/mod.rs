//! The perspective floor plan and its world-space 2D light field.
pub use geometry::scene::Scene;
use isthmus::prelude::*;
pub use light::sun::{self, Sun, SunSettings};
pub use perspective::Perspective;
pub use plan::View;
pub(crate) use power::PowerGraph;
use weather::WeatherCondition;

pub(crate) mod geometry {
    pub mod layout;
    pub mod motion;
    pub mod scene;
}

pub(crate) mod light {
    pub mod photometry;
    pub mod sun;
}

mod cloth;
mod dimmer;
mod fixtures;
mod forecast;
mod granite;
mod illumination;
mod perspective;
mod plan;
mod plants;
mod power;
mod projection;
mod shadows;
mod style;
pub(crate) mod weather;
mod wood;

pub const WALL_HEIGHT: f32 = 2.4;
pub const WALL_THICKNESS: f32 = 0.1;
pub const EXTERIOR_WALL_THICKNESS: f32 = 0.20;
pub const DOOR_HEIGHT: f32 = 2.05;
pub const WINDOW_SILL: f32 = 0.9;
pub const WINDOW_HEAD: f32 = 2.05;

#[derive(Clone, Copy, Default, PartialEq, ShaderData)]
pub(crate) struct LightDimmer {
    pub fixture: Vec2,
    pub anchor: Vec2,
    pub handle: Vec2,
    pub track: Vec2,
    pub marker_radius: f32,
    pub radius: f32,
    pub emission: Vec3,
    pub phase: f32,
    pub opening: f32,
    pub closing: f32,
    pub momentum: f32,
}

impl LightDimmer {
    pub fn active(self) -> bool {
        self.radius > 0.0
    }
}

#[derive(Clone, Copy, ShaderData)]
pub struct Globals {
    pub camera: Perspective,
    pub sun: Sun,
    pub(crate) dimmer: LightDimmer,
    pub(crate) power_hover: f32,
    pub(crate) power_probe: f32,
    pub(crate) weather: WeatherCondition,
    pub(crate) weather_time: f32,
}

isthmus::program!(Globals);
