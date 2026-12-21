#[cfg(not(windows))]
use pengvin_shader::spirv::ftz_probe::ftz_probe_failures;
use std::ffi::c_void;
#[cfg(not(windows))]
use std::time::Instant;

use pengvin_shader::spirv::ftz_probe::{
    FTZ_PROBE_INPUTS, FTZ_PROBE_OUTPUTS, FTZ_PROBE_WORDS, ftz_probe_spirv,
};

use super::VkError;
use super::context::VkContext;
use super::ffi::*;

/// Executes a 1-invocation compute shader on `ctx` to verify whether the active host driver
/// flushes FP32 subnormals to zero in hardware on plain SPIR-V arithmetic/comparison instructions
/// even when `shaderDenormFlushToZeroFloat32` is reported as `false`.
///
/// Returns `true` only if the compute dispatch completes cleanly and every single probe case
/// matches hardware flush-to-zero semantics; returns `false` on any Vulkan error or divergence so
/// callers fall back to full software denormal flushing.
#[cfg(not(windows))]
pub fn probe_partial_hw_f32_flush(ctx: &VkContext) -> bool {
    let started = Instant::now();
    match run_probe(ctx) {
        Ok(outputs) => {
            let failures = ftz_probe_failures(&outputs);
            let elapsed_us = started.elapsed().as_micros();
            if failures.is_empty() {
                tracing::info!(
                    elapsed_us,
                    cases = FTZ_PROBE_OUTPUTS,
                    "ftz probe: host driver flushes FP32 arithmetic denormals in hardware; enabling partial software FTZ"
                );
                true
            } else {
                tracing::info!(
                    elapsed_us,
                    failed = failures.len(),
                    first = failures[0].0,
                    got = format_args!("{:#010x}", failures[0].1),
                    "ftz probe: host driver diverged from hardware FP32 FTZ; keeping full software FTZ"
                );
                false
            }
        }
        Err(err) => {
            tracing::warn!(%err, "ftz probe: compute probe failed; keeping full software FTZ");
            false
        }
    }
}

pub(super) fn run_probe(ctx: &VkContext) -> Result<[u32; FTZ_PROBE_OUTPUTS], VkError> {
    let bytes = (FTZ_PROBE_WORDS * std::mem::size_of::<u32>()) as u64;
    let visible = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let buf = ctx.create_shared_buffer(bytes, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, visible, true)?;
    if buf.mapped.is_null() || buf.device_address == 0 {
        ctx.destroy_buffer_alloc(buf);
        return Err(VkError::Unsupported(
            "ftz probe buffer has no mapped pointer or device address".into(),
        ));
    }

    let result = (|| -> Result<[u32; FTZ_PROBE_OUTPUTS], VkError> {
        unsafe {
            let words = std::slice::from_raw_parts_mut(buf.mapped.cast::<u32>(), FTZ_PROBE_WORDS);
            words[..FTZ_PROBE_INPUTS.len()].copy_from_slice(&FTZ_PROBE_INPUTS);
            words[FTZ_PROBE_INPUTS.len()..].fill(0xdead_beef);
        }

        let spirv = ftz_probe_spirv();
        let push = [buf.device_address as u32, (buf.device_address >> 32) as u32];
        dispatch(ctx, &spirv, &push, None)?;

        let mut outputs = [0u32; FTZ_PROBE_OUTPUTS];
        unsafe {
            let words = std::slice::from_raw_parts(buf.mapped.cast::<u32>(), FTZ_PROBE_WORDS);
            outputs.copy_from_slice(&words[FTZ_PROBE_INPUTS.len()..]);
        }
        Ok(outputs)
    })();

    ctx.destroy_buffer_alloc(buf);
    result
}

