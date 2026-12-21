use pengvin_shader::ShaderOptions;

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    super::vehicle_nodeform_pixel::matches(code, opts)
}
