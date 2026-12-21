//! Vulkan attachments and pipeline setup shared by the pixel audit examples.
use pengvin_gpu::vk::ffi::*;
use pengvin_gpu::vk::harness::STAGE_MESH;
use pengvin_gpu::vk::{NativeImage, NativeImageDesc, VkContext, VkError, cmd_transition_image};

pub(super) const FORMATS: [u32; 6] = [29, 28, 28, 28, 34, 28];

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct StencilFace {
    fail: u32,
    pass: u32,
    depth_fail: u32,
    compare: u32,
    compare_mask: u32,
    write_mask: u32,
    reference: u32,
}

#[repr(C)]
struct DepthState {
    kind: VkStructureType,
    next: *const std::ffi::c_void,
    flags: u32,
    test: u32,
    write: u32,
    compare: u32,
    bounds: u32,
    stencil: u32,
    front: StencilFace,
    back: StencilFace,
    min: f32,
    max: f32,
}

#[repr(C)]
pub(super) struct IndirectInfo {
    pub(super) kind: u32,
    pub(super) next: *const std::ffi::c_void,
    pub(super) address: u64,
    pub(super) size: u64,
    pub(super) stride: u64,
    pub(super) flags: u32,
    pub(super) draw_count: u32,
}
pub(super) type Indirect = unsafe extern "system" fn(VkCommandBuffer, *const IndirectInfo);
pub(super) type Pipeline = (VkPipeline, VkPipelineLayout);

pub(super) struct Targets {
    pub(super) ctx: &'static VkContext,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) colours: Vec<NativeImage>,
    pub(super) depth: NativeImage,
    pub(super) views: Vec<VkImageView>,
}

impl Targets {
    pub(super) fn new(ctx: &'static VkContext, width: u32, height: u32) -> Self {
        let colours: Vec<_> = FORMATS
            .iter()
            .map(|&f| {
                NativeImage::create(ctx, NativeImageDesc::render_target(f, width, height)).unwrap()
            })
            .collect();
        let depth =
            NativeImage::create(ctx, NativeImageDesc::depth_stencil(20, width, height)).unwrap();
        // The default image views have sampled-only usage.
        let views = colours
            .iter()
            .map(|img| {
                img.create_custom_view(
                    VK_IMAGE_VIEW_TYPE_2D,
                    img.format_info.vk_format,
                    VkComponentMapping::default(),
                    VkImageSubresourceRange {
                        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                        baseMipLevel: 0,
                        levelCount: 1,
                        baseArrayLayer: 0,
                        layerCount: 1,
                    },
                )
                .unwrap()
            })
            .collect();
        Self {
            ctx,
            width,
            height,
            colours,
            depth,
            views,
        }
    }

    pub(super) fn transition(&self, ctx: &VkContext, cmd: VkCommandBuffer, to_copy: bool) {
        for img in self.colours.iter().chain([&self.depth]) {
            let layout = if img.format_info.is_depth_stencil() {
                VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL
            } else {
                VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL
            };
            let gfx = VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT;
            let write = VK_ACCESS_2_MEMORY_WRITE_BIT;
            if to_copy {
                cmd_transition_image(
                    ctx,
                    cmd,
                    img.image,
                    img.format_info.aspect_mask(),
                    layout,
                    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    gfx,
                    write,
                    VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                    VK_ACCESS_2_TRANSFER_READ_BIT,
                );
            } else {
                // A previous iteration may still be reading these images.
                cmd_transition_image(
                    ctx,
                    cmd,
                    img.image,
                    img.format_info.aspect_mask(),
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    layout,
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    VK_ACCESS_2_MEMORY_READ_BIT | write,
                    gfx,
                    VK_ACCESS_2_MEMORY_READ_BIT | write,
                );
            }
        }
    }

