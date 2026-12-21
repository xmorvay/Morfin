use pengvin_shader::{Addresses, Descriptors, ShaderOptions};

use super::temporal_resolve::{matches_abi, matches_code};

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    let target = &opts.target;
    matches_abi(opts)
        && target.nvidia_shapes
        && target.descriptors == Descriptors::Indexed
        && target.addresses == Addresses::Rebased
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && matches_code(code)
}
