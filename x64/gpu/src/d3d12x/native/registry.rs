#[allow(unused_macros)]
macro_rules! variants {
    (Mesh, $emit:ident, $($shader:tt)*) => {
        $emit! {
            $($shader)*;
            Identity("", [], None, Plain) => [("", Some(true), ".validation")],
        }
    };
    (Pixel, $emit:ident, $($shader:tt)*) => {
        variants!(Mesh, $emit, $($shader)*)
    };
    (Pixel(Quad, F32), $emit:ident, $($shader:tt)*) => {
        $emit! {
            $($shader)*;
            Identity("", [], None, Plain) => [("", Some(true), ".validation")],
            Identity(".quad", ["-DPENGVIN_QUAD_MASK"], None, QuadMask) => [("", Some(true), ".validation")],
        }
    };
    (Mesh(Grid, F32), $emit:ident, $($shader:tt)*) => {
        $emit! {
            $($shader)*;
            Identity(".direct", [], None, Plain) => [("", None)],
            Identity(".rows", ["-DMESH_ROWS"], None, MeshRows) => [("", None)],
            Rebased(".rebased", ["-DREBASED", "-DSOFTWARE_FTZ"], None, Plain) => [("", None)],
        }
    };
    (Compute, $emit:ident, $($shader:tt)*) => {
        variants!(Compute(Shared, F32), $emit, $($shader)*)
    };
    (Compute(Hybrid, F32), $emit:ident, $($shader:tt)*) => {
        $emit! {
            $($shader)*;
            Identity(".identity", [], None, Plain) => [
                ("", Some(false), ".validation"),
                (".ftz", Some(true), ".validation")
            ],
            Rebased(".rebased", ["-DREBASED"], None, Plain) => [("", Some(false)), (".ftz", Some(true))],
        }
    };
    (Compute(Raw, F32), $emit:ident, $($shader:tt)*) => {
        $emit! {
            $($shader)*;
            Identity(".identity", [], None, Plain) => [
                ("", Some(false), ".validation"),
                (".ftz", Some(true), ".validation")
            ],
        }
    };
    (Compute(Rebased, F32), $emit:ident, $($shader:tt)*) => {
        $emit! {
            $($shader)*;
            Rebased(".rebased", ["-DREBASED"], None, Plain) => [
                ("", Some(false)),
                (".ftz", Some(true))
            ],
        }
    };
    (Compute($lanes:ident, F32), $emit:ident, $($shader:tt)*) => {
        variants!(@$lanes [("", Some(false)), (".ftz", Some(true))], $emit, $($shader)*)
    };
    (Compute($lanes:ident, Integer), $emit:ident, $($shader:tt)*) => {
        variants!(@$lanes [("", None)], $emit, $($shader)*)
    };
    (@Shared $modes:tt, $emit:ident, $($shader:tt)*) => {
        $emit! {
            $($shader)*;
            Identity(".identity", [], None, Plain) => $modes,
            Rebased(".rebased", ["-DREBASED"], None, Plain) => $modes,
        }
    };
    (@Wave64 [$(($suffix:literal, $ftz:expr)),+], $emit:ident, $($shader:tt)*) => {
        $emit! {
            $($shader)*;
            Identity(".identity.native", ["-DPENGVIN_GFX12"], Some(Wave64::Native), Plain) => [$(($suffix, $ftz, ".validation")),+],
            Identity(".identity.paired", ["-DPAIRED"], Some(Wave64::Paired), Plain) => [$(($suffix, $ftz)),+],
            Rebased(".rebased.native", ["-DREBASED"], Some(Wave64::Native), Plain) => [$(($suffix, $ftz)),+],
            Rebased(".rebased.paired", ["-DPAIRED", "-DREBASED"], Some(Wave64::Paired), Plain) => [$(($suffix, $ftz)),+],
        }
    };
}

