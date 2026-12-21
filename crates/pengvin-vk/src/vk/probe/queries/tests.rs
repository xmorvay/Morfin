use super::*;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;

static DRIVER_LOCK: LazyLock<Mutex<()>> = LazyLock::new(Mutex::default);
static DRIVER: LazyLock<Mutex<FakeDriver>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct FakeDriver {
    resets: Vec<(u32, u32)>,
    writes: Vec<(VkCommandBuffer, u64, u32)>,
    destroyed: u32,
    available: HashMap<u32, u64>,
    results_code: i32,
}

unsafe extern "system" fn fake_reset(_dev: VkDevice, _pool: VkQueryPool, first: u32, count: u32) {
    let mut state = DRIVER.lock().unwrap_or_else(|e| e.into_inner());
    state.resets.push((first, count));
    for q in first..first + count {
        state.available.remove(&q);
    }
}

unsafe extern "system" fn fake_write(cmd: VkCommandBuffer, stage: u64, _pool: VkQueryPool, query: u32) {
    DRIVER.lock().unwrap_or_else(|e| e.into_inner()).writes.push((cmd, stage, query));
}

unsafe extern "system" fn fake_results(
    _dev: VkDevice,
    _pool: VkQueryPool,
    first: u32,
    count: u32,
    _data_size: usize,
    data: *mut c_void,
    stride: u64,
    _flags: u32,
) -> i32 {
    assert_eq!(stride, 16);
    let state = DRIVER.lock().unwrap_or_else(|e| e.into_inner());
    if state.results_code < 0 {
        return state.results_code;
    }
    let out = unsafe { std::slice::from_raw_parts_mut(data.cast::<u64>(), 2 * count as usize) };
    let mut all_ready = true;
    for i in 0..count {
        let q = first + i;
        if let Some(&tick) = state.available.get(&q) {
            out[2 * i as usize] = tick;
            out[2 * i as usize + 1] = 1;
        } else {
            out[2 * i as usize] = 0;
            out[2 * i as usize + 1] = 0;
            all_ready = false;
        }
    }
    if all_ready { 0 } else { 1 }
}

unsafe extern "system" fn fake_destroy(_dev: VkDevice, _pool: VkQueryPool, _alloc: *const c_void) {
    DRIVER.lock().unwrap_or_else(|e| e.into_inner()).destroyed += 1;
}

fn fake_queries(chunks: u32) -> Queries {
    *DRIVER.lock().unwrap_or_else(|e| e.into_inner()) = FakeDriver::default();
    Queries {
        device: 1,
        pool: 2,
        destroyed: AtomicBool::new(false),
        destroy_pool: fake_destroy,
        free: Mutex::new((0..chunks).rev().collect()),
        write: fake_write,
        reset: fake_reset,
        results: fake_results,
        lists: std::array::from_fn(|_| Mutex::new(FastMap::default())),
    }
}

fn free_count(q: &Queries) -> usize {
    q.free.lock().unwrap_or_else(|e| e.into_inner()).len()
}

fn mark_written_available(cmd: VkCommandBuffer, base_tick: u64) {
    let mut state = DRIVER.lock().unwrap_or_else(|e| e.into_inner());
    let qs: Vec<u32> = state.writes.iter().filter(|&&(c, _, _)| c == cmd).map(|&(_, _, q)| q).collect();
    for (i, q) in qs.into_iter().enumerate() {
        state.available.insert(q, base_tick + i as u64 * 10);
    }
}

fn family(flags: u32, bits: u32) -> VkQueueFamilyProperties {
    VkQueueFamilyProperties {
        queueFlags: flags,
        queueCount: 1,
        timestampValidBits: bits,
        ..VkQueueFamilyProperties::default()
    }
}

