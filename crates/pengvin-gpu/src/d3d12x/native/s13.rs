use pengvin_shader::{Addresses, ShaderOptions, Target};
use sha2::{Digest, Sha256};

// SHA-256 of S13 (db7a388b, deformable rigid skinning + velocity, compute:134).
const DEFORMABLE_RIGID_SKINNING: [u8; 32] = [
    0x18, 0x9f, 0xce, 0xf5, 0x45, 0x97, 0x50, 0x6f, 0x7e, 0x19, 0xcb, 0x3a, 0xe7, 0x6a, 0x4e, 0x6a,
    0x60, 0x52, 0x8e, 0xf1, 0x5d, 0x5e, 0x48, 0xe6, 0x80, 0x04, 0x02, 0x59, 0x77, 0x24, 0x5f, 0xf9,
];

fn supported(t: &Target) -> bool {
    match t.addresses {
        Addresses::Identity => t.native_lanes() && t.turns && t.declares_f32_flush(),
        Addresses::Rebased => t.nvidia_shapes,
    }
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    code.len() == 13_056
        && supported(&opts.target)
        && !opts.wave64
        && opts.vgprs == 128
        && opts.float_mode == 0xc0
        && opts.user_sgpr_count == 11
        && opts.user_sgpr_base == 0
        && opts.lds_bytes == 0
        && opts.scratch_bytes == 0
        && opts.workgroup_size == [32, 1, 1]
        && opts.compute_rsrc2 == 0x96
        && opts.table_cbvs.0.is_empty()
        && !opts.vertex_buffer_extents.0
        && Sha256::digest(code)[..] == DEFORMABLE_RIGID_SKINNING
}

#[cfg(test)]
mod tests {
    use pengvin_shader::{Addresses, Descriptors, HostGfx, ShaderOptions, ShaderStage, Target};

    fn s13_options(target: Target) -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Compute,
            target,
            wave64: false,
            vgprs: 128,
            float_mode: 0xc0,
            workgroup_size: [32, 1, 1],
            lds_bytes: 0,
            user_sgpr_count: 11,
            compute_rsrc2: 0x96,
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn s13_validation_modules_are_valid_spirv_without_radv_extensions() {
        assert!(super::super::hash().is_some());
        let shader = super::super::SHADERS
            .iter()
            .find(|s| s.name == "s13")
            .expect("s13 registered in native::SHADERS");
        assert_eq!(shader.variants.len(), 4);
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
    fn s13_matcher_rejects_mismatched_options() {
        let nv_target = Target {
            addresses: Addresses::Rebased,
            descriptors: Descriptors::Indexed,
            nvidia_shapes: true,
            flushes_f32_denormals: false,
            ..Target::default()
        };

        let mut opts = s13_options(nv_target);
        let fake = vec![0u8; 13_056];
        assert!(super::super::select(&fake, &opts).is_none());
        opts.wave64 = true;
        assert!(super::super::select(&fake, &opts).is_none());
        // Counted dispatches (dispatch_threads == true) must stay on the translator so lanes
        // past the dispatch thread count are masked by dispatch_threads_live.
        let mut counted = s13_options(nv_target);
        counted.dispatch_threads = true;
        assert!(super::super::select(&fake, &counted).is_none());

        let gfx12 = Target {
            gfx: HostGfx::Gfx12,
            ..Target::default()
        };
        assert!(super::supported(&gfx12));
        assert!(!super::supported(&Target {
            flushes_f32_denormals: false,
            ..gfx12
        }));
        assert!(super::supported(&nv_target));
        assert!(!super::supported(&Target {
            nvidia_shapes: false,
            ..nv_target
        }));
    }
}
