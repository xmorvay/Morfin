use std::sync::{Arc, Mutex};

use pengvin_core::{achievements, exit_sign};

use crate::hud::encode;
use crate::hud::font::{self, Atlas, Font};
use crate::hud::paint::{Align, Canvas, Colour};
use crate::hud::theme::{ACCENT, LINE, MUTED, PAGE, RAISED, TEXT, WELL};
use crate::vk::compose::{PerfHud, Plane, Space};
use crate::vk::context::{VkBufferAlloc, VkContext};
use crate::vk::ffi::*;
use crate::vk::image::{NativeImage, NativeImageDesc};

const CONTROL: Colour = Colour(0x22, 0x1f, 0x23, 255);
const ACCENT_SOFT: Colour = Colour(0xff, 0x6f, 0x8a, 255);
const ICON_RED: Colour = Colour(0xd1, 0x14, 0x30, 255);
const ICON_RED_CHIP_BG: Colour = Colour(0x36, 0x14, 0x1b, 255);
const ICON_RED_CHIP_TEXT: Colour = Colour(0xf4, 0x5c, 0x72, 255);
const PANEL_BG_ALPHA: u8 = 240;

struct Uploaded<K> {
    key: K,
    image: Arc<NativeImage>,
    placement: [f32; 4],
}

impl<K> Uploaded<K> {
    fn hud(&self) -> PerfHud<'_> {
        PerfHud {
            plane: Plane {
                image: &self.image,
                space: Space::Srgb,
                source: None,
                placement: Some(self.placement),
                key: None,
            },
            query: None,
        }
    }
}

type ToastKey = (String, u8, u8, u8, (u32, u32));

pub(crate) struct Overlay {
    exit: Option<Uploaded<(u32, (u32, u32))>>,
    toast: Option<Uploaded<ToastKey>>,
    exit_staging: Vec<Option<VkBufferAlloc>>,
    toast_staging: Vec<Option<VkBufferAlloc>>,
    retired: Vec<Vec<Arc<NativeImage>>>,
}

impl Overlay {
    pub(crate) fn new(frames_in_flight: usize) -> Self {
        Self {
            exit: None,
            toast: None,
            exit_staging: (0..frames_in_flight).map(|_| None).collect(),
            toast_staging: (0..frames_in_flight).map(|_| None).collect(),
            retired: (0..frames_in_flight).map(|_| Vec::new()).collect(),
        }
    }

    pub(crate) fn prepare(
        &mut self,
        ctx: &'static VkContext,
        cmd: VkCommandBuffer,
        slot: usize,
        extent: VkExtent2D,
    ) {
        if let Some(bucket) = self.retired.get_mut(slot) {
            bucket.clear();
        }
        let output = (extent.width, extent.height);

        match exit_sign::shown() {
            Some(held) => {
                let step = (held.clamp(0.0, 1.0) * 120.0).round() as u32;
                let key = (step, output);
                if self.exit.as_ref().is_none_or(|cur| cur.key != key)
                    && let Some(surface) = paint_exit_surface(held, extent)
                {
                    let old_image = self.exit.as_ref().map(|cur| Arc::clone(&cur.image));
                    if let Some((image, retired)) = upload_surface(
                        ctx,
                        cmd,
                        &mut self.exit_staging[slot],
                        old_image,
                        &surface,
                    ) {
                        if let Some(old) = retired
                            && let Some(bucket) = self.retired.get_mut(slot)
                        {
                            bucket.push(old);
                        }
                        self.exit = Some(Uploaded {
                            key,
                            image,
                            placement: surface.placement(extent),
                        });
                    }
                }
            }
            None => {
                if let Some(old) = self.exit.take()
                    && let Some(bucket) = self.retired.get_mut(slot)
                {
                    bucket.push(old.image);
                }
            }
        }

        match achievements::shown_toast() {
            Some(toast) => {
                let a_step = (toast.alpha.clamp(0.0, 1.0) * 60.0).round() as u8;
                let s_step = (toast.slide.clamp(0.0, 1.0) * 60.0).round() as u8;
                let p_step = (toast.progress.clamp(0.0, 1.0) * 120.0).round() as u8;
                let key = (toast.id.clone(), a_step, s_step, p_step, output);
                if self.toast.as_ref().is_none_or(|cur| cur.key != key)
                    && let Some(surface) = paint_achievement_toast(&toast, extent)
                {
                    let old_image = self.toast.as_ref().map(|cur| Arc::clone(&cur.image));
                    if let Some((image, retired)) = upload_surface(
                        ctx,
                        cmd,
                        &mut self.toast_staging[slot],
                        old_image,
                        &surface,
                    ) {
                        if let Some(old) = retired
                            && let Some(bucket) = self.retired.get_mut(slot)
                        {
                            bucket.push(old);
                        }
                        self.toast = Some(Uploaded {
                            key,
                            image,
                            placement: surface.placement(extent),
                        });
                    }
                }
            }
            None => {
                if let Some(old) = self.toast.take()
                    && let Some(bucket) = self.retired.get_mut(slot)
                {
                    bucket.push(old.image);
                }
            }
        }
    }

    pub(crate) fn planes(&self) -> [Option<PerfHud<'_>>; 2] {
        [
            self.exit.as_ref().map(Uploaded::hud),
            self.toast.as_ref().map(Uploaded::hud),
        ]
    }

