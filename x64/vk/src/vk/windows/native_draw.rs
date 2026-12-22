//! Execute a title draw into a private attachment. No command is redirected
//! until the result has been compared with the same host draw.
#[path = "frame.rs"]
mod frame;
#[path = "frame_geometry.rs"]
mod frame_geometry;
#[path = "frame_textures.rs"]
mod frame_textures;
pub use frame::FrameReport;
#[path = "color_probe.rs"]
mod color_probe;
#[path = "material_heap.rs"]
mod material_heap;

// Reuse the original PengVIn pixel ordering for masked 2x2 quads.
#[path = "../../../../gpu/src/d3d12x/list/draw_words.rs"]
mod draw_words;
#[path = "../../../../gpu/src/d3d12x/sample_mask.rs"]
#[allow(dead_code)]
mod sample_mask;
use super::{FixedState, LIVE_SLOTS, Linker};
use crate::vk::interop::Dimension;
fn sampled_dimension(image: &SampledImage) -> u32 {
    match image.dimension {
        Dimension::Line => SDIM_1D,
        Dimension::Plane if image.layers > 1 => SDIM_2D_ARRAY,
        Dimension::Plane => SDIM_2D,
        Dimension::Volume(_) => SDIM_3D,
    }
}
use crate::vk::{
    VkContext, VkError,
    barriers::cmd_transition_image,
    context::{VkBufferAlloc, unsupported},
    draw_buffer as buf,
    ffi::*,
    formats, indexed_table as table,
    texture_heap::{DeviceTextureHeap, HeapImage},
    world::{InputElement, program},
};
pub use material_heap::{HeapPlan, MaterialHeaps};
use morfin_shader::{
    Container, HwStage,
    indexed_abi::{
        BINDING_SAMPLERS, COMPACT_SAMPLERS, COMPACT_VIEW_COUNT, COMPACT_VIEW_TABLE, NUM_F32,
        RuntimeGlobals, SDIM_1D, SDIM_2D, SDIM_2D_ARRAY, SDIM_3D, encode_image_handle,
        sampled_binding,
    },
    native::{ResourceType, RootType},
};
use std::{mem::zeroed, ptr::null};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum InputKind {
    Constants,
    Buffer,
    Texture,
    RootBuffer,
    Inline,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ResourceInput {
    pub stage: usize,
    pub slot: u8,
    pub word: usize,
    pub offset: usize,
    pub kind: InputKind,
}

/// Only accept root ranges whose layout can be reproduced in the compact arena.
/// User SGPRs contain table offsets, raw 64-bit root addresses, or inline words.
pub fn mesh_resources(bytes: &[u8], pixel: &[u8]) -> Result<Vec<ResourceInput>, String> {
    mesh_material(bytes, pixel).map(|v| v.0)
}
pub fn mesh_material(bytes: &[u8], pixel: &[u8]) -> Result<(Vec<ResourceInput>, HeapPlan), String> {
    let mut plan = HeapPlan::default();
    let mut inputs = Vec::new();
    let container = Container::parse(bytes).map_err(|e| e.to_string())?;
    let ms = program(&container, HwStage::Ms)?;
    let mut programs = vec![ms];
    if !pixel.is_empty() {
        let frag = Container::parse(pixel).map_err(|e| e.to_string())?;
        let ps = program(&frag, HwStage::Ps)?;
        let a = super::super::world::title_options(&programs[0]).user_sgpr_count;
        let b = super::super::world::title_options(&ps).user_sgpr_count;
        if a != b || a >= 32 {
            return Err("mesh and pixel roots not shared".into());
        }
        programs.push(ps);
    }
    for p in &programs {
        plan.read(p)?;
    }
    for u in programs.into_iter().flat_map(|p| p.used) {
        let kind = match (u.root, u.kind, u.dwords) {
            (RootType::Table, ResourceType::Cbv, 4) => InputKind::Constants,
            (RootType::Table, ResourceType::Srv, 4) => InputKind::Buffer,
            (RootType::Descriptor, ResourceType::Srv, 4) => InputKind::RootBuffer,
            (RootType::Table, ResourceType::Srv, 8)
                if u.table_offset_dwords <= 8184 && u.table_offset_dwords % 8 == 0 =>
            {
                InputKind::Texture
            }
            (RootType::ImmediateSampler, ResourceType::Sampler, 4) => continue,
            (RootType::Constants, ResourceType::Cbv, 4) => InputKind::Inline,
            _ => return Err("unsupported mesh binding".into()),
        };
        if u.user_data < 3
            || u.user_data >= 31
            || u.table_offset_dwords > 8188
            || u.table_offset_dwords % 4 != 0
            || (matches!(kind, InputKind::RootBuffer | InputKind::Inline)
                && u.table_offset_dwords != 0)
        {
            return Err("unsupported mesh register range".into());
        }
        let input = ResourceInput {
            stage: 0,
            slot: u.slot,
            word: u.user_data as usize,
            offset: u.table_offset_dwords as usize,
            kind,
        };
        if !inputs.contains(&input) {
            if inputs.iter().any(|old: &ResourceInput| {
                old.slot == input.slot && old.word == input.word && old.offset == input.offset
            }) {
                return Err("conflicting mesh and pixel views".into());
            }
            inputs.push(input);
        }
    }
    Ok((inputs, plan))
}

/// Query the original program, not the host translator's optimized bindings.
pub fn constants_and_buffers(vertex: &[u8], pixel: &[u8]) -> Result<Vec<ResourceInput>, String> {
    let mut inputs = Vec::new();
    for (stage, bytes, kind) in [(0, vertex, HwStage::Vs), (32, pixel, HwStage::Ps)] {
        let c = Container::parse(bytes).map_err(|e| e.to_string())?;
        let p = program(&c, kind)?;
        for u in p.used {
            let kind = match (u.root, u.kind, u.dwords) {
                (RootType::Table, ResourceType::Cbv, 4) => InputKind::Constants,
                (RootType::Table, ResourceType::Srv, 4) => InputKind::Buffer,
                (RootType::Table, ResourceType::Srv, 8)
                    if u.table_offset_dwords <= 8184 && u.table_offset_dwords % 8 == 0 =>
                {
                    InputKind::Texture
                }
                (RootType::ImmediateSampler, ResourceType::Sampler, 4) => continue,
                _ => return Err("requires other resource classes".into()),
            };
            if u.user_data >= 31 || u.table_offset_dwords > 8188 || u.table_offset_dwords % 4 != 0 {
                return Err("unsupported table range".into());
            }
            let input = ResourceInput {
                stage,
                slot: u.slot,
                word: u.user_data as usize,
                offset: u.table_offset_dwords as usize,
                kind,
            };
            if !inputs.contains(&input) {
                inputs.push(input);
            }
        }
    }
    Ok(inputs)
}

#[derive(Debug, Clone, Copy)]
pub struct DrawViewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub near: f32,
    pub far: f32,
    pub clip: [i32; 4],
}
/// The SRV mip range, copied into the matching shared image. The program
/// may also read the base resource extent and view mip directly from its T#.
#[derive(Clone)]
pub struct SampledImage {
    source: ImageSource,
    shape: crate::vk::interop::Surface,
    dimension: Dimension,
    layers: u32,
    pub extent: [u32; 2],
    pub base_mip: u32,
}
#[derive(Clone)]
enum ImageSource {
    Shared(std::sync::Arc<Snapshot>),
    Transfer(std::sync::Arc<crate::vk::interop::TextureUpload>),
    // Private, never exported from the frame worker. FrameTextures owns
    // the actual image and view until the final rendering fence.
    Frame { image: VkImage, view: VkImageView },
}
struct Snapshot {
    source: crate::vk::interop::SceneTexture,
}
// SAFETY: a snapshot exposes only an immutable sampled view. Its owners
// keep the view alive through the last submission.
unsafe impl Sync for Snapshot {}
impl SampledImage {
    pub fn new(source: crate::vk::interop::SceneTexture, extent: [u32; 2], base_mip: u32) -> Self {
        Self {
            shape: source.shape(),
            dimension: source.0.dimension,
            layers: source.0.layers,
            source: ImageSource::Shared(std::sync::Arc::new(Snapshot { source })),
            extent,
            base_mip,
        }
    }
    pub fn staged(
        upload: crate::vk::interop::TextureUpload,
        extent: [u32; 2],
        base_mip: u32,
    ) -> Self {
        Self {
            shape: upload.shape,
            dimension: upload.dimension,
            layers: upload.layers,
            source: ImageSource::Transfer(std::sync::Arc::new(upload)),
            extent,
            base_mip,
        }
    }
    fn context(&self) -> Result<&VkContext, String> {
        match &self.source {
            ImageSource::Shared(s) => Ok(s.source.0.ctx),
            ImageSource::Transfer(u) => Ok(u.storage.context()),
            ImageSource::Frame { .. } => Err("already uploaded frame texture".into()),
        }
    }
    fn shared(&self) -> Option<&crate::vk::interop::NativeImage> {
        match &self.source {
            ImageSource::Shared(s) => Some(&s.source.0),
            _ => None,
        }
    }
    fn binding(&self, ctx: &VkContext, frame: bool) -> Result<(VkImage, VkImageView), VkError> {
        match &self.source {
            ImageSource::Shared(s) if !frame && std::ptr::eq(s.source.0.ctx, ctx) => {
                Ok((s.source.0.image, s.source.0.default_view))
            }
            ImageSource::Frame { image, view } if frame => Ok((*image, *view)),
            _ => Err(unsupported("unbound frame texture or adapter mismatch")),
        }
    }
}
/// Initial depth belongs to this draw. Validation uses packed CPU bytes.
/// The optional shared G-buffer receives results in a separate output bank.
pub struct MeshDepth {
    /// D32F, S8 and ordered four-byte render targets or just D16 when empty.
    pub colors: Vec<u32>,
    pub resident: Option<crate::vk::interop::MeshBuffer>,
    pub planes: Option<crate::vk::interop::MeshPlanes>,
    /// Contiguous draws on this exact G-buffer, in game order.
    pub following: Vec<DirectDraw>,
    pub groups: u32,
    pub previous: Vec<u8>,
}
pub struct DirectDraw {
    pub mesh_depth: Option<MeshDepth>,
    pub quad_mask: Option<u64>,
    pub vertex: Vec<u8>,
    pub pixel: Vec<u8>,
    pub layout: Vec<InputElement>,
    pub state: FixedState,
    pub format: u32,
    pub size: [u32; 2],
    pub viewport: DrawViewport,
    pub vertices: u32,
    pub instances: u32,
    pub first: u32,
    pub first_instance: u32,
    /// Matched in native program order. Stride zero denotes a raw SRV.
    pub inputs: Vec<(ResourceInput, u32, Vec<u8>)>,
    pub textures: Vec<SampledImage>,
    pub heaps: MaterialHeaps,
    pub render_scale: Option<f32>,
    /// Exact pre-draw state for partial color writes. Never use host output as input.
    pub initial: Option<crate::vk::interop::SceneTexture>,
    pub vertex_buffers: Vec<(u32, u32, Vec<u8>)>,
}
#[derive(Default)]
pub struct HeapAccess {
    pub views: Vec<u32>,
    pub missing: Vec<u32>,
    pub explicit_nulls: usize,
    pub invalid_sampler: bool,
}
pub struct DrawReport {
    pub trials: Vec<(&'static str, ColorComparison)>,
    pub access: Option<HeapAccess>,
    /// A shader declared an image class for which only a typed slot zero exists.
    pub default_table: bool,
    pub pixels: Vec<u8>,
    pub changed: usize,
    pub bytes: usize,
    pub distinct: bool,
}

/// Count changed pixels separately from background that the draw never touched.
#[derive(Debug, PartialEq, Eq)]
pub struct DepthComparison {
    pub host_changed: usize,
    pub changed_union: usize,
    pub equal: usize,
    pub pixels: usize,
    pub peak: u16,
}
impl DepthComparison {
    pub fn verified(&self) -> bool {
        self.host_changed > 0 && self.equal == self.pixels
    }
}
/// Ordered by depth, stencil, then color slot. Never equate an empty draw
/// or a depth-only write with a validated material.
#[derive(Default)]
pub struct ColorComparison {
    pub written: Vec<usize>,
    pub changed: Vec<usize>,
    pub differences: Vec<usize>,
    pub peak_byte_delta: Vec<u8>,
    /// Pixels changed relative to the pre-draw image on both paths.
    /// This is not a rasterizer coverage query. A write can preserve a value.
    pub common_writes: Vec<usize>,
    pub common_errors: Vec<usize>,
    pub common_peak: Vec<u8>,
    pub color_channels: Vec<ChannelComparison>,
}
/// Raw bytes for the union of color writes. Interpret 16-bit formats as
/// packed bytes, not independent RGB components. Never use for acceptance.
#[derive(Default)]
pub struct ChannelComparison {
    pub total: usize,
    pub errors: [usize; 4],
    pub abs: [u64; 4],
    pub peak: [u8; 4],
    /// Worst of the first three byte deltas per pixel: 0, 1, 2, 3..4, 5+.
    /// Only interpret as RGB for an 8-bit main color target.
    pub rgb_bins: [usize; 5],
    pub worst_host: [u8; 4],
    pub worst_vk: [u8; 4],
}
impl ChannelComparison {
    fn observe(&mut self, left: &[u8], right: &[u8]) {
        self.total += 1;
        let mut max_rgb = 0;
        for i in 0..4 {
            let d = left[i].abs_diff(right[i]);
            if i < 3 {
                max_rgb = max_rgb.max(d);
            }
            if d > self.peak[i] {
                if d > *self.peak.iter().max().unwrap() {
                    self.worst_host.copy_from_slice(left);
                    self.worst_vk.copy_from_slice(right);
                }
                self.peak[i] = d;
            }
            self.errors[i] += usize::from(d > 0);
            self.abs[i] += u64::from(d);
        }
        self.rgb_bins[match max_rgb {
            0..=2 => max_rgb as usize,
            3..=4 => 3,
            _ => 4,
        }] += 1;
    }
}
impl ColorComparison {
    pub fn verified(&self) -> bool {
        self.written.iter().skip(2).any(|v| *v != 0) && self.differences.iter().all(|v| *v == 0)
    }
}
impl DrawReport {
    pub fn compare_color(
        &self,
        before: &[u8],
        reference: &[u8],
        size: [u32; 2],
        targets: usize,
    ) -> Option<ColorComparison> {
        Self::measure(&self.pixels, before, reference, size, targets)
    }
    fn measure(
        pixels: &[u8],
        before: &[u8],
        reference: &[u8],
        size: [u32; 2],
        targets: usize,
    ) -> Option<ColorComparison> {
        if !matches!(targets, 2 | 6) {
            return None;
        }
        let n = (size[0] as usize).checked_mul(size[1] as usize)?;
        if n == 0
            || n.checked_mul(5 + 4 * targets)? != before.len()
            || reference.len() != before.len()
            || pixels.len() != before.len()
        {
            return None;
        }
        let mut out = ColorComparison::default();
        let mut offset = 0;
        for stride in [4usize, 1]
            .into_iter()
            .chain(std::iter::repeat_n(4, targets))
        {
            let next = offset + n * stride;
            let a = &before[offset..next];
            let b = &reference[offset..next];
            let c = &pixels[offset..next];
            let mut host = 0;
            let mut vk = 0;
            let mut errors = 0;
            let mut peak = 0;
            let mut overlap = 0;
            let mut shared_errors = 0;
            let mut shared_peak = 0;
            let mut channels = ChannelComparison::default();
            let color = out.written.len() >= 2;
            // Small meshes cover only a fraction of a G-buffer. Skip whole
            // unchanged spans before visiting individual pixels, including
            // the tail when the surface length isn't a multiple of 256.
            for ((src, left), right) in a.chunks(256).zip(b.chunks(256)).zip(c.chunks(256)) {
                if src == left && left == right {
                    continue;
                }
                for ((src, left), right) in src
                    .chunks_exact(stride)
                    .zip(left.chunks_exact(stride))
                    .zip(right.chunks_exact(stride))
                {
                    let h = src != left;
                    let v = src != right;
                    host += usize::from(h);
                    vk += usize::from(v);
                    overlap += usize::from(h && v);
                    if color && (h || v) {
                        channels.observe(left, right);
                    }
                    if left == right {
                        continue;
                    }
                    errors += 1;
                    let delta = left
                        .iter()
                        .zip(right)
                        .map(|(x, y)| x.abs_diff(*y))
                        .max()
                        .unwrap_or(0);
                    peak = peak.max(delta);
                    if h && v {
                        shared_errors += 1;
                        shared_peak = shared_peak.max(delta);
                    }
                }
            }
            out.written.push(host);
            out.changed.push(vk);
            out.differences.push(errors);
            out.peak_byte_delta.push(peak);
            out.common_writes.push(overlap);
            out.common_errors.push(shared_errors);
            out.common_peak.push(shared_peak);
            if color {
                out.color_channels.push(channels);
            }
            offset = next;
        }
        Some(out)
    }
    pub fn compare_depth(&self, before: &[u8], reference: &[u8]) -> Option<DepthComparison> {
        if before.is_empty()
            || before.len() % 2 != 0
            || before.len() != reference.len()
            || self.pixels.len() != reference.len()
        {
            return None;
        }
        let mut stats = DepthComparison {
            host_changed: 0,
            changed_union: 0,
            equal: 0,
            pixels: reference.len() / 2,
            peak: 0,
        };
        for ((src, host), vk) in before
            .chunks_exact(2)
            .zip(reference.chunks_exact(2))
            .zip(self.pixels.chunks_exact(2))
        {
            stats.host_changed += usize::from(src != host);
            stats.changed_union += usize::from(src != host || src != vk);
            stats.equal += usize::from(host == vk);
            let diff = u16::from_le_bytes(host.try_into().unwrap())
                .abs_diff(u16::from_le_bytes(vk.try_into().unwrap()));
            stats.peak = stats.peak.max(diff);
        }
        Some(stats)
    }
}

const MAX: usize = 16 * 1024 * 1024;
const VB_SLOTS: usize = 32;
struct Arena {
    bytes: Vec<u8>,
    push: [u32; 64],
}
impl Arena {
    fn bind_feedback(&mut self, address: u64) -> Result<(), VkError> {
        let slot = morfin_shader::indexed_abi::COMPACT_FEEDBACK_PUSH as usize;
        if address == 0 || address & 3 != 0 || self.push[slot..slot + 2] != [0, 0] {
            return Err(unsupported("feedback register overlap or invalid address"));
        }
        self.push[slot] = address as u32;
        self.push[slot + 1] = (address >> 32) as u32;
        Ok(())
    }
    fn bind_quad(&mut self, mask: u64, has_pixel: bool, uses_word: bool) -> Result<(), VkError> {
        let slot = morfin_shader::spirv::QUAD_HIDDEN as usize;
        let hidden = sample_mask::hidden_pixels(mask, 1);
        if self.push[slot] != 0 || (hidden != 0 && (!has_pixel || !uses_word)) {
            return Err(unsupported("quad mask cannot be represented"));
        }
        self.push[slot] = u32::from(hidden);
        Ok(())
    }
    fn add(&mut self, n: usize) -> Result<usize, VkError> {
        let base = self.bytes.len().next_multiple_of(256);
        if n == 0 || n > MAX || base + n > MAX {
            return Err(unsupported("draw allocation"));
        }
        self.bytes.resize(base + n, 0);
        Ok(base)
    }
    // Both descriptor tables and root pointers address the same rebased arena.
    // A shared range has already been copied at its exact bound extent by the
    // recording command list. Never upload a second copy over the shared data.
    fn mesh_input(
        &mut self,
        kind: InputKind,
        bytes: &[u8],
        region: Option<(u64, u32)>,
        shared: &mut u64,
    ) -> Result<(u64, u32), VkError> {
        if let Some((at, len)) = region {
            if !matches!(
                kind,
                InputKind::RootBuffer | InputKind::Buffer | InputKind::Constants
            ) || !bytes.is_empty()
                || len == 0
                || at == 0
                // SRV descriptors store byte addresses. Only the frame
                // subviews can start inside a larger 256-aligned allocation.
                || at % (if kind == InputKind::Buffer { 16 } else { 256 }) != 0
            {
                return Err(unsupported("invalid shared mesh input"));
            }
            *shared = shared
                .checked_add(u64::from(len))
                .ok_or_else(|| unsupported("mesh extent overflow"))?;
            return Ok((at, len));
        }
        Ok((self.put(bytes)?, bytes.len() as u32))
    }

