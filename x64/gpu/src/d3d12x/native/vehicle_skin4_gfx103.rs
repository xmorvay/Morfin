use morfin_shader::ShaderOptions;
use sha2::{Digest, Sha256};

use super::stage_ids::TRANSFORM_SKIN4;

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 6872
        && super::vehicle::matches_abi(opts, 80)
        && Sha256::digest(code)[..] == TRANSFORM_SKIN4
}
