//! CPU compositing keeps the launcher independent of the game's renderer.
use crate::{
    Renderer,
    options::{Options, TABS, Tab},
};
use ab_glyph::{Font, FontRef, ScaleFont, VariableFont, point};
use anyhow::Result;
use resvg::{tiny_skia, usvg};
use std::path::Path;
pub const W: i32 = 840;
pub const H: i32 = 480;
type Color = [u8; 3];
const WHITE: Color = [253, 250, 255];
const PALE: Color = [220, 210, 239];
const INK: Color = [34, 17, 60];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Browse,
    Play,
    Toggle,
    Vulkan,
    Dx12,
    Select(Tab),
    Adjust(usize, isize),
}
#[derive(Clone, Copy)]
struct Box2(i32, i32, i32, i32, i32);
impl Box2 {
    fn distance(self, x: i32, y: i32) -> f32 {
        let Self(l, t, w, h, r) = self;
        let dx = (x as f32 + 0.5 - l as f32 - w as f32 / 2.).abs() - w as f32 / 2. + r as f32;
        let dy = (y as f32 + 0.5 - t as f32 - h as f32 / 2.).abs() - h as f32 / 2. + r as f32;
        (dx.max(0.).powi(2) + dy.max(0.).powi(2)).sqrt() + dx.max(dy).min(0.) - r as f32
    }
    fn contains(self, x: i32, y: i32) -> bool {
        self.distance(x, y) <= 0.
    }
}
const GEAR: Box2 = Box2(763, 25, 48, 48, 24);
const DOCK: Box2 = Box2(26, 356, 788, 98, 31);
const FOLDER: Box2 = Box2(46, 379, 52, 52, 18);
const PLAY: Box2 = Box2(619, 374, 176, 62, 21);
const SHEET: Box2 = Box2(150, 32, 540, 416, 30);
const CLOSE: Box2 = Box2(626, 49, 40, 40, 20);
fn tab_box(i: usize) -> Box2 {
    Box2(182 + i as i32 * 119, 108, 119, 36, 12)
}
fn row_box(i: usize) -> Box2 {
    Box2(436, 162 + i as i32 * 44, 226, 37, 12)
}
const PICK: Box2 = Box2(178, 209, 484, 60, 15);
const VK: Box2 = Box2(182, 343, 238, 50, 12);
const DX: Box2 = Box2(420, 343, 238, 50, 12);
pub fn hit(x: i32, y: i32, settings: Option<Tab>) -> Option<Action> {
    if let Some(tab) = settings {
        if CLOSE.contains(x, y) || !SHEET.contains(x, y) {
            return Some(Action::Toggle);
        }
        for (i, (t, _)) in TABS.iter().enumerate() {
            if tab_box(i).contains(x, y) {
                return Some(Action::Select(*t));
            }
        }
        if tab == Tab::General {
            return [
                (PICK, Action::Browse),
                (VK, Action::Vulkan),
                (DX, Action::Dx12),
            ]
            .into_iter()
            .find_map(|(area, action)| area.contains(x, y).then_some(action));
        }
        for i in 0..6 {
            let area = row_box(i);
            if area.contains(x, y) {
                return Some(Action::Adjust(
                    i,
                    if x < area.0 + area.2 / 2 { -1 } else { 1 },
                ));
            }
        }
        return None;
    }
    if GEAR.contains(x, y) {
        Some(Action::Toggle)
    } else if PLAY.contains(x, y) {
        Some(Action::Play)
    } else if DOCK.contains(x, y) && x < 599 {
        Some(Action::Browse)
    } else {
        None
    }
}
fn mix(a: Color, b: Color, t: f32) -> Color {
    std::array::from_fn(|k| {
        (a[k] as f32 + (b[k] as f32 - a[k] as f32) * t.clamp(0., 1.)).round() as u8
    })
}
fn read(bytes: &[u8], at: usize) -> Color {
    [bytes[at + 2], bytes[at + 1], bytes[at]]
}
fn put(bytes: &mut [u8], at: usize, c: Color) {
    bytes[at..at + 4].copy_from_slice(&[c[2], c[1], c[0], 255]);
}
fn offset(x: i32, y: i32) -> usize {
    ((y * W + x) * 4) as usize
}

