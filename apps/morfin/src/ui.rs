//! A small Win32 settings view. Rasterise only when a value or selection changes.
use crate::profile::{Profile, ROWS};
use ab_glyph::{Font, FontRef, ScaleFont, point};
use pengvin_vk::{brand, vk::win_surface::Input};

type Color = [u8; 3];
const WHITE: Color = [255, 241, 222];
const MUTED: Color = [222, 185, 199];
const PINK: Color = [255, 159, 188];
const CREAM: Color = [255, 212, 173];
const LINE: Color = [51, 43, 69];
const BLACK: Color = brand::BACKGROUND;
const LEFT: i32 = 356;
const TOP: i32 = 104;
const STEP: i32 = 53;

pub struct View {
    width: i32,
    height: i32,
    pixels: Vec<u8>,
    bold: FontRef<'static>,
    regular: FontRef<'static>,
    logo: (u32, u32, Vec<u8>),
    gpu: String,
    memory: String,
    subtitles: String,
    status: Option<&'static str>,
}
impl View {
    pub fn new(
        size: (u32, u32),
        gpu: &str,
        heap: Option<u64>,
        entries: Option<usize>,
    ) -> anyhow::Result<Self> {
        let (w, h) = size;
        anyhow::ensure!(
            w >= 900 && h >= 550,
            "Windows client area is too small ({w} × {h})"
        );
        Ok(Self {
            width: w as i32,
            height: h as i32,
            pixels: vec![0; (w * h * 4) as usize],
            bold: FontRef::try_from_slice(include_bytes!(
                "../../../crates/pengvin-gui/assets/fonts/inter/Inter-Bold.ttf"
            ))?,
            regular: FontRef::try_from_slice(include_bytes!(
                "../../../crates/pengvin-gui/assets/fonts/inter/Inter-Medium.ttf"
            ))?,
            logo: brand::rasterise(brand::LOGO, 174).map_err(anyhow::Error::msg)?,
            gpu: gpu.to_owned(),
            memory: heap.map_or_else(
                || "VRAM bilgisi yok".into(),
                |bytes| format!("{:.1} GiB VRAM", bytes as f64 / 1073741824.0),
            ),
            subtitles: entries.map_or_else(
                || "Türkçe sözlük yüklenmedi".into(),
                |n| format!("{n} Türkçe metin"),
            ),
            status: None,
        })
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, [r, g, b]: Color) {
        for row in y..y + h {
            let at = ((row * self.width + x) * 4) as usize;
            for px in self.pixels[at..at + 4 * w as usize].as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[b, g, r, 255]);
            }
        }
    }
    fn text(&mut self, x: i32, y: i32, size: f32, color: Color, bold: bool, text: &str) {
        let font = if bold { &self.bold } else { &self.regular };
        let scaled = font.as_scaled(size * 1.21);
        let mut pos = point(x as f32, y as f32 + scaled.ascent());
        let [r, g, b] = color;
        for ch in text.chars() {
            let mut glyph = scaled.scaled_glyph(ch);
            glyph.position = pos;
            pos.x += scaled.h_advance(glyph.id);
            if let Some(outline) = font.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                outline.draw(|dx, dy, a| {
                    let (x, y) = (
                        bounds.min.x as i32 + dx as i32,
                        bounds.min.y as i32 + dy as i32,
                    );
                    if x < 0 || y < 0 || x >= self.width || y >= self.height {
                        return;
                    }
                    let at = ((y * self.width + x) * 4) as usize;
                    for (c, ink) in self.pixels[at..at + 3].iter_mut().zip([b, g, r]) {
                        *c = (*c as f32 * (1. - a) + ink as f32 * a).round() as u8;
                    }
                });
            }
        }
    }
    fn save(&mut self, p: &mut Profile) {
        self.status = Some(match p.save() {
            Ok(()) => "Ayarlar kaydedildi",
            Err(e) => {
                eprintln!("config.toml: {e:#}");
                "Kaydedilemedi. Dosyayı kontrol et."
            }
        });
    }
    pub fn input(&mut self, p: &mut Profile, event: Input) -> bool {
        self.status = None;
        match event {
            Input::Key(27) => return false,
            Input::Key(38) => p.navigate(-1),
            Input::Key(40) => p.navigate(1),
            Input::Key(37) => p.adjust(-1),
            Input::Key(39) => p.adjust(1),
            Input::Key(13) => self.save(p),
            Input::Click(x, y)
                if (LEFT..self.width - 40).contains(&x)
                    && (TOP..TOP + STEP * ROWS.len() as i32).contains(&y) =>
            {
                p.row = ((y - TOP) / STEP) as usize;
                if x >= self.width - 206 {
                    p.adjust(if x < self.width - 158 { -1 } else { 1 });
                }
            }
            Input::Click(x, y)
                if (self.width - 203..self.width - 40).contains(&x)
                    && (self.height - 77..self.height - 30).contains(&y) =>
            {
                self.save(p)
            }
            _ => {}
        }
        true
    }
    pub fn render(&mut self, p: &Profile) -> &[u8] {
        let (w, h) = (self.width, self.height);
        self.rect(0, 0, w, h, [26, 21, 38]);
        self.rect(0, 0, 316, h, BLACK);
        let (lw, _, logo) = &self.logo;
        for (i, row) in logo.chunks_exact(*lw as usize * 4).enumerate() {
            let at = 4 * ((i + 32) * w as usize + (316 - *lw as usize) / 2);
            for (px, rgba) in self.pixels[at..]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(row.as_chunks::<4>().0)
            {
                px.copy_from_slice(&[rgba[2], rgba[1], rgba[0], 255]);
            }
        }
        self.text(88, 204, 33., WHITE, true, "MORFIN");
        self.text(75, 251, 13., PINK, true, "WINDOWS   /   VULKAN");
        self.rect(28, 299, 260, 1, LINE);
        self.text(28, 323, 12., CREAM, true, "EKRAN KARTI");
        self.text(28, 349, 14., WHITE, true, &self.gpu.clone());
        self.text(28, 374, 14., MUTED, false, &self.memory.clone());
        self.text(28, 409, 14., MUTED, false, &self.subtitles.clone());
        self.rect(28, h - 121, 260, 1, LINE);
        self.text(28, h - 95, 14., PINK, true, "Teknik önizleme");
        self.text(28, h - 67, 13., MUTED, false, "Windows • D3D12");
        self.text(28, h - 47, 13., MUTED, false, "Morfin.exe --play <klasör>");
        self.text(LEFT, 36, 29., WHITE, true, "Oyun ayarları");
        self.text(w - 123, 48, 13., MUTED, true, "ESC   Çıkış");
        for (i, f) in ROWS.iter().enumerate() {
            let y = TOP + i as i32 * STEP;
            let active = i == p.row;
            let ink = if active { BLACK } else { WHITE };
            if active {
                self.rect(LEFT, y, w - LEFT - 40, STEP, [255, 159, 188]);
                self.rect(LEFT, y, 5, STEP, [255, 226, 196]);
            } else {
                self.rect(LEFT, y + STEP - 1, w - LEFT - 40, 1, LINE);
            }
            self.text(LEFT + 21, y + 16, 17., ink, active, f.label);
            let value = p.label(i);
            if value != "Özel" {
                self.text(
                    w - 190,
                    y + 10,
                    23.,
                    if active { BLACK } else { MUTED },
                    true,
                    "‹",
                );
                self.text(
                    w - 72,
                    y + 10,
                    23.,
                    if active { BLACK } else { MUTED },
                    true,
                    "›",
                );
            }
            let scale = self.bold.as_scaled(16. * 1.21);
            let length: f32 = value
                .chars()
                .map(|ch| scale.h_advance(scale.glyph_id(ch)))
                .sum();
            self.text(
                w - 126 - (length / 2.) as i32,
                y + 17,
                16.,
                ink,
                true,
                value,
            );
        }
        self.text(LEFT, 444, 14., MUTED, false, ROWS[p.row].help);
        self.text(
            LEFT,
            h - 62,
            13.,
            if self.status.is_some() { PINK } else { MUTED },
            false,
            self.status.unwrap_or(if p.changed() {
                "Kaydedilmemiş değişiklikler"
            } else {
                "Yön tuşlarıyla seç ve değiştir"
            }),
        );
        self.rect(
            w - 203,
            h - 77,
            163,
            47,
            if p.changed() { CREAM } else { LINE },
        );
        self.text(
            w - 176,
            h - 63,
            15.,
            if p.changed() { BLACK } else { WHITE },
            true,
            "Enter   Kaydet",
        );
        &self.pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn click_edit_save_and_escape() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config.toml");
        let mut p = Profile::load(path.clone())?;
        let mut v = View::new(
            (960, 580),
            "NVIDIA GeForce RTX 4070 SUPER",
            Some(11997 << 20),
            Some(572462),
        )?;
        assert_eq!(v.render(&p).len(), 960 * 580 * 4);
        assert!(v.input(&mut p, Input::Click(891, 124)));
        assert_eq!(p.label(0), "2×");
        assert!(!path.exists());
        assert!(v.input(&mut p, Input::Key(40)));
        assert!(v.input(&mut p, Input::Key(37)));
        assert!(v.input(&mut p, Input::Click(860, 525)));
        assert_eq!(Profile::load(path)?.label(1), "Çeyrek");
        assert!(!v.input(&mut p, Input::Key(27)));
        Ok(())
    }
}
