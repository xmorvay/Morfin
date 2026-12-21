//! Offline deterministic multi-backend frame generation replay.
//!
//! Reads a `.pvfg` capture recorded by [`super::capture::Recorder`], feeds the exact same
//! `backbuffer`, `depth`, `motion vectors`, and camera metadata through any supported Vulkan FG
//! backend (`anr`, `xefg`, `dlssg`, `dlssg-lite`) on PengVIn's `VkContext`, measures exact GPU
//! execution time via Vulkan timestamp queries, and optionally computes ground-truth PSNR/MAE
//! (`stride = 2`) and streams generated RGBA8 frames to the caller for PNG/MP4 export.

use std::sync::Arc;
use std::time::Instant;

use crate::vk::context::VkContext;
use crate::vk::ffi::*;

use super::capture::{CapturedFrame, FileHeader};
use super::{COLOUR, Generation, Generator, IDENTITY_CAMERA, Inputs, Mode, OwnImage, Shown, apply_switch, barrier, camera_matrices, image_barrier, switch};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackendSpec {
    pub mode: Mode,
    pub multiplier: usize,
}

impl BackendSpec {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (kind, mult) = text.split_once(':').unwrap_or((text, "2"));
        let multiplier: usize = mult.parse().map_err(|_| format!("invalid multiplier in '{text}'"))?;
        let mode = match kind.to_ascii_lowercase().as_str() {
            "xefg" => Mode::Xefg,
            "dlssg" | "dlssg-full" | "full" => Mode::Full,
            "dlssg-lite" | "lite" => Mode::Lite,
            "apex" | "apex-nr" | "anr" => Mode::Apex,
            other => return Err(format!("unknown FG backend '{other}' (expected xefg, dlssg, dlssg-lite, apex)")),
        };
        if !(2..=6).contains(&multiplier) {
            return Err(format!("multiplier must be 2..=6, got {multiplier}"));
        }
        Ok(Self { mode, multiplier })
    }

    pub fn label(&self) -> String {
        let name = match self.mode {
            Mode::Xefg => "xefg",
            Mode::Full => "dlssg",
            Mode::Lite => "dlssg-lite",
            Mode::Apex => "apex-nr",
            Mode::Fsr => "fsr-mfg",
            Mode::Off => "off",
        };
        format!("{name}_{}x", self.multiplier)
    }

    pub fn display_name(&self) -> String {
        let name = match self.mode {
            Mode::Xefg => "XeFG",
            Mode::Full => "DLSS-G Full",
            Mode::Lite => "DLSS-G Lite",
            Mode::Apex => "Apex NR",
            Mode::Fsr => "FSR MFG",
            Mode::Off => "Off",
        };
        format!("{name} {}x", self.multiplier)
    }
}

#[derive(Clone, Debug)]
pub struct BackendReport {
    pub spec: BackendSpec,
    pub init_ms: f64,
    pub frames_evaluated: usize,
    pub generated_frames: usize,
    pub gpu_ms_samples: Vec<f64>,
    pub gpu_ms_mean: f64,
    pub gpu_ms_p50: f64,
    pub gpu_ms_p95: f64,
    pub gpu_ms_p99: f64,
    pub gt_psnr_db: Option<f64>,
    pub gt_ssim: Option<f64>,
    pub gt_mae: Option<f64>,
    pub gt_samples: usize,
}

/// Event emitted for each replayed title frame (real frame + its `N-1` generated frames).
pub struct ReplayStep<'a> {
    /// Index in the replayed sequence (`0, 1, 2, ...`).
    pub step: usize,
    /// Original index in the `.pvfg` capture.
    pub capture_index: usize,
    /// Real RGBA8 frame (`width * height * 4`).
    pub real_rgba: &'a [u8],
    /// Generated intermediate RGBA8 frames (each `width * height * 4`), in display order.
    pub generated_rgba: &'a [&'a [u8]],
    /// Ground-truth intermediate RGBA8 frames paired 1:1 with `generated_rgba` when
    /// `stride == multiplier` and `step >= 1` (`cap_idx >= stride`); empty otherwise.
    pub ground_truth_rgba: &'a [&'a [u8]],
    /// Exact GPU execution time (ms) of `Generator::record` for this step.
    pub gpu_ms: f64,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Computes `(PSNR in dB, MAE in [0..255])` on RGB channels of two RGBA8 images.
