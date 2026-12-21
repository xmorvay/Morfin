use std::sync::{Arc, OnceLock};

use crate::d3d12x::backend;
use crate::d3d12x::objects::{self, Bound};
use crate::vk::retile::spv::*;

const CAP_INT64: u32 = 11;
const SC_WORKGROUP: u32 = 4;
const SC_FUNCTION: u32 = 7;
const SC_PUSH_CONSTANT: u32 = 9;
const OP_STORE: u16 = 62;
const OP_SELECT: u16 = 169;
const OP_LOGICAL_NOT: u16 = 168;
const OP_UDIV: u16 = 134;
const OP_UGREATER_THAN: u16 = 172;
const OP_BITWISE_OR: u16 = 197;
const OP_CONTROL_BARRIER: u16 = 224;
const OP_ATOMIC_IADD: u16 = 234;
const OP_ATOMIC_UMAX: u16 = 239;
const SCOPE_DEVICE: u32 = 1;
const SCOPE_WORKGROUP: u32 = 2;
const WORKGROUP_ACQUIRE_RELEASE: u32 = 0x108;
pub(crate) use pengvin_shader::spirv::MESH_GROUPS;
/// The most vertices or indices one draw record runs over all its instances.
pub(crate) const DRAW_WORK: u32 = 1 << 26;
pub(crate) const DISPATCH_SIDE: u32 = 65535;
/// `maxComputeWorkGroupCount[0]` on NVIDIA's driver and NVK, the lowest of the drivers we run
/// on (RADV's is 2^32 - 1).
pub(crate) const DISPATCH_X: u32 = 0x7fff_ffff;
pub(crate) const DRAW_RECORD: u64 = 20;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kernel {
    DispatchRecords,
    GatherQueries,
    Predicate,
    MeshRecords,
    DrawRecords,
    Pack4,
    Unpack4,
    MeshStreams,
    MeshRegions,
}

pub(crate) fn bound(kernel: Kernel) -> Option<&'static Arc<Bound>> {
    static BOUND: [OnceLock<Option<Arc<Bound>>>; 9] = [const { OnceLock::new() }; 9];
    BOUND[kernel as usize].get_or_init(|| make(kernel, false)).as_ref()
}

/// The records kernel that reads its [`RecordArgs`] from a table of them, the workgroup's y picking the row:
/// one dispatch runs a whole batch of records, where [`bound`]'s takes its arguments as push constants.
pub(crate) fn bound_tabled(kernel: Kernel) -> Option<&'static Arc<Bound>> {
    static BOUND: [OnceLock<Option<Arc<Bound>>>; 4] = [const { OnceLock::new() }; 4];
    let at = match kernel {
        Kernel::DispatchRecords => 0,
        Kernel::DrawRecords => 1,
        Kernel::MeshRecords => 2,
        Kernel::MeshStreams => 3,
        _ => return None,
    };
    BOUND[at].get_or_init(|| make(kernel, true)).as_ref()
}

fn make(kernel: Kernel, tabled: bool) -> Option<Arc<Bound>> {
    let vk = backend::get()?;
    let (code, what) = match kernel {
        Kernel::DispatchRecords => (dispatch_records(tabled), "an indirect dispatch's records read"),
        Kernel::GatherQueries => (gather_queries(), "query results gathered"),
        Kernel::Predicate => (predicate(), "a predicate read"),
        Kernel::MeshRecords => (mesh_records(tabled), "an indirect mesh draw's records read"),
        Kernel::MeshStreams => (mesh_streams(tabled), "mesh stream dispatches and draws"),
        Kernel::MeshRegions => (
            mesh_regions(vk.rdna1() && crate::settings::settings().rdna1_parallel_regions),
            "batched mesh draws placed in the stream",
        ),
        Kernel::DrawRecords => (draw_records(tabled), "an indirect draw's records read"),
        Kernel::Pack4 => (pack4(), "texels packed to 4 bits"),
        Kernel::Unpack4 => (unpack4(), "texels unpacked from 4 bits"),
    };
    let what = if tabled { format!("{what}, a batch at once") } else { what.to_owned() };
    internal(vk, &code, &what)
}

pub(crate) fn packed_records(kernel: Kernel) -> Option<&'static Arc<Bound>> {
    static MESH: OnceLock<Option<Arc<Bound>>> = OnceLock::new();
    static DRAW: OnceLock<Option<Arc<Bound>>> = OnceLock::new();
    static DISPATCH: OnceLock<Option<Arc<Bound>>> = OnceLock::new();
    let (cell, generate, name) = match kernel {
        Kernel::MeshRecords => (&MESH, mesh_batch as fn(bool, bool) -> Vec<u32>, "small mesh records packed"),
        Kernel::DrawRecords => (&DRAW, draw_batch as _, "small draw records packed"),
        Kernel::DispatchRecords => (&DISPATCH, dispatch_batch as _, "small dispatch records packed"),
        _ => return None,
    };
    cell.get_or_init(|| internal(backend::get()?, &generate(true, true), name)).as_ref()
}

pub(crate) fn mesh_grids(tabled: bool, packed: bool) -> Option<&'static Arc<Bound>> {
    static GRID: [OnceLock<Option<Arc<Bound>>>; 3] = [const { OnceLock::new() }; 3];
    let at = usize::from(tabled) + usize::from(packed);
    GRID[at].get_or_init(|| internal(backend::get()?, &mesh_variant(tabled, packed, true), "mesh grid records")).as_ref()
}

pub(crate) fn parallel_mesh_grids(vk: &backend::VkBackend) -> Option<&'static Arc<Bound>> {
    const _: () = {
        assert!(pengvin_shader::spirv::MESH_ROW_COUNT == 7 && RECORD_ROW == 48);
        assert!(stat::WIDE == 2 && stat::REFUSED == 3 && stat::ODD_AT == 14 && stat::ODD == 16);
    };
    const SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/mesh_grid.raw.spv"));
    static GRID: OnceLock<Option<Arc<Bound>>> = OnceLock::new();
    GRID.get_or_init(|| {
        let code: Vec<_> = SPV.as_chunks::<4>().0.iter().copied().map(u32::from_le_bytes).collect();
        internal(vk, &code, "parallel mesh grid records")
    }).as_ref()
}

fn internal(vk: &backend::VkBackend, code: &[u32], what: &str) -> Option<Arc<Bound>> {
    let bound = objects::internal_compute(vk, code)
        .inspect_err(|why| tracing::error!(%why, "internal compute stage object creation failed"))
        .ok()?;
    for &shader in bound.shaders() {
        crate::vk::probe::ours(what, false, shader, false);
    }
    Some(bound)
}

/// The fields of [`RecordArgs`], as [`K::new`] lays them out: every records kernel takes these.
const RECORD_FIELDS: [bool; 7] = [true, true, true, true, false, false, false];
pub(crate) const RECORD_ROW: u64 = size_of::<RecordArgs>() as u64;
const _: () = assert!(size_of::<RecordArgs>() == size_of::<MeshArgs>());

pub(crate) mod stat {
    pub(crate) const WIDE: usize = 2;
    pub(crate) const REFUSED: usize = 3;
    /// Groups of batched mesh draws the stream had no room for.
    pub(crate) const DROPPED: usize = 4;
    /// The most stream one batch asked for since the CPU last cleared it, in [`super::WANTED_UNIT`]s.
    pub(crate) const WANTED: usize = 5;
    pub(crate) const ODD_AT: usize = 14;
    pub(crate) const ODD: usize = 16;
    pub(crate) const WORDS: usize = 32;
}

#[repr(C)]
pub(crate) struct RecordArgs {
    pub source: u64,
    pub destination: u64,
    pub count: u64,
    pub stats: u64,
    pub stride: u32,
    pub max: u32,
    pub words: u32,
    pub pad: u32,
}

#[repr(C)]
pub(crate) struct Packed4Args {
    pub source: u64,
    pub destination: u64,
    pub pairs: u32,
    pub pad: u32,
}

#[repr(C)]
pub(crate) struct MeshArgs {
    pub source: u64,
    pub destination: u64,
    pub count: u64,
    pub stats: u64,
    pub stride: u32,
    pub max: u32,
    pub most: u32,
    pub grid_rows: u32,
}

