//! Offline deterministic multi-backend upscaler replay.
//!
//! Reads a `.pvup` capture recorded by [`super::capture`], feeds the exact same pre-upscale HDR
//! `color`, `depth`, `motion vectors`, and jitter metadata through any supported upscaler backend
//! (`bilinear`, `dlss:m`, `dlss:k`, `dlss:l`, `dlss:j`, `dlss:e`, `dlss:f`) on PengVIn's
//! `VkContext`, measures exact GPU execution time via Vulkan timestamp queries, and computes
//! tonemapped PSNR, SSIM, MAE, and temporal stability against the captured reference output.

use std::time::Instant;

use crate::vk::context::VkContext;
use crate::vk::dlssg::replay::{image_metrics_rgba, image_ssim_rgba};
use crate::vk::dlssg::{COLOUR, OwnImage, barrier, image_barrier};
use crate::vk::ffi::*;

use super::capture::{CapturedFrame, FileHeader};
use super::dlss::{self, Preset, Reconstruction};
use super::{
    FFX_R9G9B9E5_SHAREDEXP, FFX_R11G11B10_FLOAT, FFX_R16G16_FLOAT, FFX_R16G16B16A16_FLOAT,
    FFX_R32_FLOAT, FFX_TEXTURE2D, FFX_USAGE_DEPTHTARGET, FFX_USAGE_UAV, Image, Upscale,
    VK_B10G11R11_UFLOAT, VK_D32_SFLOAT, VK_E5B9G9R9_UFLOAT, VK_R16G16_SFLOAT,
    VK_R16G16B16A16_SFLOAT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpscalerSpec {
    Bilinear,
    Dlss(Preset),
}

impl UpscalerSpec {
    pub fn parse(text: &str) -> Result<Self, String> {
        let lower = text.to_ascii_lowercase();
        if lower == "bilinear" || lower == "blit" {
            return Ok(Self::Bilinear);
        }
        if let Some(rest) = lower.strip_prefix("dlss") {
            let preset_str = rest.strip_prefix(':').unwrap_or("m");
            let preset = match preset_str {
                "m" => Preset::M,
                "l" => Preset::L,
                "k" => Preset::K,
                "j" => Preset::J,
                "f" => Preset::F,
                "e" => Preset::E,
                other => return Err(format!("unknown DLSS preset '{other}' (expected e, f, j, k, l, m)")),
            };
            return Ok(Self::Dlss(preset));
        }
        Err(format!(
            "unknown upscaler backend '{text}' (expected bilinear, dlss, dlss:e|f|j|k|l|m)"
        ))
    }

    pub fn label(&self) -> String {
        match self {
            Self::Bilinear => "bilinear".into(),
            Self::Dlss(p) => format!("dlss_{}", format!("{p:?}").to_ascii_lowercase()),
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            Self::Bilinear => "Bilinear".into(),
            Self::Dlss(p) => format!("DLSS Preset {p:?}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct UpscalerReport {
    pub spec: UpscalerSpec,
    pub init_ms: f64,
    pub frames_evaluated: usize,
    pub gpu_ms_mean: f64,
    pub gpu_ms_p50: f64,
    pub gpu_ms_p95: f64,
    pub gpu_ms_p99: f64,
    pub ref_psnr_db: Option<f64>,
    pub ref_ssim: Option<f64>,
    pub ref_mae: Option<f64>,
    pub temporal_mae: Option<f64>,
}

pub struct ReplayStep<'a> {
    pub step: usize,
    pub output_rgba: &'a [u8],
    pub reference_rgba: &'a [u8],
    pub gpu_ms: f64,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) & 1) as u32;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let mant = (bits & 0x3ff) as u32;
    let f_bits = if exp == 0 {
        if mant == 0 {
            sign << 31
        } else {
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3ff;
            (sign << 31) | (e << 23) | (m << 13)
        }
    } else if exp == 31 {
        (sign << 31) | (0xff << 23) | (mant << 13)
    } else {
        (sign << 31) | ((exp + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(f_bits)
}

fn tonemap_srgb(v: f32) -> u8 {
    let x = v.max(0.0);
    // ACES filmic approximation (Narkowicz 2015) + sRGB OETF.
    let mapped = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
    let c = mapped.clamp(0.0, 1.0);
    let srgb = if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Converts raw HDR output bytes (`R16G16B16A16_SFLOAT` or `B10G11R11_UFLOAT`) to tonemapped RGBA8.
pub fn hdr_to_rgba8(raw: &[u8], format: VkFormat, width: u32, height: u32) -> Vec<u8> {
    let pixels = width as usize * height as usize;
    let mut out = vec![0u8; pixels * 4];
    match format as u32 {
        VK_R16G16B16A16_SFLOAT => {
            for (i, chunk) in raw.chunks_exact(8).take(pixels).enumerate() {
                let r = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
                let g = f16_to_f32(u16::from_le_bytes([chunk[2], chunk[3]]));
                let b = f16_to_f32(u16::from_le_bytes([chunk[4], chunk[5]]));
                out[i * 4] = tonemap_srgb(r);
                out[i * 4 + 1] = tonemap_srgb(g);
                out[i * 4 + 2] = tonemap_srgb(b);
                out[i * 4 + 3] = 255;
            }
        }
        VK_B10G11R11_UFLOAT => {
            let decode_uf = |bits: u32, mant_bits: u32| -> f32 {
                let exp = (bits >> mant_bits) & 0x1f;
                let mant = bits & ((1 << mant_bits) - 1);
                if exp == 0 {
                    (mant as f32) * 2.0f32.powi(-14 - mant_bits as i32)
                } else if exp == 31 {
                    0.0
                } else {
                    (1.0 + (mant as f32) / (1 << mant_bits) as f32) * 2.0f32.powi(exp as i32 - 15)
                }
            };
            for (i, chunk) in raw.chunks_exact(4).take(pixels).enumerate() {
                let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let r = decode_uf(word & 0x7ff, 6);
                let g = decode_uf((word >> 11) & 0x7ff, 6);
                let b = decode_uf((word >> 22) & 0x3ff, 5);
                out[i * 4] = tonemap_srgb(r);
                out[i * 4 + 1] = tonemap_srgb(g);
                out[i * 4 + 2] = tonemap_srgb(b);
                out[i * 4 + 3] = 255;
            }
        }
        _ => {
            for i in 0..pixels {
                out[i * 4 + 3] = 255;
            }
        }
    }
    out
}

fn ffx_format_of(vk: VkFormat) -> u32 {
    match vk as u32 {
        VK_R16G16B16A16_SFLOAT => FFX_R16G16B16A16_FLOAT,
        VK_B10G11R11_UFLOAT => FFX_R11G11B10_FLOAT,
        VK_E5B9G9R9_UFLOAT => FFX_R9G9B9E5_SHAREDEXP,
        VK_R16G16_SFLOAT => FFX_R16G16_FLOAT,
        _ => FFX_R32_FLOAT,
    }
}

pub fn run_backend(
    ctx: &'static VkContext,
    header: &FileHeader,
    frames: &[CapturedFrame],
    spec: UpscalerSpec,
    dlss_folder: Option<&std::path::Path>,
    mut on_step: impl FnMut(ReplayStep<'_>) -> Result<(), String>,
) -> Result<UpscalerReport, String> {
    let [rw, rh] = header.render_size;
    let [ow, oh] = header.output_size;
    let init_start = Instant::now();

    let mut dlss_ctx = match spec {
        UpscalerSpec::Bilinear => None,
        UpscalerSpec::Dlss(preset) => {
            let folder = dlss_folder.ok_or_else(|| String::from("DLSS folder not configured"))?;
            let files = dlss::Files::new(folder, preset, Reconstruction::Off);
            Some(dlss::Upscaler::new(&files, header.upscaler_flags, [rw, rh], [ow, oh])?)
        }
    };
    let init_ms = init_start.elapsed().as_secs_f64() * 1000.0;

    let usage_in = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_SAMPLED_BIT;
    let usage_out = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_STORAGE_BIT;

    let color_img = OwnImage::new(ctx, [rw, rh], header.color_format, usage_in, VK_IMAGE_ASPECT_COLOR_BIT, "up color")?;
    let depth_img = OwnImage::new(ctx, [rw, rh], header.depth_format, usage_in, header.depth_aspect, "up depth")?;
    let motion_img = OwnImage::new(ctx, [rw, rh], header.motion_format, usage_in, VK_IMAGE_ASPECT_COLOR_BIT, "up motion")?;
    let output_img = OwnImage::new(ctx, [ow, oh], header.output_format, usage_out, VK_IMAGE_ASPECT_COLOR_BIT, "up output")?;

    let (cb, db, mb, ob) = (
        header.color_bytes(),
        header.depth_bytes(),
        header.motion_bytes(),
        header.output_bytes(),
    );
    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let host_cached = host | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
    let staging = ctx
        .create_buffer((cb + db + mb) as u64, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, host, false)
        .map_err(|e| e.to_string())?;
    let readback = ctx
        .create_buffer(ob as u64, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host_cached, false)
        .or_else(|_| ctx.create_buffer(ob as u64, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false))
        .map_err(|e| e.to_string())?;

    let qp_info = VkQueryPoolCreateInfo {
        sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        queryType: VK_QUERY_TYPE_TIMESTAMP,
        queryCount: 2,
        pipelineStatistics: 0,
    };
    let mut query_pool: VkQueryPool = VK_NULL_HANDLE;
    // SAFETY: valid device and query pool create info.
    let r = unsafe { (ctx.dev.create_query_pool)(ctx.device, &qp_info, std::ptr::null(), &mut query_pool) };
    if r != VK_SUCCESS {
        ctx.destroy_buffer_alloc(staging);
        ctx.destroy_buffer_alloc(readback);
        return Err(format!("vkCreateQueryPool failed: {r}"));
    }

    let make_desc = |vk: VkFormat, size: [u32; 2], usage: u32| -> [u32; 8] {
        [FFX_TEXTURE2D, ffx_format_of(vk), size[0], size[1], 1, 1, 0, usage]
    };
    let depth_usage = if header.depth_format == VK_D32_SFLOAT as VkFormat {
        FFX_USAGE_DEPTHTARGET
    } else {
        0
    };

    let region = |offset: usize, aspect: VkFlags, size: [u32; 2]| VkBufferImageCopy2 {
        sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        bufferOffset: offset as u64,
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: VkImageSubresourceLayers {
            aspectMask: aspect,
            mipLevel: 0,
            baseArrayLayer: 0,
            layerCount: 1,
        },
        imageOffset: VkOffset3D::default(),
        imageExtent: VkExtent3D {
            width: size[0],
            height: size[1],
            depth: 1,
        },
    };

    let mut gpu_ms_samples = Vec::new();
    let mut psnr_sum = 0.0;
    let mut ssim_sum = 0.0;
    let mut mae_sum = 0.0;
    let mut temporal_sum = 0.0;
    let mut temporal_count = 0usize;
    let mut prev_out_rgba: Option<Vec<u8>> = None;
    let mut step_err: Option<String> = None;

    for (step, frame) in frames.iter().enumerate() {
        // SAFETY: staging is host-visible and idle between one-shot submissions.
        let dst = unsafe { std::slice::from_raw_parts_mut(staging.mapped, cb + db + mb) };
        dst[..cb].copy_from_slice(&frame.color);
        dst[cb..cb + db].copy_from_slice(&frame.depth);
        dst[cb + db..cb + db + mb].copy_from_slice(&frame.motion);

        let mut dispatch_err: Option<String> = None;
        let submit = ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            let layouts: Vec<_> = [
                color_img.to_general(),
                depth_img.to_general(),
                motion_img.to_general(),
                output_img.to_general(),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !layouts.is_empty() {
                barrier(ctx, cmd, &layouts);
            }
            for (img, r) in [
                (color_img.image, region(0, VK_IMAGE_ASPECT_COLOR_BIT, [rw, rh])),
                (depth_img.image, region(cb, header.depth_aspect, [rw, rh])),
                (motion_img.image, region(cb + db, VK_IMAGE_ASPECT_COLOR_BIT, [rw, rh])),
            ] {
                let info = VkCopyBufferToImageInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                    pNext: std::ptr::null(),
                    srcBuffer: staging.buffer,
                    dstImage: img,
                    dstImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                    regionCount: 1,
                    pRegions: &r,
                };
                // SAFETY: recording command buffer; staging and images are live.
                unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &info) };
            }
            barrier(
                ctx,
                cmd,
                &[
                    image_barrier(color_img.image, COLOUR, VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_GENERAL),
                    image_barrier(depth_img.image, depth_img.range(), VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_GENERAL),
                    image_barrier(motion_img.image, COLOUR, VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_GENERAL),
                    image_barrier(output_img.image, COLOUR, VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_GENERAL),
                ],
            );

            unsafe {
                (ctx.dev.cmd_reset_query_pool)(cmd, query_pool, 0, 2);
                (ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT, query_pool, 0);
            }

            if let Some(dlss_up) = dlss_ctx.as_mut() {
                let u = Upscale {
                    cmd,
                    color: Image { image: color_img.image, description: make_desc(header.color_format, [rw, rh], 0) },
                    depth: Image { image: depth_img.image, description: make_desc(header.depth_format, [rw, rh], depth_usage) },
                    motion: Image { image: motion_img.image, description: make_desc(header.motion_format, [rw, rh], 0) },
                    exposure: None,
                    reactive: None,
                    transparency: None,
                    output: Image { image: output_img.image, description: make_desc(header.output_format, [ow, oh], FFX_USAGE_UAV) },
                    input_addresses: [0; 3],
                    output_view: output_img.view,
                };
                let dlss_frame = dlss::Frame {
                    render: frame.meta.render_size,
                    output: frame.meta.output_size,
                    jitter: frame.meta.jitter,
                    motion_scale: frame.meta.motion_scale,
                    reset: step == 0 || frame.meta.reset != 0,
                    pre_exposure: frame.meta.pre_exposure,
                    frame_ms: frame.meta.frame_ms,
                    camera: None,
                    near: frame.meta.near,
                    far: frame.meta.far,
                    fov: frame.meta.fov,
                    context_flags: frame.meta.flags,
                };
                if let Err(why) = dlss_up.record(&u, &dlss_frame) {
                    dispatch_err = Some(why);
                }
            } else {
                // Bilinear baseline via Vulkan blit.
                let layers = VkImageSubresourceLayers {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    mipLevel: 0,
                    baseArrayLayer: 0,
                    layerCount: 1,
                };
                let blit_region = VkImageBlit2 {
                    sType: VK_STRUCTURE_TYPE_IMAGE_BLIT_2,
                    pNext: std::ptr::null(),
                    srcSubresource: layers,
                    srcOffsets: [
                        VkOffset3D::default(),
                        VkOffset3D { x: rw as i32, y: rh as i32, z: 1 },
                    ],
                    dstSubresource: layers,
                    dstOffsets: [
                        VkOffset3D::default(),
                        VkOffset3D { x: ow as i32, y: oh as i32, z: 1 },
                    ],
                };
                let info = VkBlitImageInfo2 {
                    sType: VK_STRUCTURE_TYPE_BLIT_IMAGE_INFO_2,
                    pNext: std::ptr::null(),
                    srcImage: color_img.image,
                    srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                    dstImage: output_img.image,
                    dstImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                    regionCount: 1,
                    pRegions: &blit_region,
                    filter: VK_FILTER_LINEAR,
                };
                unsafe { (ctx.dev.cmd_blit_image2)(cmd, &info) };
            }

            unsafe {
                (ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT, query_pool, 1);
            }

            barrier(
                ctx,
                cmd,
                &[image_barrier(output_img.image, COLOUR, VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_GENERAL)],
            );
            let out_r = region(0, VK_IMAGE_ASPECT_COLOR_BIT, [ow, oh]);
            let copy_out = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: output_img.image,
                srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                dstBuffer: readback.buffer,
                regionCount: 1,
                pRegions: &out_r,
            };
            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy_out) };
            Ok(())
        });

        if let Err(e) = submit {
            step_err = Some(format!("upscaler replay submit failed at step {step}: {e}"));
            break;
        }
        if let Some(why) = dispatch_err {
            step_err = Some(why);
            break;
        }

        let mut ts = [0u64; 2];
        let qres = unsafe {
            (ctx.dev.get_query_pool_results)(
                ctx.device,
                query_pool,
                0,
                2,
                size_of::<[u64; 2]>(),
                ts.as_mut_ptr().cast(),
                size_of::<u64>() as u64,
                VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT,
            )
        };
        let gpu_ms = if qres == VK_SUCCESS && ts[1] >= ts[0] {
            (ts[1] - ts[0]) as f64 * f64::from(ctx.timestamp_period_ns) / 1_000_000.0
        } else {
            0.0
        };
        if step >= 2 {
            gpu_ms_samples.push(gpu_ms);
        }

        // SAFETY: one-shot submission finished; readback holds output image.
        let out_raw = unsafe { std::slice::from_raw_parts(readback.mapped, ob) };
        let out_rgba = hdr_to_rgba8(out_raw, header.output_format, ow, oh);
        let ref_rgba = hdr_to_rgba8(&frame.reference_output, header.output_format, ow, oh);

        let (psnr, mae) = image_metrics_rgba(&out_rgba, &ref_rgba);
        let ssim = image_ssim_rgba(&out_rgba, &ref_rgba, ow, oh);
        psnr_sum += psnr;
        ssim_sum += ssim;
        mae_sum += mae;

        if let Some(prev) = &prev_out_rgba {
            let (_, t_mae) = image_metrics_rgba(&out_rgba, prev);
            temporal_sum += t_mae;
            temporal_count += 1;
        }
        prev_out_rgba = Some(out_rgba.clone());

        if let Err(why) = on_step(ReplayStep {
            step,
            output_rgba: &out_rgba,
            reference_rgba: &ref_rgba,
            gpu_ms,
        }) {
            step_err = Some(why);
            break;
        }
    }

    unsafe { (ctx.dev.destroy_query_pool)(ctx.device, query_pool, std::ptr::null()) };
    ctx.destroy_buffer_alloc(staging);
    ctx.destroy_buffer_alloc(readback);

    if let Some(why) = step_err {
        return Err(why);
    }

    let mut sorted = gpu_ms_samples.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mean = if gpu_ms_samples.is_empty() {
        0.0
    } else {
        gpu_ms_samples.iter().sum::<f64>() / gpu_ms_samples.len() as f64
    };
    let n = frames.len().max(1) as f64;
    Ok(UpscalerReport {
        spec,
        init_ms,
        frames_evaluated: frames.len(),
        gpu_ms_mean: mean,
        gpu_ms_p50: percentile(&sorted, 0.50),
        gpu_ms_p95: percentile(&sorted, 0.95),
        gpu_ms_p99: percentile(&sorted, 0.99),
        ref_psnr_db: (!frames.is_empty()).then(|| psnr_sum / n),
        ref_ssim: (!frames.is_empty()).then(|| ssim_sum / n),
        ref_mae: (!frames.is_empty()).then(|| mae_sum / n),
        temporal_mae: (temporal_count > 0).then(|| temporal_sum / temporal_count as f64),
    })
}
