//! The Vulkan host: renderer, device state and presentation surfaces. Never compiled for shaders.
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

pub mod arena;
mod buffer;
pub mod error;
pub mod frame;
mod gpu;
mod heap;
pub mod images;
mod pipelines;
pub mod renderer;
pub mod resident;
pub mod setup;
pub mod shader;
pub mod surface;
#[cfg(test)]
mod tests;
mod timings;

#[cfg(feature = "wayland")]
pub mod wayland;
