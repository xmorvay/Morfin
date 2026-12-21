//! A bounded, off-screen first indexed draw. The texture stays in VRAM. Only
//! retired geometry is mapped for range checks and for framing without the
//! title's per-instance view constants. No writes to the title's render targets.
use super::{Composer, PUSH_STAGES};
use crate::vk::{
    VkContext, VkError,
    barriers::cmd_transition_image,
    context::VkBufferAlloc,
    ffi::*,
    texture_heap::{DeviceTextureHeap, HeapImage},
};
use std::ptr::null;

const SIDE: u32 = 256;
const TARGET: VkFormat = VK_FORMAT_R8G8B8A8_UNORM;
const OUTPUT: usize = SIDE as usize * SIDE as usize * 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VertexLayout {
    PositionUv { uv: u32 },
    // Volume meshes have no material UVs. The lighting pass samples
    // screen-space inputs at the projected position.
    VolumeHalf4,
}

pub struct Geometry<'a> {
    pub vertices: &'a [u8],
    pub indices: &'a [u8],
    pub stride: u32,
    pub layout: VertexLayout,
    pub base: i32,
    pub wide: bool,
}

#[derive(Debug)]
pub struct SceneReport {
    pub triangles: u32,
    pub covered: usize,
    pub rgb_min: [u8; 3],
    pub rgb_max: [u8; 3],
    pub target_bytes: u64,
    pub depth_range: [f32; 2],
    pub reused: bool,
    pub geometry_upload_bytes: usize,
}

struct Fit {
    count: u32,
    view: [[f32; 4]; 3],
}

impl Geometry<'_> {
    fn fit(&self) -> Result<Fit, String> {
        let stride = self.stride as usize;
        let size = if self.wide { 4 } else { 2 };
        let valid = match self.layout {
            VertexLayout::PositionUv { uv } => {
                (20..=256).contains(&stride)
                    && stride % 4 == 0
                    && uv >= 12
                    && uv % 4 == 0
                    && uv as usize + 8 <= stride
            }
            VertexLayout::VolumeHalf4 => stride == 8,
        };
        if !valid
            || self.vertices.len() > 4 * 1024 * 1024
            || self.indices.is_empty()
            || self.indices.len() > 1024 * 1024
            || self.indices.len() % (3 * size) != 0
        {
            return Err("unsupported indexed geometry".into());
        }
        let mut low = [f32::INFINITY; 3];
        let mut high = [f32::NEG_INFINITY; 3];
        for chunk in self.indices.chunks_exact(size) {
            let index = if self.wide {
                u32::from_le_bytes(chunk.try_into().unwrap())
            } else {
                u16::from_le_bytes(chunk.try_into().unwrap()) as u32
            };
            let i = index
                .checked_add_signed(self.base)
                .ok_or("invalid base vertex")? as usize;
            if i >= self.vertices.len() / stride {
                return Err("vertex outside binding".into());
            }
            let v = &self.vertices[i * stride..][..stride];
            let read = |p: usize| f32::from_le_bytes(v[p..p + 4].try_into().unwrap());
            for axis in 0..3 {
                let a = match self.layout {
                    VertexLayout::PositionUv { .. } => read(4 * axis),
                    VertexLayout::VolumeHalf4 => {
                        pengvin_shader::gfx10::exec::num::f16_to_f32(u16::from_le_bytes([
                            v[2 * axis],
                            v[2 * axis + 1],
                        ]))
                    }
                };
                if !a.is_finite() || a.abs() > 1e8 {
                    return Err("invalid position".into());
                }
                low[axis] = low[axis].min(a);
                high[axis] = high[axis].max(a);
            }
            if let VertexLayout::PositionUv { uv } = self.layout
                && !(0..2).all(|j| read(uv as usize + 4 * j).is_finite())
            {
                return Err("invalid uv".into());
            }
        }
        let extent = |i: usize| high[i] - low[i];
        let mut axes = [0, 1, 2];
        axes.sort_by(|a, b| extent(*b).total_cmp(&extent(*a)));
        if extent(axes[1]) < 1e-8 {
            return Err("collapsed mesh".into());
        }
        let scale = 1.9 / extent(axes[0]);
        let view = [0, 1, 2].map(|i| {
            let axis = axes[i];
            let mut row = [0.; 4];
            if i == 2 {
                row[axis] = if extent(axis) > 1e-6 {
                    0.9 / extent(axis)
                } else {
                    0.
                };
                row[3] = 0.5 - 0.5 * (low[axis] + high[axis]) * row[axis];
                return row;
            }
            row[axis] = scale;
            row[3] = -0.5 * (low[axis] + high[axis]) * scale;
            row
        });
        Ok(Fit {
            count: (self.indices.len() / size) as u32,
            view,
        })
    }
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}
fn error(e: VkError) -> String {
    e.to_string()
}

