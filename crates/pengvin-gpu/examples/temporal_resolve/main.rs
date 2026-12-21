//! RDNA 3/4 replay of screen probe temporal resolve (S22).
//! Run on patched RADV with a local copy of the title.
//! `cargo run --release -p pengvin-gpu --example temporal_resolve -- GAME_DIR`
//! Add `--random 2048` for the larger sweep, `--mip 1` for nonzero
//! input mip levels, or `--time` for isolated synthetic timings.
//! `--random 4096 --edges` biases the sweep toward rejection and packing boundaries.
//! By default the reference uses fast shaders off. For independent exports,
//! supply `--stock-module` from a translator checkout with the same GI correction.
//! Timing also requires `--expected-module` from the production
//! candidate export. Both are checked against the production callback and
//! the normal build's raw-descriptor FTZ module before dispatch.
//! Repeat timings with --candidate-first to reverse pipeline creation order.

mod fixtures;
mod images;
mod probes;

use fixtures::{Case, PASS, SCENE};
use images::{Out, inputs, outputs};
use pengvin_gpu::{
    d3d12x::precompile,
    vk::{VkContext, ffi::VkPipeline, harness::Runner},
};
use pengvin_shader::{HostGfx, Target};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const BASE: u64 = 0x2000_0000;
const CANDIDATE: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/temporal_resolve.identity.ftz.spv"
));
const CANDIDATE_GFX11: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/temporal_resolve_gfx11.identity.ftz.spv"
));

fn module(bytes: &[u8]) -> Vec<u32> {
    let (words, extra) = bytes.as_chunks::<4>();
    assert!(extra.is_empty());
    words.iter().copied().map(u32::from_le_bytes).collect()
}

#[derive(Default)]
struct Modules {
    stock: Option<PathBuf>,
    expected: Option<PathBuf>,
    candidate: Option<PathBuf>,
}

