use super::deferred::{self, DrawCall};
use super::{AllocatorPool, CommandList, allocator, list};
use crate::d3d12x::backend::{
    self, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
    VK_SHADER_STAGE_ALL, VkCommandBuffer, VkDeviceAddressRange, VkQueryPool,
    VkStridedDeviceAddressRange,
};
use crate::d3d12x::barriers;
use crate::d3d12x::kernels::{self, Kernel};
use crate::d3d12x::marks::{self, InternalSite};
use crate::object::This;
use crate::um::to_gpu_va;
use crate::vk::ffi::VkUmWaitTagRADV;
use crate::{query, resource};

const STAGE_MESH_SHADER: u64 = 0x0010_0000;
const _: () = assert!(pengvin_shader::spirv::MESH_ROW_COUNT == 7);
const OCCLUSION_SLOTS: u32 = 1024;
const STATISTICS_SLOTS: u32 = 64;
const CLOCK_POOL_SLOTS: u32 = 16;
const MAX_FREE_CLOCK_POOLS: usize = 32;
const GRAPHICS_STATISTICS: u32 = 0x7ff;
const COMPUTE_STATISTICS: u32 = 0x400;
const COMPUTE_FIELD: u64 = 10;

const QUERY_OCCLUSION: u32 = 0;
const QUERY_BINARY_OCCLUSION: u32 = 1;
const QUERY_PIPELINE_STATISTICS: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Counter {
    Occlusion,
    GraphicsStatistics,
    ComputeStatistics,
}

impl Counter {
    fn width(self) -> u64 {
        match self {
            Counter::GraphicsStatistics => query::STATISTICS_FIELDS,
            _ => 1,
        }
    }
}

pub(super) struct QuerySlab {
    counter: Counter,
    pool: VkQueryPool,
    size: u32,
    next: u32,
}

pub(super) type Slot = (VkQueryPool, u32);

struct Active {
    heap: usize,
    index: u32,
    binary: bool,
    segments: Vec<Slot>,
}

struct Ended {
    destination: u64,
    counter: Counter,
    binary: bool,
    segments: Vec<Slot>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingClock {
    pool: VkQueryPool,
    slot: u32,
    address: u64,
}

#[derive(Default)]
pub(super) struct Queries {
    occlusion: Vec<Active>,
    statistics: Vec<Active>,
    occlusion_open: Option<Slot>,
    statistics_open: Option<Slot>,
    ended: Vec<Ended>,
    clock_pool: Option<Slot>,
    pending_clocks: Vec<PendingClock>,
}

impl Queries {
    pub(super) fn reset_clock_pool(&mut self) {
        self.clock_pool = None;
        self.pending_clocks.clear();
    }

    pub(super) fn has_pending_clocks(&self) -> bool {
        !self.pending_clocks.is_empty()
    }
}

#[derive(Default)]
pub(super) struct Predicate {
    value: u64,
    open: bool,
}

pub(super) struct Recorded {
    kernel: Kernel,
    args: [u8; kernels::RECORD_ROW as usize],
    max: u32,
}

pub(super) struct MeshGrid {
    first: usize,
    pairs: u64,
    out: u64,
}

impl Streams {
    fn record(&self, row: u32) -> u64 {
        self.records + kernels::STREAM_RECORD * u64::from(row)
    }

    fn place(&self, cmd: VkCommandBuffer, vk: &backend::VkBackend) {
        let table = to_gpu_va(self.table);
        let push = [table as u32, (table >> 32) as u32, self.rows, self.size];
        if bind_kernel(cmd, Kernel::MeshRegions, bytes_of(&push)) {
            let mark = marks::begin_internal(cmd, InternalSite::BatchRecords);
            unsafe { (vk.fns.cmd_dispatch)(cmd, 1, 1, 1) };
            marks::end(cmd, mark);
        }
    }

    /// Runs every draw's mesh program, each into its own part of the stream, so nothing orders one after another.
    fn run(&mut self, cmd: VkCommandBuffer, vk: &backend::VkBackend) {
        vk.descriptors.bind(cmd, backend::VK_PIPELINE_BIND_POINT_COMPUTE, vk.pipeline_layout);
        let push = |first: u32, words: &[u32]| unsafe {
            (vk.fns.cmd_push_constants)(cmd, vk.pipeline_layout, VK_SHADER_STAGE_ALL, 4 * first, 4 * words.len() as u32, words.as_ptr().cast());
        };
        self.encode(
            vk.rdna1() && crate::settings::settings().rdna1_stream_pushes,
            to_gpu_va,
            |shader| vk.cmd_bind_shaders(cmd, &[backend::VK_SHADER_STAGE_COMPUTE_BIT], &[shader]),
            push,
            |va| {
                deferred::emit(vk, cmd, DrawCall::DispatchIndirect { va, stride: 12, count: 1 }, None, None);
            },
        );
        barriers::emit(
            cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_VERTEX_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
        );
    }

    // All dispatches here use the same pipeline layout. Start with a full push on
    // every batch, including when a command buffer or a draw allocation is reused.
    fn encode(
        &mut self,
        compact: bool,
        to_gpu_va: impl Fn(u64) -> u64,
        mut bind: impl FnMut(crate::vk::ffi::VkShaderEXT),
        mut push: impl FnMut(u32, &[u32]),
        mut dispatch: impl FnMut(u64),
    ) {
        use pengvin_shader::spirv::STREAM_BASE;
        let mut bound = None;
        let mut previous = None;
        for draw in &mut self.draws {
            if bound.replace(draw.shader) != Some(draw.shader) {
                bind(draw.shader);
            }
            if !compact {
                push(0, &draw.words);
            }
            for row in draw.rows.clone() {
                let va = self.records + kernels::STREAM_RECORD * u64::from(row);
                let base = to_gpu_va(va + kernels::STREAM_RECORD - 4);
                let pair = [base as u32, (base >> 32) as u32];
                if compact {
                    // Keep the last dispatched address, including carries into its high word.
                    draw.words[STREAM_BASE as usize..][..2].copy_from_slice(&pair);
                }
                if !compact || row != draw.rows.start {
                    push(STREAM_BASE, &pair);
                } else if let Some(prev) = previous {
                    if let Some((first, last)) = super::push_diff_range(prev, 256, &draw.words, 256) {
                        push(first, &draw.words[first as usize..=last as usize]);
                    }
                } else {
                    push(0, &draw.words);
                }
                dispatch(va);
            }
            previous = Some(&draw.words);
        }
    }
}

impl Recorded {
    fn mesh_args(&self) -> kernels::MeshArgs {
        unsafe { self.args.as_ptr().cast::<kernels::MeshArgs>().read_unaligned() }
    }

    fn single_mesh(&self, address: u64) -> bool {
        if !matches!(self.kernel, Kernel::MeshRecords) || self.max != 1 {
            return false;
        }
        let args = self.mesh_args();
        args.grid_rows == 0 && args.max == 1 && args.most == kernels::MESH_GROUPS && args.destination == to_gpu_va(address)
    }
}

pub(super) struct Batch {
    cmd: VkCommandBuffer,
    vk: &'static backend::VkBackend,
    records: Vec<Recorded>,
    grids: bool,
    dirty: barriers::DirtyStages,
    streams: Option<Streams>,
}

/// The batch's mesh draws: a row of `table` places each in the mesh stream and writes its record.
struct Streams {
    table: u64,
    records: u64,
    rows: u32,
    size: u32,
    reserved: u64,
    draws: Vec<StreamDraw>,
}

struct StreamDraw {
    shader: crate::vk::ffi::VkShaderEXT,
    words: [u32; 64],
    rows: std::ops::Range<u32>,
}

/// The rows batches of one list take for their mesh draws, and the records written for them.
#[derive(Default)]
pub(super) struct StreamRows {
    table: u64,
    records: u64,
    used: u32,
    spare: Vec<StreamDraw>,
}

impl StreamRows {
    fn recycle(&mut self, mut draws: Vec<StreamDraw>, reuse: bool) {
        if reuse && draws.capacity() <= kernels::REGION_ROWS as usize {
            draws.clear();
            self.spare = draws;
        }
    }

    fn take_draws(&mut self) -> Vec<StreamDraw> {
        std::mem::take(&mut self.spare)
    }

    const fn left(&self) -> u32 {
        if self.table == 0 { 0 } else { kernels::REGION_ROWS - self.used }
    }

    const fn holds(&self, n: u32) -> bool {
        n <= self.left()
    }

    /// `n` rows next to each other and their records; `fresh` gives memory for [`kernels::REGION_ROWS`] of both.
    fn take(&mut self, n: u32, fresh: impl FnOnce() -> Option<(u64, u64)>) -> Option<(u64, u64)> {
        if !self.holds(n) {
            let (table, records) = fresh()?;
            self.table = table;
            self.records = records;
            self.used = 0;
        }
        let row = u64::from(self.used);
        self.used += n;
        Some((self.table + size_of::<kernels::RegionArgs>() as u64 * row, self.records + kernels::STREAM_RECORD * row))
    }
}

/// How many mesh draws one batch may place in the stream, from the room the batches of past frames asked for.
/// Over three quarters of the stream cuts it to five eighths, before rising demand loses a draw. Too much cuts it to
/// what would have fit, down to none, where every draw goes through the stream in windows and nothing is lost. It
/// grows again only when twice the draws would still leave room.
struct BatchLimit {
    draws: u32,
    fitted: u32,
    settling: u32,
    wait: u32,
}

impl BatchLimit {
    /// Frames already recorded when the limit changes: what they report is about the old one.
    const SETTLE: u32 = 4;
    const GROW_WAIT: u32 = 32;
    const FIRST_WAIT: u32 = 256;
    const LAST_WAIT: u32 = 1 << 14;
    /// Fewer draws than this are only for batches that lost some: one large draw asks for the same room in any batch.
    const EASED: u32 = 32;

    const fn new() -> Self {
        Self { draws: kernels::REGION_ROWS, fitted: 0, settling: 0, wait: Self::FIRST_WAIT }
    }

    fn set(&mut self, draws: u32) {
        self.draws = draws;
        self.fitted = 0;
        self.settling = Self::SETTLE;
    }