impl Composer {
    fn mesh_pipeline(&self, g: &Geometry<'_>) -> Result<VkPipeline, VkError> {
        let (shader, attrib): (&[u8], &[[u32; 4]]) = match g.layout {
            VertexLayout::PositionUv { uv } => (
                include_bytes!("scene.vert.spv"),
                &[
                    [0, 0, VK_FORMAT_R32G32B32_SFLOAT as u32, 0],
                    [1, 0, VK_FORMAT_R32G32_SFLOAT as u32, uv],
                ],
            ),
            VertexLayout::VolumeHalf4 => (
                include_bytes!("volume.vert.spv"),
                &[[0, 0, VK_FORMAT_R16G16B16A16_SFLOAT as u32, 0]],
            ),
        };
        let vertex = self.module(&words(shader))?;
        let result = (|| {
            let fragment = self.module(&words(include_bytes!("scene.frag.spv")))?;
            let binding = [0, g.stride, 0];
            let pipeline =
                self.pipeline_input(vertex, fragment, false, TARGET, Some((&binding, attrib)), None);
            unsafe { (self.ctx.dev.destroy_shader_module)(self.ctx.device, fragment, null()) };
            pipeline
        })();
        unsafe { (self.ctx.dev.destroy_shader_module)(self.ctx.device, vertex, null()) };
        result
    }

