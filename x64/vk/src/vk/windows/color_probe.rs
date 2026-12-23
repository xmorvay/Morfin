//! paired sampler experiments on one isolated draw. shader code, geometry,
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
    UnscaledIsotropic(f32),
    AnisoBias(f32),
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
            Self::UnscaledIsotropic(_) => "isotropic_unscaled",
            Self::AnisoLimit(3) => "cap_3",
            Self::AnisoBias(x) if x < 0.0 => "aniso_minus_quarter",
            Self::AnisoBias(_) => "aniso_plus_quarter",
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
            Self::UnscaledIsotropic(scale) if d.anisotropy_enable => {
                return Self::Isotropic.change(Self::UndoScale(scale).change(d));
            }
            Self::AnisoBias(step) if d.anisotropy_enable && (bias + step).abs() <= 2.0 => {
                d.mip_lod_bias_bits = (bias + step).to_bits();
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
    pub pipeline: Option<VkPipeline>,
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
    // query only on opt-in replays. a title's combined bias can exceed
    // vulkan's portable minimum after the render-scale correction.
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
        Trial::UnscaledIsotropic(scale.unwrap_or(1.0)),
        Trial::AnisoLimit(3),
        Trial::AnisoBias(-0.25),
        Trial::AnisoBias(0.25),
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
                pipeline: None,
                bindings,
            });
        }
    }
    if passes.is_empty() {
        return Ok(passes);
    }
    // always restore all descriptors for the unmodified reference render.
    passes.push(Variant {
        name: "baseline",
        pipeline: None,
        bindings: originals
            .iter()
            .map(|&(slot, handle, _)| (slot, handle))
            .collect(),
    });
    Ok(passes)
}

// reuse a literal sampler only when the new shader has the exact same
// descriptor in the same order. its SPIR-V word offset may have moved.
fn relocate(
    previous: &morfin_shader::CompiledShader,
    next: &mut morfin_shader::CompiledShader,
) -> Option<()> {
    if previous.literal_samplers.len() != next.literal_samplers.len() {
        return None;
    }
    for (old, new) in previous.literal_samplers.iter().zip(&next.literal_samplers) {
        if old.ssharp != new.ssharp || old.compare != new.compare {
            return None;
        }
        *next.words.get_mut(new.word_offset)? = *previous.words.get(old.word_offset)?;
    }
    Some(())
}

// the reference compiler can fuse adjacent multiply/adds. probe this
// independently on each stage, after sampler relocation. remove only the
// NoContraction metadata of the translated copy, never an arithmetic op.
fn permit_contraction(words: &[u32]) -> Option<Vec<u32>> {
    const DECORATE: u32 = 71;
    const NO_CONTRACTION: u32 = 42;
    let mut out = words.get(..5)?.to_vec();
    let mut rest = &words[5..];
    while !rest.is_empty() {
        let len = (rest[0] >> 16) as usize;
        if len == 0 {
            return None;
        }
        let row = rest.get(..len)?;
        if !(len == 3 && row[0] & 0xffff == DECORATE && row[2] == NO_CONTRACTION) {
            out.extend_from_slice(row);
        }
        rest = &rest[len..];
    }
    (out.len() != words.len()).then_some(out)
}

