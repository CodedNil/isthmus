use lares::{
    bake::load_or_bake,
    home::rooms,
    render::{Scene, SunSettings},
};
use std::{env, process::ExitCode};
use tracing::error;

fn main() -> ExitCode {
    lares::init_logging();
    // The bake command can run without a Wayland display.
    if env::args().any(|argument| argument == "--bake") {
        let scene = Scene::new_at(&rooms(), 0.0, SunSettings::default());
        return match load_or_bake(&scene) {
            Ok(_) => ExitCode::SUCCESS,
            Err(error) => {
                error!(%error, "could not bake lighting");
                ExitCode::FAILURE
            }
        };
    }
    match lares::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(%error, "Lares stopped");
            ExitCode::FAILURE
        }
    }
}
