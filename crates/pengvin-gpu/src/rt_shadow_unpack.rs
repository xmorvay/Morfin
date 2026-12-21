//! The RT local shadow atlas unpacked for the lighting shaders.
//!
//! With RT local shadows on (the PS5 Pro preset), `CS_DenoiseShadowMaskPoissonDisc` stores each texel of
//! `g_CShadowMask_BankedFormat3ETargets[idx]` (R8_UINT) as `penumbra << 6 | round(sqrt(shadow) * 63)`, for the next
//! frame's trace to read as history, while the 240 `TL_PS_*` lighting shaders read the bound atlas as `byte / 255`:
//! blocky penumbras. As Hufflez's Linux build does (graphics.rt-local-shadows-unpack, rt_local_shadow_unpack.comp),
//! a pass of ours writes `round(((byte & 63) / 63)^2 * 255)` into `g_CShadowMask_TraceResolveFormat3ETarget` (same size
//! and format, unused for the rest of the frame), recorded into the title's list right after the denoise; the
//! loader's bind hook then hands the lighting shaders that target in place of the packed one.
//!
//! With the secondary (hair / non-BVH) shadow pass on (the Pro preset turns it on with RT local shadows), the pass is
//! Hufflez's composite instead (rt_local_shadow_tile_scan.comp + rt_local_shadow_resolve.comp, here
//! `rt_shadow_composite/`): the scan overwrites the secondary tile map with `min(primary, secondary)` per tile and
//! lists the tiles that need texels, the resolve writes those into the target; t231 then reads the composite tile
//! map.

use std::ffi::c_void;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::d3d12x::{backend, list, sync, textures};
use crate::object::This;
use crate::vk::{NativeImage, VkBufferAlloc};
use crate::vk::ffi::*;
use pengvin_loader::rt_local_shadows::{Ask, Recorded, Secondary};
use crate::vk::retile::spv::*;

const GROUP: u32 = 16;
/// SPIR-V `StorageImageReadWithoutFormat` and `OpImageRead`.
const CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT: u32 = 55;
const OP_IMAGE_READ: u16 = 98;

/// The unpacked 8-bit linear shadow of one packed texel: `round(((packed & 63) / 63)^2 * 255)` in exact integers.
pub const fn unpacked(packed: u32) -> u32 {
    let s = packed & 63;
    (s * s * 255 * 2 + 63 * 63) / (2 * 63 * 63)
}

