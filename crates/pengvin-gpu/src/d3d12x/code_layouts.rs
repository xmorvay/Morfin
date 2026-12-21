//! D31: the input layouts the title's own code makes from constants, for the vertex shaders no
//! technique of the UI's table draws. A shader with a layout from a pipeline of the archive is
//! tried with them too: the title may draw it with another.
//!
//! The title makes every vertex declaration with one function, called with an array of packed
//! elements and their count. Most callers pass constants. They are read by following constants
//! through each function's code; the function is the one call target that is given
//! such arrays again and again ([`declaration`]). Nothing is known by address, and a binary with no
//! such function, or more than one, gives no layouts.
//!
//! The code does not say which shader a declaration is for, so a vertex file is built with each one
//! that feeds it ([`passes`]): a closed set of layouts the title makes, and not all of them drawn.
//! A layout made from data at run time (a mesh's) is not among them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};
use pengvin_shader::linkage::{InputElement, vertex_format_bytes};

use super::shipped::{Pass, collect_chunks, signature_rows};
use super::ui_layouts::{Image, SEMANTICS, binary, supplies};

/// A call target with fewer different declarations of two elements or more is taken for chance.
const FEWEST: usize = 4;
const MOST_ELEMENTS: u64 = 16;

/// What [`read`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    pub layouts: Vec<Vec<InputElement>>,
    /// Calls of the function, and those of them whose array is not constants.
    pub calls: usize,
    pub unread: usize,
}

/// The elements packed in `words`, if they are a vertex declaration: semantic (bits 0-2), index
/// (3-6), DXGI format (7-12), byte offset (13-19) and slot (20-23), with the semantic and index
/// again in bits 26-30 and each slot's elements one after the other from 0.
fn declaration(words: &[u32]) -> Option<Vec<InputElement>> {
    let mut ends = [0u32; 16];
    let mut seen = HashSet::new();
    words
        .iter()
        .map(|&w| {
            let (semantic, index, format, offset, slot) = (w & 7, w >> 3 & 15, w >> 7 & 63, w >> 13 & 127, w >> 20 & 15);
            let again = if semantic == 7 || index < 4 { (semantic << 28).wrapping_add(index << 26) } else { 7 << 28 };
            let end = &mut ends[slot as usize];
            if w & 0xff00_0000 != again || offset != *end || !seen.insert((semantic, index)) {
                return None;
            }
            *end += vertex_format_bytes(format)?;
            Some(InputElement { name: SEMANTICS[semantic as usize].to_vec(), index, format, slot, offset, per_instance: false, step: 0 })
        })
        .collect()
}

/// An address as a base and an offset from it. Base 0 is address 0; every other base is a value
/// the code does not show, as a stack pointer.
type Place = (u32, i64);
type Bytes = [u8; 32];

#[derive(Clone, Copy)]
struct Store {
    place: Place,
    /// [`FROM`] for a write of unknown reach that starts at or after `place`.
    len: usize,
    /// None where the stored value is not a constant.
    bytes: Option<Bytes>,
}

/// The length of a write through an index or a count: somewhere from its address on.
const FROM: usize = usize::MAX;

/// What the code walked so far has made of registers and memory. Memory reached through two different
/// bases is taken for two different places.
struct State<'a> {
    image: &'a Image<'a>,
    /// A register's value, a constant being an offset from base 0.
    gpr: [Option<Place>; 16],
    vector: [Option<Bytes>; 32],
    stores: Vec<Store>,
    /// The writes of the last step, for [`walk`]'s caller: each store, and each write of unknown
    /// reach from an address of base 0.
    written: Vec<Store>,
    bases: u32,
    info: InstructionInfoFactory,
}

/// The number of a general register `r` is the low part of.
fn low_gpr(r: Register) -> Option<usize> {
    (r.is_gpr() && !matches!(r, Register::AH | Register::BH | Register::CH | Register::DH)).then(|| r.full_register().number())
}

fn le_bytes(value: i64, len: usize) -> Bytes {
    let mut out = [0; 32];
    out[..len.min(8)].copy_from_slice(&value.to_le_bytes()[..len.min(8)]);
    out
}

impl<'a> State<'a> {
    fn new(image: &'a Image<'a>) -> Self {
        Self { image, gpr: [None; 16], vector: [None; 32], stores: Vec::new(), written: Vec::new(), bases: 0, info: InstructionInfoFactory::new() }
    }

    fn put(&mut self, store: Store) {
        self.stores.push(store);
        self.written.push(store);
    }

    /// A write the walk cannot place (through an index, a count or a segment) may be to any
    /// memory: nothing stored before it is known any more. `from` is where it starts, where
    /// that is an address of base 0.
    fn write_somewhere(&mut self, from: Option<u64>) {
        self.stores.clear();
        if let Some(from) = from {
            self.written.push(Store { place: (0, from as i64), len: FROM, bytes: None });
        }
    }

