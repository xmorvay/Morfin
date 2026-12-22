//! The bridge supplies linear mip footprints. Only local, optimal-tiling
//! images backed by the PengVIn texture heap reach the frame descriptor sets.
use super::*;
use crate::vk::interop::{EXTERNAL, TextureUpload, sampled_mapping};
use std::{collections::HashMap, sync::Arc};

pub(super) struct FrameTextures<'a> {
    storage: Resources<'a>,
    pub(super) bytes: u64,
    pub(super) count: usize,
    pub(super) copies: usize,
}
struct Transfer {
    _owner: Arc<TextureUpload>,
    buffer: VkBuffer,
    bytes: u64,
    image: VkImage,
    range: VkImageSubresourceRange,
    regions: Vec<VkBufferImageCopy2>,
}
impl<'a> FrameTextures<'a> {
    pub(super) fn upload(
        ctx: &'a VkContext,
        heap: &'a DeviceTextureHeap<'a>,
        draws: &mut [DirectDraw],
    ) -> Result<Self, VkError> {
        let mut state = Self {
            storage: Resources::new(ctx, heap),
            bytes: 0,
            count: 0,
            copies: 0,
        };
        let mut handles = HashMap::new();
        let mut batch = Vec::new();
        let mut pending = 0;
        for sampled in draws.iter_mut().flat_map(|d| &mut d.textures) {
            let ImageSource::Transfer(u) = &sampled.source else {
                return Err(unsupported("expected linear texture input"));
            };
            // The map lives only for this upload, and no new source Arc can
            // be allocated during this phase. Equal shapes need not share data.
            let key = Arc::as_ptr(u);
            let (image, view) = if let Some(&pair) = handles.get(&key) {
                pair
            } else {
                let (transfer, view) = state.allocate(u)?;
                let pair = (transfer.image, view);
                handles.insert(key, pair);
                pending += transfer.bytes;
                batch.push(transfer);
                pair
            };
            sampled.source = ImageSource::Frame { image, view };
            if pending >= 64 << 20 || batch.len() >= 256 {
                submit(ctx, &batch)?;
                batch.clear();
                pending = 0;
            }
        }
        if !batch.is_empty() {
            submit(ctx, &batch)?;
        }
        Ok(state)
    }
    fn allocate(&mut self, u: &Arc<TextureUpload>) -> Result<(Transfer, VkImageView), VkError> {
        let ctx = self.storage.ctx;
        let (buffer, bytes, _) = u.storage.frame_source(ctx)?;
        let regions = u.regions().map_err(VkError::InvalidArgument)?;
        let (ty, view_type) = match u.dimension {
            Dimension::Line => (VK_IMAGE_TYPE_1D, VK_IMAGE_VIEW_TYPE_1D),
            Dimension::Plane => (
                VK_IMAGE_TYPE_2D,
                if u.layers == 1 {
                    VK_IMAGE_VIEW_TYPE_2D
                } else {
                    VK_IMAGE_VIEW_TYPE_2D_ARRAY
                },
            ),
            Dimension::Volume(_) => (VK_IMAGE_TYPE_3D, VK_IMAGE_VIEW_TYPE_3D),
        };
        let allocation = self.storage.heap.create(&VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            imageType: ty,
            format: u.format,
            extent: u.extent(),
            mipLevels: u.levels,
            arrayLayers: u.layers,
            samples: VK_SAMPLE_COUNT_1_BIT,
            tiling: VK_IMAGE_TILING_OPTIMAL,
            usage: VK_IMAGE_USAGE_TRANSFER_DST_BIT
                | VK_IMAGE_USAGE_SAMPLED_BIT
                | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
            ..unsafe { zeroed() }
        })?;
        self.count += 1;
        self.copies += regions.len();
        self.bytes += allocation.requirements.size;
        let image = allocation.image;
        self.storage.targets.push(allocation);
        let range = VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: u.levels,
            baseArrayLayer: 0,
            layerCount: u.layers,
        };
        let info = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            image,
            viewType: view_type,
            format: u.format,
            components: sampled_mapping(u.shape.dxgi_format),
            subresourceRange: range,
            ..unsafe { zeroed() }
        };
        let mut view = 0;
        // SAFETY: shape, mapping and subresources match the allocated image.
        VkError::check("frame texture view", unsafe {
            (ctx.dev.create_image_view)(ctx.device, &info, std::ptr::null(), &mut view)
        })?;
        self.storage.views.push(view);
        Ok((
            Transfer {
                _owner: u.clone(),
                buffer,
                bytes,
                image,
                range,
                regions,
            },
            view,
        ))
    }
}

