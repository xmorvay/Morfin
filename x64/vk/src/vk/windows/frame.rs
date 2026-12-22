//! One ordered Vulkan geometry pass. Inputs may come from a title capture,
//! but never include a pre-rendered color, depth, or stencil plane.
use super::*;
use crate::vk::win_surface::FrameDisplay;

type Dispatch = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32);
pub(super) struct Command {
    pub(super) layout: VkPipelineLayout,
    pub(super) set: VkDescriptorSet,
    pub(super) viewport: VkViewport,
    pub(super) scissor: VkRect2D,
    pub(super) push: [u32; 64],
    pub(super) dispatch: Option<(Dispatch, u32)>,
    pub(super) vertex: [u32; 4],
}
impl Command {
    pub(super) fn record(
        &self,
        ctx: &VkContext,
        cmd: VkCommandBuffer,
        pipeline: VkPipeline,
        previous: Option<(VkPipeline, &[u32; 64])>,
    ) {
        let dev = &ctx.dev;
        // SAFETY: the caller keeps the layout, descriptor pool, resources and
        // pipeline alive through the submission fence.
        unsafe {
            if previous.is_none_or(|(last, _)| last != pipeline) {
                (dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
            }
            table::bind(
                ctx,
                self.set,
                cmd,
                VK_PIPELINE_BIND_POINT_GRAPHICS,
                self.layout,
            );
            (dev.cmd_set_viewport)(cmd, 0, 1, &self.viewport);
            (dev.cmd_set_scissor)(cmd, 0, 1, &self.scissor);
            // Every participating Linker uses the same 256-byte range for
            // all stages. The first draw of each command buffer initializes
            // it, even on a pipeline cache hit. No state crosses a submit.
            let span = match previous {
                None => Some((0, 63)),
                Some((_, words)) => draw_words::push_diff_range(words, 256, &self.push, 256),
            };
            if let Some((first, last)) = span {
                (dev.cmd_push_constants)(
                    cmd,
                    self.layout,
                    VK_SHADER_STAGE_ALL,
                    first * 4,
                    (last - first + 1) * 4,
                    self.push[first as usize..].as_ptr().cast(),
                );
            }
            if let Some((dispatch, groups)) = self.dispatch {
                let [x, y, z] = draw_words::console_mesh_groups(groups, 1, 1);
                dispatch(cmd, x, y, z);
            } else {
                (dev.cmd_draw)(
                    cmd,
                    self.vertex[0],
                    self.vertex[1],
                    self.vertex[2],
                    self.vertex[3],
                );
            }
        }
    }
}
pub(super) struct Lease<'a> {
    pub(super) command: Command,
    pub(super) res: Resources<'a>,
    pub(super) _layout: Linker<'a>,
    pub(super) _geometry: Option<MeshDepth>,
    pub(super) _textures: Vec<SampledImage>,
    pub(super) heaps: MaterialHeaps,
}
pub(super) struct Recording<'a> {
    pub(super) cmd: VkCommandBuffer,
    pub(super) draws: Vec<Lease<'a>>,
    pub(super) geometry: Option<frame_geometry::Address>,
}

/// The output is the first material attachment, before lighting/postprocessing.
/// A diagnostic copy is optional and never used as the presentation source.
pub struct FrameReport {
    pub size: [u32; 2],
    pub commands: usize,
    pub texture_bytes: u64,
    pub texture_count: usize,
    pub texture_regions: usize,
    pub geometry_pages: u64,
    pub copied_geometry: u64,
    pub rejected: Vec<(usize, String)>,
    pub missing_views: usize,
    pub bad_samplers: usize,
    pub rgba: Option<Vec<u8>>,
}

