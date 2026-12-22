use morfin_shader::ShaderOptions;
use sha2::{Digest, Sha256};

use super::stage_ids::ANIMATED_FOLIAGE_PS as PROGRAM;

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 8664
        && super::foliage::matches_interface(opts)
        && Sha256::digest(code)[..] == PROGRAM
}
