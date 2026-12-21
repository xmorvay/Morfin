use std::ffi::{CStr, c_void};
use std::sync::{LazyLock, Mutex};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pengvin_probe::facts::{self, Command};

use super::super::context::VkContext;
use super::super::ffi;
use super::super::ffi::{
    PFN_vkDestroyQueryPool, PFN_vkResetCommandBuffer, PFN_vkResetCommandPool,
    PFN_vkAllocateCommandBuffers, PFN_vkCmdWriteTimestamp2, PFN_vkCreateQueryPool, PFN_vkDestroyCommandPool,
    PFN_vkFreeCommandBuffers, PFN_vkGetQueryPoolResults, PFN_vkResetQueryPool, VK_PIPELINE_BIND_POINT_COMPUTE,
    VK_PIPELINE_BIND_POINT_GRAPHICS, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_QUERY_RESULT_64_BIT,
    VK_QUERY_RESULT_WITH_AVAILABILITY_BIT, VK_QUERY_TYPE_TIMESTAMP, VK_SHADER_STAGE_COMPUTE_BIT, VK_SHADER_STAGE_FRAGMENT_BIT,
    VK_SHADER_STAGE_GEOMETRY_BIT, VK_SHADER_STAGE_MESH_BIT_EXT, VK_SHADER_STAGE_TASK_BIT_EXT, VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT,
    VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT, VK_SHADER_STAGE_VERTEX_BIT, VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
    VkCommandBuffer, VkCommandBufferAllocateInfo, VkCommandPool, VkDevice, VkQueryPool, VkQueryPoolCreateInfo,
    VkQueueFamilyProperties,
};
use super::{PROBE, Probe, SHARDS, Stamper, shard};
use crate::fast_hash::FastMap;

pub(super) const QUERIES: u32 = 128;
pub(super) const CHUNKS: u32 = 8192;
// as PengVIn's RADV keys a draw's shader objects
const GRAPHICS_STAGES: [u32; 7] = [
    VK_SHADER_STAGE_VERTEX_BIT,
    VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT,
    VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT,
    VK_SHADER_STAGE_GEOMETRY_BIT,
    VK_SHADER_STAGE_TASK_BIT_EXT,
    VK_SHADER_STAGE_MESH_BIT_EXT,
    VK_SHADER_STAGE_FRAGMENT_BIT,
];

pub(super) struct Queries {
    device: VkDevice,
    pool: VkQueryPool,
    destroyed: AtomicBool,
    destroy_pool: PFN_vkDestroyQueryPool,
    free: Mutex<Vec<u32>>,
    write: PFN_vkCmdWriteTimestamp2,
    reset: PFN_vkResetQueryPool,
    results: PFN_vkGetQueryPoolResults,
    lists: [Mutex<FastMap<u64, Queried>>; SHARDS],
}

// the command buffers of each pool, kept from before the probe starts, so a destroyed pool lets go of its lists
static POOLS: LazyLock<Mutex<FastMap<VkCommandPool, Vec<u64>>>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Queried {
    list: u64,
    chunks: Vec<u32>,
    used: u32,
    unstamped: u32,
    call: u32,
    bound: Bound,
    packed: Vec<u64>,
    origins: Vec<u64>,
    closed: bool,
    single: bool,
    submitted: bool,
    read: bool,
}

#[derive(Default)]
struct Bound {
    graphics: [u64; 8],
    compute: [u64; 2],
    state: Option<(bool, u64)>,
}

impl Bound {
    // keyed as PengVIn's RADV keys a command's state: the pipeline, then each stage's shader object
    fn state(&mut self, kind: Command) -> u64 {
        let graphics = match kind {
            Command::Draw | Command::DrawIndexed | Command::DrawIndirect | Command::DrawIndexedIndirect | Command::Mesh | Command::MeshIndirect => true,
            Command::Dispatch | Command::DispatchIndirect => false,
            _ => return 0,
        };
        if let Some((was, id)) = self.state
            && was == graphics
        {
            return id;
        }
        let key: &[u64] = if graphics { &self.graphics } else { &self.compute };
        let id = super::state(std::ptr::null_mut(), key[0], key[1..].as_ptr(), key.len() as u32 - 1);
        self.state = Some((graphics, id));
        id
    }
}

