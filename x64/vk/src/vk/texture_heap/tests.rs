use std::collections::BTreeMap;

use super::{BLOCK, HeapImage, Stats, TextureHeap};
use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use super::probe::{Rng, Texture, verify_mips};

const MIB: u64 = 1 << 20;

fn properties(ctx: &VkContext) -> VkPhysicalDeviceProperties {
    let mut p: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
    unsafe { (ctx.inst.get_physical_device_properties)(ctx.physical_device, &mut p) };
    p
}

fn check_binds(ctx: &VkContext, images: &[(Texture, HeapImage)]) {
    let mut by_memory: BTreeMap<VkDeviceMemory, Vec<(u64, u64)>> = BTreeMap::new();
    for (texture, image) in images {
        let req = image.requirements;
        assert_eq!(
            image.offset % req.alignment,
            0,
            "{texture:?} at {:#x}, alignment {:#x}",
            image.offset,
            req.alignment
        );
        assert_ne!(
            req.memoryTypeBits & (1 << image.memory_type),
            0,
            "{texture:?}: type {} not in {:#x}",
            image.memory_type,
            req.memoryTypeBits
        );
        let flags = ctx.memory_properties.memoryTypes[image.memory_type as usize].propertyFlags;
        if image.spilled {
            assert_eq!(
                flags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                0,
                "{texture:?}: spilled type {} must not be DEVICE_LOCAL",
                image.memory_type
            );
        } else {
            assert_ne!(
                flags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                0,
                "{texture:?}: type {} is not the card's",
                image.memory_type
            );
        }
        if image.own_memory() {
            assert!(
                req.size > BLOCK && image.offset == 0,
                "{texture:?}: {} bytes have memory of their own",
                req.size
            );
        } else {
            assert!(
                image.offset + req.size <= BLOCK,
                "{texture:?} reaches past its block"
            );
        }
        by_memory
            .entry(image.memory)
            .or_default()
            .push((image.offset, req.size));
    }
    for ranges in by_memory.values_mut() {
        ranges.sort_unstable();
        for pair in ranges.windows(2) {
            assert!(
                pair[0].0 + pair[0].1 <= pair[1].0,
                "{:#x}+{:#x} overlaps {:#x}",
                pair[0].0,
                pair[0].1,
                pair[1].0
            );
        }
    }
}

fn write_and_read_back(ctx: &VkContext,images: &[&(Texture, HeapImage)]) {
    verify_mips(ctx,images,0x7e47).expect("upload and read back");
}

fn line(what: &str, s: &Stats, images: u64) {
    eprintln!(
        "texture heap {what}: images={images} blocks={} (small {}) block_mib={} used_mib={:.1} largest_free_mib={:.1} own={} own_mib={:.1}",
        s.blocks,
        s.small_blocks,
        s.block_bytes / MIB,
        s.used_bytes as f64 / MIB as f64,
        s.largest_free as f64 / MIB as f64,
        s.own,
        s.own_bytes as f64 / MIB as f64,
    );
}

fn usage(ctx: &VkContext, memory_type: u32) -> Option<u64> {
    let heap = ctx.memory_properties.memoryTypes[memory_type as usize].heapIndex;
    ctx.heap_budget(heap).map(|(_, used)| used)
}

fn usage_all(ctx: &VkContext) -> Option<u64> {
    let heaps = (ctx.memory_properties.memoryHeapCount as usize).min(16);
    (0..heaps as u32)
        .filter_map(|heap| ctx.heap_budget(heap))
        .map(|(_, used)| used)
        .reduce(|a, b| a + b)
}