#[repr(C)]
pub(crate) struct GatherArgs {
    pub table: u64,
    pub scratch: u64,
    pub entries: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GatherEntry {
    pub destination: u64,
    pub list: u64,
    pub count: u32,
    pub binary: u32,
}

#[repr(C)]
pub(crate) struct PredicateArgs {
    pub source: u64,
    pub destination: u64,
    pub render_if_zero: u32,
    pub pad: u32,
}

struct K {
    b: Builder,
    t_void: u32,
    t_bool: u32,
    t_u32: u32,
    t_u64: u32,
    t_uvec3: u32,
    t_fn: u32,
    p_pc_u32: u32,
    p_pc_u64: u32,
    p_mem_u32: u32,
    p_mem_u64: u32,
    p_fn_u32: u32,
    p_fn_u64: u32,
    args: u32,
    fields: Vec<(u32, bool)>,
    table: Option<Vec<(u64, bool)>>,
    packed: Option<(u32, u32)>,
    gid: u32,
    main: u32,
}

impl K {
    fn new(fields: &[bool], local: u32) -> Self {
        Self::sharing(fields, local, 0).0
    }

    /// [`K::new`], and an array of `shared` words the workgroup shares.
    fn sharing(fields: &[bool], local: u32, shared: u32) -> (Self, u32) {
        let mut b = Builder::new();
        b.cap(CAP_SHADER);
        b.cap(CAP_INT64);
        b.cap(CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES);
        b.memory_model(ADDR_PHYSICAL_STORAGE_BUFFER_64, MEM_GLSL450);
        let t_void = b.ty_void();
        let t_bool = b.ty_bool();
        let t_u32 = b.ty_uint(32);
        let t_u64 = b.ty_uint(64);
        let t_uvec3 = b.ty_vec(t_u32, 3);
        let t_fn = b.ty_fn(t_void, &[]);
        let types: Vec<u32> = fields.iter().map(|&wide| if wide { t_u64 } else { t_u32 }).collect();
        let t_block = b.ty_struct(&types);
        b.decorate(t_block, DEC_BLOCK, &[]);
        let mut offset = 0;
        for (k, &wide) in fields.iter().enumerate() {
            b.member_decorate(t_block, k as u32, DEC_OFFSET, &[offset]);
            offset += if wide { 8 } else { 4 };
        }
        let p_block = b.ty_ptr(SC_PUSH_CONSTANT, t_block);
        let p_pc_u32 = b.ty_ptr(SC_PUSH_CONSTANT, t_u32);
        let p_pc_u64 = b.ty_ptr(SC_PUSH_CONSTANT, t_u64);
        let p_mem_u32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_u32);
        let p_mem_u64 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_u64);
        let p_fn_u32 = b.ty_ptr(SC_FUNCTION, t_u32);
        let p_fn_u64 = b.ty_ptr(SC_FUNCTION, t_u64);
        let p_in_uvec3 = b.ty_ptr(SC_INPUT, t_uvec3);
        let args = b.global_var(p_block, SC_PUSH_CONSTANT);
        let gid = b.global_var(p_in_uvec3, SC_INPUT);
        b.decorate(gid, DEC_BUILTIN, &[BUILTIN_GLOBAL_INVOCATION_ID]);
        let fields = fields
            .iter()
            .enumerate()
            .map(|(k, &wide)| (b.const_u32(t_u32, k as u32), wide))
            .collect();
        let main = b.id();
        let mut interface = vec![args, gid];
        if shared != 0 {
            let len = b.const_u32(t_u32, shared);
            let words = b.ty_array(t_u32, len);
            let ptr = b.ty_ptr(SC_WORKGROUP, words);
            interface.push(b.global_var(ptr, SC_WORKGROUP));
        }
        b.entry_point_main(EXEC_GL_COMPUTE, main, &interface);
        b.local_size(main, local, 1, 1);
        let shared = interface.get(2).copied().unwrap_or(0);
        let k = Self {
            b,
            t_void,
            t_bool,
            t_u32,
            t_u64,
            t_uvec3,
            t_fn,
            p_pc_u32,
            p_pc_u64,
            p_mem_u32,
            p_mem_u64,
            p_fn_u32,
            p_fn_u64,
            args,
            fields,
            table: None,
            packed: None,
            gid,
            main,
        };
        (k, shared)
    }

    /// A kernel taking `fields` from a row of a table whose address is the one push constant, the row
    /// the workgroup's y: as [`K::new`]'s would take them, laid out the same.
    fn tabled(fields: &[bool], local: u32) -> Self {
        let mut k = Self::new(&[true], local);
        k.set_table(fields);
        k
    }

    fn set_table(&mut self, fields: &[bool]) {
        let mut at = 0;
        self.table = Some(
            fields
                .iter()
                .map(|&wide| {
                    let field = (at, wide);
                    at += if wide { 8 } else { 4 };
                    field
                })
                .collect(),
        );
    }

    fn records(fields: &[bool], local: u32, tabled: bool) -> Self {
        if tabled { Self::tabled(fields, local) } else { Self::new(fields, local) }
    }

    fn begin(&mut self) {
        let entry = self.b.id();
        self.b.inst(OP_FUNCTION, &[self.t_void, self.main, 0, self.t_fn]);
        self.b.inst(OP_LABEL, &[entry]);
    }

    fn end(mut self) -> Vec<u32> {
        self.b.inst(OP_RETURN, &[]);
        self.b.inst(OP_FUNCTION_END, &[]);
        self.b.finish()
    }

    fn arg(&mut self, n: usize) -> u32 {
        if let Some(&(at, wide)) = self.table.as_ref().map(|table| &table[n]) {
            let (index, _) = self.fields[0];
            let pc = self.b.op_res(OP_ACCESS_CHAIN, self.p_pc_u64, &[self.args, index]);
            let table = self.b.op_res(OP_LOAD, self.t_u64, &[pc]);
            let row = if let Some((row, _)) = self.packed {
                row
            } else {
                let id = self.b.op_res(OP_LOAD, self.t_uvec3, &[self.gid]);
                self.b.op_res(OP_COMPOSITE_EXTRACT, self.t_u32, &[id, 1])
            };
            let start = self.offset(table, row, RECORD_ROW);
            let field = self.u64c(at);
            let address = self.add64(start, field);
            return if wide { self.load64(address) } else { self.load32(address) };
        }
        let (index, wide) = self.fields[n];
        let (ptr, ty) = if wide { (self.p_pc_u64, self.t_u64) } else { (self.p_pc_u32, self.t_u32) };
        let at = self.b.op_res(OP_ACCESS_CHAIN, ptr, &[self.args, index]);
        self.b.op_res(OP_LOAD, ty, &[at])
    }

    fn invocation(&mut self) -> u32 {
        let id = self.b.op_res(OP_LOAD, self.t_uvec3, &[self.gid]);
        self.b.op_res(OP_COMPOSITE_EXTRACT, self.t_u32, &[id, 0])
    }

    fn u32c(&mut self, v: u32) -> u32 {
        self.b.const_u32(self.t_u32, v)
    }

    fn u64c(&mut self, v: u64) -> u32 {
        self.b.const_u64(self.t_u64, v)
    }

    fn widen(&mut self, v: u32) -> u32 {
        self.b.op_res(OP_UCONVERT, self.t_u64, &[v])
    }

    fn add64(&mut self, a: u32, b: u32) -> u32 {
        self.b.op_res(OP_IADD, self.t_u64, &[a, b])
    }

    fn offset(&mut self, base: u32, index: u32, scale: u64) -> u32 {
        let wide = self.widen(index);
        let scale = self.u64c(scale);
        let bytes = self.b.op_res(OP_IMUL, self.t_u64, &[wide, scale]);
        self.add64(base, bytes)
    }

    fn load32(&mut self, address: u32) -> u32 {
        let at = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u32, &[address]);
        self.b.op_res(OP_LOAD, self.t_u32, &[at, MEM_ACCESS_ALIGNED, 4])
    }

    fn load64(&mut self, address: u32) -> u32 {
        let at = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u64, &[address]);
        self.b.op_res(OP_LOAD, self.t_u64, &[at, MEM_ACCESS_ALIGNED, 8])
    }

    fn store32(&mut self, address: u32, value: u32) {
        let at = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u32, &[address]);
        self.b.inst(OP_STORE, &[at, value, MEM_ACCESS_ALIGNED, 4]);
    }

    fn store64(&mut self, address: u32, value: u32) {
        let at = self.b.op_res(OP_CONVERT_UTOPTR, self.p_mem_u64, &[address]);
        self.b.inst(OP_STORE, &[at, value, MEM_ACCESS_ALIGNED, 8]);
    }

    fn label(&mut self, id: u32) {
        self.b.inst(OP_LABEL, &[id]);
    }

    fn branch(&mut self, to: u32) {
        self.b.inst(OP_BRANCH, &[to]);
    }

    fn select_if(&mut self, condition: u32, then: u32, merge: u32) {
        self.b.inst(OP_SELECTION_MERGE, &[merge, 0]);
        self.b.inst(OP_BRANCH_CONDITIONAL, &[condition, then, merge]);
    }

    fn id(&mut self) -> u32 {
        self.b.id()
    }

    fn op(&mut self, op: u16, ty: u32, operands: &[u32]) -> u32 {
        self.b.op_res(op, ty, operands)
    }
}

