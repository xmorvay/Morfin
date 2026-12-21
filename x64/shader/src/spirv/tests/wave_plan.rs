//! The wave plan for compute (`NV11a`): which 64-lane programs run as two plain 32-lane waves,
//! and those that do give the console's lanes, each module run as 32-lane subgroups against the
//! GFX10 interpreter running whole 64-lane waves.

use std::collections::HashMap;

use crate::gfx10::NULL;
use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
use crate::harness::asm::{Arg, Mods, assemble};

use super::super::cfg::Cfg;
use super::super::ops::{CAP_VULKAN_MEMORY_MODEL, OP_CAPABILITY};
use super::super::wave_plan::{halves_apart, refusal};
use super::super::{
    Addresses, Descriptors, HostGfx, ShaderOptions, ShaderStage, Target, Wave64,
    translate_gfx10_to_spirv,
};
use super::{assert_spirv_valid, simt, spirv_insts, words_to_bytes};

const OUT: u64 = 0x2000_0000;
const S_ENDPGM: u32 = 0xBF81_0000;

enum Item {
    I(Vec<u32>),
    /// A SOPP branch (opcode) to a label.
    Br(u32, &'static str),
    L(&'static str),
}
use Item::{Br, I, L};

fn a(name: &str, dst: Option<Arg>, src: &[Arg]) -> Item {
    I(assemble(name, dst, src, Mods::default()).unwrap_or_else(|| panic!("assemble {name}")))
}

fn sopp(op: u32, imm: i16) -> Vec<u32> {
    vec![0xBF80_0000 | (op << 16) | u32::from(imm as u16)]
}

/// `v2` stored at `OUT + 4 * v0`.
fn store() -> [Item; 4] {
    [
        a(
            "v_lshlrev_b32",
            Some(Arg::V(4)),
            &[Arg::Code(130), Arg::V(0)],
        ),
        a(
            "v_add_nc_u32",
            Some(Arg::V(4)),
            &[Arg::Lit(OUT as u32), Arg::V(4)],
        ),
        a(
            "v_mov_b32",
            Some(Arg::V(5)),
            &[Arg::Lit((OUT >> 32) as u32)],
        ),
        // global_store_dword v[4:5], v2, off
        I(vec![0xDC70_8000, 0x007D_0000 | (2 << 8) | 4]),
    ]
}

/// `items`, then [`store`], then `s_endpgm`.
fn program(mut items: Vec<Item>) -> Vec<u8> {
    items.extend(store());
    let mut at = HashMap::new();
    let mut pc = 0usize;
    for item in &items {
        match item {
            I(w) => pc += w.len(),
            Br(..) => pc += 1,
            L(name) => {
                at.insert(*name, pc);
            }
        }
    }
    let mut words = Vec::new();
    for item in &items {
        match item {
            I(w) => words.extend_from_slice(w),
            Br(op, to) => {
                let rel = at[to] as i64 - (words.len() as i64 + 1);
                words.extend(sopp(*op, rel as i16));
            }
            L(_) => {}
        }
    }
    words.push(S_ENDPGM);
    words_to_bytes(&words)
}

fn options(threads: u32) -> ShaderOptions {
    ShaderOptions {
        stage: ShaderStage::Compute,
        target: Target {
            wave64: Wave64::Paired,
            ..Target::default()
        },
        wave64: true,
        vgprs: 16,
        workgroup_size: [threads, 1, 1],
        ..ShaderOptions::default()
    }
}

fn apart(code: &[u8]) -> bool {
    let opts = options(128);
    let cfg = Cfg::build(code, true, opts.vgprs).unwrap();
    halves_apart(&cfg, &opts)
}

/// Every lane's `v2` from the interpreter, whole 64-lane waves with every lane on.
fn console(code: &[u8], threads: usize) -> Vec<u32> {
    struct Zeros;
    impl Host for Zeros {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0);
            true
        }
    }
    let program = Program::new(code, true).unwrap();
    let mut out = Vec::new();
    for wave in 0..threads.div_ceil(64) {
        let mut start = Wave::new(0);
        start.s[usize::from(EXEC)] = u32::MAX;
        start.s[usize::from(EXEC) + 1] = u32::MAX;
        for (lane, dst) in start.v[0].iter_mut().enumerate().take(64) {
            *dst = (wave * 64 + lane) as u32;
        }
        let mut host = Zeros;
        let mut machine = Machine::new(&program, start, &mut host);
        machine.run().unwrap();
        out.extend_from_slice(&machine.wave.v[2]);
    }
    out.truncate(threads);
    out
}

/// Every invocation's `v2` from the module, run as 32-lane subgroups.
fn host(code: &[u8], threads: usize) -> Vec<u32> {
    run(&translate(code, &options(threads as u32)), threads)
}

fn translate(code: &[u8], opts: &ShaderOptions) -> Vec<u32> {
    let compiled = translate_gfx10_to_spirv(code, opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    compiled.words
}

/// The module's `v2` for the group's `threads`, every invocation of its whole 64-lane waves run:
/// each lane of the group stores its word once, and the padding nothing. A padding invocation's
/// `v0` wraps onto a lane of the group, so a store of the padding would be a second one there.
fn run(words: &[u32], threads: usize) -> Vec<u32> {
    let whole = threads.next_multiple_of(64);
    let mut mem = HashMap::new();
    let stores = simt::run_workgroup(words, whole, &mut mem);
    let group = OUT..OUT + 4 * threads as u64;
    let mut wrong: Vec<_> = stores
        .iter()
        .filter(|&(addr, &n)| n != 1 || !group.contains(addr))
        .map(|(&addr, &n)| (addr.wrapping_sub(OUT) / 4, n))
        .collect();
    wrong.sort_unstable();
    assert!(
        wrong.is_empty() && stores.len() == threads,
        "{} words stored, not one per lane of the group; (lane, stores): {wrong:?}",
        stores.len()
    );
    (0..threads as u64)
        .map(|lid| mem[&(OUT + 4 * lid)])
        .collect()
}

/// [`run`] given 20 s, for a loop that a wrong exec mask keeps going: `None` past that. A panic of
/// the run, the evaluator's step limit included, is the caller's.
fn run_bounded(words: Vec<u32>, threads: usize) -> Option<Vec<u32>> {
    use std::sync::mpsc::RecvTimeoutError;
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || tx.send(run(&words, threads)).ok());
    match rx.recv_timeout(std::time::Duration::from_secs(20)) {
        Ok(lanes) => Some(lanes),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => std::panic::resume_unwind(
            worker
                .join()
                .expect_err("the run neither sent nor panicked"),
        ),
    }
}

