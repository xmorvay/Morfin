use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use crate::vk::compose::{Plane, Space};
use crate::vk::context::{VkBufferAlloc, VkContext};
use crate::vk::ffi::{
    VK_ACCESS_2_SHADER_SAMPLED_READ_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT,
    VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_GENERAL,
    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_UNDEFINED,
    VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
    VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT, VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
    VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2, VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
    VkBuffer, VkBufferImageCopy2, VkCommandBuffer, VkCopyBufferToImageInfo2, VkExtent2D,
    VkExtent3D, VkImage, VkImageSubresourceLayers, VkOffset3D,
};
use crate::vk::image::{NativeImage, NativeImageDesc};

/// A premultiplied RGBA8 frame supplied by an external mod overlay (e.g. Villain Wear).
pub struct ExternalFrame {
    pub width: u32,
    pub height: u32,
    pub generation: u64,
    pub rgba_premul: Arc<[u8]>,
    /// Normalized `[left, top, right, bottom]` in `0..=1`; `[0.0, 0.0, 1.0, 1.0]` for full screen.
    pub placement: [f32; 4],
}

pub type ExternalOverlayProvider = fn(u32, u32) -> Option<ExternalFrame>;

static EXTERNAL_PROVIDERS: RwLock<Vec<ExternalOverlayProvider>> = RwLock::new(Vec::new());
static HAS_EXTERNAL_PROVIDERS: AtomicBool = AtomicBool::new(false);

/// Register an external mod overlay provider. Multiple mods may register concurrently;
/// duplicate function pointers are ignored, and planes composite in registration order.
pub fn register_external_overlay_provider(provider: ExternalOverlayProvider) {
    let mut list = EXTERNAL_PROVIDERS.write().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|&p| std::ptr::fn_addr_eq(p, provider)) {
        list.push(provider);
        HAS_EXTERNAL_PROVIDERS.store(true, Ordering::Release);
    }
}

/// Alias for [`register_external_overlay_provider`], kept for compatibility.
pub fn set_external_overlay_provider(provider: ExternalOverlayProvider) {
    register_external_overlay_provider(provider);
}

struct LayerSlot {
    staging: Vec<Option<VkBufferAlloc>>,
    image: Option<Arc<NativeImage>>,
    held: Vec<Option<Arc<NativeImage>>>,
    last_gen: u64,
    last_size: (u32, u32),
}

impl LayerSlot {
    fn new(slots: usize) -> Self {
        Self {
            staging: (0..slots).map(|_| None).collect(),
            image: None,
            held: (0..slots).map(|_| None).collect(),
            last_gen: 0,
            last_size: (0, 0),
        }
    }

    fn upload(
        &mut self,
        ctx: &'static VkContext,
        cmd: VkCommandBuffer,
        slot: usize,
        width: u32,
        height: u32,
        generation: u64,
        rgba: &[u8],
    ) -> Option<&NativeImage> {
        let bytes = (width as u64) * (height as u64) * 4;
        if bytes == 0 || rgba.len() < bytes as usize {
            return None;
        }
        let need_upload = self.image.is_none()
            || self.last_size != (width, height)
            || self.last_gen != generation;
        if need_upload {
            let store = &mut self.staging[slot];
            if store.as_ref().is_none_or(|b| b.size < bytes) {
                if let Some(old) = store.take() {
                    ctx.destroy_buffer_alloc(old);
                }
                let made = ctx
                    .create_buffer(
                        bytes,
                        VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                        true,
                    )
                    .ok()?;
                *store = Some(made);
            }
            let buf = store.as_ref()?;
            unsafe {
                std::ptr::copy_nonoverlapping(rgba.as_ptr(), buf.mapped, bytes as usize);
            }
            let (image, prev_layout) = if let Some(img) = &self.image
                && (img.desc.width, img.desc.height) == (width, height)
            {
                (Arc::clone(img), VK_IMAGE_LAYOUT_GENERAL)
            } else {
                let made = NativeImage::create(ctx, NativeImageDesc::tex2d(28, width, height, 1)).ok()?;
                (Arc::new(made), VK_IMAGE_LAYOUT_UNDEFINED)
            };
            crate::vk::retile::cmd_transition_image(
                ctx,
                cmd,
                image.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                prev_layout,
                VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
                VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
            );
            record_copy(ctx, cmd, buf.buffer, image.image, width, height);
            crate::vk::retile::cmd_transition_image(
                ctx,
                cmd,
                image.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                VK_IMAGE_LAYOUT_GENERAL,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
                VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
                VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
            );
            self.image = Some(image);
            self.last_size = (width, height);
            self.last_gen = generation;
        }
        let img = self.image.as_ref()?;
        self.held[slot] = Some(Arc::clone(img));
        Some(img.as_ref())
    }

    fn destroy(&mut self, ctx: &VkContext) {
        self.held.clear();
        self.image = None;
        for buf in self.staging.drain(..).flatten() {
            ctx.destroy_buffer_alloc(buf);
        }
    }
}

fn record_copy(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    src: VkBuffer,
    dst: VkImage,
    width: u32,
    height: u32,
) {
    let region = VkBufferImageCopy2 {
        sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        bufferOffset: 0,
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: VkImageSubresourceLayers {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            mipLevel: 0,
            baseArrayLayer: 0,
            layerCount: 1,
        },
        imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
        imageExtent: VkExtent3D { width, height, depth: 1 },
    };
    let info = VkCopyBufferToImageInfo2 {
        sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcBuffer: src,
        dstImage: dst,
        dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        regionCount: 1,
        pRegions: &region,
    };
    unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &info) };
}

pub(crate) struct ModOverlays {
    slots: Vec<LayerSlot>,
    frames_in_flight: usize,
}

impl ModOverlays {
    pub(crate) fn new(slots: usize) -> Self {
        Self {
            slots: Vec::new(),
            frames_in_flight: slots,
        }
    }

    pub(crate) fn prepare<'a>(
        &'a mut self,
        ctx: &'static VkContext,
        cmd: VkCommandBuffer,
        slot: usize,
        extent: VkExtent2D,
    ) -> Vec<Plane<'a>> {
        if extent.width == 0 || extent.height == 0 || !HAS_EXTERNAL_PROVIDERS.load(Ordering::Acquire) {
            return Vec::new();
        }
        let providers: Vec<ExternalOverlayProvider> = EXTERNAL_PROVIDERS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if providers.is_empty() {
            return Vec::new();
        }
        while self.slots.len() < providers.len() {
            self.slots.push(LayerSlot::new(self.frames_in_flight));
        }
        let mut planes = Vec::new();
        for (layer, provider) in self.slots.iter_mut().zip(providers.into_iter()) {
            let Some(frame) = provider(extent.width, extent.height) else {
                continue;
            };
            let Some(img) = layer.upload(
                ctx,
                cmd,
                slot,
                frame.width,
                frame.height,
                frame.generation,
                &frame.rgba_premul,
            ) else {
                continue;
            };
            planes.push(Plane {
                image: img,
                space: Space::Srgb,
                source: None,
                placement: Some(frame.placement),
                key: None,
            });
        }
        planes
    }

    pub(crate) fn destroy(&mut self, ctx: &VkContext) {
        for layer in &mut self.slots {
            layer.destroy(ctx);
        }
        self.slots.clear();
    }
}
