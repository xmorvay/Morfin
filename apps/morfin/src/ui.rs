//! A fixed-size Vulkan window. Cache the landscape and its blurred glass layer.
use crate::profile::{Profile, ROWS};
use ab_glyph::{Font, FontRef, ScaleFont, point};
use morfin_vk::{brand, vk::win_surface::Input};
use std::path::PathBuf;

type Color = [u8; 3];
const WHITE: Color = [255, 251, 246];
const MUTED: Color = [213, 205, 214];
const RED: Color = [226, 25, 56];
const ROSE: Color = [255, 119, 127];
const TOP: i32 = 108;
const STEP: i32 = 44;

#[derive(Clone, Copy)]
struct Area(i32, i32, i32, i32);
impl Area {
    fn contains(self, x: i32, y: i32) -> bool {
        (self.0..self.0 + self.2).contains(&x) && (self.1..self.1 + self.3).contains(&y)
    }
}
const HOME: Area = Area(710, 24, 86, 42);
const SETTINGS: Area = Area(798, 24, 119, 42);
const PRIMARY: Area = Area(45, 337, 199, 54);
const FOLDER: Area = Area(257, 337, 54, 54);
const SAVE: Area = Area(727, 468, 165, 44);
const RENDERER: Area = Area(663, 456, 249, 85);

#[derive(Debug, PartialEq)]
pub enum Action {
    Redraw,
    Browse,
    Play,
    Close,
}

pub struct View {
    width: i32,
    height: i32,
    pixels: Vec<u8>,
    background: Vec<u8>,
    blur: Vec<u8>,
    bold: FontRef<'static>,
    regular: FontRef<'static>,
    logo: image::RgbaImage,
    gpu: String,
    memory: String,
    pub folder: Option<PathBuf>,
    pub settings: bool,
    pub status: Option<&'static str>,
}

fn landscape(w: u32, h: u32) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    use image::imageops::{FilterType, blur, resize};
    use resvg::{tiny_skia, usvg};
    let svg = usvg::Tree::from_data(
        include_bytes!("../../../ast/coast.svg"),
        &usvg::Options::default(),
    )?;
    let mut canvas =
        tiny_skia::Pixmap::new(w, h).ok_or_else(|| anyhow::anyhow!("Invalid surface"))?;
    resvg::render(
        &svg,
        tiny_skia::Transform::from_scale(w as f32 / 960., h as f32 / 580.),
        &mut canvas.as_mut(),
    );
    let mut bytes = canvas.take();
    for p in bytes.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    let image = image::RgbaImage::from_raw(w, h, bytes).unwrap();
    let small = resize(&image, w / 6, h / 6, FilterType::Triangle);
    let glass = resize(&blur(&small, 3.), w, h, FilterType::Triangle);
    Ok((image.into_raw(), glass.into_raw()))
}

