//! Indexed heaps used by mesh materials in the isolated Windows replay.
//! Retain the shader's original byte offsets even when descriptor slots are deduplicated.
use super::{Arena, VkError, unsupported};
use crate::vk::descriptors::SamplerDesc;
use morfin_shader::{
    HwStage, NativeProgram,
    gfx10::{Fields, Operand, decode},
    indexed_abi::{
        COMPACT_SAMPLERS, COMPACT_VIEW_BASE, COMPACT_VIEW_COUNT, COMPACT_VIEW_TABLE,
        encode_sampler_handle_lod, sampler_lod_words,
    },
    native::RootType,
};
use std::collections::BTreeSet;
use windows::Win32::Graphics::Direct3D12::D3D12_SAMPLER_DESC;

const HEAP_SAMPLERS: u32 = 2048;
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct HeapPlan {
    pub resource_word: Option<usize>,
    pub sampler_word: Option<usize>,
    pub fixed: BTreeSet<u32>,
    pub indirect: bool,
    pub views: BTreeSet<ViewRead>,
}

impl HeapPlan {
    pub(super) fn read(&mut self, p: &NativeProgram) -> Result<(), String> {
        for root in &p.layout {
            let word = usize::from(root.user_data);
            let dst = match root.root {
                RootType::ResourceHeap => &mut self.resource_word,
                RootType::SamplerHeap => &mut self.sampler_word,
                _ => continue,
            };
            if root.sgprs != 1
                || !(3..32).contains(&word)
                || dst.replace(word).is_some_and(|previous| previous != word)
            {
                return Err("incompatible heap register".into());
            }
            // A pixel stage reads the heap directly from the user SGPRs.
            // Do not mistake an NGG mesh prologue's physical registers for PS roots.
            if p.stage == HwStage::Ps && root.root == RootType::SamplerHeap {
                for i in decode(&p.patched_code()).map_err(|e| e.to_string())? {
                    if i.name() != Some("s_load_dwordx4") {
                        continue;
                    }
                    if let Fields::Smem {
                        base: Operand::Scalar { code, .. },
                        offset,
                        soffset,
                        ..
                    } = i.fields(p.wave64)
                        && code == root.user_data
                    {
                        if !matches!(soffset, Operand::Scalar { code: 125, .. }) {
                            self.indirect = true;
                        } else if offset >= 0
                            && offset % 16 == 0
                            && (offset as u32 / 16) < HEAP_SAMPLERS
                        {
                            self.fixed.insert(offset as u32 / 16);
                        } else {
                            return Err("invalid sampler heap offset".into());
                        }
                    }
                }
            }
        }
        if self.resource_word.is_some() && self.resource_word == self.sampler_word {
            return Err("overlapping heap registers".into());
        }
        self.trace_views(p)
    }
    pub fn uses_samplers(&self) -> bool {
        self.indirect || !self.fixed.is_empty()
    }
}

/// An SRV table and one byte offset relative to a root constant. These
/// entries select candidate views to copy. The translated shader independently
/// loads the real index, so a missed dependency cannot select a different slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ViewRead {
    pub table_slot: u8,
    pub table_word: u8,
    pub table_offset: u32,
    pub constant_slot: u8,
    pub constant_word: usize,
    pub offset: u32,
}

impl ViewRead {
    pub fn byte_offset(self, constants: &[u32], size: u64) -> Option<u64> {
        let at = u64::from(
            constants
                .get(self.constant_word)?
                .checked_add(self.offset)?,
        );
        (at % 4 == 0 && at + 4 <= size).then_some(at)
    }
}

