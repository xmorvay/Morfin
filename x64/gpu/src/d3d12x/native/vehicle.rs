use morfin_shader::ShaderOptions;
use morfin_shader::spirv::MeshTopology;
use sha2::{Digest, Sha256};

use super::stage_ids::TRANSFORM_SKIN;

pub(super) fn matches_abi(opts: &ShaderOptions, vgprs: u16) -> bool {
    let target = &opts.target;
    target.native_lanes()
        && target.native_mix_f16
        && target.turns
        && target.f2i_sat
        && opts.wave64
        && opts.vgprs == vgprs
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
        && opts.vs_out_config == 14
        && opts.ps_in_control == 8
        && opts.ps_input_cntl == [0, 1, 2, 3, 0x404, 0x0308_0005, 0x0308_0006, 0x0308_0007]
        && opts.ps_input_splits.is_empty()
        && opts.pixel_reads.0 == Some([0x3f1f, 0x3f0f, 0x1f07, 0x0f07])
        && opts.table_cbvs.0.is_empty()
        && !opts.vertex_buffer_extents.0
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 5656 && matches_abi(opts, 72) && Sha256::digest(code)[..] == TRANSFORM_SKIN
}
