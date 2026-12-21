use crate::gfx10::{BVH_A16_HALVES, Instruction, Operand};

use super::{HostGfx, RayNodes, SpirvError};
use super::lower::LoweringCtx;
use super::ops::*;

impl<'a> LoweringCtx<'a> {
    fn in_the_quad(
        &mut self,
        wanted: bool,
        dst: u8,
        ty: u32,
        sample: impl FnOnce(&mut Self) -> u32,
    ) -> u32 {
        let divergent = self.cfg.modifies_exec && !self.exec_all;
        if !wanted || !divergent || !self.quads || self.entry_quads || self.harness.is_some() {
            return sample(self);
        }
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let lo = self.read_sgpr(126);
        let mask = if self.wave64
            && self.opts.stage == super::ShaderStage::Pixel
            && matches!(self.opts.target.gfx, HostGfx::Gfx10_3 | HostGfx::Gfx12)
            && self.opts.probe.is_none()
            && self.opts.card_check.is_none()
            && self.opts.card_range.is_none()
            && self.opts.target.native_lanes()
        {
            let hi = self.read_sgpr(127);
            self.pack_u64(lo, hi)
        } else if self.wave64 {
            let lo = self.b.emit_res(OP_U_CONVERT, u64_ty, &[lo]);
            let hi = self.read_sgpr(127);
            let hi = self.b.emit_res(OP_U_CONVERT, u64_ty, &[hi]);
            let c32 = self.b.const_u64(32);
            let hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[hi, c32]);
            self.b.emit_res(OP_BITWISE_OR, u64_ty, &[lo, hi])
        } else {
            self.b.emit_res(OP_U_CONVERT, u64_ty, &[lo])
        };
        let lane = self.subgroup_local_id();
        let first = self.b.const_u32(!3);
        let first = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, first]);
        let quad = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[mask, first]);
        let four = self.b.const_u64(15);
        let quad = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[quad, four]);
        let none = self.b.const_u64(0);
        let any = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[quad, none]);
        let head = self.b.current_label();
        let then_lbl = self.b.alloc_id();
        let merge_lbl = self.b.alloc_id();
        self.b.selection_merge(merge_lbl);
        self.b.branch_cond(any, then_lbl, merge_lbl);
        self.b.label(then_lbl);
        let sampled = sample(self);
        let tail = self.b.current_label();
        self.b.branch(merge_lbl);
        self.b.label(merge_lbl);
        let skipped = if self.native_lane_predicates
            && self.opts.stage == super::ShaderStage::Pixel
            && (dst..=dst.saturating_add(3)).all(|r| !self.vgpr_is_unmasked(r) && !self.is_shared_vgpr(r))
        {
            self.b.undef(ty)
        } else {
            self.b.const_null(ty)
        };
        self.b.phi(ty, &[(sampled, tail), (skipped, head)])
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_image(
        &mut self,
        inst: &Instruction,
        name: &str,
        data: Operand,
        addr: &[Operand],
        rsrc: Operand,
        sampler: Option<Operand>,
        dmask: u8,
        dim: u8,
        _unorm: bool,
        r128: bool,
        a16: bool,
        d16: bool,
        _tfe: bool,
        _lwe: bool,
    ) -> Result<(), SpirvError> {
        if name == "image_bvh64_intersect_ray" || name == "image_bvh_intersect_ray" {
            return self.lower_bvh_intersect(inst, name, data, addr, rsrc, a16);
        }

        if self.opts.target.descriptors == super::Descriptors::Indexed {
            return self.lower_image_indexed(
                inst, name, data, addr, rsrc, sampler, dmask, dim, r128, a16, d16,
            );
        }

        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let f32_ty = self.b.ty_f32();
        let vec4_ty = self.b.ty_vec4_f32();
        let ivec4_ty = self.b.ty_ivec4();
        let uvec4_ty = self.b.ty_uvec4();
        let zero_u = self.b.const_u32(0);
        let zero_i = self.b.const_i32(0);
        let zero_f = self.b.const_f32(0.0);

        let addr_regs = flatten_addr_vgprs(addr);
        let mut addr_words: Vec<u32> = Vec::with_capacity(addr_regs.len());
        for &r in &addr_regs {
            addr_words.push(self.read_vgpr(r));
        }

        let (t_words, rsrc_is_vgpr) = self.read_desc_words(&rsrc, if r128 { 4 } else { 8 });
        let mut t8 = [zero_u; 8];
        for (i, &w) in t_words.iter().take(8).enumerate() {
            t8[i] = w;
        }
        let host8 = match rsrc {
            Operand::Scalar { code, .. } if self.tsharps.direct.contains(&inst.offset) => {
                for word in super::tsharp::MOVED {
                    t8[usize::from(word)] = self.kept_word(code + word);
                }
                t8
            }
            _ if self.tsharps.native.contains(&inst.offset) => t8,
            _ => self.title_tsharp_to_host(t8),
        };
        // A computed heap slot may hold no image; hand the sampler a null T# then.
        let host8 = if self.checked_images.contains(&inst.offset) {
            let (shift, eight, bool_ty) = (self.b.const_u32(28), self.b.const_u32(8), self.b.ty_bool());
            let top = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[host8[3], shift]);
            let is_image = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[top, eight]);
            host8.map(|w| self.b.select(u32_ty, is_image, w, zero_u))
        } else {
            host8
        };

        let (s_words, samp_is_vgpr) = match sampler {
            Some(s_op) => self.read_desc_words(&s_op, 4),
            None => (vec![zero_u; 4], false),
        };
        let mut s4 = [zero_u; 4];
        for (i, &w) in s_words.iter().take(4).enumerate() {
            s4[i] = w;
        }
        if self.literal_samplers.contains(&inst.offset) {
            s4 = self.gfx10_ssharp_to_host(s4);
        }
        let non_uniform = rsrc_is_vgpr || samp_is_vgpr;

        let raw_dim = gfx10_dim_to_raw_desc(dim);
        let (coord_cnt, grad_cnt) = gfx10_dim_coord_grad_counts(dim);

        let Operand::Vector { reg: data_reg, .. } = data else {
            return Ok(());
        };

        if name.starts_with("image_sample") || name.starts_with("image_gather4") {
            let is_gather = name.starts_with("image_gather4");
            let suffix = name
                .strip_prefix("image_sample")
                .or_else(|| name.strip_prefix("image_gather4"))
                .unwrap_or("");
            let tokens: Vec<&str> = suffix.split('_').filter(|t| !t.is_empty()).collect();
            let has_offset = tokens.contains(&"o");
            let has_bias = tokens.contains(&"b");
            let is_shadow = tokens.contains(&"c");
            let has_grad = tokens.contains(&"d") || tokens.contains(&"cd");
            let has_lod = tokens.contains(&"l");
            let is_lz = tokens.contains(&"lz");
            let has_clamp = tokens.contains(&"cl");

            // Unpack GFX10 MIMG address sequence:
            // [offset] [bias] [z_compare] [ddx, ddy] [coords] [lod] [clamp]
            let mut cursor = AddrCursor::new(&addr_words);
            let offset_packed = if has_offset {
                cursor.next_u32(zero_u)
            } else {
                zero_u
            };
            let bias_f = if has_bias {
                let u = cursor.next_u32(zero_u);
                self.b.bitcast(f32_ty, u)
            } else {
                zero_f
            };
            let dref_f = if is_shadow {
                let u = cursor.next_u32(zero_u);
                self.b.bitcast(f32_ty, u)
            } else {
                zero_f
            };
            let mut ddx_arr = [zero_f; 4];
            let mut ddy_arr = [zero_f; 4];
            if has_grad {
                // `_g16` packs the derivatives as halves even without a16.
                if a16 || tokens.contains(&"g16") {
                    let g_x = self.unpack_a16_floats(&mut cursor, grad_cnt);
                    let g_y = self.unpack_a16_floats(&mut cursor, grad_cnt);
                    ddx_arr[..grad_cnt].copy_from_slice(&g_x[..grad_cnt]);
                    ddy_arr[..grad_cnt].copy_from_slice(&g_y[..grad_cnt]);
                } else {
                    for d in &mut ddx_arr[..grad_cnt] {
                        let u = cursor.next_u32(zero_u);
                        *d = self.b.bitcast(f32_ty, u);
                    }
                    for d in &mut ddy_arr[..grad_cnt] {
                        let u = cursor.next_u32(zero_u);
                        *d = self.b.bitcast(f32_ty, u);
                    }
                }
            }
            let mut coord_arr = [zero_f; 4];
            if a16 {
                let cs = self.unpack_a16_floats(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&cs[..coord_cnt]);
            } else {
                for coord in &mut coord_arr[..coord_cnt] {
                    let u = cursor.next_u32(zero_u);
                    *coord = self.b.bitcast(f32_ty, u);
                }
            }
            let lod_f = if has_lod {
                if a16 {
                    self.unpack_a16_floats(&mut cursor, 1)[0]
                } else {
                    let u = cursor.next_u32(zero_u);
                    self.b.bitcast(f32_ty, u)
                }
            } else {
                zero_f
            };
            let min_lod_f = if has_clamp {
                if a16 {
                    self.unpack_a16_floats(&mut cursor, 1)[0]
                } else {
                    let u = cursor.next_u32(zero_u);
                    self.b.bitcast(f32_ty, u)
                }
            } else {
                zero_f
            };

            let offset_native = !has_offset || self.opts.target.gfx.gfx10();
            let fold_offset = is_gather
                && has_lod
                && !offset_native
                && matches!(raw_dim, RAW_DESC_DIM_1D | RAW_DESC_DIM_2D | RAW_DESC_DIM_1D_ARRAY | RAW_DESC_DIM_2D_ARRAY);
            if fold_offset && !self.opts.strip_custom_ext_for_validation {
                self.fold_gather_offset(&host8, raw_dim, non_uniform, lod_f, offset_packed, &mut coord_arr);
            }

            let op_kind = if is_gather {
                RAW_DESC_SAMPLE_GATHER4
            } else if has_grad {
                RAW_DESC_SAMPLE_GRAD
            } else if has_bias {
                RAW_DESC_SAMPLE_BIAS
            } else if has_lod || is_lz {
                RAW_DESC_SAMPLE_LOD
            } else {
                RAW_DESC_SAMPLE_NORMAL
            };
            let gather_comp: u32 = if is_gather {
                if dmask & 1 != 0 {
                    0
                } else if dmask & 2 != 0 {
                    1
                } else if dmask & 4 != 0 {
                    2
                } else {
                    3
                }
            } else {
                0
            };

            let mut flags = raw_dim | (op_kind << 4) | (gather_comp << 12) | (RAW_DESC_RET_F32 << 14);
            if is_shadow {
                flags |= RAW_DESC_FLAG_SHADOW;
            }
            if has_offset && !fold_offset {
                flags |= RAW_DESC_FLAG_OFFSET;
            }
            if has_clamp {
                flags |= RAW_DESC_FLAG_MIN_LOD;
            }
            if non_uniform {
                flags |= RAW_DESC_FLAG_NON_UNIFORM;
            }
            if is_gather && has_lod && (offset_native || fold_offset) {
                flags |= RAW_DESC_FLAG_GATHER_LOD;
            }
            if is_gather && has_bias && offset_native {
                flags |= RAW_DESC_FLAG_GATHER_BIAS;
            }

            let aux_x = if has_bias { bias_f } else { lod_f };
            let coords_v = self.b.composite_construct(vec4_ty, &coord_arr);
            let aux_v = self
                .b
                .composite_construct(vec4_ty, &[aux_x, zero_f, dref_f, min_lod_f]);
            let ddx_v = self.b.composite_construct(vec4_ty, &ddx_arr);
            let ddy_v = self.b.composite_construct(vec4_ty, &ddy_arr);
            let s_sharp = self.b.composite_construct(uvec4_ty, &s4);

            let implicit = !has_grad && !has_lod && !is_lz && !non_uniform;
            let halves = d16;
            if halves {
                flags |= RAW_DESC_FLAG_D16;
            }
            let res_ty = if halves { self.b.ty_uvec2() } else { vec4_ty };
            let res_v4 = self.in_the_quad(implicit, data_reg, res_ty, |ctx| {
                if ctx.opts.strip_custom_ext_for_validation {
                    return ctx.b.const_null(res_ty);
                }
                ctx.uses_raw_desc = true;
                let uvec8_ty = ctx.b.ty_uvec8();
                let t_sharp = ctx.b.composite_construct(uvec8_ty, &host8);
                let flags_c = ctx.b.const_u32(flags);
                let ext = ctx.b.radv_raw_desc_ext();
                let args = [flags_c, t_sharp, s_sharp, coords_v, aux_v, ddx_v, ddy_v, offset_packed];
                if ctx.opts.separate_sun_depth
                    && ctx.opts.stage == super::ShaderStage::Compute
                    && ctx.opts.harness.is_none()
                    && ctx.opts.variants.is_none()
                    && raw_dim == RAW_DESC_DIM_2D
                    && !d16
                    && matches!(name, "image_sample_lz" | "image_sample_c_lz")
                    && let Some(center) = super::c2::atlas_center(&ctx.plan.program, inst.offset, rsrc)
                {
                    let xy = [ctx.read_vgpr(center), ctx.read_vgpr(center + 1)];
                    return super::c2::sample(&mut ctx.b, ext, args, coord_arr, xy);
                }
                ctx.b.ext_inst(res_ty, ext, RADV_RAW_DESC_SAMPLE, &args)
            });

            if halves {
                self.write_image_halves(data_reg, res_v4, if is_gather { 0xf } else { dmask });
            } else {
                self.write_image_result_vec4(data_reg, res_v4, dmask, d16, is_gather);
            }
        } else if name == "image_get_resinfo" || name == "image_get_lod" {
            let is_lod = name == "image_get_lod";
            let op_kind = if is_lod {
                RAW_DESC_QUERY_GET_LOD
            } else {
                RAW_DESC_QUERY_RESINFO
            };
            let ret_ty_flag = if is_lod {
                RAW_DESC_RET_F32
            } else {
                RAW_DESC_RET_U32
            };
            let mut flags = raw_dim | (op_kind << 4) | (ret_ty_flag << 14);
            if non_uniform {
                flags |= RAW_DESC_FLAG_NON_UNIFORM;
            }
            let mut coord_arr = [zero_f; 4];
            if is_lod && a16 {
                let mut cursor = AddrCursor::new(&addr_words);
                let coords = self.unpack_a16_floats(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&coords);
            } else {
                for (i, &w) in addr_words.iter().take(4).enumerate() {
                    coord_arr[i] = self.b.bitcast(f32_ty, w);
                }
            }
            let coords_v = self.b.composite_construct(vec4_ty, &coord_arr);
            let s_sharp = self.b.composite_construct(uvec4_ty, &s4);
            let ret_spirv_ty = if is_lod { vec4_ty } else { uvec4_ty };

            let res_v4 = self.in_the_quad(is_lod && !non_uniform, data_reg, ret_spirv_ty, |ctx| {
                if ctx.opts.strip_custom_ext_for_validation {
                    return ctx.b.const_null(ret_spirv_ty);
                }
                ctx.uses_raw_desc = true;
                let uvec8_ty = ctx.b.ty_uvec8();
                let t_sharp = ctx.b.composite_construct(uvec8_ty, &host8);
                let flags_c = ctx.b.const_u32(flags);
                let ext = ctx.b.radv_raw_desc_ext();
                ctx.b.ext_inst(ret_spirv_ty, ext, RADV_RAW_DESC_QUERY, &[flags_c, t_sharp, s_sharp, coords_v])
            });

            if is_lod {
                self.write_image_result_vec4(data_reg, res_v4, dmask, d16, false);
            } else {
                let mut reg_i = 0u8;
                for c in 0..4u32 {
                    if (dmask >> c) & 1 != 0 {
                        let u = self.b.composite_extract(u32_ty, res_v4, c);
                        self.write_vgpr(data_reg.saturating_add(reg_i), u);
                        reg_i += 1;
                    }
                }
            }
        } else if name.starts_with("image_load") {
            let has_mip = name.contains("_mip");
            let is_ms = dim == 6 || dim == 7;
            let mut cursor = AddrCursor::new(&addr_words);
            let mut coord_arr = [zero_i; 4];
            if a16 {
                let cs = self.unpack_a16_ints(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&cs[..coord_cnt]);
            } else {
                for coord in &mut coord_arr[..coord_cnt] {
                    let u = cursor.next_u32(zero_u);
                    *coord = self.b.bitcast(i32_ty, u);
                }
            }
            let lod_or_sample = if has_mip {
                if a16 {
                    self.unpack_a16_ints(&mut cursor, 1)[0]
                } else {
                    let u = cursor.next_u32(zero_u);
                    self.b.bitcast(i32_ty, u)
                }
            } else if is_ms {
                coord_arr[coord_cnt.saturating_sub(1)]
            } else {
                zero_i
            };

            let op_kind = if is_ms {
                RAW_DESC_FETCH_TXF_MS
            } else {
                RAW_DESC_FETCH_TXF
            };
            let mut flags = raw_dim | (op_kind << 4) | (RAW_DESC_RET_F32 << 14);
            if non_uniform {
                flags |= RAW_DESC_FLAG_NON_UNIFORM;
            }
            if self.coherent {
                flags |= RAW_DESC_FLAG_COHERENT;
            }
            if d16 {
                flags |= RAW_DESC_FLAG_D16;
            }
            let res_ty = if d16 { self.b.ty_uvec2() } else { vec4_ty };
            let coords_v = self.b.composite_construct(ivec4_ty, &coord_arr);

            let res_v4 = if self.opts.strip_custom_ext_for_validation {
                self.b.const_null(res_ty)
            } else {
                self.uses_raw_desc = true;
                let uvec8_ty = self.b.ty_uvec8();
                let t_sharp = self.b.composite_construct(uvec8_ty, &host8);
                let flags_c = self.b.const_u32(flags);
                let ext = self.b.radv_raw_desc_ext();
                if (has_mip || is_ms) && !self.coherent {
                    self.b.ext_inst(
                        res_ty,
                        ext,
                        RADV_RAW_DESC_FETCH,
                        &[flags_c, t_sharp, coords_v, lod_or_sample, zero_u],
                    )
                } else {
                    self.b.ext_inst(
                        res_ty,
                        ext,
                        RADV_RAW_DESC_UAV_LOAD,
                        &[flags_c, t_sharp, coords_v, lod_or_sample],
                    )
                }
            };

            if d16 {
                self.write_image_halves(data_reg, res_v4, dmask);
            } else {
                self.write_image_result(data_reg, res_v4, dmask, false, false);
            }
        } else if name.starts_with("image_store") {
            let has_mip = name.contains("_mip");
            let mut cursor = AddrCursor::new(&addr_words);
            let mut coord_arr = [zero_i; 4];
            if a16 {
                let cs = self.unpack_a16_ints(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&cs[..coord_cnt]);
            } else {
                for coord in &mut coord_arr[..coord_cnt] {
                    let u = cursor.next_u32(zero_u);
                    *coord = self.b.bitcast(i32_ty, u);
                }
            }
            let lod_or_sample = if has_mip {
                if a16 {
                    self.unpack_a16_ints(&mut cursor, 1)[0]
                } else {
                    let u = cursor.next_u32(zero_u);
                    self.b.bitcast(i32_ty, u)
                }
            } else if dim == 6 || dim == 7 {
                coord_arr[coord_cnt.saturating_sub(1)]
            } else {
                zero_i
            };

            let data_v4 = if d16 { self.read_image_store_halves(data_reg, dmask) } else { self.read_image_store_vec4(data_reg, dmask) };
            let coords_v = self.b.composite_construct(ivec4_ty, &coord_arr);

            let mut flags = raw_dim | (RAW_DESC_RET_F32 << 14);
            if d16 {
                flags |= RAW_DESC_FLAG_D16;
            }
            if non_uniform {
                flags |= RAW_DESC_FLAG_NON_UNIFORM;
            }
            if self.coherent {
                flags |= RAW_DESC_FLAG_COHERENT;
            }

            if !self.opts.strip_custom_ext_for_validation {
                self.uses_raw_desc = true;
                let uvec8_ty = self.b.ty_uvec8();
                let void_ty = self.b.ty_void();
                let t_sharp = self.b.composite_construct(uvec8_ty, &host8);
                let flags_c = self.b.const_u32(flags);
                let ext = self.b.radv_raw_desc_ext();
                self.emit_guarded(|ctx| {
                    let _ = ctx.b.ext_inst(
                        void_ty,
                        ext,
                        RADV_RAW_DESC_UAV_STORE,
                        &[flags_c, t_sharp, coords_v, lod_or_sample, data_v4],
                    );
                });
            }
        } else if name.starts_with("image_atomic_") {
            let Some(op_kind) = image_atomic_op_kind(name) else {
                return Err(SpirvError::UnsupportedOpcode {
                    offset: inst.offset,
                    opcode: name.to_string(),
                });
            };
            let mut cursor = AddrCursor::new(&addr_words);
            let mut coord_arr = [zero_i; 4];
            if a16 {
                let cs = self.unpack_a16_ints(&mut cursor, coord_cnt);
                coord_arr[..coord_cnt].copy_from_slice(&cs[..coord_cnt]);
            } else {
                for coord in &mut coord_arr[..coord_cnt] {
                    let u = cursor.next_u32(zero_u);
                    *coord = self.b.bitcast(i32_ty, u);
                }
            }
            let sample = if dim == 6 || dim == 7 {
                coord_arr[coord_cnt.saturating_sub(1)]
            } else {
                zero_i
            };
            let coords_v = self.b.composite_construct(ivec4_ty, &coord_arr);

            let is_cmpswap = op_kind == RAW_DESC_ATOMIC_CMPSWAP;
            let wide = dmask == if is_cmpswap { 0xf } else { 0x3 };
            let words = if wide { 2 } else { 1 };
            let value_ty = if wide { self.b.ty_u64() } else { u32_ty };
            let zero_v = if wide { self.b.const_u64(0) } else { zero_u };
            let value = |ctx: &mut Self, at: u8| {
                let lo = ctx.read_vgpr(data_reg.saturating_add(at));
                if wide {
                    let hi = ctx.read_vgpr(data_reg.saturating_add(at + 1));
                    ctx.pack_u64(lo, hi)
                } else {
                    lo
                }
            };
            // In GFX10 image_atomic_cmpswap: vdata[0]=src(swap), vdata[1]=cmp.
            // In RADV.raw_desc case 6 (nir_bindless_image_atomic_swap): data0=cmp, data1=swap.
            let (data0, data1) = if is_cmpswap {
                (value(self, words), value(self, 0))
            } else {
                (value(self, 0), zero_v)
            };
            let mut flags = raw_dim | (op_kind << 4) | (RAW_DESC_RET_U32 << 14);
            if non_uniform {
                flags |= RAW_DESC_FLAG_NON_UNIFORM;
            }

            let res_var = self.b.temp_var(value_ty, zero_v);
            if !self.opts.strip_custom_ext_for_validation {
                self.uses_raw_desc = true;
                let uvec8_ty = self.b.ty_uvec8();
                let t_sharp = self.b.composite_construct(uvec8_ty, &host8);
                let flags_c = self.b.const_u32(flags);
                let ext = self.b.radv_raw_desc_ext();
                self.emit_guarded(|ctx| {
                    let r = ctx.b.ext_inst(
                        value_ty,
                        ext,
                        RADV_RAW_DESC_UAV_ATOMIC,
                        &[flags_c, t_sharp, coords_v, sample, data0, data1],
                    );
                    ctx.b.store(res_var, r);
                });
            }
            let glc = (inst.words.first().copied().unwrap_or(0) >> 13) & 1 != 0;
            if glc {
                let r = self.b.load(value_ty, res_var);
                if wide {
                    let (lo, hi) = self.unpack_u64(r);
                    self.write_vgpr(data_reg, lo);
                    self.write_vgpr(data_reg.saturating_add(1), hi);
                } else {
                    self.write_vgpr(data_reg, r);
                }
            }
        } else {
            return Err(SpirvError::UnsupportedOpcode {
                offset: inst.offset,
                opcode: name.to_string(),
            });
        }

        Ok(())
    }

    fn lower_bvh_intersect(
        &mut self,
        inst: &Instruction,
        name: &str,
        data: Operand,
        addr: &[Operand],
        rsrc: Operand,
        a16: bool,
    ) -> Result<(), SpirvError> {
        if self.opts.target.ray_nodes == super::RayNodes::Structures {
            return Err(SpirvError::Lowering(format!(
                "unlifted {name} at {:#x}: RayNodes::Structures cannot emit RADV.bvh64",
                inst.offset
            )));
        }
        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let f32_ty = self.b.ty_f32();
        let vec3_ty = self.b.ty_vec3_f32();
        let uvec4_ty = self.b.ty_uvec4();
        let zero_u = self.b.const_u32(0);

        let (d_words, _) = self.read_desc_words(&rsrc, 4);
        let word = |k: usize| d_words.get(k).copied().unwrap_or(zero_u);
        let (mut w1, mut w3) = (word(1), word(3));
        if self.opts.target.gfx.gfx10() {
            let mask = self.b.const_u32(!(1 << 27));
            w3 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, mask]);
        } else if self.opts.target.gfx == HostGfx::Gfx12 {
            let gfx12_word1 = self.b.const_u32(0xFF80_00FF);
            let gfx12_word3 = self.b.const_u32(0xF100_03FF);
            w1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w1, gfx12_word1]);
            w3 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w3, gfx12_word3]);
        }
        let desc = self
            .b
            .composite_construct(uvec4_ty, &[word(0), w1, word(2), w3]);

        let addr_regs = flatten_addr_vgprs(addr);
        let mut addr_words: Vec<u32> = Vec::with_capacity(addr_regs.len());
        for &r in &addr_regs {
            addr_words.push(self.read_vgpr(r));
        }
        let mut cursor = AddrCursor::new(&addr_words);

        let node_u64 = if name == "image_bvh64_intersect_ray" {
            let lo = cursor.next_u32(zero_u);
            let hi = cursor.next_u32(zero_u);
            self.pack_u64(lo, hi)
        } else {
            let lo = cursor.next_u32(zero_u);
            self.b.emit_res(OP_U_CONVERT, u64_ty, &[lo])
        };

        let tmax_u = cursor.next_u32(zero_u);
        let tmax_f = self.b.bitcast(f32_ty, tmax_u);

        let ox = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
        let oy = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
        let oz = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
        let origin = self.b.composite_construct(vec3_ty, &[ox, oy, oz]);

        let (dir, inv_dir) = if a16 {
            let vec2_ty = self.b.ty_vec2_f32();
            let pairs: Vec<u32> = (0..3)
                .map(|_| {
                    let word = cursor.next_u32(zero_u);
                    self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[word])
                })
                .collect();
            let h: Vec<u32> = BVH_A16_HALVES
                .iter()
                .map(|&(word, at)| self.b.composite_extract(f32_ty, pairs[word], at / 16))
                .collect();
            (
                self.b.composite_construct(vec3_ty, &[h[0], h[1], h[2]]),
                self.b.composite_construct(vec3_ty, &[h[3], h[4], h[5]]),
            )
        } else {
            let dx = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
            let dy = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
            let dz = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
            let ix = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
            let iy = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
            let iz = self.b.bitcast(f32_ty, cursor.next_u32(zero_u));
            (
                self.b.composite_construct(vec3_ty, &[dx, dy, dz]),
                self.b.composite_construct(vec3_ty, &[ix, iy, iz]),
            )
        };

        let res_v4 = if self.opts.target.ray_nodes == RayNodes::Lowered {
            self.lowered_intersect([word(0), word(1), word(2), word(3)], node_u64, tmax_f, origin, dir, inv_dir)
        } else if self.opts.strip_custom_ext_for_validation {
            self.b.const_null(uvec4_ty)
        } else {
            self.uses_bvh64 = true;
            let ext = self.b.radv_bvh64_ext();
            self.b.ext_inst(
                uvec4_ty,
                ext,
                RADV_BVH64_INTERSECT_RAY,
                &[desc, node_u64, tmax_f, origin, dir, inv_dir],
            )
        };

        if let Operand::Vector { reg: dst_reg, .. } = data {
            for k in 0..4u32 {
                let w = self.b.composite_extract(u32_ty, res_v4, k);
                self.write_vgpr(dst_reg.saturating_add(k as u8), w);
            }
        }
        Ok(())
    }

    fn kept_word_var(&mut self, code: u8) -> u32 {
        let at = usize::from(code & 0x7f);
        if let Some(var) = self.card_words[at] {
            return var;
        }
        let ty = self.b.ty_u32();
        let zero = self.b.const_u32(0);
        let var = self.b.local_var_init(ty, zero);
        self.card_words[at] = Some(var);
        var
    }

    pub(super) fn kept_word(&mut self, code: u8) -> u32 {
        let ty = self.b.ty_u32();
        let var = self.kept_word_var(code);
        self.b.load(ty, var)
    }

    /// The words of a scalar load as the console would have loaded them. A slot holds its T# in the card's layout, so
    /// a load of one keeps the card's moved words beside registers that get the console's. The load may as well be of
    /// a V#, which has one layout and stays as it is.
    pub(super) fn loaded_tsharps(&mut self, offset: usize, dst: u8, words: &mut [u32]) {
        let Some(starts) = self.tsharps.loads.get(&offset).cloned() else {
            return;
        };
        for start in starts {
            let first = usize::from(start);
            let card = [words[first + 1], words[first + 3]];
            for (word, value) in super::tsharp::MOVED.into_iter().zip(card) {
                let var = self.kept_word_var(dst + start + word);
                self.b.store(var, value);
            }
            let console = self.console_fields(card);
            words[first + 1] = console[0];
            words[first + 3] = console[1];
        }
    }

    /// A scalar move of `dwords` registers takes the card's words along.
    pub(super) fn move_card_words(&mut self, offset: usize, dst: u8, src: u8) {
        let Some(moved) = self.tsharps.moves.get(&offset).cloned() else { return };
        let values: smallvec::SmallVec<[u32; 2]> = moved.iter().map(|&to| self.kept_word(src + (to - dst))).collect();
        for (to, value) in moved.into_iter().zip(values) {
            let var = self.kept_word_var(to);
            self.b.store(var, value);
        }
    }

    /// Words 1 and 3 of a T# from the card's layout to the console's, as `HostGfx::title_tsharp`.
    fn console_fields(&mut self, [w1, w3]: [u32; 2]) -> [u32; 2] {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let mut part = |word: u32, mask: u32, shift: i32| {
            let mask = self.b.const_u32(mask);
            let bits = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[word, mask]);
            let by = self.b.const_u32(shift.unsigned_abs());
            match shift {
                0 => bits,
                1.. => self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[bits, by]),
                _ => self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, by]),
            }
        };
        // Card: base level at word 1 [25:29], last level at word 3 [15:19], three displaced bits at word 3 [12:14].
        let one = [part(w1, !(31 << 25), 0), part(w3, 7 << 12, 13), part(w1, 1 << 29, -1), part(w3, 1 << 19, 10)];
        let three = [part(w3, !(0xff << 12), 0), part(w1, 15 << 25, -13), part(w3, 15 << 15, 1)];
        let mut all = |parts: &[u32]| parts[1..].iter().fold(parts[0], |a, &b| self.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, b]));
        let (one, three) = (all(&one), all(&three));
        let zero = self.b.const_u32(0);
        let texture = self.b.emit_res(OP_S_LESS_THAN, bool_ty, &[w3, zero]);
        [self.b.select(u32_ty, texture, one, w1), self.b.select(u32_ty, texture, three, w3)]
    }

    fn title_tsharp_to_host(&mut self, t: [u32; 8]) -> [u32; 8] {
        if self.opts.target.gfx != HostGfx::Gfx12 {
            return t;
        }
        let key = [self.b.current_label(), t[1], t[3]];
        if let Some(&[w1, w3]) = self.tsharp_cache.get(&key) {
            return [t[0], w1, t[2], w3, t[4], t[5], t[6], t[7]];
        }
        let u32_ty = self.b.ty_u32();
        let mask = |ctx: &mut Self, v: u32, m: u32| {
            let mc = ctx.b.const_u32(m);
            ctx.b.emit_res(OP_BITWISE_AND, u32_ty, &[v, mc])
        };
        let shl = |ctx: &mut Self, v: u32, s: u32| {
            let sc = ctx.b.const_u32(s);
            ctx.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v, sc])
        };
        let field = |ctx: &mut Self, v: u32, offset: u32, bits: u32| {
            let offset = ctx.b.const_u32(offset);
            let shifted = ctx.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[v, offset]);
            mask(ctx, shifted, (1 << bits) - 1)
        };
        let add = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_I_ADD, u32_ty, &[a, b]);
        let or = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, b]);

        // GFX10 -> GFX12 T# bit shuffle:
        //   w1[25..29] <- t[3][12..15] | (t[1][28] << 4)
        //   w3[12..19] <- t[1][25..27] | (t[3][16..19] << 3) | (t[1][29] << 7)
        let w1_keep = mask(self, t[1], 0xC1FF_FFFF);
        let base_lo = mask(self, t[3], 0x0000_F000);
        let base_lo = shl(self, base_lo, 13);
        let base_hi = mask(self, t[1], 0x1000_0000);
        let base_hi = shl(self, base_hi, 1);
        let w1 = or(self, w1_keep, base_lo);
        let w1 = add(self, w1, base_hi);
        let w3_keep = mask(self, t[3], 0xFFF0_0FFF);
        let moved_lo = field(self, t[1], 25, 3);
        let last_lo = field(self, t[3], 16, 4);
        let last_hi = field(self, t[1], 29, 1);
        let last_hi = shl(self, last_hi, 4);
        let last = add(self, last_hi, last_lo);
        let last = shl(self, last, 3);
        let packed = add(self, last, moved_lo);
        let placed = shl(self, packed, 12);
        let w3 = or(self, w3_keep, placed);

        self.tsharp_cache.insert(key, [w1, w3]);
        [t[0], w1, t[2], w3, t[4], t[5], t[6], t[7]]
    }

    fn gfx10_ssharp_to_host(&mut self, s: [u32; 4]) -> [u32; 4] {
        let u32_ty = self.b.ty_u32();
        let mask = |ctx: &mut Self, v: u32, m: u32| {
            let mc = ctx.b.const_u32(m);
            ctx.b.emit_res(OP_BITWISE_AND, u32_ty, &[v, mc])
        };
        let shl = |ctx: &mut Self, v: u32, shift: u32| {
            let sc = ctx.b.const_u32(shift);
            ctx.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v, sc])
        };
        let shr = |ctx: &mut Self, v: u32, shift: u32| {
            let sc = ctx.b.const_u32(shift);
            ctx.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[v, sc])
        };
        let or = |ctx: &mut Self, a: u32, b: u32| ctx.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, b]);

        if self.opts.target.gfx.gfx10() {
            return s;
        }
        let border_ptr = mask(self, s[3], 0x0000_0FFF);
        let border_ptr = shl(self, border_ptr, 18);
        let border_type = mask(self, s[3], 0xC000_0000);
        let border = or(self, border_ptr, border_type);
        if self.opts.target.gfx == HostGfx::Gfx11 {
            let w2 = mask(self, s[2], 0xEFFF_FFFF);
            return [s[0], s[1], w2, border];
        }
        let w1_keep = mask(self, s[1], 0xF000_0FFF);
        let max_lod = mask(self, s[1], 0x00FF_F000);
        let max_lod = shl(self, max_lod, 1);
        let w1 = or(self, w1_keep, max_lod);

        let w2_keep = mask(self, s[2], 0x2FFF_FFFF);
        let mip_lo = mask(self, s[1], 0x0300_0000);
        let mip_lo = shl(self, mip_lo, 6);
        let w2 = or(self, w2_keep, mip_lo);

        let mip_hi = mask(self, s[1], 0x0C00_0000);
        let mip_hi = shr(self, mip_hi, 26);
        let w3 = or(self, mip_hi, border);
        [s[0], w1, w2, w3]
    }

    pub(super) fn read_desc_words(&mut self, op: &Operand, count: usize) -> (Vec<u32>, bool) {
        let mut out = Vec::with_capacity(count);
        match *op {
            Operand::Scalar { code, .. } => {
                for k in 0..count {
                    out.push(self.read_sgpr(code.saturating_add(k as u8)));
                }
                (out, false)
            }
            Operand::Vector { reg, .. } => {
                for k in 0..count {
                    out.push(self.read_vgpr(reg.saturating_add(k as u8)));
                }
                (out, true)
            }
            _ => {
                let z = self.b.const_u32(0);
                (vec![z; count], false)
            }
        }
    }

    pub(super) fn unpack_a16_floats(&mut self, cursor: &mut AddrCursor, count: usize) -> Vec<u32> {
        let f32_ty = self.b.ty_f32();
        let vec2_ty = self.b.ty_vec2_f32();
        let zero_u = self.b.const_u32(0);
        let mut out = Vec::with_capacity(count);
        let mut i = 0;
        while i < count {
            let word = cursor.next_u32(zero_u);
            let pair = self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[word]);
            out.push(self.b.composite_extract(f32_ty, pair, 0));
            if i + 1 < count {
                out.push(self.b.composite_extract(f32_ty, pair, 1));
            }
            i += 2;
        }
        out
    }

    pub(super) fn unpack_a16_ints(&mut self, cursor: &mut AddrCursor, count: usize) -> Vec<u32> {
        let u32_ty = self.b.ty_u32();
        let i32_ty = self.b.ty_i32();
        let zero_u = self.b.const_u32(0);
        let m16 = self.b.const_u32(0xFFFF);
        let c16 = self.b.const_u32(16);
        let mut out = Vec::with_capacity(count);
        let mut i = 0;
        while i < count {
            let word = cursor.next_u32(zero_u);
            let lo = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[word, m16]);
            out.push(self.b.bitcast(i32_ty, lo));
            if i + 1 < count {
                let hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[word, c16]);
                out.push(self.b.bitcast(i32_ty, hi));
            }
            i += 2;
        }
        out
    }

    fn fold_gather_offset(&mut self, t8: &[u32; 8], raw_dim: u32, non_uniform: bool, lod: u32, offset_packed: u32, coords: &mut [u32; 4]) {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let vec4_ty = self.b.ty_vec4_f32();
        let uvec4_ty = self.b.ty_uvec4();
        let uvec8_ty = self.b.ty_uvec8();
        let zero_f = self.b.const_f32(0.0);
        let one = self.b.const_u32(1);
        let six = self.b.const_u32(6);

        self.uses_raw_desc = true;
        let mut flags = raw_dim | (RAW_DESC_QUERY_RESINFO << 4) | (RAW_DESC_RET_U32 << 14);
        if non_uniform {
            flags |= RAW_DESC_FLAG_NON_UNIFORM;
        }
        let flags = self.b.const_u32(flags);
        let t_sharp = self.b.composite_construct(uvec8_ty, t8);
        let s_sharp = self.b.const_null(uvec4_ty);
        let first = self.b.composite_construct(vec4_ty, &[zero_f; 4]);
        let ext = self.b.radv_raw_desc_ext();
        let base = self.b.ext_inst(uvec4_ty, ext, RADV_RAW_DESC_QUERY, &[flags, t_sharp, s_sharp, first]);

        let half = self.b.const_f32(0.5);
        let nearest = self.b.emit_res(OP_F_ADD, f32_ty, &[lod, half]);
        let nearest = self.b.glsl(f32_ty, GLSL_FLOOR, &[nearest]);
        let nearest = self.b.glsl(f32_ty, GLSL_F_MAX, &[nearest, zero_f]);
        let level = self.b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[nearest]);
        let levels = self.b.composite_extract(u32_ty, base, 3);
        let last = self.b.emit_res(OP_I_SUB, u32_ty, &[levels, one]);
        let level = self.b.glsl(u32_ty, GLSL_U_MIN, &[level, last]);

        let spatial = if matches!(raw_dim, RAW_DESC_DIM_2D | RAW_DESC_DIM_2D_ARRAY) { 2 } else { 1 };
        for (i, coord) in coords.iter_mut().enumerate().take(spatial) {
            let size = self.b.composite_extract(u32_ty, base, i as u32);
            let size = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[size, level]);
            let size = self.b.glsl(u32_ty, GLSL_U_MAX, &[size, one]);
            let size = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[size]);
            let from = self.b.const_u32(8 * i as u32);
            let texels = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[offset_packed, from, six]);
            let texels = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[texels]);
            let step = self.b.emit_res(OP_F_DIV, f32_ty, &[texels, size]);
            *coord = self.b.emit_res(OP_F_ADD, f32_ty, &[*coord, step]);
        }
    }

    fn write_image_halves(&mut self, dst_reg: u8, res: u32, mask: u8) {
        let u32_ty = self.b.ty_u32();
        let (zero, c16) = (self.b.const_u32(0), self.b.const_u32(16));
        let halves: Vec<u32> = (0..4u32)
            .filter(|c| (mask >> c) & 1 != 0)
            .map(|c| {
                let dword = self.b.composite_extract(u32_ty, res, c / 2);
                self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[dword, if c % 2 == 1 { c16 } else { zero }, c16])
            })
            .collect();
        for r in 0..halves.len().div_ceil(2) {
            let reg = dst_reg.saturating_add(r as u8);
            // An odd last channel leaves the register's high half as it was (RDNA2).
            let packed = match halves.get(2 * r + 1) {
                Some(&hi) => self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[halves[2 * r], hi, c16, c16]),
                None => {
                    let held = self.read_vgpr(reg);
                    self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[held, halves[2 * r], zero, c16])
                }
            };
            self.write_vgpr(reg, packed);
        }
    }

    fn read_image_store_halves(&mut self, src_reg: u8, dmask: u8) -> u32 {
        let u32_ty = self.b.ty_u32();
        let (zero, c16) = (self.b.const_u32(0), self.b.const_u32(16));
        let mut slot = [zero; 4];
        let mut k = 0u8;
        for (c, s) in slot.iter_mut().enumerate() {
            if (dmask >> c) & 1 != 0 {
                let word = self.read_vgpr(src_reg.saturating_add(k / 2));
                *s = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, if k % 2 == 1 { c16 } else { zero }, c16]);
                k += 1;
            }
        }
        let lo = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[slot[0], slot[1], c16, c16]);
        let hi = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[slot[2], slot[3], c16, c16]);
        let uvec2_ty = self.b.ty_uvec2();
        self.b.composite_construct(uvec2_ty, &[lo, hi])
    }

    pub(super) fn write_image_result_vec4(&mut self, dst_reg: u8, res_v4: u32, dmask: u8, d16: bool, is_gather: bool) {
        self.write_image_result_with_ints(dst_reg, res_v4, dmask, d16, is_gather, None);
    }

    fn write_image_result(&mut self, dst_reg: u8, res_v4: u32, dmask: u8, d16: bool, is_gather: bool) {
        self.write_image_result_with_ints(dst_reg, res_v4, dmask, d16, is_gather, None);
    }

    pub(super) fn write_image_result_with_ints(
        &mut self,
        dst_reg: u8,
        res_v4: u32,
        dmask: u8,
        d16: bool,
        is_gather: bool,
        ints: Option<(u32, u32)>,
    ) {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let vec2_ty = self.b.ty_vec2_f32();
        let zero_f = self.b.const_f32(0.0);

        let mask = if is_gather { 0xF } else { dmask & 0xF };
        let mut chans = Vec::with_capacity(4);
        for c in 0..4u32 {
            if (mask >> c) & 1 != 0 {
                chans.push(self.b.composite_extract(f32_ty, res_v4, c));
            }
        }
        if d16 {
            let regs = chans.len().div_ceil(2);
            for r in 0..regs {
                let a = chans[r * 2];
                let b = chans.get(r * 2 + 1).copied().unwrap_or(zero_f);
                let v2 = self.b.composite_construct(vec2_ty, &[a, b]);
                let halves = self.b.glsl(u32_ty, GLSL_PACK_HALF_2X16, &[v2]);
                let packed = match ints {
                    Some((is_int, _)) => {
                        let c0 = self.b.const_u32(0);
                        let c16 = self.b.const_u32(16);
                        let a_u = self.b.bitcast(u32_ty, a);
                        let b_u = self.b.bitcast(u32_ty, b);
                        let low = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[a_u, c0, c16]);
                        let words = self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[low, b_u, c16, c16]);
                        self.b.select(u32_ty, is_int, words, halves)
                    }
                    None => halves,
                };
                let reg = dst_reg.saturating_add(r as u8);
                // An odd last channel leaves the register's high half as it was (RDNA2).
                let packed = if r * 2 + 1 < chans.len() {
                    packed
                } else {
                    let held = self.read_vgpr(reg);
                    let (c0, c16) = (self.b.const_u32(0), self.b.const_u32(16));
                    self.b.emit_res(OP_BITFIELD_INSERT, u32_ty, &[held, packed, c0, c16])
                };
                self.write_vgpr(reg, packed);
            }
        } else {
            for (i, f) in chans.into_iter().enumerate() {
                let u = self.b.bitcast(u32_ty, f);
                self.write_vgpr(dst_reg.saturating_add(i as u8), u);
            }
        }
    }

    fn read_image_store_vec4(&mut self, src_reg: u8, dmask: u8) -> u32 {
        self.read_image_store_vec4_with_ints(src_reg, dmask, None)
    }

    pub(super) fn read_image_store_vec4_with_ints(
        &mut self,
        src_reg: u8,
        dmask: u8,
        ints: Option<(u32, u32)>,
    ) -> u32 {
        let f32_ty = self.b.ty_f32();
        let vec4_ty = self.b.ty_vec4_f32();
        let zero_f = self.b.const_f32(0.0);

        let mut out = [zero_f; 4];
        if let Some((is_int, is_sint)) = ints {
            let u32_ty = self.b.ty_u32();
            let vec2_ty = self.b.ty_vec2_f32();
            let c16 = self.b.const_u32(16);
            let mut half_idx = 0usize;
            for (c, o) in out.iter_mut().enumerate() {
                if (dmask >> c) & 1 != 0 {
                    let word = self.read_vgpr(src_reg.saturating_add((half_idx / 2) as u8));
                    let at = self.b.const_u32(16 * (half_idx % 2) as u32);
                    let pair = self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[word]);
                    let half = self.b.composite_extract(f32_ty, pair, (half_idx % 2) as u32);
                    let unsigned = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[word, at, c16]);
                    let signed = self.b.emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[word, at, c16]);
                    let int = self.b.select(u32_ty, is_sint, signed, unsigned);
                    let int = self.b.bitcast(f32_ty, int);
                    *o = self.b.select(f32_ty, is_int, int, half);
                    half_idx += 1;
                }
            }
        } else {
            let mut reg_i = 0u8;
            for (c, o) in out.iter_mut().enumerate() {
                if (dmask >> c) & 1 != 0 {
                    let u = self.read_vgpr(src_reg.saturating_add(reg_i));
                    *o = self.b.bitcast(f32_ty, u);
                    reg_i += 1;
                }
            }
        }
        self.b.composite_construct(vec4_ty, &out)
    }
}

