//! One-shot D3D12 to Vulkan handoff for large mesh SRVs. The first part of
//! the buffer holds small, relocated shader arguments uploaded by Vulkan.
//! The second part holds geometry copied by the original D3D12 command list.
//! The host submits this buffer for replay only after that list retires.
use super::*;
use std::mem::zeroed;

const PREFIX: u64 = 4 * 1024 * 1024;
const LIMIT: u64 = 256 * 1024 * 1024;
const ALIGN: u64 = 256;
// A table consumes one shader register but can name many resources.
// Do not increase the number of push constants or the VRAM budget.
pub const MAX_MESH_INPUTS: usize = 64;

#[derive(Clone)]
struct Range {
    alias: bool,
    slot: usize,
    offset: u64,
    len: u32,
}
fn ranges(sources: &[(usize, u64)]) -> Result<(Vec<Range>, u64)> {
    ranges_with_budget(sources, LIMIT)
}

fn ranges_with_budget(sources: &[(usize, u64)], budget: u64) -> Result<(Vec<Range>, u64)> {
    let mut cursor = PREFIX;
    let mut ranges = Vec::<Range>::new();
    if sources.is_empty() || sources.len() > MAX_MESH_INPUTS {
        return Err("mesh buffer count".into());
    }
    for &(slot, n) in sources {
        if n == 0 || n > LIMIT || slot >= MAX_MESH_INPUTS || ranges.iter().any(|r| r.slot == slot) {
            return Err("invalid mesh range".into());
        }
        ranges.push(Range {
            alias: false,
            slot,
            offset: cursor,
            len: n as u32,
        });
        cursor = (cursor + n).next_multiple_of(ALIGN);
        if cursor > PREFIX + budget {
            return Err("mesh buffer too large".into());
        }
    }
    Ok((ranges, cursor.next_multiple_of(65536)))
}

// The first draw owns the allocation and imports it exactly once. Each
// member in this submission addresses a separate 1 MiB window inside the
// existing prefix. The upper 256 KiB holds its private D3D12 arguments.
const WINDOW: u64 = PREFIX / 4;
const UPLOAD: u64 = WINDOW * 3 / 4;

fn member_ranges(
    leader: &[Range],
    member: usize,
    plan: &[(usize, u64, Option<usize>)],
) -> Option<Vec<Range>> {
    if !(1..4).contains(&member) || plan.is_empty() || plan.len() > MAX_MESH_INPUTS {
        return None;
    }
    let base = member as u64 * WINDOW;
    let mut tail = UPLOAD;
    let mut output = Vec::<Range>::with_capacity(plan.len());
    let mut reused = 0;
    for &(slot, len, mapped) in plan {
        if slot >= MAX_MESH_INPUTS
            || len == 0
            || len > LIMIT
            || output.iter().any(|r| r.slot == slot)
        {
            return None;
        }
        let offset = if let Some(parent) = mapped {
            let r = leader
                .iter()
                .find(|r| r.slot == parent && u64::from(r.len) == len)?;
            reused += len;
            r.offset.checked_sub(base)?
        } else {
            let cursor = tail;
            tail = (cursor + len).next_multiple_of(ALIGN);
            if tail > WINDOW {
                return None;
            }
            cursor
        };
        output.push(Range {
            alias: false,
            slot,
            offset,
            len: len as u32,
        });
    }
    (reused >= WINDOW).then_some(output)
}

