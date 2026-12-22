//! Per-frame PengVIn sparse buffer. Imported buffers are upload sources only.
//! Keep each view's relative addresses. Bind only pages touched by real
//! descriptors and shader arguments, never all of a page's reserved prefix.
use super::*;
use crate::vk::{arena, context::SUBMIT, interop::MeshBuffer};
use std::collections::BTreeMap;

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
            if block.sources.is_empty() {
                cursor = cursor
                    .checked_add(size)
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
                size: size - base,
                capacity: bytes,
            });
            block.sources.push(source);
        }
        let mut copied = 0;
        let mut resident = 0;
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
                let result =
                    heap.flush_with_commit(&give, &Default::default(), &[], &stopped, |_, _| {});
                // SAFETY: same queue as Arena::new, serialized above.
                VkError::check("frame page binding", unsafe {
                    (ctx.dev.queue_wait_idle)(ctx.queue)
                })?;
                result.map_err(|v| VkError::Vulkan("frame sparse bind", v))?;
            }
            let dst = heap.buffer();
            ctx.submit_one_shot(ctx.queue, |cmd| {
                // SAFETY: sources remain pinned through the upload fence. No
                // descriptor is allowed to read the imported address afterward.
                unsafe {
                    let acquire = VkBufferMemoryBarrier2 {
                        sType: VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2,
                        srcQueueFamilyIndex: crate::vk::interop::EXTERNAL,
                        dstQueueFamilyIndex: ctx.family,
                        buffer,
                        size: block.size,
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
                        (ctx.dev.cmd_copy_buffer)(
                            cmd,
                            buffer,
                            dst,
                            copies.len() as u32,
                            copies.as_ptr(),
                        );
                    }
                    readable(ctx, cmd);
                }
                Ok(())
            })?;
            // Release this entire host allocation before binding the next.
            drop(block.sources);
        }
        Ok(Self {
            _arena: Some(heap),
            addresses,
            resident,
            copied,
        })
    }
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
    let (mut page, first) =
        FramePage::new(device, &[(0, N), (1, 260)]).map_err(VkError::InvalidArgument)?;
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
    let mut draws = [first, second].map(|source| {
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
    let geometry = Geometry::upload(ctx, &mut draws, &[4096, 8192])?;
    assert!(
        draws
            .iter()
            .all(|d| d.mesh_depth.as_ref().unwrap().resident.is_none())
    );
    let a = geometry.addresses[0].unwrap();
    let b = geometry.addresses[1].unwrap();
    assert_eq!(a.address + shared, b.address + relative);
    assert_eq!(geometry.copied, expected.len() as u64);
    assert!(geometry.resident < FramePage::HEAD);
    let heap = DeviceTextureHeap::new(ctx);
    let mut storage = Resources::new(ctx, &heap);
    let out = storage.staging.insert(ctx.create_shared_buffer(
        expected.len() as u64,
        VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
        false,
    )?);
    ctx.submit_one_shot(ctx.queue, |cmd| {
        let copies =
            [(shared, 0, N), (one, N, 260), (two, N + 260, 528)].map(|(src, dst, size)| {
                VkBufferCopy {
                    srcOffset: a.offset + src,
                    dstOffset: dst,
                    size,
                }
            });
        // SAFETY: all three source spans are backed by bound pages. Both
        // buffers survive through the fence and the output is host coherent.
        unsafe {
            (ctx.dev.cmd_copy_buffer)(cmd, a.buffer, out.buffer, 3, copies.as_ptr());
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
        "Vulkan sparse geometry verified on GPU, 2 draws, {} unique bytes",
        expected.len()
    );
    Ok(())
}
