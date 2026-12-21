use pengvin_shader::{ResourceType, RootType, ShaderOptions, ShaderStage, UsedResource};
use sha2::{Digest, Sha256};

// Screen probe temporal resolve with reflective caustics (845c3237).
const TEMPORAL_RESOLVE: [u8; 32] = [
    0x7a, 0x78, 0x4d, 0x90, 0xaa, 0x8c, 0xfd, 0x01, 0x54, 0x5f, 0x1d, 0xc8, 0xa0, 0xaf, 0x08, 0x32,
    0x08, 0xbd, 0x5f, 0x50, 0x70, 0xfc, 0x6b, 0x53, 0x48, 0xbc, 0xfa, 0x29, 0x5c, 0x6c, 0x37, 0x76,
];

const fn cbv(user_data: u8, slot: u8, offset: u32, lower_bound: u32) -> UsedResource {
    UsedResource {
        kind: ResourceType::Cbv,
        root: RootType::Table,
        table_offset_dwords: offset / 4,
        lower_bound,
        stride: 0,
        dwords: 4,
        user_data,
        slot,
    }
}

const CONSTANTS: [UsedResource; 4] = [
    cbv(4, 0, 0xf00, 16),
    cbv(4, 0, 0xf60, 11),
    cbv(5, 1, 0x360, 0),
    cbv(5, 1, 0x380, 3),
];

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && matches_code(code)
}

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    opts.target.native_lanes()
        && opts.target.f2i_sat
        && opts.target.declares_f32_flush()
        && matches_abi(opts)
}

/// The program's own ABI, whatever the target.
pub(super) fn matches_abi(opts: &ShaderOptions) -> bool {
    !opts.wave64
        && opts.vgprs == 64
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 6
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 0
        && opts.scratch_bytes == 0
        && opts.workgroup_size == [8, 4, 1]
        && opts.compute_rsrc2 == 0x98c
        && !opts.vertex_buffer_extents.0
        && opts.table_cbvs.0.as_slice() == CONSTANTS
}

pub(super) fn matches_code(code: &[u8]) -> bool {
    code.len() == 7552 && Sha256::digest(code)[..] == TEMPORAL_RESOLVE
}

pub(in crate::d3d12x) fn needs_low_gi_fix(code: &[u8], opts: &ShaderOptions) -> bool {
    opts.stage == ShaderStage::Compute && matches_abi(opts) && matches_code(code)
}

/// Low GI supplies +0 at b3+0x8c (s27). The four taps skip their normal
/// tests, leaving the best similarity (v47) at zero. Multiplying by that
/// zero caps the history age at one even for perfect depth/material matches.
/// Keep the normalized stability in v55 in this case, as in temporal_resolve.comp.
///
/// Only the translator needs the detour. The digest covers the multiply at
/// 0xc14 and the four s_code_end words after s_endpgm. SCC is overwritten
/// by s_andn2_b32 at 0xc20 before its next use.
pub(in crate::d3d12x) fn fix_low_gi(code: &[u8], opts: &ShaderOptions) -> Option<Vec<u8>> {
    if !needs_low_gi_fix(code, opts) {
        return None;
    }

    const MUL: usize = 0xc14;
    const TAIL: usize = 0x1c8c;
    let branch =
        |at: usize, to: usize| 0xbf82_0000u32 | (((to as i32 - at as i32 - 4) / 4) as u16 as u32);
    let mut patched = code.to_vec();
    patched[MUL..MUL + 4].copy_from_slice(&branch(MUL, TAIL).to_le_bytes());
    patched[TAIL..TAIL + 4].copy_from_slice(&0xbf06_801bu32.to_le_bytes()); // s_cmp_eq_u32 s27, 0
    patched[TAIL + 4..TAIL + 8].copy_from_slice(&0xbf85_0001u32.to_le_bytes()); // s_cbranch_scc1 +1
    patched[TAIL + 8..TAIL + 12].copy_from_slice(&code[MUL..MUL + 4]);
    patched[TAIL + 12..TAIL + 16].copy_from_slice(&branch(TAIL + 12, MUL + 4).to_le_bytes());
    Some(patched)
}
