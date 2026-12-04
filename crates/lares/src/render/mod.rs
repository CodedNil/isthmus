//! The SDF renderer's shader program: the shared globals, the world constants and the render modules.
pub use crate::render::{
    geometry::acceleration::Scene,
    light::sun::{Sun, SunSettings},
};
pub use geometry::acceleration;
use isthmus::prelude::*;
pub use light::{photometry, sun};

pub mod geometry {
    pub mod acceleration;
    pub mod grid;
    pub(crate) mod layout;
    pub mod motion;
    pub(crate) mod plants;
}

pub mod light {
    pub mod photometry;
    pub mod sun;
}

pub mod pipeline {
    mod ghosts;
    pub mod reference;
    pub mod view;
}
pub const WALL_HEIGHT: f32 = 2.4;
pub const WALL_THICKNESS: f32 = 0.1;
pub const EXTERIOR_WALL_THICKNESS: f32 = 0.30;
pub const FLOOR_THICKNESS: f32 = 0.12;
pub const CEILING_THICKNESS: f32 = 0.04;
pub const DOOR_HEIGHT: f32 = 2.05;
pub const WINDOW_SILL: f32 = 0.9;
pub const WINDOW_HEAD: f32 = 2.05;

#[derive(Clone, Copy, ShaderData)]
pub struct Globals {
    /// Camera position in world coordinates.
    pub eye: Vec3,
    /// Ray through the center of the screen.
    pub forward: Vec3,
    /// Horizontal ray offset at the screen edge.
    pub right: Vec3,
    /// Vertical ray offset at the screen edge.
    pub up: Vec3,
    /// Vertical camera angle per pixel, in radians.
    pub pixel_angle: f32,
    /// Photometric camera exposure, metered separately from light power.
    pub exposure: f32,
    /// Bounded photographic illuminant adaptation, applied before tone mapping.
    pub white_balance: Vec3,
    pub sun: Sun,
    /// Four tetrahedral SDF samples; uniform so drivers keep one distance evaluator.
    pub normal_samples: u32,
}

isthmus::program!(Globals);
