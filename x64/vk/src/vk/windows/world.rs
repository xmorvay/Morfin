//! Windows side of PengVIn's title graphics translation. No shader bytes are
//! written to the Morfin installation. Keep linked programs in pipeline order.
use super::VkContext;
pub use linkage::InputElement;
use morfin_shader::HwStage;
use morfin_shader::spirv::{
    ShaderStage,
    rect_gs::{pixel_reads, rect_list_gs},
};
use morfin_shader::{
    CompiledShader, Container, FourCC, NativeProgram, ShaderOptions, linkage, native,
    native_programs, selected_native_part, spirv, translate_gfx10_to_spirv,
};

#[derive(Clone)]
pub struct DrawProgram {
    pub geometry: CompiledShader,
    pub pixel: Option<CompiledShader>,
    pub written: u8,
    pub per_sample: bool,
    pub(super) rectangle: Option<Vec<u32>>,
}

// Mesh material passes repeatedly translate the same linked shader pair.
// Store pristine SPIR-V only, never draw-specific descriptors, device addresses
// or patched sampler indices. The two feedback modes use different modules.
const CACHE_SLOTS: usize = 16;
struct CachedMesh<T> {
    mesh: Box<[u8]>,
    pixel: Box<[u8]>,
    feedback: bool,
    translated: T,
}
pub(super) struct MeshPrograms<T>(std::sync::Mutex<std::collections::VecDeque<CachedMesh<T>>>);
impl<T> Default for MeshPrograms<T> {
    fn default() -> Self {
        Self(Default::default())
    }
}
impl<T: Clone> MeshPrograms<T> {
    fn linked(
        &self,
        mesh: &[u8],
        pixel: &[u8],
        feedback: bool,
        build: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        if mesh.len().saturating_add(pixel.len()) > 512 * 1024 {
            return build();
        }
        let lookup = || self.0.lock().unwrap_or_else(|e| e.into_inner());
        let matches =
            |e: &CachedMesh<T>| e.feedback == feedback && &*e.mesh == mesh && &*e.pixel == pixel;
        {
            let mut cache = lookup();
            if let Some(i) = cache.iter().position(matches) {
                let entry = cache.remove(i).unwrap();
                let program = entry.translated.clone();
                cache.push_front(entry);
                return Ok(program);
            }
        }
        // Compile outside the lock. A concurrent miss can publish first.
        let program = build()?;
        let mut cache = lookup();
        if !cache.iter().any(matches) {
            if cache.len() == CACHE_SLOTS {
                cache.pop_back();
            }
            cache.push_front(CachedMesh {
                mesh: mesh.into(),
                pixel: pixel.into(),
                feedback,
                translated: program.clone(),
            });
        }
        Ok(program)
    }
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) fn program(container: &Container<'_>, wanted: HwStage) -> Result<NativeProgram, String> {
    let part = selected_native_part(container).ok_or("missing native graphics program")?;
    let programs = if part.fourcc == FourCC(*b"FSPX") {
        vec![native::fspx_program(part.data).map_err(error)?]
    } else {
        native_programs(part.data).map_err(error)?
    };
    programs
        .into_iter()
        .find(|p| p.stage == wanted)
        .ok_or_else(|| format!("missing {wanted:?} stage"))
}

#[path = "../../../../gpu/src/d3d12x/native/stage_ids.rs"]
mod stage_ids;

/// Native selectors see the linked pixel instructions, which can depend
/// on their mesh producer. Neither result implies target compatibility.
pub fn reference_pair(mesh: &[u8], pixel: &[u8]) -> Result<[Option<&'static str>; 2], String> {
    let c = Container::parse(mesh).map_err(error)?;
    let cs = Container::parse(pixel).map_err(error)?;
    let g = program(&c, HwStage::Ms)?;
    let ps = program(&cs, HwStage::Ps)?;
    let code = match linkage::mesh_pixel_link(&c, &g, &cs, &ps).map_err(error)? {
        Some(link) => link.pixel_code,
        None => ps.patched_code(),
    };
    Ok([
        stage_label(HwStage::Ms, &g.code),
        stage_label(HwStage::Ps, &code),
    ])
}