    /// `wanted`: the most any batch of the frame asked for, of `room`.
    fn frame(&mut self, wanted: u32, room: u32, dropped: bool) {
        if self.settling != 0 {
            self.settling -= 1;
        } else if dropped && self.draws != 0 {
            let fit = (u64::from(self.draws) * u64::from(room) / u64::from(wanted.max(1))) as u32;
            if self.draws == 1 {
                self.wait = (2 * self.wait).min(Self::LAST_WAIT);
            }
            self.set(fit.max(1).min(self.draws / 2));
        } else if self.draws > Self::EASED && u64::from(wanted) * 4 > u64::from(room) * 3 {
            let eased = (u64::from(self.draws) * u64::from(room) * 5 / (u64::from(wanted) * 8)) as u32;
            self.set(eased.max(Self::EASED));
        } else if self.draws < kernels::REGION_ROWS && u64::from(wanted) * 3 <= u64::from(room) {
            self.fitted += 1;
            if self.fitted >= if self.draws == 0 { self.wait } else { Self::GROW_WAIT } {
                self.set((2 * self.draws).clamp(1, kernels::REGION_ROWS));
            }
        } else {
            self.fitted = 0;
        }
    }
}

/// The groups a mesh draw is known to have when it is recorded. An indirect draw's are the card's to read, and the
/// most it could have never fits the stream: [`BatchLimit`] keeps those draws within it.
fn known_groups(call: &DrawCall) -> u64 {
    match call {
        DrawCall::Mesh([n, ..]) => u64::from(*n),
        _ => 0,
    }
}

static BATCH_DRAWS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(kernels::REGION_ROWS);

pub(super) fn reset_query_pools(pool: &mut AllocatorPool) {
    let Some(vk) = backend::get() else {
        return;
    };
    for slab in &mut pool.query_pools {
        if slab.next > 0 {
            vk.reset_query_pool(slab.pool, slab.size);
            slab.next = 0;
        }
    }
}

pub(super) fn destroy_query_pools(pool: &mut AllocatorPool) {
    let Some(vk) = backend::get() else {
        return;
    };
    for slab in pool.query_pools.drain(..) {
        vk.destroy_query_pool(slab.pool);
    }
}

impl super::CommandAllocator {
    fn query_slot(&self, counter: Counter) -> Option<Slot> {
        let mut p = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slab) = p.query_pools.iter_mut().find(|s| s.counter == counter && s.next < s.size) {
            slab.next += 1;
            return Some((slab.pool, slab.next - 1));
        }
        let vk = backend::get()?;
        let (kind, size, statistics) = match counter {
            Counter::Occlusion => (backend::VK_QUERY_TYPE_OCCLUSION, OCCLUSION_SLOTS, 0),
            Counter::GraphicsStatistics => {
                (backend::VK_QUERY_TYPE_PIPELINE_STATISTICS, STATISTICS_SLOTS, GRAPHICS_STATISTICS)
            }
            Counter::ComputeStatistics => {
                (backend::VK_QUERY_TYPE_PIPELINE_STATISTICS, STATISTICS_SLOTS, COMPUTE_STATISTICS)
            }
        };
        let pool = vk.create_query_pool(kind, size, statistics)?;
        p.query_pools.push(QuerySlab {
            counter,
            pool,
            size,
            next: 1,
        });
        Some((pool, 0))
    }
}

fn bind_kernel(cmd: VkCommandBuffer, kernel: Kernel, args: &[u8]) -> bool {
    let Some(vk) = backend::get() else {
        return false;
    };
    let Some(bound) = kernels::bound(kernel) else {
        return false;
    };
    bound.bind(vk, cmd);
    unsafe {
        (vk.fns.cmd_push_constants)(
            cmd,
            vk.pipeline_layout,
            VK_SHADER_STAGE_ALL,
            0,
            args.len() as u32,
            args.as_ptr().cast(),
        );
    }
    true
}

pub(super) fn begin_predicate(cmd: VkCommandBuffer, at: u64) -> bool {
    let Some(vk) = backend::get() else {
        return false;
    };
    let Some(begin) = vk.fns.cmd_begin_conditional_rendering else {
        return false;
    };
    crate::um::reach("a predicate", at, 4);
    let info = backend::VkConditionalRenderingBeginInfo2 {
        s_type: backend::VK_STRUCTURE_TYPE_CONDITIONAL_RENDERING_BEGIN_INFO_2_EXT,
        p_next: std::ptr::null(),
        range: VkDeviceAddressRange { address: to_gpu_va(at), size: 4 },
        address_flags: backend::TITLE_ADDRESS,
        flags: 0,
    };
    unsafe { begin(cmd, &info) };
    true
}

pub(super) fn sync_packed4(
    cmd: VkCommandBuffer,
    att: &super::BoundAttachment,
    to_proxy: bool,
) -> bool {
    let (Some(p), Some(image)) = (att.packed4, att.native) else {
        return false;
    };
    let Some(vk) = backend::get() else {
        return false;
    };
    let (width, height) = (
        (image.width >> att.mip).max(1),
        (image.height >> att.mip).max(1),
    );
    let layers = att.layer_count.max(1);
    let texels = u64::from(width) * u64::from(height) * u64::from(layers);
    if texels.next_multiple_of(2) * 4 > p.packed_at {
        warn_once!(
            "a 4-bit target's level is larger than its stand-in's scratch: it is not synced (#573)",
        );
        return false;
    }
    let pairs = texels.div_ceil(2) as u32;
    let region = |buffer_offset: u64| backend::VkBufferImageCopy {
        buffer_offset,
        buffer_row_length: 0,
        buffer_image_height: 0,
        image_subresource: backend::VkImageSubresourceLayers {
            aspect_mask: backend::VK_IMAGE_ASPECT_COLOR_BIT,
            mip_level: att.mip,
            base_array_layer: att.first_layer,
            layer_count: layers,
        },
        image_offset: backend::VkOffset3D { x: 0, y: 0, z: 0 },
        image_extent: backend::VkExtent3D {
            width,
            height,
            depth: 1,
        },
    };
    let (from, to, read_at, write_at, kernel) = if to_proxy {
        (image.image, p.proxy.image, p.packed_at, 0, Kernel::Unpack4)
    } else {
        (p.proxy.image, image.image, 0, p.packed_at, Kernel::Pack4)
    };
    let (source, destination) = (p.scratch_va + read_at, p.scratch_va + write_at);
    let args = kernels::Packed4Args {
        source,
        destination,
        pairs,
        pad: 0,
    };
    if !bind_kernel(cmd, kernel, bytes_of(&args)) {
        return false;
    }
    let general = backend::VK_IMAGE_LAYOUT_GENERAL;
    crate::d3d12x::sync::memory_barrier(cmd);
    let read = region(read_at);
    unsafe { (vk.fns.cmd_copy_image_to_buffer)(cmd, from, general, p.scratch, 1, &read) };
    crate::d3d12x::sync::memory_barrier(cmd);
    let mark = marks::begin_internal(cmd, InternalSite::SyncPacked4);
    unsafe { (vk.fns.cmd_dispatch)(cmd, pairs.div_ceil(64), 1, 1) };
    marks::end(cmd, mark);
    crate::d3d12x::sync::memory_barrier(cmd);
    let write = region(write_at);
    unsafe { (vk.fns.cmd_copy_buffer_to_image)(cmd, p.scratch, to, general, 1, &write) };
    crate::d3d12x::sync::memory_barrier(cmd);
    true
}

fn bytes_of<T>(value: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts((value as *const T).cast(), size_of::<T>()) }
}

impl CommandList {
    fn statistics_counter(&self) -> Counter {
        if self.kind == 2 {
            Counter::ComputeStatistics
        } else {
            Counter::GraphicsStatistics
        }
    }

    fn open_occlusion(&mut self) {
        if !self.rendering || self.queries.occlusion_open.is_some() {
            return;
        }
        let Some((slot, flags)) = self.reserve_occlusion() else {
            return;
        };
        let Some(vk) = backend::get() else {
            return;
        };
        unsafe { (vk.fns.cmd_begin_query)(self.cmd, slot.0, slot.1, flags) };
        self.queries.occlusion_open = Some(slot);
    }

    pub(super) fn reserve_occlusion(&mut self) -> Option<(Slot, u32)> {
        if self.queries.occlusion.is_empty() {
            return None;
        }
        let slot = allocator(self.allocator).and_then(|a| a.query_slot(Counter::Occlusion))?;
        let precise = self.queries.occlusion.iter().any(|q| !q.binary);
        for q in &mut self.queries.occlusion {
            q.segments.push(slot);
        }
        Some((slot, if precise { backend::VK_QUERY_CONTROL_PRECISE_BIT } else { 0 }))
    }

    pub(super) fn reserve_statistics(&mut self) -> Option<Slot> {
        if self.queries.statistics.is_empty() {
            return None;
        }
        let slot = allocator(self.allocator).and_then(|a| a.query_slot(self.statistics_counter()))?;
        for q in &mut self.queries.statistics {
            q.segments.push(slot);
        }
        Some(slot)
    }

    fn close_occlusion(&mut self) {
        if let Some((pool, index)) = self.queries.occlusion_open.take()
            && let Some(vk) = backend::get()
        {
            unsafe { (vk.fns.cmd_end_query)(self.cmd, pool, index) };
        }
    }

    fn open_statistics(&mut self) {
        if self.queries.statistics_open.is_some() {
            return;
        }
        let Some(slot) = self.reserve_statistics() else {
            return;
        };
        let Some(vk) = backend::get() else {
            return;
        };
        unsafe { (vk.fns.cmd_begin_query)(self.cmd, slot.0, slot.1, 0) };
        self.queries.statistics_open = Some(slot);
    }

    fn close_statistics(&mut self) {
        if let Some((pool, index)) = self.queries.statistics_open.take()
            && let Some(vk) = backend::get()
        {
            unsafe { (vk.fns.cmd_end_query)(self.cmd, pool, index) };
        }
    }

    fn open_predicate(&mut self) {
        if self.predicate.value == 0 || self.predicate.open {
            return;
        }
        self.predicate.open = begin_predicate(self.cmd, self.predicate.value);
    }

    fn close_predicate(&mut self) {
        if !self.predicate.open {
            return;
        }
        if let Some(vk) = backend::get()
            && let Some(end) = vk.fns.cmd_end_conditional_rendering
        {
            unsafe { end(self.cmd) };
        }
        self.predicate.open = false;
    }

    pub(super) fn leave_rendering(&mut self) {
        self.close_occlusion();
        self.close_statistics();
        self.close_predicate();
    }

    pub(super) fn before_rendering(&mut self) {
        self.close_statistics();
        self.close_predicate();
    }

    pub(super) fn entered_rendering(&mut self) {
        self.open_occlusion();
        self.open_statistics();
        self.open_predicate();
    }

    pub(super) fn title_work_outside(&mut self) {
        self.open_statistics();
        self.open_predicate();
    }

    pub(super) fn mesh_rows_allowed(&self) -> bool {
        self.batch.is_some()
            && self.queries.statistics.is_empty()
            && self.queries.statistics_open.is_none()
            && self.queries.occlusion.is_empty()
            && self.queries.occlusion_open.is_none()
            && !self.predicate.open
            && self.predicate.value == 0
            && !super::bound::full_frame()
            && !super::super::draw_probe::active()
    }

    pub(super) fn reserve_mesh_grid(&mut self, first_address: u64, address: u64) -> Option<MeshGrid> {
        let records = &self.batch.as_ref()?.records;
        let first = records.len().checked_sub(2)?;
        if !records[first].single_mesh(first_address) || !records[first + 1].single_mesh(address) {
            return None;
        }
        if !self.targets.compact_mesh_rows() {
            let out = self.alloc_list_upload(super::Writer::Gpu, 12 * pengvin_shader::spirv::MATERIAL_DRAW_COUNT as usize, 16);
            return (out != 0).then_some(MeshGrid { first, pairs: 0, out });
        }
        kernels::mesh_grids(false, false)?;
        let pairs = self.alloc_list_upload(super::Writer::Cpu, 16 * pengvin_shader::spirv::MESH_ROW_COUNT as usize, 16);
        if pairs == 0 {
            return None;
        }
        let out = self.alloc_list_upload(super::Writer::Gpu, 48, 16);
        (out != 0).then_some(MeshGrid { first, pairs, out })
    }

    pub(super) fn follows_mesh_grid(&self, grid: &MeshGrid, count: u32, address: u64) -> bool {
        let Some(batch) = self.batch.as_ref() else { return false };
        count < pengvin_shader::spirv::MESH_ROW_COUNT
            && batch.records.len() == grid.first + count as usize + 1
            && batch.records[grid.first + count as usize].single_mesh(address)
    }