    pub(super) fn copy(&self, ctx: &VkContext, cmd: VkCommandBuffer, back: VkBuffer, base: u64) {
        self.transition(ctx, cmd, true);
        let plane = u64::from(self.width) * u64::from(self.height) * 4;
        for (i, (image, aspect)) in self
            .colours
            .iter()
            .map(|im| (im, VK_IMAGE_ASPECT_COLOR_BIT))
            .chain([
                (&self.depth, VK_IMAGE_ASPECT_DEPTH_BIT),
                (&self.depth, VK_IMAGE_ASPECT_STENCIL_BIT),
            ])
            .enumerate()
        {
            let region = VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: base + i as u64 * plane,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: aspect,
                    mipLevel: 0,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
                imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                imageExtent: VkExtent3D {
                    width: self.width,
                    height: self.height,
                    depth: 1,
                },
            };
            let copy = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: image.image,
                srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                dstBuffer: back,
                regionCount: 1,
                pRegions: &region,
            };
            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
        }
    }
}

impl Drop for Targets {
    fn drop(&mut self) {
        for &view in &self.views {
            unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) }
        }
    }
}
pub(super) fn build_pipeline(
    ctx: &'static VkContext,
    targets: &Targets,
    ms_words: &[u32],
    ps_words: &[u32],
    depth_compare: u32,
    stencil_reference: u32,
) -> Result<(VkPipeline, VkPipelineLayout), VkError> {
    let range = VkPushConstantRange {
        stageFlags: VK_SHADER_STAGE_ALL,
        offset: 0,
        size: 256,
    };
    let linfo = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        setLayoutCount: 0,
        pSetLayouts: std::ptr::null(),
        pushConstantRangeCount: 1,
        pPushConstantRanges: &range,
    };
    let mut layout = VK_NULL_HANDLE;
    VkError::check("vkCreatePipelineLayout", unsafe {
        (ctx.dev.create_pipeline_layout)(ctx.device, &linfo, std::ptr::null(), &mut layout)
    })?;
    let mk_mod = |words: &[u32]| -> Result<VkShaderModule, VkError> {
        let mi = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            codeSize: std::mem::size_of_val(words),
            pCode: words.as_ptr(),
        };
        let mut m = VK_NULL_HANDLE;
        VkError::check("vkCreateShaderModule", unsafe {
            (ctx.dev.create_shader_module)(ctx.device, &mi, std::ptr::null(), &mut m)
        })?;
        Ok(m)
    };
    let ms_mod = mk_mod(ms_words)?;
    let ps_mod = mk_mod(ps_words)?;
    let sz64 = VkPipelineShaderStageRequiredSubgroupSizeCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_REQUIRED_SUBGROUP_SIZE_CREATE_INFO,
        pNext: std::ptr::null(),
        requiredSubgroupSize: 64,
    };
    let stages = [
        VkPipelineShaderStageCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: (&raw const sz64).cast(),
            flags: 0,
            stage: STAGE_MESH,
            module: ms_mod,
            pName: c"main".as_ptr(),
            pSpecializationInfo: std::ptr::null(),
        },
        VkPipelineShaderStageCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: (&raw const sz64).cast(),
            flags: 0,
            stage: VK_SHADER_STAGE_FRAGMENT_BIT,
            module: ps_mod,
            pName: c"main".as_ptr(),
            pSpecializationInfo: std::ptr::null(),
        },
    ];
    let viewport = VkPipelineViewportStateCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        viewportCount: 1,
        pViewports: std::ptr::null(),
        scissorCount: 1,
        pScissors: std::ptr::null(),
    };
    let raster = VkPipelineRasterizationStateCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        depthClampEnable: VK_FALSE,
        rasterizerDiscardEnable: VK_FALSE,
        polygonMode: VK_POLYGON_MODE_FILL,
        cullMode: VK_CULL_MODE_NONE,
        frontFace: 1,
        depthBiasEnable: VK_FALSE,
        depthBiasConstantFactor: 0.0,
        depthBiasClamp: 0.0,
        depthBiasSlopeFactor: 0.0,
        lineWidth: 1.0,
    };
    let multisample = VkPipelineMultisampleStateCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        rasterizationSamples: 1,
        sampleShadingEnable: VK_FALSE,
        minSampleShading: 0.0,
        pSampleMask: std::ptr::null(),
        alphaToCoverageEnable: VK_FALSE,
        alphaToOneEnable: VK_FALSE,
    };
    let face = StencilFace {
        pass: 2, // VK_STENCIL_OP_REPLACE
        compare: VK_COMPARE_OP_ALWAYS,
        compare_mask: 255,
        write_mask: 255,
        reference: stencil_reference,
        ..StencilFace::default()
    };
    let depth = DepthState {
        kind: 25,
        next: std::ptr::null(),
        flags: 0,
        test: 1,
        write: 1,
        compare: depth_compare,
        bounds: VK_FALSE,
        stencil: VK_TRUE,
        front: face,
        back: face,
        min: 0.0,
        max: 1.0,
    };
    let attachments: Vec<VkPipelineColorBlendAttachmentState> = targets
        .colours
        .iter()
        .map(|_| VkPipelineColorBlendAttachmentState {
            blendEnable: VK_FALSE,
            srcColorBlendFactor: 1,
            dstColorBlendFactor: 0,
            colorBlendOp: 0,
            srcAlphaBlendFactor: 1,
            dstAlphaBlendFactor: 0,
            alphaBlendOp: 0,
            colorWriteMask: VK_COLOR_COMPONENT_RGBA,
        })
        .collect();
    let blend = VkPipelineColorBlendStateCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        logicOpEnable: VK_FALSE,
        logicOp: 0,
        attachmentCount: attachments.len() as u32,
        pAttachments: attachments.as_ptr(),
        blendConstants: [0.0; 4],
    };
    let dyn_states = [VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR];
    let dynamic = VkPipelineDynamicStateCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        dynamicStateCount: dyn_states.len() as u32,
        pDynamicStates: dyn_states.as_ptr(),
    };
    let formats: Vec<VkFormat> = targets
        .colours
        .iter()
        .map(|c| c.format_info.vk_format)
        .collect();
    let rendering = VkPipelineRenderingCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
        pNext: std::ptr::null(),
        viewMask: 0,
        colorAttachmentCount: formats.len() as u32,
        pColorAttachmentFormats: formats.as_ptr(),
        depthAttachmentFormat: targets.depth.format_info.vk_format,
        stencilAttachmentFormat: targets.depth.format_info.vk_format,
    };
    let info = VkGraphicsPipelineCreateInfo {
        sType: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        pNext: (&raw const rendering).cast(),
        flags: 0,
        stageCount: stages.len() as u32,
        pStages: stages.as_ptr(),
        pVertexInputState: std::ptr::null(),
        pInputAssemblyState: std::ptr::null(),
        pTessellationState: std::ptr::null(),
        pViewportState: &viewport,
        pRasterizationState: &raster,
        pMultisampleState: &multisample,
        pDepthStencilState: (&raw const depth).cast(),
        pColorBlendState: &blend,
        pDynamicState: &dynamic,
        layout,
        renderPass: VK_NULL_HANDLE,
        subpass: 0,
        basePipelineHandle: VK_NULL_HANDLE,
        basePipelineIndex: -1,
    };
    let mut pipeline = VK_NULL_HANDLE;
    let res = VkError::check("vkCreateGraphicsPipelines", unsafe {
        (ctx.dev.create_graphics_pipelines)(
            ctx.device,
            VK_NULL_HANDLE,
            1,
            &info,
            std::ptr::null(),
            &mut pipeline,
        )
    });
    unsafe {
        (ctx.dev.destroy_shader_module)(ctx.device, ms_mod, std::ptr::null());
        (ctx.dev.destroy_shader_module)(ctx.device, ps_mod, std::ptr::null());
    }
    res.map(|()| (pipeline, layout))
}