struct Records {
    record: u32,
    out: u32,
    copy: u32,
    clear: u32,
    inner: u32,
    done: u32,
}

fn records(k: &mut K, source: u32, destination: u32, count_at: u32, stride: u32, max: u32, out_bytes: u64) -> Records {
    let body = k.id();
    let read = k.id();
    let counted = k.id();
    let copy = k.id();
    let clear = k.id();
    let inner = k.id();
    let done = k.id();
    let i = k.packed.map_or_else(|| k.invocation(), |(_, i)| i);
    let in_range = k.op(OP_ULESS_THAN, k.t_bool, &[i, max]);
    k.select_if(in_range, body, done);
    k.label(body);
    let nowhere = k.u64c(0);
    let has_count = k.op(OP_INOT_EQUAL, k.t_bool, &[count_at, nowhere]);
    k.select_if(has_count, read, counted);
    k.label(read);
    let count = k.load32(count_at);
    let fewer = k.op(OP_ULESS_THAN, k.t_bool, &[count, max]);
    let given = k.op(OP_SELECT, k.t_u32, &[fewer, count, max]);
    k.branch(counted);
    k.label(counted);
    let n = k.op(OP_PHI, k.t_u32, &[given, read, max, body]);
    let live = k.op(OP_ULESS_THAN, k.t_bool, &[i, n]);
    let out = k.offset(destination, i, out_bytes);
    let wide_i = k.widen(i);
    let wide_stride = k.widen(stride);
    let bytes = k.op(OP_IMUL, k.t_u64, &[wide_i, wide_stride]);
    let record = k.add64(source, bytes);
    k.b.inst(OP_SELECTION_MERGE, &[inner, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[live, copy, clear]);
    Records { record, out, copy, clear, inner, done }
}

fn measure(k: &mut K, stats: u32, record: u32, words: [u32; 5], wide: u32, refused: Option<u32>) -> u32 {
    let odd_block = k.id();
    let measured = k.id();
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let cell = |k: &mut K, index: usize| {
        let delta = k.u64c(4 * index as u64);
        k.add64(stats, delta)
    };
    let c32 = k.u64c(32);
    let low = k.op(OP_UCONVERT, k.t_u32, &[record]);
    let high = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u64, &[record, c32]);
    let high = k.op(OP_UCONVERT, k.t_u32, &[high]);
    let odd = match refused {
        Some(refused) => k.op(OP_LOGICAL_OR, k.t_bool, &[wide, refused]),
        None => wide,
    };
    k.select_if(odd, odd_block, measured);
    k.label(odd_block);
    for (index, condition) in [(stat::WIDE, Some(wide)), (stat::REFUSED, refused)].into_iter().filter_map(|(index, condition)| Some((index, condition?))) {
        let n = k.op(OP_SELECT, k.t_u32, &[condition, one, zero]);
        let at = cell(k, index);
        let p_mem_u32 = k.p_mem_u32;
        let at = k.op(OP_CONVERT_UTOPTR, p_mem_u32, &[at]);
        let scope = k.u32c(SCOPE_DEVICE);
        let relaxed = k.u32c(0);
        k.op(OP_ATOMIC_IADD, k.t_u32, &[at, scope, relaxed, n]);
    }
    for (n, value) in [low, high].into_iter().enumerate() {
        let to = cell(k, stat::ODD_AT + n);
        k.store32(to, value);
    }
    for (w, &word) in words.iter().enumerate() {
        let to = cell(k, stat::ODD + w);
        k.store32(to, word);
    }
    k.branch(measured);
    k.label(measured);
    measured
}

fn not_flat(k: &mut K, y: u32, z: u32) -> u32 {
    let one = k.u32c(1);
    let y = k.op(OP_INOT_EQUAL, k.t_bool, &[y, one]);
    let z = k.op(OP_INOT_EQUAL, k.t_bool, &[z, one]);
    k.op(OP_LOGICAL_OR, k.t_bool, &[y, z])
}

fn load_words(k: &mut K, record: u32, n: usize) -> Vec<u32> {
    (0..n)
        .map(|w| {
            let delta = k.u64c(4 * w as u64);
            let from = k.add64(record, delta);
            k.load32(from)
        })
        .collect()
}

fn record_batch(tabled: bool, packed: bool) -> (K, Option<u32>) {
    record_batch_for(tabled, packed, &RECORD_FIELDS)
}

fn record_batch_for(tabled: bool, packed: bool, fields: &[bool]) -> (K, Option<u32>) {
    let mut k = if packed { K::new(&[true, false, false], 64) } else { K::records(fields, 64, tabled) };
    k.begin();
    let exit = packed.then(|| {
        let rows = k.arg(1);
        let shift = k.arg(2);
        let id = k.invocation();
        let row = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[id, shift]);
        let live = k.op(OP_ULESS_THAN, k.t_bool, &[row, rows]);
        let body = k.id();
        let exit = k.id();
        k.select_if(live, body, exit);
        k.label(body);
        let base = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[row, shift]);
        let index = k.op(OP_ISUB, k.t_u32, &[id, base]);
        k.set_table(fields);
        k.packed = Some((row, index));
        exit
    });
    (k, exit)
}

fn end_batch(mut k: K, exit: Option<u32>) -> Vec<u32> {
    if let Some(exit) = exit {
        k.branch(exit);
        k.label(exit);
    }
    k.end()
}

fn dispatch_records(tabled: bool) -> Vec<u32> {
    dispatch_batch(tabled, false)
}

fn dispatch_batch(tabled: bool, packed: bool) -> Vec<u32> {
    let (mut k, exit) = record_batch(tabled, packed);
    let source = k.arg(0);
    let destination = k.arg(1);
    let count_at = k.arg(2);
    let stats = k.arg(3);
    let stride = k.arg(4);
    let max = k.arg(5);
    let zero = k.u32c(0);
    let r = records(&mut k, source, destination, count_at, stride, max, 12);
    k.label(r.copy);
    let groups = load_words(&mut k, r.record, 3);
    let most_x = k.u32c(DISPATCH_X);
    let side = k.u32c(DISPATCH_SIDE);
    let long_x = k.op(OP_UGREATER_THAN, k.t_bool, &[groups[0], most_x]);
    let long_y = k.op(OP_UGREATER_THAN, k.t_bool, &[groups[1], side]);
    let long_z = k.op(OP_UGREATER_THAN, k.t_bool, &[groups[2], side]);
    let long_yz = k.op(OP_LOGICAL_OR, k.t_bool, &[long_y, long_z]);
    let over = k.op(OP_LOGICAL_OR, k.t_bool, &[long_x, long_yz]);
    let wide = not_flat(&mut k, groups[1], groups[2]);
    measure(&mut k, stats, r.record, [groups[0], groups[1], groups[2], zero, zero], wide, Some(over));
    for (w, &group) in groups.iter().enumerate() {
        let run = k.op(OP_SELECT, k.t_u32, &[over, zero, group]);
        let delta = k.u64c(4 * w as u64);
        let to = k.add64(r.out, delta);
        k.store32(to, run);
    }
    k.branch(r.inner);
    k.label(r.clear);
    for w in 0..3u64 {
        let delta = k.u64c(4 * w);
        let to = k.add64(r.out, delta);
        k.store32(to, zero);
    }
    k.branch(r.inner);
    k.label(r.inner);
    k.branch(r.done);
    k.label(r.done);
    end_batch(k, exit)
}

fn draw_records(tabled: bool) -> Vec<u32> {
    draw_batch(tabled, false)
}

