use super::*;
use crate::vk::compose::{Spirv, op, spv};
use crate::vk::{VkBufferAlloc, VkError};
use std::ptr::null;

const NGX_RESOURCE_VK_TYPE_BUFFER: u32 = 1;
const BYTES: u32 = 16;
const UNIFORM: u32 = 2;

#[repr(C)]
pub(super) struct BufferResource {
    buffer: VkBuffer,
    bytes: u32,
    unused: [u32; 9],
    kind: u32,
    read_write: bool,
}

const _: () = assert!(size_of::<BufferResource>() == size_of::<Resource>());
const _: () =
    assert!(std::mem::offset_of!(BufferResource, kind) == std::mem::offset_of!(Resource, kind));
const _: () = assert!(
    std::mem::offset_of!(BufferResource, read_write) == std::mem::offset_of!(Resource, read_write)
);

pub(super) struct Cut {
    ctx: &'static VkContext,
    word: Option<VkBufferAlloc>,
    set: VkDescriptorSetLayout,
    layout: VkPipelineLayout,
    pipeline: VkPipeline,
    push: PFN_vkCmdPushDescriptorSetKHR,
}

impl Cut {
    pub(super) fn new(ctx: &'static VkContext, format: VkFormat) -> Result<Self, VkError> {
        let push = ctx
            .dev
            .cmd_push_descriptor_set_khr
            .filter(|_| ctx.extensions.push_descriptor)
            .ok_or_else(|| VkError::Unsupported("VK_KHR_push_descriptor".into()))?;
        let mut cut = Self {
            ctx,
            word: None,
            set: VK_NULL_HANDLE,
            layout: VK_NULL_HANDLE,
            pipeline: VK_NULL_HANDLE,
            push,
        };
        cut.word = Some(ctx.create_buffer(
            u64::from(BYTES),
            VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,
            VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
            false,
        )?);
        let bindings = [
            (
                0,
                VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                VK_SHADER_STAGE_VERTEX_BIT,
            ),
            (
                1,
                VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
                VK_SHADER_STAGE_FRAGMENT_BIT,
            ),
        ]
        .map(
            |(binding, descriptor, stage)| VkDescriptorSetLayoutBinding {
                binding,
                descriptorType: descriptor,
                descriptorCount: 1,
                stageFlags: stage,
                pImmutableSamplers: null(),
            },
        );
        let set = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: null(),
            flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
            bindingCount: bindings.len() as u32,
            pBindings: bindings.as_ptr(),
        };
        VkError::check("vkCreateDescriptorSetLayout(scene cut)", unsafe {
            (ctx.dev.create_descriptor_set_layout)(ctx.device, &set, null(), &mut cut.set)
        })?;
        let layout = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: null(),
            flags: 0,
            setLayoutCount: 1,
            pSetLayouts: &cut.set,
            pushConstantRangeCount: 0,
            pPushConstantRanges: null(),
        };
        VkError::check("vkCreatePipelineLayout(scene cut)", unsafe {
            (ctx.dev.create_pipeline_layout)(ctx.device, &layout, null(), &mut cut.layout)
        })?;
        let vertex = cut.module(&vertex_spirv())?;
        let built = cut.module(&fragment_spirv()).and_then(|fragment| {
            let pipeline = cut.build(vertex, fragment, format);
            unsafe { (ctx.dev.destroy_shader_module)(ctx.device, fragment, null()) };
            pipeline
        });
        unsafe { (ctx.dev.destroy_shader_module)(ctx.device, vertex, null()) };
        cut.pipeline = built?;
        Ok(cut)
    }

    pub(super) fn resource(&self) -> Option<BufferResource> {
        self.word.as_ref().map(|word| BufferResource {
            buffer: word.buffer,
            bytes: BYTES,
            unused: [0; 9],
            kind: NGX_RESOURCE_VK_TYPE_BUFFER,
            read_write: true,
        })
    }

    pub(super) fn clear(&self, cmd: VkCommandBuffer) {
        if let Some(word) = &self.word {
            unsafe { (self.ctx.dev.cmd_fill_buffer)(cmd, word.buffer, 0, u64::from(BYTES), 0) };
        }
    }

    pub(super) fn record(
        &self,
        cmd: VkCommandBuffer,
        real: (VkImageView, VkImageLayout),
        generated: &OwnImage,
    ) {
        let Some(word) = &self.word else {
            return;
        };
        let ctx = self.ctx;
        let extent = VkExtent2D {
            width: generated.size[0],
            height: generated.size[1],
        };
        let area = VkRect2D {
            offset: VkOffset2D { x: 0, y: 0 },
            extent,
        };
        let viewport = VkViewport {
            x: 0.0,
            y: 0.0,
            width: extent.width as f32,
            height: extent.height as f32,
            minDepth: 0.0,
            maxDepth: 1.0,
        };
        let attachment = VkRenderingAttachmentInfo {
            sType: VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
            pNext: null(),
            imageView: generated.view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
            resolveMode: VK_RESOLVE_MODE_NONE,
            resolveImageView: VK_NULL_HANDLE,
            resolveImageLayout: VK_IMAGE_LAYOUT_UNDEFINED,
            loadOp: VK_ATTACHMENT_LOAD_OP_LOAD,
            storeOp: VK_ATTACHMENT_STORE_OP_STORE,
            clearValue: VkClearValue { color: [0.0; 4] },
        };
        let rendering = VkRenderingInfo {
            sType: VK_STRUCTURE_TYPE_RENDERING_INFO,
            pNext: null(),
            flags: 0,
            renderArea: area,
            layerCount: 1,
            viewMask: 0,
            colorAttachmentCount: 1,
            pColorAttachments: &attachment,
            pDepthAttachment: null(),
            pStencilAttachment: null(),
        };
        let uniform = VkDescriptorBufferInfo {
            buffer: word.buffer,
            offset: 0,
            range: u64::from(BYTES),
        };
        let image = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: real.0,
            imageLayout: real.1,
        };
        let write =
            |binding,
             descriptor,
             image: *const VkDescriptorImageInfo,
             buffer: *const VkDescriptorBufferInfo| VkWriteDescriptorSet {
                sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                pNext: null(),
                dstSet: VK_NULL_HANDLE,
                dstBinding: binding,
                dstArrayElement: 0,
                descriptorCount: 1,
                descriptorType: descriptor,
                pImageInfo: image,
                pBufferInfo: buffer,
                pTexelBufferView: null(),
            };
        let writes = [
            write(0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, null(), &uniform),
            write(1, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, &image, null()),
        ];
        barrier(ctx, cmd, &[]);
        unsafe {
            (ctx.dev.cmd_begin_rendering)(cmd, &rendering);
            (ctx.dev.cmd_set_scissor)(cmd, 0, 1, &area);
            (ctx.dev.cmd_set_viewport)(cmd, 0, 1, &viewport);
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, self.pipeline);
            (self.push)(
                cmd,
                VK_PIPELINE_BIND_POINT_GRAPHICS,
                self.layout,
                0,
                writes.len() as u32,
                writes.as_ptr(),
            );
            (ctx.dev.cmd_draw)(cmd, 4, 1, 0, 0);
            (ctx.dev.cmd_end_rendering)(cmd);
        }
        barrier(ctx, cmd, &[]);
    }

    fn module(&self, words: &[u32]) -> Result<VkShaderModule, VkError> {
        let info = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            codeSize: words.len() * 4,
            pCode: words.as_ptr(),
        };
        let mut module = VK_NULL_HANDLE;
        VkError::check("vkCreateShaderModule(scene cut)", unsafe {
            (self.ctx.dev.create_shader_module)(self.ctx.device, &info, null(), &mut module)
        })?;
        Ok(module)
    }

    fn build(
        &self,
        vertex: VkShaderModule,
        fragment: VkShaderModule,
        format: VkFormat,
    ) -> Result<VkPipeline, VkError> {
        let stage = |stage, module| VkPipelineShaderStageCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            stage,
            module,
            pName: c"main".as_ptr(),
            pSpecializationInfo: null(),
        };
        let stages = [
            stage(VK_SHADER_STAGE_VERTEX_BIT, vertex),
            stage(VK_SHADER_STAGE_FRAGMENT_BIT, fragment),
        ];
        let vertex_input = VkPipelineVertexInputStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            vertexBindingDescriptionCount: 0,
            pVertexBindingDescriptions: null(),
            vertexAttributeDescriptionCount: 0,
            pVertexAttributeDescriptions: null(),
        };
        let assembly = VkPipelineInputAssemblyStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            topology: VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP,
            primitiveRestartEnable: VK_FALSE,
        };
        let viewport = VkPipelineViewportStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            viewportCount: 1,
            pViewports: null(),
            scissorCount: 1,
            pScissors: null(),
        };
        let raster = VkPipelineRasterizationStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            depthClampEnable: VK_FALSE,
            rasterizerDiscardEnable: VK_FALSE,
            polygonMode: VK_POLYGON_MODE_FILL,
            cullMode: VK_CULL_MODE_NONE,
            frontFace: VK_FRONT_FACE_COUNTER_CLOCKWISE,
            depthBiasEnable: VK_FALSE,
            depthBiasConstantFactor: 0.0,
            depthBiasClamp: 0.0,
            depthBiasSlopeFactor: 0.0,
            lineWidth: 1.0,
        };
        let multisample = VkPipelineMultisampleStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            rasterizationSamples: VK_SAMPLE_COUNT_1_BIT,
            sampleShadingEnable: VK_FALSE,
            minSampleShading: 0.0,
            pSampleMask: null(),
            alphaToCoverageEnable: VK_FALSE,
            alphaToOneEnable: VK_FALSE,
        };
        let attachment = VkPipelineColorBlendAttachmentState {
            blendEnable: VK_FALSE,
            srcColorBlendFactor: VK_BLEND_FACTOR_ONE,
            dstColorBlendFactor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            colorBlendOp: VK_BLEND_OP_ADD,
            srcAlphaBlendFactor: VK_BLEND_FACTOR_ONE,
            dstAlphaBlendFactor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            alphaBlendOp: VK_BLEND_OP_ADD,
            colorWriteMask: VK_COLOR_COMPONENT_RGBA,
        };
        let blend = VkPipelineColorBlendStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            logicOpEnable: VK_FALSE,
            logicOp: 0,
            attachmentCount: 1,
            pAttachments: &attachment,
            blendConstants: [0.0; 4],
        };
        let states = [VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR];
        let dynamic = VkPipelineDynamicStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
            pNext: null(),
            flags: 0,
            dynamicStateCount: states.len() as u32,
            pDynamicStates: states.as_ptr(),
        };
        let rendering = VkPipelineRenderingCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
            pNext: null(),
            viewMask: 0,
            colorAttachmentCount: 1,
            pColorAttachmentFormats: &format,
            depthAttachmentFormat: VK_FORMAT_UNDEFINED,
            stencilAttachmentFormat: VK_FORMAT_UNDEFINED,
        };
        let info = VkGraphicsPipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            pNext: (&raw const rendering).cast(),
            flags: 0,
            stageCount: stages.len() as u32,
            pStages: stages.as_ptr(),
            pVertexInputState: &vertex_input,
            pInputAssemblyState: &assembly,
            pTessellationState: null(),
            pViewportState: &viewport,
            pRasterizationState: &raster,
            pMultisampleState: &multisample,
            pDepthStencilState: null(),
            pColorBlendState: &blend,
            pDynamicState: &dynamic,
            layout: self.layout,
            renderPass: VK_NULL_HANDLE,
            subpass: 0,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };
        let mut pipeline = VK_NULL_HANDLE;
        VkError::check("vkCreateGraphicsPipelines(scene cut)", unsafe {
            (self.ctx.dev.create_graphics_pipelines)(
                self.ctx.device,
                VK_NULL_HANDLE,
                1,
                &info,
                null(),
                &mut pipeline,
            )
        })?;
        crate::vk::probe::ours(
            "the rendered frame in a generated frame's place at a scene cut",
            true,
            pipeline,
            true,
        );
        Ok(pipeline)
    }
}