fn found<T: Copy>(device: VkDevice, name: &CStr) -> Option<T> {
    let address = super::super::ffi::driver_proc_addr(device, name)?;
    Some(unsafe { std::mem::transmute_copy::<unsafe extern "system" fn(), T>(&address) })
}

fn queries_supported(
    host_query_reset: bool,
    timestamp_period_ns: f32,
    stamp_families: &[u32],
    families: &[VkQueueFamilyProperties],
) -> Result<(), &'static str> {
    if !host_query_reset {
        return Err("profiling: this driver has no stamps of its own and cannot reset queries from the host, so what the card ran is not recorded; the RADV of deps/mesa stamps");
    }
    // the reader puts the card's ticks on our clock as they are, so a stamp that wraps would be lost
    let narrow = |family: &u32| families.get(*family as usize).is_none_or(|family| family.timestampValidBits < 64);
    if !timestamp_period_ns.is_finite() || timestamp_period_ns <= 0.0 || stamp_families.iter().any(narrow) {
        return Err("profiling: this driver has no stamps of its own and no 64-bit timestamps on every queue we use, so what the card ran is not recorded; the RADV of deps/mesa stamps");
    }
    Ok(())
}

pub(super) fn start(ctx: &VkContext, families: &[VkQueueFamilyProperties]) -> Option<Queries> {
    let (Some(destroy_pool), Some(create), Some(reset), Some(write), Some(results)) = (
        found::<PFN_vkDestroyQueryPool>(ctx.device, c"vkDestroyQueryPool"),
        found::<PFN_vkCreateQueryPool>(ctx.device, c"vkCreateQueryPool"),
        found::<PFN_vkResetQueryPool>(ctx.device, c"vkResetQueryPool"),
        found::<PFN_vkCmdWriteTimestamp2>(ctx.device, c"vkCmdWriteTimestamp2"),
        found::<PFN_vkGetQueryPoolResults>(ctx.device, c"vkGetQueryPoolResults"),
    ) else {
        tracing::warn!("profiling: this driver has neither PengVIn's stamps nor timestamp queries, so what the card ran is not recorded");
        return None;
    };
    if let Err(why) = queries_supported(ctx.host_query_reset, ctx.timestamp_period_ns, &ctx.stamp_families, families) {
        tracing::warn!("{why}");
        return None;
    }
    let info = VkQueryPoolCreateInfo {
        sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        queryType: VK_QUERY_TYPE_TIMESTAMP,
        queryCount: QUERIES * CHUNKS,
        pipelineStatistics: 0,
    };
    let mut pool = 0;
    let made = unsafe { create(ctx.device, &info, std::ptr::null(), &mut pool) };
    if made != 0 {
        tracing::warn!(made, "profiling: no query pool for the card's stamps");
        return None;
    }
    for (family, properties) in families.iter().enumerate() {
        pengvin_probe::emit!(QueryStamps { family: family as u32, valid_bits: properties.timestampValidBits });
    }
    tracing::info!("profiling: timestamp queries cover single-use command buffers only; reusable title lists and deep frames need driver stamps");
    Some(Queries {
        device: ctx.device,
        pool,
        destroyed: AtomicBool::new(false),
        destroy_pool,
        free: Mutex::new((0..CHUNKS).rev().collect()),
        write,
        reset,
        results,
        lists: std::array::from_fn(|_| Mutex::new(FastMap::default())),
    })
}

impl Queries {
    fn lists(&self, cmd: u64) -> std::sync::MutexGuard<'_, FastMap<u64, Queried>> {
        self.lists[shard(cmd)].lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn destroy(&self) {
        if !self.destroyed.swap(true, Ordering::AcqRel) {
            unsafe { (self.destroy_pool)(self.device, self.pool, std::ptr::null()) };
        }
    }

    pub(super) fn began(&self, cmd: VkCommandBuffer, list: u64, single: bool) {
        let old = self.lists(cmd as u64).insert(cmd as u64, Queried { list, single, ..Queried::default() });
        if let Some(old) = old {
            self.release(old);
        }
        if single {
            self.stamp(cmd, None);
        } else {
            pengvin_probe::count!("card: reusable recordings without timestamp queries", 1);
        }
    }

    fn retire(&self, cmd: VkCommandBuffer) -> Option<u64> {
        let old = self.lists(cmd as u64).remove(&(cmd as u64))?;
        let list = old.list;
        self.release(old);
        Some(list)
    }

