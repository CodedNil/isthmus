//! The perspective floor plan and its world-space 2D light field.
use camera::Perspective;
use isthmus::prelude::*;
use light::sun::Sun;
use weather::WeatherCondition;

pub mod camera;
pub mod layout;
/// Direct shadows, diffuse probes and the photometry they share.
pub mod light {
    pub mod illumination;
    pub mod photometry;
    pub mod rays;
    pub mod shadows;
    pub mod sun;
}
pub mod motion;
pub mod overlay;
pub mod plan;
pub mod scene;
pub mod surface;
pub mod weather;

pub const WALL_HEIGHT: f32 = 2.4;
pub const WALL_THICKNESS: f32 = 0.1;
pub const EXTERIOR_WALL_THICKNESS: f32 = 0.20;
/// The top of every door and window.
pub const OPENING_HEAD: f32 = 2.05;

#[derive(Clone, Copy, PartialEq, ShaderData)]
pub struct Globals {
    pub camera: Perspective,
    pub sun: Sun,
    pub weather: WeatherCondition,
    pub weather_time: f32,
}

isthmus::program!(Globals);