impl Drop for Cut {
    fn drop(&mut self) {
        let (dev, device) = (&self.ctx.dev, self.ctx.device);
        unsafe {
            if self.pipeline != VK_NULL_HANDLE {
                (dev.destroy_pipeline)(device, self.pipeline, null());
            }
            if self.layout != VK_NULL_HANDLE {
                (dev.destroy_pipeline_layout)(device, self.layout, null());
            }
            if self.set != VK_NULL_HANDLE {
                (dev.destroy_descriptor_set_layout)(device, self.set, null());
            }
        }
        if let Some(word) = self.word.take() {
            self.ctx.destroy_buffer_alloc(word);
        }
    }
}

fn vertex_spirv() -> Vec<u32> {
    let (mut s, _, main, vars) = Spirv::new(spv::VERTEX, 3);
    let [vertex_index, position, word] = [vars[0], vars[1], vars[2]];
    s.op(
        op::DECORATE,
        &[vertex_index, spv::BUILT_IN, spv::VERTEX_INDEX],
    );
    s.op(op::DECORATE, &[position, spv::BUILT_IN, spv::POSITION]);
    s.op(op::DECORATE, &[word, spv::DESCRIPTOR_SET, 0]);
    s.op(op::DECORATE, &[word, spv::BINDING, 0]);
    let block = s.id();
    s.op(op::DECORATE, &[block, spv::BLOCK]);
    s.op(op::MEMBER_DECORATE, &[block, 0, spv::OFFSET, 0]);
    let void = s.def(op::TYPE_VOID, &[]);
    let func = s.def(op::TYPE_FUNCTION, &[void]);
    let float = s.def(op::TYPE_FLOAT, &[32]);
    let vec2 = s.def(op::TYPE_VECTOR, &[float, 2]);
    let vec4 = s.def(op::TYPE_VECTOR, &[float, 4]);
    let int = s.def(op::TYPE_INT, &[32, 1]);
    let uint = s.def(op::TYPE_INT, &[32, 0]);
    let boolean = s.def(op::TYPE_BOOL, &[]);
    s.op(op::TYPE_STRUCT, &[block, uint]);
    let block_ptr = s.def(op::TYPE_POINTER, &[UNIFORM, block]);
    let uint_ptr = s.def(op::TYPE_POINTER, &[UNIFORM, uint]);
    let int_in = s.def(op::TYPE_POINTER, &[spv::INPUT, int]);
    let vec4_out = s.def(op::TYPE_POINTER, &[spv::OUTPUT, vec4]);
    let one = s.val(op::CONSTANT, int, &[1]);
    let zero = s.val(op::CONSTANT, int, &[0]);
    let none = s.val(op::CONSTANT, uint, &[0]);
    let f0 = s.float(float, 0.0);
    let f1 = s.float(float, 1.0);
    let f2 = s.float(float, 2.0);
    let ones = s.val(op::CONSTANT_COMPOSITE, vec2, &[f1, f1]);
    s.op(op::VARIABLE, &[int_in, vertex_index, spv::INPUT]);
    s.op(op::VARIABLE, &[vec4_out, position, spv::OUTPUT]);
    s.op(op::VARIABLE, &[block_ptr, word, UNIFORM]);
    s.op(op::FUNCTION, &[void, main, 0, func]);
    let label = s.id();
    s.op(op::LABEL, &[label]);
    let index = s.val(op::LOAD, int, &[vertex_index]);
    let x = s.val(op::BITWISE_AND, int, &[index, one]);
    let y = s.val(op::SHIFT_RIGHT_ARITHMETIC, int, &[index, one]);
    let fx = s.val(op::CONVERT_S_TO_F, float, &[x]);
    let fy = s.val(op::CONVERT_S_TO_F, float, &[y]);
    let corner = s.val(op::COMPOSITE_CONSTRUCT, vec2, &[fx, fy]);
    let doubled = s.val(op::VECTOR_TIMES_SCALAR, vec2, &[corner, f2]);
    let ndc = s.val(op::F_SUB, vec2, &[doubled, ones]);
    let said_at = s.val(op::ACCESS_CHAIN, uint_ptr, &[word, zero]);
    let said = s.val(op::LOAD, uint, &[said_at]);
    let kept = s.val(op::I_EQUAL, boolean, &[said, none]);
    let scale = s.val(op::SELECT, float, &[kept, f0, f1]);
    let placed = s.val(op::VECTOR_TIMES_SCALAR, vec2, &[ndc, scale]);
    let nx = s.val(op::COMPOSITE_EXTRACT, float, &[placed, 0]);
    let ny = s.val(op::COMPOSITE_EXTRACT, float, &[placed, 1]);
    let out = s.val(op::COMPOSITE_CONSTRUCT, vec4, &[nx, ny, f0, f1]);
    s.op(op::STORE, &[position, out]);
    s.op(op::RETURN, &[]);
    s.op(op::FUNCTION_END, &[]);
    s.finish()
}