/// `code`'s `v2` under the plan: the plan takes it, and the translation lowers it as the halves'
/// plain waves, without the Vulkan memory model that `Wave64::Paired` enables.
fn planned(code: &[u8], threads: usize, opts: &ShaderOptions) -> Vec<u32> {
    let cfg = Cfg::build(code, true, opts.vgprs).unwrap();
    assert_eq!(refusal(&cfg, opts), None, "the plan takes it");
    let words = translate(code, opts);
    let paired = spirv_insts(&words)
        .iter()
        .any(|&(op, a)| op == OP_CAPABILITY && a[0] == CAP_VULKAN_MEMORY_MODEL);
    assert!(!paired, "the translation lowers the halves");
    run(&words, threads)
}

/// An `s_cbranch_execz` on an exec nothing writes, around an arm that writes lanes only: the
/// shape the plan keeps. `vcc` (lanes past `edge`) picks the lanes the arm's result reaches.
fn exec_diamond(edge: u32) -> Vec<u8> {
    program(vec![
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
        a("v_cmp_lt_u32", None, &[Arg::Lit(edge), Arg::V(0)]),
        Br(0x08, "skip"), // s_cbranch_execz
        a(
            "v_add_nc_u32",
            Some(Arg::V(2)),
            &[Arg::Code(135), Arg::V(0)],
        ),
        a(
            "v_cndmask_b32",
            Some(Arg::V(2)),
            &[Arg::Code(128), Arg::V(2)],
        ),
        L("skip"),
    ])
}

/// A branch on vcc around an arm that writes lanes only (no exec write, no scalar write), which
/// the plan refuses: each half would test its own 32 bits of `vcc`.
fn diamond(edge: u32) -> Vec<u8> {
    program(vec![
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
        a("v_cmp_lt_u32", None, &[Arg::Lit(edge), Arg::V(0)]),
        Br(0x06, "skip"), // s_cbranch_vccz
        a(
            "v_add_nc_u32",
            Some(Arg::V(2)),
            &[Arg::Code(135), Arg::V(0)],
        ),
        L("skip"),
    ])
}

#[test]
fn a_program_whose_halves_never_meet_runs_as_plain_waves_and_matches_the_console() {
    for (name, code, threads) in [
        ("execz diamond, lanes past 20", exec_diamond(20), 128),
        ("execz diamond, lanes past 70", exec_diamond(70), 128),
        ("execz diamond, a part wave", exec_diamond(10), 100),
        ("execz diamond, a group of 32", exec_diamond(10), 32),
        ("execz diamond, a group of 96", exec_diamond(10), 96),
    ] {
        let host = planned(&code, threads, &options(threads as u32));
        assert_eq!(host, console(&code, threads), "{name}");
    }
}

/// Shapes of masks the plan takes, each lane past `edge` (20, a lane of each half; 40, of the
/// high half) given `v0 + 7` and the rest 0: a saveexec and its restore with no branch on exec,
/// lane selects from masks built by mask operations, and an exec narrowed and restored.
#[test]
fn the_planned_shapes_of_masks_match_the_console() {
    let add = || {
        a(
            "v_add_nc_u32",
            Some(Arg::V(3)),
            &[Arg::Code(135), Arg::V(0)],
        )
    };
    let past = |edge: u32| a("v_cmp_lt_u32", None, &[Arg::Lit(edge), Arg::V(0)]);
    let select = |mask: Arg| {
        a(
            "v_cndmask_b32",
            Some(Arg::V(2)),
            &[Arg::Code(128), Arg::V(3), mask],
        )
    };
    let zero = || a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]);
    for edge in [20, 40] {
        let shapes: [(&str, Vec<Item>); 4] = [
            (
                "s_and_saveexec_b64, then exec restored",
                vec![
                    zero(),
                    past(edge),
                    a("s_and_saveexec_b64", Some(Arg::S(8)), &[Arg::S(106)]),
                    a(
                        "v_add_nc_u32",
                        Some(Arg::V(2)),
                        &[Arg::Code(135), Arg::V(0)],
                    ),
                    a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(8)]),
                ],
            ),
            (
                "a lane select from s_and_b64 of exec and vcc",
                vec![
                    add(),
                    past(edge),
                    a("s_and_b64", Some(Arg::S(2)), &[Arg::S(126), Arg::S(106)]),
                    select(Arg::S(2)),
                ],
            ),
            (
                "a lane select from s_andn2_b64 of exec and an inverted compare",
                vec![
                    add(),
                    a(
                        "v_cmp_ge_u32",
                        Some(Arg::S(4)),
                        &[Arg::Lit(edge), Arg::V(0)],
                    ),
                    a("s_andn2_b64", Some(Arg::S(2)), &[Arg::S(126), Arg::S(4)]),
                    select(Arg::S(2)),
                ],
            ),
            (
                "exec narrowed by s_and_b64, then restored from a copy",
                vec![
                    zero(),
                    past(edge),
                    a("s_mov_b64", Some(Arg::S(8)), &[Arg::S(126)]),
                    a("s_and_b64", Some(Arg::S(126)), &[Arg::S(126), Arg::S(106)]),
                    a(
                        "v_add_nc_u32",
                        Some(Arg::V(2)),
                        &[Arg::Code(135), Arg::V(0)],
                    ),
                    a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(8)]),
                ],
            ),
        ];
        let expected: Vec<u32> = (0..128).map(|l| if l > edge { l + 7 } else { 0 }).collect();
        for (name, items) in shapes {
            let code = program(items);
            assert_eq!(
                console(&code, 128),
                expected,
                "{name}, past {edge}: the console"
            );
            assert_eq!(
                planned(&code, 128, &options(128)),
                expected,
                "{name}, past {edge}"
            );
        }
    }
}

/// GDS is memory the console shares beyond the wave: a DS instruction with its `gds` bit set
/// keeps the pairing, where the same instruction on LDS is planned.
#[test]
fn a_ds_instruction_on_gds_keeps_the_pairing() {
    let read = |gds: bool| {
        let I(mut w) = a("ds_read_b32", Some(Arg::V(2)), &[Arg::V(1)]) else {
            unreachable!()
        };
        w[0] |= u32::from(gds) << 17;
        program(vec![
            a("v_mov_b32", Some(Arg::V(1)), &[Arg::Code(128)]),
            I(w),
            I(sopp(0x0C, 0)), // s_waitcnt 0
        ])
    };
    assert!(apart(&read(false)), "ds_read_b32 on LDS: planned");
    assert!(!apart(&read(true)), "ds_read_b32 on GDS: kept paired");
}

