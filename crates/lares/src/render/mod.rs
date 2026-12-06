//! The perspective floor plan and its world-space 2D light field.
pub use geometry::scene::Scene;
use isthmus::prelude::*;
use isthmus_2d::{Line, Text};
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

pub(crate) mod air_quality;
pub(crate) mod airflow;
mod cloth;
mod dimmer;
mod fixtures;
mod forecast;
mod granite;
pub(crate) mod heater;
mod history;
mod illumination;
pub(crate) mod monitor;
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
    pub anchor: Vec2,
    pub handle: Vec2,
    pub track: Vec2,
    pub rail_x: f32,
    pub auto_left: f32,
    pub auto: bool,
    pub radius: f32,
    pub emission: Vec3,
    pub phase: f32,
    pub opening: f32,
    pub closing: f32,
    pub momentum: f32,
}

impl LightDimmer {
    pub fn fan(self) -> bool {
        self.auto_left > 0.0
    }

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
    pub(crate) air_quality: air_quality::Hover,
    pub(crate) monitor: monitor::Overlay,
    pub(crate) weather: WeatherCondition,
    pub(crate) weather_time: f32,
    pub(crate) airflow: Vec3,
    pub(crate) airflow_phase: Vec2,
}

isthmus::program!(Globals);

fn draw_text(frame: &mut Frame<'_>, text: Text<'_>, color: Vec4) {
    frame.shader("plan text").with((text, color)).shape(|_| text).paint(|_, _| color);
}

fn fit_line(text: &str, size: f32, weight: f32, width: f32) -> Line {
    let line = Line::new(text, size, weight);
    if line.text.width > width { Line::new(text, size * width / line.text.width, weight) } else { line }
}
