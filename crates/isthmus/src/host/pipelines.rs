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
use std::{env, ffi::CStr, fs, io::Cursor, path::PathBuf, rc::Rc, thread, time::Instant};

pub struct Pipelines {
    device: Rc<Device>,
    pub shaders: Vec<vk::Pipeline>,
}

impl Pipelines {
    pub fn new<P: Program>(device: &Rc<Device>, format: TextureFormat) -> Result<Self, RenderError> {
        let mut pipelines = Self { device: Rc::clone(device), shaders: Vec::new() };
        let mappings = device.heap.as_ref().map(|(_, properties)| Layout::new(properties).mappings());
        let layout = device.classic.as_ref().map_or(vk::PipelineLayout::null(), |classic| classic.layout);
        // A cache kept on disk, where `ISTHMUS_PIPELINE_CACHE` names it, so drivers compile each shader once.
        let path = env::var_os("ISTHMUS_PIPELINE_CACHE").map(PathBuf::from);
        let initial = path.as_ref().and_then(|path| fs::read(path).ok()).unwrap_or_default();
        // SAFETY: the device is live; drivers validate the initial data and ignore data they cannot use.
        let cache = unsafe {
            device.raw.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default().initial_data(&initial), None)
        }?;
        let started = Instant::now();
        // Drivers compile pipelines independently, so each gets its own thread; the cache is internally synchronised.
        let shared = Shared { device: &device.raw, mappings: mappings.as_ref().map(|m| &m[..]) };
        let statistics = device.statistics.is_some();
        let compiled: Vec<Result<vk::Pipeline, RenderError>> = thread::scope(|scope| {
            let shared = &shared;
            // Every thread starts before any is joined.
            #[expect(clippy::needless_collect, reason = "joining while spawning would compile one at a time")]
            let workers: Vec<_> = P::SHADERS
                .iter()
                .map(|entry| {
                    scope.spawn(move || {
                        let (raw, mappings) = (shared.device, shared.mappings);
                        let began = Instant::now();
                        let result = compile(raw, cache, format, mappings, layout, entry, statistics);
                        tracing::debug!(shader = entry.name, elapsed = ?began.elapsed(), "pipeline compiled");
                        result
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| {
                    worker.join().unwrap_or_else(|_| Err(RenderError::Gpu("pipeline compilation panicked".to_owned())))
                })
                .collect()
        });
        let mut failure = None;
        for (entry, result) in P::SHADERS.iter().zip(compiled) {
            match result {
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
        tracing::info!("{} pipelines in {:?}", P::SHADERS.len(), started.elapsed());
        if let Some(path) = path
            // SAFETY: the cache is live and no longer in use.
            && let Ok(data) = unsafe { device.raw.get_pipeline_cache_data(cache) }
            && data.len() != initial.len()
            && let Err(error) = fs::write(&path, data)
        {
            tracing::warn!(%error, "could not save the pipeline cache");
        }
        // SAFETY: every pipeline using the cache has been created.
        unsafe {
            device.raw.destroy_pipeline_cache(cache, None);
        }
        Ok(pipelines)
    }
}

impl Drop for Pipelines {
    fn drop(&mut self) {
        for &shader in &self.shaders {
            // SAFETY: Gpu waits for pending commands before dropping its pipelines.
            unsafe {
                self.device.raw.destroy_pipeline(shader, None);
            }
        }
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
    let (vertex_code, fragment_code) = (vertex_code?, fragment_code?);
    let mut vertex_module = vk::ShaderModuleCreateInfo::default().code(&vertex_code);
    let mut fragment_module = vk::ShaderModuleCreateInfo::default().code(&fragment_code);
    let mut vertex_mapping =
        vk::ShaderDescriptorSetAndBindingMappingInfoEXT::default().mappings(mappings.unwrap_or(&[]));
    let mut fragment_mapping = vertex_mapping;
    let vertex_stage =
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).name(vertex_name?);
    let fragment_stage =
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).name(fragment_name?);
    // SAFETY: pointers in each stage chain refer to structs that live through compilation.
    let vertex_stage = unsafe { vertex_stage.extend(&mut vertex_module) };
    // Descriptor sets need no mapping; heaps map the shader's sets and bindings onto the heap.
    let vertex_stage = if mappings.is_some() {
        // SAFETY: the mapping points into the live layout and starts an independent chain.
        unsafe { vertex_stage.extend(&mut vertex_mapping) }
    } else {
        vertex_stage
    };
    // SAFETY: the fragment module lives through compilation.
    let fragment_stage = unsafe { fragment_stage.extend(&mut fragment_module) };

    let fragment_stage = if mappings.is_some() {
        // SAFETY: the fragment stage has its own mapping referencing the live layout.
        unsafe { fragment_stage.extend(&mut fragment_mapping) }
    } else {
        fragment_stage
    };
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
    let mut flags = vk::PipelineCreateFlags2CreateInfo::default().flags(if statistics {
        vk::PipelineCreateFlags2::DESCRIPTOR_HEAP_EXT | vk::PipelineCreateFlags2::CAPTURE_STATISTICS_KHR
    } else {
        vk::PipelineCreateFlags2::DESCRIPTOR_HEAP_EXT
    });
    // SAFETY: both extension structs live through compilation and start with empty chains.
    let info = unsafe { info.extend(&mut rendering) };
    // Heaps say so in the extended flags; descriptor sets use the plain ones.
    let info = if mappings.is_some() {
        // SAFETY: the flags extend this graphics pipeline and remain live through compilation.
        unsafe { info.extend(&mut flags) }
    } else if statistics {
        info.flags(vk::PipelineCreateFlags::CAPTURE_STATISTICS_KHR)
    } else {
        info
    };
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

fn blend(mode: Blend) -> vk::PipelineColorBlendAttachmentState {
    let state = vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA);
    match mode {
        Blend::Replace | Blend::Raw => state,
        Blend::Accumulate => state
            .blend_enable(true)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE)
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE)
            .alpha_blend_op(vk::BlendOp::ADD),
        Blend::Add | Blend::Over => state
            .blend_enable(true)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(if mode == Blend::Add {
                vk::BlendFactor::ONE
            } else {
                vk::BlendFactor::ONE_MINUS_SRC_ALPHA
            })
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .alpha_blend_op(vk::BlendOp::ADD),
    }
}

/// Logs a pipeline's compiled statistics, such as registers per thread, when statistics were requested.
fn report(device: &Device, pipeline: vk::Pipeline, name: &str) {
    let Some(statistics) = &device.statistics else { return };
    let info = vk::PipelineInfoKHR::default().pipeline(pipeline);
    // SAFETY: the pipeline was created with statistics capture on this device.
    // SAFETY: the pipeline was created with statistics capture on this device.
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

/// The device and heap mappings every compiling thread reads. The mappings hold raw pointers, so Rust cannot see
/// that sharing them is sound.
struct Shared<'device> {
    device: &'device ash::Device,
    mappings: Option<&'device [vk::DescriptorSetAndBindingMappingEXT<'device>]>,
}

// SAFETY: the device may be used from any thread (Vulkan synchronises pipeline creation and pipeline caches
// internally), and the mappings are only read, while the scope that borrows them is alive.
unsafe impl Sync for Shared<'_> {}