#[test]
fn streamed_textures_are_bound_into_blocks_that_stay() {
    let ctx = VkContext::global().expect("VkContext::global");
    let p = properties(ctx);
    let granularity = p.limitsAndSparse[48 / 8];
    let allocation_limit = (p.limitsAndSparse[32 / 8] >> 32) as u32;
    eprintln!(
        "texture heap: adapter {} bufferImageGranularity={granularity:#x} maxMemoryAllocationCount={allocation_limit}",
        ctx.device_name
    );

    let heap = TextureHeap::new(ctx);
    let calls = heap.driver_calls();
    let start = usage_all(ctx);
    let mut rng = Rng(0x7e47_4ea9);
    let small = Texture {
        format: 0,
        width: 128,
        height: 128,
        mips: 8,
    };
    let large = Texture {
        format: 2,
        width: 1024,
        height: 1024,
        mips: 11,
    };
    // one size a class, so every range freed below fits the texture made again.
    let mut textures: Vec<Texture> = [large; 8].into_iter().chain([small; 8]).collect();
    textures.push(Texture {
        format: 2,
        width: 8192,
        height: 8192,
        mips: 14,
    });
    let mut images: Vec<(Texture, HeapImage)> = textures
        .iter()
        .map(|t| (*t, heap.create(&t.info()).expect("create")))
        .collect();
    let made = heap.stats();
    line("made", &made, heap.images());
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (
            made.blocks + made.own + made.spilled_blocks + made.spilled_own,
            0
        ),
        "the driver's allocations and frees for {} images in {} card + {} spilled blocks",
        images.len(),
        made.blocks,
        made.spilled_blocks
    );
    check_binds(ctx, &images);
    let moved = match (start, usage_all(ctx)) {
        (Some(start), Some(now)) => Some(now.saturating_sub(start) / MIB),
        _ => None,
    };
    eprintln!(
        "texture heap: the card's memory in use moved {moved:?} MiB for {} MiB of blocks and {} MiB of its own",
        made.block_bytes / MIB,
        made.own_bytes / MIB
    );
    let mut alignments: BTreeMap<u64, usize> = BTreeMap::new();
    let mut types: BTreeMap<u32, usize> = BTreeMap::new();
    for (_, image) in &images {
        *alignments.entry(image.requirements.alignment).or_default() += 1;
        *types.entry(image.memory_type).or_default() += 1;
    }
    let by_format: Vec<usize> = (0..3)
        .map(|f| images.iter().filter(|(t, _)| t.format == f).count())
        .collect();
    let small = images
        .iter()
        .filter(|(_, i)| i.requirements.size <= super::ranges::SMALL_MOST);
    eprintln!(
        "texture heap: alignments {alignments:?}; memory types {types:?}; BC1/BC3/BC7 {by_format:?}; small {}",
        small.count()
    );
    assert_eq!(heap.images(), images.len() as u64);
    let blocks = made.blocks + made.spilled_blocks;
    let used = |s: &Stats| s.used_bytes + s.spilled_used_bytes;
    let own = |s: &Stats| s.own + s.spilled_own;
    let layout = |s: &Stats| (s.blocks, s.spilled_blocks);
    assert_eq!(own(&made), 1);
    assert_eq!(made.block_bytes, made.blocks * BLOCK);
    assert_eq!(made.spilled_block_bytes, made.spilled_blocks * BLOCK);
    for (spilled, bytes) in [(false, made.used_bytes), (true, made.spilled_used_bytes)] {
        let in_blocks: u64 = images
            .iter()
            .filter(|(_, i)| !i.own_memory() && i.spilled == spilled)
            .map(|(_, i)| i.requirements.size)
            .sum();
        assert_eq!(bytes, in_blocks);
    }

    let mut placed: Vec<&(Texture, HeapImage)> =
        images.iter().filter(|(_, i)| !i.own_memory()).collect();
    placed.sort_unstable_by_key(|(_, i)| (i.memory, i.offset));
    let pair = placed
        .windows(2)
        .find(|w| {
            w[0].1.memory == w[1].1.memory
                && (w[0].1.offset + w[0].1.requirements.size)
                    .next_multiple_of(w[1].1.requirements.alignment)
                    == w[1].1.offset
                && w[0].0.bytes() + w[1].0.bytes() <= 8 * MIB
                && w[0].1.requirements.size > super::ranges::SMALL_MOST
        })
        .expect("two neighbours in a block");
    let small = placed
        .iter()
        .find(|(_, i)| i.requirements.size <= super::ranges::SMALL_MOST)
        .expect("a small texture");
    eprintln!(
        "texture heap: written and read back: {:?} at {:#x}, its neighbour {:?} at {:#x}, small {:?} at {:#x}",
        pair[0].0, pair[0].1.offset, pair[1].0, pair[1].1.offset, small.0, small.1.offset
    );
    if made.spilled_blocks == 0 && made.blocks > 1 {
        assert!(made.small_blocks >= 1 && made.blocks > made.small_blocks);
    }
    write_and_read_back(ctx, &[pair[0], pair[1], small]);

    let mut order: Vec<usize> = (0..images.len()).collect();
    rng.shuffle(&mut order);
    let own_at = images.len() - 1;
    let pos = order.iter().position(|&i| i == own_at).unwrap();
    order.swap(pos, 0);
    let mut freed: Vec<Texture> = Vec::new();
    let mut kept = Vec::new();
    let mut taken: Vec<Option<(Texture, HeapImage)>> = images.drain(..).map(Some).collect();
    for &i in &order[..taken.len() / 2] {
        let (texture, image) = taken[i].take().unwrap();
        heap.destroy(image);
        freed.push(texture);
    }
    kept.extend(taken.into_iter().flatten());
    let half = heap.stats();
    line("half freed", &half, heap.images());
    assert_eq!((layout(&half), own(&half)), (layout(&made), 0));
    assert!(used(&half) < used(&made));
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (blocks + 1, 1),
        "the driver's allocations and frees with half freed"
    );

    freed.sort_unstable_by_key(|t| std::cmp::Reverse(t.bytes()));
    let mut again: Vec<(Texture, HeapImage)> = freed
        .iter()
        .map(|t| (*t, heap.create(&t.info()).expect("create again")))
        .collect();
    let remade = heap.stats();
    line("made again", &remade, heap.images());
    assert_eq!(
        layout(&remade),
        layout(&made),
        "a block was added while freed ranges had room"
    );
    assert_eq!((used(&remade), own(&remade)), (used(&made), 1));
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (blocks + 2, 1),
        "the driver's allocations and frees made again"
    );
    kept.append(&mut again);
    check_binds(ctx, &kept);

    let memory_type = kept[0].1.memory_type;
    let before = usage(ctx, memory_type);
    let (allocated, freed) = (calls.allocated(), calls.freed());
    for (_, image) in kept {
        heap.destroy(image);
    }
    let empty = heap.stats();
    line("all destroyed", &empty, heap.images());
    assert_eq!(heap.images(), 0);
    assert_eq!(layout(&empty), layout(&made));
    assert_eq!((used(&empty), own(&empty)), (0, 0));
    assert_eq!(empty.empty_bytes, made.block_bytes);
    assert_eq!(empty.spilled_empty_bytes, made.spilled_block_bytes);
    assert_eq!(empty.largest_free, made.block_bytes.min(BLOCK));
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (allocated, freed + 1),
        "the driver's allocations and frees with every image destroyed"
    );
    let emptied = usage(ctx, memory_type);
    drop(heap);
    let dropped = usage(ctx, memory_type);
    assert_eq!(
        (calls.allocated(), calls.freed()),
        (allocated, freed + 1 + blocks),
        "the driver's allocations and frees with the heap dropped"
    );
    let mib = |u: Option<u64>| u.map(|u| u / MIB);
    eprintln!(
        "texture heap: card memory in use (MiB, logged only) with every image: {:?}, all destroyed: {:?}, heap dropped: {:?}",
        mib(before),
        mib(emptied),
        mib(dropped)
    );
}

