use super::{
    error::{RenderError, SetupError},
    gpu::Gpu,
    images::TextureFormat,
    setup::{Device, Vulkan, Window},
    surface::{SurfaceTarget, Target, WindowTarget, surface_format},
};
use crate::{Frame, Image, Program, ShaderData, ShaderFrame, SurfaceHandle, glam::Vec2};
use ash::vk::PhysicalDeviceProperties;
use core::marker::PhantomData;
use slotmap::SlotMap;
use smallvec::SmallVec;
use std::{
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

/// CPU time to build and upload a frame beyond which it is logged. Presenting is excluded because it waits for vsync.
const SLOW_FRAME: Duration = Duration::from_millis(8);

/// Settings for opening the first window of a renderer.
#[derive(Clone, Default)]
pub struct RendererOptions {
    accepts: Option<fn(&PhysicalDeviceProperties) -> bool>,
    pipeline_cache: Option<PathBuf>,
}

impl RendererOptions {
    /// Limits adapter selection to devices accepted by the program.
    pub fn adapter_filter(mut self, accepts: fn(&PhysicalDeviceProperties) -> bool) -> Self {
        self.accepts = Some(accepts);
        self
    }

    /// Sets an application-specific pipeline cache, or leaves it to Isthmus's environment defaults.
    pub fn pipeline_cache_path(mut self, path: Option<PathBuf>) -> Self {
        self.pipeline_cache = path;
        self
    }

    /// Opens the first presentation window and selects which device will drive it.
    pub fn open<P: Program>(
        self,
        window: impl Window,
        size: [u32; 2],
    ) -> Result<(Renderer<P>, SurfaceHandle), SetupError> {
        Renderer::for_window(window, size, self)
    }

    fn adapter(&self) -> fn(&PhysicalDeviceProperties) -> bool {
        self.accepts.unwrap_or(|_| true)
    }
}

/// GPU resources and presentation surfaces for one shader program.
pub struct Renderer<P: Program> {
    surfaces: SlotMap<SurfaceHandle, SurfaceTarget>,
    pub(super) gpu: Gpu,
    program: PhantomData<P>,
    options: RendererOptions,
    started: Instant,
    last_frame: f64,
    order: SmallVec<[SurfaceHandle; 4]>,
}

/// Records surfaces that will be submitted together in one frame.
pub struct Render<'renderer, P: Program> {
    pub(super) renderer: &'renderer mut Renderer<P>,
    /// Seconds elapsed since renderer creation.
    pub time: f32,
    /// Seconds since the previous frame, capped at 0.1.
    pub delta_time: f32,
}
impl<P: Program> Render<'_, P> {
    /// Records a named render pass targeting a surface, once per batch in logical pixels.
    pub fn surface(
        &mut self,
        name: &'static str,
        surface: SurfaceHandle,
        screen_size: Vec2,
        globals: P::Globals,
        draw: impl FnOnce(Frame<'_, P>),
    ) {
        if !screen_size.is_finite() || screen_size.min_element() <= 0.0 {
            return;
        }
        let renderer = &mut *self.renderer;
        let Some(target) = renderer.surfaces.get_mut(surface) else { return };
        assert!(!renderer.order.contains(&surface), "record each surface once per render batch");
        renderer.order.push(surface);
        target.paints.clear();
        target.name = name;
        let pixel_scale = screen_size / Vec2::from_array(target.size().map(|v| v as f32));
        let state = ShaderFrame::<P> { screen_size, time: self.time, pixel_scale, globals };
        target.frame = state.append(&mut renderer.gpu.arena.words);
        draw(Frame { state, delta_time: self.delta_time, gpu: &mut renderer.gpu, surface: target });
    }
}
impl<P: Program> Renderer<P> {
    /// Creates a renderer that owns its presentation target.
    pub fn new(window: impl Window, size: [u32; 2]) -> Result<(Self, SurfaceHandle), SetupError> {
        RendererOptions::default().open(window, size)
    }

    /// Selects the highest-ranked presentation adapter accepted by the program.
    #[deprecated(note = "use RendererOptions::adapter_filter(...).open(...)")]
    pub fn new_with_adapter_filter(
        window: impl Window,
        size: [u32; 2],
        accepts: fn(&PhysicalDeviceProperties) -> bool,
    ) -> Result<(Self, SurfaceHandle), SetupError> {
        RendererOptions::default().adapter_filter(accepts).open(window, size)
    }

