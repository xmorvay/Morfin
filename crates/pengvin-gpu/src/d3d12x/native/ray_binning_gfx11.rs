use pengvin_shader::{HostGfx, ShaderOptions};

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    opts.target.gfx11_native_buffers && super::ray_binning_gfx103::matches_options(opts, HostGfx::Gfx11)
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && super::ray_binning_gfx103::matches_for(code, opts, HostGfx::Gfx11)
}