/// A GFX12 host searches a 64-lane wave's pair of bits with one ballot search, which a planned
/// wave's 32-lane subgroup would limit to the low word: a pair whose only set bit (or, for
/// `s_ff0`, only clear bit) is bit 40 is found where the console finds it.
#[test]
fn a_bit_search_on_a_gfx12_host_reads_the_high_word_under_the_plan() {
    let opts = ShaderOptions {
        target: Target {
            gfx: HostGfx::Gfx12,
            ..options(64).target
        },
        ..options(64)
    };
    for (name, lo, hi, found) in [
        ("s_ff1_i32_b64", 0, 1 << 8, 40),
        ("s_ff0_i32_b64", u32::MAX, !(1 << 8), 40),
        ("s_flbit_i32_b64", 0, 1 << 8, 63 - 40),
    ] {
        let code = program(vec![
            a("s_mov_b32", Some(Arg::S(20)), &[Arg::Lit(lo)]),
            a("s_mov_b32", Some(Arg::S(21)), &[Arg::Lit(hi)]),
            a(name, Some(Arg::S(10)), &[Arg::S(20)]),
            a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(10)]),
        ]);
        let console = console(&code, 64);
        assert_eq!(console, vec![found; 64], "{name}: the console");
        assert_eq!(planned(&code, 64, &opts), console, "{name}");
    }
}

#[test]
fn a_program_that_reads_the_other_half_keeps_the_pairing() {
    // `v_cmp_gt_u32 s[4:5], 32, v0`: a mask in s[4:5].
    let mask = || {
        a(
            "v_cmp_gt_u32",
            Some(Arg::S(4)),
            &[Arg::Code(160), Arg::V(0)],
        )
    };
    let refused: Vec<(&str, Vec<Item>)> = vec![
        (
            "v_mbcnt",
            vec![a(
                "v_mbcnt_lo_u32_b32",
                Some(Arg::V(2)),
                &[Arg::Code(193), Arg::Code(128)],
            )],
        ),
        (
            "v_readlane",
            vec![a(
                "v_readlane_b32",
                Some(Arg::S(10)),
                &[Arg::V(0), Arg::Code(128 + 40)],
            )],
        ),
        (
            "a mask read as data",
            vec![a("s_bcnt1_i32_b64", Some(Arg::S(10)), &[Arg::S(126)])],
        ),
        (
            "a mask copied, then read as data",
            vec![
                a("s_mov_b64", Some(Arg::S(20)), &[Arg::S(106)]),
                a("s_ff1_i32_b64", Some(Arg::S(10)), &[Arg::S(20)]),
            ],
        ),
        (
            "a lane-constant mask",
            vec![a("s_mov_b64", Some(Arg::S(126)), &[Arg::Lit(0xFFFF)])],
        ),
        (
            "a mask word read by a vector",
            vec![a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(127)])],
        ),
        (
            "a shared VGPR (v16 and up here), one 32-lane register for both halves",
            vec![a("v_mov_b32", Some(Arg::V(20)), &[Arg::V(0)])],
        ),
        (
            "a mask as a buffer load's offset",
            vec![mask(), no_tid(), buffer_load(OFFEN, 4)],
        ),
        (
            "the SCC of a mask operation as a buffer load's offset (src_scc)",
            vec![
                a("v_cmp_gt_u32", None, &[Arg::Code(160), Arg::V(0)]),
                a("s_and_b64", Some(Arg::S(4)), &[Arg::S(126), Arg::S(106)]),
                no_tid(),
                buffer_load(OFFEN, 253),
            ],
        ),
        (
            "a mask as a global load's base",
            // global_load_dword v2, v0, s[4:5]
            vec![mask(), I(vec![0xDC30_8000, 2 << 24 | 4 << 16])],
        ),
        (
            "a mask in an image's descriptor",
            // image_load v2, v0, s[4:11] dmask:0x1 dim:1D
            vec![mask(), I(vec![0xF000_0100, 1 << 16 | 2 << 8])],
        ),
        (
            "a pair read as a mask before a compare writes it",
            vec![
                a(
                    "v_cndmask_b32",
                    Some(Arg::V(2)),
                    &[Arg::Code(128), Arg::Code(133), Arg::S(4)],
                ),
                mask(),
            ],
        ),
        (
            "a ttmp pair read as a mask before a compare writes it",
            vec![
                a(
                    "v_cndmask_b32",
                    Some(Arg::V(2)),
                    &[Arg::Code(128), Arg::Code(133), Arg::S(108)],
                ),
                a(
                    "v_cmp_gt_u32",
                    Some(Arg::S(108)),
                    &[Arg::Code(160), Arg::V(0)],
                ),
            ],
        ),
        ("s_memtime", vec![smem(0x24, 10)]),
        ("s_memrealtime", vec![smem(0x25, 10)]),
        ("a DPP row mask of rows 0 and 1", vec![dpp_row_shr(0x3)]),
        ("a DPP row mask of rows 2 and 3", vec![dpp_row_shr(0xC)]),
        ("DPP wave_shl:1", vec![dpp(0x130, 0xF)]),
        ("DPP wave_rol:1", vec![dpp(0x134, 0xF)]),
        ("DPP wave_shr:1", vec![dpp(0x138, 0xF)]),
        ("DPP wave_ror:1", vec![dpp(0x13C, 0xF)]),
    ];
    let taken: Vec<_> = refused
        .into_iter()
        .filter_map(|(name, items)| apart(&program(items)).then_some(name))
        .collect();
    assert!(taken.is_empty(), "planned: {taken:?}");
    // A barrier where a half may skip it alone.
    let items = vec![
        a("v_cmp_lt_u32", None, &[Arg::Lit(20), Arg::V(0)]),
        a("s_and_saveexec_b64", Some(Arg::S(8)), &[Arg::S(106)]),
        Br(0x08, "skip"),
        I(sopp(0x0A, 0)), // s_barrier
        L("skip"),
        a("s_or_b64", Some(Arg::S(126)), &[Arg::S(126), Arg::S(8)]),
    ];
    assert!(
        !apart(&program(items)),
        "a barrier under a mask branch: kept paired"
    );
    // Barriers on the two arms of a scalar branch: the waves of a group may reach different
    // ones, which the console counts as one barrier and `Paired` lowers cooperatively.
    let items = vec![
        a("s_cmp_eq_u32", None, &[Arg::S(0), Arg::Code(128)]),
        Br(0x05, "other"), // s_cbranch_scc1
        I(sopp(0x0A, 0)),  // s_barrier
        Br(0x02, "join"),  // s_branch
        L("other"),
        I(sopp(0x0A, 0)),
        L("join"),
    ];
    assert!(
        !apart(&program(items)),
        "barriers on the two arms of a scalar branch: kept paired"
    );
}

/// `v_mov_b32_dpp v2, v0` with control `ctrl`, `row_mask`, every bank, and `bound_ctrl` (a lane
/// whose source is outside its row reads 0).
fn dpp(ctrl: u32, row_mask: u32) -> Item {
    let I(w) = a("v_mov_b32", Some(Arg::V(2)), &[Arg::V(0)]) else {
        unreachable!()
    };
    I(vec![
        w[0] & !0x1FF | 0xFA,
        row_mask << 28 | 0xF << 24 | 1 << 19 | ctrl << 8,
    ])
}

/// [`dpp`] with `row_shr:1`.
fn dpp_row_shr(row_mask: u32) -> Item {
    dpp(0x111, row_mask)
}

const OFFEN: u32 = 1 << 12;
const IDXEN: u32 = 1 << 13;

