//! The perspective floor plan and its world-space 2D light field.
pub use geometry::scene::Scene;
use isthmus::prelude::*;
pub use light::sun::{self, Sun, SunSettings};
pub use perspective::Perspective;
pub use plan::View;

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
mod granite;
mod illumination;
mod perspective;
mod plan;
mod plants;
mod projection;
mod shadows;
mod style;
mod wood;

pub const WALL_HEIGHT: f32 = 2.4;
pub const WALL_THICKNESS: f32 = 0.1;
pub const EXTERIOR_WALL_THICKNESS: f32 = 0.30;
pub const DOOR_HEIGHT: f32 = 2.05;
pub const WINDOW_SILL: f32 = 0.9;
pub const WINDOW_HEAD: f32 = 2.05;

#[derive(Clone, Copy, ShaderData)]
pub struct Globals {
    pub camera: Perspective,
    pub sun: Sun,
}

isthmus::program!(Globals);