    pub(super) fn finish_mesh_grid(&mut self, grid: MeshGrid, count: u32) -> (u64, Option<[u32; 2]>) {
        let batch = self.batch.as_mut().expect("the grid is flushed before its batch");
        assert!((2..=pengvin_shader::spirv::MESH_ROW_COUNT).contains(&count));
        let end = grid.first + count as usize;
        let rows = &mut batch.records[grid.first..end];
        if grid.pairs == 0 {
            for (i, row) in rows.iter_mut().enumerate() {
                let mut args = row.mesh_args();
                args.destination = to_gpu_va(grid.out + 12 * i as u64);
                row.args.copy_from_slice(bytes_of(&args));
            }
            return (grid.out, None);
        }
        for (i, row) in rows.iter().enumerate() {
            let args = row.mesh_args();
            unsafe { (grid.pairs as *mut [u64; 2]).add(i).write([args.source, args.count]) };
        }
        let args = kernels::MeshArgs {
            source: to_gpu_va(grid.pairs),
            destination: to_gpu_va(grid.out),
            count: 0,
            stats: rows[0].mesh_args().stats,
            stride: 16,
            max: 1,
            most: kernels::MESH_GROUPS,
            grid_rows: count,
        };
        rows[0].args.copy_from_slice(bytes_of(&args));
        batch.records.drain(grid.first + 1..end);
        batch.grids = true;
        let ends = to_gpu_va(grid.out + 16);
        (grid.out, Some([ends as u32, (ends >> 32) as u32]))
    }

    pub(super) fn counting_statistics(&self) -> bool {
        !self.queries.statistics.is_empty()
    }

    pub(super) fn predicating(&self) -> bool {
        self.predicate.open
    }

    pub(super) fn quiesce(&mut self) {
        self.close_statistics();
        self.close_predicate();
    }

    pub(super) fn reset_commands(&mut self) {
        self.queries = Queries::default();
        self.predicate = Predicate::default();
    }

    pub(super) fn clear_predication(&mut self) {
        self.close_predicate();
        self.predicate = Predicate::default();
    }

    fn begin_query(&mut self, heap: This, kind: u32, index: u32) {
        self.seg_work = true;
        let Some((heap_kind, _, _)) = query::result(heap, index) else {
            return;
        };
        let q = Active {
            heap: heap as usize,
            index,
            binary: kind == QUERY_BINARY_OCCLUSION,
            segments: Vec::new(),
        };
        match (kind, heap_kind) {
            (QUERY_OCCLUSION | QUERY_BINARY_OCCLUSION, query::OCCLUSION) => {
                self.close_occlusion();
                self.queries.occlusion.retain(|a| (a.heap, a.index) != (q.heap, q.index));
                self.queries.occlusion.push(q);
                self.open_occlusion();
            }
            (QUERY_PIPELINE_STATISTICS, query::PIPELINE_STATISTICS) => {
                self.close_statistics();
                self.queries.statistics.retain(|a| (a.heap, a.index) != (q.heap, q.index));
                self.queries.statistics.push(q);
                self.graphics.resolved = super::UNRESOLVED;
                if !self.rendering {
                    return;
                }
                self.open_statistics();
            }
            _ => warn_once!("BeginQuery of a query type this heap kind does not count is skipped"),
        }
    }

    fn end_query(&mut self, heap: This, kind: u32, index: u32) {
        self.seg_work = true;
        self.run_batch();
        let Some((_, destination, _)) = query::result(heap, index) else {
            return;
        };
        let key = (heap as usize, index);
        let statistics = kind == QUERY_PIPELINE_STATISTICS;
        let counter = if statistics { self.statistics_counter() } else { Counter::Occlusion };
        if statistics {
            self.close_statistics();
        } else if matches!(kind, QUERY_OCCLUSION | QUERY_BINARY_OCCLUSION) {
            self.close_occlusion();
        } else {
            warn_once!("EndQuery of a query type without a counter (timestamps) is skipped");
            return;
        }
        let active = if statistics { &mut self.queries.statistics } else { &mut self.queries.occlusion };
        if let Some(at) = active.iter().position(|a| (a.heap, a.index) == key) {
            let q = active.remove(at);
            self.queries.ended.retain(|e| e.destination != destination);
            self.queries.ended.push(Ended {
                destination,
                counter,
                binary: q.binary,
                segments: q.segments,
            });
        }
        if statistics {
            self.graphics.resolved = super::UNRESOLVED;
            if self.rendering {
                self.open_statistics();
            }
        } else {
            self.open_occlusion();
        }
    }

