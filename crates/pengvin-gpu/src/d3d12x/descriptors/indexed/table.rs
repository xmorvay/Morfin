//! PengVIn set 0. Shared by the D3D12.X runtime and the Windows Vulkan
//! backend so bindings, pool budgets and write rules use the same shader ABI.
use crate::vk::{VkContext, VkError, ffi::*};
use pengvin_shader::indexed_abi::{
    BINDING_GLOBALS, BINDING_SAMPLED_BASE, BINDING_SAMPLERS, BINDING_STORAGE_BASE, MAX_SAMPLERS,
    MAX_STORAGE_IMAGES, SDIM_COUNT, TOTAL_BINDINGS, sampled_binding_capacity,
};

pub(super) const LITERAL_SAMPLERS: u32 = 1024;
pub(super) fn capacity(binding: u32, most: u32) -> u32 {
    let array = binding - BINDING_SAMPLED_BASE;
    let slots = if binding >= BINDING_STORAGE_BASE {
        MAX_STORAGE_IMAGES
    } else {
        sampled_binding_capacity(array / SDIM_COUNT, array % SDIM_COUNT)
    };
    slots.min(most)
}

pub(super) fn image_slots(ty: VkDescriptorType, most: u32) -> u32 {
    (BINDING_SAMPLED_BASE..TOTAL_BINDINGS)
        .filter(|&b| kind(b) == ty)
        .map(|b| capacity(b, most))
        .sum()
}

pub(super) fn sampler_slots(most: u32) -> u32 {
    MAX_SAMPLERS.min(LITERAL_SAMPLERS.saturating_add(most))
}

pub(super) fn kind(binding: u32) -> VkDescriptorType {
    if binding >= BINDING_STORAGE_BASE {
        VK_DESCRIPTOR_TYPE_STORAGE_IMAGE
    } else {
        VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE
    }
}

pub(super) fn layout_bindings(most: u32) -> Vec<(VkDescriptorSetLayoutBinding, VkFlags)> {
    let binding = |binding, ty, count| VkDescriptorSetLayoutBinding {
        binding,
        descriptorType: ty,
        descriptorCount: count,
        stageFlags: VK_SHADER_STAGE_ALL,
        pImmutableSamplers: std::ptr::null(),
    };
    let mut bindings = vec![
        binding(BINDING_GLOBALS, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1),
        binding(
            BINDING_SAMPLERS,
            VK_DESCRIPTOR_TYPE_SAMPLER,
            sampler_slots(most),
        ),
    ];
    bindings.extend(
        (BINDING_SAMPLED_BASE..TOTAL_BINDINGS).map(|b| binding(b, kind(b), capacity(b, most))),
    );
    let indexed = VK_DESCRIPTOR_BINDING_UPDATE_AFTER_BIND_BIT
        | VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT
        | VK_DESCRIPTOR_BINDING_UPDATE_UNUSED_WHILE_PENDING_BIT;
    bindings
        .into_iter()
        .map(|b| {
            let flags = if b.binding == BINDING_GLOBALS {
                0
            } else {
                indexed
            };
            (b, flags)
        })
        .collect()
}

/// Set 0's layout as bytes: a stage object is created against it, so the object store is named for it.
pub(crate) fn layout_description(most: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for (b, flags) in layout_bindings(most) {
        for word in [
            b.binding,
            b.descriptorType as u32,
            b.descriptorCount,
            b.stageFlags,
            flags,
        ] {
            out.extend_from_slice(&word.to_le_bytes());
        }
    }
    out
}

pub(super) fn set_layout(ctx: &VkContext, most: u32) -> Result<VkDescriptorSetLayout, VkError> {
    let (bindings, flags): (Vec<_>, Vec<VkFlags>) = layout_bindings(most).into_iter().unzip();
    let flags_info = VkDescriptorSetLayoutBindingFlagsCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO,
        pNext: std::ptr::null(),
        bindingCount: flags.len() as u32,
        pBindingFlags: flags.as_ptr(),
    };
    let info = VkDescriptorSetLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        pNext: (&raw const flags_info).cast(),
        flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_UPDATE_AFTER_BIND_POOL_BIT,
        bindingCount: bindings.len() as u32,
        pBindings: bindings.as_ptr(),
    };
    let mut layout = VK_NULL_HANDLE;
    let res = unsafe {
        (ctx.dev.create_descriptor_set_layout)(ctx.device, &info, std::ptr::null(), &mut layout)
    };
    VkError::check("vkCreateDescriptorSetLayout", res).map(|()| layout)
}

