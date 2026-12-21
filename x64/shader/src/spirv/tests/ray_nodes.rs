use std::collections::HashMap;

use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
use crate::harness::Mode;
use crate::harness::asm::{Arg, Mods, assemble};

use super::super::ops::{OP_FUNCTION, RADV_ALU_EXT_NAME, RADV_ALU_FADD_RTZ, RADV_ALU_FMUL_RTZ};
use super::super::{
    Addresses, Descriptors, RayNodes, ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv,
};
use super::{S_ENDPGM, assert_spirv_valid, find_ext_inst_word_counts, simt, spirv_insts, words_to_bytes};

pub(super) const LANES: usize = 32;
const RAYS: u32 = 0x1_0000;
const OUT: u32 = 64;
const NODES: u32 = 0x10_0000;
const MISS: u32 = u32::MAX;
const CORNERS: [[usize; 3]; 4] = [[0, 1, 2], [1, 3, 2], [2, 3, 4], [2, 4, 0]];

fn a(name: &str, dst: Arg, src: &[Arg]) -> Vec<u32> {
    assemble(name, Some(dst), src, Mods::default()).unwrap()
}

pub(super) fn program() -> Vec<u8> {
    let mut words = Vec::new();
    for (k, w) in [0, 1 << 31, 0, 8 << 28 | 1 << 24].into_iter().enumerate() {
        words.extend(a("s_mov_b32", Arg::S(8 + k as u8), &[Arg::Lit(w)]));
    }
    words.extend(a(
        "v_lshlrev_b32",
        Arg::V(16),
        &[Arg::Code(128 + 7), Arg::V(0)],
    ));
    words.extend(a("v_add_nc_u32", Arg::V(16), &[Arg::Lit(RAYS), Arg::V(16)]));
    words.extend(a("v_mov_b32", Arg::V(17), &[Arg::Code(128)]));
    for k in 0..11u32 {
        // global_load_dword v[4 + k], v[16:17], off offset:4k
        words.extend([0xDC30_8000 | (4 * k), (4 + k) << 24 | 0x7D << 16 | 16]);
    }
    words.push(0xBF8C_0000);
    words.extend([0xF198_8F01, 0x0002_0004]);
    // global_store_dwordx4 v[16:17], v[0:3], off offset:64
    words.extend([0xDC78_8000 | OUT, 0x007D_0010]);
    words.push(S_ENDPGM);
    words_to_bytes(&words)
}

struct Memory<'a>(&'a HashMap<u64, u32>);

impl Host for Memory<'_> {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
        for (k, byte) in out.iter_mut().enumerate() {
            let at = addr + k as u64;
            *byte = (self.0.get(&(at & !3)).copied().unwrap_or(0) >> (8 * (at & 3))) as u8;
        }
        true
    }

    fn executes_images(&self) -> bool {
        true
    }
}

fn on_the_console(program: &Program, mem: &HashMap<u64, u32>) -> Vec<[u32; 4]> {
    let mut start = Wave::new(0);
    start.s[usize::from(EXEC)] = u32::MAX;
    for (lane, value) in start.v[0][..LANES].iter_mut().enumerate() {
        *value = lane as u32;
    }
    let mut host = Memory(mem);
    let mut machine = Machine::new(program, start, &mut host);
    machine.run().unwrap();
    (0..LANES)
        .map(|lane| std::array::from_fn(|k| machine.wave.v[k][lane]))
        .collect()
}

fn lowered(module: &simt::Module<'_>, mut mem: HashMap<u64, u32>) -> Vec<[u32; 4]> {
    simt::execute(module, LANES, &mut mem);
    (0..LANES)
        .map(|lane| {
            let at = u64::from(RAYS) + 128 * lane as u64 + u64::from(OUT);
            std::array::from_fn(|k| mem[&(at + 4 * k as u64)])
        })
        .collect()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    /// A float of either sign whose magnitude is in [2^lo, 2^(hi + 1)), subnormal below 2^-126.
    fn float(&mut self, lo: i32, hi: i32) -> f32 {
        let e = lo + self.below((hi - lo + 1) as u32) as i32;
        let (sign, m) = (self.next() & 0x8000_0000, self.next() & 0x7F_FFFF);
        let bits = if e >= -126 {
            ((e + 127) as u32) << 23 | m
        } else {
            (1 << 23 | m) >> (-126 - e)
        };
        f32::from_bits(sign | bits)
    }

    fn special(&mut self, x: f32) -> f32 {
        const SPECIAL: [f32; 9] = [
            0.0,
            -0.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            f32::MAX,
            -f32::MAX,
            1.0,
            -1.0,
        ];
        if self.below(4) == 0 {
            SPECIAL[self.below(9) as usize]
        } else {
            x
        }
    }
}

/// A normal f32 as the f16 it truncates to; one too large or too small for an f16 as infinity or 0.
fn half(x: f32) -> u32 {
    let bits = x.to_bits();
    let sign = bits >> 16 & 0x8000;
    let e = (bits >> 23 & 0xFF) as i32 - 127 + 15;
    match e {
        _ if x.is_nan() => 0x7E00,
        31.. => sign | 0x7C00,
        ..=0 => sign,
        _ => sign | (e as u32) << 10 | (bits >> 13 & 0x3FF),
    }
}

pub(super) fn options() -> ShaderOptions {
    ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: false,
        workgroup_size: [LANES as u32, 1, 1],
        target: Target {
            ray_nodes: RayNodes::Lowered,
            descriptors: Descriptors::Indexed,
            addresses: Addresses::Rebased,
            ..Target::default()
        },
        ..ShaderOptions::default()
    }
}

