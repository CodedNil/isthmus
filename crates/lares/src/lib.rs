#![cfg(any(feature = "client", feature = "server"))]
#![expect(clippy::wildcard_enum_match_arm, reason = "dispatch names the few rooms and objects it treats specially")]

#[cfg(not(target_os = "android"))]
use {std::error::Error, tokio::runtime::Builder};

#[cfg(feature = "client")]
mod client;
mod floor_plan;
mod protocol;
#[cfg(feature = "client")]
mod render;
#[cfg(feature = "server")]
mod server;

/// Runs the server and the client together, or only the one that `mode` names.
#[cfg(not(target_os = "android"))]
pub fn run(mode: Option<&str>) -> Result<(), Box<dyn Error>> {
    let flags = [
        ("--server", cfg!(feature = "server")),
        ("--list-lights", cfg!(feature = "server")),
        ("--client", cfg!(feature = "client")),
    ];
    for (flag, enabled) in flags {
        if mode == Some(flag) && !enabled {
            return Err(format!("Enable the matching Lares feature to use {flag}").into());
        }
    }
    let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    #[cfg(feature = "server")]
    if mode == Some("--list-lights") {
        return Ok(runtime.block_on(server::list_lights())?);
    }
    #[cfg(feature = "server")]
    if mode != Some("--client") {
        let listener = runtime.block_on(server::bind())?;
        if mode == Some("--server") || !cfg!(feature = "client") {
            return Ok(runtime.block_on(server::serve(listener))?);
        }
        runtime.spawn(async move {
            if let Err(error) = server::serve(listener).await {
                tracing::error!(%error, "Lares server stopped");
            }
        });
    }
    #[cfg(feature = "client")]
    client::platform::wayland::run(runtime.handle())?;
    Ok(())
}