struct Targets<'a> {
    storage: Resources<'a>,
    size: [u32; 2],
    depth: (VkImage, VkImageView),
    colors: Vec<(VkImage, VkImageView)>,
    primary: u32,
    alternate: Option<[(VkImage, VkImageView); 2]>,
    clear: f32,
}
fn validate(draws: &[DirectDraw]) -> Result<([u32; 2], f32), VkError> {
    let first = draws
        .first()
        .ok_or_else(|| unsupported("empty Vulkan frame"))?;
    let [w, h] = first.size;
    let depth = first
        .mesh_depth
        .as_ref()
        .ok_or_else(|| unsupported("missing frame depth"))?;
    if w == 0
        || h == 0
        || w > 4096
        || h > 4096
        || w * h > 2097152
        || !matches!(depth.colors.as_slice(), [29, 28, 28, 28, 28 | 34, 28])
    {
        return Err(unsupported("frame G-buffer shape"));
    }
    let mut clear = None;
    for d in draws {
        let Some(m) = &d.mesh_depth else {
            return Err(unsupported("frame requires mesh programs"));
        };
        if d.size != first.size
            || d.format != 20
            || !matches!(m.colors.as_slice(), [29, 28, 28, 28, 28 | 34, 28])
            || !m.previous.is_empty()
            || m.planes.is_some()
            || !m.following.is_empty()
            || d.initial.is_some()
            || m.resident.as_ref().is_some_and(|r| !r.standalone())
        {
            return Err(unsupported("mixed targets or imported frame contents"));
        }
        let value = match d.state.compare {
            1 | 3 => Some(1.0),
            4 | 6 => Some(0.0),
            2 | 7 => None,
            _ => return Err(unsupported("frame depth comparison")),
        };
        if let Some(v) = value {
            if clear.replace(v).is_some_and(|c| c != v) {
                return Err(unsupported("mixed depth directions"));
            }
        }
    }
    Ok((
        first.size,
        clear.ok_or_else(|| unsupported("frame needs a depth-producing pass"))?,
    ))
}
impl<'a> Targets<'a> {
    fn new(
        ctx: &'a VkContext,
        heap: &'a DeviceTextureHeap<'a>,
        draws: &[DirectDraw],
        read: bool,
    ) -> Result<Self, VkError> {
        let (size, clear) = validate(draws)?;
        let [width, height] = size;
        let extent = VkExtent3D {
            width,
            height,
            depth: 1,
        };
        let mut storage = Resources::new(ctx, heap);
        let depth = storage.attachment(
            VK_FORMAT_D32_SFLOAT_S8_UINT,
            VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT,
            extent,
            VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT,
        )?;
        let mut colors = Vec::new();
        let support = formats::FormatSupport::probe(&ctx.inst.fns, ctx.physical, true);
        for &fmt in &draws[0].mesh_depth.as_ref().unwrap().colors {
            let format = formats::rtv_vk_format_for(fmt, support)
                .ok_or_else(|| unsupported("frame target format"))?;
            colors.push(storage.attachment(
                format,
                VK_IMAGE_ASPECT_COLOR_BIT,
                extent,
                VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT,
            )?);
        }
        // Both layouts keep the same material, depth and stencil planes.
        // The last two slots are private to each layout. The final one
        // is RGBA8 in both layouts but not the same image.
        let primary = draws[0].mesh_depth.as_ref().unwrap().colors[4];
        let alternate = if let Some(fmt) = draws
            .iter()
            .filter_map(|d| d.mesh_depth.as_ref().map(|m| m.colors[4]))
            .find(|&v| v != primary)
        {
            let mut allocate = |id| {
                storage.attachment(
                    formats::rtv_vk_format_for(id, support)
                        .ok_or_else(|| unsupported("frame auxiliary format"))?,
                    VK_IMAGE_ASPECT_COLOR_BIT,
                    extent,
                    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT,
                )
            };
            Some([allocate(fmt)?, allocate(28)?])
        } else {
            None
        };
        if read {
            storage.staging = Some(ctx.shared_buffer_preferring(
                u64::from(width) * u64::from(height) * 4,
                VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                false,
                VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
            )?);
            if storage.staging.as_ref().unwrap().mapped.is_null() {
                return Err(unsupported("frame readback"));
            }
        }
        Ok(Self {
            storage,
            size,
            depth,
            colors,
            primary,
            alternate,
            clear,
        })
    }