/// The kernel: 16x16 groups; binding 0 the packed atlas, binding 1 the target; push constants width, height.
pub fn spirv() -> Vec<u32> {
    let mut b = Builder::new();
    b.cap(CAP_SHADER);
    b.cap(CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT);
    b.cap(CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT);
    b.memory_model(0, MEM_GLSL450);

    let t_void = b.ty_void();
    let t_bool = b.ty_bool();
    let t_u32 = b.ty_uint(32);
    let t_uvec2 = b.ty_vec(t_u32, 2);
    let t_uvec3 = b.ty_vec(t_u32, 3);
    let t_uvec4 = b.ty_vec(t_u32, 4);
    let t_fn_void = b.ty_fn(t_void, &[]);
    let t_img = b.ty_storage_image(t_u32, DIM_2D, false);
    let t_ptr_img = b.ty_ptr(SC_UNIFORM_CONSTANT, t_img);
    let t_ptr_in_uvec3 = b.ty_ptr(SC_INPUT, t_uvec3);
    let t_pc = b.ty_struct(&[t_u32, t_u32]);
    b.decorate(t_pc, DEC_BLOCK, &[]);
    b.member_decorate(t_pc, 0, DEC_OFFSET, &[0]);
    b.member_decorate(t_pc, 1, DEC_OFFSET, &[4]);
    let t_ptr_pc = b.ty_ptr(SC_PUSH_CONSTANT, t_pc);
    let t_ptr_pc_u32 = b.ty_ptr(SC_PUSH_CONSTANT, t_u32);

    let v_gid = b.global_var(t_ptr_in_uvec3, SC_INPUT);
    b.decorate(v_gid, DEC_BUILTIN, &[BUILTIN_GLOBAL_INVOCATION_ID]);
    let v_pc = b.global_var(t_ptr_pc, SC_PUSH_CONSTANT);
    let v_src = b.global_var(t_ptr_img, SC_UNIFORM_CONSTANT);
    b.decorate(v_src, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_src, DEC_BINDING, &[0]);
    let v_dst = b.global_var(t_ptr_img, SC_UNIFORM_CONSTANT);
    b.decorate(v_dst, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_dst, DEC_BINDING, &[1]);
    b.decorate(v_dst, DEC_NON_READABLE, &[]);

    let c0 = b.const_u32(t_u32, 0);
    let c1 = b.const_u32(t_u32, 1);
    let c63 = b.const_u32(t_u32, 63);
    let c510 = b.const_u32(t_u32, 255 * 2);
    let c3969 = b.const_u32(t_u32, 63 * 63);
    let c7938 = b.const_u32(t_u32, 2 * 63 * 63);

    let main = b.id();
    b.entry_point_main(EXEC_GL_COMPUTE, main, &[v_gid, v_pc, v_src, v_dst]);
    b.local_size(main, GROUP, GROUP, 1);
    b.inst(OP_FUNCTION, &[t_void, main, 0, t_fn_void]);
    let entry = b.id();
    b.inst(OP_LABEL, &[entry]);

    let gid = b.op_res(OP_LOAD, t_uvec3, &[v_gid]);
    let x = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[gid, 0]);
    let y = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[gid, 1]);
    let p_w = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u32, &[v_pc, c0]);
    let w = b.op_res(OP_LOAD, t_u32, &[p_w]);
    let p_h = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u32, &[v_pc, c1]);
    let h = b.op_res(OP_LOAD, t_u32, &[p_h]);
    let out_x = b.op_res(OP_UGREATER_THAN_EQUAL, t_bool, &[x, w]);
    let out_y = b.op_res(OP_UGREATER_THAN_EQUAL, t_bool, &[y, h]);
    let out = b.op_res(OP_LOGICAL_OR, t_bool, &[out_x, out_y]);
    let outside = b.id();
    let inside = b.id();
    b.inst(OP_SELECTION_MERGE, &[inside, 0]);
    b.inst(OP_BRANCH_CONDITIONAL, &[out, outside, inside]);
    b.inst(OP_LABEL, &[outside]);
    b.inst(OP_RETURN, &[]);
    b.inst(OP_LABEL, &[inside]);

    let coord = b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec2, &[x, y]);
    let src = b.op_res(OP_LOAD, t_img, &[v_src]);
    let texel = b.op_res(OP_IMAGE_READ, t_uvec4, &[src, coord]);
    let packed = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[texel, 0]);
    let s = b.op_res(OP_BITWISE_AND, t_u32, &[packed, c63]);
    let ss = b.op_res(OP_IMUL, t_u32, &[s, s]);
    let scaled = b.op_res(OP_IMUL, t_u32, &[ss, c510]);
    let biased = b.op_res(OP_IADD, t_u32, &[scaled, c3969]);
    let value = b.op_res(OP_UDIV, t_u32, &[biased, c7938]);
    let written = b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec4, &[value, c0, c0, c0]);
    let dst = b.op_res(OP_LOAD, t_img, &[v_dst]);
    b.inst(OP_IMAGE_WRITE, &[dst, coord, written]);
    b.inst(OP_RETURN, &[]);
    b.inst(OP_FUNCTION_END, &[]);
    b.finish()
}

struct Pipeline {
    layout: VkPipelineLayout,
    pipeline: VkPipeline,
}

fn pipeline() -> Result<&'static Pipeline, String> {
    static MADE: OnceLock<Result<Pipeline, String>> = OnceLock::new();
    MADE.get_or_init(make).as_ref().map_err(Clone::clone)
}

fn make() -> Result<Pipeline, String> {
    build(&spirv(), &[VK_DESCRIPTOR_TYPE_STORAGE_IMAGE; 2], 8, "the RT local shadow atlas unpacked")
}

