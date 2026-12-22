//! Paired sampler experiments on one isolated draw. Shader code, geometry,
//! source images, and initial attachments are identical for every pass.
use super::*;
use crate::vk::descriptors::SamplerDesc;

#[derive(Copy, Clone)]
enum Trial {
    Alternate,
    Unbiased,
    UndoScale(f32),
    Coarser(f32),
    Sharper,
    Softer,
    Isotropic,
    AnisoLimit(u8),
    BaseLevel,
    NearestLevel,
}
impl Trial {
    fn name(self) -> &'static str {
        match self {
            Self::Alternate => "alternate_bias",
            Self::Unbiased => "zero_bias",
            Self::UndoScale(_) => "undo_scale",
            Self::Coarser(v) if v == 1.0 => "plus_one",
            Self::Coarser(_) => "plus_one_half",
            Self::Sharper => "minus_half",
            Self::Softer => "plus_half",
            Self::Isotropic => "isotropic",
            Self::AnisoLimit(2) => "cap_2",
            Self::AnisoLimit(4) => "cap_4",
            Self::AnisoLimit(_) => "cap_8",
            Self::BaseLevel => "base_level",
            Self::NearestLevel => "nearest_level",
        }
    }

    fn change(self, mut d: SamplerDesc) -> SamplerDesc {
        if d.compare_enable
            || d.unnormalized_coordinates
            || d.reduction_mode != 0
            || f32::from_bits(d.max_lod_bits) <= f32::from_bits(d.min_lod_bits)
            || d.min_filter != VK_FILTER_LINEAR
            || d.mipmap_mode != VK_SAMPLER_MIPMAP_MODE_LINEAR
        {
            return d;
        }
        let bias = f32::from_bits(d.mip_lod_bias_bits);
        match self {
            Self::Unbiased => d.mip_lod_bias_bits = 0,
            Self::UndoScale(scale) if d.anisotropy_enable && scale > 0.0 && scale < 1.0 => {
                let restored = bias - scale.log2();
                if restored.abs() <= 2.0 {
                    d.mip_lod_bias_bits = restored.to_bits();
                }
            }
            Self::Coarser(step) if bias < 0.0 && (bias + step).abs() <= 2.0 => {
                d.mip_lod_bias_bits = (bias + step).to_bits();
            }
            Self::Sharper | Self::Softer => {
                let step = if matches!(self, Self::Sharper) {
                    -0.5
                } else {
                    0.5
                };
                if (bias + step).abs() <= 2.0 {
                    d.mip_lod_bias_bits = (bias + step).to_bits();
                }
            }
            Self::AnisoLimit(level) if d.anisotropy_enable => {
                let max = f32::from_bits(d.max_anisotropy_bits);
                d.max_anisotropy_bits = max.min(f32::from(level)).to_bits();
            }
            Self::BaseLevel => d.max_lod_bits = d.min_lod_bits,
            Self::NearestLevel if !d.anisotropy_enable => {
                d.mipmap_mode = VK_SAMPLER_MIPMAP_MODE_NEAREST
            }
            Self::Isotropic if d.anisotropy_enable => {
                d.anisotropy_enable = false;
                d.max_anisotropy_bits = 1.0f32.to_bits();
            }
            _ => {}
        }
        d
    }
}

pub(super) struct Variant {
    pub name: &'static str,
    bindings: Vec<(u32, VkSampler)>,
}
impl Variant {
    pub fn bind(&self, ctx: &VkContext, set: VkDescriptorSet) {
        for &(slot, sampler) in &self.bindings {
            table::write_image(
                ctx,
                set,
                BINDING_SAMPLERS,
                slot,
                VK_DESCRIPTOR_TYPE_SAMPLER,
                sampler,
                0,
            );
        }
    }
}