#[test]
fn the_heaps_lock_is_not_held_while_the_driver_allocates() {
    let ctx = VkContext::global().expect("VkContext::global");
    let heap = TextureHeap::new(ctx);
    let small = Texture {
        format: 0,
        width: 256,
        height: 256,
        mips: 9,
    };
    let large = Texture {
        format: 2,
        width: 8192,
        height: 8192,
        mips: 14,
    };
    let allocations = std::cell::Cell::new(0);
    let allocate = |size, memory_type, op| {
        assert!(
            heap.state.try_lock().is_ok(),
            "{op}: the heap's lock is held while the driver allocates"
        );
        allocations.set(allocations.get() + 1);
        heap.allocate(size, memory_type, op)
    };
    let images: Vec<HeapImage> = [small, small, large]
        .iter()
        .map(|t| heap.create_with(&t.info(), allocate).expect("create"))
        .collect();
    assert_eq!(allocations.get(), 2);
    assert!(!images[0].own_memory() && !images[1].own_memory() && images[2].own_memory());
    assert_eq!(images[0].memory, images[1].memory);
    for image in images {
        heap.destroy(image);
    }
    assert_eq!(heap.images(), 0);
}

#[test]
fn spill_target_decides_when_to_spill_without_touching_budget_for_placed() {
    use super::ranges::{Class, Fit, Key, Place};
    use super::spill_target;

    let key = Key {
        memory_type: 0,
        class: Class::Large,
    };
    let placed = Fit::Placed(Place {
        block: 0,
        offset: 0,
        size: 4096,
    });
    assert_eq!(
        spill_target(0, placed, 4096, Some(1), |_| panic!(
            "placed must not query budget"
        )),
        None
    );

    let cases = [
        (
            "new_block_fits",
            Fit::NewBlock(key),
            4096,
            true,
            Some(1),
            None,
            Some(BLOCK),
        ),
        (
            "new_block_spills",
            Fit::NewBlock(key),
            4096,
            false,
            Some(1),
            Some(1),
            Some(BLOCK),
        ),
        (
            "new_block_no_spill_type",
            Fit::NewBlock(key),
            4096,
            false,
            None,
            None,
            None,
        ),
        (
            "new_block_same_type",
            Fit::NewBlock(key),
            4096,
            false,
            Some(0),
            None,
            None,
        ),
        (
            "own_fits",
            Fit::Own,
            80 << 20,
            true,
            Some(1),
            None,
            Some(80 << 20),
        ),
        (
            "own_spills",
            Fit::Own,
            80 << 20,
            false,
            Some(1),
            Some(1),
            Some(80 << 20),
        ),
    ];
    for (name, fit, size, fits, spill, want, want_need) in cases {
        let mut asked = None;
        let got = spill_target(0, fit, size, spill, |need| {
            asked = Some(need);
            fits
        });
        assert_eq!(got, want, "case {name}");
        assert_eq!(asked, want_need, "case {name} asked");
    }
}

