use pengvin_formats::texture::{Desc, Dimension, Layout, Pipes, Swizzle};

use super::compose::{Composer, Output, Plane, Space};
use super::context::VkContext;
use super::ffi::*;
use super::image::{NativeImage, NativeImageDesc, dxgi_format_info};
use super::retile::{
    ElementSize, GpuRetiler, MULTI_MAX_MIPS, RetileDim, RetileParams, cmd_transition_image,
    generate_retile_multi_2d_spirv, generate_retile_spirv,
};

fn fill_pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut out = vec![0u8; len];
    for chunk in out.chunks_mut(8) {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let v = state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes();
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
    out
}

#[test]
#[ignore = "hardware: RADV with identity memory, CPU-visible VRAM and a separate compute family"]
fn pager_upload_changes_only_the_gpu_copy_across_queues_until_the_redirect_is_restored() {
    use super::arena::tests::{copy, for_a_copy, for_the_cpu, read};
    use crate::um;
    const BLOCK: usize = 2 << 20;

    let ctx = VkContext::global().unwrap();
    let graphics = ctx.graphics_queue();
    let compute = ctx.compute_queue();
    assert_ne!(graphics.family(), compute.family(), "the two queues must cross families");
    let at = um::own(BLOCK, false, um::Origin::Ours).expect("a CPU window");
    let len = BLOCK as u64;
    let identity = um::identity_buffer_at(at as u64, len).unwrap();
    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let upload = ctx.create_shared_buffer(len, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, host, false).unwrap();
    let readback = ctx.create_shared_buffer(len, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false).unwrap();
    let original = fill_pattern(BLOCK, 1);
    // SAFETY: this test owns both mappings for the complete block.
    unsafe { std::ptr::copy_nonoverlapping(original.as_ptr(), at as *mut u8, BLOCK) };
    let (memory, _) = um::pager_memory(BLOCK).expect("a pager block");
    let buffer = um::keep_cpu_buffer(memory, len, VK_BUFFER_USAGE_TRANSFER_DST_BIT).unwrap();
    assert!(um::map_gpu_only_keep_cpu(memory, 0, BLOCK, at));
    for (queue, seed) in [(compute, 2), (graphics, 3), (compute, 4)] {
        let expected = fill_pattern(BLOCK, seed);
        // SAFETY: the previous one-shot submission has completed.
        unsafe { std::ptr::copy_nonoverlapping(expected.as_ptr(), upload.mapped, BLOCK) };
        ctx.submit_one_shot(queue, |cmd| {
            copy(ctx, cmd, (upload.buffer, 0), (buffer, 0), len);
            for_a_copy(ctx, cmd);
            copy(ctx, cmd, identity, (readback.buffer, 0), len);
            for_the_cpu(ctx, cmd);
            Ok(())
        })
        .unwrap();
        assert!(read(&readback, len) == expected, "GPU sees its new upload on family {}", queue.family());
        // SAFETY: redirecting the GPU leaves the CPU window mapped.
        let cpu = unsafe { std::slice::from_raw_parts(at as *const u8, BLOCK) };
        assert!(cpu == original, "CPU mapping must stay intact");
    }
    assert!(um::restore_gpu_identity(at, BLOCK));
    um::destroy_keep_cpu_buffer(buffer);
    um::free_card_memory_for_keep_cpu(memory);
    ctx.submit_one_shot(graphics, |cmd| {
        copy(ctx, cmd, identity, (readback.buffer, 0), len);
        for_the_cpu(ctx, cmd);
        Ok(())
    })
    .unwrap();
    assert!(read(&readback, len) == original, "GPU sees the CPU's bytes again");
    ctx.destroy_buffer_alloc(upload);
    ctx.destroy_buffer_alloc(readback);
    um::disown(at);
}