/// A compute pipeline of `code` with one push-descriptor set of `types` (binding n = types[n]) and `push` bytes of
/// push constants.
fn build(code: &[u32], types: &[VkDescriptorType], push: u32, what: &'static str) -> Result<Pipeline, String> {
    let vk = backend::get().ok_or("no Vulkan backend")?;
    let ctx = vk.ctx;
    if !ctx.extensions.push_descriptor || ctx.dev.cmd_push_descriptor_set_khr.is_none() {
        return Err("VK_KHR_push_descriptor is missing".into());
    }
    let bindings: Vec<_> = (0..)
        .zip(types)
        .map(|(n, &t)| VkDescriptorSetLayoutBinding {
            binding: n,
            descriptorType: t,
            descriptorCount: 1,
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            pImmutableSamplers: std::ptr::null(),
        })
        .collect();
    let dsl_info = VkDescriptorSetLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
        bindingCount: bindings.len() as u32,
        pBindings: bindings.as_ptr(),
    };
    let mut set_layout = VK_NULL_HANDLE;
    // SAFETY: plain create calls on our device; the handles live for the process.
    if unsafe { (ctx.dev.create_descriptor_set_layout)(ctx.device, &dsl_info, std::ptr::null(), &mut set_layout) } != VK_SUCCESS {
        return Err("vkCreateDescriptorSetLayout failed".into());
    }
    let range = VkPushConstantRange { stageFlags: VK_SHADER_STAGE_COMPUTE_BIT, offset: 0, size: push };
    let pl_info = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        setLayoutCount: 1,
        pSetLayouts: &set_layout,
        pushConstantRangeCount: 1,
        pPushConstantRanges: &range,
    };
    let mut layout = VK_NULL_HANDLE;
    // SAFETY: as above.
    if unsafe { (ctx.dev.create_pipeline_layout)(ctx.device, &pl_info, std::ptr::null(), &mut layout) } != VK_SUCCESS {
        return Err("vkCreatePipelineLayout failed".into());
    }
    let sm_info = VkShaderModuleCreateInfo {
        sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        codeSize: code.len() * 4,
        pCode: code.as_ptr(),
    };
    let mut module = VK_NULL_HANDLE;
    // SAFETY: as above; the words outlive the call.
    if unsafe { (ctx.dev.create_shader_module)(ctx.device, &sm_info, std::ptr::null(), &mut module) } != VK_SUCCESS {
        return Err("vkCreateShaderModule failed".into());
    }
    let cp_info = VkComputePipelineCreateInfo {
        sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        stage: VkPipelineShaderStageCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            stage: VK_SHADER_STAGE_COMPUTE_BIT,
            module,
            pName: c"main".as_ptr(),
            pSpecializationInfo: std::ptr::null(),
        },
        layout,
        basePipelineHandle: VK_NULL_HANDLE,
        basePipelineIndex: -1,
    };
    let mut pipeline = VK_NULL_HANDLE;
    // SAFETY: as above.
    let made = unsafe {
        (ctx.dev.create_compute_pipelines)(ctx.device, ctx.pipeline_cache(), 1, &cp_info, std::ptr::null(), &mut pipeline)
    };
    // SAFETY: the module is ours and no longer needed.
    unsafe { (ctx.dev.destroy_shader_module)(ctx.device, module, std::ptr::null()) };
    if made != VK_SUCCESS {
        return Err("vkCreateComputePipelines failed".into());
    }
    crate::vk::probe::ours(what, false, pipeline, true);
    Ok(Pipeline { layout, pipeline })
}

/// Of the title's command lists' own function tables: a pointer that is not one of our lists is refused.
fn is_list(list: *const c_void) -> bool {
    // SAFETY: a non-null pointer the title holds as its open list; its first word is the object's table.
    !list.is_null() && {
        let table = unsafe { *list.cast::<*const ()>() };
        table == list::FUNCTIONS.0.as_ptr().cast() || table == list::NEWER_FUNCTIONS.0.as_ptr().cast()
    }
}

/// One of the title's resources as a storage image of `format`: (its address, the image, a storage view).
fn image(resource: usize, format: VkFormat, what: &str) -> Result<(u64, Arc<NativeImage>, VkImageView), String> {
    let made = crate::resource::made((resource as *const c_void).cast())
        .ok_or_else(|| format!("{what}: not one of the title's resources"))?;
    let native = textures::lookup_native(made.address, &made.desc).ok_or_else(|| format!("{what}: no image of it"))?;
    if native.format_info.vk_format != format || native.effective_usage & VK_IMAGE_USAGE_STORAGE_BIT == 0 {
        return Err(format!(
            "{what}: VkFormat {} usage {:#x}, not a storage VkFormat {format}",
            native.format_info.vk_format, native.effective_usage
        ));
    }
    let view = native.storage_view(0, 0).map_err(|e| format!("{what}: {e}"))?;
    Ok((made.address, native, view))
}

