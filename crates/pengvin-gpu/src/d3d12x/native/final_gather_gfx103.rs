use pengvin_shader::{
    Addresses, Descriptors, HostGfx, ResourceType, RootType, ShaderOptions, ShaderStage,
    UsedResource,
};
use sha2::{Digest, Sha256};

// Shipped compute:462 — CS_FinalGather_0_1_1_0_a1d0fa7d_Wrapped (89df75bf).
const FINAL_GATHER_LEN: usize = 14_848;
const FINAL_GATHER_SHA256: [u8; 32] = [
    0xc8, 0xa4, 0xba, 0x19, 0x39, 0x9c, 0x20, 0x5d, 0x5c, 0x9d, 0xa6, 0x7e, 0xdc, 0xbf, 0xac, 0x8f,
    0xc3, 0x9f, 0x3b, 0x13, 0xf8, 0xef, 0x4d, 0x7a, 0x27, 0xed, 0x1d, 0x18, 0x10, 0x4c, 0x97, 0xfc,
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

pub(super) const TABLE_CBVS: [UsedResource; 3] = [
    table_cbv(4, 0, 0xf60, 11),
    table_cbv(5, 1, 0x220, 0),
    table_cbv(5, 1, 0x240, 3),
];

fn matches_options(opts: &ShaderOptions) -> bool {
    matches_abi(opts, HostGfx::Gfx10_3, 64)
}

pub(super) fn matches_shader_abi(opts: &ShaderOptions, vgprs: u16) -> bool {
    opts.stage == ShaderStage::Compute
        && !opts.wave64
        && opts.vgprs == vgprs
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 6
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 0
        && opts.scratch_bytes == 0
        && opts.workgroup_size == [8, 4, 1]
        && opts.compute_rsrc2 == 0x88c
        && !opts.dispatch_threads
        && !opts.vertex_buffer_extents.0
        && opts.table_cbvs.0.as_slice() == TABLE_CBVS
}

pub(super) fn matches_abi(opts: &ShaderOptions, gfx: HostGfx, vgprs: u16) -> bool {
    let target = &opts.target;
    matches_shader_abi(opts, vgprs)
        && target.gfx == gfx
        && target.descriptors == Descriptors::Raw
        && target.addresses == Addresses::Identity
        && target.native_lanes()
        && target.log2
        && target.f2i_sat
        && target.declares_f32_flush()
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && matches_code(code)
}

pub(super) fn matches_code(code: &[u8]) -> bool {
    code.len() == FINAL_GATHER_LEN && Sha256::digest(code).as_slice() == FINAL_GATHER_SHA256
}

#[cfg(test)]
mod tests {
    use pengvin_shader::{Addresses, Descriptors, HostGfx, ShaderOptions, ShaderStage, Target};

    use super::{FINAL_GATHER_LEN, TABLE_CBVS, matches_options};

    fn rdna2_options() -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                gfx: HostGfx::Gfx10_3,
                descriptors: Descriptors::Raw,
                addresses: Addresses::Identity,
                f2i_sat: true,
                ..Target::default()
            },
            wave64: false,
            vgprs: 64,
            float_mode: 0xc0,
            user_sgpr_count: 6,
            user_sgpr_base: 0,
            lds_bytes: 0,
            scratch_bytes: 0,
            workgroup_size: [8, 4, 1],
            compute_rsrc2: 0x88c,
            table_cbvs: TABLE_CBVS.to_vec().into(),
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn transmission_and_regular_gather_require_their_own_target_and_register_count() {
        let mut opts = rdna2_options();
        for (gfx, gfx11_native_buffers, vgprs, rdna2, rdna3, rdna4, transmission, transmission_rdna3) in [
            (HostGfx::Gfx10_3, false, 64, true, false, false, false, false),
            (HostGfx::Gfx10_3, false, 80, false, false, false, false, false),
            (HostGfx::Gfx11, false, 64, false, false, false, false, false),
            (HostGfx::Gfx11, true, 64, false, true, false, false, false),
            (HostGfx::Gfx11, false, 80, false, false, false, false, false),
            (HostGfx::Gfx11, true, 80, false, false, false, false, true),
            (HostGfx::Gfx12, false, 64, false, false, true, false, false),
            (HostGfx::Gfx12, false, 80, false, false, false, true, false),
        ] {
            opts.target.gfx = gfx;
            opts.target.gfx11_native_buffers = gfx11_native_buffers;
            opts.vgprs = vgprs;
            let selected = (
                matches_options(&opts),
                super::super::final_gather_gfx11::matches_options(&opts),
                super::super::final_gather_regular_gfx12::matches_options(&opts),
                super::super::final_gather_gfx12::matches_options(&opts),
                super::super::final_gather_transmission_gfx11::matches_options(&opts),
            );
            assert_eq!(
                selected,
                (rdna2, rdna3, rdna4, transmission, transmission_rdna3),
                "{gfx:?}, gfx11_native_buffers={gfx11_native_buffers}, {vgprs} VGPRs"
            );
        }
    }

    #[test]
    fn validation_modules_are_valid_spirv_without_radv_extensions() {
        let shader = super::super::SHADERS
            .iter()
            .find(|s| s.name == "final_gather_gfx103")
            .expect("final_gather_gfx103 registered in native::SHADERS");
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
        let opts = rdna2_options();
        assert!(matches_options(&opts));

        let fake = vec![0u8; FINAL_GATHER_LEN];
        assert!(!super::matches(&fake, &opts));

        let bad_cases = [
            (
                "gfx12",
                ShaderOptions {
                    target: Target {
                        gfx: HostGfx::Gfx12,
                        ..opts.target
                    },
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
                "workgroup size mismatch",
                ShaderOptions {
                    workgroup_size: [32, 1, 1],
                    ..opts.clone()
                },
            ),
            (
                "rsrc2 mismatch",
                ShaderOptions {
                    compute_rsrc2: 0x98c,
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
            assert!(!matches_options(&bad), "should reject {name}");
        }
    }
}