#[test]
fn bind_into_spills_blocks_and_own_allocations_and_gives_them_back() {
    use std::cell::Cell;

    use super::ranges::Ranges;
    use super::{KEYS, Mutex, State, bind_into, give_back_into};

    let state = Mutex::new(State {
        ranges: Ranges::new(BLOCK),
        slots: Vec::new(),
        spilled_own_logged: 0,
    });
    let expansion = [const { Mutex::new(()) }; KEYS];
    let next_mem = Cell::new(100u64);
    let allocs = std::cell::RefCell::new(Vec::<(u64, u32)>::new());
    let freed = std::cell::RefCell::new(Vec::<VkDeviceMemory>::new());
    let allocate = |size: u64, memory_type: u32, _: &'static str| {
        allocs.borrow_mut().push((size, memory_type));
        let h = next_mem.get();
        next_mem.set(h + 1);
        Ok(h as VkDeviceMemory)
    };
    let req = |size: u64| VkMemoryRequirements {
        size,
        alignment: 4096,
        memoryTypeBits: !0,
    };

    // card full: first 4 MiB image spills a new block on memory_type 1.
    let a = bind_into(
        &state,
        &expansion,
        1 as VkImage,
        req(4 * MIB),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_SUCCESS,
        |m| freed.borrow_mut().push(m),
    )
    .expect("spilled block image a");
    assert!(a.spilled);
    assert_eq!(a.memory_type, 1);
    assert!(!a.own_memory());

    // second 4 MiB image when card is still full reuses the existing spilled block (no new alloc).
    let b = bind_into(
        &state,
        &expansion,
        2 as VkImage,
        req(4 * MIB),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_SUCCESS,
        |m| freed.borrow_mut().push(m),
    )
    .expect("spilled block image b");
    assert!(b.spilled);
    assert_eq!(b.memory_type, 1);
    assert_eq!(b.memory, a.memory);
    assert_eq!(allocs.borrow().as_slice(), &[(BLOCK, 1)]);

    // oversized image (> BLOCK) spills an own allocation and frees it on give_back.
    let big = bind_into(
        &state,
        &expansion,
        3 as VkImage,
        req(80 * MIB),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_SUCCESS,
        |m| freed.borrow_mut().push(m),
    )
    .expect("spilled own image");
    assert!(big.spilled);
    assert!(big.own_memory());
    assert_eq!(big.memory_type, 1);

    let s = state.lock().unwrap().ranges.stats();
    assert_eq!((s.blocks, s.used_bytes, s.own_bytes), (0, 0, 0));
    assert_eq!(
        (s.spilled_blocks, s.spilled_used_bytes, s.spilled_own_bytes),
        (1, 8 * MIB, 80 * MIB)
    );

    give_back_into(&state, &a, |m| freed.borrow_mut().push(m));
    give_back_into(&state, &b, |m| freed.borrow_mut().push(m));
    give_back_into(&state, &big, |m| freed.borrow_mut().push(m));
    let s = state.lock().unwrap().ranges.stats();
    assert_eq!(
        (s.spilled_blocks, s.spilled_used_bytes, s.spilled_own_bytes),
        (1, 0, 0)
    );
    assert_eq!(freed.borrow().as_slice(), &[big.memory]);
}