fn verify_gpu_retile_bit_exact(
    ctx: &'static VkContext,
    retiler: &GpuRetiler,
    img_desc: NativeImageDesc,
    swizzle: Swizzle,
    pipes: Pipes,
    pipe_bank_xor: u32,
    seed: u64,
) {
    let fmt = dxgi_format_info(img_desc.dxgi_format).expect("valid DXGI format");
    let vf_dim = match img_desc.image_type {
        VK_IMAGE_TYPE_1D => Dimension::Tex1d,
        VK_IMAGE_TYPE_3D => Dimension::Tex3d,
        _ => Dimension::Tex2d,
    };
    let is_3d = img_desc.image_type == VK_IMAGE_TYPE_3D;
    let vf_desc = Desc {
        dimension: vf_dim,
        width: img_desc.width,
        height: if img_desc.image_type == VK_IMAGE_TYPE_1D {
            1
        } else {
            img_desc.height
        },
        depth: if is_3d {
            img_desc.depth
        } else {
            img_desc.array_layers
        },
        mips: img_desc.mip_levels,
        element_bytes: fmt.element_bytes,
        block: fmt.block_dim,
        samples: 1,
        swizzle,
    };
    let layout = Layout::for_gpu(&vf_desc, pipes, pipe_bank_xor).expect("pengvin-formats Layout");

    let mut tiled_cpu = vec![0u8; layout.size as usize];
    let layers = if is_3d { 1 } else { img_desc.array_layers };
    let mut expected: Vec<(u32, u32, Vec<u8>)> = Vec::new();

    for mip in 0..img_desc.mip_levels {
        let m = &layout.mips[mip as usize];
        let row_bytes = m.width as usize * fmt.element_bytes as usize;
        let slice_bytes = row_bytes * m.height as usize;
        let sub_depth = m.depth as usize;
        for layer in 0..layers {
            let linear = fill_pattern(
                slice_bytes * sub_depth,
                seed ^ ((mip as u64) << 32) ^ ((layer as u64) << 16) ^ (swizzle.0 as u64),
            );
            layout
                .tile(&mut tiled_cpu, mip, layer, &linear, row_bytes, slice_bytes)
                .expect("pengvin-formats tile");

            let mut roundtrip = vec![0u8; linear.len()];
            layout
                .detile(&tiled_cpu, mip, layer, &mut roundtrip, row_bytes, slice_bytes)
                .expect("pengvin-formats detile");
            assert_eq!(roundtrip, linear, "pengvin-formats tile/detile sanity");

            expected.push((mip, layer, linear));
        }
    }

    let src_buf = ctx
        .create_buffer(
            tiled_cpu.len().max(16) as u64,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            true,
        )
        .expect("create src BDA buffer");
    unsafe {
        std::ptr::copy_nonoverlapping(tiled_cpu.as_ptr(), src_buf.mapped, tiled_cpu.len());
    }

    let dst_img = NativeImage::create(ctx, img_desc).expect("create NativeImage");
    let max_readback: usize = expected.iter().map(|(_, _, v)| v.len()).max().unwrap_or(16);
    let readback_buf = ctx
        .create_buffer(
            max_readback.max(16) as u64,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )
        .expect("create readback buffer");

    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        cmd_transition_image(
            ctx,
            cmd,
            dst_img.image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            VK_IMAGE_LAYOUT_UNDEFINED,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_PIPELINE_STAGE_2_NONE,
            VK_ACCESS_2_NONE,
            VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
        );

        for mip in 0..img_desc.mip_levels {
            retiler.record_retile(
                cmd,
                src_buf.device_address,
                &dst_img,
                mip,
                0,
                layers,
                RetileParams::swizzled_with_xor(swizzle, pipes, pipe_bank_xor),
            )?;
        }

        cmd_transition_image(
            ctx,
            cmd,
            dst_img.image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            VK_PIPELINE_STAGE_2_COPY_BIT,
            VK_ACCESS_2_TRANSFER_READ_BIT,
        );
        Ok(())
    })
    .expect("execute GpuRetiler on GPU");

    for (mip, layer, exp) in &expected {
        let (tw, th, td) = dst_img.mip_extent(*mip);
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            let region = VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: 0,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    mipLevel: *mip,
                    baseArrayLayer: if is_3d { 0 } else { *layer },
                    layerCount: 1,
                },
                imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                imageExtent: VkExtent3D {
                    width: tw,
                    height: th,
                    depth: td,
                },
            };
            let copy = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: dst_img.image,
                srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                dstBuffer: readback_buf.buffer,
                regionCount: 1,
                pRegions: &region,
            };
            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
            Ok(())
        })
        .expect("copy image to readback buffer");

        let got = unsafe { std::slice::from_raw_parts(readback_buf.mapped, exp.len()) };
        if got != exp.as_slice() {
            let first_diff = got
                .iter()
                .zip(exp.iter())
                .position(|(a, b)| a != b)
                .unwrap();
            panic!(
                "BIT MISMATCH for dxgi={} swizzle={:?} xor={:#x} mip={} layer={} at byte {}: got {:#04x}, expected {:#04x}",
                img_desc.dxgi_format,
                swizzle,
                pipe_bank_xor,
                mip,
                layer,
                first_diff,
                got[first_diff],
                exp[first_diff]
            );
        }
    }

    ctx.destroy_buffer_alloc(readback_buf);
    ctx.destroy_buffer_alloc(src_buf);
}