fn programs(game: &Path, target: Target, timing: bool, modules: &Modules) -> [Vec<u32>; 2] {
    assert!(
        (target.gfx == HostGfx::Gfx12
            || (target.gfx == HostGfx::Gfx11 && target.gfx11_native_buffers))
            && target.native_lanes()
            && target.f2i_sat
            && target.declares_f32_flush(),
        "requires a qualified raw-descriptor target with native buffers, conversions and FP32 flush"
    );
    // Exercise the production fallback on this device when no independent
    // stock export was supplied. Timing still requires both exports.
    precompile::translate_for(Target {
        fast_shaders: target.fast_shaders && (timing || modules.stock.is_some()),
        ..target
    });
    let mut reference = Vec::new();
    let skipped =
        precompile::translation_requests_asked(game, &[], &[523], |named, _, translate| {
            let (size, wave64, hash) = named.native.unwrap();
            assert_eq!((size, wave64), (7552, false));
            assert_eq!(
                blake3::Hash::from_bytes(hash).to_hex().as_str(),
                "bc0365110da83ec361d7b1c52dc57730b9129755bf95a36ef67ca44517374a7b",
                "unexpected pipeline program"
            );
            reference = translate().1;
        })
        .unwrap();
    assert!(!reference.is_empty(), "{skipped:?}");
    let built = module(if target.gfx == HostGfx::Gfx11 {
        CANDIDATE_GFX11
    } else {
        CANDIDATE
    });
    let selected = reference == built;
    println!("production callback selected candidate: {selected}");
    if let Some(path) = &modules.stock {
        let stock = module(&std::fs::read(path).unwrap());
        if !selected {
            assert_eq!(reference, stock, "production stock module changed");
        }
        reference = stock;
    } else {
        assert!(
            !selected,
            "provide --stock-module from the independent control checkout"
        );
    }
    if let Some(path) = &modules.expected {
        assert_eq!(
            built,
            module(&std::fs::read(path).unwrap()),
            "candidate differs from its production export"
        );
    }
    if timing {
        assert!(selected, "timing requires actual registry selection");
        assert!(modules.stock.is_some(), "timing requires --stock-module");
        assert!(
            modules.expected.is_some(),
            "timing requires --expected-module"
        );
    }
    let candidate = if let Some(path) = &modules.candidate {
        assert!(
            !timing,
            "module overrides are only for parity and mutation controls"
        );
        module(&std::fs::read(path).unwrap())
    } else {
        built
    };
    assert!(reference != candidate, "translator required for comparison");
    [reference, candidate]
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let root = args
        .next()
        .expect("GAME_DIR [--random N] [--edges] [--mip N] [--time] [--stock-module FILE] [--expected-module FILE] [--module FILE]");
    let mut count = 32;
    let mut mip = 0;
    let mut timing = false;
    let mut edges = false;
    let mut stock_mip_witness = false;
    let mut compare_mip_witness = false;
    let mut descriptor_witnesses = false;
    let mut candidate_first = false;
    let mut large = false;
    let mut fixture = None;
    let mut modules = Modules::default();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--random") => count = args.next().unwrap().to_str().unwrap().parse().unwrap(),
            Some("--mip") => mip = args.next().unwrap().to_str().unwrap().parse().unwrap(),
            Some("--time") => timing = true,
            Some("--edges") => edges = true,
            Some("--stock-mip-witness") => stock_mip_witness = true,
            Some("--mip-witness") => compare_mip_witness = true,
            Some("--descriptor-witnesses") => descriptor_witnesses = true,
            Some("--candidate-first") => candidate_first = true,
            Some("--large") => large = true,
            Some("--case") => fixture = Some(args.next().unwrap().into_string().unwrap()),
            Some("--stock-module") => modules.stock = Some(args.next().unwrap().into()),
            Some("--expected-module") => modules.expected = Some(args.next().unwrap().into()),
            Some("--module") => modules.candidate = Some(args.next().unwrap().into()),
            _ => panic!("unknown argument {arg:?}"),
        }
    }
    assert!(mip <= 3 && count <= 65536);
    assert!(
        !timing || (mip == 0 && !edges),
        "timings use the fixed mip zero inputs"
    );
    let ctx = VkContext::global().unwrap();
    let target = ctx.host().shader_target().unwrap();
    println!("{} {target:?}", ctx.device_name);
    let runner = Runner::new(ctx).unwrap();
    runner.declare((4 << 20, 1 << 37)).unwrap();
    runner.place(&[(BASE, vec![0; 65536])]).unwrap();
    let shaders = programs(Path::new(&root), target, timing, &modules);
    if stock_mip_witness {
        assert!(!timing && target.gfx == HostGfx::Gfx11);
        let words = &shaders[0];
        let bytes: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        println!("production stock SHA-256 {:x}", Sha256::digest(&bytes));
        let pipe = runner.pipeline_for_target(words, false, &target).unwrap();
        mip_witness(&runner, pipe, "stock");
        runner.destroy(pipe);
        return;
    }
    let mut pipelines = [0; 2];
    let order = if candidate_first { [1, 0] } else { [0, 1] };
    println!("pipeline creation order: {order:?}");
    for i in order {
        let name = ["translator", "candidate"][i];
        let words = &shaders[i];
        let bytes = words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<_>>();
        println!("{name} SHA-256 {:x}", Sha256::digest(&bytes));
        pipelines[i] = runner.pipeline_for_target(words, false, &target).unwrap();
    }
    if compare_mip_witness {
        assert!(
            !timing && target.gfx == HostGfx::Gfx11,
            "mip witness uses GFX11 descriptor fields"
        );
        let reference = mip_witness(&runner, pipelines[0], "stock");
        let candidate = mip_witness(&runner, pipelines[1], "candidate");
        for ((off, a), (other_off, b)) in reference.iter().zip(&candidate) {
            assert_eq!(off, other_off);
            assert!(a == b, "mip witness mismatch at output {off:x}");
        }
        for p in pipelines {
            runner.destroy(p);
        }
        println!("PASS both mip states match across every output and guard");
        return;
    }
    if descriptor_witnesses {
        assert!(!timing);
        probes::descriptors(&runner, pipelines);
        for p in pipelines {
            runner.destroy(p);
        }
        return;
    }
    let mut cases = if timing || large {
        fixtures::timed()
    } else {
        fixtures::cases(count, edges)
    };
    if let Some(name) = fixture {
        cases.retain(|case| case.name == name);
        assert!(!cases.is_empty(), "unknown fixture {name}");
    }
    let mut compared = 0usize;
    for (i, &case) in cases.iter().enumerate() {
        compared += compare(&runner, pipelines, case, i, mip, timing);
    }
    for p in pipelines {
        runner.destroy(p);
    }
    println!(
        "{} cases matched, {compared} bytes, input mip {mip}",
        cases.len()
    );
}

