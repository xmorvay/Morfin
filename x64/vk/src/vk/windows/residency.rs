//! Exercise PengVIn's sparse page allocator and address rebasing on the selected adapter.
use super::{VkContext, VkError, arena, context::Result, ffi::*};
use std::ptr::null;

impl VkContext {
    /// Bind just two pages near the end of the guest's virtual address range.
    /// The test uses 64-bit offsets and verifies both pages byte for byte.
    pub fn verify_residency(&self) -> Result<(u64, u64)> {
        let arena = self.arena()?;
        let page = arena.page();
        if page > 16 << 20 || page == 0 || !page.is_multiple_of(4) {
            return Err(VkError::Unsupported(format!("sparse page length {page}")));
        }
        let at = arena.span() - 2 * page;
        let len = page * 2;
        let host = VK_MEMORY_PROPERTY_HOST_COHERENT_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT;
        let staging = self.create_shared_buffer(
            2 * len,
            VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            host,
            false,
        )?;
        let result = (|| {
            arena.map(at, len);
            let stopped = |send: &mut dyn FnMut(&[(VkSemaphore, u64)])| {
                send(&[]);
                Ok(())
            };
            arena
                .flush_with_commit(&[(at, len)], &Default::default(), &[], &stopped, |_, _| {})
                .map_err(|e| VkError::Vulkan("sparse bind", e))?;
            // The graphics and bind queue are the same and have no other users in this check.
            VkError::check("wait for sparse binding", unsafe {
                (self.dev.queue_wait_idle)(self.queue)
            })?;
            let pattern = |i: usize| (i.wrapping_mul(31) ^ (i >> 8) ^ (i >> 16)) as u8;
            // SAFETY: only host writes while the queue is idle. Readback uses the other half.
            unsafe {
                let src = std::slice::from_raw_parts_mut(staging.mapped, len as usize);
                for (i, b) in src.iter_mut().enumerate() {
                    *b = pattern(i);
                }
            }
            self.submit_one_shot(self.queue, |cmd| {
                // SAFETY: both target pages are bound. The return copy follows a transfer barrier.
                unsafe {
                    let barrier = |stage, access| {
                        let b = VkMemoryBarrier2 {
                            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                            pNext: null(),
                            srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                            srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                            dstStageMask: stage,
                            dstAccessMask: access,
                        };
                        let dep = VkDependencyInfo {
                            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                            memoryBarrierCount: 1,
                            pMemoryBarriers: &b,
                            ..std::mem::zeroed()
                        };
                        (self.dev.cmd_pipeline_barrier2)(cmd, &dep);
                    };
                    let write = VkBufferCopy {
                        srcOffset: 0,
                        dstOffset: at,
                        size: len,
                    };
                    (self.dev.cmd_copy_buffer)(cmd, staging.buffer, arena.buffer(), 1, &write);
                    barrier(VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_READ_BIT);
                    let read = VkBufferCopy {
                        srcOffset: at,
                        dstOffset: len,
                        size: len,
                    };
                    (self.dev.cmd_copy_buffer)(cmd, arena.buffer(), staging.buffer, 1, &read);
                    barrier(VK_PIPELINE_STAGE_2_HOST_BIT, VK_ACCESS_2_HOST_READ_BIT);
                }
                Ok(())
            })?;
            // SAFETY: queue completion and the host barrier make these coherent bytes readable.
            let read = unsafe {
                std::slice::from_raw_parts(staging.mapped.add(len as usize), len as usize)
            };
            if let Some(i) = read.iter().enumerate().position(|(i, &b)| b != pattern(i)) {
                return Err(VkError::Unsupported(format!(
                    "sparse readback mismatch at byte {i}"
                )));
            }
            arena.unmap(at, len);
            arena
                .flush_with_commit(&[], &Default::default(), &[], &stopped, |_, _| {})
                .map_err(|e| VkError::Vulkan("sparse retire", e))?;
            Ok((arena::SPAN, len))
        })();
        // SAFETY: on both failure and success drain pending sparse operations before Drop releases the clock and memory.
        let idle = VkError::check("wait for sparse retirement", unsafe {
            (self.dev.queue_wait_idle)(self.queue)
        });
        self.destroy_buffer_alloc(staging);
        idle?;
        result
    }
}