/// Shared one-workgroup dispatch for PengVIn's numeric probes. There are no descriptor sets.
pub(super) fn dispatch(
    ctx: &VkContext,
    spirv: &[u32],
    pc_words: &[u32],
    lanes: Option<u32>,
) -> Result<(), VkError> {
    let push_bytes = std::mem::size_of_val(pc_words) as u32;
    let module_info = VkShaderModuleCreateInfo {
        sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        codeSize: std::mem::size_of_val(spirv),
        pCode: spirv.as_ptr(),
    };
    let mut module = VK_NULL_HANDLE;
    VkError::check("vkCreateShaderModule(compute check)", unsafe {
        (ctx.dev.create_shader_module)(ctx.device, &module_info, std::ptr::null(), &mut module)
    })?;

    let pc_range = VkPushConstantRange {
        stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
        offset: 0,
        size: push_bytes,
    };
    let layout_info = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        setLayoutCount: 0,
        pSetLayouts: std::ptr::null(),
        pushConstantRangeCount: 1,
        pPushConstantRanges: &pc_range,
    };
    let mut layout = VK_NULL_HANDLE;
    let layout_res = unsafe {
        (ctx.dev.create_pipeline_layout)(ctx.device, &layout_info, std::ptr::null(), &mut layout)
    };
    if layout_res != VK_SUCCESS {
        unsafe { (ctx.dev.destroy_shader_module)(ctx.device, module, std::ptr::null()) };
        return Err(VkError::Vulkan(
            "vkCreatePipelineLayout(compute check)",
            layout_res,
        ));
    }

    let subgroup = VkPipelineShaderStageRequiredSubgroupSizeCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_REQUIRED_SUBGROUP_SIZE_CREATE_INFO,
        pNext: std::ptr::null(),
        requiredSubgroupSize: lanes.unwrap_or(0),
    };
    let pipe_info = VkComputePipelineCreateInfo {
        sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        stage: VkPipelineShaderStageCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: if lanes.is_some() {
                (&raw const subgroup).cast()
            } else {
                std::ptr::null()
            },
            flags: if lanes.is_some() {
                VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT
            } else {
                0
            },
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
    let pipe_res = unsafe {
        (ctx.dev.create_compute_pipelines)(
            ctx.device,
            VK_NULL_HANDLE,
            1,
            &pipe_info,
            std::ptr::null(),
            &mut pipeline,
        )
    };
    unsafe { (ctx.dev.destroy_shader_module)(ctx.device, module, std::ptr::null()) };
    if pipe_res != VK_SUCCESS {
        unsafe { (ctx.dev.destroy_pipeline_layout)(ctx.device, layout, std::ptr::null()) };
        return Err(VkError::Vulkan(
            "vkCreateComputePipelines(compute check)",
            pipe_res,
        ));
    }

    let submit_res = ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
        unsafe {
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
            (ctx.dev.cmd_push_constants)(
                cmd,
                layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                push_bytes,
                pc_words.as_ptr().cast::<c_void>(),
            );
            (ctx.dev.cmd_dispatch)(cmd, 1, 1, 1);
        }
        let barrier = VkMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            pNext: std::ptr::null(),
            srcStageMask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            srcAccessMask: VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            dstStageMask: VK_PIPELINE_STAGE_2_HOST_BIT,
            dstAccessMask: VK_ACCESS_2_HOST_READ_BIT,
        };
        let dep = VkDependencyInfo {
            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            pNext: std::ptr::null(),
            dependencyFlags: 0,
            memoryBarrierCount: 1,
            pMemoryBarriers: &barrier,
            bufferMemoryBarrierCount: 0,
            pBufferMemoryBarriers: std::ptr::null(),
            imageMemoryBarrierCount: 0,
            pImageMemoryBarriers: std::ptr::null(),
        };
        unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
        Ok(())
    });

    unsafe {
        (ctx.dev.destroy_pipeline)(ctx.device, pipeline, std::ptr::null());
        (ctx.dev.destroy_pipeline_layout)(ctx.device, layout, std::ptr::null());
    }
    submit_res
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "hardware: Vulkan compute host FTZ probe"]
    fn host_ftz_probe_runs_and_reports_cleanly() {
        let ctx = VkContext::global().expect("Vulkan host required for hardware FTZ probe");
        let started = Instant::now();
        let outputs = run_probe(ctx).expect("ftz probe dispatch failed");
        let elapsed_us = started.elapsed().as_micros();
        let failures = ftz_probe_failures(&outputs);
        eprintln!(
            "ftz_probe: driver_id={} elapsed={}us failures={:?}",
            ctx.driver_id, elapsed_us, failures
        );
        if ctx.driver_id == VK_DRIVER_ID_NVIDIA_PROPRIETARY
            && !ctx.f32_denormals.flush_to_zero
            && !ctx.f32_denormals.preserve
        {
            assert!(
                failures.is_empty(),
                "expected all {FTZ_PROBE_OUTPUTS} hardware FTZ probe cases to pass on NVIDIA host, failed: {failures:?}"
            );
            assert!(ctx.host().shader_facts.partial_hw_f32_flush);
        }
    }
}
