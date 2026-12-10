use cantus::{
    app::{run, run_with_config},
    config::generate_nix_options,
    platform::desktop::trigger_launcher,
};
use std::{env, io, path::PathBuf};

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let (mut generate, mut launcher, mut config) = (false, false, None);
    let mut update_options = false;
    while let Some(arg) = args.next() {
        if arg == "--config" {
            let path = args
                .next()
                .filter(|path| !path.is_empty() && !path.as_encoded_bytes().starts_with(b"--"))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--config requires a file path"))?;
            config = Some(PathBuf::from(path));
        } else if arg == "--generate-nix-options" {
            generate = true;
        } else if arg == "--update-nix-options" {
            update_options = true;
        } else if arg == "--launcher" {
            launcher = true;
        }
    }
    if generate {
        return generate_nix_options();
    }
    if update_options {
        generate_nix_options()?;
    }
    if launcher {
        return trigger_launcher();
    }
    if let Some(path) = config {
        return run_with_config(&path);
    }
    run();
    Ok(())
}
