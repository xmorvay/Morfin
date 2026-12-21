//! Screens (mod ABI v1.4): the compute pass that lays a paint which has to look at the picture: one
//! blended over it, or one shown only on frames where points of the picture have given colours.
//! `screens::record` copies the region and the points into a work buffer, this pass lays the paint
//! there, and `screens::record` copies the region back.

use std::sync::OnceLock;

use crate::vk::ffi::*;

const GROUP: u32 = 64;
const SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/screen_look.raw.spv"));

/// The shader's push constants.
#[repr(C)]
pub(super) struct Look {
    pub pixels: u32,
    pub points: u32,
    pub needed: u32,
    pub blend: u32,
}

struct Pipeline {
    layout: VkPipelineLayout,
    pipeline: VkPipeline,
}

fn pipeline() -> Result<&'static Pipeline, String> {
    static MADE: OnceLock<Result<Pipeline, String>> = OnceLock::new();
    MADE.get_or_init(build).as_ref().map_err(Clone::clone)
}

fn build() -> Result<Pipeline, String> {
    let ctx = crate::vk::VkContext::global().map_err(|e| e.to_string())?;
    if !ctx.extensions.push_descriptor || ctx.dev.cmd_push_descriptor_set_khr.is_none() {
        return Err("VK_KHR_push_descriptor is missing".into());
    }
    let binding = |n| VkDescriptorSetLayoutBinding {
        binding: n,
        descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        descriptorCount: 1,
        stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
        pImmutableSamplers: std::ptr::null(),
    };
    let bindings = [binding(0), binding(1)];
    let dsl_info = VkDescriptorSetLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
        bindingCount: 2,
        pBindings: bindings.as_ptr(),
    };
    let mut set_layout = VK_NULL_HANDLE;
    // SAFETY: the create info and its bindings live for the call.
    let made = unsafe {
        (ctx.dev.create_descriptor_set_layout)(
            ctx.device,
            &dsl_info,
            std::ptr::null(),
            &mut set_layout,
        )
    };
    if made != VK_SUCCESS {
        return Err("vkCreateDescriptorSetLayout failed".into());
    }
    let range = VkPushConstantRange {
        stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
        offset: 0,
        size: size_of::<Look>() as u32,
    };
    let pl_info = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        setLayoutCount: 1,
        pSetLayouts: &set_layout,
        pushConstantRangeCount: 1,
        pPushConstantRanges: &range,
    };
    let mut layout = VK_NULL_HANDLE;
    // SAFETY: as above; the set layout is no longer needed once the pipeline layout holds it.
    let made = unsafe {
        (ctx.dev.create_pipeline_layout)(ctx.device, &pl_info, std::ptr::null(), &mut layout)
    };
    // SAFETY: made above and used by nothing else.
    unsafe { (ctx.dev.destroy_descriptor_set_layout)(ctx.device, set_layout, std::ptr::null()) };
    if made != VK_SUCCESS {
        return Err("vkCreatePipelineLayout failed".into());
    }
    let code: Vec<u32> = SPV
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&w| u32::from_le_bytes(w))
        .collect();
    let sm_info = VkShaderModuleCreateInfo {
        sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        codeSize: code.len() * 4,
        pCode: code.as_ptr(),
    };
    let mut module = VK_NULL_HANDLE;
    // SAFETY: the code lives for the call.
    let made = unsafe {
        (ctx.dev.create_shader_module)(ctx.device, &sm_info, std::ptr::null(), &mut module)
    };
    if made != VK_SUCCESS {
        // SAFETY: made above and used by nothing else.
        unsafe { (ctx.dev.destroy_pipeline_layout)(ctx.device, layout, std::ptr::null()) };
        return Err("vkCreateShaderModule failed".into());
    }
    let cp_info = VkComputePipelineCreateInfo {
        sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        stage: VkPipelineShaderStageCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            stage: VK_SHADER_STAGE_COMPUTE_BIT,
            module,
            pName: c"main".as_ptr(),
            pSpecializationInfo: std::ptr::null(),
        },
        layout,
        basePipelineHandle: VK_NULL_HANDLE,
        basePipelineIndex: -1,
    };
    let mut pipeline = VK_NULL_HANDLE;
    // SAFETY: as above.
    let made = unsafe {
        (ctx.dev.create_compute_pipelines)(
            ctx.device,
            ctx.pipeline_cache(),
            1,
            &cp_info,
            std::ptr::null(),
            &mut pipeline,
        )
    };
    // SAFETY: the pipeline, if made, no longer needs the module.
    unsafe { (ctx.dev.destroy_shader_module)(ctx.device, module, std::ptr::null()) };
    if made != VK_SUCCESS {
        // SAFETY: made above and used by nothing else.
        unsafe { (ctx.dev.destroy_pipeline_layout)(ctx.device, layout, std::ptr::null()) };
        return Err("vkCreateComputePipelines failed".into());
    }
    crate::vk::probe::ours("a mod's paint laid on a screen", false, pipeline, true);
    Ok(Pipeline { layout, pipeline })
}

/// Records the pass into `cmd`, outside a render pass: `paint` holds the paint's pixels and its
/// points' colours, `work` the region and the points' pixels, and the region gets the paint.
/// Barriers around it are the caller's.
pub(super) fn record(
    cmd: VkCommandBuffer,
    paint: VkBuffer,
    work: VkBuffer,
    look: &Look,
) -> Result<(), String> {
    let p = pipeline()?;
    let ctx = crate::vk::VkContext::global().map_err(|e| e.to_string())?;
    let push = ctx
        .dev
        .cmd_push_descriptor_set_khr
        .ok_or("vkCmdPushDescriptorSetKHR is missing")?;
    let infos = [paint, work].map(|buffer| VkDescriptorBufferInfo {
        buffer,
        offset: 0,
        range: VK_WHOLE_SIZE,
    });
    let write = |n: usize| VkWriteDescriptorSet {
        sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        pNext: std::ptr::null(),
        dstSet: VK_NULL_HANDLE,
        dstBinding: n as u32,
        dstArrayElement: 0,
        descriptorCount: 1,
        descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        pImageInfo: std::ptr::null(),
        pBufferInfo: &infos[n],
        pTexelBufferView: std::ptr::null(),
    };
    let writes = [write(0), write(1)];
    // SAFETY: `cmd` is recording outside a render pass; the buffers are alive and held by the
    // caller until the list has run; the structs live for the calls.
    unsafe {
        (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, p.pipeline);
        push(
            cmd,
            VK_PIPELINE_BIND_POINT_COMPUTE,
            p.layout,
            0,
            2,
            writes.as_ptr(),
        );
        (ctx.dev.cmd_push_constants)(
            cmd,
            p.layout,
            VK_SHADER_STAGE_COMPUTE_BIT,
            0,
            size_of::<Look>() as u32,
            (look as *const Look).cast(),
        );
        (ctx.dev.cmd_dispatch)(cmd, look.pixels.div_ceil(GROUP), 1, 1);
    }
    Ok(())
}