/// Runs one `spirv-val` per module, all at once.
fn assert_spirv_val_accepts(modules: &[(String, Vec<u32>)]) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut running = Vec::with_capacity(modules.len());
    for (name, words) in modules {
        let mut child = Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn spirv-val (install spirv-tools)");
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        running.push((name, child));
    }
    for (name, child) in running {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "spirv-val failed for {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn spirv_binaries_valid_all_variants() {
    let dims = [
        RetileDim::D1,
        RetileDim::D2,
        RetileDim::D3,
        RetileDim::D1Array,
        RetileDim::D2Array,
    ];
    let elems = [
        ElementSize::B1,
        ElementSize::B2,
        ElementSize::B4,
        ElementSize::B8,
        ElementSize::B16,
    ];
    let mut modules = Vec::new();
    for dim in dims {
        for elem in elems {
            modules.push((format!("({dim:?}, {elem:?})"), generate_retile_spirv(dim, elem)));
        }
    }
    for elem in elems {
        modules.push((format!("multi-2d ({elem:?})"), generate_retile_multi_2d_spirv(elem)));
    }
    for (name, words) in &modules {
        assert_eq!(words[0], 0x0723_0203, "{name}: SPIR-V magic");
        assert_eq!(words[1], 0x0001_0500, "{name}: SPIR-V 1.5");
    }
    assert_spirv_val_accepts(&modules);
}

#[test]
fn gpu_retile_multi_mip_2d_bit_exact() {
    let ctx = VkContext::global().expect("VkContext::global");
    let retiler = GpuRetiler::new(ctx).expect("GpuRetiler::new");

    let cases = [
        (61u32, 128u32, 128u32, 8u32, Swizzle::SW_64KB_S, 0x15u32, 101u64),
        (56u32, 128, 128, 8, Swizzle::SW_64KB_D, 0x2Au32, 202),
        (28u32, 128, 128, 8, Swizzle::SW_64KB_R_X, 0x3Bu32, 303),
        (71u32, 256, 256, 8, Swizzle::SW_64KB_S, 0x0Cu32, 404),
        (98u32, 256, 256, 8, Swizzle::SW_64KB_R_X, 0x1Fu32, 505),
        (28u32, 64, 64, 7, Swizzle::LINEAR, 0, 606),
    ];

    for (dxgi, w, h, mips, swizzle, xor, seed) in cases {
        let img_desc = NativeImageDesc::tex2d(dxgi, w, h, mips);
        let fmt = dxgi_format_info(dxgi).expect("valid dxgi");
        let vf_desc = Desc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth: 1,
            mips,
            element_bytes: fmt.element_bytes,
            block: fmt.block_dim,
            samples: 1,
            swizzle,
        };
        let layout = Layout::for_gpu(&vf_desc, Pipes::SERIES_X, xor).expect("Layout::for_gpu");
        let mut tiled_cpu = vec![0u8; layout.size as usize];
        let mut expected = Vec::new();
        for mip in 0..mips {
            let m = &layout.mips[mip as usize];
            let row_bytes = m.width as usize * fmt.element_bytes as usize;
            let slice_bytes = row_bytes * m.height as usize;
            let linear = fill_pattern(slice_bytes, seed ^ ((mip as u64) << 32));
            layout
                .tile(&mut tiled_cpu, mip, 0, &linear, row_bytes, slice_bytes)
                .expect("tile");
            expected.push((mip, linear));
        }

        let src_buf = ctx
            .create_buffer(
                tiled_cpu.len().max(16) as u64,
                VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                true,
            )
            .expect("create src");
        unsafe {
            std::ptr::copy_nonoverlapping(tiled_cpu.as_ptr(), src_buf.mapped, tiled_cpu.len());
        }
        let dst_img = NativeImage::create(ctx, img_desc).expect("create image");
        let max_rb = expected.iter().map(|(_, v)| v.len()).max().unwrap_or(16);
        let readback_buf = ctx
            .create_buffer(
                max_rb.max(16) as u64,
                VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                false,
            )
            .expect("create rb");

        let all_mips: Vec<(u32, u32)> = (0..mips).map(|mip| (mip, mip)).collect();
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            cmd_transition_image(
                ctx,
                cmd,
                dst_img.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_UNDEFINED,
                VK_IMAGE_LAYOUT_GENERAL,
                VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
                0,
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            );
            let mut flips_va = None;
            let mut last_pipe = VK_NULL_HANDLE;
            for chunk in all_mips.chunks(MULTI_MAX_MIPS) {
                retiler.record_retile_multi_2d(
                    cmd,
                    src_buf.device_address,
                    &dst_img,
                    chunk,
                    &layout,
                    &mut flips_va,
                    &mut last_pipe,
                )?;
            }
            cmd_transition_image(
                ctx,
                cmd,
                dst_img.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_GENERAL,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
                VK_PIPELINE_STAGE_2_COPY_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT,
            );
            Ok(())
        })
        .expect("multi-mip retile submit");

        for (mip, exp) in &expected {
            let tw = (w >> mip).max(1);
            let th = (h >> mip).max(1);
            ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                let region = VkBufferImageCopy2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                    pNext: std::ptr::null(),
                    bufferOffset: 0,
                    bufferRowLength: 0,
                    bufferImageHeight: 0,
                    imageSubresource: VkImageSubresourceLayers {
                        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                        mipLevel: *mip,
                        baseArrayLayer: 0,
                        layerCount: 1,
                    },
                    imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                    imageExtent: VkExtent3D { width: tw, height: th, depth: 1 },
                };
                let copy = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    pNext: std::ptr::null(),
                    srcImage: dst_img.image,
                    srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    dstBuffer: readback_buf.buffer,
                    regionCount: 1,
                    pRegions: &region,
                };
                unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
                Ok(())
            })
            .expect("readback");
            let got = unsafe { std::slice::from_raw_parts(readback_buf.mapped, exp.len()) };
            assert_eq!(
                got,
                exp.as_slice(),
                "multi-mip bit mismatch for dxgi={dxgi} swizzle={swizzle:?} xor={xor:#x} mip={mip}"
            );
        }

        ctx.destroy_buffer_alloc(readback_buf);
        ctx.destroy_buffer_alloc(src_buf);
    }
}

