//! The scene and its paced GPU render loop.
use super::{App, camera::Camera};
#[cfg(not(target_os = "android"))]
use crate::net::Snapshot;
use crate::{
    home,
    net::{client, outdoor},
    render::{LightDimmer, Renderer, Scene, SunSettings, View, sun::utc_now, weather::WeatherCondition},
};
use isthmus::{RenderError, SurfaceHandle, Window, glam::Vec2};
use std::{
    error::Error,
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
    room_glow_revision: u64,
    weather: (WeatherCondition, u64),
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
    weather_started: Instant,
    /// The camera, scene revisions, dimmer and window size in the last frame.
    last_rendered: Option<FrameStamp>,
    last_frame: Instant,
}

impl Runtime {
    #[cfg(not(target_os = "android"))]
    pub(super) fn light_updates(&self) -> watch::Receiver<Snapshot> {
        self.connection.lights.clone()
    }

    pub(super) fn send_light_commands(&mut self) {
        for command in self.app.commands.drain(..) {
            if let Err(error) = self.connection.commands.try_send(command) {
                tracing::warn!(%error, "Could not send light command to the Lares server");
            }
        }
    }

    pub(super) fn new(window: impl Window, size: [u32; 2]) -> Result<Self, Box<dyn Error>> {
        let (mut gpu, surface) = Renderer::new(window, size)?;
        let location = SunSettings::default();
        let app = App::from_scene(Scene::new_at(&home::rooms(), utc_now(), location));
        let view = View::new(&mut gpu, &app.scene);
        let now = Instant::now();
        Ok(Self {
            app,
            next_frame: now,
            gpu,
            surface,
            view,
            size,
            connection: client::subscribe(),
            weather: outdoor::subscribe(location),
            weather_started: now,
            last_rendered: None,
            last_frame: now,
        })
    }

    /// Returns whether the frame finished without a GPU recovery.
    pub(super) fn draw<W: Window + Clone>(&mut self, window: &W, size: [u32; 2]) -> Result<bool, Box<dyn Error>> {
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
        self.send_light_commands();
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
        let weather_animated = globals.weather != WeatherCondition::default();
        let weather_tick = if weather_animated { (started - self.weather_started).as_millis() as u64 / 42 } else { 0 };
        globals.weather_time = weather_tick as f32 * 0.042;
        let stamp = FrameStamp {
            camera: self.app.camera,
            scene: (self.app.scene.geometry_revision, self.app.scene.lighting_revision),
            dimmer: globals.dimmer,
            power_hover: (globals.power_hover, globals.power_probe),
            room_glow_revision: self.app.room_glow_revision,
            weather: (globals.weather, weather_tick),
            size,
        };
        // Poll presence triggers and the clock between frames while the scene is idle.
        if self.last_rendered.as_ref() == Some(&stamp)
            && !presence_moving
            && !lights_updated
            && !lights_fading
            && !weather_updated
        {
            self.next_frame = if weather_animated {
                self.weather_started + Duration::from_millis((weather_tick + 1) * 42)
            } else {
                started + Duration::from_millis(100)
            };
            if let Some(deadline) = self.app.light_deadline() {
                self.next_frame = self.next_frame.min(deadline);
            }
            return Ok(true);
        }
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
        self.last_rendered = presented.then_some(stamp);
        self.next_frame = started + Duration::from_millis(if presented { 8 } else { 0 });
        Ok(presented)
    }
}