fn coast() -> Result<(Vec<u8>, Vec<u8>)> {
    use image::imageops::{FilterType, blur, resize};
    let svg = usvg::Tree::from_data(
        include_bytes!("../../../ast/coast.svg"),
        &usvg::Options::default(),
    )?;
    let mut img = tiny_skia::Pixmap::new(W as u32, H as u32).unwrap();
    resvg::render(
        &svg,
        tiny_skia::Transform::from_scale(W as f32 / 960., H as f32 / 580.),
        &mut img.as_mut(),
    );
    let mut data = img.take();
    for (i, px) in data.chunks_exact_mut(4).enumerate() {
        px.swap(0, 2);
        let (x, y) = ((i % W as usize) as f32, (i / W as usize) as f32);
        let n = (i as u32)
            .wrapping_mul(2654435761)
            .rotate_left(11)
            .wrapping_mul(2246822519);
        let stars = if n % 937 < 2 && y < 175. {
            (1. - y / 175.) * 0.7
        } else {
            0.
        };
        let light =
            ((1. - ((x - 501.) / 340.).powi(2) - ((y - 180.) / 220.).powi(2)).max(0.)).powi(3);
        let c = mix(read(px, 0), [248, 140, 255], light * 0.11);
        put(px, 0, mix(c, WHITE, stars));
    }
    let full = image::RgbaImage::from_raw(W as u32, H as u32, data).unwrap();
    let small = resize(&full, W as u32 / 5, H as u32 / 5, FilterType::Triangle);
    let soft = resize(&blur(&small, 3.6), W as u32, H as u32, FilterType::Triangle);
    Ok((full.into_raw(), soft.into_raw()))
}
#[derive(Clone, Copy)]
enum Surface {
    Glass,
    Inset,
    Button,
    Selected,
}
pub struct View {
    title: FontRef<'static>,
    body: FontRef<'static>,
    strong: FontRef<'static>,
    artwork: Vec<u8>,
    blur: Vec<u8>,
    pub pixels: Vec<u8>,
    pub settings: Option<Tab>,
    pub options: Options,
    pub focus: Option<usize>,
}
impl View {
    pub fn new() -> Result<Self> {
        let mut title =
            FontRef::try_from_slice(include_bytes!("../../../ast/fonts/oswald/oswald.ttf"))?;
        let mut body =
            FontRef::try_from_slice(include_bytes!("../../../ast/fonts/monasans/monasans.ttf"))?;
        let mut strong = body.clone();
        title.set_variation(b"wght", 560.);
        body.set_variation(b"wght", 505.);
        strong.set_variation(b"wght", 705.);
        let (artwork, blur) = coast()?;
        Ok(Self {
            title,
            body,
            strong,
            pixels: artwork.clone(),
            artwork,
            blur,
            settings: None,
            options: Options::default(),
            focus: None,
        })
    }
    fn panel(&mut self, area: Box2, surface: Surface, hot: bool) {
        let Box2(l, t, w, h, _) = area;
        for y in t - 6..t + h + 10 {
            for x in l - 6..l + w + 6 {
                let d = area.distance(x, y);
                if d > 9. {
                    continue;
                }
                let (u, v) = ((x - l) as f32 / w as f32, (y - t) as f32 / h as f32);
                let at = offset(x, y);
                let orig = read(&self.pixels, at);
                let shadow = (1. - area.distance(x, y - 4).max(0.) / 7.).clamp(0., 1.);
                let base = mix(orig, [11, 4, 33], 0.31 * shadow);
                let mut c = match surface {
                    Surface::Glass => {
                        // Sample a displaced copy of the scene near the rim, under the frosted tint.
                        let bend = (1. + d.min(0.) / 13.).max(0.).powi(2);
                        let sx =
                            (x as f32 + (0.5 - u) * bend * 24.).clamp(0., W as f32 - 1.) as i32;
                        let sy =
                            (y as f32 + (0.5 - v) * bend * 30.).clamp(0., H as f32 - 1.) as i32;
                        let sample = offset(sx, sy);
                        let scene = mix(
                            read(&self.blur, sample),
                            read(&self.artwork, sample),
                            0.28 * bend,
                        );
                        let tint = mix([61, 41, 99], [28, 15, 57], v);
                        let material = mix(scene, tint, if area.2 > 300 { 0.60 } else { 0.35 });
                        mix(
                            material,
                            [227, 202, 255],
                            0.07 + 0.1 * (1. - u) * (1. - v) + bend * 0.09,
                        )
                    }
                    Surface::Inset => mix(orig, [6, 2, 27], 0.37),
                    Surface::Selected => mix([244, 232, 255], [205, 178, 255], v),
                    Surface::Button => {
                        let glow = ((1. - (u - 0.16).abs() * 1.9).max(0.) * (1. - v)).max(0.);
                        mix(
                            mix([227, 203, 255], [174, 133, 255], v),
                            [255, 246, 255],
                            glow * 0.87,
                        )
                    }
                };
                if hot {
                    c = mix(c, WHITE, 0.17);
                }
                let shine = 0.18 + 0.39 * (u + v - 1.).abs() + 0.19 * (1. - v);
                let edge = (1.35 + d).clamp(0., 1.)
                    * if matches!(surface, Surface::Inset) {
                        0.18
                    } else {
                        shine
                    };
                c = mix(c, [253, 240, 255], edge);
                put(&mut self.pixels, at, mix(base, c, 0.5 - d));
            }
        }
    }
    fn width(&self, s: &str, size: f32) -> i32 {
        let f = self.body.as_scaled(size * 1.21);
        s.chars()
            .map(|x| f.h_advance(f.glyph_id(x)))
            .sum::<f32>()
            .ceil() as i32
    }
    fn text(&mut self, x: i32, y: i32, size: f32, color: [u8; 3], s: &str) {
        let headline = size > 36. || s == "PLAY";
        let font = if headline {
            &self.title
        } else if size >= 18. {
            &self.strong
        } else {
            &self.body
        };
        let f = font.as_scaled(size * 1.21);
        let mut pos = point(x as f32, y as f32 + f.ascent());
        let mut prev = None;
        for ch in s.chars() {
            let mut g = f.scaled_glyph(ch);
            if let Some(id) = prev {
                pos.x += f.kern(id, g.id);
            }
            prev = Some(g.id);
            g.position = pos;
            pos.x += f.h_advance(g.id)
                - if s == "PLAY" {
                    -0.6
                } else if headline {
                    0.5
                } else {
                    0.
                };
            if let Some(outline) = font.outline_glyph(g) {
                let b = outline.px_bounds();
                outline.draw(|i, j, a| {
                    let x = b.min.x as i32 + i as i32;
                    let y = b.min.y as i32 + j as i32;
                    if !(0..W).contains(&x) || !(0..H).contains(&y) {
                        return;
                    }
                    let idx = ((y * W + x) * 4) as usize;
                    for k in 0..3 {
                        let old = self.pixels[idx + 2 - k] as f32;
                        self.pixels[idx + 2 - k] =
                            (old + (color[k] as f32 - old) * a).round() as u8;
                    }
                });
            }
        }
    }
    fn icon(&mut self, name: &str, x: i32, y: i32, size: u32) {
        let path = match name {
            "folder" => {
                r#"<path d="M2.5 7V5a2 2 0 012-2H9l3 3h7.5a2 2 0 012 2v10a2 2 0 01-2 2h-15a2 2 0 01-2-2zM3 9h18"/>"#
            }
            "left" => r#"<path d="M15 6l-6 6 6 6"/>"#,
            "gear" => {
                r#"<path d="M10 2h4l.7 2.5 2.1 1.2 2.5-.6 2 3.5-1.9 1.9v3l1.9 1.9-2 3.5-2.5-.6-2.1 1.2L14 22h-4l-.7-2.5-2.1-1.2-2.5.6-2-3.5 1.9-1.9v-3L2.7 8.6l2-3.5 2.5.6 2.1-1.2z"/><circle cx="12" cy="12" r="3.5"/>"#
            }
            "x" => r#"<path d="M6 6l12 12M6 18L18 6"/>"#,
            "play" => {
                r##"<path fill="#22113c" stroke="none" d="M5 4c0-1.7 1.7-2.3 3-1.5l13 8c1.1.7 1.1 2.3 0 3l-13 8c-1.3.8-3 .2-3-1.5z"/>"##
            }
            _ => r#"<path d="M9 6l6 6-6 6"/>"#,
        };
        let source = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" fill="none" stroke="white" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">{path}</svg>"#
        );
        let tree = usvg::Tree::from_str(&source, &usvg::Options::default())
            .expect("built-in launcher icon");
        let mut pix = tiny_skia::Pixmap::new(size, size).unwrap();
        let scale = size as f32 / 24.;
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut pix.as_mut(),
        );
        for (i, px) in pix.pixels().iter().enumerate() {
            let at = offset(x + i as i32 % size as i32, y + i as i32 / size as i32);
            let old = read(&self.pixels, at);
            let blended = mix(
                old,
                if name == "play" { INK } else { WHITE },
                px.alpha() as f32 / 255.,
            );
            put(&mut self.pixels, at, blended);
        }
    }
    fn short_path(&self, folder: Option<&Path>, max: i32, size: f32) -> String {
        let Some(path) = folder else {
            return "Choose game folder".into();
        };
        let text = path.to_string_lossy();
        if self.width(&text, size) <= max {
            return text.into_owned();
        }
        let mut suffix = text.as_ref();
        let mut len = self.width("…", size);
        let f = self.body.as_scaled(size * 1.21);
        for (i, ch) in text.char_indices().rev() {
            len += f.h_advance(f.glyph_id(ch)).ceil() as i32;
            if len > max {
                break;
            }
            suffix = &text[i..];
        }
        format!("…{suffix}")
    }
    fn prefs(
        &mut self,
        mode: Renderer,
        folder: Option<&Path>,
        status: Option<&str>,
        hover: Option<Action>,
    ) {
        for i in (0..self.pixels.len()).step_by(4) {
            let scene = mix(read(&self.artwork, i), read(&self.blur, i), 0.66);
            put(&mut self.pixels, i, mix(scene, [11, 6, 30], 0.49));
        }
        let tab = self.settings.expect("settings tab");
        let pane = SHEET;
        let top = pane.1;
        self.panel(pane, Surface::Glass, false);
        self.text(178, top + 19, 26., WHITE, "Settings");
        let exit = CLOSE;
        self.panel(exit, Surface::Inset, hover == Some(Action::Toggle));
        self.icon("x", exit.0 + 10, exit.1 + 10, 20);
        self.panel(Box2(178, top + 72, 484, 44, 16), Surface::Inset, false);
        for (i, (t, name)) in TABS.into_iter().enumerate() {
            let area = tab_box(i);
            let active = t == tab;
            let hot = hover == Some(Action::Select(t));
            if active {
                self.panel(area, Surface::Selected, false);
            }
            self.text(
                area.0 + (area.2 - self.width(name, 16.)) / 2,
                area.1 + 8,
                16.,
                if active {
                    INK
                } else if hot {
                    WHITE
                } else {
                    PALE
                },
                name,
            );
        }
        if let Some(msg) = status {
            self.text(313, top + 28, 13., [255, 210, 222], msg);
        }
        if tab != Tab::General {
            if self.options.rows.is_empty() {
                self.text(
                    178,
                    top + 160,
                    16.,
                    PALE,
                    "No editable settings for this profile.",
                );
            }
            for i in 0..self.options.rows.len() {
                let area = row_box(i);
                let row = &self.options.rows[i];
                let name = row.label;
                let locked = row.locked;
                let value = if locked {
                    "Override".to_owned()
                } else {
                    row.value()
                };
                let hot =
                    matches!(hover,Some(Action::Adjust(n,_)) if n==i) || self.focus == Some(i);
                let color = if locked { PALE } else { WHITE };
                self.text(180, area.1 + 8, 16.5, color, name);
                self.panel(area, Surface::Inset, !locked && hot);
                if !locked {
                    self.icon("left", area.0 + 9, area.1 + 9, 19);
                    self.icon("arrow", area.0 + area.2 - 28, area.1 + 9, 19);
                }
                self.text(
                    area.0 + (area.2 - self.width(&value, 16.)) / 2,
                    area.1 + 8,
                    16.,
                    color,
                    &value,
                );
            }
            return;
        }
        self.text(180, 176, 17., PALE, "Game folder");
        self.panel(PICK, Surface::Inset, hover == Some(Action::Browse));
        self.icon("folder", 196, 228, 22);
        self.text(235, 229, 16., WHITE, &self.short_path(folder, 375, 16.));
        self.icon("arrow", 628, 230, 18);
        self.text(180, 306, 17., PALE, "Renderer");
        self.panel(Box2(178, 339, 484, 58, 16), Surface::Inset, false);
        for (area, action, renderer) in [
            (VK, Action::Vulkan, Renderer::Vulkan),
            (DX, Action::Dx12, Renderer::Dx12),
        ] {
            let active = mode == renderer;
            let name = renderer.label();
            if active || hover == Some(action) {
                self.panel(
                    area,
                    if active {
                        Surface::Selected
                    } else {
                        Surface::Glass
                    },
                    hover == Some(action),
                );
            }
            self.text(
                area.0 + (area.2 - self.width(name, 16.)) / 2,
                area.1 + 15,
                16.,
                if active { INK } else { WHITE },
                name,
            );
        }
    }
    pub fn render(
        &mut self,
        mode: Renderer,
        folder: Option<&Path>,
        status: Option<&str>,
        hover: Option<Action>,
    ) {
        if self.settings.is_some() {
            self.prefs(mode, folder, status, hover);
            return;
        }
        self.pixels.copy_from_slice(&self.artwork);
        self.text(35, 14, 49., WHITE, "MORFIN");
        self.panel(GEAR, Surface::Glass, hover == Some(Action::Toggle));
        self.icon("gear", 775, 37, 24);
        self.panel(DOCK, Surface::Glass, false);
        self.panel(FOLDER, Surface::Glass, hover == Some(Action::Browse));
        self.icon("folder", 60, 393, 24);
        self.text(117, 382, 19., WHITE, &self.short_path(folder, 430, 19.));
        self.text(
            118,
            410,
            15.,
            if status.is_some() {
                [255, 190, 203]
            } else {
                PALE
            },
            status.unwrap_or(mode.label()),
        );
        self.icon("arrow", 565, 395, 19);
        self.panel(PLAY, Surface::Button, hover == Some(Action::Play));
        self.icon("play", 669, 394, 22);
        self.text(703, 386, 27., INK, "PLAY");
    }
}

