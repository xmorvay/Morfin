//! ABI v1.2 `draw2d` table: primitives a mod records from its tick or fibers, published when the
//! tick ends and drawn on the following overlay frames until the next tick replaces them.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pengvin_mod::ext::Draw2dApi;
use pengvin_mod::overlay::{Overlay, Utf8};

const MAX_COMMANDS_PER_TICK: usize = 4096;
const MAX_TEXT_BYTES: usize = 1024;
const MAX_TEXT_SCALE: f32 = 16.0;
/// ABI 2.x normalized text size is the em of Segoe UI Semibold as a fraction of viewport height.
const SAMPLE: &str = "The quick brown fox jumps over the lazy dog";
const SAMPLE_EM: f32 = 20.764;
const MAX_PATH_BYTES: usize = 1024;
const MAX_TEXTURES: usize = 256;
const MAX_TEXTURE_DIM: u32 = 4096;
const MAX_MEMORY_TEXTURE_BYTES: usize = 16 << 20;
const MAX_JPEG_SCAN_BYTES: u64 = 4 << 20;
const MAX_PENDING_EVICTIONS: usize = 1024;
/// The overlay's in-memory image cache is shared with mods that pick their own keys.
const MEMORY_KEY_TAG: u64 = 0xD2D0 << 48;

static NEXT_MEMORY_KEY: AtomicU64 = AtomicU64::new(0);

/// `ctx` is the mod's pinned `ModContext`.
pub(super) fn api(ctx: usize) -> Draw2dApi {
    Draw2dApi {
        ctx,
        rect: rect_ffi,
        line: line_ffi,
        circle: circle_ffi,
        text: text_ffi,
        create_texture: create_texture_ffi,
        create_texture_memory: create_texture_memory_ffi,
        release_texture: release_texture_ffi,
        draw_image: draw_image_ffi,
        draw_image_add: draw_image_add_ffi,
    }
}

fn client<'a>(ctx: usize) -> Option<&'a Client> {
    // SAFETY: `ctx` is the pinned `ModContext` this table was built for.
    unsafe { super::mod_ctx(ctx) }.map(|c| &c.draw2d)
}

unsafe extern "C" fn rect_ffi(ctx: usize, x: f32, y: f32, w: f32, h: f32, rgba: u32) {
    if let Some(c) = client(ctx) {
        c.rect(x, y, w, h, rgba);
    }
}

unsafe extern "C" fn line_ffi(
    ctx: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: f32,
    rgba: u32,
) {
    if let Some(c) = client(ctx) {
        c.line(x0, y0, x1, y1, thickness, rgba);
    }
}

unsafe extern "C" fn circle_ffi(ctx: usize, cx: f32, cy: f32, radius: f32, rgba: u32) {
    if let Some(c) = client(ctx) {
        c.circle(cx, cy, radius, rgba);
    }
}

unsafe extern "C" fn text_ffi(
    ctx: usize,
    text: Utf8,
    x: f32,
    y: f32,
    scale: f32,
    rgba: u32,
    align: i32,
) {
    // SAFETY: the mod keeps `text` readable for the call.
    if let Some(c) = client(ctx)
        && let Some(text) = unsafe { text.text(64 << 10) }
    {
        c.text(text, x, y, scale, rgba, align);
    }
}

unsafe extern "C" fn create_texture_ffi(ctx: usize, path: Utf8) -> i32 {
    // SAFETY: as in `text_ffi`.
    match (client(ctx), unsafe { path.text(MAX_PATH_BYTES) }) {
        (Some(c), Some(path)) => c.create_texture(path),
        _ => -1,
    }
}

unsafe extern "C" fn create_texture_memory_ffi(ctx: usize, data: *const u8, len: usize) -> i32 {
    let Some(c) = client(ctx) else {
        return -1;
    };
    if data.is_null() || len == 0 || len > MAX_MEMORY_TEXTURE_BYTES {
        return -1;
    }
    // SAFETY: the mod keeps `len` bytes at `data` readable for the call.
    c.create_texture_memory(unsafe { std::slice::from_raw_parts(data, len) })
}

