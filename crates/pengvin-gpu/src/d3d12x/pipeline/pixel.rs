use pengvin_shader::ShaderOptions;
use pengvin_shader::spirv::family::MeshPush;
use pengvin_shader::spirv::{MESH_OFFSET, PIXEL_OFFSETS, QUAD_HIDDEN};

use super::{
    CodeBlob, GraphicsVariant, HwStage, MadeStage, PipelineState, Planned, Rects, Shipped, Source,
    SpirvTranslateOptions, StageInput, Staged, Targets, VK_SHADER_STAGE_FRAGMENT_BIT,
    VK_SHADER_STAGE_MESH_BIT_EXT, backend, objects, stage_plan, staged_programs,
};
use crate::d3d12x::native;

pub(crate) use pengvin_shader::spirv::family::PixelLayout;

pub(crate) fn pixel_layout_key(layout: PixelLayout, wave64: bool) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(match layout {
        PixelLayout::Graphics => b"pengvin-pixel-graphics-v1".as_slice(),
        PixelLayout::File => b"pengvin-pixel-file-v1",
        PixelLayout::FileShared => b"pengvin-pixel-file-shared-v1",
    });
    if wave64 {
        hash.update(b"-wave64-plain-v1");
    }
    let (low, high) = layout.address();
    for word in [layout.ordinal(), low, high] {
        hash.update(&word.to_le_bytes());
    }
    *hash.finalize().as_bytes()
}

pub(crate) fn mesh_layout_key() -> [u8; 32] {
    *blake3::hash(b"pengvin-mesh-shared-56-57-58-v1").as_bytes()
}

#[derive(Clone, Copy)]
enum Layout {
    Pixel(PixelLayout),
    Mesh,
}

struct Requirements {
    at: usize,
    layout: Layout,
}

impl Requirements {
    fn of(staged: &Staged<'_>, planned: &Planned) -> Option<Self> {
        let Source::Title(at) = planned.source else {
            return None;
        };
        if staged.len() != 2
            || staged.iter().any(|(stage, _, opts)| {
                opts.stage != *stage
                    || opts.native_override.is_some()
                    || opts.mesh_rows
                    || opts.variants.is_some()
            })
        {
            return None;
        }
        if planned.input.stage == VK_SHADER_STAGE_MESH_BIT_EXT {
            return (staged.get(at)?.0 == HwStage::Ms && staged.get(at ^ 1)?.0 == HwStage::Ps)
                .then_some(Self {
                    at,
                    layout: Layout::Mesh,
                });
        }
        if planned.input.stage != VK_SHADER_STAGE_FRAGMENT_BIT {
            return None;
        }
        let (HwStage::Ps, _, ps) = staged.get(at)? else {
            return None;
        };
        let (producer, _, before) = staged.get(at ^ 1)?;
        if before.user_sgpr_base != 0
            || !matches!(producer, HwStage::Vs | HwStage::Ms)
            || before.pixel_offsets.is_some()
            || ps.mesh_offset.is_some()
        {
            return None;
        }
        let base = u32::from(ps.user_sgpr_base);
        let layout = PixelLayout::for_users(base, ps.user_sgprs)?;
        if layout == PixelLayout::FileShared {
            if *producer != HwStage::Ms || before.user_sgprs != ps.user_sgprs {
                return None;
            }
        } else if ps.pixel_offsets.is_some() || before.mesh_offset.is_some() {
            return None;
        }
        let (low, high) = layout.address();
        let ordinal = layout.ordinal();
        let free = |word| {
            word < 64
                && ![PIXEL_OFFSETS, MESH_OFFSET, QUAD_HIDDEN].contains(&word)
                && word >= u32::from(before.user_sgprs.max(3))
                && !(base..base + u32::from(ps.user_sgprs.max(3))).contains(&word)
        };
        (ordinal != low
            && ordinal != high
            && low != high
            && [ordinal, low, high].into_iter().all(free))
        .then_some(Self {
            at,
            layout: Layout::Pixel(layout),
        })
    }

    fn options(&self, staged: &Staged<'_>) -> Option<(ShaderOptions, ShaderOptions)> {
        let ordinary = |at: usize| {
            let (_, code, params) = &staged[at];
            let opts = backend::shader_options(code, params, false);
            (opts.target.nvidia_shapes
                && opts.probe.is_none()
                && opts.harness.is_none()
                && opts.card_check.is_none()
                && opts.card_range.is_none()
                && opts.rq_part_off.is_none()
                && !opts.long_sun_depth
                && !opts.separate_sun_depth
                && native::select(code, &opts).is_none()
                && !native::needs_low_gi_fix(code, &opts))
            .then_some(opts)
        };
        let partner = ordinary(self.at ^ 1)?;
        let current = ordinary(self.at)?;
        if matches!(self.layout, Layout::Mesh) && !MeshPush::supports(&current, &partner) {
            return None;
        }
        Some((current, partner))
    }
}