    fn put(&mut self, bytes: &[u8]) -> Result<u64, VkError> {
        let base = self.add(bytes.len())?;
        self.bytes[base..base + bytes.len()].copy_from_slice(bytes);
        Ok(base as u64)
    }
    fn descriptor(&mut self, offset: usize, words: [u32; 4]) {
        for (dst, w) in self.bytes[offset..offset + 16]
            .chunks_exact_mut(4)
            .zip(words)
        {
            dst.copy_from_slice(&w.to_le_bytes());
        }
    }
    fn new(d: &DirectDraw) -> Result<Self, VkError> {
        // Zero is the rebased translator's landing page for an invalid range.
        let mut a = Self {
            bytes: vec![0; 4096],
            push: [0; 64],
        };
        let compact = d.mesh_depth.is_some() && !d.textures.is_empty();
        if compact {
            let base = a.add((COMPACT_VIEW_COUNT / 128 * 4) as usize)?;
            debug_assert_eq!(base, COMPACT_VIEW_TABLE as usize);
        }
        let table = a.add(VB_SLOTS * 20)?;
        a.push[0] = table as u32;
        let mut seen = 0u32;
        for (slot, stride, bytes) in &d.vertex_buffers {
            let slot = *slot as usize;
            if slot >= VB_SLOTS || seen & (1 << slot) != 0 || *stride > 16383 {
                return Err(unsupported("vertex binding"));
            }
            seen |= 1 << slot;
            let va = a.put(bytes)?;
            let len = bytes.len() as u32;
            a.descriptor(
                table + slot * 16,
                buf::encode_vertex_buffer_vsharp(va, len, *stride),
            );
            let at = table + VB_SLOTS * 16 + slot * 4;
            a.bytes[at..at + 4].copy_from_slice(&len.to_le_bytes());
        }
        if d.layout
            .iter()
            .any(|e| e.slot >= 32 || seen & (1 << e.slot) == 0)
        {
            return Err(unsupported("missing vertex binding"));
        }
        let (expected, plan) = if d.mesh_depth.is_some() {
            mesh_material(&d.vertex, &d.pixel)
        } else {
            constants_and_buffers(&d.vertex, &d.pixel).map(|v| (v, HeapPlan::default()))
        }
        .map_err(VkError::InvalidArgument)?;
        if !expected.iter().copied().eq(d.inputs.iter().map(|v| v.0)) {
            return Err(unsupported("descriptor order"));
        }
        let direct = expected
            .iter()
            .filter(|i| i.kind == InputKind::Texture)
            .count();
        if d.textures.len() >= LIVE_SLOTS as usize
            || d.textures.len() < direct
            || (direct..d.textures.len()).any(|slot| {
                plan.resource_word.is_none() || !d.heaps.images.iter().any(|&(_, i)| i == slot)
            })
        {
            return Err(unsupported("sampled image count"));
        }
        let mut image_words = Vec::new();
        for (index, tex) in d.textures.iter().enumerate() {
            let shape = tex.shape;
            if tex.base_mip > 14
                || tex.extent.map(|x| (x >> tex.base_mip).max(1)) != [shape.width, shape.height]
            {
                return Err(unsupported("sampled mip extent"));
            }
            let mut words = encode_image_handle(
                sampled_dimension(tex),
                NUM_F32,
                false,
                false,
                1 + index as u32,
                0,
            );
            table::set_extent(&mut words, tex.extent, tex.base_mip);
            image_words.push(words);
        }
        let mut images = image_words.iter().copied();
        let mut registers = [None; 32];
        let resident = d.mesh_depth.as_ref().and_then(|m| m.resident.as_ref());
        let mut resident_bytes = 0;
        for (slot, (input, stride, bytes)) in d.inputs.iter().enumerate() {
            let idx = input.stage + input.word;
            if idx < 3 {
                return Err(unsupported("reserved vertex registers"));
            }
            if d.mesh_depth.is_some() {
                let count = match input.kind {
                    InputKind::RootBuffer => 2,
                    InputKind::Inline if bytes.len() % 4 == 0 && !bytes.is_empty() => {
                        bytes.len() / 4
                    }
                    InputKind::Constants | InputKind::Buffer | InputKind::Texture => 1,
                    _ => return Err(unsupported("mesh binding type")),
                };
                let owner = (
                    input.slot,
                    idx,
                    matches!(
                        input.kind,
                        InputKind::Constants | InputKind::Buffer | InputKind::Texture
                    ),
                );
                for r in registers
                    .get_mut(idx..idx + count)
                    .ok_or_else(|| unsupported("mesh register count"))?
                {
                    if let Some(previous) = *r
                        && (previous != owner || !owner.2)
                    {
                        return Err(unsupported("overlapping mesh roots"));
                    }
                    *r = Some(owner);
                }
                match input.kind {
                    InputKind::RootBuffer => {
                        let (va, _) = a.mesh_input(
                            input.kind,
                            bytes,
                            resident.and_then(|g| g.region(slot)),
                            &mut resident_bytes,
                        )?;
                        a.push[idx] = va as u32;
                        a.push[idx + 1] = (va >> 32) as u32;
                        continue;
                    }
                    InputKind::Inline => {
                        for (dst, w) in a.push[idx..idx + count]
                            .iter_mut()
                            .zip(bytes.chunks_exact(4))
                        {
                            *dst = u32::from_le_bytes(w.try_into().unwrap());
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            if a.push[idx] == 0 {
                a.push[idx] = a.add(32768)? as u32;
            }
            if input.kind == InputKind::Texture {
                let words = images
                    .next()
                    .ok_or_else(|| unsupported("missing texture"))?;
                let dst = a.push[idx] as usize + 4 * input.offset;
                for (i, w) in words.into_iter().enumerate() {
                    a.bytes[dst + i * 4..dst + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
                }
                continue;
            }
            let (address, len) = a.mesh_input(
                input.kind,
                bytes,
                resident.and_then(|g| g.region(slot)),
                &mut resident_bytes,
            )?;
            let desc = match input.kind {
                InputKind::Constants => buf::encode_cbv_vsharp(address, len),
                InputKind::Buffer if *stride == 0 => match d.heaps.typed(slot) {
                    None => buf::encode_raw_buffer_vsharp(address, len),
                    Some((2, mapping)) if len > 0 && len % 16 == 0 => {
                        buf::encode_typed_buffer_vsharp(address, len / 16, 16, 2, mapping)
                    }
                    Some((62, mapping)) if len > 0 => {
                        buf::encode_typed_buffer_vsharp(address, len, 1, 62, mapping)
                    }
                    Some(_) => return Err(unsupported("typed buffer extent")),
                },
                InputKind::Buffer if *stride <= 16383 && len % stride == 0 => {
                    buf::encode_structured_buffer_vsharp(address, len / stride, *stride)
                }
                _ => return Err(unsupported("structured buffer stride")),
            };
            a.descriptor(a.push[idx] as usize + 4 * input.offset, desc);
        }
        if resident.is_some_and(|g| g.geometry_bytes() != resident_bytes) {
            return Err(unsupported("missing shared SRV"));
        }
        if compact {
            for idx in [plan.sampler_word, plan.resource_word]
                .into_iter()
                .flatten()
            {
                if registers[idx].is_some() {
                    return Err(unsupported("overlapping heap input"));
                }
            }
            d.heaps.write(&mut a, &plan, &image_words)?;
        }
        a.add(4096)?;
        Ok(a)
    }
}

struct Resources<'a> {
    ctx: &'a VkContext,
    heap: &'a DeviceTextureHeap<'a>,
    targets: Vec<HeapImage>,
    views: Vec<VkImageView>,
    pool: VkDescriptorPool,
    pipe: VkPipeline,
    cached: bool,
    experiments: Vec<VkPipeline>,
    samplers: Vec<VkSampler>,
    staging: Option<VkBufferAlloc>,
    feedback: Option<VkBufferAlloc>,
}
impl<'a> Resources<'a> {
    fn new(ctx: &'a VkContext, heap: &'a DeviceTextureHeap<'a>) -> Self {
        Self {
            ctx,
            heap,
            targets: Vec::new(),
            views: Vec::new(),
            pool: 0,
            pipe: 0,
            cached: false,
            experiments: Vec::new(),
            samplers: Vec::new(),
            staging: None,
            feedback: None,
        }
    }

    fn bind_sampler(
        &mut self,
        set: VkDescriptorSet,
        slot: u32,
        desc: &crate::vk::descriptors::SamplerDesc,
    ) -> Result<(), VkError> {
        let mut sampler = 0;
        // SAFETY: the descriptor owns no extension pointers. Resources retains the handle through completion.
        VkError::check("vkCreateSampler(title)", unsafe {
            (self.ctx.dev.create_sampler)(
                self.ctx.device,
                &desc.to_vk_create_info(),
                null(),
                &mut sampler,
            )
        })?;
        self.samplers.push(sampler);
        table::write_image(
            self.ctx,
            set,
            BINDING_SAMPLERS,
            slot,
            VK_DESCRIPTOR_TYPE_SAMPLER,
            sampler,
            0,
        );
        Ok(())
    }
    fn attachment(
        &mut self,
        format: VkFormat,
        aspect: VkFlags,
        extent: VkExtent3D,
        usage: VkFlags,
    ) -> Result<(VkImage, VkImageView), VkError> {
        self.image_view(format, aspect, extent, usage, VK_IMAGE_VIEW_TYPE_2D)
    }
    fn image_view(
        &mut self,
        format: VkFormat,
        aspect: VkFlags,
        extent: VkExtent3D,
        usage: VkFlags,
        kind: u32,
    ) -> Result<(VkImage, VkImageView), VkError> {
        let allocation = self.heap.create(&VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            imageType: match kind {
                VK_IMAGE_VIEW_TYPE_1D => VK_IMAGE_TYPE_1D,
                VK_IMAGE_VIEW_TYPE_3D => VK_IMAGE_TYPE_3D,
                _ => VK_IMAGE_TYPE_2D,
            },
            format,
            extent,
            mipLevels: 1,
            arrayLayers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            usage: usage | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
            ..unsafe { zeroed() }
        })?;
        let image = allocation.image;
        self.targets.push(allocation);
        let info = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            image,
            viewType: kind,
            format,
            subresourceRange: VkImageSubresourceRange {
                aspectMask: aspect,
                baseMipLevel: 0,
                levelCount: 1,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            ..unsafe { zeroed() }
        };
        let mut view = 0;
        // SAFETY: the attachment and its view are retained until submission retires.
        VkError::check("vkCreateImageView(title)", unsafe {
            (self.ctx.dev.create_image_view)(self.ctx.device, &info, null(), &mut view)
        })?;
        self.views.push(view);
        Ok((image, view))
    }
}

/// Single-sample render target. D32S8 has a combined view and layout but two
/// tightly packed copy regions, first float depth and then byte stencil.
struct PassImage {
    image: VkImage,
    aspect: VkFlags,
    offset: u64,
    layout: VkImageLayout,
    stages: u64,
    access: u64,
}
impl PassImage {
    fn regions(&self, base: u64, extent: VkExtent3D) -> ([VkBufferImageCopy2; 2], u32) {
        let region = |aspect, offset| VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            bufferOffset: base + self.offset + offset,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: aspect,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageExtent: extent,
            ..unsafe { zeroed() }
        };
        if self.aspect & VK_IMAGE_ASPECT_STENCIL_BIT != 0 {
            let bytes = u64::from(extent.width) * u64::from(extent.height) * 4;
            (
                [
                    region(VK_IMAGE_ASPECT_DEPTH_BIT, 0),
                    region(VK_IMAGE_ASPECT_STENCIL_BIT, bytes),
                ],
                2,
            )
        } else {
            ([region(self.aspect, 0), region(self.aspect, 0)], 1)
        }
    }
    unsafe fn copy(
        &self,
        ctx: &VkContext,
        cmd: VkCommandBuffer,
        buffer: VkBuffer,
        extent: VkExtent3D,
        base: u64,
        upload: bool,
        shared: Option<(&crate::vk::interop::MeshPlanes, usize)>,
    ) {
        let (packed, count) = self.regions(base, extent);
        let mut regions = packed;
        let staging = buffer;
        let buffer = if let Some((planes, first)) = shared {
            for (i, region) in regions[..count as usize].iter_mut().enumerate() {
                // Six attachments and depth/stencil were validated before recording.
                let (offset, pitch) = planes.plane(first + i, !upload).expect("validated plane");
                region.bufferOffset = offset;
                region.bufferRowLength = pitch / if first + i == 1 { 1 } else { 4 };
            }
            planes.buffer()
        } else {
            buffer
        };
        // SAFETY: the caller bounds each plane and keeps the images and the
        // staging buffer alive through this single submission.
        unsafe {
            if upload {
                cmd_transition_image(
                    ctx,
                    cmd,
                    self.image,
                    self.aspect,
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    0,
                    0,
                    VK_PIPELINE_STAGE_2_COPY_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                );
                let copy = VkCopyBufferToImageInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                    srcBuffer: buffer,
                    dstImage: self.image,
                    dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    regionCount: count,
                    pRegions: regions.as_ptr(),
                    ..zeroed()
                };
                (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy);
                cmd_transition_image(
                    ctx,
                    cmd,
                    self.image,
                    self.aspect,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    self.layout,
                    VK_PIPELINE_STAGE_2_COPY_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    self.stages,
                    self.access,
                );
            } else {
                cmd_transition_image(
                    ctx,
                    cmd,
                    self.image,
                    self.aspect,
                    self.layout,
                    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    self.stages,
                    self.access,
                    VK_PIPELINE_STAGE_2_COPY_BIT,
                    VK_ACCESS_2_TRANSFER_READ_BIT,
                );
                let copy = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    srcImage: self.image,
                    srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    dstBuffer: buffer,
                    regionCount: count,
                    pRegions: regions.as_ptr(),
                    ..zeroed()
                };
                (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy);
                if shared.is_some_and(|(p, _)| p.verify()) {
                    // Independent tightly packed reference. Both copies read
                    // the same transfer-source image and write disjoint buffers.
                    let check = VkCopyImageToBufferInfo2 {
                        dstBuffer: staging,
                        pRegions: packed.as_ptr(),
                        ..copy
                    };
                    (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &check);
                }
            }
        }
    }
}
impl Drop for Resources<'_> {
    fn drop(&mut self) {
        let c = self.ctx;
        // SAFETY: submit_one_shot retires the command before this owner drops.
        unsafe {
            for pipeline in self.experiments.drain(..) {
                (c.dev.destroy_pipeline)(c.device, pipeline, null());
            }
            if !self.cached {
                (c.dev.destroy_pipeline)(c.device, self.pipe, null());
            }
            (c.dev.destroy_descriptor_pool)(c.device, self.pool, null());
            for sampler in self.samplers.drain(..) {
                (c.dev.destroy_sampler)(c.device, sampler, null());
            }
            for v in self.views.drain(..) {
                (c.dev.destroy_image_view)(c.device, v, null());
            }
        }
        for image in self.targets.drain(..) {
            self.heap.destroy(image);
        }
        if let Some(b) = self.feedback.take() {
            c.destroy_buffer_alloc(b);
        }
        if let Some(b) = self.staging.take() {
            c.destroy_buffer_alloc(b);
        }
    }
}
fn clip(v: DrawViewport, [w, h]: [u32; 2]) -> Result<VkRect2D, VkError> {
    let [l, t, r, b] = v.clip;
    let (x, y) = (l.max(0), t.max(0));
    let (right, bottom) = (r.min(w as i32), b.min(h as i32));
    if x >= right
        || y >= bottom
        || ![v.x, v.y, v.width, v.height, v.near, v.far]
            .iter()
            .all(|f| f.is_finite())
        || v.x < 0.
        || v.y < 0.
        || v.width <= 0.
        || v.height <= 0.
        || v.width + v.x > w as f32
        || v.height + v.y > h as f32
        || !(0.0..=1.).contains(&v.near)
        || !(0.0..=1.).contains(&v.far)
    {
        return Err(unsupported("viewport or scissor"));
    }
    Ok(VkRect2D {
        offset: VkOffset2D { x, y },
        extent: VkExtent2D {
            width: (right - x) as u32,
            height: (bottom - y) as u32,
        },
    })
}

