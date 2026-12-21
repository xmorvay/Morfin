use std::cell::RefCell;

use super::{StreamDraw, StreamRows, Streams, kernels};
use pengvin_shader::spirv::STREAM_BASE;

fn draw(shader: u64, rows: std::ops::Range<u32>) -> StreamDraw {
    StreamDraw {
        shader,
        words: std::array::from_fn(|i| i as u32 + 100),
        rows,
    }
}

#[test]
fn each_dispatch_sees_its_own_base_and_the_complete_draw_constants() {
    // The address crosses a 4 GiB boundary on the second row, then only its low word changes.
    let mut draws = vec![draw(7, 0..2), draw(7, 2..3), draw(8, 3..4), draw(7, 4..5)];
    draws[1].words[8] = 900;
    draws[2].words[63] = 901;
    let mut streams = Streams {
        table: 0,
        records: 0x1000,
        rows: 5,
        size: 4096,
        reserved: 0,
        draws,
    };
    let expected = [0, 0, 1, 2, 3].map(|i| streams.draws[i].words);
    for compact in [false, true, true] {
        let constants = RefCell::new([0u32; 64]);
        let mut binds = Vec::new();
        let mut widths = Vec::new();
        let mut submitted = Vec::new();
        streams.encode(
            compact,
            |va| va + 0xffff_ffd0 - 0x1000,
            |shader| binds.push(shader),
            |first, words| {
                let start = first as usize;
                constants.borrow_mut()[start..start + words.len()].copy_from_slice(words);
                widths.push(words.len());
            },
            |va| submitted.push((va, *constants.borrow())),
        );
        assert_eq!(binds, [7, 8, 7]);
        assert_eq!(submitted.len(), 5);
        for (row, ((va, actual), mut want)) in submitted.into_iter().zip(expected).enumerate() {
            assert_eq!(va, 0x1000 + row as u64 * kernels::STREAM_RECORD);
            let base = 0xffff_ffe8u64 + row as u64 * 28;
            want[STREAM_BASE as usize] = base as u32;
            want[STREAM_BASE as usize + 1] = (base >> 32) as u32;
            assert_eq!(actual, want, "row {row}");
        }
        if compact {
            assert_eq!(widths.len(), 5);
            assert_eq!(widths[0], 64);
            assert!(widths[1] <= 2 && widths[2..].iter().all(|&n| n <= 56));
        } else {
            assert_eq!(widths, [64, 2, 2, 64, 2, 64, 2, 64, 2]);
        }
    }
}

#[test]
fn recycled_draw_storage_survives_table_rollover_without_replaying_draws() {
    let mut rows = StreamRows::default();
    let draws = vec![draw(1, 0..1), draw(2, 1..2)];
    let allocation = draws.as_ptr();
    rows.recycle(draws, true);
    assert_eq!(
        rows.take(kernels::REGION_ROWS, || Some((16, 32))),
        Some((16, 32))
    );
    assert_eq!(rows.take(1, || Some((64, 128))), Some((64, 128)));
    let draws = rows.take_draws();
    assert!(draws.is_empty());
    assert_eq!(draws.as_ptr(), allocation);
    assert_eq!(rows.take_draws().capacity(), 0);
    rows.recycle(draws, false);
    assert_eq!(rows.take_draws().capacity(), 0);
    rows.recycle(Vec::with_capacity(kernels::REGION_ROWS as usize + 1), true);
    assert_eq!(rows.take_draws().capacity(), 0);
}