unsafe extern "C" fn release_texture_ffi(ctx: usize, id: i32) -> bool {
    client(ctx).is_some_and(|c| c.release_texture(id))
}

unsafe extern "C" fn draw_image_ffi(
    ctx: usize,
    id: i32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    alpha: f32,
) {
    if let Some(c) = client(ctx) {
        c.draw_image(id, x, y, w, h, alpha);
    }
}

unsafe extern "C" fn draw_image_add_ffi(
    ctx: usize,
    id: i32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rgba: u32,
) {
    if let Some(c) = client(ctx) {
        c.draw_image_add(id, x, y, w, h, rgba);
    }
}

enum Command {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rgba: u32,
    },
    Line {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        rgba: u32,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        rgba: u32,
    },
    Text {
        x: f32,
        y: f32,
        scale: f32,
        rgba: u32,
        align: i32,
        text: Box<str>,
    },
    Image {
        id: i32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        tint: [f32; 4],
        additive: bool,
    },
}

#[derive(Default)]
struct Commands {
    staging: Vec<Command>,
    committed: Arc<Vec<Command>>,
}

#[derive(Clone)]
enum Source {
    File(Arc<str>),
    Memory { key: u64, bytes: Arc<[u8]> },
}

#[derive(Clone)]
struct Texture {
    source: Source,
    width: u32,
    height: u32,
}

enum Eviction {
    File(Arc<str>),
    Memory(u64),
}

#[derive(Default)]
struct Textures {
    slots: Vec<Option<Texture>>,
    by_path: HashMap<PathBuf, i32>,
    by_hash: HashMap<[u8; 32], i32>,
    live: usize,
    evictions: Vec<Eviction>,
}

impl Textures {
    fn insert(&mut self, texture: Texture) -> Option<i32> {
        if self.live >= MAX_TEXTURES {
            return None;
        }
        let idx = self
            .slots
            .iter()
            .position(Option::is_none)
            .unwrap_or_else(|| {
                self.slots.push(None);
                self.slots.len() - 1
            });
        self.slots[idx] = Some(texture);
        self.live += 1;
        Some(idx as i32 + 1)
    }

    fn get(&self, id: i32) -> Option<&Texture> {
        self.slots
            .get(usize::try_from(id.checked_sub(1)?).ok()?)?
            .as_ref()
    }

    fn remove(&mut self, id: i32) -> bool {
        let idx = id.checked_sub(1).and_then(|v| usize::try_from(v).ok());
        let Some(texture) = idx
            .and_then(|i| self.slots.get_mut(i))
            .and_then(Option::take)
        else {
            return false;
        };
        self.live -= 1;
        let eviction = match texture.source {
            Source::File(path) => {
                self.by_path.retain(|_, &mut v| v != id);
                Eviction::File(path)
            }
            Source::Memory { key, .. } => {
                self.by_hash.retain(|_, &mut v| v != id);
                Eviction::Memory(key)
            }
        };
        if self.evictions.len() < MAX_PENDING_EVICTIONS {
            self.evictions.push(eviction);
        }
        true
    }
}

/// One mod's recorded primitives and textures.
pub(super) struct Client {
    mod_dir: PathBuf,
    data_dir: PathBuf,
    normalized: AtomicBool,
    has_committed: AtomicBool,
    commands: Mutex<Commands>,
    textures: Mutex<Textures>,
}

