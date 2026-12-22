//! Compact sensor panel. All inputs come from the existing overlay worker.
use super::{Panel, Sample};
use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use std::{cell::RefCell, collections::HashMap};

type Color = [u8; 3];
const WHITE: Color = [255, 255, 255];
const RED: Color = [230, 106, 108];
const GREEN: Color = [48, 148, 95];

fn dimensions(scale: f32) -> (u32, u32, f32) {
    let z = (scale / Sample::BASE).clamp(0.5, 4.);
    ((288. * z).round() as u32, (194. * z).round() as u32, z)
}

pub(super) fn size(scale: f32) -> (f32, f32) {
    let (w, h, _) = dimensions(scale);
    (w as f32 / scale, h as f32 / scale)
}

struct Glyph {
    advance: f32,
    dots: Vec<(i16, i16, u8)>,
}

struct Text {
    font: FontArc,
    cache: HashMap<(char, u16), Glyph>,
}

impl Text {
    fn new() -> Self {
        let font = FontArc::try_from_slice(include_bytes!(
            "../../../../ast/fonts/unispace/Unispace-Bold.ttf"
        ))
        .expect("embedded Unispace Bold 5.000");
        Self {
            font,
            cache: HashMap::new(),
        }
    }

    // Cache just the on-screen glyphs. The plot and changing sensor values
    // never need a second rasterization or a texture rescale.
    fn glyph(&mut self, ch: char, px: u16) -> &Glyph {
        self.cache.entry((ch, px)).or_insert_with(|| {
            let font = self.font.as_scaled(PxScale::from(px as f32));
            let mut g = font.scaled_glyph(ch);
            g.position = point(0., 0.);
            let mut dots = Vec::new();
            let advance = font.h_advance(g.id);
            if let Some(outline) = font.outline_glyph(g) {
                let b = outline.px_bounds().min;
                outline.draw(|x, y, a| {
                    if a > 0. {
                        dots.push((
                            x as i16 + b.x as i16,
                            y as i16 + b.y as i16,
                            (255. * a).round() as u8,
                        ));
                    }
                });
            }
            Glyph { advance, dots }
        })
    }
}

thread_local! {
    static TEXT: RefCell<Text> = RefCell::new(Text::new());
}

impl Panel {
    fn over(&mut self, x: i32, y: i32, color: Color, alpha: u8) {
        if x as u32 >= self.width || y as u32 >= self.height {
            return;
        }
        let i = ((y as u32 * self.width + x as u32) * 4) as usize;
        let a = u32::from(alpha);
        for (dst, src) in self.rgba[i..i + 4]
            .iter_mut()
            .zip([color[0], color[1], color[2], 255])
        {
            *dst = ((u32::from(src) * a + u32::from(*dst) * (255 - a) + 127) / 255) as u8;
        }
    }

    fn label(
        &mut self,
        face: &mut Text,
        z: f32,
        at: (f32, f32),
        height: f32,
        color: Color,
        value: &str,
    ) -> f32 {
        let px = (height * z).round() as u16;
        let mut x = at.0.abs() * z;
        if at.0 < 0. {
            x -= value
                .chars()
                .map(|c| face.glyph(c, px).advance)
                .sum::<f32>();
        }
        let y = (at.1 * z).round() as i32;

        for ch in value.chars() {
            let glyph = face.glyph(ch, px);
            let left = x.round() as i32;
            for &(u, v, a) in &glyph.dots {
                self.over(left + i32::from(u), y + i32::from(v), color, a);
            }
            x += glyph.advance;
        }
        x / z
    }

    fn plot(&mut self, z: f32, samples: &[f32], lo: f32, hi: f32) {
        let mut last: Option<(f32, f32)> = None;
        for (i, ms) in samples.iter().enumerate() {
            if !valid(*ms) {
                last = None;
                continue;
            }
            let x = (12. + 211. * i as f32 / samples.len().saturating_sub(1).max(1) as f32) * z;
            let y = (176. - 31. * ((*ms - lo) / (hi - lo).max(6.))) * z;
            if let Some((x0, y0)) = last {
                let dx: f32 = x - x0;
                let dy: f32 = y - y0;
                let n = dx.abs().max(dy.abs()).ceil() as usize;
                for j in 0..n {
                    let t = j as f32 / n as f32;
                    let (u, v) = (x0 + t * dx, y0 + t * dy);
                    let r = 0.46 * z;
                    for b in (v - r).floor() as i32..=(v + r).ceil() as i32 {
                        for a in (u - r).floor() as i32..=(u + r).ceil() as i32 {
                            let d = ((a as f32 - u).powi(2) + (b as f32 - v).powi(2)).sqrt();
                            let alpha = ((r + 0.5 - d).clamp(0., 1.) * 255.) as u8;
                            if alpha != 0 {
                                self.over(a, b, [0, 255, 0], alpha);
                            }
                        }
                    }
                }
            }
            last = Some((x, y));
        }
    }
}