/// Records the unpack of `packed` into `target` (both `ID3D12Resource`s, R8_UINT, one mip) in the title's `list`.
pub fn record(list: *const c_void, packed: *const c_void, target: *const c_void) -> Result<(), String> {
    if !is_list(list) {
        return Err("not one of the title's command lists".into());
    }
    let (_, src, src_view) = image(packed as usize, VK_FORMAT_R8_UINT, "the packed atlas")?;
    let (dst_va, dst, dst_view) = image(target as usize, VK_FORMAT_R8_UINT, "the unpacked target")?;
    if src.image == dst.image {
        return Err("the packed atlas and the target are one image".into());
    }
    let (w, h) = (src.desc.width, src.desc.height);
    if dst.desc.width < w || dst.desc.height < h {
        return Err(format!("the target ({}x{}) is smaller than the atlas ({w}x{h})", dst.desc.width, dst.desc.height));
    }
    let p = pipeline()?;
    let ctx = backend::get().ok_or("no Vulkan backend")?.ctx;
    let push = ctx.dev.cmd_push_descriptor_set_khr.ok_or("vkCmdPushDescriptorSetKHR is missing")?;
    let recorded = list::record_foreign(list.cast::<crate::object::Object>() as This, |cmd| {
        let info = |view| VkDescriptorImageInfo { sampler: VK_NULL_HANDLE, imageView: view, imageLayout: VK_IMAGE_LAYOUT_GENERAL };
        let infos = [info(src_view), info(dst_view)];
        let write = |n: usize| VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: std::ptr::null(),
            dstSet: VK_NULL_HANDLE,
            dstBinding: n as u32,
            dstArrayElement: 0,
            descriptorCount: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            pImageInfo: &infos[n],
            pBufferInfo: std::ptr::null(),
            pTexelBufferView: std::ptr::null(),
        };
        let writes = [write(0), write(1)];
        let size = [w, h];
        // SAFETY: the title's recording command buffer; our pipeline and views, held until it retires.
        unsafe {
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, p.pipeline);
            push(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, p.layout, 0, 2, writes.as_ptr());
            (ctx.dev.cmd_push_constants)(cmd, p.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 8, size.as_ptr().cast());
            (ctx.dev.cmd_dispatch)(cmd, w.div_ceil(GROUP), h.div_ceil(GROUP), 1);
        }
        sync::hold(cmd, (src.clone(), dst.clone()));
        textures::clear_dirty(dst_va, dst.image);
    });
    recorded.ok_or_else(|| "the title's list is not recording".into())
}

// ------------------------------------------------------------------------------------------- the composite

static SCAN_SPV: &[u8] = include_bytes!("rt_shadow_composite/scan.spv");
static RESOLVE_SPV: &[u8] = include_bytes!("rt_shadow_composite/resolve.spv");
/// Atlas slots and tile maps are 8x8 texels per tile.
const TILE: u32 = 8;
const SCAN_GROUP: u32 = 16;
/// Work items the list holds (8 MiB): one per atlas slot up to 8192 x 8192 atlases; the Pro preset's has 294,912 slots
/// (Hufflez's build sizes it `max(max_slots, 262144)` each time).
const WORK_ITEMS: u64 = 1 << 20;
/// The resolve's fixed group count; each group walks the list in strides of it.
const RESOLVE_GROUPS: u32 = 4096;

struct Composite {
    scan: Pipeline,
    resolve: Pipeline,
    counters: VkBufferAlloc,
    work: VkBufferAlloc,
}

fn composite() -> Result<&'static Composite, String> {
    static MADE: OnceLock<Result<Composite, String>> = OnceLock::new();
    MADE.get_or_init(make_composite).as_ref().map_err(Clone::clone)
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect()
}

fn make_composite() -> Result<Composite, String> {
    use VK_DESCRIPTOR_TYPE_STORAGE_BUFFER as BUF;
    use VK_DESCRIPTOR_TYPE_STORAGE_IMAGE as IMG;
    let scan = build(&words(SCAN_SPV), &[IMG, IMG, BUF, BUF], 20, "the RT local shadow composite: tile scan")?;
    let resolve = build(&words(RESOLVE_SPV), &[IMG, IMG, IMG, BUF, BUF], 24, "the RT local shadow composite: resolve")?;
    let ctx = backend::get().ok_or("no Vulkan backend")?.ctx;
    let buffer = |size: u64| {
        ctx.create_buffer(
            size,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
            false,
        )
        .map_err(|e| format!("the composite's buffers: {e:?}"))
    };
    Ok(Composite { scan, resolve, counters: buffer(16)?, work: buffer(WORK_ITEMS * 8)? })
}