// A page belongs to one immutable interval of one recording. The private
// area grows from the front. Every window sees the same large geometry
// above it, addressed relative to the shader's own arena base.
// A new epoch always allocates a physical D3D staging buffer, even if
// it contains only one mesh. Keep that cost bounded. Full pages roll
// over in next_draw and still share their sparse geometry generations.
const SMALL_HEAD: u64 = 8 * 1024 * 1024;
const LARGE_HEAD: u64 = 20 * 1024 * 1024;
struct PageState {
    head: u64,
    acquired: std::sync::atomic::AtomicBool,
}
const ARGUMENTS: u64 = 256 * 1024;
/// One shader-visible view of a changing heap. Every tile names the
/// generation of bytes that was current when the producer ran.
pub struct FrameFeed {
    pub bytes: u64,
    skip: u64,
    length: u64,
    pub tiles: std::sync::OnceLock<Vec<FrameTile>>,
}
#[derive(Clone)]
pub struct FrameTile {
    pub source: std::sync::Arc<MeshBuffer>,
    pub offset: u64,
}
impl FrameFeed {
    pub const PAGE: u64 = 65536;
    pub fn new(bytes: u64) -> Self {
        Self {
            bytes,
            skip: 0,
            length: bytes,
            tiles: Default::default(),
        }
    }
    pub fn window(bytes: u64, skip: u64, length: u64) -> Result<Self> {
        if bytes > LIMIT
            || bytes % 4 != 0
            || skip >= Self::PAGE
            || skip % 16 != 0
            || length == 0
            || length % 4 != 0
            || skip.checked_add(length).is_none_or(|n| n > bytes)
        {
            return Err("invalid heap window".into());
        }
        Ok(Self {
            skip,
            length,
            ..Self::new(bytes)
        })
    }
}
#[test]
fn descriptor_preserves_partial_first_and_last_heap_pages() {
    let on = FrameFeed::window(131072, 16, 65540).unwrap();
    assert_eq!((on.bytes, on.skip, on.length), (131072, 16, 65540));
    assert!(FrameFeed::window(65536, 16, 65536).is_err());
    assert!(FrameFeed::window(65536, 4, 4096).is_err());
    assert!(FrameFeed::window(65536, 16, u64::MAX - 3).is_err());
}
pub struct FramePage {
    seed: MeshBuffer,
    cursor: u64,
}

fn carve(
    head: u64,
    seed: &[Range],
    start: u64,
    plan: &[(usize, u64, Option<usize>)],
) -> Option<(Vec<Range>, u64)> {
    if plan.is_empty() || plan.len() > MAX_MESH_INPUTS || start % ALIGN != 0 {
        return None;
    }
    let mut cursor = start.checked_add(ARGUMENTS)?;
    let mut ranges = Vec::<Range>::new();
    let mut saved = 0;
    for &(slot, len, source) in plan {
        if len == 0
            || len > LIMIT
            || slot >= MAX_MESH_INPUTS
            || ranges.iter().any(|v| v.slot == slot)
        {
            return None;
        }
        let offset = if let Some(parent) = source {
            let r = seed
                .iter()
                .find(|r| r.slot == parent && u64::from(r.len) == len && r.offset >= head)?;
            saved += len;
            r.offset.checked_sub(start)?
        } else {
            let pos = cursor;
            cursor = cursor.checked_add(len)?.checked_next_multiple_of(ALIGN)?;
            pos.checked_sub(start)?
        };
        ranges.push(Range {
            alias: false,
            slot,
            offset,
            len: len as u32,
        });
    }
    (cursor <= head && saved >= 1024 * 1024).then_some((ranges, cursor))
}
impl FramePage {
    pub fn new(device: &ID3D12Device, sources: &[(usize, u64)]) -> Result<(Self, MeshBuffer)> {
        Self::new_with_feed(device, sources, None)
    }
    pub fn new_with_feed(
        device: &ID3D12Device,
        sources: &[(usize, u64)],
        feed: Option<(usize, std::sync::Arc<FrameFeed>)>,
    ) -> Result<(Self, MeshBuffer)> {
        let head = Self::head(sources);
        let (mut ranges, size) = ranges_with_budget(sources, MeshBuffer::PROBE_BYTES)?;
        for r in &mut ranges {
            r.offset += head - PREFIX;
        }
        let mut seed = MeshBuffer::geometry(device, (ranges, size + head - PREFIX))?;
        if let Some((slot, stream)) = feed {
            if stream.bytes == 0 || stream.bytes > LIMIT || stream.bytes % 4 != 0 {
                return Err("invalid frame heap range".into());
            }
            let r = seed
                .ranges
                .iter_mut()
                .find(|r| r.slot == slot && r.len == 256)
                .ok_or("missing frame heap slot")?;
            r.offset = seed.storage.size + stream.skip;
            r.len = stream.length as u32;
            r.alias = true;
            seed.feed = Some(stream);
        }
        seed.page = Some(std::sync::Arc::new(PageState {
            head,
            acquired: Default::default(),
        }));
        let first = MeshBuffer {
            storage: seed.storage.clone(),
            base: 0,
            ranges: seed.ranges.clone(),
            feed: seed.feed.clone(),
            page: seed.page.clone(),
        };
        Ok((
            Self {
                seed,
                cursor: ARGUMENTS,
            },
            first,
        ))
    }
    pub fn next_draw(&mut self, plan: &[(usize, u64, Option<usize>)]) -> Option<MeshBuffer> {
        let (ranges, next) = carve(
            self.seed.page.as_ref()?.head,
            &self.seed.ranges,
            self.cursor,
            plan,
        )?;
        let base = std::mem::replace(&mut self.cursor, next);
        Some(MeshBuffer {
            storage: self.seed.storage.clone(),
            base,
            ranges,
            feed: self.seed.feed.clone(),
            page: self.seed.page.clone(),
        })
    }
    // When the feed is the only large range, the next page reuses its
    // tiles. Keep more draws together if rollover would duplicate a
    // separate private mesh buffer. The caller charges this exact size.
    pub fn head(plan: &[(usize, u64)]) -> u64 {
        if plan.iter().any(|&(_, n)| n >= 1 << 20) {
            LARGE_HEAD
        } else {
            SMALL_HEAD
        }
    }
}