    pub(crate) fn indexed_scene(
        &self,
        cache: &mut Option<Resources>,
        g: Geometry<'_>,
        texture: VkImageView,
        transfer: impl Fn(VkCommandBuffer, bool),
    ) -> Result<SceneReport, String> {
        let fit = g.fit()?;
        let ctx = self.ctx;
        let dev = &ctx.dev;
        let extent = VkExtent3D {
            width: SIDE,
            height: SIDE,
            depth: 1,
        };
        let ib = g.vertices.len().next_multiple_of(4);
        let output = (ib + g.indices.len()).next_multiple_of(16);
        let capacity = output + 2 * OUTPUT;
        let reused = cache.as_ref().is_some_and(|r| {
            r.stride == g.stride && r.layout == g.layout && r.capacity >= capacity
        });
        if !reused {
            *cache = None;
            let mut resources = Resources::new(ctx, &g, capacity);
            resources.init(self, &g, extent, capacity)?;
            *cache = Some(resources);
        }
        let resources = cache.as_mut().unwrap();
        let target = resources.target.as_ref().unwrap();
        let depth = resources.depth.as_ref().unwrap();
        let view = resources.view;
        let pipeline = resources.pipeline;
        let buf = resources.buffer.as_ref().unwrap();
        let local = resources.geometry.as_ref().unwrap();
        let ranges = (g.vertices.len(), g.indices.len());
        // Only compare bytes which were previously initialized. The output
        // starts on a 16-byte boundary past both of the current bindings.
        let unchanged = resources.resident == Some(ranges)
            && unsafe {
                std::slice::from_raw_parts(buf.mapped, ranges.0) == g.vertices
                    && std::slice::from_raw_parts(buf.mapped.add(ib), ranges.1) == g.indices
            };
        if !unchanged {
            resources.resident = None;
            // SAFETY: coherent staging area with validated, disjoint bounds.
            unsafe {
                std::ptr::copy_nonoverlapping(g.vertices.as_ptr(), buf.mapped, ranges.0);
                std::ptr::write_bytes(buf.mapped.add(ranges.0), 0, ib - ranges.0);
                std::ptr::copy_nonoverlapping(g.indices.as_ptr(), buf.mapped.add(ib), ranges.1);
                std::ptr::write_bytes(buf.mapped.add(ib + ranges.1), 0, output - ib - ranges.1);
            }
        }
        ctx.submit_one_shot(ctx.queue, |cmd| {
            transfer(cmd, true);
            if !unchanged {
                let region = VkBufferCopy {
                    srcOffset: 0,
                    dstOffset: 0,
                    size: output as u64,
                };
                unsafe { (dev.cmd_copy_buffer)(cmd, buf.buffer, local.buffer, 1, &region) };
                let ready = VkMemoryBarrier2 {
                    sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                    pNext: null(),
                    srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                    srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                    dstAccessMask: VK_ACCESS_2_MEMORY_READ_BIT,
                };
                self.barrier(cmd, Some(&ready), &[]);
            }
            cmd_transition_image(
                ctx,
                cmd,
                target.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_UNDEFINED,
                VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
                0,
                VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
            );
            cmd_transition_image(
                ctx,
                cmd,
                depth.image,
                VK_IMAGE_ASPECT_DEPTH_BIT,
                VK_IMAGE_LAYOUT_UNDEFINED,
                VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
                0,
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
            );
            self.begin_target(
                cmd,
                view,
                VkExtent2D {
                    width: SIDE,
                    height: SIDE,
                },
                VK_ATTACHMENT_LOAD_OP_CLEAR,
                0.,
                Some(resources.depth_view),
            );
            self.bind_texture(cmd, 0, texture, VK_IMAGE_LAYOUT_GENERAL);
            let viewport = VkViewport {
                x: 0.,
                y: 0.,
                width: SIDE as f32,
                height: SIDE as f32,
                minDepth: 0.,
                maxDepth: 1.,
            };
            // SAFETY: fit validated every index, base and attribute. The material's
            // ownership was acquired on this queue. The output is independent.
            unsafe {
                (dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
                (dev.cmd_push_constants)(
                    cmd,
                    self.layout,
                    PUSH_STAGES,
                    0,
                    std::mem::size_of_val(&fit.view) as u32,
                    fit.view.as_ptr().cast(),
                );
                (dev.cmd_set_viewport)(cmd, 0, 1, &viewport);
                (dev.cmd_bind_vertex_buffers)(cmd, 0, 1, &local.buffer, &0);
                (dev.cmd_bind_index_buffer)(
                    cmd,
                    local.buffer,
                    ib as u64,
                    if g.wide {
                        VK_INDEX_TYPE_UINT32
                    } else {
                        VK_INDEX_TYPE_UINT16
                    },
                );
                (dev.cmd_draw_indexed)(cmd, fit.count, 1, 0, g.base, 0);
                (dev.cmd_end_rendering)(cmd);
            }
            transfer(cmd, false);
            cmd_transition_image(
                ctx,
                cmd,
                target.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
                VK_PIPELINE_STAGE_2_COPY_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT,
            );
            cmd_transition_image(
                ctx,
                cmd,
                depth.image,
                VK_IMAGE_ASPECT_DEPTH_BIT,
                VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_MEMORY_WRITE_BIT,
                VK_PIPELINE_STAGE_2_COPY_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT,
            );
            for (src, aspect, offset) in [
                (target.image, VK_IMAGE_ASPECT_COLOR_BIT, output),
                (depth.image, VK_IMAGE_ASPECT_DEPTH_BIT, output + OUTPUT),
            ] {
                let region = VkBufferImageCopy2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                    bufferOffset: offset as u64,
                    imageSubresource: VkImageSubresourceLayers {
                        aspectMask: aspect,
                        mipLevel: 0,
                        baseArrayLayer: 0,
                        layerCount: 1,
                    },
                    imageExtent: extent,
                    ..unsafe { std::mem::zeroed() }
                };
                let copy = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    pNext: null(),
                    srcImage: src,
                    srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    dstBuffer: buf.buffer,
                    regionCount: 1,
                    pRegions: &region,
                };
                unsafe { (dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
            }
            let barrier = VkMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                pNext: null(),
                srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                dstStageMask: VK_PIPELINE_STAGE_2_HOST_BIT,
                dstAccessMask: VK_ACCESS_2_HOST_READ_BIT,
            };
            self.barrier(cmd, Some(&barrier), &[]);
            Ok(())
        })
        .map_err(error)?;
        resources.resident = Some(ranges);
        let pixels = unsafe { std::slice::from_raw_parts(buf.mapped.add(output), OUTPUT) };
        let depths = unsafe {
            std::slice::from_raw_parts(buf.mapped.add(output + OUTPUT).cast::<f32>(), OUTPUT / 4)
        };
        let mut report = SceneReport {
            triangles: fit.count / 3,
            covered: 0,
            rgb_min: [255; 3],
            rgb_max: [0; 3],
            target_bytes: target.requirements.size + depth.requirements.size,
            depth_range: [1., 0.],
            reused,
            geometry_upload_bytes: if unchanged { 0 } else { output },
        };
        for (rgba, &z) in pixels.chunks_exact(4).zip(depths) {
            if rgba[3] != 255 {
                if z != 1. {
                    return Err("unexpected depth outside mesh".into());
                }
                continue;
            }
            if !(0.0..1.0).contains(&z) {
                return Err("missing depth at covered pixel".into());
            }
            report.depth_range[0] = report.depth_range[0].min(z);
            report.depth_range[1] = report.depth_range[1].max(z);
            report.covered += 1;
            for (k, &v) in rgba[..3].iter().enumerate() {
                report.rgb_min[k] = report.rgb_min[k].min(v);
                report.rgb_max[k] = report.rgb_max[k].max(v);
            }
        }
        if report.covered == 0 {
            return Err("draw produced no fragments".into());
        }
        Ok(report)
    }
}

