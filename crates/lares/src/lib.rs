#![cfg_attr(
    feature = "client",
    expect(
        clippy::wildcard_enum_match_arm,
        reason = "scene dispatch names the few kinds and materials it treats specially"
    )
)]

#[cfg(feature = "client")]
pub use app::camera;
#[cfg(all(feature = "client", not(target_os = "android")))]
pub use app::run;

#[cfg(feature = "client")]
pub mod app;
#[cfg(feature = "client")]
pub mod home;

#[cfg(feature = "client")]
pub mod render;

#[cfg(feature = "client")]
pub mod presence;

#[cfg(any(feature = "client", feature = "server"))]
pub mod net;

#[cfg(any(feature = "client", feature = "server"))]
mod floor_plan;
