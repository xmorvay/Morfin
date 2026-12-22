//! Per-frame PengVIn sparse buffer. Imported buffers are upload sources only.
//! Keep each view's relative addresses. Bind only pages touched by real
//! descriptors and shader arguments, never all of a page's reserved prefix.
use super::*;
use crate::vk::{arena, context::SUBMIT, interop::MeshBuffer};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

#[derive(Clone, Copy)]
pub(super) struct Address {
    buffer: VkBuffer,
    offset: u64,
    pub(super) address: u64,
    pub(super) size: u64,
    pub(super) capacity: u64,
}
type Span = (u64, u64);
struct Upload {
    sources: Vec<MeshBuffer>,
    at: u64,
    size: u64,
    inputs: Vec<Span>,
    arguments: Vec<Span>,
}
pub(super) struct Geometry {
    // The owning arena must outlive every shader using one of its addresses.
    _arena: Option<arena::Arena>,
    pub(super) addresses: Vec<Option<Address>>,
    pub(super) resident: u64,
    pub(super) copied: u64,
}

fn coalesce(mut spans: Vec<Span>, align: u64, limit: u64) -> Result<Vec<Span>, VkError> {
    if !align.is_power_of_two() {
        return Err(unsupported("sparse frame alignment"));
    }
    let mut ranges = Vec::<Span>::new();
    spans.sort_unstable();
    for (at, len) in spans {
        let end = at
            .checked_add(len)
            .and_then(|e| e.checked_next_multiple_of(align))
            .filter(|&v| len > 0 && v <= limit)
            .ok_or_else(|| unsupported("sparse frame interval"))?;
        let start = at & !(align - 1);
        if let Some((p, n)) = ranges.last_mut()
            && start <= *p + *n
        {
            *n = (*n).max(end - *p);
        } else {
            ranges.push((start, end - start));
        }
    }
    Ok(ranges)
}