fn rounding(rtz_f32: bool) -> ShaderOptions {
    let options = options();
    ShaderOptions { target: Target { rtz_f32, ..options.target }, ..options }
}

/// One round of rays and nodes, a pair a lane, for a test that runs `program` under another configuration.
pub(super) fn memory() -> HashMap<u64, u32> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut mem = HashMap::new();
    for l in 0..LANES {
        lane(&mut rng, &mut mem, l);
    }
    mem
}

/// A slab's difference or product never falls below 2^-126, where the lowering is not the interpreter's.
fn lane(rng: &mut Rng, mem: &mut HashMap<u64, u32>, lane: usize) -> u32 {
    let scene = rng.below(5);
    let kind = if scene == 4 {
        5
    } else {
        [0, 1, 2, 3, 4, 5, 5, 4, 5, 6][rng.below(10) as usize]
    };
    let (corner, dir) = match scene {
        1 => ((20, 30), (120, 126)),
        2 => ((10, 20), (-130, -120)),
        _ => ((-4, 3), (-6, 2)),
    };
    let value = |rng: &mut Rng, x: f32| if scene == 3 { rng.special(x) } else { x };
    let origin: [f32; 3] = std::array::from_fn(|_| rng.float(-4, 3));
    let mut dir: [f32; 3] = std::array::from_fn(|_| rng.float(dir.0, dir.1));
    let target: [f32; 3] = std::array::from_fn(|_| rng.float(-4, 3));
    let edges: [[f32; 3]; 2] = std::array::from_fn(|_| std::array::from_fn(|_| rng.float(-4, 1)));
    if kind < 4 && scene != 1 && scene != 2 {
        dir = std::array::from_fn(|c| target[c] - origin[c]);
    }
    let inv = dir.map(|d| 1.0 / d);
    let ahead = rng.float(-1, 3).abs();
    let mut tmax = if rng.below(8) == 0 {
        f32::INFINITY
    } else {
        rng.float(-2, 30).abs()
    };

    let mut words: [u32; 32] = std::array::from_fn(|_| rng.next());
    if kind < 4 {
        for w in &mut words[..15] {
            *w = rng.float(-4, 3).to_bits();
        }
        let around = [
            edges[0],
            edges[1],
            std::array::from_fn(|c| -edges[0][c] - edges[1][c]),
        ];
        for (j, &v) in CORNERS[kind as usize].iter().enumerate() {
            for c in 0..3 {
                words[3 * v + c] = (target[c] + around[j][c]).to_bits();
            }
        }
    } else {
        for w in &mut words[..4] {
            *w = if rng.below(5) == 0 {
                MISS
            } else {
                rng.next() >> 1
            };
        }
        for i in 0..4 {
            for c in 0..3 {
                let low = match i {
                    1 if scene == 4 => origin[c] + dir[c] * ahead - rng.float(-4, 1).abs(),
                    0 | 2 => origin[c] - rng.float(-4, 3).abs(),
                    _ => rng.float(corner.0, corner.1),
                };
                let high = low + rng.float(corner.0 - 2, corner.1).abs();
                let (low, high) = if scene != 4 && rng.below(8) == 0 {
                    (high, low)
                } else {
                    (low, high)
                };
                if kind == 5 {
                    words[4 + 6 * i + c] = low.to_bits();
                    words[4 + 6 * i + 3 + c] = high.to_bits();
                } else {
                    for (h, x) in [(0, low), (1, high)] {
                        let at = 16 + 12 * i + 6 * h + 2 * c;
                        words[at / 4] =
                            words[at / 4] & !(0xFFFF << (8 * (at % 4))) | half(x) << (8 * (at % 4));
                    }
                }
            }
        }
    }
    if scene == 4 {
        // The second child's entry distance rounded to nearest, less a step: what it is rounded
        // toward zero when the nearest was away from zero.
        let enter = (0..3)
            .map(|c| {
                let plane =
                    f32::from_bits(words[4 + 6 + 3 * usize::from(inv[c].is_sign_negative()) + c]);
                (plane - origin[c]) * inv[c]
            })
            .fold(f32::NAN, f32::max);
        if enter > 0.0 && enter.is_finite() {
            tmax = f32::from_bits(enter.to_bits() - 1);
        }
    }

    let node = NODES + 128 * lane as u32;
    let ray = [tmax]
        .into_iter()
        .chain(origin)
        .chain(dir)
        .chain(inv)
        .map(|x| value(rng, x).to_bits());
    for (k, w) in [node >> 6 << 3 | kind].into_iter().chain(ray).enumerate() {
        mem.insert(u64::from(RAYS) + 128 * lane as u64 + 4 * k as u64, w);
    }
    for (k, w) in words.into_iter().enumerate() {
        let w = if k < 4 && kind >= 4 {
            w
        } else {
            value(rng, f32::from_bits(w)).to_bits()
        };
        mem.insert(u64::from(node) + 4 * k as u64, w);
    }
    kind
}

#[test]
fn lowered_ray_nodes_write_the_interpreters_words() {
    let code = program();
    for rtz_f32 in [false, true] {
        check_against_the_interpreter(&code, &rounding(rtz_f32));
    }
}