pub fn image_metrics_rgba(a: &[u8], b: &[u8]) -> (f64, f64) {
    let pixels = a.len().min(b.len()) / 4;
    if pixels == 0 {
        return (0.0, 0.0);
    }
    let mut sum_abs = 0u64;
    let mut sum_sq = 0u64;
    for i in 0..pixels {
        let base = i * 4;
        for c in 0..3 {
            let d = a[base + c].abs_diff(b[base + c]) as u64;
            sum_abs += d;
            sum_sq += d * d;
        }
    }
    let count = (pixels * 3) as f64;
    let mae = sum_abs as f64 / count;
    let mse = sum_sq as f64 / count;
    let psnr = if mse <= 1e-12 { 99.0 } else { 10.0 * ((255.0 * 255.0) / mse).log10() };
    (psnr, mae)
}

/// Computes mean blockwise luminance SSIM in `[0.0, 1.0]` over 8x8 blocks of two RGBA8 images.
pub fn image_ssim_rgba(a: &[u8], b: &[u8], width: u32, height: u32) -> f64 {
    let w = width as usize;
    let h = height as usize;
    let needed = w.saturating_mul(h).saturating_mul(4);
    if w < 8 || h < 8 || a.len() < needed || b.len() < needed {
        return 0.0;
    }
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);
    let mut ssim_sum = 0.0f64;
    let mut blocks = 0u64;
    let luma = |buf: &[u8], idx: usize| -> f64 {
        0.299 * f64::from(buf[idx]) + 0.587 * f64::from(buf[idx + 1]) + 0.114 * f64::from(buf[idx + 2])
    };
    let mut by = 0;
    while by + 8 <= h {
        let mut bx = 0;
        while bx + 8 <= w {
            let mut sum_x = 0.0;
            let mut sum_y = 0.0;
            let mut sum_xx = 0.0;
            let mut sum_yy = 0.0;
            let mut sum_xy = 0.0;
            for y in by..by + 8 {
                let row = y * w;
                for x in bx..bx + 8 {
                    let idx = (row + x) * 4;
                    let lx = luma(a, idx);
                    let ly = luma(b, idx);
                    sum_x += lx;
                    sum_y += ly;
                    sum_xx += lx * lx;
                    sum_yy += ly * ly;
                    sum_xy += lx * ly;
                }
            }
            let n = 64.0;
            let mx = sum_x / n;
            let my = sum_y / n;
            let vx = (sum_xx / n - mx * mx).max(0.0);
            let vy = (sum_yy / n - my * my).max(0.0);
            let cov = sum_xy / n - mx * my;
            let num = (2.0 * mx * my + C1) * (2.0 * cov + C2);
            let den = (mx * mx + my * my + C1) * (vx + vy + C2);
            ssim_sum += (num / den).clamp(-1.0, 1.0);
            blocks += 1;
            bx += 8;
        }
        by += 8;
    }
    if blocks == 0 { 0.0 } else { ssim_sum / blocks as f64 }
}

/// Generates an amplified RGB error heatmap (RGBA8) highlighting visual differences between `a` and `b`.
pub fn diff_heatmap_rgba(a: &[u8], b: &[u8]) -> Vec<u8> {
    let pixels = a.len().min(b.len()) / 4;
    let mut out = vec![0u8; pixels * 4];
    for i in 0..pixels {
        let base = i * 4;
        let dr = a[base].abs_diff(b[base]) as f32;
        let dg = a[base + 1].abs_diff(b[base + 1]) as f32;
        let db = a[base + 2].abs_diff(b[base + 2]) as f32;
        // Amplify 6x so subtle ghosting/disocclusion artifacts stand out clearly.
        let t = (((dr + dg + db) / 3.0) * 6.0 / 255.0).clamp(0.0, 1.0);
        let (r, g, bl) = if t < 0.33 {
            let k = t / 0.33;
            (0.0, 0.0, k)
        } else if t < 0.66 {
            let k = (t - 0.33) / 0.33;
            (k, 0.0, 1.0 - k)
        } else {
            let k = (t - 0.66) / 0.34;
            (1.0, k, 0.0)
        };
        out[base] = (r * 255.0) as u8;
        out[base + 1] = (g * 255.0) as u8;
        out[base + 2] = (bl * 255.0) as u8;
        out[base + 3] = 255;
    }
    out
}