#[test]
fn bind_into_retries_alternate_memory_type_when_chosen_allocation_fails() {
    use std::cell::Cell;

    use super::ranges::Ranges;
    use super::{KEYS, Mutex, State, bind_into};

    let req = VkMemoryRequirements {
        size: 4 * MIB,
        alignment: 4096,
        memoryTypeBits: !0,
    };

    // spill chosen (budget full), host-RAM alloc fails -> retries card and succeeds.
    let state = Mutex::new(State {
        ranges: Ranges::new(BLOCK),
        slots: Vec::new(),
        spilled_own_logged: 0,
    });
    let expansion = [const { Mutex::new(()) }; KEYS];
    let attempts = std::cell::RefCell::new(Vec::<u32>::new());
    let img = bind_into(
        &state,
        &expansion,
        1 as VkImage,
        req,
        0,
        Some(1),
        |_| false,
        |_, mt, _| {
            attempts.borrow_mut().push(mt);
            if mt == 1 {
                Err(crate::vk::VkError::Vulkan(
                    "host",
                    VK_ERROR_OUT_OF_HOST_MEMORY,
                ))
            } else {
                Ok(200 as VkDeviceMemory)
            }
        },
        |_, _, _| VK_SUCCESS,
        |_| {},
    )
    .expect("fallback to card");
    assert_eq!(attempts.borrow().as_slice(), &[1, 0]);
    assert!(!img.spilled);
    assert_eq!(img.memory_type, 0);
    assert_eq!(state.lock().unwrap().ranges.stats().blocks, 1);

    // card chosen (budget fits), card alloc fails -> retries spill and succeeds.
    let state2 = Mutex::new(State {
        ranges: Ranges::new(BLOCK),
        slots: Vec::new(),
        spilled_own_logged: 0,
    });
    let expansion2 = [const { Mutex::new(()) }; KEYS];
    let attempts2 = std::cell::RefCell::new(Vec::<u32>::new());
    let next = Cell::new(300u64);
    let img2 = bind_into(
        &state2,
        &expansion2,
        2 as VkImage,
        req,
        0,
        Some(1),
        |_| true,
        |_, mt, _| {
            attempts2.borrow_mut().push(mt);
            if mt == 0 {
                Err(crate::vk::VkError::Vulkan(
                    "card",
                    VK_ERROR_OUT_OF_DEVICE_MEMORY,
                ))
            } else {
                let h = next.get();
                next.set(h + 1);
                Ok(h as VkDeviceMemory)
            }
        },
        |_, _, _| VK_SUCCESS,
        |_| {},
    )
    .expect("fallback to spill");
    assert_eq!(attempts2.borrow().as_slice(), &[0, 1]);
    assert!(img2.spilled);
    assert_eq!(img2.memory_type, 1);
    assert_eq!(state2.lock().unwrap().ranges.stats().spilled_blocks, 1);
}

