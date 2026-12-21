use pengvin_shader::{HostGfx, ShaderOptions};

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    opts.target.gfx11_native_buffers
        && super::final_gather_gfx103::matches_abi(opts, HostGfx::Gfx11, 80)
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && super::final_gather_gfx12::matches_code(code)
}
