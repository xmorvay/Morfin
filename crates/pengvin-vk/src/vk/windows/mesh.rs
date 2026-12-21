//! Live geometry from the host's triangle pool. One workgroup per 32
//! triangles. Never use the previous frame's packet for a missing submission.
use super::Composer;
use crate::vk::descriptors::SamplerDesc;
use crate::vk::{
    indexed_table as table,
    world_pipeline::{LIVE_SLOTS, create_layout},
};
use pengvin_shader::indexed_abi::{BINDING_SAMPLERS, NUM_F32, NUM_U32, SDIM_2D, sampled_binding};
const IMAGE: u32 = 1;
const SAMPLER: u32 = 2;
const FLOAT_2D: u32 = sampled_binding(NUM_F32, SDIM_2D);
const UINT_2D: u32 = sampled_binding(NUM_U32, SDIM_2D);
const _: () = assert!(FLOAT_2D == 3 && UINT_2D == 12 && BINDING_SAMPLERS == 1);

use crate::vk::{
    VkContext, VkError,
    barriers::cmd_transition_image,
    ffi::*,
    texture_heap::{DeviceTextureHeap, HeapImage},
};
use std::ptr::null;

type Draw = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32);
pub(crate) const WIDTH: u32 = 4096;
pub(crate) const HEIGHT: u32 = 640;
pub(crate) const GROUPS: u32 = (WIDTH * HEIGHT - 128) / 76;

