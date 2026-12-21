//! Windows presentation adapter for PengVIn's HUD. No GPU API or polling here.
//! The D3D12 host supplies a snapshot on its overlay worker, off the present path.
#![allow(dead_code)]
#[path = "monitor.rs"]
mod monitor;
#[path = "font.rs"]
mod font;
#[path = "../../../pengvin-core/src/frame_lows.rs"]
mod frame_lows;
#[path = "layout.rs"]
mod layout;
#[path = "model.rs"]
mod model;
#[path = "paint.rs"]
mod paint;
#[path = "sight.rs"]
pub mod sight;
#[path = "theme.rs"]
mod theme;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Mini,
    Fps,
    Frame,
    Full,
    Ultra,
}

#[derive(Default)]
pub struct Sample<'a> {
    pub frames_ms: &'a [f32],
    pub fps: Option<f32>,
    pub ms: Option<f32>,
    /// Long-window lows, if the host holds enough samples for both tails.
    pub lows_ms: Option<(f32, f32)>,
    /// An actual presentation rate, backend and ratio, only while generating.
    pub generated: Option<(f32, &'a str, f32)>,
    pub render: Option<([u32; 2], [u32; 2])>,
    pub upscaler: &'a str,
    pub adapter: &'a str,
    pub vulkan_composition: bool,
    pub hdr: bool,
    pub gpu: Option<f32>,
    pub cpu: Option<f32>,
    pub monitor: bool,
    pub gpu_celsius: Option<u32>,
    pub vram: (u64, u64),
    pub parts: [u64; 3],
    pub ram: u64,
    pub frame: u64,
    pub full: bool,
}

pub struct Panel {
    pub width: u32,
    pub height: u32,
    /// RGBA with premultiplied RGB for the host's overlay compositor.
    pub rgba: Vec<u8>,
}