fn submit(ctx: &VkContext, batch: &[Transfer]) -> Result<(), VkError> {
    ctx.submit_one_shot(ctx.queue, |cmd| {
        let mut buffers = Vec::with_capacity(batch.len());
        let mut images = Vec::with_capacity(batch.len());
        for t in batch {
            buffers.push(VkBufferMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2,
                buffer: t.buffer,
                size: t.bytes,
                srcQueueFamilyIndex: EXTERNAL,
                dstQueueFamilyIndex: ctx.family,
                dstStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                dstAccessMask: VK_ACCESS_2_TRANSFER_READ_BIT,
                ..unsafe { zeroed() }
            });
            images.push(VkImageMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
                image: t.image,
                subresourceRange: t.range,
                srcQueueFamilyIndex: ctx.family,
                dstQueueFamilyIndex: ctx.family,
                oldLayout: VK_IMAGE_LAYOUT_UNDEFINED,
                newLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                dstStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                dstAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                ..unsafe { zeroed() }
            });
        }
        // SAFETY: the producing queue has retired. Transfers retain the source
        // storage until the single batch fence and the frame retains the views.
        unsafe {
            let mut dep = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                bufferMemoryBarrierCount: buffers.len() as u32,
                pBufferMemoryBarriers: buffers.as_ptr(),
                imageMemoryBarrierCount: images.len() as u32,
                pImageMemoryBarriers: images.as_ptr(),
                ..zeroed()
            };
            (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
            for (t, b) in batch.iter().zip(&mut images) {
                let copy = VkCopyBufferToImageInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                    srcBuffer: t.buffer,
                    dstImage: t.image,
                    dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    regionCount: t.regions.len() as u32,
                    pRegions: t.regions.as_ptr(),
                    ..zeroed()
                };
                (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy);
                b.srcStageMask = VK_PIPELINE_STAGE_2_COPY_BIT;
                b.srcAccessMask = VK_ACCESS_2_TRANSFER_WRITE_BIT;
                b.dstStageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT;
                b.dstAccessMask = VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_TRANSFER_READ_BIT;
                b.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
                b.newLayout = VK_IMAGE_LAYOUT_GENERAL;
            }
            dep.bufferMemoryBarrierCount = 0;
            dep.pBufferMemoryBarriers = std::ptr::null();
            dep.pImageMemoryBarriers = images.as_ptr();
            (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
        }
        Ok(())
    })
}