pub(crate) struct World {
    ctx: &'static VkContext,
    heap: DeviceTextureHeap<'static>,
    depth: Option<HeapImage>,
    view: VkImageView,
    pipeline: VkPipeline,
    draw: Draw,
    sampler: VkSampler,
    pool: VkDescriptorPool,
    set_layout: VkDescriptorSetLayout,
    set: VkDescriptorSet,
    layout: VkPipelineLayout,
    split: bool,
}
fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|v| u32::from_le_bytes(v.try_into().unwrap()))
        .collect()
}
impl World {
    pub(crate) fn new(
        c: &Composer,
        extent: VkExtent2D,
        split: bool,
        packet: VkImageView,
        albedo: VkImageView,
    ) -> Result<Self, String> {
        let ctx = c.ctx;
        if !ctx.indexed_updates {
            return Err("PengVIn indexed image updates unsupported".into());
        }
        if !ctx.mesh {
            return Err("VK_EXT_mesh_shader unavailable".into());
        }
        // SAFETY: enabled feature and device entry point, exactly the EXT ABI.
        let draw: Draw = unsafe {
            load_device_fn(
                ctx.inst.fns.get_device_proc_addr,
                ctx.device,
                c"vkCmdDrawMeshTasksEXT",
            )
        }
        .ok_or("vkCmdDrawMeshTasksEXT unavailable")?;
        let mut this = Self {
            ctx,
            heap: DeviceTextureHeap::new(ctx),
            depth: None,
            view: 0,
            pipeline: 0,
            draw,
            split,
            sampler: 0,
            pool: 0,
            set_layout: 0,
            set: 0,
            layout: 0,
        };
        let err = |e: VkError| e.to_string();
        // Use the same array layout, writes and binding ABI as the native
        // D3D12.X renderer. This pass needs just one live slot per image type.
        this.set_layout = table::set_layout(ctx, LIVE_SLOTS).map_err(err)?;
        this.pool = table::pool(ctx, LIVE_SLOTS).map_err(err)?;
        this.set = table::allocate_set(ctx, this.pool, this.set_layout).map_err(err)?;
        let sampler = SamplerDesc {
            address_u: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            address_v: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            address_w: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            ..Default::default()
        }
        .with_lod_range(0., 0.)
        .to_vk_create_info();
        VkError::check("vkCreateSampler(indexed)", unsafe {
            (ctx.dev.create_sampler)(ctx.device, &sampler, null(), &mut this.sampler)
        })
        .map_err(err)?;
        table::write_image(
            ctx,
            this.set,
            BINDING_SAMPLERS,
            SAMPLER,
            VK_DESCRIPTOR_TYPE_SAMPLER,
            this.sampler,
            0,
        );
        table::write_image(
            ctx,
            this.set,
            FLOAT_2D,
            IMAGE,
            VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
            0,
            albedo,
        );
        table::write_image(
            ctx,
            this.set,
            UINT_2D,
            IMAGE,
            VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
            0,
            packet,
        );
        this.layout = create_layout(ctx, this.set_layout).map_err(err)?;
        let depth = this
            .heap
            .create(&VkImageCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                imageType: VK_IMAGE_TYPE_2D,
                format: VK_FORMAT_D32_SFLOAT,
                extent: VkExtent3D {
                    width: extent.width,
                    height: extent.height,
                    depth: 1,
                },
                mipLevels: 1,
                arrayLayers: 1,
                samples: VK_SAMPLE_COUNT_1_BIT,
                usage: VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT,
                ..unsafe { std::mem::zeroed() }
            })
            .map_err(err)?;
        let depth = this.depth.insert(depth);
        if depth.spilled {
            return Err("no device-local memory for scene depth".into());
        }
        let info = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            image: depth.image,
            viewType: VK_IMAGE_VIEW_TYPE_2D,
            format: VK_FORMAT_D32_SFLOAT,
            subresourceRange: VkImageSubresourceRange {
                aspectMask: VK_IMAGE_ASPECT_DEPTH_BIT,
                baseMipLevel: 0,
                levelCount: 1,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            ..unsafe { std::mem::zeroed() }
        };
        VkError::check("vkCreateImageView(world)", unsafe {
            (ctx.dev.create_image_view)(ctx.device, &info, null(), &mut this.view)
        })
        .map_err(err)?;
        let mesh = c
            .module(&words(include_bytes!("world.mesh.spv")))
            .map_err(err)?;
        let result = (|| {
            let fragment = c.module(&words(include_bytes!("world.frag.spv")))?;
            let result = c.pipeline_input(mesh, fragment, false, c.format, None, Some(this.layout));
            unsafe { (ctx.dev.destroy_shader_module)(ctx.device, fragment, null()) };
            result
        })();
        unsafe { (ctx.dev.destroy_shader_module)(ctx.device, mesh, null()) };
        this.pipeline = result.map_err(err)?;
        Ok(this)
    }

    pub(crate) fn record(
        &self,
        c: &Composer,
        cmd: VkCommandBuffer,
        target: (VkImage, VkImageView),
        extent: VkExtent2D,
        textured: bool,
    ) {
        let ctx = self.ctx;
        let all = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT;
        let rw = VK_ACCESS_2_MEMORY_WRITE_BIT | VK_ACCESS_2_MEMORY_READ_BIT;
        cmd_transition_image(
            ctx,
            cmd,
            target.0,
            VK_IMAGE_ASPECT_COLOR_BIT,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            all,
            rw,
            all,
            rw,
        );
        cmd_transition_image(
            ctx,
            cmd,
            self.depth.as_ref().unwrap().image,
            VK_IMAGE_ASPECT_DEPTH_BIT,
            VK_IMAGE_LAYOUT_UNDEFINED,
            VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            all,
            rw,
            all,
            rw,
        );
        // The mesh shader suppresses the entire draw on an incomplete
        // packet; LOAD retains the reference frame in that case.
        c.begin_target(
            cmd,
            target.1,
            extent,
            VK_ATTACHMENT_LOAD_OP_LOAD,
            1.,
            Some(self.view),
        );
        table::bind(
            ctx,
            self.set,
            cmd,
            VK_PIPELINE_BIND_POINT_GRAPHICS,
            self.layout,
        );
        let params = [
            1. / extent.width as f32,
            1. / extent.height as f32,
            if textured { 1. } else { 0. },
            0.,
        ];
        let viewport = VkViewport {
            x: 0.,
            y: 0.,
            width: extent.width as f32,
            height: extent.height as f32,
            minDepth: 0.,
            maxDepth: 1.,
        };
        // SAFETY: the shared images are acquired. D32 and the pipeline live
        // until Presenter has waited for its last queued frame.
        unsafe {
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, self.pipeline);
            (ctx.dev.cmd_push_constants)(
                cmd,
                self.layout,
                VK_SHADER_STAGE_ALL,
                0,
                16,
                params.as_ptr().cast(),
            );
            (ctx.dev.cmd_set_viewport)(cmd, 0, 1, &viewport);
            if self.split {
                let area = VkRect2D {
                    offset: VkOffset2D { x: 0, y: 0 },
                    extent: VkExtent2D {
                        width: extent.width / 2,
                        height: extent.height,
                    },
                };
                (ctx.dev.cmd_set_scissor)(cmd, 0, 1, &area);
            }
            (self.draw)(cmd, GROUPS + 1, 1, 1);
            (ctx.dev.cmd_end_rendering)(cmd);
        }
        cmd_transition_image(
            ctx,
            cmd,
            target.0,
            VK_IMAGE_ASPECT_COLOR_BIT,
            VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            VK_IMAGE_LAYOUT_GENERAL,
            all,
            rw,
            all,
            rw,
        );
    }
}
impl Drop for World {
    fn drop(&mut self) {
        unsafe {
            (self.ctx.dev.destroy_pipeline)(self.ctx.device, self.pipeline, null());
            (self.ctx.dev.destroy_pipeline_layout)(self.ctx.device, self.layout, null());
            (self.ctx.dev.destroy_descriptor_pool)(self.ctx.device, self.pool, null());
            (self.ctx.dev.destroy_descriptor_set_layout)(self.ctx.device, self.set_layout, null());
            (self.ctx.dev.destroy_sampler)(self.ctx.device, self.sampler, null());
            (self.ctx.dev.destroy_image_view)(self.ctx.device, self.view, null());
        }
        if let Some(d) = self.depth.take() {
            self.heap.destroy(d)
        }
    }
}