#[test]
fn bind_into_rolls_back_pooled_and_dedicated_spills_on_bind_memory_failure() {
    use std::cell::Cell;

    use super::ranges::Ranges;
    use super::{KEYS, Mutex, State, bind_into};

    let state = Mutex::new(State {
        ranges: Ranges::new(BLOCK),
        slots: Vec::new(),
        spilled_own_logged: 0,
    });
    let expansion = [const { Mutex::new(()) }; KEYS];
    let next_mem = Cell::new(400u64);
    let freed = std::cell::RefCell::new(Vec::<VkDeviceMemory>::new());
    let allocate = |_size: u64, _mt: u32, _: &'static str| {
        let h = next_mem.get();
        next_mem.set(h + 1);
        Ok(h as VkDeviceMemory)
    };
    let req = |size: u64| VkMemoryRequirements {
        size,
        alignment: 4096,
        memoryTypeBits: !0,
    };

    // pooled spill whose bind fails: range is returned, block stays reusable, live image count stays 0.
    let err = bind_into(
        &state,
        &expansion,
        10 as VkImage,
        req(4 * MIB),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_ERROR_OUT_OF_HOST_MEMORY,
        |m| freed.borrow_mut().push(m),
    );
    assert!(err.is_err());
    {
        let guard = state.lock().unwrap();
        let s = guard.ranges.stats();
        assert_eq!(
            (s.spilled_blocks, s.spilled_used_bytes, s.spilled_own),
            (1, 0, 0)
        );
    }
    assert!(
        freed.borrow().is_empty(),
        "pooled spill block is kept for reuse"
    );

    // dedicated spill (> BLOCK) whose bind fails: allocation is freed and stats roll back to 0.
    let err_own = bind_into(
        &state,
        &expansion,
        11 as VkImage,
        req(80 * MIB),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_ERROR_OUT_OF_HOST_MEMORY,
        |m| freed.borrow_mut().push(m),
    );
    assert!(err_own.is_err());
    {
        let guard = state.lock().unwrap();
        let s = guard.ranges.stats();
        assert_eq!((s.spilled_own, s.spilled_own_bytes), (0, 0));
    }
    assert_eq!(
        freed.borrow().as_slice(),
        &[401 as VkDeviceMemory],
        "dedicated spill memory must be freed when bind_memory fails"
    );
}

#[test]
fn trim_spilled_reclaims_empty_spilled_blocks_without_touching_card_or_live_blocks() {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use super::ranges::{Class, Key, Ranges};
    use super::{KEYS, Mutex, State, bind_into, give_back_into, trim_spilled_into};

    let state = Mutex::new(State {
        ranges: Ranges::new(BLOCK),
        slots: Vec::new(),
        spilled_own_logged: 0,
    });
    let expansion = [const { Mutex::new(()) }; KEYS];
    let next_mem = Cell::new(500u64);
    let allocate = |_size: u64, _mt: u32, _: &'static str| {
        let h = next_mem.get();
        next_mem.set(h + 1);
        Ok(h as VkDeviceMemory)
    };
    let req = |size: u64| VkMemoryRequirements {
        size,
        alignment: 4096,
        memoryTypeBits: !0,
    };

    // 1 full card block (BLOCK so no card gap remains),
    // 1 empty spilled Large block, and 1 live spilled Small block.
    let card_img = bind_into(
        &state,
        &expansion,
        1 as VkImage,
        req(BLOCK),
        0,
        Some(1),
        |_| true,
        allocate,
        |_, _, _| VK_SUCCESS,
        |_| {},
    )
    .unwrap();
    let spill_empty_img = bind_into(
        &state,
        &expansion,
        2 as VkImage,
        req(BLOCK),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_SUCCESS,
        |_| {},
    )
    .unwrap();
    let spill_live_img = bind_into(
        &state,
        &expansion,
        3 as VkImage,
        req(64 << 10),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_SUCCESS,
        |_| {},
    )
    .unwrap();
    assert!(!card_img.spilled && spill_empty_img.spilled && spill_live_img.spilled);

    give_back_into(&state, &card_img, |_| {});
    give_back_into(&state, &spill_empty_img, |_| {});

    let count = AtomicU64::new(0);
    state.lock().unwrap().update_spill_count(&count);
    let mut freed = Vec::new();
    trim_spilled_into(&state, &count, Duration::ZERO, |m| freed.push(m));
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(
        freed,
        [spill_empty_img.memory],
        "keep the empty card block and live spill"
    );
    let s = state.lock().unwrap().ranges.stats();
    assert_eq!(
        (
            s.blocks,
            s.empty_bytes,
            s.trimmed_bytes,
            s.spilled_blocks,
            s.spilled_empty_bytes,
            s.spilled_trimmed_bytes
        ),
        (1, BLOCK, 0, 1, 0, BLOCK)
    );

    give_back_into(&state, &spill_live_img, |_| {});
    let new_memory = next_mem.get() as VkDeviceMemory;
    trim_spilled_into(&state, &count, Duration::ZERO, |m| {
        freed.push(m);
        let mut heap = state
            .try_lock()
            .expect("the driver runs outside the heap lock");
        heap.add_block(
            Key {
                memory_type: 1,
                class: Class::Small,
            },
            new_memory,
            true,
        );
        heap.update_spill_count(&count);
    });
    assert_eq!(freed, [spill_empty_img.memory, spill_live_img.memory]);
    trim_spilled_into(&state, &count, Duration::ZERO, |m| freed.push(m));
    assert_eq!(
        freed.last(),
        Some(&new_memory),
        "a concurrent spill must remain reclaimable"
    );
    assert_eq!(count.load(Ordering::Relaxed), 0);
    let s = state.lock().unwrap().ranges.stats();
    assert_eq!(
        (
            s.blocks,
            s.trimmed_bytes,
            s.spilled_blocks,
            s.spilled_empty_bytes,
            s.spilled_trimmed_bytes
        ),
        (1, 0, 0, 0, 3 * BLOCK)
    );
}

