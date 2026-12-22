//! Validate real title stage pairs against the adapter's graphics compiler.
//! The offline checker and live draw path share exactly the same pipeline builder.
#[path = "mesh_cache.rs"]
pub(super) mod mesh_cache;
#[path = "native_draw.rs"]
mod native_draw;
use super::indexed_table;
use super::{VkContext, VkError, context::unsupported, ffi::*, formats, world::DrawProgram};
use morfin_shader::spirv::ShaderStage;
pub use native_draw::{
    DirectDraw, DrawReport, DrawViewport, FrameReport, HeapPlan, InputKind, MaterialHeaps,
    MeshDepth, ResourceInput, SampledImage, constants_and_buffers, mesh_material, mesh_resources,
};
use std::{mem::zeroed, ptr::null};

/// Captured pipeline state in Vulkan units. Stencil faces use VkStencilOpState
/// field order. The live command list supplies the per-draw reference.
#[derive(Clone)]
pub struct FixedState {
    pub wireframe: bool,
    pub conservative: bool,
    pub cull: u32,
    pub front: u32,
    pub clamp: bool,
    pub bias: [f32; 3],
    pub sample_mask: u32,
    pub alpha_coverage: bool,
    pub depth_test: bool,
    pub depth_write: bool,
    pub compare: u32,
    pub bounds: bool,
    pub stencil: bool,
    pub faces: [[u32; 7]; 2],
    pub attachments: Vec<VkPipelineColorBlendAttachmentState>,
}

impl FixedState {
    /// Only factors fully specified by the attachments and fragment outputs.
    /// Constant factors and secondary source factors require additional state.
    pub fn self_contained_blending(&self) -> bool {
        self.attachments.iter().all(|a| {
            a.blendEnable == 0
                || [
                    a.srcColorBlendFactor,
                    a.dstColorBlendFactor,
                    a.srcAlphaBlendFactor,
                    a.dstAlphaBlendFactor,
                ]
                .into_iter()
                .all(|v| matches!(v, 0..=9 | 14))
        })
    }
    pub fn dual_source(&self) -> bool {
        self.attachments.first().is_some_and(|a| {
            a.blendEnable != 0
                && [
                    a.srcColorBlendFactor,
                    a.dstColorBlendFactor,
                    a.srcAlphaBlendFactor,
                    a.dstAlphaBlendFactor,
                ]
                .into_iter()
                .any(|v| (15..=18).contains(&v))
        })
    }
}

pub struct Linker<'a> {
    ctx: &'a VkContext,
    sets: VkDescriptorSetLayout,
    layout: VkPipelineLayout,
    formats: formats::FormatSupport,
    features: VkPhysicalDeviceFeatures,
}

// VkPipelineRasterizationConservativeStateCreateInfoEXT. Use a static state
// here so linking does not depend on extendedDynamicState3.
#[repr(C)]
struct ConservativeRaster {
    kind: VkStructureType,
    next: *const std::ffi::c_void,
    flags: VkFlags,
    mode: u32,
    extra_overestimation: f32,
}

impl Drop for Linker<'_> {
    fn drop(&mut self) {
        // SAFETY: the layout is no longer used for recording. Cached pipelines
        // are bound only with identically defined layouts on this device.
        unsafe {
            let c = self.ctx;
            (c.dev.destroy_pipeline_layout)(c.device, self.layout, null());
            (c.dev.destroy_descriptor_set_layout)(c.device, self.sets, null());
        }
    }
}

// The offline linker and the live shader share a per-type slot count.
// Index zero is reserved for the cleared view.
pub const LIVE_SLOTS: u32 = morfin_shader::indexed_abi::COMPACT_IMAGES;

pub(super) fn create_layout(
    ctx: &VkContext,
    set: VkDescriptorSetLayout,
) -> Result<VkPipelineLayout, VkError> {
    let mut props: VkPhysicalDeviceProperties = unsafe { zeroed() };
    unsafe { (ctx.inst.fns.get_physical_device_properties)(ctx.physical, &mut props) };
    if (props.limitsAndSparse[4] as u32) < 256 {
        return Err(unsupported("256 bytes of draw constants"));
    }
    let push = VkPushConstantRange {
        stageFlags: VK_SHADER_STAGE_ALL,
        offset: 0,
        size: 256,
    };
    let info = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        setLayoutCount: 1,
        pSetLayouts: &set,
        pushConstantRangeCount: 1,
        pPushConstantRanges: &push,
        ..unsafe { zeroed() }
    };
    let mut layout = VK_NULL_HANDLE;
    VkError::check("vkCreatePipelineLayout(world)", unsafe {
        (ctx.dev.create_pipeline_layout)(ctx.device, &info, null(), &mut layout)
    })?;
    Ok(layout)
}

