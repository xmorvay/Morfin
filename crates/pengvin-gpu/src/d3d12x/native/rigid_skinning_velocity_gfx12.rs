use pengvin_shader::{HostGfx, ShaderOptions};

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    super::rigid_skinning_velocity_gfx103::matches_for(code, opts, HostGfx::Gfx12)
}
