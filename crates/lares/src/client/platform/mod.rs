#[cfg(target_os = "android")]
pub use server_setup::ServerSetup;
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod server_setup;
#[cfg(not(target_os = "android"))]
pub mod wayland;