    pub(super) fn gather_queries(&mut self) {
        if self.queries.ended.is_empty() || self.cmd == 0 {
            return;
        }
        self.end_rendering();
        self.quiesce();
        let Some(vk) = backend::get() else {
            return;
        };
        let ended = std::mem::take(&mut self.queries.ended);
        let mut ranges: Vec<(VkQueryPool, Counter, u32, u32, u64)> = Vec::new();
        for e in &ended {
            for &(pool, slot) in &e.segments {
                match ranges.iter_mut().find(|r| r.0 == pool) {
                    Some(r) => {
                        r.2 = r.2.min(slot);
                        r.3 = r.3.max(slot);
                    }
                    None => ranges.push((pool, e.counter, slot, slot, 0)),
                }
            }
        }
        let mut words = 0u64;
        for r in &mut ranges {
            r.4 = words;
            words += u64::from(r.3 - r.2 + 1) * r.1.width();
        }
        let base = |slot: Slot| -> u64 {
            let r = ranges.iter().find(|r| r.0 == slot.0).unwrap();
            r.4 + u64::from(slot.1 - r.2) * r.1.width()
        };
        let mut lists: Vec<u32> = Vec::new();
        let mut entries: Vec<(u64, usize, u32, u32)> = Vec::new();
        for e in &ended {
            let fields = match e.counter {
                Counter::Occlusion => 1,
                _ => query::STATISTICS_FIELDS,
            };
            for f in 0..fields {
                let start = lists.len();
                let from = match e.counter {
                    Counter::Occlusion => Some(0),
                    Counter::GraphicsStatistics => Some(f),
                    Counter::ComputeStatistics => (f == COMPUTE_FIELD).then_some(0),
                };
                if let Some(from) = from {
                    lists.extend(e.segments.iter().map(|&s| (base(s) + from) as u32));
                }
                entries.push((e.destination + 8 * f, start, (lists.len() - start) as u32, u32::from(e.binary)));
            }
        }
        let scratch = self.gpu_output((words * 8) as usize);
        let list_va = self.transient(lists.len().max(1) * 4);
        let table = self.transient(entries.len() * size_of::<kernels::GatherEntry>());
        if scratch == 0 || list_va == 0 || table == 0 {
            return;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(lists.as_ptr(), list_va as *mut u32, lists.len());
            let out = table as *mut kernels::GatherEntry;
            for (k, &(destination, start, count, binary)) in entries.iter().enumerate() {
                out.add(k).write(kernels::GatherEntry {
                    destination: to_gpu_va(destination),
                    list: to_gpu_va(list_va + 4 * start as u64),
                    count,
                    binary,
                });
            }
        }
        for &(pool, counter, first, last, at) in &ranges {
            let n = last - first + 1;
            let stride = 8 * counter.width();
            let results = scratch + 8 * at;
            let dst = VkStridedDeviceAddressRange {
                address: to_gpu_va(results),
                size: stride * u64::from(n),
                stride,
            };
            crate::um::reach("query results", results, dst.size);
            unsafe {
                (vk.fns.cmd_copy_query_results)(
                    self.cmd,
                    pool,
                    first,
                    n,
                    &dst,
                    backend::TITLE_ADDRESS,
                    backend::VK_QUERY_RESULT_64_BIT | backend::VK_QUERY_RESULT_WAIT_BIT,
                )
            };
        }
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COPY_BIT,
            backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
        );
        let args = kernels::GatherArgs {
            table: to_gpu_va(table),
            scratch: to_gpu_va(scratch),
            entries: entries.len() as u32,
            pad: 0,
        };
        if bind_kernel(self.cmd, Kernel::GatherQueries, bytes_of(&args)) {
            let mark = marks::begin_internal(self.cmd, InternalSite::GatherQueries);
            unsafe { (vk.fns.cmd_dispatch)(self.cmd, (entries.len() as u32).div_ceil(64), 1, 1) };
            marks::end(self.cmd, mark);
        }
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_READ_BIT | backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
        );
        self.compute_clobbered();
    }

    fn resolve_queries(&mut self, heap: This, kind: u32, start: u32, n: u32, dst: u64) {
        if n == 0 || dst == 0 {
            return;
        }
        self.run_batch();
        let (Some((heap_kind, src, stride)), Some(_)) =
            (query::result(heap, start), query::result(heap, start + n - 1))
        else {
            return;
        };
        let counted = matches!(
            (kind, heap_kind),
            (QUERY_OCCLUSION | QUERY_BINARY_OCCLUSION, query::OCCLUSION)
                | (QUERY_PIPELINE_STATISTICS, query::PIPELINE_STATISTICS)
        );
        if !counted {
            warn_once!("ResolveQueryData of a query type without a counter (timestamps) copies zeros");
        }
        self.gather_queries();
        self.copy_into(dst, src, stride * u64::from(n));
        if self.cmd != 0 {
            self.readback.value_written(dst, stride * u64::from(n));
        }
    }

    fn set_predicate(&mut self, at: u64, op: u32) {
        self.end_rendering();
        self.quiesce();
        self.predicate.value = 0;
        if at == 0 || self.cmd == 0 {
            return;
        }
        let Some(vk) = backend::get() else {
            return;
        };
        if vk.fns.cmd_begin_conditional_rendering.is_none() {
            warn_once!("SetPredication without VK_EXT_conditional_rendering is not applied");
            return;
        }
        let value = self.gpu_output(4);
        if value == 0 {
            return;
        }
        barriers::emit(
            self.cmd,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
        );
        let args = kernels::PredicateArgs {
            source: to_gpu_va(at),
            destination: to_gpu_va(value),
            render_if_zero: u32::from(op != 0),
            pad: 0,
        };
        if !bind_kernel(self.cmd, Kernel::Predicate, bytes_of(&args)) {
            return;
        }
        let mark = marks::begin_internal(self.cmd, InternalSite::Predicate);
        unsafe { (vk.fns.cmd_dispatch)(self.cmd, 1, 1, 1) };
        marks::end(self.cmd, mark);
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_CONDITIONAL_RENDERING_BIT_EXT,
            backend::VK_ACCESS_2_CONDITIONAL_RENDERING_READ_BIT_EXT,
        );
        self.compute_clobbered();
        self.predicate.value = value;
    }

    pub(super) fn wait_memory(&mut self, at: u64, func: u32, reference: u64, mask: u64, wide: bool) {
        self.run_batch();
        if !(2..=7).contains(&func) || at == 0 || self.cmd == 0 {
            return;
        }
        match crate::d3d12x::queue::Gate::new(at, func, reference, mask, wide) {
            Some(gate) if self.try_leading_wait(gate) || self.gate(gate) => return,
            Some(_) => {}
            None => {
                static SEEN: std::sync::Once = std::sync::Once::new();
                SEEN.call_once(|| tracing::error!(at, func, reference, wide, kind = self.kind, "a memory wait at an unaligned address cannot wait on the CPU: it waits on the GPU, and a page-mapping copy handed while it runs waits for it"));
            }
        }
        self.seg_work = true;
        let Some(vk) = backend::get() else {
            return;
        };
        if !can_wait_memory_on_card(vk.ctx.host().provider, wide) {
            static SKIPPED: std::sync::Once = std::sync::Once::new();
            SKIPPED.call_once(|| tracing::error!(at, func, reference, wide, kind = self.kind, "a memory wait the CPU cannot take is skipped: this host cannot wait on memory on the card"));
            return;
        }
        let wait = VkUmWaitTagRADV {
            address: to_gpu_va(at),
            reference,
            mask,
            compareOp: func - 1,
            wide: u32::from(wide),
        };
        match vk.ctx.cmd_wait_memory(self.cmd, wait) {
            Ok(_) => {
                crate::d3d12x::sync::gpu_wait(self.cmd);
            }
            Err(why) => tracing::error!(%why, at, func, reference, wide, "memory wait not recorded"),
        }
    }

    fn run_records(&mut self, kernel: Kernel, args: &[u8], max: u32) -> bool {
        let Ok(args) = <[u8; kernels::RECORD_ROW as usize]>::try_from(args) else {
            return self.run_records_here(kernel, args, max);
        };
        if kernels::bound(kernel).is_none() || !self.open_batch() {
            return self.run_records_here(kernel, &args, max);
        }
        if let Some(batch) = self.batch.as_mut() {
            batch.records.push(Recorded { kernel, args, max });
        }
        true
    }

    fn open_batch(&mut self) -> bool {
        if self.batch.is_some() {
            return true;
        }
        let (true, Some(vk)) = (self.cmd != 0, backend::get()) else {
            return false;
        };
        let next = allocator(self.allocator).map_or(0, |a| a.acquire_cmd());
        if next == 0 {
            return false;
        }
        self.pause_rendering();
        self.quiesce();
        self.seg_work = true;
        let mut records = std::mem::take(&mut self.spare_records);
        records.clear();
        self.batch = Some(Batch { cmd: self.cmd, vk, records, grids: false, dirty: self.dirty_stages, streams: None });
        self.go_on(next);
        true
    }

    pub(super) fn run_batch(&mut self) {
        self.flush_mesh_rows();
        let Some(mut batch) = self.batch.take() else {
            return;
        };
        let (cmd, vk) = (batch.cmd, batch.vk);
        let streams = batch.streams.take();
        if streams.is_some() {
            // The draws before this one may still read the stream, in this list or in one submitted before it.
            barriers::emit(
                cmd,
                backend::VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
                backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                backend::VK_ACCESS_2_MEMORY_READ_BIT | backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
            );
        } else {
            barriers::before_records(cmd, &mut batch.dirty);
        }
        for run in batch.records.chunk_by(|a, b| a.kernel as usize == b.kernel as usize) {
            let grids = batch.grids && matches!(run[0].kernel, Kernel::MeshRecords);
            if !self.run_tabled(cmd, vk, run, grids) {
                run_each(cmd, vk, run, grids);
            }
        }
        if let Some(streams) = &streams {
            streams.place(cmd, vk);
        }
        let storage = if batch.grids { STAGE_MESH_SHADER } else { 0 }
            | if streams.is_some() { backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT } else { 0 };
        barriers::emit(
            cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT | storage,
            backend::VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT | if storage != 0 { backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT } else { 0 },
        );
        if let Some(mut streams) = streams {
            streams.run(cmd, vk);
            self.stream_rows.recycle(streams.draws, vk.rdna1() && crate::settings::settings().rdna1_reuse_batches);
        }
        vk.end_command_buffer(cmd);
        crate::d3d12x::sync::closed(cmd);
        batch.records.clear();
        self.spare_records = batch.records;
    }

    fn run_tabled(&mut self, cmd: VkCommandBuffer, vk: &backend::VkBackend, run: &[Recorded], grids: bool) -> bool {
        const MAX_ROWS: usize = 65535;
        let row = kernels::RECORD_ROW as usize;
        let Some(first) = run.first() else {
            return true;
        };
        let width = if matches!(first.kernel, Kernel::MeshRecords) { 16 } else { 1 };
        let compact = run.iter().all(|r| r.max <= width);
        let parallel = if grids && compact && vk.host_gfx == pengvin_shader::HostGfx::Gfx10_3
            && run.iter().any(|r| r.mesh_args().grid_rows != 0)
        {
            kernels::parallel_mesh_grids(vk)
        } else {
            None
        };
        let packed = parallel.is_some() || run.len() > 1 && compact;
        let bound = parallel.or_else(|| {
            if grids {
                kernels::mesh_grids(true, packed)
            } else if packed {
                kernels::packed_records(first.kernel)
            } else {
                kernels::bound_tabled(first.kernel)
            }
        });
        let Some(kernel) = bound else {
            return false;
        };
        let table = self.alloc_list_upload(super::Writer::Cpu, run.len() * row, 16);
        if table == 0 {
            return false;
        }
        for (k, r) in run.iter().enumerate() {
            unsafe { std::ptr::copy_nonoverlapping(r.args.as_ptr(), (table as *mut u8).add(k * row), row) };
        }
        kernel.bind(vk, cmd);
        for (k, rows) in run.chunks(MAX_ROWS).enumerate() {
            let at = to_gpu_va(table + (k * MAX_ROWS * row) as u64);
            let max = rows.iter().map(|r| r.max).max().unwrap_or(0);
            let n = rows.len() as u32;
            let (x, y, shift) = if parallel.is_some() {
                (n.div_ceil(8), 1, 0)
            } else if packed {
                let (groups, shift) = kernels::packed_grid(n, max);
                (groups, 1, shift)
            } else {
                (max.div_ceil(64), n, 0)
            };
            let push = [at as u32, (at >> 32) as u32, n, shift];
            unsafe {
                (vk.fns.cmd_push_constants)(cmd, vk.pipeline_layout, VK_SHADER_STAGE_ALL, 0, if packed { 16 } else { 8 }, push.as_ptr().cast());
            }
            let mark = marks::begin_internal(cmd, InternalSite::TabledRecords);
            unsafe { (vk.fns.cmd_dispatch)(cmd, x, y, 1) };
            marks::end(cmd, mark);
        }
        true
    }

    fn run_records_here(&mut self, kernel: Kernel, args: &[u8], max: u32) -> bool {
        self.flush_mesh_rows();
        let Some(vk) = backend::get() else {
            return false;
        };
        self.pause_rendering();
        self.quiesce();
        barriers::before_records(self.cmd, &mut self.dirty_stages);
        if !bind_kernel(self.cmd, kernel, args) {
            return false;
        }
        let mark = marks::begin_internal(self.cmd, InternalSite::RecordsHere);
        unsafe { (vk.fns.cmd_dispatch)(self.cmd, max.div_ceil(64), 1, 1) };
        marks::end(self.cmd, mark);
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
            backend::VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT,
        );
        self.compute_clobbered();
        true
    }

    pub(super) fn dispatch_records(&mut self, va: u64, stride: u32, max: u32, count_va: u64, kind: Records) -> Option<u64> {
        let stats = stats_block(kind);
        let out = self.alloc_list_upload(super::Writer::Gpu, 12 * max as usize, 16);
        if out == 0 || stats == 0 {
            return None;
        }
        let args = kernels::RecordArgs { source: to_gpu_va(va), destination: to_gpu_va(out), count: to_gpu_va(count_va), stats: to_gpu_va(stats), stride, max, words: 3, pad: 0 };
        self.run_records(Kernel::DispatchRecords, bytes_of(&args), max)
            .then_some(out)
    }

    pub(super) fn draw_records(&mut self, va: u64, stride: u32, max: u32, count_va: u64, words: u32) -> Option<u64> {
        let stats = stats_block(if words == 4 { Records::Draw } else { Records::Indexed });
        let out = self.alloc_list_upload(super::Writer::Gpu, kernels::DRAW_RECORD as usize * max as usize, 16);
        if out == 0 || stats == 0 {
            return None;
        }
        let args = kernels::RecordArgs { source: to_gpu_va(va), destination: to_gpu_va(out), count: to_gpu_va(count_va), stats: to_gpu_va(stats), stride, max, words, pad: 0 };
        self.run_records(Kernel::DrawRecords, bytes_of(&args), max)
            .then_some(out)
    }

    pub(super) fn stream_records(&mut self, va: u64, stride: u32, max: u32, count_va: u64, capacity: u32, vertices: u32) -> Option<u64> {
        let stats = stats_block(Records::Mesh);
        let records = max.checked_mul(kernels::MESH_GROUPS.div_ceil(capacity))?;
        let out = self.gpu_output(records as usize * kernels::STREAM_RECORD as usize);
        if out == 0 || stats == 0 {
            return None;
        }
        let args = kernels::RecordArgs {
            source: to_gpu_va(va),
            destination: to_gpu_va(out),
            count: to_gpu_va(count_va),
            stats: to_gpu_va(stats),
            stride,
            max,
            words: capacity | (vertices << 16),
            pad: 0,
        };
        self.run_records(Kernel::MeshStreams, bytes_of(&args), max).then_some(out)
    }

    /// Adds a mesh draw to the batch, its program run ahead of the pass with the batch's other work: where its draw
    /// records will be and how many. `words` are the program's push words. `None` where it has to run in its place.
    pub(super) fn batch_stream(
        &mut self,
        (layout, shader): (pengvin_shader::spirv::MeshStream, crate::vk::ffi::VkShaderEXT),
        size: u64,
        words: &[u32; 64],
        call: DrawCall,
    ) -> Option<(u64, u32)> {
        if layout.writes_memory() || self.counting_statistics() || self.predicate.open || self.predicate.value != 0 {
            return None;
        }
        let limit = BATCH_DRAWS.load(std::sync::atomic::Ordering::Relaxed);
        let (source, stride, count, max) = match call {
            DrawCall::Mesh([n, ..]) if n <= kernels::MESH_GROUPS && limit != 0 => {
                let at = self.transient(12);
                if at == 0 {
                    return None;
                }
                // SAFETY: `at` is 12 bytes of the list's upload memory.
                unsafe { (at as *mut [u32; 3]).write([n, 1, 1]) };
                (at, 12, 0, 1)
            }
            DrawCall::Indirect { range, count, max, .. } if (1..=limit).contains(&max) => {
                (range.address, range.stride, count.address, max)
            }
            _ => return None,
        };
        let bytes = u64::from(layout.group_bytes());
        let needed = known_groups(&call) * bytes;
        if bytes == 0 || needed > size {
            return None;
        }
        let mut reserved = needed;
        if let Some(stream) = self.batch.as_ref().and_then(|b| b.streams.as_ref()) {
            let end = stream.reserved.next_multiple_of(bytes) + needed;
            if end > size || stream.rows + max > limit || !self.stream_rows.holds(max) {
                self.run_batch();
            } else {
                reserved = end;
            }
        }
        let stats = stats_block(Records::Mesh);
        if stats == 0 || kernels::bound(Kernel::MeshRegions).is_none() || !self.open_batch() {
            return None;
        }
        let mut rows = std::mem::take(&mut self.stream_rows);
        let taken = rows.take(max, || {
            const ROWS: usize = kernels::REGION_ROWS as usize;
            let table = self.alloc_list_upload(super::Writer::Cpu, ROWS * size_of::<kernels::RegionArgs>(), 16);
            let records = self.gpu_output(ROWS * kernels::STREAM_RECORD as usize);
            (table != 0 && records != 0).then_some((table, records))
        });
        self.stream_rows = rows;
        let (table, records) = taken?;
        // A batch's later draws take the rows right after its first, or it would have run above.
        let streams = self.batch.as_mut()?.streams.get_or_insert_with(|| Streams {
            table, records, rows: 0, size: size as u32, reserved: 0, draws: self.stream_rows.take_draws(),
        });
        streams.reserved = reserved;
        let first = streams.rows;
        streams.rows += max;
        for index in 0..max {
            let row = first + index;
            let args = kernels::RegionArgs {
                source: to_gpu_va(source + stride * u64::from(index)),
                destination: to_gpu_va(streams.record(row)),
                count: to_gpu_va(count),
                stats: to_gpu_va(stats),
                index,
                vertices: layout.draw_vertices(),
                group_bytes: layout.group_bytes(),
                pad: 0,
            };
            // SAFETY: `take` gave this batch its rows next to each other, and `row` is one of them.
            unsafe { (streams.table as *mut kernels::RegionArgs).add(row as usize).write_unaligned(args) };
        }
        streams.draws.push(StreamDraw { shader, words: *words, rows: first..streams.rows });
        Some((streams.record(first), max))
    }

    pub(super) fn mesh_records(&mut self, va: u64, stride: u32, max: u32, count_va: u64) -> Option<u64> {
        let stats = stats_block(Records::Mesh);
        let out = self.alloc_list_upload(super::Writer::Gpu, 12 * max as usize, 16);
        if out == 0 || stats == 0 {
            return None;
        }
        let args = kernels::MeshArgs {
            source: to_gpu_va(va),
            destination: to_gpu_va(out),
            count: to_gpu_va(count_va),
            stats: to_gpu_va(stats),
            stride,
            max,
            most: kernels::MESH_GROUPS,
            grid_rows: 0,
        };
        self.run_records(Kernel::MeshRecords, bytes_of(&args), max)
            .then_some(out)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Records {
    Dispatch,
    Single,
    Mesh,
    Draw,
    Indexed,
}

const KINDS: [(&str, &[&str]); 5] = [
    ("dispatch (2)", &["x", "y", "z"]),
    ("single dispatch (105)", &["x", "y", "z"]),
    ("mesh dispatch (10)", &["x", "y", "z"]),
    ("draw (0)", &["vertices", "instances", "first vertex", "first instance"]),
    ("indexed draw (1)", &["indices", "instances", "first index", "base vertex", "first instance"]),
];

const WIDE: [&str; 5] = ["y or z not 1", "y or z not 1", "y or z not 1 (run as 1)", "instances capped", "instances capped"];

static STATS: backend::UnifiedArena = backend::UnifiedArena::new(false, 4096);

fn stats_block(kind: Records) -> u64 {
    static BLOCKS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let bytes = 4 * kernels::stat::WORDS;
    let base = *BLOCKS.get_or_init(|| match STATS.alloc(bytes * KINDS.len(), 16) {
        Some(at) => {
            for k in 0..KINDS.len() {
                unsafe { std::ptr::write_volatile((at + k * bytes) as *mut [u32; kernels::stat::WORDS], [0; kernels::stat::WORDS]) };
            }
            at as u64
        }
        None => 0,
    });
    if base == 0 { 0 } else { base + (kind as usize * bytes) as u64 }
}

fn read_stats() -> Option<[[u32; kernels::stat::WORDS]; 5]> {
    let base = stats_block(Records::Dispatch);
    (base != 0).then(|| {
        std::array::from_fn(|k| unsafe {
            std::ptr::read_volatile((base as usize + k * 4 * kernels::stat::WORDS) as *const [u32; kernels::stat::WORDS])
        })
    })
}

fn record_text(block: &[u32; kernels::stat::WORDS], at: usize, first: usize, n: usize) -> String {
    let address = u64::from(block[at]) | u64::from(block[at + 1]) << 32;
    let words = block[first..first + n].iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>().join(", ");
    format!("[{words}] at {address:#x}")
}

fn kind_text(k: usize, block: &[u32; kernels::stat::WORDS]) -> String {
    use kernels::stat;
    let (name, words) = KINDS[k];
    let odd = if block[stat::WIDE] == 0 && block[stat::REFUSED] == 0 {
        String::from("none odd")
    } else {
        format!("last odd {}", record_text(block, stat::ODD_AT, stat::ODD, words.len()))
    };
    format!("indirect {name}: {} {}, {} refused; {odd}", block[stat::WIDE], WIDE[k], block[stat::REFUSED])
}

pub(crate) fn report_refused() {
    use kernels::stat;
    use pengvin_probe::Mutex;
    static TOLD: Mutex<Option<[[u32; stat::WORDS]; 5]>> = Mutex::new(None);
    let Some(blocks) = read_stats() else {
        return;
    };
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let before = told.unwrap_or([[0; stat::WORDS]; 5]);
    *told = Some(blocks);
    drop(told);
    let mesh = Records::Mesh as usize;
    let dropped = blocks[mesh][stat::DROPPED].wrapping_sub(before[mesh][stat::DROPPED]);
    let wanted = blocks[mesh][stat::WANTED];
    // SAFETY: `read_stats` read this word. A batch that writes it in between is told a frame late or not at all.
    unsafe { std::ptr::write_volatile((stats_block(Records::Mesh) as *mut u32).add(stat::WANTED), 0) };
    static LIMIT: Mutex<BatchLimit> = Mutex::new(BatchLimit::new());
    let mut limit = LIMIT.lock().unwrap_or_else(|e| e.into_inner());
    let room = backend::initialized().and_then(|vk| vk.mesh_stream_bytes()).map_or(0, |bytes| (bytes / kernels::WANTED_UNIT) as u32);
    limit.frame(wanted, room, dropped != 0);
    BATCH_DRAWS.store(limit.draws, std::sync::atomic::Ordering::Relaxed);
    if dropped != 0 {
        let mib = |units: u32| (u64::from(units) * kernels::WANTED_UNIT) >> 20;
        tracing::warn!("{dropped} mesh groups did not fit the mesh stream and were not drawn: a batch asked for {} MiB of {}, and now holds {} draws", mib(wanted), mib(room), limit.draws);
    }
    drop(limit);
    for (k, (block, was)) in blocks.iter().zip(&before).enumerate() {
        let refused = block[stat::REFUSED].wrapping_sub(was[stat::REFUSED]);
        let capped = if k >= Records::Draw as usize { block[stat::WIDE].wrapping_sub(was[stat::WIDE]) } else { 0 };
        if refused != 0 || capped != 0 {
            tracing::error!("{refused} records refused, {capped} capped since the last frame; {}", kind_text(k, block));
        }
    }
}

fn buffer_address(resource: This, offset: u64) -> u64 {
    resource::made(resource).map_or(0, |m| if m.address == 0 { 0 } else { m.address + offset })
}

pub(super) extern "win64" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    let l = list(this);
    if l.cmd != 0 {
        l.begin_query(heap, kind, index);
    }
}