fn mip_witness(r: &Runner, pipe: VkPipeline, name: &str) -> Vec<(u32, Vec<u8>)> {
    let c = fixtures::mip_witness();
    let mut d = c.words();
    fixtures::unit_exposure(&mut d);
    let _inputs = inputs(r, c, &mut d, 0);
    let incident = images::incident_mips(r);
    let ctx = r.context();
    let desc = ctx.sampled_image_tsharp(
        incident.default_view,
        pengvin_gpu::vk::ffi::VK_IMAGE_LAYOUT_GENERAL,
    );
    assert_eq!(desc[3] >> 16 & 15, 4, "last mip must remain four");
    let loc = (PASS + 0x1e0) / 4;
    d[loc..loc + 8].copy_from_slice(&desc);
    let out = outputs(r, c, &mut d, true);
    let mut push = [0; 64];
    push[4] = BASE as u32 + SCENE as u32;
    push[5] = BASE as u32 + PASS as u32;
    let mut snapshots = Vec::new();
    let mut all_outputs = Vec::new();
    let mut prior: Option<Vec<u32>> = None;
    for base_mip in [1u32, 2] {
        d[loc + 3] = (desc[3] & !(15 << 12)) | (base_mip << 12);
        if let Some(before) = &prior {
            let changes: Vec<_> = d
                .iter()
                .zip(before)
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(i, _)| i)
                .collect();
            assert_eq!(changes, [loc + 3]);
            assert_eq!(d[loc + 3] ^ before[loc + 3], 3 << 12);
        }
        prior = Some(d.clone());
        // SAFETY: the runner maps this entire idle allocation at BASE.
        unsafe {
            std::ptr::copy_nonoverlapping(d.as_ptr(), BASE as *mut u32, d.len());
        }
        r.dispatch_title(pipe, &push, [1, 1, 1]).unwrap();
        let after = unsafe { std::slice::from_raw_parts(BASE as *const u32, d.len()) };
        assert_eq!(
            after,
            d.as_slice(),
            "descriptor or constant buffer modified"
        );
        for image in &out {
            let bytes = r.read_image(&image.img).unwrap();
            check_writes(c, image, &bytes, false);
            all_outputs.push((image.off, bytes.clone()));
            if image.off == 0x2c0 {
                println!(
                    "{name} base mip {base_mip}, output 0x2c0 first pixel {:02x?}",
                    &bytes[..4]
                );
                snapshots.push(bytes);
            }
        }
    }
    assert_eq!(snapshots.len(), 2);
    let changed = snapshots[0]
        .chunks_exact(4)
        .zip(snapshots[1].chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        changed, 32,
        "{name} must distinguish both base mips across the full group"
    );
    println!(
        "PASS {name} mip witness: {changed} output pixels changed; only base mip 1 -> 2; all borders intact"
    );
    all_outputs
}

fn compare(
    r: &Runner,
    pipelines: [VkPipeline; 2],
    c: Case,
    i: usize,
    mip: u32,
    timing: bool,
) -> usize {
    let mut d = c.words();
    let _inputs = inputs(r, c, &mut d, mip);
    let mut push = [0; 64];
    push[4] = BASE as u32 + SCENE as u32;
    push[5] = BASE as u32 + PASS as u32;
    // Dispatch a complete group past each padded edge in the correctness sweep.
    let extra = u32::from(!timing);
    let groups = [c.w.div_ceil(8) + extra, c.h.div_ceil(4) + extra, 1];
    let mut reference: Vec<Vec<u8>> = Vec::new();
    for (index, pipe) in pipelines.into_iter().enumerate() {
        let out = outputs(r, c, &mut d, !timing);
        // SAFETY: place mapped these bytes at BASE. Both dispatch and
        // readback are synchronous, and the inputs remain alive.
        assert!(std::mem::size_of_val(d.as_slice()) <= 65536);
        unsafe {
            std::ptr::copy_nonoverlapping(d.as_ptr(), BASE as *mut u32, d.len());
        }
        r.dispatch_title(pipe, &push, groups).unwrap();
        let after = unsafe { std::slice::from_raw_parts(BASE as *const u32, d.len()) };
        assert!(
            d == after,
            "case {i} modified a descriptor or constant buffer"
        );
        for (j, image) in out.iter().enumerate() {
            let bytes = r.read_image(&image.img).unwrap();
            check_writes(c, image, &bytes, timing);
            if index == 0 {
                reference.push(bytes);
                continue;
            }
            let expected = &reference[j];
            assert_eq!(expected.len(), bytes.len());
            if let Some(k) = bytes.iter().zip(expected).position(|(a, b)| a != b) {
                let pixel = k / image.bytes;
                let stride = image.img.desc.width as usize;
                let at = pixel * image.bytes;
                panic!(
                    "case {i} {} output {:x} ({},{}) expected {:02x?}, got {:02x?}",
                    c.name,
                    image.off,
                    pixel % stride,
                    pixel / stride,
                    &expected[at..][..image.bytes],
                    &bytes[at..][..image.bytes]
                );
            }
        }
        if timing && index == 1 {
            time(r, pipelines, &push, groups, c.name);
        }
    }
    reference.iter().map(Vec::len).sum()
}

