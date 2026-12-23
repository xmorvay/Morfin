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
const SCARLET: Color = [255, 80, 68];
const CORAL: Color = [255, 151, 134];
const WHITE: Color = [255, 248, 245];
const PALE: Color = [242, 199, 192];
const INK: Color = [53, 9, 11];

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
#[derive(Clone, Copy, PartialEq, Eq)]
struct Box2(i32, i32, i32, i32, i32);
impl Box2 {
    fn distance(self, x: i32, y: i32) -> f32 {
        self.distance_at(x as f32, y)
    }
    fn distance_at(self, x: f32, y: i32) -> f32 {
        let Self(l, t, w, h, r) = self;
        let dx = (x + 0.5 - l as f32 - w as f32 / 2.).abs() - w as f32 / 2. + r as f32;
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
pub fn tab_index(t: Tab) -> f32 {
    TABS.iter().position(|(v, _)| *v == t).unwrap() as f32
}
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
/// the design uses 840 × 480 points. scale glyphs and paths before rasterizing,
/// with independent anchors for the header, bottom dock and settings sheet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub w: i32,
    pub h: i32,
    pub scale: f32,
}
#[derive(Clone, Copy)]
enum Anchor {
    Left,
    Right,
    Center,
    Bottom,
}
impl Layout {
    pub fn fit(width: i32, height: i32) -> Self {
        // bound the backing store on very large multi-monitor desktops.
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        let ratio = (9_000_000.0 / (w * h)).sqrt().min(1.);
        let w = (w * ratio).round().max(1.) as i32;
        let h = (h * ratio).round().max(1.) as i32;
        let fit = (w as f32 / W as f32).min(h as f32 / H as f32);
        Self {
            w,
            h,
            scale: fit.min(fit.powf(0.70)),
        }
    }
    fn origin(self, anchor: Anchor) -> (i32, i32) {
        let free_x = self.w - self.px(W);
        let free_y = self.h - self.px(H);
        match anchor {
            Anchor::Left => (0, 0),
            Anchor::Right => (free_x, 0),
            Anchor::Center => (free_x / 2, free_y / 2),
            Anchor::Bottom => (free_x / 2, free_y),
        }
    }
    pub fn px(self, n: i32) -> i32 {
        (n as f32 * self.scale).round() as i32
    }
    fn point(self, anchor: Anchor, x: i32, y: i32) -> (i32, i32) {
        let (dx, dy) = self.origin(anchor);
        (dx + self.px(x), dy + self.px(y))
    }
    fn rect(self, anchor: Anchor, b: Box2) -> Box2 {
        let (x, y) = self.point(anchor, b.0, b.1);
        Box2(x, y, self.px(b.2).max(1), self.px(b.3).max(1), self.px(b.4))
    }
    pub fn hit(self, x: i32, y: i32, tab: Option<Tab>) -> Option<Action> {
        let logical = |anchor| {
            let (dx, dy) = self.origin(anchor);
            let coord = |p: i32| ((p as f32 + 0.5) / self.scale).floor() as i32;
            hit(coord(x - dx), coord(y - dy), tab)
        };
        if tab.is_some() {
            return logical(Anchor::Center);
        }
        logical(Anchor::Right)
            .filter(|a| matches!(a, Action::Toggle))
            .or_else(|| {
                logical(Anchor::Bottom).filter(|a| matches!(a, Action::Browse | Action::Play))
            })
    }
    pub fn sheet_rows(self) -> (i32, i32) {
        let y = self.rect(Anchor::Center, SHEET).1;
        (y - self.px(7), y + self.px(SHEET.3 + 10))
    }
    pub fn tab_rows(self) -> (i32, i32) {
        let y = self.origin(Anchor::Center).1;
        (y + self.px(100), y + self.px(154))
    }
    fn offset(self, x: i32, y: i32) -> usize {
        ((y * self.w + x) * 4) as usize
    }
}

fn coast(layout: Layout) -> Result<(Vec<u8>, Vec<u8>)> {
    use image::imageops::blur;
    let svg = usvg::Tree::from_data(
        include_bytes!("../../../ast/coast.svg"),
        &usvg::Options::default(),
    )?;
    let (w, h) = (layout.w as u32, layout.h as u32);
    let mut img =
        tiny_skia::Pixmap::new(w, h).ok_or_else(|| anyhow::anyhow!("Invalid window size"))?;
    let zoom = (w as f32 / W as f32).max(h as f32 / H as f32);
    let dx = (w as f32 - W as f32 * zoom) * 0.55;
    let dy = (h as f32 - H as f32 * zoom) * 0.47;
    resvg::render(
        &svg,
        tiny_skia::Transform::from_scale(W as f32 * zoom / 960., H as f32 * zoom / 580.)
            .post_translate(dx, dy),
        &mut img.as_mut(),
    );
    let mut data = img.take();
    for (i, px) in data.chunks_exact_mut(4).enumerate() {
        px.swap(0, 2);
        let (x, y) = (
            ((i % w as usize) as f32 - dx) / zoom,
            ((i / w as usize) as f32 - dy) / zoom,
        );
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
        if light > 0. || stars > 0. {
            let c = mix(read(px, 0), [255, 124, 89], light * 0.11);
            put(px, 0, mix(c, WHITE, stars));
        }
    }
    // work at a fixed density in design points. a single bilinear expansion
    // avoids running the large blur kernel at the physical monitor resolution.
    let small_w = (w as f32 / (5. * layout.scale)).round().clamp(1., 1024.) as u32;
    let small_h = (h as f32 / (5. * layout.scale)).round().clamp(1., 1024.) as u32;
    let small = image::RgbaImage::from_fn(small_w, small_h, |x, y| {
        let col = ((x as f32 + 0.5) * w as f32 / small_w as f32) as i32;
        let row = ((y as f32 + 0.5) * h as f32 / small_h as f32) as i32;
        let i = layout.offset(col.min(layout.w - 1), row.min(layout.h - 1));
        image::Rgba([data[i], data[i + 1], data[i + 2], 255])
    });
    let small = blur(&small, 3.6);
    let src = tiny_skia::PixmapRef::from_bytes(small.as_raw(), small_w, small_h).unwrap();
    let mut soft = tiny_skia::Pixmap::new(w, h).unwrap();
    let paint = tiny_skia::PixmapPaint {
        quality: tiny_skia::FilterQuality::Bilinear,
        ..Default::default()
    };
    soft.draw_pixmap(
        0,
        0,
        src,
        &paint,
        tiny_skia::Transform::from_scale(w as f32 / small_w as f32, h as f32 / small_h as f32),
        None,
    );
    Ok((data, soft.take()))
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
    pub(super) sheet: Vec<u8>,
    dock: Vec<u8>,
    anchor: Anchor,
    pub layout: Layout,
    pub pressed: Option<Action>,
    pub settings: Option<Tab>,
    pub options: Options,
    pub focus: Option<usize>,
}
/// a highlight is drawn over the current frame, including an in-flight tab change.
/// moving within one control (e.g. from its left arrow to its right) keeps its light.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Spot(Box2);

impl Spot {
    pub fn restore(self, frame: &mut [u8], view: &View) {
        let Box2(_, y, _, h, _) = self.0;
        let start = view.layout.offset(0, y.max(0));
        let end = view.layout.offset(0, (y + h).min(view.layout.h));
        frame[start..end].copy_from_slice(&view.pixels[start..end]);
    }

