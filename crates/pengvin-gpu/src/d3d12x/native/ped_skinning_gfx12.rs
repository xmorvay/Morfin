use pengvin_shader::{ResourceType, RootType, ShaderOptions, UsedResource};
use sha2::{Digest, Sha256};

const PED_SKINNING_LEN: usize = 21_376;
const PED_SKINNING_SHA256: [u8; 32] = [
    0x31, 0xd4, 0xb8, 0x6d, 0x86, 0x89, 0xc7, 0x83, 0x0a, 0xeb, 0x8f, 0x62, 0x3c, 0x8c, 0x1b, 0x80,
    0x08, 0x8c, 0x81, 0xfe, 0xc9, 0x07, 0x5f, 0xcd, 0x72, 0x8f, 0xde, 0x32, 0x9f, 0x33, 0xc0, 0x63,
];

const WORLD_ORIGIN: UsedResource = UsedResource {
    kind: ResourceType::Cbv,
    root: RootType::Table,
    table_offset_dwords: 64,
    lower_bound: 9,
    stride: 0,
    dwords: 4,
    user_data: 5,
    slot: 1,
};

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    let target = &opts.target;
    !opts.wave64
        && opts.vgprs == 80
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 11
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 0
        && opts.scratch_bytes == 0
        && opts.workgroup_size == [32, 1, 1]
        && opts.compute_rsrc2 == 0x96
        && !opts.dispatch_threads
        && opts.table_cbvs.0.as_slice() == [WORLD_ORIGIN]
        && !opts.vertex_buffer_extents.0
        && target.native_lanes()
        && target.turns
        && target.f2i_sat
        && target.declares_f32_flush()
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && matches_code(code)
}

pub(super) fn matches_code(code: &[u8]) -> bool {
    code.len() == PED_SKINNING_LEN && Sha256::digest(code).as_slice() == PED_SKINNING_SHA256
}