fn draw_batch(tabled: bool, packed: bool) -> Vec<u32> {
    let (mut k, exit) = record_batch(tabled, packed);
    let fifth = k.id();
    let joined = k.id();
    let source = k.arg(0);
    let destination = k.arg(1);
    let count_at = k.arg(2);
    let stats = k.arg(3);
    let stride = k.arg(4);
    let max = k.arg(5);
    let words = k.arg(6);
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let r = records(&mut k, source, destination, count_at, stride, max, DRAW_RECORD);
    k.label(r.copy);
    let mut word = [0u32; 5];
    word[..4].copy_from_slice(&load_words(&mut k, r.record, 4));
    let four = k.u32c(4);
    let indexed = k.op(OP_ULESS_THAN, k.t_bool, &[four, words]);
    k.select_if(indexed, fifth, joined);
    k.label(fifth);
    let c16 = k.u64c(16);
    let from = k.add64(r.record, c16);
    let last = k.load32(from);
    k.branch(joined);
    k.label(joined);
    word[4] = k.op(OP_PHI, k.t_u32, &[last, fifth, zero, r.copy]);
    let count = word[0];
    let none = k.op(OP_ULESS_THAN, k.t_bool, &[count, one]);
    let divisor = k.op(OP_SELECT, k.t_u32, &[none, one, count]);
    let work = k.u32c(DRAW_WORK);
    let cap = k.op(OP_UDIV, k.t_u32, &[work, divisor]);
    let cut = k.op(OP_ULESS_THAN, k.t_bool, &[cap, word[1]]);
    let instances = k.op(OP_SELECT, k.t_u32, &[cut, cap, word[1]]);
    measure(&mut k, stats, r.record, word, cut, None);
    for (w, value) in [count, instances, word[2], word[3], word[4]].into_iter().enumerate() {
        let delta = k.u64c(4 * w as u64);
        let to = k.add64(r.out, delta);
        k.store32(to, value);
    }
    k.branch(r.inner);
    k.label(r.clear);
    for w in 0..5u64 {
        let delta = k.u64c(4 * w);
        let to = k.add64(r.out, delta);
        k.store32(to, zero);
    }
    k.branch(r.inner);
    k.label(r.inner);
    k.branch(r.done);
    k.label(r.done);
    end_batch(k, exit)
}

fn mesh_records(tabled: bool) -> Vec<u32> {
    mesh_batch(tabled, false)
}

pub(crate) fn packed_grid(rows: u32, max: u32) -> (u32, u32) {
    let width = max.next_power_of_two();
    ((rows * width).div_ceil(64), width.trailing_zeros())
}

fn mesh_batch(tabled: bool, packed: bool) -> Vec<u32> {
    mesh_variant(tabled, packed, false)
}

fn mesh_groups(k: &mut K, record: u32, stats: u32, most: u32, zero: u32) -> (u32, u32) {
    let groups = load_words(k, record, 3);
    let too_many = k.op(OP_ULESS_THAN, k.t_bool, &[most, groups[0]]);
    let wide = not_flat(k, groups[1], groups[2]);
    let block = measure(k, stats, record, [groups[0], groups[1], groups[2], zero, zero], wide, Some(too_many));
    let run = k.op(OP_SELECT, k.t_u32, &[too_many, zero, groups[0]]);
    (run, block)
}