#[test]
fn gpu_retiler_is_bit_exact_across_formats_swizzles_and_dimensions() {
    let ctx = VkContext::global().expect("VkContext::global");
    let retiler = GpuRetiler::new(ctx).expect("GpuRetiler::new");

    let every_swizzle = |desc: NativeImageDesc, xor: u32, seed: u64| {
        [
            (Swizzle::LINEAR, 0),
            (Swizzle::SW_64KB_S, 0),
            (Swizzle::SW_64KB_D, 0),
            (Swizzle::SW_64KB_R_X, 0),
            (Swizzle::SW_64KB_R_X, xor),
        ]
        .map(|(swizzle, xor)| (desc, swizzle, xor, seed))
    };
    let tex1d = NativeImageDesc {
        dxgi_format: 28,
        image_type: VK_IMAGE_TYPE_1D,
        width: 193,
        height: 1,
        depth: 1,
        mip_levels: 4,
        array_layers: 1,
        samples: VK_SAMPLE_COUNT_1_BIT,
        usage: VK_IMAGE_USAGE_SAMPLED_BIT
            | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
            | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
        flags: 0,
        is_cube: false,
        exclusive: false,
    };

    let mut cases = Vec::new();
    cases.extend(every_swizzle(NativeImageDesc::tex2d(28, 137, 91, 8), 0x15, 0xA11CE));
    cases.extend(every_swizzle(NativeImageDesc::tex2d(71, 256, 192, 6), 0x0B, 0xBC10));
    for dxgi in [98u32, 99] {
        cases.extend(every_swizzle(NativeImageDesc::tex2d(dxgi, 260, 140, 6), 0x1D, 0xBC70));
    }
    for dxgi in [61u32, 54, 10, 2] {
        let desc = NativeImageDesc::tex2d(dxgi, 96, 72, 5);
        cases.push((desc, Swizzle::SW_64KB_S, 0, 0xE1E0 + u64::from(dxgi)));
        cases.push((desc, Swizzle::SW_64KB_R_X, 0x09, 0xE2E0 + u64::from(dxgi)));
    }
    cases.push((NativeImageDesc::tex2d_array(98, 128, 128, 4, 4), Swizzle::SW_64KB_R_X, 0x07, 0xA88A));
    cases.push((NativeImageDesc::tex3d(28, 48, 36, 20, 4), Swizzle::SW_64KB_S, 0, 0x3D3D));
    cases.push((tex1d, Swizzle::LINEAR, 0, 0x1D1D));

    for (desc, swizzle, xor, seed) in cases {
        verify_gpu_retile_bit_exact(ctx, &retiler, desc, swizzle, Pipes::SERIES_X, xor, seed);
    }
}