    pub(crate) fn invalidate_upload(&mut self, slot: usize) {
        if let Some(old) = self.exit.take()
            && let Some(bucket) = self.retired.get_mut(slot)
        {
            bucket.push(old.image);
        }
        if let Some(old) = self.toast.take()
            && let Some(bucket) = self.retired.get_mut(slot)
        {
            bucket.push(old.image);
        }
    }

    pub(crate) fn destroy(&mut self, ctx: &VkContext) {
        self.exit = None;
        self.toast = None;
        for bucket in &mut self.retired {
            bucket.clear();
        }
        for held in self.exit_staging.iter_mut().chain(self.toast_staging.iter_mut()) {
            if let Some(buffer) = held.take() {
                ctx.destroy_buffer_alloc(buffer);
            }
        }
    }
}

fn upload_surface(
    ctx: &'static VkContext,
    cmd: VkCommandBuffer,
    staging: &mut Option<VkBufferAlloc>,
    existing: Option<Arc<NativeImage>>,
    surface: &Surface,
) -> Option<(Arc<NativeImage>, Option<Arc<NativeImage>>)> {
    let pixels = encode::plane_pixels(&surface.canvas, 255, PANEL_BG_ALPHA, Some(&surface.alpha));
    let bytes = pixels.len() as u64 * 4;
    if staging.as_ref().is_none_or(|b| b.size < bytes) {
        if let Some(small) = staging.take() {
            ctx.destroy_buffer_alloc(small);
        }
        let made = ctx
            .create_buffer(
                bytes,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                false,
            )
            .inspect_err(|e| tracing::warn!("exit overlay: no staging buffer: {e}"))
            .ok()?;
        *staging = Some(made);
    }
    let buffer = staging.as_ref().filter(|b| !b.mapped.is_null())?;
    // SAFETY: the slot's fence completed before `prepare`, and `buffer` holds `bytes`.
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr().cast::<u8>(), buffer.mapped, pixels.len() * 4);
    }
    let (width, height) = (surface.canvas.width as u32, surface.canvas.height as u32);
    let mut retired = None;
    let (image, previous) = match existing {
        Some(img) if (img.desc.width, img.desc.height) == (width, height) => {
            (img, VK_IMAGE_LAYOUT_GENERAL)
        }
        other => {
            retired = other;
            let made = NativeImage::create(ctx, NativeImageDesc::tex2d(28, width, height, 1))
                .inspect_err(|e| tracing::warn!("exit overlay: image unavailable: {e}"))
                .ok()?;
            (Arc::new(made), VK_IMAGE_LAYOUT_UNDEFINED)
        }
    };
    let to_transfer = |old, new, src_stage, src_access, dst_stage, dst_access| {
        crate::vk::retile::cmd_transition_image(
            ctx,
            cmd,
            image.image,
            VK_IMAGE_ASPECT_COLOR_BIT,
            old,
            new,
            src_stage,
            src_access,
            dst_stage,
            dst_access,
        );
    };
    to_transfer(
        previous,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
        VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
        VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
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
            width,
            height,
            depth: 1,
        },
    };
    let copy = VkCopyBufferToImageInfo2 {
        sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcBuffer: buffer.buffer,
        dstImage: image.image,
        dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        regionCount: 1,
        pRegions: &region,
    };
    // SAFETY: `buffer` and `image` are valid and `cmd` is recording outside a render pass.
    unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy) };
    to_transfer(
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_IMAGE_LAYOUT_GENERAL,
        VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
        VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
    );
    Some((image, retired))
}

pub(crate) struct Surface {
    pub(crate) canvas: Canvas,
    pub(crate) alpha: Vec<u8>,
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) rect: Option<[f32; 4]>,
}

impl Surface {
    fn placement(&self, extent: VkExtent2D) -> [f32; 4] {
        if let Some(rect) = self.rect {
            return rect;
        }
        let w = extent.width.max(1) as f32;
        let h = extent.height.max(1) as f32;
        [
            self.x as f32 / w,
            self.y as f32 / h,
            (self.x + self.canvas.width as i32) as f32 / w,
            (self.y + self.canvas.height as i32) as f32 / h,
        ]
    }
}