    pub(super) fn forget(&self, probe: &Probe, cmd: VkCommandBuffer) {
        if let Some(list) = self.retire(cmd) {
            let mut cmds = probe.cmds[shard(cmd as u64)].lock().unwrap_or_else(|e| e.into_inner());
            if cmds.get(&(cmd as u64)) == Some(&list) {
                cmds.remove(&(cmd as u64));
            }
            drop(cmds);
            super::forget(probe, list);
        }
    }

    fn release(&self, old: Queried) {
        if self.destroyed.load(Ordering::Acquire) {
            return;
        }
        let mut recycle = true;
        if old.closed && !old.submitted {
            pengvin_probe::count!("card: lists closed and never run", 1);
        } else if old.submitted && !old.read && old.used > 0 {
            if let Some(ticks) = self.ticks(&old) {
                pengvin_probe::emit!(Stamps { list: old.list, first: 0 }, &ticks);
            } else {
                pengvin_probe::count!("card: timestamp lists unreadable at retirement", 1);
                // keep ranges out of the free list when queries are still pending or unreadable
                recycle = false;
            }
        }
        if recycle && !old.chunks.is_empty() {
            self.free.lock().unwrap_or_else(|e| e.into_inner()).extend(old.chunks);
        }
    }

    // single-view only (viewMask == 0): each vkCmdWriteTimestamp2 consumes one query slot
    fn stamp(&self, cmd: VkCommandBuffer, kind: Option<Command>) {
        if self.destroyed.load(Ordering::Acquire) {
            return;
        }
        let query = {
            let mut lists = self.lists(cmd as u64);
            let Some(queried) = lists.get_mut(&(cmd as u64)) else {
                return;
            };
            // once a stamp is missed, a later one would add the missed command's time to its own
            if queried.closed {
                return;
            }
            if !queried.single || queried.unstamped > 0 {
                queried.unstamped += 1;
                return;
            }
            let index = queried.used;
            let chunk = match queried.chunks.get((index / QUERIES) as usize) {
                Some(&chunk) => Some(chunk),
                None if kind.is_none() || index > 0 => {
                    let next = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop();
                    if let Some(chunk) = next {
                        unsafe { (self.reset)(self.device, self.pool, chunk * QUERIES, QUERIES) };
                        queried.chunks.push(chunk);
                    }
                    next
                }
                None => None,
            };
            let Some(chunk) = chunk else {
                if kind.is_some() {
                    queried.unstamped += 1;
                }
                return;
            };
            if let Some(kind) = kind {
                let state = queried.bound.state(kind);
                queried.packed.push(facts::pack(kind, state, queried.call));
                queried.origins.push(pengvin_probe::origin());
            }
            queried.used += 1;
            chunk * QUERIES + index % QUERIES
        };
        unsafe { (self.write)(cmd, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, self.pool, query) };
    }

    pub(super) fn tag(&self, cmd: VkCommandBuffer, call: u32) {
        if let Some(queried) = self.lists(cmd as u64).get_mut(&(cmd as u64)) {
            queried.call = call;
        }
    }

    fn bind(&self, cmd: VkCommandBuffer, set: impl FnOnce(&mut Bound)) {
        if let Some(queried) = self.lists(cmd as u64).get_mut(&(cmd as u64)) {
            set(&mut queried.bound);
            queried.bound.state = None;
        }
    }

    pub(super) fn ending(&self, cmd: VkCommandBuffer, list: u64) -> (u32, u32) {
        let mut lists = self.lists(cmd as u64);
        let Some(queried) = lists.get_mut(&(cmd as u64)).filter(|queried| queried.list == list) else {
            return (0, 0);
        };
        queried.closed = true;
        let (packed, origins) = (std::mem::take(&mut queried.packed), std::mem::take(&mut queried.origins));
        let ended = (packed.len() as u32, queried.unstamped);
        drop(lists);
        if !origins.is_empty() {
            pengvin_probe::emit!(Commands { list, first: 0 }, &packed);
            pengvin_probe::emit!(Origins { list, first: 0 }, &origins);
        }
        ended
    }