fn compose_attachment_view(ctx: &VkContext, image: &NativeImage) -> VkImageView {
    let view_info = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        image: image.image,
        viewType: VK_IMAGE_VIEW_TYPE_2D,
        format: image.format_info.vk_format,
        components: VkComponentMapping::default(),
        subresourceRange: VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        },
    };
    let mut dst_view = VK_NULL_HANDLE;
    assert_eq!(
        unsafe {
            (ctx.dev.create_image_view)(ctx.device, &view_info, std::ptr::null(), &mut dst_view)
        },
        VK_SUCCESS
    );
    dst_view
}

#[test]
fn present_compose_rgba_to_bgra() {
    let ctx = VkContext::global().expect("VkContext::global");
    let retiler = GpuRetiler::new(ctx).expect("GpuRetiler::new");
    let composer = Composer::new(ctx, VK_FORMAT_B8G8R8A8_UNORM, Output::Sdr).expect("Composer::new");

    let w = 16u32;
    let h = 16u32;
    let src_img =
        NativeImage::create(ctx, NativeImageDesc::tex2d(28, w, h, 1)).unwrap();
    let mut dst_desc = NativeImageDesc::tex2d(87, w, h, 1);
    dst_desc.usage |= VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    let dst_img = NativeImage::create(ctx, dst_desc).unwrap();
    let dst_view = compose_attachment_view(ctx, &dst_img);

    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        pixels.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]);
    }
    let src_buf = ctx
        .create_buffer(
            pixels.len() as u64,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            true,
        )
        .unwrap();
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), src_buf.mapped, pixels.len()) };

    let rb = ctx
        .create_buffer(
            pixels.len() as u64,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )
        .unwrap();

    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        cmd_transition_image(
            ctx,
            cmd,
            src_img.image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            VK_IMAGE_LAYOUT_UNDEFINED,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_PIPELINE_STAGE_2_NONE,
            VK_ACCESS_2_NONE,
            VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
        );
        retiler.record_retile(
            cmd,
            src_buf.device_address,
            &src_img,
            0,
            0,
            1,
            RetileParams::linear(w * 4, u64::from(w * h * 4)),
        )?;
        composer.record(
            cmd,
            &[Plane {
                image: &src_img,
                space: Space::Srgb,
                source: None,
                placement: None,
                key: None,
            }],
            dst_img.image,
            dst_view,
            VkExtent2D {
                width: w,
                height: h,
            },
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            true,
            None,
            &[],
        );
        let region = VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            bufferOffset: 0,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D {
                width: w,
                height: h,
                depth: 1,
            },
        };
        let copy = VkCopyImageToBufferInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
            pNext: std::ptr::null(),
            srcImage: dst_img.image,
            srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            dstBuffer: rb.buffer,
            regionCount: 1,
            pRegions: &region,
        };
        unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
        Ok(())
    })
    .unwrap();

    let got = unsafe { std::slice::from_raw_parts(rb.mapped, pixels.len()) };
    for px in got.as_chunks::<4>().0 {
        assert_eq!(px, &[0x33, 0x22, 0x11, 0x44]);
    }

    unsafe { (ctx.dev.destroy_image_view)(ctx.device, dst_view, std::ptr::null()) };
    ctx.destroy_buffer_alloc(rb);
    ctx.destroy_buffer_alloc(src_buf);
}

fn pq_encode_code(nits: f64) -> u32 {
    let m1 = 2610.0 / 16384.0;
    let m2 = 2523.0 / 32.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = 2413.0 / 128.0;
    let c3 = 2392.0 / 128.0;
    let l = (nits / 10_000.0).clamp(0.0, 1.0).powf(m1);
    (((c1 + c2 * l) / (1.0 + c3 * l)).powf(m2) * 1023.0).round() as u32
}

