//! Windows side of PengVIn's title graphics translation. No shader bytes are
//! written to the Morfin installation. Keep linked programs in pipeline order.
use super::VkContext;
pub use linkage::InputElement;
use pengvin_shader::spirv::{
    ShaderStage,
    rect_gs::{pixel_reads, rect_list_gs},
};
use pengvin_shader::{
    CompiledShader, Container, FourCC, HwStage, NativeProgram, ShaderOptions, linkage, native,
    native_programs, selected_native_part, spirv, translate_gfx10_to_spirv,
};

pub struct DrawProgram {
    pub geometry: CompiledShader,
    pub pixel: Option<CompiledShader>,
    pub written: u8,
    pub per_sample: bool,
    rectangle: Option<Vec<u32>>,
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

impl VkContext {
    /// Build stage options from the console ABI and the actual Windows adapter.
    fn draw_options(&self, p: &NativeProgram) -> ShaderOptions {
        let mut opts = ShaderOptions::from_native(p);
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
        let c = Container::parse(geometry).map_err(error)?;
        let g = program(&c, if mesh { HwStage::Ms } else { HwStage::Vs })?;
        let mut opts = self.draw_options(&g);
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