#[derive(Clone, Copy)]
enum Step<'a> {
    Inputs,
    Draw(VkPipeline, &'a [u32; 64]),
    Release,
}

impl VkContext {
    pub(in crate::vk) fn draw_title(&self, d: DirectDraw) -> Result<DrawReport, VkError> {
        self.draw_title_into(d, None)
    }
    pub(in crate::vk) fn draw_title_into(
        &self,
        d: DirectDraw,
        shared: Option<&crate::vk::interop::NativeImage>,
    ) -> Result<DrawReport, VkError> {
        self.draw_profile(d, shared, None)
    }

    pub(in crate::vk) fn draw_profile(
        &self,
        d: DirectDraw,
        shared: Option<&crate::vk::interop::NativeImage>,
        reference: Option<&[u8]>,
    ) -> Result<DrawReport, VkError> {
        self.draw_in_heap(d, shared, reference, &DeviceTextureHeap::new(self))
    }

    pub(in crate::vk) fn draw_in_heap(
        &self,
        d: DirectDraw,
        shared: Option<&crate::vk::interop::NativeImage>,
        reference: Option<&[u8]>,
        heap: &DeviceTextureHeap<'_>,
    ) -> Result<DrawReport, VkError> {
        if !heap.belongs_to(self) {
            return Err(unsupported("mesh heap belongs to another device"));
        }
        if let Some(m) = &d.mesh_depth {
            if m.planes.is_some() && !d.heaps.feedback {
                return Err(unsupported("shared mesh requires descriptor feedback"));
            }
            if !m.following.is_empty()
                && (m.planes.is_none() || m.following.iter().any(|p| !p.heaps.feedback))
            {
                return Err(unsupported("incomplete mesh batch feedback"));
            }
        }
        self.draw_prepared(d, shared, reference, heap, |d| self.prepare_draw(d))
    }

