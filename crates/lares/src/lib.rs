#![expect(
    clippy::wildcard_enum_match_arm,
    reason = "scene dispatch names the few kinds and materials it treats specially"
)]

#[cfg(not(target_os = "android"))]
pub use app::run;
pub use app::{camera, views};
pub use lighting::solver as bake;
use std::env;

pub mod app;
pub mod home;

pub mod lighting;
pub mod render;
pub(crate) mod scene;

pub(crate) mod parallel;
pub mod presence;

/// Logs at info level to stderr for the app and command line tools.
pub fn init_logging() {
    tracing_subscriber::fmt()
        .with_target(false)
        .with_max_level(if env::var_os("LARES_DEBUG").is_some() { tracing::Level::DEBUG } else { tracing::Level::INFO })
        .init();
}
