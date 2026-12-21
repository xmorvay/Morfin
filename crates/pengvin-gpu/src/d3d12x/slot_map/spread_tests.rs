use super::{Heap, SLOT, SlotMap};
use pengvin_shader::HostGfx;
use std::sync::atomic::Ordering;

#[test]
fn separate_descriptor_blocks_spread_without_splitting_a_block_across_locks() {
    for (generation, enabled, distinct) in [
        (Some(HostGfx::Gfx10_1), true, 16),
        (Some(HostGfx::Gfx10_1), false, 2),
        (Some(HostGfx::Gfx10_3), true, 2),
        (Some(HostGfx::Gfx11), true, 2),
        (Some(HostGfx::Gfx12), true, 2),
        (None, true, 2),
    ] {
        let map = SlotMap::for_device(generation, enabled);
        for start in [0x540_0000, 0x2106_0000, 0x1_fffe_8000] {
            let mut used = 0u64;
            for k in 0..16 {
                let base = start + k * 2048;
                let owner = map.slot_shard(base);
                for i in 1..64 {
                    assert_eq!(map.slot_shard(base + i * SLOT), owner);
                }
                used |= 1 << owner;
            }
            assert_eq!(used.count_ones(), distinct, "{generation:?}, {enabled}");
        }
    }
}

#[test]
fn concurrent_adjacent_writers_publish_and_retire_on_the_same_shards() {
    let map = SlotMap::for_device(Some(HostGfx::Gfx10_1), true);
    let start = 0x540_0000;
    map.heap_made_impl(
        start,
        Heap {
            bytes: 32768,
            visible: true,
            placed: false,
        },
    );
    let handle = 0x401;
    let id = map.image_born_impl(handle);
    let seen = |at| {
        map.slots[map.slot_shard(at)]
            .0
            .view_gen
            .load(Ordering::Acquire)
    };
    let old: [_; 16] = std::array::from_fn(|b| seen(start + b as u64 * 2048));

    std::thread::scope(|s| {
        let map = &map;
        for worker in 0..4 {
            s.spawn(move || {
                for b in (worker..16).step_by(4) {
                    let at = start + b * 2048;
                    for p in [at, at + 2048 - SLOT] {
                        assert!(map.publish_view_impl(p, 0x5000, 7, id, || {}));
                    }
                    assert!(map.written_non_image_impl(at, || {}));
                }
            });
        }
    });

    assert_eq!(map.named_of_impl(&[handle]), [(16, false, Some(7))]);
    for (b, before) in old.into_iter().enumerate() {
        let at = start + b as u64 * 2048;
        assert_eq!(seen(at) - before, 3, "block {b}");
        map.cleared_impl(at + 2048 - SLOT, || {});
    }
    assert_eq!(map.named_of_impl(&[handle])[0].0, 0);
}
