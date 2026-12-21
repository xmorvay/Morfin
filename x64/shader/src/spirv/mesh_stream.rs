use crate::gfx10::{self, Encoding, Fields};

use super::builder::SpirvBuilder;
use super::ops::*;
use super::{MeshTopology, ShaderOptions, ShaderStage, SpirvError};

pub const STREAM_ADDRESS: u32 = 32;
pub const STREAM_FIRST_GROUP: u32 = STREAM_ADDRESS + 2;
/// The address, two words, of the word holding where in the stream the dispatch's first group goes.
pub const STREAM_BASE: u32 = STREAM_ADDRESS + 3;

#[derive(Clone, Copy, Debug)]
pub struct MeshStream {
    pub topology: MeshTopology,
    pub primitives: u32,
    vertices: u32,
    clip: u32,
    cull: u32,
    params: u32,
    writes_memory: bool,
}

impl MeshStream {
    pub fn new(code: &[u8], opts: &ShaderOptions) -> Result<Self, SpirvError> {
        if opts.stage != ShaderStage::Mesh || opts.payload_bytes != 0 || opts.ngg_es_verts == 0 {
            return Err(SpirvError::Lowering(
                "mesh streams require a standalone NGG mesh program".into(),
            ));
        }
        let (clip, cull) = if opts.vs_pos_format == 0 {
            (0, 0)
        } else {
            crate::native::clip_distances(opts.vs_pos_format, opts.vs_clip_cntl)
                .map_err(|e| SpirvError::Lowering(e.to_string()))?
        };
        let mut params = 0u32;
        let mut writes = false;
        for inst in gfx10::decode(code)? {
            writes |= writes_memory(&inst);
            if inst.encoding == Encoding::Exp
                && let Fields::Exp {
                    target: t @ 32..=63,
                    ..
                } = inst.fields(opts.wave64)
            {
                params |= 1 << (t - 32);
            }
        }
        // The vertex reader can map one export to several locations, including halves
        // and per-primitive inputs. Use its map and keep the full layout for unknown reads.
        if opts.target.compact_mesh_streams() && opts.pixel_reads.0.is_some() {
            let mut remaining = params;
            while remaining != 0 {
                let param = remaining.trailing_zeros() as u8;
                remaining &= remaining - 1;
                if !super::lower::param_places(opts, param).iter().any(|p| p.read) {
                    params &= !(1 << param);
                }
            }
        }
        Ok(Self {
            topology: opts.mesh_topology,
            primitives: opts.mesh_max_primitives.clamp(1, 256),
            vertices: opts.mesh_max_vertices.clamp(1, 256),
            clip,
            cull,
            params,
            writes_memory: writes,
        })
    }

    fn corners(self) -> u32 {
        match self.topology {
            MeshTopology::Points => 1,
            MeshTopology::Lines => 2,
            MeshTopology::Triangles => 3,
        }
    }

    pub fn draw_vertices(self) -> u32 {
        self.primitives * self.corners()
    }

    pub(super) fn lanes(self) -> u32 {
        self.vertices.max(self.primitives)
    }

    fn vectors(self) -> u32 {
        1 + (self.clip + self.cull).div_ceil(4)
    }

    fn array(self, slot: u32) -> u32 {
        self.primitives.next_multiple_of(4) * 4 + slot * self.lanes() * 16
    }

    pub fn group_bytes(self) -> u32 {
        self.array(self.vectors() + self.params.count_ones())
    }

    pub(super) fn slot(self, target: u8) -> Option<u32> {
        match target {
            12..=14 if u32::from(target - 12) < self.vectors() => Some(u32::from(target - 12)),
            32..=63 => {
                let bit = 1 << (target - 32);
                (self.params & bit != 0)
                    .then(|| self.vectors() + (self.params & (bit - 1)).count_ones())
            }
            _ => None,
        }
    }

    /// Whether the program writes memory besides its stream: its dispatches keep their place among the draws.
    pub fn writes_memory(self) -> bool {
        self.writes_memory
    }

    pub(super) fn group(self, b: &mut SpirvBuilder, pc: u32, group: u32) -> u32 {
        let lo = push(b, pc);
        let hi = push(b, pc + 1);
        let pair = b.ty_uvec2();
        let address = b.composite_construct(pair, &[lo, hi]);
        let long = b.ty_u64();
        let base = b.bitcast(long, address);
        let word = b.ty_u32();
        let bytes = b.const_u32(self.group_bytes());
        let offset = b.emit_res(OP_I_MUL, word, &[group, bytes]);
        let offset = b.emit_res(OP_U_CONVERT, long, &[offset]);
        b.emit_res(OP_I_ADD, long, &[base, offset])
    }

