use pengvin_shader::{
    Addresses, Descriptors, HostGfx, RayNodes, ResourceType, RootType, ShaderOptions, ShaderStage,
    UsedResource,
};
use sha2::{Digest, Sha256};

// Shipped compute:2082 — CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar (f5ac780e).
const MIXED_WITH_FAR_LEN: usize = 53_184;
const MIXED_WITH_FAR_SHA256: [u8; 32] = [
    0xb0, 0x32, 0x41, 0xd4, 0xe9, 0x67, 0xb8, 0x90, 0xad, 0x75, 0x9c, 0xde, 0x21, 0x3e, 0x04, 0x3a,
    0x79, 0x56, 0x3f, 0xe6, 0x6b, 0x4b, 0xe2, 0xb4, 0xc5, 0x1a, 0x8b, 0x4b, 0x80, 0x95, 0x12, 0x0f,
];

const RQ_NULL_TLAS_COUNTER: u64 = (1 << 37) - (20 << 20);
const RQ_PARTS_OFF: u64 = RQ_NULL_TLAS_COUNTER + 64;
const RQ_PART_REFLECTIONS_BIT: u32 = 1;

const fn table_cbv(
    user_data: u8,
    table_offset_dwords: u32,
    lower_bound: u32,
    slot: u8,
) -> UsedResource {
    UsedResource {
        kind: ResourceType::Cbv,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound,
        stride: 0,
        dwords: 4,
        user_data,
        slot,
    }
}

const TABLE_CBVS: [UsedResource; 3] = [
    table_cbv(4, 1032, 17, 0),
    table_cbv(4, 1056, 12, 0),
    table_cbv(5, 168, 0, 1),
];

pub(super) fn matches_options(opts: &ShaderOptions, gfx: HostGfx) -> bool {
    let target = &opts.target;
    opts.stage == ShaderStage::Compute
        && target.gfx == gfx
        && target.descriptors == Descriptors::Raw
        && target.addresses == Addresses::Identity
        && target.ray_nodes == RayNodes::Structures
        && target.native_lanes()
        && target.turns
        && target.log2
        && target.f2i_sat
        && target.declares_f32_flush()
        && !opts.wave64
        && opts.vgprs == 80
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 12
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 2048
        && opts.scratch_bytes == 0
        && opts.workgroup_size == [32, 1, 1]
        && opts.compute_rsrc2 == 0x20098
        && !opts.dispatch_threads
        && !opts.vertex_buffer_extents.0
        && opts.table_cbvs.0.as_slice() == TABLE_CBVS
        && opts.rq_null_tlas_counter == Some(RQ_NULL_TLAS_COUNTER)
        && opts.rq_part_off == Some((RQ_PARTS_OFF, RQ_PART_REFLECTIONS_BIT))
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_for(code, opts, HostGfx::Gfx10_3)
}

pub(super) fn matches_for(code: &[u8], opts: &ShaderOptions, gfx: HostGfx) -> bool {
    code.len() == MIXED_WITH_FAR_LEN
        && matches_options(opts, gfx)
        && Sha256::digest(code).as_slice() == MIXED_WITH_FAR_SHA256
}

#[cfg(test)]
mod tests {
    use pengvin_shader::{
        Addresses, Descriptors, HostGfx, RayNodes, ShaderOptions, ShaderStage, Target,
    };

    use super::{
        MIXED_WITH_FAR_LEN, RQ_NULL_TLAS_COUNTER, RQ_PART_REFLECTIONS_BIT, RQ_PARTS_OFF,
        TABLE_CBVS, matches_options,
    };

    fn ray_options(gfx: HostGfx) -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                gfx,
                descriptors: Descriptors::Raw,
                addresses: Addresses::Identity,
                ray_nodes: RayNodes::Structures,
                f2i_sat: true,
                ..Target::default()
            },
            wave64: false,
            vgprs: 80,
            float_mode: 0xc0,
            user_sgpr_count: 12,
            user_sgpr_base: 0,
            lds_bytes: 2048,
            scratch_bytes: 0,
            workgroup_size: [32, 1, 1],
            compute_rsrc2: 0x20098,
            table_cbvs: TABLE_CBVS.to_vec().into(),
            rq_null_tlas_counter: Some(RQ_NULL_TLAS_COUNTER),
            rq_part_off: Some((RQ_PARTS_OFF, RQ_PART_REFLECTIONS_BIT)),
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn validation_modules_are_valid_spirv_without_radv_extensions() {
        let shader = super::super::SHADERS
            .iter()
            .find(|s| s.name == "ray_binning_gfx103")
            .expect("ray_binning_gfx103 registered in native::SHADERS");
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

    #[test]
    fn matcher_rejects_mismatched_abi_target_and_unknown_code() {
        let fake = vec![0u8; MIXED_WITH_FAR_LEN];
        for gfx in [HostGfx::Gfx10_3, HostGfx::Gfx11, HostGfx::Gfx12] {
            let mut opts = ray_options(gfx);
            if gfx == HostGfx::Gfx11 {
                assert!(!super::super::ray_binning_gfx11::matches_options(&opts));
                opts.target.gfx11_native_buffers = true;
                assert!(super::super::ray_binning_gfx11::matches_options(&opts));
            }
            assert!(matches_options(&opts, gfx));
            assert!(super::super::select(&fake, &opts).is_none());
            for other in [HostGfx::Gfx10_3, HostGfx::Gfx11, HostGfx::Gfx12] {
                if other != gfx {
                    assert!(!matches_options(&opts, other));
                }
            }
            check_abi(opts, gfx);
        }
    }

    fn check_abi(opts: ShaderOptions, gfx: HostGfx) {
        for bad in [
            ShaderOptions {
                target: Target {
                    ray_nodes: RayNodes::Lowered,
                    ..opts.target
                },
                ..opts.clone()
            },
            ShaderOptions {
                target: Target {
                    addresses: Addresses::Rebased,
                    ..opts.target
                },
                ..opts.clone()
            },
            ShaderOptions {
                target: Target {
                    descriptors: Descriptors::Indexed,
                    ..opts.target
                },
                ..opts.clone()
            },
            ShaderOptions {
                target: Target {
                    flushes_f32_denormals: false,
                    ..opts.target
                },
                ..opts.clone()
            },
            ShaderOptions {
                wave64: true,
                ..opts.clone()
            },
            ShaderOptions {
                dispatch_threads: true,
                ..opts.clone()
            },
            ShaderOptions {
                rq_null_tlas_counter: None,
                ..opts.clone()
            },
            ShaderOptions {
                rq_part_off: None,
                ..opts.clone()
            },
            ShaderOptions {
                table_cbvs: Vec::new().into(),
                ..opts.clone()
            },
        ] {
            assert!(!matches_options(&bad, gfx));
        }
    }
}