/// Records the composite in the title's `list`: the secondary tile map becomes `min(primary, secondary)` per tile,
/// and the tiles that need texels are resolved from `packed` (primary, 6-bit sqrt) and the secondary atlas into
/// `target`.
pub fn record_composite(list: *const c_void, packed: usize, target: usize, sec: &Secondary) -> Result<(), String> {
    if !is_list(list) {
        return Err("not one of the title's command lists".into());
    }
    let (_, prim_at, prim_at_view) = image(packed, VK_FORMAT_R8_UINT, "the packed atlas")?;
    let (dst_va, dst, dst_view) = image(target, VK_FORMAT_R8_UINT, "the unpacked target")?;
    let (_, prim_map, prim_map_view) = image(sec.primary_map, VK_FORMAT_R32_UINT, "the primary tile map")?;
    let (sec_map_va, sec_map, sec_map_view) = image(sec.secondary_map, VK_FORMAT_R32_UINT, "the secondary tile map")?;
    let (_, sec_at, sec_at_view) = image(sec.secondary_atlas, VK_FORMAT_R8_UINT, "the secondary atlas")?;
    let images = [&prim_at, &dst, &prim_map, &sec_map, &sec_at];
    for (i, a) in images.iter().enumerate() {
        if images[i + 1..].iter().any(|b| b.image == a.image) {
            return Err("two of the composite's images are one".into());
        }
    }
    let size = |i: &NativeImage| (i.desc.width, i.desc.height);
    let ((pw, ph), (dw, dh), (tw, th), (sw, sh), (aw, ah)) =
        (size(&prim_at), size(&dst), size(&prim_map), size(&sec_map), size(&sec_at));
    if dw < pw || dh < ph || sw != tw || sh != th || pw < TILE || ph < TILE || aw < TILE || ah < TILE {
        return Err(format!(
            "sizes: atlas {pw}x{ph}, target {dw}x{dh}, tile maps {tw}x{th} / {sw}x{sh}, secondary atlas {aw}x{ah}"
        ));
    }
    let (prim_pitch, sec_pitch, dst_pitch) = (pw / TILE, aw / TILE, dw / TILE);
    let max_slots = dst_pitch * (dh / TILE);
    if u64::from(max_slots) > WORK_ITEMS {
        return Err(format!("{max_slots} atlas slots, the work list holds {WORK_ITEMS}"));
    }
    let c = composite()?;
    let ctx = backend::get().ok_or("no Vulkan backend")?.ctx;
    let push = ctx.dev.cmd_push_descriptor_set_khr.ok_or("vkCmdPushDescriptorSetKHR is missing")?;
    let recorded = list::record_foreign(list.cast::<crate::object::Object>() as This, |cmd| {
        let img = |view| VkDescriptorImageInfo { sampler: VK_NULL_HANDLE, imageView: view, imageLayout: VK_IMAGE_LAYOUT_GENERAL };
        let buf = |b: &VkBufferAlloc| VkDescriptorBufferInfo { buffer: b.buffer, offset: 0, range: VK_WHOLE_SIZE };
        let write = |n: u32, image: Option<&VkDescriptorImageInfo>, buffer: Option<&VkDescriptorBufferInfo>| VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: std::ptr::null(),
            dstSet: VK_NULL_HANDLE,
            dstBinding: n,
            dstArrayElement: 0,
            descriptorCount: 1,
            descriptorType: if image.is_some() { VK_DESCRIPTOR_TYPE_STORAGE_IMAGE } else { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER },
            pImageInfo: image.map_or(std::ptr::null(), |i| i as *const _),
            pBufferInfo: buffer.map_or(std::ptr::null(), |b| b as *const _),
            pTexelBufferView: std::ptr::null(),
        };
        let (i_prim_map, i_sec_map) = (img(prim_map_view), img(sec_map_view));
        let (i_prim_at, i_sec_at, i_dst) = (img(prim_at_view), img(sec_at_view), img(dst_view));
        let (b_counters, b_work) = (buf(&c.counters), buf(&c.work));
        let scan_writes = [
            write(0, Some(&i_prim_map), None),
            write(1, Some(&i_sec_map), None),
            write(2, None, Some(&b_counters)),
            write(3, None, Some(&b_work)),
        ];
        let resolve_writes = [
            write(0, Some(&i_prim_at), None),
            write(1, Some(&i_sec_at), None),
            write(2, Some(&i_dst), None),
            write(3, None, Some(&b_work)),
            write(4, None, Some(&b_counters)),
        ];
        let scan_push = [tw, th, max_slots, prim_pitch * (ph / TILE), sec_pitch * (ah / TILE)];
        let resolve_push = [prim_pitch, sec_pitch, dst_pitch, dw, dh, max_slots];
        // SAFETY: the title's recording command buffer; our pipelines, buffers and views, held until it retires.
        unsafe {
            (ctx.dev.cmd_fill_buffer)(cmd, c.counters.buffer, 0, 16, 0);
            sync::memory_barrier(cmd);
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, c.scan.pipeline);
            push(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, c.scan.layout, 0, 4, scan_writes.as_ptr());
            (ctx.dev.cmd_push_constants)(cmd, c.scan.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 20, scan_push.as_ptr().cast());
            (ctx.dev.cmd_dispatch)(cmd, tw.div_ceil(SCAN_GROUP), th.div_ceil(SCAN_GROUP), 1);
            sync::memory_barrier(cmd);
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, c.resolve.pipeline);
            push(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, c.resolve.layout, 0, 5, resolve_writes.as_ptr());
            (ctx.dev.cmd_push_constants)(cmd, c.resolve.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 24, resolve_push.as_ptr().cast());
            (ctx.dev.cmd_dispatch)(cmd, RESOLVE_GROUPS.min(max_slots), 1, 1);
        }
        sync::hold(cmd, (prim_at.clone(), dst.clone(), prim_map.clone(), sec_map.clone(), sec_at.clone()));
        textures::clear_dirty(dst_va, dst.image);
        textures::clear_dirty(sec_map_va, sec_map.image);
    });
    recorded.ok_or_else(|| "the title's list is not recording".into())
}