pub(super) struct AddrCursor<'a> {
    words: &'a [u32],
    pos: usize,
}

impl<'a> AddrCursor<'a> {
    pub(super) fn new(words: &'a [u32]) -> Self {
        Self { words, pos: 0 }
    }
    pub(super) fn next_u32(&mut self, fallback: u32) -> u32 {
        if let Some(&w) = self.words.get(self.pos) {
            self.pos += 1;
            w
        } else {
            fallback
        }
    }
}

pub(crate) fn flatten_addr_vgprs(addr: &[Operand]) -> Vec<u8> {
    let mut regs = Vec::new();
    for op in addr {
        if let Operand::Vector { reg, dwords } = *op {
            for k in 0..dwords {
                regs.push(reg.saturating_add(k));
            }
        }
    }
    regs
}

fn gfx10_dim_to_raw_desc(dim: u8) -> u32 {
    match dim & 7 {
        0 => RAW_DESC_DIM_1D,
        1 => RAW_DESC_DIM_2D,
        2 => RAW_DESC_DIM_3D,
        3 => RAW_DESC_DIM_CUBE,
        4 => RAW_DESC_DIM_1D_ARRAY,
        5 => RAW_DESC_DIM_2D_ARRAY,
        6 => RAW_DESC_DIM_2D_MS,
        7 => RAW_DESC_DIM_2D_MS_ARRAY,
        _ => RAW_DESC_DIM_2D,
    }
}

