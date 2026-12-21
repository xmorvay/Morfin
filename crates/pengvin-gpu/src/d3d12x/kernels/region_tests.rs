use super::{OP_LOOP_MERGE, OP_UDIV, mesh_regions};

#[test]
fn the_serial_placement_loop_no_longer_divides_per_row() {
    for parallel in [false, true] {
        let words = mesh_regions(parallel);
        let mut rest = &words[5..];
        let mut exit = None;
        let mut divisions = 0;
        while !rest.is_empty() {
            let op = rest[0] as u16;
            if op == OP_LOOP_MERGE {
                exit = Some(rest[1]);
            } else if op == super::OP_LABEL && Some(rest[1]) == exit {
                break;
            } else if op == OP_UDIV && exit.is_some() {
                divisions += 1;
            }
            rest = &rest[(rest[0] >> 16) as usize..];
        }
        assert!(exit.is_some());
        assert_eq!(divisions == 0, parallel);
    }
}

#[test]
#[ignore = "hardware: Vulkan compute with buffer device addresses"]
fn mixed_strides_and_capacity_edges_match_integer_division_on_the_card() {
    use super::{MESH_GROUPS, REGION_ROWS, RegionArgs, STREAM_RECORD, stat};
    use crate::vk::{VkContext, harness::Runner};

    let runner = Runner::new(VkContext::global().expect("Vulkan")).unwrap();
    const BYTES: usize = 32768;
    let memory = runner.buffer(BYTES).unwrap();
    let at = |i: usize| memory.device_address + 4 * i as u64;
    let (stats, input, output, table) = (0, 64, 1024, 4096);
    let stride = STREAM_RECORD as usize / 4;
    // SAFETY: the CPU owns the mapped allocation until the first dispatch.
    let words = unsafe { std::slice::from_raw_parts_mut(memory.mapped.cast::<u32>(), BYTES / 4) };
    words.fill(0);
    for row in 0..REGION_ROWS as usize {
        let groups = match row % 23 {
            0 => 0,
            1 => MESH_GROUPS,
            _ => (row * 173 % 449 + 1) as u32,
        };
        let group_bytes = [16, 3680, 2048, 4112, 96, 144384, 1600, 1376][row % 8];
        words[input + row * 3..][..3].copy_from_slice(&[groups, 1, 1]);
        let args = RegionArgs {
            source: at(input + row * 3),
            destination: at(output + row * stride),
            count: 0,
            stats: at(stats),
            index: 0,
            vertices: 3 * row as u32,
            group_bytes,
            pad: 0,
        };
        // SAFETY: the 256 rows of 48 bytes fit above word 4096 and end at word 7168.
        unsafe {
            words
                .as_mut_ptr()
                .add(table)
                .cast::<RegionArgs>()
                .add(row)
                .write_unaligned(args)
        };
    }
    let pipelines = [false, true].map(|p| runner.pipeline(&mesh_regions(p), true).unwrap());
    for (count, size) in [
        (7, 8192),
        (63, 24_117_440),
        (129, 128 << 20),
        (REGION_ROWS, 256 << 20),
    ] {
        let mut push = [0; 64];
        push[..4].copy_from_slice(&[at(table) as u32, (at(table) >> 32) as u32, count, size]);
        let results = pipelines.map(|pipe| {
            // SAFETY: dispatch_title waits for completion. The table and input are read-only to the card.
            let words =
                unsafe { std::slice::from_raw_parts_mut(memory.mapped.cast::<u32>(), BYTES / 4) };
            words[stats..stats + stat::WORDS].fill(0);
            words[output..table].fill(u32::MAX);
            runner.dispatch_title(pipe, &push, [1, 1, 1]).unwrap();
            // SAFETY: no submission is in flight and the mapped range is still live.
            let words =
                unsafe { std::slice::from_raw_parts(memory.mapped.cast::<u32>(), BYTES / 4) };
            (
                words[output..table].to_vec(),
                words[stats + stat::DROPPED],
                words[stats + stat::WANTED],
            )
        });
        assert!(results[0].0.iter().any(|&v| v != u32::MAX));
        assert_eq!(results[0], results[1], "{count} rows, {size} bytes");
    }
    for pipeline in pipelines {
        runner.destroy(pipeline);
    }
}
