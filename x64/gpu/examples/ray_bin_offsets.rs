//! GFX11 ray-bin offsets replay, adapted from the RDNA 2 replay in 44c04fc18.
//! Compare the shared native module with the direct translation before enabling it.
//! Run with TITLE_DIR --expect-selected --parity-only; add --candidate-first
//! to reverse creation order.
//! Omit --parity-only for synthetic ABBA/BAAB and A/A timings.
//! After activation, --expect-selected also verifies the production callback.
//! --fallback-off and --fallback-software-buffers check translated fallback in
//! separate processes because the backend translation target is fixed once.
#[allow(dead_code)]
#[path = "../src/d3d12x/shipped.rs"]
mod shipped;

#[path = "../src/d3d12x/native/ray_bin_offsets.rs"]
mod matcher;

use morfin_gpu::{
    d3d12x::{encode_typed_buffer_vsharp, precompile},
    vk::{VkContext, ffi::*, harness::Runner},
};
use morfin_shader::{
    HostGfx, ShaderOptions, fspx_compute_slices, spirv::table_cbv_resources,
    translate_gfx10_to_spirv,
};
use sha2::{Digest, Sha256};
use std::path::Path;

const SHIPPED_ROOTS: &[u8] = include_bytes!("../../../x64/gpu/data/warmup/native-roots.bin");

const CONSTANTS: usize = 64;
const COUNTER: usize = 256;
const COUNTS: usize = 512;
const OFFSETS: usize = 2048;
const JOBS: usize = 3584;
const SENTINEL: u32 = 0xcccc_cccc;
const ARENA: usize = 128 * 1024;
const TILE_COUNTS: [usize; 22] = [
    0, 1, 2, 15, 16, 17, 31, 32, 33, 34, 47, 48, 49, 63, 64, 65, 95, 96, 97, 127, 128, 129,
];

const CONSUMER_TILES: usize = 6;
const CONSUMER_PAGE: usize = 4 * 32768;
const CONSUMER_TABLE: usize = ARENA / 4;
const CONSUMER_AUX: usize = CONSUMER_TABLE + 64;
const CONSUMER_PROBES: usize = CONSUMER_AUX + 64;
const CONSUMER_CLASSES: usize = CONSUMER_PROBES + 32;
const CONSUMER_COORDS: usize = CONSUMER_CLASSES + CONSUMER_TILES * 128 + 16;
const CONSUMER_BYTES: usize =
    ((CONSUMER_COORDS + CONSUMER_TILES * CONSUMER_PAGE + 16) * 4).next_multiple_of(65536);

fn words_to_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn fixture(base: u32, tiles: usize, case: usize) -> Vec<u32> {
    let ptr = |i: usize| base + 4 * i as u32;
    let typed = |at, len| encode_typed_buffer_vsharp(ptr(at).into(), len, 4, 42, 0x1688);
    let mut m = vec![SENTINEL; ARENA / 4];
    m[..4].copy_from_slice(&typed(COUNTS, (tiles * 8) as u32));
    m[8..12].copy_from_slice(&typed(
        JOBS,
        if case == 11 && tiles <= 64 { 9 } else { 4096 },
    ));
    m[16..20].copy_from_slice(&[ptr(COUNTER), 0, 4, 0x3101_4fac]);
    m[24..28].copy_from_slice(&typed(OFFSETS, (tiles * 8) as u32));
    m[32..36].copy_from_slice(&[ptr(CONSTANTS), 0x10_0000, 32, 0x2_403c]);
    m[CONSTANTS + 36] = tiles as u32;
    m[CONSTANTS + 37] = 1;
    m[CONSTANTS + 125] = if case == 12 { 4095 } else { 1 };
    m[COUNTER] = 7;

    for i in 0..tiles * 8 {
        let lane = i / 8 % 64;
        m[COUNTS + i] = match case {
            0 => 0,
            1 => 1,
            2 => 32,
            3 => 33,
            4..=8 if !matches!(lane, 31 | 32) => 0,
            9 if lane != 63 => 0,
            10 => {
                if i == 0 {
                    32768
                } else {
                    0
                }
            }
            _ => [0, 1, 31, 32, 33, 63, 64, 65][(i % 8 + i / 8 + case) % 8],
        };
    }
    if case >= 14 {
        m[10] = 24624;
        m[18] = 32;
        m[34] = 34;
        m[CONSTANTS + 36] = 3;
        m[CONSTANTS + 37] = 2;
        m[CONSTANTS + 125] = 4;
        m[COUNTER] = if case == 14 { 0 } else { 7 };
        for tile in 0..6 {
            let at = COUNTS + tile * 8;
            let bins = &mut m[at..at + 8];
            match case {
                14 => bins.fill(16384),
                15 => {
                    bins.fill(0);
                    bins[tile] = 131072;
                }
                16 => bins.copy_from_slice(&[0, 1, 31, 32, 33, 1023, 2049, 127903]),
                17 => bins.copy_from_slice(&[991, 992, 993, 2015, 2016, 2017, 2048, 2049]),
                18 => bins.copy_from_slice(&[0, 1, 31, 32, 33, 63, 64, 65]),
                _ => unreachable!(),
            }
        }
    }
    if case == 13 && tiles != 0 {
        m[2] -= 3;
        m[26] -= 1;
    }
    m
}