    fn prepare_draw(
        &self,
        d: &DirectDraw,
    ) -> Result<(Arena, crate::vk::world::DrawProgram), VkError> {
        let mesh = d.mesh_depth.is_some();
        let arena = Arena::new(d)?;
        let program = self
            .translate_draw_profile(
                mesh,
                &d.vertex,
                (!d.pixel.is_empty()).then_some(d.pixel.as_slice()),
                &d.layout,
                3,
                false,
                mesh && !d.textures.is_empty(),
            )
            .map_err(VkError::InvalidArgument)?;
        Ok((arena, program))
    }

    fn draw_prepared(
        &self,
        mut d: DirectDraw,
        shared: Option<&crate::vk::interop::NativeImage>,
        reference: Option<&[u8]>,
        heap: &DeviceTextureHeap<'_>,
        prepare: impl Fn(&DirectDraw) -> Result<(Arena, crate::vk::world::DrawProgram), VkError>,
    ) -> Result<DrawReport, VkError> {
        let rest = d
            .mesh_depth
            .as_mut()
            .map(|m| std::mem::take(&mut m.following))
            .unwrap_or_default();
        fn resident(p: &DirectDraw) -> Option<&crate::vk::interop::MeshBuffer> {
            p.mesh_depth.as_ref().and_then(|z| z.resident.as_ref())
        }
        let first = resident(&d);
        if first.is_some_and(|b| !b.standalone())
            || rest.iter().enumerate().any(|(i, p)| {
                resident(p)
                    .is_some_and(|b| !b.standalone() && !first.is_some_and(|f| b.follows(f, i + 1)))
            })
        {
            return Err(unsupported("mesh batch input ownership"));
        }
        if !rest.is_empty() {
            if rest.len() > 3 || shared.is_some() || reference.is_some() || d.format != 20 {
                return Err(unsupported("mesh batch bounds"));
            }
            let colors = &d.mesh_depth.as_ref().unwrap().colors;
            if colors.len() != 6
                || rest.iter().any(|p| {
                    p.format != 20
                        || p.size != d.size
                        || p.mesh_depth.as_ref().is_none_or(|m| {
                            &m.colors != colors
                                || m.planes.is_some()
                                || !m.previous.is_empty()
                                || !m.following.is_empty()
                        })
                })
            {
                return Err(unsupported("incompatible mesh batch attachments"));
            }
        }
        self.sequence(d, rest, shared, reference, heap, None, &prepare, &|_, _| {})
    }

