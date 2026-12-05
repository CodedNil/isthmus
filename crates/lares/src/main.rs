use std::process::ExitCode;
use tracing::error;

fn main() -> ExitCode {
    tracing_subscriber::fmt().with_target(false).with_max_level(tracing::Level::WARN).init();
    match lares::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(%error, "Lares stopped");
            ExitCode::FAILURE
        }
    }
}