impl View {
    pub fn new(
        size: (u32, u32),
        gpu: &str,
        heap: Option<u64>,
        folder: Option<PathBuf>,
        settings: bool,
    ) -> anyhow::Result<Self> {
        let (w, h) = size;
        anyhow::ensure!(w >= 928 && h >= 560, "Window is too small ({w} x {h})");
        let (background, blur) = landscape(w, h)?;
        let logo = image::load_from_memory(brand::LOGO)?
            .resize(48, 48, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        Ok(Self {
            width: w as i32,
            height: h as i32,
            pixels: background.clone(),
            background,
            blur,
            logo,
            bold: FontRef::try_from_slice(include_bytes!(
                "../../../ast/fonts/inter/Inter-Bold.ttf"
            ))?,
            regular: FontRef::try_from_slice(include_bytes!(
                "../../../ast/fonts/inter/Inter-Medium.ttf"
            ))?,
            gpu: gpu
                .trim_start_matches("NVIDIA GeForce ")
                .trim_start_matches("AMD Radeon ")
                .chars()
                .take(30)
                .collect(),
            memory: heap.map_or_else(
                || "Unavailable".into(),
                |bytes| format!("{:.1} GiB", bytes as f64 / 1073741824.),
            ),
            folder,
            settings,
            status: None,
        })
    }
    fn panel(&mut self, area: Area, radius: i32, color: Color, opacity: f32, glass: bool) {
        let Area(x, y, w, h) = area;
        for j in 0..h {
            for i in 0..w {
                let dx = (radius - i.min(w - 1 - i)).max(0) as f32;
                let dy = (radius - j.min(h - 1 - j)).max(0) as f32;
                let coverage = (radius as f32 + 0.5 - dx.hypot(dy)).clamp(0., 1.);
                let at = (((y + j) * self.width + x + i) * 4) as usize;
                let edge = glass && dx.hypot(dy) > radius as f32 - 1.25;
                for (k, c) in color.iter().rev().enumerate() {
                    let old = f32::from(self.pixels[at + k]);
                    let base = if glass {
                        f32::from(self.blur[at + k])
                    } else {
                        old
                    };
                    let mut value = base + (f32::from(*c) - base) * opacity;
                    if edge {
                        value += (255. - value) * 0.17;
                    }
                    self.pixels[at + k] = (old + (value - old) * coverage).round() as u8;
                }
            }
        }
    }
    fn mark(&mut self) {
        for (x, y, p) in self.logo.enumerate_pixels() {
            let at = (((y + 21) * self.width as u32 + x + 39) * 4) as usize;
            for (k, c) in [p[2], p[1], p[0]].into_iter().enumerate() {
                let a = u16::from(p[3]);
                self.pixels[at + k] =
                    ((u16::from(c) * a + u16::from(self.pixels[at + k]) * (255 - a) + 127) / 255)
                        as u8;
            }
        }
    }
    fn center(&mut self, area: Area, size: f32, color: Color, text: &str) {
        let scale = self.bold.as_scaled(size * 1.21);
        let length: f32 = text
            .chars()
            .map(|ch| scale.h_advance(scale.glyph_id(ch)))
            .sum();
        self.text(
            area.0 + (area.2 - length.round() as i32) / 2,
            area.1 + (area.3 - (size * 1.21) as i32) / 2,
            size,
            color,
            true,
            text,
        );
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

    fn save(&mut self, p: &mut Profile) -> bool {
        match p.save() {
            Ok(()) => {
                self.status = Some("Settings saved");
                true
            }
            Err(err) => {
                eprintln!("config.toml: {err:#}");
                self.status = Some("Could not save config.toml. Check the file and try again.");
                false
            }
        }
    }
    fn play(&mut self, p: &mut Profile) -> Action {
        if self.folder.is_none() {
            Action::Browse
        } else if self.save(p) {
            Action::Play
        } else {
            Action::Redraw
        }
    }
    pub fn input(&mut self, p: &mut Profile, event: Input) -> Action {
        self.status = None;
        match event {
            Input::Key(27) if self.settings => self.settings = false,
            Input::Key(27) => return Action::Close,
            Input::Key(9) => self.settings = !self.settings,
            Input::Click(x, y) if HOME.contains(x, y) => self.settings = false,
            Input::Click(x, y) if SETTINGS.contains(x, y) => self.settings = true,
            Input::Key(38) if self.settings => p.navigate(-1),
            Input::Key(40) if self.settings => p.navigate(1),
            Input::Key(37) if self.settings => p.adjust(-1),
            Input::Key(39) if self.settings => p.adjust(1),
            Input::Key(13) if self.settings => {
                self.save(p);
            }
            Input::Key(13) => return self.play(p),
            Input::Key(79) if !self.settings => return Action::Browse,
            Input::Click(x, y) if self.settings => {
                if SAVE.contains(x, y) {
                    self.save(p);
                } else if (391..895).contains(&x)
                    && (TOP..TOP + STEP * ROWS.len() as i32).contains(&y)
                {
                    p.row = ((y - TOP) / STEP) as usize;
                    if x >= 694 {
                        p.adjust(if x < 749 { -1 } else { 1 });
                    }
                }
            }
            Input::Click(x, y) if PRIMARY.contains(x, y) => return self.play(p),
            Input::Click(x, y) if FOLDER.contains(x, y) && self.folder.is_some() => {
                return Action::Browse;
            }
            Input::Click(x, y) if RENDERER.contains(x, y) => {
                p.row = ROWS.len() - 1;
                self.settings = true;
            }
            _ => {}
        }
        Action::Redraw
    }
    fn preferences(&mut self, p: &Profile) {
        self.panel(Area(369, 87, 549, 446), 20, [18, 15, 30], 0.73, true);
        self.text(45, 198, 15., ROSE, true, "MORFIN   /   WINDOWS");
        self.text(43, 225, 52., WHITE, true, "Settings");
        self.text(
            46,
            300,
            14.,
            MUTED,
            false,
            "Use the arrow keys or click a value.",
        );
        self.text(46, 326, 14., MUTED, false, "Esc returns to Home.");
        for (i, f) in ROWS.iter().enumerate() {
            let y = TOP + i as i32 * STEP;
            let active = p.row == i;
            if active {
                self.panel(Area(391, y, 504, STEP), 10, WHITE, 0.12, false);
            }
            self.text(407, y + 13, 15., WHITE, active, f.label);
            let value = p.label(i);
            if value != "Custom" {
                self.center(
                    Area(694, y, 39, STEP),
                    21.,
                    if active { ROSE } else { MUTED },
                    "‹",
                );
                self.center(
                    Area(853, y, 39, STEP),
                    21.,
                    if active { ROSE } else { MUTED },
                    "›",
                );
            }
            self.center(Area(732, y, 121, STEP), 14., WHITE, value);
        }
        self.text(
            407,
            430,
            13.,
            MUTED,
            false,
            self.status.unwrap_or(ROWS[p.row].help),
        );
        self.panel(SAVE, 12, RED, 1., false);
        self.center(SAVE, 14., WHITE, "Save settings");
        if p.changed() {
            self.text(407, 482, 13., ROSE, true, "Unsaved changes");
        }
    }
    fn home(&mut self, p: &Profile) {
        self.text(46, 154, 14., ROSE, true, "WINDOWS     /     1.0.2.1");
        self.text(42, 181, 56., WHITE, true, "Grand Theft");
        self.text(42, 241, 56., WHITE, true, "Auto VI");
        self.panel(PRIMARY, 14, RED, 1., false);
        if self.folder.is_some() {
            for i in 0..15 {
                self.panel(
                    Area(112, 356 + i, 11 - ((i - 7_i32).abs() * 10 / 7), 1),
                    1,
                    WHITE,
                    1.,
                    false,
                );
            }
            self.center(Area(135, 337, 45, 54), 18., WHITE, "Play");
            self.panel(FOLDER, 14, [33, 18, 37], 0.55, true);
            for a in [
                Area(273, 356, 9, 2),
                Area(273, 357, 2, 15),
                Area(293, 359, 2, 13),
                Area(274, 371, 20, 2),
                Area(283, 359, 12, 2),
                Area(281, 357, 3, 3),
            ] {
                self.panel(a, 1, WHITE, 1., false);
            }
        } else {
            self.center(PRIMARY, 16., WHITE, "Select game folder");
        }
        if let Some(msg) = self.status {
            self.text(46, 406, 13., MUTED, false, msg);
        } else if let Some(folder) = &self.folder {
            let dir = folder.to_string_lossy();
            let tail = dir.chars().count().saturating_sub(53);
            let display = if tail > 0 {
                format!("…{}", dir.chars().skip(tail).collect::<String>())
            } else {
                dir.to_string()
            };
            self.text(46, 406, 13., MUTED, false, &display);
        }
        self.panel(Area(43, 456, 874, 85), 18, [21, 15, 32], 0.60, true);
        let renderer = match p.render_path() {
            (false, _) => "D3D12",
            (true, None) => "Vulkan compose",
            _ => "Vulkan + D3D12",
        };
        for (x, title, value) in [
            (69, "GRAPHICS", self.gpu.clone()),
            (460, "VIDEO MEMORY", self.memory.clone()),
            (686, "RENDERER", renderer.to_string()),
        ] {
            self.text(x, 476, 11., MUTED, true, title);
            self.text(x, 499, 16., WHITE, true, &value);
        }
        for x in [431, 657] {
            self.panel(Area(x, 477, 1, 43), 1, WHITE, 0.17, false);
        }
        self.text(874, 484, 21., WHITE, true, "›");
    }
    pub fn render(&mut self, p: &Profile) -> &[u8] {
        self.pixels.copy_from_slice(&self.background);
        self.mark();
        self.text(95, 31, 23., WHITE, true, "Morfin");
        self.text(185, 39, 12., MUTED, false, env!("CARGO_PKG_VERSION"));
        for (area, label, active) in [
            (HOME, "Home", !self.settings),
            (SETTINGS, "Settings", self.settings),
        ] {
            if active {
                self.panel(area, 21, [68, 44, 68], 0.64, true);
            }
            self.center(area, 15., if active { WHITE } else { MUTED }, label);
        }
        if self.settings {
            self.preferences(p);
        } else {
            self.home(p);
        }
        &self.pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigate_edit_save_launch() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config.toml");
        let mut p = Profile::load(path.clone())?;
        let mut v = View::new((960, 580), "Test GPU", Some(12 << 30), None, false)?;
        let home = v.render(&p).to_vec();
        assert_eq!(home.len(), 960 * 580 * 4);
        assert_eq!(v.input(&mut p, Input::Key(13)), Action::Browse);
        v.input(&mut p, Input::Click(850, 40));
        assert_ne!(home, v.render(&p));
        v.input(&mut p, Input::Click(881, 121));
        assert_eq!(p.label(0), "2×");
        assert!(!path.exists());
        v.input(&mut p, Input::Key(40));
        v.input(&mut p, Input::Key(37));
        v.input(&mut p, Input::Click(800, 485));
        assert_eq!(Profile::load(path.clone())?.label(1), "Quarter");
        assert_eq!(v.input(&mut p, Input::Key(27)), Action::Redraw);
        v.folder = Some(temp.path().into());
        assert_eq!(v.render(&p).len(), home.len());
        assert_eq!(v.input(&mut p, Input::Click(275, 364)), Action::Browse);
        v.input(&mut p, Input::Click(730, 487));
        v.input(&mut p, Input::Key(39));
        v.input(&mut p, Input::Key(9));
        assert_eq!(v.input(&mut p, Input::Click(120, 358)), Action::Play);
        assert_eq!(
            Profile::load(path)?.value("launcher.renderer"),
            Some("d3d12")
        );
        assert_eq!(v.input(&mut p, Input::Key(27)), Action::Close);
        Ok(())
    }
}