    fn encode(&self, recording: &Recording<'_>) -> Result<(VkImage, [u32; 2]), VkError> {
        let ctx = self.storage.ctx;
        let cmd = recording.cmd;
        let [width, height] = self.size;
        let attachment = |(image, view), depth: bool, load: bool| {
            let (aspect, layout, stages, access) = if depth {
                (
                    VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT,
                    VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT
                        | VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT,
                )
            } else {
                (
                    VK_IMAGE_ASPECT_COLOR_BIT,
                    VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                    VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                    VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
                )
            };
            // LOAD follows a STORE in this command buffer. Order all writes,
            // including depth and stencil, across rendering boundaries.
            unsafe {
                cmd_transition_image(
                    ctx,
                    cmd,
                    image,
                    aspect,
                    if load {
                        layout
                    } else {
                        VK_IMAGE_LAYOUT_UNDEFINED
                    },
                    layout,
                    if load { stages } else { 0 },
                    if load { access } else { 0 },
                    stages,
                    access,
                );
                VkRenderingAttachmentInfo {
                    sType: VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
                    imageView: view,
                    imageLayout: layout,
                    loadOp: if load {
                        VK_ATTACHMENT_LOAD_OP_LOAD
                    } else {
                        VK_ATTACHMENT_LOAD_OP_CLEAR
                    },
                    storeOp: VK_ATTACHMENT_STORE_OP_STORE,
                    clearValue: VkClearValue {
                        color: if depth {
                            [self.clear, 0., 0., 0.]
                        } else {
                            [0.; 4]
                        },
                    },
                    ..zeroed()
                }
            }
        };
        let format = |d: &Lease<'_>| d._geometry.as_ref().unwrap().colors[4];
        let mut used = [false; 2];
        for group in recording.draws.chunk_by(|a, b| format(a) == format(b)) {
            let alt = usize::from(format(&group[0]) != self.primary);
            let resume = used[0] || used[1];
            let colors: Vec<_> = self
                .colors
                .iter()
                .enumerate()
                .map(|(i, &c)| {
                    let target = if i >= 4 && alt == 1 {
                        self.alternate.unwrap()[i - 4]
                    } else {
                        c
                    };
                    attachment(target, false, if i >= 4 { used[alt] } else { resume })
                })
                .collect();
            let depth = attachment(self.depth, true, resume);
            used[alt] = true;
            let info = VkRenderingInfo {
                sType: VK_STRUCTURE_TYPE_RENDERING_INFO,
                renderArea: VkRect2D {
                    offset: VkOffset2D { x: 0, y: 0 },
                    extent: VkExtent2D { width, height },
                },
                layerCount: 1,
                colorAttachmentCount: colors.len() as u32,
                pColorAttachments: colors.as_ptr(),
                pDepthAttachment: &depth,
                pStencilAttachment: &depth,
                ..unsafe { zeroed() }
            };
            // SAFETY: attachments and leases are owned outside submit_one_shot.
            // They are released only after the single submission fence has retired.
            unsafe {
                (ctx.dev.cmd_begin_rendering)(cmd, &info);
                let mut previous = None;
                for lease in group {
                    lease.command.record(ctx, cmd, lease.res.pipe, previous);
                    previous = Some((lease.res.pipe, &lease.command.push));
                }
                (ctx.dev.cmd_end_rendering)(cmd);
            }
        }
        // SAFETY: the shared material attachment has been stored by the last group.
        unsafe {
            // These immutable snapshots retire on the Vulkan fence. No
            // subsequent D3D12 consumer needs ownership or a return copy.
            let image = self.colors[0].0;
            cmd_transition_image(
                ctx,
                cmd,
                image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT,
            );
            if let Some(out) = &self.storage.staging {
                let region = VkBufferImageCopy2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                    imageSubresource: VkImageSubresourceLayers {
                        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                        mipLevel: 0,
                        baseArrayLayer: 0,
                        layerCount: 1,
                    },
                    imageExtent: VkExtent3D {
                        width,
                        height,
                        depth: 1,
                    },
                    ..zeroed()
                };
                let copy = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    srcImage: image,
                    srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    dstBuffer: out.buffer,
                    regionCount: 1,
                    pRegions: &region,
                    ..zeroed()
                };
                (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy);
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
            (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
            Ok((image, self.size))
        }
    }
}
impl VkContext {
    pub(in crate::vk) fn frame_geometry(
        &self,
        draws: Vec<DirectDraw>,
        read: bool,
        visible: bool,
    ) -> Result<FrameReport, VkError> {
        self.frame_with(draws, read, visible, |d| self.prepare_draw(d))
    }
    pub(super) fn frame_with(
        &self,
        draws: Vec<DirectDraw>,
        read: bool,
        visible: bool,
        prepare: impl Fn(&DirectDraw) -> Result<(Arena, crate::vk::world::DrawProgram), VkError>,
    ) -> Result<FrameReport, VkError> {
        let heap = DeviceTextureHeap::new(self);
        let targets = Targets::new(self, &heap, &draws, read)?;
        let mut draws = draws;
        // Resolve shader-relative offsets while the host ranges are pinned.
        // Only the packed parameters and SPIR-V survive into recording.
        let prepared: Vec<_> = draws
            .iter()
            .map(|draw| {
                let (arena, program) = prepare(draw)?;
                // Validate the private window before the sparse upload. A large
                // table must not invalidate unrelated packets in the same pass.
                if let Some(source) = draw.mesh_depth.as_ref().and_then(|m| m.resident.as_ref())
                    && source.limits(self, arena.bytes.len()).is_none()
                {
                    return Err(unsupported("frame argument range"));
                }
                Ok((arena, program))
            })
            .collect();
        let sizes: Vec<_> = prepared
            .iter()
            .map(|r| r.as_ref().map_or(0, |(a, _)| a.bytes.len()))
            .collect();
        let geometry = frame_geometry::Geometry::upload(self, &mut draws, &sizes)?;
        let textures = frame_textures::FrameTextures::upload(self, &heap, &mut draws)?;
        let mut display = FrameDisplay::new(self, visible, targets.size)?;
        let mut recording = Recording {
            cmd: Default::default(),
            draws: Vec::with_capacity(draws.len()),
            geometry: None,
        };
        if !display.pump() {
            return Err(unsupported("closed Vulkan display"));
        }
        let mut rejected = Vec::new();
        display.render(|cmd| {
            recording.cmd = cmd;
            for (index, (d, program)) in draws.into_iter().zip(prepared).enumerate() {
                recording.geometry = geometry.addresses[index];
                let program = std::cell::Cell::new(Some(program));
                // sequence validates the complete packet before emitting its
                // first command. Device failures always abort the submission.
                match self.sequence(
                    d,
                    vec![],
                    None,
                    None,
                    &heap,
                    Some(&mut recording),
                    &|_| {
                        program
                            .take()
                            .ok_or_else(|| unsupported("repeated frame preparation"))?
                    },
                    &|_, _| {},
                ) {
                    Ok(_) => (),
                    Err(e @ (VkError::InvalidArgument(_) | VkError::Unsupported(_))) => {
                        rejected.push((index, e.to_string()))
                    }
                    Err(e) => return Err(e),
                }
            }
            if recording.draws.is_empty() {
                return Err(unsupported(&format!(
                    "no recordable geometry: {:?}",
                    rejected.first()
                )));
            }
            targets.encode(&recording)
        })?;
        let mut missing_views = 0;
        let mut bad_samplers = 0;
        for d in &recording.draws {
            if let Some(buf) = &d.res.feedback {
                let a = feedback_access(buf, &d.heaps);
                missing_views += a.missing.len();
                bad_samplers += usize::from(a.invalid_sampler);
            }
        }
        let rgba = targets.storage.staging.as_ref().map(|buf| {
            // SAFETY: optional coherent memory is mapped, bounded and fence-complete.
            unsafe {
                std::slice::from_raw_parts(
                    buf.mapped,
                    targets.size[0] as usize * targets.size[1] as usize * 4,
                )
                .to_vec()
            }
        });
        let commands = recording.draws.len();
        let size = targets.size;
        let geometry_pages = geometry.resident;
        let copied_geometry = geometry.copied;
        drop(recording);
        let (texture_bytes, texture_count, texture_regions) =
            (textures.bytes, textures.count, textures.copies);
        drop(textures);
        drop(geometry);
        drop(targets);
        drop(heap);
        if visible {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while std::time::Instant::now() < until && display.pump() {
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
        }
        Ok(FrameReport {
            texture_bytes,
            texture_count,
            texture_regions,
            geometry_pages,
            copied_geometry,
            rejected,
            size,
            commands,
            missing_views,
            bad_samplers,
            rgba,
        })
    }
}
