#![cfg(any(feature = "client", feature = "server"))]
#![expect(clippy::wildcard_enum_match_arm, reason = "dispatch names the few rooms and objects it treats specially")]

#[cfg(not(target_os = "android"))]
use {std::error::Error, tokio::runtime::Builder};

#[cfg(feature = "client")]
mod app;
mod floor_plan;
#[cfg(feature = "client")]
mod home;
mod net;
#[cfg(feature = "client")]
mod presence;
#[cfg(feature = "client")]
mod render;

/// Runs the server and the client together, or only the one that `mode` names.
#[cfg(not(target_os = "android"))]
pub fn run(mode: Option<&str>) -> Result<(), Box<dyn Error>> {
    for (flag, enabled) in [("--server", cfg!(feature = "server")), ("--client", cfg!(feature = "client"))] {
        if mode == Some(flag) && !enabled {
            return Err(format!("Enable the matching Lares feature to use {flag}").into());
        }
    }
    let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    #[cfg(feature = "server")]
    if mode != Some("--client") {
        let listener = runtime.block_on(net::server::bind())?;
        if mode == Some("--server") || !cfg!(feature = "client") {
            return Ok(runtime.block_on(net::server::serve(listener))?);
        }
        runtime.spawn(async move {
            if let Err(error) = net::server::serve(listener).await {
                tracing::error!(%error, "Lares server stopped");
            }
        });
    }
    #[cfg(feature = "client")]
    if mode == Some("--list-lights") {
        runtime.block_on(net::client::list_lights())?;
    } else {
        app::wayland::run(runtime.handle())?;
    }
    Ok(())
}
