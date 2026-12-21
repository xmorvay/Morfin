use pengvin_shader::{HostGfx, ShaderOptions};
use sha2::{Digest, Sha256};

// Compute 470, final gather with transmission (a119f4b5).
const TRANSMISSION_LEN: usize = 18_240;
const TRANSMISSION_SHA256: [u8; 32] = [
    0xde, 0xf3, 0x48, 0xb3, 0xb5, 0x2b, 0x37, 0x54, 0x23, 0x42, 0x64, 0x3e, 0x63, 0x7d, 0x3b, 0x29,
    0x32, 0x5a, 0x20, 0x53, 0x09, 0x7c, 0xd3, 0x96, 0x5e, 0xa9, 0x2b, 0xf0, 0x14, 0xe9, 0xb1, 0x95,
];

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    super::final_gather_gfx103::matches_abi(opts, HostGfx::Gfx12, 80)
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && matches_code(code)
}

pub(super) fn matches_code(code: &[u8]) -> bool {
    code.len() == TRANSMISSION_LEN && Sha256::digest(code).as_slice() == TRANSMISSION_SHA256
}
