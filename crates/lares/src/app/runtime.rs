//! The scene and its paced GPU render loop.
use super::{App, camera::Camera};
use crate::{
    home,
    lighting::solver::{Lighting, Sunlight, load_or_bake},
    presence::{self, Snapshot},
    render::{
        Renderer, Scene,
        light::sun::{SunSettings, utc_now},
        pipeline::view::{Resources, View},
    },
};
use isthmus::{RenderError, SurfaceHandle, Window, glam::Vec2, vk};
use std::{
    error::Error,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use tracing::info;

pub(super) struct Runtime {
    pub app: App,
    pub next_frame: Instant,
    gpu: Renderer,
    surface: SurfaceHandle,
    view: View,
    resources: Resources,
    lighting: Lighting,
    /// The sun being traced on another thread, if any.
    sunlight: Option<mpsc::Receiver<Sunlight>>,
    presence: watch::Receiver<Snapshot>,
    /// What the last frame showed: the camera, the lighting revision and the window size.
    last_rendered: Option<(Camera, u64, [u32; 2])>,
    /// The scene revision the cache was last composed for.
    composed: u64,
    last_frame: Instant,
    next_refresh: Instant,
    first_frame: bool,
    /// Frames drawn while the view keeps changing, and when that run began, for logging the frame rate.
    run: (u32, Instant),
    last_frame_drawn: Instant,
}

/// NVIDIA 595.112.07 loses the RTX 4090 on the first Lares submission (Xid 109).
fn accepts_adapter(properties: &vk::PhysicalDeviceProperties) -> bool {
    const AFFECTED_DRIVER: u32 = (595 << 22) | (112 << 14) | (7 << 6);
    (properties.vendor_id, properties.device_id, properties.driver_version) != (0x10de, 0x2684, AFFECTED_DRIVER)
}

/// Loads the scene and its lighting, with the sun traced for now and the cache composed.
pub fn prepare(unix_seconds: f64, sun: bool) -> Result<(Scene, Lighting), Box<dyn Error>> {
    let started = Instant::now();
    let scene = Scene::new_at(&home::rooms(), unix_seconds, SunSettings::default());
    let baked = load_or_bake(&scene)?;
    let mut lighting = Lighting::new(baked, &scene.objects);
    // The app shows its first frame without waiting for the sun, which its tracer adds a moment later.
    if sun {
        lighting.trace_sun(&scene.objects, scene.sun.direction);
    }
    lighting.compose(&scene.objects, scene.sun);
    info!("scene and lighting ready in {:?}", started.elapsed());
    Ok((scene, lighting))
}

impl Runtime {
    pub(super) fn new(window: impl Window, size: [u32; 2]) -> Result<Self, Box<dyn Error>> {
        // The device and the scene are independent, so they are prepared together.
        let preparing = thread::spawn(|| prepare(utc_now(), false).map_err(|error| error.to_string()));
        let (mut gpu, surface) = Renderer::new_with_adapter_filter(window, size, accepts_adapter)?;
        info!(adapter = %gpu.device_name(), "Using Vulkan");
        let (scene, lighting) = preparing.join().map_err(|_panic| "lighting preparation panicked")??;
        let resources = Resources::new(&mut gpu, &scene.objects, &lighting);
        let app = App::from_scene(scene, &lighting);
        let view = View::new(&mut gpu, size);
        let now = Instant::now();
        let composed = app.scene.lighting_revision;
        Ok(Self {
            app,
            next_frame: now,
            gpu,
            surface,
            view,
            resources,
            lighting,
            sunlight: None,
            presence: presence::subscribe(),
            last_rendered: None,
            composed,
            last_frame: now,
            next_refresh: now,
            first_frame: true,
            run: (0, now),
            last_frame_drawn: now,
        })
    }

    /// Keeps the light cache in step with the sources: fixtures at once, the sun in the background.
    fn relight(&mut self) -> bool {
        let mut arrived = false;
        let scene = &self.app.scene;
        if let Some(receiver) = &self.sunlight
            && let Ok(sunlight) = receiver.try_recv()
        {
            self.lighting.set_sun(sunlight);
            self.sunlight = None;
            arrived = true;
        }
        if self.sunlight.is_none() && self.lighting.sun_moved(scene.sun) {
            let (sender, receiver) = mpsc::channel();
            let job = self.lighting.sun_tracer(&scene.objects, scene.sun.direction);
            thread::spawn(move || sender.send(job()));
            self.sunlight = Some(receiver);
        }
        let recompose = arrived || self.composed != scene.lighting_revision;
        if recompose {
            self.lighting.compose(&scene.objects, scene.sun);
            self.resources.update_light(&self.lighting.words);
            self.resources.update_objects(&scene.objects);
            self.composed = scene.lighting_revision;
        }
        recompose
    }

    /// Logs the frame rate every two seconds while the view keeps changing, such as while dragging.
    fn log_rate(&mut self, now: Instant) {
        let (frames, began) = &mut self.run;
        // A pause starts a new run, so idle time never counts against the rate.
        let gap = now.duration_since(self.last_frame_drawn);
        if gap > Duration::from_millis(250) {
            if *frames > 2 {
                let span = self.last_frame_drawn.duration_since(*began).as_secs_f64();
                info!(frames = *frames, seconds = format_args!("{span:.2}"), pause = ?gap, "frame run ended");
            }
            (*frames, *began) = (0, now);
        }
        self.last_frame_drawn = now;
        *frames += 1;
        let span = now.duration_since(*began);
        if span >= Duration::from_secs(2) {
            let rate = f64::from(*frames - 1) / span.as_secs_f64();
            info!(fps = format_args!("{rate:.1}"), frame_ms = format_args!("{:.2}", 1000.0 / rate), "frame rate");
            (*frames, *began) = (1, now);
        }
    }

    /// Returns whether the frame finished without a GPU recovery.
    pub(super) fn draw<W: Window + Clone>(&mut self, window: &W, size: [u32; 2]) -> Result<bool, Box<dyn Error>> {
        let started = Instant::now();
        let elapsed = started.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = started;
        if self.presence.has_changed()? {
            self.app.presence.ingest(self.presence.borrow_and_update().clone());
        }
        let presence_moving = self.app.presence.advance();
        let moving = self.app.advance_motion(elapsed);
        if moving {
            self.resources.update_objects(&self.app.scene.objects);
        }
        self.app.scene.update_time(utc_now());

        let relit = self.relight();
        if size != self.view.size() {
            self.gpu.resize(self.surface, size);
            self.view.resize(&mut self.gpu, size);
        }
        let stamp = (self.app.camera, self.composed, size);
        let changed = self.last_rendered != Some(stamp) || relit || moving || presence_moving;
        // Idle views still refresh a few times a second for the animated wallpaper.
        if !changed && started < self.next_refresh {
            self.next_frame = self.next_refresh;
            return Ok(true);
        }
        let viewport = Vec2::from_array(size.map(|value| value as f32));
        let globals = self.app.globals(viewport);
        let mirror = self.app.scene.mirror;
        let result =
            self.view.record(&mut self.gpu, globals, &self.resources, mirror, &self.app.presence.ghosts, self.surface);
        match result {
            Ok(()) => {}
            Err(RenderError::Gpu(_) | RenderError::SurfaceLost) => {
                if matches!(result, Err(RenderError::SurfaceLost)) {
                    self.gpu.remove_surface(self.surface);
                    self.surface = self.gpu.add_surface(window.clone(), size)?;
                } else {
                    self.gpu.recover()?;
                }
                self.last_rendered = None;
                self.next_frame = started;
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        }
        self.last_rendered = Some(stamp);
        if changed {
            self.log_rate(started);
        }
        if self.first_frame {
            self.gpu.wait(Duration::from_secs(5))?;
            info!("Lares ready");
            self.first_frame = false;
        }
        self.next_refresh = started + Duration::from_millis(125);
        let active = changed || self.app.is_dragging() || self.sunlight.is_some();
        self.next_frame = if active { started + Duration::from_millis(4) } else { self.next_refresh };
        Ok(true)
    }
}
