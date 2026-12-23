//! lossless round trip for BC texture chains, including mips smaller than a single block.
//! shared by the runtime's Vulkan tests and the Windows GPU check.
use super::{HeapImage, VkContext, VkError};
use crate::vk::{barriers::cmd_transition_image, ffi::*};

const FORMATS: [(VkFormat, u64, &str); 3] = [
    (VK_FORMAT_BC1_RGBA_UNORM_BLOCK, 8, "BC1"),
    (VK_FORMAT_BC3_UNORM_BLOCK, 16, "BC3"),
    (VK_FORMAT_BC7_UNORM_BLOCK, 16, "BC7"),
];

pub(super) struct Rng(pub(super) u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[cfg(not(windows))]
    pub(super) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    #[cfg(not(windows))]
    pub(super) fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i as u64 + 1) as usize);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::vk) struct Texture {
    pub(in crate::vk) format: usize,
    pub(in crate::vk) width: u32,
    pub(in crate::vk) height: u32,
    pub(in crate::vk) mips: u32,
}

impl Texture {
    pub(in crate::vk) fn info(&self) -> VkImageCreateInfo {
        VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            imageType: VK_IMAGE_TYPE_2D,
            format: FORMATS[self.format].0,
            extent: VkExtent3D {
                width: self.width,
                height: self.height,
                depth: 1,
            },
            mipLevels: self.mips,
            arrayLayers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            tiling: VK_IMAGE_TILING_OPTIMAL,
            usage: VK_IMAGE_USAGE_SAMPLED_BIT
                | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            sharingMode: VK_SHARING_MODE_EXCLUSIVE,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
        }
    }

    fn extent(&self, level: u32) -> (u32, u32) {
        ((self.width >> level).max(1), (self.height >> level).max(1))
    }

    fn level_bytes(&self, level: u32) -> u64 {
        let (w, h) = self.extent(level);
        u64::from(w.div_ceil(4)) * u64::from(h.div_ceil(4)) * FORMATS[self.format].1
    }

    pub(in crate::vk) fn bytes(&self) -> u64 {
        (0..self.mips).map(|l| self.level_bytes(l)).sum()
    }
}

fn pattern(len: u64, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed.wrapping_add(0x9E37_79B9_7F4A_7C15));
    let mut out = vec![0u8; len as usize];
    for chunk in out.chunks_mut(8) {
        chunk.copy_from_slice(&rng.next().to_le_bytes()[..chunk.len()]);
    }
    out
}

fn regions(texture: &Texture, base: u64) -> Vec<VkBufferImageCopy2> {
    let mut at = base;
    (0..texture.mips)
        .map(|level| {
            let (width, height) = texture.extent(level);
            let region = VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: at,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    mipLevel: level,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
                imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                imageExtent: VkExtent3D {
                    width,
                    height,
                    depth: 1,
                },
            };
            at += texture.level_bytes(level);
            region
        })
        .collect()
}

pub(in crate::vk) fn verify_mips(
    ctx: &VkContext,
    images: &[&(Texture, HeapImage)],
    seed: u64,
) -> Result<(), VkError> {
    let chains = images
        .iter()
        .map(|(texture, image)| Resident {
            texture: *texture,
            image: image.image,
            first: 0,
            offset: image.offset,
        })
        .collect::<Vec<_>>();
    verify_resident(ctx, &chains, seed)
}

// only the resident suffix may be copied. its first mip is addressed in the
// original image, while host staging starts at offset zero for that suffix.
struct Resident {
    texture: Texture,
    image: VkImage,
    first: u32,
    offset: u64,
}

#[cfg(windows)]
pub(in crate::vk) fn verify_sparse_levels(
    ctx: &VkContext,
    image: VkImage,
    texture: Texture,
    first: u32,
    seed: u64,
) -> Result<(), VkError> {
    if first >= texture.mips {
        return Err(VkError::Unsupported("empty sparse chain".into()));
    }
    let (width, height) = texture.extent(first);
    let suffix = Texture {
        width,
        height,
        mips: texture.mips - first,
        ..texture
    };
    verify_resident(
        ctx,
        &[Resident {
            texture: suffix,
            image,
            first,
            offset: 0,
        }],
        seed,
    )
}