fn check_writes(c: Case, out: &Out, bytes: &[u8], timing: bool) {
    let (w, h) = c.dimensions(out.off);
    let mut writes = 0usize;
    for (idx, pixel) in bytes.chunks_exact(out.bytes).enumerate() {
        let x = idx as u32 % out.img.desc.width;
        let y = idx as u32 / out.img.desc.width;
        if pixel.iter().any(|b| *b != out.fill) {
            assert!(
                x < w && y < h,
                "{} wrote past output {:x} ({x},{y})",
                c.name,
                out.off
            );
            writes += 1;
        }
        if out.off == 0x220 && x < w && y < h && !timing {
            let interior = x + 1 < w && y + 1 < h;
            let age = match c.name {
                "reject-depth" | "reject-empty" | "reject-normal" | "reject-material"
                | "reject-confidence" | "cut" | "outside" | "faded" | "low-depth"
                | "low-material" | "low-cut" => 1,
                "steady" | "weak-normal" | "no-confidence" | "aux-only" | "caustics-only"
                | "diffuse-only" | "limited" | "packed-off" | "all-black" | "history-black" => {
                    if interior {
                        6
                    } else {
                        1
                    }
                }
                // This independent age witness uses small fixtures: a quarter
                // pixel exceeds the normalized motion threshold there. At
                // full resolution it need not, so use stock byte parity.
                "mixed-slow" | "mixed-fast" if c.w <= 64 => {
                    if interior && (x % 2 == 1) == (c.name == "mixed-slow") {
                        6
                    } else {
                        1
                    }
                }
                _ => continue,
            };
            assert_eq!(pixel[0] & 15, age, "{} age at ({x},{y})", c.name);
        }
    }
    if !c.filled() {
        let clear = match out.off {
            0x200 | 0x240 => true,
            0x280 | 0x2c0 if c.alias => true,
            0x280 | 0x2e0 => c.packed,
            0x2a0 | 0x2c0 => !c.packed,
            _ => false,
        };
        assert_eq!(
            writes,
            if clear { (w * h) as usize } else { 0 },
            "{} clear mask {:x}",
            c.name,
            out.off
        );
    }
    if out.off == 0x200 {
        assert!(writes > 0, "{} never wrote depth", c.name);
    }
}

// Reuse the same image set. Neither program samples the outputs and
// every timed dispatch is separated by the runner's compute barrier.
fn time(r: &Runner, pipes: [VkPipeline; 2], push: &[u32; 64], groups: [u32; 3], name: &str) {
    // Allocating the next full-size input set can idle the card long enough
    // to drop clocks. A fixed dispatch count under-warms the clear path.
    let start = Instant::now();
    loop {
        for p in pipes {
            r.time_title(p, push, groups, 8, 384).unwrap();
        }
        if start.elapsed() >= Duration::from_secs(3) {
            break;
        }
    }

    // The empty fixture is short enough for submission gaps to disturb clocks.
    // Keep both arms busy longer before and during its timestamp sample.
    let (warmup, samples) = if name == "clear" { (32, 256) } else { (4, 32) };
    println!("timing {name}: warmup {warmup}, samples {samples} per submission");
    // A0 and A1 are independent submissions of the same stock pipeline.
    // Bracket B with both controls, reversing order every round.
    for round in 0..48 {
        let order = if round % 2 == 0 {
            [0, 1, 2, 2, 1, 0]
        } else {
            [2, 1, 0, 0, 1, 2]
        };
        let mut medians = [0.; 3];
        let mut tails = [0.; 3];
        for arm in order {
            let pipe = pipes[usize::from(arm == 2)];
            let mut ns = r.time_title(pipe, push, groups, warmup, samples).unwrap();
            ns.sort_by(f64::total_cmp);
            medians[arm] += ns[ns.len() / 2] / 2000.;
            tails[arm] += ns[ns.len() * 95 / 100] / 2000.;
        }
        println!(
            "TRIPLE {name} {round} A0 {:.6} A1 {:.6} B {:.6} p95_A0 {:.6} p95_A1 {:.6} p95_B {:.6}",
            medians[0], medians[1], medians[2], tails[0], tails[1], tails[2]
        );
    }
}