    /// The address `base` + `displacement` where it is one of base 0.
    fn fixed(&self, base: Register, displacement: u64) -> Option<u64> {
        match base {
            Register::None | Register::RIP => Some(displacement),
            r => match self.gpr[low_gpr(r).filter(|_| r.size() == 8)?]? {
                (0, at) => Some((at as u64).wrapping_add(displacement)),
                _ => None,
            },
        }
    }

    fn forget(&mut self) {
        self.gpr = [None; 16];
        self.vector = [None; 32];
        self.stores.clear();
    }

    /// A call keeps only what the Windows x64 convention keeps, and may write any memory.
    fn forget_for_call(&mut self) {
        for r in [0, 1, 2, 8, 9, 10, 11] {
            self.gpr[r] = None;
        }
        self.vector = [None; 32];
        self.stores.clear();
    }

    fn value(&mut self, r: usize) -> Place {
        if let Some(v) = self.gpr[r] {
            return v;
        }
        self.bases += 1;
        self.gpr[r] = Some((self.bases, 0));
        (self.bases, 0)
    }

    /// The address of `i`'s memory operand.
    fn address(&mut self, i: &Instruction) -> Option<Place> {
        if i.segment_prefix() != Register::None || i.memory_index() != Register::None {
            return None;
        }
        let offset = i.memory_displacement64() as i64;
        if i.is_ip_rel_memory_operand() || i.memory_base() == Register::None {
            return Some((0, offset));
        }
        let (base, at) = self.value(low_gpr(i.memory_base()).filter(|_| i.memory_base().size() == 8)?);
        Some((base, at.wrapping_add(offset)))
    }

    fn load(&self, (base, at): Place, len: usize) -> Option<Bytes> {
        let mut out = [0; 32];
        for (k, byte) in out.iter_mut().enumerate().take(len) {
            let at = at.checked_add(k as i64)?;
            let over = |s: &&Store| s.place.0 == base && at.checked_sub(s.place.1).is_some_and(|o| (0..s.len as i64).contains(&o));
            *byte = match self.stores.iter().rev().find(over) {
                Some(s) => s.bytes?[(at - s.place.1) as usize],
                None if base == 0 => self.image.constant(at as u64, 1)?[0],
                None => return None,
            };
        }
        Some(out)
    }

    /// Operand `k` of `i`, `len` bytes wide, where it is a constant.
    fn operand(&mut self, i: &Instruction, k: u32, len: usize) -> Option<Bytes> {
        match i.op_kind(k) {
            OpKind::Register => {
                let r = i.op_register(k);
                if r.is_vector_register() {
                    return self.vector[r.number()];
                }
                let (base, value) = self.gpr[low_gpr(r)?]?;
                (base == 0).then(|| le_bytes(value, len))
            }
            OpKind::Memory => {
                let place = self.address(i)?;
                self.load(place, len)
            }
            kind if is_immediate(kind) => Some(le_bytes(i.immediate(k) as i64, len)),
            _ => None,
        }
    }

    /// Write `bytes` (a constant, or None) to `i`'s first operand.
    fn write(&mut self, i: &Instruction, len: usize, bytes: Option<Bytes>) {
        match i.op_kind(0) {
            OpKind::Register => {
                let r = i.op_register(0);
                if r.is_vector_register() {
                    // A VEX write of fewer bytes than the register has zeroes the rest.
                    self.vector[r.number()] = bytes.map(|mut b| {
                        b[len.min(32)..].fill(0);
                        b
                    });
                } else if r.is_gpr() {
                    let whole = r.full_register().number();
                    // A narrow write keeps the rest of the register: that mix is not followed.
                    self.gpr[whole] = bytes.filter(|_| len >= 4).map(|b| (0, i64::from_le_bytes(b[..8].try_into().unwrap())));
                }
            }
            OpKind::Memory => match self.address(i) {
                Some(place) => self.put(Store { place, len, bytes }),
                None => {
                    let from = self.fixed(i.memory_base(), i.memory_displacement64());
                    self.write_somewhere(from.filter(|_| i.segment_prefix() == Register::None));
                }
            },
            _ => {}
        }
    }

    fn step(&mut self, i: &Instruction) {
        let register = |k| i.op_count() > k && i.op_kind(k) == OpKind::Register;
        let len = match register(0) {
            true => i.op_register(0).size(),
            false => i.memory_size().size(),
        };
        let same = |a, b| register(a) && register(b) && i.op_register(a) == i.op_register(b);
        match i.mnemonic() {
            Mnemonic::Mov if register(0) && register(1) && len == 8 && i.op_register(0).is_gpr() && i.op_register(1).is_gpr() => {
                let from = self.value(i.op_register(1).number());
                self.gpr[i.op_register(0).number()] = Some(from);
            }
            Mnemonic::Mov | Mnemonic::Vmovaps | Mnemonic::Vmovups | Mnemonic::Vmovdqa | Mnemonic::Vmovdqu if len <= 32 => {
                let bytes = self.operand(i, 1, len);
                self.write(i, len, bytes);
            }
            Mnemonic::Lea if len == 8 => {
                let at = self.address(i);
                self.gpr[i.op_register(0).number()] = at;
            }
            Mnemonic::Xor if len >= 4 && same(0, 1) => self.write(i, len, Some([0; 32])),
            Mnemonic::Vxorps | Mnemonic::Vpxor if len <= 32 && same(1, 2) => self.write(i, len, Some([0; 32])),
            Mnemonic::Add | Mnemonic::Sub if len == 8 && register(0) && is_immediate(i.op_kind(1)) => {
                let by = i.immediate(1) as i64;
                let (base, at) = self.value(i.op_register(0).number());
                let at = if i.mnemonic() == Mnemonic::Add { at.wrapping_add(by) } else { at.wrapping_sub(by) };
                self.gpr[i.op_register(0).number()] = Some((base, at));
            }
            _ => self.lose(i),
        }
    }