fn mesh_grid(k: &mut K, pairs: u32, rows: u32, stats: u32, most: u32, out: u32, entry: u32) {
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let seven = k.u32c(pengvin_shader::spirv::MESH_ROW_COUNT);
    let header = k.id();
    let body = k.id();
    let fetch = k.id();
    let read = k.id();
    let ready = k.id();
    let copy = k.id();
    let reduced = k.id();
    let write = k.id();
    let step = k.id();
    let done = k.id();
    let next = k.id();
    let prefix = k.id();
    k.branch(header);
    k.label(header);
    let i = k.op(OP_PHI, k.t_u32, &[zero, entry, next, step]);
    let total = k.op(OP_PHI, k.t_u32, &[zero, entry, prefix, step]);
    let more = k.op(OP_ULESS_THAN, k.t_bool, &[i, seven]);
    k.b.inst(OP_LOOP_MERGE, &[done, step, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[more, body, done]);
    k.label(body);
    let active = k.op(OP_ULESS_THAN, k.t_bool, &[i, rows]);
    k.select_if(active, fetch, write);
    k.label(fetch);
    let pair = k.offset(pairs, i, 16);
    let eight = k.u64c(8);
    let count = k.add64(pair, eight);
    let count = k.load64(count);
    let nowhere = k.u64c(0);
    let counted = k.op(OP_INOT_EQUAL, k.t_bool, &[count, nowhere]);
    k.select_if(counted, read, ready);
    k.label(read);
    let n = k.load32(count);
    k.branch(ready);
    k.label(ready);
    let n = k.op(OP_PHI, k.t_u32, &[n, read, one, fetch]);
    let live = k.op(OP_INOT_EQUAL, k.t_bool, &[n, zero]);
    k.select_if(live, copy, reduced);
    k.label(copy);
    let record = k.load64(pair);
    let (groups, measured) = mesh_groups(k, record, stats, most, zero);
    let sum = k.op(OP_IADD, k.t_u32, &[total, groups]);
    k.branch(reduced);
    k.label(reduced);
    let sum = k.op(OP_PHI, k.t_u32, &[sum, measured, total, ready]);
    k.branch(write);
    k.label(write);
    k.b.inst(OP_PHI, &[k.t_u32, prefix, sum, reduced, total, body]);
    let sixteen = k.u64c(16);
    let ends = k.add64(out, sixteen);
    let dest = k.offset(ends, i, 4);
    k.store32(dest, prefix);
    k.branch(step);
    k.label(step);
    k.b.inst(OP_IADD, &[k.t_u32, next, i, one]);
    k.branch(header);
    k.label(done);
    let split = k.id();
    let emit = k.id();
    let limit = k.u32c(MESH_GROUPS);
    let large = k.op(OP_UGREATER_THAN, k.t_bool, &[total, limit]);
    k.select_if(large, split, emit);
    k.label(split);
    let bias = k.u32c(MESH_GROUPS - 1);
    let high = k.op(OP_IADD, k.t_u32, &[total, bias]);
    let y = k.op(OP_UDIV, k.t_u32, &[high, limit]);
    let last = k.op(OP_ISUB, k.t_u32, &[total, one]);
    let col = k.op(OP_UDIV, k.t_u32, &[last, y]);
    let x = k.op(OP_IADD, k.t_u32, &[col, one]);
    k.branch(emit);
    k.label(emit);
    let x = k.op(OP_PHI, k.t_u32, &[x, split, total, done]);
    let y = k.op(OP_PHI, k.t_u32, &[y, split, one, done]);
    for (bytes, value) in [(0, x), (4, y), (8, one), (12, zero), (44, zero)] {
        let offset = k.u64c(bytes);
        let address = k.add64(out, offset);
        k.store32(address, value);
    }
}

fn mesh_variant(tabled: bool, packed: bool, grids: bool) -> Vec<u32> {
    const GRID_FIELDS: [bool; 8] = [true, true, true, true, false, false, false, false];
    let (mut k, exit) = if grids { record_batch_for(tabled, packed, &GRID_FIELDS) } else { record_batch(tabled, packed) };
    let source = k.arg(0);
    let destination = k.arg(1);
    let count_at = k.arg(2);
    let stats = k.arg(3);
    let stride = k.arg(4);
    let max = k.arg(5);
    let most = k.arg(6);
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let r = records(&mut k, source, destination, count_at, stride, max, 12);
    let c4 = k.u64c(4);
    let c8 = k.u64c(8);
    k.label(r.copy);
    let join = grids.then(|| {
        let rows = k.arg(7);
        let grid = k.id();
        let single = k.id();
        let join = k.id();
        let grouped = k.op(OP_INOT_EQUAL, k.t_bool, &[rows, zero]);
        k.b.inst(OP_SELECTION_MERGE, &[join, 0]);
        k.b.inst(OP_BRANCH_CONDITIONAL, &[grouped, grid, single]);
        k.label(grid);
        mesh_grid(&mut k, r.record, rows, stats, most, r.out, grid);
        k.branch(join);
        k.label(single);
        join
    });
    let (run, _) = mesh_groups(&mut k, r.record, stats, most, zero);
    k.store32(r.out, run);
    let out_y = k.add64(r.out, c4);
    k.store32(out_y, one);
    let out_z = k.add64(r.out, c8);
    k.store32(out_z, one);
    if let Some(join) = join {
        k.branch(join);
        k.label(join);
    }
    k.branch(r.inner);
    k.label(r.clear);
    k.store32(r.out, zero);
    let out_y = k.add64(r.out, c4);
    k.store32(out_y, one);
    let out_z = k.add64(r.out, c8);
    k.store32(out_z, one);
    k.branch(r.inner);
    k.label(r.inner);
    k.branch(r.done);
    k.label(r.done);
    end_batch(k, exit)
}

pub(crate) const STREAM_RECORD: u64 = 28;

fn mesh_streams(tabled: bool) -> Vec<u32> {
    let mut k = K::records(&RECORD_FIELDS, 64, tabled);
    k.begin();
    let groups_var = k.op(OP_VARIABLE, k.p_fn_u32, &[SC_FUNCTION]);
    let window_var = k.op(OP_VARIABLE, k.p_fn_u32, &[SC_FUNCTION]);
    let source = k.arg(0);
    let destination = k.arg(1);
    let count_at = k.arg(2);
    let stats = k.arg(3);
    let stride = k.arg(4);
    let max = k.arg(5);
    let config = k.arg(6);
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let bits = k.u32c(16);
    let most = k.u32c(MESH_GROUPS);
    let capacity = k.op(OP_BITWISE_AND, k.t_u32, &[config, most]);
    let vertices = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[config, bits]);
    let last = k.u32c(MESH_GROUPS - 1);
    let last_window = k.op(OP_UDIV, k.t_u32, &[last, capacity]);
    let windows = k.op(OP_IADD, k.t_u32, &[last_window, one]);
    let i = k.invocation();
    let row = k.op(OP_IMUL, k.t_u32, &[i, windows]);
    let r = records(&mut k, source, destination, count_at, stride, max, 0);
    k.label(r.copy);
    let groups = load_words(&mut k, r.record, 3);
    let over = k.op(OP_ULESS_THAN, k.t_bool, &[most, groups[0]]);
    let wide = not_flat(&mut k, groups[1], groups[2]);
    measure(&mut k, stats, r.record, [groups[0], groups[1], groups[2], zero, zero], wide, Some(over));
    let run = k.op(OP_SELECT, k.t_u32, &[over, zero, groups[0]]);
    k.b.inst(OP_STORE, &[groups_var, run]);
    k.branch(r.inner);
    k.label(r.clear);
    k.b.inst(OP_STORE, &[groups_var, zero]);
    k.branch(r.inner);
    k.label(r.inner);
    let header = k.id();
    let step = k.id();
    let next = k.id();
    let exit = k.id();
    k.b.inst(OP_STORE, &[window_var, zero]);
    k.branch(header);
    k.label(header);
    let window = k.op(OP_LOAD, k.t_u32, &[window_var]);
    let more = k.op(OP_ULESS_THAN, k.t_bool, &[window, windows]);
    k.b.inst(OP_LOOP_MERGE, &[exit, next, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[more, step, exit]);
    k.label(step);
    let groups = k.op(OP_LOAD, k.t_u32, &[groups_var]);
    let full = k.op(OP_ULESS_THAN, k.t_bool, &[capacity, groups]);
    let n = k.op(OP_SELECT, k.t_u32, &[full, capacity, groups]);
    let index = k.op(OP_IADD, k.t_u32, &[row, window]);
    let out = k.offset(r.out, index, STREAM_RECORD);
    for (i, value) in [n, one, one, vertices, n, zero, zero].into_iter().enumerate() {
        let offset = k.u64c(4 * i as u64);
        let at = k.add64(out, offset);
        k.store32(at, value);
    }
    let remaining = k.op(OP_ISUB, k.t_u32, &[groups, n]);
    k.b.inst(OP_STORE, &[groups_var, remaining]);
    k.branch(next);
    k.label(next);
    let window = k.op(OP_IADD, k.t_u32, &[window, one]);
    k.b.inst(OP_STORE, &[window_var, window]);
    k.branch(header);
    k.label(exit);
    k.branch(r.done);
    k.label(r.done);
    k.end()
}

/// What [`stat::WANTED`] counts in: 256 draws of the most groups stay far below 32 bits.
pub(crate) const WANTED_UNIT: u64 = 4096;

/// The most draws one batch places.
pub(crate) const REGION_ROWS: u32 = 256;

/// One draw of a batch: its record as [`RecordArgs`] has it, the `index`th under the count, and the
/// [`STREAM_RECORD`] written for it.
#[repr(C)]
pub(crate) struct RegionArgs {
    pub source: u64,
    pub destination: u64,
    pub count: u64,
    pub stats: u64,
    pub index: u32,
    pub vertices: u32,
    pub group_bytes: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<RegionArgs>() as u64 == RECORD_ROW);

/// Gives each draw of a batch its own part of the mesh stream. One workgroup: every invocation reads its
/// row's groups, the first lays them out one after the other, each from a whole multiple of its own group
/// size so that the draw's first instance names its first group, and every invocation writes its record. A
/// draw past the end of the stream runs nothing and is counted in [`stat::DROPPED`]; [`stat::WANTED`] keeps the room all of them asked for.
///
/// Push: the table of [`RegionArgs`] (64 bits), its rows, the stream's bytes.
fn mesh_regions(parallel: bool) -> Vec<u32> {
    let columns = if parallel { 4 } else { 2 };
    let (mut k, shared) = K::sharing(&[true, false, false], REGION_ROWS, columns * REGION_ROWS);
    let p_shared = k.b.ty_ptr(SC_WORKGROUP, k.t_u32);
    k.begin();
    let row_var = k.op(OP_VARIABLE, k.p_fn_u32, &[SC_FUNCTION]);
    let used_var = k.op(OP_VARIABLE, k.p_fn_u32, &[SC_FUNCTION]);
    let dropped_var = k.op(OP_VARIABLE, k.p_fn_u32, &[SC_FUNCTION]);
    let wanted_var = k.op(OP_VARIABLE, k.p_fn_u32, &[SC_FUNCTION]);
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let rows = k.arg(1);
    let size = k.arg(2);
    let i = k.invocation();
    k.set_table(&RECORD_FIELDS);
    k.packed = Some((i, i));
    let half = k.u32c(REGION_ROWS);
    // A row's groups, and at `half` further its group size, which its first group then replaces.
    let cell = |k: &mut K, row: u32| {
        let far = k.op(OP_IADD, k.t_u32, &[row, half]);
        [row, far].map(|at| k.op(OP_ACCESS_CHAIN, p_shared, &[shared, at]))
    };
    let wait = |k: &mut K| {
        let scope = k.u32c(SCOPE_WORKGROUP);
        let order = k.u32c(WORKGROUP_ACQUIRE_RELEASE);
        k.b.inst(OP_CONTROL_BARRIER, &[scope, scope, order]);
    };

    let factors = |k: &mut K, row: u32| {
        let start = k.u32c(2 * REGION_ROWS);
        let at = k.op(OP_IADD, k.t_u32, &[row, start]);
        cell(k, at)
    };
    let [groups_at, place_at] = cell(&mut k, i);
    k.b.inst(OP_STORE, &[groups_at, zero]);
    let live = k.op(OP_ULESS_THAN, k.t_bool, &[i, rows]);
    let [row, counted, given, run, read] = [(); 5].map(|()| k.id());
    k.select_if(live, row, read);
    k.label(row);
    let source = k.arg(0);
    let count_at = k.arg(2);
    let stats = k.arg(3);
    let index = k.arg(4);
    let group_bytes = k.arg(6);
    k.b.inst(OP_STORE, &[place_at, group_bytes]);
    if parallel {
        // Each live row computes ceil(2^32 / bytes) and its capacity before
        // the barrier. A group always contains at least one vec4.
        let [factor_at, room_at] = factors(&mut k, i);
        let max = k.u32c(u32::MAX);
        let floor = k.op(OP_UDIV, k.t_u32, &[max, group_bytes]);
        let factor = k.op(OP_IADD, k.t_u32, &[floor, one]);
        let room = k.op(OP_UDIV, k.t_u32, &[size, group_bytes]);
        k.b.inst(OP_STORE, &[factor_at, factor]);
        k.b.inst(OP_STORE, &[room_at, room]);
    }
    let nowhere = k.u64c(0);
    let has_count = k.op(OP_INOT_EQUAL, k.t_bool, &[count_at, nowhere]);
    k.select_if(has_count, counted, given);
    k.label(counted);
    let count = k.load32(count_at);
    k.branch(given);
    k.label(given);
    let all = k.u32c(u32::MAX);
    let count = k.op(OP_PHI, k.t_u32, &[count, counted, all, row]);
    let under = k.op(OP_ULESS_THAN, k.t_bool, &[index, count]);
    let end = k.id();
    k.select_if(under, run, end);
    k.label(run);
    let most = k.u32c(MESH_GROUPS);
    let (groups, _) = mesh_groups(&mut k, source, stats, most, zero);
    k.b.inst(OP_STORE, &[groups_at, groups]);
    k.branch(end);
    k.label(end);
    k.branch(read);
    k.label(read);
    wait(&mut k);

    let [place, placed] = [(); 2].map(|()| k.id());
    let others = k.op(OP_INOT_EQUAL, k.t_bool, &[i, zero]);
    let first = k.op(OP_LOGICAL_NOT, k.t_bool, &[others]);
    k.select_if(first, place, placed);
    k.label(place);
    for var in [row_var, used_var, dropped_var, wanted_var] {
        k.b.inst(OP_STORE, &[var, zero]);
    }
    let [header, step, next, exit] = [(); 4].map(|()| k.id());
    k.branch(header);
    k.label(header);
    let row = k.op(OP_LOAD, k.t_u32, &[row_var]);
    let more = k.op(OP_ULESS_THAN, k.t_bool, &[row, rows]);
    k.b.inst(OP_LOOP_MERGE, &[exit, next, 0]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[more, step, exit]);
    k.label(step);
    let [groups_at, place_at] = cell(&mut k, row);
    let groups = k.op(OP_LOAD, k.t_u32, &[groups_at]);
    let bytes = k.op(OP_LOAD, k.t_u32, &[place_at]);
    let used = k.op(OP_LOAD, k.t_u32, &[used_var]);
    let (start, room) = if parallel {
        const OP_UMUL_EXTENDED: u16 = 151;
        let [factor_at, room_at] = factors(&mut k, row);
        let factor = k.op(OP_LOAD, k.t_u32, &[factor_at]);
        let room = k.op(OP_LOAD, k.t_u32, &[room_at]);
        // The reciprocal rounds up by less than one unit. Since used < 2^32,
        // the high word is the floor or ceiling of used / bytes. Correct a
        // floor only when it falls short. Even the ceiling times bytes fits
        // in u32 (the 256 MiB stream plus at most one group of padding).
        let pair = k.b.ty_struct(&[k.t_u32, k.t_u32]);
        let product = k.op(OP_UMUL_EXTENDED, pair, &[used, factor]);
        let estimate = k.op(OP_COMPOSITE_EXTRACT, k.t_u32, &[product, 1]);
        let extent = k.op(OP_IMUL, k.t_u32, &[estimate, bytes]);
        let short = k.op(OP_ULESS_THAN, k.t_bool, &[extent, used]);
        let correction = k.op(OP_SELECT, k.t_u32, &[short, one, zero]);
        (k.op(OP_IADD, k.t_u32, &[estimate, correction]), room)
    } else {
        let last = k.op(OP_ISUB, k.t_u32, &[bytes, one]);
        let up = k.op(OP_IADD, k.t_u32, &[used, last]);
        let start = k.op(OP_UDIV, k.t_u32, &[up, bytes]);
        let room = k.op(OP_UDIV, k.t_u32, &[size, bytes]);
        (start, room)
    };
    let end = k.op(OP_IADD, k.t_u32, &[start, groups]);
    let over = k.op(OP_ULESS_THAN, k.t_bool, &[room, end]);
    let kept = k.op(OP_SELECT, k.t_u32, &[over, zero, groups]);
    k.b.inst(OP_STORE, &[groups_at, kept]);
    k.b.inst(OP_STORE, &[place_at, start]);
    let end = k.op(OP_IMUL, k.t_u32, &[end, bytes]);
    let ran = k.op(OP_INOT_EQUAL, k.t_bool, &[kept, zero]);
    let used = k.op(OP_SELECT, k.t_u32, &[ran, end, used]);
    k.b.inst(OP_STORE, &[used_var, used]);
    let lost = k.op(OP_ISUB, k.t_u32, &[groups, kept]);
    let dropped = k.op(OP_LOAD, k.t_u32, &[dropped_var]);
    let dropped = k.op(OP_IADD, k.t_u32, &[dropped, lost]);
    k.b.inst(OP_STORE, &[dropped_var, dropped]);
    // In two steps, so that the most groups of the biggest size stay below 32 bits.
    let up = |k: &mut K, value: u32, bits: u32| {
        let (most, bits) = (k.u32c((1 << bits) - 1), k.u32c(bits));
        let value = k.op(OP_IADD, k.t_u32, &[value, most]);
        k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[value, bits])
    };
    let pieces = up(&mut k, bytes, 8);
    let pieces = k.op(OP_IMUL, k.t_u32, &[pieces, groups]);
    let units = up(&mut k, pieces, WANTED_UNIT.ilog2() - 8);
    let wanted = k.op(OP_LOAD, k.t_u32, &[wanted_var]);
    let wanted = k.op(OP_IADD, k.t_u32, &[wanted, units]);
    k.b.inst(OP_STORE, &[wanted_var, wanted]);
    k.branch(next);
    k.label(next);
    let row = k.op(OP_IADD, k.t_u32, &[row, one]);
    k.b.inst(OP_STORE, &[row_var, row]);
    k.branch(header);
    k.label(exit);
    let stats = k.arg(3);
    let scope = k.u32c(SCOPE_DEVICE);
    for (var, word, op) in [(dropped_var, stat::DROPPED, OP_ATOMIC_IADD), (wanted_var, stat::WANTED, OP_ATOMIC_UMAX)] {
        let [tell, told] = [(); 2].map(|()| k.id());
        let value = k.op(OP_LOAD, k.t_u32, &[var]);
        let any = k.op(OP_INOT_EQUAL, k.t_bool, &[value, zero]);
        k.select_if(any, tell, told);
        k.label(tell);
        let delta = k.u64c(4 * word as u64);
        let at = k.add64(stats, delta);
        let at = k.op(OP_CONVERT_UTOPTR, k.p_mem_u32, &[at]);
        k.op(op, k.t_u32, &[at, scope, zero, value]);
        k.branch(told);
        k.label(told);
    }
    k.branch(placed);
    k.label(placed);
    wait(&mut k);

    let [write, done] = [(); 2].map(|()| k.id());
    k.select_if(live, write, done);
    k.label(write);
    let destination = k.arg(1);
    let vertices = k.arg(5);
    let [groups_at, place_at] = cell(&mut k, i);
    let groups = k.op(OP_LOAD, k.t_u32, &[groups_at]);
    let start = k.op(OP_LOAD, k.t_u32, &[place_at]);
    for (n, value) in [groups, one, one, vertices, groups, zero, start].into_iter().enumerate() {
        let offset = k.u64c(4 * n as u64);
        let at = k.add64(destination, offset);
        k.store32(at, value);
    }
    k.branch(done);
    k.label(done);
    k.end()
}