impl Geometry {
    pub(super) fn upload(
        ctx: &VkContext,
        draws: &mut [DirectDraw],
        sizes: &[usize],
    ) -> Result<Self, VkError> {
        let mut addresses = vec![None; draws.len()];
        if !draws
            .iter()
            .any(|d| d.mesh_depth.as_ref().is_some_and(|m| m.resident.is_some()))
        {
            return Ok(Self {
                _arena: None,
                addresses,
                resident: 0,
                copied: 0,
            });
        }
        let heap = ctx.arena()?;
        let page = heap.page();
        if heap.origin() != 0 || !page.is_power_of_two() {
            return Err(unsupported("frame arena origin or alignment"));
        }
        let mut blocks = BTreeMap::new();
        let mut cursor = 0u64;
        for (i, d) in draws.iter_mut().enumerate() {
            let Some(source) = d.mesh_depth.as_mut().and_then(|m| m.resident.take()) else {
                continue;
            };
            // The capture fence retired before this worker began. Two views
            // of the same allocation must map to the same Vulkan address.
            let (buffer, size, base) = source.frame_source(ctx)?;
            let bytes = sizes[i] as u64;
            if bytes == 0 {
                continue;
            }
            if source.limits(ctx, sizes[i]).is_none() {
                return Err(unsupported("frame argument range"));
            }
            let block = blocks.entry(buffer).or_insert_with(|| Upload {
                sources: Vec::new(),
                at: cursor,
                size,
                inputs: Vec::new(),
                arguments: Vec::new(),
            });
            let logical = size + source.feed.as_ref().map_or(0, |s| s.bytes);
            if block.sources.is_empty() {
                cursor = cursor
                    .checked_add(logical)
                    .and_then(|end| end.checked_next_multiple_of(page))
                    .filter(|&end| end <= heap.span())
                    .ok_or_else(|| unsupported("frame geometry virtual extent"))?;
            }
            block.inputs.extend(source.frame_intervals());
            block.arguments.push((base, bytes));
            let offset = block.at + base;
            addresses[i] = Some(Address {
                buffer: heap.buffer(),
                offset,
                address: heap.base() + offset,
                size: logical - base,
                capacity: bytes,
            });
            block.sources.push(source);
        }
        let mut copied = 0;
        let mut resident = 0;
        // Aliased pages use PengVIn's pool identity. Two shader bindings
        // may have different base addresses but use one physical tile.
        let mut copied_tiles = HashSet::new();
        let mut held: BTreeMap<VkBuffer, (Arc<MeshBuffer>, u64, Vec<VkBufferCopy>)> =
            BTreeMap::new();
        for (buffer, block) in blocks {
            let limit = block.size.next_multiple_of(page);
            let inputs = coalesce(block.inputs, 4, block.size)?;
            let pages = coalesce(
                inputs.iter().copied().chain(block.arguments).collect(),
                page,
                limit,
            )?;
            let mut give = Vec::new();
            for (start, n) in pages {
                heap.map(block.at + start, n);
                give.push((block.at + start, n));
                resident += n;
            }
            let mut pools = HashMap::new();
            if let Some(feed) = block.sources[0].feed.as_ref() {
                let tiles = feed
                    .tiles
                    .get()
                    .ok_or_else(|| unsupported("unpublished frame heap"))?;
                if page != crate::vk::interop::FrameFeed::PAGE
                    || block.size % page != 0
                    || tiles.len() as u64 != feed.bytes.div_ceil(page)
                {
                    return Err(unsupported("frame heap page alignment"));
                }
                let start = block.at + block.size;
                let span = feed.bytes.next_multiple_of(page);
                heap.map(start, span);
                give.push((start, span));
                for (i, tile) in tiles.iter().enumerate() {
                    let (src, n, _) = tile.source.frame_source(ctx)?;
                    let offset = tile.offset;
                    if offset % page != 0 || offset.checked_add(page).is_none_or(|v| v > n) {
                        return Err(unsupported("frame heap tile extent"));
                    }
                    let dest = start + i as u64 * page;
                    let id = arena::PoolPage { pool: src, offset };
                    pools.insert(dest / page, id);
                    if copied_tiles.insert(id) {
                        resident += page;
                        let bytes = (feed.bytes - i as u64 * page).min(page);
                        copied += bytes;
                        let (_, _, parts) = held
                            .entry(src)
                            .or_insert_with(|| (tile.source.clone(), n, Vec::new()));
                        if let Some(last) = parts.last_mut()
                            && last.srcOffset + last.size == offset
                            && last.dstOffset + last.size == dest
                        {
                            last.size += bytes;
                        } else {
                            parts.push(VkBufferCopy {
                                srcOffset: offset,
                                dstOffset: dest,
                                size: bytes,
                            });
                        }
                    }
                }
            }
            let copies = inputs
                .into_iter()
                .map(|(src, size)| {
                    copied += size;
                    VkBufferCopy {
                        srcOffset: src,
                        dstOffset: block.at + src,
                        size,
                    }
                })
                .collect::<Vec<_>>();
            // Host submission also uses this graphics queue. The sparse bind
            // must finish before its copy, even when binding fails mid-plan.
            {
                let _lock = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
                let stopped = |send: &mut dyn FnMut(&[(VkSemaphore, u64)])| {
                    send(&[]);
                    Ok(())
                };
                let result = heap.flush_with_commit(&give, &pools, &[], &stopped, |_, _| {});
                // SAFETY: same queue as Arena::new, serialized above.
                VkError::check("frame page binding", unsafe {
                    (ctx.dev.queue_wait_idle)(ctx.queue)
                })?;
                result.map_err(|v| VkError::Vulkan("frame sparse bind", v))?;
            }
            let dst = heap.buffer();
            copy_batch(ctx, buffer, block.size, dst, &copies)?;
            // Release this entire host allocation before binding the next.
            drop(block.sources);
        }
        for (buffer, (_owner, size, parts)) in held {
            copy_batch(ctx, buffer, size, heap.buffer(), &parts)?;
        }
        Ok(Self {
            _arena: Some(heap),
            addresses,
            resident,
            copied,
        })
    }
}
fn copy_batch(
    ctx: &VkContext,
    buffer: VkBuffer,
    size: u64,
    dst: VkBuffer,
    copies: &[VkBufferCopy],
) -> Result<(), VkError> {
    ctx.submit_one_shot(ctx.queue, |cmd| {
        // SAFETY: sources remain pinned through the upload fence. No
        // descriptor is allowed to read the imported address afterward.
        unsafe {
            let acquire = VkBufferMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2,
                srcQueueFamilyIndex: crate::vk::interop::EXTERNAL,
                dstQueueFamilyIndex: ctx.family,
                buffer,
                size,
                dstStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                dstAccessMask: VK_ACCESS_2_TRANSFER_READ_BIT,
                ..zeroed()
            };
            let dep = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                bufferMemoryBarrierCount: 1,
                pBufferMemoryBarriers: &acquire,
                ..zeroed()
            };
            (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
            if !copies.is_empty() {
                (ctx.dev.cmd_copy_buffer)(cmd, buffer, dst, copies.len() as u32, copies.as_ptr());
            }
            readable(ctx, cmd);
        }
        Ok(())
    })
}
fn readable(ctx: &VkContext, cmd: VkCommandBuffer) {
    // SAFETY: recorded after the last transfer into these device-local pages.
    unsafe {
        let sync = VkMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
            srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
            dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            dstAccessMask: VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_TRANSFER_READ_BIT,
            ..zeroed()
        };
        let dep = VkDependencyInfo {
            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            memoryBarrierCount: 1,
            pMemoryBarriers: &sync,
            ..zeroed()
        };
        (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
    }
}
impl Address {
    pub(super) fn upload(
        self,
        ctx: &VkContext,
        cmd: VkCommandBuffer,
        src: VkBuffer,
        at: u64,
        size: u64,
    ) {
        let copy = VkBufferCopy {
            srcOffset: at,
            dstOffset: self.offset,
            size,
        };
        // SAFETY: capacities were checked before recording, pages are bound
        // and the draw's upload buffer remains alive through the frame fence.
        unsafe {
            (ctx.dev.cmd_copy_buffer)(cmd, src, self.buffer, 1, &copy);
        }
        readable(ctx, cmd);
    }
}
#[test]
fn sparse_ranges_keep_gaps_and_merge_aliases() {
    assert_eq!(
        coalesce(
            vec![(4096, 1), (4096, 7), (4097, 4), (50, 1), (24576, 5)],
            4096,
            32768
        )
        .unwrap(),
        vec![(0, 8192), (24576, 4096)]
    );
    assert!(coalesce(vec![(u64::MAX - 1, 5)], 4, u64::MAX).is_err());
    assert!(coalesce(vec![(4095, 2)], 4, 4096).is_err());
}