fn verify_resident(ctx: &VkContext, images: &[Resident], seed: u64) -> Result<(), VkError> {
    // align the start of each chain for the largest block, even after an 8-byte BC1 tail.
    let total: u64 = images
        .iter()
        .map(|entry| entry.texture.bytes().next_multiple_of(16))
        .sum();
    if total == 0 {
        return Ok(());
    }
    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let staging = ctx.create_shared_buffer(total, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, host, false)?;
    let result = (|| {
        let readback =
            ctx.create_shared_buffer(total, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false)?;
        let result = (|| {
            let mut expected = Vec::with_capacity(total as usize);
            for (i, entry) in images.iter().enumerate() {
                let texture = &entry.texture;
                expected.extend(pattern(
                    texture.bytes().next_multiple_of(16),
                    seed + i as u64,
                ));
            }
            unsafe {
                std::ptr::write_bytes(readback.mapped, 0, expected.len());
                std::ptr::copy_nonoverlapping(expected.as_ptr(), staging.mapped, expected.len())
            };
            let mut base = 0;
            let mut copies = Vec::new();
            for entry in images {
                let texture = &entry.texture;
                let mut chain = regions(texture, base);
                for region in &mut chain {
                    region.imageSubresource.mipLevel += entry.first;
                }
                copies.push((entry.image, chain));
                base += texture.bytes().next_multiple_of(16);
            }
            #[cfg(windows)]
            let queue = ctx.queue;
            #[cfg(not(windows))]
            let queue = ctx.graphics_queue();
            ctx.submit_one_shot(queue, |cmd| {
                for (image, regions) in &copies {
                    cmd_transition_image(
                        ctx,
                        cmd,
                        *image,
                        VK_IMAGE_ASPECT_COLOR_BIT,
                        VK_IMAGE_LAYOUT_UNDEFINED,
                        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                        VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
                        0,
                        VK_PIPELINE_STAGE_2_COPY_BIT,
                        VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    );
                    let copy = VkCopyBufferToImageInfo2 {
                        sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                        pNext: std::ptr::null(),
                        srcBuffer: staging.buffer,
                        dstImage: *image,
                        dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                        regionCount: regions.len() as u32,
                        pRegions: regions.as_ptr(),
                    };
                    unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy) };
                }
                for (image, regions) in &copies {
                    cmd_transition_image(
                        ctx,
                        cmd,
                        *image,
                        VK_IMAGE_ASPECT_COLOR_BIT,
                        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                        VK_PIPELINE_STAGE_2_COPY_BIT,
                        VK_ACCESS_2_TRANSFER_WRITE_BIT,
                        VK_PIPELINE_STAGE_2_COPY_BIT,
                        VK_ACCESS_2_TRANSFER_READ_BIT,
                    );
                    let copy = VkCopyImageToBufferInfo2 {
                        sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                        pNext: std::ptr::null(),
                        srcImage: *image,
                        srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                        dstBuffer: readback.buffer,
                        regionCount: regions.len() as u32,
                        pRegions: regions.as_ptr(),
                    };
                    unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
                }
                let to_host = VkMemoryBarrier2 {
                    sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                    pNext: std::ptr::null(),
                    srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                    srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    dstStageMask: VK_PIPELINE_STAGE_2_HOST_BIT,
                    dstAccessMask: VK_ACCESS_2_HOST_READ_BIT,
                };
                let dep = VkDependencyInfo {
                    sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                    pNext: std::ptr::null(),
                    dependencyFlags: 0,
                    memoryBarrierCount: 1,
                    pMemoryBarriers: &to_host,
                    bufferMemoryBarrierCount: 0,
                    pBufferMemoryBarriers: std::ptr::null(),
                    imageMemoryBarrierCount: 0,
                    pImageMemoryBarriers: std::ptr::null(),
                };
                unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
                Ok(())
            })?;
            let got = unsafe { std::slice::from_raw_parts(readback.mapped, expected.len()) };
            let mut at = 0;
            for image in images {
                let texture = &image.texture;
                let len = texture.bytes() as usize;
                if got[at..at + len] != expected[at..at + len] {
                    return Err(VkError::Unsupported(format!(
                        "{texture:?} at {:#x} read back other bytes",
                        image.offset
                    )));
                }
                at += len.next_multiple_of(16);
            }
            Ok(())
        })();
        ctx.destroy_buffer_alloc(readback);
        result
    })();
    ctx.destroy_buffer_alloc(staging);
    result
}