impl Shipped {
    pub(crate) fn pixel_member<R>(
        &self,
        vk: &backend::VkBackend,
        visit: impl FnOnce(StageInput, PixelLayout, &[u8], &ShaderOptions) -> R,
    ) -> Option<R> {
        self.pso.pixel_member(&self.targets, vk, visit)
    }

    pub(crate) fn mesh_member<R>(
        &self,
        vk: &backend::VkBackend,
        visit: impl FnOnce(StageInput, &[u8], &ShaderOptions) -> R,
    ) -> Option<R> {
        self.pso.mesh_member(&self.targets, vk, visit)
    }
}

impl PipelineState {
    pub(crate) fn pixel_member<R>(
        &self,
        targets: &Targets,
        vk: &backend::VkBackend,
        visit: impl FnOnce(StageInput, PixelLayout, &[u8], &ShaderOptions) -> R,
    ) -> Option<R> {
        self.graphic_member(
            targets,
            vk,
            VK_SHADER_STAGE_FRAGMENT_BIT,
            |input, layout, code, opts| {
                let Layout::Pixel(layout) = layout else {
                    return None;
                };
                Some(visit(input, layout, code, opts))
            },
        )
    }

    pub(crate) fn mesh_member<R>(
        &self,
        targets: &Targets,
        vk: &backend::VkBackend,
        visit: impl FnOnce(StageInput, &[u8], &ShaderOptions) -> R,
    ) -> Option<R> {
        if !self.mesh || !vk.mesh_families_supported() {
            return None;
        }
        self.graphic_member(
            targets,
            vk,
            VK_SHADER_STAGE_MESH_BIT_EXT,
            |input, _, code, opts| Some(visit(input, code, opts)),
        )
    }

    fn graphic_member<R>(
        &self,
        targets: &Targets,
        vk: &backend::VkBackend,
        stage: u32,
        visit: impl FnOnce(StageInput, Layout, &[u8], &ShaderOptions) -> Option<R>,
    ) -> Option<R> {
        if !backend::shader_target().nvidia_shapes {
            return None;
        }
        let t = self.graphics_template()?;
        let (staged, keys) = staged_programs(&t.programs, &t.state, targets);
        let plan = stage_plan(&staged, &keys, Rects::of(vk, targets), &|stage, wave64| {
            vk.shader_object_subgroups(stage, wave64)
        });
        let planned = plan.iter().find(|p| p.input.stage == stage)?;
        let req = Requirements::of(&staged, planned)?;
        let (opts, _) = req.options(&staged)?;
        visit(planned.input, req.layout, &staged[req.at].1, &opts)
    }
}

pub(super) fn prepared(vk: &backend::VkBackend, staged: &Staged<'_>, planned: &Planned) -> bool {
    Requirements::of(staged, planned).is_some_and(|req| {
        let ready = match req.layout {
            Layout::Pixel(layout) => vk.prepared_pixel_family(
                &planned.input,
                &pixel_layout_key(layout, staged[req.at].2.wave64),
            ),
            Layout::Mesh => vk.prepared_mesh_family(&planned.input),
        };
        ready && req.options(staged).is_some()
    })
}

pub(super) type Material = (PixelLayout, u32, u64);

pub(super) fn draw(
    vk: &backend::VkBackend,
    programs: &[(HwStage, CodeBlob, SpirvTranslateOptions)],
    staged: &Staged<'_>,
    planned: &Planned,
    variant: &mut GraphicsVariant,
) -> Option<MadeStage> {
    let req = Requirements::of(staged, planned)?;
    let started = std::time::Instant::now();
    let input = &planned.input;
    let layout = match req.layout {
        Layout::Pixel(layout) => pixel_layout_key(layout, staged[req.at].2.wave64),
        Layout::Mesh => mesh_layout_key(),
    };
    if !vk.may_use_graphics_family(input, &layout) {
        return None;
    }
    let program = programs[req.at].1.program_id();
    let stage = |object, made| MadeStage {
        object,
        made,
        took: started.elapsed(),
        program,
    };
    let key = input.key();
    if (objects::Registry::global().has_stage(&key) || vk.object_is_stored(&key))
        && let Some((object, made)) = objects::family_stage(vk, input, || vk.stored_object(&key))
    {
        objects::warm::asked(input, &object);
        return Some(stage(object, made));
    }
    let member = vk.graphics_family_member(input, &layout)?;
    let (current, partner) = req.options(staged)?;
    let bound = vk.use_graphics_family(member)?;
    match req.layout {
        Layout::Pixel(layout) => variant.pixel = Some((layout, bound.ordinal, bound.address)),
        Layout::Mesh => {
            variant.mesh = Some(MeshPush::new(
                bound.address,
                bound.ordinal,
                bound.count,
                &current,
                &partner,
            )?);
        }
    }
    Some(stage(bound.object, bound.made))
}
