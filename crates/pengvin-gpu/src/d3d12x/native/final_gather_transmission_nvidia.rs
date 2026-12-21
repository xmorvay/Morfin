use pengvin_shader::{Addresses, Descriptors, ShaderOptions};

use super::final_gather_gfx103::matches_shader_abi;

pub(super) fn matches_options(opts: &ShaderOptions) -> bool {
    let target = &opts.target;
    matches_shader_abi(opts, 80)
        && target.nvidia_shapes
        && target.descriptors == Descriptors::Indexed
        && target.addresses == Addresses::Rebased
        && !target.log2
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && super::final_gather_gfx12::matches_code(code)
}

#[cfg(test)]
mod tests {
    use pengvin_shader::{Addresses, Descriptors, ShaderOptions, ShaderStage, Target};

    fn nvidia_options(target: Target, vgprs: u16) -> ShaderOptions {
        let base = ShaderOptions {
            stage: ShaderStage::Compute,
            target,
            wave64: false,
            vgprs,
            float_mode: 0xc0,
            user_sgpr_count: 6,
            user_sgpr_base: 0,
            lds_bytes: 0,
            scratch_bytes: 0,
            workgroup_size: [8, 4, 1],
            compute_rsrc2: 0x88c,
            ..ShaderOptions::default()
        };
        // Reuse the S14 table-CBV layout the shared ABI check expects.
        ShaderOptions { table_cbvs: super::super::final_gather_gfx103::TABLE_CBVS.to_vec().into(), ..base }
    }

    #[test]
    fn transmission_module_is_rebased_with_registry_samplers() {
        let nv = super::super::SHADERS
            .iter()
            .find(|s| s.name == "final_gather_transmission_nvidia")
            .expect("final_gather_transmission_nvidia registered");
        assert_eq!(nv.variants.len(), 2);
        for v in nv.variants {
            assert_eq!(u32::from_le_bytes(v.bytes[0..4].try_into().unwrap()), 0x0723_0203);
            assert!(!v.bytes.windows(5).any(|w| w == b"RADV."), "NVIDIA module contains RADV extension");
            assert_eq!(v.samplers.len(), 2);
            assert_eq!(v.samplers[0].ssharp, [0x0000_0092, 0x00c0_0000, 0x1450_0000, 0]);
            assert_eq!(v.samplers[1].ssharp, [0x0000_01b6, 0x00c0_0000, 0x1850_0000, 0]);
        }
    }

    #[test]
    fn matcher_takes_s35_and_leaves_s14() {
        let nv = Target {
            addresses: Addresses::Rebased,
            descriptors: Descriptors::Indexed,
            nvidia_shapes: true,
            log2: false,
            f2i_sat: false,
            flushes_f32_denormals: false,
            ..Target::default()
        };
        assert!(super::matches_options(&nvidia_options(nv, 80)));
        assert!(!super::matches_options(&nvidia_options(nv, 64)), "S14 register count");
        assert!(!super::super::final_gather_nvidia::matches_options(&nvidia_options(nv, 80)));
        for (name, bad) in [
            ("native log2", Target { log2: true, ..nv }),
            ("non-nvidia shapes", Target { nvidia_shapes: false, ..nv }),
            ("raw descriptors", Target { descriptors: Descriptors::Raw, ..nv }),
            ("identity addresses", Target { addresses: Addresses::Identity, ..nv }),
        ] {
            assert!(!super::matches_options(&nvidia_options(bad, 80)), "should reject {name}");
        }
    }
}
