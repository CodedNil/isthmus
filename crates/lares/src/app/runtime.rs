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
use std::{
    error::Error,
    f32::consts::TAU,
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{runtime, sync::watch};

const ANIMATION_TICK_MS: u64 = 42;

type OverlayStamp = (LightDimmer, [f32; 2], air_quality::Hover, monitor::Overlay);

#[derive(PartialEq)]
struct FrameStamp {
    view: (Camera, [u32; 2]),
    scene_revisions: [u64; 3],
    overlays: OverlayStamp,
    atmosphere: (WeatherCondition, Vec3),
}

pub(super) struct Runtime {
    pub app: App,
    next_frame: Instant,
    gpu: Renderer,
    surface: SurfaceHandle,
    view: View,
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
        self.redraw();
    }

    pub(super) fn redraw(&mut self) {
        self.next_frame = Instant::now();
    }

    pub(super) fn input(&mut self, flush: bool, apply: impl FnOnce(&mut App)) {
        apply(&mut self.app);
        if flush {
            self.send_commands();
        }
        self.redraw();
    }

    pub(super) fn wait(&self) -> Duration {
        self.next_frame.saturating_duration_since(Instant::now())
    }

    fn send_commands(&mut self) {
        for command in self.app.commands.drain(..) {
            if let Err(error) = self.connection.commands.try_send(command) {
                tracing::warn!(%error, "Could not send device command to the Lares server");
            }
        }
    }

    pub(super) fn new(window: impl Window, size: [u32; 2], cache: Option<PathBuf>) -> Result<Self, Box<dyn Error>> {
        let location = SunSettings::default();
        let mut connection = client::subscribe();
        let mut weather = outdoor::subscribe(location);
        let (mut gpu, surface) = match cache {
            Some(cache) => Renderer::new_with_pipeline_cache(window, size, cache)?,
            None => Renderer::new(window, size)?,
        };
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
        consume(&mut self.connection.tracks, |tracks| self.app.presence.ingest(tracks));
        let lights_changed = self.app.scene.advance_lights(elapsed)
            | consume(&mut self.connection.lights, |snapshot| self.app.scene.sync_home(snapshot));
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
        self.gpu.resize(self.surface, size);
        let viewport = Vec2::from_array(size.map(|value| value as f32));
        self.app.advance_hover(elapsed, viewport);
        let mut globals = self.app.globals_at(viewport, started);
        let weather_updated = consume(&mut self.weather, |forecast| self.app.scene.forecast.clone_from(forecast));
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
        let animation_tick =
            if animated { (started - self.animation_started).as_millis() as u64 / ANIMATION_TICK_MS } else { 0 };
        globals.weather_time = animation_tick as f32 * Duration::from_millis(ANIMATION_TICK_MS).as_secs_f32();
        let scene = &self.app.scene;
        let revision = [scene.geometry_revision, scene.lighting_revision, self.app.room_glow_revision];
        let probe = [globals.power_hover, globals.power_probe];
        let stamp = FrameStamp {
            view: (self.app.camera, size),
            scene_revisions: revision,
            overlays: (globals.dimmer, probe, globals.air_quality, globals.monitor),
            atmosphere: (globals.weather, globals.airflow),
        };
        let changed = lights_changed
            || presence_moving
            || weather_updated
            || self.last_rendered.as_ref().is_none_or(|(last, _)| *last != stamp);
        let next_frame = if changed {
            started + Duration::from_millis(8)
        } else if animated {
            self.animation_started + Duration::from_millis((animation_tick + 1) * ANIMATION_TICK_MS)
        } else {
            started + Duration::from_millis(100)
        };
        self.next_frame = self.app.light_deadline().map_or(next_frame, |deadline| next_frame.min(deadline));
        if !changed && self.last_rendered.as_ref().is_some_and(|(_, tick)| *tick == animation_tick) {
            return Ok(true);
        }
        prepare();
        match self.view.record(&mut self.gpu, globals, scene, &self.app.presence.ghosts, self.surface, viewport) {
            Ok(()) => {
                self.last_rendered = Some((stamp, animation_tick));
                return Ok(true);
            }
            Err(RenderError::SurfaceLost) => {
                self.gpu.remove_surface(self.surface);
                self.surface = self.gpu.add_surface(window.clone(), size)?;
            }
            Err(RenderError::Gpu(_) | RenderError::DeviceLost(_)) => self.gpu.recover()?,
            Err(error) => return Err(error.into()),
        }
        self.last_rendered = None;
        self.next_frame = started;
        Ok(false)
    }
}

/// Consume the newest value once, without treating a closed subscription as an update.
fn consume<T>(receiver: &mut watch::Receiver<T>, update: impl FnOnce(&T)) -> bool {
    let changed = receiver.has_changed().unwrap_or(false);
    if changed {
        update(&receiver.borrow_and_update());
    }
    changed
}

pub(super) fn background() -> io::Result<runtime::Runtime> {
    runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()
}