// Bounded to a single layout and a single frame in flight. The one-shot
// submission has completed before any buffer overwrite or teardown.
pub(crate) struct Resources {
    ctx: &'static VkContext,
    heap: DeviceTextureHeap<'static>,
    target: Option<HeapImage>,
    view: VkImageView,
    depth: Option<HeapImage>,
    depth_view: VkImageView,
    pipeline: VkPipeline,
    buffer: Option<VkBufferAlloc>,
    geometry: Option<VkBufferAlloc>,
    resident: Option<(usize, usize)>,
    stride: u32,
    layout: VertexLayout,
    capacity: usize,
}

impl Resources {
    fn new(ctx: &'static VkContext, g: &Geometry<'_>, capacity: usize) -> Self {
        Self {
            ctx,
            heap: DeviceTextureHeap::new(ctx),
            target: None,
            view: 0,
            depth: None,
            depth_view: 0,
            pipeline: 0,
            buffer: None,
            geometry: None,
            resident: None,
            stride: g.stride,
            layout: g.layout,
            capacity,
        }
    }
    fn init(
        &mut self,
        composer: &Composer,
        g: &Geometry<'_>,
        extent: VkExtent3D,
        capacity: usize,
    ) -> Result<(), String> {
        let ctx = self.ctx;
        let dev = &ctx.dev;
        for (format, aspect, usage, storage, view) in [
            (
                TARGET,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                &mut self.target,
                &mut self.view,
            ),
            (
                VK_FORMAT_D32_SFLOAT,
                VK_IMAGE_ASPECT_DEPTH_BIT,
                VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT,
                &mut self.depth,
                &mut self.depth_view,
            ),
        ] {
            let target = self
                .heap
                .create(&VkImageCreateInfo {
                    sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                    imageType: VK_IMAGE_TYPE_2D,
                    format,
                    extent,
                    mipLevels: 1,
                    arrayLayers: 1,
                    samples: VK_SAMPLE_COUNT_1_BIT,
                    usage: usage | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                    ..unsafe { std::mem::zeroed() }
                })
                .map_err(error)?;
            let target = storage.insert(target);
            if target.spilled {
                return Err("no local VRAM for scene target".into());
            }
            let info = VkImageViewCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                image: target.image,
                viewType: VK_IMAGE_VIEW_TYPE_2D,
                format,
                subresourceRange: VkImageSubresourceRange {
                    aspectMask: aspect,
                    baseMipLevel: 0,
                    levelCount: 1,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
                ..unsafe { std::mem::zeroed() }
            };
            VkError::check("vkCreateImageView(scene)", unsafe {
                (dev.create_image_view)(ctx.device, &info, null(), view)
            })
            .map_err(error)?;
        }
        self.pipeline = composer.mesh_pipeline(g).map_err(error)?;
        self.geometry = Some(
            ctx.create_shared_buffer(
                (capacity - 2 * OUTPUT) as u64,
                VK_BUFFER_USAGE_INDEX_BUFFER_BIT
                    | VK_BUFFER_USAGE_VERTEX_BUFFER_BIT
                    | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                false,
            )
            .map_err(error)?,
        );
        self.buffer = Some(
            ctx.create_shared_buffer(
                capacity as u64,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                false,
            )
            .map_err(error)?,
        );
        Ok(())
    }
}
impl Drop for Resources {
    fn drop(&mut self) {
        if let Some(local) = self.geometry.take() {
            self.ctx.destroy_buffer_alloc(local)
        }
        if let Some(buf) = self.buffer.take() {
            self.ctx.destroy_buffer_alloc(buf)
        }
        unsafe {
            (self.ctx.dev.destroy_pipeline)(self.ctx.device, self.pipeline, null());
            (self.ctx.dev.destroy_image_view)(self.ctx.device, self.view, null());
            (self.ctx.dev.destroy_image_view)(self.ctx.device, self.depth_view, null());
        }
        if let Some(depth) = self.depth.take() {
            self.heap.destroy(depth);
        }
        if let Some(target) = self.target.take() {
            self.heap.destroy(target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points() -> Vec<u8> {
        [
            10.0f32, 4., -2., 0., 0., 10., 4., 1., 1., 0., 10., 7., -2., 0., 1.,
        ]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect()
    }

    fn mesh<'a>(vertices: &'a [u8], indices: &'a [u8]) -> Geometry<'a> {
        Geometry {
            vertices,
            indices,
            stride: 20,
            layout: VertexLayout::PositionUv { uv: 12 },
            base: -1,
            wide: false,
        }
    }

    #[test]
    fn narrow_and_wide_indices_frame_the_same_yz_mesh() {
        let v = points();
        let g = mesh(&v, &[1, 0, 2, 0, 3, 0]);
        let w = Geometry {
            wide: true,
            indices: &[1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0],
            ..g
        };
        let fit = g.fit().unwrap();
        assert_eq!(fit.count, 3);
        assert_eq!(fit.view, w.fit().unwrap().view);
        assert_eq!(fit.view[0][0], 0.);
        assert!((fit.view[0][1] * 4. + fit.view[0][3] + 0.95).abs() < 1e-5);
    }

    #[test]
    fn rejects_bad_ranges_before_vertex_fetch() {
        let v = points();
        for indices in [
            &[0u8, 0, 2, 0, 3, 0][..],
            &[1, 0, 2, 0, 4, 0],
            &[1, 0, 2, 0, 3],
            &[],
        ] {
            assert!(mesh(&v, indices).fit().is_err());
        }
        let mut g = mesh(&v, &[1, 0, 2, 0, 3, 0]);
        g.layout = VertexLayout::PositionUv { uv: 16 };
        assert!(g.fit().is_err());
        g.layout = VertexLayout::PositionUv { uv: 12 };
        g.stride = 0;
        assert!(g.fit().is_err());
    }

    #[test]
    fn refuses_invalid_positions_uvs_and_collapsed_geometry() {
        for offset in [0, 12] {
            let mut v = points();
            v[offset..offset + 4].copy_from_slice(&f32::NAN.to_le_bytes());
            assert!(mesh(&v, &[1, 0, 2, 0, 3, 0]).fit().is_err());
        }
        assert!(mesh(&points(), &[1, 0, 1, 0, 1, 0]).fit().is_err());
    }

    #[test]
    fn volume_uses_three_half_coordinates_and_rejects_invalid_stride() {
        let v: Vec<_> = [0u16, 0, 0, 0, 0x3c00, 0, 0x3800, 0, 0, 0x3c00, 0, 0]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut g = Geometry {
            layout: VertexLayout::VolumeHalf4,
            stride: 8,
            ..mesh(&v, &[1, 0, 2, 0, 3, 0])
        };
        let view = g.fit().unwrap().view;
        assert!((view[2][2] - 1.8).abs() < 1e-5);
        g.stride = 4;
        assert!(g.fit().is_err());
    }
}