    /// Creates a renderer with an application-specific Vulkan pipeline cache.
    #[deprecated(note = "use RendererOptions::pipeline_cache_path(...).open(...)")]
    pub fn new_with_pipeline_cache(
        window: impl Window,
        size: [u32; 2],
        cache: PathBuf,
    ) -> Result<(Self, SurfaceHandle), SetupError> {
        RendererOptions::default().pipeline_cache_path(Some(cache)).open(window, size)
    }

    fn for_window(
        window: impl Window,
        size: [u32; 2],
        options: RendererOptions,
    ) -> Result<(Self, SurfaceHandle), SetupError> {
        let vulkan = Vulkan::new(Some(&window))?;
        let surface = vulkan.create_surface(window)?;
        let device = Device::new(Rc::clone(&surface.vulkan), Some(surface.raw), P::max_images(), options.adapter())?;
        let (format, native_format) = surface_format(&device, &surface, None)?;
        let gpu = Gpu::new::<P>(device, format, options.pipeline_cache.as_deref())?;
        let mut renderer = Self::with_gpu(gpu, options);
        let handle = renderer.insert(Target::Window(WindowTarget::new(surface, size, native_format)));
        Ok((renderer, handle))
    }

    fn with_gpu(gpu: Gpu, options: RendererOptions) -> Self {
        Self {
            surfaces: SlotMap::with_key(),
            gpu,
            program: PhantomData,
            options,
            started: Instant::now(),
            last_frame: 0.0,
            order: SmallVec::new(),
        }
    }

