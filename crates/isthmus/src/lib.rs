//! Vulkan rendering and the Rust shader ABI.
#![cfg_attr(target_arch = "spirv", no_std, feature(asm_experimental_arch))]

extern crate self as isthmus;

#[cfg(not(target_arch = "spirv"))]
pub use ash::vk;
pub use codec::{
    Sent, ShaderData, SharedWords,
    inline::InlineVec,
    packed::{F16x2, Unorm8x4, Unorm16x2},
};
pub use frame::{FrameState, ShaderFrame};
#[cfg(all(not(target_arch = "spirv"), feature = "wayland"))]
pub use host::wayland::WaylandWindow;
#[cfg(not(target_arch = "spirv"))]
pub use host::{
    arena::Arena,
    error::{RenderError, SetupError},
    frame::Frame,
    images::TextureFormat,
    renderer::{Render, Renderer},
    resident::Resident,
    setup::Window,
    shader::{PaintOutput, Record, Shader, Shaped, Upload},
    surface::SurfaceHandle,
};
pub use image::Image;
pub use isthmus_macros::{ShaderData, program};
pub use math::MinMax;
pub use program::{Blend, Program};
#[cfg(not(target_arch = "spirv"))]
pub use raw_window_handle as rwh;
use spirv_std::num_traits;
pub use spirv_std::{self, glam};
pub use stage::{Fragment, Primitive};

mod codec;
mod frame;
#[cfg(target_arch = "spirv")]
mod gpu;
#[cfg(not(target_arch = "spirv"))]
mod host;
mod image;
mod math;
mod program;
mod stage;

/// Floating-point math and interpolation available on both host and shader targets.
pub trait Float: glam::FloatExt + num_traits::Float {}
impl<T: glam::FloatExt + num_traits::Float> Float for T {}

/// Common shader types and operations, intended for `use isthmus::prelude::*`.
pub mod prelude {
    #[cfg(not(target_arch = "spirv"))]
    pub use crate::TextureFormat;
    pub use crate::{
        Blend, F16x2, Float, Fragment, Image, InlineVec, MinMax, Primitive, ShaderData, ShaderFrame, Unorm8x4,
        Unorm16x2, glam::prelude::*, program,
    };
    pub use spirv_std::arch::Derivative;
    #[cfg(target_arch = "spirv")]
    pub use spirv_std::num_traits::Float as _;
}

#[doc(hidden)]
pub mod __private {
    #[cfg(target_arch = "spirv")]
    pub use crate::gpu::{ShaderSlice, fragment, fragment_depth, fragment_input, vertex};
    #[cfg(not(target_arch = "spirv"))]
    pub use crate::program::ShaderEntry;
}