/// `buffer_load_dword v2, v0, s[8:11], soffset`, `v0` its offset (`OFFEN`) or its index (`IDXEN`);
/// `soffset` a source code.
fn buffer_load(addressing: u32, soffset: u32) -> Item {
    I(vec![
        0xE030_0000 | addressing,
        soffset << 24 | 2 << 16 | 2 << 8,
    ])
}

/// `s_mov_b32 s11, 0`: the descriptor in s[8:11] is known to leave ADD_TID_ENABLE (word 3, bit 23)
/// off.
fn no_tid() -> Item {
    a("s_mov_b32", Some(Arg::S(11)), &[Arg::Code(128)])
}

/// The SMEM instruction `op` with `sdata` and no address (`s_memtime`, `s_memrealtime`).
fn smem(op: u32, sdata: u32) -> Item {
    I(vec![
        0x3D << 26 | op << 18 | sdata << 6,
        u32::from(NULL) << 25,
    ])
}

/// ADD_TID_ENABLE adds the lane to a buffer access's index on the card's raw descriptors, with or
/// without `idxen`: the console's lane, 0-63, where a half's is 0-31. Such an access keeps the
/// pairing unless its descriptor is known to leave the bit off. On `Rebased` addresses (every
/// NVIDIA target) buffers take the software path, which adds no lane under `Paired` either.
#[test]
fn a_buffer_access_that_may_add_the_lane_keeps_the_pairing_on_raw_descriptors() {
    let rebased = ShaderOptions {
        target: Target {
            descriptors: Descriptors::Indexed,
            addresses: Addresses::Rebased,
            ..options(64).target
        },
        ..options(64)
    };
    let tid_on = a("s_mov_b32", Some(Arg::S(11)), &[Arg::Lit(1 << 23)]);
    let cases = [
        (
            "idxen, a descriptor of the wave's start",
            vec![buffer_load(IDXEN, 128)],
            options(64),
            false,
        ),
        (
            "offen, a descriptor of the wave's start",
            vec![buffer_load(OFFEN, 128)],
            options(64),
            false,
        ),
        (
            "idxen, ADD_TID_ENABLE set",
            vec![tid_on, buffer_load(IDXEN, 128)],
            options(64),
            false,
        ),
        (
            "idxen, ADD_TID_ENABLE known off",
            vec![no_tid(), buffer_load(IDXEN, 128)],
            options(64),
            true,
        ),
        (
            "idxen, Rebased addresses",
            vec![buffer_load(IDXEN, 128)],
            rebased,
            true,
        ),
    ];
    for (name, items, opts, planned) in cases {
        let cfg = Cfg::build(&program(items), true, opts.vgprs).unwrap();
        let why = refusal(&cfg, &opts);
        assert_eq!(why.is_none(), planned, "{name}: {why:?}");
    }
}

/// A uniform `v_readfirstlane_b32` while exec holds lanes 32-63 (`s_not_b64` of a compare true in
/// lanes 0-31): the console reads lane 32. The low half has none of its lanes on, and exec's high
/// word there (all ones) is not its lanes; it reads its own lane 0, which holds the same value.
#[test]
fn a_uniform_readfirstlane_in_a_half_with_no_lane_on_matches_the_console() {
    let code = program(vec![
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(135)]),
        a("v_cmp_gt_u32", None, &[Arg::Code(160), Arg::V(0)]),
        a("s_not_b64", Some(Arg::S(126)), &[Arg::S(106)]),
        a("v_readfirstlane_b32", Some(Arg::S(8)), &[Arg::V(2)]),
        a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]),
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(8)]),
    ]);
    let console = console(&code, 64);
    assert_eq!(console, vec![7; 64], "the console");
    assert_eq!(planned(&code, 64, &options(64)), console);
}

/// A mask copied to a ttmp pair is a mask as in an SGPR pair: after `s_mov_b64 ttmp[0:1], exec`,
/// `ttmp1` is all ones on the console and 0 in a half.
#[test]
fn a_mask_in_a_ttmp_pair_read_as_data_is_refused_or_equal_to_the_console() {
    let code = program(vec![
        a("s_mov_b64", Some(Arg::S(108)), &[Arg::S(126)]),
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(109)]),
    ]);
    refused_or_console("ttmp1 after s_mov_b64 ttmp[0:1], exec", code);
}

/// A mask is one pair of registers. Read or written through any other pair, a half finds one
/// mask's word where the console finds another's: the high word of a pair, 0 in a half, in the
/// low word's place. `v2` is 5 in the lanes a mask holds, else 0.
#[test]
fn a_mask_read_or_written_through_another_pair_is_refused_or_equal_to_the_console() {
    let past_32 = |pair: u8| {
        a(
            "v_cmp_le_u32",
            Some(Arg::S(pair)),
            &[Arg::Code(160), Arg::V(0)],
        )
    };
    let below = |pair: u8, k: u16| {
        a(
            "v_cmp_gt_u32",
            Some(Arg::S(pair)),
            &[Arg::Code(k), Arg::V(0)],
        )
    };
    let zero = || a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]);
    let five = || a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(133)]);
    let select = |pair: u8| {
        a(
            "v_cndmask_b32",
            Some(Arg::V(2)),
            &[Arg::Code(128), Arg::Code(133), Arg::S(pair)],
        )
    };
    let all_on = || a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]);
    let cases: [(&str, Vec<Item>); 6] = [
        (
            "exec from s[5:6], the high word of the mask in s[4:5] and data",
            vec![
                zero(),
                a("s_mov_b32", Some(Arg::S(6)), &[Arg::Code(128)]),
                past_32(4),
                a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(5)]),
                five(),
                all_on(),
            ],
        ),
        (
            "a lane select from s[5:6], the high word of one mask and the low word of the next",
            vec![past_32(4), below(6, 160), select(5)],
        ),
        (
            "masks in s[4:5] and s[5:6], which share s5",
            vec![past_32(4), below(5, 144), select(4)],
        ),
        (
            "s_cselect_b64 of -1 into s[5:6], over the mask in s[4:5]",
            vec![
                below(4, 144),
                a("s_cmp_eq_u32", None, &[Arg::Code(128), Arg::Code(128)]),
                a(
                    "s_cselect_b64",
                    Some(Arg::S(5)),
                    &[Arg::Code(193), Arg::Code(128)],
                ),
                select(4),
            ],
        ),
        (
            "s_mov_b64 of -1 into s[5:6], over the mask in s[4:5]",
            vec![
                below(4, 144),
                a("s_mov_b64", Some(Arg::S(5)), &[Arg::Code(193)]),
                select(4),
            ],
        ),
        (
            "a compare into null, whose high word lands in exec_lo",
            vec![zero(), past_32(NULL), five(), all_on()],
        ),
    ];
    for (name, items) in cases {
        refused_or_console(name, program(items));
    }
}

