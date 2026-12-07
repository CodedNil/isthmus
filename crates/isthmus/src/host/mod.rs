//! The Vulkan host: renderer, device state and presentation surfaces. Never compiled for shaders.
pub use arena::Arena;
pub use error::{RenderError, SetupError};
pub use frame::Frame;
pub use images::TextureFormat;
pub use renderer::{Render, Renderer};
pub use resident::Resident;
pub use setup::Window;
pub use shader::{PaintOutput, Record, Shader, Shaped, Upload};
pub use surface::SurfaceHandle;
#[cfg(feature = "wayland")]
pub use wayland::WaylandWindow;

/// Adds each structure whose condition holds to a Vulkan structure's chain.
macro_rules! extend {
    ($info:ident, $($condition:expr => $extension:expr),+ $(,)?) => {$(
        let $info = if $condition {
            // SAFETY: the extension is a live local with an empty chain that outlives its use in this call.
            unsafe { $info.extend(&mut $extension) }
        } else {
            $info
        };
    )+};
}

mod arena;
mod buffer;
mod error;
mod frame;
mod gpu;
mod heap;
mod images;
mod pipelines;
mod renderer;
mod resident;
mod setup;
mod shader;
mod surface;
#[cfg(test)]
mod tests;
mod timings;

#[cfg(feature = "wayland")]
mod wayland;