    // Prepare back-to-front so each later draw's descriptors and private
    // arena stay alive on the stack through the one synchronous submission.
    // Recording is forward: all inputs, one rendering scope, all releases.
    fn sequence<'a>(
        &'a self,
        leader: DirectDraw,
        mut rest: Vec<DirectDraw>,
        shared: Option<&crate::vk::interop::NativeImage>,
        reference: Option<&[u8]>,
        heap: &'a DeviceTextureHeap<'a>,
        recording: Option<&mut frame::Recording<'a>>,
        prepare: &dyn Fn(&DirectDraw) -> Result<(Arena, crate::vk::world::DrawProgram), VkError>,
        later: &dyn Fn(VkCommandBuffer, Step),
    ) -> Result<DrawReport, VkError> {
        let entered = std::time::Instant::now();
        let (mut d, head) = match rest.pop() {
            Some(last) => (last, Some(leader)),
            None => (leader, None),
        };
        let follower = head.is_some();
        let in_frame = recording.is_some();
        let [width, height] = d.size;
        let v = d.viewport;
        let mesh = d.mesh_depth.is_some();
        let gbuffer = mesh && d.format == 20;
        let color_formats = d
            .mesh_depth
            .as_ref()
            .map_or(&[][..], |m| m.colors.as_slice());
        let pixels = u64::from(width) * u64::from(height);
        let planes = d.mesh_depth.as_ref().and_then(|m| m.planes.as_ref());
        let skip_readback = in_frame || follower || planes.is_some_and(|p| !p.verify());
        let dispatch = if let Some(depth) = &d.mesh_depth {
            if !self.mesh
                || shared.is_some()
                || d.initial.is_some()
                || !matches!(
                    (d.format, color_formats),
                    (55, []) | (20, [87, 87]) | (20, [29, 28, 28, 28, 28 | 34, 28])
                )
                || (gbuffer && (d.pixel.is_empty() || pixels > 2097152 || pixels % 4 != 0))
                || !d.layout.is_empty()
                || !d.vertex_buffers.is_empty()
                || d.state.attachments.len() != color_formats.len()
                || !d.state.self_contained_blending()
                || d.state.bounds
                || !d.state.depth_test
                || (!gbuffer && !d.state.depth_write)
                || !(1..=65535).contains(&depth.groups)
                || match planes {
                    Some(p) => {
                        !gbuffer
                            || color_formats.len() != 6
                            || !p.matches(self, d.size)
                            || !depth.previous.is_empty()
                            || reference.is_some()
                    }
                    None if follower || in_frame => false,
                    None => {
                        pixels.checked_mul(if gbuffer {
                            5 + 4 * color_formats.len() as u64
                        } else {
                            2
                        }) != Some(depth.previous.len() as u64)
                    }
                }
            {
                return Err(unsupported("mesh depth input"));
            }
            type Dispatch = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32);
            // SAFETY: this device enabled EXT_mesh_shader. Use the exact EXT ABI.
            let f: Dispatch = unsafe {
                load_device_fn(
                    self.inst.fns.get_device_proc_addr,
                    self.device,
                    c"vkCmdDrawMeshTasksEXT",
                )
            }
            .ok_or_else(|| unsupported("vkCmdDrawMeshTasksEXT"))?;
            Some((f, depth.groups))
        } else {
            None
        };
        let texel = match d.format {
            20 if gbuffer => 5 + 4 * color_formats.len(),
            55 if mesh => 2,
            10 => 8,
            24 | 26 | 28 | 29 | 34 | 35 | 41 | 42 => 4,
            49 | 54 => 2,
            61 => 1,
            _ => return Err(unsupported("readback format")),
        };
        if width == 0
            || height == 0
            || width > 4096
            || height > if mesh { 8192 } else { 4096 }
            || width * height > if mesh { 8388608 } else { 2097152 }
            || (!mesh && d.vertices == 0)
            || d.vertices > 65536
            || d.instances != 1
            || d.first_instance != 0
            || d.first > 65536
            || (!mesh
                && (d.state.attachments.len() != 1
                    || d.state.attachments[0].blendEnable != 0
                    || d.state.depth_test))
            || (d.state.stencil && !gbuffer)
        {
            return Err(unsupported("direct draw state"));
        }
        let scissor = clip(v, d.size)?;
        let (mut arena, mut program) = prepare(&d)?;
        let prepared = std::time::Instant::now();
        if let Some(mask) = d.quad_mask {
            // Only single-sample inputs reach this path. The per-draw
            // override supersedes the pipeline's static sample mask.
            arena.bind_quad(mask, program.pixel.is_some(), self.target.quad_mask_word)?;
            d.state.sample_mask = u32::MAX;
        }
        if !mesh && program.written & 1 == 0 {
            return Err(unsupported("missing color export"));
        }
        let default_table = d
            .check_bindings(&program)
            .map_err(VkError::InvalidArgument)?;
        let link = Linker::new(self)?;
        let (format, aspect, layout, usage, stages, writes, reads) = if mesh {
            (
                if gbuffer {
                    VK_FORMAT_D32_SFLOAT_S8_UINT
                } else {
                    VK_FORMAT_D16_UNORM
                },
                if gbuffer {
                    VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT
                } else {
                    VK_IMAGE_ASPECT_DEPTH_BIT
                },
                VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_MEMORY_WRITE_BIT,
                VK_ACCESS_2_MEMORY_READ_BIT,
            )
        } else {
            (
                formats::rtv_vk_format_for(d.format, link.formats)
                    .ok_or_else(|| unsupported("render format"))?,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
                VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT,
            )
        };
        let mut res = Resources::new(self, heap);
        // Check the original module above before adding any instrumentation.
        // A separate allocation is accessible only to this isolated submission.
        if d.heaps.feedback {
            if !gbuffer || shared.is_some() || d.textures.is_empty() {
                return Err(unsupported("feedback outside material replay"));
            }
            let mut support: VkPhysicalDeviceFeatures2 = unsafe { zeroed() };
            support.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
            unsafe {
                (self.inst.fns.get_physical_device_features2)(self.physical, &mut support);
            }
            if support.features.fragmentStoresAndAtomics == 0
                || support.features.vertexPipelineStoresAndAtomics == 0
            {
                return Err(unsupported("graphics feedback atomics"));
            }
            let bytes = morfin_shader::indexed_abi::COMPACT_FEEDBACK_BYTES;
            let feedback = res.feedback.insert(self.shared_buffer_preferring(
                u64::from(bytes),
                VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                true,
                VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
            )?);
            if feedback.mapped.is_null()
                || feedback.device_address == 0
                || feedback
                    .device_address
                    .checked_add(u64::from(bytes))
                    .is_none()
            {
                return Err(unsupported("mesh feedback storage"));
            }
            // SAFETY: the host owns all bytes until the one-shot submission.
            unsafe {
                std::ptr::write_bytes(feedback.mapped, 0, bytes as usize);
            }
            arena.bind_feedback(feedback.device_address)?;
            program = self
                .translate_replay(
                    true,
                    &d.vertex,
                    Some(&d.pixel),
                    &d.layout,
                    3,
                    false,
                    true,
                    true,
                    self.target,
                )
                .map_err(VkError::InvalidArgument)?;
        }
        res.pool = table::pool(self, LIVE_SLOTS)?;
        let set = table::allocate_set(self, res.pool, link.sets)?;
        // Match d3d12x/descriptors/indexed.rs: slot zero is a cleared float
        // image of the declared dimension. This is only for bounded replay.
        // Never let an unpopulated slot point at a different material's view.
        let mut defaults = Vec::new();
        if mesh && !d.textures.is_empty() {
            for (binding, kind) in [
                (SAMPLED_1D, VK_IMAGE_VIEW_TYPE_1D),
                (SAMPLED_2D, VK_IMAGE_VIEW_TYPE_2D),
                (SAMPLED_3D, VK_IMAGE_VIEW_TYPE_3D),
                (SAMPLED_ARRAY, VK_IMAGE_VIEW_TYPE_2D_ARRAY),
            ] {
                if binding == SAMPLED_3D
                    && !d.textures.iter().any(|t| sampled_dimension(t) == SDIM_3D)
                {
                    continue;
                }
                let (image, view) = res.image_view(
                    VK_FORMAT_R32G32B32A32_SFLOAT,
                    VK_IMAGE_ASPECT_COLOR_BIT,
                    VkExtent3D {
                        width: 1,
                        height: 1,
                        depth: 1,
                    },
                    VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                    kind,
                )?;
                defaults.push(image);
                for slot in 0..LIVE_SLOTS {
                    table::write_image(
                        self,
                        set,
                        binding,
                        slot,
                        VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
                        0,
                        view,
                    );
                }
            }
        }
        let compare = std::iter::once(&program.geometry)
            .chain(program.pixel.iter())
            .any(|p| p.literal_samplers.iter().any(|s| s.compare));
        let mut depth_inputs = Vec::new();
        let mut samplers = Vec::new();
        let probe = reference.is_some() && gbuffer && d.heaps.feedback && !default_table;
        if mesh && !d.textures.is_empty() {
            // d3d12x/descriptors/indexed.rs::default_literal_desc. The
            // sampler and the comparison sampler have distinct reserved slots.
            for slot in 0..2 {
                let desc = crate::vk::descriptors::SamplerDesc {
                    mag_filter: VK_FILTER_NEAREST,
                    min_filter: VK_FILTER_NEAREST,
                    mipmap_mode: VK_SAMPLER_MIPMAP_MODE_NEAREST,
                    address_u: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                    address_v: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                    address_w: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                    max_lod_bits: 1000.0f32.to_bits(),
                    compare_enable: slot == 1,
                    compare_op: VK_COMPARE_OP_NEVER,
                    ..Default::default()
                };
                res.bind_sampler(set, slot, &desc)?;
            }
            for (i, desc) in d.heaps.samplers.iter().enumerate() {
                res.bind_sampler(set, i as u32 + 2, desc)?;
                if probe {
                    samplers.push((i as u32 + 2, *res.samplers.last().unwrap(), *desc));
                }
            }
            // Never expose uninitialized slots to dynamic indexing.
            for slot in res.samplers.len() as u32..COMPACT_SAMPLERS {
                table::write_image(
                    self,
                    set,
                    BINDING_SAMPLERS,
                    slot,
                    VK_DESCRIPTOR_TYPE_SAMPLER,
                    res.samplers[0],
                    0,
                );
            }
        }
        for (index, image) in d.textures.iter().enumerate() {
            let (sample_image, sample_view) = image.binding(self, in_frame)?;
            // A one-texel D3D shadow fallback is an R32_FLOAT SRV. Vulkan
            // depth comparisons require a depth aspect. Preserve its bits.
            let sampled = if mesh
                && compare
                && image.dimension == Dimension::Plane
                && image.shape.dxgi_format == 41
            {
                if image.shape.width != 1 || image.shape.height != 1 || image.layers != 1 {
                    return Err(unsupported("shadow view extent"));
                }
                let (dst, view) = res.attachment(
                    VK_FORMAT_D32_SFLOAT,
                    VK_IMAGE_ASPECT_DEPTH_BIT,
                    VkExtent3D {
                        width: 1,
                        height: 1,
                        depth: 1,
                    },
                    VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                )?;
                depth_inputs.push((sample_image, dst));
                view
            } else {
                sample_view
            };
            table::write_image(
                self,
                set,
                sampled_binding(NUM_F32, sampled_dimension(image)),
                1 + index as u32,
                VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
                0,
                sampled,
            );
        }
        for shader in std::iter::once(&mut program.geometry).chain(program.pixel.iter_mut()) {
            for lit in &shader.literal_samplers {
                let slot = COMPACT_SAMPLERS + res.samplers.len() as u32;
                if slot >= table::sampler_slots(LIVE_SLOTS)
                    || (lit.compare && depth_inputs.is_empty())
                {
                    return Err(unsupported("literal sampler"));
                }
                let mut fallback = false;
                let desc = crate::vk::draw_sampler::literal_sampler_desc(
                    lit.ssharp,
                    lit.compare,
                    |v| crate::vk::world_mip_bias(v.bias, v.min, v.mip, d.render_scale),
                    2.0,
                    false,
                    false,
                    |_| fallback = true,
                );
                if fallback || desc.unnormalized_coordinates {
                    return Err(unsupported("unsupported texture filter"));
                }
                res.bind_sampler(set, slot, &desc)?;
                if probe {
                    samplers.push((slot, *res.samplers.last().unwrap(), desc));
                }
                *shader
                    .words
                    .get_mut(lit.word_offset)
                    .ok_or_else(|| unsupported("sampler relocation"))? = slot;
            }
        }
        let mut variants = color_probe::prepare(
            &mut res,
            set,
            &samplers,
            d.render_scale,
            &d.heaps.alternate_bias,
        )?;
        if probe {
            color_probe::compare_programs(
                &mut res,
                &mut variants,
                &link,
                &program,
                &d,
                color_formats,
                &samplers,
            );
        }
        let colors = [d.format];
        let compile_start = std::time::Instant::now();
        let cache_hit;
        if planes.is_some() || follower || in_frame {
            (res.pipe, res.cached, cache_hit) = self.mesh_pipelines.resolve(
                &link,
                &program,
                color_formats
                    .try_into()
                    .map_err(|_| unsupported("cached color targets"))?,
                d.state,
            )?;
        } else {
            cache_hit = false;
            res.pipe = link.build(
                &program,
                if mesh { color_formats } else { &colors },
                if mesh { d.format } else { 0 },
                1,
                3,
                d.state,
            )?;
        }
        let pipeline_us = compile_start.elapsed().as_micros() as u64;
        let extent = VkExtent3D {
            width,
            height,
            depth: 1,
        };
        let dev = &self.dev;
        let initial = d.initial.as_ref().map(|t| &t.0);
        if shared.is_some() && initial.is_some() {
            return Err(unsupported("two targets"));
        }
        let (image, view) = if follower || in_frame {
            (0, 0)
        } else if let Some(output) = shared.or(initial) {
            if !std::ptr::eq(self, output.ctx)
                || output.format_info.vk_format != format
                || output.desc.width != width
                || output.desc.height != height
            {
                return Err(unsupported("shared attachment format"));
            }
            (output.image, output.default_view)
        } else {
            res.attachment(format, aspect, extent, usage)?
        };
        let mut attachments = Vec::new();
        let mut transfers = vec![PassImage {
            image,
            aspect,
            offset: 0,
            layout,
            stages,
            access: writes | reads,
        }];
        for (i, &dxgi) in color_formats.iter().enumerate() {
            if follower || in_frame {
                break;
            }
            let fmt = formats::rtv_vk_format_for(dxgi, link.formats)
                .ok_or_else(|| unsupported("mesh color format"))?;
            let (target, view) = res.attachment(
                fmt,
                VK_IMAGE_ASPECT_COLOR_BIT,
                extent,
                VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            )?;
            transfers.push(PassImage {
                image: target,
                aspect: VK_IMAGE_ASPECT_COLOR_BIT,
                offset: (5 + 4 * i as u64) * pixels,
                layout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                stages: VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                access: VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT
                    | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
            });
            attachments.push(VkRenderingAttachmentInfo {
                sType: VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
                imageView: view,
                imageLayout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                loadOp: VK_ATTACHMENT_LOAD_OP_LOAD,
                storeOp: VK_ATTACHMENT_STORE_OP_STORE,
                ..unsafe { zeroed() }
            });
        }
        let n = width as usize * height as usize * texel;
        let base = 256usize;
        let out = (base + arena.bytes.len()).next_multiple_of(256);
        let upload = (out + n).next_multiple_of(256);
        let buffer = res.staging.insert(self.shared_buffer_preferring(
            (if shared.is_some() || skip_readback {
                out
            } else if mesh && planes.is_none() {
                upload + n
            } else {
                out + n
            }) as u64,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT
                | VK_BUFFER_USAGE_TRANSFER_SRC_BIT
                | VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT
                | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            true,
            if shared.is_some() || skip_readback {
                0
            } else {
                VK_MEMORY_PROPERTY_HOST_CACHED_BIT
            },
        )?);
        if buffer.mapped.is_null() || buffer.device_address == 0 {
            return Err(unsupported("native draw upload"));
        }
        let resident = d.mesh_depth.as_ref().and_then(|m| m.resident.as_ref());
        let local = recording.as_ref().and_then(|r| r.geometry);
        let (arena_gpu_va, space_size) = if let Some(gpu) = local {
            if arena.bytes.len() as u64 > gpu.capacity {
                return Err(unsupported("frame prefix growth"));
            }
            (gpu.address, gpu.size)
        } else {
            match resident {
                Some(buf) => buf
                    .limits(self, arena.bytes.len())
                    .ok_or_else(|| unsupported("shared mesh layout"))?,
                None => (
                    buffer.device_address + base as u64,
                    arena.bytes.len() as u64,
                ),
            }
        };
        let globals = RuntimeGlobals {
            arena_gpu_va,
            space_size,
            ..Default::default()
        };
        // SAFETY: global header, relocated guest data and result never overlap.
        unsafe {
            if let Some(depth) = &d.mesh_depth
                && planes.is_none()
                && !follower
                && !in_frame
            {
                std::ptr::copy_nonoverlapping(
                    depth.previous.as_ptr(),
                    buffer.mapped.add(upload),
                    n,
                );
            }
            buffer.mapped.cast::<RuntimeGlobals>().write(globals);
            std::ptr::copy_nonoverlapping(
                arena.bytes.as_ptr(),
                buffer.mapped.add(base),
                arena.bytes.len(),
            );
        }
        let bi = VkDescriptorBufferInfo {
            buffer: buffer.buffer,
            offset: 0,
            range: size_of::<RuntimeGlobals>() as u64,
        };
        table::write(
            self,
            &[table::descriptor(
                set,
                0,
                0,
                VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                null(),
                &bi,
            )],
        );
        let area = VkRect2D {
            offset: VkOffset2D { x: 0, y: 0 },
            extent: VkExtent2D { width, height },
        };
        let viewport = VkViewport {
            x: v.x,
            y: v.y + v.height,
            width: v.width,
            height: -v.height,
            minDepth: v.near,
            maxDepth: v.far,
        };
        // SAFETY: one-shot, private target and arena. All backing owners stay
        // alive until submission completes. No title addresses reach the device.
        let textures = |cmd, acquire| {
            if !d.textures.is_empty() {
                crate::vk::interop::Presenter::transfer_for(
                    self,
                    cmd,
                    d.textures.iter().filter_map(SampledImage::shared),
                    acquire,
                    false,
                );
            }
        };
        let inputs = |cmd, first: bool| unsafe {
            if first && let Some(page) = local {
                page.upload(
                    self,
                    cmd,
                    buffer.buffer,
                    base as u64,
                    arena.bytes.len() as u64,
                );
            } else if first && let Some(gpu) = resident {
                gpu.acquire(cmd, buffer.buffer, base as u64, arena.bytes.len() as u64);
            }
            for image in defaults.iter().copied() {
                let range = VkImageSubresourceRange {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    baseMipLevel: 0,
                    levelCount: 1,
                    baseArrayLayer: 0,
                    layerCount: 1,
                };
                cmd_transition_image(
                    self,
                    cmd,
                    image,
                    range.aspectMask,
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    0,
                    0,
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                );
                (dev.cmd_clear_color_image)(
                    cmd,
                    image,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    &[0.; 4],
                    1,
                    &range,
                );
                cmd_transition_image(
                    self,
                    cmd,
                    image,
                    range.aspectMask,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    VK_IMAGE_LAYOUT_GENERAL,
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    VK_ACCESS_2_SHADER_READ_BIT,
                );
            }
            if first && !in_frame {
                textures(cmd, true);
            }
            if !depth_inputs.is_empty() {
                // Four bytes per shadow SRV in the unused part of the 256-byte
                // header. Copy each plane with its own correct Vulkan aspect.
                let one = VkExtent3D {
                    width: 1,
                    height: 1,
                    depth: 1,
                };
                for (i, (src, _)) in depth_inputs.iter().copied().enumerate() {
                    let r = PassImage {
                        image: src,
                        aspect: VK_IMAGE_ASPECT_COLOR_BIT,
                        offset: 0,
                        layout: VK_IMAGE_LAYOUT_GENERAL,
                        stages: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                        access: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
                    };
                    r.copy(
                        self,
                        cmd,
                        buffer.buffer,
                        one,
                        128 + i as u64 * 4,
                        false,
                        None,
                    );
                    cmd_transition_image(
                        self,
                        cmd,
                        src,
                        VK_IMAGE_ASPECT_COLOR_BIT,
                        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                        VK_IMAGE_LAYOUT_GENERAL,
                        VK_PIPELINE_STAGE_2_COPY_BIT,
                        VK_ACCESS_2_TRANSFER_READ_BIT,
                        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                        VK_ACCESS_2_SHADER_READ_BIT,
                    );
                }
                let fence = VkMemoryBarrier2 {
                    sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                    srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                    srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    dstStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                    dstAccessMask: VK_ACCESS_2_TRANSFER_READ_BIT,
                    ..zeroed()
                };
                let dep = VkDependencyInfo {
                    sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                    memoryBarrierCount: 1,
                    pMemoryBarriers: &fence,
                    ..zeroed()
                };
                (dev.cmd_pipeline_barrier2)(cmd, &dep);
                for (i, (_, dst)) in depth_inputs.iter().copied().enumerate() {
                    let r = PassImage {
                        image: dst,
                        aspect: VK_IMAGE_ASPECT_DEPTH_BIT,
                        offset: 0,
                        layout: VK_IMAGE_LAYOUT_GENERAL,
                        stages: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                        access: VK_ACCESS_2_SHADER_READ_BIT,
                    };
                    r.copy(
                        self,
                        cmd,
                        buffer.buffer,
                        one,
                        128 + i as u64 * 4,
                        true,
                        None,
                    );
                }
            }
        };
        let command = frame::Command {
            layout: link.layout,
            set,
            viewport,
            scissor,
            push: arena.push,
            dispatch,
            vertex: [d.vertices, d.instances, d.first, d.first_instance],
        };
        if let Some(recording) = recording {
            if default_table || !variants.is_empty() {
                return Err(unsupported("incomplete frame material"));
            }
            inputs(recording.cmd, true);
            recording.draws.push(frame::Lease {
                command,
                res,
                _layout: link,
                _geometry: d.mesh_depth,
                _textures: d.textures,
                heaps: d.heaps,
            });
            return Ok(DrawReport {
                trials: vec![],
                access: None,
                default_table: false,
                pixels: vec![],
                changed: 0,
                distinct: false,
                bytes: arena.bytes.len(),
            });
        }

        if planes.is_some() || follower {
            // Per-packet CPU spans stop before recursion. The inner draw's
            // queue wait must not be charged against every following member.
            tracing::info!(
                follower,
                remaining = rest.len(),
                prepare_us = prepared.duration_since(entered).as_micros() as u64,
                bindings_us = compile_start.duration_since(prepared).as_micros() as u64,
                pipeline_us,
                attachments_us =
                    (compile_start.elapsed().as_micros() as u64).saturating_sub(pipeline_us),
                "Morfin: Vulkan mesh preparation"
            );
        }
        if let Some(leader) = head {
            if default_table || !variants.is_empty() {
                return Err(unsupported("invalid batch material"));
            }
            let mut report = self.sequence(
                leader,
                rest,
                shared,
                reference,
                heap,
                None,
                prepare,
                &|cmd, step| {
                    match step {
                        Step::Inputs => inputs(cmd, true),
                        Step::Draw(last, words) => {
                            command.record(self, cmd, res.pipe, Some((last, words)));
                            return later(cmd, Step::Draw(res.pipe, &arena.push));
                        }
                        Step::Release => textures(cmd, false),
                    }
                    later(cmd, step);
                },
            )?;
            // Inspect each member independently. An unbound view in any
            // draw rejects the entire transfer before the host count changes.
            if let Some(buf) = res.feedback.as_ref() {
                let access = feedback_access(buf, &d.heaps);
                if access.invalid_sampler || !access.missing.is_empty() {
                    return Err(unsupported("mesh batch missing binding"));
                }
            }
            report.bytes += arena.bytes.len();
            return Ok(report);
        }
        let record = |cmd, first: bool, last: bool, pipeline: VkPipeline| unsafe {
            inputs(cmd, first);
            later(cmd, Step::Inputs);
            if let Some(existing) = initial {
                crate::vk::interop::Presenter::transfer_for(
                    self,
                    cmd,
                    std::iter::once(existing),
                    true,
                    false,
                );
            }
            if mesh {
                if let Some(p) = planes {
                    p.ownership(cmd, true);
                }
                for (i, t) in transfers.iter().enumerate() {
                    t.copy(
                        self,
                        cmd,
                        buffer.buffer,
                        extent,
                        upload as u64,
                        true,
                        planes.map(|p| (p, if i == 0 { 0 } else { i + 1 })),
                    );
                }
            } else {
                let (previous, src_stage) = if initial.is_some() {
                    (
                        VK_IMAGE_LAYOUT_GENERAL,
                        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    )
                } else {
                    (VK_IMAGE_LAYOUT_UNDEFINED, 0)
                };
                cmd_transition_image(
                    self,
                    cmd,
                    image,
                    aspect,
                    previous,
                    layout,
                    src_stage,
                    0,
                    stages,
                    writes | reads,
                );
            }
            let color = VkRenderingAttachmentInfo {
                sType: VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
                imageView: view,
                imageLayout: layout,
                loadOp: if mesh || initial.is_some() {
                    VK_ATTACHMENT_LOAD_OP_LOAD
                } else {
                    VK_ATTACHMENT_LOAD_OP_CLEAR
                },
                storeOp: VK_ATTACHMENT_STORE_OP_STORE,
                clearValue: VkClearValue { color: [0.; 4] },
                ..zeroed()
            };
            let rendering = VkRenderingInfo {
                sType: VK_STRUCTURE_TYPE_RENDERING_INFO,
                renderArea: area,
                layerCount: 1,
                colorAttachmentCount: if mesh { attachments.len() as u32 } else { 1 },
                pColorAttachments: if !mesh {
                    &color
                } else if gbuffer {
                    attachments.as_ptr()
                } else {
                    null()
                },
                pStencilAttachment: if gbuffer { &color } else { null() },
                pDepthAttachment: if mesh { &color } else { null() },
                ..zeroed()
            };
            (dev.cmd_begin_rendering)(cmd, &rendering);
            command.record(self, cmd, pipeline, None);
            later(cmd, Step::Draw(pipeline, &arena.push));
            (dev.cmd_end_rendering)(cmd);
            if last {
                textures(cmd, false);
                later(cmd, Step::Release);
            }
            if shared.is_some() {
                let release = VkImageMemoryBarrier2 {
                    sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
                    srcStageMask: VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                    srcAccessMask: VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
                    oldLayout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                    newLayout: VK_IMAGE_LAYOUT_GENERAL,
                    srcQueueFamilyIndex: self.family,
                    dstQueueFamilyIndex: !1u32,
                    image,
                    subresourceRange: VkImageSubresourceRange {
                        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                        baseMipLevel: 0,
                        levelCount: 1,
                        baseArrayLayer: 0,
                        layerCount: 1,
                    },
                    ..zeroed()
                };
                let dep = VkDependencyInfo {
                    sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                    imageMemoryBarrierCount: 1,
                    pImageMemoryBarriers: &release,
                    ..zeroed()
                };
                (dev.cmd_pipeline_barrier2)(cmd, &dep);
                return Ok(());
            }
            for (i, t) in transfers.iter().enumerate() {
                t.copy(
                    self,
                    cmd,
                    buffer.buffer,
                    extent,
                    out as u64,
                    false,
                    planes.map(|p| (p, if i == 0 { 0 } else { i + 1 })),
                );
            }
            if let Some(p) = planes {
                p.ownership(cmd, false);
            }
            let barrier = VkMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT | VK_ACCESS_2_SHADER_WRITE_BIT,
                dstStageMask: VK_PIPELINE_STAGE_2_HOST_BIT,
                dstAccessMask: VK_ACCESS_2_HOST_READ_BIT,
                ..zeroed()
            };
            let dep = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                memoryBarrierCount: 1,
                pMemoryBarriers: &barrier,
                ..zeroed()
            };
            (dev.cmd_pipeline_barrier2)(cmd, &dep);
            Ok(())
        };
        let mut trials = Vec::new();
        // The private inputs stay on the same queue. Each completed submission
        // restores all attachments from the original upload. The baseline is
        // always last, with its own cleared heap feedback and original samplers.
        if variants.is_empty() {
            let start = std::time::Instant::now();
            self.submit_one_shot(self.queue, |cmd| record(cmd, true, true, res.pipe))?;
            if planes.is_some() {
                tracing::info!(
                    cache_hit,
                    pipeline_us,
                    submit_us = start.elapsed().as_micros() as u64,
                    "Morfin: Vulkan mesh timing"
                );
            }
        }
        let mut footprints = Vec::new();
        for (i, variant) in variants.iter().enumerate() {
            let last = i + 1 == variants.len();
            variant.bind(self, set);
            self.submit_one_shot(self.queue, |cmd| {
                record(cmd, i == 0, last, variant.pipeline.unwrap_or(res.pipe))
            })?;
            if !last {
                let depth = d
                    .mesh_depth
                    .as_ref()
                    .ok_or_else(|| unsupported("missing probe depth"))?;
                let reference = reference.ok_or_else(|| unsupported("missing probe reference"))?;
                // SAFETY: the one-shot fence retired. All writes are coherent,
                // and the next submission has not been recorded yet.
                let pixels = unsafe { std::slice::from_raw_parts(buffer.mapped.add(out), n) };
                let stats = DrawReport::measure(
                    pixels,
                    &depth.previous,
                    reference,
                    d.size,
                    color_formats.len(),
                )
                .ok_or_else(|| unsupported("invalid probe attachment length"))?;
                if let Some(feedback) = &res.feedback {
                    // SAFETY: the submission is complete. Do not carry sampler
                    // faults or accessed resource bits into the next draw.
                    let bits = unsafe {
                        std::slice::from_raw_parts_mut(
                            feedback.mapped,
                            morfin_shader::indexed_abi::COMPACT_FEEDBACK_BYTES as usize,
                        )
                    };
                    footprints.push((variant.name, stats, bits.to_vec()));
                    bits.fill(0);
                }
            }
        }
        if shared.is_some() {
            return Ok(DrawReport {
                trials,
                access: None,
                default_table: false,
                pixels: Vec::new(),
                changed: 0,
                distinct: false,
                bytes: arena.bytes.len(),
            });
        }
        let pixels = if skip_readback {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(buffer.mapped.add(out), n) }.to_vec()
        };
        // Multi-target changes are counted separately for each plane by the caller.
        let changed = if gbuffer {
            0
        } else if let Some(depth) = &d.mesh_depth {
            pixels
                .chunks_exact(2)
                .zip(depth.previous.chunks_exact(2))
                .filter(|(a, b)| a != b)
                .count()
        } else {
            pixels
                .chunks_exact(texel)
                .filter(|p| p.iter().any(|v| *v != 0))
                .count()
        };
        let distinct = !gbuffer && pixels.chunks_exact(texel).any(|p| p != &pixels[..texel]);
        let access = res.feedback.as_ref().map(|buf| {
            // A changed sampling branch can touch an unbound view. Compare
            // only replays with the baseline's full validated footprint.
            for (name, stats, bits) in footprints {
                // SAFETY: coherent allocation, same fence and size as above.
                let baseline = unsafe { std::slice::from_raw_parts(buf.mapped, bits.len()) };
                if bits == baseline {
                    trials.push((name, stats));
                }
            }
            feedback_access(buf, &d.heaps)
        });
        let default_table = default_table
            || access
                .as_ref()
                .is_some_and(|a| a.invalid_sampler || !a.missing.is_empty());
        Ok(DrawReport {
            trials,
            access,
            default_table,
            pixels,
            changed,
            distinct,
            bytes: arena.bytes.len(),
        })
    }
}

