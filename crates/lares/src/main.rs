use std::{error::Error, process::ExitCode};
#[cfg(any(feature = "client", feature = "server"))]
use tokio::runtime::Builder;
use tracing::error;
#[cfg(feature = "server")]
use {
    lares::net::{server::serve, server_address},
    tokio::net::TcpListener,
};
#[cfg(feature = "client")]
use {
    lares::{app::run_with_background, net::client::list_lights},
    std::env::args,
};

fn main() -> ExitCode {
    tracing_subscriber::fmt().with_target(false).with_max_level(tracing::Level::WARN).init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(%error, "Lares stopped");
            ExitCode::FAILURE
        }
    }
}

#[cfg(any(feature = "client", feature = "server"))]
fn run() -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    #[cfg(feature = "server")]
    let listener = runtime.block_on(TcpListener::bind(server_address()))?;
    #[cfg(all(feature = "server", feature = "client"))]
    let _server = runtime.spawn(async move {
        if let Err(error) = serve(listener).await {
            error!(%error, "Lares light server stopped");
        }
    });
    #[cfg(all(feature = "server", not(feature = "client")))]
    runtime.block_on(serve(listener))?;
    #[cfg(feature = "client")]
    if args().nth(1).as_deref() == Some("--list-lights") {
        runtime.block_on(list_lights())?;
    } else {
        run_with_background(runtime.handle())?;
    }
    Ok(())
}

#[cfg(not(any(feature = "client", feature = "server")))]
fn run() -> Result<(), Box<dyn Error>> {
    Err("Enable the Lares client or server feature".into())
}
