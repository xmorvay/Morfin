use pengvin_shader::ShaderOptions;

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    super::cloud_density::matches(code, opts)
}