#[test]
fn frame_page_rebases_shared_ranges_without_private_aliases() {
    assert_eq!(FramePage::head(&[(1, 256), (2, 65536)]), SMALL_HEAD);
    assert_eq!(FramePage::head(&[(1, 256), (2, 1048576)]), LARGE_HEAD);
    for head in [SMALL_HEAD, LARGE_HEAD] {
        let seed = [Range {
            alias: false,
            slot: 0,
            offset: head,
            len: 1048576,
        }];
        let plan = [(4, 1048576, Some(0)), (0, 511, None)];
        let mut cursor = ARGUMENTS;
        let count = (head - ARGUMENTS) / (ARGUMENTS + 512);
        assert!(count >= 16);
        for _ in 0..count {
            let (views, next) = carve(head, &seed, cursor, &plan).unwrap();
            assert_eq!(views[0].offset + cursor, head);
            assert_eq!(views[1].offset, ARGUMENTS);
            assert_eq!(next, cursor + ARGUMENTS + 512);
            cursor = next;
        }
        assert!(carve(head, &seed, cursor, &plan).is_none());
        assert!(carve(head, &seed, head - ARGUMENTS, &plan).is_none());
        assert!(carve(head, &seed, 0, &[(1, 1048577, Some(0))]).is_none());
        assert!(carve(head, &seed, 0, &[(4, 511, None), plan[0]]).is_none());
    }
}
pub struct MeshBuffer {
    pub(in crate::vk) feed: Option<std::sync::Arc<FrameFeed>>,
    page: Option<std::sync::Arc<PageState>>,
    storage: std::sync::Arc<Allocation>,
    base: u64,
    ranges: Vec<Range>,
}
struct Allocation {
    ctx: &'static VkContext,
    resource: ID3D12Resource,
    buffer: VkBuffer,
    memory: VkDeviceMemory,
    address: u64,
    size: u64,
}
// SAFETY: the context is process-lifetime. Shared storage is immutable
// after import. The last owner releases it after the synchronous fence.
unsafe impl Send for Allocation {}
unsafe impl Sync for Allocation {}
impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: partial imports use zero handles. The only Vulkan user is a
        // synchronous submission. D3D12 separately pins its own reference.
        unsafe {
            let dev = &self.ctx.dev;
            if self.buffer != 0 {
                (dev.destroy_buffer)(self.ctx.device, self.buffer, null());
            }
            if self.memory != 0 {
                (dev.free_memory)(self.ctx.device, self.memory, null());
            }
        }
    }
}
impl MeshBuffer {
    pub const LIVE_BYTES: u64 = LIMIT;
    // Several 6-target packets span 275,056,608 bytes across distinct
    // views. Only isolated comparison draws may use the wider aggregate.
    pub const PROBE_BYTES: u64 = LIMIT + 16 * 1024 * 1024;