impl Client {
    /// Texture paths resolve against `mod_dir` and must stay inside it or `data_dir`.
    pub(super) fn new(mod_dir: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            mod_dir,
            data_dir,
            normalized: AtomicBool::new(false),
            has_committed: AtomicBool::new(false),
            commands: Mutex::default(),
            textures: Mutex::default(),
        }
    }

    /// Switches coordinates to ABI 2.x normalized view fractions (`0..1`) instead of output pixels.
    pub(super) fn set_normalized(&self, on: bool) {
        self.normalized.store(on, Ordering::Release);
    }

    fn commands(&self) -> MutexGuard<'_, Commands> {
        self.commands.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn textures(&self) -> MutexGuard<'_, Textures> {
        self.textures.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, cmd: Command) {
        let mut cmds = self.commands();
        if cmds.staging.len() < MAX_COMMANDS_PER_TICK {
            cmds.staging.push(cmd);
        }
    }

    pub(super) fn begin_tick(&self) {
        self.commands().staging.clear();
    }

    /// Publishes what this tick recorded, replacing the previous tick's list.
    pub(super) fn commit_tick(&self) {
        let mut cmds = self.commands();
        let list = std::mem::take(&mut cmds.staging);
        self.has_committed
            .store(!list.is_empty(), Ordering::Release);
        cmds.committed = Arc::new(list);
    }

    pub(super) fn has_content(&self) -> bool {
        self.has_committed.load(Ordering::Acquire)
    }

    /// Drops the lists and every texture; the overlay forgets them on its next frame.
    pub(super) fn close(&self) {
        {
            let mut cmds = self.commands();
            cmds.staging.clear();
            cmds.committed = Arc::default();
            self.has_committed.store(false, Ordering::Release);
        }
        let mut tex = self.textures();
        for id in 1..=tex.slots.len() as i32 {
            tex.remove(id);
        }
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32, rgba: u32) {
        if rgba & 0xFF != 0 && finite(&[x, y, w, h]) && w > 0.0 && h > 0.0 {
            self.push(Command::Rect { x, y, w, h, rgba });
        }
    }

    fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, rgba: u32) {
        if rgba & 0xFF != 0 && finite(&[x0, y0, x1, y1, thickness]) && thickness > 0.0 {
            self.push(Command::Line {
                x0,
                y0,
                x1,
                y1,
                thickness,
                rgba,
            });
        }
    }

    fn circle(&self, cx: f32, cy: f32, r: f32, rgba: u32) {
        if rgba & 0xFF != 0 && finite(&[cx, cy, r]) && r > 0.0 {
            self.push(Command::Circle { cx, cy, r, rgba });
        }
    }

    fn text(&self, text: &str, x: f32, y: f32, scale: f32, rgba: u32, align: i32) {
        let text = truncate_utf8(text, MAX_TEXT_BYTES);
        if rgba & 0xFF == 0 || text.is_empty() || !finite(&[x, y, scale]) || scale <= 0.0 {
            return;
        }
        let align = if matches!(align, 1 | 2) { align } else { 0 };
        let scale = scale.min(MAX_TEXT_SCALE);
        self.push(Command::Text {
            x,
            y,
            scale,
            rgba,
            align,
            text: text.into(),
        });
    }

    fn draw_image(&self, id: i32, x: f32, y: f32, w: f32, h: f32, alpha: f32) {
        if id > 0 && finite(&[x, y, w, h, alpha]) && w > 0.0 && alpha > 0.0 {
            let tint = [1.0, 1.0, 1.0, alpha.min(1.0)];
            self.push(Command::Image {
                id,
                x,
                y,
                w,
                h,
                tint,
                additive: false,
            });
        }
    }

    /// RGB bytes map onto an overdrive of `0.0..=2.0`, alpha onto `0.0..=1.0`.
    fn draw_image_add(&self, id: i32, x: f32, y: f32, w: f32, h: f32, rgba: u32) {
        if id > 0 && rgba & 0xFF != 0 && finite(&[x, y, w, h]) && w > 0.0 {
            let [r, g, b, a] = unpack_rgba(rgba);
            let tint = [r * 2.0, g * 2.0, b * 2.0, a];
            self.push(Command::Image {
                id,
                x,
                y,
                w,
                h,
                tint,
                additive: true,
            });
        }
    }

    fn create_texture(&self, raw: &str) -> i32 {
        if raw.is_empty() || raw.contains('\0') {
            return -1;
        }
        let normalized = raw.replace('\\', "/");
        let Ok(canonical) = self.mod_dir.join(&normalized).canonicalize() else {
            return -1;
        };
        let jailed = [&self.mod_dir, &self.data_dir]
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| canonical.starts_with(root));
        if !jailed || !canonical.is_file() {
            return -1;
        }
        let Some(path) = canonical.to_str().map(Arc::<str>::from) else {
            return -1;
        };
        if let Some(&id) = self.textures().by_path.get(&canonical) {
            return id;
        }
        let Some((width, height)) = file_dimensions(&canonical) else {
            return -1;
        };
        let mut tex = self.textures();
        if let Some(&id) = tex.by_path.get(&canonical) {
            return id;
        }
        let Some(id) = tex.insert(Texture {
            source: Source::File(path),
            width,
            height,
        }) else {
            return -1;
        };
        tex.by_path.insert(canonical, id);
        id
    }

    fn create_texture_memory(&self, bytes: &[u8]) -> i32 {
        let Some((width, height)) = dimensions(bytes) else {
            return -1;
        };
        let hash = *blake3::hash(bytes).as_bytes();
        let mut tex = self.textures();
        if let Some(&id) = tex.by_hash.get(&hash) {
            return id;
        }
        let key =
            MEMORY_KEY_TAG | (NEXT_MEMORY_KEY.fetch_add(1, Ordering::Relaxed) & !(0xFFFF << 48));
        let source = Source::Memory {
            key,
            bytes: Arc::from(bytes),
        };
        let Some(id) = tex.insert(Texture {
            source,
            width,
            height,
        }) else {
            return -1;
        };
        tex.by_hash.insert(hash, id);
        id
    }

    fn release_texture(&self, id: i32) -> bool {
        self.textures().remove(id)
    }

    /// Draws the committed list onto `surface`, after evicting released textures from its cache.
    pub(super) fn render(&self, surface: &Overlay) {
        let evictions = std::mem::take(&mut self.textures().evictions);
        for eviction in evictions {
            match eviction {
                Eviction::File(path) => surface.image_release(&path),
                Eviction::Memory(key) => surface.image_release_memory(key),
            };
        }
        if !self.has_content() {
            return;
        }
        let normalized = self.normalized.load(Ordering::Acquire);
        let (vw, vh) = (surface.width, surface.height);
        if normalized && (!vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0) {
            return;
        }
        let mut scales: Vec<(f32, f32)> = Vec::new();
        let list = Arc::clone(&self.commands().committed);
        for cmd in list.iter() {
            match *cmd {
                Command::Rect { x, y, w, h, rgba } => {
                    let (x, y, w, h) = if normalized {
                        (x * vw, y * vh, w * vw, h * vh)
                    } else {
                        (x, y, w, h)
                    };
                    surface.rect(x, y, w, h, unpack_rgba(rgba), 0.0);
                }
                Command::Line {
                    x0,
                    y0,
                    x1,
                    y1,
                    thickness,
                    rgba,
                } => {
                    let (x0, y0, x1, y1, thickness) = if normalized {
                        (
                            x0 * vw,
                            y0 * vh,
                            x1 * vw,
                            y1 * vh,
                            (thickness * vh).clamp(1.0, 64.0),
                        )
                    } else {
                        (x0, y0, x1, y1, thickness)
                    };
                    surface.line(x0, y0, x1, y1, unpack_rgba(rgba), thickness);
                }
                Command::Circle { cx, cy, r, rgba } => {
                    let (cx, cy, r) = if normalized {
                        (cx * vw, cy * vh, r * vh)
                    } else {
                        (cx, cy, r)
                    };
                    surface.circle(cx, cy, r, unpack_rgba(rgba), 0.0);
                }
                Command::Text {
                    x,
                    y,
                    scale,
                    rgba,
                    align,
                    ref text,
                } => {
                    let (x, y, scale) = if normalized {
                        let resolved = scales
                            .iter()
                            .find(|&&(sz, _)| sz == scale)
                            .map(|&(_, sc)| sc)
                            .unwrap_or_else(|| {
                                let sc = normalized_text_scale(surface, scale);
                                scales.push((scale, sc));
                                sc
                            });
                        (x * vw, y * vh, resolved)
                    } else {
                        (x, y, scale)
                    };
                    surface.text(x, y, text, scale, unpack_rgba(rgba), align);
                }
                Command::Image {
                    id,
                    x,
                    y,
                    w,
                    h,
                    tint,
                    additive,
                } => {
                    let Some(texture) = self.textures().get(id).cloned() else {
                        continue;
                    };
                    let (x, y, pw, ph) = if normalized {
                        let pw = w * vw;
                        let ph = if h > 0.0 {
                            h * vh
                        } else {
                            pw * texture.height as f32 / texture.width as f32
                        };
                        (x * vw, y * vh, pw, ph)
                    } else {
                        let ph = if h > 0.0 {
                            h
                        } else {
                            w * texture.height as f32 / texture.width as f32
                        };
                        (x, y, w, ph)
                    };
                    draw_texture(surface, &texture.source, [x, y, pw, ph], tint, additive);
                }
            }
        }
    }
}