pub(super) extern "win64" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    let l = list(this);
    if l.cmd != 0 {
        l.end_query(heap, kind, index);
    }
}

pub(super) extern "win64" fn resolve_queries(
    this: This,
    heap: This,
    kind: u32,
    start: u32,
    n: u32,
    dst: This,
    offset: u64,
) {
    list(this).resolve_queries(heap, kind, start, n, buffer_address(dst, offset));
}

pub(super) extern "win64" fn predication(this: This, buffer: This, offset: u64, op: u32) {
    list(this).set_predicate(buffer_address(buffer, offset), op);
}

pub(super) extern "win64" fn execute_bundle(_this: This, _bundle: This) {
    warn_once!("ExecuteBundle is not supported: the bundle's commands are not run");
}

pub(super) extern "win64" fn wait32(this: This, at: u64, func: u32, reference: u32, mask: u32, _flags: u32) {
    super::accessed(this).wait_memory(at, func, u64::from(reference), u64::from(mask), false);
}

pub(super) extern "win64" fn wait64(this: This, at: u64, func: u32, reference: u64, _flags: u32) {
    super::accessed(this).wait_memory(at, func, reference, u64::MAX, true);
}

const fn can_wait_memory_on_card(provider: crate::vk::host::ProviderFacts, wide: bool) -> bool {
    if wide { provider.wide_memory_waits_on_card } else { provider.memory_waits_on_card }
}

fn run_each(cmd: VkCommandBuffer, vk: &backend::VkBackend, run: &[Recorded], grids: bool) {
    let bound = if grids { kernels::mesh_grids(false, false) } else { run.first().and_then(|r| kernels::bound(r.kernel)) };
    let Some(kernel) = bound else {
        return;
    };
    kernel.bind(vk, cmd);
    for r in run {
        unsafe {
            (vk.fns.cmd_push_constants)(cmd, vk.pipeline_layout, VK_SHADER_STAGE_ALL, 0, kernels::RECORD_ROW as u32, r.args.as_ptr().cast());
        }
        let mark = marks::begin_internal(cmd, InternalSite::BatchRecords);
        unsafe { (vk.fns.cmd_dispatch)(cmd, r.max.div_ceil(64), 1, 1) };
        marks::end(cmd, mark);
    }
}

struct ClockPoolCache {
    free: Vec<VkQueryPool>,
    cap: usize,
}

impl ClockPoolCache {
    const fn new(cap: usize) -> Self {
        Self { free: Vec::new(), cap }
    }

    fn take(&mut self) -> Option<VkQueryPool> {
        self.free.pop()
    }

    fn give(&mut self, pool: VkQueryPool) -> Option<VkQueryPool> {
        if self.free.len() < self.cap {
            self.free.push(pool);
            None
        } else {
            Some(pool)
        }
    }
}

static CLOCK_POOLS: std::sync::Mutex<ClockPoolCache> =
    std::sync::Mutex::new(ClockPoolCache::new(MAX_FREE_CLOCK_POOLS));

struct HeldClockPool(VkQueryPool);

impl Drop for HeldClockPool {
    fn drop(&mut self) {
        if self.0 == 0 {
            return;
        }
        let overflow = CLOCK_POOLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .give(self.0);
        if let Some(pool) = overflow
            && let Some(vk) = backend::initialized()
        {
            vk.destroy_query_pool(pool);
        }
    }
}

fn acquire_clock_pool(vk: &backend::VkBackend) -> Option<VkQueryPool> {
    if let Some(pool) = CLOCK_POOLS.lock().unwrap_or_else(|e| e.into_inner()).take() {
        vk.reset_query_pool(pool, CLOCK_POOL_SLOTS);
        return Some(pool);
    }
    vk.create_query_pool(backend::VK_QUERY_TYPE_TIMESTAMP, CLOCK_POOL_SLOTS, 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClockWriteRefusal {
    NoAllocatorFamily,
    UnsupportedQueue,
    OutsideTitleMemory(u64),
    UnalignedForMarker(u64),
    UnalignedForQuery(u64),
    NoQueryPool,
}

impl std::fmt::Display for ClockWriteRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::NoAllocatorFamily => f.write_str("command allocator has no Vulkan queue family"),
            Self::UnsupportedQueue => f.write_str("queue family does not support GPU timestamp copy"),
            Self::OutsideTitleMemory(dst) => write!(f, "GPU timestamp destination {dst:#x} lies outside title memory"),
            Self::UnalignedForMarker(addr) => write!(f, "GPU timestamp destination {addr:#x} is not 4-byte aligned"),
            Self::UnalignedForQuery(addr) => write!(f, "GPU timestamp destination {addr:#x} is not 8-byte aligned"),
            Self::NoQueryPool => f.write_str("could not allocate timestamp query pool"),
        }
    }
}