fn gather_queries() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 64);
    let body = k.id();
    let header = k.id();
    let check = k.id();
    let step = k.id();
    let next = k.id();
    let exit = k.id();
    let done = k.id();
    k.begin();
    let p_fn_u32 = k.p_fn_u32;
    let p_fn_u64 = k.p_fn_u64;
    let j_var = k.op(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);
    let sum_var = k.op(OP_VARIABLE, p_fn_u64, &[SC_FUNCTION]);
    let table = k.arg(0);
    let scratch = k.arg(1);
    let entries = k.arg(2);
    let i = k.invocation();
    let in_range = k.op(OP_ULESS_THAN, k.t_bool, &[i, entries]);
    k.select_if(in_range, body, done);
    k.label(body);
    let entry = k.offset(table, i, 24);
    let destination = k.load64(entry);
    let c8 = k.u64c(8);
    let list_at = k.add64(entry, c8);
    let list = k.load64(list_at);
    let c16 = k.u64c(16);
    let count_at = k.add64(entry, c16);
    let count = k.load32(count_at);
    let c20 = k.u64c(20);
    let binary_at = k.add64(entry, c20);
    let binary = k.load32(binary_at);
    let zero32 = k.u32c(0);
    let zero64 = k.u64c(0);
    let one32 = k.u32c(1);
    let one64 = k.u64c(1);
    k.b.inst(OP_STORE, &[j_var, zero32]);
    k.b.inst(OP_STORE, &[sum_var, zero64]);
    k.branch(header);
    k.label(header);
    k.b.inst(OP_LOOP_MERGE, &[exit, next, 0]);
    k.branch(check);
    k.label(check);
    let j = k.op(OP_LOAD, k.t_u32, &[j_var]);
    let more = k.op(OP_ULESS_THAN, k.t_bool, &[j, count]);
    k.b.inst(OP_BRANCH_CONDITIONAL, &[more, step, exit]);
    k.label(step);
    let slot_at = k.offset(list, j, 4);
    let slot = k.load32(slot_at);
    let value_at = k.offset(scratch, slot, 8);
    let value = k.load64(value_at);
    let sum = k.op(OP_LOAD, k.t_u64, &[sum_var]);
    let sum = k.add64(sum, value);
    k.b.inst(OP_STORE, &[sum_var, sum]);
    k.branch(next);
    k.label(next);
    let j_next = k.op(OP_IADD, k.t_u32, &[j, one32]);
    k.b.inst(OP_STORE, &[j_var, j_next]);
    k.branch(header);
    k.label(exit);
    let total = k.op(OP_LOAD, k.t_u64, &[sum_var]);
    let is_binary = k.op(OP_INOT_EQUAL, k.t_bool, &[binary, zero32]);
    let any = k.op(OP_INOT_EQUAL, k.t_bool, &[total, zero64]);
    let flag = k.op(OP_SELECT, k.t_u64, &[any, one64, zero64]);
    let result = k.op(OP_SELECT, k.t_u64, &[is_binary, flag, total]);
    k.store64(destination, result);
    k.branch(done);
    k.label(done);
    k.end()
}