fn normalized_text_scale(surface: &Overlay, size: f32) -> f32 {
    let want = SAMPLE_EM * size * surface.height;
    let mut scale = (size * surface.height / 16.0).clamp(0.25, MAX_TEXT_SCALE);
    let mut best = (f32::INFINITY, scale);
    for _ in 0..4 {
        let (width, _) = surface.measure(SAMPLE, scale);
        if !width.is_finite() || width <= 0.0 {
            break;
        }
        let miss = (width - want).abs();
        if miss < best.0 {
            best = (miss, scale);
        }
        scale = (scale * want / width).clamp(0.25, MAX_TEXT_SCALE);
    }
    best.1
}

fn draw_texture(
    surface: &Overlay,
    source: &Source,
    [x, y, w, h]: [f32; 4],
    tint: [f32; 4],
    additive: bool,
) {
    match source {
        Source::File(path) if additive => {
            surface.image_add(path, x, y, w, h, tint);
        }
        Source::File(path) => {
            surface.image(path, x, y, w, h, tint);
        }
        Source::Memory { key, bytes } => {
            // The overlay's cache may have dropped it; decode again and retry once.
            if !surface.image_draw_memory(*key, x, y, w, h, tint, additive)
                && surface.image_load_memory(*key, bytes).is_some()
            {
                surface.image_draw_memory(*key, x, y, w, h, tint, additive);
            }
        }
    }
}