/// `m0` holds no mask: a 64-bit write to it drops the high word (`null`), and `v_movrels` reads
/// it in place of an operand. After `s_mov_b64 m0, vcc` with `vcc` = lane 0, the console's `m0`
/// is 1 and `v_movrels_b32 v2, v4` reads `v5` in every lane; the high half's `m0` would be 0.
#[test]
fn a_mask_written_to_m0_is_refused_or_equal_to_the_console() {
    let code = program(vec![
        a("v_mov_b32", Some(Arg::V(4)), &[Arg::Code(132)]),
        a("v_mov_b32", Some(Arg::V(5)), &[Arg::Code(133)]),
        a("v_cmp_eq_u32", None, &[Arg::Code(128), Arg::V(0)]),
        a("s_mov_b64", Some(Arg::S(124)), &[Arg::S(106)]),
        a("v_movrels_b32", Some(Arg::V(2)), &[Arg::V(4)]),
    ]);
    refused_or_console("v_movrels_b32 after s_mov_b64 m0, vcc", code);
}

/// DPP stays within a row of 16 lanes, which a half holds whole: a row shift is planned and gives
/// the console's lanes, with every row on, and with rows 0 and 2 on, which are each half's row 0.
#[test]
fn a_dpp_row_shift_is_planned_and_matches_the_console() {
    for row_mask in [0xF, 0x5] {
        let code = program(vec![
            a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
            dpp_row_shr(row_mask),
        ]);
        assert_eq!(
            planned(&code, 64, &options(64)),
            console(&code, 64),
            "row_mask {row_mask:#x}"
        );
    }
}

#[test]
fn a_program_with_an_lds_exchange_between_the_halves_keeps_the_pairing() {
    // ds_write_b32 at lane * 4, then ds_read_b32 at (lane ^ 32) * 4 with no barrier.
    let items = vec![
        a(
            "v_lshlrev_b32",
            Some(Arg::V(4)),
            &[Arg::Code(130), Arg::V(0)],
        ),
        a("v_xor_b32", Some(Arg::V(5)), &[Arg::Lit(32), Arg::V(0)]),
        a(
            "v_lshlrev_b32",
            Some(Arg::V(5)),
            &[Arg::Code(130), Arg::V(5)],
        ),
        a("ds_write_b32", None, &[Arg::V(4), Arg::V(0)]),
        I(sopp(0x0C, 0)), // s_waitcnt 0
        a("ds_read_b32", Some(Arg::V(2)), &[Arg::V(5)]),
    ];
    assert!(
        !apart(&program(items)),
        "an LDS exchange between the halves: kept paired"
    );
}

#[test]
fn a_mask_op_with_a_data_source_keeps_the_pairing() {
    let items = vec![
        a("s_mov_b32", Some(Arg::S(2)), &[Arg::Lit(0xFFFF)]),
        a("s_mov_b32", Some(Arg::S(3)), &[Arg::Lit(0xFFFF_0000)]),
        a("s_and_b64", Some(Arg::S(126)), &[Arg::S(126), Arg::S(2)]),
    ];
    assert!(
        !apart(&program(items)),
        "a mask op on loaded data: kept paired"
    );
}

#[test]
fn an_execnz_branch_with_an_exec_write_keeps_the_pairing() {
    let items = vec![
        a("s_andn2_b64", Some(Arg::S(126)), &[Arg::S(126), Arg::S(8)]),
        Br(0x09, "top"), // s_cbranch_execnz
        L("top"),
    ];
    assert!(
        !apart(&program(items)),
        "execnz with an exec write: kept paired"
    );
}

#[test]
fn each_other_lane_or_place_read_and_32_bit_exec_write_keeps_the_pairing() {
    let refused: [(&str, Vec<Item>); 5] = [
        (
            "ds_permute_b32",
            vec![a(
                "ds_permute_b32",
                Some(Arg::V(2)),
                &[Arg::V(4), Arg::V(0)],
            )],
        ),
        ("s_sendmsg", vec![I(sopp(0x10, 0))]),
        (
            "a 32-bit write to exec_lo",
            vec![a("s_mov_b32", Some(Arg::S(126)), &[Arg::Code(193)])],
        ),
        (
            "a 32-bit saveexec, which writes exec_lo",
            vec![a("s_and_saveexec_b32", Some(Arg::S(8)), &[Arg::Code(128)])],
        ),
        (
            "a scc read after a mask op",
            vec![
                a(
                    "s_and_b64",
                    Some(Arg::S(126)),
                    &[Arg::S(126), Arg::Code(193)],
                ),
                a(
                    "s_cselect_b32",
                    Some(Arg::S(10)),
                    &[Arg::Code(1), Arg::Code(0)],
                ),
            ],
        ),
    ];
    for (name, items) in refused {
        assert!(!apart(&program(items)), "{name}: kept paired");
    }
}

#[test]
fn a_divergent_loop_with_an_andn2_exec_write_and_an_exec_branch_keeps_the_pairing() {
    for (op, branch) in [
        ("s_andn2_b64", 0x09),
        ("s_andn2_b64", 0x08),
        ("s_xor_b64", 0x09),
    ] {
        let items = vec![
            a(op, Some(Arg::S(126)), &[Arg::S(126), Arg::S(106)]),
            Br(branch, "top"),
            L("top"),
        ];
        assert!(
            !apart(&program(items)),
            "{op} exec with branch {branch:#x}: kept paired"
        );
    }
}

#[test]
fn a_saveexec_or_a_scalar_in_a_skipped_arm_keeps_the_pairing() {
    for op in [
        "s_and_saveexec_b64",
        "s_or_saveexec_b64",
        "s_xor_saveexec_b64",
    ] {
        let items = vec![
            a(op, Some(Arg::S(8)), &[Arg::S(106)]),
            Br(0x08, "skip"), // s_cbranch_execz
            L("skip"),
        ];
        assert!(!apart(&program(items)), "{op} before execz: kept paired");
    }
    let items = vec![
        Br(0x08, "skip"), // s_cbranch_execz
        a("s_mov_b32", Some(Arg::S(10)), &[Arg::Lit(7)]),
        L("skip"),
    ];
    assert!(
        !apart(&program(items)),
        "a scalar in an execz arm: kept paired"
    );
    // A wrexec writes exec as well as its destination, here `vcc`, a mask the scalar rule allows.
    let items = vec![
        a("s_andn2_wrexec_b64", Some(Arg::S(106)), &[Arg::Code(193)]),
        Br(0x08, "skip"), // s_cbranch_execz
        L("skip"),
    ];
    assert!(
        !apart(&program(items)),
        "s_andn2_wrexec_b64 before execz: kept paired"
    );
}

// The programs of the review of #1384 (HellboundGlory), as written there: each is refused, or
// its host lanes equal the console's.

fn host_lds(code: &[u8], threads: usize) -> Vec<u32> {
    let opts = ShaderOptions {
        lds_bytes: 1024,
        ..options(threads as u32)
    };
    run(&translate(code, &opts), threads)
}