#[cfg(test)]
pub(super) fn check(
    ctx: &VkContext,
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
) -> Result<(), VkError> {
    use crate::vk::composition_test::fill_frame_buffer;
    use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
    let heap = DeviceTextureHeap::new(ctx);
    // Unaligned rows, a BC7 array with sub-block mip tails, and a volume.
    for (format, kind, w, h, n, levels, block, bpp) in [
        (29, D3D12_RESOURCE_DIMENSION_TEXTURE2D, 35, 11, 1, 5, 1, 4),
        (99, D3D12_RESOURCE_DIMENSION_TEXTURE2D, 64, 32, 3, 7, 4, 16),
        (28, D3D12_RESOURCE_DIMENSION_TEXTURE3D, 8, 8, 4, 4, 1, 4),
        (61, D3D12_RESOURCE_DIMENSION_TEXTURE1D, 257, 1, 1, 4, 1, 1),
    ] {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: kind,
            Width: w,
            Height: h,
            DepthOrArraySize: n,
            MipLevels: levels,
            Format: DXGI_FORMAT(format),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let mut total = 0;
        let transfer = TextureUpload::new(device, &desc, |n| {
            total = n as usize;
            true
        })
        .map_err(VkError::InvalidArgument)?;
        let mut regions = transfer.regions().map_err(VkError::InvalidArgument)?;
        let mut source = vec![0xee; total];
        let mut reference = Vec::new();
        for (i, r) in regions.iter_mut().enumerate() {
            let fp = transfer.footprint(i as u32).unwrap();
            let m = i % (levels as usize);
            let x = (w as usize >> m).max(1);
            let y = (h as usize >> m).max(1);
            let z = if kind == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
                (n as usize >> m).max(1)
            } else {
                1
            };
            assert_eq!(
                [
                    r.imageExtent.width,
                    r.imageExtent.height,
                    r.imageExtent.depth
                ],
                [x as u32, y as u32, z as u32]
            );
            assert_eq!(r.imageSubresource.mipLevel, m as u32);
            assert_eq!(r.imageSubresource.baseArrayLayer, i as u32 / levels as u32);
            r.bufferOffset = (reference.len() as u64).next_multiple_of(16);
            r.bufferRowLength = 0;
            reference.resize(r.bufferOffset as usize, 0u8);
            for row in 0..y.div_ceil(block) * z {
                let at = fp.Offset as usize + row * fp.Footprint.RowPitch as usize;
                for p in 0..x.div_ceil(block) * bpp {
                    let value = (i * 31 + row * 7 + p * 11) as u8;
                    source[at + p] = value;
                    reference.push(value);
                }
            }
        }
        fill_frame_buffer(device, transfer.resource(), &source)
            .map_err(VkError::InvalidArgument)?;
        let sampled = SampledImage::staged(transfer, [w as u32, h], 0);
        let mut draw = test_packet(20, vec![]);
        draw.textures = vec![sampled.clone(), sampled];
        let mut draws = [draw];
        let mut storage = FrameTextures::upload(ctx, &heap, &mut draws)?;
        assert_eq!(storage.count, 1);
        assert_eq!(storage.copies, regions.len());
        let pair = draws[0].textures[0].binding(ctx, true)?;
        assert_eq!(pair, draws[0].textures[1].binding(ctx, true)?);
        let out = storage.storage.staging.insert(ctx.create_shared_buffer(
            reference.len() as u64,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )?);
        // SAFETY: tight, aligned output ranges cover only allocated bytes.
        unsafe {
            std::ptr::write_bytes(out.mapped, 0, reference.len());
        }
        ctx.submit_one_shot(ctx.queue, |cmd| {
            unsafe {
                let copy = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    srcImage: pair.0,
                    srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                    dstBuffer: out.buffer,
                    regionCount: regions.len() as u32,
                    pRegions: regions.as_ptr(),
                    ..zeroed()
                };
                (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy);
                let b = VkMemoryBarrier2 {
                    sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                    srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                    srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    dstStageMask: VK_PIPELINE_STAGE_2_HOST_BIT,
                    dstAccessMask: VK_ACCESS_2_HOST_READ_BIT,
                    ..zeroed()
                };
                let dep = VkDependencyInfo {
                    sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                    memoryBarrierCount: 1,
                    pMemoryBarriers: &b,
                    ..zeroed()
                };
                (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
            }
            Ok(())
        })?;
        let actual = unsafe { std::slice::from_raw_parts(out.mapped, reference.len()) };
        assert_eq!(
            actual.iter().zip(&reference).position(|(a, b)| a != b),
            None,
            "mip upload format {format}"
        );
        drop(storage);
        assert_eq!(heap.images(), 0);
        println!("Vulkan frame texture verified on GPU, format {format}, {} regions", regions.len());
    }
    Ok(())
}