fn predicate() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 1);
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let if_zero = k.arg(2);
    let low = k.load32(source);
    let four = k.u64c(4);
    let high_at = k.add64(source, four);
    let high = k.load32(high_at);
    let either = k.op(OP_BITWISE_OR, k.t_u32, &[low, high]);
    let zero = k.u32c(0);
    let one = k.u32c(1);
    let set = k.op(OP_INOT_EQUAL, k.t_bool, &[either, zero]);
    let wants_zero = k.op(OP_INOT_EQUAL, k.t_bool, &[if_zero, zero]);
    let clear = k.op(OP_LOGICAL_NOT, k.t_bool, &[set]);
    let render = k.op(OP_SELECT, k.t_bool, &[wants_zero, clear, set]);
    let value = k.op(OP_SELECT, k.t_u32, &[render, one, zero]);
    k.store32(destination, value);
    k.end()
}

fn to4(k: &mut K, texel: u32, shift: u32) -> u32 {
    let at = k.u32c(shift);
    let ff = k.u32c(0xff);
    let fifteen = k.u32c(15);
    let half = k.u32c(127);
    let full = k.u32c(255);
    let x = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[texel, at]);
    let x = k.op(OP_BITWISE_AND, k.t_u32, &[x, ff]);
    let x = k.op(OP_IMUL, k.t_u32, &[x, fifteen]);
    let x = k.op(OP_IADD, k.t_u32, &[x, half]);
    k.op(OP_UDIV, k.t_u32, &[x, full])
}

/// One R8G8B8A8_UNORM texel as A4R4G4B4_UNORM_PACK16: A in bits 12-15, R 8-11, G 4-7, B 0-3.
fn pack_texel(k: &mut K, texel: u32) -> u32 {
    let mut out = k.u32c(0);
    for (from, to) in [(0, 8), (8, 4), (16, 0), (24, 12)] {
        let c = to4(k, texel, from);
        let to = k.u32c(to);
        let c = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[c, to]);
        out = k.op(OP_BITWISE_OR, k.t_u32, &[out, c]);
    }
    out
}

fn unpack_texel(k: &mut K, half: u32) -> u32 {
    let mut out = k.u32c(0);
    let f = k.u32c(0xf);
    let seventeen = k.u32c(17);
    for (from, to) in [(8, 0), (4, 8), (0, 16), (12, 24)] {
        let at = k.u32c(from);
        let c = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[half, at]);
        let c = k.op(OP_BITWISE_AND, k.t_u32, &[c, f]);
        let c = k.op(OP_IMUL, k.t_u32, &[c, seventeen]);
        let to = k.u32c(to);
        let c = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[c, to]);
        out = k.op(OP_BITWISE_OR, k.t_u32, &[out, c]);
    }
    out
}

fn pack4() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 64);
    let body = k.id();
    let merge = k.id();
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let pairs = k.arg(2);
    let i = k.invocation();
    let live = k.op(OP_ULESS_THAN, k.t_bool, &[i, pairs]);
    k.select_if(live, body, merge);
    k.label(body);
    let first = k.offset(source, i, 8);
    let four = k.u64c(4);
    let second = k.add64(first, four);
    let a = k.load32(first);
    let b = k.load32(second);
    let a = pack_texel(&mut k, a);
    let b = pack_texel(&mut k, b);
    let sixteen = k.u32c(16);
    let b = k.op(OP_SHIFT_LEFT_LOGICAL, k.t_u32, &[b, sixteen]);
    let word = k.op(OP_BITWISE_OR, k.t_u32, &[a, b]);
    let out = k.offset(destination, i, 4);
    k.store32(out, word);
    k.branch(merge);
    k.label(merge);
    k.end()
}

fn unpack4() -> Vec<u32> {
    let mut k = K::new(&[true, true, false, false], 64);
    let body = k.id();
    let merge = k.id();
    k.begin();
    let source = k.arg(0);
    let destination = k.arg(1);
    let pairs = k.arg(2);
    let i = k.invocation();
    let live = k.op(OP_ULESS_THAN, k.t_bool, &[i, pairs]);
    k.select_if(live, body, merge);
    k.label(body);
    let at = k.offset(source, i, 4);
    let word = k.load32(at);
    let ffff = k.u32c(0xffff);
    let sixteen = k.u32c(16);
    let low = k.op(OP_BITWISE_AND, k.t_u32, &[word, ffff]);
    let high = k.op(OP_SHIFT_RIGHT_LOGICAL, k.t_u32, &[word, sixteen]);
    let a = unpack_texel(&mut k, low);
    let b = unpack_texel(&mut k, high);
    let first = k.offset(destination, i, 8);
    let four = k.u64c(4);
    let second = k.add64(first, four);
    k.store32(first, a);
    k.store32(second, b);
    k.branch(merge);
    k.label(merge);
    k.end()
}