static FAILED: AtomicBool = AtomicBool::new(false);
static COMPOSITE_FAILED: AtomicBool = AtomicBool::new(false);

fn first_failure(flag: &AtomicBool, what: &str, why: &str) {
    if !flag.swap(true, Ordering::Relaxed) {
        tracing::warn!(%why, "RT local shadow unpack: {what}");
        println!("RT local shadow unpack: {what}: {why}");
    }
}

/// The loader's record hook: the composite when the secondary pass ran, else (or when it cannot) the plain
/// unpack; the first failure of each is logged.
pub fn record_for_hook(ask: &Ask) -> Recorded {
    let list = ask.list as *const c_void;
    if let Some(sec) = &ask.secondary {
        match record_composite(list, ask.packed, ask.target, sec) {
            Ok(()) => return Recorded::Composited,
            Err(why) => first_failure(&COMPOSITE_FAILED, "composite not recorded, plain unpack instead", &why),
        }
    }
    match record(list, ask.packed as *const c_void, ask.target as *const c_void) {
        Ok(()) => Recorded::Unpacked,
        Err(why) => {
            first_failure(&FAILED, "not recorded", &why);
            Recorded::Nothing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_unpack_matches_hufflez_float_math() {
        // rt_local_shadow_unpack.comp: s = (raw & 63) * 0.0158730168; uint(clamp(s*s, 0, 1) * 255 + 0.5).
        for raw in 0..=255u32 {
            let s = (raw & 63) as f32 * 0.015_873_017_f32;
            let reference = ((s * s).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            assert_eq!(unpacked(raw), reference, "raw {raw}");
        }
        assert_eq!(unpacked(63), 255);
        assert_eq!(unpacked(0xC0 | 63), 255); // penumbra bits ignored
        assert_eq!(unpacked(0xC0), 0);
        assert_eq!(unpacked(32), 66);
    }

    fn validate(words: &[u32]) {
        let mut child = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn spirv-val");
        {
            use std::io::Write;
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            child.stdin.take().unwrap().write_all(&bytes).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "spirv-val: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn the_composite_kernels_validate() {
        validate(&words(SCAN_SPV));
        validate(&words(RESOLVE_SPV));
    }

    #[test]
    fn the_resolve_unpack_matches_the_plain_one() {
        // resolve.comp: (raw * raw * 510 + 3969) / 7938 with raw = texel & 63.
        for raw in 0..=255u32 {
            let r = raw & 63;
            assert_eq!((r * r * 510 + 3969) / 7938, unpacked(raw));
        }
    }

    #[test]
    fn the_kernel_validates() {
        validate(&spirv());
    }
}
