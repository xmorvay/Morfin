//! Collect the visible bounds first. A small icon should not allocate or upload
//! an entire 4K frame. Canvas blends into black, so its RGB is already premultiplied.
use std::collections::HashMap;
use std::sync::Arc;

use image::RgbaImage;
pub use pengvin_loader::mods::MeshVertex;
use pengvin_loader::mods::{Overlay, Utf8};

use super::font::{self, Font};
use super::paint::{Canvas, Colour};
use super::{Painted, Place, Request, SampledPanel, encode, run_regions};
use crate::vk::ffi::{VkBuffer, VkExtent2D, VkFormat};

const MAX_CLIPS: usize = 64;
const MAX_CANVAS_DIM: u32 = 2048;
const MAX_CANVASES: usize = 64;
const MAX_CANVAS_BYTES: usize = 64 << 20;
const MAX_IMAGE_CACHE_BYTES: usize = 256 << 20;
const MAX_TEXT_SCALE: f32 = 16.0;
const MAX_MESH_VERTICES: usize = 65_536;
const MAX_MESH_INDICES: usize = 262_144;

struct CachedImage {
    image: Arc<RgbaImage>,
    last_used: u64,
}

pub(crate) struct Images {
    files: HashMap<String, CachedImage>,
    memory: HashMap<u64, CachedImage>,
    bytes: usize,
    cache_limit: usize,
    access_seq: u64,
    canvases: HashMap<u32, Arc<RgbaImage>>,
    next_canvas: u32,
    canvas_bytes: usize,
}

impl Default for Images {
    fn default() -> Self {
        Self::with_cache_limit(MAX_IMAGE_CACHE_BYTES)
    }
}

impl Images {
    pub fn with_cache_limit(cache_limit: usize) -> Self {
        Self {
            files: HashMap::new(),
            memory: HashMap::new(),
            bytes: 0,
            cache_limit,
            access_seq: 0,
            canvases: HashMap::new(),
            next_canvas: 0,
            canvas_bytes: 0,
        }
    }

    #[cfg(test)]
    pub fn cached_bytes(&self) -> usize {
        self.bytes
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }

    fn evict_one_lru(&mut self) -> bool {
        enum Victim {
            File(String),
            Memory(u64),
        }
        let mut oldest: Option<(u64, Victim)> = None;
        for (path, entry) in &self.files {
            if oldest
                .as_ref()
                .is_none_or(|(seq, _)| entry.last_used < *seq)
            {
                oldest = Some((entry.last_used, Victim::File(path.clone())));
            }
        }
        for (&key, entry) in &self.memory {
            if oldest
                .as_ref()
                .is_none_or(|(seq, _)| entry.last_used < *seq)
            {
                oldest = Some((entry.last_used, Victim::Memory(key)));
            }
        }
        match oldest {
            Some((_, Victim::File(path))) => {
                if let Some(removed) = self.files.remove(&path) {
                    self.bytes = self.bytes.saturating_sub(removed.image.len());
                }
                true
            }
            Some((_, Victim::Memory(key))) => {
                if let Some(removed) = self.memory.remove(&key) {
                    self.bytes = self.bytes.saturating_sub(removed.image.len());
                }
                true
            }
            None => false,
        }
    }

    fn evict_for(&mut self, needed: usize) {
        while self.bytes.saturating_add(needed) > self.cache_limit && self.evict_one_lru() {}
    }

    fn decode_limits() -> image::Limits {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(64 << 20);
        limits
    }

    pub fn get(&mut self, path: &str) -> Option<Arc<RgbaImage>> {
        if self.files.contains_key(path) {
            let seq = self.next_seq();
            let entry = self.files.get_mut(path)?;
            entry.last_used = seq;
            return Some(entry.image.clone());
        }
        let file = std::path::Path::new(path);
        if !file.is_absolute() || !file.is_file() {
            return None;
        }
        let mut reader = image::ImageReader::open(file)
            .ok()?
            .with_guessed_format()
            .ok()?;
        reader.limits(Self::decode_limits());
        let decoded = reader.decode().ok()?.into_rgba8();
        if decoded.width() == 0 || decoded.height() == 0 {
            return None;
        }
        let image = Arc::new(decoded);
        self.evict_for(image.len());
        let seq = self.next_seq();
        self.bytes += image.len();
        self.files.insert(
            path.to_owned(),
            CachedImage {
                image: image.clone(),
                last_used: seq,
            },
        );
        Some(image)
    }

    pub fn release_image(&mut self, path: &str) -> bool {
        if let Some(removed) = self.files.remove(path) {
            self.bytes = self.bytes.saturating_sub(removed.image.len());
            true
        } else {
            false
        }
    }

    pub fn load_image_memory(&mut self, key: u64, bytes: &[u8]) -> Option<(u32, u32)> {
        if bytes.is_empty() {
            return None;
        }
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?;
        reader.limits(Self::decode_limits());
        let decoded = reader.decode().ok()?.into_rgba8();
        let dims = (decoded.width(), decoded.height());
        if dims.0 == 0 || dims.1 == 0 {
            return None;
        }
        if let Some(prev) = self.memory.remove(&key) {
            self.bytes = self.bytes.saturating_sub(prev.image.len());
        }
        let image = Arc::new(decoded);
        self.evict_for(image.len());
        let seq = self.next_seq();
        self.bytes += image.len();
        self.memory.insert(
            key,
            CachedImage {
                image,
                last_used: seq,
            },
        );
        Some(dims)
    }

    pub fn get_memory(&mut self, key: u64) -> Option<Arc<RgbaImage>> {
        if self.memory.contains_key(&key) {
            let seq = self.next_seq();
            let entry = self.memory.get_mut(&key)?;
            entry.last_used = seq;
            return Some(entry.image.clone());
        }
        None
    }

    pub fn release_image_memory(&mut self, key: u64) -> bool {
        if let Some(removed) = self.memory.remove(&key) {
            self.bytes = self.bytes.saturating_sub(removed.image.len());
            true
        } else {
            false
        }
    }

    pub fn create_canvas(&mut self, width: u32, height: u32) -> u32 {
        if !(1..=MAX_CANVAS_DIM).contains(&width)
            || !(1..=MAX_CANVAS_DIM).contains(&height)
            || self.canvases.len() >= MAX_CANVASES
        {
            return 0;
        }
        let Some(bytes) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return 0;
        };
        if self
            .canvas_bytes
            .checked_add(bytes)
            .is_none_or(|total| total > MAX_CANVAS_BYTES)
        {
            return 0;
        }
        let mut id = self.next_canvas.wrapping_add(1);
        if id == 0 {
            id = 1;
        }
        while self.canvases.contains_key(&id) {
            id = id.wrapping_add(1);
            if id == 0 {
                id = 1;
            }
        }
        self.next_canvas = id;
        self.canvas_bytes += bytes;
        self.canvases
            .insert(id, Arc::new(RgbaImage::new(width, height)));
        id
    }

    pub unsafe fn update_canvas(
        &mut self,
        id: u32,
        rgba: *const u8,
        byte_len: usize,
        stride_bytes: u32,
    ) -> bool {
        if id == 0 || rgba.is_null() {
            return false;
        }
        let Some(entry) = self.canvases.get_mut(&id) else {
            return false;
        };
        let (w, h) = (entry.width() as usize, entry.height() as usize);
        let row_bytes = w * 4;
        let stride = if stride_bytes == 0 {
            row_bytes
        } else {
            let s = stride_bytes as usize;
            if s < row_bytes {
                return false;
            }
            s
        };
        let Some(needed) = (h - 1)
            .checked_mul(stride)
            .and_then(|off| off.checked_add(row_bytes))
        else {
            return false;
        };
        if byte_len < needed {
            return false;
        }
        // SAFETY: the caller lends at least `byte_len >= needed` readable bytes for this call.
        let src = unsafe { std::slice::from_raw_parts(rgba, needed) };
        let dst: &mut [u8] = Arc::make_mut(entry).as_mut();
        if stride == row_bytes {
            dst.copy_from_slice(&src[..row_bytes * h]);
        } else {
            for row in 0..h {
                let s_off = row * stride;
                let d_off = row * row_bytes;
                dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn canvas_update_rect(
        &mut self,
        id: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
        stride_bytes: u32,
    ) -> bool {
        if id == 0 || w == 0 || h == 0 {
            return false;
        }
        let Some(entry) = self.canvases.get_mut(&id) else {
            return false;
        };
        let (cw, ch) = (entry.width(), entry.height());
        if x.checked_add(w).is_none_or(|end| end > cw)
            || y.checked_add(h).is_none_or(|end| end > ch)
        {
            return false;
        }
        let Some(sub_row_bytes) = (w as usize).checked_mul(4) else {
            return false;
        };
        let stride = if stride_bytes == 0 {
            sub_row_bytes
        } else {
            let s = stride_bytes as usize;
            if s < sub_row_bytes {
                return false;
            }
            s
        };
        let Some(needed) = (h as usize - 1)
            .checked_mul(stride)
            .and_then(|off| off.checked_add(sub_row_bytes))
        else {
            return false;
        };
        if rgba.len() < needed {
            return false;
        }
        let dst_row_bytes = cw as usize * 4;
        let x_off = x as usize * 4;
        let dst: &mut [u8] = Arc::make_mut(entry).as_mut();
        for row in 0..h as usize {
            let s_off = row * stride;
            let d_off = (y as usize + row) * dst_row_bytes + x_off;
            dst[d_off..d_off + sub_row_bytes]
                .copy_from_slice(&rgba[s_off..s_off + sub_row_bytes]);
        }
        true
    }

    pub fn destroy_canvas(&mut self, id: u32) {
        if let Some(removed) = self.canvases.remove(&id) {
            self.canvas_bytes = self.canvas_bytes.saturating_sub(removed.len());
        }
    }
}

#[derive(Clone, Copy)]
struct TextSpec {
    atlas: &'static font::Atlas,
    font: Font,
    factor: f64,
    ascent: i32,
    height: i32,
}

enum Ink {
    Box(i32, i32),
    Line(i32, i32, i32),
    Text(String, TextSpec),
    Icon(Arc<RgbaImage>),
    IconAdd(Arc<RgbaImage>, [f32; 4]),
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        thickness: f32,
    },
    Triangle {
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
    },
    RectGradient {
        tl: [f32; 4],
        tr: [f32; 4],
        br: [f32; 4],
        bl: [f32; 4],
    },
    Mesh {
        texture: Option<Arc<RgbaImage>>,
        vertices: Vec<MeshVertex>,
        indices: Vec<u32>,
    },
}

struct Item {
    area: [i32; 4],
    clip: [i32; 4],
    tint: Colour,
    ink: Ink,
}

pub(crate) struct List<'a> {
    output: (u32, u32),
    bounds: [i32; 4],
    clips: Vec<[i32; 4]>,
    items: Vec<Item>,
    images: &'a mut Images,
}

fn intersect(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    let l = a[0].max(b[0]);
    let t = a[1].max(b[1]);
    let r = a[2].min(b[2]);
    let bt = a[3].min(b[3]);
    if l >= r || t >= bt {
        [0, 0, 0, 0]
    } else {
        [l, t, r, bt]
    }
}

impl<'a> List<'a> {
    pub fn new(output: (u32, u32), images: &'a mut Images) -> Self {
        Self {
            output,
            bounds: [output.0 as i32, output.1 as i32, 0, 0],
            clips: Vec::new(),
            items: Vec::new(),
            images,
        }
    }

