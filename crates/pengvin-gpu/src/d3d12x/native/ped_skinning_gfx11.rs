use pengvin_shader::{Addresses, Descriptors, HostGfx, ShaderOptions, ShaderStage};

fn matches_options(opts: &ShaderOptions) -> bool {
    opts.stage == ShaderStage::Compute
        && opts.target.gfx == HostGfx::Gfx11
        && opts.target.gfx11_native_buffers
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

    #[test]
    fn native_raw_skinning_requires_the_gfx11_buffer_target_and_exact_compute_abi() {
        let opts = ShaderOptions {
            stage: ShaderStage::Compute,
            target: Target {
                gfx: HostGfx::Gfx11,
                gfx11_native_buffers: true,
                descriptors: Descriptors::Raw,
                addresses: Addresses::Identity,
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
        };
        assert!(matches_options(&opts));
        assert!(
            !matches(&vec![0; 21_376], &opts),
            "unknown code with the same length selected native skinning"
        );
        for change in 0..13 {
            let mut bad = opts.clone();
            match change {
                0 => bad.target.gfx = HostGfx::Gfx10_3,
                1 => bad.target.gfx = HostGfx::Gfx12,
                2 => bad.target.gfx11_native_buffers = false,
                3 => bad.target.descriptors = Descriptors::Indexed,
                4 => bad.target.addresses = Addresses::Rebased,
                5 => bad.stage = ShaderStage::Pixel,
                6 => bad.wave64 = true,
                7 => bad.vgprs = 64,
                8 => bad.float_mode = 0,
                9 => bad.workgroup_size = [64, 1, 1],
                10 => bad.dispatch_threads = true,
                11 => bad.table_cbvs.0.clear(),
                12 => bad.table_cbvs.0[0].table_offset_dwords += 1,
                _ => unreachable!(),
            }
            assert!(
                !matches_options(&bad),
                "ABI mutation {change} selected native skinning"
            );
        }
    }
}