    pub fn draw(self, frame: &mut [u8], layout: Layout, level: f32) {
        let Box2(l, t, w, h, _) = self.0;
        // a soft top light and a brighter glass rim. leave the type in place so
        // the glyphs stay sharp even on fast direction changes.
        for y in t.max(0)..(t + h).min(layout.h) {
            let light = 0.18 - 0.08 * (y - t) as f32 / h as f32;
            for x in l.max(0)..(l + w).min(layout.w) {
                let edge = -self.0.distance(x, y);
                if edge < -0.5 {
                    continue;
                }
                let rim = (1.5 - edge / layout.scale).clamp(0., 1.);
                let strength = level * (light + rim * 0.19) * (edge + 0.5).clamp(0., 1.);
                let amt = (strength * 256.) as u16;
                let at = layout.offset(x, y);
                for c in &mut frame[at..at + 3] {
                    let base = u16::from(*c);
                    *c = (base + (((255 - base) * amt + 128) >> 8)) as u8;
                }
            }
        }
    }
}

impl View {
    pub fn spot(&self, action: Option<Action>) -> Option<Spot> {
        let (anchor, area) = match (self.settings, action?) {
            (None, Action::Toggle) => (Anchor::Right, GEAR),
            (None, Action::Play) => (Anchor::Bottom, PLAY),
            (None, Action::Browse) => (Anchor::Bottom, FOLDER),
            (Some(_), Action::Toggle) => (Anchor::Center, CLOSE),
            (Some(tab), Action::Select(t)) if t != tab => {
                (Anchor::Center, tab_box(tab_index(t) as usize))
            }
            (Some(Tab::General), Action::Browse) => (Anchor::Center, PICK),
            (Some(Tab::General), Action::Vulkan) => (Anchor::Center, VK),
            (Some(Tab::General), Action::Dx12) => (Anchor::Center, DX),
            (Some(_), Action::Adjust(i, _)) if !self.options.rows.get(i)?.locked => {
                (Anchor::Center, row_box(i))
            }
            _ => return None,
        };
        Some(Spot(self.layout.rect(anchor, area)))
    }
}

impl View {
    pub fn new() -> Result<Self> {
        Self::at(Layout::fit(W, H))
    }
    pub fn at(layout: Layout) -> Result<Self> {
        let mut title =
            FontRef::try_from_slice(include_bytes!("../../../ast/fonts/oswald/oswald.ttf"))?;
        let mut body =
            FontRef::try_from_slice(include_bytes!("../../../ast/fonts/monasans/monasans.ttf"))?;
        let mut strong = body.clone();
        title.set_variation(b"wght", 560.);
        body.set_variation(b"wght", 505.);
        strong.set_variation(b"wght", 705.);
        let (artwork, blur) = coast(layout)?;
        Ok(Self {
            title,
            body,
            strong,
            pixels: artwork.clone(),
            layout,
            anchor: Anchor::Center,
            sheet: Vec::new(),
            dock: Vec::new(),
            pressed: None,
            artwork,
            blur,
            settings: None,
            options: Options::default(),
            focus: None,
        })
    }
    pub fn prepared(layout: Layout) -> Result<Self> {
        let mut view = Self::at(layout)?;
        view.prepare_sheet();
        view.render(Renderer::default(), None, None);
        Ok(view)
    }
    pub fn adopt(&mut self, mut next: Self) {
        next.options = std::mem::take(&mut self.options);
        next.settings = self.settings;
        next.focus = self.focus;
        *self = next;
    }
    fn panel(&mut self, area: Box2, surface: Surface) {
        self.paint_panel(
            self.layout.rect(self.anchor, area),
            surface,
            area.2 > 300,
            0.,
        );
    }
    fn paint_panel(&mut self, area: Box2, surface: Surface, large: bool, shift: f32) {
        let canvas = self.layout;
        let scale = canvas.scale;
        let Box2(l, t, w, h, _) = area;
        for y in (t - canvas.px(6)).max(0)..(t + h + canvas.px(10)).min(canvas.h) {
            for x in (l - canvas.px(6)).max(0)..(l + w + canvas.px(6)).min(canvas.w) {
                let d = area.distance_at(x as f32 - shift, y);
                if d > 9. * scale {
                    continue;
                }
                let (u, v) = ((x - l) as f32 / w as f32, (y - t) as f32 / h as f32);
                let at = canvas.offset(x, y);
                let orig = read(&self.pixels, at);
                let shadow = (1.
                    - area.distance_at(x as f32 - shift, y - canvas.px(4)).max(0.) / (7. * scale))
                    .clamp(0., 1.);
                let base = mix(orig, [13, 5, 8], 0.31 * shadow);
                let mut c = match surface {
                    Surface::Glass => {
                        // sample a displaced copy of the scene near the rim, under the frosted tint.
                        let bend = (1. + d.min(0.) / (13. * scale)).max(0.).powi(2);
                        let sx = (x as f32 + (0.5 - u) * bend * 24. * scale)
                            .clamp(0., canvas.w as f32 - 1.)
                            as i32;
                        let sy = (y as f32 + (0.5 - v) * bend * 30. * scale)
                            .clamp(0., canvas.h as f32 - 1.)
                            as i32;
                        let sample = canvas.offset(sx, sy);
                        let scene = mix(
                            read(&self.blur, sample),
                            read(&self.artwork, sample),
                            0.28 * bend,
                        );
                        let tint = mix([64, 27, 34], [23, 11, 17], v);
                        let material = mix(scene, tint, if large { 0.60 } else { 0.35 });
                        mix(
                            material,
                            [255, 198, 180],
                            0.07 + 0.1 * (1. - u) * (1. - v) + bend * 0.09,
                        )
                    }
                    Surface::Inset => mix(orig, [14, 3, 6], 0.37),
                    Surface::Selected => mix([255, 177, 160], [255, 114, 99], v),
                    Surface::Button => {
                        let glow = ((1. - (u - 0.16).abs() * 1.9).max(0.) * (1. - v)).max(0.);
                        mix(
                            mix([207, 43, 37], [146, 15, 20], v),
                            [255, 107, 82],
                            glow * 0.72,
                        )
                    }
                };
                let shine = 0.18 + 0.39 * (u + v - 1.).abs() + 0.19 * (1. - v);
                let edge = (1.35 + d).clamp(0., 1.)
                    * if matches!(surface, Surface::Inset) {
                        0.18
                    } else {
                        shine
                    };
                c = mix(c, [255, 234, 222], edge);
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
        self.draw_text((x, y), size, color, s, None);
    }
    fn draw_text(
        &mut self,
        (x, y): (i32, i32),
        size: f32,
        color: Color,
        s: &str,
        highlight: Option<Box2>,
    ) {
        let headline = size > 36. || s == "PLAY";
        let font = if headline {
            &self.title
        } else if size >= 18. {
            &self.strong
        } else {
            &self.body
        };
        let (x, y) = self.layout.point(self.anchor, x, y);
        let f = font.as_scaled(size * 1.21 * self.layout.scale);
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
                - self.layout.scale
                    * if s == "PLAY" {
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
                    if !(0..self.layout.w).contains(&x) || !(0..self.layout.h).contains(&y) {
                        return;
                    }
                    let color = if highlight.is_some_and(|pill| pill.contains(x, y)) {
                        INK
                    } else {
                        color
                    };
                    let idx = self.layout.offset(x, y);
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
        let (x, y) = self.layout.point(self.anchor, x, y);
        let size = self.layout.px(size as i32).max(1) as u32;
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
            let (px_x, px_y) = (x + i as i32 % size as i32, y + i as i32 / size as i32);
            if !(0..self.layout.w).contains(&px_x) || !(0..self.layout.h).contains(&px_y) {
                continue;
            }
            let at = self.layout.offset(px_x, px_y);
            let old = read(&self.pixels, at);
            let blended = mix(
                old,
                if name == "play" { WHITE } else { CORAL },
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
    pub fn tabs(&mut self, index: f32) {
        let (start, end) = self.layout.tab_rows();
        let first = self.layout.offset(0, start.max(0));
        let last = self.layout.offset(0, end.min(self.layout.h));
        self.pixels[first..last].copy_from_slice(&self.sheet[first..last]);
        let tab = |i| self.layout.rect(Anchor::Center, tab_box(i));
        let mut pill = tab(index.floor() as usize);
        let dx = (tab(index.ceil() as usize).0 - pill.0) as f32 * index.fract();
        pill.0 += dx.round() as i32;
        self.paint_panel(pill, Surface::Selected, false, dx - dx.round());
        for (i, (_, name)) in TABS.into_iter().enumerate() {
            let area = tab_box(i);
            self.draw_text(
                (area.0 + (area.2 - self.width(name, 16.)) / 2, area.1 + 8),
                16.,
                PALE,
                name,
                Some(pill),
            );
        }
    }
    fn prepare_sheet(&mut self) {
        self.anchor = Anchor::Center;
        if self.sheet.is_empty() {
            for ((dst, fg), bg) in self
                .pixels
                .chunks_exact_mut(4)
                .zip(self.artwork.chunks_exact(4))
                .zip(self.blur.chunks_exact(4))
            {
                for (k, tint) in [10u16, 6, 23].into_iter().enumerate() {
                    dst[k] = ((u16::from(fg[k]) * 44 + u16::from(bg[k]) * 86 + tint * 126 + 128)
                        >> 8) as u8;
                }
                dst[3] = 255;
            }
            self.panel(SHEET, Surface::Glass);
            self.panel(Box2(178, SHEET.1 + 72, 484, 44, 16), Surface::Inset);
            self.sheet = self.pixels.clone();
        }
    }
    fn prefs(&mut self, mode: Renderer, folder: Option<&Path>, status: Option<&str>) {
        self.prepare_sheet();
        self.pixels.copy_from_slice(&self.sheet);
        let tab = self.settings.expect("settings tab");
        let top = SHEET.1;
        self.text(178, top + 19, 26., SCARLET, "Settings");
        let exit = CLOSE;
        self.panel(exit, Surface::Inset);
        self.icon("x", exit.0 + 10, exit.1 + 10, 20);
        self.tabs(tab_index(tab));
        if let Some(msg) = status {
            self.text(313, top + 28, 13., [255, 213, 194], msg);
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
                let color = if locked { PALE } else { WHITE };
                self.text(180, area.1 + 8, 16.5, color, name);
                self.panel(area, Surface::Inset);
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
        self.text(180, 176, 17., CORAL, "Game folder");
        self.panel(PICK, Surface::Inset);
        self.icon("folder", 196, 228, 22);
        self.text(235, 229, 16., WHITE, &self.short_path(folder, 375, 16.));
        self.icon("arrow", 628, 230, 18);
        self.text(180, 306, 17., CORAL, "Renderer");
        self.panel(Box2(178, 339, 484, 58, 16), Surface::Inset);
        for (area, renderer) in [(VK, Renderer::Vulkan), (DX, Renderer::Dx12)] {
            let active = mode == renderer;
            let name = renderer.label();
            if active {
                self.panel(area, Surface::Selected);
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
    pub fn render(&mut self, mode: Renderer, folder: Option<&Path>, status: Option<&str>) {
        if self.settings.is_some() {
            self.prefs(mode, folder, status);
            return;
        }
        self.pixels.copy_from_slice(&self.artwork);
        self.anchor = Anchor::Left;
        self.text(35, 14, 49., SCARLET, "MORFIN");
        self.anchor = Anchor::Right;
        self.panel(GEAR, Surface::Glass);
        self.icon("gear", 775, 37, 24);
        self.anchor = Anchor::Bottom;
        let start = self.layout.point(Anchor::Bottom, 0, DOCK.1 - 7).1.max(0);
        let first = self.layout.offset(0, start);
        if self.dock.is_empty() {
            self.panel(DOCK, Surface::Glass);
            self.dock = self.pixels[first..].to_vec();
        } else {
            self.pixels[first..].copy_from_slice(&self.dock);
        }
        self.panel(FOLDER, Surface::Glass);
        self.icon("folder", 60, 393, 24);
        self.text(117, 382, 19., CORAL, &self.short_path(folder, 430, 19.));
        self.text(
            118,
            410,
            15.,
            if status.is_some() {
                [255, 178, 160]
            } else {
                PALE
            },
            status.unwrap_or(mode.label()),
        );
        self.icon("arrow", 565, 395, 19);
        let offset = if self.pressed == Some(Action::Play) {
            1
        } else {
            0
        };
        let mut button = PLAY;
        button.1 += offset;
        self.panel(button, Surface::Button);
        self.icon("play", 669, 394 + offset, 22);
        self.text(703, 386 + offset, 27., WHITE, "PLAY");
    }
}

pub fn snapshot(path: &Path, settings: Option<Tab>) -> Result<()> {
    let mut view = View::new()?;
    view.settings = settings;
    if let Some(tab) = settings {
        view.options = Options::load(tab, None)?;
    }
    view.render(Renderer::default(), None, None);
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
    fn scaled_controls_match_the_painted_positions() {
        for (w, h) in [
            (670, 390),
            (840, 480),
            (1920, 1080),
            (3440, 1440),
            (3840, 2160),
            (800, 1100),
            (7680, 4320),
        ] {
            let layout = Layout::fit(w, h);
            for (item, anchor, action, settings) in [
                (GEAR, Anchor::Right, Action::Toggle, None),
                (PLAY, Anchor::Bottom, Action::Play, None),
                (FOLDER, Anchor::Bottom, Action::Browse, None),
                (PICK, Anchor::Center, Action::Browse, Some(Tab::General)),
                (CLOSE, Anchor::Center, Action::Toggle, Some(Tab::Controls)),
                (VK, Anchor::Center, Action::Vulkan, Some(Tab::General)),
                (DX, Anchor::Center, Action::Dx12, Some(Tab::General)),
                (
                    tab_box(1),
                    Anchor::Center,
                    Action::Select(Tab::Graphics),
                    Some(Tab::Controls),
                ),
            ] {
                let Box2(x, y, width, height, _) = layout.rect(anchor, item);
                assert!(x >= 0 && y >= 0 && x + width <= layout.w && y + height <= layout.h);
                assert_eq!(
                    layout.hit(x + width / 2, y + height / 2, settings),
                    Some(action)
                );
            }
        }
    }

    #[test]
    fn changing_aspect_ratio_keeps_the_settings_and_rebuilds_the_backdrop() {
        let mut view = View::new().unwrap();
        view.settings = Some(Tab::Graphics);
        view.options = Options::load(Tab::Graphics, None).unwrap();
        for (w, h) in [(980, 420), (700, 500), (W, H)] {
            view.adopt(View::prepared(Layout::fit(w, h)).unwrap());
            view.render(Renderer::Vulkan, None, None);
            assert_eq!(view.pixels.len(), (w * h * 4) as usize);
            assert_eq!(view.settings, Some(Tab::Graphics));
            assert_eq!(view.sheet.len(), view.pixels.len());
            assert_eq!(view.pixels[3], 255);
        }
    }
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
        view.render(Renderer::Vulkan, None, None);
        let original = view.pixels.clone();
        view.render(Renderer::Dx12, None, None);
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
            view.render(Renderer::Vulkan, Some(Path::new(&long)), None);
            assert_ne!(original, view.pixels);
            assert_eq!(view.pixels.as_ptr(), allocation);
        }
    }
}
