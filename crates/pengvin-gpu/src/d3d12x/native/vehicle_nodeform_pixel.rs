use pengvin_shader::ShaderOptions;
use sha2::{Digest, Sha256};

const VEHICLE_LIVERY_OFF_NO_DEFORM_PS: [u8; 32] = [
    0x78, 0x18, 0x0a, 0x30, 0x82, 0xa6, 0xad, 0xbb, 0x99, 0x34, 0x44, 0xda, 0x68, 0x94, 0x48, 0x1a,
    0x92, 0xc8, 0x05, 0x7f, 0xd4, 0x78, 0x2b, 0x75, 0x82, 0x11, 0xe8, 0x1e, 0xeb, 0xec, 0xa6, 0x98,
];

pub(super) fn supported(opts: &ShaderOptions) -> bool {
    let target = &opts.target;
    target.native_lanes()
        && target.declares_f32_flush()
        && (!target.quad_mask_word || target.gfx == pengvin_shader::HostGfx::Gfx12)
        && target.native_mix_f16
        && target.turns
        && target.f2i_sat
        && opts.wave64
        && opts.vgprs == 96
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 17
        && opts.user_sgpr_base == 0
        && opts.ps_input_addr == 0x0000_8802
        && opts.ps_in_control == 9
        && opts.ps_input_cntl
            == [
                0,
                1,
                2,
                3,
                0x404,
                0x0308_0005,
                0x0308_0006,
                0x0308_0007,
                0x0308_0008,
            ]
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
    code.len() == 31_512
        && supported(opts)
        && Sha256::digest(code)[..] == VEHICLE_LIVERY_OFF_NO_DEFORM_PS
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
            ps_in_control: 9,
            ps_input_cntl: vec![
                0,
                1,
                2,
                3,
                0x404,
                0x0308_0005,
                0x0308_0006,
                0x0308_0007,
                0x0308_0008,
            ],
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
    fn gfx12_accepts_both_mask_paths_only_with_the_ninth_input() {
        let mut opts = gfx103_ps_opts();
        opts.target.gfx = HostGfx::Gfx12;
        for mask_word in [false, true] {
            opts.target.quad_mask_word = mask_word;
            assert!(supported(&opts));
            let mut wrong = opts.clone();
            wrong.ps_input_cntl[8] ^= 1;
            assert!(!supported(&wrong));
            wrong.ps_input_cntl.pop();
            wrong.ps_in_control = 8;
            assert!(!supported(&wrong));
        }
    }

    #[test]
    fn rejects_mismatched_nodeform_pixel_variants_and_target_flags() {
        let opts = gfx103_ps_opts();
        assert!(supported(&opts));

        let fake = vec![0u8; 31_512];
        assert!(!matches(&fake, &opts));
        assert!(super::super::select(&fake, &opts).is_none());

        let mut wrong_cntl = opts.clone();
        wrong_cntl.ps_input_cntl.pop();
        assert!(!supported(&wrong_cntl));

        let mut wrong_out = opts.clone();
        wrong_out.ps_output_kinds[0] = 1;
        assert!(!supported(&wrong_out));

        let mut quad_word = opts.clone();
        quad_word.target.quad_mask_word = true;
        assert!(!supported(&quad_word));

        let mut no_flush = opts.clone();
        no_flush.target.flushes_f32_denormals = false;
        assert!(!supported(&no_flush));

        let mut no_indep = opts.clone();
        no_indep.target.denorm_independence = DenormIndependence::None;
        assert!(!supported(&no_indep));

        let wrong_len = vec![0u8; 28_760];
        assert!(!matches(&wrong_len, &opts));
    }
}