    pub fn push_clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if self.clips.len() >= MAX_CLIPS {
            return;
        }
        let next = if x.is_finite()
            && y.is_finite()
            && w.is_finite()
            && h.is_finite()
            && w > 0.
            && h > 0.
        {
            intersect([px(x), px(y), px(x + w), px(y + h)], self.active_clip())
        } else {
            [0, 0, 0, 0]
        };
        self.clips.push(next);
    }

    pub fn pop_clip(&mut self) {
        self.clips.pop();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        radius: f32,
    ) {
        self.outline(x, y, w, h, r, g, b, a, radius, 0.0);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn outline(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        radius: f32,
        thickness: f32,
    ) {
        let (w, h) = (px(w), px(h));
        let radius = px(radius).min(w.min(h) / 2).max(0);
        self.add(
            [px(x), px(y), w, h],
            colour(r, g, b, a),
            Ink::Box(radius, px(thickness).max(0)),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn line(
        &mut self,
        x: f32,
        y: f32,
        x2: f32,
        y2: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        thickness: f32,
    ) {
        let (x, y, x2, y2) = (px(x), px(y), px(x2), px(y2));
        let (dx, dy) = (x2 - x, y2 - y);
        let thick = px(thickness).clamp(1, 64);
        self.add(
            [x.min(x2), y.min(y2), dx.abs() + 1, dy.abs() + thick],
            colour(r, g, b, a),
            Ink::Line(dx, dy, thick),
        );
    }

    pub fn measure(&self, s: &str, scale: f32) -> (f32, f32) {
        let (_, width, height) = metrics(self.output.1, s, scale);
        (width as f32, height as f32)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn text(
        &mut self,
        x: f32,
        y: f32,
        s: &str,
        scale: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        align: i32,
    ) {
        let (spec, w, h) = metrics(self.output.1, s, scale);
        let left = px(x)
            - match align {
                1 => w / 2,
                2 => w,
                _ => 0,
            };
        self.add(
            [left, px(y), w, h],
            colour(r, g, b, a),
            Ink::Text(s.to_owned(), spec),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_image(
        &mut self,
        path: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    ) -> bool {
        let Some(icon) = self.images.get(path) else {
            return false;
        };
        self.add([px(x), px(y), px(w), px(h)], colour(r, g, b, a), Ink::Icon(icon));
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_image_add(
        &mut self,
        path: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    ) -> bool {
        let Some(icon) = self.images.get(path) else {
            return false;
        };
        self.push_icon_add(icon, x, y, w, h, overdrive_tint(r, g, b, a));
        true
    }

    pub fn release_image(&mut self, path: &str) -> bool {
        self.images.release_image(path)
    }

    pub fn load_image_memory(&mut self, key: u64, bytes: &[u8]) -> Option<(u32, u32)> {
        self.images.load_image_memory(key, bytes)
    }

    pub fn release_image_memory(&mut self, key: u64) -> bool {
        self.images.release_image_memory(key)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_memory_image(
        &mut self,
        key: u64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    ) -> bool {
        let Some(icon) = self.images.get_memory(key) else {
            return false;
        };
        self.add([px(x), px(y), px(w), px(h)], colour(r, g, b, a), Ink::Icon(icon));
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_memory_image_add(
        &mut self,
        key: u64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    ) -> bool {
        let Some(icon) = self.images.get_memory(key) else {
            return false;
        };
        self.push_icon_add(icon, x, y, w, h, overdrive_tint(r, g, b, a));
        true
    }

    pub fn canvas_create(&mut self, width: u32, height: u32) -> u32 {
        self.images.create_canvas(width, height)
    }

    pub unsafe fn canvas_update(
        &mut self,
        id: u32,
        rgba: *const u8,
        byte_len: usize,
        stride_bytes: u32,
    ) -> bool {
        // SAFETY: caller upholds `Images::update_canvas` buffer preconditions.
        unsafe { self.images.update_canvas(id, rgba, byte_len, stride_bytes) }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn canvas_update_rect(
        &mut self,
        id: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
        stride_bytes: u32,
    ) -> bool {
        self.images
            .canvas_update_rect(id, x, y, w, h, rgba, stride_bytes)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn canvas_draw(
        &mut self,
        id: u32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    ) -> bool {
        let Some(icon) = self.images.canvases.get(&id).cloned() else {
            return false;
        };
        self.add([px(x), px(y), px(w), px(h)], colour(r, g, b, a), Ink::Icon(icon));
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn canvas_draw_add(
        &mut self,
        id: u32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    ) -> bool {
        let Some(icon) = self.images.canvases.get(&id).cloned() else {
            return false;
        };
        self.push_icon_add(icon, x, y, w, h, overdrive_tint(r, g, b, a));
        true
    }

    pub fn canvas_destroy(&mut self, id: u32) {
        self.images.destroy_canvas(id);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, rgba: [f32; 4], thickness: f32) {
        if !cx.is_finite() || !cy.is_finite() || !radius.is_finite() || radius <= 0.0 {
            return;
        }
        let c = colour(rgba[0], rgba[1], rgba[2], rgba[3]);
        if c.3 == 0 {
            return;
        }
        let thickness = if thickness.is_finite() && thickness > 0.0 {
            thickness
        } else {
            0.0
        };
        let outer = if thickness > 0.0 {
            radius + 0.5 * thickness
        } else {
            radius
        };
        let extent = outer + 0.5;
        let min_x = (cx - extent).floor().clamp(-32768.0, 32768.0) as i32;
        let min_y = (cy - extent).floor().clamp(-32768.0, 32768.0) as i32;
        let max_x = (cx + extent).ceil().clamp(-32768.0, 32768.0) as i32;
        let max_y = (cy + extent).ceil().clamp(-32768.0, 32768.0) as i32;
        self.add(
            [min_x, min_y, max_x - min_x, max_y - min_y],
            c,
            Ink::Circle {
                cx,
                cy,
                radius,
                thickness,
            },
        );
    }

    pub fn triangle(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), rgba: [f32; 4]) {
        if !p0.0.is_finite()
            || !p0.1.is_finite()
            || !p1.0.is_finite()
            || !p1.1.is_finite()
            || !p2.0.is_finite()
            || !p2.1.is_finite()
        {
            return;
        }
        if edge(p0, p1, p2).abs() <= 1e-6 {
            return;
        }
        let c = colour(rgba[0], rgba[1], rgba[2], rgba[3]);
        if c.3 == 0 {
            return;
        }
        let min_x = p0.0.min(p1.0).min(p2.0).floor().clamp(-32768.0, 32768.0) as i32;
        let min_y = p0.1.min(p1.1).min(p2.1).floor().clamp(-32768.0, 32768.0) as i32;
        let max_x = p0.0.max(p1.0).max(p2.0).ceil().clamp(-32768.0, 32768.0) as i32;
        let max_y = p0.1.max(p1.1).max(p2.1).ceil().clamp(-32768.0, 32768.0) as i32;
        self.add(
            [min_x, min_y, max_x - min_x, max_y - min_y],
            c,
            Ink::Triangle { p0, p1, p2 },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn rect_gradient(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        tl: [f32; 4],
        tr: [f32; 4],
        br: [f32; 4],
        bl: [f32; 4],
    ) {
        let tl = clamp_rgba_f32(tl);
        let tr = clamp_rgba_f32(tr);
        let br = clamp_rgba_f32(br);
        let bl = clamp_rgba_f32(bl);
        if tl[3] <= 0.0 && tr[3] <= 0.0 && br[3] <= 0.0 && bl[3] <= 0.0 {
            return;
        }
        self.add(
            [px(x), px(y), px(w), px(h)],
            Colour(255, 255, 255, 255),
            Ink::RectGradient { tl, tr, br, bl },
        );
    }

    pub fn draw_mesh(&mut self, canvas_id: u32, vertices: &[MeshVertex], indices: &[u32]) {
        if vertices.is_empty()
            || indices.len() < 3
            || vertices.len() > MAX_MESH_VERTICES
            || indices.len() > MAX_MESH_INDICES
        {
            return;
        }
        let texture = if canvas_id == 0 {
            None
        } else {
            let Some(tex) = self.images.canvases.get(&canvas_id).cloned() else {
                return;
            };
            Some(tex)
        };
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut valid_indices = Vec::new();
        for tri in indices.as_chunks::<3>().0 {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let (Some(v0), Some(v1), Some(v2)) =
                (vertices.get(i0), vertices.get(i1), vertices.get(i2))
            else {
                continue;
            };
            if !v0.x.is_finite()
                || !v0.y.is_finite()
                || !v1.x.is_finite()
                || !v1.y.is_finite()
                || !v2.x.is_finite()
                || !v2.y.is_finite()
            {
                continue;
            }
            if edge((v0.x, v0.y), (v1.x, v1.y), (v2.x, v2.y)).abs() <= 1e-6 {
                continue;
            }
            for v in [v0, v1, v2] {
                min_x = min_x.min(v.x);
                min_y = min_y.min(v.y);
                max_x = max_x.max(v.x);
                max_y = max_y.max(v.y);
            }
            valid_indices.extend_from_slice(tri);
        }
        if valid_indices.is_empty() {
            return;
        }
        let x0 = min_x.floor().clamp(-32768.0, 32768.0) as i32;
        let y0 = min_y.floor().clamp(-32768.0, 32768.0) as i32;
        let x1 = max_x.ceil().clamp(-32768.0, 32768.0) as i32;
        let y1 = max_y.ceil().clamp(-32768.0, 32768.0) as i32;
        self.add(
            [x0, y0, x1 - x0, y1 - y0],
            Colour(255, 255, 255, 255),
            Ink::Mesh {
                texture,
                vertices: vertices.to_vec(),
                indices: valid_indices,
            },
        );
    }

    fn push_icon_add(&mut self, icon: Arc<RgbaImage>, x: f32, y: f32, w: f32, h: f32, tint: [f32; 4]) {
        if tint[3] <= 0.0 || (tint[0] <= 0.0 && tint[1] <= 0.0 && tint[2] <= 0.0) {
            return;
        }
        let alpha_u8 = (tint[3] * 255.0).ceil().clamp(1.0, 255.0) as u8;
        self.add(
            [px(x), px(y), px(w), px(h)],
            Colour(255, 255, 255, alpha_u8),
            Ink::IconAdd(icon, tint),
        );
    }

    fn active_clip(&self) -> [i32; 4] {
        self.clips
            .last()
            .copied()
            .unwrap_or([0, 0, self.output.0 as i32, self.output.1 as i32])
    }

    fn add(&mut self, area: [i32; 4], tint: Colour, ink: Ink) {
        let [x, y, w, h] = area;
        if tint.3 == 0 || w <= 0 || h <= 0 {
            return;
        }
        let clip = self.active_clip();
        let visible = intersect([x, y, x.saturating_add(w), y.saturating_add(h)], clip);
        if visible[0] >= visible[2] || visible[1] >= visible[3] {
            return;
        }
        let [l, t, r, b] = self.bounds;
        self.bounds = [
            l.min(visible[0]),
            t.min(visible[1]),
            r.max(visible[2]),
            b.max(visible[3]),
        ];
        self.items.push(Item {
            area,
            clip,
            tint,
            ink,
        });
    }

    pub fn finish(self, request: Request) -> Option<SampledPanel> {
        if self.items.is_empty() {
            return None;
        }
        let [l, t, r, b] = self.bounds;
        let mut canvas = Canvas::panel(
            (r - l) as usize,
            (b - t) as usize,
            Colour(0, 0, 0, 0),
            font::atlas_for_rows(self.output.1),
        );
        for item in self.items {
            let local_clip = [
                (item.clip[0] - l).clamp(0, canvas.width as i32),
                (item.clip[1] - t).clamp(0, canvas.height as i32),
                (item.clip[2] - l).clamp(0, canvas.width as i32),
                (item.clip[3] - t).clamp(0, canvas.height as i32),
            ];
            let [cl, ct, cr, cb] = local_clip;
            if cl >= cr || ct >= cb {
                continue;
            }
            let [x, y, w, h] = item.area;
            let (x, y) = (x - l, y - t);
            let c = item.tint;
            match item.ink {
                Ink::Box(0, 0) => {
                    let x0 = x.max(cl);
                    let y0 = y.max(ct);
                    let x1 = (x + w).min(cr);
                    let y1 = (y + h).min(cb);
                    if x0 < x1 && y0 < y1 {
                        canvas.rect(x0, y0, x1 - x0, y1 - y0, c);
                    }
                }
                Ink::Line(dx, dy, thick) => {
                    let start = (x + (-dx).max(0), y + (-dy).max(0));
                    paint_line(
                        &mut canvas,
                        start,
                        (start.0 + dx, start.1 + dy),
                        thick,
                        c,
                        local_clip,
                    );
                }
                Ink::Text(value, spec) => {
                    paint_text(&mut canvas, (x, y), &value, spec, c, local_clip);
                }
                Ink::IconAdd(image, tint) => {
                    let row_start = (ct - y).max(0);
                    let row_end = (cb - y).min(h);
                    let col_start = (cl - x).max(0);
                    let col_end = (cr - x).min(w);
                    for row in row_start..row_end {
                        let sy = ((u64::from(row as u32) * u64::from(image.height()))
                            / u64::from(h as u32)) as u32;
                        let dst_row = (y + row) as usize * canvas.width;
                        for col in col_start..col_end {
                            let sx = ((u64::from(col as u32) * u64::from(image.width()))
                                / u64::from(w as u32))
                                as u32;
                            let src = image.get_pixel(sx, sy).0;
                            blend_add(&mut canvas, dst_row + (x + col) as usize, src, tint);
                        }
                    }
                }
                Ink::Circle {
                    cx,
                    cy,
                    radius,
                    thickness,
                } => {
                    paint_circle(
                        &mut canvas,
                        cx - l as f32,
                        cy - t as f32,
                        radius,
                        thickness,
                        c,
                        local_clip,
                    );
                }
                Ink::Triangle { p0, p1, p2 } => {
                    paint_triangle(
                        &mut canvas,
                        (p0.0 - l as f32, p0.1 - t as f32),
                        (p1.0 - l as f32, p1.1 - t as f32),
                        (p2.0 - l as f32, p2.1 - t as f32),
                        c,
                        local_clip,
                    );
                }
                Ink::RectGradient { tl, tr, br, bl } => {
                    paint_rect_gradient(
                        &mut canvas,
                        [x, y, w, h],
                        tl,
                        tr,
                        br,
                        bl,
                        local_clip,
                    );
                }
                Ink::Mesh {
                    texture,
                    vertices,
                    indices,
                } => {
                    paint_mesh(
                        &mut canvas,
                        (l as f32, t as f32),
                        texture.as_deref(),
                        &vertices,
                        &indices,
                        local_clip,
                    );
                }
                ink => {
                    let row_start = (ct - y).max(0);
                    let row_end = (cb - y).min(h);
                    let col_start = (cl - x).max(0);
                    let col_end = (cr - x).min(w);
                    for row in row_start..row_end {
                        for col in col_start..col_end {
                            let pixel = match &ink {
                                &Ink::Box(radius, thick) => {
                                    let edge_x = col.min(w - col - 1);
                                    let edge_y = row.min(h - row - 1);
                                    let dx = (radius - edge_x).max(0);
                                    let dy = (radius - edge_y).max(0);
                                    let d = dx * dx + dy * dy;
                                    if d > radius * radius
                                        || (thick > 0
                                            && edge_x >= thick
                                            && edge_y >= thick
                                            && d <= (radius - thick).max(0).pow(2))
                                    {
                                        continue;
                                    }
                                    c
                                }
                                Ink::Icon(image) => {
                                    let sx = ((u64::from(col as u32) * u64::from(image.width()))
                                        / u64::from(w as u32))
                                        as u32;
                                    let sy = ((u64::from(row as u32) * u64::from(image.height()))
                                        / u64::from(h as u32))
                                        as u32;
                                    let [r, g, b, a] = image.get_pixel(sx, sy).0;
                                    let tint = |v: u8, k: u8| {
                                        ((u16::from(v) * u16::from(k) + 127) / 255) as u8
                                    };
                                    Colour(tint(r, c.0), tint(g, c.1), tint(b, c.2), tint(a, c.3))
                                }
                                _ => unreachable!(),
                            };
                            canvas.blend(
                                (y + row) as usize * canvas.width + (x + col) as usize,
                                pixel,
                                255,
                            );
                        }
                    }
                }
            }
        }
        let pixels = canvas
            .pixels
            .into_iter()
            .zip(canvas.surface?)
            .map(|([r, g, b], background)| [r, g, b, 255 - background])
            .collect();
        let (ow, oh) = (self.output.0 as f32, self.output.1 as f32);
        Some(SampledPanel {
            request,
            pixels,
            size: ((r - l) as u32, (b - t) as u32),
            placement: [l as f32 / ow, t as f32 / oh, r as f32 / ow, b as f32 / oh],
        })
    }
}

fn blend_add(canvas: &mut Canvas, at: usize, src: [u8; 4], tint: [f32; 4]) {
    let alpha = (f32::from(src[3]) / 255.0) * tint[3];
    if alpha <= 0.0 {
        return;
    }
    let add_r = (f32::from(src[0]) * tint[0] * alpha)
        .round()
        .clamp(0.0, 255.0) as u16;
    let add_g = (f32::from(src[1]) * tint[1] * alpha)
        .round()
        .clamp(0.0, 255.0) as u16;
    let add_b = (f32::from(src[2]) * tint[2] * alpha)
        .round()
        .clamp(0.0, 255.0) as u16;
    let under = &mut canvas.pixels[at];
    under[0] = (u16::from(under[0]) + add_r).min(255) as u8;
    under[1] = (u16::from(under[1]) + add_g).min(255) as u8;
    under[2] = (u16::from(under[2]) + add_b).min(255) as u8;
    if let Some(surface) = &mut canvas.surface {
        let add_a = add_r.max(add_g).max(add_b).min(255) as u8;
        surface[at] = surface[at].saturating_sub(add_a);
    }
}

fn edge(a: (f32, f32), b: (f32, f32), p: (f32, f32)) -> f32 {
    (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
}

fn is_top_left(a: (f32, f32), b: (f32, f32)) -> bool {
    let dy = b.1 - a.1;
    let dx = b.0 - a.0;
    dy < 0.0 || (dy == 0.0 && dx > 0.0)
}

fn paint_circle(
    canvas: &mut Canvas,
    cx: f32,
    cy: f32,
    radius: f32,
    thickness: f32,
    c: Colour,
    clip: [i32; 4],
) {
    let [cl, ct, cr, cb] = clip;
    let (outer, inner) = if thickness > 0.0 {
        let half = 0.5 * thickness;
        (radius + half, (radius - half).max(0.0))
    } else {
        (radius, 0.0)
    };
    let extent = outer + 0.5;
    let x0 = ((cx - extent).floor() as i32).max(cl);
    let y0 = ((cy - extent).floor() as i32).max(ct);
    let x1 = ((cx + extent).ceil() as i32).min(cr);
    let y1 = ((cy + extent).ceil() as i32).min(cb);
    for py in y0..y1 {
        let dy = py as f32 + 0.5 - cy;
        let row_off = py as usize * canvas.width;
        for px in x0..x1 {
            let dx = px as f32 + 0.5 - cx;
            let dist = dx.hypot(dy);
            let outer_cov = (outer + 0.5 - dist).clamp(0.0, 1.0);
            let cov_f = if inner > 0.0 {
                let inner_cov = (inner + 0.5 - dist).clamp(0.0, 1.0);
                (outer_cov - inner_cov).clamp(0.0, 1.0)
            } else {
                outer_cov
            };
            let coverage = (cov_f * 255.0).round() as u32;
            if coverage > 0 {
                canvas.blend(row_off + px as usize, c, coverage);
            }
        }
    }
}

fn paint_triangle(
    canvas: &mut Canvas,
    p0: (f32, f32),
    mut p1: (f32, f32),
    mut p2: (f32, f32),
    c: Colour,
    clip: [i32; 4],
) {
    let [cl, ct, cr, cb] = clip;
    let area2 = edge(p0, p1, p2);
    if area2.abs() <= 1e-6 {
        return;
    }
    if area2 < 0.0 {
        std::mem::swap(&mut p1, &mut p2);
    }
    let x0 = (p0.0.min(p1.0).min(p2.0).floor() as i32).max(cl);
    let y0 = (p0.1.min(p1.1).min(p2.1).floor() as i32).max(ct);
    let x1 = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(cr);
    let y1 = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(cb);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let tl0 = is_top_left(p1, p2);
    let tl1 = is_top_left(p2, p0);
    let tl2 = is_top_left(p0, p1);
    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        let row_off = py as usize * canvas.width;
        for px in x0..x1 {
            let pt = (px as f32 + 0.5, fy);
            let e0 = edge(p1, p2, pt);
            let e1 = edge(p2, p0, pt);
            let e2 = edge(p0, p1, pt);
            if (e0 > 0.0 || (e0 == 0.0 && tl0))
                && (e1 > 0.0 || (e1 == 0.0 && tl1))
                && (e2 > 0.0 || (e2 == 0.0 && tl2))
            {
                canvas.blend(row_off + px as usize, c, 255);
            }
        }
    }
}

fn paint_rect_gradient(
    canvas: &mut Canvas,
    area: [i32; 4],
    tl: [f32; 4],
    tr: [f32; 4],
    br: [f32; 4],
    bl: [f32; 4],
    clip: [i32; 4],
) {
    let [x, y, w, h] = area;
    let [cl, ct, cr, cb] = clip;
    let row_start = (ct - y).max(0);
    let row_end = (cb - y).min(h);
    let col_start = (cl - x).max(0);
    let col_end = (cr - x).min(w);
    let inv_w = if w > 1 { 1.0 / (w - 1) as f32 } else { 0.0 };
    let inv_h = if h > 1 { 1.0 / (h - 1) as f32 } else { 0.0 };
    for row in row_start..row_end {
        let v = row as f32 * inv_h;
        let row_off = (y + row) as usize * canvas.width;
        for col in col_start..col_end {
            let u = col as f32 * inv_w;
            let mut ch = [0_u8; 4];
            for i in 0..4 {
                let top = tl[i] + (tr[i] - tl[i]) * u;
                let bot = bl[i] + (br[i] - bl[i]) * u;
                let val = top + (bot - top) * v;
                ch[i] = (val.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            if ch[3] > 0 {
                canvas.blend(
                    row_off + (x + col) as usize,
                    Colour(ch[0], ch[1], ch[2], ch[3]),
                    255,
                );
            }
        }
    }
}

fn sample_bilinear(img: &RgbaImage, u: f32, v: f32) -> [f32; 4] {
    let w = img.width();
    let h = img.height();
    if w == 0 || h == 0 {
        return [0.0; 4];
    }
    let u = if u.is_finite() { u.clamp(0.0, 1.0) } else { 0.0 };
    let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    let fx = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let p00 = img.get_pixel(x0, y0).0;
    let p10 = img.get_pixel(x1, y0).0;
    let p01 = img.get_pixel(x0, y1).0;
    let p11 = img.get_pixel(x1, y1).0;

    let mut out = [0.0_f32; 4];
    for c in 0..4 {
        let top = f32::from(p00[c]) + (f32::from(p10[c]) - f32::from(p00[c])) * tx;
        let bot = f32::from(p01[c]) + (f32::from(p11[c]) - f32::from(p01[c])) * tx;
        out[c] = (top + (bot - top) * ty) / 255.0;
    }
    out
}

fn paint_mesh(
    canvas: &mut Canvas,
    origin: (f32, f32),
    texture: Option<&RgbaImage>,
    vertices: &[MeshVertex],
    indices: &[u32],
    clip: [i32; 4],
) {
    let [cl, ct, cr, cb] = clip;
    for tri in indices.as_chunks::<3>().0 {
        let (Some(&v0), Some(&v1), Some(&v2)) = (
            vertices.get(tri[0] as usize),
            vertices.get(tri[1] as usize),
            vertices.get(tri[2] as usize),
        ) else {
            continue;
        };
        let (mut v1, mut v2) = (v1, v2);
        let p0 = (v0.x - origin.0, v0.y - origin.1);
        let mut p1 = (v1.x - origin.0, v1.y - origin.1);
        let mut p2 = (v2.x - origin.0, v2.y - origin.1);
        let mut area2 = edge(p0, p1, p2);
        if area2.abs() <= 1e-6 {
            continue;
        }
        if area2 < 0.0 {
            std::mem::swap(&mut p1, &mut p2);
            std::mem::swap(&mut v1, &mut v2);
            area2 = -area2;
        }
        let x0 = (p0.0.min(p1.0).min(p2.0).floor() as i32).max(cl);
        let y0 = (p0.1.min(p1.1).min(p2.1).floor() as i32).max(ct);
        let x1 = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(cr);
        let y1 = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(cb);
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let inv_area = 1.0 / area2;
        let tl0 = is_top_left(p1, p2);
        let tl1 = is_top_left(p2, p0);
        let tl2 = is_top_left(p0, p1);
        let c0 = clamp_rgba_f32([v0.r, v0.g, v0.b, v0.a]);
        let c1 = clamp_rgba_f32([v1.r, v1.g, v1.b, v1.a]);
        let c2 = clamp_rgba_f32([v2.r, v2.g, v2.b, v2.a]);
        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let row_off = py as usize * canvas.width;
            for px in x0..x1 {
                let pt = (px as f32 + 0.5, fy);
                let e0 = edge(p1, p2, pt);
                let e1 = edge(p2, p0, pt);
                let e2 = edge(p0, p1, pt);
                if !((e0 > 0.0 || (e0 == 0.0 && tl0))
                    && (e1 > 0.0 || (e1 == 0.0 && tl1))
                    && (e2 > 0.0 || (e2 == 0.0 && tl2)))
                {
                    continue;
                }
                let b0 = e0 * inv_area;
                let b1 = e1 * inv_area;
                let b2 = e2 * inv_area;
                let mut rgba = [
                    b0 * c0[0] + b1 * c1[0] + b2 * c2[0],
                    b0 * c0[1] + b1 * c1[1] + b2 * c2[1],
                    b0 * c0[2] + b1 * c1[2] + b2 * c2[2],
                    b0 * c0[3] + b1 * c1[3] + b2 * c2[3],
                ];
                if let Some(tex) = texture {
                    let u = b0 * v0.u + b1 * v1.u + b2 * v2.u;
                    let v = b0 * v0.v + b1 * v1.v + b2 * v2.v;
                    let sample = sample_bilinear(tex, u, v);
                    for i in 0..4 {
                        rgba[i] *= sample[i];
                    }
                }
                let pixel = colour(rgba[0], rgba[1], rgba[2], rgba[3]);
                if pixel.3 > 0 {
                    canvas.blend(row_off + px as usize, pixel, 255);
                }
            }
        }
    }
}

fn paint_line(
    canvas: &mut Canvas,
    from: (i32, i32),
    to: (i32, i32),
    thickness: i32,
    colour: Colour,
    clip: [i32; 4],
) {
    let [cl, ct, cr, cb] = clip;
    let (mut lx, mut ly) = from;
    let (dx, dy) = ((to.0 - lx).abs(), -(to.1 - ly).abs());
    let (sx, sy) = ((to.0 - lx).signum(), (to.1 - ly).signum());
    let mut error = dx + dy;
    loop {
        if lx >= cl && lx < cr {
            let y0 = ly.max(ct);
            let y1 = (ly + thickness).min(cb);
            if y0 < y1 {
                canvas.rect(lx, y0, 1, y1 - y0, colour);
            }
        }
        if (lx, ly) == to {
            break;
        }
        let twice = 2 * error;
        if twice >= dy {
            error += dy;
            lx += sx;
        }
        if twice <= dx {
            error += dx;
            ly += sy;
        }
    }
}

fn paint_text(
    canvas: &mut Canvas,
    at: (i32, i32),
    s: &str,
    spec: TextSpec,
    c: Colour,
    clip: [i32; 4],
) {
    let (x, y) = at;
    let [cl, ct, cr, cb] = clip;
    let baseline = y + spec.ascent;
    if spec.factor == 1.0 {
        let mut pen_64 = x * 64;
        for ch in s.chars() {
            let g = spec.atlas.glyph(spec.font, ch);
            let left = ((pen_64 + 32) >> 6) + i32::from(g.left);
            let top = baseline + i32::from(g.top);
            for row in 0..i32::from(g.h) {
                let py = top + row;
                if py < ct || py >= cb {
                    continue;
                }
                for col in 0..i32::from(g.w) {
                    let px = left + col;
                    if px < cl || px >= cr {
                        continue;
                    }
                    let texel = (i32::from(g.y) + row) as usize * spec.atlas.width as usize
                        + (i32::from(g.x) + col) as usize;
                    let coverage = u32::from(spec.atlas.coverage[texel]);
                    if coverage > 0 {
                        canvas.blend(py as usize * canvas.width + px as usize, c, coverage);
                    }
                }
            }
            pen_64 += g.advance_64;
        }
        return;
    }

    let scaled = |v: f64| (v * spec.factor).round() as i32;
    let source = |pixel: i32, length: u8| {
        let edge = usize::from(length - 1);
        let coord = ((f64::from(pixel) + 0.5) / spec.factor - 0.5).clamp(0.0, edge as f64);
        let low = coord as usize;
        (low, (low + 1).min(edge), coord.fract())
    };
    let mut pen = 0.0_f64;
    for ch in s.chars() {
        let g = spec.atlas.glyph(spec.font, ch);
        if g.w > 0 && g.h > 0 {
            let gw = scaled(f64::from(g.w)).max(1);
            let gh = scaled(f64::from(g.h)).max(1);
            let left = x + scaled(pen + f64::from(g.left));
            let top = baseline + scaled(f64::from(g.top));
            for row in 0..gh {
                let py = top + row;
                if py < ct || py >= cb {
                    continue;
                }
                let (y0, y1, fy) = source(row, g.h);
                let row_at = |off: usize| {
                    (usize::from(g.y) + off) * spec.atlas.width as usize + usize::from(g.x)
                };
                let (r0, r1) = (row_at(y0), row_at(y1));
                for col in 0..gw {
                    let px = left + col;
                    if px < cl || px >= cr {
                        continue;
                    }
                    let (x0, x1, fx) = source(col, g.w);
                    let sample = |r: usize| {
                        let a = f64::from(spec.atlas.coverage[r + x0]);
                        let b = f64::from(spec.atlas.coverage[r + x1]);
                        a + (b - a) * fx
                    };
                    let (upper, lower) = (sample(r0), sample(r1));
                    let coverage = (upper + (lower - upper) * fy).round() as u32;
                    if coverage > 0 {
                        canvas.blend(py as usize * canvas.width + px as usize, c, coverage);
                    }
                }
            }
        }
        pen += f64::from(g.advance_64) / 64.0;
    }
}

// SAFETY: the overlay table is lent synchronously. Each operation has exclusive
// access until it returns, with no callbacks into any plugin from here.
unsafe fn list<'a>(ctx: usize) -> &'a mut List<'a> {
    unsafe { &mut *(ctx as *mut List<'a>) }
}

fn px(n: f32) -> i32 {
    if n.is_finite() {
        n.round().clamp(-32768., 32768.) as i32
    } else {
        0
    }
}

fn clamp_rgba_f32(rgba: [f32; 4]) -> [f32; 4] {
    rgba.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 })
}

fn overdrive_tint(r: f32, g: f32, b: f32, a: f32) -> [f32; 4] {
    let rgb = |v: f32| if v.is_finite() { v.clamp(0.0, 2.0) } else { 0.0 };
    let alpha = if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 };
    [rgb(r), rgb(g), rgb(b), alpha]
}

fn colour(r: f32, g: f32, b: f32, a: f32) -> Colour {
    let part = |n: f32| {
        if n.is_finite() {
            (n.clamp(0., 1.) * 255.).round() as u8
        } else {
            0
        }
    };
    Colour(part(r), part(g), part(b), part(a))
}

unsafe extern "C" fn rect(
    ctx: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    radius: f32,
) {
    unsafe { list(ctx) }.rect(x, y, w, h, r, g, b, a, radius);
}

unsafe extern "C" fn outline(
    ctx: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    radius: f32,
    thickness: f32,
) {
    unsafe { list(ctx) }.outline(x, y, w, h, r, g, b, a, radius, thickness);
}

unsafe extern "C" fn line(
    ctx: usize,
    x: f32,
    y: f32,
    x2: f32,
    y2: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    thickness: f32,
) {
    unsafe { list(ctx) }.line(x, y, x2, y2, r, g, b, a, thickness);
}

fn is_display_only(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|ch| matches!(ch, ' ' | '+' | ',' | '-' | '.' | '0'..='9'))
}

fn text_spec(rows: u32, s: &str, raw_scale: f32) -> TextSpec {
    let scale = if raw_scale.is_finite() {
        raw_scale.clamp(0.25, MAX_TEXT_SCALE)
    } else {
        1.0
    };
    let base = font::atlas_for_rows(rows);
    let target_milli = f64::from(base.scale_milli) * f64::from(scale);
    let atlases = font::atlases();

    let (atlas, font, factor) = if scale >= 2.5 && is_display_only(s) {
        let chosen = if target_milli <= 3400.0 {
            &atlases[0]
        } else if target_milli <= 4800.0 && atlases.len() > 1 {
            &atlases[1]
        } else {
            atlases.last().unwrap()
        };
        let native_milli = f64::from(chosen.scale_milli) * 3.0;
        (chosen, Font::Display, target_milli / native_milli)
    } else {
        let font = if scale < 0.95 {
            Font::Label
        } else {
            Font::Value
        };
        let chosen = if target_milli <= 1050.0 {
            &atlases[0]
        } else if target_milli <= 1550.0 && atlases.len() > 1 {
            &atlases[1]
        } else {
            atlases.last().unwrap()
        };
        (chosen, font, target_milli / f64::from(chosen.scale_milli))
    };

    let (raw_ascent, raw_descent) = if font == Font::Display {
        let cap = -i32::from(atlas.glyph(Font::Display, '0').top);
        let comma = atlas.glyph(Font::Display, ',');
        let desc = (i32::from(comma.h) + i32::from(comma.top)).max(0);
        (cap, desc)
    } else {
        let cap =
            (-i32::from(atlas.glyph(font, 'H').top)).max(-i32::from(atlas.glyph(font, '[').top));
        let g = atlas.glyph(font, 'g');
        let desc = (i32::from(g.h) + i32::from(g.top)).max(0);
        (cap, desc)
    };

    let native = (factor - 1.0).abs() <= 0.02;
    let (ascent, descent) = if native {
        (raw_ascent.max(1), raw_descent)
    } else {
        (
            (f64::from(raw_ascent) * factor).round().max(1.0) as i32,
            (f64::from(raw_descent) * factor).round().max(0.0) as i32,
        )
    };
    TextSpec {
        atlas,
        font,
        factor: if native { 1.0 } else { factor },
        ascent,
        height: (ascent + descent).max(1),
    }
}

fn metrics(rows: u32, s: &str, scale: f32) -> (TextSpec, i32, i32) {
    let spec = text_spec(rows, s, scale);
    if s.is_empty() {
        return (spec, 0, spec.height);
    }
    let width = if spec.factor == 1.0 {
        let mut pen_64 = 0_i32;
        let mut right = 0_i32;
        for ch in s.chars() {
            let g = spec.atlas.glyph(spec.font, ch);
            if g.w > 0 {
                let pen_px = (pen_64 + 32) >> 6;
                right = right.max(pen_px + i32::from(g.left) + i32::from(g.w));
            }
            pen_64 += g.advance_64;
        }
        ((pen_64 + 32) >> 6).max(right).max(0)
    } else {
        let scaled = |v: f64| (v * spec.factor).round() as i32;
        let mut pen = 0.0_f64;
        let mut right = 0_i32;
        for ch in s.chars() {
            let g = spec.atlas.glyph(spec.font, ch);
            if g.w > 0 && g.h > 0 {
                let gw = scaled(f64::from(g.w)).max(1);
                let left = scaled(pen + f64::from(g.left));
                right = right.max(left + gw);
            }
            pen += f64::from(g.advance_64) / 64.0;
        }
        scaled(pen).max(right).max(0)
    };
    (spec, width, spec.height)
}

unsafe extern "C" fn measure(ctx: usize, value: Utf8, scale: f32, w: *mut f32, h: *mut f32) {
    let Some(s) = (unsafe { value.text(16384) }) else {
        return;
    };
    let (width, height) = unsafe { list(ctx) }.measure(s, scale);
    if let Some(w) = unsafe { w.as_mut() } {
        *w = width;
    }
    if let Some(h) = unsafe { h.as_mut() } {
        *h = height;
    }
}

unsafe extern "C" fn text(
    ctx: usize,
    x: f32,
    y: f32,
    value: Utf8,
    scale: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    align: i32,
) {
    let Some(s) = (unsafe { value.text(16384) }) else {
        return;
    };
    unsafe { list(ctx) }.text(x, y, s, scale, r, g, b, a, align);
}

unsafe extern "C" fn image(
    ctx: usize,
    path: Utf8,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) -> i32 {
    let Some(path) = (unsafe { path.text(4096) }) else {
        return 0;
    };
    i32::from(unsafe { list(ctx) }.draw_image(path, x, y, w, h, r, g, b, a))
}

unsafe extern "C" fn push_clip(ctx: usize, x: f32, y: f32, w: f32, h: f32) {
    unsafe { list(ctx) }.push_clip(x, y, w, h);
}

unsafe extern "C" fn pop_clip(ctx: usize) {
    unsafe { list(ctx) }.pop_clip();
}

unsafe extern "C" fn canvas_create(ctx: usize, width: u32, height: u32) -> u32 {
    unsafe { list(ctx) }.canvas_create(width, height)
}

unsafe extern "C" fn canvas_update(
    ctx: usize,
    id: u32,
    rgba: *const u8,
    byte_len: usize,
    stride_bytes: u32,
) -> i32 {
    i32::from(unsafe { list(ctx).canvas_update(id, rgba, byte_len, stride_bytes) })
}

unsafe extern "C" fn canvas_draw(
    ctx: usize,
    id: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) -> i32 {
    i32::from(unsafe { list(ctx) }.canvas_draw(id, x, y, w, h, r, g, b, a))
}

unsafe extern "C" fn canvas_destroy(ctx: usize, id: u32) {
    unsafe { list(ctx) }.canvas_destroy(id);
}

unsafe extern "C" fn image_add(
    ctx: usize,
    path: Utf8,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) -> i32 {
    let Some(path) = (unsafe { path.text(4096) }) else {
        return 0;
    };
    i32::from(unsafe { list(ctx) }.draw_image_add(path, x, y, w, h, r, g, b, a))
}

unsafe extern "C" fn image_release(ctx: usize, path: Utf8) -> i32 {
    let Some(path) = (unsafe { path.text(4096) }) else {
        return 0;
    };
    i32::from(unsafe { list(ctx) }.release_image(path))
}

unsafe extern "C" fn image_load_memory(
    ctx: usize,
    key: u64,
    bytes: *const u8,
    len: usize,
    out_w: *mut u32,
    out_h: *mut u32,
) -> i32 {
    if bytes.is_null() || len == 0 || len > (16 << 20) {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
    let Some((w, h)) = unsafe { list(ctx) }.load_image_memory(key, slice) else {
        return 0;
    };
    if !out_w.is_null() {
        unsafe { out_w.write(w) };
    }
    if !out_h.is_null() {
        unsafe { out_h.write(h) };
    }
    1
}

unsafe extern "C" fn image_draw_memory(
    ctx: usize,
    key: u64,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    additive: i32,
) -> i32 {
    let list = unsafe { list(ctx) };
    let ok = if additive != 0 {
        list.draw_memory_image_add(key, x, y, w, h, r, g, b, a)
    } else {
        list.draw_memory_image(key, x, y, w, h, r, g, b, a)
    };
    i32::from(ok)
}

unsafe extern "C" fn image_release_memory(ctx: usize, key: u64) -> i32 {
    i32::from(unsafe { list(ctx) }.release_image_memory(key))
}

unsafe extern "C" fn canvas_update_rect(
    ctx: usize,
    id: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    rgba: *const u8,
    byte_len: usize,
    stride_bytes: u32,
) -> i32 {
    if rgba.is_null() || byte_len == 0 || byte_len > MAX_CANVAS_BYTES {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(rgba, byte_len) };
    i32::from(unsafe { list(ctx) }.canvas_update_rect(id, x, y, w, h, slice, stride_bytes))
}

unsafe extern "C" fn canvas_draw_add(
    ctx: usize,
    id: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) -> i32 {
    i32::from(unsafe { list(ctx) }.canvas_draw_add(id, x, y, w, h, r, g, b, a))
}

unsafe extern "C" fn circle(
    ctx: usize,
    cx: f32,
    cy: f32,
    radius: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    thickness: f32,
) {
    unsafe { list(ctx) }.circle(cx, cy, radius, [r, g, b, a], thickness);
}

unsafe extern "C" fn triangle(
    ctx: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    unsafe { list(ctx) }.triangle((x0, y0), (x1, y1), (x2, y2), [r, g, b, a]);
}

unsafe extern "C" fn rect_gradient(
    ctx: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    corners: *const [f32; 4],
) {
    if corners.is_null() {
        return;
    }
    let [tl, tr, br, bl] = unsafe { corners.cast::<[[f32; 4]; 4]>().read() };
    unsafe { list(ctx) }.rect_gradient(x, y, w, h, tl, tr, br, bl);
}

unsafe extern "C" fn draw_mesh(
    ctx: usize,
    canvas_id: u32,
    vertices: *const MeshVertex,
    vertex_count: usize,
    indices: *const u32,
    index_count: usize,
) {
    if vertices.is_null()
        || indices.is_null()
        || vertex_count == 0
        || index_count < 3
        || vertex_count > MAX_MESH_VERTICES
        || index_count > MAX_MESH_INDICES
    {
        return;
    }
    let verts = unsafe { std::slice::from_raw_parts(vertices, vertex_count) };
    let idxs = unsafe { std::slice::from_raw_parts(indices, index_count) };
    unsafe { list(ctx) }.draw_mesh(canvas_id, verts, idxs);
}

pub(super) fn partial_press(surface: &Overlay, view: &pengvin_loader::keyboard_events::PartialPressView) {
    let s = (surface.height / 1080.0).min(surface.width / 1920.0).clamp(0.65, 2.5);
    let text_scale = 0.92 * (surface.height / 1080.0).clamp(0.7, 1.0);
    let title = "Partial press";
    let (title_w, text_h) = surface.measure(title, text_scale);
    let label_w = view.rows.iter().map(|row| surface.measure(row.label, text_scale).0).fold(0.0, f32::max);
    let (value_w, _) = surface.measure("100%", text_scale);
    let (pad_x, pad_y, gap, row_gap) = (14.0 * s, 10.0 * s, 12.0 * s, 6.0 * s);
    let bar_w = 120.0 * s;
    let bar_h = (5.0 * s).max(2.0);
    let w = (pad_x * 2.0 + label_w + gap + bar_w + gap + value_w).max(pad_x * 2.0 + title_w);
    let row_h = text_h + row_gap;
    let h = pad_y * 2.0 + text_h + row_gap + row_h * view.rows.len() as f32 - row_gap;
    let x = (surface.width - w) / 2.0;
    let y = 24.0 * s;
    surface.rect(x, y, w, h, [0.05, 0.05, 0.06, 0.88], 6.0 * s);
    surface.text(x + pad_x, y + pad_y, title, text_scale, [0.6, 0.6, 0.62, 1.0], 0);
    for (index, row) in view.rows.iter().enumerate() {
        let row_y = y + pad_y + text_h + row_gap + row_h * index as f32;
        let selected = index == view.selected;
        if selected {
            surface.rect(x + pad_x / 2.0, row_y - row_gap / 2.0, w - pad_x, row_h, [1.0, 1.0, 1.0, 0.1], 4.0 * s);
        }
        let ink = if selected { [1.0, 1.0, 1.0, 1.0] } else { [0.6, 0.6, 0.62, 1.0] };
        surface.text(x + pad_x, row_y, row.label, text_scale, ink, 0);
        let bar_x = x + pad_x + label_w + gap;
        let bar_y = row_y + (text_h - bar_h) / 2.0;
        surface.rect(bar_x, bar_y, bar_w, bar_h, [0.3, 0.3, 0.32, 1.0], bar_h / 2.0);
        let filled = bar_w * f32::from(row.percent.min(100)) / 100.0;
        let fill = if row.held { [0.35, 0.85, 0.45, 1.0] } else { ink };
        surface.rect(bar_x, bar_y, filled, bar_h, fill, bar_h / 2.0);
        surface.text(x + w - pad_x, row_y, &format!("{}%", row.percent), text_scale, ink, 2);
    }
}

pub(super) fn render(
    request: Request,
    images: &mut Images,
    draw: impl FnOnce(&Overlay),
) -> Option<SampledPanel> {
    let (w, h) = request.output;
    let mut list = List::new(request.output, images);
    draw(&Overlay {
        size: size_of::<Overlay>() as u32,
        ctx: std::ptr::from_mut(&mut list) as usize,
        width: w as f32,
        height: h as f32,
        rect,
        outline,
        line,
        text,
        measure,
        image,
        push_clip,
        pop_clip,
        canvas_create,
        canvas_update,
        canvas_draw,
        canvas_destroy,
        image_add,
        image_release,
        image_load_memory,
        image_draw_memory,
        image_release_memory,
        canvas_update_rect,
        canvas_draw_add,
        circle,
        triangle,
        rect_gradient,
        draw_mesh,
    });
    list.finish(request)
}

/// Like the performance HUD, generation uses a copy after presentation and
/// cannot alpha-blend. Skip transparent runs and recover straight colour.
pub(super) fn for_copy(
    panel: &SampledPanel,
    format: VkFormat,
    buffer: VkBuffer,
    dest: &mut [u32],
) -> Option<Painted> {
    let encode = encode::encoder(
        format,
        panel.request.pq.then(|| crate::vk::hdr_settings::settings().ui_white),
    )?;
    let (width, height) = panel.size;
    let (ow, oh) = panel.request.output;
    let x = (panel.placement[0] * ow as f32).round() as u32;
    let y = (panel.placement[1] * oh as f32).round() as u32;
    let mut alpha = Vec::with_capacity(panel.pixels.len());
    for (out, &[r, g, b, a]) in dest.iter_mut().zip(&panel.pixels) {
        alpha.push(a);
        if a >= 128 {
            let a = u16::from(a);
            *out = encode([r, g, b].map(|v| ((u16::from(v) * 255 + a / 2) / a).min(255) as u8));
        }
    }
    let runs = encode::drawn_runs(&alpha, width as usize);
    if runs.is_empty() {
        return None;
    }
    Some(Painted {
        buffer,
        place: Place::Pixels(x, y),
        size: VkExtent2D { width, height },
        regions: Some(run_regions(&runs, width).into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_request(output: (u32, u32)) -> Request {
        Request {
            level: super::super::Level::Off,
            output,
            pq: false,
            shown: None,
            made: None,
        }
    }

    #[test]
    fn overlay_crops_clips_and_composites_a_tinted_png_over_transparency() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("icon.png");
        RgbaImage::from_pixel(1, 1, image::Rgba([255, 255, 255, 128]))
            .save(&file)
            .unwrap();
        let request = test_request((8, 8));
        let mut images = Images::default();
        let panel = render(request, &mut images, |d| unsafe {
            (d.rect)(d.ctx, -1., 2., 3., 1., 1., 0., 0., 0.5, 0.);
            assert_eq!(
                (d.image)(
                    d.ctx,
                    Utf8::new(file.to_str().unwrap()),
                    1.,
                    2.,
                    2.,
                    2.,
                    0.,
                    1.,
                    0.,
                    1.
                ),
                1
            );
        })
        .unwrap();
        assert_eq!(panel.size, (3, 2));
        assert_eq!(panel.placement, [0., 0.25, 0.375, 0.5]);
        assert_eq!(
            panel.pixels[..4],
            [
                [128, 0, 0, 128],
                [64, 128, 0, 192],
                [0, 128, 0, 128],
                [0; 4]
            ]
        );
        let mut pixels = [0u32; 6];
        let copied = for_copy(
            &panel,
            crate::vk::ffi::VK_FORMAT_R8G8B8A8_UNORM,
            Default::default(),
            &mut pixels,
        )
        .unwrap();
        assert_eq!(copied.place.at(copied.size, (8, 8)), Some((0, 2)));
        assert_eq!(copied.place.at(copied.size, (8, 3)), None);
        assert_eq!(pixels[0].to_le_bytes(), [255, 0, 0, 255]);
        let regions = copied.regions.unwrap();
        assert_eq!(regions.len(), 2);
        assert_eq!(
            (regions[1].imageOffset.x, regions[1].imageExtent.width),
            (1, 2)
        );
        assert!(render(request, &mut images, |_| {}).is_none());
    }

    #[test]
    fn nested_clip_stack_culls_disjoint_items_and_clips_rect_line_text_and_canvas_pixels() {
        let request = test_request((32, 32));
        let mut images = Images::default();

        // Items completely outside an active or disjoint clip produce no panel at all.
        let culled = render(request, &mut images, |d| unsafe {
            (d.push_clip)(d.ctx, 4., 4., 6., 6.);
            (d.rect)(d.ctx, 12., 12., 8., 8., 1., 0., 0., 1., 0.);
            (d.push_clip)(d.ctx, 20., 20., 4., 4.);
            (d.rect)(d.ctx, 0., 0., 32., 32., 0., 1., 0., 1., 0.);
            (d.pop_clip)(d.ctx);
            (d.pop_clip)(d.ctx);
        });
        assert!(culled.is_none());

        // Anchor the panel across [0..16, 0..16] with a dim pixel at corners so canvas covers 16x16,
        // then draw rect, line, text, and canvas icon inside nested clip [4..10, 4..10].
        let panel = render(request, &mut images, |d| unsafe {
            (d.rect)(d.ctx, 0., 0., 1., 1., 0., 0., 1., 1., 0.);
            (d.rect)(d.ctx, 15., 15., 1., 1., 0., 0., 1., 1., 0.);

            let cid = (d.canvas_create)(d.ctx, 2, 2);
            assert_ne!(cid, 0);
            let tex = [255_u8, 255, 0, 255].repeat(4);
            assert_eq!((d.canvas_update)(d.ctx, cid, tex.as_ptr(), tex.len(), 0), 1);

            (d.push_clip)(d.ctx, 2., 2., 12., 12.);
            (d.push_clip)(d.ctx, 4., 4., 6., 6.);
            // Intersection is [4..10, 4..10]. Draw primitives overflowing all four sides:
            (d.rect)(d.ctx, 0., 0., 16., 16., 1., 0., 0., 1., 0.);
            (d.line)(d.ctx, 0., 5., 15., 5., 0., 1., 0., 1., 3.);
            (d.text)(d.ctx, 1., 1., Utf8::new("WWWW"), 1., 1., 1., 1., 1., 0);
            assert_eq!(
                (d.canvas_draw)(d.ctx, cid, 2., 2., 12., 12., 1., 1., 1., 1.),
                1
            );
            (d.pop_clip)(d.ctx);
            (d.pop_clip)(d.ctx);
            // Extra pop on empty stack is a safe no-op.
            (d.pop_clip)(d.ctx);
        })
        .unwrap();

        assert_eq!(panel.size, (16, 16));
        for y in 0..16_usize {
            for x in 0..16_usize {
                let px = panel.pixels[y * 16 + x];
                let in_anchor = (x == 0 && y == 0) || (x == 15 && y == 15);
                let in_clip = (4..10).contains(&x) && (4..10).contains(&y);
                if in_anchor {
                    assert_eq!(px, [0, 0, 255, 255], "anchor at ({x}, {y})");
                } else if in_clip {
                    assert_ne!(px[3], 0, "clipped interior at ({x}, {y}) should be painted");
                } else {
                    assert_eq!(px, [0, 0, 0, 0], "bleed outside clip at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn scaled_text_measurement_matches_rendered_bounds_across_scales() {
        let request = test_request((512, 512));
        let mut images = Images::default();
        let cases = [
            ("downscaled_label", "Signal", 0.5_f32),
            ("native_value", "Signal", 1.0),
            ("upscaled_alpha", "Signal", 2.5),
            ("large_display_digits", "120.5", 3.0),
            ("non_finite_defaults_to_one", "Signal", f32::NAN),
        ];
        let mut widths = Vec::new();
        let mut heights = Vec::new();
        for (name, sample, scale) in cases {
            let mut measured = (0.0_f32, 0.0_f32);
            let panel = render(request, &mut images, |d| unsafe {
                (d.measure)(
                    d.ctx,
                    Utf8::new(sample),
                    scale,
                    &mut measured.0,
                    &mut measured.1,
                );
                (d.text)(d.ctx, 10., 10., Utf8::new(sample), scale, 1., 1., 1., 1., 0);
            })
            .unwrap();
            assert_eq!(
                panel.size,
                (measured.0 as u32, measured.1 as u32),
                "case {name}: measure must match rendered panel bounds"
            );
            assert!(
                panel.pixels.iter().any(|p| p[3] > 0),
                "case {name}: rendered glyphs must emit visible coverage"
            );
            widths.push(measured.0);
            heights.push(measured.1);
        }
        // 0.5x < 1.0x < 2.5x monotonically in both width and height; NaN matches 1.0x.
        assert!(widths[0] < widths[1] && widths[1] < widths[2]);
        assert!(heights[0] < heights[1] && heights[1] < heights[2]);
        assert_eq!((widths[4], heights[4]), (widths[1], heights[1]));
    }

    #[test]
    fn streaming_canvases_validate_bounds_strides_and_isolate_mid_frame_updates() {
        let request = test_request((16, 16));
        let mut images = Images::default();
        let panel = render(request, &mut images, |d| unsafe {
            for (bad_w, bad_h) in [(0, 4), (4, 0), (2049, 1), (1, 2049)] {
                assert_eq!((d.canvas_create)(d.ctx, bad_w, bad_h), 0);
            }

            let id = (d.canvas_create)(d.ctx, 2, 2);
            assert_ne!(id, 0);

            // Reject null buffer, unknown id, undersized stride, and short byte_len.
            let padded = [
                255_u8, 0, 0, 255, 0, 255, 0, 255, 99, 99, 99, 99, // row 0 + 4B pad
                0, 0, 255, 255, 255, 255, 255,
                255, // row 1 (8B needed, no trailing pad required)
            ];
            assert_eq!((d.canvas_update)(d.ctx, id, std::ptr::null(), 16, 0), 0);
            assert_eq!(
                (d.canvas_update)(d.ctx, id + 99, padded.as_ptr(), padded.len(), 12),
                0
            );
            assert_eq!(
                (d.canvas_update)(d.ctx, id, padded.as_ptr(), padded.len(), 7),
                0
            );
            assert_eq!((d.canvas_update)(d.ctx, id, padded.as_ptr(), 19, 12), 0);
            assert_eq!(
                (d.canvas_update)(d.ctx, id, padded.as_ptr(), padded.len(), 12),
                1
            );

            // Draw first snapshot at (0, 0), then overwrite same canvas mid-frame and draw at (2, 0).
            assert_eq!(
                (d.canvas_draw)(d.ctx, id, 0., 0., 2., 2., 1., 1., 1., 1.),
                1
            );
            let solid_green = [0_u8, 200, 0, 255].repeat(4);
            assert_eq!(
                (d.canvas_update)(d.ctx, id, solid_green.as_ptr(), solid_green.len(), 0),
                1
            );
            assert_eq!(
                (d.canvas_draw)(d.ctx, id, 2., 0., 2., 2., 1., 1., 1., 1.),
                1
            );

            (d.canvas_destroy)(d.ctx, id);
            assert_eq!(
                (d.canvas_draw)(d.ctx, id, 0., 0., 2., 2., 1., 1., 1., 1.),
                0
            );
        })
        .unwrap();

        assert_eq!(panel.size, (4, 2));
        // Left 2x2 preserved first snapshot despite mid-frame update; right 2x2 shows second snapshot.
        assert_eq!(panel.pixels[0], [255, 0, 0, 255]);
        assert_eq!(panel.pixels[1], [0, 255, 0, 255]);
        assert_eq!(panel.pixels[2], [0, 200, 0, 255]);
        assert_eq!(panel.pixels[4], [0, 0, 255, 255]);
        assert_eq!(images.canvas_bytes, 0);
    }

    fn render_list(
        request: Request,
        images: &mut Images,
        draw: impl FnOnce(&mut List<'_>),
    ) -> Option<SampledPanel> {
        let mut list = List::new(request.output, images);
        draw(&mut list);
        list.finish(request)
    }

    fn encode_image_bytes(img: &RgbaImage, format: image::ImageFormat) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let dyn_img = match format {
            image::ImageFormat::Jpeg => image::DynamicImage::ImageRgba8(img.clone()).to_rgb8().into(),
            _ => image::DynamicImage::ImageRgba8(img.clone()),
        };
        dyn_img.write_to(&mut cursor, format).unwrap();
        cursor.into_inner()
    }

    #[test]
    fn a_mods_text_is_as_wide_as_in_segoe_ui_at_every_resolution() {
        // Their widths in Segoe UI Semibold, in em.
        let lines = [
            ("Player", 2.83_f32),
            ("Weather and time", 8.276),
            ("Spawn vehicles, people, animals and objects.", 20.525),
        ];
        let mut images = Images::default();
        for rows in [720, 900, 1080, 1440, 1600, 2160] {
            let draw = |surface: &Overlay| {
                for size in [0.0135_f32, 0.018, 0.025, 0.05] {
                    let scale = pengvin_loader::mods::text_scale(surface, size);
                    for (line, em) in lines {
                        let mut width = 0.0;
                        let text = Utf8::new(line);
                        unsafe { (surface.measure)(surface.ctx, text, scale, &mut width, std::ptr::null_mut()) };
                        let want = em * size * rows as f32;
                        // Inter's letters differ by a few percent each, and widths are whole pixels.
                        assert!(
                            (width - want).abs() <= want * 0.045 + 1.0,
                            "{rows} rows, size {size}, {line:?}: {width} px, want {want}"
                        );
                    }
                }
            };
            let _ = render(test_request((rows * 16 / 9, rows)), &mut images, draw);
        }
    }

    #[test]
    fn text_scale_supports_up_to_16x_and_matches_rendered_bounds() {
        let request = test_request((512, 512));
        let mut images = Images::default();
        let cases = [
            ("4x_alpha", "A", 4.0_f32),
            ("8x_alpha", "A", 8.0),
            ("16x_alpha", "A", 16.0),
            ("clamped_24x_alpha", "A", 24.0),
            ("16x_digits", "8", 16.0),
        ];
        let mut sizes = Vec::new();
        for (name, sample, scale) in cases {
            let mut measured = (0.0_f32, 0.0_f32);
            let panel = render_list(request, &mut images, |l| {
                measured = l.measure(sample, scale);
                l.text(4.0, 4.0, sample, scale, 1.0, 1.0, 1.0, 1.0, 0);
            })
            .unwrap();
            assert_eq!(
                panel.size,
                (measured.0 as u32, measured.1 as u32),
                "case {name}: measure must match rendered bounds"
            );
            assert!(
                panel.pixels.iter().any(|p| p[3] > 0),
                "case {name}: must emit visible glyph pixels"
            );
            sizes.push(panel.size);
        }
        assert!(sizes[0].0 < sizes[1].0 && sizes[1].0 < sizes[2].0);
        assert!(sizes[0].1 < sizes[1].1 && sizes[1].1 < sizes[2].1);
        assert_eq!(sizes[3], sizes[2], "24x must clamp to 16x");
    }

    #[test]
    fn file_and_memory_images_decode_webp_bmp_and_gif() {
        // Independently encoded 2x2 red images; GIF has a second, blue frame.
        // The static HUD image API must decode only its first frame.
        let cases: &[(&str, &[u8])] = &[
            (
                "webp",
                &[
                    0x52, 0x49, 0x46, 0x46, 0x1c, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50,
                    0x38, 0x4c, 0x0f, 0x00, 0x00, 0x00, 0x2f, 0x01, 0x40, 0x00, 0x00, 0x07, 0x10, 0xfd,
                    0x8f, 0xfe, 0x07, 0x22, 0xa2, 0xff, 0x01, 0x00,
                ],
            ),
            (
                "bmp",
                &[
                    0x42, 0x4d, 0x46, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00,
                    0x00, 0x28, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
                    0x01, 0x00, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0xc4,
                    0x0e, 0x00, 0x00, 0xc4, 0x0e, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                    0x00, 0x00, 0x00, 0x00, 0xff, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff,
                    0x00, 0x00, 0xff, 0x00, 0x00,
                ],
            ),
            (
                "gif",
                &[
                    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x02, 0x00, 0x02, 0x00, 0x81, 0x00, 0x00,
                    0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21,
                    0xff, 0x0b, 0x4e, 0x45, 0x54, 0x53, 0x43, 0x41, 0x50, 0x45, 0x32, 0x2e, 0x30,
                    0x03, 0x01, 0x00, 0x00, 0x00, 0x21, 0xf9, 0x04, 0x00, 0x0a, 0x00, 0x00, 0x00,
                    0x2c, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x02, 0x00, 0x00, 0x08, 0x06, 0x00,
                    0x01, 0x08, 0x04, 0x10, 0x10, 0x00, 0x21, 0xf9, 0x04, 0x01, 0x0a, 0x00, 0x01,
                    0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x02, 0x00, 0x81, 0x00, 0x00,
                    0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x06, 0x00,
                    0x01, 0x08, 0x04, 0x10, 0x10, 0x00, 0x3b,
                ],
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        for &(format, bytes) in cases {
            let mut images = Images::with_cache_limit(1024);
            assert_eq!(images.load_image_memory(1, bytes), Some((2, 2)), "{format}");
            let decoded = images.get_memory(1).unwrap();
            assert_eq!(decoded.as_raw(), &[255, 0, 0, 255].repeat(4), "{format}");
            assert_eq!(images.load_image_memory(2, &bytes[..20]), None, "{format}");

            let path = dir.path().join(format!("red.{format}"));
            std::fs::write(&path, bytes).unwrap();
            let decoded = images.get(path.to_str().unwrap()).unwrap();
            assert_eq!(decoded.dimensions(), (2, 2), "{format}");
            assert_eq!(decoded.as_raw(), &[255, 0, 0, 255].repeat(4), "{format}");
            assert!(images.release_image(path.to_str().unwrap()));
            std::fs::write(&path, &bytes[..20]).unwrap();
            assert!(images.get(path.to_str().unwrap()).is_none(), "{format}");
        }
    }

    #[test]
    fn lru_image_cache_evicts_oldest_entry_and_handles_release_and_memory_decode() {
        let dir = tempfile::tempdir().unwrap();
        let path_a = dir.path().join("a.png");
        let path_b = dir.path().join("b.png");
        let path_c = dir.path().join("c.png");
        // Each 16x16 RGBA image is 1024 decoded bytes; limit 2048 holds exactly 2 entries.
        RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255]))
            .save(&path_a)
            .unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([0, 255, 0, 255]))
            .save(&path_b)
            .unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([0, 0, 255, 255]))
            .save(&path_c)
            .unwrap();

        let sa = path_a.to_str().unwrap();
        let sb = path_b.to_str().unwrap();
        let sc = path_c.to_str().unwrap();

        let mut images = Images::with_cache_limit(2048);
        assert_eq!(images.get(sa).unwrap().get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(images.get(sb).unwrap().get_pixel(0, 0).0, [0, 255, 0, 255]);
        assert_eq!(images.cached_bytes(), 2048);

        // Touch A so B becomes least-recently-used, then overwrite both on disk.
        assert_eq!(images.get(sa).unwrap().get_pixel(0, 0).0, [255, 0, 0, 255]);
        RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]))
            .save(&path_a)
            .unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([40, 50, 60, 255]))
            .save(&path_b)
            .unwrap();

        // Loading C evicts only B (LRU), keeping A cached with its original pixels.
        assert_eq!(images.get(sc).unwrap().get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(images.cached_bytes(), 2048);
        assert_eq!(
            images.get(sa).unwrap().get_pixel(0, 0).0,
            [255, 0, 0, 255],
            "recently used A must remain cached"
        );
        assert!(images.files.contains_key(sc));
        assert!(!images.files.contains_key(sb), "LRU entry B must be evicted");

        // Releasing A forces next get() to reload updated pixels from disk.
        assert!(images.release_image(sa));
        assert!(!images.release_image(sa));
        assert_eq!(images.cached_bytes(), 1024);
        assert_eq!(images.get(sa).unwrap().get_pixel(0, 0).0, [10, 20, 30, 255]);

        // In-memory PNG & JPEG decode, shared LRU budget, key replacement, and release.
        let png_bytes = encode_image_bytes(
            &RgbaImage::from_pixel(16, 16, image::Rgba([200, 100, 50, 255])),
            image::ImageFormat::Png,
        );
        let jpg_bytes = encode_image_bytes(
            &RgbaImage::from_pixel(4, 4, image::Rgba([250, 250, 250, 255])),
            image::ImageFormat::Jpeg,
        );
        assert_eq!(images.load_image_memory(1, &[]), None);
        assert_eq!(images.load_image_memory(1, b"not an image"), None);
        assert_eq!(images.load_image_memory(7, &png_bytes), Some((16, 16)));
        assert_eq!(images.cached_bytes(), 2048);
        assert!(
            !images.files.contains_key(sc),
            "memory decode must evict LRU file C"
        );
        assert_eq!(
            images.get_memory(7).unwrap().get_pixel(0, 0).0,
            [200, 100, 50, 255]
        );
        // Replacing existing key 7 with smaller 4x4 JPEG updates byte accounting cleanly.
        assert_eq!(images.load_image_memory(7, &jpg_bytes), Some((4, 4)));
        assert_eq!(images.cached_bytes(), 1024 + 4 * 4 * 4);
        assert!(images.release_image_memory(7));
        assert!(!images.release_image_memory(7));
        assert!(images.get_memory(7).is_none());
        assert_eq!(images.cached_bytes(), 1024);
    }

    #[test]
    fn canvas_update_rect_updates_only_subrect_validates_bounds_and_preserves_cow() {
        let request = test_request((16, 8));
        let mut images = Images::default();
        let id = images.create_canvas(8, 8);
        assert_ne!(id, 0);
        let red = [255_u8, 0, 0, 255].repeat(64);
        assert!(unsafe { images.update_canvas(id, red.as_ptr(), red.len(), 0) });

        // 4x2 green patch with 4-byte row padding (stride 20, last row needs only 16 bytes).
        let mut padded_green = Vec::new();
        for _ in 0..4 {
            padded_green.extend_from_slice(&[0, 255, 0, 255]);
        }
        padded_green.extend_from_slice(&[99, 99, 99, 99]); // row 0 padding
        for _ in 0..4 {
            padded_green.extend_from_slice(&[0, 255, 0, 255]);
        }

        let invalid_cases = [
            ("zero_id", 0, 0, 0, 1, 1, padded_green.as_slice(), 0),
            ("unknown_id", id + 99, 0, 0, 1, 1, padded_green.as_slice(), 0),
            ("zero_w", id, 0, 0, 0, 2, padded_green.as_slice(), 0),
            ("zero_h", id, 0, 0, 2, 0, padded_green.as_slice(), 0),
            ("x_oob", id, 5, 0, 4, 2, padded_green.as_slice(), 20),
            ("y_oob", id, 0, 7, 4, 2, padded_green.as_slice(), 20),
            ("x_overflow", id, u32::MAX, 0, 1, 1, padded_green.as_slice(), 0),
            ("small_stride", id, 0, 0, 4, 2, padded_green.as_slice(), 15),
            ("short_slice", id, 2, 3, 4, 2, &padded_green[..35], 20),
        ];
        for (name, cid, x, y, w, h, slice, stride) in invalid_cases {
            assert!(
                !images.canvas_update_rect(cid, x, y, w, h, slice, stride),
                "case {name} must fail"
            );
        }

        let panel = render_list(request, &mut images, |l| {
            assert!(l.canvas_draw(id, 0.0, 0.0, 8.0, 8.0, 1.0, 1.0, 1.0, 1.0));
            assert!(l.canvas_update_rect(id, 2, 3, 4, 2, &padded_green, 20));
            assert!(l.canvas_draw(id, 8.0, 0.0, 8.0, 8.0, 1.0, 1.0, 1.0, 1.0));
        })
        .unwrap();

        assert_eq!(panel.size, (16, 8));
        for y in 0..8_usize {
            for x in 0..8_usize {
                assert_eq!(
                    panel.pixels[y * 16 + x],
                    [255, 0, 0, 255],
                    "first snapshot at ({x}, {y}) must be preserved via CoW"
                );
                let expected = if (2..6).contains(&x) && (3..5).contains(&y) {
                    [0, 255, 0, 255]
                } else {
                    [255, 0, 0, 255]
                };
                assert_eq!(
                    panel.pixels[y * 16 + (8 + x)],
                    expected,
                    "updated snapshot at ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn additive_blending_applies_overdrive_and_saturation_for_file_memory_and_canvas() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("glow.png");
        RgbaImage::from_pixel(2, 2, image::Rgba([100, 100, 100, 255]))
            .save(&file)
            .unwrap();
        let mem_png = encode_image_bytes(
            &RgbaImage::from_pixel(2, 2, image::Rgba([100, 200, 0, 255])),
            image::ImageFormat::Png,
        );
        let black_png = encode_image_bytes(
            &RgbaImage::from_pixel(2, 2, image::Rgba([0, 0, 0, 255])),
            image::ImageFormat::Png,
        );

        let request = test_request((16, 4));
        let mut images = Images::default();
        assert_eq!(images.load_image_memory(10, &mem_png), Some((2, 2)));
        assert_eq!(images.load_image_memory(11, &black_png), Some((2, 2)));
        let cid = images.create_canvas(2, 2);
        let canvas_src = [100_u8, 100, 100, 255].repeat(4);
        assert!(unsafe { images.update_canvas(cid, canvas_src.as_ptr(), canvas_src.len(), 0) });

        let panel = render_list(request, &mut images, |l| {
            // Missing sources return false cleanly.
            assert!(!l.draw_image_add("/nonexistent/glow.png", 0., 0., 2., 2., 1., 1., 1., 1.));
            assert!(!l.draw_memory_image_add(999, 0., 0., 2., 2., 1., 1., 1., 1.));
            assert!(!l.canvas_draw_add(999, 0., 0., 2., 2., 1., 1., 1., 1.));

            // [0..2]: file image add over opaque base [100, 50, 20, 255] with overdrive [1.5, 1.0, 0.5, 0.5].
            l.rect(0.0, 0.0, 2.0, 2.0, 100.0 / 255.0, 50.0 / 255.0, 20.0 / 255.0, 1.0, 0.0);
            assert!(l.draw_image_add(
                file.to_str().unwrap(),
                0.0,
                0.0,
                2.0,
                2.0,
                1.5,
                1.0,
                0.5,
                0.5
            ));

            // [2..4]: memory image add with 3.0 tint clamped to 2.0 -> [200, 255, 0, 255].
            assert!(l.draw_memory_image_add(10, 2.0, 0.0, 2.0, 2.0, 3.0, 2.0, 1.0, 1.0));

            // [4..6]: canvas add with 2.0 red overdrive over transparent -> [200, 100, 50, 200].
            assert!(l.canvas_draw_add(cid, 4.0, 0.0, 2.0, 2.0, 2.0, 1.0, 0.5, 1.0));

            // [6..8]: pure black additive pixel over transparent must remain transparent [0, 0, 0, 0].
            assert!(l.draw_memory_image_add(11, 6.0, 0.0, 2.0, 2.0, 2.0, 2.0, 2.0, 1.0));
        })
        .unwrap();

        assert_eq!(panel.size, (8, 2));
        assert_eq!(panel.pixels[0], [175, 100, 45, 255]);
        assert_eq!(panel.pixels[2], [200, 255, 0, 255]);
        assert_eq!(panel.pixels[4], [200, 100, 50, 200]);
        assert_eq!(panel.pixels[6], [0, 0, 0, 0]);
    }

    #[test]
    fn vector_primitives_rasterize_circle_triangle_and_gradient_with_clipping() {
        let request = test_request((32, 32));
        let mut images = Images::default();

        // Filled circle: solid center, anti-aliased rim, empty exterior.
        let filled = render_list(request, &mut images, |l| {
            l.circle(16.0, 16.0, 6.0, [1.0, 0.0, 0.0, 1.0], 0.0);
        })
        .unwrap();
        let ox = (filled.placement[0] * 32.0).round() as usize;
        let oy = (filled.placement[1] * 32.0).round() as usize;
        let w = filled.size.0 as usize;
        let at = |panel: &SampledPanel, px: usize, py: usize| -> [u8; 4] {
            let lx = px - (panel.placement[0] * 32.0).round() as usize;
            let ly = py - (panel.placement[1] * 32.0).round() as usize;
            panel.pixels[ly * panel.size.0 as usize + lx]
        };
        assert_eq!(at(&filled, 16, 16), [255, 0, 0, 255]);
        assert!(
            filled.pixels.iter().any(|p| p[3] > 0 && p[3] < 255),
            "filled circle must emit smooth anti-aliased edge coverage"
        );
        assert_eq!(filled.pixels[0], [0, 0, 0, 0], "bbox corner at ({ox},{oy}) must be empty");
        assert!(w >= 12);

        // Stroked ring: empty center, painted rim at exact radius 6.
        let ring = render_list(request, &mut images, |l| {
            l.circle(16.5, 16.5, 6.0, [0.0, 1.0, 0.0, 1.0], 2.0);
        })
        .unwrap();
        assert_eq!(at(&ring, 16, 16), [0, 0, 0, 0], "stroked ring center must stay transparent");
        assert_eq!(at(&ring, 22, 16), [0, 255, 0, 255], "stroked ring perimeter must be painted");

        // Triangle: CW and CCW windings match identically; degenerate collinear triangle is culled.
        let cw = render_list(request, &mut images, |l| {
            l.triangle((4.0, 4.0), (20.0, 4.0), (4.0, 20.0), [0.0, 0.0, 1.0, 1.0]);
        })
        .unwrap();
        let ccw = render_list(request, &mut images, |l| {
            l.triangle((4.0, 4.0), (4.0, 20.0), (20.0, 4.0), [0.0, 0.0, 1.0, 1.0]);
        })
        .unwrap();
        assert_eq!(cw.size, ccw.size);
        assert_eq!(cw.pixels, ccw.pixels);
        assert_eq!(at(&cw, 6, 6), [0, 0, 255, 255]);
        assert_eq!(at(&cw, 18, 18), [0, 0, 0, 0]);
        assert!(
            render_list(request, &mut images, |l| {
                l.triangle((0.0, 0.0), (5.0, 5.0), (10.0, 10.0), [1.0, 1.0, 1.0, 1.0]);
            })
            .is_none()
        );

        // 4-corner bilinear gradient rect clipped to inner sub-region.
        let grad = render_list(request, &mut images, |l| {
            l.rect_gradient(
                0.0,
                0.0,
                8.0,
                8.0,
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
            );
        })
        .unwrap();
        assert_eq!(grad.size, (8, 8));
        assert_eq!(grad.pixels[0], [255, 0, 0, 255]);
        assert_eq!(grad.pixels[7], [0, 255, 0, 255]);
        assert_eq!(grad.pixels[7 * 8], [0, 0, 255, 255]);
        assert_eq!(grad.pixels[7 * 8 + 7], [255, 255, 255, 255]);
        let mid = grad.pixels[3 * 8 + 3];
        assert!(mid[0] > 40 && mid[1] > 40 && mid[2] > 40 && mid[3] == 255);

        // Clip stack enforces zero pixel bleed for circle, triangle, and gradient.
        let clipped = render_list(request, &mut images, |l| {
            l.rect(0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            l.rect(15.0, 15.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            l.push_clip(4.0, 4.0, 6.0, 6.0);
            l.circle(8.0, 8.0, 10.0, [1.0, 0.0, 0.0, 1.0], 0.0);
            l.triangle((0.0, 0.0), (16.0, 0.0), (8.0, 16.0), [0.0, 1.0, 0.0, 1.0]);
            l.rect_gradient(
                0.0,
                0.0,
                16.0,
                16.0,
                [1.0, 1.0, 0.0, 1.0],
                [0.0, 1.0, 1.0, 1.0],
                [1.0, 0.0, 1.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            );
            l.pop_clip();
        })
        .unwrap();
        for y in 0..16_usize {
            for x in 0..16_usize {
                let in_anchor = (x == 0 && y == 0) || (x == 15 && y == 15);
                let in_clip = (4..10).contains(&x) && (4..10).contains(&y);
                let px = clipped.pixels[y * 16 + x];
                if !in_anchor && !in_clip {
                    assert_eq!(px, [0, 0, 0, 0], "bleed outside clip at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn draw_mesh_renders_untextured_and_bilinear_textured_quads_and_honors_clip() {
        use std::mem::offset_of;

        // Pin C ABI vertex layout for immediate-mode draw lists.
        assert_eq!(size_of::<MeshVertex>(), 32);
        assert_eq!(offset_of!(MeshVertex, x), 0);
        assert_eq!(offset_of!(MeshVertex, y), 4);
        assert_eq!(offset_of!(MeshVertex, u), 8);
        assert_eq!(offset_of!(MeshVertex, v), 12);
        assert_eq!(offset_of!(MeshVertex, r), 16);
        assert_eq!(offset_of!(MeshVertex, g), 20);
        assert_eq!(offset_of!(MeshVertex, b), 24);
        assert_eq!(offset_of!(MeshVertex, a), 28);

        let request = test_request((16, 16));
        let mut images = Images::default();

        // Untextured semi-transparent quad: top-left fill rule prevents diagonal cracks or double-blending.
        let quad_untextured = [
            MeshVertex { x: 0.0, y: 0.0, u: 0.0, v: 0.0, r: 1.0, g: 0.0, b: 0.0, a: 0.5 },
            MeshVertex { x: 8.0, y: 0.0, u: 1.0, v: 0.0, r: 0.0, g: 0.0, b: 1.0, a: 0.5 },
            MeshVertex { x: 8.0, y: 8.0, u: 1.0, v: 1.0, r: 0.0, g: 0.0, b: 1.0, a: 0.5 },
            MeshVertex { x: 0.0, y: 8.0, u: 0.0, v: 1.0, r: 1.0, g: 0.0, b: 0.0, a: 0.5 },
        ];
        let indices = [0, 1, 2, 0, 2, 3];
        let solid = render_list(request, &mut images, |l| {
            l.draw_mesh(0, &quad_untextured, &indices);
        })
        .unwrap();
        assert_eq!(solid.size, (8, 8));
        for y in 0..8_usize {
            for x in 0..8_usize {
                let px = solid.pixels[y * 8 + x];
                assert_eq!(
                    px[3], 128,
                    "pixel ({x}, {y}) must be rasterized exactly once with no diagonal seam"
                );
            }
            assert!(
                solid.pixels[y * 8][0] > solid.pixels[y * 8 + 7][0]
                    && solid.pixels[y * 8 + 7][2] > solid.pixels[y * 8][2],
                "row {y} must interpolate red -> blue left to right"
            );
        }

        // Textured quad sampling a 2x2 canvas with bilinear filtering, strictly clipped.
        let cid = images.create_canvas(2, 2);
        let tex_2x2 = [
            255_u8, 0, 0, 255, // (0,0) red
            0, 255, 0, 255, // (1,0) green
            0, 0, 255, 255, // (0,1) blue
            255, 255, 255, 255, // (1,1) white
        ];
        assert!(unsafe { images.update_canvas(cid, tex_2x2.as_ptr(), tex_2x2.len(), 0) });

        let quad_tex = [
            MeshVertex { x: 0.0, y: 0.0, u: 0.0, v: 0.0, r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
            MeshVertex { x: 8.0, y: 0.0, u: 1.0, v: 0.0, r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
            MeshVertex { x: 8.0, y: 8.0, u: 1.0, v: 1.0, r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
            MeshVertex { x: 0.0, y: 8.0, u: 0.0, v: 1.0, r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
        ];
        let textured = render_list(request, &mut images, |l| {
            l.draw_mesh(cid, &quad_tex, &indices);
        })
        .unwrap();
        assert_eq!(textured.size, (8, 8));
        assert_eq!(textured.pixels[0], [255, 0, 0, 255], "top-left samples red texel");
        assert_eq!(textured.pixels[7], [0, 255, 0, 255], "top-right samples green texel");
        assert_eq!(textured.pixels[7 * 8], [0, 0, 255, 255], "bottom-left samples blue texel");
        assert_eq!(textured.pixels[7 * 8 + 7], [255, 255, 255, 255], "bottom-right samples white");
        // Center pixels near UV (0.5, 0.5) blend all 4 texels smoothly.
        let cpx = textured.pixels[3 * 8 + 3];
        assert!(cpx[0] > 80 && cpx[1] > 40 && cpx[2] > 40 && cpx[3] == 255);

        // Clipping + invalid canvas_id / out-of-bounds indices safety.
        let clipped = render_list(request, &mut images, |l| {
            l.rect(0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            l.rect(7.0, 7.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0);
            l.push_clip(2.0, 2.0, 4.0, 4.0);
            l.draw_mesh(cid, &quad_tex, &indices);
            l.pop_clip();
            l.draw_mesh(999, &quad_tex, &indices);
            l.draw_mesh(0, &quad_tex, &[0, 1, 99]);
        })
        .unwrap();
        for y in 0..8_usize {
            for x in 0..8_usize {
                let in_anchor = (x == 0 && y == 0) || (x == 7 && y == 7);
                let in_clip = (2..6).contains(&x) && (2..6).contains(&y);
                let px = clipped.pixels[y * 8 + x];
                if !in_anchor && !in_clip {
                    assert_eq!(px, [0, 0, 0, 0], "mesh bleed outside clip at ({x}, {y})");
                }
            }
        }
    }
}