fn pq_decode_code(code: u32) -> f64 {
    let m1 = 2610.0 / 16384.0;
    let m2 = 2523.0 / 32.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = 2413.0 / 128.0;
    let c3 = 2392.0 / 128.0;
    let v = f64::from(code) / 1023.0;
    let p = v.powf(1.0 / m2);
    10_000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

fn pq10_pixel(rgb: u32, alpha: u32) -> [u8; 4] {
    let packed = rgb | (rgb << 10) | (rgb << 20) | (alpha << 30);
    packed.to_le_bytes()
}

fn upload_hdr_test_image(
    ctx: &'static VkContext,
    composer: &Composer,
    retiler: &GpuRetiler,
    scene_pixels: &[u8],
    scene_extent: VkExtent2D,
    overlay_pixels: &[u8],
    overlay_extent: VkExtent2D,
) -> Vec<u8> {
    let scene = NativeImage::create(
        ctx,
        NativeImageDesc::tex2d(24, scene_extent.width, scene_extent.height, 1),
    )
    .expect("create packed PQ scene image");
    let overlay = NativeImage::create(
        ctx,
        NativeImageDesc::tex2d(28, overlay_extent.width, overlay_extent.height, 1),
    )
    .expect("create SDR overlay image");
    assert_eq!(scene_pixels.len(), (scene_extent.width * scene_extent.height * 4) as usize);
    assert_eq!(overlay_pixels.len(), (overlay_extent.width * overlay_extent.height * 4) as usize);

    let upload = |pixels: &[u8]| {
        let buffer = ctx
            .create_buffer(
                pixels.len() as u64,
                VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                true,
            )
            .expect("create HDR fixture upload buffer");
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), buffer.mapped.cast(), pixels.len()) };
        buffer
    };
    let scene_upload = upload(scene_pixels);
    let overlay_upload = upload(overlay_pixels);

    let mut target_desc = NativeImageDesc::tex2d(24, overlay_extent.width, overlay_extent.height, 1);
    target_desc.usage |= VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    let target = NativeImage::create(ctx, target_desc).expect("create packed HDR output image");
    let target_view = compose_attachment_view(ctx, &target);
    let bytes = (overlay_extent.width * overlay_extent.height * 4) as usize;
    let readback = ctx
        .create_buffer(
            bytes as u64,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )
        .expect("create HDR fixture readback buffer");

    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        for image in [&scene, &overlay] {
            cmd_transition_image(
                ctx,
                cmd,
                image.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                VK_IMAGE_LAYOUT_UNDEFINED,
                VK_IMAGE_LAYOUT_GENERAL,
                VK_PIPELINE_STAGE_2_NONE,
                VK_ACCESS_2_NONE,
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            );
        }
        retiler.record_retile(
            cmd,
            scene_upload.device_address,
            &scene,
            0,
            0,
            1,
            RetileParams::linear(
                scene_extent.width * 4,
                u64::from(scene_extent.width * scene_extent.height * 4),
            ),
        )?;
        retiler.record_retile(
            cmd,
            overlay_upload.device_address,
            &overlay,
            0,
            0,
            1,
            RetileParams::linear(
                overlay_extent.width * 4,
                u64::from(overlay_extent.width * overlay_extent.height * 4),
            ),
        )?;
        // PresentX can give the HUD first. Resolve it exactly as the presenter does.
        let mut planes = [
            Plane { image: &overlay, source: None, placement: None, space: Space::Srgb, key: None },
            Plane { image: &scene, source: None, placement: None, space: Space::Pq, key: None },
        ];
        super::compose::scene_first(&mut planes);
        assert_eq!(planes.last().unwrap().space, Space::Srgb);
        let composition = composer.prepare_hdr10(&planes, overlay_extent)?;
        composer.record_prepared_hdr10(
            cmd,
            &composition,
            target.image,
            target_view,
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            None,
            &[],
        );
        let region = VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            bufferOffset: 0,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D {
                width: overlay_extent.width,
                height: overlay_extent.height,
                depth: 1,
            },
        };
        let copy = VkCopyImageToBufferInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
            pNext: std::ptr::null(),
            srcImage: target.image,
            srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            dstBuffer: readback.buffer,
            regionCount: 1,
            pRegions: &region,
        };
        unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
        Ok(())
    })
    .expect("compose and read back HDR fixture");

    let result = unsafe { std::slice::from_raw_parts(readback.mapped.cast::<u8>(), bytes) }.to_vec();
    unsafe { (ctx.dev.destroy_image_view)(ctx.device, target_view, std::ptr::null()) };
    ctx.destroy_buffer_alloc(readback);
    ctx.destroy_buffer_alloc(overlay_upload);
    ctx.destroy_buffer_alloc(scene_upload);
    result
}

fn assert_rgb10_near(packed: u32, expected: [u32; 3], context: &str) {
    assert_eq!(packed >> 30, 3, "{context}: output must be opaque");
    let actual = [
        packed & 0x3ff,
        (packed >> 10) & 0x3ff,
        (packed >> 20) & 0x3ff,
    ];
    for (channel, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
        assert!(
            actual.abs_diff(expected) <= 3,
            "{context}: channel {channel}, actual {actual}, expected {expected} (packed {packed:#010x})"
        );
    }
}