/// Replays `frames` through `spec` on `ctx`, returning exact GPU timing and optional ground-truth
/// image quality metrics (`stride == 2` compares generated intermediate frames against real odd
/// frames).
pub fn run_backend(
    ctx: &'static VkContext,
    header: &FileHeader,
    frames: &[CapturedFrame],
    spec: BackendSpec,
    stride: usize,
    mut on_step: impl FnMut(ReplayStep<'_>) -> Result<(), String>,
) -> Result<BackendReport, String> {
    let stride = stride.max(1);
    let shown = Shown::new(spec.multiplier as u32).map_err(|e| format!("{e}"))?;
    let init_start = Instant::now();
    switch(spec.mode, shown, false);
    apply_switch();
    let mut g = Generator::new(ctx, 1).ok_or_else(|| format!("{} failed to initialize (check deps/setup)", spec.display_name()))?;
    let n = spec.multiplier - 1;
    if g.frames() < n {
        let supported = g.frames() + 1;
        g.destroy();
        return Err(format!("{} requested, but this backend supports up to {supported}x in this build", spec.display_name()));
    }
    let w = header.width;
    let h = header.height;
    let rw = header.depth_size[0];
    let rh = header.depth_size[1];
    let mw = header.motion_size[0];
    let mh = header.motion_size[1];
    let transfer = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
    let colour = VK_IMAGE_ASPECT_COLOR_BIT;

    // Create dedicated replay images and staging/readback buffers.
    let inputs = Arc::new(Inputs {
        depth: OwnImage::new(ctx, [rw, rh], header.depth_format, transfer, header.depth_aspect, "replay depth")?,
        motion: OwnImage::new(ctx, [mw, mh], header.motion_format, transfer, colour, "replay motion")?,
        descriptions: [[0; 8]; 2],
    });
    let real = OwnImage::new(ctx, [w, h], header.color_format, transfer, colour, "replay real")?;
    let generated_imgs: Vec<OwnImage> = (0..n)
        .map(|_| OwnImage::new(ctx, [w, h], header.color_format, transfer, colour, "replay generated"))
        .collect::<Result<_, _>>()?;
    let targets: Vec<VkImage> = generated_imgs.iter().map(|i| i.image).collect();

    let cb = header.color_bytes();
    let db = header.depth_bytes();
    let mb = header.motion_bytes();
    let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let host_cached = host | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
    let staging = ctx.create_buffer((cb + db + mb) as u64, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, host, false).map_err(|e| e.to_string())?;
    let readback = ctx
        .create_buffer((n * cb) as u64, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host_cached, false)
        .or_else(|_| ctx.create_buffer((n * cb) as u64, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false))
        .map_err(|e| e.to_string())?;

    // Timestamp query pool for exact GPU timing of `Generator::record`.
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
        g.destroy();
        return Err(format!("vkCreateQueryPool failed: {r}"));
    }

    let first_flags = frames.first().map_or(0, |f| f.meta.values.upscaler_flags);
    let ready_res = g.ready([w, h], header.color_format, [rw, rh], first_flags, false);
    let init_ms = init_start.elapsed().as_secs_f64() * 1000.0;
    if let Err(why) = ready_res {
        unsafe { (ctx.dev.destroy_query_pool)(ctx.device, query_pool, std::ptr::null()) };
        ctx.destroy_buffer_alloc(staging);
        ctx.destroy_buffer_alloc(readback);
        g.destroy();
        return Err(format!("{} feature creation failed: {why}", spec.display_name()));
    }

    let region = |offset: usize, aspect: VkFlags, size: [u32; 2]| VkBufferImageCopy2 {
        sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        bufferOffset: offset as u64,
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: VkImageSubresourceLayers { aspectMask: aspect, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
        imageOffset: VkOffset3D::default(),
        imageExtent: VkExtent3D { width: size[0], height: size[1], depth: 1 },
    };

    let mut gpu_ms_samples = Vec::new();
    let mut gt_psnr_sum = 0.0;
    let mut gt_ssim_sum = 0.0;
    let mut gt_mae_sum = 0.0;
    let mut gt_samples = 0usize;
    let mut generated_total = 0usize;
    let mut first_record = true;
    let mut prev_prepare = None;
    let aspect_ratio = w as f32 / h.max(1) as f32;

    let indices: Vec<usize> = (0..frames.len()).step_by(stride).collect();
    let mut step_err: Option<String> = None;

    for (step, &cap_idx) in indices.iter().enumerate() {
        let frame = &frames[cap_idx];
        // SAFETY: staging buffer is host-visible and idle between submissions.
        let dst = unsafe { std::slice::from_raw_parts_mut(staging.mapped, cb + db + mb) };
        dst[..cb].copy_from_slice(&frame.color);
        dst[cb..cb + db].copy_from_slice(&frame.depth);
        dst[cb + db..cb + db + mb].copy_from_slice(&frame.motion);

        let mut values = frame.meta.values;
        if stride > 1 {
            // Captured motion vectors span 1 title frame; when skipping `stride` frames between inputs
            // (e.g. `stride == 2` for ground-truth 2x evaluation), scale motion to match the wider step.
            values.motion_scale[0] *= stride as f32;
            values.motion_scale[1] *= stride as f32;
        }
        let reset = step == 0;
        let camera = if spec.mode == Mode::Xefg {
            IDENTITY_CAMERA
        } else {
            camera_matrices(&values, prev_prepare.as_ref(), aspect_ratio)
        };
        prev_prepare = Some(values);

        let generation = Generation {
            ready: (0, 0),
            title_frame: frame.meta.title_frame,
            inputs: Arc::clone(&inputs),
            values,
            camera,
            reset,
        };
        let real_from = if first_record { VK_IMAGE_LAYOUT_UNDEFINED } else { VK_IMAGE_LAYOUT_PRESENT_SRC_KHR };
        first_record = false;

        let mut made = 0usize;
        let submit = ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            let mut layouts: Vec<_> = [inputs.depth.to_general(), inputs.motion.to_general()].into_iter().flatten().collect();
            layouts.push(image_barrier(real.image, COLOUR, real_from, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL));
            barrier(ctx, cmd, &layouts);
            for (image, layout, r) in [
                (real.image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, region(0, colour, [w, h])),
                (inputs.depth.image, VK_IMAGE_LAYOUT_GENERAL, region(cb, header.depth_aspect, [rw, rh])),
                (inputs.motion.image, VK_IMAGE_LAYOUT_GENERAL, region(cb + db, colour, [mw, mh])),
            ] {
                let info = VkCopyBufferToImageInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                    pNext: std::ptr::null(),
                    srcBuffer: staging.buffer,
                    dstImage: image,
                    dstImageLayout: layout,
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
                    image_barrier(real.image, COLOUR, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR),
                    image_barrier(inputs.depth.image, inputs.depth.range(), VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_GENERAL),
                    image_barrier(inputs.motion.image, inputs.motion.range(), VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_GENERAL),
                ],
            );

            // Timestamp bracket strictly around `g.record(...)`.
            unsafe {
                (ctx.dev.cmd_reset_query_pool)(cmd, query_pool, 0, 2);
                (ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT, query_pool, 0);
            }
            let record_targets = if g.warming_up(&generation) { &[][..] } else { &targets[..n] };
            made = g.record(cmd, 0, generation, real.image, record_targets, None);
            unsafe {
                (ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT, query_pool, 1);
            }

            for (k, &image) in targets[..made].iter().enumerate() {
                barrier(ctx, cmd, &[image_barrier(image, COLOUR, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL)]);
                let r = region(k * cb, colour, [w, h]);
                let info = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    pNext: std::ptr::null(),
                    srcImage: image,
                    srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    dstBuffer: readback.buffer,
                    regionCount: 1,
                    pRegions: &r,
                };
                unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &info) };
            }
            barrier(ctx, cmd, &[]);
            Ok(())
        });
        if let Err(why) = submit {
            step_err = Some(format!("{} step {step} submission failed: {why}", spec.display_name()));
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
        // Skip first 2 warmup/reset frames from steady-state GPU timing stats.
        if step >= 2 && made > 0 {
            gpu_ms_samples.push(gpu_ms);
        }
        generated_total += made;

        // SAFETY: submission finished; readback holds `made` RGBA8 frames.
        let all = unsafe { std::slice::from_raw_parts(readback.mapped, n * cb) };
        let gen_slices: Vec<&[u8]> = (0..made).map(|k| &all[k * cb..(k + 1) * cb]).collect();

        // Ground-truth comparison when `stride == spec.multiplier`:
        // Feeding frames `0, S, 2S, ...` means step `s >= 1` interpolates between `S*(s-1)` and `S*s`,
        // whose real ground-truth intermediates are captured frames `cap_idx - stride + 1 + k`.
        let mut gt_slices: Vec<&[u8]> = Vec::new();
        if stride == spec.multiplier && step >= 1 && cap_idx >= stride {
            for (k, gen_img) in gen_slices.iter().enumerate() {
                let gt_idx = cap_idx - stride + 1 + k;
                if let Some(gt_frame) = frames.get(gt_idx) {
                    let (psnr, mae) = image_metrics_rgba(gen_img, &gt_frame.color);
                    let ssim = image_ssim_rgba(gen_img, &gt_frame.color, w, h);
                    gt_psnr_sum += psnr;
                    gt_ssim_sum += ssim;
                    gt_mae_sum += mae;
                    gt_samples += 1;
                    gt_slices.push(gt_frame.color.as_slice());
                }
            }
        }

        if let Err(why) = on_step(ReplayStep {
            step,
            capture_index: cap_idx,
            real_rgba: &frame.color,
            generated_rgba: &gen_slices,
            ground_truth_rgba: &gt_slices,
            gpu_ms,
        }) {
            step_err = Some(why);
            break;
        }
    }

    unsafe { (ctx.dev.destroy_query_pool)(ctx.device, query_pool, std::ptr::null()) };
    ctx.destroy_buffer_alloc(staging);
    ctx.destroy_buffer_alloc(readback);
    g.destroy();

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

    Ok(BackendReport {
        spec,
        init_ms,
        frames_evaluated: indices.len(),
        generated_frames: generated_total,
        gpu_ms_samples,
        gpu_ms_mean: mean,
        gpu_ms_p50: percentile(&sorted, 0.50),
        gpu_ms_p95: percentile(&sorted, 0.95),
        gpu_ms_p99: percentile(&sorted, 0.99),
        gt_psnr_db: (gt_samples > 0).then(|| gt_psnr_sum / gt_samples as f64),
        gt_ssim: (gt_samples > 0).then(|| gt_ssim_sum / gt_samples as f64),
        gt_mae: (gt_samples > 0).then(|| gt_mae_sum / gt_samples as f64),
        gt_samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssim_and_heatmap_distinguish_identical_from_divergent_frames() {
        let (w, h) = (16u32, 16u32);
        let mut a = vec![0u8; (w * h * 4) as usize];
        let mut b = vec![0u8; (w * h * 4) as usize];
        for i in 0..(w * h) as usize {
            let v = ((i * 17) % 256) as u8;
            a[i * 4..i * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            b[i * 4..i * 4 + 4].copy_from_slice(&[255 - v, 255 - v, 255 - v, 255]);
        }
        assert!((image_ssim_rgba(&a, &a, w, h) - 1.0).abs() < 1e-9);
        assert!(image_ssim_rgba(&a, &b, w, h) < 0.0);

        let same_hm = diff_heatmap_rgba(&a, &a);
        assert!(same_hm.chunks_exact(4).all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0 && px[3] == 255));
        let diff_hm = diff_heatmap_rgba(&a, &b);
        assert!(diff_hm.chunks_exact(4).any(|px| px[0] == 255 && px[1] > 0));
    }
}
