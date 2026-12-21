//! Shared Morfin splash for the two Vulkan hosts.
pub const LOGO: &[u8] = include_bytes!("../../../assets/morfin.png");
pub const BACKGROUND: [u8; 3] = [0x10, 0x08, 0x1a];

pub fn rasterise(png: &[u8], height: u32) -> Result<(u32, u32, Vec<u8>), String> {
    if height == 0 || height > 16384 {
        return Err("invalid splash height".into());
    }
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?
        .into_rgba8();
    let width =
        ((height as f64 * image.width() as f64 / image.height() as f64).round() as u32).max(1);
    let [r, g, b] = BACKGROUND;
    let mut out = image::RgbaImage::from_pixel(width, height, image::Rgba([r, g, b, 255]));
    let logo =
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle);
    // Integer source-over on an opaque background. Floating-point blending can
    // round the output alpha down to 254, making the splash slightly translucent.
    for (dst, src) in out.pixels_mut().zip(logo.pixels()) {
        let a = u16::from(src[3]);
        for c in 0..3 {
            dst[c] = ((u16::from(src[c]) * a + u16::from(dst[c]) * (255 - a) + 127) / 255) as u8;
        }
    }
    Ok((width, height, out.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mark_is_transparent_outside_the_badge() {
        let im = image::load_from_memory(LOGO).unwrap().into_rgba8();
        assert_eq!(im.width(), im.height());
        for x in [0, im.width() - 1] {
            for y in [0, im.height() - 1] {
                assert_eq!(im.get_pixel(x, y)[3], 0);
            }
        }
        assert!(
            im.pixels()
                .any(|p| p[3] > 240 && p[0] < 20 && p[1] < 20 && p[2] < 20)
        );
    }

    #[test]
    fn logo_is_opaque_after_composition() {
        let (w, h, pixels) = rasterise(LOGO, 180).unwrap();
        assert_eq!((w, h), (180, 180));
        assert!(pixels.chunks_exact(4).all(|p| p[3] == 255));
        assert!(
            pixels
                .chunks_exact(4)
                .any(|p| p[0] > 185 && p[1] < 55 && p[2] < 95)
        );
        assert_eq!(&pixels[..3], &BACKGROUND);
    }
}