fn feedback_access(buf: &VkBufferAlloc, heaps: &MaterialHeaps) -> HeapAccess {
    // SAFETY: coherent allocation, complete shader-to-host barrier and
    // submission fence. The bitset has one trailing sampler status word.
    let len = (COMPACT_VIEW_COUNT / 32) as usize;
    let words = unsafe { std::slice::from_raw_parts(buf.mapped.cast::<u32>(), len + 1) };
    let mut stats = HeapAccess {
        invalid_sampler: words[len] != 0,
        ..Default::default()
    };
    for (word, &bits) in words[..len].iter().enumerate() {
        let mut mask = bits;
        while mask != 0 {
            let index = word as u32 * 32 + mask.trailing_zeros();
            stats.views.push(index);
            if heaps.is_null_srv(index) {
                stats.explicit_nulls += 1;
            } else if !heaps.has_image(index) {
                stats.missing.push(index);
            }
            mask &= mask - 1;
        }
    }
    stats
}

/// The first command path supports read-only buffers. Reject any unexpected
/// descriptor binding even if a native resource record was incomplete.
const SAMPLED_1D: u32 = sampled_binding(NUM_F32, SDIM_1D);
const SAMPLED_2D: u32 = sampled_binding(NUM_F32, SDIM_2D);
const SAMPLED_3D: u32 = sampled_binding(NUM_F32, SDIM_3D);
const SAMPLED_ARRAY: u32 = sampled_binding(NUM_F32, SDIM_2D_ARRAY);
#[cfg(test)]
fn check_module(
    words: &[u32],
    image: bool,
    array: bool,
    sampler: bool,
    typed_defaults: bool,
) -> Result<bool, String> {
    inspect_module(
        words,
        Images {
            image,
            array,
            ..Images::default()
        },
        sampler,
        typed_defaults,
        |_, _| {},
    )
}