    /// Forget what `i` writes.
    fn lose(&mut self, i: &Instruction) {
        let writes = |access| matches!(access, OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite);
        let info = self.info.info(i);
        // The memory written, before the registers that address it are forgotten: (base, displacement).
        let memory: Vec<(Register, u64)> = info.used_memory().iter().filter(|m| writes(m.access())).map(|m| (m.base(), m.displacement())).collect();
        let registers: Vec<Register> = info.used_registers().iter().filter(|r| writes(r.access())).map(|r| r.register()).collect();
        let counted = i.has_rep_prefix() || i.has_repe_prefix() || i.has_repne_prefix();
        let explicit = i.op_count() > 0 && i.op_kind(0) == OpKind::Memory && !counted;
        for (base, displacement) in memory {
            match explicit.then(|| self.address(i)).flatten() {
                Some(place) => self.put(Store { place, len: i.memory_size().size(), bytes: None }),
                None => {
                    let from = self.fixed(base, displacement);
                    self.write_somewhere(from);
                }
            }
        }
        for r in registers {
            if r.is_gpr() {
                // What the register becomes may still point into what it pointed at: a store
                // through it is not known to miss those stored through the old value.
                if let Some((base @ 1.., _)) = self.gpr[r.full_register().number()].take() {
                    self.stores.retain(|s| s.place.0 != base);
                }
            } else if r.is_vector_register() {
                self.vector[r.number()] = None;
            }
        }
    }
}

fn is_immediate(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate8 | OpKind::Immediate16 | OpKind::Immediate32 | OpKind::Immediate64 | OpKind::Immediate8to16 | OpKind::Immediate8to32 | OpKind::Immediate8to64 | OpKind::Immediate32to64
    )
}

/// Walk one function's `code`, loaded at `start`: `call` takes the state before each direct call and
/// its target, `store` each store.
///
/// Where paths join, a general register keeps a value every path in agrees on. Nothing is kept
/// where a path in is not walked yet (a loop) or not known (a function with a jump table).
fn walk<'a>(state: &mut State<'a>, start: u64, code: &'a [u8], mut call: impl FnMut(&mut State<'a>, u64), mut store: impl FnMut(&Store)) {
    let all: Vec<Instruction> = Decoder::with_ip(64, code, start, DecoderOptions::NONE).into_iter().collect();
    let branches = |i: &Instruction| matches!(i.flow_control(), FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch);
    let targets = || all.iter().filter(|i| branches(i)).map(|i| (i.near_branch64(), i.ip()));
    let joined: HashSet<u64> = targets().map(|(to, _)| to).collect();
    let unknown: HashSet<u64> = targets().filter(|(to, from)| to <= from).map(|(to, _)| to).collect();
    let jump_table = all.iter().any(|i| i.flow_control() == FlowControl::IndirectBranch);
    let mut paths: HashMap<u64, [Option<Place>; 16]> = HashMap::new();
    // Whether the instruction before goes on to this one.
    let mut falls = false;
    state.forget();
    for i in &all {
        if joined.contains(&i.ip()) {
            let here = falls.then_some(state.gpr);
            state.forget();
            if !jump_table && !unknown.contains(&i.ip()) {
                state.gpr = match (paths.remove(&i.ip()), here) {
                    (Some(a), Some(b)) => agreed(&a, &b),
                    (a, b) => a.or(b).unwrap_or_default(),
                };
            }
        } else if !falls {
            state.forget();
        }
        if branches(i) {
            let met = paths.get(&i.near_branch64()).map_or(state.gpr, |other| agreed(other, &state.gpr));
            paths.insert(i.near_branch64(), met);
        }
        falls = true;
        match i.flow_control() {
            FlowControl::Call | FlowControl::IndirectCall => {
                if i.op_count() > 0 && i.op_kind(0) == OpKind::NearBranch64 {
                    call(state, i.near_branch64());
                }
                state.forget_for_call();
            }
            FlowControl::Next => {
                state.written.clear();
                state.step(i);
                state.written.iter().for_each(&mut store);
            }
            FlowControl::ConditionalBranch => {}
            _ => falls = false,
        }
    }
}

fn agreed(a: &[Option<Place>; 16], b: &[Option<Place>; 16]) -> [Option<Place>; 16] {
    std::array::from_fn(|r| a[r].filter(|_| a[r] == b[r]))
}