pub(crate) fn paint_exit_surface(held: f32, extent: VkExtent2D) -> Option<Surface> {
    if extent.width < 200 || extent.height < 120 {
        return None;
    }
    let atlas = font::atlas_for_rows(extent.height);
    let scale = atlas.scale_milli as f32 / 1000.0;
    let px = |units: f32| -> i32 { (units * scale).round() as i32 };
    let held = held.clamp(0.0, 1.0);

    let shadow = px(8.0).max(4);
    let radius = px(10.0).max(4);
    let accent_h = px(3.0).max(2);
    let hair = px(1.0).max(1);
    let pad = px(16.0);
    let card_w = px(280.0).min((extent.width as i32 - 2 * shadow - px(16.0)).max(px(160.0)));
    let card_h = px(62.0);
    let total_w = card_w + 2 * shadow;
    let total_h = card_h + 2 * shadow;

    let (mut canvas, mut alpha) = draw_card_base(
        total_w as usize,
        total_h as usize,
        shadow,
        card_w,
        card_h,
        radius as f32,
        accent_h,
        atlas,
    );

    let ix = shadow + pad;
    let right = shadow + card_w - pad;
    let label = if held >= 1.0 { "Exiting..." } else { "Hold to exit" };
    let countdown = if held >= 1.0 {
        "0 s".to_string()
    } else {
        format!("{} s", exit_sign::seconds_left(held))
    };
    let text_y = shadow + accent_h + px(24.0);
    canvas.text(ix, text_y, Font::Value, label, TEXT, Align::Left, 0);
    canvas.text(right, text_y, Font::Value, &countdown, ACCENT_SOFT, Align::Right, 0);

    let bar_w = card_w - 2 * pad;
    let bar_h = px(6.0).max(3);
    let bar_y = shadow + card_h - px(18.0);
    fill_rounded_rect(&mut canvas, &mut alpha, [ix, bar_y, bar_w, bar_h], bar_h as f32 / 2.0, WELL);
    stroke_rounded_rect(&mut canvas, &mut alpha, [ix, bar_y, bar_w, bar_h], bar_h as f32 / 2.0, hair as f32, LINE);
    let fill_w = ((bar_w as f32 * held).round() as i32).clamp(0, bar_w);
    if fill_w > 0 {
        fill_rounded_rect(&mut canvas, &mut alpha, [ix, bar_y, fill_w, bar_h], bar_h as f32 / 2.0, ACCENT);
    }

    let x = ((extent.width as i32 - total_w) / 2).max(0);
    let y = (extent.height as i32 / 20).clamp(0, (extent.height as i32 - total_h).max(0));
    Some(Surface { canvas, alpha, x, y, rect: None })
}

