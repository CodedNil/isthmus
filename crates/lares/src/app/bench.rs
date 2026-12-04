//! Headless frame timing and captures for the live renderer, shared by the `frame_bench` example.
use crate::{
    app::{App, runtime::prepare},
    render::{
        Renderer,
        pipeline::view::{Resources, View},
    },
};
use isthmus::{TextureFormat, glam::Vec2};
use std::{
    env,
    error::Error,
    time::{Duration, Instant},
};
use tracing::info;

/// Renders `frames` views at `size`, panning a little each frame, and logs the wall time per frame.
/// Returns the last frame's RGBA8 pixels.
pub fn run(size: [u32; 2], frames: u32, unix_seconds: f64) -> Result<Vec<u8>, Box<dyn Error>> {
    let started = Instant::now();
    let (scene, lighting) = prepare(unix_seconds, true)?;
    let mut gpu = Renderer::headless(TextureFormat::Rgba8Unorm)?;
    info!(adapter = %gpu.device_name(), "headless device in {:?}", started.elapsed());
    let resources = Resources::new(&mut gpu, &scene.objects, &lighting);
    let mut app = App::from_scene(scene, &lighting);
    if let Ok(camera) = env::var("LARES_CAMERA") {
        let values: Vec<f32> = camera.split(',').filter_map(|v| v.parse().ok()).collect();
        if let [x, y, distance] = values[..] {
            app.camera.target = Vec2::new(x, y);
            app.camera.distance = distance;
        }
    }
    let view = View::new(&mut gpu, size);
    let (output, image) = gpu.add_image(size);
    let viewport = Vec2::from_array(size.map(|v| v as f32));
    let mut times = Vec::new();
    for frame in 0..frames {
        if frame > 0 {
            let step = if (frame / 20) % 2 == 0 { 3.0 } else { -3.0 };
            app.camera.pan(Vec2::new(step, step * 0.5), viewport);
        }
        let begun = Instant::now();
        view.record(&mut gpu, app.globals(viewport), &resources, app.scene.mirror, &[], output)?;
        gpu.wait(Duration::from_secs(60))?;
        if frame == 0 {
            info!("first frame {:?} after start", started.elapsed());
        } else {
            times.push(begun.elapsed());
        }
    }
    times.sort_unstable();
    if !times.is_empty() {
        info!("frame: median {:?}, min {:?}, max {:?}", times[times.len() / 2], times[0], times[times.len() - 1]);
    }
    Ok(gpu.read_image(&image)?)
}
