#[cfg(feature = "client")]
use lares::{app::run_with_background, net::client::list_lights};
use std::{env, error::Error, io, process::ExitCode};
#[cfg(any(feature = "client", feature = "server"))]
use tokio::runtime::Builder;
use tracing::error;
#[cfg(feature = "server")]
use {
    lares::net::{listen_address, server::serve},
    tokio::net::TcpListener,
};

fn main() -> ExitCode {
    tracing_subscriber::fmt().with_target(false).with_writer(io::stderr).with_max_level(tracing::Level::WARN).init();
    match run(env::args().nth(1).as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(%error, "Lares stopped");
            ExitCode::FAILURE
        }
    }
}

#[cfg(any(feature = "client", feature = "server"))]
fn run(mode: Option<&str>) -> Result<(), Box<dyn Error>> {
    if mode == Some("--server") && !cfg!(feature = "server") {
        return Err("Enable the Lares server feature to use --server".into());
    }
    if mode == Some("--client") && !cfg!(feature = "client") {
        return Err("Enable the Lares client feature to use --client".into());
    }
    let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    #[cfg(feature = "server")]
    if mode != Some("--client") {
        let listener = runtime.block_on(TcpListener::bind(listen_address()))?;
        if mode == Some("--server") || !cfg!(feature = "client") {
            return Ok(runtime.block_on(serve(listener))?);
        }
        runtime.spawn(async move {
            if let Err(error) = serve(listener).await {
                error!(%error, "Lares server stopped");
            }
        });
    }
    #[cfg(feature = "client")]
    if mode == Some("--list-lights") {
        runtime.block_on(list_lights())?;
    } else {
        run_with_background(runtime.handle())?;
    }
    Ok(())
}

#[cfg(not(any(feature = "client", feature = "server")))]
fn run(_: Option<&str>) -> Result<(), Box<dyn Error>> {
    Err("Enable the Lares client or server feature".into())
}