impl Sample<'_> {
    fn layout(&self, rows: u32, graph: bool) -> layout::Layout {
        let mut frames = model::Frames::default();
        let mut elapsed = 0u64;
        frames.frame(0, None, None);
        for &ms in if graph { self.frames_ms } else { &[] } {
            if ms.is_finite() && ms > 0.0 {
                elapsed = elapsed.saturating_add((ms * 1e6).round() as u64);
                frames.frame(elapsed, None, None);
            }
        }
        let mut times = frames.times();
        times.fps = self.fps.unwrap_or(times.fps);
        times.frame_ms = self.ms.unwrap_or(times.frame_ms);
        if let Some((one, tenth)) = self.lows_ms {
            if one > 0.0 {
                times.low_fps = 1000.0 / one;
            }
            if tenth > 0.0 {
                times.low_01_fps = 1000.0 / tenth;
            }
        }
        times.shown_fps = self.generated.map(|(fps, ..)| fps);
        let mut stats = layout::Stats {
            hdr: self.hdr,
            adapter: self
                .adapter
                .strip_prefix("NVIDIA GeForce ")
                .unwrap_or(self.adapter)
                .to_owned(),
            build: if self.vulkan_composition { "D3D12 + Vulkan" } else { "Morfin / D3D12" },
            frame_generation: self
                .generated
                .map(|(_, name, ratio)| (name.into(), format!("{ratio:.1}x"))),
            ..Default::default()
        };
        if let Some(([w, h], [ow, oh])) = self.render {
            stats.output = (ow, oh);
            stats.upscaler = Some(layout::Upscaler {
                name: self.upscaler.to_owned(),
                render: (w, h),
                output: (ow, oh),
                ..Default::default()
            });
        }
        if self.full {
            stats.card_busy_percent = self
                .gpu
                .filter(|p| p.is_finite())
                .map(|p| p.round().clamp(0., 100.) as u32);
            (stats.vram_used, stats.vram_total) = self.vram;
            stats.vram_parts = self.parts;
            stats.ram_used = self.ram;
        }
        let level = if self.full { Level::Full } else { Level::Fps };
        let mut hud = layout::lay_out(level, font::atlas_for_rows(rows), &times, &stats);
        if graph {
            if let Some(g) = &hud.graph {
                g.draw(
                    &mut hud.canvas,
                    &frames.columns(g.columns()),
                    &times,
                    hud.scale,
                );
            }
            if let Some(at) = hud.frame_at {
                layout::frame_number(&mut hud.canvas, at, hud.tracking_64, self.frame);
            }
        }
        hud
    }

    // The Windows compositor uses 720-row logical units and a 0.64
    // multiplier. Keep the exact inverse; rounding it to 1.04 blurred
    // every glyph by squeezing a 372 px atlas into 371 px at 1080p.
    const BASE: f32 = 0.64 * (1080.0 / 720.0);

    fn raster_scale(scale: f32) -> (u32, f32) {
        let target = scale / Self::BASE;
        let rows = (1080.0 * target).round() as u32;
        let atlas = font::atlas_for_rows(rows);
        let ratio = target * 1000.0 / atlas.scale_milli as f32;
        (
            rows,
            if (ratio - 1.0).abs() < 0.001 {
                1.0
            } else {
                ratio
            },
        )
    }

    pub fn size_at(&self, scale: f32) -> (f32, f32) {
        if self.monitor { return monitor::size(scale); }
        let (rows, ratio) = Self::raster_scale(scale);
        let c = self.layout(rows, false).canvas;
        (
            c.width as f32 * ratio / scale,
            c.height as f32 * ratio / scale,
        )
    }

    pub fn draw(&self, scale: f32, opacity: u32) -> Panel {
        if self.monitor { return monitor::draw(self,scale,opacity); }
        let (rows, ratio) = Self::raster_scale(scale);
        let c = self.layout(rows, true).canvas;
        let dim = |n: usize| ((n as f32 * ratio).round() as u32).max(1);
        let (width, height) = (dim(c.width), dim(c.height));
        let mut rgba = Vec::with_capacity(c.pixels.len() * 4);
        let fade = 255 - 255 * opacity.min(100) / 100;
        for (i, pixel) in c.pixels.iter().enumerate() {
            let background = c.surface.as_ref().map_or(255, |mask| u32::from(mask[i]));
            let alpha = 255 - fade * background / 255;
            rgba.extend(pixel.map(|v| ((u32::from(v) * alpha + 127) / 255) as u8));
            rgba.push(alpha as u8);
        }
        if (width, height) != (c.width as u32, c.height as u32) {
            let img = image::RgbaImage::from_raw(c.width as u32, c.height as u32, rgba).unwrap();
            rgba =
                image::imageops::resize(&img, width, height, image::imageops::FilterType::Triangle)
                    .into_raw();
        }
        Panel {
            width,
            height,
            rgba,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_panels_preserve_the_original_atlas_pixels() {
        let samples = [16.67; 380];
        let sample = Sample {
            frames_ms: &samples,
            full: true,
            ..Default::default()
        };
        for rows in [1080, 1440, 2160] {
            let scale = 0.64 * (rows as f32 / 720.);
            let original = sample.layout(rows, true).canvas;
            let drawn = sample.draw(scale, 100);
            assert_eq!(
                (drawn.width, drawn.height),
                (original.width as u32, original.height as u32)
            );
            assert!(
                drawn
                    .rgba
                    .chunks_exact(4)
                    .zip(original.pixels)
                    .all(|(p, original)| p[..3] == original)
            );
            assert_eq!(
                drawn.width,
                match rows {
                    1080 => 372,
                    1440 => 496,
                    _ => 744,
                }
            );
        }
    }

    #[test]
    fn both_modes_keep_measured_size_and_premultiplied_alpha() {
        let samples = [20.0; 360];
        let mut view = Sample {
            frames_ms: &samples,
            gpu: Some(90.),
            vram: (7 << 30, 11 << 30),
            render: Some(([1280, 720], [1920, 1080])),
            upscaler: "DLSS",
            generated: Some((94.0, "DLSS", 1.88)),
            ..Default::default()
        };
        let compact = view.size_at(1.5);
        for full in [false, true] {
            view.full = full;
            let (w, h) = view.size_at(1.5);
            let panel = view.draw(1.5, 80);
            assert_eq!(panel.width, (w * 1.5).round() as u32);
            assert_eq!(panel.height, (h * 1.5).round() as u32);
            assert!(
                panel
                    .rgba
                    .chunks_exact(4)
                    .all(|p| p[..3].iter().all(|&v| v <= p[3]))
            );
            assert_eq!(h > compact.1, full);
        }
    }
}
