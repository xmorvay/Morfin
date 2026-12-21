//! RADV can make single-level D16 and R16 images with the same uncompressed layout.
//! There is no cross-format guarantee from VK_IMAGE_CREATE_ALIAS_BIT alone.
use super::*;

type CreatePair =
    unsafe extern "system" fn(VkDevice, *const VkImageCreateInfo, *mut VkImage) -> VkResult;

struct Unbound(&'static VkContext, [VkImage; 2]);

impl Drop for Unbound {
    fn drop(&mut self) {
        for &image in &self.1 {
            if image != VK_NULL_HANDLE {
                unsafe { (self.0.dev.destroy_image)(self.0.device, image, std::ptr::null()) };
            }
        }
    }
}

impl NativeImage {
    pub fn shadow_pair(
        ctx: &'static VkContext,
        descs: [NativeImageDesc; 2],
        memory: VkDeviceMemory,
        offset: u64,
        room: u64,
        kind: u32,
    ) -> Option<[Self; 2]> {
        if descs[0].dxgi_format != 55
            || descs[1].dxgi_format != 56
            || descs[0].image_type != VK_IMAGE_TYPE_2D
            || descs[0].mip_levels != 1
            || descs[0].samples != VK_SAMPLE_COUNT_1_BIT
        {
            return None;
        }
        // SAFETY: this entry and the matching signature are private to the patched driver.
        let create = unsafe {
            let proc =
                (ctx.inst.get_device_proc_addr)(ctx.device, c"vkCreateShadowPairPENGVIN".as_ptr())?;
            std::mem::transmute::<PFN_vkVoidFunction, CreatePair>(proc)
        };
        let info = [
            dxgi_format_info(descs[0].dxgi_format)?,
            dxgi_format_info(descs[1].dxgi_format)?,
        ];
        let params: [_; 2] =
            std::array::from_fn(|i| Self::compute_create_params(&descs[i], info[i], true));
        if params.iter().any(|p| p.view_format_count != 0) {
            return None;
        }
        let ci: [_; 2] = std::array::from_fn(|i| {
            let p = params[i];
            Self::make_image_create_info(
                &descs[i],
                info[i],
                p.flags,
                p.usage,
                p.tiling,
                std::ptr::null(),
            )
        });
        let mut images = [VK_NULL_HANDLE; 2];
        // SAFETY: both arrays have two elements. On failure the driver owns the cleanup.
        let result = unsafe { create(ctx.device, ci.as_ptr(), images.as_mut_ptr()) };
        if result != VK_SUCCESS {
            static FIRST_REFUSAL: std::sync::Once = std::sync::Once::new();
            FIRST_REFUSAL.call_once(|| {
                tracing::debug!(
                    result,
                    width = descs[0].width,
                    height = descs[0].height,
                    layers = descs[0].array_layers,
                    "RADV declined a D16/R16 shadow pair, keeping separate images"
                );
            });
            return None;
        }
        let mut unbound = Unbound(ctx, images);
        let reqs = images.map(|image| {
            let mut r = VkMemoryRequirements::default();
            unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut r) };
            r
        });
        if reqs.iter().any(|r| {
            r.memoryTypeBits & (1 << kind) == 0
                || !offset.is_multiple_of(r.alignment.max(1))
                || r.size > room
        }) {
            return None;
        }
        let mut bind = |i: usize| {
            if unsafe { (ctx.dev.bind_image_memory)(ctx.device, images[i], memory, offset) }
                != VK_SUCCESS
            {
                return None;
            }
            // finish_init destroys the image on failure.
            unbound.1[i] = VK_NULL_HANDLE;
            Self::finish_init(
                ctx,
                images[i],
                memory,
                offset,
                reqs[i].size,
                None,
                descs[i],
                info[i],
                params[i],
            )
            .ok()
        };
        Some([bind(0)?, bind(1)?])
    }
}
