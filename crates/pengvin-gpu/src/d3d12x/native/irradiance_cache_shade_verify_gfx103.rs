use pengvin_shader::{
    Addresses, Descriptors, HostGfx, ResourceType, RootType, ShaderOptions, ShaderStage,
    UsedResource,
};
use sha2::{Digest, Sha256};

// Shipped compute:586 — CS_IrradianceCache_ShadeVerify_eb726d0c_Wrapped (c6dd41a9).
const IRRADIANCE_CACHE_SHADE_VERIFY_LEN: usize = 85_568;
const IRRADIANCE_CACHE_SHADE_VERIFY_SHA256: [u8; 32] = [
    0x5d, 0x4e, 0xf6, 0x3c, 0x85, 0x8d, 0xe7, 0xaf, 0x17, 0x3a, 0xf1, 0xb1, 0x96, 0x97, 0x44, 0x91,
    0x59, 0x2d, 0x0e, 0xd2, 0x90, 0xcd, 0x60, 0x12, 0xbb, 0x97, 0x39, 0x53, 0x21, 0xa4, 0xcc, 0xdf,
];

const fn table_cbv(user_data: u8, slot: u8, byte_offset: u32, lower_bound: u32) -> UsedResource {
    UsedResource {
        kind: ResourceType::Cbv,
        root: RootType::Table,
        table_offset_dwords: byte_offset / 4,
        lower_bound,
        stride: 0,
        dwords: 4,
        user_data,
        slot,
    }
}

const TABLE_CBVS: [UsedResource; 7] = [
    table_cbv(4, 0, 0xb80, 10),
    table_cbv(4, 0, 0xba0, 12),
    table_cbv(4, 0, 0xbc0, 11),
    table_cbv(4, 0, 0xc00, 13),
    table_cbv(5, 1, 0x200, 19),
    table_cbv(5, 1, 0x220, 0),
    table_cbv(5, 1, 0x240, 3),
];

fn matches_options(opts: &ShaderOptions, gfx: HostGfx) -> bool {
    let target = &opts.target;
    opts.stage == ShaderStage::Compute
        && target.gfx == gfx
        && (gfx != HostGfx::Gfx11 || target.gfx11_native_buffers)
        && target.descriptors == Descriptors::Raw
        && target.addresses == Addresses::Identity
        && target.native_lanes()
        && target.turns
        && target.log2
        && target.f2i_sat
        && target.declares_f32_flush()
        && !opts.wave64
        && opts.vgprs == 112
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 7
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 0
        && opts.scratch_bytes == 0
        && opts.workgroup_size == [32, 1, 1]
        && opts.compute_rsrc2 == 0x8e
        && !opts.dispatch_threads
        && !opts.vertex_buffer_extents.0
        && opts.table_cbvs.0.as_slice() == TABLE_CBVS
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_for(code, opts, HostGfx::Gfx10_3)
}

pub(super) fn matches_for(code: &[u8], opts: &ShaderOptions, gfx: HostGfx) -> bool {
    code.len() == IRRADIANCE_CACHE_SHADE_VERIFY_LEN
        && matches_options(opts, gfx)
        && Sha256::digest(code).as_slice() == IRRADIANCE_CACHE_SHADE_VERIFY_SHA256
}

#[cfg(test)]
mod tests {
    use pengvin_shader::{Addresses, Descriptors, HostGfx, ShaderOptions, ShaderStage, Target};

    use super::{IRRADIANCE_CACHE_SHADE_VERIFY_LEN, TABLE_CBVS, matches_options};

    fn options(gfx: HostGfx) -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                gfx,
                descriptors: Descriptors::Raw,
                addresses: Addresses::Identity,
                f2i_sat: true,
                gfx11_native_buffers: gfx == HostGfx::Gfx11,
                ..Target::default()
            },
            wave64: false,
            vgprs: 112,
            float_mode: 0xc0,
            user_sgpr_count: 7,
            user_sgpr_base: 0,
            lds_bytes: 0,
            scratch_bytes: 0,
            workgroup_size: [32, 1, 1],
            compute_rsrc2: 0x8e,
            table_cbvs: TABLE_CBVS.to_vec().into(),
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn validation_modules_are_valid_spirv_without_radv_extensions() {
        for name in [
            "irradiance_cache_shade_verify_gfx103",
            "irradiance_cache_shade_verify_gfx11",
            "irradiance_cache_shade_verify_gfx12",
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
        let fake = vec![0u8; IRRADIANCE_CACHE_SHADE_VERIFY_LEN];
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
        let mut shifted = TABLE_CBVS;
        shifted[6].table_offset_dwords += 4;
        let bad_cases = [
            (
                "shifted verification constants",
                ShaderOptions {
                    table_cbvs: shifted.to_vec().into(),
                    ..opts.clone()
                },
            ),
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
                "no native turns",
                ShaderOptions {
                    target: Target {
                        turns: false,
                        ..opts.target
                    },
                    ..opts.clone()
                },
            ),
            (
                "no native log2",
                ShaderOptions {
                    target: Target {
                        log2: false,
                        ..opts.target
                    },
                    ..opts.clone()
                },
            ),
            (
                "no f2i_sat",
                ShaderOptions {
                    target: Target {
                        f2i_sat: false,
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
                "missing table cbvs",
                ShaderOptions {
                    table_cbvs: Vec::new().into(),
                    ..opts.clone()
                },
            ),
            (
                "vgprs mismatch",
                ShaderOptions {
                    vgprs: 96,
                    ..opts.clone()
                },
            ),
            (
                "workgroup size mismatch",
                ShaderOptions {
                    workgroup_size: [64, 1, 1],
                    ..opts.clone()
                },
            ),
            (
                "rsrc2 mismatch",
                ShaderOptions {
                    compute_rsrc2: 0x9e,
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
            assert!(!matches_options(&bad, gfx), "should reject {name}");
        }
    }
}