pub(super) enum ClockWriteOutcome {
    Written,
    SkippedInvalidDestination,
    Fallback(String),
}

pub(super) const fn arena_holds(origin: u64, span: u64, base: u64, dst: u64, len: u64) -> bool {
    let title_lo = crate::um::SPACE.0 as u64;
    let title_hi = crate::um::SPACE.1 as u64;
    let lo = if origin > title_lo { origin } else { title_lo };
    let hi = if span < title_hi { span } else { title_hi };
    if dst < lo {
        return false;
    }
    let Some(end) = dst.checked_add(len) else {
        return false;
    };
    end <= hi && base.checked_add(end).is_some()
}

pub(super) fn clock_query_plan(
    queue_supports_query: bool,
    in_title_memory: bool,
    dst: u64,
    gpu_address: u64,
) -> Result<(), ClockWriteRefusal> {
    if !in_title_memory {
        return Err(ClockWriteRefusal::OutsideTitleMemory(dst));
    }
    if gpu_address == 0 || !gpu_address.is_multiple_of(4) {
        return Err(ClockWriteRefusal::UnalignedForMarker(gpu_address));
    }
    if !queue_supports_query {
        return Err(ClockWriteRefusal::UnsupportedQueue);
    }
    if !gpu_address.is_multiple_of(8) {
        return Err(ClockWriteRefusal::UnalignedForQuery(gpu_address));
    }
    Ok(())
}

/// Coalesces consecutive `(pool, slot)` entries into `(pool, first, count)` runs for
/// `vkCmdResetQueryPool`, splitting on pool changes or non-contiguous slot indices.
fn coalesce_query_resets(pending: &[PendingClock]) -> Vec<(VkQueryPool, u32, u32)> {
    let mut runs: Vec<(VkQueryPool, u32, u32)> = Vec::new();
    for entry in pending {
        if let Some(last) = runs.last_mut()
            && last.0 == entry.pool
            && last.1.checked_add(last.2) == Some(entry.slot)
        {
            last.2 += 1;
        } else {
            runs.push((entry.pool, entry.slot, 1));
        }
    }
    runs
}

/// Records a bottom-of-pipe 64-bit GPU timestamp write to `address` using a Vulkan timestamp
/// query slot (`vkCmdResetQueryPool` -> `vkCmdWriteTimestamp2` ->
/// `vkCmdCopyQueryPoolResultsToMemoryKHR`) followed by a transfer-write barrier.
///
/// # Safety
/// `cmd` must be recording outside a render pass on a graphics/compute queue family with
/// `timestampValidBits >= 64`; `(pool, slot)` must be a valid timestamp query slot exclusively
/// owned by `cmd`; `address` must be 8-byte aligned and valid for an 8-byte write with
/// `address_flags`.
unsafe fn record_clock_query(
    vk: &backend::VkBackend,
    cmd: VkCommandBuffer,
    pool: VkQueryPool,
    slot: u32,
    address: u64,
    address_flags: u32,
) {
    // SAFETY: caller guarantees `cmd` is recording outside a render pass and `(pool, slot)` is owned by `cmd`.
    unsafe { (vk.ctx.dev.cmd_reset_query_pool)(cmd, pool, slot, 1) };
    let wrote = vk.write_timestamp(cmd, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, pool, slot);
    debug_assert!(wrote, "supports_clock_query verified vkCmdWriteTimestamp2");
    barriers::emit(
        cmd,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
        backend::VK_PIPELINE_STAGE_2_COPY_BIT,
        backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
    );
    let range = VkStridedDeviceAddressRange {
        address,
        size: 8,
        stride: 8,
    };
    // SAFETY: caller guarantees `address` is 8-byte aligned and valid for an 8-byte transfer write.
    unsafe {
        (vk.fns.cmd_copy_query_results)(
            cmd,
            pool,
            slot,
            1,
            &range,
            address_flags,
            backend::VK_QUERY_RESULT_64_BIT | backend::VK_QUERY_RESULT_WAIT_BIT,
        );
    }
    barriers::emit(
        cmd,
        backend::VK_PIPELINE_STAGE_2_COPY_BIT,
        backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        backend::VK_ACCESS_2_MEMORY_READ_BIT | backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
    );
}

/// Copies deferred in-pass timestamp queries to title memory, synchronizes their visibility,
/// and resets the used query slots on the GPU timeline so subsequent command-buffer replays see
/// unavailable slots before `vkCmdWriteTimestamp2`.
///
/// # Safety
/// `cmd` must be recording outside a render pass on a graphics/compute queue family with
/// `timestampValidBits >= 64`; each entry's `(pool, slot)` must be a valid timestamp query slot
/// exclusively owned by `cmd` that was already written by `vkCmdWriteTimestamp2` in `cmd`; each
/// `address` must be 8-byte aligned and valid for an 8-byte transfer write with `address_flags`.
unsafe fn flush_clock_queries(
    vk: &backend::VkBackend,
    cmd: VkCommandBuffer,
    pending: &[PendingClock],
    address_flags: u32,
) {
    if pending.is_empty() {
        return;
    }
    barriers::emit(
        cmd,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
        backend::VK_PIPELINE_STAGE_2_COPY_BIT,
        backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
    );
    for (idx, entry) in pending.iter().enumerate() {
        if pending[..idx].iter().any(|prev| prev.address == entry.address) {
            barriers::emit(
                cmd,
                backend::VK_PIPELINE_STAGE_2_COPY_BIT,
                backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
                backend::VK_PIPELINE_STAGE_2_COPY_BIT,
                backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
            );
        }
        let range = VkStridedDeviceAddressRange {
            address: entry.address,
            size: 8,
            stride: 8,
        };
        // SAFETY: caller guarantees `entry.address` is 8-byte aligned and valid for an 8-byte transfer write.
        unsafe {
            (vk.fns.cmd_copy_query_results)(
                cmd,
                entry.pool,
                entry.slot,
                1,
                &range,
                address_flags,
                backend::VK_QUERY_RESULT_64_BIT | backend::VK_QUERY_RESULT_WAIT_BIT,
            );
        }
    }
    barriers::emit(
        cmd,
        backend::VK_PIPELINE_STAGE_2_COPY_BIT,
        backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        backend::VK_ACCESS_2_MEMORY_READ_BIT | backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
    );
    for (pool, first, count) in coalesce_query_resets(pending) {
        // SAFETY: `cmd` is outside a render pass; `vkCmdResetQueryPool` establishes an implicit
        // execution dependency after the preceding copies and before any replay's timestamp writes.
        unsafe { (vk.ctx.dev.cmd_reset_query_pool)(cmd, pool, first, count) };
    }
}

impl CommandList {
    fn next_clock_slot(&mut self, vk: &backend::VkBackend) -> Option<Slot> {
        if let Some((pool, next)) = self.queries.clock_pool
            && next < CLOCK_POOL_SLOTS
        {
            self.queries.clock_pool = Some((pool, next + 1));
            return Some((pool, next));
        }
        let pool = acquire_clock_pool(vk)?;
        crate::d3d12x::sync::hold(self.cmd, HeldClockPool(pool));
        self.queries.clock_pool = Some((pool, 1));
        Some((pool, 0))
    }

    pub(super) fn flush_pending_clocks(&mut self, vk: &backend::VkBackend) {
        if self.queries.pending_clocks.is_empty() || self.cmd == 0 {
            self.queries.pending_clocks.clear();
            return;
        }
        let pending = std::mem::take(&mut self.queries.pending_clocks);
        // SAFETY: `close_pass` just ended dynamic rendering and closed active queries/predication;
        // every entry in `pending` was validated by `clock_query_plan`, written in `self.cmd` via
        // `vkCmdWriteTimestamp2`, and held by `self.cmd` via `sync::hold`.
        unsafe { flush_clock_queries(vk, self.cmd, &pending, backend::TITLE_ADDRESS) };
        self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
    }

    /// Writes the GPU's 64-bit bottom-of-pipe clock to `dst`. Keeps the patched RADV `radv_um`
    /// timestamp tag path unchanged where supported, and falls back to a Vulkan timestamp query
    /// pool + `vkCmdCopyQueryPoolResultsToMemoryKHR` on stock Vulkan drivers (such as NVIDIA).
    pub(super) fn record_clock(
        &mut self,
        vk: &backend::VkBackend,
        dst: u64,
    ) -> ClockWriteOutcome {
        if vk.ctx.clock_write() {
            if let Err(why) = vk.ctx.cmd_write_clock(self.cmd, dst) {
                return ClockWriteOutcome::Fallback(why.to_string());
            }
            return ClockWriteOutcome::Written;
        }
        let in_title_memory = match vk.ctx.title_provider().ok().and_then(|p| p.arena()) {
            Some(arena) => arena_holds(arena.origin(), arena.span(), arena.base(), dst, 8),
            None => {
                let mem = vk.ctx.host().title_memory();
                arena_holds(
                    crate::um::SPACE.0 as u64,
                    crate::um::SPACE.1 as u64,
                    mem.card_base(),
                    dst,
                    8,
                ) && mem.holds(dst, 8)
            }
        };
        let (supports_query, address, missing_family) = if !in_title_memory {
            (false, 0, false)
        } else {
            let address = to_gpu_va(dst);
            match allocator(self.allocator).and_then(|a| a.family()) {
                Some(family) => (
                    vk.supports_clock_query(family) && crate::d3d12x::sync::clocks_available(),
                    address,
                    false,
                ),
                None => (false, address, true),
            }
        };
        match clock_query_plan(supports_query, in_title_memory, dst, address) {
            Ok(()) => {
                let Some((pool, slot)) = self.next_clock_slot(vk) else {
                    return ClockWriteOutcome::Fallback(ClockWriteRefusal::NoQueryPool.to_string());
                };
                if self.rendering {
                    // Record the timestamp inside the active dynamic render pass without splitting
                    // it. `acquire_clock_pool` host-resets every pool before first execution, and
                    // `close_pass` copies the result out and resets the slot on the GPU timeline.
                    let wrote = vk.write_timestamp(
                        self.cmd,
                        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                        pool,
                        slot,
                    );
                    debug_assert!(wrote, "supports_clock_query verified vkCmdWriteTimestamp2");
                    self.queries.pending_clocks.push(PendingClock {
                        pool,
                        slot,
                        address,
                    });
                } else {
                    self.quiesce();
                    // SAFETY: `!self.rendering` and `quiesce` left any active queries/predication;
                    // `supports_clock_query` verified the allocator's actual queue family;
                    // `clock_query_plan` verified arena bounds and 8-byte alignment; `(pool, slot)`
                    // is owned by `self.cmd` via `sync::hold` through GPU completion, and
                    // `sync::clock_query_recorded` orders any cross-lane replay of `self.cmd`.
                    unsafe {
                        record_clock_query(vk, self.cmd, pool, slot, address, backend::TITLE_ADDRESS);
                    }
                    self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
                }
                crate::d3d12x::sync::clock_query_recorded(self.cmd);
                ClockWriteOutcome::Written
            }
            Err(ClockWriteRefusal::OutsideTitleMemory(bad_dst)) => {
                static SEEN: std::sync::Once = std::sync::Once::new();
                SEEN.call_once(|| {
                    tracing::warn!(
                        dst = format_args!("{bad_dst:#x}"),
                        "skipping GPU timestamp write outside title memory"
                    );
                });
                ClockWriteOutcome::SkippedInvalidDestination
            }
            Err(ClockWriteRefusal::UnalignedForMarker(addr)) => {
                static SEEN: std::sync::Once = std::sync::Once::new();
                SEEN.call_once(|| {
                    tracing::warn!(
                        dst = format_args!("{dst:#x}"),
                        addr = format_args!("{addr:#x}"),
                        "skipping GPU timestamp write to unaligned destination"
                    );
                });
                ClockWriteOutcome::SkippedInvalidDestination
            }
            Err(ClockWriteRefusal::UnsupportedQueue) if missing_family => {
                ClockWriteOutcome::Fallback(ClockWriteRefusal::NoAllocatorFamily.to_string())
            }
            Err(why) => ClockWriteOutcome::Fallback(why.to_string()),
        }
    }
}

