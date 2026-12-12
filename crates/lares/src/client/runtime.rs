//! The scene and its paced GPU render loop.
use super::{App, connection, forecast};
#[cfg(not(target_os = "android"))]
use crate::protocol::{History, Snapshot};
use crate::{
    floor_plan::model,
    render::{
        Globals, Renderer, light::sun::utc_now, overlay::Overlays, pipeline::View, scene::Scene,
        weather::WeatherCondition,
    },
};
use isthmus::{
    RenderError, SurfaceHandle, Window,
    glam::{Vec2, Vec3, Vec4, Vec4Swizzles as _},
    vk::{PhysicalDeviceProperties, PhysicalDeviceType},
};
#[cfg(not(target_os = "android"))]
use std::net::SocketAddr;
use std::{
    error::Error,
    f32::consts::TAU,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const ANIMATION_TICK_MS: u64 = 42;
const INTERACTION_TICK_MS: u64 = if cfg!(target_os = "android") { 16 } else { 8 };

/// What a frame was drawn from, except for the clocks of its ambient animations.
type FrameStamp = (Globals, Overlays, [u64; 3]);

pub struct Runtime {
    pub app: App,
    next_frame: Instant,
    gpu: Renderer,
    surface: SurfaceHandle,
    view: View,
    connection: connection::Connection,
    weather: watch::Receiver<Option<Arc<forecast::Forecast>>>,
    animation_started: Instant,
    airflow_phase: Vec3,
    last_rendered: Option<(FrameStamp, u64)>,
    #[cfg(target_os = "android")]
    setup_frame: Option<(u64, [u32; 2])>,
    last_frame: Instant,
}

impl Runtime {
    #[cfg(not(target_os = "android"))]
    /// Live state and graph updates, to wake the event loop when either arrives.
    pub fn home_updates(&self) -> (watch::Receiver<Snapshot>, watch::Receiver<History>) {
        (self.connection.home.clone(), self.connection.history.clone())
    }

    #[cfg(not(target_os = "android"))]
    pub fn reconfigure(&mut self) {
        self.last_rendered = None;
        self.redraw();
    }

    pub fn redraw(&mut self) {
        self.next_frame = Instant::now();
    }

    pub fn wait(&self) -> Duration {
        self.next_frame.saturating_duration_since(Instant::now())
    }

    pub fn send_commands(&mut self) {
        for command in self.app.commands.drain(..) {
            if let Err(error) = self.connection.commands.try_send(command) {
                tracing::warn!(%error, "Could not send device command to the Lares server");
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn new(
        window: impl Window,
        size: [u32; 2],
        cache: Option<PathBuf>,
        local: Option<SocketAddr>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::with_connection(window, size, cache, connection::subscribe(local))
    }

    pub fn with_connection(
        window: impl Window,
        size: [u32; 2],
        cache: Option<PathBuf>,
        mut connection: connection::Connection,
    ) -> Result<Self, Box<dyn Error>> {
        let mut weather = forecast::subscribe();
        let accepts = |adapter: &PhysicalDeviceProperties| {
            matches!(adapter.device_type, PhysicalDeviceType::DISCRETE_GPU | PhysicalDeviceType::INTEGRATED_GPU)
        };
        let (mut gpu, surface) = Renderer::new_with_adapter_filter_and_cache(window, size, accepts, cache)
            .map_err(|error| format!("Could not start the Lares hardware Vulkan renderer: {error}"))?;
        let mut app =
            App::new(Scene::new(&model::rooms(), utc_now()), Vec2::from_array(size.map(|pixels| pixels as f32)));
        // Use data that arrived during GPU setup in the first visible frame.
        app.scene.sync_home(&connection.home.borrow_and_update());
        app.scene.sync_history(&connection.history.borrow_and_update());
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
            airflow_phase: Vec3::ZERO,
            last_rendered: None,
            #[cfg(target_os = "android")]
            setup_frame: None,
            last_frame: now,
        })
    }

    #[cfg(target_os = "android")]
    pub const fn connection(&mut self) -> &mut connection::Connection {
        &mut self.connection
    }

    #[cfg(target_os = "android")]
    pub fn ready(&mut self) -> Result<bool, RenderError> {
        self.gpu.pipelines_ready()
    }

    #[cfg(target_os = "android")]
    pub fn ready_to_draw(&mut self) -> bool {
        if !self.wait().is_zero() {
            return false;
        }
        if self.gpu.frame_pending() {
            // Keep polling touch without queuing another frame behind unfinished lighting work.
            self.next_frame = Instant::now() + Duration::from_millis(4);
            return false;
        }
        true
    }

    #[cfg(target_os = "android")]
    pub fn draw_setup(
        &mut self,
        size: [u32; 2],
        setup: Option<&super::platform::ServerSetup>,
    ) -> Result<(), RenderError> {
        let stamp = (setup.map_or(0, |setup| setup.revision + 1), size);
        self.next_frame = Instant::now() + Duration::from_millis(100);
        if self.setup_frame == Some(stamp) {
            return Ok(());
        }
        let viewport = Vec2::from_array(size.map(|pixels| pixels as f32));
        self.gpu.resize(self.surface, size);
        let globals = Globals {
            camera: self.app.view,
            sun: self.app.scene.sun,
            weather: WeatherCondition::default(),
            weather_time: 0.0,
        };
        self.gpu.render(|render| {
            render.surface("Server setup", self.surface, viewport, globals, |mut frame| {
                if let Some(setup) = setup {
                    setup.draw(&mut frame, viewport);
                } else {
                    use crate::render::overlay::{draw_text, fit_line};
                    draw_text(
                        &mut frame,
                        fit_line("Opening floor plan…", 32.0, 680.0, viewport.x * 0.85).centered(viewport * 0.5),
                        Vec4::splat(0.94),
                    );
                }
            });
        })?;
        self.last_rendered = None;
        self.setup_frame = Some(stamp);
        Ok(())
    }

    /// Returns whether the frame finished without a GPU recovery.
    pub fn draw<W: Window + Clone>(
        &mut self,
        window: &W,
        size: [u32; 2],
        prepare: impl FnOnce(),
    ) -> Result<bool, Box<dyn Error>> {
        #[cfg(target_os = "android")]
        {
            self.setup_frame = None;
        }
        let started = Instant::now();
        let elapsed = started.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = started;
        self.send_commands();
        let app = &mut self.app;
        app.resize(Vec2::from_array(size.map(|pixels| pixels as f32)));
        consume(&mut self.connection.tracks, |tracks| app.presence.ingest(tracks));
        // Anything that fades or glides needs another frame even if this one matches the last.
        let mut changed = app.scene.advance_lights(elapsed);
        changed |= consume(&mut self.connection.home, |snapshot| app.scene.sync_home(snapshot));
        changed |= consume(&mut self.connection.history, |history| app.scene.sync_history(history));
        changed |= consume(&mut self.connection.calibration, |status| app.calibration.status(status.clone()));
        changed |= consume(&mut self.weather, |forecast| app.scene.forecast.clone_from(forecast));
        changed |= app.presence.advance();
        app.scene.update_time(utc_now());
        app.advance(started, elapsed);

        let camera = app.view;
        let step = elapsed.min(0.1);
        let fade_step = step / 0.42;
        let air_step = Vec4::splat(fade_step);
        let sweep = f32::from(u8::from(app.scene.home.tower_oscillation() == Some(true)));
        app.overlays.tower_sweep += (sweep - app.overlays.tower_sweep).clamp(-fade_step, fade_step);
        let airflow = &mut app.overlays.airflow;
        *airflow += (app.scene.airflow() - *airflow).clamp(-air_step, air_step);
        self.airflow_phase = (self.airflow_phase + (airflow.yzw() * 16.0 + 7.0) * step) % (TAU * 100.0);

        let weather = app.scene.forecast.as_ref().map(|forecast| forecast.current).unwrap_or_default();
        let animated = weather != WeatherCondition::default()
            || *airflow != Vec4::ZERO
            || app.overlays.tower_sweep > 0.0
            || app.scene.lit_bulbs().next().is_some();
        let tick = Duration::from_millis(ANIMATION_TICK_MS);
        let animation_tick =
            if animated { (started - self.animation_started).as_millis() as u64 / ANIMATION_TICK_MS } else { 0 };

        let globals = Globals { camera, sun: app.scene.sun, weather, weather_time: 0.0 };
        let stamp = (globals, app.overlays, [
            app.scene.geometry_revision,
            app.scene.lighting_revision,
            app.calibration.revision,
        ]);
        changed |= self.last_rendered.as_ref().is_none_or(|(last, _)| *last != stamp);
        let next_frame = if changed {
            started + Duration::from_millis(INTERACTION_TICK_MS)
        } else if animated {
            self.animation_started + Duration::from_millis((animation_tick + 1) * ANIMATION_TICK_MS)
        } else {
            started + Duration::from_millis(100)
        };
        self.next_frame = app.slider_deadline().map_or(next_frame, |deadline| next_frame.min(deadline));
        if !changed && self.last_rendered.as_ref().is_some_and(|(_, tick)| *tick == animation_tick) {
            return Ok(true);
        }
        self.gpu.resize(self.surface, size);
        prepare();
        let globals = Globals { weather_time: animation_tick as f32 * tick.as_secs_f32(), ..globals };
        let overlays = Overlays { airflow_phase: self.airflow_phase, ..app.overlays };
        match self.view.record(
            &mut self.gpu,
            globals,
            &app.scene,
            &overlays,
            &app.presence.ghosts,
            self.surface,
            &app.calibration,
        ) {
            Ok(()) => {
                self.last_rendered = Some((stamp, animation_tick));
                return Ok(true);
            }
            Err(RenderError::SurfaceLost) => {
                self.gpu.remove_surface(self.surface);
                self.surface = self.gpu.add_surface(window.clone(), size)?;
            }
            Err(RenderError::Gpu(_) | RenderError::DeviceLost(_)) => {
                self.gpu.recover()?;
                self.view.invalidate();
            }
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
