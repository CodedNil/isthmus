//! Dynamic-rendering pipelines with shared descriptor heap mappings.
use super::{
    error::RenderError,
    heap::Layout,
    images::{DEPTH_FORMAT, TextureFormat},
    setup::Device,
};
use crate::{Blend, Program, program::ShaderEntry};
use ash::{
    util::read_spv,
    vk::{self, TaggedStructure as _},
};
use std::{
    cmp::Reverse,
    env,
    ffi::CStr,
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    process,
    rc::Rc,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Instant,
};

pub struct Pipelines {
    device: Rc<Device>,
    pub shaders: Vec<vk::Pipeline>,
    pending: Option<Pending>,
}

const LARGE_SHADER_BYTES: usize = 128 * 1024;

type Compiled = (usize, &'static str, Result<vk::Pipeline, RenderError>);

struct Pending {
    worker: thread::JoinHandle<Vec<Compiled>>,
    cache: vk::PipelineCache,
    path: Option<PathBuf>,
    initial: Vec<u8>,
}

impl Pipelines {
    pub fn new<P: Program>(
        device: &Rc<Device>,
        format: TextureFormat,
        pipeline_cache: Option<&Path>,
    ) -> Result<Self, RenderError> {
        let mut pipelines = Self { device: Rc::clone(device), shaders: Vec::new(), pending: None };
        let mappings = device.heap.as_ref().map(|(_, properties)| Layout::new(properties).mappings());
        let layout = device.classic.as_ref().map_or(vk::PipelineLayout::null(), |classic| classic.layout);
        // A cache kept on disk, where `ISTHMUS_PIPELINE_CACHE` names it, so drivers compile each shader once.
        let configured = env::var_os("ISTHMUS_PIPELINE_CACHE").map(PathBuf::from);
        let path = pipeline_cache.or(configured.as_deref());
        let initial = path.and_then(|path| fs::read(path).ok()).unwrap_or_default();
        // SAFETY: the device is live; drivers validate the initial data and ignore data they cannot use.
        let cache = unsafe {
            device.raw.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default().initial_data(&initial), None)
        }?;
        let started = Instant::now();
        // Bound driver compilation work and start with the largest shader modules.
        let shared = Shared { device: &device.raw, mappings: mappings.as_ref().map(|m| &m[..]) };
        let statistics = device.statistics.is_some();
        let mut jobs: Vec<_> = P::SHADERS.iter().enumerate().collect();
        jobs.sort_unstable_by_key(|(_, entry)| Reverse(entry.code[1].len()));
        // Compile small presentation shaders first so apps can draw while large shaders build.
        // On Android even small shader compilations must yield to activity callbacks.
        let first_small = if cfg!(target_os = "android") {
            jobs.len()
        } else {
            jobs.iter().take_while(|(_, entry)| entry.code[1].len() > LARGE_SHADER_BYTES).count()
        };
        let (deferred, jobs) = jobs.split_at(first_small);
        let parallelism = if cfg!(target_os = "android") { 1 } else { 4 };
        let count = thread::available_parallelism().map_or(1, usize::from).min(parallelism).min(jobs.len());
        let next = AtomicUsize::new(0);
        let compiled: Vec<_> = P::SHADERS.iter().map(|_| OnceLock::new()).collect();
        thread::scope(|scope| {
            let mut workers = Vec::with_capacity(count);
            for _ in 0..count {
                workers.push(scope.spawn(|| {
                    while let Some(&(index, entry)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let began = Instant::now();
                        let result = shared.compile(cache, format, layout, entry, statistics);
                        tracing::debug!(shader = entry.name, elapsed = ?began.elapsed(), "pipeline compiled");
                        compiled[index].set(result).expect("each pipeline job is claimed once");
                    }
                }));
            }
            for worker in workers {
                // A job that panicked leaves an empty slot, handled below with the other errors.
                drop(worker.join());
            }
        });
        let mut failure = None;
        for (index, (entry, result)) in P::SHADERS.iter().zip(compiled).enumerate() {
            if result.get().is_none() && deferred.iter().any(|(pending, _)| *pending == index) {
                pipelines.shaders.push(vk::Pipeline::null());
                continue;
            }
            match result
                .into_inner()
                .unwrap_or_else(|| Err(RenderError::Gpu("pipeline compilation panicked".to_owned())))
            {
                Ok(pipeline) => {
                    report(device, pipeline, entry.name);
                    pipelines.shaders.push(pipeline);
                }
                Err(error) => failure = failure.or(Some(error)),
            }
        }
        if let Some(error) = failure {
            // SAFETY: no pipeline creation is using the cache any more; built pipelines are dropped with `pipelines`.
            unsafe {
                device.raw.destroy_pipeline_cache(cache, None);
            }
            return Err(error);
        }
        tracing::info!("{} pipelines ready in {:?}", jobs.len(), started.elapsed());
        if deferred.is_empty() {
            save_cache(&device.raw, cache, path, &initial);
        } else {
            let raw = device.raw.clone();
            let properties = device.heap.as_ref().map(|(_, properties)| *properties);
            let deferred = deferred.to_vec();
            let worker = thread::spawn(move || {
                let mappings = properties.as_ref().map(|properties| Layout::new(properties).mappings());
                let shared = Shared { device: &raw, mappings: mappings.as_ref().map(|m| &m[..]) };
                let compile_jobs = |jobs: &[(usize, &'static ShaderEntry)]| -> Vec<Compiled> {
                    jobs.iter()
                        .map(|&(index, entry)| {
                            let began = Instant::now();
                            let result = shared.compile(cache, format, layout, entry, statistics);
                            if entry.code[1].len() > LARGE_SHADER_BYTES {
                                tracing::info!(shader = entry.name, elapsed = ?began.elapsed(), "large pipeline ready");
                            }
                            (index, entry.name, result)
                        })
                        .collect()
                };
                // Overlap the largest pipeline with the rest on desktops. Phone
                // drivers handle a single large compilation at a time.
                if parallelism > 1 && deferred.len() > 1 {
                    thread::scope(|scope| {
                        let (largest, others) = deferred.split_at(1);
                        let first = scope.spawn(|| compile_jobs(largest));
                        let mut compiled = compile_jobs(others);
                        compiled.extend(first.join().expect("pipeline worker finished"));
                        compiled
                    })
                } else {
                    compile_jobs(&deferred)
                }
            });
            pipelines.pending = Some(Pending { worker, cache, path: path.map(Path::to_owned), initial });
        }
        Ok(pipelines)
    }

    pub fn ready(&mut self) -> Result<bool, RenderError> {
        if self.pending.as_ref().is_some_and(|pending| !pending.worker.is_finished()) {
            return Ok(false);
        }
        self.finish()?;
        Ok(true)
    }

    pub fn finish(&mut self) -> Result<(), RenderError> {
        let Some(Pending { worker, cache, path, initial }) = self.pending.take() else { return Ok(()) };
        let results = worker.join();
        save_cache(&self.device.raw, cache, path.as_deref(), &initial);
        let mut failure = None;
        for (index, name, result) in
            results.map_err(|_panic| RenderError::Gpu("pipeline compilation panicked".into()))?
        {
            match result {
                Ok(pipeline) => {
                    report(&self.device, pipeline, name);
                    self.shaders[index] = pipeline;
                }
                Err(error) => failure = failure.or(Some(error)),
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

impl Drop for Pipelines {
    fn drop(&mut self) {
        // The worker holds a Vulkan handle, so it must finish before the owning device is dropped.
        drop(self.finish());
        for &shader in &self.shaders {
            // SAFETY: Gpu waits for pending commands before dropping its pipelines.
            unsafe {
                self.device.raw.destroy_pipeline(shader, None);
            }
        }
    }
}

fn save_cache(device: &ash::Device, cache: vk::PipelineCache, path: Option<&Path>, initial: &[u8]) {
    if let Some(path) = path
        // SAFETY: no pipeline is being created with the cache after the worker has joined.
        && let Ok(data) = unsafe { device.get_pipeline_cache_data(cache) }
        && data != initial
    {
        let temp = path.with_extension(format!("{}.tmp", process::id()));
        if let Err(error) = fs::write(&temp, data).and_then(|()| fs::rename(&temp, path)) {
            tracing::warn!(%error, "could not save the pipeline cache");
        }
    }
    // SAFETY: every pipeline creation using the cache has completed.
    unsafe {
        device.destroy_pipeline_cache(cache, None);
    }
}

fn compile(
    device: &ash::Device,
    cache: vk::PipelineCache,
    surface_format: TextureFormat,
    mappings: Option<&[vk::DescriptorSetAndBindingMappingEXT<'_>]>,
    layout: vk::PipelineLayout,
    entry: &ShaderEntry,
    statistics: bool,
) -> Result<vk::Pipeline, RenderError> {
    let [vertex_name, fragment_name] = entry
        .entries
        .map(|name| CStr::from_bytes_with_nul(name.as_bytes()).map_err(|error| RenderError::Gpu(error.to_string())));
    let [vertex_code, fragment_code] =
        entry.code.map(|code| read_spv(&mut Cursor::new(code)).map_err(|error| RenderError::Gpu(error.to_string())));
    let (vertex_code, mut fragment_code) = (vertex_code?, fragment_code?);
    let large_android_shader = cfg!(target_os = "android") && entry.code[1].len() > LARGE_SHADER_BYTES;
    if large_android_shader {
        keep_shader_loops(&mut fragment_code);
    }
    let mut vertex_module = vk::ShaderModuleCreateInfo::default().code(&vertex_code);
    let mut fragment_module = vk::ShaderModuleCreateInfo::default().code(&fragment_code);
    let mut vertex_mapping =
        vk::ShaderDescriptorSetAndBindingMappingInfoEXT::default().mappings(mappings.unwrap_or(&[]));
    let mut fragment_mapping = vertex_mapping;
    let vertex_stage =
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).name(vertex_name?);
    let fragment_stage =
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).name(fragment_name?);
    // Descriptor sets need no mapping; heaps map the shader's sets and bindings onto the heap.
    let heaps = mappings.is_some();
    extend!(vertex_stage, true => vertex_module, heaps => vertex_mapping);
    extend!(fragment_stage, true => fragment_module, heaps => fragment_mapping);
    let stages = [vertex_stage, fragment_stage];
    let vertex = vk::PipelineVertexInputStateCreateInfo::default();
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let raster =
        vk::PipelineRasterizationStateCreateInfo::default().polygon_mode(vk::PolygonMode::FILL).line_width(1.0);
    let samples = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let blends = [blend(entry.blend)];
    let blending = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let formats = [entry.format.unwrap_or(surface_format).raw()];
    let depth = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(entry.depth)
        .depth_write_enable(entry.depth)
        .depth_compare_op(vk::CompareOp::LESS);
    let mut rendering = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(&formats)
        .depth_attachment_format(if entry.depth { DEPTH_FORMAT } else { vk::Format::UNDEFINED });
    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&raster)
        .multisample_state(&samples)
        .color_blend_state(&blending)
        .depth_stencil_state(&depth)
        .dynamic_state(&dynamic)
        .layout(layout);
    let mut flags =
        if statistics { vk::PipelineCreateFlags::CAPTURE_STATISTICS_KHR } else { vk::PipelineCreateFlags::empty() };
    if large_android_shader {
        flags |= vk::PipelineCreateFlags::DISABLE_OPTIMIZATION;
    }
    // The extended flags replace the plain flags when using descriptor heaps.
    let mut heap_flags = vk::PipelineCreateFlags2CreateInfo::default().flags(
        vk::PipelineCreateFlags2::DESCRIPTOR_HEAP_EXT | vk::PipelineCreateFlags2::from_raw(u64::from(flags.as_raw())),
    );
    let info = info.flags(flags);
    extend!(info, true => rendering, heaps => heap_flags);
    // SAFETY: all referenced state is live and the layout matches the shader ABI.
    match unsafe { device.create_graphics_pipelines(cache, &[info], None) } {
        Ok(pipelines) => Ok(pipelines[0]),
        Err((pipelines, error)) => {
            for pipeline in pipelines {
                // SAFETY: any returned pipelines are unused.
                unsafe {
                    device.destroy_pipeline(pipeline, None);
                }
            }
            Err(RenderError::Gpu(format!("pipeline {:?}: {error}", entry.name)))
        }
    }
}

/// Preserve the structure of large fragment shaders on mobile compilers.
fn keep_shader_loops(words: &mut [u32]) {
    const OP_LOOP_MERGE: u32 = 246;
    const DONT_UNROLL: u32 = 2;
    let mut index = 5;
    while let Some(&instruction) = words.get(index) {
        let length = (instruction >> 16) as usize;
        if length == 0 || length > words.len() - index {
            break;
        }
        if instruction & 0xffff == OP_LOOP_MERGE && length >= 4 && words[index + 3] == 0 {
            words[index + 3] = DONT_UNROLL;
        }
        index += length;
    }
}

fn blend(mode: Blend) -> vk::PipelineColorBlendAttachmentState {
    let state = vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA);
    let (color, alpha) = match mode {
        Blend::Replace | Blend::Raw => return state,
        Blend::Accumulate => (vk::BlendFactor::ONE, vk::BlendFactor::ONE),
        Blend::Add => (vk::BlendFactor::ONE, vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
        Blend::Over => (vk::BlendFactor::ONE_MINUS_SRC_ALPHA, vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
    };
    state
        .blend_enable(true)
        .src_color_blend_factor(vk::BlendFactor::ONE)
        .dst_color_blend_factor(color)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(alpha)
        .alpha_blend_op(vk::BlendOp::ADD)
}

/// Logs a pipeline's compiled statistics, such as registers per thread, when statistics were requested.
fn report(device: &Device, pipeline: vk::Pipeline, name: &str) {
    let Some(statistics) = &device.statistics else { return };
    let info = vk::PipelineInfoKHR::default().pipeline(pipeline);
    // SAFETY: This pipeline was created on this device with statistics capture enabled.
    let Ok(count) = (unsafe { statistics.get_pipeline_executable_properties_len(&info) }) else { return };
    let mut executables = vec![vk::PipelineExecutablePropertiesKHR::default(); count];
    // SAFETY: the output holds exactly the reported number of executables.
    if unsafe { statistics.get_pipeline_executable_properties(&info, &mut executables) }.is_err() {
        return;
    }
    for (index, executable) in executables.iter().enumerate() {
        let info = vk::PipelineExecutableInfoKHR::default().pipeline(pipeline).executable_index(index as u32);
        // SAFETY: the executable index comes from the pipeline's own executable list.
        let Ok(count) = (unsafe { statistics.get_pipeline_executable_statistics_len(&info) }) else { continue };
        let mut values = vec![vk::PipelineExecutableStatisticKHR::default(); count];
        // SAFETY: the output holds exactly the reported number of statistics.
        if unsafe { statistics.get_pipeline_executable_statistics(&info, &mut values) }.is_err() {
            continue;
        }
        let stage = executable.name_as_c_str().ok().and_then(|n| n.to_str().ok()).unwrap_or("").to_owned();
        let summary: Vec<String> = values
            .iter()
            .map(|value| {
                let label = value.name_as_c_str().ok().and_then(|n| n.to_str().ok()).unwrap_or("");

                let number = {
                    match value.format {
                        // SAFETY: the format field says which union member is valid.
                        vk::PipelineExecutableStatisticFormatKHR::BOOL32 => u64::from(unsafe { value.value.b32 }),
                        // SAFETY: as above.
                        vk::PipelineExecutableStatisticFormatKHR::INT64 => (unsafe { value.value.i64 }) as u64,
                        // SAFETY: as above.
                        vk::PipelineExecutableStatisticFormatKHR::UINT64 => unsafe { value.value.u64 },
                        // SAFETY: as above.
                        _ => (unsafe { value.value.f64 }) as u64,
                    }
                };
                format!("{label}={number}")
            })
            .collect();
        tracing::info!(target: "isthmus::pipelines", shader = name, stage, "{}", summary.join(", "));
    }
}

/// Device and descriptor mappings shared by pipeline workers.
struct Shared<'device> {
    device: &'device ash::Device,
    mappings: Option<&'device [vk::DescriptorSetAndBindingMappingEXT<'device>]>,
}

impl Shared<'_> {
    fn compile(
        &self,
        cache: vk::PipelineCache,
        format: TextureFormat,
        layout: vk::PipelineLayout,
        entry: &ShaderEntry,
        statistics: bool,
    ) -> Result<vk::Pipeline, RenderError> {
        compile(self.device, cache, format, self.mappings, layout, entry, statistics)
    }
}

// SAFETY: Vulkan synchronizes pipeline creation, and scoped workers only read live mappings.
unsafe impl Sync for Shared<'_> {}
