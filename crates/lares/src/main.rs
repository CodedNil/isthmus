use std::{env, io, process::ExitCode};

fn main() -> ExitCode {
    let level = if cfg!(debug_assertions) || env::var_os("LARES_PRESENCE_TIMING").is_some() {
        tracing::Level::INFO
    } else {
        tracing::Level::WARN
    };
    tracing_subscriber::fmt().with_target(false).with_writer(io::stderr).with_max_level(level).init();
    match lares::run(env::args().nth(1).as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "Lares stopped");
            ExitCode::FAILURE
        }
    }
}
