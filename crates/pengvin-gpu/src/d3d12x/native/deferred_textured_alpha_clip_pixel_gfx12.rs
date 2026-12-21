use pengvin_shader::ShaderOptions;

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    super::deferred_textured_alpha_clip_pixel::matches(code, opts)
}