fn check(mut expected: Vec<u32>, actual: &[u32], tiles: usize) {
    let mut groups = Vec::new();
    for start in (0..tiles).step_by(64) {
        let mut bins: [Vec<u32>; 8] = Default::default();
        for tile in start..tiles.min(start + 64) {
            let page = (tile as u32 * expected[CONSTANTS + 125]) << 15;
            let mut offset = 0;
            for (bin, jobs) in bins.iter_mut().enumerate() {
                let i = tile * 8 + bin;
                if i < expected[26] as usize {
                    expected[OFFSETS + i] = offset;
                }
                if i < expected[2] as usize {
                    let rays = expected[COUNTS + i];
                    for j in (0..rays).step_by(32) {
                        let ray = (page + offset + j) & 0x07ff_ffff;
                        jobs.push(ray | ((rays - j).min(32) << 27));
                    }
                    offset += rays;
                }
            }
        }
        groups.push(bins.into_iter().filter(|v| !v.is_empty()).peekable());
    }
    let mut next = expected[COUNTER] as usize;
    while groups.iter_mut().any(|g| g.peek().is_some()) {
        let mut possible = groups.iter_mut().filter_map(|g| {
            let job = *g.peek()?.first()?;
            (next >= expected[10] as usize || actual[JOBS + next] == job).then_some(g)
        });
        let group = possible
            .next()
            .unwrap_or_else(|| panic!("no group can emit job {next} ({:#x})", actual[JOBS + next]));
        assert!(possible.next().is_none(), "ambiguous fixture at job {next}");
        for job in group.next().unwrap() {
            if next < expected[10] as usize {
                expected[JOBS + next] = job;
            }
            next += 1;
        }
    }
    expected[COUNTER] = next as u32;
    if let Some(i) = expected.iter().zip(actual).position(|(a, b)| a != b) {
        panic!(
            "word {i}: expected {:#x}, got {:#x}",
            expected[i], actual[i]
        );
    }
}

fn diff_count(a: &[u32], b: &[u32]) -> (usize, Option<(usize, u32, u32)>) {
    let mut n = 0usize;
    let mut first = None;
    for (i, (&x, &y)) in a.iter().zip(b).enumerate() {
        if x != y {
            if first.is_none() {
                first = Some((i, x, y));
            }
            n += 1;
        }
    }
    (n, first)
}

fn run_one(
    runner: &Runner,
    pipe: VkPipeline,
    push: &[u32; 64],
    groups: [u32; 3],
    mapped: *mut u32,
    input: &[u32],
) -> Vec<u32> {
    unsafe {
        mapped.copy_from_nonoverlapping(input.as_ptr(), input.len());
    }
    runner.dispatch_title(pipe, push, groups).unwrap();
    let mut out = vec![0u32; input.len()];
    unsafe {
        mapped.copy_to_nonoverlapping(out.as_mut_ptr(), out.len());
    }
    out
}

