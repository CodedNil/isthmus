use std::thread;

pub(crate) mod catalog;
pub mod desktop;
pub(crate) mod mpris;
pub(crate) mod system;
pub(crate) mod wayland;

fn spawn_thread(name: &'static str, job: impl FnOnce() + Send + 'static) {
    thread::Builder::new().name(name.into()).spawn(job).expect("failed to spawn background thread");
}
