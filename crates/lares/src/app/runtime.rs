//! The scene and its paced GPU render loop.
use super::{App, camera::Camera};
use crate::{
    home,
    presence::{self, Track},
    render::{Renderer, Scene, SunSettings, View, sun::utc_now},
};
use isthmus::{RenderError, SurfaceHandle, Window, glam::Vec2};
use std::{
    error::Error,
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub(super) struct Runtime {
    pub app: App,
    pub next_frame: Instant,
    gpu: Renderer,
    surface: SurfaceHandle,
    view: View,
    size: [u32; 2],
    presence: watch::Receiver<Vec<Track>>,
    /// What the last frame showed: the camera, scene revisions and the window size.
    last_rendered: Option<(Camera, (u64, u64), [u32; 2])>,
    last_frame: Instant,
}

impl Runtime {
    pub(super) fn new(window: impl Window, size: [u32; 2]) -> Result<Self, Box<dyn Error>> {
        let (mut gpu, surface) = Renderer::new(window, size)?;
        let app = App::from_scene(Scene::new_at(&home::rooms(), utc_now(), SunSettings::default()));
        let view = View::new(&mut gpu, &app.scene);
        let now = Instant::now();
        Ok(Self {
            app,
            next_frame: now,
            gpu,
            surface,
            view,
            size,
            presence: presence::subscribe(),
            last_rendered: None,
            last_frame: now,
        })
    }

    /// Returns whether the frame finished without a GPU recovery.
    pub(super) fn draw<W: Window + Clone>(&mut self, window: &W, size: [u32; 2]) -> Result<bool, Box<dyn Error>> {
        let started = Instant::now();
        let elapsed = started.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = started;
        if self.presence.has_changed()? {
            self.app.presence.ingest(&self.presence.borrow_and_update());
        }
        let presence_moving = self.app.presence.advance();
        self.app.advance_motion(elapsed);
        self.app.scene.update_time(utc_now());
        if size != self.size {
            self.gpu.resize(self.surface, size);
            self.size = size;
        }
        let stamp = (self.app.camera, (self.app.scene.geometry_revision, self.app.scene.lighting_revision), size);
        // Poll presence triggers and the clock between frames while the scene is idle.
        if self.last_rendered == Some(stamp) && !presence_moving {
            self.next_frame = started + Duration::from_millis(100);
            return Ok(true);
        }
        let viewport = Vec2::from_array(size.map(|value| value as f32));
        let globals = self.app.globals(viewport);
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