    pub(super) fn submitted(&self, cmd: VkCommandBuffer, list: u64) -> bool {
        let mut lists = self.lists(cmd as u64);
        let Some(queried) = lists.get_mut(&(cmd as u64)).filter(|q| q.list == list && q.closed && !q.submitted) else {
            return false;
        };
        queried.submitted = true;
        queried.used > 0
    }

    pub(super) fn pending(&self, cmd: u64, list: u64, late: bool) -> bool {
        if self.destroyed.load(Ordering::Acquire) {
            return false;
        }
        let mut lists = self.lists(cmd);
        let Some(queried) = lists.get_mut(&cmd).filter(|q| q.list == list && q.submitted && !q.read) else {
            return false;
        };
        let Some(ticks) = self.ticks(queried) else {
            if late {
                pengvin_probe::count!("card: timestamp lists still pending at deadline", 1);
            }
            return !late;
        };
        queried.read = true;
        drop(lists);
        pengvin_probe::emit!(Stamps { list, first: 0 }, &ticks);
        false
    }

    fn read(&self, first: u32, count: u32, pairs: &mut [u64]) -> bool {
        let flags = VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT;
        let got = unsafe { (self.results)(self.device, self.pool, first, count, count as usize * 16, pairs.as_mut_ptr().cast(), 16, flags) };
        got == ffi::VK_SUCCESS && pairs[..2 * count as usize].chunks(2).all(|pair| pair[1] != 0)
    }

    fn done(&self, queried: &Queried) -> bool {
        let Some(last) = queried.used.checked_sub(1) else {
            return false;
        };
        queried.chunks.get((last / QUERIES) as usize).is_some_and(|&chunk| self.read(chunk * QUERIES + last % QUERIES, 1, &mut [0; 2]))
    }

    fn ticks(&self, queried: &Queried) -> Option<Vec<u64>> {
        if !self.done(queried) {
            return None;
        }
        let mut pairs = [0u64; 2 * QUERIES as usize];
        let mut ticks = Vec::with_capacity(queried.used as usize);
        for (at, &chunk) in queried.chunks.iter().enumerate() {
            let count = queried.used.saturating_sub(at as u32 * QUERIES).min(QUERIES);
            if !self.read(chunk * QUERIES, count, &mut pairs) {
                return None;
            }
            ticks.extend(pairs[..2 * count as usize].chunks(2).map(|pair| pair[0]));
        }
        Some(ticks)
    }
}

fn queries() -> Option<(&'static Probe, &'static Queries)> {
    let probe = PROBE.get()?.as_ref()?;
    match &probe.stamper {
        Stamper::Queries(queries) => Some((probe, queries)),
        Stamper::Driver { .. } => None,
    }
}

fn stamped(cmd: VkCommandBuffer, kind: Command) {
    if let Some((_, queries)) = queries() {
        queries.stamp(cmd, Some(kind));
    }
}

static BIND_PIPELINE: AtomicUsize = AtomicUsize::new(0);
static BIND_SHADERS: AtomicUsize = AtomicUsize::new(0);
static ALLOCATE: AtomicUsize = AtomicUsize::new(0);
static FREE: AtomicUsize = AtomicUsize::new(0);
static DESTROY_POOL: AtomicUsize = AtomicUsize::new(0);

// a pipeline unbinds its bind point's shader objects, and a shader object the pipeline, as PengVIn's RADV keeps them
unsafe extern "system" fn bind_pipeline(cmd: VkCommandBuffer, point: u32, pipeline: u64) {
    let real: unsafe extern "system" fn(VkCommandBuffer, u32, u64) = unsafe { std::mem::transmute(BIND_PIPELINE.load(Ordering::Acquire)) };
    unsafe { real(cmd, point, pipeline) };
    if let Some((_, queries)) = queries() {
        queries.bind(cmd, |bound| match point {
            VK_PIPELINE_BIND_POINT_GRAPHICS => bound.graphics = [pipeline, 0, 0, 0, 0, 0, 0, 0],
            VK_PIPELINE_BIND_POINT_COMPUTE => bound.compute = [pipeline, 0],
            _ => {}
        });
    }
}

