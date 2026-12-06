//! The scene and its paced GPU render loop.
use super::{App, camera::Camera};
#[cfg(not(target_os = "android"))]
use crate::net::Snapshot;
use crate::{
    home,
    net::{client, outdoor},
    render::{
        LightDimmer, Renderer, Scene, SunSettings, View, air_quality, airflow, monitor, sun::utc_now,
        weather::WeatherCondition,
    },
};
use isthmus::{
    RenderError, SurfaceHandle, Window,
    glam::{Vec2, Vec3, Vec3Swizzles as _},
};
#[cfg(not(target_os = "android"))]
use std::{env, fs, path::PathBuf};
use std::{
    error::Error,
    f32::consts::TAU,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

#[derive(PartialEq)]
struct FrameStamp {
    camera: Camera,
    scene: (u64, u64),
    dimmer: LightDimmer,
    power_hover: (f32, f32),
    air_quality: air_quality::Hover,
    monitor: monitor::Overlay,
    room_glow_revision: u64,
    weather: WeatherCondition,
    airflow: Vec3,
    size: [u32; 2],
}

pub(super) struct Runtime {
    pub app: App,
    pub next_frame: Instant,
    gpu: Renderer,
    surface: SurfaceHandle,
    view: View,
    size: [u32; 2],
    connection: client::Connection,
    weather: watch::Receiver<Option<Arc<outdoor::Forecast>>>,
    animation_started: Instant,
    airflow: Vec3,
    airflow_phase: Vec2,
    last_rendered: Option<(FrameStamp, u64)>,
    last_frame: Instant,
}

impl Runtime {
    #[cfg(not(target_os = "android"))]
    pub(super) fn light_updates(&self) -> watch::Receiver<Snapshot> {
        self.connection.lights.clone()
    }

    #[cfg(not(target_os = "android"))]
    pub(super) fn reconfigure(&mut self) {
        self.last_rendered = None;
        self.next_frame = Instant::now();
    }

    pub(super) fn send_commands(&mut self) {
        for command in self.app.commands.drain(..) {
            if let Err(error) = self.connection.commands.try_send(command) {
                tracing::warn!(%error, "Could not send device command to the Lares server");
            }
        }
    }

    pub(super) fn new(window: impl Window, size: [u32; 2]) -> Result<Self, Box<dyn Error>> {
        let location = SunSettings::default();
        let mut connection = client::subscribe();
        let mut weather = outdoor::subscribe(location);
        #[cfg(not(target_os = "android"))]
        let (mut gpu, surface) = if let Some(cache) = desktop_pipeline_cache() {
            Renderer::new_with_pipeline_cache(window, size, cache)?
        } else {
            Renderer::new(window, size)?
        };
        #[cfg(target_os = "android")]
        let (mut gpu, surface) = Renderer::new(window, size)?;
        let mut app = App::from_scene(Scene::new_at(&home::rooms(), utc_now(), location));
        // Use data that arrived during GPU setup in the first visible frame.
        app.scene.sync_home(&connection.lights.borrow_and_update());
        app.scene.advance_lights(f32::INFINITY);
        app.scene.forecast.clone_from(&weather.borrow_and_update());
        let view = View::new(&mut gpu, &app.scene);
        let now = Instant::now();
        Ok(Self {
            app,
            next_frame: now,
            gpu,
            surface,
            view,
            size,
            connection,
            weather,
            animation_started: now,
            airflow: Vec3::ZERO,
            airflow_phase: Vec2::ZERO,
            last_rendered: None,
            last_frame: now,
        })
    }

    /// Returns whether the frame finished without a GPU recovery.
    pub(super) fn draw<W: Window + Clone>(
        &mut self,
        window: &W,
        size: [u32; 2],
        prepare: impl FnOnce(),
    ) -> Result<bool, Box<dyn Error>> {
        let started = Instant::now();
        let elapsed = started.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = started;
        if self.connection.tracks.has_changed().unwrap_or(false) {
            self.app.presence.ingest(&self.connection.tracks.borrow_and_update());
        }
        let lights_fading = self.app.scene.advance_lights(elapsed);
        let lights_updated = self.connection.lights.has_changed().unwrap_or(false);
        if lights_updated {
            self.app.scene.sync_home(&self.connection.lights.borrow_and_update());
        }
        let air_target = self.app.scene.airflow();
        let air_step = Vec3::splat(elapsed.min(0.1) / 0.42);
        self.airflow += (air_target - self.airflow).clamp(-air_step, air_step);
        let phase_period = TAU * 100.0;
        self.airflow_phase = Vec2::from_array(self.airflow_phase.to_array().map(|phase| phase % phase_period))
            + (self.airflow.yz() * 16.0 + 7.0) * elapsed.min(0.1);
        self.send_commands();
        let presence_moving = self.app.presence.advance();
        self.app.advance_light_press(started);
        self.app.advance_motion(elapsed);
        self.app.scene.update_time(utc_now());
        if size != self.size {
            self.gpu.resize(self.surface, size);
            self.size = size;
        }
        let viewport = Vec2::from_array(size.map(|value| value as f32));
        self.app.advance_hover(elapsed, viewport);
        let mut globals = self.app.globals_at(viewport, started);
        let weather_updated = self.weather.has_changed().unwrap_or(false);
        if weather_updated {
            self.app.scene.forecast.clone_from(&self.weather.borrow_and_update());
        }
        globals.weather = self.app.scene.forecast.as_ref().map(|forecast| forecast.current).unwrap_or_default();
        let weather_animated = globals.weather != WeatherCondition::default() && {
            let (min, max) = self.app.scene.bounds;
            let (top_left, ..) = globals.camera.sightline(-viewport * 0.5);
            let (bottom_right, ..) = globals.camera.sightline(viewport * 0.5);
            top_left.cmplt(min).any() || bottom_right.cmpgt(max).any()
        };
        globals.airflow = airflow::visible_levels(&self.app.scene, globals.camera, viewport, self.airflow);
        globals.airflow_phase = self.airflow_phase;
        let animated = weather_animated || globals.airflow.max_element() > 0.0;
        let animation_tick = if animated { (started - self.animation_started).as_millis() as u64 / 42 } else { 0 };
        globals.weather_time = animation_tick as f32 * 0.042;
        let stamp = FrameStamp {
            camera: self.app.camera,
            scene: (self.app.scene.geometry_revision, self.app.scene.lighting_revision),
            dimmer: globals.dimmer,
            power_hover: (globals.power_hover, globals.power_probe),
            air_quality: globals.air_quality,
            monitor: globals.monitor,
            room_glow_revision: self.app.room_glow_revision,
            weather: globals.weather,
            airflow: globals.airflow,
            size,
        };
        let changed = self.last_rendered.as_ref().is_none_or(|(last, _)| *last != stamp)
            || presence_moving
            || lights_updated
            || lights_fading
            || weather_updated;
        self.next_frame = if changed {
            started + Duration::from_millis(8)
        } else if animated {
            self.animation_started + Duration::from_millis((animation_tick + 1) * 42)
        } else {
            started + Duration::from_millis(100)
        };
        if let Some(deadline) = self.app.light_deadline() {
            self.next_frame = self.next_frame.min(deadline);
        }
        if !changed && self.last_rendered.as_ref().is_some_and(|(_, tick)| *tick == animation_tick) {
            return Ok(true);
        }
        prepare();
        let result = self.view.record(
            &mut self.gpu,
            globals,
            &self.app.scene,
            &self.app.presence.ghosts,
            self.surface,
            viewport,
        );
        match result {
            Ok(()) => {}
            Err(RenderError::SurfaceLost) => {
                self.gpu.remove_surface(self.surface);
                self.surface = self.gpu.add_surface(window.clone(), size)?;
            }
            Err(RenderError::Gpu(_) | RenderError::DeviceLost(_)) => self.gpu.recover()?,
            Err(error) => return Err(error.into()),
        }
        let presented = result.is_ok();
        self.last_rendered = presented.then_some((stamp, animation_tick));
        if !presented {
            self.next_frame = started;
        }
        Ok(presented)
    }
}

#[cfg(not(target_os = "android"))]
fn desktop_pipeline_cache() -> Option<PathBuf> {
    if env::var_os("ISTHMUS_PIPELINE_CACHE").is_some() {
        return None;
    }
    let cache = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?
        .join("lares");
    fs::create_dir_all(&cache).ok()?;
    Some(cache.join("pipelines.bin"))
}