fn exercise_consumer(
    base: u32,
    dense: bool,
    mut dispatch: impl FnMut(bool, &[u32; 64], u32, &mut [u32]),
) {
    let ptr = |i: usize| base + 4 * i as u32;
    let typed = |at, len| encode_typed_buffer_vsharp(ptr(at).into(), len as u32, 4, 42, 0x1688);
    let mut buffer = fixture(base, CONSUMER_TILES, 14);
    buffer.resize(CONSUMER_BYTES / 4, SENTINEL);
    buffer[CONSTANTS + 18] = 16;
    let mut coords: [Vec<u32>; CONSUMER_TILES * 8] = std::array::from_fn(|_| Vec::new());
    for tile in 0..CONSUMER_TILES {
        let x = tile % 3 * 256 + 5;
        let y = tile / 3 * 256 + 9;
        buffer[CONSUMER_PROBES + 3 * tile] = (x | (y << 13)) as u32;
        buffer[CONSUMER_PROBES + 3 * tile + 1] = 1.0f32.to_bits();
        for ray in 0..128 {
            let bin = if dense {
                match ray {
                    0..=64 => 1,
                    65..=95 => 3,
                    96..=126 => 6,
                    _ => 7,
                }
            } else if ray % 16 == tile {
                ray / 16
            } else {
                buffer[CONSUMER_CLASSES + tile * 128 + ray] = u32::MAX;
                continue;
            };
            buffer[CONSUMER_CLASSES + tile * 128 + ray] = (bin as u32) << 26;
            coords[tile * 8 + bin].push((tile | ray << 16) as u32);
        }
    }
    for (i, bin) in coords.iter().enumerate() {
        buffer[COUNTS + i] = bin.len() as u32;
    }
    let mut push = [0; 64];
    push[5] = base;
    let input = buffer.clone();
    dispatch(false, &push, 1, &mut buffer);
    check(input, &buffer, CONSUMER_TILES);

    buffer[COUNTS..COUNTS + CONSUMER_TILES * 8].fill(0);
    buffer[CONSUMER_TABLE..CONSUMER_TABLE + 4].copy_from_slice(&typed(OFFSETS, CONSUMER_TILES * 8));
    buffer[CONSUMER_TABLE + 16..CONSUMER_TABLE + 20].copy_from_slice(&[
        ptr(CONSUMER_PROBES),
        12 << 16,
        CONSUMER_TILES as u32,
        0x1101_4fac,
    ]);
    buffer[CONSUMER_TABLE + 24..CONSUMER_TABLE + 28]
        .copy_from_slice(&typed(CONSUMER_COORDS, CONSUMER_TILES * CONSUMER_PAGE));
    buffer[CONSUMER_TABLE + 32..CONSUMER_TABLE + 36]
        .copy_from_slice(&typed(COUNTS, CONSUMER_TILES * 8));
    buffer[CONSUMER_TABLE + 48..CONSUMER_TABLE + 52].copy_from_slice(&[
        ptr(CONSTANTS),
        16 << 16,
        34,
        0x0002_403c,
    ]);
    buffer[CONSUMER_AUX + 56..CONSUMER_AUX + 60]
        .copy_from_slice(&typed(CONSUMER_CLASSES, CONSUMER_TILES * 128));
    push[4] = ptr(CONSUMER_AUX);
    push[5] = ptr(CONSUMER_TABLE);
    let mut expected = buffer.clone();
    dispatch(true, &push, (CONSUMER_TILES * 4) as u32, &mut buffer);

    for (i, mut bin) in coords.into_iter().enumerate() {
        let start = CONSUMER_COORDS + (i / 8) * CONSUMER_PAGE + expected[OFFSETS + i] as usize;
        expected[COUNTS + i] = bin.len() as u32;
        for j in start..start + bin.len() {
            let at = bin.iter().position(|v| *v == buffer[j]).unwrap_or_else(|| {
                panic!(
                    "unexpected packed coordinate {:#x} at word {j} in bin {i}",
                    buffer[j]
                )
            });
            expected[j] = bin.swap_remove(at);
        }
    }
    if let Some(i) = expected.iter().zip(&buffer).position(|(a, b)| a != b) {
        panic!(
            "consumer at word {i}: expected {:#x}, got {:#x}",
            expected[i], buffer[i]
        );
    }
    println!(
        "  consumer dense={dense}: {} ordered jobs, all coordinates and counts exact",
        buffer[COUNTER]
    );
}

fn median(vals: &mut [f64]) -> f64 {
    vals.sort_by(|a, b| a.total_cmp(b));
    let n = vals.len();
    if n % 2 == 1 {
        vals[n / 2]
    } else {
        0.5 * (vals[n / 2 - 1] + vals[n / 2])
    }
}

fn p95(vals: &mut [f64]) -> f64 {
    vals.sort_by(|a, b| a.total_cmp(b));
    let idx = (((vals.len() as f64) - 1.0) * 0.95).round() as usize;
    vals[idx.min(vals.len() - 1)]
}

fn time_one(
    runner: &Runner,
    pipe: VkPipeline,
    push: &[u32; 64],
    mapped: *mut u32,
    input: &[u32],
) -> f64 {
    unsafe {
        mapped.copy_from_nonoverlapping(input.as_ptr(), input.len());
    }
    runner.time_title(pipe, push, [1, 1, 1], 0, 1).unwrap()[0] * 1e-3 // us
}