fn check_against_the_interpreter(code: &[u8], options: &ShaderOptions) {
    let words = translate_gfx10_to_spirv(code, options).unwrap().words;
    let program = Program::new(code, false).unwrap();
    let module = simt::prepare(&words);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut hits = HashMap::<u32, usize>::new();
    for round in 0..64 {
        let mut mem = HashMap::new();
        let kinds: Vec<u32> = (0..LANES).map(|l| lane(&mut rng, &mut mem, l)).collect();
        let want = on_the_console(&program, &mem);
        let got = lowered(&module, mem);
        for (l, kind) in kinds.into_iter().enumerate() {
            assert_eq!(got[l], want[l], "round {round}, lane {l}, kind {kind}");
            if want[l][0] != MISS && want[l][0] >> 23 & 0xFF != 0xFF {
                *hits.entry(kind).or_default() += 1;
            }
        }
    }
    for kind in 0..6 {
        assert!(hits.get(&kind).copied().unwrap_or(0) >= 10, "{hits:?}");
    }
}

#[test]
fn lowered_box32_hits_where_a_slab_product_rounds_down_to_tmax() {
    const CHILD: u32 = 0x0000_0105;
    const OPEN: f32 = 1e30;
    let slabs = [
        (0x3f80_0001, 0x3fc0_0000, 0x3fc0_0001),
        (0x3f80_0800, 0x3f80_0c00, 0x3f80_1400),
    ];
    let code = program();
    let mut mem = HashMap::new();
    let mut hit = Vec::new();
    for lane in 0..LANES {
        let (plane, inv, product) = slabs[lane / 2 % 2];
        let (plane, inv) = (f32::from_bits(plane), f32::from_bits(inv));
        assert!(f64::from(plane) * f64::from(inv) > f64::from(f32::from_bits(product)));
        assert_eq!((plane * inv).to_bits(), product + 1);
        hit.push(lane % 2 == 0);
        let tmax = f32::from_bits(product - (lane % 2) as u32);
        let node = NODES + 128 * lane as u32;
        let ray = [tmax, 0.0, 0.0, 0.0, 1.0 / inv, 1.0, 1.0, inv, 1.0, 1.0];
        for (k, w) in [node >> 6 << 3 | 5]
            .into_iter()
            .chain(ray.map(f32::to_bits))
            .enumerate()
        {
            mem.insert(u64::from(RAYS) + 128 * lane as u64 + 4 * k as u64, w);
        }
        let corners = [plane, -OPEN, -OPEN, OPEN, OPEN, OPEN];
        for (k, w) in [CHILD, MISS, MISS, MISS]
            .into_iter()
            .chain(corners.map(f32::to_bits))
            .chain([0; 22])
            .enumerate()
        {
            mem.insert(u64::from(node) + 4 * k as u64, w);
        }
    }
    let want = on_the_console(&Program::new(&code, false).unwrap(), &mem);
    for rtz_f32 in [false, true] {
        let words = translate_gfx10_to_spirv(&code, &rounding(rtz_f32)).unwrap().words;
        let got = lowered(&simt::prepare(&words), mem.clone());
        for (l, &hit) in hit.iter().enumerate() {
            let first = if hit { CHILD } else { MISS };
            assert_eq!(want[l], [first, MISS, MISS, MISS], "lane {l}");
            assert_eq!(got[l], want[l], "rtz_f32 {rtz_f32}, lane {l}");
        }
    }
}

/// Six slab distances a child, each one add and one multiply of the card's where it rounds toward zero itself.
#[test]
fn lowered_boxes_use_the_cards_rounding_only_where_the_driver_has_it() {
    let code = program();
    let custom = |options: &ShaderOptions| {
        let module = translate_gfx10_to_spirv(&code, options).unwrap();
        let mut found = find_ext_inst_word_counts(&module.words, RADV_ALU_EXT_NAME);
        found.sort_unstable();
        (found, module)
    };
    let (found, native) = custom(&rounding(true));
    assert_eq!(found, [[(RADV_ALU_FADD_RTZ, 7); 6], [(RADV_ALU_FMUL_RTZ, 7); 6]].concat());
    let (found, portable) = custom(&rounding(false));
    assert!(found.is_empty(), "{found:?}");
    assert!(native.words.len() < portable.words.len());

    let (found, stripped) = custom(&ShaderOptions { strip_custom_ext_for_validation: true, ..rounding(true) });
    assert!(found.is_empty(), "{found:?}");
    assert_spirv_valid(&stripped.as_bytes());
}

/// The harness has no function to call: the intersection, its loop over a box's children
/// included, is written into the entry function, and validates there as it does in its own.
#[test]
fn lowered_ray_nodes_validate_inline_in_the_harness() {
    // image_bvh64_intersect_ray v[0:3], v[4:15], s[8:11], then image_bvh_intersect_ray v[0:3], v[4:14].
    for intersect in [0xF19C_8F01, 0xF198_8F01] {
        let code = words_to_bytes(&[intersect, 0x0002_0004, S_ENDPGM]);
        let called = ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                ray_nodes: RayNodes::Lowered,
                ..Target::default()
            },
            ..ShaderOptions::default()
        };
        let inline = ShaderOptions {
            harness: Some(Mode::default()),
            ..called.clone()
        };
        for (options, functions) in [(called, 2), (inline, 1)] {
            let compiled = translate_gfx10_to_spirv(&code, &options).unwrap();
            let count = spirv_insts(&compiled.words)
                .iter()
                .filter(|i| i.0 == OP_FUNCTION)
                .count();
            assert_eq!(count, functions, "{:?}", options.harness);
            assert_spirv_valid(&compiled.as_bytes());
        }
    }
}