#[test]
fn queue_eligibility_ignores_zero_bit_sparse_only_family() {
    let sparse_zero = [
        family(ffi::VK_QUEUE_GRAPHICS_BIT | ffi::VK_QUEUE_COMPUTE_BIT | ffi::VK_QUEUE_TRANSFER_BIT, 64),
        family(ffi::VK_QUEUE_COMPUTE_BIT, 64),
        family(ffi::VK_QUEUE_TRANSFER_BIT, 64),
        family(ffi::VK_QUEUE_SPARSE_BINDING_BIT, 0),
    ];
    let narrow_compute = [
        family(ffi::VK_QUEUE_GRAPHICS_BIT, 64),
        family(ffi::VK_QUEUE_COMPUTE_BIT, 32),
        family(ffi::VK_QUEUE_TRANSFER_BIT, 64),
    ];
    let zero_transfer = [
        family(ffi::VK_QUEUE_GRAPHICS_BIT, 64),
        family(ffi::VK_QUEUE_COMPUTE_BIT, 64),
        family(ffi::VK_QUEUE_TRANSFER_BIT, 0),
    ];
    let cases = [
        ("zero-bit sparse-only alongside 64-bit stamped families", true, 1.0f32, [0, 1, 2], &sparse_zero[..], true),
        ("narrow compute family", true, 1.0, [0, 1, 2], &narrow_compute[..], false),
        ("zero-bit transfer family", true, 1.0, [0, 1, 2], &zero_transfer[..], false),
        ("host query reset disabled", false, 1.0, [0, 1, 2], &sparse_zero[..], false),
        ("zero timestamp period", true, 0.0, [0, 1, 2], &sparse_zero[..], false),
        ("non-finite timestamp period", true, f32::NAN, [0, 1, 2], &sparse_zero[..], false),
        ("out-of-bounds family index", true, 1.0, [0, 1, 9], &sparse_zero[..], false),
    ];
    for (name, reset, period, stamped, families, want) in cases {
        assert_eq!(queries_supported(reset, period, &stamped, families).is_ok(), want, "case {name}");
    }
}

#[test]
fn reusable_recording_writes_zero_timestamps_and_counts_unstamped() {
    let _guard = DRIVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let q = fake_queries(4);
    let cmd: VkCommandBuffer = 0x1001;

    q.began(cmd, 10, false);
    q.stamp(cmd, Some(Command::Draw));
    q.stamp(cmd, Some(Command::Dispatch));
    assert_eq!(q.ending(cmd, 10), (0, 2));
    assert!(!q.submitted(cmd, 10));
    assert!(!q.submitted(cmd, 10));

    let state = DRIVER.lock().unwrap_or_else(|e| e.into_inner());
    assert!(state.writes.is_empty(), "reusable recording must never emit timestamp writes");
    assert!(state.resets.is_empty(), "reusable recording must never reset queries");
    assert_eq!(free_count(&q), 4);
}

#[test]
fn failed_submit_leaves_no_phantom_run_and_retry_succeeds() {
    let _guard = DRIVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let q = fake_queries(4);
    let cmd: VkCommandBuffer = 0x2001;

    q.began(cmd, 20, true);
    q.stamp(cmd, Some(Command::Draw));
    assert_eq!(q.ending(cmd, 20), (1, 0));

    // failed vkQueueSubmit2 does not call submitted(): reader must not treat it as pending
    assert!(!q.pending(cmd as u64, 20, false));
    assert_eq!(free_count(&q), 3);

    // retry succeeds once; a duplicate submitted() call must not enqueue a second run
    assert!(q.submitted(cmd, 20));
    assert!(!q.submitted(cmd, 20));
    assert!(q.pending(cmd as u64, 20, false), "still waiting while queries are unavailable");

    mark_written_available(cmd, 1000);
    assert!(!q.pending(cmd as u64, 20, false), "completed read removes list from reader queue");
    assert_eq!(free_count(&q), 3, "chunks stay held until command buffer retirement");

    assert_eq!(q.retire(cmd), Some(20));
    assert_eq!(free_count(&q), 4);
}