#[test]
fn lds_exchange_between_halves_is_refused_or_equal_to_the_console() {
    let code = program(vec![
        a(
            "v_lshlrev_b32",
            Some(Arg::V(6)),
            &[Arg::Code(130), Arg::V(0)],
        ),
        a(
            "v_add_nc_u32",
            Some(Arg::V(1)),
            &[Arg::Code(129), Arg::V(0)],
        ),
        a("ds_write_b32", None, &[Arg::V(6), Arg::V(1)]),
        I(sopp(0x0C, 0)), // s_waitcnt 0
        a("v_xor_b32", Some(Arg::V(7)), &[Arg::Code(160), Arg::V(0)]),
        a(
            "v_lshlrev_b32",
            Some(Arg::V(7)),
            &[Arg::Code(130), Arg::V(7)],
        ),
        a("ds_read_b32", Some(Arg::V(2)), &[Arg::V(7)]),
        I(sopp(0x0C, 0)),
    ]);
    let opts = ShaderOptions {
        lds_bytes: 1024,
        ..options(64)
    };
    let cfg = Cfg::build(&code, true, opts.vgprs).unwrap();
    let planned = halves_apart(&cfg, &opts);
    let console: Vec<u32> = (0..64u32).map(|l| (l ^ 32) + 1).collect();
    let host = host_lds(&code, 64);
    assert!(
        !planned || host == console,
        "LDS across halves planned and host differs: {host:?}"
    );
}

#[test]
fn mask_op_with_data_sgpr_is_refused_or_equal_to_the_console() {
    let code = program(vec![
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
        a("s_mov_b32", Some(Arg::S(2)), &[Arg::Lit(0x0000_FFFF)]),
        a("s_mov_b32", Some(Arg::S(3)), &[Arg::Lit(0xFFFF_0000)]),
        a("s_mov_b64", Some(Arg::S(6)), &[Arg::S(126)]),
        a("s_and_b64", Some(Arg::S(126)), &[Arg::S(126), Arg::S(2)]),
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(129)]),
        a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(6)]),
    ]);
    let planned = apart(&code);
    let (h, c) = (host(&code, 64), console(&code, 64));
    assert!(
        !planned || h == c,
        "data-SGPR mask planned and host differs: {h:?}"
    );
}

/// exec set by `pre`, then `s_cbranch_execz` (or `vccz`, after a `pre` that sets `vcc`) over a
/// scalar write read after the join, `vcc` being every lane before `pre` (44e00f2d should-fix 3,
/// 2afe03f8).
#[test]
fn exec_mask_branches_over_scalar_writes_are_refused_or_equal_to_the_console() {
    const EXEC_DST: Option<Arg> = Some(Arg::S(126));
    let shapes: [(&str, Vec<Item>, u32); 10] = [
        (
            "andn2 exec (exec's high word)",
            vec![a("s_andn2_b64", EXEC_DST, &[Arg::S(126), Arg::S(106)])],
            0x08,
        ),
        (
            "xor exec",
            vec![a("s_xor_b64", EXEC_DST, &[Arg::S(126), Arg::S(106)])],
            0x08,
        ),
        (
            "orn2 exec",
            vec![a("s_orn2_b64", EXEC_DST, &[Arg::Code(128), Arg::S(106)])],
            0x08,
        ),
        (
            "xnor exec",
            vec![a("s_xnor_b64", EXEC_DST, &[Arg::Code(128), Arg::S(106)])],
            0x08,
        ),
        (
            "nor exec",
            vec![a("s_nor_b64", EXEC_DST, &[Arg::Code(128), Arg::S(106)])],
            0x08,
        ),
        (
            "nand exec",
            vec![a("s_nand_b64", EXEC_DST, &[Arg::S(126), Arg::S(106)])],
            0x08,
        ),
        (
            "not exec",
            vec![a("s_not_b64", EXEC_DST, &[Arg::S(106)])],
            0x08,
        ),
        (
            "andn2 via sgpr",
            vec![
                a("s_andn2_b64", Some(Arg::S(2)), &[Arg::S(126), Arg::S(106)]),
                a("s_mov_b64", EXEC_DST, &[Arg::S(2)]),
            ],
            0x08,
        ),
        (
            "orn2 vcc",
            vec![a(
                "s_orn2_b64",
                Some(Arg::S(106)),
                &[Arg::Code(128), Arg::S(106)],
            )],
            0x06,
        ),
        (
            "and exec vcc",
            vec![a("s_and_b64", EXEC_DST, &[Arg::S(126), Arg::S(106)])],
            0x08,
        ),
    ];
    for (name, pre, br) in shapes {
        let mut items = vec![
            a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
            a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128)]),
            a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]),
            a("v_cmp_le_u32", None, &[Arg::Code(128), Arg::V(0)]),
        ];
        items.extend(pre);
        items.extend([
            Br(br, "skip"),
            a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(133)]),
            L("skip"),
            a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]),
            a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(10)]),
        ]);
        refused_or_console(name, program(items));
    }
}

/// A loop on `s_cbranch_execnz` that turns off, by `s_andn2_b64` (44e00f2d) or `s_xor_b64`
/// (2afe03f8) of a compare, each lane after its `(v0 & 7) + 1` turns.
#[test]
fn execnz_mask_loops_end_with_the_consoles_lanes() {
    for op in ["s_andn2_b64", "s_xor_b64"] {
        let code = program(vec![
            a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
            a("v_and_b32", Some(Arg::V(3)), &[Arg::Code(135), Arg::V(0)]),
            a(
                "v_add_nc_u32",
                Some(Arg::V(3)),
                &[Arg::Code(129), Arg::V(3)],
            ),
            a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]),
            L("top"),
            a(
                "v_add_nc_u32",
                Some(Arg::V(2)),
                &[Arg::Code(131), Arg::V(2)],
            ),
            a(
                "v_add_nc_u32",
                Some(Arg::V(3)),
                &[Arg::Code(193), Arg::V(3)],
            ),
            a("v_cmp_eq_u32", None, &[Arg::Code(128), Arg::V(3)]),
            a(op, Some(Arg::S(126)), &[Arg::S(126), Arg::S(106)]),
            Br(0x09, "top"), // s_cbranch_execnz
            a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]),
        ]);
        check_exec_loop(op, &code, 64);
    }
}

/// `s_and_saveexec_b64` of a compare, then `s_cbranch_execz` over a scalar write read after exec
/// is restored (2afe03f8), the compare true in no lane, in the high half only and in the low half
/// only.
#[test]
fn saveexec_diamonds_over_scalar_writes_are_refused_or_equal_to_the_console() {
    for (name, cmp, k) in [
        ("no lane", "v_cmp_le_u32", 192),
        ("the high half only", "v_cmp_le_u32", 160),
        ("the low half only", "v_cmp_ge_u32", 159),
    ] {
        let code = program(vec![
            a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
            a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128)]),
            a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]),
            a(cmp, None, &[Arg::Code(k), Arg::V(0)]),
            a("s_and_saveexec_b64", Some(Arg::S(8)), &[Arg::S(106)]),
            Br(0x08, "skip"), // s_cbranch_execz
            a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(133)]),
            L("skip"),
            a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(8)]),
            a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(10)]),
        ]);
        refused_or_console(name, code);
    }
}