// a compiler comparison changes the program only. GPU work and lifetime
// are bounded by the same isolated submission as the sampler probes.
pub(super) fn compare_programs(
    res: &mut Resources<'_>,
    passes: &mut Vec<Variant>,
    link: &Linker<'_>,
    original: &crate::vk::world::DrawProgram,
    d: &DirectDraw,
    colors: &[u32],
    samplers: &[(u32, VkSampler, SamplerDesc)],
) {
    let ctx = res.ctx;
    let bindings = || {
        samplers
            .iter()
            .map(|&(slot, handle, _)| (slot, handle))
            .collect()
    };
    let mut append = |name: &'static str, pipeline| {
        res.experiments.push(pipeline);
        if passes.is_empty() {
            passes.push(Variant {
                name: "baseline",
                pipeline: None,
                bindings: bindings(),
            });
        }
        passes.insert(
            passes.len() - 1,
            Variant {
                name,
                pipeline: Some(pipeline),
                bindings: bindings(),
            },
        );
    };
    for (name, enabled) in [
        ("strict_math", ctx.target.fast_shaders),
        ("fixed_interp", ctx.target.fragment_barycentric),
        ("manual_half", ctx.target.rounds_halves_toward_zero),
        ("pack_native", ctx.target.pack_half_not_rtz),
        ("native_log", !ctx.target.log2),
    ] {
        if !enabled {
            continue;
        }
        let mut target = ctx.target;
        match name {
            "strict_math" => target.fast_shaders = false,
            "fixed_interp" => target.fragment_barycentric = false,
            "manual_half" => target.rounds_halves_toward_zero = false,
            "pack_native" => target.pack_half_not_rtz = false,
            "native_log" => target.log2 = true,
            _ => continue,
        }
        let Ok(mut program) = ctx.translate_replay(
            true,
            &d.vertex,
            Some(&d.pixel),
            &d.layout,
            3,
            false,
            true,
            true,
            target,
        ) else {
            continue;
        };
        let (Some(old), Some(new)) = (&original.pixel, program.pixel.as_mut()) else {
            continue;
        };
        if program.written != original.written
            || program.per_sample != original.per_sample
            || relocate(&original.geometry, &mut program.geometry).is_none()
            || relocate(old, new).is_none()
            || (new.words == old.words && program.geometry.words == original.geometry.words)
        {
            continue;
        }
        let Ok(pipeline) = link.build(&program, colors, d.format, 1, 3, d.state.clone()) else {
            continue;
        };
        append(name, pipeline);
    }
    for (name, mesh) in [("fuse_mesh", true), ("fuse_pixel", false)] {
        let mut candidate = original.clone();
        let stage = if mesh {
            &mut candidate.geometry
        } else if let Some(ps) = candidate.pixel.as_mut() {
            ps
        } else {
            continue;
        };
        let Some(words) = permit_contraction(&stage.words) else {
            continue;
        };
        stage.words = words;
        // no more relocations are allowed after instruction removal.
        stage.literal_samplers.clear();
        if let Ok(pipeline) = link.build(&candidate, colors, d.format, 1, 3, d.state.clone()) {
            append(name, pipeline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contraction_probe_preserves_all_other_instructions_and_rejects_truncation() {
        let mut input = vec![0x07230203, 0, 0, 100, 0];
        input.extend([0x30047, 11, 42, 0x30047, 42, 0, 0x50081, 2, 4, 6, 42]);
        let output = permit_contraction(&input).unwrap();
        assert_eq!(&output[5..], &input[8..]);
        assert!(permit_contraction(&output).is_none());
        assert!(permit_contraction(&input[..10]).is_none());
        assert!(permit_contraction(&input[..12]).is_none());
        input.push(0);
        assert!(permit_contraction(&input).is_none());
    }

    #[test]
    fn recompiled_shader_uses_its_own_sampler_offsets_and_matching_descriptors() {
        use morfin_shader::spirv::{CompiledShader, LiteralSamplerSlot, ShaderStage};
        let old = CompiledShader {
            words: vec![0, 77],
            stage: ShaderStage::Pixel,
            entry_point: "main".to_owned(),
            workgroup_size: [1; 3],
            lds_dwords: 0,
            uses_raw_desc: false,
            uses_bvh64: false,
            uses_demote: false,
            wave64: false,
            harness_points: vec![],
            literal_samplers: vec![LiteralSamplerSlot {
                ssharp: [1, 2, 3, 4],
                compare: false,
                word_offset: 1,
            }],
        };
        let mut new = old.clone();
        new.literal_samplers[0].word_offset = 0;
        new.words = vec![0, 99];
        assert_eq!(relocate(&old, &mut new), Some(()));
        assert_eq!(new.words, [77, 99]);
        new.literal_samplers[0].compare = true;
        assert_eq!(relocate(&old, &mut new), None);
        new.literal_samplers[0].compare = false;
        new.literal_samplers[0].ssharp[1] = 82;
        assert_eq!(relocate(&old, &mut new), None);
        new.literal_samplers[0] = old.literal_samplers[0];
        new.literal_samplers[0].word_offset = 2;
        assert_eq!(relocate(&old, &mut new), None);
        new.literal_samplers.clear();
        assert_eq!(relocate(&old, &mut new), None);
    }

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
        let unscaled = Trial::UnscaledIsotropic(0.5).change(base);
        assert_eq!(unscaled.mip_lod_bias_bits, 0.5f32.to_bits());
        assert!(!unscaled.anisotropy_enable);
        assert_eq!(Trial::AnisoBias(0.25).change(unscaled), unscaled);
        assert_eq!(
            Trial::AnisoBias(0.25).change(base).mip_lod_bias_bits,
            (-0.25f32).to_bits()
        );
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