unsafe extern "system" fn bind_shaders(cmd: VkCommandBuffer, count: u32, stages: *const u32, shaders: *const u64) {
    let real: unsafe extern "system" fn(VkCommandBuffer, u32, *const u32, *const u64) = unsafe { std::mem::transmute(BIND_SHADERS.load(Ordering::Acquire)) };
    unsafe { real(cmd, count, stages, shaders) };
    let Some((_, queries)) = queries() else {
        return;
    };
    if count == 0 || stages.is_null() {
        return;
    }
    let stages = unsafe { std::slice::from_raw_parts(stages, count as usize) };
    let shader = |at: usize| if shaders.is_null() { 0 } else { unsafe { *shaders.add(at) } };
    queries.bind(cmd, |bound| {
        for (at, &stage) in stages.iter().enumerate() {
            if stage == VK_SHADER_STAGE_COMPUTE_BIT {
                bound.compute = [0, shader(at)];
            } else if let Some(slot) = GRAPHICS_STAGES.iter().position(|&known| known == stage) {
                bound.graphics[0] = 0;
                bound.graphics[1 + slot] = shader(at);
            }
        }
    });
}

fn track_allocated(pool: VkCommandPool, cmds: &[VkCommandBuffer]) {
    let mut pools = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    pools.entry(pool).or_default().extend(cmds.iter().map(|&cmd| cmd as u64));
}

fn untrack_freed(pool: VkCommandPool, cmds: &[VkCommandBuffer], mut retire: impl FnMut(VkCommandBuffer)) {
    if let Some(held) = POOLS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&pool) {
        held.retain(|cmd| !cmds.contains(&(*cmd as VkCommandBuffer)));
    }
    for &cmd in cmds {
        retire(cmd);
    }
}

fn untrack_destroyed_pool(pool: VkCommandPool, mut retire: impl FnMut(VkCommandBuffer)) {
    let held = POOLS.lock().unwrap_or_else(|e| e.into_inner()).remove(&pool);
    for cmd in held.into_iter().flatten() {
        retire(cmd as VkCommandBuffer);
    }
}

fn retire_reset_pool(pool: VkCommandPool, mut retire: impl FnMut(VkCommandBuffer)) {
    let held = POOLS.lock().unwrap_or_else(|e| e.into_inner()).get(&pool).cloned();
    for cmd in held.into_iter().flatten() {
        retire(cmd as VkCommandBuffer);
    }
}

unsafe extern "system" fn allocate(device: VkDevice, info: *const VkCommandBufferAllocateInfo, cmds: *mut VkCommandBuffer) -> i32 {
    let real: PFN_vkAllocateCommandBuffers = unsafe { std::mem::transmute(ALLOCATE.load(Ordering::Acquire)) };
    let made = unsafe { real(device, info, cmds) };
    if made == 0 && !info.is_null() && !cmds.is_null() {
        let info = unsafe { &*info };
        if info.commandBufferCount > 0 {
            let made = unsafe { std::slice::from_raw_parts(cmds, info.commandBufferCount as usize) };
            track_allocated(info.commandPool, made);
        }
    }
    made
}

unsafe extern "system" fn free(device: VkDevice, pool: VkCommandPool, count: u32, cmds: *const VkCommandBuffer) {
    if count > 0 && !cmds.is_null() {
        let cmds = unsafe { std::slice::from_raw_parts(cmds, count as usize) };
        untrack_freed(pool, cmds, |cmd| {
            if let Some((probe, queries)) = queries() {
                queries.forget(probe, cmd);
            }
        });
    }
    let real: PFN_vkFreeCommandBuffers = unsafe { std::mem::transmute(FREE.load(Ordering::Acquire)) };
    unsafe { real(device, pool, count, cmds) };
}

unsafe extern "system" fn destroy_pool(device: VkDevice, pool: VkCommandPool, allocator: *const std::ffi::c_void) {
    untrack_destroyed_pool(pool, |cmd| {
        if let Some((probe, queries)) = queries() {
            queries.forget(probe, cmd);
        }
    });
    let real: PFN_vkDestroyCommandPool = unsafe { std::mem::transmute(DESTROY_POOL.load(Ordering::Acquire)) };
    unsafe { real(device, pool, allocator) };
}

static RESET_CMD: AtomicUsize = AtomicUsize::new(0);
static RESET_POOL: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn reset_cmd(cmd: VkCommandBuffer, flags: u32) -> i32 {
    let real: PFN_vkResetCommandBuffer = unsafe { std::mem::transmute(RESET_CMD.load(Ordering::Acquire)) };
    let result = unsafe { real(cmd, flags) };
    if result == 0 && let Some((probe, queries)) = queries() {
        queries.forget(probe, cmd);
    }
    result
}

