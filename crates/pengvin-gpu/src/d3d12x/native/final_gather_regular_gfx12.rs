use pengvin_shader::{HostGfx, ShaderOptions};

use super::final_gather_gfx103::{matches_abi, matches_code};

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    matches_abi(opts, HostGfx::Gfx12, 64)
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && matches_code(code)
}