    pub fn new(device: &ID3D12Device, sources: &[(usize, u64)]) -> Result<Self> {
        Self::geometry(device, ranges(sources)?)
    }
    pub fn isolated_probe(device: &ID3D12Device, sources: &[(usize, u64)]) -> Result<Self> {
        Self::geometry(device, ranges_with_budget(sources, Self::PROBE_BYTES)?)
    }
    pub fn transfer(device: &ID3D12Device, size: u64) -> Result<Self> {
        Self::allocate(device, Vec::new(), size, VK_BUFFER_USAGE_TRANSFER_SRC_BIT)
    }
    fn geometry(device: &ID3D12Device, (ranges, size): (Vec<Range>, u64)) -> Result<Self> {
        Self::allocate(
            device,
            ranges,
            size,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT
                | VK_BUFFER_USAGE_TRANSFER_SRC_BIT
                | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
                | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT,
        )
    }
    fn allocate(
        device: &ID3D12Device,
        ranges: Vec<Range>,
        size: u64,
        usage: VkFlags,
    ) -> Result<Self> {
        let ctx = context(device)?;
        let dev = &ctx.dev;
        // SAFETY: one dedicated committed allocation on the same adapter. All
        // create-info chains and the owned Win32 handle stay live until bind.
        unsafe {
            let mut resource: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_SHARED,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: size,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut resource,
                )
                .map_err(err)?;
            let mut this = Allocation {
                ctx,
                resource: resource.ok_or("shared mesh buffer")?,
                buffer: 0,
                memory: 0,
                address: 0,
                size,
            };
            let handle = OwnedHandle(
                device
                    .CreateSharedHandle(&this.resource, None, GENERIC_ALL.0, PCWSTR::null())
                    .map_err(err)?,
            );
            let ext = VkExternalMemoryBufferCreateInfo {
                sType: VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO,
                pNext: null(),
                handleTypes: RESOURCE,
            };
            let info = VkBufferCreateInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                pNext: (&raw const ext).cast(),
                size,
                usage,
                ..zeroed()
            };
            check(
                "vkCreateBuffer(shared mesh)",
                (dev.create_buffer)(ctx.device, &info, null(), &mut this.buffer),
            )?;
            let get: HandleProps = load_device_fn(
                ctx.inst.fns.get_device_proc_addr,
                ctx.device,
                c"vkGetMemoryWin32HandlePropertiesKHR",
            )
            .ok_or("VK_KHR_external_memory_win32")?;
            let mut props = MemoryProps {
                kind: 1_000_073_002,
                next: null_mut(),
                bits: 0,
            };
            check(
                "vkGetMemoryWin32HandlePropertiesKHR(mesh)",
                get(ctx.device, RESOURCE, handle.0, &mut props),
            )?;
            let mut req = VkMemoryRequirements::default();
            (dev.get_buffer_memory_requirements)(ctx.device, this.buffer, &mut req);
            if req.size > size {
                return Err("incompatible external buffer size".into());
            }
            let kind = ctx
                .find_memory_type(
                    req.memoryTypeBits & props.bits,
                    VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                    0,
                )
                .ok_or("no shared local buffer memory")?;
            let flags = VkMemoryAllocateFlagsInfo {
                sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO,
                pNext: null(),
                flags: VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT,
                deviceMask: 0,
            };
            let dedicated = Dedicated {
                kind: 1_000_127_001,
                next: (&raw const flags).cast(),
                image: 0,
                buffer: this.buffer,
            };
            let import = ImportMemory {
                kind: 1_000_073_000,
                next: (&raw const dedicated).cast(),
                ty: RESOURCE,
                handle: handle.0,
                name: null(),
            };
            let alloc = VkMemoryAllocateInfo {
                sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                pNext: (&raw const import).cast(),
                allocationSize: req.size,
                memoryTypeIndex: kind,
            };
            check(
                "vkAllocateMemory(shared mesh)",
                (dev.allocate_memory)(ctx.device, &alloc, null(), &mut this.memory),
            )?;
            check(
                "vkBindBufferMemory(shared mesh)",
                (dev.bind_buffer_memory)(ctx.device, this.buffer, this.memory, 0),
            )?;
            if usage & VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT != 0 {
                let info = VkBufferDeviceAddressInfo {
                    sType: VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
                    pNext: null(),
                    buffer: this.buffer,
                };
                this.address = (dev.get_buffer_device_address)(ctx.device, &info);
                if this.address == 0 {
                    return Err("no shared mesh address".into());
                }
            }
            Ok(Self {
                feed: None,
                page: None,
                storage: std::sync::Arc::new(this),
                base: 0,
                ranges,
            })
        }
    }
    /// The caller pins every source and matches the exact same read-only
    /// resource interval on this command list. No reuse across submissions.
    pub fn batch_member(
        &self,
        member: usize,
        plan: &[(usize, u64, Option<usize>)],
    ) -> Option<Self> {
        if self.page.is_some() || self.base != 0 || self.ranges.is_empty() {
            return None;
        }
        Some(Self {
            feed: None,
            page: None,
            storage: self.storage.clone(),
            base: member as u64 * WINDOW,
            ranges: member_ranges(&self.ranges, member, plan)?,
        })
    }
    pub(in crate::vk) fn standalone(&self) -> bool {
        self.base == 0 || self.page.is_some()
    }
    pub(in crate::vk) fn follows(&self, first: &Self, index: usize) -> bool {
        self.base == index as u64 * WINDOW && std::sync::Arc::ptr_eq(&self.storage, &first.storage)
    }
    /// Add a descriptor into an existing read-only frame range. This is a
    /// view, never a destination for a copy on the producing command list.
    pub fn frame_subview(
        &mut self,
        slot: usize,
        parent: usize,
        delta: u64,
        bytes: u64,
    ) -> Result<()> {
        if self.page.is_none()
            || slot >= MAX_MESH_INPUTS
            || self.region(slot).is_some()
            || bytes == 0
            || delta % 16 != 0
        {
            return Err("invalid geometry subview".into());
        }
        let root =
            self.ranges
                .iter()
                .find(|r| {
                    r.slot == parent
                        && (!r.alias
                            || self.feed.as_ref().is_some_and(|f| {
                                self.base + r.offset == self.storage.size + f.skip
                            }))
                })
                .ok_or("invalid geometry subview parent")?;
        if delta
            .checked_add(bytes)
            .is_none_or(|end| end > u64::from(root.len))
        {
            return Err("geometry subview out of bounds".into());
        }
        self.ranges.push(Range {
            alias: true,
            slot,
            offset: root.offset + delta,
            len: bytes as u32,
        });
        Ok(())
    }
    pub fn destination(&self, slot: usize) -> Option<(u64, u32)> {
        let r = self.ranges.iter().find(|r| r.slot == slot && !r.alias)?;
        let (at, len) = (r.offset, r.len);
        // A follower cannot overwrite the shared read-only portion.
        if let Some(page) = &self.page {
            // A later draw can only populate its private, non-aliased ranges.
            if self.base != 0 && (at < ARGUMENTS || self.base + at + u64::from(len) > page.head) {
                return None;
            }
        } else if self.base != 0 && (at < UPLOAD || at + u64::from(len) > WINDOW) {
            return None;
        }
        Some((at + self.base, len))
    }
    pub fn resource(&self) -> &ID3D12Resource {
        &self.storage.resource
    }
    pub fn region(&self, slot: usize) -> Option<(u64, u32)> {
        self.ranges
            .iter()
            .find(|r| r.slot == slot)
            .map(|r| (r.offset, r.len))
    }
    pub(in crate::vk) fn context(&self) -> &VkContext {
        self.storage.ctx
    }
    pub(in crate::vk) fn frame_source(
        &self,
        ctx: &VkContext,
    ) -> std::result::Result<(VkBuffer, u64, u64), VkError> {
        if !self.standalone()
            || !std::ptr::eq(self.storage.ctx, ctx)
            || self.base >= self.storage.size
        {
            return Err(super::super::context::unsupported("foreign frame geometry"));
        }
        Ok((self.storage.buffer, self.storage.size, self.base))
    }
    pub(in crate::vk) fn frame_intervals(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.ranges
            .iter()
            .map(|s| (self.base + s.offset, u64::from(s.len)))
            .filter(|&(at, _)| at < self.storage.size)
    }
    pub fn geometry_bytes(&self) -> u64 {
        self.ranges.iter().map(|r| u64::from(r.len)).sum()
    }
    pub(in crate::vk) fn limits(&self, ctx: &VkContext, n: usize) -> Option<(u64, u64)> {
        let max = if self.page.is_some() {
            ARGUMENTS
        } else if self.base != 0 {
            UPLOAD
        } else if std::sync::Arc::strong_count(&self.storage) > 1 {
            WINDOW
        } else {
            PREFIX
        };
        (std::ptr::eq(ctx, self.storage.ctx) && n > 0 && n as u64 <= max && n % 4 == 0).then_some((
            self.storage.address + self.base,
            self.storage.size - self.base + self.feed.as_ref().map_or(0, |s| s.bytes),
        ))
    }
    pub(in crate::vk) unsafe fn acquire(
        &self,
        cmd: VkCommandBuffer,
        upload: VkBuffer,
        offset: u64,
        n: u64,
    ) {
        let storage = &self.storage;
        let dev = &storage.ctx.dev;
        let wait = |b: VkBufferMemoryBarrier2| {
            // SAFETY: consumed immediately by this command on the owning queue.
            unsafe {
                let dep = VkDependencyInfo {
                    sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                    bufferMemoryBarrierCount: 1,
                    pBufferMemoryBarriers: &b,
                    ..zeroed()
                };
                (dev.cmd_pipeline_barrier2)(cmd, &dep);
            }
        };
        // SAFETY: producer has retired and returned to COMMON. This buffer
        // is never sent back to D3D12. Only the reserved prefix is overwritten.
        unsafe {
            // A rejected first packet may never record commands. Acquire
            // from the first accepted packet for each frame allocation.
            if self.page.as_ref().map_or(self.base == 0, |a| {
                !a.acquired.swap(true, std::sync::atomic::Ordering::Relaxed)
            }) {
                wait(VkBufferMemoryBarrier2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2,
                    srcQueueFamilyIndex: EXTERNAL,
                    dstQueueFamilyIndex: storage.ctx.family,
                    buffer: storage.buffer,
                    size: storage.size,
                    dstStageMask: ALL,
                    dstAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT | VK_ACCESS_2_SHADER_READ_BIT,
                    ..zeroed()
                });
            }
            let region = VkBufferCopy {
                srcOffset: offset,
                dstOffset: self.base,
                size: n,
            };
            (dev.cmd_copy_buffer)(cmd, upload, storage.buffer, 1, &region);
            wait(VkBufferMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2,
                srcQueueFamilyIndex: storage.ctx.family,
                dstQueueFamilyIndex: storage.ctx.family,
                buffer: storage.buffer,
                offset: self.base,
                size: n,
                srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                dstStageMask: ALL,
                dstAccessMask: VK_ACCESS_2_SHADER_READ_BIT,
                ..zeroed()
            });
        }
    }
}

