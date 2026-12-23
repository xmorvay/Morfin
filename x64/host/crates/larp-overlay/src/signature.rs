//! Cached, premultiplied top-centre credit. The 8× coverage mask contains
//! only “Morvay or Morfin” typeset in Anthropic Serif Display Regular at 160 px.
use crate::Picture;
use image::{GrayImage, ImageFormat, imageops};
use std::sync::LazyLock;

/// The credit needs no installed fonts or external requests. Rasterize only on resize.
pub fn draw((width, height): (u32, u32)) -> Option<(u32, u32, Picture)> {
    static LETTERS: LazyLock<GrayImage> = LazyLock::new(|| {
        image::load_from_memory_with_format(
            include_bytes!("../../../../../ast/credit.png"),
            ImageFormat::Png,
        )
        .expect("bundled credit mask")
        .into_luma8()
    });
    let em = (height as f32 * 20.0 / 1080.0).round().clamp(13.0, 52.0);
    let radius = (em / 14.0).round() as i32;
    let pad = (radius * 2) as u32;
    let ink_w = (LETTERS.width() as f32 * em / 160.0).round() as u32;
    let ink_h = (LETTERS.height() as f32 * em / 160.0).round() as u32;
    let (w, h) = (ink_w + 2 * pad, ink_h + 2 * pad);
    let y = (em * 0.94).round() as u32 - pad;
    if w + 16 > width || y + h > height {
        return None;
    }
    let ink = imageops::resize(&*LETTERS, ink_w, ink_h, imageops::FilterType::Lanczos3);
    let mut mask = vec![0.0_f32; (w * h) as usize];
    for (x, y, c) in ink.enumerate_pixels() {
        mask[((y + pad) * w + x + pad) as usize] = c[0] as f32 / 255.0;
    }
    // Slightly offset soft edge for bright skies. No plate behind the text.
    let mut shadow = vec![0.0_f32; mask.len()];
    for (i, &coverage) in mask.iter().enumerate().filter(|(_, c)| **c > 0.0) {
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                let offset = (radius + dy) * w as i32 + dx;
                let px = &mut shadow[(i as i32 + offset) as usize];
                let d = (dx * dx + dy * dy) as f32 / (radius * radius) as f32;
                *px = px.max(coverage * (0.46 - 0.15 * d));
            }
        }
    }
    // Split in the space before Morfin in the source mask, independent of output scale.
    let pink_start = pad + (780 * ink_w + LETTERS.width() / 2) / LETTERS.width();
    let (pixels, alpha) = mask
        .iter()
        .zip(shadow)
        .enumerate()
        .map(|(i, (c, shade))| {
            let ink = c * 0.68;
            let colour = if i as u32 % w >= pink_start {
                [255.0, 176.0, 203.0]
            } else {
                [250.0, 248.0, 244.0]
            };
            let rgb = colour.map(|v| (v * ink).round() as u8);
            (rgb, ((ink + shade * (1.0 - ink)) * 255.0).round() as u8)
        })
        .unzip();
    Some((
        (width - w) / 2,
        y,
        Picture {
            width: w,
            height: h,
            pixels,
            alpha,
            corner: 0,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::draw;
    #[test]
    fn centred_ink_scales_without_a_plate() {
        let mut previous = 0;
        for (w, h) in [(1280, 720), (1920, 1080), (3440, 1440), (3840, 2160)] {
            let (x, y, image) = draw((w, h)).unwrap();
            assert!((2 * x + image.width).abs_diff(w) <= 1);
            assert!(y > 0 && y + image.height < h / 16);
            assert!(image.width > previous);
            previous = image.width;
            assert_eq!(image.alpha.len(), (image.width * image.height) as usize);
            assert!(image.alpha.contains(&0) && image.alpha.iter().any(|&a| a > 145));
            assert!(image.alpha.iter().all(|&a| a < 225));
            let mut pink = false;
            let mut white = false;
            for (i, &[r, g, b]) in image.pixels.iter().enumerate() {
                if r < 100 {
                    continue;
                }
                if b > g {
                    assert!(i as u32 % image.width > image.width / 2);
                    pink = true;
                } else {
                    assert!((i as u32 % image.width) < image.width * 2 / 3);
                    white = true;
                }
            }
            assert!(white && pink);
            for (&a, rgb) in image.alpha.iter().zip(&image.pixels) {
                assert!(rgb.iter().all(|&v| v <= a));
            }
        }
        assert!(draw((0, 0)).is_none());
        assert!(draw((100, 720)).is_none());
    }
}