#[test]
fn present_compose_hdr10_sdr_overlay_and_linear_resampling() {
    let ctx = VkContext::global().expect("VkContext::global");
    let retiler = GpuRetiler::new(ctx).expect("GpuRetiler::new");
    let composer =
        Composer::new(ctx, VK_FORMAT_A2B10G10R10_UNORM_PACK32, Output::Hdr10).expect("Composer::new");

    let scene_code = pq_encode_code(100.0);
    let scene_pixels: Vec<_> = (0..4)
        .chain(0..4)
        .flat_map(|alpha| pq10_pixel(scene_code, alpha))
        .collect();
    let overlay_pixels: Vec<_> = [[0, 0, 0, 0]; 4]
        .into_iter()
        .chain([[128, 0, 0, 128]; 4])
        .flatten()
        .collect();
    let extent = VkExtent2D {
        width: 8,
        height: 1,
    };
    let output = upload_hdr_test_image(
        ctx,
        &composer,
        &retiler,
        &scene_pixels,
        extent,
        &overlay_pixels,
        extent,
    );
    let pixels = output
        .as_chunks::<4>().0.iter()
        .map(|px| u32::from_le_bytes(*px))
        .collect::<Vec<_>>();
    let scene_nits = pq_decode_code(scene_code);
    let alpha = 128.0 / 255.0;
    let matrix_red = [0.6274, 0.0691, 0.0164];
    let blend = matrix_red.map(|coefficient| {
        let over = coefficient * 203.0 * alpha;
        scene_nits * (1.0 - alpha) + over
    });
    let expected_scene = pq_encode_code(scene_nits);
    for &pixel in &pixels[..4] {
        assert_rgb10_near(
            pixel,
            [expected_scene; 3],
            "transparent overlay preserves neutral PQ scene",
        );
    }
    for &pixel in &pixels[4..] {
        assert_rgb10_near(
            pixel,
            blend.map(pq_encode_code),
            "half-alpha SDR red blends in linear BT.2020 at 203-nit white",
        );
    }

    let light_code = pq_encode_code(400.0);
    let black = pq10_pixel(0, 3);
    let light = pq10_pixel(light_code, 3);
    // At (1, 1) a unit footprint covers half or a quarter of the bright column
    // when enlarging. Reducing 3:2 covers half a texel out of a width of 1.5.
    let row = [black, light, black];
    for (src, dst, coverage) in [(2, 3, 0.5), (2, 4, 0.25), (3, 2, 1.0 / 3.0)] {
        let scene = row[..src as usize].repeat(src as usize);
        let output = upload_hdr_test_image(
            ctx,
            &composer,
            &retiler,
            scene.as_flattened(),
            VkExtent2D { width: src, height: src },
            &vec![0; (dst * dst * 4) as usize],
            VkExtent2D { width: dst, height: dst },
        );
        let pixel = u32::from_le_bytes(output.as_chunks::<4>().0[dst as usize + 1]);
        let expected = pq_encode_code(pq_decode_code(light_code) * coverage);
        assert_rgb10_near(pixel, [expected; 3], &format!("linear PQ coverage at (1, 1) scaling {src} to {dst}"));
    }
}

#[test]
fn compose_shaders_valid() {
    use super::compose::{Filter, Transfer, fragment_spirv, plane_filters, vertex_spirv};
    let mut all = vec![("vertex".to_string(), vertex_spirv())];
    // Every variant a composer builds: the HDR grid's texel and area filters, sRGB views and
    // premultiplied planes only of SDR planes, and the grid's PQ encode alone.
    let transfers = [Transfer::Sdr, Transfer::PqToSdr, Transfer::LinearizeSdr, Transfer::DecodePq];
    for transfer in transfers {
        let sdr_plane = matches!(transfer, Transfer::Sdr | Transfer::LinearizeSdr);
        let grid = matches!(transfer, Transfer::LinearizeSdr | Transfer::DecodePq);
        for srgb_view in [false, true].into_iter().filter(|&v| sdr_plane || !v) {
            for over in [false, true] {
                for filter in plane_filters(grid) {
                    all.push((
                        format!("fragment {transfer:?} srgb={srgb_view} over={over} filter={filter:?}"),
                        fragment_spirv(srgb_view, over, filter, transfer, None),
                    ));
                    // The corrected bottom planes of an SDR target.
                    if !over && !grid {
                        let grade = super::compose::grade::Grade::new(super::compose::grade::Asked::DEFAULT);
                        all.push((
                            format!("fragment {transfer:?} srgb={srgb_view} corrected filter={filter:?}"),
                            fragment_spirv(srgb_view, over, filter, transfer, grade),
                        ));
                    }
                }
            }
        }
    }
    all.push(("fragment EncodePq".to_string(), fragment_spirv(false, false, Filter::Bilinear, Transfer::EncodePq, None)));
    for (name, words) in &all {
        assert_eq!(words[0], 0x0723_0203, "{name}: SPIR-V magic");
    }
    assert_spirv_val_accepts(&all);
}