pub fn snapshot(path: &Path, settings: Option<Tab>) -> Result<()> {
    let mut view = View::new()?;
    view.settings = settings;
    if let Some(tab) = settings {
        view.options = Options::load(tab, None)?;
    }
    view.render(Renderer::Vulkan, None, None, None);
    for px in view.pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let file = std::fs::File::create_new(path)?;
    image::write_buffer_with_format(
        &mut std::io::BufWriter::new(file),
        &view.pixels,
        W as u32,
        H as u32,
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clicks_are_scoped_to_the_active_screen() {
        assert_eq!(hit(784, 49, None), Some(Action::Toggle));
        assert_eq!(hit(684, 410, None), Some(Action::Play));
        assert_eq!(hit(52, 416, None), Some(Action::Browse));
        assert_eq!(hit(820, 394, None), None);
        let general = Some(Tab::General);
        assert_eq!(hit(724, 410, general), Some(Action::Toggle));
        assert_eq!(hit(503, 348, general), Some(Action::Dx12));
        assert_eq!(hit(263, 348, general), Some(Action::Vulkan));
        assert_eq!(hit(244, 251, general), Some(Action::Browse));
        assert_eq!(hit(341, 126, general), Some(Action::Select(Tab::Graphics)));
        for (tab, _) in TABS.into_iter().skip(1) {
            for i in 0..6 {
                let Box2(x, y, w, _, _) = row_box(i);
                assert_eq!(hit(x + 16, y + 16, Some(tab)), Some(Action::Adjust(i, -1)));
                assert_eq!(
                    hit(x + w - 16, y + 16, Some(tab)),
                    Some(Action::Adjust(i, 1))
                );
            }
        }
    }
    #[test]
    fn surfaces_keep_the_same_address_and_handle_long_paths() {
        let mut view = View::new().unwrap();
        let allocation = view.pixels.as_ptr();
        view.render(Renderer::Vulkan, None, None, None);
        let original = view.pixels.clone();
        view.render(Renderer::Dx12, None, None, None);
        assert_ne!(original, view.pixels);
        let long = "D:/İstanbul/".repeat(500);
        for screen in [
            Some(Tab::General),
            Some(Tab::Graphics),
            Some(Tab::Display),
            Some(Tab::Controls),
            None,
        ] {
            if let Some(tab) = screen {
                view.options = Options::load(tab, None).unwrap();
            }
            view.settings = screen;
            view.render(
                Renderer::Vulkan,
                Some(Path::new(&long)),
                None,
                Some(Action::Browse),
            );
            assert_ne!(original, view.pixels);
            assert_eq!(view.pixels.as_ptr(), allocation);
        }
    }
}