impl<'a> Linker<'a> {
    pub fn new(ctx: &'a VkContext) -> Result<Self, VkError> {
        if !ctx.indexed_updates {
            return Err(unsupported("indexed descriptor updates"));
        }
        let formats = formats::FormatSupport::probe(&ctx.inst.fns, ctx.physical, true);
        // SAFETY: queried properties belong to this device and the staged
        // layout and push range live across the synchronous creation calls.
        unsafe {
            // The Windows device enables the queried core feature set.
            let mut supported: VkPhysicalDeviceFeatures2 = zeroed();
            supported.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
            (ctx.inst.fns.get_physical_device_features2)(ctx.physical, &mut supported);
            let mut linker = Self {
                ctx,
                formats,
                features: supported.features,
                sets: VK_NULL_HANDLE,
                layout: VK_NULL_HANDLE,
            };
            linker.sets = indexed_table::set_layout(ctx, LIVE_SLOTS)?;
            linker.layout = create_layout(ctx, linker.sets)?;
            Ok(linker)
        }
    }

    /// Use the captured render-target formats, topology class and sample count.
    /// Validate raster, output merger and depth/stencil state without drawing.
    pub fn link(
        &self,
        program: &DrawProgram,
        colors: &[u32],
        depth: u32,
        samples: u32,
        topology: u32,
        state: FixedState,
    ) -> Result<(), VkError> {
        let pipeline = self.build(program, colors, depth, samples, topology, state)?;
        // SAFETY: an offline link never records commands.
        unsafe { (self.ctx.dev.destroy_pipeline)(self.ctx.device, pipeline, null()) };
        Ok(())
    }
    fn build(
        &self,
        program: &DrawProgram,
        colors: &[u32],
        depth: u32,
        samples: u32,
        topology: u32,
        state: FixedState,
    ) -> Result<VkPipeline, VkError> {
        let ctx = self.ctx;
        let mesh = program.geometry.stage == ShaderStage::Mesh;
        if mesh && !ctx.mesh {
            return Err(unsupported("native mesh stage"));
        }
        if colors.len() > 8 || !matches!(samples, 1 | 2 | 4 | 8) {
            return Err(unsupported("color count or MSAA"));
        }
        let formats: Vec<_> = colors
            .iter()
            .map(|&id| {
                formats::rtv_vk_format_for(id, self.formats)
                    .ok_or_else(|| unsupported(&format!("DXGI color {id}")))
            })
            .collect::<Result<_, _>>()?;
        let ds = if depth == 0 {
            None
        } else {
            Some(
                formats::dxgi_format_info_for(depth, self.formats)
                    .filter(|f| f.is_depth_stencil())
                    .ok_or_else(|| unsupported(&format!("DXGI depth {depth}")))?,
            )
        };
        if state.attachments.len() != formats.len() {
            return Err(unsupported("blend attachment count"));
        }
        let has_depth = ds.is_some_and(|d| d.has_depth);
        let has_stencil = ds.is_some_and(|d| d.has_stencil);
        let per_sample = program.per_sample && samples > 1;
        let f = self.features;
        for (need, feature, label) in [
            (state.clamp, f.depthClamp, "depth clamp"),
            (state.wireframe, f.fillModeNonSolid, "wireframe"),
            (state.bias[1] != 0., f.depthBiasClamp, "depth bias clamp"),
            (state.bounds && has_depth, f.depthBounds, "depth bounds"),
            (state.dual_source(), f.dualSrcBlend, "dual source blend"),
            (per_sample, f.sampleRateShading, "sample shading"),
            (
                formats.len() > 1,
                f.independentBlend,
                "independent color attachments",
            ),
        ] {
            if need && feature == 0 {
                return Err(unsupported(label));
            }
        }
        if state.conservative && !ctx.conservative_rasterization {
            return Err(unsupported("VK_EXT_conservative_rasterization"));
        }
        let mut attachments = state.attachments;
        for (slot, (a, &format)) in attachments.iter_mut().zip(&formats).enumerate() {
            if program.written & (1 << slot) == 0 || format == 0 {
                a.colorWriteMask = 0;
            }
            if a.blendEnable != 0 {
                let mut props = VkFormatProperties::default();
                // SAFETY: the cached physical device and instance are live.
                unsafe {
                    (ctx.inst.fns.get_physical_device_format_properties)(
                        ctx.physical,
                        format,
                        &mut props,
                    )
                };
                if props.optimalTilingFeatures & VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BLEND_BIT == 0 {
                    a.blendEnable = 0;
                }
            }
        }
        let primitive = match topology {
            1 => 0,
            2 => 1,
            // Rectangles go through PengVIn's geometry stage. Quad index
            // expansion belongs to the command list, not this linker.
            3 | 19 | 32 => 3,
            _ if mesh => 3,
            _ => return Err(unsupported("topology class")),
        };
        let mut modules = Vec::new();
        let mut stages = Vec::new();
        let mut pipeline = VK_NULL_HANDLE;
        // SAFETY: all state pointers reference local, fully initialized objects.
        // The caller owns only a successfully created pipeline.
        let mut build = || unsafe {
            for (kind, words) in program.stages() {
                let stage = match kind {
                    ShaderStage::Geometry => VK_SHADER_STAGE_GEOMETRY_BIT,
                    ShaderStage::Vertex => VK_SHADER_STAGE_VERTEX_BIT,
                    ShaderStage::Mesh => VK_SHADER_STAGE_MESH_BIT_EXT,
                    ShaderStage::Pixel => VK_SHADER_STAGE_FRAGMENT_BIT,
                    _ => return Err(unsupported("graphics stage")),
                };
                let info = VkShaderModuleCreateInfo {
                    sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
                    codeSize: std::mem::size_of_val(words),
                    pCode: words.as_ptr(),
                    ..zeroed()
                };
                let mut module = VK_NULL_HANDLE;
                VkError::check(
                    "vkCreateShaderModule(link)",
                    (ctx.dev.create_shader_module)(ctx.device, &info, null(), &mut module),
                )?;
                modules.push(module);
                stages.push(VkPipelineShaderStageCreateInfo {
                    sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                    stage,
                    module,
                    pName: c"main".as_ptr(),
                    ..zeroed()
                });
            }
            let vertex = VkPipelineVertexInputStateCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
                ..zeroed()
            };
            let assembly = VkPipelineInputAssemblyStateCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
                topology: primitive,
                ..zeroed()
            };
            let viewport = VkPipelineViewportStateCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
                viewportCount: 1,
                scissorCount: 1,
                ..zeroed()
            };
            let conservative = ConservativeRaster {
                kind: 1_000_101_001,
                next: null(),
                flags: 0,
                mode: 1, // VK_CONSERVATIVE_RASTERIZATION_MODE_OVERESTIMATE_EXT
                extra_overestimation: 0.,
            };
            let raster = VkPipelineRasterizationStateCreateInfo {
                pNext: if state.conservative {
                    (&raw const conservative).cast()
                } else {
                    null()
                },
                sType: VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
                polygonMode: u32::from(state.wireframe),
                cullMode: state.cull,
                frontFace: state.front,
                depthClampEnable: u32::from(state.clamp),
                depthBiasEnable: u32::from(state.bias[0] != 0. || state.bias[2] != 0.),
                depthBiasConstantFactor: state.bias[0],
                depthBiasClamp: state.bias[1],
                depthBiasSlopeFactor: state.bias[2],
                lineWidth: 1.,
                ..zeroed()
            };
            let sample = VkPipelineMultisampleStateCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
                rasterizationSamples: samples,
                pSampleMask: &state.sample_mask,
                sampleShadingEnable: u32::from(per_sample),
                minSampleShading: if per_sample { 1. } else { 0. },
                alphaToCoverageEnable: u32::from(state.alpha_coverage),
                ..zeroed()
            };
            let depth = VkPipelineDepthStencilStateCreateInfo {
                kind: 25,
                test: u32::from(has_depth && state.depth_test),
                write: u32::from(has_depth && state.depth_write),
                compare: state.compare,
                bounds: u32::from(has_depth && state.bounds),
                stencil: u32::from(has_stencil && state.stencil),
                faces: state.faces,
                max: 1.,
                ..zeroed()
            };
            let blend = VkPipelineColorBlendStateCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
                attachmentCount: attachments.len() as u32,
                pAttachments: attachments.as_ptr(),
                ..zeroed()
            };
            let modes = [VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR];
            let dynamic = VkPipelineDynamicStateCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
                dynamicStateCount: 2,
                pDynamicStates: modes.as_ptr(),
                ..zeroed()
            };
            let rendering = VkPipelineRenderingCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
                colorAttachmentCount: formats.len() as u32,
                pColorAttachmentFormats: formats.as_ptr(),
                depthAttachmentFormat: ds.filter(|d| d.has_depth).map_or(0, |d| d.vk_format),
                stencilAttachmentFormat: ds.filter(|d| d.has_stencil).map_or(0, |d| d.vk_format),
                ..zeroed()
            };
            let info = VkGraphicsPipelineCreateInfo {
                sType: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
                pNext: (&raw const rendering).cast(),
                stageCount: stages.len() as u32,
                pStages: stages.as_ptr(),
                pVertexInputState: if mesh { null() } else { &vertex },
                pInputAssemblyState: if mesh { null() } else { &assembly },
                pViewportState: &viewport,
                pRasterizationState: &raster,
                pMultisampleState: &sample,
                pDepthStencilState: (&raw const depth).cast(),
                pColorBlendState: &blend,
                pDynamicState: &dynamic,
                layout: self.layout,
                basePipelineIndex: -1,
                ..zeroed()
            };
            VkError::check(
                "vkCreateGraphicsPipelines(world)",
                (ctx.dev.create_graphics_pipelines)(
                    ctx.device,
                    VK_NULL_HANDLE,
                    1,
                    &info,
                    null(),
                    &mut pipeline,
                ),
            )
        };
        let result = (build)();
        // SAFETY: creation has completed, and no command uses these objects.
        unsafe {
            if result.is_err() && pipeline != VK_NULL_HANDLE {
                (ctx.dev.destroy_pipeline)(ctx.device, pipeline, null());
            }
            for module in modules {
                (ctx.dev.destroy_shader_module)(ctx.device, module, null());
            }
        }
        result.map(|()| pipeline)
    }
}
