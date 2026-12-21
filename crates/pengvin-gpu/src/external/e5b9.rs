//! FidelityFX's FSR 3.1 fallback output is FP16, while the title's after image is RGB9E5. Vulkan lists
//! `E5B9G9R9_UFLOAT_PACK32` without `BLIT_DST` (and without storage or color-attachment support), so the
//! `vkCmdBlitImage2` cannot legally write it. Pack the values in a compute pass into an owned R32_UINT
//! image and copy the packed words into the title's image, whose format supports transfer destinations.

use std::sync::{Arc, OnceLock};

use crate::d3d12x::backend::{self, NativeImageHandle};
use crate::d3d12x::sync;
use crate::vk::NativeImage;
use crate::vk::ffi::*;

const GROUP: u32 = 8;
const SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/e5b9.raw.spv"));

struct Pipeline {
    layout: VkPipelineLayout,
    pipeline: VkPipeline,
}

fn pipeline() -> Result<&'static Pipeline, String> {
    static MADE: OnceLock<Result<Pipeline, String>> = OnceLock::new();
    MADE.get_or_init(build).as_ref().map_err(Clone::clone)
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
        .collect()
}

fn build() -> Result<Pipeline, String> {
    let vk = backend::get().ok_or("no Vulkan backend")?;
    let ctx = vk.ctx;
    if !ctx.extensions.push_descriptor || ctx.dev.cmd_push_descriptor_set_khr.is_none() {
        return Err("VK_KHR_push_descriptor is missing".into());
    }
    let bindings = [
        VkDescriptorSetLayoutBinding {
            binding: 0,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            descriptorCount: 1,
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            pImmutableSamplers: std::ptr::null(),
        },
        VkDescriptorSetLayoutBinding {
            binding: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            descriptorCount: 1,
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            pImmutableSamplers: std::ptr::null(),
        },
    ];
    let dsl_info = VkDescriptorSetLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
        bindingCount: 2,
        pBindings: bindings.as_ptr(),
    };
    let mut set_layout = VK_NULL_HANDLE;
    if unsafe {
        (ctx.dev.create_descriptor_set_layout)(
            ctx.device,
            &dsl_info,
            std::ptr::null(),
            &mut set_layout,
        )
    } != VK_SUCCESS
    {
        return Err("vkCreateDescriptorSetLayout failed".into());
    }
    let pl_info = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        setLayoutCount: 1,
        pSetLayouts: &set_layout,
        pushConstantRangeCount: 0,
        pPushConstantRanges: std::ptr::null(),
    };
    let mut layout = VK_NULL_HANDLE;
    let made = unsafe {
        (ctx.dev.create_pipeline_layout)(ctx.device, &pl_info, std::ptr::null(), &mut layout)
    };
    unsafe { (ctx.dev.destroy_descriptor_set_layout)(ctx.device, set_layout, std::ptr::null()) };
    if made != VK_SUCCESS {
        return Err("vkCreatePipelineLayout failed".into());
    }
    let code = words(SPV);
    let sm_info = VkShaderModuleCreateInfo {
        sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        codeSize: code.len() * 4,
        pCode: code.as_ptr(),
    };
    let mut module = VK_NULL_HANDLE;
    if unsafe {
        (ctx.dev.create_shader_module)(ctx.device, &sm_info, std::ptr::null(), &mut module)
    } != VK_SUCCESS
    {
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
    unsafe { (ctx.dev.destroy_shader_module)(ctx.device, module, std::ptr::null()) };
    if made != VK_SUCCESS {
        unsafe { (ctx.dev.destroy_pipeline_layout)(ctx.device, layout, std::ptr::null()) };
        return Err("vkCreateComputePipelines failed".into());
    }
    crate::vk::probe::ours("FSR output packed as RGB9E5", false, pipeline, true);
    Ok(Pipeline { layout, pipeline })
}

pub(crate) fn record(
    cmd: VkCommandBuffer,
    source: &Arc<NativeImage>,
    packed: &Arc<NativeImage>,
    target: &NativeImageHandle,
) -> Result<(), String> {
    let source_view = source
        .typed_storage_view()
        .map_err(|e| format!("source view: {e}"))?;
    let packed_view = packed
        .typed_storage_view()
        .map_err(|e| format!("packed view: {e}"))?;
    let p = pipeline()?;
    let vk = backend::get().ok_or("no Vulkan backend")?;
    let ctx = vk.ctx;
    let push = ctx
        .dev
        .cmd_push_descriptor_set_khr
        .ok_or("vkCmdPushDescriptorSetKHR is missing")?;
    static ONCE: OnceLock<()> = OnceLock::new();
    if ONCE.set(()).is_ok() {
        tracing::info!(
            "FidelityFX: the title's RGB9E5 output is packed on the card (its format has no blit destination)"
        );
    }
    sync::memory_barrier(cmd);
    let info = |view| VkDescriptorImageInfo {
        sampler: VK_NULL_HANDLE,
        imageView: view,
        imageLayout: VK_IMAGE_LAYOUT_GENERAL,
    };
    let images = [info(source_view), info(packed_view)];
    let write = |n: usize| VkWriteDescriptorSet {
        sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        pNext: std::ptr::null(),
        dstSet: VK_NULL_HANDLE,
        dstBinding: n as u32,
        dstArrayElement: 0,
        descriptorCount: 1,
        descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
        pImageInfo: &images[n],
        pBufferInfo: std::ptr::null(),
        pTexelBufferView: std::ptr::null(),
    };
    let writes = [write(0), write(1)];
    let (w, h) = (packed.desc.width, packed.desc.height);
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
        (ctx.dev.cmd_dispatch)(cmd, w.div_ceil(GROUP), h.div_ceil(GROUP), 1);
    }
    sync::memory_barrier(cmd);
    let layers = VkImageSubresourceLayers {
        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
        mipLevel: 0,
        baseArrayLayer: 0,
        layerCount: 1,
    };
    let region = VkImageCopy2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        srcSubresource: layers,
        srcOffset: VkOffset3D::default(),
        dstSubresource: layers,
        dstOffset: VkOffset3D::default(),
        extent: VkExtent3D {
            width: w,
            height: h,
            depth: 1,
        },
    };
    let copy = VkCopyImageInfo2 {
        sType: VK_STRUCTURE_TYPE_COPY_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcImage: packed.image,
        srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
        dstImage: target.image,
        dstImageLayout: VK_IMAGE_LAYOUT_GENERAL,
        regionCount: 1,
        pRegions: &region,
    };
    unsafe { (ctx.dev.cmd_copy_image2)(cmd, &copy) };
    sync::hold(cmd, (source.clone(), packed.clone()));
    Ok(())
}