fn finite(values: &[f32]) -> bool {
    values.iter().all(|v| v.is_finite())
}

fn unpack_rgba(rgba: u32) -> [f32; 4] {
    rgba.to_be_bytes().map(|b| f32::from(b) / 255.0)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Width and height from a PNG, JPEG, BMP, GIF or WebP header.
fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let (width, height) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png_dimensions(bytes)?
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        let limit = bytes.len().min(MAX_JPEG_SCAN_BYTES as usize);
        jpeg_dimensions(io::Cursor::new(&bytes[..limit]))?
    } else if bytes.starts_with(b"BM") {
        bmp_dimensions(bytes)?
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        gif_dimensions(bytes)?
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        webp_dimensions(bytes)?
    } else {
        return None;
    };
    ((1..=MAX_TEXTURE_DIM).contains(&width) && (1..=MAX_TEXTURE_DIM).contains(&height))
        .then_some((width, height))
}

fn file_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = File::open(path).ok()?;
    let mut header = [0_u8; 32];
    let mut n = 0;
    while n < header.len() {
        match file.read(&mut header[n..]) {
            Ok(0) => break,
            Ok(read) => n += read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let prefix = &header[..n];
    if !prefix.starts_with(&[0xFF, 0xD8]) {
        return dimensions(prefix);
    }
    let chained = io::Cursor::new(prefix).chain(file.take(MAX_JPEG_SCAN_BYTES));
    let (width, height) = jpeg_dimensions(BufReader::new(chained))?;
    ((1..=MAX_TEXTURE_DIM).contains(&width) && (1..=MAX_TEXTURE_DIM).contains(&height))
        .then_some((width, height))
}

fn png_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || u32::from_be_bytes([b[8], b[9], b[10], b[11]]) != 13 || &b[12..16] != b"IHDR"
    {
        return None;
    }
    Some((
        u32::from_be_bytes([b[16], b[17], b[18], b[19]]),
        u32::from_be_bytes([b[20], b[21], b[22], b[23]]),
    ))
}