#[derive(Clone, Copy, Default)]
struct Images {
    line: bool,
    image: bool,
    volume: bool,
    array: bool,
    probe_array: bool,
}
fn inspect_module(
    words: &[u32],
    Images {
        line,
        image,
        volume,
        array,
        probe_array,
    }: Images,
    sampler: bool,
    typed_defaults: bool,
    mut record: impl FnMut(u32, bool),
) -> Result<bool, String> {
    let mut uses_default = false;
    if words.len() < 5 || words[0] != 0x07230203 {
        return Err("invalid SPIR-V".into());
    }
    let mut tail = &words[5..];
    while !tail.is_empty() {
        let n = (tail[0] >> 16) as usize;
        if n == 0 || n > tail.len() {
            return Err("invalid SPIR-V".into());
        }
        let op = tail[0] & 65535;
        // OpDecorate Binding/DescriptorSet, OpImageWrite and OpAtomic*.
        if op == 71 && n >= 4 && tail[2] == 33 {
            let bound = tail[3] == 0
                || (line && tail[3] == SAMPLED_1D)
                || (image && tail[3] == SAMPLED_2D)
                || (volume && tail[3] == SAMPLED_3D)
                || (array && tail[3] == SAMPLED_ARRAY)
                || (sampler && tail[3] == BINDING_SAMPLERS);
            // The recorder clears a separate 2D-array view in every slot.
            // Only feedback runs may use it to discover a missing index.
            // Flag the result so it can never win a live handoff.
            let placeholder = !bound
                && typed_defaults
                && (matches!(tail[3], SAMPLED_1D | BINDING_SAMPLERS)
                    || (probe_array && tail[3] == SAMPLED_ARRAY));
            record(tail[3], placeholder);
            if !bound {
                if placeholder {
                    uses_default = true;
                    tail = &tail[n..];
                    continue;
                }
                return Err(format!(
                    "unbound descriptor {} (image={image}, array={array}, sampler={sampler})",
                    tail[3]
                ));
            }
        }
        if (op == 71 && n >= 4 && tail[2] == 34 && tail[3] != 0) || matches!(op, 99 | 227..=242) {
            return Err(format!("unsupported storage or descriptor operation {op}"));
        }
        tail = &tail[n..];
    }
    Ok(uses_default)
}

/// Use the mesh replay specialization, including its narrower texture types.
/// Cache records identify the roots but not the actual views or their contents.
/// This is a resource audit, never proof that any pixels were rendered.
impl VkContext {
    pub fn inspect_mesh_material(
        &self,
        mesh: &[u8],
        pixel: &[u8],
    ) -> Result<(crate::vk::world::DrawProgram, String, bool), String> {
        let (inputs, plan) = mesh_material(mesh, pixel)?;
        let textures = inputs
            .iter()
            .filter(|i| i.kind == InputKind::Texture)
            .count();
        let program = self.translate_draw_profile(
            true,
            mesh,
            Some(pixel),
            &[],
            3,
            false,
            textures != 0 || !plan.views.is_empty(),
        )?;
        let samplers = program.geometry.literal_samplers.len()
            + program
                .pixel
                .as_ref()
                .map_or(0, |p| p.literal_samplers.len());
        let mut bindings = std::collections::BTreeSet::new();
        let mut issues = Vec::new();
        if inputs.len() > crate::vk::interop::MAX_MESH_INPUTS {
            issues.push("mesh input capacity exceeded".to_owned());
        }
        if textures >= LIVE_SLOTS as usize {
            issues.push("texture slot capacity exceeded".to_owned());
        }
        for (stage, words) in program.stages() {
            // A cache entry has no live subresource metadata. Even with all
            // image dimensions available, some declarations need a placeholder.
            if let Err(e) = inspect_module(
                words,
                Images {
                    image: textures != 0,
                    array: textures != 0,
                    ..Images::default()
                },
                samplers != 0 || plan.uses_samplers(),
                textures != 0,
                |binding, placeholder| {
                    bindings.insert(binding);
                    if placeholder {
                        let name = if binding == SAMPLED_1D {
                            "1D texture"
                        } else {
                            "sampler"
                        };
                        issues.push(format!("{stage:?} default {name} at binding {binding}"));
                    }
                },
            ) {
                issues.push(format!("{stage:?} {e}"));
            }
        }
        let details = if issues.is_empty() {
            "needs live views".to_owned()
        } else {
            issues.join(", ")
        };
        let summary = format!(
            "roots {} | textures {textures} | literal samplers {samplers} | heap roots {:?}/{:?} | view offsets {:?} | sampler slots {:?} indirect={} | bindings {bindings:?} | {details}",
            inputs.len(),
            plan.resource_word,
            plan.sampler_word,
            plan.views.iter().map(|r| r.offset).collect::<Vec<_>>(),
            plan.fixed,
            plan.indirect
        );
        Ok((program, summary, !issues.is_empty()))
    }
}

impl DirectDraw {
    /// Validate the actual translated shader before reserving geometry VRAM.
    /// Return true when the shader still needs fallback descriptors. A
    /// discovery draw can gather feedback, but must not join a real batch.
    pub fn material_needs_defaults(&self) -> Result<bool, String> {
        let ctx = self.textures.first().ok_or("missing material")?.context()?;
        if self.mesh_depth.is_none() || self.pixel.is_empty() {
            return Err("expected mesh material".into());
        }
        mesh_resources(&self.vertex, &self.pixel)?;
        let program = ctx.translate_draw_profile(
            true,
            &self.vertex,
            Some(&self.pixel),
            &self.layout,
            3,
            false,
            true,
        )?;
        self.check_bindings(&program)
    }
    fn check_bindings(&self, program: &crate::vk::world::DrawProgram) -> Result<bool, String> {
        let has = |dim| self.textures.iter().any(|t| sampled_dimension(t) == dim);
        let image = has(SDIM_2D);
        let array = has(SDIM_2D_ARRAY);
        let sampler = !self.heaps.samplers.is_empty()
            || !program.geometry.literal_samplers.is_empty()
            || program
                .pixel
                .as_ref()
                .is_some_and(|s| !s.literal_samplers.is_empty());
        let discovery = self.heaps.feedback && !image && array;
        let mut uses_default = self.heaps.incomplete
            || discovery
            || (self.heaps.sampler_holes && !self.heaps.feedback);
        for (_, words) in program.stages() {
            uses_default |= inspect_module(
                words,
                Images {
                    line: has(SDIM_1D),
                    image: image || discovery,
                    array,
                    volume: has(SDIM_3D),
                    probe_array: image && self.heaps.feedback,
                },
                sampler,
                self.mesh_depth.is_some() && !self.textures.is_empty(),
                |_, _| {},
            )?;
        }
        Ok(uses_default)
    }
}
#[cfg(test)]
fn test_packet(format: u32, code: Vec<u8>) -> DirectDraw {
    // SAFETY: blend disabled, write mask RGBA, no extension pointers.
    let attachment = VkPipelineColorBlendAttachmentState {
        colorWriteMask: 15,
        ..unsafe { zeroed() }
    };
    DirectDraw {
        mesh_depth: None,
        quad_mask: None,
        vertex: vec![],
        pixel: code,
        layout: vec![],
        state: FixedState {
            wireframe: false,
            conservative: false,
            cull: 0,
            front: 0,
            clamp: false,
            bias: [0.; 3],
            sample_mask: u32::MAX,
            alpha_coverage: false,
            depth_test: false,
            depth_write: false,
            compare: 0,
            bounds: false,
            stencil: false,
            faces: [[0; 7]; 2],
            attachments: vec![attachment],
        },
        format,
        size: [16, 16],
        viewport: DrawViewport {
            x: 0.,
            y: 0.,
            width: 16.,
            height: 16.,
            near: 0.,
            far: 1.,
            clip: [0, 0, 16, 16],
        },
        vertices: 3,
        instances: 1,
        first: 0,
        first_instance: 0,
        inputs: vec![],
        textures: vec![],
        heaps: MaterialHeaps::default(),
        render_scale: None,
        initial: None,
        vertex_buffers: vec![],
    }
}
#[cfg(test)]
#[path = "mesh_planes_test.rs"]
mod mesh_planes_test;