pub(super) fn pool(ctx: &VkContext, most: u32) -> Result<VkDescriptorPool, VkError> {
    let sizes = [
        VkDescriptorPoolSize {
            r#type: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
            descriptorCount: 1,
        },
        VkDescriptorPoolSize {
            r#type: VK_DESCRIPTOR_TYPE_SAMPLER,
            descriptorCount: sampler_slots(most),
        },
        VkDescriptorPoolSize {
            r#type: VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
            descriptorCount: image_slots(VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, most),
        },
        VkDescriptorPoolSize {
            r#type: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            descriptorCount: image_slots(VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, most),
        },
    ];
    let info = VkDescriptorPoolCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: VK_DESCRIPTOR_POOL_CREATE_UPDATE_AFTER_BIND_BIT,
        maxSets: 1,
        poolSizeCount: sizes.len() as u32,
        pPoolSizes: sizes.as_ptr(),
    };
    let mut pool = VK_NULL_HANDLE;
    let res =
        unsafe { (ctx.dev.create_descriptor_pool)(ctx.device, &info, std::ptr::null(), &mut pool) };
    VkError::check("vkCreateDescriptorPool", res).map(|()| pool)
}

pub(super) fn allocate_set(
    ctx: &VkContext,
    pool: VkDescriptorPool,
    layout: VkDescriptorSetLayout,
) -> Result<VkDescriptorSet, VkError> {
    let info = VkDescriptorSetAllocateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        pNext: std::ptr::null(),
        descriptorPool: pool,
        descriptorSetCount: 1,
        pSetLayouts: &layout,
    };
    let mut set = VK_NULL_HANDLE;
    let res = unsafe { (ctx.dev.allocate_descriptor_sets)(ctx.device, &info, &mut set) };
    VkError::check("vkAllocateDescriptorSets", res).map(|()| set)
}

pub(super) fn descriptor(
    set: VkDescriptorSet,
    binding: u32,
    slot: u32,
    kind: VkDescriptorType,
    image: *const VkDescriptorImageInfo,
    buffer: *const VkDescriptorBufferInfo,
) -> VkWriteDescriptorSet {
    VkWriteDescriptorSet {
        sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        pNext: std::ptr::null(),
        dstSet: set,
        dstBinding: binding,
        dstArrayElement: slot,
        descriptorCount: 1,
        descriptorType: kind,
        pImageInfo: image,
        pBufferInfo: buffer,
        pTexelBufferView: std::ptr::null(),
    }
}

pub(super) fn write(ctx: &VkContext, writes: &[VkWriteDescriptorSet]) {
    unsafe {
        (ctx.dev.update_descriptor_sets)(
            ctx.device,
            writes.len() as u32,
            writes.as_ptr(),
            0,
            std::ptr::null(),
        );
    }
}

pub(super) fn write_image(
    ctx: &VkContext,
    set: VkDescriptorSet,
    binding: u32,
    slot: u32,
    kind: VkDescriptorType,
    sampler: VkSampler,
    view: VkImageView,
) {
    let info = VkDescriptorImageInfo {
        sampler,
        imageView: view,
        imageLayout: if view == VK_NULL_HANDLE {
            VK_IMAGE_LAYOUT_UNDEFINED
        } else {
            VK_IMAGE_LAYOUT_GENERAL
        },
    };
    write(
        ctx,
        &[descriptor(
            set,
            binding,
            slot,
            kind,
            &info,
            std::ptr::null(),
        )],
    );
}

pub(super) fn bind(
    ctx: &VkContext,
    set: VkDescriptorSet,
    cmd: VkCommandBuffer,
    bind_point: u32,
    layout: VkPipelineLayout,
) {
    unsafe {
        (ctx.dev.cmd_bind_descriptor_sets)(
            cmd,
            bind_point,
            layout,
            0,
            1,
            &set,
            0,
            std::ptr::null(),
        );
    }
}

// The title reads GFX10 T# dimensions directly for palettes, depth reduction and water culling.
pub(super) fn set_extent(words: &mut [u32; 8], [width, height]: [u32; 2], base_mip: u32) {
    use pengvin_shader::indexed_abi::{SDIM_1D,SDIM_1D_ARRAY};
    let last_x = width.clamp(1, 1 << 14) - 1;
    let last_y = match words[0] & 0xF {
        SDIM_1D | SDIM_1D_ARRAY => 0,
        _ => height.clamp(1, 1 << 14) - 1,
    };
    words[1] |= last_x << 30;
    words[2] = (last_x >> 2) | (last_y << 14);
    words[3] = base_mip.min(0xF) << 12;
}