#[test]
fn lifecycle_retirements_reclaim_completed_ranges_and_protect_pending_ranges() {
    let _guard = DRIVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let q = fake_queries(4);
    let pool: VkCommandPool = 0x9001;

    // 1. reset without re-begin reclaims completed chunk and drops stale record
    let c1: VkCommandBuffer = 0x3001;
    q.began(c1, 1, true);
    q.stamp(c1, Some(Command::CopyBuffer));
    assert_eq!(q.ending(c1, 1), (1, 0));
    assert!(q.submitted(c1, 1));
    mark_written_available(c1, 100);
    assert_eq!(q.retire(c1), Some(1));
    assert_eq!(free_count(&q), 4, "reset without re-begin must reclaim completed chunk");
    assert_eq!(q.retire(c1), None, "stale record must be gone after reset");

    // 2. pool reset retires all buffers in pool while keeping pool membership for future resets
    let c2: VkCommandBuffer = 0x3002;
    let c3: VkCommandBuffer = 0x3003;
    track_allocated(pool, &[c2, c3]);
    q.began(c2, 2, true);
    assert_eq!(q.ending(c2, 2), (0, 0)); // never submitted
    q.began(c3, 3, true);
    assert_eq!(q.ending(c3, 3), (0, 0));
    assert!(q.submitted(c3, 3));
    mark_written_available(c3, 200);
    assert_eq!(free_count(&q), 2);
    retire_reset_pool(pool, |cmd| {
        q.retire(cmd);
    });
    assert_eq!(free_count(&q), 4, "pool reset must reclaim both never-submitted and completed lists");

    // 3. free removes command buffer from pool and retires it
    q.began(c2, 4, true);
    assert_eq!(q.ending(c2, 4), (0, 0));
    assert_eq!(free_count(&q), 3);
    untrack_freed(pool, &[c2], |cmd| {
        q.retire(cmd);
    });
    assert_eq!(free_count(&q), 4);

    // 4. pool destroy retires remaining command buffers and removes pool entry
    q.began(c3, 5, true);
    assert_eq!(q.ending(c3, 5), (0, 0));
    assert_eq!(free_count(&q), 3);
    untrack_destroyed_pool(pool, |cmd| {
        q.retire(cmd);
    });
    assert_eq!(free_count(&q), 4);
    assert!(!POOLS.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&pool));

    // 5. delayed past reader deadline: reader drops it without freeing chunk; later completion + handle reuse reclaims it
    let c4: VkCommandBuffer = 0x3004;
    q.began(c4, 6, true);
    q.stamp(c4, Some(Command::Draw));
    assert_eq!(q.ending(c4, 6), (1, 0));
    assert!(q.submitted(c4, 6));
    assert!(!q.pending(c4 as u64, 6, true), "past deadline stops polling");
    assert_eq!(free_count(&q), 3, "deadline timeout must NOT recycle pending chunk");
    mark_written_available(c4, 300);
    // handle reuse via re-begin harvests late completion and recycles the old chunk, allocating 1 for the new list
    q.began(c4, 7, true);
    assert_eq!(free_count(&q), 3, "re-begin after completion must recycle old chunk before allocating new one");
    assert_eq!(q.ending(c4, 7), (0, 0));
    assert_eq!(q.retire(c4), Some(7));
    assert_eq!(free_count(&q), 4);

    // 6. retiring while still pending (invalid caller) or on read failure must NOT recycle pending chunks
    let c5: VkCommandBuffer = 0x3005;
    q.began(c5, 8, true);
    q.stamp(c5, Some(Command::Dispatch));
    assert_eq!(q.ending(c5, 8), (1, 0));
    assert!(q.submitted(c5, 8));
    let pending_chunk = DRIVER.lock().unwrap_or_else(|e| e.into_inner()).resets.last().unwrap().0 / QUERIES;
    assert_eq!(q.retire(c5), Some(8));
    assert_eq!(free_count(&q), 3, "pending range must NOT return to free list");

    // next recording must get a disjoint chunk, never resetting pending_chunk
    let c6: VkCommandBuffer = 0x3006;
    q.began(c6, 9, true);
    let next_chunk = DRIVER.lock().unwrap_or_else(|e| e.into_inner()).resets.last().unwrap().0 / QUERIES;
    assert_ne!(next_chunk, pending_chunk, "disjoint chunk must be allocated while prior chunk stayed pending");
    assert_eq!(q.ending(c6, 9), (0, 0));
    assert!(q.submitted(c6, 9));

    // negative VkResult on retirement also refuses to recycle
    DRIVER.lock().unwrap_or_else(|e| e.into_inner()).results_code = -4;
    assert_eq!(q.retire(c6), Some(9));
    assert_eq!(free_count(&q), 2, "read failure at retirement must NOT recycle chunk");

    // 7. destroy is idempotent and blocks any post-destroy pool access
    let resets_before = DRIVER.lock().unwrap_or_else(|e| e.into_inner()).resets.len();
    let writes_before = DRIVER.lock().unwrap_or_else(|e| e.into_inner()).writes.len();
    q.destroy();
    q.destroy();
    q.began(0x3007, 10, true);
    q.stamp(0x3007, Some(Command::Draw));
    let state = DRIVER.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(state.destroyed, 1);
    assert_eq!(state.resets.len(), resets_before);
    assert_eq!(state.writes.len(), writes_before);
}