#[test]
fn lowered_ray_nodes_vectorizes_node_loads_into_aligned_uvec4() {
    use super::{
        MEM_ACCESS_ALIGNED, OP_FUNCTION_END, OP_LOAD, OP_NAME, OP_STORE, OP_TYPE_INT,
        OP_TYPE_VECTOR, OP_VARIABLE, SC_FUNCTION,
    };
    let code = words_to_bytes(&[0xF19C_8F01, 0x0002_0004, S_ENDPGM]);
    let opts = ShaderOptions {
        stage: ShaderStage::Compute,
        target: Target {
            ray_nodes: RayNodes::Lowered,
            descriptors: Descriptors::Indexed,
            addresses: Addresses::Rebased,
            ..Target::default()
        },
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &opts).unwrap();
    assert_spirv_valid(&compiled.as_bytes());
    let insts = spirv_insts(&compiled.words);
    let u32_ty = insts
        .iter()
        .find_map(|&(op, a)| (op == OP_TYPE_INT && a.len() == 3 && a[1] == 32 && a[2] == 0).then_some(a[0]))
        .expect("u32 type present");
    let uvec4_ty = insts
        .iter()
        .find_map(|&(op, a)| {
            (op == OP_TYPE_VECTOR && a.len() == 3 && a[1] == u32_ty && a[2] == 4).then_some(a[0])
        })
        .expect("uvec4 type present");
    let helper_id = insts
        .iter()
        .find_map(|&(op, a)| {
            if op != OP_NAME || a.len() < 2 {
                return None;
            }
            let bytes: Vec<u8> = a[1..]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .take_while(|&b| b != 0)
                .collect();
            (bytes == b"ray_nodes_intersect").then_some(a[0])
        })
        .expect("ray_nodes_intersect helper present");
    let mut in_fn = false;
    let mut uvec4_aligned16_loads = 0usize;
    let mut scalar_aligned_loads = 0usize;
    let mut function_vars = 0usize;
    let mut stores = 0usize;
    for &(op, a) in &insts {
        if op == OP_FUNCTION && a[1] == helper_id {
            in_fn = true;
        } else if in_fn && op == OP_FUNCTION_END {
            break;
        } else if in_fn && op == OP_VARIABLE && a.get(2) == Some(&SC_FUNCTION) {
            function_vars += 1;
        } else if in_fn && op == OP_STORE {
            stores += 1;
        } else if in_fn && op == OP_LOAD {
            let aligned_16 = a.get(3) == Some(&MEM_ACCESS_ALIGNED) && a.get(4) == Some(&16);
            if a[0] == uvec4_ty && aligned_16 {
                uvec4_aligned16_loads += 1;
            } else if a[0] == u32_ty && a.get(3) == Some(&MEM_ACCESS_ALIGNED) {
                scalar_aligned_loads += 1;
            }
        }
    }
    assert_eq!(
        uvec4_aligned16_loads, 11,
        "expected 4+3+4 vectorized uvec4 Aligned 16 node loads"
    );
    assert_eq!(
        scalar_aligned_loads, 0,
        "expected zero scalar PhysicalStorageBuffer node loads inside ray_nodes_intersect"
    );
    assert_eq!(
        function_vars, 0,
        "expected zero Function OpVariables inside ray_nodes_intersect"
    );
    assert_eq!(
        stores, 0,
        "expected zero OpStores inside ray_nodes_intersect"
    );
}

#[test]
fn rdna1_boxes_preserve_traversal_order_with_static_children_and_unsigned_keys() {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use super::super::ops::{OP_LOGICAL_EQUAL, OP_VECTOR_EXTRACT_DYNAMIC};
    use super::super::HostGfx;
    use super::count_op;

    let code = program();
    let mut opts = rounding(true);
    opts.target.gfx = HostGfx::Gfx10_1;
    let mut keys = std::collections::BTreeSet::new();
    let mut shapes = Vec::new();
    let mem = memory();
    let want = on_the_console(&Program::new(&code, false).unwrap(), &mem);
    for unroll in [false, true] {
        for sort in [false, true] {
            opts.target.rdna1_box_unroll = unroll;
            opts.target.rdna1_box_keys = sort;
            let words = translate_gfx10_to_spirv(&code, &opts).unwrap().words;
            let mut h = DefaultHasher::new();
            opts.hash(&mut h);
            keys.insert(h.finish());
            shapes.push((count_op(&words, OP_VECTOR_EXTRACT_DYNAMIC) == 0, count_op(&words, OP_LOGICAL_EQUAL) == 0));
            assert_eq!(lowered(&simt::prepare(&words), mem.clone()), want, "unroll={unroll} sort={sort}");
            let stripped = ShaderOptions { strip_custom_ext_for_validation: true, ..opts.clone() };
            assert_spirv_valid(&translate_gfx10_to_spirv(&code, &stripped).unwrap().as_bytes());
        }
    }
    assert_eq!(shapes, [(false, false), (false, true), (true, false), (true, true)]);
    assert_eq!(keys.len(), 4, "different box programs must not share a translation key");
}