    pub(super) fn pointer(
        self,
        b: &mut SpirvBuilder,
        group: u32,
        lane: u32,
        target: u8,
    ) -> Option<u32> {
        let word = b.ty_u32();
        let long = b.ty_u64();
        let (start, size, ty) = if target == 20 {
            (0, 4, word)
        } else {
            (self.array(self.slot(target)?), 16, b.ty_vec4_f32())
        };
        let stride = b.const_u32(size);
        let offset = b.emit_res(OP_I_MUL, word, &[lane, stride]);
        let start = b.const_u32(start);
        let offset = b.emit_res(OP_I_ADD, word, &[offset, start]);
        let offset = b.emit_res(OP_U_CONVERT, long, &[offset]);
        let address = b.emit_res(OP_I_ADD, long, &[group, offset]);
        let block = b.ty_phys_buf_block(ty, size);
        let ptr = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, block);
        let block = b.emit_res(OP_CONVERT_U_TO_PTR, ptr, &[address]);
        let ptr = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, ty);
        let zero = b.const_u32(0);
        Some(b.access_chain(ptr, block, &[zero]))
    }

    pub fn vertex(self, opts: &ShaderOptions) -> Vec<u32> {
        let mut b = SpirvBuilder::new(EXEC_MODEL_VERTEX, "main");
        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let word = b.ty_u32();
        let boolean = b.ty_bool();
        let vec4 = b.ty_vec4_f32();
        let vertex = input(&mut b, BUILTIN_VERTEX_INDEX);
        let instance = input(&mut b, BUILTIN_INSTANCE_INDEX);
        let group = self.group(&mut b, 0, instance);
        let corners = b.const_u32(self.corners());
        let primitive = b.emit_res(OP_U_DIV, word, &[vertex, corners]);
        let corner = b.emit_res(OP_U_MOD, word, &[vertex, corners]);
        let ptr = self.pointer(&mut b, group, primitive, 20).unwrap();
        let packed = b.load_aligned(word, ptr, 4);
        let cull = b.const_u32(1 << 31);
        let mut live = b.emit_res(OP_U_LESS_THAN, boolean, &[packed, cull]);
        let width = b.const_u32(9);
        let limit = b.const_u32(self.vertices);
        for i in 0..self.corners() {
            let shift = b.const_u32(i * 10);
            let idx = b.emit_res(OP_BITFIELD_U_EXTRACT, word, &[packed, shift, width]);
            let valid = b.emit_res(OP_U_LESS_THAN, boolean, &[idx, limit]);
            live = b.emit_res(OP_LOGICAL_AND, boolean, &[live, valid]);
        }
        let pos = output(&mut b, vec4, DEC_BUILTIN, BUILTIN_POSITION);
        let draw = b.alloc_id();
        let skip = b.alloc_id();
        let done = b.alloc_id();
        b.selection_merge(done);
        b.branch_cond(live, draw, skip);
        b.label(skip);
        let one = b.const_f32(1.0);
        let two = b.const_f32(2.0);
        let outside = b.const_composite(vec4, &[two, two, two, one]);
        b.store(pos, outside);
        b.branch(done);
        b.label(draw);
        let ten = b.const_u32(10);
        let shift = b.emit_res(OP_I_MUL, word, &[corner, ten]);
        let idx = b.emit_res(OP_BITFIELD_U_EXTRACT, word, &[packed, shift, width]);
        let read = |b: &mut SpirvBuilder, lane, target| {
            let ptr = self.pointer(b, group, lane, target).unwrap();
            b.load_aligned(vec4, ptr, 16)
        };
        let position = read(&mut b, idx, 12);
        b.store(pos, position);
        let distances: Vec<_> = (1..self.vectors())
            .map(|k| read(&mut b, idx, 12 + k as u8))
            .collect();
        for (len, first, cap, builtin) in [
            (self.clip, 0, CAP_CLIP_DISTANCE, BUILTIN_CLIP_DISTANCE),
            (
                self.cull,
                self.clip,
                CAP_CULL_DISTANCE,
                BUILTIN_CULL_DISTANCE,
            ),
        ] {
            if len == 0 {
                continue;
            }
            b.add_capability(cap);
            let float = b.ty_f32();
            let array = b.ty_array(float, len);
            let out = output(&mut b, array, DEC_BUILTIN, builtin);
            let values: Vec<_> = (first..first + len)
                .map(|n| b.composite_extract(float, distances[n as usize / 4], n % 4))
                .collect();
            let value = b.composite_construct(array, &values);
            b.store(out, value);
        }
        for param in 0..32 {
            if self.params & (1 << param) == 0 {
                continue;
            }
            let mut value = None;
            let mut halves = None;
            for place in super::lower::param_places(opts, param).into_iter().filter(|p| p.read) {
                let lane = if place.per_primitive { primitive } else { idx };
                let val = *value.get_or_insert_with(|| read(&mut b, lane, 32 + param));
                let (ty, stored) = match place.half {
                    None => (vec4, val),
                    Some(high) => {
                        let (lo, hi) = *halves.get_or_insert_with(|| super::lower::unpack_halves(&mut b, val));
                        let half = b.ty_f16();
                        (b.ty_vec(half, 4), if high { hi } else { lo })
                    }
                };
                let out = output(&mut b, ty, DEC_LOCATION, place.location);
                if place.per_primitive {
                    b.decorate(out, DEC_FLAT, &[]);
                }
                b.store(out, stored);
            }
        }
        b.branch(done);
        b.label(done);
        b.ret();
        b.finish(entry)
    }
}

