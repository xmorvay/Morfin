use pengvin_shader::ShaderOptions;
use sha2::{Digest, Sha256};

const VEHICLE_LIVERY_OFF_PS: [u8; 32] = [
    0x21, 0x60, 0xf3, 0xbe, 0xd4, 0x32, 0xde, 0x29, 0x4c, 0xd6, 0xd5, 0xee, 0x57, 0x51, 0x7c, 0x2d,
    0xa3, 0x91, 0xcf, 0x45, 0xde, 0x75, 0x9f, 0x84, 0xef, 0x9e, 0x1f, 0xbb, 0x6a, 0xac, 0xca, 0x5b,
];

pub(super) fn supported(opts: &ShaderOptions) -> bool {
    matches_abi(opts, 96)
}

pub(super) fn matches_abi(opts: &ShaderOptions, vgprs: u16) -> bool {
    let target = &opts.target;
    target.native_lanes()
        && target.declares_f32_flush()
        && (!target.quad_mask_word || target.gfx == pengvin_shader::HostGfx::Gfx12)
        && target.native_mix_f16
        && target.turns
        && target.f2i_sat
        && opts.wave64
        && opts.vgprs == vgprs
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 17
        && opts.user_sgpr_base == 0
        && opts.ps_input_addr == 0x0000_8802
        && opts.ps_in_control == 8
        && opts.ps_input_cntl == [0, 1, 2, 3, 0x404, 0x0308_0005, 0x0308_0006, 0x0308_0007]
        && opts.ps_input_splits.is_empty()
        && opts.ps_col_format == 0x0044_4444
        && opts.ps_shader_mask == 0x00ff_ffff
        && opts.ps_z_format == 0
        && opts.db_shader_control == 0x10
        && opts.ps_baryc_cntl == 0
        && opts.ps_output_kinds == [0; 8]
        && !opts.ps_per_sample
        && !opts.ps_dual_source
        && opts.table_cbvs.0.is_empty()
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 28_760 && supported(opts) && Sha256::digest(code)[..] == VEHICLE_LIVERY_OFF_PS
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
            vgprs: 96,
            float_mode: 0xc0,
            user_sgpr_count: 17,
            user_sgpr_base: 0,
            ps_input_addr: 0x0000_8802,
            ps_in_control: 8,
            ps_input_cntl: vec![0, 1, 2, 3, 0x404, 0x0308_0005, 0x0308_0006, 0x0308_0007],
            ps_col_format: 0x0044_4444,
            ps_shader_mask: 0x00ff_ffff,
            ps_z_format: 0,
            db_shader_control: 0x10,
            ps_baryc_cntl: 0,
            ps_output_kinds: [0; 8],
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn rejects_mismatched_pixel_variants_and_targets_without_f32_flush() {
        let opts = gfx103_ps_opts();
        assert!(supported(&opts));

        let fake = vec![0u8; 28_760];
        assert!(!matches(&fake, &opts));
        assert!(super::super::select(&fake, &opts).is_none());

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
        assert!(!no_flush.target.declares_f32_flush());
        assert!(!supported(&no_flush));

        let mut no_indep = opts.clone();
        no_indep.target.denorm_independence = DenormIndependence::None;
        assert!(!no_indep.target.declares_f32_flush());
        assert!(!supported(&no_indep));

        let mut wrong_len = vec![0u8; 28_756];
        wrong_len[0] = 1;
        assert!(!matches(&wrong_len, &opts));
    }
}