fn verify_matcher(code: &[u8], opts: &ShaderOptions) {
    use morfin_shader::{Addresses, Descriptors, ResourceType, RootType, Wave64};
    assert!(matcher::matches(code, opts));
    let mutations: &[(&str, fn(&mut ShaderOptions))] = &[
        ("native buffers", |o| o.target.gfx11_native_buffers = false),
        ("descriptors", |o| {
            o.target.descriptors = Descriptors::Indexed
        }),
        ("addresses", |o| o.target.addresses = Addresses::Rebased),
        ("wave implementation", |o| o.target.wave64 = Wave64::Paired),
        ("wave width", |o| o.wave64 = false),
        ("workgroup", |o| o.workgroup_size[0] = 32),
        ("VGPRs", |o| o.vgprs += 1),
        ("float mode", |o| o.float_mode ^= 1),
        ("resource register", |o| o.compute_rsrc2 ^= 1),
        ("SGPR count", |o| o.user_sgpr_count += 1),
        ("SGPR base", |o| o.user_sgpr_base += 1),
        ("LDS", |o| o.lds_bytes = 4),
        ("scratch", |o| o.scratch_bytes = 4),
        ("vertex extents", |o| o.vertex_buffer_extents.0 = true),
        ("missing CBV", |o| o.table_cbvs = vec![].into()),
    ];
    for (label, mutate) in mutations {
        let mut changed = opts.clone();
        mutate(&mut changed);
        assert!(!matcher::matches(code, &changed), "accepted {label}");
    }
    for field in 0..8 {
        let mut changed = opts.clone();
        let mut grid = opts.table_cbvs.0[0];
        match field {
            0 => grid.kind = ResourceType::Srv,
            1 => grid.root = RootType::Descriptor,
            2 => grid.table_offset_dwords += 1,
            3 => grid.lower_bound += 1,
            4 => grid.stride += 1,
            5 => grid.dwords += 1,
            6 => grid.user_data += 1,
            7 => grid.slot += 1,
            _ => unreachable!(),
        }
        changed.table_cbvs = vec![grid].into();
        assert!(
            !matcher::matches(code, &changed),
            "accepted CBV field {field}"
        );
    }
    let mut changed = code.to_vec();
    changed[0] ^= 1;
    assert!(!matcher::matches(&changed, opts));
    assert!(!matcher::matches(&code[..code.len() - 1], opts));
    println!(
        "matcher: real program accepted; 23 ABI/target mutations, changed code and length rejected"
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1);
    let mut title_dir_str: Option<String> = None;
    let mut parity_only = false;
    let mut candidate_first = false;
    let mut expect_selected = false;
    let mut fallback = None;
    for arg in args {
        match arg.as_str() {
            "--parity-only" => parity_only = true,
            "--candidate-first" => candidate_first = true,
            "--expect-selected" => expect_selected = true,
            "--fallback-off" => fallback = Some("fast shaders off"),
            "--fallback-software-buffers" => fallback = Some("native buffers unavailable"),
            _ if title_dir_str.is_none() => title_dir_str = Some(arg),
            _ => {
                return Err(format!(
                    "unexpected argument: {arg} (usage: ray_bin_offsets TITLE_DIR [--parity-only] [--candidate-first] [--expect-selected])"
                )
                .into());
            }
        }
    }
    let title_dir_str = title_dir_str.ok_or(
        "usage: ray_bin_offsets TITLE_DIR [--parity-only] [--candidate-first] [--expect-selected]",
    )?;
    let title_dir = Path::new(&title_dir_str);

    let db = shipped::Shipped::open(title_dir)?;
    let e = db.compute(473)?;
    let code_sha = sha256_hex(e.code);
    println!("compute:473 code_bytes={} sha256={code_sha}", e.code.len());

    let rows = SHIPPED_ROOTS
        .strip_prefix(b"PVROOT01")
        .ok_or("native-roots magic")?;
    let source = e.source();
    let root = rows
        .as_chunks::<37>()
        .0
        .iter()
        .find(|r| r[..32] == source)
        .ok_or("compute:473 root flags missing")?;
    let flags = (root[32] != 0).then(|| u32::from_le_bytes(root[33..37].try_into().unwrap()));
    let prog = fspx_compute_slices(e.packet, e.hash, e.code, e.meta, flags)?;
    let patched = prog.patched_code();
    let base_opts = ShaderOptions::from_native(&prog);
    println!(
        "compute:473 root_flags={flags:?} patched_len={} patched_sha256={} wave64={} vgprs={} float_mode={:#x} rsrc2={:#x} user_sgprs={} lds={} workgroup={:?} table_cbvs={:?}",
        patched.len(),
        sha256_hex(&patched),
        prog.wave64,
        prog.vgprs,
        prog.float_mode,
        base_opts.compute_rsrc2,
        base_opts.user_sgpr_count,
        base_opts.lds_bytes,
        base_opts.workgroup_size,
        table_cbv_resources(&prog.used)
    );

    let ctx = VkContext::global()?;
    let mut target = ctx.host().shader_target().ok_or("no host target")?;
    println!(
        "Device: {} | target={target:?} | ts_period={}ns",
        ctx.device_name, ctx.timestamp_period_ns
    );
    assert!(
        target.gfx == HostGfx::Gfx11 && target.gfx11_native_buffers && target.native_lanes(),
        "requires GFX11 raw native buffers and native wave64"
    );
    match fallback {
        Some("fast shaders off") => target.fast_shaders = false,
        Some("native buffers unavailable") => target.gfx11_native_buffers = false,
        None => {}
        _ => unreachable!(),
    }
    precompile::translate_for(target);

    let opts = ShaderOptions {
        target,
        table_cbvs: table_cbv_resources(&prog.used).into(),
        ..ShaderOptions::from_native(&prog)
    };
    if fallback.is_none() {
        verify_matcher(&patched, &opts);
    }
    assert_eq!(morfin_shader::spirv::program_id(&patched), 0xdfd3007e);
    let mut sibling_indices = Vec::new();
    for index in 0..db.compute_count() {
        let entry = db.compute(index)?;
        if morfin_shader::spirv::program_id(entry.code) == 0x0a129c54 {
            assert!(!matcher::matches(entry.code, &opts));
            sibling_indices.push(index);
        }
    }
    assert!(
        !sibling_indices.is_empty(),
        "same-name sibling missing from catalogue"
    );
    println!("sibling 0a129c54 rejected at compute indices {sibling_indices:?}");
    let control = translate_gfx10_to_spirv(&patched, &opts)?.words;

    let bytes = include_bytes!(concat!(
        env!("OUT_DIR"),
        "/ray_bin_offsets.identity.native.spv"
    ));
    let candidate: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    let mut selected = Vec::new();
    let skipped =
        precompile::translation_requests_asked(title_dir, &[], &[473], |named, _, tr| {
            println!(
                "Production request 473: {} program={:?}",
                named.what, named.native
            );
            selected = tr().1;
        })?;
    assert!(
        skipped.is_empty() && !selected.is_empty(),
        "473 export failed: {skipped:?}"
    );

    assert_eq!(
        selected,
        if expect_selected && fallback.is_none() {
            candidate.clone()
        } else {
            control.clone()
        },
        "unexpected production selection"
    );
    println!("production_selected_candidate={}", selected == candidate);

    let skipped_siblings = precompile::translation_requests_asked(
        title_dir,
        &[],
        &sibling_indices,
        |named, _, tr| {
            assert_ne!(tr().1, candidate, "sibling selected S27 module");
            println!("sibling fallback: {}", named.what);
        },
    )?;
    assert!(skipped_siblings.is_empty(), "{skipped_siblings:?}");
    if let Some(label) = fallback {
        assert_ne!(selected, candidate);
        println!("production fallback verified against direct translation: {label}");
        return Ok(());
    }

    let mut consumer_spv = Vec::new();
    let skipped_c =
        precompile::translation_requests_asked(title_dir, &[], &[502], |named, _, tr| {
            println!(
                "Production request 502: {} program={:?}",
                named.what, named.native
            );
            consumer_spv = tr().1;
        })?;
    assert!(
        skipped_c.is_empty() && !consumer_spv.is_empty(),
        "502 export failed: {skipped_c:?}"
    );

    let ctrl_bytes = words_to_bytes(&control);
    let cand_bytes = words_to_bytes(&candidate);
    let ctrl_sha = sha256_hex(&ctrl_bytes);
    let cand_sha = sha256_hex(&cand_bytes);
    println!(
        "control  (direct GFX11 translator): {} words, sha256={ctrl_sha}",
        control.len()
    );
    println!(
        "candidate (shared native module)  : {} words, sha256={cand_sha}",
        candidate.len()
    );
    assert_ne!(control, candidate, "ERROR: candidate equals control (A/A)!");

    let runner = Runner::new(ctx)?;
    runner
        .declare((4 << 20, 1 << 37))
        .expect("patched RADV identity addresses");
    let base: u32 = 0x2000_0000;
    runner.place(&[(u64::from(base), vec![0; CONSUMER_BYTES])])?;
    let mapped = base as *mut u32;
    let mut push = [0u32; 64];
    push[5] = base;

    println!(
        "creation_order={}",
        if candidate_first {
            "candidate-first"
        } else {
            "translator-first"
        }
    );
    let (pipe_a, pipe_b) = if candidate_first {
        let b = runner.pipeline_for_target(&candidate, true, &target)?;
        (runner.pipeline_for_target(&control, true, &target)?, b)
    } else {
        let a = runner.pipeline_for_target(&control, true, &target)?;
        (a, runner.pipeline_for_target(&candidate, true, &target)?)
    };
    let pipe_consumer = runner.pipeline_for_target(&consumer_spv, false, &target)?;

    // 1) All three 8/7/9 typed descriptor checks from #2535 comments 7707342337 / 7709294987 / 7709825676
    println!("\n=== 1. Typed descriptor 8/7/9 checks (full 128 KiB arena) ===");
    let mut saved_879: Vec<(u32, Vec<u32>, Vec<u32>)> = Vec::new();
    for (word, want_cnt) in [
        (0x1101_4204u32, 8u32),
        (0x1101_4200u32, 7u32),
        (0x3101_4204u32, 9u32),
    ] {
        let mut input = fixture(base, 1, 0);
        input[2] = 4;
        input[3] = word;
        input[COUNTS + 1] = 1;
        input[COUNTS + 4] = 1;
        let out_a = run_one(&runner, pipe_a, &push, [1, 1, 1], mapped, &input);
        let out_b = run_one(&runner, pipe_b, &push, [1, 1, 1], mapped, &input);
        let (diffs, first) = diff_count(&out_a, &out_b);
        println!(
            "  w3={word:#010x}: counter A={}/B={} (want {want_cnt}), offsets[5]={}/{}, jobs[7]={:#x}/{:#x}, jobs[8]={:#x}/{:#x}, diffs={diffs} {first:?}",
            out_a[COUNTER],
            out_b[COUNTER],
            out_a[OFFSETS + 5],
            out_b[OFFSETS + 5],
            out_a[JOBS + 7],
            out_b[JOBS + 7],
            out_a[JOBS + 8],
            out_b[JOBS + 8],
        );
        assert_eq!(out_a[COUNTER], want_cnt, "translator counter mismatch");
        assert_eq!(out_b[COUNTER], want_cnt, "candidate counter mismatch");
        assert_eq!(diffs, 0, "8/7/9 arena mismatch for {word:#010x}");
        saved_879.push((word, out_a, out_b));
    }
    // Negative controls on comparator + 8/7/9 sensitivity (includes descriptor word input[3])
    let (d_zero, _) = diff_count(&saved_879[0].1, &saved_879[1].1);
    let (d_mode3, _) = diff_count(&saved_879[0].1, &saved_879[2].1);
    let mut perturbed = saved_879[0].2.clone();
    perturbed[JOBS + 7] ^= 1;
    let (d_flip, _) = diff_count(&saved_879[0].1, &perturbed);
    println!(
        "  negative controls: mode1_X vs mode1_zero={d_zero} dwords (8 output + 1 desc), mode1_X vs mode3_X={d_mode3} dwords (5 output + 1 desc), 1-bit flip={d_flip} dwords"
    );
    assert_eq!(d_zero, 9);
    assert_eq!(d_mode3, 6);
    assert_eq!(d_flip, 1);

    // 2) Extended typed descriptor matrix: component mapping, ADD_TID_ENABLE, OOB modes, alignment, formats
    println!("\n=== 2. Extended typed descriptor matrix ===");
    let mut ext_cases: Vec<(&str, usize, Vec<u32>)> = Vec::new();
    let ptr = |i: usize| base + 4 * i as u32;
    let mk_counts_case = |tiles: usize, w0: u32, stride: u32, num_rec: u32, w3: u32| -> Vec<u32> {
        let mut m = fixture(base, tiles, 13);
        m[0] = w0;
        m[1] = (stride & 0x3fff) << 16;
        m[2] = num_rec;
        m[3] = w3;
        // Put small nonzero values across COUNTS so all formats/lanes exercise distinct data
        for i in 0..512 {
            m[COUNTS + i] = match i % 8 {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 3,
                4 => 5,
                5 => 0x0002_0001,
                6 => 0x0102_0003,
                _ => 33,
            };
        }
        m
    };

    // Component selectors on R32_UINT (fmt=20, 1-ch) with partial bounds (d.z=4) so both IB and OOB lanes run
    for (name, sel) in [
        ("r32u_sel0_zero", 0u32),
        ("r32u_sel1_const1_ib_oob", 1),
        ("r32u_sel4_x", 4),
        ("r32u_sel5_missing_y", 5),
        ("r32u_sel6_missing_z", 6),
        ("r32u_sel7_fillW_ib_oob", 7),
    ] {
        ext_cases.push((
            name,
            2,
            mk_counts_case(
                2,
                ptr(COUNTS),
                4,
                4,
                (1 << 28) | (1 << 24) | (20 << 12) | 0x200 | sel,
            ),
        ));
    }
    // ADD_TID_ENABLE (bit 23 = 1) across 1, 6, 33, 64 tiles
    for (name, tiles, rec) in [
        ("add_tid_1tile", 1usize, 64u32),
        ("add_tid_6tiles", 6, 64),
        ("add_tid_33tiles_oob_cut", 33, 200),
        ("add_tid_64tiles", 64, 512),
    ] {
        ext_cases.push((
            name,
            tiles,
            mk_counts_case(
                tiles,
                ptr(COUNTS),
                4,
                rec,
                (1 << 28) | (1 << 24) | (1 << 23) | (20 << 12) | 0x204,
            ),
        ));
    }
    // OOB modes 0, 1, 2, 3 edge cases
    ext_cases.push((
        "mode0_stride2_lt_4_disabled",
        2,
        mk_counts_case(2, ptr(COUNTS), 2, 16, (1 << 24) | (20 << 12) | 0x204),
    ));
    ext_cases.push((
        "mode0_stride4_enabled",
        2,
        mk_counts_case(2, ptr(COUNTS), 4, 5, (1 << 24) | (20 << 12) | 0x204),
    ));
    ext_cases.push((
        "mode1_rec0_disabled",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS),
            4,
            0,
            (1 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "mode2_rec0_disabled",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS),
            4,
            0,
            (2 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "mode2_rec1_unindexed",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS),
            4,
            1,
            (2 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "mode3_rec3_lt_4_disabled",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS),
            4,
            3,
            (3 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "mode3_rec4_unindexed",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS),
            4,
            4,
            (3 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    // Alignment, base bias, stride 0
    ext_cases.push((
        "align_base_plus4_ok",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS) + 4,
            4,
            10,
            (1 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "align_base_plus2_misaligned_4b",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS) + 2,
            4,
            10,
            (1 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "align_stride2_misaligned_4b",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS),
            2,
            10,
            (1 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "stride0_repeat",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS) + 4,
            0,
            10,
            (1 << 28) | (1 << 24) | (20 << 12) | 0x204,
        ),
    ));
    // Invalid formats (0, 78, 127) with sel=1, 4, 7
    for (name, fmt, sel) in [
        ("fmt0_sel4", 0u32, 4u32),
        ("fmt0_sel1", 0, 1),
        ("fmt0_sel7", 0, 7),
        ("fmt78_sel4", 78, 4),
        ("fmt127_sel7", 127, 7),
    ] {
        ext_cases.push((
            name,
            2,
            mk_counts_case(
                2,
                ptr(COUNTS),
                4,
                16,
                (1 << 28) | (1 << 24) | (fmt << 12) | 0x200 | sel,
            ),
        ));
    }
    // Valid multi-size / multi-channel / GFX10-only formats
    ext_cases.push((
        "fmt5_r8u_stride1",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS),
            1,
            12,
            (1 << 28) | (1 << 24) | (5 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "fmt5_r8u_base_plus1",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS) + 1,
            1,
            12,
            (1 << 28) | (1 << 24) | (5 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "fmt11_r16u_stride2",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS),
            2,
            12,
            (1 << 28) | (1 << 24) | (11 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "fmt11_r16u_base_plus2",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS) + 2,
            2,
            12,
            (1 << 28) | (1 << 24) | (11 << 12) | 0x204,
        ),
    ));
    ext_cases.push((
        "fmt11_r16u_base_plus1_misaligned",
        2,
        mk_counts_case(
            2,
            ptr(COUNTS) + 1,
            2,
            12,
            (1 << 28) | (1 << 24) | (11 << 12) | 0x204,
        ),
    ));
    for (name, sel) in [
        ("fmt27_r16g16u_sel4_x", 4u32),
        ("fmt27_r16g16u_sel5_y", 5),
        ("fmt27_r16g16u_sel6_missing_z", 6),
        ("fmt27_r16g16u_sel7_fillW", 7),
    ] {
        ext_cases.push((
            name,
            2,
            mk_counts_case(
                2,
                ptr(COUNTS),
                4,
                10,
                (1 << 28) | (1 << 24) | (27 << 12) | 0x200 | sel,
            ),
        ));
    }
    // GFX10-only integer formats (34 = 11_11_10_UINT 3-ch, 41 = 10_11_11_UINT 3-ch) + 48 (2_10_10_10_UINT 4-ch) + 62 (R32G32_UINT 2-ch)
    for (name, fmt, sel) in [
        ("fmt34_gfx10only_3ch_sel4_x", 34u32, 4u32),
        ("fmt34_gfx10only_3ch_sel6_z", 34, 6),
        ("fmt34_gfx10only_3ch_sel7_fillW", 34, 7),
        ("fmt41_gfx10only_3ch_sel5_y", 41, 5),
        ("fmt41_gfx10only_3ch_sel7_fillW", 41, 7),
        ("fmt48_2_10_10_10u_4ch_sel7_w", 48, 7),
        ("fmt62_r32g32u_sel5_y", 62, 5),
        ("fmt62_r32g32u_sel7_fillW", 62, 7),
    ] {
        let mut m = mk_counts_case(
            2,
            ptr(COUNTS),
            if fmt == 62 { 8 } else { 4 },
            10,
            (1 << 28) | (1 << 24) | (fmt << 12) | 0x200 | sel,
        );
        if matches!(fmt, 34 | 41 | 48) {
            for i in 0..64 {
                m[COUNTS + i] = if i % 2 == 0 { 0x0040_0801 } else { 0x0080_1002 };
            }
        }
        ext_cases.push((name, 2, m));
    }

    let mut ext_passed = 0usize;
    for (name, tiles, input) in &ext_cases {
        let groups = [(*tiles as u32) / 64 + 1, 1, 1];
        let out_a = run_one(&runner, pipe_a, &push, groups, mapped, input);
        let out_b = run_one(&runner, pipe_b, &push, groups, mapped, input);
        let (diffs, first) = diff_count(&out_a, &out_b);
        if diffs != 0 {
            panic!(
                "EXT FAIL {name}: diffs={diffs}, first={first:?}, counter A={}/B={}",
                out_a[COUNTER], out_b[COUNTER]
            );
        }
        ext_passed += 1;
    }
    println!(
        "  extended typed descriptor matrix: {ext_passed}/{} exact (0 differing dwords)",
        ext_cases.len()
    );

    // 3) All 312 regular fixtures (22 tile counts * 14 cases + 4 dense 3x2 shapes)
    println!("\n=== 3. Regular 312 fixtures (model + direct A vs B for single-group) ===");
    let boundaries = TILE_COUNTS
        .into_iter()
        .flat_map(|n| (0..14).map(move |case| (n, case)));
    let dense = (14..18).map(|case| (6, case));
    let mut total_312 = 0usize;
    let mut direct_single_group = 0usize;
    for (n, case) in boundaries.chain(dense) {
        let input = fixture(base, n, case);
        let groups = [n as u32 / 64 + 1, 1, 1];
        let out_a = run_one(&runner, pipe_a, &push, groups, mapped, &input);
        let out_b = run_one(&runner, pipe_b, &push, groups, mapped, &input);
        check(input.clone(), &out_a, n);
        check(input, &out_b, n);
        if n <= 64 {
            let (diffs, first) = diff_count(&out_a, &out_b);
            assert_eq!(
                diffs, 0,
                "single-group A vs B mismatch tiles={n} case={case}: {first:?}"
            );
            direct_single_group += 1;
        }
        total_312 += 1;
    }
    println!(
        "  regular fixtures: {total_312}/312 passed model on both arms ({direct_single_group} single-group direct A==B exact)"
    );

    // 4) Both consumer chains on BOTH control and candidate
    println!("\n=== 4. Consumer chains (60c14790 GenerateRayBins, sparse + dense) ===");
    for (label, pipe) in [("translator", pipe_a), ("candidate", pipe_b)] {
        println!("  arm={label}:");
        for dense_mode in [false, true] {
            exercise_consumer(base, dense_mode, |next, args, x, data| {
                let active = if next { pipe_consumer } else { pipe };
                unsafe {
                    mapped.copy_from_nonoverlapping(data.as_ptr(), data.len());
                }
                runner.dispatch_title(active, args, [x, 1, 1]).unwrap();
                unsafe {
                    mapped.copy_to_nonoverlapping(data.as_mut_ptr(), data.len());
                }
            });
        }
    }

    if parity_only {
        println!("\n(--parity-only: skipping Section 5 GPU timing)");
        runner.destroy(pipe_a);
        runner.destroy(pipe_b);
        runner.destroy(pipe_consumer);
        return Ok(());
    }

    // 5) Paired interleaved ABBA / BAAB + A/A GPU timing on GFX11
    println!(
        "\n=== 5. Paired interleaved ABBA/BAAB + A/A GPU timing (single dispatch, fresh reset) ==="
    );
    let shapes = [
        ("dense_uniform_16384", 14usize),
        ("dense_diag_131072", 15usize),
        ("dense_skewed_127903", 16usize),
        ("dense_moderate_2049", 17usize),
        ("light_3x2_sparse", 18usize),
    ];
    let blocks_per_order = 32usize;
    let mut total_dense_wins = 0usize;
    let mut total_dense_pairs = 0usize;
    let mut max_abs_aa_pct = 0.0f64;

    for (shape_name, case) in shapes {
        let input = fixture(base, 6, case);
        // Warm up both pipelines
        for _ in 0..8 {
            let _ = time_one(&runner, pipe_a, &push, mapped, &input);
            let _ = time_one(&runner, pipe_b, &push, mapped, &input);
        }
        for start in 0..2 {
            let orders: [(&str, [bool; 4]); 3] = if start == 0 {
                [
                    ("ABBA", [false, true, true, false]),
                    ("BAAB", [true, false, false, true]),
                    ("AAAA", [false, false, false, false]),
                ]
            } else {
                [
                    ("BAAB", [true, false, false, true]),
                    ("ABBA", [false, true, true, false]),
                    ("AAAA", [false, false, false, false]),
                ]
            };
            for (ord_name, seq) in orders {
                let mut a_meds = Vec::with_capacity(blocks_per_order);
                let mut b_meds = Vec::with_capacity(blocks_per_order);
                let mut wins = 0usize;
                for block in 0..blocks_per_order {
                    let mut t = [0.0f64; 4];
                    for (k, &is_b) in seq.iter().enumerate() {
                        let p = if is_b { pipe_b } else { pipe_a };
                        t[k] = time_one(&runner, p, &push, mapped, &input);
                    }
                    println!(
                        "sample,{shape_name},{start},{ord_name},{block},{:.6},{:.6},{:.6},{:.6}",
                        t[0], t[1], t[2], t[3]
                    );
                    if ord_name == "AAAA" {
                        let first_pair = 0.5 * (t[0] + t[3]);
                        let mid_pair = 0.5 * (t[1] + t[2]);
                        a_meds.push(first_pair);
                        b_meds.push(mid_pair);
                    } else if ord_name == "ABBA" {
                        let ta = 0.5 * (t[0] + t[3]);
                        let tb = 0.5 * (t[1] + t[2]);
                        a_meds.push(ta);
                        b_meds.push(tb);
                        if tb < ta {
                            wins += 1;
                        }
                    } else {
                        let tb = 0.5 * (t[0] + t[3]);
                        let ta = 0.5 * (t[1] + t[2]);
                        a_meds.push(ta);
                        b_meds.push(tb);
                        if tb < ta {
                            wins += 1;
                        }
                    }
                }
                let ma = median(&mut a_meds.clone());
                let mb = median(&mut b_meds.clone());
                let pa95 = p95(&mut a_meds.clone());
                let pb95 = p95(&mut b_meds.clone());
                let pct = (mb / ma - 1.0) * 100.0;
                if ord_name == "AAAA" {
                    max_abs_aa_pct = max_abs_aa_pct.max(pct.abs());
                    println!(
                        "  {shape_name:<20} start={start} AAAA: outer={ma:7.3}us inner={mb:7.3}us delta={pct:+6.2}%"
                    );
                } else {
                    if case < 18 {
                        total_dense_wins += wins;
                        total_dense_pairs += blocks_per_order;
                    }
                    println!(
                        "  {shape_name:<20} start={start} {ord_name}: A={ma:7.3}us (p95={pa95:7.3}) B={mb:7.3}us (p95={pb95:7.3}) delta={pct:+6.2}% wins={wins}/{blocks_per_order}"
                    );
                }
            }
        }
    }
    println!(
        "\nSUMMARY: dense_wins={total_dense_wins}/{total_dense_pairs}, max_abs_AA_median={max_abs_aa_pct:.2}%"
    );

    runner.destroy(pipe_a);
    runner.destroy(pipe_b);
    runner.destroy(pipe_consumer);
    Ok(())
}