/// Branches on `vcc`, which each half would test by its own 32 bits (993c3c2f; the first, over a
/// scalar write, 2afe03f8).
#[test]
fn vcc_branches_are_refused_or_equal_to_the_console() {
    let low_half = || a("v_cmp_gt_u32", None, &[Arg::Lit(32), Arg::V(0)]);
    let cases = [
        (
            "vccz over a scalar write, vcc in the high half only",
            program(vec![
                a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
                a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128)]),
                a("v_cmp_le_u32", None, &[Arg::Code(160), Arg::V(0)]),
                Br(0x06, "skip"), // s_cbranch_vccz
                a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(133)]),
                L("skip"),
                a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(10)]),
            ]),
        ),
        ("vccz, vcc in the high half only", diamond(31)),
        (
            "vccz, vcc in the low half only",
            vcc_branch_arm(low_half(), vec![], 0x06),
        ),
        (
            "vccnz, vcc in the low half only",
            vcc_branch_arm(low_half(), vec![], 0x07),
        ),
        (
            "vccz, every lane's vcc inverted by s_orn2_b64 (0 in all 64 bits)",
            vcc_branch_arm(
                a("v_cmp_le_u32", None, &[Arg::Code(128), Arg::V(0)]),
                vec![a(
                    "s_orn2_b64",
                    Some(Arg::S(106)),
                    &[Arg::Code(128), Arg::S(106)],
                )],
                0x06,
            ),
        ),
    ];
    for (name, code) in cases {
        refused_or_console(name, code);
    }
}

/// `code` refused, or its lanes in a group of 64 the console's.
fn refused_or_console(name: &str, code: Vec<u8>) {
    let planned = apart(&code);
    let (h, c) = (host(&code, 64), console(&code, 64));
    assert!(
        !planned || h == c,
        "{name}: planned and host differs: {h:?}"
    );
}

/// A loop on exec in a group of `threads`: planned or not, its module ends within
/// [`run_bounded`]'s 20 s with the console's lanes. A refused loop runs `Paired`'s module, which
/// may not hang either.
fn check_exec_loop(name: &str, code: &[u8], threads: usize) {
    let opts = options(threads as u32);
    let cfg = Cfg::build(code, true, opts.vgprs).unwrap();
    let planned = halves_apart(&cfg, &opts);
    let h = run_bounded(translate(code, &opts), threads);
    assert_eq!(
        h,
        Some(console(code, threads)),
        "{name}, {threads} threads (planned: {planned}): the host differs or hangs"
    );
}

/// A half with no lane (the padding of a group of 32, or a counted dispatch's last lanes) takes
/// every exec branch the other way from the console: `s_cbranch_execz` back to itself keeps it
/// there, where the console falls through.
#[test]
fn an_execz_loop_ends_with_the_consoles_lanes_in_a_group_with_an_empty_half() {
    let code = program(vec![
        L("top"),
        Br(0x08, "top"), // s_cbranch_execz
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(129)]),
    ]);
    for threads in [32, 64] {
        check_exec_loop("s_cbranch_execz back to itself", &code, threads);
    }
}

fn vcc_branch_arm(cmp: Item, pre: Vec<Item>, br: u32) -> Vec<u8> {
    let mut v = vec![a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]), cmp];
    v.extend(pre);
    v.extend([
        Br(br, "skip"),
        a(
            "v_add_nc_u32",
            Some(Arg::V(2)),
            &[Arg::Code(135), Arg::V(0)],
        ),
        L("skip"),
    ]);
    program(v)
}

/// `vcc` = lanes 0-31, a mask operation over it whose SCC a branch reads (`scc0`, or `scc1`
/// with its sense flipped), around a lane-only arm. On the console the SCC is one bit for the
/// whole wave, so every lane goes the same way; split, the half whose own 32 bits are 0 goes the
/// other way.
#[test]
fn a_branch_on_the_scc_of_a_mask_op_is_refused_or_equal_to_the_console() {
    for (name, op, br) in [
        ("s_and_b64 then scc0", "s_and_b64", 0x04),
        ("s_andn2_b64 then scc1", "s_andn2_b64", 0x05),
    ] {
        let cmp = a("v_cmp_gt_u32", None, &[Arg::Lit(32), Arg::V(0)]);
        // scc0 skips when exec & vcc is 0; scc1 skips when exec & ~vcc is not 0, which with
        // vcc = lanes 0-31 is so for the console's whole wave and for the high half alone.
        let pre = vec![a(op, Some(Arg::S(2)), &[Arg::S(126), Arg::S(106)])];
        refused_or_console(name, vcc_branch_arm(cmp, pre, br));
    }
}

/// A saveexec, then a branch on its SCC over a scalar read after the join: on the console the
/// SCC says whether any of the 64 lanes is on.
#[test]
fn a_branch_on_the_scc_of_a_saveexec_is_refused_or_equal_to_the_console() {
    let code = program(vec![
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
        a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128)]),
        a("v_cmp_le_u32", None, &[Arg::Code(160), Arg::V(0)]), // vcc = lanes 32-63
        a("s_and_saveexec_b64", Some(Arg::S(8)), &[Arg::S(106)]),
        Br(0x04, "skip"), // s_cbranch_scc0
        a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(133)]),
        L("skip"),
        a("s_mov_b64", Some(Arg::S(126)), &[Arg::S(8)]),
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(10)]),
    ]);
    refused_or_console("saveexec then scc0", code);
}

/// A saveexec reads exec besides its source. `s_and_saveexec_b64 s[8:9], -1` copies exec into
/// s[8:9], whose high word is all ones on the console and 0 in a half. The SCC of
/// `s_andn2_saveexec_b64 s[8:9], -1` is whether `~exec` has a bit set: none for the console's 64
/// lanes, and the high 32 for a half, whose exec has a high word of 0.
#[test]
fn a_saveexec_reads_exec_besides_its_source() {
    let cases: [(&str, Vec<Item>); 2] = [
        (
            "s9 after s_and_saveexec_b64 s[8:9], -1",
            vec![
                a("s_and_saveexec_b64", Some(Arg::S(8)), &[Arg::Code(193)]),
                a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(9)]),
            ],
        ),
        (
            "a branch on the SCC of s_andn2_saveexec_b64 s[8:9], -1",
            vec![
                a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(128)]),
                a("s_andn2_saveexec_b64", Some(Arg::S(8)), &[Arg::Code(193)]),
                Br(0x05, "skip"), // s_cbranch_scc1
                a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(133)]),
                L("skip"),
                a("s_mov_b64", Some(Arg::S(126)), &[Arg::Code(193)]),
                a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(10)]),
            ],
        ),
    ];
    for (name, items) in cases {
        refused_or_console(name, program(items));
    }
}