#[cfg(test)]
mod tests {
    #[test]
    fn kernels_are_valid_spirv() {
        type Kernel = (&'static str, fn() -> Vec<u32>);
        let kernels: [Kernel; 15] = [
            ("dispatch_records", || super::dispatch_records(false)),
            ("dispatch_records tabled", || super::dispatch_records(true)),
            ("gather_queries", super::gather_queries),
            ("predicate", super::predicate),
            ("mesh_records", || super::mesh_records(false)),
            ("mesh_records tabled", || super::mesh_records(true)),
            ("mesh_records packed", || super::mesh_batch(true, true)),
            ("draw_records", || super::draw_records(false)),
            ("draw_records tabled", || super::draw_records(true)),
            ("pack4", super::pack4),
            ("unpack4", super::unpack4),
            ("mesh_streams", || super::mesh_streams(false)),
            ("mesh_streams tabled", || super::mesh_streams(true)),
            ("mesh_regions", || super::mesh_regions(false)),
            ("mesh_regions parallel", || super::mesh_regions(true)),
        ];
        let validators = kernels.map(|(name, make)| {
            let words = make();
            assert_eq!(words[0], 0x0723_0203, "{name}: SPIR-V magic");
            let mut child = std::process::Command::new("spirv-val")
                .args(["--target-env", "vulkan1.3", "-"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn spirv-val");
            {
                use std::io::Write;
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                child.stdin.take().unwrap().write_all(&bytes).unwrap();
            }
            (name, child)
        });
        for (name, child) in validators {
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "spirv-val failed for {name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    /// A batch's records run as one dispatch over a table of their arguments write what each would alone,
    /// output and stats: records of every length, with and without a count, a count past `max` included.
    #[test]
    #[ignore = "hardware: Vulkan compute with buffer device addresses"]
    fn a_table_of_records_writes_what_each_record_would_alone() {
        use crate::vk::VkContext;
        use crate::vk::harness::Runner;
        use super::{RECORD_ROW, RecordArgs};

        let runner = Runner::new(VkContext::global().expect("Vulkan")).expect("harness runner");
        let source = runner.buffer(1 << 20).expect("source");
        // SAFETY: the buffer is host-visible and `1 << 20` bytes.
        let words = unsafe { std::slice::from_raw_parts_mut(source.mapped.cast::<u32>(), (1 << 20) / 4) };
        for (i, w) in words.iter_mut().enumerate() {
            let mixed = (i as u32).wrapping_mul(2_654_435_761) >> 20;
            *w = if i % 17 == 0 { mixed << 12 } else { mixed % 300 };
        }
        let count_at = source.device_address + 4;
        words[1] = 5;
        // (stride, max, a count, `words` or `most`)
        let records: [(u32, u32, bool, u32); 8] = [(12, 1, false, 4), (16, 3, false, 5), (20, 100, true, 4), (12, 4, true, 5), (32, 700, false, 5), (12, 64, false, 4), (24, 65, true, 4), (20, 2, true, 5)];
        let flat = |bytes: &[u8]| bytes.to_vec();
        for (name, make, limit) in [
            ("dispatch", super::dispatch_records as fn(bool) -> Vec<u32>, None),
            ("draw", super::draw_records, None),
            ("mesh", super::mesh_records, None),
            ("mesh packed", super::mesh_records, Some(13)),
            ("mesh singles", super::mesh_records, Some(1)),
        ] {
            let packed = limit.is_some();
            let data = records.map(|(s, n, c, w)| (s, n.min(limit.unwrap_or(n)), c, w));
            let records = if packed { &data[..7] } else { &data[..] };
            let alone = runner.pipeline(&make(false), true).expect("pipeline");
            let code = if packed { super::mesh_batch(true, true) } else { make(true) };
            let tabled = runner.pipeline(&code, !packed).expect("tabled pipeline");
            let page = 1u64 << 15;
            let out = [runner.buffer(8 * page as usize).expect("out"), runner.buffer(8 * page as usize).expect("out")];
            let stats = [runner.buffer(8 * 4096).expect("stats"), runner.buffer(8 * 4096).expect("stats")];
            for buffer in out.iter().chain(&stats) {
                unsafe { buffer.mapped.cast::<u8>().write_bytes(0, buffer.size as usize) };
            }
            let args = |pass: usize, k: usize| {
                let (stride, max, counted, last) = records[k];
                RecordArgs {
                    source: source.device_address + 4096 * k as u64,
                    destination: out[pass].device_address + page * k as u64,
                    count: if counted { count_at } else { 0 },
                    stats: stats[pass].device_address + 4096 * k as u64,
                    stride,
                    max,
                    words: last,
                    pad: 0,
                }
            };
            let push = |args: &[u8]| {
                let mut push = [0u32; 64];
                for (w, chunk) in push.iter_mut().zip(args.chunks(4)) {
                    *w = u32::from_le_bytes(chunk.try_into().expect("four bytes"));
                }
                push
            };
            for (k, record) in records.iter().enumerate() {
                let args = args(0, k);
                // SAFETY: `RecordArgs` is `repr(C)` words with no padding.
                let bytes = unsafe { std::slice::from_raw_parts((&raw const args).cast::<u8>(), size_of::<RecordArgs>()) };
                runner.dispatch_title(alone, &push(bytes), [record.1.div_ceil(64), 1, 1]).expect("alone");
            }
            let table = runner.buffer(records.len() * RECORD_ROW as usize).expect("table");
            for k in 0..records.len() {
                let args = args(1, k);
                // SAFETY: the table is host-visible and holds a row for every record.
                unsafe { table.mapped.add(k * RECORD_ROW as usize).cast::<RecordArgs>().write_unaligned(args) };
            }
            let max = records.iter().map(|r| r.1).max().unwrap();
            let mut table_push = push(&table.device_address.to_le_bytes());
            let rows = records.len() as u32;
            let groups = if packed {
                let (groups, shift) = super::packed_grid(rows, max);
                table_push[2] = rows;
                table_push[3] = shift;
                [groups, 1, 1]
            } else {
                [max.div_ceil(64), rows, 1]
            };
            runner.dispatch_title(tabled, &table_push, groups).expect("tabled");
            // SAFETY: both passes are done and the buffers host-visible.
            let read = |b: &crate::vk::VkBufferAlloc| unsafe { flat(std::slice::from_raw_parts(b.mapped, b.size as usize)) };
            assert!(read(&out[0]) == read(&out[1]), "{name}: the tabled run's records differ from each alone");
            let (a, b) = (read(&stats[0]), read(&stats[1]));
            // Which odd record a block keeps is the last wave's to store it, alone or not: the counts are what's exact.
            let sample = |w: usize| (super::stat::ODD_AT..super::stat::ODD + 5).contains(&(w % 1024));
            let differ: Vec<usize> = (0..a.len() / 4).filter(|&w| !sample(w) && a[4 * w..4 * w + 4] != b[4 * w..4 * w + 4]).collect();
            assert!(differ.is_empty(), "{name}: the tabled run's stats differ from each alone at words {differ:?}");
            assert!(read(&out[0]).iter().any(|&b| b != 0), "{name}: nothing was written");
            runner.destroy(alone);
            runner.destroy(tabled);
        }
    }

    /// Batched mesh draws of different group sizes share the stream without overlapping, in order, and one
    /// that does not fit runs nothing and is counted instead of writing past the end.
    #[test]
    #[ignore = "hardware: Vulkan compute with buffer device addresses"]
    fn batched_mesh_draws_take_their_own_part_of_the_stream() {
        use super::{MESH_GROUPS, REGION_ROWS, RegionArgs, STREAM_RECORD, stat};
        use crate::vk::VkContext;
        use crate::vk::harness::Runner;

        /// Groups asked for, a count and the draw's index under it, bytes of a group, groups run, first group.
        type Draw = (u32, Option<(u32, u32)>, u32, u32, u32);
        let draws: [Draw; 9] = [
            (3, None, 100, 3, 0),
            (2, None, 256, 2, 2),
            (0, None, 64, 0, 16),
            (5, Some((2, 1)), 64, 5, 16),
            (5, Some((2, 2)), 64, 0, 21),
            (MESH_GROUPS + 1, None, 64, 0, 21),
            (MESH_GROUPS, None, 1 << 17, 0, 1),
            (4, None, 1000, 4, 2),
            (30, None, 1000, 0, 6),
        ];
        let size = 10_000;

        let runner = Runner::new(VkContext::global().expect("Vulkan")).expect("harness runner");
        let memory = runner.buffer(1 << 20).expect("memory");
        // SAFETY: the buffer is host-visible and `1 << 20` bytes.
        let words = unsafe { std::slice::from_raw_parts_mut(memory.mapped.cast::<u32>(), (1 << 20) / 4) };
        words.fill(0);
        let at = |word: usize| memory.device_address + 4 * word as u64;
        let (records, counts, stats, out, table) = (0x1000, 0x2000, 0x3000, 0x4000, 0x8000);
        // Every row past the last draw is given groups: only as many rows as the batch has may be placed.
        for k in 0..REGION_ROWS as usize {
            let (groups, count, group_bytes, ..) = draws.get(k).copied().unwrap_or((1, None, 64, 0, 0));
            words[records + 3 * k..][..3].copy_from_slice(&[groups, 1, 1]);
            words[counts + k] = count.map_or(0, |(n, _)| n);
            let args = RegionArgs {
                source: at(records + 3 * k),
                destination: at(out) + STREAM_RECORD * k as u64,
                count: count.map_or(0, |_| at(counts + k)),
                stats: at(stats),
                index: count.map_or(0, |(_, index)| index),
                vertices: 3 * k as u32 + 3,
                group_bytes,
                pad: 0,
            };
            // SAFETY: the table lies inside the buffer, which holds `REGION_ROWS` rows past it.
            unsafe { words.as_mut_ptr().add(table).cast::<RegionArgs>().add(k).write_unaligned(args) };
        }
        let mut push = [0; 64];
        push[..4].copy_from_slice(&[at(table) as u32, (at(table) >> 32) as u32, draws.len() as u32, size]);
        let pipeline = runner.pipeline(&super::mesh_regions(false), true).expect("pipeline");
        runner.dispatch_title(pipeline, &push, [1, 1, 1]).expect("placed");
        runner.destroy(pipeline);

        // SAFETY: the dispatch is done and its writes are visible to the host.
        let words = unsafe { std::slice::from_raw_parts(memory.mapped.cast::<u32>(), (1 << 20) / 4) };
        let record = |k: usize| &words[out + STREAM_RECORD as usize / 4 * k..][..STREAM_RECORD as usize / 4];
        for (k, &(.., groups, first)) in draws.iter().enumerate() {
            let placed = record(k);
            assert_eq!(placed[..6], [groups, 1, 1, 3 * k as u32 + 3, groups, 0], "draw {k}");
            if groups != 0 {
                assert_eq!(placed[6], first, "draw {k}: its first group");
            }
        }
        assert_eq!(record(draws.len()), [0; 7], "a row past the batch was placed");
        assert_eq!(words[stats + stat::DROPPED], MESH_GROUPS + 30);
        // Draws that did not fit count too, and the biggest must not wrap around.
        let wanted = draws.iter().zip([3, 2, 0, 5, 0, 0, MESH_GROUPS, 4, 30]).map(|(&(.., bytes, _, _), groups)| {
            let units = u64::from(groups) * u64::from(bytes.div_ceil(256)) * 256;
            units.div_ceil(super::WANTED_UNIT) as u32
        });
        assert_eq!(words[stats + stat::WANTED], wanted.sum::<u32>());
        assert_eq!(words[stats + stat::REFUSED], 1);
    }
}

#[cfg(test)]
mod region_tests;