/// The calls of one target, as far as they can be to the declaration function.
#[derive(Default)]
struct Calls {
    total: usize,
    layouts: BTreeSet<Vec<u32>>,
    read: usize,
    /// (address, element count) of arrays in memory the program writes.
    written: Vec<(u64, usize)>,
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect()
}

/// Run `f` over every function of `image`, in parallel parts.
fn each_part<T: Send>(functions: &[(u64, usize)], threads: usize, f: impl Fn(&[(u64, usize)]) -> T + Sync) -> Result<Vec<T>, String> {
    let per = functions.len().div_ceil(threads.max(1)).max(1);
    let f = &f;
    std::thread::scope(|scope| {
        let parts: Vec<_> = functions.chunks(per).map(|part| scope.spawn(move || vec![f(part)])).collect();
        collect_chunks(parts)
    })
}

fn calls_in(image: &Image, functions: &[(u64, usize)]) -> HashMap<u64, Calls> {
    let mut out: HashMap<u64, Calls> = HashMap::new();
    let mut state = State::new(image);
    for &(start, len) in functions {
        let Some(code) = image.at(start, len) else { continue };
        let seen = |state: &mut State, target| {
            let calls = out.entry(target).or_default();
            calls.total += 1;
            let Some((0, count @ 1..)) = state.gpr[2] else { return };
            let Some((base, at)) = state.gpr[1].filter(|_| count as u64 <= MOST_ELEMENTS) else { return };
            let mut array = Vec::new();
            for k in 0..count {
                let Some(word) = state.load((base, at.wrapping_add(4 * k)), 4) else {
                    if base == 0 {
                        calls.written.push((at as u64, count as usize));
                    }
                    return;
                };
                array.extend_from_slice(&word[..4]);
            }
            let array = words(&array);
            if declaration(&array).is_some() {
                calls.read += 1;
                calls.layouts.insert(array);
            }
        };
        walk(&mut state, start, code, seen, |_| {});
    }
    out
}

/// The bytes constants leave at each address of `wanted`; none at one written twice differently or
/// with something else. And each address of `wanted` a write of unknown reach starts at.
fn written_in(image: &Image, functions: &[(u64, usize)], wanted: &HashSet<u64>) -> (Vec<(u64, Option<u8>)>, Vec<u64>) {
    let (mut out, mut from) = (Vec::new(), Vec::new());
    let mut state = State::new(image);
    for &(start, len) in functions {
        let Some(code) = image.at(start, len) else { continue };
        walk(&mut state, start, code, |_, _| {}, |s| {
            if s.place.0 == 0 && s.len == FROM {
                from.extend(Some(s.place.1 as u64).filter(|at| wanted.contains(at)));
            } else if s.place.0 == 0 {
                let byte = |k: usize| ((s.place.1 as u64).wrapping_add(k as u64), s.bytes.and_then(|b| b.get(k).copied()));
                out.extend((0..s.len).map(byte).filter(|(at, _)| wanted.contains(at)));
            }
        });
    }
    (out, from)
}

/// The layouts `binary`'s code makes. None where it has not exactly one function that makes them.
fn layouts_in(binary: &[u8], threads: usize) -> Result<Option<Found>, String> {
    let Some(image) = Image::parse(binary) else { return Ok(None) };
    let Some(functions) = image.functions() else { return Ok(None) };
    let mut calls: HashMap<u64, Calls> = HashMap::new();
    for part in each_part(&functions, threads, |part| calls_in(&image, part))? {
        for (target, more) in part {
            let all = calls.entry(target).or_default();
            all.total += more.total;
            all.read += more.read;
            all.layouts.extend(more.layouts);
            all.written.extend(more.written);
        }
    }
    let mut makers = calls.into_values().filter(|c| c.layouts.iter().filter(|w| w.len() > 1).count() >= FEWEST);
    let (Some(mut maker), None) = (makers.next(), makers.next()) else { return Ok(None) };

    let span = |at: u64, count: usize| at..at.saturating_add(4 * count as u64);
    let wanted: HashSet<u64> = maker.written.iter().flat_map(|&(at, count)| span(at, count)).collect();
    if !wanted.is_empty() {
        let mut memory: HashMap<u64, Option<u8>> = HashMap::new();
        let mut patched: HashSet<u64> = HashSet::new();
        for (bytes, from) in each_part(&functions, threads, |part| written_in(&image, part, &wanted))? {
            patched.extend(from);
            for (at, byte) in bytes {
                let kept = memory.entry(at).or_insert(byte);
                if *kept != byte {
                    *kept = None;
                }
            }
        }
        for &(at, count) in &maker.written {
            // An array a write through an index or a count starts in is not its constants alone.
            if span(at, count).any(|a| patched.contains(&a)) {
                continue;
            }
            let bytes: Option<Vec<u8>> = span(at, count).map(|a| memory.get(&a).copied().flatten()).collect();
            if let Some(array) = bytes.map(|b| words(&b)).filter(|w| declaration(w).is_some()) {
                maker.read += 1;
                maker.layouts.insert(array);
            }
        }
    }
    let layouts = maker.layouts.iter().filter_map(|w| declaration(w)).collect();
    Ok(Some(Found { layouts, calls: maker.total, unread: maker.total - maker.read }))
}