unsafe extern "system" fn reset_pool(device: VkDevice, pool: VkCommandPool, flags: u32) -> i32 {
    let real: PFN_vkResetCommandPool = unsafe { std::mem::transmute(RESET_POOL.load(Ordering::Acquire)) };
    let result = unsafe { real(device, pool, flags) };
    if result == 0 {
        retire_reset_pool(pool, |cmd| {
            if let Some((probe, queries)) = queries() {
                queries.forget(probe, cmd);
            }
        });
    }
    result
}

macro_rules! stamping {
    ($( $kind:ident: $name:literal ( $( $arg:ident: $ty:ty ),* ); )*) => {
        pub(crate) fn stamping(name: &str, target: usize) -> usize {
            let hooked: Option<(&AtomicUsize, usize)> = match name {
                "vkCmdBindPipeline" => Some((&BIND_PIPELINE, bind_pipeline as *const () as usize)),
                "vkCmdBindShadersEXT" => Some((&BIND_SHADERS, bind_shaders as *const () as usize)),
                "vkAllocateCommandBuffers" => Some((&ALLOCATE, allocate as *const () as usize)),
                "vkFreeCommandBuffers" => Some((&FREE, free as *const () as usize)),
                "vkResetCommandBuffer" => Some((&RESET_CMD, reset_cmd as *const () as usize)),
                "vkResetCommandPool" => Some((&RESET_POOL, reset_pool as *const () as usize)),
                "vkDestroyCommandPool" => Some((&DESTROY_POOL, destroy_pool as *const () as usize)),
                _ => None,
            };
            if let Some((real, hook)) = hooked {
                real.store(target, Ordering::Release);
                return hook;
            }
            $(
                if name == $name {
                    static REAL: AtomicUsize = AtomicUsize::new(0);
                    unsafe extern "system" fn thunk(cmd: VkCommandBuffer, $( $arg: $ty ),*) {
                        let real: unsafe extern "system" fn(cmd: VkCommandBuffer, $( $arg: $ty ),*) = unsafe { std::mem::transmute(REAL.load(Ordering::Acquire)) };
                        unsafe { real(cmd, $( $arg ),*) };
                        stamped(cmd, Command::$kind);
                    }
                    REAL.store(target, Ordering::Release);
                    return thunk as *const () as usize;
                }
            )*
            target
        }
    };
}