pub(crate) fn paint_achievement_toast(
    toast: &achievements::ToastView,
    extent: VkExtent2D,
) -> Option<Surface> {
    if extent.width < 320 || extent.height < 180 || toast.alpha <= 0.01 {
        return None;
    }
    let target_card_h = (extent.height as f32 / 11.0).max(1.0);
    let disp_card_w = (target_card_h * (432.0 / 74.0)).min((extent.width as f32 * 0.90).max(1.0));
    let disp_card_h = disp_card_w * (74.0 / 432.0);
    let atlases = font::atlases();
    let atlas = atlases
        .iter()
        .find(|a| 74.0 * (a.scale_milli as f32 / 1000.0) >= disp_card_h)
        .unwrap_or_else(|| atlases.last().expect("atlases non-empty"));
    let scale = atlas.scale_milli as f32 / 1000.0;
    let px = |units: f32| -> i32 { (units * scale).round() as i32 };

    let shadow = px(10.0).max(4);
    let card_w = px(432.0);
    let card_h = px(74.0);
    let radius = card_h as f32 * 0.5;
    let bar_h = px(3.0).max(2);
    let total_w = card_w + 2 * shadow;
    let total_h = card_h + 2 * shadow;

    let (mut canvas, mut alpha) = draw_achievement_pill_base(
        total_w as usize,
        total_h as usize,
        shadow,
        card_w,
        card_h,
        radius,
        bar_h,
        toast.progress.clamp(0.0, 1.0),
        atlas,
    );

    let cx = shadow;
    let cy = shadow;
    let right = cx + card_w;
    let mid_y = cy + card_h / 2;

    // Left badge: dark circle with PengVIn icon red ring and circular-cropped icon (or trophy fallback)
    let badge_d = px(48.0);
    let badge_r = badge_d as f32 * 0.5;
    let badge_cx = (cx + px(14.0)) as f32 + badge_r;
    let badge_cy = mid_y as f32;
    let ring_t = (1.8 * scale).max(1.5);
    fill_circle(&mut canvas, &mut alpha, badge_cx, badge_cy, badge_r, RAISED);
    if !toast
        .icon
        .as_deref()
        .is_some_and(|path| draw_badge_icon(&mut canvas, &mut alpha, badge_cx, badge_cy, badge_r - ring_t * 0.4, path))
    {
        draw_trophy_icon(&mut canvas, &mut alpha, badge_cx, badge_cy, badge_d as f32 * 0.45, scale, ICON_RED);
    }
    if toast.gamerscore == 0 {
        // Platinum highlight: soft pulsing red radial glow all around the circular badge.
        let pulse = 0.5 + 0.5 * ((1.0 - toast.progress) * std::f32::consts::TAU).sin();
        for (step, base_alpha) in [(1.0f32, 92.0f32), (2.2, 46.0), (3.5, 22.0)] {
            let glow_a = (base_alpha * (0.55 + 0.45 * pulse)).round().clamp(0.0, 255.0) as u8;
            stroke_circle(
                &mut canvas,
                &mut alpha,
                badge_cx,
                badge_cy,
                badge_r + ring_t * step,
                ring_t * 1.4,
                ICON_RED.alpha(glow_a),
            );
        }
    }
    stroke_circle(&mut canvas, &mut alpha, badge_cx, badge_cy, badge_r, ring_t, ICON_RED);

    // Right gamerscore / Platinum chip
    let chip_label = if toast.gamerscore == 0 {
        "Platinum".to_string()
    } else {
        format!("+{} G", toast.gamerscore)
    };
    let chip_h = px(26.0).max(px(20.0));
    let chip_pad_x = px(11.0);
    let chip_tw = canvas.text_width(Font::Label, &chip_label, 0);
    let chip_w = (chip_tw + 2 * chip_pad_x).max(chip_h);
    let chip_right = right - px(16.0);
    let chip_left = chip_right - chip_w;
    let chip_top = mid_y - chip_h / 2;
    fill_rounded_rect(
        &mut canvas,
        &mut alpha,
        [chip_left, chip_top, chip_w, chip_h],
        chip_h as f32 * 0.5,
        ICON_RED_CHIP_BG,
    );
    stroke_rounded_rect(
        &mut canvas,
        &mut alpha,
        [chip_left, chip_top, chip_w, chip_h],
        chip_h as f32 * 0.5,
        (1.0 * scale).max(1.0),
        ICON_RED.alpha(96),
    );
    canvas.text(
        chip_left + chip_w / 2,
        mid_y + px(4.0),
        Font::Label,
        &chip_label,
        ICON_RED_CHIP_TEXT,
        Align::Center,
        0,
    );

    // Middle text stack: centered on the pill itself, with `...` truncation bounded by badge and chip
    let badge_right = (badge_cx + badge_r).ceil() as i32;
    let pill_center_x = cx + card_w / 2;
    let left_room = (pill_center_x - (badge_right + px(10.0))).max(px(40.0));
    let right_room = ((chip_left - px(10.0)) - pill_center_x).max(px(40.0));
    let text_room = left_room.min(right_room) * 2;

    const NAME_SIZE_MULT: f64 = 1.25;
    let name_line = canvas.fit_scaled_text(Font::Value, &toast.name, NAME_SIZE_MULT, text_room);
    let desc_line = canvas.fit_text(Font::Label, &toast.description, text_room);

    let big_atlas = font::atlases().last().expect("atlases non-empty");
    let big_scale =
        (f64::from(atlas.scale_milli) * NAME_SIZE_MULT / f64::from(big_atlas.scale_milli)) as f32;
    let name_cap = (-f32::from(big_atlas.glyph(Font::Value, 'H').top)) * big_scale;
    let desc_cap = -f32::from(atlas.glyph(Font::Label, 'H').top);
    let stack_mid_y = (cy + (card_h - bar_h) / 2) as f32;

    if desc_line.is_empty() {
        let name_y = (stack_mid_y + name_cap * 0.5).round() as i32;
        canvas.scaled_text(
            pill_center_x,
            name_y,
            Font::Value,
            NAME_SIZE_MULT,
            &name_line,
            TEXT,
            Align::Center,
        );
    } else {
        let line_gap = 8.0 * scale;
        let block_h = name_cap + line_gap + desc_cap;
        let name_y = (stack_mid_y - block_h * 0.5 + name_cap).round() as i32;
        let desc_y = (stack_mid_y + block_h * 0.5).round() as i32;
        canvas.scaled_text(
            pill_center_x,
            name_y,
            Font::Value,
            NAME_SIZE_MULT,
            &name_line,
            TEXT,
            Align::Center,
        );
        canvas.text(
            pill_center_x,
            desc_y,
            Font::Label,
            &desc_line,
            MUTED,
            Align::Center,
            0,
        );
    }

    // Apply overall toast fade alpha
    let fade = toast.alpha.clamp(0.0, 1.0);
    if fade < 0.999 {
        for a in &mut alpha {
            *a = ((*a as f32) * fade).round() as u8;
        }
    }

    let disp_ratio = disp_card_h / card_h as f32;
    let disp_total_w = total_w as f32 * disp_ratio;
    let disp_total_h = total_h as f32 * disp_ratio;
    let ext_w = extent.width as f32;
    let ext_h = extent.height as f32;
    let disp_x = ((ext_w - disp_total_w) * 0.5).max(0.0);
    let disp_margin = 28.0 * scale * disp_ratio;
    let disp_slide = toast.slide.clamp(0.0, 1.0) * (36.0 * scale * disp_ratio);
    let disp_y = (ext_h - disp_total_h - disp_margin + disp_slide).clamp(0.0, (ext_h - disp_total_h).max(0.0));
    let rect = Some([
        disp_x / ext_w,
        disp_y / ext_h,
        (disp_x + disp_total_w) / ext_w,
        (disp_y + disp_total_h) / ext_h,
    ]);
    Some(Surface {
        canvas,
        alpha,
        x: disp_x.round() as i32,
        y: disp_y.round() as i32,
        rect,
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_achievement_pill_base(
    total_w: usize,
    total_h: usize,
    shadow: i32,
    card_w: i32,
    card_h: i32,
    radius: f32,
    bar_h: i32,
    progress: f32,
    atlas: &'static Atlas,
) -> (Canvas, Vec<u8>) {
    let mut canvas = Canvas::panel(total_w, total_h, CONTROL, atlas);
    let mut alpha = vec![0u8; total_w * total_h];
    let left = shadow as f32;
    let top = shadow as f32;
    let right = (shadow + card_w) as f32;
    let bottom = (shadow + card_h) as f32;
    let cx = (left + right) * 0.5;
    let cy = (top + bottom) * 0.5;
    let hx = card_w as f32 * 0.5 - radius;
    let hy = card_h as f32 * 0.5 - radius;
    let shadow_span = shadow as f32;
    let bar_top = bottom - bar_h as f32;
    let half_fill = (card_w as f32 * 0.5) * progress.clamp(0.0, 1.0);

    let mix_rgb = |a: Colour, b: Colour, t: f32| {
        [
            ((a.0 as f32) * (1.0 - t) + (b.0 as f32) * t).round() as u8,
            ((a.1 as f32) * (1.0 - t) + (b.1 as f32) * t).round() as u8,
            ((a.2 as f32) * (1.0 - t) + (b.2 as f32) * t).round() as u8,
        ]
    };

    for row in 0..total_h {
        let py = row as f32 + 0.5;
        let dy = (py - cy).abs() - hy;
        for col in 0..total_w {
            let px = col as f32 + 0.5;
            let dx = (px - cx).abs() - hx;
            let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
            let at = row * total_w + col;

            if d >= 0.5 {
                let s = if d < shadow_span {
                    let norm = d / shadow_span;
                    ((1.0 - norm).powi(2) * 110.0).round() as u8
                } else {
                    0
                };
                canvas.pixels[at] = [0, 0, 0];
                alpha[at] = s;
                if let Some(surface) = &mut canvas.surface {
                    surface[at] = 0;
                }
                continue;
            }

            let card_cov = (0.5 - d).clamp(0.0, 1.0);
            let border_cov = if d > -1.2 {
                (1.0 - ((d + 0.35).abs() / 0.85)).clamp(0.0, 1.0)
            } else {
                0.0
            };

            // Base pill fill + faint 1px top highlight inside the upper edge
            let mut rgb = [CONTROL.0, CONTROL.1, CONTROL.2];
            if py < cy && d > -2.2 && d <= -0.8 {
                let hi = (((cy - py) / (card_h as f32 * 0.5)).clamp(0.0, 1.0)) * 0.10;
                let base_c = Colour(rgb[0], rgb[1], rgb[2], 255);
                rgb = mix_rgb(base_c, TEXT, hi);
            }

            // Bottom progress bar clipped cleanly to the rounded pill interior
            if py >= bar_top && d <= -0.8 {
                let bar_cov = (py - bar_top + 0.5).clamp(0.0, 1.0);
                let base_c = Colour(rgb[0], rgb[1], rgb[2], 255);
                let track = mix_rgb(base_c, TEXT, 0.14 * bar_cov);
                let in_fill = ((px - cx).abs() <= half_fill) && half_fill > 0.5;
                if in_fill {
                    let fill_edge = (half_fill - (px - cx).abs() + 0.5).clamp(0.0, 1.0);
                    let t_c = Colour(track[0], track[1], track[2], 255);
                    rgb = mix_rgb(t_c, ICON_RED, bar_cov * fill_edge);
                } else {
                    rgb = track;
                }
            }

            let fg = if border_cov > 0.0 {
                let interior = Colour(rgb[0], rgb[1], rgb[2], 255);
                mix_rgb(interior, LINE, border_cov)
            } else {
                rgb
            };

            let fg_a = (card_cov * 255.0).round() as u8;
            let shadow_a = if d > -0.5 {
                let norm = (d + 0.5).max(0.0) / shadow_span;
                ((1.0 - norm).powi(2) * 110.0).round() as u8
            } else {
                0
            };
            let out_a = fg_a as u16 + shadow_a as u16 * (255 - fg_a as u16) / 255;
            canvas.pixels[at] = fg.map(|ch| {
                (u16::from(ch) * u16::from(fg_a))
                    .checked_div(out_a)
                    .unwrap_or(0) as u8
            });
            alpha[at] = out_a.min(255) as u8;
            if let Some(surface) = &mut canvas.surface {
                surface[at] = if d <= -1.2 && py < bar_top { 255 } else { 0 };
            }
        }
    }
    (canvas, alpha)
}

#[allow(clippy::too_many_arguments)]
fn draw_card_base(
    total_w: usize,
    total_h: usize,
    shadow: i32,
    card_w: i32,
    card_h: i32,
    radius: f32,
    accent_h: i32,
    atlas: &'static Atlas,
) -> (Canvas, Vec<u8>) {
    let mut canvas = Canvas::panel(total_w, total_h, PAGE, atlas);
    let mut alpha = vec![0u8; total_w * total_h];
    let left = shadow as f32;
    let top = shadow as f32;
    let right = (shadow + card_w) as f32;
    let bottom = (shadow + card_h) as f32;
    let cx = (left + right) * 0.5;
    let cy = (top + bottom) * 0.5;
    let hx = card_w as f32 * 0.5 - radius;
    let hy = card_h as f32 * 0.5 - radius;
    let shadow_span = shadow as f32;
    let accent_bottom = top + accent_h as f32;

    for row in 0..total_h {
        let py = row as f32 + 0.5;
        let dy = (py - cy).abs() - hy;
        for col in 0..total_w {
            let px = col as f32 + 0.5;
            let dx = (px - cx).abs() - hx;
            let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
            let at = row * total_w + col;

            if d >= 0.5 {
                let s = if d < shadow_span {
                    let norm = d / shadow_span;
                    ((1.0 - norm).powi(2) * 96.0).round() as u8
                } else {
                    0
                };
                canvas.pixels[at] = [0, 0, 0];
                alpha[at] = s;
                if let Some(surface) = &mut canvas.surface {
                    surface[at] = 0;
                }
                continue;
            }

            let card_cov = (0.5 - d).clamp(0.0, 1.0);
            let border_cov = if d > -1.2 {
                (1.0 - ((d + 0.35).abs() / 0.85)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let in_accent = (accent_bottom - py).clamp(0.0, 1.0);
            let mix_rgb = |a: Colour, b: Colour, t: f32| {
                [
                    ((a.0 as f32) * (1.0 - t) + (b.0 as f32) * t).round() as u8,
                    ((a.1 as f32) * (1.0 - t) + (b.1 as f32) * t).round() as u8,
                    ((a.2 as f32) * (1.0 - t) + (b.2 as f32) * t).round() as u8,
                ]
            };

            let fg = if in_accent > 0.0 {
                let border_or_page = mix_rgb(PAGE, LINE, border_cov);
                let border_c = Colour(border_or_page[0], border_or_page[1], border_or_page[2], 255);
                mix_rgb(border_c, ACCENT, in_accent)
            } else if border_cov > 0.0 {
                mix_rgb(PAGE, LINE, border_cov)
            } else {
                [PAGE.0, PAGE.1, PAGE.2]
            };

            let fg_a = (card_cov * 255.0).round() as u8;
            let shadow_a = if d > -0.5 {
                let norm = (d + 0.5).max(0.0) / shadow_span;
                ((1.0 - norm).powi(2) * 96.0).round() as u8
            } else {
                0
            };
            let out_a = fg_a as u16 + shadow_a as u16 * (255 - fg_a as u16) / 255;
            canvas.pixels[at] = fg.map(|ch| {
                (u16::from(ch) * u16::from(fg_a))
                    .checked_div(out_a)
                    .unwrap_or(0) as u8
            });
            alpha[at] = out_a.min(255) as u8;
            if let Some(surface) = &mut canvas.surface {
                // Only pure interior PAGE pixels are background-modulated; borders and accent stay solid.
                surface[at] = if d <= -1.2 && in_accent == 0.0 { 255 } else { 0 };
            }
        }
    }
    (canvas, alpha)
}

fn paint_over(canvas: &mut Canvas, alpha: &mut [u8], x: i32, y: i32, c: Colour, cov: f32) {
    if x < 0 || y < 0 || x >= canvas.width as i32 || y >= canvas.height as i32 {
        return;
    }
    let coverage = (cov.clamp(0.0, 1.0) * 255.0).round() as u32;
    if coverage == 0 {
        return;
    }
    let at = y as usize * canvas.width + x as usize;
    canvas.blend(at, c, coverage);
    let src_a = (u32::from(c.3) * coverage / 255).min(255);
    alpha[at] = (src_a + u32::from(alpha[at]) * (255 - src_a) / 255).min(255) as u8;
}

fn fill_rounded_rect(
    canvas: &mut Canvas,
    alpha: &mut [u8],
    [x, y, w, h]: [i32; 4],
    radius: f32,
    c: Colour,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let r = radius.min(w as f32 * 0.5).min(h as f32 * 0.5).max(0.0);
    let cx = x as f32 + w as f32 * 0.5;
    let cy = y as f32 + h as f32 * 0.5;
    let hx = w as f32 * 0.5 - r;
    let hy = h as f32 * 0.5 - r;
    for row in (y - 1).max(0)..(y + h + 1).min(canvas.height as i32) {
        let py = row as f32 + 0.5;
        let dy = (py - cy).abs() - hy;
        for col in (x - 1).max(0)..(x + w + 1).min(canvas.width as i32) {
            let px = col as f32 + 0.5;
            let dx = (px - cx).abs() - hx;
            let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                paint_over(canvas, alpha, col, row, c, cov);
            }
        }
    }
}

fn stroke_rounded_rect(
    canvas: &mut Canvas,
    alpha: &mut [u8],
    [x, y, w, h]: [i32; 4],
    radius: f32,
    thickness: f32,
    c: Colour,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let r = radius.min(w as f32 * 0.5).min(h as f32 * 0.5).max(0.0);
    let cx = x as f32 + w as f32 * 0.5;
    let cy = y as f32 + h as f32 * 0.5;
    let hx = w as f32 * 0.5 - r;
    let hy = h as f32 * 0.5 - r;
    let half = thickness * 0.5;
    for row in (y - 1).max(0)..(y + h + 1).min(canvas.height as i32) {
        let py = row as f32 + 0.5;
        let dy = (py - cy).abs() - hy;
        for col in (x - 1).max(0)..(x + w + 1).min(canvas.width as i32) {
            let px = col as f32 + 0.5;
            let dx = (px - cx).abs() - hx;
            let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
            let cov = (half + 0.5 - (d + half).abs()).clamp(0.0, 1.0);
            if cov > 0.0 {
                paint_over(canvas, alpha, col, row, c, cov);
            }
        }
    }
}

fn fill_circle(canvas: &mut Canvas, alpha: &mut [u8], cx: f32, cy: f32, r: f32, c: Colour) {
    let x0 = (cx - r - 1.0).floor() as i32;
    let x1 = (cx + r + 1.0).ceil() as i32;
    let y0 = (cy - r - 1.0).floor() as i32;
    let y1 = (cy + r + 1.0).ceil() as i32;
    for row in y0..=y1 {
        let py = row as f32 + 0.5;
        for col in x0..=x1 {
            let px = col as f32 + 0.5;
            let cov = (r + 0.5 - (px - cx).hypot(py - cy)).clamp(0.0, 1.0);
            if cov > 0.0 {
                paint_over(canvas, alpha, col, row, c, cov);
            }
        }
    }
}

fn stroke_circle(canvas: &mut Canvas, alpha: &mut [u8], cx: f32, cy: f32, r: f32, thickness: f32, c: Colour) {
    let half = thickness * 0.5;
    let pad = half + 1.5;
    let x0 = (cx - r - pad).floor() as i32;
    let x1 = (cx + r + pad).ceil() as i32;
    let y0 = (cy - r - pad).floor() as i32;
    let y1 = (cy + r + pad).ceil() as i32;
    let mid_r = r - half;
    for row in y0..=y1 {
        let py = row as f32 + 0.5;
        for col in x0..=x1 {
            let px = col as f32 + 0.5;
            let d = ((px - cx).hypot(py - cy) - mid_r).abs();
            let cov = (half + 0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                paint_over(canvas, alpha, col, row, c, cov);
            }
        }
    }
}

fn draw_badge_icon(
    canvas: &mut Canvas,
    alpha: &mut [u8],
    cx: f32,
    cy: f32,
    r: f32,
    path: &str,
) -> bool {
    let side = (r * 2.0).ceil().max(1.0) as u32;
    let Some(img) = load_cached_badge_icon(path, side) else {
        return false;
    };
    let left = (cx - r).floor() as i32;
    let top = (cy - r).floor() as i32;
    let right = (cx + r).ceil() as i32;
    let bottom = (cy + r).ceil() as i32;
    let w_f = side as f32;
    for row in top..=bottom {
        let py = row as f32 + 0.5;
        let iy = ((py - (cy - r)) / (2.0 * r) * w_f).floor() as i32;
        if iy < 0 || iy >= side as i32 {
            continue;
        }
        for col in left..=right {
            let px = col as f32 + 0.5;
            let cov = (r + 0.5 - (px - cx).hypot(py - cy)).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let ix = ((px - (cx - r)) / (2.0 * r) * w_f).floor() as i32;
            if ix < 0 || ix >= side as i32 {
                continue;
            }
            let p = img.get_pixel(ix as u32, iy as u32).0;
            paint_over(canvas, alpha, col, row, Colour(p[0], p[1], p[2], p[3]), cov);
        }
    }
    true
}

fn load_cached_badge_icon(path: &str, side: u32) -> Option<image::RgbaImage> {
    static CACHE: Mutex<Option<(String, u32, Option<image::RgbaImage>)>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_path, cached_side, cached_img)) = guard.as_ref()
        && cached_path == path
        && *cached_side == side
    {
        return cached_img.clone();
    }
    let loaded = image::ImageReader::open(path)
        .ok()
        .and_then(|r| r.with_guessed_format().ok())
        .and_then(|r| r.decode().ok())
        .map(|decoded| decoded.resize_to_fill(side, side, image::imageops::FilterType::Triangle).to_rgba8());
    *guard = Some((path.to_owned(), side, loaded.clone()));
    loaded
}

fn draw_trophy_icon(canvas: &mut Canvas, alpha: &mut [u8], cx: f32, cy: f32, size: f32, scale: f32, c: Colour) {
    let t = (1.7 * scale).max(1.2);
    let s = size * 0.5;
    // Cup top rim
    draw_segment(canvas, alpha, (cx - s * 0.55, cy - s * 0.8), (cx + s * 0.55, cy - s * 0.8), t, c);
    // Cup left & right tapered walls down to bowl base
    draw_segment(canvas, alpha, (cx - s * 0.55, cy - s * 0.8), (cx - s * 0.42, cy - s * 0.05), t, c);
    draw_segment(canvas, alpha, (cx + s * 0.55, cy - s * 0.8), (cx + s * 0.42, cy - s * 0.05), t, c);
    draw_segment(canvas, alpha, (cx - s * 0.42, cy - s * 0.05), (cx, cy + s * 0.25), t, c);
    draw_segment(canvas, alpha, (cx + s * 0.42, cy - s * 0.05), (cx, cy + s * 0.25), t, c);
    // Left & right handles
    draw_segment(canvas, alpha, (cx - s * 0.53, cy - s * 0.6), (cx - s * 0.92, cy - s * 0.6), t, c);
    draw_segment(canvas, alpha, (cx - s * 0.92, cy - s * 0.6), (cx - s * 0.82, cy - s * 0.15), t, c);
    draw_segment(canvas, alpha, (cx - s * 0.82, cy - s * 0.15), (cx - s * 0.44, cy - s * 0.15), t, c);
    draw_segment(canvas, alpha, (cx + s * 0.53, cy - s * 0.6), (cx + s * 0.92, cy - s * 0.6), t, c);
    draw_segment(canvas, alpha, (cx + s * 0.92, cy - s * 0.6), (cx + s * 0.82, cy - s * 0.15), t, c);
    draw_segment(canvas, alpha, (cx + s * 0.82, cy - s * 0.15), (cx + s * 0.44, cy - s * 0.15), t, c);
    // Stem & pedestal base
    draw_segment(canvas, alpha, (cx, cy + s * 0.25), (cx, cy + s * 0.72), t, c);
    draw_segment(canvas, alpha, (cx - s * 0.45, cy + s * 0.78), (cx + s * 0.45, cy + s * 0.78), t, c);
}

fn draw_segment(
    canvas: &mut Canvas,
    alpha: &mut [u8],
    a: (f32, f32),
    b: (f32, f32),
    thickness: f32,
    c: Colour,
) {
    let half = thickness * 0.5;
    let pad = half + 1.5;
    let x0 = (a.0.min(b.0) - pad).floor() as i32;
    let x1 = (a.0.max(b.0) + pad).ceil() as i32;
    let y0 = (a.1.min(b.1) - pad).floor() as i32;
    let y1 = (a.1.max(b.1) + pad).ceil() as i32;
    for row in y0..=y1 {
        let py = row as f32 + 0.5;
        for col in x0..=x1 {
            let px = col as f32 + 0.5;
            let cov = (half + 0.5 - dist_to_segment((px, py), a, b)).clamp(0.0, 1.0);
            if cov > 0.0 {
                paint_over(canvas, alpha, col, row, c, cov);
            }
        }
    }
}

fn dist_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let vx = b.0 - a.0;
    let vy = b.1 - a.1;
    let len2 = vx * vx + vy * vy;
    if len2 <= 1e-6 {
        return (p.0 - a.0).hypot(p.1 - a.1);
    }
    let t = (((p.0 - a.0) * vx + (p.1 - a.1) * vy) / len2).clamp(0.0, 1.0);
    (p.0 - (a.0 + vx * t)).hypot(p.1 - (a.1 + vy * t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_sign_progress_bar_grows_with_hold_fraction() {
        let extent = VkExtent2D { width: 1920, height: 1080 };
        let accent = [ACCENT.0, ACCENT.1, ACCENT.2];
        let count_accent = |held: f32| {
            let surface = paint_exit_surface(held, extent).unwrap();
            surface.canvas.pixels.iter().filter(|&&p| p == accent).count()
        };
        let empty = count_accent(0.0);
        let quarter = count_accent(0.25) - empty;
        let three_quarters = count_accent(0.75) - empty;
        assert!(
            three_quarters > quarter * 2,
            "empty={empty}, quarter={quarter}, three_quarters={three_quarters}"
        );
    }
    #[test]
    fn achievement_toast_renders_inside_bounds_and_respects_fade() {
        let extent = VkExtent2D { width: 1920, height: 1080 };
        let full = achievements::ToastView {
            id: "1".into(),
            name: "Welcome to the Coast".into(),
            description: "Complete the opening prologue.".into(),
            gamerscore: 15,
            icon: None,
            alpha: 1.0,
            slide: 0.0,
            progress: 1.0,
        };
        let surface = paint_achievement_toast(&full, extent).expect("toast paints");
        let [l, t, r, b] = surface.placement(extent);
        assert!(l >= 0.0 && t >= 0.0 && r <= 1.0 && b <= 1.0);
        // Same proportional screen-height occupancy across resolutions and aspect ratios (1/11th height).
        let small = VkExtent2D { width: 800, height: 600 };
        let ultrawide = VkExtent2D { width: 3440, height: 1440 };
        let large = VkExtent2D { width: 3840, height: 2160 };
        let [_, st, _, sb] = paint_achievement_toast(&full, small).unwrap().placement(small);
        let [_, ut, _, ub] = paint_achievement_toast(&full, ultrawide).unwrap().placement(ultrawide);
        let [_, lt, _, lb] = paint_achievement_toast(&full, large).unwrap().placement(large);
        assert!(((sb - st) - (lb - lt)).abs() < 0.005, "height fraction should match across 4:3 and 4K");
        assert!(((ub - ut) - (lb - lt)).abs() < 0.005, "height fraction should match across 21:9 and 4K");

        let mid = achievements::ToastView { progress: 0.5, ..full.clone() };
        let mid_surface = paint_achievement_toast(&mid, extent).expect("mid toast paints");
        assert_ne!(surface.canvas.pixels, mid_surface.canvas.pixels, "progress bar shrinks cleanly");

        let dir = tempfile::tempdir().unwrap();
        let icon_path = dir.path().join("badge.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([0x22, 0xbb, 0x44, 0xff]))
            .save(&icon_path)
            .unwrap();
        let with_icon = achievements::ToastView {
            icon: Some(icon_path.to_string_lossy().into_owned()),
            ..full.clone()
        };
        let icon_surface = paint_achievement_toast(&with_icon, extent).expect("icon toast paints");
        assert_ne!(surface.canvas.pixels, icon_surface.canvas.pixels, "cached icon paints inside badge");

        // Missing or unreadable icon paths cache the failure and fall back cleanly to trophy rendering.
        let broken_path = dir.path().join("corrupt.png");
        std::fs::write(&broken_path, b"not-an-image").unwrap();
        let broken_icon = achievements::ToastView {
            icon: Some(broken_path.to_string_lossy().into_owned()),
            ..full.clone()
        };
        let fallback_surface = paint_achievement_toast(&broken_icon, extent).expect("broken icon falls back");
        assert_eq!(fallback_surface.canvas.pixels, surface.canvas.pixels);
        std::fs::write(&broken_path, std::fs::read(&icon_path).unwrap()).unwrap();
        let cached_miss_surface = paint_achievement_toast(&broken_icon, extent).expect("negative cache avoids re-open");
        assert_eq!(cached_miss_surface.canvas.pixels, surface.canvas.pixels);

        let no_desc = achievements::ToastView { description: String::new(), ..full.clone() };
        assert!(paint_achievement_toast(&no_desc, extent).is_some());

        let long_name = achievements::ToastView {
            name: "A Very Long Achievement Name That Should Truncate Cleanly".into(),
            ..full.clone()
        };
        assert!(paint_achievement_toast(&long_name, extent).is_some());

        let hidden = achievements::ToastView { alpha: 0.0, ..full };
        assert!(paint_achievement_toast(&hidden, extent).is_none());
    }
}
