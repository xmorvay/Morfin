use pengvin_shader::{
    Addresses, Descriptors, HostGfx, ResourceType, RootType, ShaderOptions, ShaderStage,
    UsedResource,
};
use sha2::{Digest, Sha256};

// Shipped compute:125 — CSComputeSkinningRigidVelocity_1c34db0a_Wrapped (940b142d).
const RIGID_SKINNING_VELOCITY_LEN: usize = 10_624;
const RIGID_SKINNING_VELOCITY_SHA256: [u8; 32] = [
    0x92, 0x86, 0x12, 0x24, 0x14, 0x96, 0xf6, 0x9f, 0x29, 0x19, 0xd9, 0x8d, 0x42, 0xab, 0xd6, 0xe3,
    0xdf, 0xbc, 0x8b, 0x1b, 0xc3, 0xf8, 0xc6, 0x3b, 0x06, 0xb2, 0x1b, 0x97, 0x3b, 0x43, 0xb1, 0xe9,
];

const WORLD_ORIGIN: UsedResource = UsedResource {
    kind: ResourceType::Cbv,
    root: RootType::Table,
    table_offset_dwords: 64,
    lower_bound: 9,
    stride: 0,
    dwords: 4,
    user_data: 5,
    slot: 1,
};

fn matches_options(opts: &ShaderOptions, gfx: HostGfx) -> bool {
    let target = &opts.target;
    opts.stage == ShaderStage::Compute
        && target.gfx == gfx
        && (gfx != HostGfx::Gfx11 || target.gfx11_native_buffers)
        && target.descriptors == Descriptors::Raw
        && target.addresses == Addresses::Identity
        && target.native_lanes()
        && target.turns
        && target.declares_f32_flush()
        && !opts.wave64
        && opts.vgprs == 80
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 11
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 0
        && opts.scratch_bytes == 0
        && opts.workgroup_size == [32, 1, 1]
        && opts.compute_rsrc2 == 0x96
        && !opts.dispatch_threads
        && !opts.vertex_buffer_extents.0
        && opts.table_cbvs.0.as_slice() == [WORLD_ORIGIN]
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_for(code, opts, HostGfx::Gfx10_3)
}

pub(super) fn matches_for(code: &[u8], opts: &ShaderOptions, gfx: HostGfx) -> bool {
    code.len() == RIGID_SKINNING_VELOCITY_LEN
        && matches_options(opts, gfx)
        && Sha256::digest(code).as_slice() == RIGID_SKINNING_VELOCITY_SHA256
}

#[cfg(test)]
mod tests {
    use pengvin_shader::{
        Addresses, Descriptors, HostGfx, ShaderOptions, ShaderStage, Target, UsedResource,
    };

    use super::{matches_options, RIGID_SKINNING_VELOCITY_LEN, WORLD_ORIGIN};

    fn options(gfx: HostGfx) -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                gfx,
                descriptors: Descriptors::Raw,
                addresses: Addresses::Identity,
                gfx11_native_buffers: gfx == HostGfx::Gfx11,
                ..Target::default()
            },
            wave64: false,
            vgprs: 80,
            float_mode: 0xc0,
            user_sgpr_count: 11,
            user_sgpr_base: 0,
            lds_bytes: 0,
            scratch_bytes: 0,
            workgroup_size: [32, 1, 1],
            compute_rsrc2: 0x96,
            table_cbvs: vec![WORLD_ORIGIN].into(),
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn validation_modules_are_valid_spirv_without_radv_extensions() {
        for name in [
            "rigid_skinning_velocity_gfx103",
            "rigid_skinning_velocity_gfx11",
            "rigid_skinning_velocity_gfx12",
        ] {
            let shader = super::super::SHADERS
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing {name}"));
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

    #[test]
    fn matcher_rejects_mismatched_abi_target_and_unknown_code() {
        let fake = vec![0u8; RIGID_SKINNING_VELOCITY_LEN];
        for gfx in [HostGfx::Gfx10_3, HostGfx::Gfx11, HostGfx::Gfx12] {
            let opts = options(gfx);
            assert!(matches_options(&opts, gfx));
            assert!(super::super::select(&fake, &opts).is_none());
            for other in [HostGfx::Gfx10_3, HostGfx::Gfx11, HostGfx::Gfx12] {
                if other != gfx {
                    assert!(!matches_options(&options(other), gfx));
                }
            }
            check_abi(opts, gfx);
        }
        let mut no_native_bufs = options(HostGfx::Gfx11);
        no_native_bufs.target.gfx11_native_buffers = false;
        assert!(!matches_options(&no_native_bufs, HostGfx::Gfx11));
    }

    fn check_abi(opts: ShaderOptions, gfx: HostGfx) {
        let bad_cases = [
            (
                "rebased",
                ShaderOptions {
                    target: Target {
                        addresses: Addresses::Rebased,
                        ..opts.target
                    },
                    ..opts.clone()
                },
            ),
            (
                "indexed descriptors",
                ShaderOptions {
                    target: Target {
                        descriptors: Descriptors::Indexed,
                        ..opts.target
                    },
                    ..opts.clone()
                },
            ),
            (
                "no f32 ftz",
                ShaderOptions {
                    target: Target {
                        flushes_f32_denormals: false,
                        ..opts.target
                    },
                    ..opts.clone()
                },
            ),
            (
                "no turns",
                ShaderOptions {
                    target: Target {
                        turns: false,
                        ..opts.target
                    },
                    ..opts.clone()
                },
            ),
            (
                "wave64",
                ShaderOptions {
                    wave64: true,
                    ..opts.clone()
                },
            ),
            (
                "counted dispatch",
                ShaderOptions {
                    dispatch_threads: true,
                    ..opts.clone()
                },
            ),
            (
                "missing world origin cbv",
                ShaderOptions {
                    table_cbvs: Vec::new().into(),
                    ..opts.clone()
                },
            ),
            (
                "world origin at another table offset",
                ShaderOptions {
                    table_cbvs: vec![UsedResource {
                        table_offset_dwords: 68,
                        ..WORLD_ORIGIN
                    }]
                    .into(),
                    ..opts.clone()
                },
            ),
            (
                "vgprs mismatch",
                ShaderOptions {
                    vgprs: 128,
                    ..opts.clone()
                },
            ),
            (
                "lds mismatch",
                ShaderOptions {
                    lds_bytes: 512,
                    ..opts.clone()
                },
            ),
        ];
        for (name, bad) in bad_cases {
            assert!(!matches_options(&bad, gfx), "{gfx:?} should reject {name}");
        }
    }
}