fn valid(ms: f32) -> bool {
    ms.is_finite() && ms > 0.
}

// Frame generation can pause during loads, HUD transitions and focus changes.
// Use the observed rate supplied by the sampler, never the requested multiple.
fn shown_rate(s: &Sample<'_>) -> Option<f32> {
    let (shown, _, ratio) = s.generated?;
    let base = s.fps?;
    (valid(base) && valid(shown) && shown > base && ratio.is_finite() && ratio > 1.)
        .then_some(shown)
}

pub(super) fn draw(s: &Sample<'_>, scale: f32, opacity: u32) -> Panel {
    let (width, height, z) = dimensions(scale);
    let a = opacity.min(100) * 128 / 100;
    let background = |alpha: u8| {
        let tone = |c: u32| ((u32::from(alpha) * c + 127) / 255) as u8;
        [tone(6), tone(5), tone(3), alpha]
    };
    let bg = background(a as u8);
    let mut p = Panel {
        width,
        height,
        rgba: bg.repeat((width * height) as usize),
    };
    // The host composites the alpha plane directly, even without a clip mask.
    let r = 6.0 * z;
    for y in 0..r.ceil() as u32 {
        for x in 0..r.ceil() as u32 {
            let d = (r - x as f32 - 0.5).hypot(r - y as f32 - 0.5);
            let alpha = (a as f32 * (r + 0.5 - d).clamp(0., 1.)).round() as u8;
            for i in [x, width - 1 - x] {
                for j in [y, height - 1 - y] {
                    let off = ((j * width + i) * 4) as usize;
                    p.rgba[off..off + 4].copy_from_slice(&background(alpha));
                }
            }
        }
    }
    let samples = &s.frames_ms[s.frames_ms.len().saturating_sub(180)..];
    let (lo, hi) = samples
        .iter()
        .copied()
        .filter(|v| valid(*v))
        .fold((f32::INFINITY, 0f32), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let pct = |v: Option<f32>| {
        v.filter(|n| n.is_finite())
            .map_or_else(|| "--".into(), |n| format!("{:.0}", n.clamp(0., 100.)))
    };
    let memory = |bytes: u64| {
        if bytes == 0 {
            "--".into()
        } else {
            format!("{:.2}", bytes as f64 / 1_073_741_824.)
        }
    };
    let shown = shown_rate(s);
    let fps = shown.or(s.fps)
        .filter(|n| valid(*n))
        .map_or_else(|| "--".into(), |n| format!("{n:.0}"));
    let ms =
        s.ms.filter(|n| valid(*n))
            .map_or_else(|| "--".into(), |n| format!("{n:.1}"));
    let headline_ms = shown.map_or_else(|| ms.clone(), |n| format!("{:.1}", 1000. / n));
    let temperature = s.gpu_celsius.map_or_else(|| "--".into(), |v| v.to_string());
    TEXT.with_borrow_mut(|face| {
        let mut label = |x, y, h, c, t: &str| p.label(face, z, (x, y), h, c, t);
        // Match MangoHud's three columns and baseline-align the compact units.
        for (y, name, c, value, unit) in [
            (28., "GPU", GREEN, pct(s.gpu), "%"),
            (49., "CPU", [50, 149, 197], pct(s.cpu), "%"),
            (70., "VRAM", [170, 101, 188], memory(s.vram.0), "GB"),
            (91., "RAM", [188, 104, 145], memory(s.ram), "GB"),
            (
                112.,
                if s.vulkan_composition {
                    "Vulkan"
                } else {
                    "D3D12"
                },
                RED,
                fps,
                "FPS",
            ),
        ] {
            label(9., y, 24., c, name);
            let h = if value.len() > 5 {
                18.
            } else if value.len() > 4 {
                21.
            } else {
                24.
            };
            let end = label(108., y, h, WHITE, &value);
            let pct = unit == "%";
            label(
                end + if pct { 0. } else { 2. },
                if pct { y } else { y - 8. },
                if pct { 24. } else { 13. },
                WHITE,
                unit,
            );
        }
        label(180., 28., 24., WHITE, &format!("{temperature}°C"));
        label(180., 49., 24., WHITE, "--°C");
        let end = label(180., 112., if headline_ms.len() > 5 { 18. } else { 24. }, WHITE, &headline_ms);
        label(end + 2., 104., 13., WHITE, "ms");
        if let (Some(_), Some((_, backend, ratio)), Some(base)) = (shown, s.generated, s.fps) {
            let source = match backend {
                "DLSS" | "FSR" | "XeSS" => backend,
                _ => "FG",
            };
            let prefix = if s.vulkan_composition { "D3D12 " } else { "" };
            label(8., 124., 13., RED, &format!("{prefix}{source} {ratio:.1}x"));
            label(-277., 124., 13., WHITE, &format!("Render {base:.0} FPS"));
        } else if s.vulkan_composition {
            label(8., 124., 13., RED, "D3D12");
        }
        label(8., 143., 13., RED, "Frametime");
        label(-277., 156., 13., WHITE, &format!("{ms} ms"));
    });
    p.plot(z, samples, lo, hi);
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn show_measured_output_only_while_generating() {
        let mut s = Sample { fps: Some(54.), ..Default::default() };
        assert_eq!(shown_rate(&s), None);
        for (fps, ratio) in [(0., 2.), (54., 2.), (108., 1.), (f32::NAN, 2.), (108., f32::NAN)] {
            s.generated = Some((fps, "DLSS", ratio));
            assert_eq!(shown_rate(&s), None);
        }
        s.generated = Some((101., "DLSS", 1.87));
        assert_eq!(shown_rate(&s), Some(101.));
        s.fps = None;
        assert_eq!(shown_rate(&s), None);
    }

    #[test]
    fn sensor_panel_rasterizes_at_output_resolution() {
        let times: Vec<_> = (0..120)
            .map(|i| {
                if i == 23 || i == 67 {
                    39.5
                } else {
                    17. + ((i * 31) % 13) as f32 * 0.27
                }
            })
            .collect();
        let s = Sample {
            monitor: true,
            full: true,
            vulkan_composition: true,
            frames_ms: &times,
            gpu: Some(82.),
            ram: 8_113_115_136,
            gpu_celsius: Some(60),
            cpu: Some(54.),
            vram: (7_640_000_000, 11_000_000_000),
            fps: Some(53.),
            ms: Some(18.8),
            ..Default::default()
        };
        for scale in [0.64, 0.96, 1.28, 1.92] {
            let (w, h) = s.size_at(scale);
            let p = s.draw(scale, 100);
            assert!(p.rgba[3] < 16);
            assert_eq!(p.rgba[4 * (p.width as usize / 2) + 3], 128);
            if scale == 0.96 {
                assert_eq!((p.width, p.height), (288, 194));
            }
            assert_eq!(
                ((w * scale).round() as u32, (h * scale).round() as u32),
                (p.width, p.height)
            );
            assert!(
                p.rgba
                    .chunks_exact(4)
                    .all(|c| c[..3].iter().all(|v| *v <= c[3]))
            );
            if scale == 0.96
                && let Some(out) = std::env::var_os("MORFIN_HUD_PREVIEW")
            {
                let mut bytes = p.rgba;
                for px in bytes.chunks_exact_mut(4) {
                    let a = u32::from(px[3]);
                    for v in &mut px[..3] {
                        *v = (u32::from(*v) * 255 / a.max(1)) as u8;
                    }
                }
                image::save_buffer(
                    std::path::PathBuf::from(out),
                    &bytes,
                    p.width,
                    p.height,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
        }
    }
    #[test]
    fn hybrid_label_only_appears_on_composed_frames() {
        let mut sample = Sample {
            monitor: true,
            full: true,
            ..Default::default()
        };
        let plain = draw(&sample, 0.96, 100);
        sample.vulkan_composition = true;
        let hybrid = draw(&sample, 0.96, 100);
        let changed = |x: usize, y: usize| {
            let i = (y * 288 + x) * 4;
            plain.rgba[i..i + 4] != hybrid.rgba[i..i + 4]
        };
        assert!((96..112).any(|y| (8..85).any(|x| changed(x, y))));
        assert!((114..125).any(|y| (8..44).any(|x| changed(x, y))));
        assert!((114..125).all(|y| (44..288).all(|x| !changed(x, y))));
        assert!((0..194).all(|y| (105..288).all(|x| !changed(x, y))));
    }

    #[test]
    fn missing_sensors_and_gaps_do_not_produce_fake_samples() {
        let s = Sample {
            monitor: true,
            frames_ms: &[f32::NAN, 0., -1., f32::INFINITY],
            ..Default::default()
        };
        assert_eq!(
            s.draw(0.96, 50).rgba,
            Sample {
                monitor: true,
                ..Default::default()
            }
            .draw(0.96, 50)
            .rgba
        );
    }
}
