use pengvin_shader::{Addresses, Descriptors, HostGfx, ShaderOptions, ShaderStage};

fn matches_options(opts: &ShaderOptions) -> bool {
    opts.stage == ShaderStage::Compute
        && opts.target.gfx == HostGfx::Gfx10_3
        && opts.target.descriptors == Descriptors::Raw
        && opts.target.addresses == Addresses::Identity
        && super::ped_skinning_gfx12::matches_options(opts)
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && super::ped_skinning_gfx12::matches_code(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_shader::{ResourceType, RootType, Target, UsedResource};

    fn gfx103_options() -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                gfx: HostGfx::Gfx10_3,
                descriptors: Descriptors::Raw,
                addresses: Addresses::Identity,
                turns: true,
                f2i_sat: true,
                ..Target::default()
            },
            wave64: false,
            vgprs: 80,
            float_mode: 0xc0,
            user_sgpr_count: 11,
            workgroup_size: [32, 1, 1],
            compute_rsrc2: 0x96,
            table_cbvs: vec![UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: 64,
                lower_bound: 9,
                stride: 0,
                dwords: 4,
                user_data: 5,
                slot: 1,
            }]
            .into(),
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn validation_modules_are_valid_spirv_without_radv_extensions() {
        let shader = super::super::SHADERS
            .iter()
            .find(|s| s.name == "ped_skinning_gfx103")
            .expect("missing ped_skinning_gfx103");
        assert_eq!(shader.variants.len(), 2);
        for v in shader.variants {
            assert_eq!(v.validation.len() % 4, 0, "not 4-byte aligned");
            let magic = u32::from_le_bytes(v.validation[0..4].try_into().unwrap());
            assert_eq!(magic, 0x0723_0203, "bad SPIR-V magic");
            assert!(
                !v.validation.windows(5).any(|w| w == b"RADV."),
                "validation variant contains RADV extension"
            );
        }
    }

    #[test]
    fn native_skinning_requires_the_gfx103_raw_target_and_exact_compute_abi() {
        let opts = gfx103_options();
        assert!(matches_options(&opts));
        assert!(
            !matches(&vec![0; 21_376], &opts),
            "unknown code with the same length selected native skinning"
        );
        let cases: &[(&str, fn(&mut ShaderOptions))] = &[
            ("gfx11 target", |o| o.target.gfx = HostGfx::Gfx11),
            ("gfx12 target", |o| o.target.gfx = HostGfx::Gfx12),
            ("indexed descriptors", |o| {
                o.target.descriptors = Descriptors::Indexed
            }),
            ("rebased addresses", |o| {
                o.target.addresses = Addresses::Rebased
            }),
            ("no turns", |o| o.target.turns = false),
            ("no f2i_sat", |o| o.target.f2i_sat = false),
            ("no f32 ftz", |o| o.target.flushes_f32_denormals = false),
            ("pixel stage", |o| o.stage = ShaderStage::Pixel),
            ("wave64", |o| o.wave64 = true),
            ("vgprs mismatch", |o| o.vgprs = 64),
            ("float mode mismatch", |o| o.float_mode = 0),
            ("workgroup size mismatch", |o| o.workgroup_size = [64, 1, 1]),
            ("counted dispatch", |o| o.dispatch_threads = true),
            ("missing world origin cbv", |o| o.table_cbvs.0.clear()),
            ("world origin offset mismatch", |o| {
                o.table_cbvs.0[0].table_offset_dwords += 1
            }),
            ("lds mismatch", |o| o.lds_bytes = 256),
        ];
        for &(name, mutate) in cases {
            let mut bad = opts.clone();
            mutate(&mut bad);
            assert!(
                !matches_options(&bad),
                "ABI/target mutation '{name}' selected native skinning"
            );
        }
    }
}
