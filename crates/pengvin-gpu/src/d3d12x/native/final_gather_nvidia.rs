use pengvin_shader::{Addresses, Descriptors, ShaderOptions};

use super::final_gather_gfx103::{matches_code, matches_shader_abi};

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    let target = &opts.target;
    matches_shader_abi(opts, 64)
        && target.nvidia_shapes
        && target.descriptors == Descriptors::Indexed
        && target.addresses == Addresses::Rebased
        && !target.log2
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && matches_code(code)
}

#[cfg(test)]
mod tests {
    use pengvin_shader::{
        Addresses, Descriptors, ResourceType, RootType, ShaderOptions, ShaderStage, Target,
        UsedResource,
    };

    const TABLE_CBVS: [UsedResource; 3] = [
        UsedResource {
            kind: ResourceType::Cbv,
            root: RootType::Table,
            table_offset_dwords: 0xf60 / 4,
            lower_bound: 11,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 0,
        },
        UsedResource {
            kind: ResourceType::Cbv,
            root: RootType::Table,
            table_offset_dwords: 0x220 / 4,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 5,
            slot: 1,
        },
        UsedResource {
            kind: ResourceType::Cbv,
            root: RootType::Table,
            table_offset_dwords: 0x240 / 4,
            lower_bound: 3,
            stride: 0,
            dwords: 4,
            user_data: 5,
            slot: 1,
        },
    ];

    fn nvidia_options(target: Target) -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Compute,
            target,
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
    fn nvidia_modules_carry_valid_spirv_and_expected_samplers() {
        let nv = super::super::SHADERS
            .iter()
            .find(|s| s.name == "final_gather_nvidia")
            .expect("final_gather_nvidia registered");
        assert_eq!(nv.variants.len(), 2);
        for v in nv.variants {
            assert_eq!(v.bytes.len() % 4, 0, "not 4-byte aligned");
            let magic = u32::from_le_bytes(v.bytes[0..4].try_into().unwrap());
            assert_eq!(magic, 0x0723_0203, "bad SPIR-V magic");
            assert!(
                !v.bytes.windows(5).any(|w| w == b"RADV."),
                "NVIDIA module contains RADV extension"
            );
            assert_eq!(v.samplers.len(), 2, "expected clamp and wrap literal samplers");
            assert_eq!(v.samplers[0].ssharp, [0x0000_0092, 0x00c0_0000, 0x1450_0000, 0]);
            assert_eq!(v.samplers[1].ssharp, [0x0000_01b6, 0x00c0_0000, 0x1850_0000, 0]);
        }
    }

    #[test]
    fn matcher_enforces_nvidia_target_contract() {
        let nv = Target {
            addresses: Addresses::Rebased,
            descriptors: Descriptors::Indexed,
            nvidia_shapes: true,
            log2: false,
            f2i_sat: false,
            flushes_f32_denormals: false,
            ..Target::default()
        };
        assert!(super::matches_options(&nvidia_options(nv)));

        for (name, bad) in [
            ("native log2", Target { log2: true, ..nv }),
            ("non-nvidia shapes", Target { nvidia_shapes: false, ..nv }),
            ("raw descriptors", Target { descriptors: Descriptors::Raw, ..nv }),
            ("identity addresses", Target { addresses: Addresses::Identity, ..nv }),
        ] {
            assert!(!super::matches_options(&nvidia_options(bad)), "should reject {name}");
        }

        let mut s35 = nvidia_options(nv);
        s35.vgprs = 80;
        assert!(!super::matches_options(&s35), "should reject S35 vgpr count");
    }
}