impl HeapPlan {
    fn trace_views(&mut self, p: &NativeProgram) -> Result<(), String> {
        use morfin_shader::native::ResourceType;
        if self.resource_word.is_none() {
            return Ok(());
        }
        let first =
            if p.stage == HwStage::Ms && crate::vk::world::title_options(p).ngg_es_verts != 0 {
                8
            } else {
                0
            };
        let mut constants = [None; 256];
        let mut buffers = [None; 256];
        for root in &p.layout {
            if root.root != RootType::Constants || root.sgprs > 16 {
                continue;
            }
            for word in 0..root.sgprs as usize {
                if let Some(r) = constants.get_mut(root.user_data as usize + first + word) {
                    *r = Some((root.slot, word, 0u32));
                }
            }
        }
        // Follow simple constant+byte-offset chains and raw SRV loads.
        // Unknown writes kill the previous expression. Never scan buffer contents.
        for i in decode(&p.patched_code()).map_err(|e| e.to_string())? {
            let name = i.name().unwrap_or("");
            let mut constant = None;
            let mut buffer = None;
            let dest = match i.fields(p.wave64) {
                Fields::Sop { dst, src, .. } => {
                    if let [Operand::Scalar { code, .. }, Operand::Const(k @ 128..=192)] =
                        src.as_slice()
                        && matches!(name, "s_add_i32" | "s_add_u32")
                        && let Some((slot, word, offset)) = constants[*code as usize]
                    {
                        constant = Some((slot, word, offset + u32::from(*k - 128)));
                    } else if let [Operand::Scalar { code, .. }] = src.as_slice()
                        && name == "s_mov_b32"
                    {
                        constant = constants[*code as usize];
                    }
                    dst
                }
                Fields::Smem {
                    data,
                    base: Operand::Scalar { code, .. },
                    soffset: Operand::Scalar { code: off, .. },
                    offset,
                    ..
                } => {
                    if name == "s_load_dwordx4" && off == 125 && offset >= 0 && offset % 4 == 0 {
                        buffer = p
                            .used
                            .iter()
                            .find(|u| {
                                u.kind == ResourceType::Srv
                                    && u.root == RootType::Table
                                    && u.dwords == 4
                                    && u.stride == 1
                                    && u.user_data as usize + first == code as usize
                                    && u.table_offset_dwords == offset as u32 / 4
                            })
                            .map(|u| (u.slot, u.user_data, u.table_offset_dwords));
                    } else if name == "s_buffer_load_dword"
                        && offset == 0
                        && let Some((table_slot, table_word, table_offset)) = buffers[code as usize]
                        && let Some((constant_slot, constant_word, delta)) = constants[off as usize]
                        && delta % 4 == 0
                        && delta < 256
                    {
                        self.views.insert(ViewRead {
                            table_slot,
                            table_word,
                            table_offset,
                            constant_slot,
                            constant_word,
                            offset: delta,
                        });
                    }
                    data
                }
                _ => None,
            };
            if let Some(Operand::Scalar { code, dwords }) = dest {
                let n = code as usize;
                let end = (n + dwords as usize).min(constants.len());
                constants[n..end].fill(None);
                // Overwriting any of the four descriptor words invalidates it.
                buffers[n.saturating_sub(3)..end].fill(None);
                constants[n] = constant;
                buffers[n] = buffer;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct MaterialHeaps {
    pub(super) samplers: Vec<SamplerDesc>,
    // Alternate hardware LOD bias for paired experiments, in compact slot order.
    pub(super) alternate_bias: Vec<u32>,
    handles: Vec<(u32, [u32; 4])>,
    // Input ordinal, format and original D3D component mapping.
    // These are typed buffers, not indexed texture heap entries.
    typed_views: Vec<(usize, u32, u32)>,
    pub(super) incomplete: bool,
    pub(super) sampler_holes: bool,
    pub feedback: bool,
    // (native 32-byte view index, replay image index)
    pub(super) images: Vec<(u32, usize)>,
    // Confirmed resource-less SRVs. Never infer null from an index or a
    // failed import. Their all-zero record selects the cleared typed view.
    explicit_nulls: BTreeSet<u32>,
}

impl MaterialHeaps {
    pub fn bind_typed(&mut self, input: usize, format: u32, mapping: u32) {
        self.typed_views.push((input, format, mapping));
    }
    pub(super) fn typed(&self, input: usize) -> Option<(u32, u32)> {
        self.typed_views
            .iter()
            .find_map(|&(i, fmt, map)| (i == input).then_some((fmt, map)))
    }
    pub fn uses_r8_uint(&self) -> bool {
        self.typed_views.iter().any(|v| v.1 == 62)
    }
    pub fn has_image(&self, index: u32) -> bool {
        self.images.iter().any(|(i, _)| *i == index)
    }
    pub fn bind_null_srv(&mut self, index: u32) {
        if index < COMPACT_VIEW_COUNT && !self.has_image(index) {
            self.explicit_nulls.insert(index);
        }
    }
    pub(super) fn is_null_srv(&self, index: u32) -> bool {
        self.explicit_nulls.contains(&index)
    }
    pub fn sampler_count(&self) -> usize {
        self.samplers.len()
    }
    pub fn unresolved(&self) -> bool {
        self.incomplete || self.sampler_holes
    }
    pub fn mark_missing(&mut self) {
        self.incomplete = true;
    }
    pub fn alias_image(&mut self, view_index: u32, image_index: usize) {
        self.explicit_nulls.remove(&view_index);
        self.images.push((view_index, image_index));
    }
    pub fn capture_samplers(
        &mut self,
        plan: &HeapPlan,
        count: u32,
        mut read: impl FnMut(u32) -> Option<D3D12_SAMPLER_DESC>,
    ) -> Result<(), String> {
        self.capture_sampler_pairs(plan, count, |slot| read(slot).map(|d| (d, d.MipLODBias)))
    }
    /// Keep two different primary/secondary splits distinct even when their
    /// combined D3D12 bias is equal. Never change shader-visible LOD words
    /// in the middle of a draw comparison.
    pub fn capture_sampler_pairs(
        &mut self,
        plan: &HeapPlan,
        count: u32,
        mut read: impl FnMut(u32) -> Option<(D3D12_SAMPLER_DESC, f32)>,
    ) -> Result<(), String> {
        if !plan.uses_samplers() {
            return Ok(());
        }
        if plan.sampler_word.is_none()
            || count == 0
            || count > HEAP_SAMPLERS
            || plan.fixed.last().is_some_and(|&i| i >= count)
        {
            return Err("sampler heap range".into());
        }
        let mut captured = Self::default();
        for i in 0..count {
            let fixed = plan.fixed.contains(&i);
            if !fixed && !plan.indirect {
                continue;
            }
            let Some((raw, alternate)) = read(i) else {
                if fixed {
                    return Err(format!("missing sampler {i}"));
                }
                captured.incomplete = true;
                continue;
            };
            let Some((desc, lod)) = convert(&raw) else {
                if fixed {
                    return Err(format!("unsupported sampler {i}"));
                }
                captured.incomplete = true;
                continue;
            };
            let alt = if alternate.is_finite() {
                alternate.to_bits()
            } else {
                desc.mip_lod_bias_bits
            };
            let slot = match captured
                .samplers
                .iter()
                .zip(&captured.alternate_bias)
                .position(|(s, b)| *s == desc && *b == alt)
            {
                Some(slot) => slot,
                None => {
                    if captured.samplers.len() + 2 >= COMPACT_SAMPLERS as usize {
                        return Err("sampler capacity".into());
                    }
                    captured.samplers.push(desc);
                    captured.alternate_bias.push(alt);
                    captured.samplers.len() - 1
                }
            };
            captured
                .handles
                .push((i, encode_sampler_handle_lod(slot as u32 + 2, lod)));
        }
        if captured.handles.is_empty() {
            return Err("empty sampler heap".into());
        }
        captured.images = std::mem::take(&mut self.images);
        captured.explicit_nulls = std::mem::take(&mut self.explicit_nulls);
        // Dynamic heaps commonly have holes. The feedback pass reports if
        // an instruction actually hits one. Without it remain conservative.
        captured.sampler_holes = captured.incomplete;
        captured.incomplete = self.incomplete;
        captured.feedback = self.feedback;
        *self = captured;
        Ok(())
    }

    pub(super) fn write(
        &self,
        arena: &mut Arena,
        plan: &HeapPlan,
        images: &[[u32; 8]],
    ) -> Result<(), VkError> {
        if !self.handles.is_empty() {
            let word = plan
                .sampler_word
                .ok_or_else(|| unsupported("missing sampler register"))?;
            let base = arena.heap(word, HEAP_SAMPLERS as usize * 16)?;
            for &(i, words) in &self.handles {
                arena.descriptor(base + i as usize * 16, words);
            }
        }
        if let Some(word) = plan.resource_word {
            if arena.push[word] != 0 {
                return Err(unsupported("resource heap overlap"));
            }
            arena.push[word] = COMPACT_VIEW_BASE;
            for &(index, slot) in &self.images {
                if index >= COMPACT_VIEW_COUNT {
                    return Err(unsupported(&format!(
                        "heap image index {index} outside {COMPACT_VIEW_COUNT} slots"
                    )));
                }
                let words = images
                    .get(slot)
                    .ok_or_else(|| unsupported("unknown heap image"))?;
                let ptr = COMPACT_VIEW_TABLE as usize + (index as usize >> 7) * 4;
                let mut page =
                    u32::from_le_bytes(arena.bytes[ptr..ptr + 4].try_into().unwrap()) as usize;
                if page == 0 {
                    page = arena.add(4096)?;
                    arena.bytes[ptr..ptr + 4].copy_from_slice(&(page as u32).to_le_bytes());
                }
                let offset = page + (index as usize & 127) * 32;
                let dst = &mut arena.bytes[offset..offset + 32];
                let mut bytes = [0u8; 32];
                for (w, out) in words.iter().zip(bytes.chunks_exact_mut(4)) {
                    out.copy_from_slice(&w.to_le_bytes());
                }
                if dst != [0; 32] && dst != bytes {
                    return Err(unsupported("conflicting heap views"));
                }
                dst.copy_from_slice(&bytes);
            }
        }
        Ok(())
    }
}

impl Arena {
    fn heap(&mut self, word: usize, size: usize) -> Result<usize, VkError> {
        if !(3..32).contains(&word) || self.push[word] != 0 {
            return Err(unsupported("heap register overlap"));
        }
        let base = self.add(size)?;
        self.push[word] = base as u32;
        Ok(base)
    }
}

// Consume the same post-bias description used by Windows, including CreateSamplerX.
// Preserve both the hardware sampler state and shader-visible LOD words.
fn convert(d: &D3D12_SAMPLER_DESC) -> Option<(SamplerDesc, [u32; 2])> {
    let filter = d.Filter.0 as u32;
    let [u, v, w] = [d.AddressU.0, d.AddressV.0, d.AddressW.0];
    let compare = filter & 0x80 != 0;
    let aniso = filter & 0x40 != 0;
    if filter & !0xd5 != 0
        || (aniso && (filter & 0x15 != 0x15 || !(1..=16).contains(&d.MaxAnisotropy)))
        || ![u, v, w].iter().all(|m| (1..=4).contains(m))
        || compare && !(1..=8).contains(&d.ComparisonFunc.0)
        || !(-16.0..=15.999).contains(&d.MipLODBias)
        || !d.MinLOD.is_finite()
        || !d.MaxLOD.is_finite()
        || d.MinLOD > d.MaxLOD
    {
        return None;
    }
    let border = if [u, v, w].contains(&4) {
        match d.BorderColor {
            [0., 0., 0., 0.] | [0., 0., 0., 1.] | [1., 1., 1., 1.] => d.BorderColor,
            _ => return None,
        }
    } else {
        [0.; 4]
    };
    let lo = d.MinLOD.clamp(0., 1000.);
    let hi = d.MaxLOD.clamp(0., 1000.);
    // Restore the common sampler fields from the validated Windows view.
    // The host has already applied the chosen render scale and secondary
    // bias. Passing it through unchanged avoids a second LOD adjustment.
    let filter_bits = |shift: u32| ((filter >> shift) & 1) | (u32::from(aniso) << 1);
    let guest = crate::vk::draw_sampler::SamplerDesc {
        min: filter_bits(4),
        mag: filter_bits(2),
        mip: 1 + (filter & 1),
        z: 0,
        mode: 0,
        address: [u as u32, v as u32, w as u32],
        min_lod: lo,
        max_lod: hi,
        bias: d.MipLODBias,
        bias_secondary: 0.,
        anisotropy: if aniso { d.MaxAnisotropy } else { 1 },
        compare: if compare {
            d.ComparisonFunc.0 as u32
        } else {
            0
        },
        border,
        unnormalized: false,
        truncate: false,
        cube_wrap: true,
        aniso_override: false,
        perf_mip: None,
        perf_z: 0,
    };
    let desc = crate::vk::draw_sampler::to_vk_sampler_desc(&guest, guest.bias);
    let u48 = |v: f32| (v * 256.).round().min(4095.) as u32;
    let lod = sampler_lod_words(
        u48(lo),
        u48(hi),
        (d.MipLODBias * 256.).round() as i32 as u32,
        false,
    );
    Some((desc, lod))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;
    #[test]
    fn float4_bindings_use_the_input_ordinal_and_preserve_component_order() {
        let mut heap = MaterialHeaps::default();
        let xyzw = 0x1688;
        let zyxw = 0x160a;
        heap.bind_typed(6, 2, xyzw);
        heap.bind_typed(2, 2, zyxw);
        heap.bind_typed(5, 62, xyzw);
        assert_eq!(heap.typed(0), None);
        assert_eq!(heap.typed(2), Some((2, zyxw)));
        assert_eq!(heap.typed(6), Some((2, xyzw)));
        assert_eq!(heap.typed(5), Some((62, xyzw)));
        let r8 = crate::vk::draw_buffer::encode_typed_buffer_vsharp(0x120, 133, 1, 62, xyzw);
        assert_eq!(r8, [0x120, 1 << 16, 133, 0x1100_5204]);
        let encode = crate::vk::draw_buffer::encode_typed_buffer_vsharp;
        let a = encode(0x100, 12, 16, 2, xyzw);
        let b = encode(0x100, 12, 16, 2, zyxw);
        assert_eq!(a, [0x100, 16 << 16, 12, 0x1104_dfac]);
        assert_eq!(b[3] & 0xfff, 6 | 5 << 3 | 4 << 6 | 7 << 9);
        assert!(!heap.has_image(2));
    }

    fn sampler() -> D3D12_SAMPLER_DESC {
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_ANISOTROPIC,
            MaxAnisotropy: 8,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
            MinLOD: 0.5,
            MaxLOD: 6.0,
            MipLODBias: -0.75,
            ..Default::default()
        }
    }
    fn arena() -> Arena {
        Arena {
            push: [0; 64],
            bytes: vec![0; COMPACT_VIEW_TABLE as usize + (COMPACT_VIEW_COUNT / 128 * 4) as usize],
        }
    }
    fn word(a: &Arena, offset: usize) -> u32 {
        u32::from_le_bytes(a.bytes[offset..offset + 4].try_into().unwrap())
    }
    #[test]
    fn explicit_null_needs_a_descriptor_and_never_hides_an_image() {
        let mut heap = MaterialHeaps::default();
        assert!(!heap.has_image(0) && !heap.is_null_srv(0));
        heap.bind_null_srv(0);
        heap.bind_null_srv(COMPACT_VIEW_COUNT);
        assert!(heap.is_null_srv(0) && !heap.is_null_srv(COMPACT_VIEW_COUNT));
        assert!(!heap.has_image(0));
        heap.alias_image(0, 0);
        heap.bind_null_srv(0);
        assert!(heap.has_image(0) && !heap.is_null_srv(0));
    }
    #[test]
    fn preserves_mip_selection_and_rejects_lossy_conversions() {
        let mut d = sampler();
        let (v, lod) = convert(&d).unwrap();
        assert_eq!([v.address_u, v.address_v, v.address_w], [0, 2, 1]);
        assert!(v.anisotropy_enable);
        assert_eq!(v.max_anisotropy_bits, 8f32.to_bits());
        assert_eq!(lod, [128 | (1536 << 12), 0x3f40]);
        d.Filter = D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR;
        d.ComparisonFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL;
        let cmp = convert(&d).unwrap().0;
        assert!(cmp.compare_enable && cmp.compare_op == 6 && !cmp.anisotropy_enable);
        d.AddressU = D3D12_TEXTURE_ADDRESS_MODE_BORDER;
        d.BorderColor = [0.25; 4];
        assert!(convert(&d).is_none());
        d.BorderColor = [1.; 4];
        d.MipLODBias = f32::NAN;
        assert!(convert(&d).is_none());
    }
    #[test]
    fn shared_samplers_preserve_windows_filters_and_effective_lod() {
        let mut raw = sampler();
        raw.MipLODBias = -1.25;
        raw.ComparisonFunc = D3D12_COMPARISON_FUNC_LESS;
        raw.AddressW = D3D12_TEXTURE_ADDRESS_MODE_BORDER;
        raw.BorderColor = [0., 0., 0., 1.];
        for f in [0, 1, 4, 5, 16, 17, 20, 21, 0x55] {
            for comparison in [0, 0x80] {
                raw.Filter = D3D12_FILTER(f | comparison);
                let (desc, _) = convert(&raw).unwrap();
                assert_eq!(desc.min_filter, (f >> 4 & 1) as u32);
                assert_eq!(desc.mag_filter, (f >> 2 & 1) as u32);
                assert_eq!(desc.mipmap_mode, (f & 1) as u32);
                assert_eq!(desc.anisotropy_enable, f == 0x55);
                assert_eq!(desc.compare_enable, comparison != 0);
                assert_eq!(desc.compare_op, u32::from(comparison != 0));
                assert_eq!(desc.border_color, 2);
                assert_eq!(desc.mip_lod_bias_bits, (-1.25f32).to_bits());
            }
        }
    }

    #[test]
    fn preserves_sampler_indices_and_shares_identical_states() {
        let plan = HeapPlan {
            sampler_word: Some(16),
            fixed: [66, 67, 75, 82].into(),
            ..Default::default()
        };
        let mut heaps = MaterialHeaps::default();
        let mut calls = Vec::new();
        heaps
            .capture_samplers(&plan, 128, |i| {
                calls.push(i);
                Some(sampler())
            })
            .unwrap();
        assert_eq!(calls, [66, 67, 75, 82]);
        assert_eq!(heaps.samplers.len(), 1);
        let mut a = arena();
        heaps.write(&mut a, &plan, &[]).unwrap();
        let base = a.push[16] as usize;
        assert_ne!(base, 0);
        for i in calls {
            let offset = base + i as usize * 16;
            assert_eq!(word(&a, offset), morfin_shader::indexed_abi::SAMP_MAGIC);
            assert_eq!(word(&a, offset + 4), 2);
            assert_eq!(word(&a, offset + 12), 0x3f40);
        }
        assert_eq!(word(&a, base + 16 * 70), 0);
        assert!(
            heaps
                .capture_samplers(&plan, 82, |_| unreachable!())
                .is_err()
        );
        assert!(heaps.capture_samplers(&plan, 128, |_| None).is_err());
        assert!(heaps.write(&mut a, &plan, &[]).is_err());
    }
    #[test]
    fn alternate_sampler_states_do_not_alias_the_same_combined_bias() {
        let plan = HeapPlan {
            sampler_word: Some(16),
            fixed: [0, 1, 2].into(),
            ..Default::default()
        };
        let mut h = MaterialHeaps::default();
        h.capture_sampler_pairs(&plan, 3, |i| {
            Some((sampler(), if i == 0 { 0.25 } else { -0.5 }))
        })
        .unwrap();
        assert_eq!(h.samplers.len(), 2);
        assert_eq!(h.alternate_bias, [0.25f32.to_bits(), (-0.5f32).to_bits()]);
        assert_eq!(h.handles[0].1[3], h.handles[1].1[3]);
        assert_ne!(h.handles[0].1[1], h.handles[1].1[1]);
    }

    #[test]
    fn table_reads_are_aligned_and_bounded() {
        let read = ViewRead {
            table_slot: 0,
            table_word: 8,
            table_offset: 688,
            constant_slot: 4,
            constant_word: 1,
            offset: 12,
        };
        assert_eq!(read.byte_offset(&[0, 16], 32), Some(28));
        for bad in [17, 18, 20, u32::MAX - 3] {
            assert_eq!(read.byte_offset(&[0, bad], 32), None);
        }
        assert_eq!(read.byte_offset(&[0], 32), None);
        assert_eq!(read.byte_offset(&[0, 16], 31), None);
    }
    #[test]
    fn indirect_sampler_holes_and_missing_images_stay_unverified() {
        let plan = HeapPlan {
            sampler_word: Some(16),
            indirect: true,
            ..Default::default()
        };
        let mut heaps = MaterialHeaps::default();
        heaps
            .capture_samplers(&plan, 3, |i| (i != 1).then(sampler))
            .unwrap();
        assert!(heaps.unresolved() && heaps.sampler_holes);
        assert_eq!(heaps.handles.len(), 2);
        assert_eq!(heaps.handles[1].0, 2);
        let mut marked = MaterialHeaps::default();
        marked.mark_missing();
        marked
            .capture_samplers(&plan, 1, |_| Some(sampler()))
            .unwrap();
        assert!(marked.incomplete);
        let mut full = MaterialHeaps::default();
        assert!(
            full.capture_samplers(&plan, COMPACT_SAMPLERS, |i| Some(D3D12_SAMPLER_DESC {
                MipLODBias: i as f32 / 256.,
                ..sampler()
            }))
            .is_err()
        );
        assert!(full.handles.is_empty() && full.samplers.is_empty());
    }
    #[test]
    fn sparse_views_preserve_high_indices_and_null_pages() {
        let mut heaps = MaterialHeaps::default();
        let plan = HeapPlan {
            resource_word: Some(15),
            ..Default::default()
        };
        let mut a = arena();
        let len = a.bytes.len();
        for (i, j) in [
            (0, 0),
            (127, 1),
            (128, 0),
            (1_207_332, 1),
            (1_207_332 - (1 << 20), 0),
            (COMPACT_VIEW_COUNT - 1, 1),
        ] {
            heaps.alias_image(i, j);
        }
        let imgs = [[13; 8], [17; 8]];
        heaps.write(&mut a, &plan, &imgs).unwrap();
        assert_eq!(a.push[15], COMPACT_VIEW_BASE);
        assert_eq!(a.bytes.len() - len, 5 * 4096);
        let fetch = |i: usize| {
            let page = word(&a, COMPACT_VIEW_TABLE as usize + (i >> 7) * 4) as usize;
            word(&a, page + (i & 127) * 32 + 28)
        };
        assert_eq!(
            [
                fetch(0),
                fetch(127),
                fetch(128),
                fetch(129),
                fetch(99999),
                fetch(COMPACT_VIEW_COUNT as usize - 1)
            ],
            [13, 17, 13, 0, 0, 17]
        );
        // Observed above the old bound. Never alias it to the low 20 bits.
        assert_eq!(fetch(1_207_332), 17);
        assert_eq!(fetch(1_207_332 - (1 << 20)), 13);
        heaps.alias_image(127, 0);
        assert!(heaps.write(&mut arena(), &plan, &imgs).is_err());
        let mut out = MaterialHeaps::default();
        out.alias_image(COMPACT_VIEW_COUNT, 0);
        assert!(out.write(&mut arena(), &plan, &imgs).is_err());
    }
}

#[cfg(test)]
impl crate::vk::VkContext {
    pub(in crate::vk) fn verify_sparse_heap(&self) -> Result<(), VkError> {
        use morfin_shader::{gfx10::exec::Wave, harness::asm::program};
        let mut arena = Arena {
            push: [0; 64],
            bytes: vec![0; COMPACT_VIEW_TABLE as usize + (COMPACT_VIEW_COUNT / 128 * 4) as usize],
        };
        let plan = HeapPlan {
            resource_word: Some(15),
            ..Default::default()
        };
        let mut heaps = MaterialHeaps::default();
        let idx = COMPACT_VIEW_COUNT - 1;
        heaps.alias_image(idx, 0);
        let words = [0x41, 2, 5, 13, 20, 25, 31, 37];
        heaps.write(&mut arena, &plan, &[words])?;
        // GFX10 s_load_dwordx8 s[16:23], s[0:1], s2 and s_waitcnt 0.
        let code = program(&[vec![0xF40C_0400, 2 << 25], vec![0xBF8C_0000]]);
        for (index, expected) in [(idx, words), (idx - 1, [0; 8]), (127, [0; 8])] {
            let mut wave = Wave::new(0);
            wave.s[126] = u32::MAX;
            wave.s[0] = arena.push[15];
            wave.s[2] = index * 32;
            self.run_probe(false, &code, &wave, &arena.bytes, Some(index), |r, lane| {
                expected
                    .iter()
                    .enumerate()
                    .all(|(i, &v)| r.scalar(lane, 16 + i as u8) == Some(v))
            })?;
        }
        Ok(())
    }
}
