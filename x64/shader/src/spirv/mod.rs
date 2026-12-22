mod builder;
mod c2;
pub use c2::{SUN_BIAS_WORD, SUN_INSET, sun_caster_program, sun_mask_program};
mod cfg;
pub use cfg::BarrierPaths;
mod addresses;
mod check;
mod dead_code;
mod dead_stores;
mod exact;
mod execflow;
mod float_mode;
mod fp_clean;
pub mod fsr4;
pub mod ftz_probe;
pub use float_mode::{FloatModeRoute, unsupported_float_mode};
mod gvn;
mod mem2reg;
mod harness;
mod image;
mod image_indexed;
pub mod indexed_abi;
mod lower;
pub mod family;
mod mem;
pub mod merged;
use mem::CARD_CHECK_SCALAR_LOAD;
pub use mem::{
    CARD_CHECK_HEAD, CARD_CHECK_KEPT, CARD_CHECK_KINDS, CARD_CHECK_RECORD, CARD_FORMATS_GFX12,
    card_format_candidates, gfx11_buffer_format,
};
pub mod op_tally;
pub(crate) mod ops;
mod pcrel;
mod psin;
pub use psin::{PixelIo, pixel_io};
mod rayquery;
pub use rayquery::{RayRegs, RayWalk, rayquery_walks};
mod ray_nodes;
mod reduce;
pub mod rect_gs;
mod rounding;
mod rt_census;
pub use rt_census::{Lift, ProgramCensus, Site, Totals, Verdict, rt_census};
pub use rounding::{HalfRounding, follows as follows_half_rounding, rounds_by_mode};
mod salu;
mod shape;
mod simplify;
pub use shape::{SpirvShape, spirv_shape};
mod table_cbv;
pub use table_cbv::table_cbv_resources;
mod target;
pub use target::{Addresses, DenormIndependence, Descriptors, LdsLimits, RayNodes, Target, Wave64};
mod buffer_modes;
pub use buffer_modes::census as buffer_modes_census;
mod mesh_stream;
pub use mesh_stream::{MeshStream, STREAM_ADDRESS, STREAM_BASE, STREAM_FIRST_GROUP};
mod task;
#[cfg(test)]
mod tests;
pub mod tsharp;
mod turns;
mod valu;
pub(crate) use turns::turns_fixed;
pub(crate) mod wave64;
mod wave_plan;

use crate::ShaderError;
use crate::native::{HwStage, NativeProgram, StageIo};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Compute,
    Vertex,
    Pixel,
    Mesh,
    Amplification,
    Geometry,
    Hull,
    Domain,
}

