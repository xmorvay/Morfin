//! Execute a title draw into a private attachment. No command is redirected
//! until the result has been compared with the same host draw.
use super::{FixedState, LIVE_SLOTS, Linker};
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
use pengvin_shader::{
    Container, HwStage,
    indexed_abi::{
        BINDING_SAMPLERS, NUM_F32, RuntimeGlobals, SDIM_2D, encode_image_handle, sampled_binding,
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
    Ok(inputs)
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
pub struct SampledImage {
    pub texture: crate::vk::interop::SceneTexture,
    pub extent: [u32; 2],
    pub base_mip: u32,
}
/// Isolated D16 replay. The initial depth belongs to this very draw, not a
/// previous frame. No write reaches the shared game target during validation.
pub struct MeshDepth {
    pub resident: Option<crate::vk::interop::MeshBuffer>,
    pub groups: u32,
    pub previous: Vec<u8>,
}
pub struct DirectDraw {
    pub mesh_depth: Option<MeshDepth>,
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
    pub render_scale: Option<f32>,
    /// Exact pre-draw state for partial color writes. Never use host output as input.
    pub initial: Option<crate::vk::interop::SceneTexture>,
    pub vertex_buffers: Vec<(u32, u32, Vec<u8>)>,
}
pub struct DrawReport {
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
impl DrawReport {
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
    fn add(&mut self, n: usize) -> Result<usize, VkError> {
        let base = self.bytes.len().next_multiple_of(256);
        if n == 0 || n > MAX || base + n > MAX {
            return Err(unsupported("draw allocation"));
        }
        self.bytes.resize(base + n, 0);
        Ok(base)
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
        let expected = if d.mesh_depth.is_some() {
            mesh_resources(&d.vertex, &d.pixel)
        } else {
            constants_and_buffers(&d.vertex, &d.pixel)
        }
        .map_err(VkError::InvalidArgument)?;
        if !expected.iter().copied().eq(d.inputs.iter().map(|v| v.0)) {
            return Err(unsupported("descriptor order"));
        }
        if d.textures.len() >= LIVE_SLOTS as usize
            || d.textures.len()
                != expected
                    .iter()
                    .filter(|i| i.kind == InputKind::Texture)
                    .count()
        {
            return Err(unsupported("sampled image count"));
        }
        let mut images = d.textures.iter().enumerate();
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
                        let va = a.put(bytes)?;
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
                let (index, tex) = images
                    .next()
                    .ok_or_else(|| unsupported("missing texture"))?;
                let shape = tex.texture.shape();
                if tex.base_mip > 14
                    || tex.extent.map(|x| (x >> tex.base_mip).max(1)) != [shape.width, shape.height]
                {
                    return Err(unsupported("sampled mip extent"));
                }
                let mut words =
                    encode_image_handle(SDIM_2D, NUM_F32, false, false, 1 + index as u32, 0);
                table::set_extent(&mut words, tex.extent, tex.base_mip);
                let dst = a.push[idx] as usize + 4 * input.offset;
                for (i, w) in words.into_iter().enumerate() {
                    a.bytes[dst + i * 4..dst + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
                }
                continue;
            }
            let (address, len) = if let Some((address, len)) = resident.and_then(|g| g.region(slot))
            {
                if input.kind != InputKind::Buffer || !bytes.is_empty() {
                    return Err(unsupported("invalid shared SRV"));
                }
                resident_bytes += u64::from(len);
                (address, len)
            } else {
                (a.put(bytes)?, bytes.len() as u32)
            };
            let desc = match input.kind {
                InputKind::Constants => buf::encode_cbv_vsharp(address, len),
                InputKind::Buffer if *stride == 0 => buf::encode_raw_buffer_vsharp(address, len),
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
        a.add(4096)?;
        Ok(a)
    }
}

struct Resources<'a> {
    ctx: &'a VkContext,
    heap: DeviceTextureHeap<'a>,
    target: Option<HeapImage>,
    view: VkImageView,
    pool: VkDescriptorPool,
    pipe: VkPipeline,
    samplers: Vec<VkSampler>,
    staging: Option<VkBufferAlloc>,
}
impl Drop for Resources<'_> {
    fn drop(&mut self) {
        let c = self.ctx;
        // SAFETY: submit_one_shot retires the command before this owner drops.
        unsafe {
            (c.dev.destroy_pipeline)(c.device, self.pipe, null());
            (c.dev.destroy_descriptor_pool)(c.device, self.pool, null());
            for sampler in self.samplers.drain(..) {
                (c.dev.destroy_sampler)(c.device, sampler, null());
            }
            (c.dev.destroy_image_view)(c.device, self.view, null());
        }
        if let Some(image) = self.target.take() {
            self.heap.destroy(image);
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

impl VkContext {
    pub(in crate::vk) fn draw_title(&self, d: DirectDraw) -> Result<DrawReport, VkError> {
        self.draw_title_into(d, None)
    }
    pub(in crate::vk) fn draw_title_into(
        &self,
        d: DirectDraw,
        shared: Option<&crate::vk::interop::NativeImage>,
    ) -> Result<DrawReport, VkError> {
        let [width, height] = d.size;
        let v = d.viewport;
        let mesh = d.mesh_depth.is_some();
        let dispatch = if let Some(depth) = &d.mesh_depth {
            if !self.mesh
                || shared.is_some()
                || d.initial.is_some()
                || d.format != 55
                || !d.layout.is_empty()
                || !d.vertex_buffers.is_empty()
                || !d.state.attachments.is_empty()
                || d.state.bounds
                || !d.state.depth_test
                || !d.state.depth_write
                || !(1..=65535).contains(&depth.groups)
                || u64::from(width) * u64::from(height) != (depth.previous.len() / 2) as u64
                || depth.previous.len() % 2 != 0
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
            || d.state.stencil
        {
            return Err(unsupported("direct draw state"));
        }
        let scissor = clip(v, d.size)?;
        let arena = Arena::new(&d)?;
        let mut program = self
            .translate_draw(
                mesh,
                &d.vertex,
                (!d.pixel.is_empty()).then_some(d.pixel.as_slice()),
                &d.layout,
                3,
                false,
            )
            .map_err(VkError::InvalidArgument)?;
        if !mesh && program.written & 1 == 0
            || program.stages().any(|(_, words)| {
                !bindings_supported(
                    words,
                    !d.textures.is_empty(),
                    !program.geometry.literal_samplers.is_empty()
                        || program
                            .pixel
                            .as_ref()
                            .is_some_and(|s| !s.literal_samplers.is_empty()),
                )
            })
        {
            return Err(unsupported("draw needs an unbound image or storage write"));
        }
        let link = Linker::new(self)?;
        let (format, aspect, layout, usage, stages, writes, reads) = if mesh {
            (
                VK_FORMAT_D16_UNORM,
                VK_IMAGE_ASPECT_DEPTH_BIT,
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
        let mut res = Resources {
            ctx: self,
            heap: DeviceTextureHeap::new(self),
            target: None,
            view: 0,
            pool: 0,
            pipe: 0,
            samplers: Vec::new(),
            staging: None,
        };
        res.pool = table::pool(self, LIVE_SLOTS)?;
        let set = table::allocate_set(self, res.pool, link.sets)?;
        for (index, image) in d.textures.iter().enumerate() {
            if !std::ptr::eq(self, image.texture.0.ctx) {
                return Err(unsupported("texture adapter"));
            }
            table::write_image(
                self,
                set,
                SAMPLED_2D,
                1 + index as u32,
                VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
                0,
                image.texture.0.default_view,
            );
        }
        for shader in std::iter::once(&mut program.geometry).chain(program.pixel.iter_mut()) {
            for lit in &shader.literal_samplers {
                let slot = LIVE_SLOTS + res.samplers.len() as u32;
                if slot >= table::sampler_slots(LIVE_SLOTS) || lit.compare {
                    return Err(unsupported("literal sampler"));
                }
                let mut fallback = false;
                let desc = crate::vk::draw_sampler::literal_sampler_desc(
                    lit.ssharp,
                    false,
                    |v| crate::vk::world_mip_bias(v.bias, v.min, v.mip, d.render_scale),
                    2.0,
                    false,
                    false,
                    |_| fallback = true,
                );
                if fallback || desc.unnormalized_coordinates {
                    return Err(unsupported("unsupported texture filter"));
                }
                let mut sampler = 0;
                // SAFETY: the descriptor owns no extension pointers. Resources retains the handle through completion.
                VkError::check("vkCreateSampler(title)", unsafe {
                    (self.dev.create_sampler)(
                        self.device,
                        &desc.to_vk_create_info(),
                        null(),
                        &mut sampler,
                    )
                })?;
                res.samplers.push(sampler);
                table::write_image(
                    self,
                    set,
                    BINDING_SAMPLERS,
                    slot,
                    VK_DESCRIPTOR_TYPE_SAMPLER,
                    sampler,
                    0,
                );
                *shader
                    .words
                    .get_mut(lit.word_offset)
                    .ok_or_else(|| unsupported("sampler relocation"))? = slot;
            }
        }
        let colors = [d.format];
        res.pipe = link.build(
            &program,
            if mesh { &[] } else { &colors },
            if mesh { 55 } else { 0 },
            1,
            3,
            d.state,
        )?;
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
        let (image, view) = if let Some(output) = shared.or(initial) {
            if !std::ptr::eq(self, output.ctx)
                || output.format_info.vk_format != format
                || output.desc.width != width
                || output.desc.height != height
            {
                return Err(unsupported("shared attachment format"));
            }
            (output.image, output.default_view)
        } else {
            let target = res.target.insert(res.heap.create(&VkImageCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                imageType: VK_IMAGE_TYPE_2D,
                format,
                extent,
                mipLevels: 1,
                arrayLayers: 1,
                samples: VK_SAMPLE_COUNT_1_BIT,
                usage: usage | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                ..unsafe { zeroed() }
            })?);
            let image = target.image;
            let info = VkImageViewCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                image,
                viewType: VK_IMAGE_VIEW_TYPE_2D,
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
            VkError::check("vkCreateImageView(title)", unsafe {
                (dev.create_image_view)(self.device, &info, null(), &mut res.view)
            })?;
            (image, res.view)
        };
        let n = width as usize * height as usize * texel;
        let base = 256usize;
        let out = (base + arena.bytes.len()).next_multiple_of(256);
        let upload = (out + n).next_multiple_of(256);
        let buffer = res.staging.insert(self.create_shared_buffer(
            (if shared.is_some() {
                out
            } else if mesh {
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
        )?);
        if buffer.mapped.is_null() || buffer.device_address == 0 {
            return Err(unsupported("native draw upload"));
        }
        let resident = d.mesh_depth.as_ref().and_then(|m| m.resident.as_ref());
        let (arena_gpu_va, space_size) = match resident {
            Some(buf) => buf
                .limits(self, arena.bytes.len())
                .ok_or_else(|| unsupported("shared mesh layout"))?,
            None => (
                buffer.device_address + base as u64,
                arena.bytes.len() as u64,
            ),
        };
        let globals = RuntimeGlobals {
            arena_gpu_va,
            space_size,
            ..Default::default()
        };
        // SAFETY: global header, relocated guest data and result never overlap.
        unsafe {
            if let Some(depth) = &d.mesh_depth {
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
        self.submit_one_shot(self.queue, |cmd| unsafe {
            if let Some(gpu) = resident {
                gpu.acquire(cmd, buffer.buffer, base as u64, arena.bytes.len() as u64);
            }
            let textures = |acquire| {
                if !d.textures.is_empty() {
                    crate::vk::interop::Presenter::transfer_for(
                        self,
                        cmd,
                        d.textures.iter().map(|t| &t.texture.0),
                        acquire,
                        false,
                    );
                }
            };
            textures(true);
            if let Some(existing) = initial {
                crate::vk::interop::Presenter::transfer_for(
                    self,
                    cmd,
                    std::iter::once(existing),
                    true,
                    false,
                );
            }
            let (previous, src_stage, src_access) = if mesh {
                cmd_transition_image(
                    self,
                    cmd,
                    image,
                    aspect,
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    0,
                    0,
                    VK_PIPELINE_STAGE_2_COPY_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                );
                let region = VkBufferImageCopy2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                    bufferOffset: upload as u64,
                    imageSubresource: VkImageSubresourceLayers {
                        aspectMask: aspect,
                        mipLevel: 0,
                        baseArrayLayer: 0,
                        layerCount: 1,
                    },
                    imageExtent: extent,
                    ..zeroed()
                };
                let copy = VkCopyBufferToImageInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                    srcBuffer: buffer.buffer,
                    dstImage: image,
                    dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    regionCount: 1,
                    pRegions: &region,
                    ..zeroed()
                };
                (dev.cmd_copy_buffer_to_image2)(cmd, &copy);
                (
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    VK_PIPELINE_STAGE_2_COPY_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                )
            } else if initial.is_some() {
                (
                    VK_IMAGE_LAYOUT_GENERAL,
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    0,
                )
            } else {
                (VK_IMAGE_LAYOUT_UNDEFINED, 0, 0)
            };
            cmd_transition_image(
                self,
                cmd,
                image,
                aspect,
                previous,
                layout,
                src_stage,
                src_access,
                stages,
                writes | reads,
            );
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
                colorAttachmentCount: u32::from(!mesh),
                pColorAttachments: if mesh { null() } else { &color },
                pDepthAttachment: if mesh { &color } else { null() },
                ..zeroed()
            };
            (dev.cmd_begin_rendering)(cmd, &rendering);
            (dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, res.pipe);
            table::bind(self, set, cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, link.layout);
            (dev.cmd_set_viewport)(cmd, 0, 1, &viewport);
            (dev.cmd_set_scissor)(cmd, 0, 1, &scissor);
            (dev.cmd_push_constants)(
                cmd,
                link.layout,
                VK_SHADER_STAGE_ALL,
                0,
                256,
                arena.push.as_ptr().cast(),
            );
            if let Some((dispatch, groups)) = dispatch {
                dispatch(cmd, groups, 1, 1);
            } else {
                (dev.cmd_draw)(cmd, d.vertices, d.instances, d.first, d.first_instance);
            }
            (dev.cmd_end_rendering)(cmd);
            textures(false);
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
            cmd_transition_image(
                self,
                cmd,
                image,
                aspect,
                layout,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                stages,
                writes,
                VK_PIPELINE_STAGE_2_COPY_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT,
            );
            let region = VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                bufferOffset: out as u64,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: aspect,
                    mipLevel: 0,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
                imageExtent: extent,
                ..zeroed()
            };
            let copy = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                srcImage: image,
                srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                dstBuffer: buffer.buffer,
                regionCount: 1,
                pRegions: &region,
                ..zeroed()
            };
            (dev.cmd_copy_image_to_buffer2)(cmd, &copy);
            let barrier = VkMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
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
        })?;
        if shared.is_some() {
            return Ok(DrawReport {
                pixels: Vec::new(),
                changed: 0,
                distinct: false,
                bytes: arena.bytes.len(),
            });
        }
        let pixels = unsafe { std::slice::from_raw_parts(buffer.mapped.add(out), n) }.to_vec();
        let changed = if let Some(depth) = &d.mesh_depth {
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
        let distinct = pixels.chunks_exact(texel).any(|p| p != &pixels[..texel]);
        Ok(DrawReport {
            pixels,
            changed,
            distinct,
            bytes: arena.bytes.len(),
        })
    }
}

/// The first command path supports read-only buffers. Reject any unexpected
/// descriptor binding even if a native resource record was incomplete.
const SAMPLED_2D: u32 = sampled_binding(NUM_F32, SDIM_2D);
fn bindings_supported(words: &[u32], image: bool, sampler: bool) -> bool {
    if words.len() < 5 || words[0] != 0x07230203 {
        return false;
    }
    let mut tail = &words[5..];
    while !tail.is_empty() {
        let n = (tail[0] >> 16) as usize;
        if n == 0 || n > tail.len() {
            return false;
        }
        let op = tail[0] & 65535;
        // OpDecorate Binding/DescriptorSet, OpImageWrite and OpAtomic*.
        if op == 71
            && n >= 4
            && tail[2] == 33
            && !(tail[3] == 0
                || (image && tail[3] == SAMPLED_2D)
                || (sampler && tail[3] == BINDING_SAMPLERS))
        {
            return false;
        }
        if (op == 71 && n >= 4 && tail[2] == 34 && tail[3] != 0) || matches!(op, 99 | 227..=242) {
            return false;
        }
        tail = &tail[n..];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_unknown_bindings() {
        let mut w = vec![0x07230203, 0, 0, 0, 0, (4 << 16) | 71, 5, 33, 0];
        assert!(bindings_supported(&w, false, false));
        w[8] = 3;
        assert!(!bindings_supported(&w, false, false));
        assert!(bindings_supported(&w, true, false));
        w[8] = 1;
        assert!(!bindings_supported(&w, true, false));
        assert!(bindings_supported(&w, true, true));
        w[7] = 34;
        assert!(!bindings_supported(&w, true, true));
        w[5] = 0;
        assert!(!bindings_supported(&w, true, true));
    }
    #[test]
    fn depth_match_requires_visible_writes() {
        let report = DrawReport {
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
