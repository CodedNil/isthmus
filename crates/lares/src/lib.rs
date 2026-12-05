#![expect(
    clippy::wildcard_enum_match_arm,
    reason = "scene dispatch names the few kinds and materials it treats specially"
)]

pub use app::camera;
#[cfg(not(target_os = "android"))]
pub use app::run;

pub mod app;
pub mod home;

pub mod render;

pub mod presence;