/// A program whose only exec writes are wrexecs still runs each lane under exec: with `vcc` =
/// lanes 0-19, `s_andn1_wrexec_b64` leaves lanes 20-63 on for a store of 5, then
/// `s_andn2_wrexec_b64` turns on lanes 0-19 alone for the store of 0. Each lane stores once.
#[test]
fn a_program_whose_exec_writes_are_wrexecs_runs_its_lanes_under_exec() {
    let mut items = vec![
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
        a("v_cmp_gt_u32", None, &[Arg::Code(148), Arg::V(0)]),
        a("s_andn1_wrexec_b64", Some(Arg::S(8)), &[Arg::S(106)]),
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(133)]),
    ];
    items.extend(store());
    items.push(a("s_andn2_wrexec_b64", Some(Arg::S(10)), &[Arg::S(106)]));
    let code = program(items);
    let expected: Vec<u32> = (0..64).map(|l| if l < 20 { 0 } else { 5 }).collect();
    assert_eq!(console(&code, 64), expected, "the console");
    assert_eq!(planned(&code, 64, &options(64)), expected);
}

/// `s_wqm_b64` of data: the lowering ballots each lane's quad of bits back into a mask, which in
/// a half holds the low word alone. A pair whose only set bit is 40 gives the console `0xf00` in
/// its high word.
#[test]
fn s_wqm_b64_of_data_is_refused_or_equal_to_the_console() {
    let code = program(vec![
        a("s_mov_b32", Some(Arg::S(20)), &[Arg::Code(128)]),
        a("s_mov_b32", Some(Arg::S(21)), &[Arg::Lit(1 << 8)]),
        a("s_wqm_b64", Some(Arg::S(10)), &[Arg::S(20)]),
        a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(11)]),
    ]);
    refused_or_console("s_wqm_b64 of a pair with bit 40 set", code);
}

/// `v_div_fmas_f32`'s VCC is implicit (16:01 review, `wave_plan.rs:346`): its third source is an
/// addend, and `vcc_lo` there is a mask read as data. The plan alone: the translation does not
/// lower `v_div_fmas_*` (`Unsupported`), so there is no module to run.
#[test]
fn div_fmas_with_a_mask_as_its_addend_keeps_the_pairing() {
    let code = program(vec![
        a("v_cmp_gt_u32", None, &[Arg::Code(160), Arg::V(0)]),
        a(
            "v_div_fmas_f32",
            Some(Arg::V(2)),
            &[Arg::Code(128), Arg::Code(128), Arg::S(106)],
        ),
    ]);
    assert!(
        !apart(&code),
        "v_div_fmas_f32 with vcc_lo as its addend: kept paired"
    );
}

/// A carry-in from a compare's `vcc` is the lane's own bit, under GFX10's name for the add
/// (16:01 review, `wave_plan.rs:346`): planned, and the console's.
#[test]
fn a_carry_in_from_a_compare_is_planned_and_matches_the_console() {
    let code = program(vec![
        a("v_cmp_gt_u32", None, &[Arg::Lit(40), Arg::V(0)]),
        a(
            "v_add_co_ci_u32",
            Some(Arg::V(2)),
            &[Arg::Code(128), Arg::V(0)],
        ),
    ]);
    assert_eq!(planned(&code, 64, &options(64)), console(&code, 64));
}

/// The SCC of a mask operation read through `src_scc` (16:01 review, `wave_plan.rs:175`), by a
/// vector and by a scalar move: with `vcc` = lanes 0-31, the console's SCC is 1 in every lane.
#[test]
fn src_scc_after_a_mask_op_is_refused_or_equal_to_the_console() {
    for (name, read) in [
        (
            "v_mov_b32 v2, src_scc",
            vec![a("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(253)])],
        ),
        (
            "s_mov_b32 s10, src_scc",
            vec![
                a("s_mov_b32", Some(Arg::S(10)), &[Arg::Code(253)]),
                a("v_mov_b32", Some(Arg::V(2)), &[Arg::S(10)]),
            ],
        ),
    ] {
        let mut items = vec![
            a("v_cmp_gt_u32", None, &[Arg::Code(160), Arg::V(0)]),
            a("s_and_b64", Some(Arg::S(2)), &[Arg::S(126), Arg::S(106)]),
        ];
        items.extend(read);
        refused_or_console(name, program(items));
    }
}

/// A lane select whose mask is two SGPRs written as data (16:01 review, `wave_plan.rs:236`): on
/// the console lanes 32-63 take the high word, -1; a 32-lane subgroup reads the low word, 0.
#[test]
fn lane_select_of_a_data_pair_is_refused_or_equal_to_the_console() {
    let code = program(vec![
        a("s_mov_b32", Some(Arg::S(4)), &[Arg::Code(128)]),
        a("s_mov_b32", Some(Arg::S(5)), &[Arg::Code(193)]),
        a(
            "v_cndmask_b32",
            Some(Arg::V(2)),
            &[Arg::Code(128), Arg::Code(133), Arg::S(4)],
        ),
    ]);
    refused_or_console("cndmask of s_mov_b32 pair", code);
}

/// A compare's mask whose high word is then overwritten as data (16:01 review,
/// `wave_plan.rs:210`).
#[test]
fn a_mask_half_overwritten_as_data_is_refused_or_equal_to_the_console() {
    let code = program(vec![
        a(
            "v_cmp_gt_u32",
            Some(Arg::S(4)),
            &[Arg::Code(160), Arg::V(0)],
        ),
        a("s_mov_b32", Some(Arg::S(5)), &[Arg::Code(193)]),
        a(
            "v_cndmask_b32",
            Some(Arg::V(2)),
            &[Arg::Code(128), Arg::Code(133), Arg::S(4)],
        ),
    ]);
    refused_or_console("compare, then s_mov_b32 into its high word", code);
}

/// `s_cselect_b64 vcc, -1, 0` writes one mask for the whole wave, so the halves read it as the
/// console does (a stage of the title has it).
#[test]
fn a_uniform_select_into_vcc_is_planned_and_matches_the_console() {
    for (name, cmp) in [("SCC 1", "s_cmp_eq_u32"), ("SCC 0", "s_cmp_lg_u32")] {
        let code = program(vec![
            a(cmp, None, &[Arg::Code(128), Arg::Code(128)]),
            a(
                "s_cselect_b64",
                Some(Arg::S(106)),
                &[Arg::Code(193), Arg::Code(128)],
            ),
            a(
                "v_cndmask_b32",
                Some(Arg::V(2)),
                &[Arg::Code(128), Arg::V(0)],
            ),
        ]);
        assert_eq!(
            planned(&code, 64, &options(64)),
            console(&code, 64),
            "{name}"
        );
    }
}
