use pengvin_shader::ShaderOptions;
use sha2::{Digest, Sha256};

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 7104
        && opts.target.native_lanes()
        && opts.target.f2i_sat
        && opts.target.declares_f32_flush()
        && !opts.wave64
        && opts.workgroup_size == [8, 4, 1]
        && opts.user_sgpr_count == 6
        && opts.user_sgpr_base == 0
        && Sha256::digest(code)[..] == [
            0x43, 0xc1, 0xb1, 0x62, 0x16, 0xa8, 0x86, 0xeb, 0x29, 0x74, 0xff, 0xe0, 0x64, 0x6c,
            0x2c, 0xb5, 0x57, 0x3d, 0x48, 0xe3, 0xa0, 0xe0, 0x16, 0xe8, 0x8b, 0x8c, 0xf2, 0x78,
            0x57, 0x40, 0xe6, 0x9e,
        ]
}