pub(super) fn gfx10_dim_coord_grad_counts(dim: u8) -> (usize, usize) {
    match dim & 7 {
        0 => (1, 1),
        1 => (2, 2),
        2 => (3, 3),
        3 => (3, 2),
        4 => (2, 1),
        5 => (3, 2),
        6 => (3, 2),
        7 => (4, 2),
        _ => (2, 2),
    }
}

pub(super) fn image_atomic_op_kind(name: &str) -> Option<u32> {
    Some(match name.strip_prefix("image_atomic_")? {
        "swap" => RAW_DESC_ATOMIC_SWAP,
        "cmpswap" => RAW_DESC_ATOMIC_CMPSWAP,
        "add" => RAW_DESC_ATOMIC_ADD,
        "sub" => RAW_DESC_ATOMIC_SUB,
        "smin" => RAW_DESC_ATOMIC_SMIN,
        "umin" => RAW_DESC_ATOMIC_UMIN,
        "smax" => RAW_DESC_ATOMIC_SMAX,
        "umax" => RAW_DESC_ATOMIC_UMAX,
        "and" => RAW_DESC_ATOMIC_AND,
        "or" => RAW_DESC_ATOMIC_OR,
        "xor" => RAW_DESC_ATOMIC_XOR,
        "fmin" => RAW_DESC_ATOMIC_FMIN,
        "fmax" => RAW_DESC_ATOMIC_FMAX,
        _ => return None,
    })
}
