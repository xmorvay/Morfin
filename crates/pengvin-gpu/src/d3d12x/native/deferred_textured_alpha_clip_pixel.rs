use pengvin_shader::ShaderOptions;
use sha2::{Digest, Sha256};

const DEFERRED_TEXTURED_ALPHA_CLIP_PS: [u8; 32] = [
    0xf5, 0x2e, 0xf5, 0x1a, 0xf0, 0x58, 0xe8, 0x81, 0x05, 0x5f, 0x77, 0x60, 0x29, 0x68, 0x68, 0xe4,
    0x9b, 0x49, 0xb4, 0x1e, 0xf8, 0xb0, 0x64, 0x04, 0x09, 0xc9, 0x4b, 0xb9, 0x57, 0x75, 0xe4, 0xe3,
];

pub(super) fn supported(opts: &ShaderOptions) -> bool {
    let target = &opts.target;
    target.native_lanes()
        && target.declares_f32_flush()
        && !target.quad_mask_word
        && target.native_mix_f16
        && target.turns
        && target.f2i_sat
        && opts.wave64
        && opts.vgprs == 56
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 17
        && opts.user_sgpr_base == 0
        && opts.ps_input_addr == 0x0000_8802
        && opts.ps_in_control == 5
        && opts.ps_input_cntl == [0, 1, 2, 3, 0x0308_0004]
        && opts.ps_input_splits.is_empty()
        && opts.ps_col_format == 0x0004_4444
        && opts.ps_shader_mask == 0x000f_ffff
        && opts.ps_z_format == 0
        && opts.db_shader_control == 0x50
        && opts.ps_baryc_cntl == 0
        && opts.ps_output_kinds == [0; 8]
        && !opts.ps_per_sample
        && !opts.ps_dual_source
        && opts.table_cbvs.0.is_empty()
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 4760
        && supported(opts)
        && Sha256::digest(code)[..] == DEFERRED_TEXTURED_ALPHA_CLIP_PS
}

#[cfg(test)]
mod tests {
    use pengvin_shader::spirv::DenormIndependence;
    use pengvin_shader::{Descriptors, HostGfx, ShaderStage, Target, Wave64};

    use super::*;

    fn gfx103_ps_opts() -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Pixel,
            target: Target {
                gfx: HostGfx::Gfx10_3,
                descriptors: Descriptors::Raw,
                wave64: Wave64::Native,
                native_mix_f16: true,
                turns: true,
                f2i_sat: true,
                ..Target::default()
            },
            wave64: true,
            vgprs: 56,
            float_mode: 0xc0,
            user_sgpr_count: 17,
            user_sgpr_base: 0,
            ps_input_addr: 0x0000_8802,
            ps_in_control: 5,
            ps_input_cntl: vec![0, 1, 2, 3, 0x0308_0004],
            ps_col_format: 0x0004_4444,
            ps_shader_mask: 0x000f_ffff,
            ps_z_format: 0,
            db_shader_control: 0x50,
            ps_baryc_cntl: 0,
            ps_output_kinds: [0; 8],
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn rejects_mismatched_abi_depth_control_and_target_flags() {
        let opts = gfx103_ps_opts();
        assert!(supported(&opts));

        let fake = vec![0u8; 4760];
        assert!(!matches(&fake, &opts));
        assert!(super::super::select(&fake, &opts).is_none());

        let mut opaque_db = opts.clone();
        opaque_db.db_shader_control = 0x10;
        assert!(!supported(&opaque_db));

        let mut wrong_cntl = opts.clone();
        wrong_cntl.ps_input_cntl[4] = 0x0308_0005;
        assert!(!supported(&wrong_cntl));

        let mut wrong_out = opts.clone();
        wrong_out.ps_output_kinds[0] = 1;
        assert!(!supported(&wrong_out));

        let mut dual_src = opts.clone();
        dual_src.ps_dual_source = true;
        assert!(!supported(&dual_src));

        let mut quad_word = opts.clone();
        quad_word.target.quad_mask_word = true;
        assert!(!supported(&quad_word));

        let mut no_flush = opts.clone();
        no_flush.target.flushes_f32_denormals = false;
        assert!(!supported(&no_flush));

        let mut no_indep = opts.clone();
        no_indep.target.denorm_independence = DenormIndependence::None;
        assert!(!supported(&no_indep));

        let wrong_len = vec![0u8; 4756];
        assert!(!matches(&wrong_len, &opts));
    }
}