fn fragment_spirv() -> Vec<u32> {
    let (mut s, _, main, vars) = Spirv::new(spv::FRAGMENT, 3);
    let [real, coord, color] = [vars[0], vars[1], vars[2]];
    s.op(op::EXECUTION_MODE, &[main, spv::ORIGIN_UPPER_LEFT]);
    s.op(op::DECORATE, &[real, spv::DESCRIPTOR_SET, 0]);
    s.op(op::DECORATE, &[real, spv::BINDING, 1]);
    s.op(op::DECORATE, &[coord, spv::BUILT_IN, spv::FRAG_COORD]);
    s.op(op::DECORATE, &[color, spv::LOCATION, 0]);
    let void = s.def(op::TYPE_VOID, &[]);
    let func = s.def(op::TYPE_FUNCTION, &[void]);
    let float = s.def(op::TYPE_FLOAT, &[32]);
    let vec2 = s.def(op::TYPE_VECTOR, &[float, 2]);
    let vec4 = s.def(op::TYPE_VECTOR, &[float, 4]);
    let int = s.def(op::TYPE_INT, &[32, 1]);
    let ivec2 = s.def(op::TYPE_VECTOR, &[int, 2]);
    let image = s.def(op::TYPE_IMAGE, &[float, spv::DIM_2D, 0, 0, 0, 1, 0]);
    let image_ptr = s.def(op::TYPE_POINTER, &[spv::UNIFORM_CONSTANT, image]);
    let vec4_in = s.def(op::TYPE_POINTER, &[spv::INPUT, vec4]);
    let vec4_out = s.def(op::TYPE_POINTER, &[spv::OUTPUT, vec4]);
    let lod = s.val(op::CONSTANT, int, &[0]);
    s.op(op::VARIABLE, &[image_ptr, real, spv::UNIFORM_CONSTANT]);
    s.op(op::VARIABLE, &[vec4_in, coord, spv::INPUT]);
    s.op(op::VARIABLE, &[vec4_out, color, spv::OUTPUT]);
    s.op(op::FUNCTION, &[void, main, 0, func]);
    let label = s.id();
    s.op(op::LABEL, &[label]);
    let at = s.val(op::LOAD, vec4, &[coord]);
    let xy = s.val(op::VECTOR_SHUFFLE, vec2, &[at, at, 0, 1]);
    let texel_at = s.val(op::CONVERT_F_TO_S, ivec2, &[xy]);
    let picture = s.val(op::LOAD, image, &[real]);
    let texel = s.val(op::IMAGE_FETCH, vec4, &[picture, texel_at, spv::LOD, lod]);
    s.op(op::STORE, &[color, texel]);
    s.op(op::RETURN, &[]);
    s.op(op::FUNCTION_END, &[]);
    s.finish()
}