fn jpeg_dimensions(mut reader: impl Read) -> Option<(u32, u32)> {
    let mut soi = [0_u8; 2];
    reader.read_exact(&mut soi).ok()?;
    if soi != [0xFF, 0xD8] {
        return None;
    }
    loop {
        let mut byte = [0_u8; 1];
        reader.read_exact(&mut byte).ok()?;
        if byte[0] != 0xFF {
            return None;
        }
        let marker = loop {
            reader.read_exact(&mut byte).ok()?;
            if byte[0] != 0xFF {
                break byte[0];
            }
        };
        match marker {
            0x00 | 0xD9 | 0xDA => return None,
            0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let mut len_bytes = [0_u8; 2];
        reader.read_exact(&mut len_bytes).ok()?;
        let payload_len = usize::from(u16::from_be_bytes(len_bytes)).checked_sub(2)?;
        if matches!(marker, 0xC0..=0xC2) {
            if payload_len < 5 {
                return None;
            }
            let mut sof = [0_u8; 5];
            reader.read_exact(&mut sof).ok()?;
            let height = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
            let width = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
            return Some((width, height));
        }
        let want = payload_len as u64;
        if io::copy(&mut (&mut reader).take(want), &mut io::sink()).ok()? != want {
            return None;
        }
    }
}

fn bmp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 22 {
        return None;
    }
    let dib_size = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
    if dib_size == 12 {
        return Some((
            u32::from(u16::from_le_bytes([b[18], b[19]])),
            u32::from(u16::from_le_bytes([b[20], b[21]])),
        ));
    }
    if b.len() < 26 || (dib_size < 40 && dib_size != 16) {
        return None;
    }
    let raw_w = i32::from_le_bytes([b[18], b[19], b[20], b[21]]);
    let raw_h = i32::from_le_bytes([b[22], b[23], b[24], b[25]]);
    if raw_w <= 0 || raw_h == 0 {
        return None;
    }
    Some((raw_w.unsigned_abs(), raw_h.unsigned_abs()))
}

fn gif_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    (b.len() >= 10).then(|| {
        (
            u32::from(u16::from_le_bytes([b[6], b[7]])),
            u32::from(u16::from_le_bytes([b[8], b[9]])),
        )
    })
}

fn webp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 20 {
        return None;
    }
    let chunk_len = u32::from_le_bytes([b[16], b[17], b[18], b[19]]);
    match &b[12..16] {
        b"VP8 " => {
            if b.len() < 30 || chunk_len < 10 || (b[20] & 1) != 0 || b[23..26] != [0x9D, 0x01, 0x2A]
            {
                return None;
            }
            let width = u32::from(u16::from_le_bytes([b[26], b[27]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([b[28], b[29]]) & 0x3FFF);
            Some((width, height))
        }
        b"VP8L" => {
            if b.len() < 25 || chunk_len < 5 || b[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
            if (bits >> 29) != 0 {
                return None;
            }
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => {
            if b.len() < 30 || chunk_len < 10 {
                return None;
            }
            let width = (u32::from(b[24]) | (u32::from(b[25]) << 8) | (u32::from(b[26]) << 16)) + 1;
            let height =
                (u32::from(b[27]) | (u32::from(b[28]) << 8) | (u32::from(b[29]) << 16)) + 1;
            Some((width, height))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