pub(super) fn prepare(
    res: &mut Resources<'_>,
    set: VkDescriptorSet,
    originals: &[(u32, VkSampler, SamplerDesc)],
    scale: Option<f32>,
    alternate_bias: &[u32],
) -> Result<Vec<Variant>, VkError> {
    let mut passes = Vec::new();
    if originals.is_empty() {
        return Ok(passes);
    }
    // Query only on opt-in replays. A title's combined bias can exceed
    // Vulkan's portable minimum after the render-scale correction.
    // SAFETY: the device is live and the driver fills the properties struct.
    let max_bias = unsafe {
        let mut p: VkPhysicalDeviceProperties = zeroed();
        (res.ctx.inst.fns.get_physical_device_properties)(res.ctx.physical, &mut p);
        // VkPhysicalDeviceLimits::maxSamplerLodBias, byte 268.
        f32::from_bits((p.limitsAndSparse[33] >> 32) as u32)
    };
    for mode in [
        Trial::Alternate,
        Trial::Unbiased,
        Trial::UndoScale(scale.unwrap_or(1.0)),
        Trial::Coarser(1.0),
        Trial::Coarser(1.5),
        Trial::Sharper,
        Trial::Softer,
        Trial::Isotropic,
        Trial::AnisoLimit(2),
        Trial::AnisoLimit(4),
        Trial::AnisoLimit(8),
        Trial::BaseLevel,
        Trial::NearestLevel,
    ] {
        if matches!(mode, Trial::Alternate)
            && alternate_bias
                .iter()
                .any(|&b| f32::from_bits(b).abs() > max_bias)
        {
            continue;
        }
        let mut bindings = Vec::new();
        let mut changed = false;
        for &(slot, previous, desc) in originals {
            let mut new = mode.change(desc);
            if matches!(mode, Trial::Alternate) && slot >= 2 && slot < COMPACT_SAMPLERS {
                if let Some(&bias) = alternate_bias.get((slot - 2) as usize) {
                    new.mip_lod_bias_bits = bias;
                }
            }
            let handle = if new != desc {
                changed = true;
                res.bind_sampler(set, slot, &new)?;
                *res.samplers.last().unwrap()
            } else {
                previous
            };
            bindings.push((slot, handle));
        }
        if changed {
            passes.push(Variant {
                name: mode.name(),
                bindings,
            });
        }
    }
    if passes.is_empty() {
        return Ok(passes);
    }
    // Always restore all descriptors for the unmodified reference render.
    passes.push(Variant {
        name: "baseline",
        bindings: originals
            .iter()
            .map(|&(slot, handle, _)| (slot, handle))
            .collect(),
    });
    Ok(passes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sampler_trials_are_independent_and_skip_shadow_and_fixed_lod_reads() {
        let base = SamplerDesc {
            min_filter: VK_FILTER_LINEAR,
            mipmap_mode: VK_SAMPLER_MIPMAP_MODE_LINEAR,
            mip_lod_bias_bits: (-0.5f32).to_bits(),
            min_lod_bits: 0,
            max_lod_bits: 8f32.to_bits(),
            anisotropy_enable: true,
            max_anisotropy_bits: 4f32.to_bits(),
            ..Default::default()
        };
        assert_eq!(
            Trial::Sharper.change(base).mip_lod_bias_bits,
            (-1f32).to_bits()
        );
        assert_eq!(Trial::Unbiased.change(base).mip_lod_bias_bits, 0);
        assert_eq!(Trial::UndoScale(1.0).change(base), base);
        assert_eq!(
            Trial::UndoScale(0.5).change(base).mip_lod_bias_bits,
            0.5f32.to_bits()
        );
        assert!(!Trial::Isotropic.change(base).anisotropy_enable);
        assert_eq!(Trial::AnisoLimit(8).change(base), base);
        assert_eq!(
            Trial::AnisoLimit(2).change(base).max_anisotropy_bits,
            2.0f32.to_bits()
        );
        assert_eq!(
            Trial::BaseLevel.change(base).max_lod_bits,
            base.min_lod_bits
        );
        assert_eq!(Trial::NearestLevel.change(base), base);
        assert_eq!(
            Trial::NearestLevel
                .change(Trial::Isotropic.change(base))
                .mipmap_mode,
            VK_SAMPLER_MIPMAP_MODE_NEAREST
        );
        assert_eq!(
            Trial::Isotropic.change(base).mip_lod_bias_bits,
            base.mip_lod_bias_bits
        );
        for skip in [
            SamplerDesc {
                compare_enable: true,
                ..base
            },
            SamplerDesc {
                max_lod_bits: 0,
                ..base
            },
        ] {
            assert_eq!(Trial::Softer.change(skip), skip);
            assert_eq!(Trial::Isotropic.change(skip), skip);
        }
    }
}