#[cfg(test)]
mod clock_query_tests {
    use super::*;

    #[test]
    fn arena_holds_enforces_identity_and_rebased_bounds() {
        let title_lo = crate::um::SPACE.0 as u64;
        let title_hi = crate::um::SPACE.1 as u64;
        let cases = [
            // Identity-mapped capture-replay arena: [0x1000_0000, 0x2000_0000), base = 0
            ("identity below origin", 0x1000_0000, 0x2000_0000, 0, 0x0fff_fff8, 8, false),
            ("identity straddling origin", 0x1000_0000, 0x2000_0000, 0, 0x0fff_fffc, 8, false),
            ("identity at origin", 0x1000_0000, 0x2000_0000, 0, 0x1000_0000, 8, true),
            ("identity at last 8 bytes", 0x1000_0000, 0x2000_0000, 0, 0x1fff_fff8, 8, true),
            ("identity straddling end", 0x1000_0000, 0x2000_0000, 0, 0x1fff_fffc, 8, false),
            ("identity at exclusive end", 0x1000_0000, 0x2000_0000, 0, 0x2000_0000, 8, false),
            ("identity dst overflow", 0x1000_0000, u64::MAX, 0, u64::MAX - 4, 8, false),
            ("identity above title window", title_lo, title_hi + 0x1000, 0, title_hi, 8, false),
            ("identity at title window end", title_lo, title_hi + 0x1000, 0, title_hi - 8, 8, true),
            // Rebased arena (capture-replay unavailable): origin = 0, [0, 0x1000_0000), base = 0x7000_0000_0000
            ("rebased below title window", 0, 0x1000_0000, 0x7000_0000_0000, 0x1000, 8, false),
            ("rebased straddling title window start", 0, 0x1000_0000, 0x7000_0000_0000, title_lo - 4, 8, false),
            ("rebased at first valid title address", 0, 0x1000_0000, 0x7000_0000_0000, title_lo, 8, true),
            ("rebased at last 8 bytes", 0, 0x1000_0000, 0x7000_0000_0000, 0x0fff_fff8, 8, true),
            ("rebased at exclusive end", 0, 0x1000_0000, 0x7000_0000_0000, 0x1000_0000, 8, false),
            ("rebased gpu va overflow", 0, 0x1000_0000, u64::MAX - title_lo, title_lo, 8, false),
        ];
        for (name, origin, span, base, dst, len, want) in cases {
            assert_eq!(arena_holds(origin, span, base, dst, len), want, "case {name}");
        }
    }

    #[test]
    fn clock_query_plan_validates_bounds_alignment_and_queue_support() {
        let cases = [
            ("aligned fallback on supported queue", true, true, 0x1008, 0x1008, Ok(())),
            ("outside title memory skips query pool", true, false, 0x9000, 0x9000, Err(ClockWriteRefusal::OutsideTitleMemory(0x9000))),
            ("unsupported queue with 8-byte aligned falls back", false, true, 0x1008, 0x1008, Err(ClockWriteRefusal::UnsupportedQueue)),
            ("unsupported queue with odd address skips marker", false, true, 0x1001, 0x1001, Err(ClockWriteRefusal::UnalignedForMarker(0x1001))),
            ("zero address skips marker", true, true, 0x1008, 0, Err(ClockWriteRefusal::UnalignedForMarker(0))),
            ("4-byte aligned address falls back to markers", true, true, 0x1004, 0x1004, Err(ClockWriteRefusal::UnalignedForQuery(0x1004))),
            ("odd address skips marker", true, true, 0x1001, 0x1001, Err(ClockWriteRefusal::UnalignedForMarker(0x1001))),
        ];
        for (name, supports_query, in_mem, dst, address, want) in cases {
            assert_eq!(
                clock_query_plan(supports_query, in_mem, dst, address),
                want,
                "case {name}"
            );
        }
    }