#[test]
#[ignore = "hardware: RADV with the private shadow-pair entry"]
fn shadow_pair_exposes_every_depth_texel_as_color_and_back() {
    let ctx = VkContext::global().unwrap();
    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let general = VK_IMAGE_LAYOUT_GENERAL;
    for (width, height, layers) in [
        (128, 128, 6),
        (256, 256, 6),
        (768, 768, 6),
        (513, 333, 2),
        (256, 256, 3),
        (512, 512, 3),
        (1024, 1024, 3),
        (512, 512, 1),
        (1024, 1024, 1),
        (2048, 2048, 1),
    ] {
        let descs = [55, 56].map(|format| {
            let mut d = NativeImageDesc::tex2d_array(format, width, height, layers, 1);
            d.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
            d
        });
        let reqs = NativeImage::query_memory_requirements(ctx, &descs[0], true).unwrap();
        let heap = super::image::SharedMemoryHeap::allocate(ctx, reqs.size, reqs.memoryTypeBits).unwrap();
        let at = |room| NativeImage::shadow_pair(ctx, descs, heap.memory, 0, room, heap.memory_type);
        let pair = at(reqs.size).expect("a shared depth map");
        let mut mismatch = descs;
        mismatch[1].width -= 1;
        assert!(
            NativeImage::shadow_pair(ctx, mismatch, heap.memory, 0, reqs.size, heap.memory_type).is_none(),
            "a different storage extent must be rejected even if it fits"
        );
        assert!(
            at(pair[0].memory_size - 1).is_none(),
            "must not overwrite the next target"
        );
        let bytes = u64::from(width * height * layers * 2);
        let upload = ctx
            .create_buffer(bytes, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, host, false)
            .unwrap();
        let read = ctx
            .create_buffer(bytes, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false)
            .unwrap();
        let aspects = [VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_ASPECT_COLOR_BIT];
        let region = |aspect| VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            bufferOffset: 0,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: aspect,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: layers,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D {
                width,
                height,
                depth: 1,
            },
        };
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            for i in 0..2 {
                cmd_transition_image(
                    ctx,
                    cmd,
                    pair[i].image,
                    aspects[i],
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    general,
                    VK_PIPELINE_STAGE_2_NONE,
                    VK_ACCESS_2_NONE,
                    VK_PIPELINE_STAGE_2_COPY_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                );
            }
            Ok(())
        })
        .unwrap();
        for src in 0..2 {
            let dst = 1 - src;
            let expected = fill_pattern(bytes as usize, 123 + src as u64);
            // SAFETY: the upload buffer holds exactly this pattern, between submissions.
            unsafe { std::ptr::copy_nonoverlapping(expected.as_ptr(), upload.mapped, expected.len()) };
            ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                let up = VkCopyBufferToImageInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                    pNext: std::ptr::null(),
                    srcBuffer: upload.buffer,
                    dstImage: pair[src].image,
                    dstImageLayout: general,
                    regionCount: 1,
                    pRegions: &region(aspects[src]),
                };
                unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &up) };
                super::arena::tests::for_a_copy(ctx, cmd);
                let down = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    pNext: std::ptr::null(),
                    srcImage: pair[dst].image,
                    srcImageLayout: general,
                    dstBuffer: read.buffer,
                    regionCount: 1,
                    pRegions: &region(aspects[dst]),
                };
                unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &down) };
                super::arena::tests::for_the_cpu(ctx, cmd);
                Ok(())
            })
            .unwrap();
            let got = super::arena::tests::read(&read, bytes);
            if let Some(at) = got.iter().zip(&expected).position(|(a, b)| a != b) {
                panic!(
                    "{width}x{height}x{layers} from {} byte {at}: {} != {}",
                    descs[src].dxgi_format, got[at], expected[at]
                );
            }
        }
        ctx.destroy_buffer_alloc(upload);
        ctx.destroy_buffer_alloc(read);
    }
}
