use pengvin_shader::{Addresses, Descriptors, HostGfx, ShaderOptions, ShaderStage};

fn matches_options(opts: &ShaderOptions) -> bool {
    opts.stage == ShaderStage::Compute
        && opts.target.gfx == HostGfx::Gfx11
        && opts.target.gfx11_native_buffers
        && opts.target.descriptors == Descriptors::Raw
        && opts.target.addresses == Addresses::Identity
        && !opts.dispatch_threads
        && super::temporal_resolve::matches_options(opts)
}

pub(super) fn matches(code: &[u8], opts: &ShaderOptions) -> bool {
    matches_options(opts) && super::temporal_resolve::matches_code(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_shader::{ResourceType, RootType, Target, UsedResource};

    #[test]
    fn temporal_resolve_requires_the_gfx11_target_and_bound_compute_abi() {
        // ABI from the bound compute pipeline, including runtime table CBVs.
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
            vgprs: 64,
            float_mode: 0xc0,
            user_sgpr_count: 6,
            workgroup_size: [8, 4, 1],
            compute_rsrc2: 0x98c,
            table_cbvs: [
                (4, 0, 0xf00, 16),
                (4, 0, 0xf60, 11),
                (5, 1, 0x360, 0),
                (5, 1, 0x380, 3),
            ]
            .map(|(user_data, slot, offset, lower_bound)| UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: offset / 4,
                lower_bound,
                stride: 0,
                dwords: 4,
                user_data,
                slot,
            })
            .to_vec()
            .into(),
            ..ShaderOptions::default()
        };
        assert!(matches_options(&opts));
        assert!(
            !matches(&vec![0; 7552], &opts),
            "same-sized unrelated code must fall back"
        );
        for change in 0..21 {
            let mut bad = opts.clone();
            match change {
                0 => bad.target.gfx = HostGfx::Gfx10_3,
                1 => bad.target.gfx = HostGfx::Gfx12,
                2 => bad.target.gfx11_native_buffers = false,
                3 => bad.target.descriptors = Descriptors::Indexed,
                4 => bad.target.addresses = Addresses::Rebased,
                5 => bad.stage = ShaderStage::Pixel,
                6 => bad.wave64 = true,
                7 => bad.vgprs = 80,
                8 => bad.float_mode = 0,
                9 => bad.workgroup_size = [4, 8, 1],
                10 => bad.dispatch_threads = true,
                11 => bad.table_cbvs.0.clear(),
                12 => bad.user_sgpr_count = 7,
                13 => bad.user_sgpr_base = 1,
                14 => bad.lds_bytes = 4,
                15 => bad.scratch_bytes = 4,
                16 => bad.compute_rsrc2 ^= 1,
                17 => bad.vertex_buffer_extents.0 = true,
                18 => bad.target.f2i_sat = false,
                19 => bad.target.flushes_f32_denormals = false,
                20 => bad.table_cbvs.0.swap(0, 1),
                _ => unreachable!(),
            }
            assert!(
                !matches_options(&bad),
                "ABI mutation {change} selected temporal resolve"
            );
        }
        for i in 0..4 {
            for change in 0..7 {
                let mut bad = opts.clone();
                let cbv = &mut bad.table_cbvs.0[i];
                match change {
                    0 => cbv.table_offset_dwords += 1,
                    1 => cbv.lower_bound += 1,
                    2 => cbv.stride += 1,
                    3 => cbv.dwords -= 1,
                    4 => cbv.user_data += 1,
                    5 => cbv.slot += 1,
                    6 => cbv.kind = ResourceType::Srv,
                    _ => unreachable!(),
                }
                assert!(
                    !matches_options(&bad),
                    "CBV {i} mutation {change} selected temporal resolve"
                );
            }
        }
    }
}