#[test]
fn rdna1_boxes_infinite_hits_sort_before_misses_and_zeroes_stay_tied() {
    use super::super::HostGfx;

    let mut opts = rounding(true);
    opts.target.gfx = HostGfx::Gfx10_1;
    let mut mem = HashMap::new();
    for lane in 0..LANES {
        let node = NODES + 128 * lane as u32;
        let inf = f32::INFINITY;
        let ray = [inf, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
        let index = lane % 4;
        let mut children = [MISS, 0x105, 0x205, 0x305];
        let mut lows = [0.0, inf, -0.0, 0.0];
        children.rotate_left(index);
        lows.rotate_left(index);
        for (k, w) in [node >> 6 << 3 | 5].into_iter().chain(ray.map(f32::to_bits)).enumerate() {
            mem.insert(u64::from(RAYS) + 128 * lane as u64 + 4 * k as u64, w);
        }
        let bounds = lows.into_iter().flat_map(|x| [x, -1.0, -1.0, inf, inf, inf].map(f32::to_bits));
        for (k, w) in children.into_iter().chain(bounds).enumerate() {
            mem.insert(u64::from(node) + 4 * k as u64, w);
        }
    }
    let code = program();
    let want = on_the_console(&Program::new(&code, false).unwrap(), &mem);
    assert!(want.iter().all(|w| w[2..] == [0x105, MISS]));
    let words = translate_gfx10_to_spirv(&code, &opts).unwrap().words;
    assert_eq!(lowered(&simt::prepare(&words), mem), want);
}

/// Lowered ray-triangle tests for the gfx10.1 card: the shape tests fail until its triangle path is
/// cheaper, the bit-equality tests (guards) hold before and after.
mod rdna1_triangles {
    use std::collections::{HashMap, HashSet};

    use super::*;
    use super::super::super::ops::*;
    use super::super::super::HostGfx;

    const IDS: u32 = 0xB14E_27D8;
    const INF: f32 = f32::INFINITY;
    // Dominant x, y and z, each with both signs; every z is non-zero so the ray crosses the z = 0 plane.
    const DIRS: [[f32; 3]; 8] = [
        [3.0, 1.0, 2.0],
        [-3.0, 2.0, -1.0],
        [1.0, 3.0, -2.0],
        [-2.0, -3.0, 1.0],
        [1.0, -2.0, 3.0],
        [0.0, 0.0, 1.0],
        [-1.0, 2.0, -3.0],
        [0.0, 0.0, -1.0],
    ];
    const V: [[f32; 3]; 5] = [
        [0.0, 0.0, 0.0],
        [4.0, 0.0, 0.0],
        [0.0, 4.0, 0.0],
        [4.0, 4.0, 0.0],
        [-4.0, 6.0, 0.0],
    ];

    #[derive(Clone)]
    struct Row {
        name: String,
        kind: u32,
        verts: [[f32; 3]; 5],
        origin: [f32; 3],
        dir: [f32; 3],
        /// Where the ray meets the triangle's plane, when that is the point of the row.
        aim: [f32; 3],
        /// Whether the interpreter must hit or miss it, when the row is not a tie.
        expect: Option<bool>,
    }

    fn sum(a: [f32; 3], b: [f32; 3], s: f32) -> [f32; 3] {
        std::array::from_fn(|c| a[c] + s * b[c])
    }

    fn through(name: String, kind: u32, verts: [[f32; 3]; 5], aim: [f32; 3], dir: [f32; 3]) -> Row {
        Row { name, kind, verts, origin: sum(aim, dir, -2.0), dir, aim, expect: None }
    }

    fn centroid(row: &Row) -> [f32; 3] {
        let [a, b, c] = CORNERS[row.kind as usize].map(|v| row.verts[v]);
        std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0)
    }

    /// For every kind: its three corners and three edge midpoints, with all eight directions.
    fn on_edge_rows() -> Vec<Row> {
        let mut rows = Vec::new();
        for kind in 0..4u32 {
            let [a, b, c] = CORNERS[kind as usize].map(|v| V[v]);
            let mut points = vec![("corner", a), ("corner", b), ("corner", c)];
            points.extend([("edge", sum(a, sum(b, a, -1.0), 0.5)), ("edge", sum(b, sum(c, b, -1.0), 0.5)), ("edge", sum(c, sum(a, c, -1.0), 0.5))]);
            for (n, (what, at)) in points.into_iter().enumerate() {
                for (d, dir) in DIRS.into_iter().enumerate() {
                    rows.push(through(format!("kind {kind} {what} {n} dir {d}"), kind, V, at, dir));
                }
            }
        }
        rows
    }

    /// The two triangles of a pair, back to back, for rays through three points of their shared edge.
    fn pair_rows() -> Vec<Row> {
        let mut rows = Vec::new();
        for (first, (p, q)) in [(0u32, (V[1], V[2])), (2, (V[2], V[4]))] {
            for t in [0.25, 0.5, 0.75] {
                let at = sum(p, sum(q, p, -1.0), t);
                for (d, dir) in DIRS.into_iter().enumerate() {
                    for kind in [first, first + 1] {
                        rows.push(through(format!("pair {first} t {t} dir {d} kind {kind}"), kind, V, at, dir));
                    }
                }
            }
        }
        rows
    }

    fn degenerate_and_odd_rows() -> Vec<Row> {
        let nan = f32::NAN;
        let mut rows = Vec::new();
        for (d, dir) in DIRS.into_iter().enumerate() {
            for (what, at, expect) in [
                ("inside", [1.0, 1.0, 0.0], Some(true)),
                ("inside near", [0.25, 0.5, 0.0], Some(true)),
                ("outside", [3.0, 3.0, 0.0], Some(false)),
                ("outside left", [-1.0, 1.0, 0.0], Some(false)),
                ("outside below", [1.0, -1.0, 0.0], Some(false)),
            ] {
                let mut row = through(format!("{what} dir {d}"), 0, V, at, dir);
                row.expect = expect;
                rows.push(row);
            }
        }
        let flat = [[0.0, 0.0, 0.0]; 5];
        let line = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [4.0, 0.0, 0.0], [1.0, 0.0, 0.0], [3.0, 0.0, 0.0]];
        let twin = [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [4.0, 4.0, 0.0], [0.0, 4.0, 0.0]];
        for (what, verts) in [("point", flat), ("line", line), ("twin", twin)] {
            for kind in [0, 1, 2, 3] {
                for at in [[2.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 0.0, 0.0]] {
                    rows.push(through(format!("{what} kind {kind} at {at:?}"), kind, verts, at, DIRS[0]));
                }
            }
        }
        let on = |name: &str, origin: [f32; 3], dir: [f32; 3]| Row { name: name.into(), kind: 0, verts: V, origin, dir, aim: origin, expect: None };
        rows.extend([
            on("origin nan x", [nan, 1.0, -2.0], [0.0, 0.0, 1.0]),
            on("origin nan z", [1.0, 1.0, nan], [1.0, 2.0, 3.0]),
            on("origin inf", [INF, 1.0, -2.0], [0.0, 0.0, 1.0]),
            on("origin -inf", [1.0, -INF, -2.0], [1.0, 2.0, 3.0]),
            on("dir nan", [1.0, 1.0, -2.0], [nan, 0.0, 1.0]),
            on("dir nan z", [1.0, 1.0, -2.0], [0.0, 1.0, nan]),
            on("dir inf", [1.0, 1.0, -2.0], [INF, 0.0, 1.0]),
            on("dir -inf z", [1.0, 1.0, -2.0], [0.0, 1.0, -INF]),
            on("dir zero", [1.0, 1.0, -2.0], [0.0, 0.0, 0.0]),
            on("in plane", [-2.0, 1.0, 0.0], [1.0, 0.0, 0.0]),
            on("in plane diagonal", [-2.0, -2.0, 0.0], [1.0, 1.0, 0.0]),
            on("away", [1.0, 1.0, 2.0], [0.0, 0.0, 1.0]),
        ]);
        rows
    }

    fn memory_of(rows: &[Row]) -> HashMap<u64, u32> {
        let mut mem = HashMap::new();
        for lane in 0..LANES {
            let row = rows.get(lane).unwrap_or(&rows[0]);
            let node = NODES + 128 * lane as u32;
            let inv = row.dir.map(|d| 1.0 / d);
            let ray = [INF].into_iter().chain(row.origin).chain(row.dir).chain(inv).map(f32::to_bits);
            for (k, w) in [node >> 6 << 3 | row.kind].into_iter().chain(ray).enumerate() {
                mem.insert(u64::from(RAYS) + 128 * lane as u64 + 4 * k as u64, w);
            }
            let words = row.verts.iter().flatten().map(|x| x.to_bits()).chain([IDS]).chain([0; 16]);
            for (k, w) in words.enumerate() {
                mem.insert(u64::from(node) + 4 * k as u64, w);
            }
        }
        mem
    }

    fn console(rows: &[Row]) -> Vec<[u32; 4]> {
        let program = Program::new(&super::program(), false).unwrap();
        rows.chunks(LANES)
            .flat_map(|chunk| on_the_console(&program, &memory_of(chunk))[..chunk.len()].to_vec())
            .collect()
    }

    fn on_the_card(rows: &[Row], options: &ShaderOptions) -> Vec<[u32; 4]> {
        let words = translate_gfx10_to_spirv(&super::program(), options).unwrap().words;
        let module = simt::prepare(&words);
        rows.chunks(LANES)
            .flat_map(|chunk| lowered(&module, memory_of(chunk))[..chunk.len()].to_vec())
            .collect()
    }

    fn hit(word: [u32; 4]) -> bool {
        word[0] >> 23 & 0xFF != 0xFF
    }

    fn card(rtz_f32: bool, gfx: HostGfx) -> ShaderOptions {
        let mut options = rounding(rtz_f32);
        options.target.gfx = gfx;
        options
    }

    /// Every row's words from the lowering against the interpreter's, every mismatch reported.
    fn assert_the_same_words(rows: &[Row], rtz_f32: bool) {
        let want = console(rows);
        let got = on_the_card(rows, &card(rtz_f32, HostGfx::Gfx10_1));
        let bad: Vec<String> = rows
            .iter()
            .enumerate()
            .filter(|&(l, _)| got[l] != want[l])
            .map(|(l, r)| format!("{}: got {:x?}, want {:x?}", r.name, got[l], want[l]))
            .collect();
        assert!(bad.is_empty(), "rtz_f32 {rtz_f32}: {} of {} rows differ:\n{}", bad.len(), rows.len(), bad.join("\n"));
    }

    #[test]
    fn rdna1_rays_on_edges_and_corners_equal_the_interpreter_bit_for_bit() {
        let rows: Vec<Row> = on_edge_rows().into_iter().chain(pair_rows()).collect();
        // Moved a quarter of the way to the centroid the ray hits, a quarter away it misses: the row is on the edge.
        let nudged = |s: f32| -> Vec<Row> {
            rows.iter()
                .map(|r| {
                    let mut r = r.clone();
                    r.origin = sum(r.origin, sum(centroid(&r), r.aim, -1.0), s);
                    r
                })
                .collect()
        };
        let (inward, outward) = (console(&nudged(0.25)), console(&nudged(-0.25)));
        let loose: Vec<&str> = rows
            .iter()
            .enumerate()
            .filter(|&(l, _)| !hit(inward[l]) || hit(outward[l]))
            .map(|(_, r)| r.name.as_str())
            .collect();
        assert!(loose.is_empty(), "not on an edge: {loose:?}");
        let tied = console(&rows);
        let hits = tied.iter().filter(|&&w| hit(w)).count();
        assert!(hits > rows.len() / 4 && hits < rows.len() * 3 / 4, "{hits} of {} rows hit", rows.len());
        let (start, pairs) = (on_edge_rows().len(), pair_rows().len());
        for k in (start..start + pairs).step_by(2) {
            assert!(hit(tied[k]) != hit(tied[k + 1]), "{}: exactly one triangle of the pair owns the edge", rows[k].name);
        }
        for rtz_f32 in [true, false] {
            assert_the_same_words(&rows, rtz_f32);
        }
    }

    #[test]
    fn rdna1_inside_outside_degenerate_and_non_finite_rays_equal_the_interpreter() {
        let rows = degenerate_and_odd_rows();
        let want = console(&rows);
        for (l, r) in rows.iter().enumerate() {
            if let Some(expect) = r.expect {
                assert_eq!(hit(want[l]), expect, "{}", r.name);
            }
        }
        for rtz_f32 in [true, false] {
            assert_the_same_words(&rows, rtz_f32);
        }
    }

    #[test]
    fn rdna1_all_four_triangle_kinds_with_distinct_vertices_equal_the_interpreter() {
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let mut rows = Vec::new();
        for n in 0..96 {
            let kind = n % 4;
            let verts: [[f32; 3]; 5] = std::array::from_fn(|_| std::array::from_fn(|_| rng.float(-4, 3)));
            let mut row = through(format!("random {n} kind {kind}"), kind, verts, [0.0; 3], [0.0; 3]);
            let at = centroid(&row);
            row.origin = std::array::from_fn(|_| rng.float(-4, 3));
            row.dir = sum(at, row.origin, -1.0);
            row.aim = at;
            rows.push(row);
        }
        let want = console(&rows);
        for kind in 0..4 {
            let hits = rows.iter().zip(&want).filter(|(r, w)| r.kind == kind && hit(**w)).count();
            assert!(hits >= 20, "kind {kind}: {hits} hits");
        }
        for rtz_f32 in [true, false] {
            assert_the_same_words(&rows, rtz_f32);
        }
    }

    fn name_of(id: u32, insts: &[(u32, &[u32])]) -> Option<Vec<u8>> {
        insts.iter().find_map(|&(op, a)| {
            (op == OP_NAME && a.len() >= 2 && a[0] == id)
                .then(|| a[1..].iter().flat_map(|w| w.to_le_bytes()).take_while(|&b| b != 0).collect())
        })
    }

    /// The instructions of the helper function ray_nodes_intersect.
    fn helper<'a>(insts: &[(u32, &'a [u32])]) -> Vec<(u32, &'a [u32])> {
        let id = insts
            .iter()
            .find_map(|&(op, a)| (op == OP_NAME && name_of(a[0], insts).as_deref() == Some(b"ray_nodes_intersect")).then_some(a[0]))
            .expect("ray_nodes_intersect helper present");
        let start = insts.iter().position(|&(op, a)| op == OP_FUNCTION && a[1] == id).expect("helper body");
        let len = insts[start..].iter().position(|&(op, _)| op == OP_FUNCTION_END).unwrap();
        insts[start..start + len].to_vec()
    }

    fn vector_of(insts: &[(u32, &[u32])], n: u32) -> Option<u32> {
        let u32_ty = insts
            .iter()
            .find_map(|&(op, a)| (op == OP_TYPE_INT && a.len() == 3 && a[1] == 32 && a[2] == 0).then_some(a[0]))?;
        insts
            .iter()
            .find_map(|&(op, a)| (op == OP_TYPE_VECTOR && a.len() == 3 && a[1] == u32_ty && a[2] == n).then_some(a[0]))
    }

    /// (uvec4 Aligned 16 loads, uvec3 loads, uvec3 loads not Aligned 4, u32 Aligned loads) in the helper.
    fn loads(gfx: HostGfx, rtz_f32: bool) -> (usize, usize, usize, usize) {
        let compiled = translate_gfx10_to_spirv(&super::program(), &card(rtz_f32, gfx)).unwrap();
        let insts = spirv_insts(&compiled.words);
        let (uvec4, uvec3) = (vector_of(&insts, 4), vector_of(&insts, 3));
        let u32_ty = insts
            .iter()
            .find_map(|&(op, a)| (op == OP_TYPE_INT && a.len() == 3 && a[1] == 32 && a[2] == 0).then_some(a[0]));
        let mut out = (0, 0, 0, 0);
        for (op, a) in helper(&insts) {
            if op != OP_LOAD {
                continue;
            }
            let aligned = |n| a.get(3) == Some(&MEM_ACCESS_ALIGNED) && a.get(4) == Some(&n);
            if Some(a[0]) == uvec4 && aligned(16) {
                out.0 += 1;
            } else if Some(a[0]) == uvec3 {
                out.1 += 1;
                out.2 += usize::from(!aligned(4));
            } else if Some(a[0]) == u32_ty && a.get(3) == Some(&MEM_ACCESS_ALIGNED) {
                out.3 += 1;
            }
        }
        out
    }

    #[test]
    fn rdna1_triangle_nodes_load_three_corners_and_the_id_word() {
        for rtz_f32 in [true, false] {
            let old = loads(HostGfx::Gfx10_3, rtz_f32);
            let new = loads(HostGfx::Gfx10_1, rtz_f32);
            assert_eq!(old.0, 11, "the gfx10.3 loads are the reference");
            assert_eq!(new.0, old.0 - 4, "rtz_f32 {rtz_f32}: the four uvec4 triangle loads are gone: {new:?}");
            assert_eq!(new.1, old.1 + 3, "rtz_f32 {rtz_f32}: three uvec3 corner loads: {new:?}");
            assert_eq!(new.2, 0, "rtz_f32 {rtz_f32}: every corner load is Aligned 4: {new:?}");
            assert_eq!(new.3, old.3 + 1, "rtz_f32 {rtz_f32}: one u32 load for the ids: {new:?}");
        }
    }

    #[test]
    fn other_hardware_and_the_harness_keep_the_four_uvec4_triangle_loads() {
        for gfx in [HostGfx::Gfx10_3, HostGfx::Gfx11, HostGfx::Gfx12] {
            assert_eq!(loads(gfx, true), (11, 0, 0, 0), "{gfx:?}");
        }
        let code = words_to_bytes(&[0xF19C_8F01, 0x0002_0004, S_ENDPGM]);
        let inline = |gfx| {
            let mut options = ShaderOptions {
                stage: ShaderStage::Compute,
                harness: Some(Mode::default()),
                target: Target { ray_nodes: RayNodes::Lowered, ..Target::default() },
                ..ShaderOptions::default()
            };
            options.target.gfx = gfx;
            translate_gfx10_to_spirv(&code, &options).unwrap().words
        };
        assert_eq!(inline(HostGfx::Gfx10_1), inline(HostGfx::Gfx10_3));
    }

    fn is_zero(id: u32, constants: &HashMap<u32, Vec<u32>>, ops: &HashMap<u32, u32>) -> bool {
        match (ops.get(&id), constants.get(&id)) {
            (Some(&OP_CONSTANT), Some(v)) => v[0] == 0,
            (Some(&OP_CONSTANT_COMPOSITE), Some(v)) => v.iter().all(|&c| is_zero(c, constants, ops)),
            _ => false,
        }
    }

    /// (float operations every triangle node executes, conditions of the branches it takes on the way).
    fn unconditional_float_ops(gfx: HostGfx, rtz_f32: bool) -> (usize, Vec<bool>) {
        let compiled = translate_gfx10_to_spirv(&super::program(), &card(rtz_f32, gfx)).unwrap();
        let insts = spirv_insts(&compiled.words);
        let mut constants = HashMap::new();
        let mut const_ops = HashMap::new();
        for &(op, a) in &insts {
            if op == OP_CONSTANT || op == OP_CONSTANT_COMPOSITE {
                constants.insert(a[1], a[2..].to_vec());
                const_ops.insert(a[1], op);
            }
        }
        let body = helper(&insts);
        let mut defs: HashMap<u32, (u32, &[u32])> = HashMap::new();
        let mut blocks: HashMap<u32, (usize, Option<u32>, u32, Vec<u32>)> = HashMap::new();
        let (mut label, mut floats, mut merge, mut order) = (0, 0, None, Vec::new());
        const FLOAT_OPS: [u32; 5] = [OP_F_ADD, OP_F_SUB, OP_F_MUL, OP_F_NEGATE, OP_F_ORD_EQUAL];
        for &(op, a) in &body {
            match op {
                OP_LABEL => (label, floats, merge) = (a[0], 0, None),
                OP_SELECTION_MERGE | OP_LOOP_MERGE => merge = Some(a[0]),
                OP_BRANCH | OP_BRANCH_CONDITIONAL => {
                    order.push(label);
                    blocks.insert(label, (floats, merge, op, a.to_vec()));
                }
                _ => {
                    if (FLOAT_OPS.contains(&op) || (OP_F_ORD_EQUAL..=OP_F_UNORD_GREATER_THAN_EQUAL).contains(&op)) && a.len() >= 3 {
                        floats += 1;
                    }
                    if op != OP_STORE && a.len() >= 2 {
                        defs.insert(a[1], (op, a));
                    }
                }
            }
        }
        let outer = order
            .iter()
            .map(|l| &blocks[l])
            .find(|b| b.2 == OP_BRANCH_CONDITIONAL && defs.get(&b.3[0]).is_some_and(|d| d.0 == OP_U_LESS_THAN))
            .expect("the branch on kind < 4");
        let (stop, mut cur) = (outer.1.expect("merge of the kind branch"), outer.3[1]);
        let (mut total, mut tied) = (0, Vec::new());
        for _ in 0..blocks.len() + 1 {
            if cur == stop {
                break;
            }
            let (n, merge, op, a) = &blocks[&cur];
            total += n;
            if *op == OP_BRANCH {
                cur = a[0];
                continue;
            }
            // Whether the condition is built from a float comparison of something against zero.
            let (mut seen, mut stack, mut found) = (HashSet::new(), vec![a[0]], false);
            while let Some(id) = stack.pop() {
                if !seen.insert(id) {
                    continue;
                }
                let Some(&(op, d)) = defs.get(&id) else { continue };
                if (OP_F_ORD_EQUAL..=OP_F_UNORD_GREATER_THAN_EQUAL).contains(&op) && d.len() >= 4 {
                    found |= is_zero(d[2], &constants, &const_ops) || is_zero(d[3], &constants, &const_ops);
                }
                stack.extend(d[2..].iter().copied());
            }
            tied.push(found);
            cur = merge.expect("a selection merge");
        }
        (total, tied)
    }

    #[test]
    fn rdna1_tie_break_arithmetic_sits_behind_a_test_of_u_v_w_against_zero() {
        for rtz_f32 in [true, false] {
            let (old, old_branches) = unconditional_float_ops(HostGfx::Gfx10_3, rtz_f32);
            let (new, branches) = unconditional_float_ops(HostGfx::Gfx10_1, rtz_f32);
            let mut stripped = card(rtz_f32, HostGfx::Gfx10_1);
            stripped.strip_custom_ext_for_validation = true;
            assert_spirv_valid(&translate_gfx10_to_spirv(&super::program(), &stripped).unwrap().as_bytes());
            assert!(old > 40 && old_branches.iter().all(|&b| !b), "the gfx10.3 path is the reference: {old} ops, {old_branches:?}");
            assert!(new + 10 <= old, "rtz_f32 {rtz_f32}: {new} unconditional float ops on gfx10.1, {old} on gfx10.3");
            assert!(branches.contains(&true), "rtz_f32 {rtz_f32}: no branch on a comparison with zero: {branches:?}");
        }
    }
}
