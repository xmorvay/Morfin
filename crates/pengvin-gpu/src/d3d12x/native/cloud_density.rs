use pengvin_shader::{ResourceType, RootType, ShaderOptions, UsedResource};
use sha2::{Digest, Sha256};

const PROGRAM: [u8; 32] = [
    0x8b, 0x99, 0xf4, 0xe7, 0x30, 0x5f, 0x15, 0x70, 0x4a, 0x1f, 0xeb, 0x32, 0xd7, 0xf4, 0x5f, 0xc2,
    0x44, 0x1d, 0x3e, 0x6b, 0xfe, 0x8e, 0x19, 0x57, 0xc3, 0xd8, 0x3c, 0xd5, 0x27, 0x38, 0xfe, 0x0f,
];

const CONSTANTS: &[UsedResource] = &[UsedResource {
    kind: ResourceType::Cbv,
    root: RootType::Table,
    table_offset_dwords: 808,
    lower_bound: 11,
    stride: 0,
    dwords: 4,
    user_data: 4,
    slot: 0,
}];

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 2688
        && opts.target.native_lanes()
        && opts.target.declares_f32_flush()
        && (opts.target.gfx != pengvin_shader::HostGfx::Gfx11 || opts.target.gfx11_native_buffers)
        && opts.wave64
        && opts.vgprs == 24
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 6
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 0
        && opts.scratch_bytes == 0
        && opts.workgroup_size == [4, 4, 4]
        && opts.compute_rsrc2 == 0x138c
        && !opts.vertex_buffer_extents.0
        && opts.table_cbvs.0.as_slice() == CONSTANTS
        && Sha256::digest(code)[..] == PROGRAM
}