// A real page with a shared geometry range and two private draw payloads.
// Verify after dropping the page and consuming both imported references.
#[cfg(test)]
pub(super) fn check(
    ctx: &VkContext,
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
) -> Result<(), VkError> {
    use crate::vk::{composition_test::fill_frame_buffer, interop::FramePage};
    const N: u64 = (1 << 20) + 4;
    let plan = [(0, N), (1, 260)];
    let (mut page, first) = FramePage::new(device, &plan).map_err(VkError::InvalidArgument)?;
    let mut second = page.next_draw(&[(2, N, Some(0)), (3, 528, None)]).unwrap();
    let (shared, _) = first.destination(0).unwrap();
    let (one, _) = first.destination(1).unwrap();
    let (two, _) = second.destination(3).unwrap();
    assert!(second.destination(2).is_none());
    assert!(second.frame_subview(4, 2, 4, 16).is_err());
    assert!(second.frame_subview(4, 2, 16, N).is_err());
    second.frame_subview(4, 2, 16, 1024).unwrap();
    assert!(second.destination(4).is_none());
    assert_eq!(
        second.region(4),
        Some((second.region(2).unwrap().0 + 16, 1024))
    );
    assert!(second.frame_subview(4, 2, 16, 1024).is_err());
    let relative = second.region(2).unwrap().0;
    let mut bytes = vec![0u8; (one + 260) as usize];
    let mut expected = Vec::new();
    for (k, (at, n)) in [(shared, N), (one, 260), (two, 528)]
        .into_iter()
        .enumerate()
    {
        let range = &mut bytes[at as usize..(at + n) as usize];
        for (i, b) in range.iter_mut().enumerate() {
            *b = ((i * 17 + i / 251 + 13 * k + 1) % 251) as u8;
        }
        expected.extend_from_slice(range);
    }
    fill_frame_buffer(device, first.resource(), &bytes).map_err(VkError::InvalidArgument)?;
    drop(bytes);
    drop(page);
    // Two independent command lists. The first tile is unchanged, the
    // second is replaced. Re-read both virtual mappings after all binds.
    use crate::vk::interop::{FrameFeed, FrameTile};
    let tile = FrameFeed::PAGE;
    let input = Arc::new(MeshBuffer::transfer(device, 3 * tile).map_err(VkError::InvalidArgument)?);
    let pattern = (0..3 * tile)
        .map(|i| (i / tile * 81 + i % 61) as u8)
        .collect::<Vec<_>>();
    fill_frame_buffer(device, input.resource(), &pattern).map_err(VkError::InvalidArgument)?;
    let stream_draw = |last| {
        let feed = Arc::new(if last == 2 {
            FrameFeed::window(2 * tile, 16, 2 * tile - 32).map_err(VkError::InvalidArgument)?
        } else {
            FrameFeed::new(2 * tile)
        });
        let tiles = [0, last].map(|i| FrameTile {
            source: input.clone(),
            offset: i * tile,
        });
        assert!(feed.tiles.set(tiles.into()).is_ok());
        FramePage::new_with_feed(device, &[(2, 256)], Some((2, feed)))
            .map(|p| p.1)
            .map_err(VkError::InvalidArgument)
    };
    let third = stream_draw(1)?;
    let mut fourth = stream_draw(2)?;
    let (at, n) = fourth.region(2).unwrap();
    assert_eq!(u64::from(n), 2 * tile - 32);
    assert_eq!(at % tile, 16);
    fourth.frame_subview(5, 2, 16, 1024).unwrap();
    assert_eq!(fourth.region(5), Some((at + 16, 1024)));
    // Read whole tiles to verify the shader's subview did not change
    // the bytes shared with the full-width range on another list.
    let extra = [third.region(2).unwrap().0, at - 16];
    let mut draws = [first, second, third, fourth].map(|source| {
        let mut d = test_packet(20, vec![]);
        d.mesh_depth = Some(MeshDepth {
            colors: vec![28; 6],
            groups: 1,
            resident: Some(source),
            planes: None,
            following: vec![],
            previous: vec![],
        });
        d
    });
    let geometry = Geometry::upload(ctx, &mut draws, &[4096, 8192, 4096, 4096])?;
    assert!(
        draws
            .iter()
            .all(|d| d.mesh_depth.as_ref().unwrap().resident.is_none())
    );
    let a = geometry.addresses[0].unwrap();
    let b = geometry.addresses[1].unwrap();
    assert_eq!(a.address + shared, b.address + relative);
    let prefix = expected.len() as u64;
    assert_eq!(geometry.copied, prefix + 3 * tile);
    expected.extend_from_slice(&pattern[..2 * tile as usize]);
    expected.extend_from_slice(&pattern[..tile as usize]);
    expected.extend_from_slice(&pattern[2 * tile as usize..]);
    assert!(geometry.resident < FramePage::head(&plan));
    let heap = DeviceTextureHeap::new(ctx);
    let mut storage = Resources::new(ctx, &heap);
    let out = storage.staging.insert(ctx.create_shared_buffer(
        expected.len() as u64,
        VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
        false,
    )?);
    ctx.submit_one_shot(ctx.queue, |cmd| {
        let copies = [
            (a.offset + shared, 0, N),
            (a.offset + one, N, 260),
            (a.offset + two, N + 260, 528),
            (
                geometry.addresses[2].unwrap().offset + extra[0],
                prefix,
                2 * tile,
            ),
            (
                geometry.addresses[3].unwrap().offset + extra[1],
                prefix + 2 * tile,
                2 * tile,
            ),
        ]
        .map(|(src, dst, size)| VkBufferCopy {
            srcOffset: src,
            dstOffset: dst,
            size,
        });
        // SAFETY: all source spans are backed by bound pages. Both
        // buffers survive through the fence and the output is host coherent.
        unsafe {
            (ctx.dev.cmd_copy_buffer)(
                cmd,
                a.buffer,
                out.buffer,
                copies.len() as u32,
                copies.as_ptr(),
            );
            let barrier = VkMemoryBarrier2 {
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
                pMemoryBarriers: &barrier,
                ..zeroed()
            };
            (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
        }
        Ok(())
    })?;
    // SAFETY: the submission and its host barrier have completed.
    let actual = unsafe { std::slice::from_raw_parts(out.mapped, expected.len()) };
    assert_eq!(actual.iter().zip(&expected).position(|(a, b)| a != b), None);
    println!(
        "Vulkan sparse geometry verified on GPU, 4 draws, {} unique bytes",
        geometry.copied
    );
    Ok(())
}