fn stage_label(stage: HwStage, code: &[u8]) -> Option<&'static str> {
    use sha2::{Digest, Sha256};
    use stage_ids::*;
    let (id, name) = match (stage, code.len()) {
        (HwStage::Ms, 5656) => (TRANSFORM_SKIN, "vehicle"),
        (HwStage::Ms, 6872) => (TRANSFORM_SKIN4, "vehicle_skin4_gfx103"),
        (HwStage::Ms, 5912) => (TRANSFORM_SKIN_NO_DEFORM, "vehicle_nodeform_gfx103"),
        (HwStage::Ps, 28_760) => (VEHICLE_LIVERY_OFF_PS, "vehicle_pixel"),
        (HwStage::Ps, 31_512) => (VEHICLE_LIVERY_OFF_NO_DEFORM_PS, "vehicle_nodeform_pixel"),
        (HwStage::Ms, 4376) => (
            DEFERRED_TEXTURED_ALPHA_CLIP_MS,
            "deferred_textured_alpha_clip_mesh",
        ),
        (HwStage::Ps, 4760) => (
            DEFERRED_TEXTURED_ALPHA_CLIP_PS,
            "deferred_textured_alpha_clip_pixel",
        ),
        (HwStage::Ms, 21_912) => (
            DEFERRED_TEXTURED_TERRAIN_NORMAL_TINT_MS,
            "deferred_textured_terrain_normal_tint_mesh",
        ),
        (HwStage::Ps, 2072) => (TERRAIN_MATERIAL_PS, "terrain_material"),
        (HwStage::Ms, 38_616) => (
            PROP_FOLIAGE_DEFERRED_MS,
            "prop_foliage_deferred_mesh_gfx103",
        ),
        (HwStage::Ps, 8664) if Sha256::digest(code)[..] == FOLIAGE_PS => return Some("foliage"),
        (HwStage::Ps, 8664) => (ANIMATED_FOLIAGE_PS, "animated_foliage"),

        _ => return None,
    };
    (Sha256::digest(code)[..] == id).then_some(name)
}

#[test]
fn reference_names_never_match_on_size_alone() {
    for (kind, n) in [
        (HwStage::Ms, 5656),
        (HwStage::Ps, 8664),
        (HwStage::Ps, 28_760),
    ] {
        assert_eq!(stage_label(kind, &vec![0; n]), None);
        assert!(reference_pair(&[], &[]).is_err());
    }
}

/// Report only shader ABI metadata, never title bytes or memory addresses.
pub fn requirements(bytes: &[u8], stage: &str) -> Result<String, String> {
    let wanted = match stage {
        "mesh" => HwStage::Ms,
        "vertex" => HwStage::Vs,
        "pixel" => HwStage::Ps,
        _ => return Err("unsupported stage".into()),
    };
    let c = Container::parse(bytes).map_err(error)?;
    let p = program(&c, wanted)?;
    let mut result = format!("{}:{}", stage, p.code.len());
    for r in p.used {
        result.push_str(&format!(
            "/{:?}.{:?}.{}.{}.{}.{}",
            r.root, r.kind, r.slot, r.lower_bound, r.user_data, r.dwords
        ));
    }
    Ok(result)
}

pub(super) fn title_options(p: &NativeProgram) -> ShaderOptions {
    let mut opts = ShaderOptions::from_native(p);
    // The last user SGPRs hold the descriptor heaps. Graphics stages
    // default to 16 words, but s16 is live on a 15+view+sampler layout.
    // The PS primitive mask must follow the full user range as well.
    if matches!(p.stage, HwStage::Ms | HwStage::Ps) {
        for r in &p.layout {
            if matches!(
                r.root,
                native::RootType::ResourceHeap | native::RootType::SamplerHeap
            ) && r.sgprs == 1
                && r.user_data < 32
            {
                opts.user_sgpr_count = opts.user_sgpr_count.max(r.user_data + 1);
            }
        }
    }
    // d3d12x/pipeline.rs::options_for_stage sets this separately from
    // the workgroup size. A console MS uses the merged NGG ABI, with
    // eight system SGPRs before user data and the group base in v5.
    if let native::StageIo::Ms(ms) = &p.io {
        opts.ngg_es_verts = ms.threads;
    }
    opts
}

