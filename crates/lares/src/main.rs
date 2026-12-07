use std::{env, io, process::ExitCode};

fn main() -> ExitCode {
    tracing_subscriber::fmt().with_target(false).with_writer(io::stderr).with_max_level(tracing::Level::WARN).init();
    match lares::run(env::args().nth(1).as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "Lares stopped");
            ExitCode::FAILURE
        }
    }
}
