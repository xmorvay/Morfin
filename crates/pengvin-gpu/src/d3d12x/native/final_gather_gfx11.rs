use pengvin_shader::{HostGfx, ShaderOptions};

use super::final_gather_gfx103::{matches_abi, matches_code};

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    opts.target.gfx11_native_buffers && matches_abi(opts, HostGfx::Gfx11, 64)
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && matches_code(code)
}

#[cfg(test)]
mod tests {
    #[test]
    fn validation_modules_are_valid_spirv_without_radv_extensions() {
        let shader = super::super::SHADERS
            .iter()
            .find(|s| s.name == "final_gather_gfx11")
            .expect("final_gather_gfx11 registered in native::SHADERS");
        assert_eq!(shader.variants.len(), 2);
        for v in shader.variants {
            assert_eq!(v.validation.len() % 4, 0, "not 4-byte aligned");
            let magic = u32::from_le_bytes(v.validation[0..4].try_into().unwrap());
            assert_eq!(magic, 0x0723_0203, "bad SPIR-V magic");
            assert!(
                !v.validation.windows(5).any(|w| w == b"RADV."),
                "contains RADV extension"
            );
        }
    }
}