shaders! {
    cascade("cascade.mesh", ["-g0"]) {
        stage: Mesh(Grid, F32),
        matches: cascade::matches,
        architectures: &[Architecture::Rdna4, Architecture::Nvidia],
        lds_dwords: 0,
        uses_raw_desc: false,
    }
    vehicle("vehicle.mesh", []) {
        stage: Mesh,
        matches: vehicle::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }
    vehicle_gfx103("vehicle.mesh", ["-DPENGVIN_GFX103"]) {
        stage: Mesh,
        matches: vehicle_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }
    vehicle_skin4_gfx103("vehicle.mesh", ["-DPENGVIN_GFX103", "-DPENGVIN_SKIN4"]) {
        stage: Mesh,
        matches: vehicle_skin4_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }
    vehicle_nodeform_gfx103("vehicle.mesh", ["-DPENGVIN_GFX103", "-DPENGVIN_NO_DEFORM"]) {
        stage: Mesh,
        matches: vehicle_nodeform_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }
    vehicle_pixel("vehicle.frag", []) {
        stage: Pixel,
        matches: vehicle_pixel::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }
    vehicle_nodeform_pixel("vehicle.frag", ["-DPENGVIN_NO_DEFORM"]) {
        stage: Pixel,
        matches: vehicle_nodeform_pixel::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }
    vehicle_pixel_gfx12("vehicle.frag", ["-DPENGVIN_GFX12"]) {
        stage: Pixel(Quad, F32),
        matches: vehicle_pixel_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }
    vehicle_nodeform_pixel_gfx12("vehicle.frag", ["-DPENGVIN_GFX12", "-DPENGVIN_NO_DEFORM"]) {
        stage: Pixel(Quad, F32),
        matches: vehicle_nodeform_pixel_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    cloud_density("cloud_density.comp", []) {
        stage: Compute(Raw, F32),
        matches: cloud_density::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    cloud_density_gfx11("cloud_density.comp", ["-DPENGVIN_GFX11"]) {
        stage: Compute(Raw, F32),
        matches: cloud_density_gfx11::matches,
        architectures: &[Architecture::Rdna3],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    ray_bin_offsets("ray_bin_offsets.comp", []) {
        stage: Compute(Wave64, Integer),
        matches: ray_bin_offsets::matches,
        architectures: &[Architecture::Rdna3, Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    radix_scatter("radix_scatter.comp", []) {
        stage: Compute(Raw, F32),
        matches: radix_scatter::matches,
        architectures: &[Architecture::Rdna3, Architecture::Rdna4],
        lds_dwords: 264,
        uses_raw_desc: true,
    }

    s13("s13.comp", []) {
        stage: Compute(Hybrid, F32),
        matches: s13::matches,
        architectures: &[Architecture::Rdna4, Architecture::Nvidia],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    fluid_projection("fluid_projection.comp", []) {
        stage: Compute(Raw, F32),
        matches: fluid_projection::matches,
        architectures: &[Architecture::Rdna3, Architecture::Rdna4],
        lds_dwords: 216,
        uses_raw_desc: true,
    }

    temporal_resolve("temporal_resolve.comp", []) {
        stage: Compute(Raw, F32),
        matches: temporal_resolve::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    lighting_outputs("temporal_resolve.comp", ["-DNEURAL_DIFFUSE"]) {
        stage: Compute(Raw, F32),
        matches: lighting_outputs::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
        explicit: true,
    }

    lighting_outputs_no_half("temporal_resolve.comp", ["-DNEURAL_DIFFUSE", "-DNO_HALF_RES"]) {
        stage: Compute(Raw, F32),
        matches: lighting_outputs_no_half::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
        explicit: true,
    }

    temporal_resolve_gfx11("temporal_resolve.comp", ["-DPENGVIN_GFX11"]) {
        stage: Compute(Raw, F32),
        matches: temporal_resolve_gfx11::matches,
        architectures: &[Architecture::Rdna3],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    temporal_resolve_nvidia("temporal_resolve.comp", []) {
        stage: Compute(Rebased, F32),
        literal_samplers: [
            (0, [0x0000_0092, 0x00c0_0000, 0x1400_0000, 0], false),
            (1, [0x0000_0092, 0x00c0_0000, 0x1450_0000, 0], false),
        ],
        matches: temporal_resolve_nvidia::matches,
        architectures: &[Architecture::Nvidia],
        lds_dwords: 0,
        uses_raw_desc: false,
    }

    ped_skinning_gfx103("ped_skinning.comp", ["-DPED_GFX103"]) {
        stage: Compute(Raw, F32),
        matches: ped_skinning_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    ped_skinning_gfx11("ped_skinning.comp", ["-DPED_NATIVE_RAW"]) {
        stage: Compute(Raw, F32),
        matches: ped_skinning_gfx11::matches,
        architectures: &[Architecture::Rdna3],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    ped_skinning_gfx12("ped_skinning.comp", ["-DPED_GFX12"]) {
        stage: Compute(Raw, F32),
        matches: ped_skinning_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    ray_binning_gfx103("ray_binning.comp", []) {
        stage: Compute(Raw, F32),
        matches: ray_binning_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    ray_binning_gfx11("ray_binning.comp", ["-DRAY_BINNING_GFX11"]) {
        stage: Compute(Raw, F32),
        matches: ray_binning_gfx11::matches,
        architectures: &[Architecture::Rdna3],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    ray_binning_gfx12("ray_binning.comp", ["-DRAY_BINNING_GFX12"]) {
        stage: Compute(Raw, F32),
        matches: ray_binning_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    rigid_skinning_velocity_gfx103("rigid_skinning_velocity.comp", ["-DPENGVIN_GFX103"]) {
        stage: Compute(Raw, F32),
        matches: rigid_skinning_velocity_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    rigid_skinning_velocity_gfx11("rigid_skinning_velocity.comp", ["-DPENGVIN_GFX11"]) {
        stage: Compute(Raw, F32),
        matches: rigid_skinning_velocity_gfx11::matches,
        architectures: &[Architecture::Rdna3],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    rigid_skinning_velocity_gfx12("rigid_skinning_velocity.comp", ["-DPENGVIN_GFX12"]) {
        stage: Compute(Raw, F32),
        matches: rigid_skinning_velocity_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    terrain_material("terrain_material.frag", []) {
        stage: Pixel(Quad, F32),
        matches: terrain_material::matches,
        architectures: &[Architecture::Rdna3, Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
        uses_demote: true,
    }

    deferred_textured_alpha_clip_mesh("deferred_textured_alpha_clip.mesh", []) {
        stage: Mesh,
        matches: deferred_textured_alpha_clip_mesh::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
        explicit: true,
    }

    deferred_textured_alpha_clip_pixel("deferred_textured_alpha_clip.frag", []) {
        stage: Pixel,
        matches: deferred_textured_alpha_clip_pixel::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
        uses_demote: true,
        explicit: true,
    }

    deferred_textured_alpha_clip_mesh_gfx12("deferred_textured_alpha_clip.mesh", ["-DPENGVIN_GFX12"]) {
        stage: Mesh,
        matches: deferred_textured_alpha_clip_mesh_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
        explicit: true,
    }

    deferred_textured_alpha_clip_pixel_gfx12("deferred_textured_alpha_clip.frag", ["-DPENGVIN_GFX12"]) {
        stage: Pixel,
        matches: deferred_textured_alpha_clip_pixel_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
        uses_demote: true,
        explicit: true,
    }

    deferred_textured_terrain_normal_tint_mesh("deferred_textured_terrain_normal_tint.mesh", []) {
        stage: Mesh,
        matches: deferred_textured_terrain_normal_tint_mesh::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    final_gather_gfx103("final_gather.comp", ["-DPENGVIN_GFX103"]) {
        stage: Compute(Raw, F32),
        matches: final_gather_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    final_gather_gfx11("final_gather.comp", ["-DPENGVIN_GFX11"]) {
        stage: Compute(Raw, F32),
        matches: final_gather_gfx11::matches,
        architectures: &[Architecture::Rdna3],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    final_gather_transmission_gfx11("final_gather.comp", ["-DPENGVIN_GFX11", "-DFINAL_GATHER_TRANSMISSION"]) {
        stage: Compute(Raw, F32),
        matches: final_gather_transmission_gfx11::matches,
        architectures: &[Architecture::Rdna3],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    final_gather_regular_gfx12("final_gather.comp", ["-DPENGVIN_GFX12"]) {
        stage: Compute(Raw, F32),
        matches: final_gather_regular_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    final_gather_gfx12("final_gather.comp", ["-DPENGVIN_GFX12", "-DFINAL_GATHER_TRANSMISSION"]) {
        stage: Compute(Raw, F32),
        matches: final_gather_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    irradiance_cache_shade_verify_gfx103("irradiance_cache_shade_verify.comp", []) {
        stage: Compute(Raw, F32),
        matches: irradiance_cache_shade_verify_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    irradiance_cache_shade_verify_gfx11("irradiance_cache_shade_verify.comp", ["-DPENGVIN_GFX11"]) {
        stage: Compute(Raw, F32),
        matches: irradiance_cache_shade_verify_gfx11::matches,
        architectures: &[Architecture::Rdna3],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    irradiance_cache_shade_verify_gfx12("irradiance_cache_shade_verify.comp", ["-DPENGVIN_GFX12"]) {
        stage: Compute(Raw, F32),
        matches: irradiance_cache_shade_verify_gfx12::matches,
        architectures: &[Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    final_gather_nvidia("final_gather.comp", []) {
        stage: Compute(Rebased, F32),
        literal_samplers: [
            (0, [0x0000_0092, 0x00c0_0000, 0x1450_0000, 0], false),
            (1, [0x0000_01b6, 0x00c0_0000, 0x1850_0000, 0], false),
        ],
        matches: final_gather_nvidia::matches,
        architectures: &[Architecture::Nvidia],
        lds_dwords: 0,
        uses_raw_desc: false,
    }

    foliage("foliage.frag", ["-DCAMERA=320u", "-DJITTER=192u"]) {
        stage: Pixel(Quad, F32),
        matches: foliage::matches,
        architectures: &[Architecture::Rdna3, Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
        uses_demote: true,
    }

    animated_foliage("foliage.frag", ["-DCAMERA=384u", "-DJITTER=224u"]) {
        stage: Pixel(Quad, F32),
        matches: animated_foliage::matches,
        architectures: &[Architecture::Rdna3, Architecture::Rdna4],
        lds_dwords: 0,
        uses_raw_desc: true,
        uses_demote: true,
    }

    prop_foliage_deferred_mesh_gfx103("prop_foliage_deferred.mesh", []) {
        stage: Mesh,
        matches: prop_foliage_deferred_mesh_gfx103::matches,
        architectures: &[Architecture::Rdna2],
        lds_dwords: 0,
        uses_raw_desc: true,
    }

    final_gather_transmission_nvidia("final_gather.comp", ["-DFINAL_GATHER_TRANSMISSION"]) {
        stage: Compute(Rebased, F32),
        literal_samplers: [
            (0, [0x0000_0092, 0x00c0_0000, 0x1450_0000, 0], false),
            (1, [0x0000_01b6, 0x00c0_0000, 0x1850_0000, 0], false),
        ],
        matches: final_gather_transmission_nvidia::matches,
        architectures: &[Architecture::Nvidia],
        lds_dwords: 0,
        uses_raw_desc: false,
    }
}