#[test]
fn bind_packs_existing_card_block_of_other_class_before_spilling() {
    use std::cell::Cell;

    use super::ranges::Ranges;
    use super::{KEYS, Mutex, State, bind_into};

    // Arrange: one card Large block with a 4 MiB free tail, and card budget full (`fits_card = false`).
    let state = Mutex::new(State {
        ranges: Ranges::new(BLOCK),
        slots: Vec::new(),
        spilled_own_logged: 0,
    });
    let expansion = [const { Mutex::new(()) }; KEYS];
    let allocs = Cell::new(0u64);
    let allocate = |_size: u64, _mt: u32, _: &'static str| {
        let n = allocs.get() + 1;
        allocs.set(n);
        Ok((600 + n) as VkDeviceMemory)
    };
    let req = |size: u64| VkMemoryRequirements {
        size,
        alignment: 4096,
        memoryTypeBits: !0,
    };
    let large = bind_into(
        &state,
        &expansion,
        1 as VkImage,
        req(BLOCK - 4 * MIB),
        0,
        Some(1),
        |_| true,
        allocate,
        |_, _, _| VK_SUCCESS,
        |_| {},
    )
    .unwrap();

    // Act: ask for a 64 KiB Small texture while card budget refuses a new block, then a BLOCK-sized
    // large texture that cannot fit in the 4 MiB gap.
    let small = bind_into(
        &state,
        &expansion,
        2 as VkImage,
        req(64 << 10),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_SUCCESS,
        |_| {},
    )
    .unwrap();
    let spilled = bind_into(
        &state,
        &expansion,
        3 as VkImage,
        req(BLOCK),
        0,
        Some(1),
        |_| false,
        allocate,
        |_, _, _| VK_SUCCESS,
        |_| {},
    )
    .unwrap();

    // Assert: the 64 KiB texture reused the existing card block instead of spilling; only the
    // BLOCK-sized texture allocated a host spill block.
    assert!(!small.spilled, "small texture must pack into existing card block gap before spilling");
    assert_eq!(small.memory, large.memory);
    assert!(spilled.spilled, "texture larger than remaining card gaps must spill");
    assert_eq!(allocs.get(), 2, "one card block plus one spilled block");
    let s = state.lock().unwrap().ranges.stats();
    assert_eq!((s.blocks, s.spilled_blocks, s.empty_bytes, s.spilled_empty_bytes), (1, 1, 0, 0));
}
