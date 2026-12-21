use super::{VkContext, ffi::*};

#[allow(clippy::too_many_arguments)]
pub fn cmd_transition_image(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    image: VkImage,
    aspect_mask: VkFlags,
    old_layout: VkImageLayout,
    new_layout: VkImageLayout,
    src_stage: VkFlags64,
    src_access: VkFlags64,
    dst_stage: VkFlags64,
    dst_access: VkFlags64,
) {
    let barrier = image_transition(
        image,
        aspect_mask,
        old_layout,
        new_layout,
        src_stage,
        src_access,
        dst_stage,
        dst_access,
    );
    cmd_image_barriers(ctx, cmd, &[barrier]);
}

#[allow(clippy::too_many_arguments)]
pub fn image_transition(
    image: VkImage,
    aspect_mask: VkFlags,
    old_layout: VkImageLayout,
    new_layout: VkImageLayout,
    src_stage: VkFlags64,
    src_access: VkFlags64,
    dst_stage: VkFlags64,
    dst_access: VkFlags64,
) -> VkImageMemoryBarrier2 {
    VkImageMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: src_stage,
        srcAccessMask: src_access,
        dstStageMask: dst_stage,
        dstAccessMask: dst_access,
        oldLayout: old_layout,
        newLayout: new_layout,
        srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        image,
        subresourceRange: VkImageSubresourceRange {
            aspectMask: aspect_mask,
            baseMipLevel: 0,
            levelCount: VK_REMAINING_MIP_LEVELS,
            baseArrayLayer: 0,
            layerCount: VK_REMAINING_ARRAY_LAYERS,
        },
    }
}

pub fn cmd_image_barriers(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    barriers: &[VkImageMemoryBarrier2],
) {
    if barriers.is_empty() {
        return;
    }
    let dep = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 0,
        pMemoryBarriers: std::ptr::null(),
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: barriers.len() as u32,
        pImageMemoryBarriers: barriers.as_ptr(),
    };
    unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
}