    /// Records and presents one frame.
    pub fn render(&mut self, draw: impl FnOnce(&mut Render<'_, P>)) -> Result<(), RenderError> {
        if let Some(error) = &self.gpu.error {
            return Err(error.clone());
        }
        self.gpu.begin_frame();
        self.order.clear();
        let elapsed = self.started.elapsed().as_secs_f64();
        let delta = (elapsed - self.last_frame).min(0.1) as f32;
        self.last_frame = elapsed;
        let started = Instant::now();
        draw(&mut Render { renderer: self, time: elapsed as f32, delta_time: delta });
        let built = started.elapsed();
        if built > SLOW_FRAME {
            tracing::debug!(?built, words = self.gpu.arena.words.len(), "Slow frame recording");
        }
        let result = self.gpu.submit::<P>(&mut self.surfaces, &self.order);
        if let Err(error @ (RenderError::Gpu(_) | RenderError::DeviceLost(_))) = &result {
            self.gpu.device.report_fault(error);
            self.gpu.error = Some(error.clone());
        }
        result
    }

    /// Recreates the device and keeps offscreen image identities and surface handles.
    pub fn recover(&mut self) -> Result<(), SetupError> {
        let surface = self.surfaces.values().find_map(|target| match &target.target {
            Target::Window(window) => Some(window.surface.raw),
            Target::Image(_) => None,
        });
        let device = Device::new(Rc::clone(&self.gpu.device.vulkan), surface, P::max_images(), self.options.adapter())?;
        let mut gpu = Gpu::new::<P>(device, self.gpu.format, self.options.pipeline_cache.as_deref())?;
        self.gpu.resident.borrow_mut().invalidate();
        gpu.resident = Rc::clone(&self.gpu.resident);
        let mut formats = SmallVec::<[_; 4]>::new();
        for (handle, target) in &self.surfaces {
            match &target.target {
                Target::Window(window) => {
                    let (_, format) = surface_format(&gpu.device, &window.surface, Some(gpu.format))?;
                    formats.push((handle, format));
                }
                Target::Image(image) => gpu.images.register(image, self.gpu.images.target_format(image)),
            }
        }
        for (handle, format) in formats {
            if let Target::Window(window) = &mut self.surfaces[handle].target {
                window.reset(format);
            }
        }
        self.gpu = gpu;
        Ok(())
    }

    /// Creates a renderer without a window for offscreen rendering and GPU tests.
    pub fn headless(format: TextureFormat) -> Result<Self, SetupError> {
        let options = RendererOptions::default();
        let device = Device::new(Vulkan::new(None)?, None, P::max_images(), options.adapter())?;
        Ok(Self::with_gpu(Gpu::new::<P>(device, format, None)?, options))
    }

    /// Describes the selected Vulkan device.
    pub fn adapter_info(&self) -> &PhysicalDeviceProperties {
        &self.gpu.device.properties
    }

    pub fn device_name(&self) -> &str {
        self.gpu.device.properties.device_name_as_c_str().ok().and_then(|name| name.to_str().ok()).unwrap_or("Vulkan")
    }

    /// Waits for the most recently submitted frame.
    pub fn wait(&self, timeout: Duration) -> Result<(), RenderError> {
        self.gpu.wait(timeout)
    }

    /// Keeps `data` on the GPU. Slices of the result sent to draws reference it instead of being copied each frame.
    pub fn resident<T: ShaderData>(&mut self, data: Vec<T>) -> super::Resident<T> {
        super::Resident::new(&self.gpu.resident, data)
    }

    /// Copies a rendered offscreen image back to the host, waiting for the GPU. Pixels are in the image's format.
    pub fn read_image(&mut self, image: &Image) -> Result<Vec<u8>, RenderError> {
        let memory = Rc::clone(&self.gpu.memory);
        self.gpu.images.read(&memory, image)
    }

    /// Adds a persistent offscreen target, allocated on its first use.
    pub fn add_image(&mut self, size: [u32; 2]) -> (SurfaceHandle, Image) {
        self.add_image_format(size, self.gpu.format)
    }

    /// Adds another recording target sharing the same offscreen image.
    pub fn alias_image(&mut self, source: SurfaceHandle) -> Option<SurfaceHandle> {
        let Target::Image(image) = &self.surfaces.get(source)?.target else { return None };
        Some(self.insert(Target::Image(image.clone())))
    }

    /// Adds a persistent offscreen target with an explicit filterable color format.
    pub fn add_image_format(&mut self, size: [u32; 2], format: TextureFormat) -> (SurfaceHandle, Image) {
        let image = Image { size, pixels: [].into(), format };
        self.gpu.images.register(&image, format);
        let handle = self.insert(Target::Image(image.clone()));
        (handle, image)
    }

    /// Creates the renderer on the first configured window, attaches a new window to an existing
    /// renderer, or resizes an existing attachment. `window` is only evaluated if an attachment is needed.
    ///
    /// Keep each handle with its owning renderer; clear a handle when removing its window.
    pub fn configure_window<W: Window>(
        renderer: &mut Option<Self>,
        handle: &mut Option<SurfaceHandle>,
        size: [u32; 2],
        window: impl FnOnce() -> W,
    ) -> Result<SurfaceHandle, SetupError> {
        let attached = if let Some(renderer) = renderer {
            if let Some(attached) = *handle
                && let Some(target) = renderer.window_target(attached)
            {
                target.resize(size);
                return Ok(attached);
            }
            renderer.add_surface(window(), size)?
        } else {
            let (opened, attached) = Self::new(window(), size)?;
            *renderer = Some(opened);
            attached
        };
        *handle = Some(attached);
        Ok(attached)
    }

    /// Releases a lost presentation surface before re-attaching its native window.
    ///
    /// If reattachment fails, the old surface has already been released and the handle is stale.
    pub fn replace_window(
        &mut self,
        handle: &mut SurfaceHandle,
        window: impl Window,
        size: [u32; 2],
    ) -> Result<(), SetupError> {
        if self.window_target(*handle).is_none() {
            return Err(SetupError::UnsupportedSurface);
        }
        self.remove_surface(*handle);
        *handle = self.add_surface(window, size)?;
        Ok(())
    }

    pub fn resize(&mut self, surface: SurfaceHandle, size: [u32; 2]) {
        if let Some(window) = self.window_target(surface) {
            window.resize(size);
        }
    }

    fn window_target(&mut self, surface: SurfaceHandle) -> Option<&mut WindowTarget> {
        let Target::Window(window) = &mut self.surfaces.get_mut(surface)?.target else { return None };
        Some(window)
    }

    fn insert(&mut self, target: Target) -> SurfaceHandle {
        self.surfaces.insert(SurfaceTarget::new(target))
    }

    pub fn add_surface(&mut self, window: impl Window, size: [u32; 2]) -> Result<SurfaceHandle, SetupError> {
        let surface = self.gpu.device.vulkan.create_surface(window)?;
        let (_, native_format) = surface_format(&self.gpu.device, &surface, Some(self.gpu.format))?;
        Ok(self.insert(Target::Window(WindowTarget::new(surface, size, native_format))))
    }

    pub fn remove_surface(&mut self, surface: SurfaceHandle) {
        self.surfaces.remove(surface);
    }
}