/// Whether `inst` stores to or is atomic on a buffer, an image or plain memory; not scratch, LDS or GDS.
fn writes_memory(inst: &gfx10::Instruction) -> bool {
    let Some(name) = inst.name() else { return false };
    let access = match inst.encoding {
        Encoding::Mubuf => name.strip_prefix("buffer_"),
        Encoding::Mtbuf => name.strip_prefix("tbuffer_"),
        Encoding::Mimg => name.strip_prefix("image_"),
        Encoding::Global => name.strip_prefix("global_"),
        Encoding::Flat => name.strip_prefix("flat_"),
        Encoding::Smem => name.strip_prefix("s_buffer_").or_else(|| name.strip_prefix("s_")),
        _ => None,
    };
    access.is_some_and(|access| access.starts_with("store") || access.starts_with("atomic"))
}

/// The dispatch's first group in the stream, read from the word [`STREAM_BASE`] points at.
pub(super) fn base(b: &mut SpirvBuilder) -> u32 {
    let lo = push(b, STREAM_BASE);
    let hi = push(b, STREAM_BASE + 1);
    let pair = b.ty_uvec2();
    let address = b.composite_construct(pair, &[lo, hi]);
    let long = b.ty_u64();
    let address = b.bitcast(long, address);
    let word = b.ty_u32();
    let block = b.ty_phys_buf_block(word, 4);
    let ptr = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, block);
    let block = b.emit_res(OP_CONVERT_U_TO_PTR, ptr, &[address]);
    let ptr = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, word);
    let zero = b.const_u32(0);
    let at = b.access_chain(ptr, block, &[zero]);
    b.load_aligned(word, at, 4)
}

pub(super) fn push(b: &mut SpirvBuilder, index: u32) -> u32 {
    let word = b.ty_u32();
    let ty = b.ty_ptr(SC_PUSH_CONSTANT, word);
    let pc = b.push_constants_var();
    b.add_interface_var(pc);
    let zero = b.const_u32(0);
    let at = b.const_u32(index);
    let ptr = b.access_chain(ty, pc, &[zero, at]);
    b.load(word, ptr)
}

fn input(b: &mut SpirvBuilder, builtin: u32) -> u32 {
    let word = b.ty_u32();
    let ptr = b.ty_ptr(SC_INPUT, word);
    let var = b.global_var(ptr, SC_INPUT);
    b.decorate(var, DEC_BUILTIN, &[builtin]);
    b.add_interface_var(var);
    b.load(word, var)
}

fn output(b: &mut SpirvBuilder, ty: u32, decoration: u32, value: u32) -> u32 {
    let ptr = b.ty_ptr(SC_OUTPUT, ty);
    let var = b.global_var(ptr, SC_OUTPUT);
    b.decorate(var, decoration, &[value]);
    b.add_interface_var(var);
    var
}

#[cfg(test)]
mod tests {
    use crate::gfx10::{self, Instruction};

    fn one(words: &[u32]) -> Instruction {
        const S_ENDPGM: u32 = 0xbf81_0000;
        let code: Vec<u8> = words.iter().chain(&[S_ENDPGM]).flat_map(|w| w.to_le_bytes()).collect();
        gfx10::decode(&code).unwrap().remove(0)
    }

    /// A program that writes memory must not be batched ahead of the draws before it.
    #[test]
    fn only_stores_and_atomics_outside_the_program_write_memory() {
        let cases: [(&[u32], &str, bool); 12] = [
            (&[0xe070_0000, 0x0002_0004], "buffer_store_dword", true),
            (&[0xe0c8_0000, 0x0002_0004], "buffer_atomic_add", true),
            (&[0xe804_0000, 0x0002_0004], "tbuffer_store_format_x", true),
            (&[0xf020_0f08, 0x0002_0004], "image_store", true),
            (&[0xdc70_8000, 0x037d_0004], "global_store_dword", true),
            (&[0xdc70_0000, 0x0000_0004], "flat_store_dword", true),
            (&[0xf440_0000, 0xfa00_0000], "s_store_dword", true),
            (&[0xdc70_4000, 0x0000_0004], "scratch_store_dword", false),
            (&[0xd834_0000, 0x0000_0302], "ds_write_b32", false),
            (&[0xe030_0000, 0x0002_0004], "buffer_load_dword", false),
            (&[0xf400_0000, 0xfa00_0000], "s_load_dword", false),
            (&[0x7e00_0300], "v_mov_b32", false),
        ];
        for (words, name, want) in cases {
            let inst = one(words);
            assert_eq!(inst.name(), Some(name));
            assert_eq!(super::writes_memory(&inst), want, "{name}");
        }
    }
}
