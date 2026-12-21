use pengvin_shader::{HostGfx, ShaderOptions};

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    super::irradiance_cache_shade_verify_gfx103::matches_for(code, opts, HostGfx::Gfx11)
}