impl VkContext {
    /// Build stage options from the console ABI and the actual Windows adapter.
    fn draw_options(&self, p: &NativeProgram) -> ShaderOptions {
        let mut opts = title_options(p);
        opts.target = self.target;
        opts.table_cbvs = spirv::HashedTableCbvs(spirv::table_cbv_resources(&p.used));
        opts
    }
    /// Mirrors container_stages and graphics_user_layout in PengVIn's D3D12.X path.
    /// Never substitute a generic shader for an unhandled geometry stage.
    pub fn translate_draw(
        &self,
        mesh: bool,
        geometry: &[u8],
        pixel: Option<&[u8]>,
        layout: &[InputElement],
        topology: u32,
        dual_source: bool,
    ) -> Result<DrawProgram, String> {
        self.translate_draw_profile(mesh, geometry, pixel, layout, topology, dual_source, false)
    }
    pub(super) fn translate_draw_profile(
        &self,
        mesh: bool,
        geometry: &[u8],
        pixel: Option<&[u8]>,
        layout: &[InputElement],
        topology: u32,
        dual_source: bool,
        float_srv_only: bool,
    ) -> Result<DrawProgram, String> {
        self.translate_replay(
            mesh,
            geometry,
            pixel,
            layout,
            topology,
            dual_source,
            float_srv_only,
            false,
            self.target,
        )
    }
    pub(super) fn translate_replay(
        &self,
        mesh: bool,
        geometry: &[u8],
        pixel: Option<&[u8]>,
        layout: &[InputElement],
        topology: u32,
        dual_source: bool,
        float_srv_only: bool,
        feedback: bool,
        target: morfin_shader::Target,
    ) -> Result<DrawProgram, String> {
        let build = || {
            self.compile_replay(
                mesh,
                geometry,
                pixel,
                layout,
                topology,
                dual_source,
                float_srv_only,
                feedback,
                target,
            )
        };
        // Only this one fixed mesh ABI is cacheable. Each device owns its own
        // target and cache. Experiments with a different target bypass it.
        if mesh
            && layout.is_empty()
            && topology == 3
            && !dual_source
            && float_srv_only
            && target == self.target
            && let Some(ps) = pixel
            && !ps.is_empty()
        {
            return self.mesh_programs.linked(geometry, ps, feedback, build);
        }
        build()
    }
    fn compile_replay(
        &self,
        mesh: bool,
        geometry: &[u8],
        pixel: Option<&[u8]>,
        layout: &[InputElement],
        topology: u32,
        dual_source: bool,
        float_srv_only: bool,
        feedback: bool,
        target: morfin_shader::Target,
    ) -> Result<DrawProgram, String> {
        let c = Container::parse(geometry).map_err(error)?;
        let g = program(&c, if mesh { HwStage::Ms } else { HwStage::Vs })?;
        let mut opts = self.draw_options(&g);
        opts.target = target;
        opts.float_srv_only = float_srv_only;
        opts.compact_feedback = feedback;
        let mut code = g.patched_code();
        if !mesh
            && !layout.is_empty()
            && let Some(fetch) = linkage::vertex_fetch_link(&c, &g, layout).map_err(error)?
        {
            code = fetch;
        }
        let mut written = 0;
        let mut per_sample = false;
        let pixel = if let Some(bytes) = pixel {
            let cs = Container::parse(bytes).map_err(error)?;
            let ps = program(&cs, HwStage::Ps)?;
            let mut popts = self.draw_options(&ps);
            popts.target = target;
            popts.float_srv_only = float_srv_only;
            popts.compact_feedback = feedback;
            popts.ps_dual_source = dual_source;
            per_sample = popts.ps_per_sample;
            written = if popts.ps_col_format == 0 && popts.ps_shader_mask == 0 {
                0xff
            } else {
                native::export_slots(popts.ps_col_format, popts.ps_shader_mask)
                    .into_iter()
                    .flatten()
                    .fold(0u8, |mask, slot| mask | (1 << slot))
            };
            let mut pcode = ps.patched_code();
            if mesh {
                if let Some(link) = linkage::mesh_pixel_link(&c, &g, &cs, &ps).map_err(error)? {
                    opts.ps_input_cntl = link.input_cntl.clone();
                    opts.ps_in_control = link.in_control;
                    opts.vs_out_config = link.vs_out_config;
                    popts.ps_input_cntl = link.input_cntl;
                    popts.ps_in_control = link.in_control;
                    pcode = link.pixel_code;
                }
            } else if let Some(cntl) =
                linkage::vertex_pixel_link(&c, &g, &cs, &ps).map_err(error)?
            {
                popts.ps_input_cntl = cntl;
            }
            if !(mesh && popts.user_sgpr_count == opts.user_sgpr_count && opts.user_sgpr_count < 32)
            {
                popts.user_sgpr_base = 32;
            }
            Some(translate_gfx10_to_spirv(&pcode, &popts).map_err(|e| format!("pixel: {e}"))?)
        } else {
            None
        };
        let geometry =
            translate_gfx10_to_spirv(&code, &opts).map_err(|e| format!("geometry: {e}"))?;
        let rectangle = if !mesh && topology == 19 {
            if !self.geometry_stage {
                return Err("missing geometryShader".into());
            }
            let reads = pixel
                .as_ref()
                .map(|p| pixel_reads(&p.words))
                .transpose()
                .map_err(error)?
                .unwrap_or_default();
            if reads.per_primitive || reads.per_vertex {
                return Err("unsupported rectangle interpolator".into());
            }
            Some(rect_list_gs(&geometry.words, &reads.copy).map_err(error)?)
        } else {
            None
        };
        if geometry.entry_point != "main" || pixel.as_ref().is_some_and(|p| p.entry_point != "main")
        {
            return Err("unexpected entry point".into());
        }
        Ok(DrawProgram {
            geometry,
            pixel,
            written,
            per_sample,
            rectangle,
        })
    }
}

