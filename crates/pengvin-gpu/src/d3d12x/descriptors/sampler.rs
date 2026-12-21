//! Common GFX10 sampler conversion. The caller supplies the current resolution bias.
use crate::vk::descriptors::canonical_f32_bits;
use crate::vk::ffi::{
    VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
    VK_SAMPLER_MIPMAP_MODE_NEAREST, VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE,
};
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SamplerDesc {
    pub mag: u32,
    pub min: u32,
    pub mip: u32,
    pub z: u32,
    pub mode: u32,
    pub address: [u32; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    pub bias: f32,
    pub bias_secondary: f32,
    pub anisotropy: u32,
    pub compare: u32,
    pub border: [f32; 4],
    pub unnormalized: bool,
    pub truncate: bool,
    pub cube_wrap: bool,
    pub aniso_override: bool,
    pub perf_mip: Option<u32>,
    pub perf_z: u32,
}

impl SamplerDesc {
    pub(crate) fn warn_custom_border(&self) {
        if !self.address.contains(&4)
            || matches!(
                self.border,
                [0.0, 0.0, 0.0, 0.0] | [0.0, 0.0, 0.0, 1.0] | [1.0, 1.0, 1.0, 1.0]
            )
        {
            return;
        }
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!(
                border = ?self.border,
                address = ?self.address,
                "a border-addressed sampler has a custom border color: it samples transparent black"
            );
        });
    }
}

/// The caller checks the raw clamp and border fields before using their fallbacks.
pub(crate) fn decode_gfx10_ssharp(w: [u32; 4]) -> SamplerDesc {
    let field = |word: u32, at: u32, bits: u32| (word >> at) & ((1 << bits) - 1);
    let signed = |value: u32, bits: u32| ((value << (32 - bits)) as i32 >> (32 - bits)) as f32;
    let address = |at| match field(w[0], at, 3) {
        1 => 2,
        2 => 3,
        3 => 5,
        4..=7 => 4, // the half and full border modes
        _ => 1,
    };
    SamplerDesc {
        mag: field(w[2], 20, 2),
        min: field(w[2], 22, 2),
        mip: field(w[2], 26, 2),
        z: field(w[2], 24, 2),
        mode: field(w[0], 29, 2),
        address: [address(0), address(3), address(6)],
        min_lod: field(w[1], 0, 12) as f32 / 256.0,
        max_lod: field(w[1], 12, 12) as f32 / 256.0,
        bias: signed(field(w[2], 0, 14), 14) / 256.0,
        bias_secondary: signed(field(w[2], 14, 6), 6) / 16.0,
        anisotropy: 1 << field(w[0], 9, 3).min(4),
        compare: field(w[0], 12, 3) + 1,
        border: match field(w[3], 30, 2) {
            1 => [0.0, 0.0, 0.0, 1.0],
            2 => [1.0; 4],
            _ => [0.0; 4],
        },
        unnormalized: field(w[0], 15, 1) != 0,
        truncate: field(w[0], 27, 1) != 0,
        cube_wrap: field(w[0], 28, 1) == 0,
        aniso_override: field(w[2], 29, 1) != 0,
        perf_mip: Some(field(w[1], 24, 4)),
        perf_z: field(w[1], 28, 4),
    }
}

pub(crate) fn to_vk_sampler_desc(
    desc: &SamplerDesc,
    bias: f32,
) -> crate::vk::descriptors::SamplerDesc {
    use crate::vk::ffi::{
        VK_SAMPLER_REDUCTION_MODE_MAX, VK_SAMPLER_REDUCTION_MODE_MIN,
        VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE,
    };
    let vk_addr = |m: u32| match m {
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        _ => 0,
    };
    let vk_cmp = |c: u32| match c {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        6 => 5,
        7 => 6,
        8 => 7,
        _ => 0,
    };
    desc.warn_custom_border();
    let border_color = match desc.border {
        [0.0, 0.0, 0.0, 1.0] => 2,
        [1.0, 1.0, 1.0, 1.0] => 4,
        _ => 0,
    };
    let max_lod = if desc.mip == 0 {
        desc.min_lod
    } else {
        desc.max_lod
    };
    crate::vk::descriptors::SamplerDesc {
        // GFX10/CreateSamplerX filter values: 0=point, 1=bilinear, 2=aniso_point, 3=aniso_bilinear.
        mag_filter: u32::from(desc.mag == 1 || desc.mag == 3),
        min_filter: u32::from(desc.min == 1 || desc.min == 3),
        mipmap_mode: u32::from(desc.mip >= 2),
        address_u: vk_addr(desc.address[0]),
        address_v: vk_addr(desc.address[1]),
        address_w: vk_addr(desc.address[2]),
        mip_lod_bias_bits: crate::vk::descriptors::canonical_f32_bits(bias),
        anisotropy_enable: desc.anisotropy > 1 && (desc.mag >= 2 || desc.min >= 2),
        max_anisotropy_bits: crate::vk::descriptors::canonical_f32_bits(
            desc.anisotropy.clamp(1, 16) as f32,
        ),
        compare_enable: desc.compare != 0,
        compare_op: vk_cmp(desc.compare),
        min_lod_bits: crate::vk::descriptors::canonical_f32_bits(desc.min_lod.clamp(0.0, 1000.0)),
        max_lod_bits: crate::vk::descriptors::canonical_f32_bits(max_lod.clamp(0.0, 1000.0)),
        border_color,
        unnormalized_coordinates: desc.unnormalized,
        reduction_mode: match desc.mode {
            1 => VK_SAMPLER_REDUCTION_MODE_MIN,
            2 => VK_SAMPLER_REDUCTION_MODE_MAX,
            _ => VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE,
        },
    }
}