    #[test]
    fn coalesce_query_resets_merges_contiguous_runs_and_splits_gaps_or_pools() {
        let entry = |pool, slot| PendingClock { pool, slot, address: 0x1000 };
        type QueryCase<'a> = (&'a str, &'a [PendingClock], &'a [(VkQueryPool, u32, u32)]);
        let cases: &[QueryCase<'_>] = &[
            ("empty", &[], &[]),
            ("single slot", &[entry(1, 3)], &[(1, 3, 1)]),
            ("contiguous slots", &[entry(1, 0), entry(1, 1), entry(1, 2)], &[(1, 0, 3)]),
            (
                "pool rollover",
                &[entry(1, 14), entry(1, 15), entry(2, 0), entry(2, 1)],
                &[(1, 14, 2), (2, 0, 2)],
            ),
            (
                "gap in same pool",
                &[entry(1, 0), entry(1, 2), entry(1, 3)],
                &[(1, 0, 1), (1, 2, 2)],
            ),
            (
                "out of order slots",
                &[entry(1, 2), entry(1, 1)],
                &[(1, 2, 1), (1, 1, 1)],
            ),
        ];
        for &(name, input, want) in cases {
            assert_eq!(coalesce_query_resets(input), want, "case {name}");
        }
    }

    #[test]
    #[ignore = "hardware: Vulkan GPU with VK_KHR_device_address_commands and timestamps"]
    fn clock_query_writes_64bit_timestamps_matching_query_pool_results() {
        use crate::vk::context::VkBufferAlloc;
        use crate::vk::ffi::{
            VK_ACCESS_2_HOST_READ_BIT, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_PIPELINE_STAGE_2_HOST_BIT,
        };

        struct PoolGuard(&'static backend::VkBackend, VkQueryPool);
        impl Drop for PoolGuard {
            fn drop(&mut self) {
                self.0.destroy_query_pool(self.1);
            }
        }
        struct BufGuard(&'static backend::VkBackend, Option<VkBufferAlloc>);
        impl Drop for BufGuard {
            fn drop(&mut self) {
                if let Some(buf) = self.1.take() {
                    self.0.ctx.destroy_buffer_alloc(buf);
                }
            }
        }

        let vk = backend::get().expect("VkBackend");
        assert!(
            vk.supports_clock_query(vk.graphics_family),
            "graphics queue family {} must support timestamp query copy",
            vk.graphics_family
        );
        let pool = PoolGuard(
            vk,
            vk.create_query_pool(backend::VK_QUERY_TYPE_TIMESTAMP, 2, 0)
                .expect("timestamp query pool"),
        );
        let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let slots = BufGuard(
            vk,
            Some(
                vk.ctx
                    .create_buffer(
                        32,
                        VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                        host,
                        true,
                    )
                    .expect("slots buffer"),
            ),
        );
        let slots_buf = slots.1.as_ref().unwrap();

        const SENTINEL: u64 = 0xabab_abab_abab_abab;
        // SAFETY: `slots_buf` is 32 bytes of host-visible coherent memory.
        unsafe { std::ptr::write_bytes(slots_buf.mapped, 0xab, 32) };

        vk.ctx
            .submit_one_shot(vk.ctx.graphics_queue(), |cmd| {
                // SAFETY: `cmd` is recording outside a render pass on the graphics queue;
                // `slots_buf.device_address + 8` and `+ 16` are 8-byte aligned inside `slots_buf`.
                unsafe {
                    record_clock_query(vk, cmd, pool.1, 0, slots_buf.device_address + 8, backend::TITLE_ADDRESS);
                    record_clock_query(vk, cmd, pool.1, 1, slots_buf.device_address + 16, backend::TITLE_ADDRESS);
                }
                barriers::emit(
                    cmd,
                    backend::VK_PIPELINE_STAGE_2_COPY_BIT,
                    backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    VK_PIPELINE_STAGE_2_HOST_BIT,
                    VK_ACCESS_2_HOST_READ_BIT,
                );
                Ok(())
            })
            .expect("timestamp query submission");

        let expected = vk
            .query_results::<2>(pool.1, 0)
            .expect("64-bit timestamp query pool results");
        // SAFETY: submission completed via `submit_one_shot`'s fence wait and host-read barrier.
        let read = |i: usize| unsafe { slots_buf.mapped.cast::<u64>().add(i).read_volatile() };
        let values = [read(0), read(1), read(2), read(3)];

        assert_eq!(values[0], SENTINEL, "leading guard word modified");
        assert_eq!(values[1], expected[0], "first 64-bit timestamp mismatch");
        assert_eq!(values[2], expected[1], "second 64-bit timestamp mismatch");
        assert_eq!(values[3], SENTINEL, "trailing guard word modified");
    }

    #[test]
    #[ignore = "hardware: Vulkan GPU with VK_KHR_device_address_commands and timestamps"]
    fn in_pass_clock_query_writes_timestamps_and_replays_without_splitting_pass() {
        use crate::vk::context::VkBufferAlloc;
        use crate::vk::ffi::{
            VK_ACCESS_2_HOST_READ_BIT, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
            VK_NULL_HANDLE, VK_PIPELINE_STAGE_2_HOST_BIT,
            VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            VK_STRUCTURE_TYPE_SUBMIT_INFO_2, VK_SUCCESS, VK_TRUE, VkCommandBufferAllocateInfo,
            VkCommandBufferBeginInfo, VkCommandBufferSubmitInfo, VkCommandPool,
            VkCommandPoolCreateInfo, VkFence, VkFenceCreateInfo, VkSubmitInfo2,
        };

        struct PoolGuard(&'static backend::VkBackend, VkQueryPool);
        impl Drop for PoolGuard {
            fn drop(&mut self) {
                self.0.destroy_query_pool(self.1);
            }
        }
        struct BufGuard(&'static backend::VkBackend, Option<VkBufferAlloc>);
        impl Drop for BufGuard {
            fn drop(&mut self) {
                if let Some(buf) = self.1.take() {
                    self.0.ctx.destroy_buffer_alloc(buf);
                }
            }
        }
        struct CmdPoolGuard(&'static backend::VkBackend, VkCommandPool);
        impl Drop for CmdPoolGuard {
            fn drop(&mut self) {
                if self.1 != VK_NULL_HANDLE {
                    unsafe {
                        (self.0.ctx.dev.destroy_command_pool)(
                            self.0.ctx.device,
                            self.1,
                            std::ptr::null(),
                        );
                    }
                }
            }
        }
        struct FenceGuard(&'static backend::VkBackend, VkFence);
        impl Drop for FenceGuard {
            fn drop(&mut self) {
                if self.1 != VK_NULL_HANDLE {
                    unsafe {
                        (self.0.ctx.dev.destroy_fence)(
                            self.0.ctx.device,
                            self.1,
                            std::ptr::null(),
                        );
                    }
                }
            }
        }

        let vk = backend::get().expect("VkBackend");
        assert!(vk.supports_clock_query(vk.graphics_family));
        let begin_fn = vk.fns.cmd_begin_rendering.expect("vkCmdBeginRendering");
        let end_fn = vk.fns.cmd_end_rendering.expect("vkCmdEndRendering");
        let pool = PoolGuard(
            vk,
            vk.create_query_pool(backend::VK_QUERY_TYPE_TIMESTAMP, 2, 0)
                .expect("timestamp query pool"),
        );
        let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let slots = BufGuard(
            vk,
            Some(
                vk.ctx
                    .create_buffer(
                        32,
                        VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                        host,
                        true,
                    )
                    .expect("slots buffer"),
            ),
        );
        let slots_buf = slots.1.as_ref().unwrap();
        let pending = [
            PendingClock { pool: pool.1, slot: 0, address: slots_buf.device_address + 8 },
            PendingClock { pool: pool.1, slot: 1, address: slots_buf.device_address + 16 },
        ];
        let rendering = backend::VkRenderingInfo {
            s_type: backend::VK_STRUCTURE_TYPE_RENDERING_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            render_area: backend::VkRect2D {
                offset: backend::VkOffset2D { x: 0, y: 0 },
                extent: backend::VkExtent2D { width: 1, height: 1 },
            },
            layer_count: 1,
            view_mask: 0,
            color_attachment_count: 0,
            p_color_attachments: std::ptr::null(),
            p_depth_attachment: std::ptr::null(),
            p_stencil_attachment: std::ptr::null(),
        };

        let queue = vk.ctx.graphics_queue();
        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            queueFamilyIndex: queue.family(),
        };
        let mut raw_cmd_pool = VK_NULL_HANDLE;
        assert_eq!(
            unsafe {
                (vk.ctx.dev.create_command_pool)(
                    vk.ctx.device,
                    &pool_info,
                    std::ptr::null(),
                    &mut raw_cmd_pool,
                )
            },
            VK_SUCCESS
        );
        let cmd_pool = CmdPoolGuard(vk, raw_cmd_pool);

        let alloc_info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: cmd_pool.1,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        assert_eq!(
            unsafe { (vk.ctx.dev.allocate_command_buffers)(vk.ctx.device, &alloc_info, &mut cmd) },
            VK_SUCCESS
        );

        let begin_info = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            pInheritanceInfo: std::ptr::null(),
        };
        assert_eq!(
            unsafe { (vk.ctx.dev.begin_command_buffer)(cmd, &begin_info) },
            VK_SUCCESS
        );
        // SAFETY: `cmd` is recording on the graphics queue; `pool` was host-reset before run 1
        // and is GPU-reset by `flush_clock_queries` at the end of each execution for replay.
        unsafe {
            begin_fn(cmd, &rendering);
            assert!(vk.write_timestamp(cmd, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, pool.1, 0));
            assert!(vk.write_timestamp(cmd, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, pool.1, 1));
            end_fn(cmd);
            flush_clock_queries(vk, cmd, &pending, backend::TITLE_ADDRESS);
        }
        barriers::emit(
            cmd,
            backend::VK_PIPELINE_STAGE_2_COPY_BIT,
            backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
            VK_PIPELINE_STAGE_2_HOST_BIT,
            VK_ACCESS_2_HOST_READ_BIT,
        );
        assert_eq!(unsafe { (vk.ctx.dev.end_command_buffer)(cmd) }, VK_SUCCESS);

        let fence_info = VkFenceCreateInfo {
            sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
        };
        let mut raw_fence = VK_NULL_HANDLE;
        assert_eq!(
            unsafe {
                (vk.ctx.dev.create_fence)(
                    vk.ctx.device,
                    &fence_info,
                    std::ptr::null(),
                    &mut raw_fence,
                )
            },
            VK_SUCCESS
        );
        let fence = FenceGuard(vk, raw_fence);

        let cmd_submit = VkCommandBufferSubmitInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            pNext: std::ptr::null(),
            commandBuffer: cmd,
            deviceMask: 0,
        };
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: 0,
            pWaitSemaphoreInfos: std::ptr::null(),
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd_submit,
            signalSemaphoreInfoCount: 0,
            pSignalSemaphoreInfos: std::ptr::null(),
        };

        const SENTINEL: u64 = 0xabab_abab_abab_abab;
        let submit_once = || -> [u64; 4] {
            // SAFETY: `slots_buf` is 32 bytes of host-visible coherent memory; previous execution
            // already completed before resetting the buffer.
            unsafe { std::ptr::write_bytes(slots_buf.mapped, 0xab, 32) };
            assert_eq!(
                unsafe { (vk.ctx.dev.reset_fences)(vk.ctx.device, 1, &fence.1) },
                VK_SUCCESS
            );
            queue
                .submit2(vk.ctx, std::slice::from_ref(&submit), fence.1)
                .expect("in-pass timestamp query submission");
            assert_eq!(
                unsafe {
                    (vk.ctx.dev.wait_for_fences)(vk.ctx.device, 1, &fence.1, VK_TRUE, u64::MAX)
                },
                VK_SUCCESS
            );
            let read = |i: usize| unsafe { slots_buf.mapped.cast::<u64>().add(i).read_volatile() };
            [read(0), read(1), read(2), read(3)]
        };

        for label in ["run1", "run2 replay"] {
            let values = submit_once();
            assert_eq!(values[0], SENTINEL, "{label}: leading guard word modified");
            assert_ne!(values[1], 0, "{label}: first timestamp must be non-zero");
            assert_ne!(values[1], SENTINEL, "{label}: first timestamp was not written");
            assert_ne!(values[2], 0, "{label}: second timestamp must be non-zero");
            assert_ne!(values[2], SENTINEL, "{label}: second timestamp was not written");
            assert!(values[2] >= values[1], "{label}: timestamps must be monotonic");
            assert_eq!(values[3], SENTINEL, "{label}: trailing guard word modified");
        }
    }
}

#[cfg(test)]
mod batch_limit_tests {
    use super::{BatchLimit, DrawCall, StreamRows, kernels::REGION_ROWS, known_groups};
    use crate::d3d12x::backend::{VkDeviceAddressRange, VkStridedDeviceAddressRange};
    use crate::d3d12x::indirect;

    const ROOM: u32 = 1 << 15;

    /// Plays frames of full batches of draws of `each` units, whose reports come `late` frames after recording:
    /// how many lost draws, and the lowest limit on the way.
    fn play(limit: &mut BatchLimit, frames: u32, each: u32, late: usize) -> (u32, u32) {
        let mut under_way = std::collections::VecDeque::from(vec![(0, false); late]);
        let (mut lost, mut lowest) = (0, limit.draws);
        for _ in 0..frames {
            let wanted = limit.draws * each;
            under_way.push_back((wanted, wanted > ROOM));
            let (wanted, dropped) = under_way.pop_front().unwrap();
            lost += u32::from(dropped);
            limit.frame(wanted, ROOM, dropped);
            lowest = lowest.min(limit.draws);
        }
        (lost, lowest)
    }

    /// The reports of frames recorded before a cut must not cut again: that took a scene from 256 draws a batch
    /// to one, and from 25 fps to 5.
    #[test]
    fn a_heavy_scene_settles_at_what_fits_and_a_light_one_gets_full_batches_back() {
        for late in 0..=3 {
            let mut limit = BatchLimit::new();
            let (lost, lowest) = play(&mut limit, 2000, ROOM / 100, late);
            assert!(lowest >= 50 && limit.draws <= 100, "late {late}: {lowest} to {} draws", limit.draws);
            assert!(lost <= 1 + late as u32, "late {late}: {lost} frames lost draws");
            play(&mut limit, 400, 1, late);
            assert_eq!(limit.draws, REGION_ROWS, "late {late}");
        }
    }

    /// Reserving the most an indirect draw can have left every one of them out of the batches, as no stream holds
    /// 65,535 groups of any size the title uses: 4 fps instead of 26.
    #[test]
    fn only_a_draw_whose_groups_are_known_reserves_room() {
        let args = VkStridedDeviceAddressRange { address: 0, size: 0, stride: 12 };
        let count = VkDeviceAddressRange { address: 0, size: 0 };
        let indirect = DrawCall::Indirect { kind: indirect::ARG_DISPATCH_MESH, range: args, count, max: 1 };
        assert_eq!(known_groups(&indirect), 0);
        assert_eq!(known_groups(&DrawCall::Mesh([300, 1, 1])), 300);
    }

    #[test]
    fn demand_that_rises_over_some_frames_loses_no_draws() {
        for late in 0..=3 {
            let mut limit = BatchLimit::new();
            let mut under_way = std::collections::VecDeque::from(vec![(0, false); late]);
            for step in 0..400 {
                // Of full batches: from a third of the room to three times all of it.
                let wanted = limit.draws * (ROOM / 3 + step * ROOM / 150) / REGION_ROWS;
                under_way.push_back((wanted, wanted > ROOM));
                let (wanted, dropped) = under_way.pop_front().unwrap();
                assert!(!dropped, "late {late}: step {step} lost draws at {} a batch", limit.draws);
                limit.frame(wanted, ROOM, dropped);
            }
            assert!(limit.draws >= 32, "late {late}: {} draws", limit.draws);
        }
    }

    /// Cutting a batch does not make its largest draw smaller, and that one fits.
    #[test]
    fn one_large_draw_that_fits_does_not_end_batching() {
        let mut limit = BatchLimit::new();
        for _ in 0..2000 {
            limit.frame(ROOM * 9 / 10, ROOM, false);
            assert!(limit.draws >= 32, "{} draws", limit.draws);
        }
    }

    /// A draw that does not fit alone must end at "no batches", which loses nothing, and be tried ever more rarely.
    #[test]
    fn a_draw_too_big_for_the_stream_stops_batching() {
        let mut limit = BatchLimit::new();
        assert!(play(&mut limit, 20_000, 2 * ROOM, 3).0 < 60);
        assert_eq!(limit.draws, 0);
    }

    /// A list that closes a batch at every draw took a whole table for each, until the memory below 4 GiB ran out.
    #[test]
    fn batches_of_one_draw_share_a_table() {
        let mut rows = StreamRows::default();
        let mut tables = 0;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..4 * REGION_ROWS {
            let (table, records) = rows.take(1, || { tables += 1; Some((tables << 32, (tables << 32) + (1 << 31))) }).unwrap();
            assert!(seen.insert(table) && seen.insert(records), "two draws share a row");
        }
        assert_eq!(tables, 4);
    }

    #[test]
    fn rows_of_one_draw_never_cross_into_another_table() {
        let mut rows = StreamRows::default();
        let first = rows.take(200, || Some((1 << 32, 1 << 33))).unwrap();
        assert!(!rows.holds(57) && rows.holds(56));
        assert_eq!(first, (1 << 32, 1 << 33));
        assert_eq!(rows.take(57, || Some((2 << 32, 2 << 33))), Some((2 << 32, 2 << 33)));
        assert_eq!(rows.take(REGION_ROWS, || None), None);
    }
}

#[cfg(test)]
mod stream_tests;