#[cfg(test)]
impl VkContext {
    /// Real Vulkan readback through the same viewport, mask, target format,
    /// pipeline linker and color export code as the live comparison.
    pub(in crate::vk) fn verify_quad_pixels(&self) -> Result<(), VkError> {
        use crate::vk::world::DrawProgram;
        use morfin_shader::{
            CompiledShader, ShaderOptions, spirv::ShaderStage, translate_gfx10_to_spirv,
        };
        // GFX10 v_mov_b32 v0,0.5 / v1,1.0 / v2,0 / exp mrt0 v0,v1,v2,v1.
        let code: Vec<_> = [
            0x7e00_02f0u32,
            0x7e02_02f2,
            0x7e04_0280,
            0xf800_180f,
            0x0102_0100,
            0xbf81_0000,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
        let ps = translate_gfx10_to_spirv(
            &code,
            &ShaderOptions {
                target: self.target,
                stage: ShaderStage::Pixel,
                wave64: false,
                ..ShaderOptions::default()
            },
        )
        .map_err(|e| VkError::InvalidArgument(e.to_string()))?;
        for format in [28, 29] {
            for hidden in 0u32..16 {
                let mask = (0..4).fold(0u64, |m, i| {
                    m | u64::from((hidden >> i) & 1 == 0) << (16 * i)
                });
                let mut packet = test_packet(format, code.clone());
                packet.quad_mask = Some(mask);
                packet.state.sample_mask = 0;
                let result =
                    self.draw_prepared(packet, None, None, &DeviceTextureHeap::new(self), |_| {
                        let mut arena = Arena {
                            bytes: vec![0; 4096],
                            push: [0; 64],
                        };
                        // Neither shader dereferences this sentinel. The upper
                        // word would hide every pixel if it overlapped QUAD_HIDDEN.
                        arena.bind_feedback(0xf_0000_1000)?;
                        let geometry = CompiledShader {
                            words: crate::vk::compose::vertex_spirv(),
                            stage: ShaderStage::Vertex,
                            entry_point: "main".to_owned(),
                            workgroup_size: [1; 3],
                            lds_dwords: 0,
                            uses_raw_desc: false,
                            uses_bvh64: false,
                            uses_demote: false,
                            wave64: false,
                            harness_points: vec![],
                            literal_samplers: vec![],
                        };
                        Ok((
                            arena,
                            DrawProgram {
                                geometry,
                                pixel: Some(ps.clone()),
                                per_sample: false,
                                written: 1,
                                rectangle: None,
                            },
                        ))
                    })?;
                // The first three vertices cover the lower-left triangle.
                // Skip the exact diagonal to avoid tie-breaking assumptions.
                for (i, pixel) in result.pixels.chunks_exact(4).enumerate() {
                    let (x, y) = (i % 16, i / 16);
                    if x == y {
                        continue;
                    }
                    let visible = x < y && hidden & (1 << ((x & 1) + 2 * (y & 1))) == 0;
                    let rgb = if format == 29 { 188u8 } else { 128u8 };
                    let expected = if visible { [rgb, 255, 0, 255] } else { [0; 4] };
                    if pixel[0].abs_diff(expected[0]) > u8::from(visible)
                        || pixel[1..] != expected[1..]
                    {
                        return Err(VkError::InvalidArgument(format!(
                            "quad {hidden:x} format {format} at {x},{y}: {pixel:?} expected {expected:?}"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audit_identifies_typed_defaults_without_relaxing_validation() {
        let mut words = vec![0x07230203, 0, 0, 0, 0];
        for binding in [SAMPLED_2D, SAMPLED_1D, BINDING_SAMPLERS] {
            words.extend([(4 << 16) | 71, 5, 33, binding]);
        }
        let mut seen = vec![];
        let images = Images {
            image: true,
            ..Images::default()
        };
        let audit = inspect_module(&words, images, false, true, |b, fallback| {
            seen.push((b, fallback))
        });
        assert_eq!(audit, Ok(true));
        assert_eq!(
            seen,
            [
                (SAMPLED_2D, false),
                (SAMPLED_1D, true),
                (BINDING_SAMPLERS, true)
            ]
        );
        assert_eq!(audit, check_module(&words, true, false, false, true));
        assert!(check_module(&words, true, false, false, false).is_err());
        words.extend([(4 << 16) | 71, 7, 33, 29]);
        assert!(inspect_module(&words, images, false, true, |_, _| {}).is_err());
    }

    #[test]
    fn array_discovery_never_counts_a_placeholder_as_a_bound_view() {
        let mut w = [0x07230203, 0, 0, 0, 0, (4 << 16) | 71, 5, 33, SAMPLED_ARRAY];
        let mut images = Images {
            image: true,
            ..Images::default()
        };
        assert!(inspect_module(&w, images, true, true, |_, _| {}).is_err());
        images.probe_array = true;
        assert!(inspect_module(&w, images, true, false, |_, _| {}).is_err());
        assert_eq!(inspect_module(&w, images, true, true, |_, _| {}), Ok(true));
        images.array = true;
        assert_eq!(inspect_module(&w, images, true, true, |_, _| {}), Ok(false));
        w[8] = SAMPLED_3D;
        assert!(inspect_module(&w, images, true, true, |_, _| {}).is_err());
    }

    #[test]
    fn reject_unknown_bindings() {
        let bindings_supported = |words: &[u32], image, array, sampler| {
            check_module(words, image, array, sampler, false).is_ok()
        };
        let mut w = vec![0x07230203, 0, 0, 0, 0, (4 << 16) | 71, 5, 33, 0];
        assert!(bindings_supported(&w, false, false, false));
        w[8] = SAMPLED_1D;
        assert!(check_module(&w, true, true, true, false).is_err());
        assert_eq!(check_module(&w, true, true, true, true), Ok(true));
        w[8] = SAMPLED_3D;
        assert!(check_module(&w, true, true, true, true).is_err());
        assert_eq!(
            inspect_module(
                &w,
                Images {
                    volume: true,
                    ..Images::default()
                },
                false,
                false,
                |_, _| {}
            ),
            Ok(false)
        );
        w[8] = 29;
        assert!(check_module(&w, true, true, true, true).is_err());
        w[8] = SAMPLED_ARRAY;
        assert!(!bindings_supported(&w, true, false, false));
        assert!(bindings_supported(&w, false, true, false));
        w[8] = 3;
        assert!(!bindings_supported(&w, false, false, false));
        assert!(bindings_supported(&w, true, false, false));
        w[8] = 1;
        assert!(!bindings_supported(&w, true, false, false));
        assert!(bindings_supported(&w, true, false, true));
        w[7] = 34;
        assert!(!bindings_supported(&w, true, false, true));
        w[5] = 0;
        assert!(!bindings_supported(&w, true, false, true));
    }
    #[test]
    fn shared_mesh_arguments_preserve_their_region_without_host_uploads() {
        let mut a = Arena {
            push: [0; 64],
            bytes: vec![0; 4096],
        };
        let mut shared = 0;
        for kind in [
            InputKind::RootBuffer,
            InputKind::Buffer,
            InputKind::Constants,
        ] {
            let region = (0x400000 + shared, 256);
            assert_eq!(
                a.mesh_input(kind, &[], Some(region), &mut shared).unwrap(),
                region
            );
        }
        assert_eq!(a.bytes.len(), 4096);
        let r = Some((0x400000, 256));
        assert!(
            a.mesh_input(InputKind::Inline, &[], r, &mut shared)
                .is_err()
        );
        assert!(
            a.mesh_input(InputKind::Texture, &[], r, &mut shared)
                .is_err()
        );
        assert!(
            a.mesh_input(InputKind::Constants, &[1], r, &mut shared)
                .is_err()
        );
        assert!(
            a.mesh_input(InputKind::RootBuffer, &[], Some((1, 4)), &mut shared)
                .is_err()
        );
        assert!(
            a.mesh_input(InputKind::Buffer, &[], Some((256, 0)), &mut shared)
                .is_err()
        );
        assert_eq!(
            a.mesh_input(InputKind::RootBuffer, &[1, 2, 3, 4], None, &mut shared)
                .unwrap(),
            (4096, 4)
        );
        assert_eq!(shared, 768);
        assert_eq!(&a.bytes[4096..], &[1, 2, 3, 4]);
    }

    #[test]
    fn separate_stencil_and_color_uploads_keep_all_planes_disjoint() {
        let extent = VkExtent3D {
            width: 1280,
            height: 720,
            depth: 1,
        };
        let mut image = PassImage {
            image: 0,
            aspect: VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT,
            offset: 0,
            layout: 0,
            stages: 0,
            access: 0,
        };
        let (ds, count) = image.regions(256, extent);
        let area = 1280 * 720;
        assert_eq!(count, 2);
        assert_eq!(ds[0].imageSubresource.aspectMask, VK_IMAGE_ASPECT_DEPTH_BIT);
        assert_eq!(
            ds[1].imageSubresource.aspectMask,
            VK_IMAGE_ASPECT_STENCIL_BIT
        );
        assert_eq!(ds[0].bufferOffset, 256);
        assert_eq!(ds[1].bufferOffset, 256 + 4 * area);
        image.aspect = VK_IMAGE_ASPECT_COLOR_BIT;
        for index in 0..6 {
            image.offset = (5 + 4 * index) * area;
            let (color, count) = image.regions(256, extent);
            assert_eq!(count, 1);
            assert_eq!(
                color[0].imageSubresource.aspectMask,
                VK_IMAGE_ASPECT_COLOR_BIT
            );
            assert_eq!(
                color[0].bufferOffset,
                ds[1].bufferOffset + (1 + 4 * index) * area
            );
        }
        assert_eq!(image.offset + 4 * area, 29 * area);
    }

    #[test]
    fn feedback_cannot_hide_quad_pixels() {
        for hidden in 0u32..16 {
            let mut arena = Arena {
                bytes: Vec::new(),
                push: [0; 64],
            };
            let mut mask = sample_mask::ALL;
            for lane in 0..4 {
                if hidden & (1 << lane) != 0 {
                    mask &= !(1u64 << (lane * 16));
                }
            }
            arena.bind_quad(mask, true, true).unwrap();
            // Nonzero bits in each half catch regressions on both dwords.
            let address = 0x0000_000f_1234_5000u64;
            arena.bind_feedback(address).unwrap();
            assert_eq!(
                arena.push[morfin_shader::spirv::QUAD_HIDDEN as usize],
                hidden
            );
            let i = morfin_shader::indexed_abi::COMPACT_FEEDBACK_PUSH as usize;
            assert_eq!(&arena.push[i..i + 2], &[0x1234_5000, 0xf]);
            assert!(arena.bind_feedback(address).is_err());
        }
        let mut a = Arena {
            bytes: Vec::new(),
            push: [0; 64],
        };
        assert!(a.bind_quad(0, false, true).is_err());
        assert!(a.bind_quad(0, true, false).is_err());
        assert!(a.bind_quad(sample_mask::ALL, false, false).is_ok());
    }
    #[test]
    fn rgb_tolerances_count_pixels_not_channels_and_ignore_alpha() {
        let mut c = ChannelComparison::default();
        for pair in [
            [0, 0, 0, 255],
            [1, 1, 1, 1],
            [0, 2, 0, 0],
            [3, 0, 0, 0],
            [0, 0, 4, 0],
            [5, 2, 1, 0],
        ] {
            c.observe(&[0; 4], &pair);
        }
        assert_eq!(c.total, 6);
        assert_eq!(c.rgb_bins, [1, 1, 1, 2, 1]);
        assert_eq!(c.errors, [3, 3, 3, 2]);
    }

    #[test]
    fn material_requires_color_and_an_exact_match_on_every_attachment() {
        let before = vec![0; 29 * 4];
        let mut draw = DrawReport {
            trials: vec![],
            access: None,
            default_table: false,
            pixels: before.clone(),
            changed: 0,
            distinct: false,
            bytes: 0,
        };
        let measure = |d: &DrawReport, r: &[u8]| d.compare_color(&before, r, [2, 2], 6).unwrap();
        assert!(!measure(&draw, &before).verified());
        draw.pixels[0] = 1;
        draw.pixels[16] = 255;
        assert!(!measure(&draw, &draw.pixels).verified());
        draw.pixels[20] = 31;
        draw.pixels[21] = 85;
        draw.pixels[115] = 2;
        let expected = draw.pixels.clone();
        let exact = measure(&draw, &expected);
        assert!(exact.verified());
        assert_eq!(exact.written, [1, 1, 1, 0, 0, 0, 0, 1]);
        draw.pixels[20] += 1;
        let near = measure(&draw, &expected);
        assert!(!near.verified());
        assert_eq!(near.peak_byte_delta, [0, 0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(near.common_writes, near.written);
        assert_eq!(near.common_errors, near.differences);
        draw.pixels[24] = 255;
        draw.pixels[115] = 0;
        let mixed = measure(&draw, &expected);
        assert_eq!(mixed.differences, [0, 0, 2, 0, 0, 0, 0, 1]);
        assert_eq!(mixed.common_writes, [1, 1, 1, 0, 0, 0, 0, 0]);
        assert_eq!(mixed.common_errors, [0, 0, 1, 0, 0, 0, 0, 0]);
        assert_eq!(mixed.common_peak, near.peak_byte_delta);
        assert_eq!(mixed.color_channels.len(), 6);
        let rgb = &mixed.color_channels[0];
        assert_eq!(rgb.total, 2);
        assert_eq!(rgb.abs, [256, 0, 0, 0]);
        assert_eq!(rgb.errors, [2, 0, 0, 0]);
        assert_eq!(rgb.worst_vk, [255, 0, 0, 0]);
        assert_eq!(mixed.color_channels[5].peak, [0, 0, 0, 2]);
        assert!(!mixed.verified());
        assert!(draw.compare_color(&before, &expected, [1, 4], 2).is_none());
        assert!(
            draw.compare_color(&before, &expected, [u32::MAX, u32::MAX], 6)
                .is_none()
        );
    }
    #[test]
    fn depth_match_requires_visible_writes() {
        let report = DrawReport {
            trials: vec![],
            access: None,
            default_table: false,
            pixels: vec![0, 0, 0xff, 1],
            changed: 1,
            bytes: 0,
            distinct: true,
        };
        let after = &report.pixels;
        let before = [0; 4];
        assert!(!report.compare_depth(after, after).unwrap().verified());
        let success = report.compare_depth(&before, after).unwrap();
        assert!(success.verified());
        assert_eq!(
            (success.host_changed, success.changed_union, success.pixels),
            (1, 1, 2)
        );
        let miss = report.compare_depth(&before, &[1, 0, 0, 2]).unwrap();
        assert!(!miss.verified());
        assert_eq!((miss.peak, miss.equal, miss.changed_union), (1, 0, 2));
        assert!(report.compare_depth(&before, &before[..2]).is_none());
        assert!(report.compare_depth(&[], &[]).is_none());
    }
    #[test]
    fn reject_invalid_viewport() {
        let mut v = DrawViewport {
            x: 0.,
            y: 0.,
            width: 100.,
            height: 90.,
            near: 0.,
            far: 1.,
            clip: [-10, 30, 200, 200],
        };
        assert_eq!(clip(v, [100, 90]).unwrap().extent.height, 60);
        v.width = f32::NAN;
        assert!(clip(v, [100, 90]).is_err());
    }
}