#[test]
fn typed_thunks_forward_negative_offsets_high_bit_counts_pointers_and_stack_args() {
    let _guard = DRIVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    static SEEN_DRAW: Mutex<Option<(VkCommandBuffer, u32, u32, u32, i32, u32)>> = Mutex::new(None);
    unsafe extern "system" fn target_draw_indexed(
        cmd: VkCommandBuffer,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    ) {
        *SEEN_DRAW.lock().unwrap() = Some((cmd, index_count, instance_count, first_index, vertex_offset, first_instance));
    }
    let thunk = stamping("vkCmdDrawIndexed", target_draw_indexed as *const () as usize);
    let f: unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32, i32, u32) =
        unsafe { std::mem::transmute(thunk) };
    unsafe { f(0x1111_2222_3333_4444, 0x8000_0001, 0xFFFF_FFFE, 0xDEAD_BEEF, -17, 0xCAFE_BABE) };
    assert_eq!(
        *SEEN_DRAW.lock().unwrap(),
        Some((0x1111_2222_3333_4444, 0x8000_0001, 0xFFFF_FFFE, 0xDEAD_BEEF, -17, 0xCAFE_BABE))
    );

    // 7 arguments: 7th argument (stride) is passed on the stack under SysV x86-64 ABI
    type IndirectArgs = (VkCommandBuffer, ffi::VkBuffer, ffi::VkDeviceSize, ffi::VkBuffer, ffi::VkDeviceSize, u32, u32);
    static SEEN_INDIRECT: Mutex<Option<IndirectArgs>> = Mutex::new(None);
    unsafe extern "system" fn target_draw_indirect_count(
        cmd: VkCommandBuffer,
        buf: ffi::VkBuffer,
        off: ffi::VkDeviceSize,
        count_buf: ffi::VkBuffer,
        count_off: ffi::VkDeviceSize,
        max_count: u32,
        stride: u32,
    ) {
        *SEEN_INDIRECT.lock().unwrap() = Some((cmd, buf, off, count_buf, count_off, max_count, stride));
    }
    let thunk = stamping("vkCmdDrawIndirectCount", target_draw_indirect_count as *const () as usize);
    let f: unsafe extern "system" fn(VkCommandBuffer, ffi::VkBuffer, ffi::VkDeviceSize, ffi::VkBuffer, ffi::VkDeviceSize, u32, u32) =
        unsafe { std::mem::transmute(thunk) };
    unsafe { f(0xAAAA, 0xBBBB_0000_0001, 0x1000_0000_0020, 0xCCCC_0000_0002, 0x2000_0000_0040, 0x8000_0123, 0x9000_0044) };
    assert_eq!(
        *SEEN_INDIRECT.lock().unwrap(),
        Some((0xAAAA, 0xBBBB_0000_0001, 0x1000_0000_0020, 0xCCCC_0000_0002, 0x2000_0000_0040, 0x8000_0123, 0x9000_0044))
    );

    // 7 arguments with a stack-passed pointer in slot 7
    static SEEN_COPY_PTR: AtomicU64 = AtomicU64::new(0);
    static SEEN_COPY_COUNT: AtomicU64 = AtomicU64::new(0);
    unsafe extern "system" fn target_copy_image(
        _cmd: VkCommandBuffer,
        _src: ffi::VkImage,
        _src_layout: ffi::VkImageLayout,
        _dst: ffi::VkImage,
        _dst_layout: ffi::VkImageLayout,
        region_count: u32,
        regions: *const c_void,
    ) {
        SEEN_COPY_COUNT.store(u64::from(region_count), Ordering::Release);
        SEEN_COPY_PTR.store(regions as u64, Ordering::Release);
    }
    let sentinel = 0x1234_5678u32;
    let sentinel_ptr = (&raw const sentinel).cast::<c_void>();
    let thunk = stamping("vkCmdCopyImage", target_copy_image as *const () as usize);
    let f: unsafe extern "system" fn(VkCommandBuffer, ffi::VkImage, ffi::VkImageLayout, ffi::VkImage, ffi::VkImageLayout, u32, *const c_void) =
        unsafe { std::mem::transmute(thunk) };
    unsafe { f(0x1, 0x2, 3, 0x4, 5, 0x8000_0007, sentinel_ptr) };
    assert_eq!(SEEN_COPY_COUNT.load(Ordering::Acquire), 0x8000_0007);
    assert_eq!(SEEN_COPY_PTR.load(Ordering::Acquire), sentinel_ptr as u64);
}