impl From<HwStage> for ShaderStage {
    fn from(s: HwStage) -> Self {
        match s {
            HwStage::Cs => ShaderStage::Compute,
            HwStage::Vs | HwStage::Ls | HwStage::Es => ShaderStage::Vertex,
            HwStage::Ps => ShaderStage::Pixel,
            HwStage::Ms => ShaderStage::Mesh,
            HwStage::As => ShaderStage::Amplification,
            HwStage::Gs => ShaderStage::Geometry,
            HwStage::Hs => ShaderStage::Hull,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MeshTopology {
    Points,
    Lines,
    #[default]
    Triangles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HostGfx {
    #[default]
    Gfx10_3,
    Gfx11,
    Gfx12,
    Gfx10_1,
}

impl HostGfx {
    pub fn gfx10(self) -> bool {
        matches!(self, Self::Gfx10_1 | Self::Gfx10_3)
    }

    pub fn from_version(version: u32) -> Option<Self> {
        match version {
            0x0a01 => Some(Self::Gfx10_1),
            0x0a03 => Some(Self::Gfx10_3),
            0x0b00 | 0x0b05 | 0x0b07 => Some(Self::Gfx11),
            0x0c00 => Some(Self::Gfx12),
            _ => None,
        }
    }

    pub fn title_tsharp(self, mut t: [u32; 8]) -> [u32; 8] {
        if self != Self::Gfx12 {
            return t;
        }
        let base = t[1] >> 25 & 31;
        let last = t[3] >> 15 & 31;
        let moved = t[3] >> 12 & 7 | (base >> 4) << 3 | (last >> 4) << 4;
        t[1] = t[1] & !(31 << 25) | moved << 25;
        t[3] = t[3] & !(0xff << 12) | (base & 15) << 12 | (last & 15) << 16;
        t
    }

    pub fn host_tsharp(self, mut t: [u32; 8]) -> [u32; 8] {
        if self != Self::Gfx12 {
            return t;
        }
        let moved = t[1] >> 25 & 31;
        let base = t[3] >> 12 & 15 | (moved >> 3 & 1) << 4;
        let last = t[3] >> 16 & 15 | (moved >> 4 & 1) << 4;
        t[1] = t[1] & !(31 << 25) | base << 25;
        t[3] = t[3] & !(0xff << 12) | (moved & 7) << 12 | last << 15;
        t
    }
}

pub const DISPATCH_THREADS: u32 = 32;

pub const QUAD_HIDDEN: u32 = 63;
pub const PIXEL_OFFSETS: u32 = 32;
pub const MESH_OFFSET: u32 = PIXEL_OFFSETS + 1;

#[derive(Clone, Copy, Debug, Hash)]
pub struct MeshOffset {
    first: usize,
    next: usize,
    pub bytes: u32,
}

impl MeshOffset {
    pub fn for_program(code: &[u8]) -> Option<Self> {
        let mut first = (0, 0);
        let mut next = (0, 0);
        for (i, pair) in code.as_chunks::<4>().0.windows(2).enumerate().rev() {
            let op = u32::from_le_bytes(pair[0]) >> 18;
            let load = u32::from_le_bytes(pair[1]);
            if !matches!(op, 0x3d08 | 0x3d09) || load & !0x1fc != 0xfa00_0000 {
                continue;
            }
            let bytes = load & 0x1fc;
            if !(80..320).contains(&bytes) {
                continue;
            }
            if bytes == 280 && first.1 != 0 {
                return Some(Self {
                    first: first.0,
                    next: if next.1 == first.1 + 4 { next.0 } else { usize::MAX },
                    bytes: first.1,
                });
            }
            next = first;
            first = (i * 4, bytes);
        }
        None
    }

    fn delta(self, site: usize, offset: i32) -> Option<u32> {
        let delta = if site == self.first { 0 } else if site == self.next { 4 } else { return None };
        (offset as u32 == self.bytes + delta).then_some(delta)
    }
}

#[derive(Clone, Copy, Debug, Hash)]
pub struct PixelOffsets {
    base: u32,
    pub word: u32,
}

impl PixelOffsets {
    fn load(first: u32, second: u32) -> Option<(u32, u32)> {
        let index = second >> 5 & 15;
        (matches!(first >> 18, 0x3d02 | 0x3d03) && second & !0x1e0 == 0xfa00_0000 && index != 0)
            .then_some((first & 63, index))
    }

    pub fn for_program(code: &[u8]) -> Option<Self> {
        if code.len() < 4096 {
            return None;
        }
        let mut loads = code
            .as_chunks::<4>()
            .0
            .windows(2)
            .filter_map(|pair| Self::load(u32::from_le_bytes(pair[0]), u32::from_le_bytes(pair[1])));
        let (base, first) = loads.next()?;
        let mut offsets = Self { base, word: first };
        let mut shift = 4;
        for (source, index) in loads {
            if source == base && offsets.slot(index).is_none() {
                offsets.word |= index << shift;
                shift += 4;
                if shift == 32 {
                    break;
                }
            }
        }
        Some(offsets)
    }

    fn slot(self, index: u32) -> Option<u32> {
        (0..8).find(|i| (self.word >> (4 * i)) & 15 == index)
    }

    fn shift(self, inst: &crate::gfx10::Instruction, offset: i32) -> Option<u32> {
        let &[first, second] = inst.words.as_slice() else { return None };
        let (base, index) = Self::load(first, second)?;
        if base != self.base || offset as u32 != index << 5 {
            return None;
        }
        self.slot(index).map(|i| 4 * i)
    }
}

pub const MESH_ROW_WORDS: std::ops::Range<usize> = 9..15;
pub const MESH_ROW_COUNT: u32 = 7;
pub const MESH_GROUPS: u32 = 65535;
pub const MATERIAL_DRAW_COUNT: u32 = 6;
pub const MATERIAL_WORDS: std::ops::Range<usize> = 8..17;

pub const fn material_row(index: u32) -> std::ops::Range<usize> {
    let offset = (MATERIAL_WORDS.end - MATERIAL_WORDS.start) * index as usize;
    MATERIAL_WORDS.start + offset..MATERIAL_WORDS.end + offset
}

pub const fn mesh_row(index: u32) -> std::ops::Range<usize> {
    let offset = 8 * index as usize;
    MESH_ROW_WORDS.start + offset..MESH_ROW_WORDS.end + offset
}

pub const MESH_ROW_PREFIX: std::ops::Range<usize> = mesh_row(1).end..mesh_row(1).end + 2;
pub const MATERIAL_PREFIX: std::ops::Range<usize> = QUAD_HIDDEN as usize - 1..QUAD_HIDDEN as usize + 1;

const _: () = {
    assert!(material_row(MATERIAL_DRAW_COUNT - 1).end <= MATERIAL_PREFIX.start);
    assert!(MATERIAL_DRAW_COUNT > 0 && MATERIAL_DRAW_COUNT <= MESH_ROW_COUNT);
    assert!(mesh_row(1).start >= 17);
    assert!(MESH_ROW_PREFIX.end <= mesh_row(2).start);
    assert!(mesh_row(MESH_ROW_COUNT - 1).end <= QUAD_HIDDEN as usize);
};

/// The push-constant word that names which program of a merged compute program runs.
pub const VARIANT: u32 = 35;

/// The programs merged into one compute program: per console offset, the bit mask of the
/// programs an instruction belongs to. Unlisted instructions belong to all of them. Bit `n` is
/// the program that runs when push-constant word [`VARIANT`] holds `n`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Variants(pub std::sync::Arc<[(u32, u32)]>);

impl Variants {
    pub fn mask(&self, offset: usize) -> Option<u32> {
        let at = u32::try_from(offset).ok()?;
        self.0.binary_search_by_key(&at, |&(o, _)| o).ok().map(|k| self.0[k].1)
    }
}

pub const PROBE_REGS: usize = 12;
pub const PROBE_KEPT: u32 = 1 << 16;
pub const LIVE_PROBE_ADDRESS: u32 = 36;
pub const LIVE_PROBE_GROUPS: u32 = 65_532;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeReg {
    Scalar(u8),
    Vector(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeGroup {
    X(u32),
    Each([u32; 3]),
    LiveX,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComputeProbe {
    pub ring: u64,
    pub after: u32,
    pub group: ProbeGroup,
    pub regs: [Option<ProbeReg>; PROBE_REGS],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Probe {
    Compute(ComputeProbe),
}

pub fn read_by_pixel(producer: &mut ShaderOptions, cntl: &[u32], in_control: u32, vs_out_config: u32, splits: &[(u8, u8)]) {
    if psin::wants_link(cntl, in_control, splits) {
        producer.ps_input_cntl = cntl.to_vec();
        producer.ps_in_control = in_control;
        producer.vs_out_config = vs_out_config;
        producer.ps_input_splits = splits.to_vec();
    }
}

pub fn pixel_link_wanted(cntl: &[u32], in_control: u32, splits: &[(u8, u8)]) -> bool {
    psin::wants_link(cntl, in_control, splits)
}

pub fn pixel_splits(code: &[u8], cntl: &[u32], in_control: u32, opts: &ShaderOptions) -> Vec<(u8, u8)> {
    psin::splits_wanted(cfg::Cfg::build(code, opts.wave64, 0), cntl, in_control, opts)
}

pub fn checked_pixel_splits(
    code: &[u8],
    cntl: &[u32],
    in_control: u32,
    opts: &ShaderOptions,
) -> Result<Vec<(u8, u8)>, crate::ShaderError> {
    let inputs = crate::native::checked_interpolation(code, cntl, in_control, opts.wave64)?;
    if !psin::may_split(&inputs, opts.ps_input_addr) {
        return Ok(Vec::new());
    }
    let cfg = cfg::Cfg::from_decoded(inputs.instructions, code.len(), opts.wave64, 0);
    Ok(psin::splits_wanted(cfg, cntl, in_control, opts))
}

pub fn pixel_reads(code: &[u8], opts: &ShaderOptions) -> Option<[u64; 4]> {
    psin::reads(code, opts).map(|(mask, _)| mask)
}

/// A location mask alone cannot distinguish flat reads from interpolated ones.
pub fn rect_interpolates_all(code: &[u8], opts: &ShaderOptions) -> bool {
    psin::reads(code, opts).is_some_and(|(_, interpolated_only)| interpolated_only)
}

pub fn written_outputs(code: &[u8], opts: &ShaderOptions) -> Option<[u64; 4]> {
    lower::written_locations(code, opts)
}

pub fn program_id(code: &[u8]) -> u32 {
    code.iter().fold(0x811c_9dc5u32, |h, &b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}
pub const AMPLIFICATION_TABLE: u32 = task::TABLE_DWORD;

#[derive(Debug, Clone, Copy, Default)]
pub struct HashedVertexExtents(pub bool);

impl std::hash::Hash for HashedVertexExtents {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        if self.0 {
            state.write(b"pengvin-ia-exact-byte-extents-v1");
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HashedPixelReads(pub Option<[u64; 4]>);

impl std::hash::Hash for HashedPixelReads {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        if let Some(reads) = self.0 {
            if reads == [reads[0]; 4] {
                state.write(b"pengvin-pixel-reads-v1");
                state.write(&reads[0].to_le_bytes());
            } else {
                state.write(b"pengvin-pixel-channels-v1");
                for mask in reads {
                    state.write(&mask.to_le_bytes());
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HashedTableCbvs(pub Vec<crate::native::UsedResource>);

impl std::ops::Deref for HashedTableCbvs {
    type Target = Vec<crate::native::UsedResource>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for HashedTableCbvs {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl From<Vec<crate::native::UsedResource>> for HashedTableCbvs {
    fn from(v: Vec<crate::native::UsedResource>) -> Self {
        Self(v)
    }
}

impl std::hash::Hash for HashedTableCbvs {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        if !self.0.is_empty() {
            state.write(b"pengvin-table-cbv-v1");
            self.0.hash(state);
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShaderOptions {
    /// Resolve the third sun cascade through its own depth descriptor.
    pub separate_sun_depth: bool,
    /// Match caster overlap and receiver bias on the extended fourth sun cascade.
    pub long_sun_depth: bool,
    pub stage: ShaderStage,
    pub target: Target,
    pub wave64: bool,
    pub vgprs: u16,
    pub workgroup_size: [u32; 3],
    pub lds_bytes: u32,
    pub scratch_bytes: u32,
    pub user_sgpr_count: u8,
    pub user_sgpr_base: u32,
    pub ps_output_kinds: [u8; 8],
    pub compute_rsrc2: u32,
    pub ps_input_addr: u32,
    pub ps_in_control: u32,
    pub ps_input_cntl: Vec<u32>,
    pub ps_input_splits: Vec<(u8, u8)>,
    pub vs_out_config: u32,
    pub ps_col_format: u32,
    pub ps_shader_mask: u32,
    pub ps_z_format: u32,
    pub db_shader_control: u32,
    pub ps_baryc_cntl: u32,
    pub ps_per_sample: bool,
    /// The pipeline blends with a second source (D3D12 `SRC1_*` factors): export 1 is that source,
    /// declared at Location 0 Index 1 as Vulkan dual-source blending reads it, not at Location 1.
    pub ps_dual_source: bool,
    pub vs_clip_cntl: u32,
    pub vs_pos_format: u32,
    pub mesh_max_vertices: u32,
    pub mesh_max_primitives: u32,
    pub mesh_topology: MeshTopology,
    pub mesh_statistics: bool,
    pub mesh_rows: bool,
    pub mesh_draws: bool,
    pub ngg_es_verts: u32,
    pub payload_bytes: u32,
    pub dispatch_threads: bool,
    pub float_mode: u8,
    pub entry_point: String,
    pub strip_custom_ext_for_validation: bool,
    pub harness: Option<crate::harness::Mode>,
    pub probe: Option<Probe>,
    /// Console buffer formats (bit `n`: `GFX10_FORMAT` n) whose typed loads, then stores, the card does itself, by index alone on GFX12 or GFX11 with `gfx11_native_buffers`;
    /// 0: none, every such access is translated in full.
    pub card_formats: [u128; 2],
    /// Every buffer access translated in full on a GFX12 host too, none on the card's own buffer
    /// instructions (`native_buffers`): the reference the card tests hold those instructions to.
    pub full_buffers: bool,
    pub gfx1151_buffers: bool,
    pub card_missed: Option<u64>,
    pub card_range: Option<(u32, u32)>,
    pub card_check: Option<u64>,
    pub card_check_program: u32,
    pub card_check_takes: bool,
    pub vertex_buffer_extents: HashedVertexExtents,
    pub table_cbvs: HashedTableCbvs,
    /// Compact replay with typed image arrays and relocated samplers.
    /// The caller has validated a read-only table containing only float or
    /// normalized images. Do not declare unused integer or storage read paths.
    /// Image stores and atomics are unaffected and must still be checked.
    pub float_srv_only: bool,
    /// The isolated comparison supplies a private COMPACT_FEEDBACK_BYTES
    /// allocation via push constants after checking the read-only program.
    pub compact_feedback: bool,
    pub rq_null_tlas_counter: Option<u64>,
    /// A ray-tracing part's switch: the word's address and the part's bit. While the bit is set, this
    /// program's ray queries see no TLAS, so its rays miss; the host flips it live, with no new build.
    pub rq_part_off: Option<(u64, u32)>,
    /// Set when the code is several compute programs merged into one.
    pub variants: Option<Variants>,
    pub pixel_offsets: Option<PixelOffsets>,
    pub mesh_offset: Option<MeshOffset>,
    pub pixel_reads: HashedPixelReads,
}

impl std::hash::Hash for ShaderOptions {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let Self {
            stage,
            target,
            wave64,
            vgprs,
            workgroup_size,
            lds_bytes,
            scratch_bytes,
            user_sgpr_count,
            user_sgpr_base,
            ps_output_kinds,
            compute_rsrc2,
            ps_input_addr,
            ps_in_control,
            ps_input_cntl,
            ps_input_splits,
            vs_out_config,
            ps_col_format,
            ps_shader_mask,
            ps_z_format,
            db_shader_control,
            ps_baryc_cntl,
            ps_per_sample,
            ps_dual_source,
            vs_clip_cntl,
            vs_pos_format,
            mesh_max_vertices,
            mesh_max_primitives,
            mesh_topology,
            mesh_statistics,
            mesh_rows,
            mesh_draws,
            ngg_es_verts,
            payload_bytes,
            dispatch_threads,
            float_mode,
            entry_point,
            strip_custom_ext_for_validation,
            harness,
            probe,
            card_formats,
            full_buffers,
            gfx1151_buffers,
            card_missed,
            card_range,
            card_check,
            card_check_program,
            card_check_takes,
            vertex_buffer_extents,
            table_cbvs,
            float_srv_only,
            compact_feedback,
            rq_null_tlas_counter,
            rq_part_off,
            variants,
            pixel_offsets,
            mesh_offset,
            pixel_reads,
            separate_sun_depth,
            long_sun_depth,
        } = self;
        if let Some(offsets) = pixel_offsets {
            state.write(b"pengvin-pixel-offsets-v1");
            std::hash::Hash::hash(offsets, state);
        }
        if let Some(offset) = mesh_offset {
            state.write(b"pengvin-mesh-offset-v1");
            std::hash::Hash::hash(offset, state);
        }
        if *long_sun_depth {
            state.write(b"sun-c3-handoff-v5");
        }
        if *separate_sun_depth {
            state.write(b"sun-depth-8192-v3");
        }
        let Target {
            gfx,
            descriptors: _,
            addresses: _,
            wave64: _,
            ray_nodes: _,
            compute_derivative_groups,
            pack_half_not_rtz,
            native_mix_f16,
            rounds_halves_toward_zero,
            fragment_barycentric,
            gfx11_native_buffers,
            gfx11_mix_flushes_denormals,
            stencil_export: _,
            lds_limits: _,
            mesh_via_compute,
            rdna1_compact_streams: _,
            rdna1_box_unroll: _,
            rdna1_box_keys: _,
            uniform_mesh_outputs: _,
            guarded_lane_shuffle: _,
            widen_rcp_f16: _,
            nvidia_shapes: _,
            turns: _,
            log2: _,
            flushes_f32_denormals: _,
            keeps_f32_denormals: _,
            denorm_independence: _,
            partial_hw_f32_flush: _,
            keeps_nan_payloads: _,
            split_utof: _,
            f2i_sat: _,
            rtz_f32: _,
            abs_as_select: _,
            quad_mask_word,
            fast_shaders,
        } = target;
        if *mesh_via_compute && matches!(stage, ShaderStage::Mesh | ShaderStage::Pixel) {
            state.write(b"mesh-stream-v1");
        }
        if *stage == ShaderStage::Mesh && pixel_reads.0.is_some() && target.compact_mesh_streams() {
            state.write(b"pengvin-compact-mesh-stream-v1");
        }
        std::hash::Hash::hash(stage, state);
        std::hash::Hash::hash(compute_derivative_groups, state);
        std::hash::Hash::hash(wave64, state);
        std::hash::Hash::hash(vgprs, state);
        std::hash::Hash::hash(workgroup_size, state);
        std::hash::Hash::hash(lds_bytes, state);
        std::hash::Hash::hash(scratch_bytes, state);
        std::hash::Hash::hash(user_sgpr_count, state);
        std::hash::Hash::hash(user_sgpr_base, state);
        std::hash::Hash::hash(ps_output_kinds, state);
        std::hash::Hash::hash(compute_rsrc2, state);
        std::hash::Hash::hash(ps_input_addr, state);
        std::hash::Hash::hash(ps_in_control, state);
        std::hash::Hash::hash(ps_input_cntl, state);
        std::hash::Hash::hash(ps_input_splits, state);
        std::hash::Hash::hash(vs_out_config, state);
        std::hash::Hash::hash(ps_col_format, state);
        std::hash::Hash::hash(ps_shader_mask, state);
        std::hash::Hash::hash(ps_z_format, state);
        std::hash::Hash::hash(db_shader_control, state);
        // The slot of the quad-mask variant's flag (deleted by #1795 D35), so that every key on a host
        // that sets the mask on the card is the one its unmasked translation had.
        std::hash::Hash::hash(&false, state);
        std::hash::Hash::hash(ps_baryc_cntl, state);
        std::hash::Hash::hash(ps_per_sample, state);
        std::hash::Hash::hash(vs_clip_cntl, state);
        std::hash::Hash::hash(vs_pos_format, state);
        std::hash::Hash::hash(mesh_max_vertices, state);
        std::hash::Hash::hash(mesh_max_primitives, state);
        std::hash::Hash::hash(mesh_topology, state);
        if *mesh_rows {
            state.write(b"pengvin-mesh-grid-v2");
        }
        if *mesh_draws {
            state.write(b"pengvin-mesh-materials-v1");
        }
        if *mesh_statistics {
            state.write(b"pengvin-mesh-statistics-v1");
        }
        std::hash::Hash::hash(ngg_es_verts, state);
        std::hash::Hash::hash(payload_bytes, state);
        std::hash::Hash::hash(dispatch_threads, state);
        std::hash::Hash::hash(gfx, state);
        std::hash::Hash::hash(pack_half_not_rtz, state);
        std::hash::Hash::hash(native_mix_f16, state);
        std::hash::Hash::hash(float_mode, state);
        std::hash::Hash::hash(rounds_halves_toward_zero, state);
        std::hash::Hash::hash(fragment_barycentric, state);
        std::hash::Hash::hash(entry_point, state);
        std::hash::Hash::hash(strip_custom_ext_for_validation, state);
        std::hash::Hash::hash(harness, state);
        std::hash::Hash::hash(probe, state);
        std::hash::Hash::hash(card_formats, state);
        std::hash::Hash::hash(full_buffers, state);
        if *gfx1151_buffers {
            state.write(b"pengvin-gfx1151-vsharp-v1");
        }
        std::hash::Hash::hash(gfx11_native_buffers, state);
        std::hash::Hash::hash(gfx11_mix_flushes_denormals, state);
        std::hash::Hash::hash(card_missed, state);
        std::hash::Hash::hash(card_range, state);
        std::hash::Hash::hash(card_check, state);
        std::hash::Hash::hash(card_check_program, state);
        std::hash::Hash::hash(card_check_takes, state);
        std::hash::Hash::hash(vertex_buffer_extents, state);
        std::hash::Hash::hash(table_cbvs, state);
        if *float_srv_only {
            std::hash::Hash::hash(float_srv_only, state);
            if *compact_feedback { state.write(b"compact-heap-feedback-v1"); }
        }
        std::hash::Hash::hash(pixel_reads, state);
        target.hash_seams(state);
        target.hash_extra_facts(state);
        target.hash_nvidia_shapes(state);
        target.hash_partial_hw_f32_flush(state);
        target.hash_f2i_sat(state);
        target.hash_abs_as_select(state);
        target.hash_rtz_f32(state);
        if target.rdna1_boxes() {
            if target.rdna1_box_keys {
                state.write(b"pengvin-rdna1-box-keys-v1");
            }
            if target.rdna1_box_unroll {
                state.write(b"pengvin-rdna1-box-unroll-v1");
            }
        }
        if *quad_mask_word && *stage == ShaderStage::Pixel {
            state.write(b"pengvin-quad-mask-word-v1");
        }
        if !*fast_shaders {
            state.write(b"pengvin-fast-shaders-off-v1");
        }
        if let Some(va) = rq_null_tlas_counter {
            state.write(b"pengvin-rq-null-tlas-v1");
            std::hash::Hash::hash(va, state);
        }
        if let Some(part) = rq_part_off {
            state.write(b"pengvin-rq-part-off-v1");
            std::hash::Hash::hash(part, state);
        }
        // Only when set: every key made without dual-source blending stays as it was.
        if *ps_dual_source {
            state.write(b"pengvin-ps-dual-source-v1");
        }
        if let Some(v) = variants {
            state.write(b"pengvin-variants-v1");
            std::hash::Hash::hash(v, state);
        }
        if self.native_rdna3() {
            state.write(b"pengvin-rdna3-render-v1");
        }
    }
}

impl Default for ShaderOptions {
    fn default() -> Self {
        Self {
            separate_sun_depth: false,
            long_sun_depth: false,
            stage: ShaderStage::Compute,
            target: Target::default(),
            wave64: true,
            vgprs: 0,
            workgroup_size: [64, 1, 1],
            lds_bytes: 0,
            scratch_bytes: 0,
            user_sgpr_count: 16,
            user_sgpr_base: 0,
            vertex_buffer_extents: HashedVertexExtents(false),
            ps_output_kinds: [0; 8],
            compute_rsrc2: 0,
            ps_input_addr: 0,
            ps_in_control: 0,
            ps_input_cntl: Vec::new(),
            ps_input_splits: Vec::new(),
            vs_out_config: 0,
            ps_col_format: 0,
            ps_shader_mask: 0,
            ps_z_format: 0,
            db_shader_control: 0,
            ps_baryc_cntl: 0,
            ps_per_sample: false,
            ps_dual_source: false,
            vs_clip_cntl: 0,
            vs_pos_format: 0,
            mesh_max_vertices: 256,
            mesh_max_primitives: 256,
            mesh_topology: MeshTopology::Triangles,
            mesh_statistics: false,
            mesh_rows: false,
            mesh_draws: false,
            ngg_es_verts: 0,
            payload_bytes: 0,
            dispatch_threads: false,
            float_mode: crate::native::FLOAT_MODE,
            entry_point: "main".to_string(),
            strip_custom_ext_for_validation: false,
            harness: None,
            probe: None,
            card_formats: [0; 2],
            full_buffers: false,
            gfx1151_buffers: false,
            card_missed: None,
            card_range: None,
            card_check: None,
            card_check_program: 0,
            card_check_takes: false,
            table_cbvs: HashedTableCbvs::default(),
            float_srv_only: false,
            compact_feedback: false,
            rq_null_tlas_counter: None,
            rq_part_off: None,
            variants: None,
            pixel_offsets: None,
            mesh_offset: None,
            pixel_reads: HashedPixelReads::default(),
        }
    }
}

impl ShaderOptions {
    fn native_rdna3(&self) -> bool {
        self.target.gfx == HostGfx::Gfx11
            && self.target.gfx11_native_buffers
            && self.target.native_lanes()
            && self.target.fast_shaders
            && !self.target.nvidia_shapes
            && matches!(self.stage, ShaderStage::Mesh | ShaderStage::Pixel | ShaderStage::Compute)
            && self.harness.is_none()
            && self.probe.is_none()
            && self.card_check.is_none()
            && self.card_range.is_none()
            && mem::native_buffers_allowed(self)
    }

    fn supports_mesh_grid(&self, plan: &task::MeshPlan<'_>) -> bool {
        match self.target.gfx {
            HostGfx::Gfx10_1 => false,
            HostGfx::Gfx10_3 | HostGfx::Gfx12 => matches!(plan.counts, Some(exact::Counts::Exact(_))),
            HostGfx::Gfx11 => self.native_rdna3(),
        }
    }

    fn share_wave_headers(&self) -> bool {
        self.stage == ShaderStage::Compute
            && self.native_rdna3()
            && !self.dispatch_threads
            && self.variants.is_none()
            && whole_waves(self).is_none()
    }

    fn hardware_pixel_quads(&self) -> bool {
        self.stage == ShaderStage::Pixel && self.native_rdna3() && !self.target.quad_mask_word
    }

    fn opaque_gbuffer(&self) -> bool {
        self.hardware_pixel_quads()
            && self.db_shader_control == 0x10
            && matches!(self.ps_col_format, 0x44444 | 0x444444)
            && self.ps_z_format == 0
            && !self.ps_per_sample
            && !self.ps_dual_source
    }

    fn compact_buffer_ops(&self) -> bool {
        self.target.gfx != HostGfx::Gfx11 || self.stage == ShaderStage::Mesh && self.native_rdna3()
    }

    pub fn from_native(prog: &NativeProgram) -> Self {
        let mut opts = Self {
            stage: ShaderStage::from(prog.stage),
            wave64: prog.wave64,
            vgprs: prog.vgprs,
            float_mode: prog.float_mode,
            ..Self::default()
        };
        match &prog.io {
            StageIo::Cs(cs) => {
                opts.workgroup_size = [
                    cs.threads[0].max(1),
                    cs.threads[1].max(1),
                    cs.threads[2].max(1),
                ];
                opts.compute_rsrc2 = cs.rsrc2;
                opts.lds_bytes = cs.lds_bytes();
                opts.user_sgpr_count = cs.user_sgprs();
            }
            StageIo::Ps {
                input_addr,
                db_shader_control,
                per_sample,
                formats,
                ..
            } => {
                opts.ps_input_addr = *input_addr;
                opts.db_shader_control = *db_shader_control;
                opts.ps_per_sample = *per_sample;
                if let Some(f) = formats {
                    opts.ps_col_format = f.col;
                    opts.ps_z_format = f.z;
                }
            }
            StageIo::Ms(ms) => {
                opts.workgroup_size = [ms.threads.max(1), 1, 1];
                opts.lds_bytes = ms.lds_bytes;
                opts.mesh_max_vertices = ms.max_vertices.clamp(1, 256);
                opts.mesh_max_primitives = ms.max_primitives.clamp(1, 256);
                opts.mesh_topology = match ms.topology {
                    1 => MeshTopology::Lines,
                    _ => MeshTopology::Triangles,
                };
                opts.vs_clip_cntl = ms.clip_cntl;
            }
            StageIo::As(io) => {
                opts.workgroup_size = [
                    io.cs.threads[0].max(1),
                    io.cs.threads[1].max(1),
                    io.cs.threads[2].max(1),
                ];
                opts.compute_rsrc2 = io.cs.rsrc2;
                opts.lds_bytes = io.cs.lds_bytes();
                opts.user_sgpr_count = io.cs.user_sgprs();
                opts.payload_bytes = io.payload_bytes;
            }
            StageIo::Vs { .. } | StageIo::None => {}
        }
        opts
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiteralSamplerSlot {
    pub ssharp: [u32; 4],
    pub compare: bool,
    pub word_offset: usize,
}

#[derive(Debug, Clone)]
pub struct CompiledShader {
    pub stage: ShaderStage,
    pub words: Vec<u32>,
    pub entry_point: String,
    pub workgroup_size: [u32; 3],
    pub lds_dwords: u32,
    pub uses_raw_desc: bool,
    pub uses_bvh64: bool,
    pub uses_demote: bool,
    pub wave64: bool,
    pub harness_points: Vec<(u32, u32)>,
    pub literal_samplers: Vec<LiteralSamplerSlot>,
}

impl CompiledShader {
    pub fn as_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for &w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SpirvError {
    #[error(transparent)]
    Shader(#[from] ShaderError),
    #[error("unsupported GFX10 instruction at {offset:#x}: {opcode}")]
    UnsupportedOpcode { offset: usize, opcode: String },
    #[error("SPIR-V lowering error: {0}")]
    Lowering(String),
    #[error("GFX10 code at {offset:#x}: refused address: {reason}")]
    CodeAddress { offset: usize, reason: String },
}

fn compute_derivative_mode([linear, _]: [bool; 2], [x, y, z]: [u32; 3]) -> Option<(u32, u32)> {
    use ops::*;
    (linear && x * y * z % 4 == 0).then_some((
        CAP_COMPUTE_DERIVATIVE_GROUP_LINEAR_KHR,
        EXEC_MODE_DERIVATIVE_GROUP_LINEAR_KHR,
    ))
}

pub(crate) fn quad_derivatives(
    cfg: &cfg::Cfg,
    options: &ShaderOptions,
    local_size: [u32; 3],
) -> Option<(u32, u32)> {
    if options.stage != ShaderStage::Compute || options.harness.is_some() || !execflow::derives_from_quads(cfg) {
        return None;
    }
    compute_derivative_mode(options.target.compute_derivative_groups, local_size)
}

pub(crate) fn whole_waves(options: &ShaderOptions) -> Option<u32> {
    let lanes = if options.wave64 { 64 } else { 32 };
    let threads: u32 = options.workgroup_size.iter().map(|&t| t.max(1)).product();
    (options.stage == ShaderStage::Compute && options.harness.is_none() && !threads.is_multiple_of(lanes))
        .then(|| threads.div_ceil(lanes) * lanes)
}

pub(crate) fn flat_local_size(options: &ShaderOptions) -> Option<u32> {
    if let Some(lanes) = whole_waves(options) {
        return Some(lanes);
    }
    if options.stage == ShaderStage::Compute
        && options.harness.is_none()
        && options.target.wave64 == Wave64::Paired
    {
        let [x, y, z] = options.workgroup_size.map(|t| t.max(1));
        if y > 1 || z > 1 || !x.is_multiple_of(32) {
            let threads = x.saturating_mul(y).saturating_mul(z);
            return Some(threads.div_ceil(32) * 32);
        }
    }
    None
}

pub(crate) fn local_id_maxima(options: &ShaderOptions) -> [u32; 3] {
    let [x, y, z] = options.workgroup_size.map(|t| t.max(1));
    let z = flat_local_size(options).map_or(z - 1, |n| (n.max(1) - 1) / x.saturating_mul(y));
    [x - 1, y - 1, z]
}

pub(crate) fn every_lane_on_host(options: &ShaderOptions) -> bool {
    let lanes = if options.wave64 { 64 } else { 32 };
    let threads: u32 = options.workgroup_size.iter().map(|&t| t.max(1)).product();
    options.harness.is_none()
        && match options.stage {
            ShaderStage::Compute => true,
            ShaderStage::Mesh => threads.is_multiple_of(lanes),
            _ => false,
        }
}

fn grid_reads_only(cfg: &cfg::Cfg, wave64: bool) -> bool {
    cfg.blocks.iter().flat_map(|b| &b.insts).all(|i| {
        i.name().is_some_and(|n| !n.contains("store") && !n.contains("atomic"))
            && !matches!(i.fields(wave64), crate::gfx10::Fields::Ds { gds: true, .. })
    })
}

pub fn mesh_grid_pixel_supported(code: &[u8], opts: &ShaderOptions) -> bool {
    use crate::gfx10::{Dpp, Fields};
    if opts.stage != ShaderStage::Pixel || !opts.native_rdna3()
        || opts.user_sgpr_base != 0 || usize::from(opts.user_sgpr_count) > MATERIAL_WORDS.end
    {
        return false;
    }
    let Ok((cfg, _)) = lifted(code, opts) else { return false };
    grid_reads_only(&cfg, opts.wave64) && cfg.blocks.iter().flat_map(|b| &b.insts).all(|i| {
        if i.name().is_none_or(|n| n.contains("lane") || n.starts_with("v_mbcnt") || n.contains("bvh")) {
            return false;
        }
        match i.fields(opts.wave64) {
            Fields::Ds { .. } | Fields::Buffer { .. } => false,
            Fields::Valu(v) => matches!(v.dpp,
                None | Some(Dpp::Row { ctrl: 0..=255, row_mask: 15, bank_mask: 15, .. })),
            _ => true,
        }
    })
}

pub fn mesh_grid_supported(code: &[u8], opts: &ShaderOptions) -> bool {
    if opts.stage != ShaderStage::Mesh || !opts.wave64
        || !opts.target.native_lanes() || opts.target.uniform_mesh_outputs || opts.target.nvidia_shapes
        || opts.mesh_statistics || opts.harness.is_some() || opts.probe.is_some()
        || opts.ngg_es_verts == 0 || opts.payload_bytes != 0 || opts.user_sgpr_base != 0
        || !(10..=17).contains(&opts.user_sgpr_count)
    {
        return false;
    }
    let Ok((cfg, _)) = lifted(code, opts) else { return false };
    if !grid_reads_only(&cfg, opts.wave64) {
        return false;
    }
    let cfg::CfgPlan::Structured(cfg::Region::Seq(seq)) = cfg.plan() else { return false };
    task::mesh_plan(&cfg, &seq, opts).is_some_and(|plan| opts.supports_mesh_grid(&plan))
}

pub fn translate_gfx10_to_spirv(
    code: &[u8],
    options: &ShaderOptions,
) -> Result<CompiledShader, SpirvError> {
    translate(code, options, None)
}

fn translate(
    code: &[u8],
    options: &ShaderOptions,
    trace: Option<&mut family::Trace>,
) -> Result<CompiledShader, SpirvError> {
    if let Some(seam) = options.target.unported() {
        return Err(SpirvError::Lowering(format!("the target asks for {seam}, which is not ported yet")));
    }
    float_mode::refuse_start(code, options.float_mode)?;
    let (cfg, rq_plan) = lifted(code, options)?;
    let plan = task::analyze(&cfg, code, options)?;
    // The group keeps `Paired`'s flat shape; the lowering is the one for a host's own waves.
    let flat = flat_local_size(options);
    let halves;
    let wave_halves = !rq_plan.is_active() && wave_plan::halves_apart(&cfg, options);
    let options = if wave_halves {
        halves = ShaderOptions {
            target: Target { wave64: Wave64::Native, ..options.target },
            ..options.clone()
        };
        &halves
    } else {
        options
    };
    lower::lower_program(&cfg, options, &plan, &rq_plan, flat, wave_halves, trace)
}

fn lifted(code: &[u8], options: &ShaderOptions) -> Result<(cfg::Cfg, rayquery::Plan), SpirvError> {
    let mut cfg = cfg::Cfg::build(code, options.wave64, options.vgprs)?;
    if let Some(variants) = &options.variants {
        if options.wave64 || options.stage != ShaderStage::Compute {
            return Err(SpirvError::Lowering("merged programs are wave32 compute only".into()));
        }
        if options.target.nvidia_shapes {
            cfg.guard_variants_structured(variants, options.harness.is_none())?;
        } else {
            cfg.guard_variants(variants)?;
        }
    }
    float_mode::refuse(code, &cfg)?;
    if options.target.wave64 == Wave64::Paired
        && options.wave64
        && options.harness.is_none()
        && matches!(options.stage, ShaderStage::Mesh | ShaderStage::Amplification)
    {
        let left_out = if options.stage == ShaderStage::Mesh {
            cfg.barriers_left_out()
        } else {
            std::collections::HashSet::new()
        };
        cfg.split_paired_w64_blocks(&left_out);
    }
    if (options.dispatch_threads && options.stage == ShaderStage::Compute) || whole_waves(options).is_some() {
        cfg.modifies_exec = true;
    }
    let rq_plan = if options.target.ray_nodes == RayNodes::Structures
        && options.stage == ShaderStage::Compute
        && options.harness.is_none()
    {
        let mut rq = rayquery::analyze(&cfg, options.wave64);
        if !rq.unrewritten_hit_loads.is_empty() {
            let first = &rq.unrewritten_hit_loads[0].2;
            return Err(SpirvError::Lowering(format!(
                "rayquery: {} unrewritten post-hit load(s) in {:08x} (first: {first})",
                rq.unrewritten_hit_loads.len(),
                program_id(code),
            )));
        }
        if rq.is_active() && options.variants.is_some() {
            return Err(SpirvError::Lowering("merged programs make no ray queries".into()));
        }
        if rq.is_active() {
            rq.share_gather_stacks(&cfg, code, options);
            rq.apply_to_cfg(&mut cfg, options.wave64);
        }
        rq
    } else {
        rayquery::Plan::default()
    };
    Ok((cfg, rq_plan))
}

#[doc(hidden)]
pub use wave64::UniformW64Census;

#[doc(hidden)]
pub fn uniform_w64_census(
    code: &[u8],
    options: &ShaderOptions,
) -> (Result<CompiledShader, SpirvError>, UniformW64Census) {
    wave64::UNIFORM_W64_CENSUS.with(|c| *c.borrow_mut() = Some(UniformW64Census::default()));
    let out = translate_gfx10_to_spirv(code, options);
    let census = wave64::UNIFORM_W64_CENSUS
        .with(|c| c.borrow_mut().take())
        .unwrap_or_default();
    (out, census)
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct ControlFlowShape {
    pub plan: &'static str,
    pub blocks: usize,
    pub dispatch_entries: usize,
    pub back_edges: usize,
    pub calls: bool,
    pub indirect: bool,
    pub modifies_exec: bool,
}

#[doc(hidden)]
pub fn half_rounding(code: &[u8], wave64: bool, float_mode: u8) -> Result<HalfRounding, SpirvError> {
    Ok(rounding::of(&cfg::Cfg::build(code, wave64, 0)?, float_mode))
}

pub fn half_results(code: &[u8], wave64: bool, float_mode: u8) -> Result<Vec<(usize, &'static str, Option<u8>)>, SpirvError> {
    Ok(rounding::rounded(&cfg::Cfg::build(code, wave64, 0)?, float_mode))
}

pub fn control_flow_shape(code: &[u8], wave64: bool) -> Result<ControlFlowShape, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let mut back_edges = 0;
    let mut calls = false;
    let mut indirect = false;
    for b in &cfg.blocks {
        match b.term {
            cfg::Terminator::Jump(t) => back_edges += usize::from(t <= b.id),
            cfg::Terminator::Branch { taken, not_taken, .. } => {
                back_edges += usize::from(taken <= b.id) + usize::from(not_taken <= b.id && not_taken != taken);
            }
            cfg::Terminator::Call { .. } => calls = true,
            cfg::Terminator::IndirectJump { .. } => indirect = true,
            cfg::Terminator::End => {}
        }
    }
    let (plan, dispatch_entries) = match cfg.plan() {
        cfg::CfgPlan::SingleBlock => ("single", 0),
        cfg::CfgPlan::Structured(_) => ("structured", 0),
        cfg::CfgPlan::StateMachine => (
            cfg.structure().err().unwrap_or("state_machine"),
            cfg.plan_state_machine().entries.len(),
        ),
    };
    Ok(ControlFlowShape {
        plan,
        blocks: cfg.blocks.len(),
        dispatch_entries,
        back_edges,
        calls,
        indirect,
        modifies_exec: cfg.modifies_exec,
    })
}

#[doc(hidden)]
pub fn barrier_shape(code: &[u8], wave64: bool, stage: ShaderStage) -> Result<(BarrierPaths, BarrierPaths), SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let console = cfg.barrier_paths(&std::collections::HashSet::new());
    let left_out = if stage == ShaderStage::Mesh { cfg.barriers_left_out() } else { Default::default() };
    Ok((console, cfg.barrier_paths(&left_out)))
}

pub fn full_compute_waves([x, y, z]: [u32; 3]) -> bool {
    let threads = x.saturating_mul(y).saturating_mul(z);
    threads != 0 && threads.is_multiple_of(64)
}

pub fn independent_lanes(words: &[u32]) -> bool {
    use ops::*;
    let [SPIRV_MAGIC, _, _, _, _, body @ ..] = words else { return false };
    let mut instructions = body;
    let mut whole = false;
    let mut glsl = None;
    let mut raw = None;
    while let Some(&inst) = instructions.first() {
        let count = (inst >> 16) as usize;
        let Some((op, rest)) = instructions.split_at_checked(count) else { return false };
        if count == 0 {
            return false;
        }
        match (inst & 0xffff, op) {
            (OP_EXT_INST_IMPORT, [_, id, name @ ..]) => {
                let bytes = name.iter().flat_map(|word| word.to_le_bytes()).take_while(|&b| b != 0);
                if bytes.clone().eq(RADV_RAW_DESC_EXT_NAME.bytes()) {
                    raw = Some(*id);
                } else if bytes.eq("GLSL.std.450".bytes()) {
                    glsl = Some(*id);
                } else {
                    return false;
                }
            }
            (OP_EXT_INST, [_, _, _, set, _, ..]) if glsl == Some(*set) => {}
            (OP_EXT_INST, [_, _, _, set, RADV_RAW_DESC_SAMPLE..=RADV_RAW_DESC_UAV_STORE
                | RADV_RAW_DESC_BUFFER_LOAD | RADV_RAW_DESC_BUFFER_STORE, ..]) if raw == Some(*set) => {}
            (OP_CAPABILITY, [_, CAP_SHADER | CAP_FLOAT16 | CAP_FLOAT64 | CAP_INT64 | CAP_INT16 | CAP_INT8
                | CAP_STORAGE_BUFFER_16BIT_ACCESS | CAP_STORAGE_BUFFER_8BIT_ACCESS | CAP_DENORM_FLUSH_TO_ZERO
                | CAP_SIGNED_ZERO_INF_NAN_PRESERVE | CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES]) => {}
            (OP_EXT_INST | OP_CAPABILITY | OP_CONTROL_BARRIER..=242 | 259..=271 | 318..=319 | 333..=366, _) => return false,
            (OP_DECORATE, [_, _, DEC_BUILTIN, 36..=41 | 4416..=4420])
            | (OP_MEMBER_DECORATE, [_, _, _, DEC_BUILTIN, 36..=41 | 4416..=4420]) => return false,
            (OP_EXECUTION_MODE, [_, _, EXEC_MODE_LOCAL_SIZE, x, y, z]) => {
                whole = full_compute_waves([*x, *y, *z]);
            }
            _ => {}
        }
        instructions = rest;
    }
    whole
}

#[doc(hidden)]
pub fn compute_group_splits(code: &[u8], wave64: bool, rsrc2: u32) -> Result<Vec<(usize, &'static str)>, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let user = ((rsrc2 >> 1) & 0x1F) as usize;
    let groups = (7..10).filter(|bit| rsrc2 >> bit & 1 != 0).count();
    let mut uniform = [false; 128];
    for c in uniform.iter_mut().take(user + groups) {
        *c = true;
    }
    Ok(cfg.group_splits(wave64, &uniform))
}

#[doc(hidden)]
pub fn region_reads(code: &[u8], wave64: bool, stage: ShaderStage, dispatch_threads: bool) -> Result<Vec<(usize, String, usize, String, u8)>, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let quads = stage == ShaderStage::Pixel || (stage == ShaderStage::Compute && execflow::derives_from_quads(&cfg));
    Ok(execflow::region_reads(&cfg, wave64, stage == ShaderStage::Pixel, quads, dispatch_threads && stage == ShaderStage::Compute))
}

#[doc(hidden)]
pub fn whole_wave_reductions(code: &[u8], wave64: bool) -> Result<Vec<usize>, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    let mut at = Vec::new();
    for b in &cfg.blocks {
        for (i, act) in reduce::plan(&b.insts, wave64) {
            if matches!(act, reduce::Act::Capture { .. }) {
                at.push(b.insts[i].offset);
            }
        }
    }
    at.sort_unstable();
    Ok(at)
}

pub fn live_in_sgprs(code: &[u8], wave64: bool) -> Result<Vec<u8>, SpirvError> {
    let cfg = cfg::Cfg::build(code, wave64, 0)?;
    Ok((0..106u8).filter(|&s| cfg.live_in_sgprs[s as usize]).collect())
}