/// The layouts the first of the title's `binaries` that makes them makes. None where none does.
pub(crate) fn read(game: &Path, binaries: &[&str], threads: usize) -> Result<Option<Found>, String> {
    for name in binaries {
        if let Some(bytes) = binary(game, name)?
            && let Some(found) = layouts_in(&bytes, threads)?
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// The different ways `layouts` feed a vertex file that reads `rows` ([`signature_rows`]): of each
/// layout with an element for every input, the elements it reads.
fn feeding(layouts: &[Vec<InputElement>], rows: &[(Vec<u8>, u32, u32)]) -> Vec<Vec<InputElement>> {
    let mut out: Vec<Vec<InputElement>> = Vec::new();
    for layout in layouts.iter().filter(|l| supplies(l, rows)) {
        let read = |e: &&InputElement| rows.iter().any(|(name, index, system)| *system == 0 && e.name.eq_ignore_ascii_case(name) && e.index == *index);
        let read: Vec<InputElement> = layout.iter().filter(read).cloned().collect();
        if !read.is_empty() && !out.contains(&read) {
            out.push(read);
        }
    }
    out
}

/// Each of `pairs` whose vertex file `wants` one, once with every one of `layouts` that feeds the
/// file.
pub(crate) fn passes(
    layouts: &[Vec<InputElement>],
    pairs: &[Pass],
    files: &HashMap<[u8; 16], Vec<u8>>,
    wants: impl Fn(&[u8; 16], &[u8]) -> bool,
) -> Vec<(Pass, Vec<InputElement>)> {
    let mut by_file: HashMap<[u8; 16], Vec<Vec<InputElement>>> = HashMap::new();
    let mut out = Vec::new();
    for pass in pairs {
        let fed = by_file.entry(pass.0).or_insert_with(|| {
            files
                .get(&pass.0)
                .filter(|f| wants(&pass.0, f))
                .and_then(|f| signature_rows(f, *b"ISG1"))
                .map_or_else(Vec::new, |rows| feeding(layouts, &rows))
        });
        out.extend(fed.iter().map(|layout| (*pass, layout.clone())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1_4000_0000;
    /// Addresses of the three sections, each of [`SIZE`] bytes: code, constants, variables.
    const TEXT: u64 = BASE + 0x1000;
    const RDATA: u64 = BASE + 0x2000;
    const DATA: u64 = BASE + 0x3000;
    const SIZE: usize = 0x1000;
    /// Where in the constants the function table is.
    const TABLE: usize = 0x800;

    const POSITION: u32 = 0;
    const NORMAL: u32 = 1;
    const COLOR: u32 = 6;
    const TEXCOORD: u32 = 7;

    fn word(semantic: u32, index: u32, format: u32, offset: u32) -> u32 {
        semantic << 28 | index << 26 | offset << 13 | format << 7 | index << 3 | semantic
    }

    /// The array the tests pass in some special way.
    fn special() -> [u32; 2] {
        [word(POSITION, 0, 10, 0), word(TEXCOORD, 0, 10, 8)]
    }

    /// Enough arrays to tell the declaration function by.
    fn usual() -> [[u32; 2]; FEWEST] {
        let after = |semantic, format| [word(POSITION, 0, 6, 0), word(semantic, 0, format, 12)];
        [after(COLOR, 28), after(TEXCOORD, 16), after(NORMAL, 6), after(COLOR, 2)]
    }

    /// Machine code, function by function. The first two functions only return.
    struct Code {
        bytes: Vec<u8>,
        starts: Vec<usize>,
        rdata: Vec<u8>,
    }

    const MAKER: u64 = TEXT;
    const OTHER: u64 = TEXT + 1;

    impl Code {
        fn new() -> Self {
            Self { bytes: vec![0xc3, 0xc3], starts: vec![0, 1], rdata: vec![0; SIZE] }
        }

        fn function(&mut self) -> &mut Self {
            self.starts.push(self.bytes.len());
            self
        }

        fn raw(&mut self, bytes: &[u8]) -> &mut Self {
            self.bytes.extend(bytes);
            self
        }

        /// `opcode`, then the distance to `to` from the end of the instruction, `after` bytes on.
        fn relative(&mut self, opcode: &[u8], to: u64, after: usize) -> &mut Self {
            self.raw(opcode);
            let end = TEXT + (self.bytes.len() + 4 + after) as u64;
            self.raw(&(to.wrapping_sub(end) as u32).to_le_bytes())
        }

        fn call(&mut self, to: u64) -> &mut Self {
            self.relative(&[0xe8], to, 0)
        }

        /// lea rcx, [rsp + 0x20]
        fn stack_array(&mut self) -> &mut Self {
            self.raw(&[0x48, 0x8d, 0x4c, 0x24, 0x20])
        }

        /// mov dword ptr [rcx + 4 * k], value
        fn put(&mut self, k: usize, value: u32) -> &mut Self {
            self.raw(&[0xc7, 0x41, 4 * k as u8]).raw(&value.to_le_bytes())
        }

        /// mov eax, value
        fn eax(&mut self, value: u32) -> &mut Self {
            self.raw(&[0xb8]).raw(&value.to_le_bytes())
        }

        /// mov dword ptr [to], value
        fn put_at(&mut self, to: u64, value: u32) -> &mut Self {
            self.relative(&[0xc7, 0x05], to, 4).raw(&value.to_le_bytes())
        }

        /// mov edx, 2; call `maker`; ret
        fn make(&mut self, maker: u64) -> &mut Self {
            self.raw(&[0xba, 2, 0, 0, 0]).call(maker).raw(&[0xc3])
        }

        fn make_usual(&mut self, maker: u64) -> &mut Self {
            for [a, b] in usual() {
                self.function().stack_array().put(0, a).put(1, b).make(maker);
            }
            self
        }

        fn binary(&self) -> Vec<u8> {
            let mut b = vec![0u8; 0x400];
            let mut put = |at: usize, words: &[u32]| {
                for (k, w) in words.iter().enumerate() {
                    b[at + 4 * k..at + 4 * k + 4].copy_from_slice(&w.to_le_bytes());
                }
            };
            put(0x3c, &[0x80]);
            put(0x80, &[u32::from_le_bytes(*b"PE\0\0"), 3 << 16]);
            put(0x94, &[0xf0]);
            put(0x98 + 24, &[BASE as u32, (BASE >> 32) as u32]);
            put(0x98 + 112 + 24, &[0x2000 + TABLE as u32, 12 * self.starts.len() as u32]);
            for (k, flags) in [0x6000_0020u32, 0x4000_0040, 0xc000_0040].into_iter().enumerate() {
                put(0x188 + 40 * k + 12, &[0x1000 * (k as u32 + 1), SIZE as u32, (0x400 + k * SIZE) as u32]);
                put(0x188 + 40 * k + 36, &[flags]);
            }
            let mut text = self.bytes.clone();
            text.resize(SIZE, 0xcc);
            let mut rdata = self.rdata.clone();
            let ends = self.starts[1..].iter().copied().chain([self.bytes.len()]);
            for (k, (from, to)) in self.starts.iter().zip(ends).enumerate() {
                for (j, v) in [0x1000 + from, 0x1000 + to].into_iter().enumerate() {
                    rdata[TABLE + 12 * k + 4 * j..][..4].copy_from_slice(&(v as u32).to_le_bytes());
                }
            }
            [b, text, rdata, vec![0; SIZE]].concat()
        }

        fn found(&self) -> Option<Found> {
            let found = layouts_in(&self.binary(), 1).unwrap();
            assert_eq!(found, layouts_in(&self.binary(), 3).unwrap(), "the same in parallel parts");
            found
        }
    }

    #[test]
    fn the_function_given_declarations_is_found_and_each_is_read() {
        let found = Code::new().make_usual(MAKER).found().unwrap();
        let mut want: Vec<_> = usual().iter().map(|w| declaration(w).unwrap()).collect();
        let sorted = |l: &mut Vec<Vec<InputElement>>| l.sort_by_key(|e| format!("{e:?}"));
        sorted(&mut want);
        let mut layouts = found.layouts.clone();
        sorted(&mut layouts);
        assert_eq!(layouts, want);
        assert_eq!((found.calls, found.unread), (FEWEST, 0));
        assert_eq!(
            declaration(&special()).unwrap()[1],
            InputElement { name: b"TEXCOORD".to_vec(), index: 0, format: 10, slot: 0, offset: 8, per_instance: false, step: 0 }
        );
    }

    #[test]
    fn no_layouts_where_the_function_is_not_one() {
        assert_eq!(Code::new().make_usual(MAKER).make_usual(OTHER).found(), None, "two functions are given declarations");
        let mut few = Code::new();
        for [a, b] in &usual()[1..] {
            few.function().stack_array().put(0, *a).put(1, *b).make(MAKER);
        }
        // The same array again, and arrays of other numbers, are not more declarations.
        let [a, b] = usual()[1];
        few.function().stack_array().put(0, a).put(1, b).make(MAKER);
        few.function().stack_array().put(0, 1).put(1, 2).make(MAKER);
        assert_eq!(few.found(), None, "too few different ones");
        assert_eq!(layouts_in(b"not an image", 1), Ok(None));
    }

    #[test]
    fn an_array_is_read_only_where_the_code_makes_it_of_constants() {
        let [a, b] = special();
        type Site = fn(&mut Code, u32, u32);
        let cases: [(&str, Site, bool); 23] = [
            ("from a register a branch leaves alone", |c, a, b| {
                // je over a nop
                c.eax(a).raw(&[0x74, 1, 0x90]).stack_array().raw(&[0x89, 0x01]).put(1, b).make(MAKER);
            }, true),
            ("from a register one of two paths changes", |c, a, b| {
                c.eax(a).raw(&[0x74, 5]).eax(1).stack_array().raw(&[0x89, 0x01]).put(1, b).make(MAKER);
            }, false),
            ("from a register a loop may have changed", |c, a, b| {
                // The jne at the end goes back to the stack_array.
                c.eax(a).stack_array().raw(&[0x89, 0x01]).put(1, b).raw(&[0xba, 2, 0, 0, 0]).call(MAKER).raw(&[0x75, 0xe6, 0xc3]);
            }, false),
            ("after a jump that is the only way in", |c, a, b| {
                // jmp over a ret
                c.eax(a).raw(&[0xeb, 1, 0xc3]).stack_array().raw(&[0x89, 0x01]).put(1, b).make(MAKER);
            }, true),
            ("in code no known path reaches", |c, a, b| {
                c.eax(a).raw(&[0xc3]).stack_array().raw(&[0x89, 0x01]).put(1, b).make(MAKER);
            }, false),
            ("at a join in a function with a jump table", |c, a, b| {
                c.eax(a).raw(&[0x74, 2, 0xff, 0xe2]).stack_array().raw(&[0x89, 0x01]).put(1, b).make(MAKER);
            }, false),
            ("from a register a call may change", |c, a, b| {
                c.eax(a).call(OTHER).stack_array().raw(&[0x89, 0x01]).put(1, b).make(MAKER);
            }, false),
            ("from a register a call keeps", |c, a, b| {
                // mov ebx, a; mov [rcx], ebx
                c.raw(&[0xbb]).raw(&a.to_le_bytes()).call(OTHER).stack_array().raw(&[0x89, 0x19]).put(1, b).make(MAKER);
            }, true),
            ("from a register the code computes", |c, a, b| {
                // or eax, edx
                c.eax(a).raw(&[0x09, 0xd0]).stack_array().raw(&[0x89, 0x01]).put(1, b).make(MAKER);
            }, false),
            ("on the stack, before the stack pointer moves", |c, a, b| {
                // mov dword ptr [rsp + 0x20], a; sub rsp, 0x10; lea rcx, [rsp + 0x30]
                c.raw(&[0xc7, 0x44, 0x24, 0x20]).raw(&a.to_le_bytes()).raw(&[0xc7, 0x44, 0x24, 0x24]).raw(&b.to_le_bytes());
                c.raw(&[0x48, 0x83, 0xec, 0x10, 0x48, 0x8d, 0x4c, 0x24, 0x30]).make(MAKER);
            }, true),
            ("copied from constants", |c, a, b| {
                c.rdata[..8].copy_from_slice(&[a.to_le_bytes(), b.to_le_bytes()].concat());
                // vmovups xmm0, [RDATA]; vmovups [rcx], xmm0
                c.stack_array().relative(&[0xc5, 0xf8, 0x10, 0x05], RDATA, 0).raw(&[0xc5, 0xf8, 0x11, 0x01]).make(MAKER);
            }, true),
            ("a variable another function sets", |c, a, b| {
                c.relative(&[0x48, 0x8d, 0x0d], DATA, 0).make(MAKER);
                c.function().put_at(DATA, a).put_at(DATA + 4, b).raw(&[0xc3]);
            }, true),
            ("a variable set to two different arrays", |c, a, b| {
                c.relative(&[0x48, 0x8d, 0x0d], DATA, 0).make(MAKER);
                c.function().put_at(DATA, a).put_at(DATA + 4, b).raw(&[0xc3]);
                c.function().put_at(DATA, usual()[0][0]).raw(&[0xc3]);
            }, false),
            ("a variable nothing sets", |c, _, _| {
                c.relative(&[0x48, 0x8d, 0x0d], DATA, 0).make(MAKER);
            }, false),
            ("on the stack, then a store through an index", |c, a, b| {
                // mov [rcx + rax * 4], edx
                c.stack_array().put(0, a).put(1, b).raw(&[0x89, 0x14, 0x81]).make(MAKER);
            }, false),
            ("on the stack, then a counted store", |c, a, b| {
                // rep stosd
                c.stack_array().put(0, a).put(1, b).raw(&[0xf3, 0xab]).make(MAKER);
            }, false),
            ("on the stack, before the stack pointer moves by what the code does not show", |c, a, b| {
                // and rsp, -16
                c.stack_array().put(0, a).put(1, b).raw(&[0x48, 0x83, 0xe4, 0xf0]).make(MAKER);
            }, false),
            ("on the stack, with a compare of it after", |c, a, b| {
                // cmp dword ptr [rcx], 0
                c.stack_array().put(0, a).put(1, b).raw(&[0x83, 0x39, 0x00]).make(MAKER);
            }, true),
            ("a variable another function also stores to through an index", |c, a, b| {
                c.relative(&[0x48, 0x8d, 0x0d], DATA, 0).make(MAKER);
                c.function().put_at(DATA, a).put_at(DATA + 4, b).raw(&[0xc3]);
                // lea rcx, [DATA + 4]; mov [rcx + rax * 4], edx
                c.function().relative(&[0x48, 0x8d, 0x0d], DATA + 4, 0).raw(&[0x89, 0x14, 0x81, 0xc3]);
            }, false),
            ("a variable another function also fills by a count", |c, a, b| {
                c.relative(&[0x48, 0x8d, 0x0d], DATA, 0).make(MAKER);
                c.function().put_at(DATA, a).put_at(DATA + 4, b).raw(&[0xc3]);
                // lea rdi, [DATA]; rep stosd
                c.function().relative(&[0x48, 0x8d, 0x3d], DATA, 0).raw(&[0xf3, 0xab, 0xc3]);
            }, false),
            ("a variable, with a store through an index from past it", |c, a, b| {
                c.relative(&[0x48, 0x8d, 0x0d], DATA, 0).make(MAKER);
                c.function().put_at(DATA, a).put_at(DATA + 4, b).raw(&[0xc3]);
                c.function().relative(&[0x48, 0x8d, 0x0d], DATA + 8, 0).raw(&[0x89, 0x14, 0x81, 0xc3]);
            }, true),
            ("the upper half of 32 constant bytes", |c, a, b| {
                c.rdata[16..24].copy_from_slice(&[a.to_le_bytes(), b.to_le_bytes()].concat());
                // vmovups ymm1, [RDATA]; vmovups [rcx - 16], ymm1
                c.stack_array().relative(&[0xc5, 0xfc, 0x10, 0x0d], RDATA, 0).raw(&[0xc5, 0xfc, 0x11, 0x49, 0xf0]).make(MAKER);
            }, true),
            ("the upper half a 16-byte move has zeroed", |c, a, b| {
                c.rdata[16..24].copy_from_slice(&[a.to_le_bytes(), b.to_le_bytes()].concat());
                // vmovups ymm1, [RDATA]; vmovaps xmm1, xmm1; vmovups [rcx - 16], ymm1
                c.stack_array().relative(&[0xc5, 0xfc, 0x10, 0x0d], RDATA, 0).raw(&[0xc5, 0xf8, 0x28, 0xc9]).raw(&[0xc5, 0xfc, 0x11, 0x49, 0xf0]).make(MAKER);
            }, false),
        ];
        for (name, site, reads) in cases {
            let mut code = Code::new();
            code.make_usual(MAKER).function();
            site(&mut code, a, b);
            let found = code.found().unwrap();
            assert_eq!(found.layouts.contains(&declaration(&special()).unwrap()), reads, "{name}");
            assert_eq!((found.calls, found.unread), (FEWEST + 1, usize::from(!reads)), "{name}");
            assert_eq!(found.layouts.len(), FEWEST + usize::from(reads), "{name}: nothing else is read for it");
        }
    }

    #[test]
    fn only_whole_declarations_are_taken_for_one() {
        let position = word(POSITION, 0, 6, 0);
        for (name, words, want) in [
            ("two elements", vec![position, word(TEXCOORD, 1, 16, 12)], true),
            ("in two slots", vec![position, word(COLOR, 0, 28, 0) | 1 << 20], true),
            ("a gap between elements", vec![position, word(COLOR, 0, 28, 16)], false),
            ("a semantic that is not the one repeated", vec![position ^ 1 << 28], false),
            ("an index that is not the one repeated", vec![position ^ 1 << 26], false),
            ("a format no fetch reads", vec![word(POSITION, 0, 0, 0)], false),
            ("an element twice", vec![position, word(POSITION, 0, 6, 12)], false),
        ] {
            assert_eq!(declaration(&words).is_some(), want, "{name}");
        }
    }

    #[test]
    fn a_pass_is_listed_once_per_way_its_file_is_fed() {
        use super::super::shipped::tests::{dxbc, signature};
        let layout = |words: &[u32]| declaration(words).unwrap();
        let position = word(POSITION, 0, 6, 0);
        let near = layout(&[position, word(COLOR, 0, 28, 12)]);
        let far = layout(&[position, word(NORMAL, 0, 6, 12), word(COLOR, 0, 28, 24)]);
        // Feeds the file as `near` does.
        let more = layout(&[position, word(COLOR, 0, 28, 12), word(TEXCOORD, 0, 16, 16)]);
        let short = layout(&[position]);
        let file = |inputs: &[(&str, u32, u32, u32)]| dxbc(&[(*b"ISG1", signature(inputs))]);
        let [colored, known, none, absent, pixel] = [1u8, 2, 3, 4, 5].map(|k| [k; 16]);
        let reads = [("POSITION", 0, 0, 3), ("color", 0, 0, 3), ("SV_VertexID", 0, 6, 1)];
        let files = HashMap::from([(colored, file(&reads)), (known, file(&reads)), (none, file(&reads[2..]))]);
        let pairs = [(colored, Some(pixel)), (known, None), (none, None), (absent, None), (colored, None)];
        let read = |from: &[InputElement]| from.iter().filter(|e| e.name != b"NORMAL").cloned().collect::<Vec<_>>();
        let got = passes(&[near.clone(), far.clone(), more, short], &pairs, &files, |f, _| *f != known);
        let want: Vec<(Pass, Vec<InputElement>)> =
            [pairs[0], pairs[4]].iter().flat_map(|p| [(*p, read(&near)), (*p, read(&far))]).collect();
        assert_eq!(got, want);
    }
}