#[test]
#[ignore = "hardware: Vulkan timestamp query validation under VK_LAYER_KHRONOS_validation"]
fn on_the_card_query_stamps_validate_reusable_and_single_use_lifecycles() {
    const SIMULTANEOUS_USE_BIT: u32 = 0x0000_0004;

    let ctx = VkContext::global().expect("Vulkan context");
    let reset_query_pool: PFN_vkResetQueryPool = unsafe {
        ffi::load_device_fn(ctx.inst.get_device_proc_addr, ctx.device, c"vkResetQueryPool")
    }
    .expect("vkResetQueryPool");

    let mut count = 0u32;
    unsafe { (ctx.inst.get_physical_device_queue_family_properties)(ctx.physical_device, &mut count, std::ptr::null_mut()) };
    let mut families = vec![VkQueueFamilyProperties::default(); count as usize];
    unsafe { (ctx.inst.get_physical_device_queue_family_properties)(ctx.physical_device, &mut count, families.as_mut_ptr()) };
    queries_supported(ctx.host_query_reset, ctx.timestamp_period_ns, &ctx.stamp_families, &families)
        .expect("driver supports host query reset and 64-bit timestamps on stamped families");

    let pool_info = VkQueryPoolCreateInfo {
        sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        queryType: VK_QUERY_TYPE_TIMESTAMP,
        queryCount: QUERIES * 8,
        pipelineStatistics: 0,
    };
    let mut query_pool = 0;
    assert_eq!(
        unsafe { (ctx.dev.create_query_pool)(ctx.device, &pool_info, std::ptr::null(), &mut query_pool) },
        ffi::VK_SUCCESS
    );
    let queries = Queries {
        device: ctx.device,
        pool: query_pool,
        destroyed: AtomicBool::new(false),
        destroy_pool: ctx.dev.destroy_query_pool,
        free: Mutex::new((0..8).rev().collect()),
        write: ctx.dev.cmd_write_timestamp2,
        reset: reset_query_pool,
        results: ctx.dev.get_query_pool_results,
        lists: std::array::from_fn(|_| Mutex::new(FastMap::default())),
    };

    let make_timeline = || {
        let ty = ffi::VkSemaphoreTypeCreateInfo {
            sType: ffi::VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
            pNext: std::ptr::null(),
            semaphoreType: ffi::VK_SEMAPHORE_TYPE_TIMELINE,
            initialValue: 0,
        };
        let info = ffi::VkSemaphoreCreateInfo {
            sType: ffi::VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
            pNext: (&raw const ty).cast(),
            flags: 0,
        };
        let mut sem = 0;
        assert_eq!(unsafe { (ctx.dev.create_semaphore)(ctx.device, &info, std::ptr::null(), &mut sem) }, ffi::VK_SUCCESS);
        sem
    };
    let wait_timeline = |sem: ffi::VkSemaphore, value: u64| {
        let info = ffi::VkSemaphoreWaitInfo {
            sType: ffi::VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            semaphoreCount: 1,
            pSemaphores: &sem,
            pValues: &value,
        };
        assert_eq!(unsafe { (ctx.dev.wait_semaphores)(ctx.device, &info, 5_000_000_000) }, ffi::VK_SUCCESS);
    };

    let gfx = ctx.graphics_queue();
    let cp_info = ffi::VkCommandPoolCreateInfo {
        sType: ffi::VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: ffi::VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
        queueFamilyIndex: gfx.family(),
    };
    let mut cmd_pool = 0;
    assert_eq!(unsafe { (ctx.dev.create_command_pool)(ctx.device, &cp_info, std::ptr::null(), &mut cmd_pool) }, ffi::VK_SUCCESS);

    let alloc_info = VkCommandBufferAllocateInfo {
        sType: ffi::VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        pNext: std::ptr::null(),
        commandPool: cmd_pool,
        level: ffi::VK_COMMAND_BUFFER_LEVEL_PRIMARY,
        commandBufferCount: 2,
    };
    let mut cmds = [0 as VkCommandBuffer; 2];
    assert_eq!(unsafe { (ctx.dev.allocate_command_buffers)(ctx.device, &alloc_info, cmds.as_mut_ptr()) }, ffi::VK_SUCCESS);
    let [reusable_cmd, single_cmd] = cmds;

    // 1. Timeline-gated repeat + duplicate-in-one-submit on a SIMULTANEOUS_USE command buffer
    let begin_reusable = ffi::VkCommandBufferBeginInfo {
        sType: ffi::VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        pNext: std::ptr::null(),
        flags: SIMULTANEOUS_USE_BIT,
        pInheritanceInfo: std::ptr::null(),
    };
    assert_eq!(unsafe { (ctx.dev.begin_command_buffer)(reusable_cmd, &begin_reusable) }, ffi::VK_SUCCESS);
    queries.began(reusable_cmd, 100, begin_reusable.flags == ffi::VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT);
    queries.stamp(reusable_cmd, Some(Command::Barrier));
    assert_eq!(queries.ending(reusable_cmd, 100), (0, 1));
    assert_eq!(unsafe { (ctx.dev.end_command_buffer)(reusable_cmd) }, ffi::VK_SUCCESS);
    assert_eq!(free_count(&queries), 8, "reusable cmd must consume zero query chunks");

    let gate = make_timeline();
    let cmd_submit = |cmd: VkCommandBuffer| ffi::VkCommandBufferSubmitInfo {
        sType: ffi::VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
        pNext: std::ptr::null(),
        commandBuffer: cmd,
        deviceMask: 0,
    };
    let sem_submit = |value: u64| ffi::VkSemaphoreSubmitInfo {
        sType: ffi::VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
        pNext: std::ptr::null(),
        semaphore: gate,
        value,
        stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        deviceIndex: 0,
    };
    let submit_info = |waits: &[ffi::VkSemaphoreSubmitInfo],
                       cmds: &[ffi::VkCommandBufferSubmitInfo],
                       signals: &[ffi::VkSemaphoreSubmitInfo]| ffi::VkSubmitInfo2 {
        sType: ffi::VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
        pNext: std::ptr::null(),
        flags: 0,
        waitSemaphoreInfoCount: waits.len() as u32,
        pWaitSemaphoreInfos: if waits.is_empty() { std::ptr::null() } else { waits.as_ptr() },
        commandBufferInfoCount: cmds.len() as u32,
        pCommandBufferInfos: cmds.as_ptr(),
        signalSemaphoreInfoCount: signals.len() as u32,
        pSignalSemaphoreInfos: signals.as_ptr(),
    };
    let reusable_info = [cmd_submit(reusable_cmd)];
    let wait1 = [sem_submit(1)];
    let sig2 = [sem_submit(2)];
    let sig3 = [sem_submit(3)];
    gfx.submit2(ctx, &[submit_info(&wait1, &reusable_info, &sig2)], 0).expect("timeline-gated submit 1");
    assert!(!queries.submitted(reusable_cmd, 100));
    gfx.submit2(ctx, &[submit_info(&sig2, &reusable_info, &sig3)], 0).expect("timeline-gated submit 2");
    assert!(!queries.submitted(reusable_cmd, 100));
    let host_sig = ffi::VkSemaphoreSignalInfo {
        sType: ffi::VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
        pNext: std::ptr::null(),
        semaphore: gate,
        value: 1,
    };
    assert_eq!(unsafe { (ctx.dev.signal_semaphore)(ctx.device, &host_sig) }, ffi::VK_SUCCESS);
    wait_timeline(gate, 3);

    // Duplicate in one submit batch
    let dup_cmds = [cmd_submit(reusable_cmd), cmd_submit(reusable_cmd)];
    let sig4 = [sem_submit(4)];
    gfx.submit2(ctx, &[submit_info(&[], &dup_cmds, &sig4)], 0).expect("duplicate-in-one-submit");
    wait_timeline(gate, 4);

    // 2. Serial reuse after completion on a ONE_TIME_SUBMIT_BIT command buffer
    let begin_single = ffi::VkCommandBufferBeginInfo {
        sType: ffi::VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        pNext: std::ptr::null(),
        flags: ffi::VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        pInheritanceInfo: std::ptr::null(),
    };
    let single_info = [cmd_submit(single_cmd)];
    for generation in 0u64..2 {
        assert_eq!(unsafe { (ctx.dev.begin_command_buffer)(single_cmd, &begin_single) }, ffi::VK_SUCCESS);
        let list_id = 200 + generation;
        queries.began(single_cmd, list_id, begin_single.flags == ffi::VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT);
        queries.stamp(single_cmd, Some(Command::Barrier));
        assert_eq!(queries.ending(single_cmd, list_id), (1, 0));
        assert_eq!(unsafe { (ctx.dev.end_command_buffer)(single_cmd) }, ffi::VK_SUCCESS);
        let target_val = 5 + generation;
        let sig = [sem_submit(target_val)];
        gfx.submit2(ctx, &[submit_info(&[], &single_info, &sig)], 0).expect("single-use submit");
        assert!(queries.submitted(single_cmd, list_id));
        wait_timeline(gate, target_val);
        let ticks = {
            let lists = queries.lists(single_cmd as u64);
            let queried = lists.get(&(single_cmd as u64)).expect("tracked single-use list");
            queries.ticks(queried).expect("timestamps available after timeline wait")
        };
        assert_eq!(ticks.len(), 2);
        assert!(ticks[1] >= ticks[0], "monotonic timestamps: {ticks:?}");
        assert!(!queries.pending(single_cmd as u64, list_id, false));
        assert_eq!(unsafe { (ctx.dev.reset_command_buffer)(single_cmd, 0) }, ffi::VK_SUCCESS);
        assert_eq!(queries.retire(single_cmd), Some(list_id));
        assert_eq!(free_count(&queries), 8);
    }

    // 3. Same-family two-queue case when the device exposes 2+ queues in a family
    let lanes = ctx.lanes();
    if let Some((q0, q1)) = lanes
        .iter()
        .enumerate()
        .find_map(|(i, a)| lanes[i + 1..].iter().find(|b| b.family() == a.family() && b.index() != a.index()).map(|b| (a, b)))
    {
        let fam_cp_info = ffi::VkCommandPoolCreateInfo { queueFamilyIndex: q0.family(), ..cp_info };
        let mut fam_pool = 0;
        assert_eq!(unsafe { (ctx.dev.create_command_pool)(ctx.device, &fam_cp_info, std::ptr::null(), &mut fam_pool) }, ffi::VK_SUCCESS);
        let fam_alloc = VkCommandBufferAllocateInfo { commandPool: fam_pool, commandBufferCount: 1, ..alloc_info };
        let mut fam_cmd: VkCommandBuffer = 0;
        assert_eq!(unsafe { (ctx.dev.allocate_command_buffers)(ctx.device, &fam_alloc, &mut fam_cmd) }, ffi::VK_SUCCESS);
        assert_eq!(unsafe { (ctx.dev.begin_command_buffer)(fam_cmd, &begin_reusable) }, ffi::VK_SUCCESS);
        queries.began(fam_cmd, 300, false);
        queries.stamp(fam_cmd, Some(Command::Barrier));
        assert_eq!(queries.ending(fam_cmd, 300), (0, 1));
        assert_eq!(unsafe { (ctx.dev.end_command_buffer)(fam_cmd) }, ffi::VK_SUCCESS);
        let fam_info = [cmd_submit(fam_cmd)];
        let sig_a = [sem_submit(10)];
        let sig_b = [sem_submit(11)];
        q0.submit2(ctx, &[submit_info(&[], &fam_info, &sig_a)], 0).expect("same-family queue 0 submit");
        q1.submit2(ctx, &[submit_info(&sig_a, &fam_info, &sig_b)], 0).expect("same-family queue 1 submit");
        wait_timeline(gate, 11);
        queries.retire(fam_cmd);
        unsafe { (ctx.dev.destroy_command_pool)(ctx.device, fam_pool, std::ptr::null()) };
    }

    queries.retire(reusable_cmd);
    unsafe {
        (ctx.dev.destroy_semaphore)(ctx.device, gate, std::ptr::null());
        (ctx.dev.destroy_command_pool)(ctx.device, cmd_pool, std::ptr::null());
    }
    queries.destroy();
}
