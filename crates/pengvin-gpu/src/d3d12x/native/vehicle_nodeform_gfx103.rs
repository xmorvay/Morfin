use pengvin_shader::spirv::MeshTopology;
use pengvin_shader::ShaderOptions;
use sha2::{Digest, Sha256};

const TRANSFORM_SKIN_NO_DEFORM: [u8; 32] = [
    0xf1, 0x0a, 0xb3, 0x07, 0x12, 0x0d, 0xde, 0x8a, 0x9d, 0xf5, 0x4c, 0xa6, 0xf2, 0x29, 0xec, 0x6f,
    0xc5, 0x93, 0x27, 0xed, 0x32, 0x0f, 0x5c, 0x7b, 0xae, 0x6c, 0xf2, 0x48, 0x42, 0x05, 0x0e, 0xa9,
];

pub(super) fn supported(opts: &ShaderOptions) -> bool {
    let target = &opts.target;
    target.native_lanes()
        && target.declares_f32_flush()
        && target.native_mix_f16
        && target.turns
        && target.f2i_sat
        && opts.wave64
        && opts.vgprs == 72
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 17
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 512
        && opts.workgroup_size == [128, 1, 1]
        && opts.ngg_es_verts == 128
        && opts.mesh_max_vertices == 128
        && opts.mesh_max_primitives == 128
        && opts.mesh_topology == MeshTopology::Triangles
        && !opts.mesh_rows
        && !opts.mesh_statistics
        && opts.payload_bytes == 0
        && opts.vs_pos_format == 4
        && opts.vs_clip_cntl == 0
        && opts.vs_out_config == 16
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
        && opts.pixel_reads.0 == Some([0x1fe1f, 0x1fe0f, 0x1fe07, 0x7e07])
        && opts.table_cbvs.0.is_empty()
        && !opts.vertex_buffer_extents.0
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 5912 && supported(opts) && Sha256::digest(code)[..] == TRANSFORM_SKIN_NO_DEFORM
}

#[cfg(test)]
mod tests {
    use pengvin_shader::spirv::{DenormIndependence, HashedPixelReads};
    use pengvin_shader::{Descriptors, HostGfx, ShaderStage, Target, Wave64};

    use super::*;

    fn gfx103_ms_opts() -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Mesh,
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
            vgprs: 72,
            float_mode: 0xc0,
            user_sgpr_count: 17,
            user_sgpr_base: 0,
            lds_bytes: 512,
            workgroup_size: [128, 1, 1],
            ngg_es_verts: 128,
            mesh_max_vertices: 128,
            mesh_max_primitives: 128,
            mesh_topology: MeshTopology::Triangles,
            vs_pos_format: 4,
            vs_clip_cntl: 0,
            vs_out_config: 16,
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
            pixel_reads: HashedPixelReads(Some([0x1fe1f, 0x1fe0f, 0x1fe07, 0x7e07])),
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn rejects_mismatched_nodeform_mesh_variants_and_target_flags() {
        let opts = gfx103_ms_opts();
        assert!(supported(&opts));

        let fake = vec![0u8; 5912];
        assert!(!matches(&fake, &opts));
        assert!(super::super::select(&fake, &opts).is_none());

        let mut wrong_reads = opts.clone();
        wrong_reads.pixel_reads = HashedPixelReads(Some([0x3f1f, 0x3f0f, 0x1f07, 0x0f07]));
        assert!(!supported(&wrong_reads));

        let mut wrong_cntl = opts.clone();
        wrong_cntl.ps_input_cntl.pop();
        assert!(!supported(&wrong_cntl));

        let mut no_flush = opts.clone();
        no_flush.target.flushes_f32_denormals = false;
        assert!(!supported(&no_flush));

        let mut no_indep = opts.clone();
        no_indep.target.denorm_independence = DenormIndependence::None;
        assert!(!supported(&no_indep));

        let wrong_len = vec![0u8; 5656];
        assert!(!matches(&wrong_len, &opts));
    }
}