stamping! {
    Draw: "vkCmdDraw" (a: u32, b: u32, c: u32, d: u32);
    DrawIndexed: "vkCmdDrawIndexed" (a: u32, b: u32, c: u32, d: i32, e: u32);
    DrawIndirect: "vkCmdDrawIndirect" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: u32, d: u32);
    DrawIndirect: "vkCmdDrawIndirectCount" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: ffi::VkBuffer, d: ffi::VkDeviceSize, e: u32, f: u32);
    DrawIndirect: "vkCmdDrawIndirectCountKHR" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: ffi::VkBuffer, d: ffi::VkDeviceSize, e: u32, f: u32);
    DrawIndirect: "vkCmdDrawIndirect2KHR" (a: *const c_void);
    DrawIndirect: "vkCmdDrawIndirectCount2KHR" (a: *const c_void);
    DrawIndexedIndirect: "vkCmdDrawIndexedIndirect" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: u32, d: u32);
    DrawIndexedIndirect: "vkCmdDrawIndexedIndirectCount" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: ffi::VkBuffer, d: ffi::VkDeviceSize, e: u32, f: u32);
    DrawIndexedIndirect: "vkCmdDrawIndexedIndirectCountKHR" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: ffi::VkBuffer, d: ffi::VkDeviceSize, e: u32, f: u32);
    DrawIndexedIndirect: "vkCmdDrawIndexedIndirect2KHR" (a: *const c_void);
    DrawIndexedIndirect: "vkCmdDrawIndexedIndirectCount2KHR" (a: *const c_void);
    Mesh: "vkCmdDrawMeshTasksEXT" (a: u32, b: u32, c: u32);
    MeshIndirect: "vkCmdDrawMeshTasksIndirectEXT" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: u32, d: u32);
    MeshIndirect: "vkCmdDrawMeshTasksIndirectCountEXT" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: ffi::VkBuffer, d: ffi::VkDeviceSize, e: u32, f: u32);
    MeshIndirect: "vkCmdDrawMeshTasksIndirect2EXT" (a: *const c_void);
    MeshIndirect: "vkCmdDrawMeshTasksIndirectCount2EXT" (a: *const c_void);
    Dispatch: "vkCmdDispatch" (a: u32, b: u32, c: u32);
    DispatchIndirect: "vkCmdDispatchIndirect" (a: ffi::VkBuffer, b: ffi::VkDeviceSize);
    DispatchIndirect: "vkCmdDispatchIndirect2KHR" (a: *const c_void);
    BuildStructure: "vkCmdBuildAccelerationStructuresKHR" (a: u32, b: *const ffi::VkAccelerationStructureBuildGeometryInfoKHR, c: *const *const ffi::VkAccelerationStructureBuildRangeInfoKHR);
    CopyStructure: "vkCmdCopyAccelerationStructureKHR" (a: *const ffi::VkCopyAccelerationStructureInfoKHR);
    CopyBuffer: "vkCmdCopyBuffer" (a: ffi::VkBuffer, b: ffi::VkBuffer, c: u32, d: *const ffi::VkBufferCopy);
    CopyBuffer: "vkCmdCopyMemoryKHR" (a: *const c_void);
    CopyImage: "vkCmdCopyImage" (a: ffi::VkImage, b: ffi::VkImageLayout, c: ffi::VkImage, d: ffi::VkImageLayout, e: u32, f: *const c_void);
    CopyImage: "vkCmdCopyImage2" (a: *const ffi::VkCopyImageInfo2);
    CopyBufferImage: "vkCmdCopyBufferToImage" (a: ffi::VkBuffer, b: ffi::VkImage, c: ffi::VkImageLayout, d: u32, e: *const c_void);
    CopyBufferImage: "vkCmdCopyBufferToImage2" (a: *const ffi::VkCopyBufferToImageInfo2);
    CopyBufferImage: "vkCmdCopyMemoryToImageKHR" (a: *const c_void);
    CopyImageBuffer: "vkCmdCopyImageToBuffer" (a: ffi::VkImage, b: ffi::VkImageLayout, c: ffi::VkBuffer, d: u32, e: *const c_void);
    CopyImageBuffer: "vkCmdCopyImageToBuffer2" (a: *const ffi::VkCopyImageToBufferInfo2);
    CopyImageBuffer: "vkCmdCopyImageToMemoryKHR" (a: *const c_void);
    Fill: "vkCmdFillBuffer" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: ffi::VkDeviceSize, d: u32);
    Fill: "vkCmdFillMemoryKHR" (a: *const c_void, b: u32, c: u32);
    Update: "vkCmdUpdateBuffer" (a: ffi::VkBuffer, b: ffi::VkDeviceSize, c: ffi::VkDeviceSize, d: *const c_void);
    Update: "vkCmdUpdateMemoryKHR" (a: *const c_void, b: u32, c: ffi::VkDeviceSize, d: *const c_void);
    ClearColor: "vkCmdClearColorImage" (a: ffi::VkImage, b: ffi::VkImageLayout, c: *const c_void, d: u32, e: *const ffi::VkImageSubresourceRange);
    ClearDepth: "vkCmdClearDepthStencilImage" (a: ffi::VkImage, b: ffi::VkImageLayout, c: *const c_void, d: u32, e: *const ffi::VkImageSubresourceRange);
    ClearAttachments: "vkCmdClearAttachments" (a: u32, b: *const ffi::VkClearAttachment, c: u32, d: *const ffi::VkClearRect);
    Resolve: "vkCmdResolveImage" (a: ffi::VkImage, b: ffi::VkImageLayout, c: ffi::VkImage, d: ffi::VkImageLayout, e: u32, f: *const c_void);
    Blit: "vkCmdBlitImage2" (a: *const ffi::VkBlitImageInfo2);
    Barrier: "vkCmdPipelineBarrier2" (a: *const ffi::VkDependencyInfo);
    Barrier: "vkCmdPipelineBarrier2KHR" (a: *const ffi::VkDependencyInfo);
}

#[cfg(test)]
mod tests;