// Six 32-bit render targets, D32 and S8. Each plane has a 256-byte
// aligned row pitch and a 512-byte aligned base, even for odd heights.
// Input and output never alias, including when the draw is discarded.
#[derive(Clone, Copy)]
struct PlaneLayout {
    size: [u32; 2],
    stride: u32,
    area: u64,
}
impl PlaneLayout {
    fn new([w, h]: [u32; 2]) -> Option<Self> {
        if w == 0 || h == 0 || w > 16384 || h > 16384 || u64::from(w) * u64::from(h) > 2097152 {
            return None;
        }
        let stride = w.next_multiple_of(256);
        let area = u64::from(stride) * u64::from(h.next_multiple_of(2));
        (area * 58 <= LIMIT).then_some(Self {
            size: [w, h],
            stride,
            area,
        })
    }
    fn plane(self, index: usize, output: bool) -> Option<(u64, u32)> {
        let (offset, bpp) = match index {
            0 => (0, 4),
            1 => (4, 1),
            2..=7 => (5 + 4 * (index as u64 - 2), 4),
            _ => return None,
        };
        Some((
            (offset + if output { 29 } else { 0 }) * self.area,
            self.stride * bpp,
        ))
    }
}

pub struct MeshPlanes {
    memory: MeshBuffer,
    layout: PlaneLayout,
    verify: bool,
}
impl MeshPlanes {
    pub fn new(device: &ID3D12Device, size: [u32; 2], verify: bool) -> Result<Self> {
        let layout = PlaneLayout::new(size).ok_or("invalid mesh plane dimensions")?;
        let memory = MeshBuffer::allocate(
            device,
            Vec::new(),
            (layout.area * 58).next_multiple_of(65536),
            VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
        )?;
        Ok(Self {
            memory,
            layout,
            verify,
        })
    }
    pub fn resource(&self) -> &ID3D12Resource {
        self.memory.resource()
    }
    pub fn plane(&self, index: usize, output: bool) -> Option<(u64, u32)> {
        self.layout.plane(index, output)
    }
    pub fn verify(&self) -> bool {
        self.verify
    }
    pub(in crate::vk) fn matches(&self, ctx: &VkContext, size: [u32; 2]) -> bool {
        std::ptr::eq(ctx, self.memory.storage.ctx) && size == self.layout.size
    }
    pub(in crate::vk) fn buffer(&self) -> VkBuffer {
        self.memory.storage.buffer
    }
    pub(in crate::vk) unsafe fn ownership(&self, cmd: VkCommandBuffer, acquire: bool) {
        let m = &self.memory.storage;
        let scope = (
            ALL,
            VK_ACCESS_2_TRANSFER_READ_BIT | VK_ACCESS_2_TRANSFER_WRITE_BIT,
        );
        let (src, dst, from, to) = if acquire {
            (EXTERNAL, m.ctx.family, (0, 0), scope)
        } else {
            (m.ctx.family, EXTERNAL, scope, (0, 0))
        };
        // SAFETY: the prefix has returned the shared buffer to COMMON and
        // signalled its fence. Vulkan retires before the continuation runs.
        unsafe {
            let barrier = VkBufferMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2,
                srcQueueFamilyIndex: src,
                dstQueueFamilyIndex: dst,
                srcStageMask: from.0,
                srcAccessMask: from.1,
                dstStageMask: to.0,
                dstAccessMask: to.1,
                buffer: m.buffer,
                size: m.size,
                ..zeroed()
            };
            let dep = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                bufferMemoryBarrierCount: 1,
                pBufferMemoryBarriers: &barrier,
                ..zeroed()
            };
            (m.ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_plane_rows_and_both_banks_are_disjoint() {
        for size in [[1280, 720], [1920, 1080], [1001, 721], [1, 1]] {
            let l = PlaneLayout::new(size).unwrap();
            let mut end = 0;
            for out in [false, true] {
                for i in 0..8 {
                    let (base, pitch) = l.plane(i, out).unwrap();
                    assert!(base >= end);
                    assert_eq!(base % 512, 0);
                    assert_eq!(pitch % 256, 0);
                    assert!(pitch >= size[0] * if i == 1 { 1 } else { 4 });
                    end = base + u64::from(pitch) * u64::from(size[1]);
                }
            }
            assert!(end <= l.area * 58 && l.area * 58 <= LIMIT);
            assert!(l.plane(8, false).is_none());
        }
        for bad in [[0, 1], [1, 0], [2048, 1025], [u32::MAX, u32::MAX]] {
            assert!(PlaneLayout::new(bad).is_none());
        }
    }
    #[test]
    fn mesh_members_rebase_shared_geometry_and_isolate_uploads() {
        let (root, _) = ranges(&[(0, 2 * WINDOW), (5, 32)]).unwrap();
        for i in 1..4 {
            let r = member_ranges(&root, i, &[(4, 2 * WINDOW, Some(0)), (5, 32, None)]).unwrap();
            assert_eq!(r[0].offset + i as u64 * WINDOW, root[0].offset);
            assert_eq!(r[1].offset, UPLOAD);
            assert!(r[1].offset + u64::from(r[1].len) <= WINDOW);
        }
        for bad in [0, 4, usize::MAX] {
            assert!(member_ranges(&root, bad, &[(0, 2 * WINDOW, Some(0))]).is_none());
        }
        let mapped = (0, 2 * WINDOW, Some(0));
        for plan in [
            vec![(0, WINDOW, Some(0))],
            vec![(5, 32, Some(5))],
            vec![mapped, (0, 64, None)],
            vec![mapped, (4, WINDOW - UPLOAD + 1, None)],
            vec![mapped, (1, 10, Some(15))],
        ] {
            assert!(member_ranges(&root, 1, &plan).is_none());
        }
    }

    #[test]
    fn larger_isolated_probe_keeps_live_and_single_view_limits() {
        let views = [(0, 182452224), (1, 275056608 - 182452224)];
        assert!(ranges(&views).is_err());
        assert!(ranges_with_budget(&views, MeshBuffer::PROBE_BYTES).is_ok());
        assert!(ranges_with_budget(&[(0, LIMIT + 4)], MeshBuffer::PROBE_BYTES).is_err());
        let oversize = [(0, LIMIT), (1, 16 * 1024 * 1024 + 1)];
        assert!(ranges_with_budget(&oversize, MeshBuffer::PROBE_BYTES).is_err());
    }

    #[test]
    fn mesh_regions_are_disjoint_bounded_and_aligned() {
        let (r, n) = ranges(&[(2, 42991392), (7, 182452224)]).unwrap();
        assert_eq!(r[0].offset, PREFIX);
        assert!(r[1].offset >= PREFIX + 42991392);
        assert_eq!(r[1].offset % 256, 0);
        assert!(n >= r[1].offset + 182452224);
        assert_eq!(n % 65536, 0);
        assert!(ranges(&[(31, 16)]).is_ok());
        let all: Vec<_> = (0..MAX_MESH_INPUTS).map(|i| (i, 256)).collect();
        assert_eq!(ranges(&all).unwrap().0.len(), MAX_MESH_INPUTS);
        for invalid in [
            &[(0, 0)][..],
            &[(MAX_MESH_INPUTS, 16)],
            &[(4, LIMIT), (5, 1)],
            &[(1, 16), (1, 8)],
            &[(1, u64::MAX)],
            &[],
        ] {
            assert!(ranges(invalid).is_err());
        }
    }
}