impl VkContext {
    /// Stream two complete sets of mipmapped textures through the same pool and then
    /// ask the allocator to return its empty blocks to the driver under pressure.
    pub fn verify_texture_reuse(&self) -> Result<(u64, u64, u64)> {
        use super::texture_heap::DeviceTextureHeap;
        let pool = DeviceTextureHeap::new(self);
        let calls = pool.driver_calls();
        use super::texture_heap::probe::{Texture, verify_mips};
        const BATCH: u64 = 16;
        let batch = |seed| -> Result<_> {
            let mut live = Vec::new();
            let mut result = Ok(());
            for i in 0..BATCH {
                let texture = Texture {
                    format: (i % 3) as usize,
                    width: 1024,
                    height: 1024,
                    mips: 11,
                };
                match pool.create(&texture.info()) {
                    Ok(image) => live.push((texture, image)),
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
            }
            if result.is_ok() {
                result = verify_mips(self, &live.iter().collect::<Vec<_>>(), seed);
            }
            let stats = pool.stats();
            for (_, image) in live {
                pool.destroy(image);
            }
            result.map(|()| stats)
        };
        let first = batch(0x7e47)?;
        let allocated = calls.allocated();
        let second = batch(0xbeef)?;
        if allocated == 0
            || first.own != 0
            || second.used_bytes != first.used_bytes
            || calls.allocated() != allocated
            || pool.images() != 0
        {
            return Err(VkError::Unsupported(
                "mipmapped texture blocks were not reused".into(),
            ));
        }
        for heap in 0..self.memory_properties.memoryHeapCount {
            while pool.trim_one(heap, true) {}
        }
        if calls.freed() != allocated || pool.stats().blocks != 0 {
            return Err(VkError::Unsupported(
                "empty texture blocks were not released".into(),
            ));
        }
        Ok((BATCH * 2, allocated, first.block_bytes))
    }
}

// Vulkan's opaque image tail is a single allocation for the smallest levels.
// Use the adapter's tail layout, not the guest's texture offsets.
#[repr(C)]
struct OpaqueBinds {
    image: VkImage,
    count: u32,
    binds: *const VkSparseMemoryBind,
}

// Vulkan's VkSparseImageMemoryBind and VkSparseImageMemoryBindInfo.
// The more detailed levels are tiled, not opaque byte ranges.
#[repr(C)]
struct Tile {
    subresource: VkImageSubresource,
    offset: VkOffset3D,
    extent: VkExtent3D,
    memory: VkDeviceMemory,
    offset_bytes: VkDeviceSize,
    flags: VkFlags,
}
#[repr(C)]
struct TileBinds {
    image: VkImage,
    count: u32,
    tiles: *const Tile,
}

impl VkContext {
    /// Exercise the permanent low-detail levels, then stream one level in and
    /// out. Copy and read back every resident level at each step.
    /// Called before the presenter starts, with exclusive use of the queue.
    pub fn verify_sparse_texture(&self) -> Result<Option<(u32, u64, u64, u64)>> {
        if !self.sparse_images {
            return Ok(None);
        }
        let texture = super::texture_heap::probe::Texture {
            format: 2,
            width: 4096,
            height: 4096,
            mips: 13,
        };
        let mut info = texture.info();
        info.flags = VK_IMAGE_CREATE_SPARSE_BINDING_BIT | VK_IMAGE_CREATE_SPARSE_RESIDENCY_BIT;
        // SAFETY: the device, image and bind array remain alive until the queue is idle.
        unsafe {
            let Some(bind): Option<PFN_vkQueueBindSparse> = load_device_fn(
                self.inst.fns.get_device_proc_addr,
                self.device,
                c"vkQueueBindSparse",
            ) else {
                return Ok(None);
            };
            let mut props = VkImageFormatProperties::default();
            let status = (self.inst.fns.get_physical_device_image_format_properties)(
                self.physical,
                info.format,
                info.imageType,
                info.tiling,
                info.usage,
                info.flags,
                &mut props,
            );
            if status != VK_SUCCESS
                || props.maxMipLevels < info.mipLevels
                || props.maxExtent.width < info.extent.width
                || props.maxExtent.height < info.extent.height
            {
                return Ok(None);
            }
            let mut image = VK_NULL_HANDLE;
            VkError::check(
                "create sparse BC7 image",
                (self.dev.create_image)(self.device, &info, null(), &mut image),
            )?;
            let mut memory = VK_NULL_HANDLE;
            let mut detail = VK_NULL_HANDLE;
            let result = (|| {
                let mut count = 0;
                let query = self.dev.get_image_sparse_memory_requirements;
                query(self.device, image, &mut count, std::ptr::null_mut());
                if count == 0 {
                    return Ok(None);
                }
                let mut reqs = vec![VkSparseImageMemoryRequirements::default(); count as usize];
                query(self.device, image, &mut count, reqs.as_mut_ptr());
                // Skip drivers that also require separate metadata binds.
                if count != 1 {
                    return Ok(None);
                }
                let Some(tail) = reqs[..count as usize].iter().find(|r| {
                    r.formatProperties.aspectMask == VK_IMAGE_ASPECT_COLOR_BIT
                        && r.imageMipTailSize > 0
                }) else {
                    return Ok(None);
                };
                let mut req = VkMemoryRequirements::default();
                (self.dev.get_image_memory_requirements)(self.device, image, &mut req);
                let bytes = tail.imageMipTailSize;
                if tail
                    .imageMipTailOffset
                    .checked_add(bytes)
                    .is_none_or(|end| end > req.size)
                    || bytes >= req.size
                    || tail.imageMipTailFirstLod >= info.mipLevels
                {
                    return Ok(None);
                }
                let Some(kind) = self.find_memory_type(
                    req.memoryTypeBits,
                    VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                    0,
                ) else {
                    return Ok(None);
                };
                let first = tail.imageMipTailFirstLod;
                let Some(level) = first.checked_sub(1) else {
                    return Ok(None);
                };
                let block = tail.formatProperties.imageGranularity;
                let width = (info.extent.width >> level).max(1);
                let height = (info.extent.height >> level).max(1);
                if block.width == 0 || block.height == 0 || block.depth != 1 || req.alignment == 0 {
                    return Ok(None);
                }
                let tile_count = u64::from(width.div_ceil(block.width))
                    * u64::from(height.div_ceil(block.height));
                let Some(extra) = req
                    .alignment
                    .checked_mul(tile_count)
                    .filter(|&n| n <= req.size - bytes)
                else {
                    return Ok(None);
                };
                let alloc = VkMemoryAllocateInfo {
                    sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                    pNext: null(),
                    allocationSize: bytes,
                    memoryTypeIndex: kind,
                };
                VkError::check(
                    "allocate BC7 mip tail",
                    (self.dev.allocate_memory)(self.device, &alloc, null(), &mut memory),
                )?;
                for page in [memory, VK_NULL_HANDLE] {
                    let range = VkSparseMemoryBind {
                        resourceOffset: tail.imageMipTailOffset,
                        size: bytes,
                        memory: page,
                        memoryOffset: 0,
                        flags: 0,
                    };
                    let opaque = OpaqueBinds {
                        image,
                        count: 1,
                        binds: &range,
                    };
                    let mut batch: VkBindSparseInfo = std::mem::zeroed();
                    batch.sType = VK_STRUCTURE_TYPE_BIND_SPARSE_INFO;
                    batch.imageOpaqueBindCount = 1;
                    batch.pImageOpaqueBinds = (&raw const opaque).cast();
                    VkError::check(
                        "bind BC7 mip tail",
                        bind(self.queue, 1, &batch, VK_NULL_HANDLE),
                    )?;
                    VkError::check("wait on BC7 bind", (self.dev.queue_wait_idle)(self.queue))?;
                    if page == VK_NULL_HANDLE {
                        break;
                    }
                    let verify = |lod, seed| {
                        super::texture_heap::probe::verify_sparse_levels(
                            self, image, texture, lod, seed,
                        )
                    };
                    verify(first, 0x0bc7)?;
                    let detail_alloc = VkMemoryAllocateInfo {
                        allocationSize: extra,
                        ..alloc
                    };
                    VkError::check(
                        "allocate sparse BC7 detail",
                        (self.dev.allocate_memory)(self.device, &detail_alloc, null(), &mut detail),
                    )?;
                    for mem in [detail, VK_NULL_HANDLE] {
                        let tile = Tile {
                            subresource: VkImageSubresource {
                                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                                mipLevel: level,
                                arrayLayer: 0,
                            },
                            offset: VkOffset3D { x: 0, y: 0, z: 0 },
                            extent: VkExtent3D {
                                width,
                                height,
                                depth: 1,
                            },
                            memory: mem,
                            offset_bytes: 0,
                            flags: 0,
                        };
                        let bind_tiles = TileBinds {
                            image,
                            count: 1,
                            tiles: &tile,
                        };
                        let batch = VkBindSparseInfo {
                            sType: VK_STRUCTURE_TYPE_BIND_SPARSE_INFO,
                            imageBindCount: 1,
                            pImageBinds: (&raw const bind_tiles).cast(),
                            ..std::mem::zeroed()
                        };
                        VkError::check(
                            "change BC7 detail",
                            bind(self.queue, 1, &batch, VK_NULL_HANDLE),
                        )?;
                        VkError::check(
                            "wait on BC7 detail",
                            (self.dev.queue_wait_idle)(self.queue),
                        )?;
                        if mem != VK_NULL_HANDLE {
                            verify(level, 0xde71)?;
                        } else {
                            (self.dev.free_memory)(self.device, detail, null());
                            detail = VK_NULL_HANDLE;
                            verify(first, 0xdead)?;
                        }
                    }
                }
                Ok(Some((first, bytes, extra, req.size)))
            })();
            (self.dev.destroy_image)(self.device, image, null());
            if detail != VK_NULL_HANDLE {
                (self.dev.free_memory)(self.device, detail, null());
            }
            if memory != VK_NULL_HANDLE {
                (self.dev.free_memory)(self.device, memory, null());
            }
            result
        }
    }
}