pub(crate) fn indexed_reduction(
    desc: &mut crate::vk::descriptors::SamplerDesc,
    sampler_filter_minmax: bool,
    filter_minmax_image_component_mapping: bool,
    late: impl FnOnce(&'static str),
) {
    if desc.reduction_mode == VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE {
        return;
    }
    let why = if desc.compare_enable {
        "min/max reduction with depth compare uses weighted average"
    } else if !sampler_filter_minmax {
        "min/max reduction needs samplerFilterMinmax and uses weighted average"
    } else if !filter_minmax_image_component_mapping {
        "min/max reduction needs filterMinmaxImageComponentMapping and uses weighted average"
    } else {
        return;
    };
    late(why);
    desc.reduction_mode = VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE;
}

pub(crate) fn literal_sampler_desc(
    ssharp: [u32; 4],
    compare: bool,
    lod_bias: impl Fn(&SamplerDesc) -> f32,
    max_bias: f32,
    sampler_filter_minmax: bool,
    filter_minmax_image_component_mapping: bool,
    mut late: impl FnMut(&'static str),
) -> crate::vk::descriptors::SamplerDesc {
    let mut guest = decode_gfx10_ssharp(ssharp);
    if !compare {
        guest.compare = 0;
    }
    let mut desc = to_vk_sampler_desc(&guest, lod_bias(&guest));
    indexed_reduction(
        &mut desc,
        sampler_filter_minmax,
        filter_minmax_image_component_mapping,
        &mut late,
    );
    if guest.mode == 3 {
        late("reserved FILTER_MODE uses weighted average");
    }
    if guest.mip == 3 {
        late("MIP_FILTER 3 uses nearest without anisotropic LOD adjustment");
        desc.mipmap_mode = VK_SAMPLER_MIPMAP_MODE_NEAREST;
    }
    // rounding before the clamp can change the mip only at a fractional LOD bound
    if !guest.unnormalized
        && guest.mip == 1
        && ssharp[2] & (1 << 28) != 0
        && (guest.min_lod.fract() != 0.0 || guest.max_lod.fract() != 0.0)
    {
        late("MIP_POINT_PRECLAMP with fractional LOD bounds is ignored");
    }
    for (word, bit, why) in [
        (ssharp[0], 19, "MC_COORD_TRUNC is ignored"),
        (ssharp[0], 20, "FORCE_DEGAMMA is ignored"),
        (ssharp[0], 31, "SKIP_DEGAMMA is ignored"),
        (ssharp[2], 30, "BLEND_ZERO_PRT is ignored"),
        (ssharp[2], 31, "DERIV_ADJUST_EN is ignored"),
    ] {
        if word & (1 << bit) != 0 {
            late(why);
        }
    }
    if (ssharp[0] >> 9) & 7 > 4 {
        late("reserved MAX_ANISO_RATIO is capped at 16:1");
    }
    if guest.truncate {
        late("TRUNC_COORD is ignored");
    }
    if !guest.cube_wrap {
        late("DISABLE_CUBE_WRAP is ignored");
    }
    let clamp_modes = [ssharp[0] & 7, (ssharp[0] >> 3) & 7, (ssharp[0] >> 6) & 7];
    if clamp_modes.iter().any(|mode| matches!(mode, 4 | 5 | 7)) {
        late("half-border and mirror-once border clamps use clamp to border");
    }
    if clamp_modes.iter().any(|&mode| mode >= 4) && ssharp[3] >> 30 == 3 {
        late("register border color uses transparent black");
    }
    if guest.bias_secondary != 0.0 {
        late("LOD_BIAS_SEC is ignored");
    }
    if guest.z != 0 && (guest.z != desc.mag_filter + 1 || guest.z != desc.min_filter + 1) {
        late("independent Z_FILTER uses the XY filters");
    }
    let default_perf_mip = if desc.anisotropy_enable {
        guest.anisotropy.ilog2() + 6
    } else {
        0
    };
    if guest.mip == 2
        && guest
            .perf_mip
            .is_some_and(|perf| perf != 0 && perf != default_perf_mip)
    {
        late("nondefault PERF_MIP snapping is ignored");
    }
    if guest.perf_z != 0
        && (guest.z == 2 || (guest.z == 0 && (desc.mag_filter == 1 || desc.min_filter == 1)))
    {
        late("PERF_Z snapping is ignored");
    }
    if !desc.unnormalized_coordinates {
        // A NaN limit is taken as 15 (clamp would keep the NaN, and the clamp below would panic).
        let most = if max_bias.is_nan() {
            15.0
        } else {
            max_bias.clamp(0.0, 15.0)
        };
        let bias = lod_bias(&guest);
        if bias.abs() > most {
            late("LOD bias is clamped");
        }
        let min_lod = f32::from_bits(desc.min_lod_bits);
        if f32::from_bits(desc.max_lod_bits) < min_lod {
            late("maximum LOD is raised to the minimum LOD");
            desc.max_lod_bits = desc.min_lod_bits;
        }
        desc.mip_lod_bias_bits = canonical_f32_bits(bias.clamp(-most, most));
        return desc;
    }
    let clamp = |mode| {
        if mode == VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER {
            mode
        } else {
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE
        }
    };
    let unnormalized = crate::vk::descriptors::SamplerDesc {
        min_filter: desc.mag_filter,
        mipmap_mode: VK_SAMPLER_MIPMAP_MODE_NEAREST,
        address_u: clamp(desc.address_u),
        address_v: clamp(desc.address_v),
        mip_lod_bias_bits: canonical_f32_bits(0.0),
        anisotropy_enable: false,
        max_anisotropy_bits: canonical_f32_bits(1.0),
        compare_enable: false,
        min_lod_bits: canonical_f32_bits(0.0),
        max_lod_bits: canonical_f32_bits(0.0),
        ..desc
    };
    if desc.min_filter != unnormalized.min_filter
        || desc.mipmap_mode != unnormalized.mipmap_mode
        || desc.address_u != unnormalized.address_u
        || desc.address_v != unnormalized.address_v
        || desc.mip_lod_bias_bits != unnormalized.mip_lod_bias_bits
        || desc.min_lod_bits != unnormalized.min_lod_bits
        || desc.max_lod_bits != unnormalized.max_lod_bits
        || desc.anisotropy_enable
        || desc.compare_enable
    {
        late(
            "unnormalized coordinates change filters, LOD, U/V clamp, bias, anisotropy or compare",
        );
    }
    unnormalized
}

/// Use display-space detail on the title's anisotropic mipmapped textures.
/// Screen-space filters and native-resolution draws keep the original bias.
pub fn world_mip_bias(bias: f32, min: u32, mip: u32, scale: Option<f32>) -> f32 {
    match scale {
        Some(scale) if min >= 2 && mip >= 2 && scale > 0.0 && scale < 1.0 => bias + scale.log2(),
        _ => bias,
    }
}

#[cfg(test)]
mod bias_tests {
    use super::world_mip_bias;
    #[test]
    fn only_change_world_textures_during_upscaling() {
        assert_eq!(world_mip_bias(0.25, 3, 2, Some(0.5)), -0.75);
        assert_eq!(
            world_mip_bias(0.0, 2, 2, Some(2.0 / 3.0)),
            (2f32 / 3.).log2()
        );
        for scale in [Some(1.0), Some(1.2), Some(0.0), Some(f32::NAN), None] {
            assert_eq!(world_mip_bias(0.25, 3, 2, scale), 0.25);
        }
        for (min, mip) in [(1, 2), (3, 1), (0, 0)] {
            assert_eq!(world_mip_bias(-0.25, min, mip, Some(0.5)), -0.25);
        }
    }
}