impl DrawProgram {
    pub fn stages(&self) -> impl Iterator<Item = (ShaderStage, &[u32])> {
        std::iter::once((self.geometry.stage, self.geometry.words.as_slice()))
            .chain(
                self.rectangle
                    .as_deref()
                    .map(|words| (ShaderStage::Geometry, words)),
            )
            .chain(self.pixel.as_ref().map(|p| (p.stage, p.words.as_slice())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mesh_cache_is_bounded_and_never_reuses_patched_modules() {
        let cache = MeshPrograms::<Vec<u8>>::default();
        let mut first = cache.linked(&[0], &[1], false, || Ok(vec![7])).unwrap();
        first[0] = 88;
        assert_eq!(
            cache
                .linked(&[0], &[1], false, || panic!("cache miss"))
                .unwrap(),
            [7]
        );
        for (g, p, feedback) in [(0, 1, true), (0, 2, false), (1, 1, false)] {
            assert_eq!(
                cache.linked(&[g], &[p], feedback, || Ok(vec![9])).unwrap(),
                [9]
            );
        }
        assert!(
            cache
                .linked(&[2], &[3], true, || Err("translation".into()))
                .is_err()
        );
        assert_eq!(cache.0.lock().unwrap().len(), 4);
        for i in 0..=CACHE_SLOTS {
            cache
                .linked(&[i as u8], &[4], false, || Ok(vec![i as u8]))
                .unwrap();
        }
        assert_eq!(cache.0.lock().unwrap().len(), CACHE_SLOTS);
        assert_eq!(
            cache.linked(&[0], &[1], false, || Ok(vec![42])).unwrap(),
            [42]
        );
    }

    #[test]
    fn mesh_group_uses_console_ngg_registers() {
        let mut p = NativeProgram {
            stage: HwStage::Ms,
            wave64: true,
            vgprs: 32,
            float_mode: 0,
            layout: vec![],
            used: vec![],
            code: vec![],
            io: native::StageIo::Ms(native::MeshIo {
                outputs: vec![],
                clip_cntl: 0,
                threads: 128,
                max_vertices: 64,
                max_primitives: 96,
                topology: 2,
                lds_bytes: 1024,
            }),
        };
        let options = title_options(&p);
        assert_eq!(options.ngg_es_verts, 128);
        assert_eq!(options.workgroup_size, [128, 1, 1]);
        assert_eq!(
            (options.mesh_max_vertices, options.mesh_max_primitives),
            (64, 96)
        );
        assert_eq!(options.user_sgpr_count, 16);
        p.layout.push(native::RootParam {
            root: native::RootType::SamplerHeap,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 16,
            slot: 0,
        });
        assert_eq!(title_options(&p).user_sgpr_count, 17);
        p.stage = HwStage::Ps;
        p.io = native::StageIo::None;
        assert_eq!(title_options(&p).user_sgpr_count, 17);
        p.stage = HwStage::Vs;
        p.io = native::StageIo::None;
        assert_eq!(title_options(&p).ngg_es_verts, 0);
    }
}
