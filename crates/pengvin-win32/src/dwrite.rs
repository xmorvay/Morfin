//! Minimal DirectWrite slice: factory, text formats/layouts, and software
//! text rasterization (embedded Inter SemiBold + JetBrains Mono Regular via
//! `ab_glyph`) for the Direct2D path in `crate::d2d1` and GDI `TextOutW` in
//! `crate::stubs`. Monospace families select JetBrains Mono; all other
//! families select Inter. CJK falls back to .notdef.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use ab_glyph::{Font as _, FontRef, Glyph, PxScale, ScaleFont, point};

use crate::com::{Guid, HResult as HRESULT, S_OK};

pub const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;

pub const IID_IUNKNOWN: Guid = Guid::from_fields(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
pub const IID_IDWRITE_FACTORY: Guid = Guid::from_fields(
    0xb859_ee5a,
    0xd838,
    0x4b5b,
    [0xa2, 0xe8, 0x1a, 0xdc, 0x7d, 0x93, 0xdb, 0x48],
);
pub const IID_IDWRITE_TEXT_FORMAT: Guid = Guid::from_fields(
    0x9c90_6818,
    0x31d7,
    0x4fd3,
    [0xa1, 0x51, 0x7c, 0x5e, 0x22, 0x5d, 0xb5, 0x5a],
);
pub const IID_IDWRITE_TEXT_LAYOUT: Guid = Guid::from_fields(
    0x5373_7037,
    0x6d14,
    0x410b,
    [0x9b, 0xfe, 0x0b, 0x18, 0x2b, 0xb7, 0x09, 0x61],
);

// Reuse the Inter SemiBold and JetBrains Mono fonts already shipped by pengvin-gui
// instead of duplicating the binaries.
static INTER_FONT_BYTES: &[u8] =
    include_bytes!("../../pengvin-gui/assets/fonts/inter/Inter-SemiBold.ttf");
static MONO_FONT_BYTES: &[u8] =
    include_bytes!("../../pengvin-gui/assets/fonts/jetbrains-mono/JetBrainsMono-Regular.ttf");

static INTER_FONT: OnceLock<FontRef<'static>> = OnceLock::new();
static MONO_FONT: OnceLock<FontRef<'static>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u32)]
pub(crate) enum FontChoice {
    #[default]
    Inter = 0,
    Mono = 1,
}

fn font_for(choice: FontChoice) -> FontRef<'static> {
    match choice {
        FontChoice::Inter => INTER_FONT
            .get_or_init(|| {
                FontRef::try_from_slice(INTER_FONT_BYTES).expect("embedded Inter font parses")
            })
            .clone(),
        FontChoice::Mono => MONO_FONT
            .get_or_init(|| {
                FontRef::try_from_slice(MONO_FONT_BYTES)
                    .expect("embedded JetBrains Mono font parses")
            })
            .clone(),
    }
}

fn select_font_family(name: &str) -> FontChoice {
    let lower = name.trim().to_ascii_lowercase();
    if lower.contains("mono")
        || matches!(
            lower.as_str(),
            "consolas"
                | "courier"
                | "courier new"
                | "cascadia"
                | "cascadia code"
                | "jetbrains"
                | "menlo"
                | "monaco"
                | "fixedsys"
                | "terminal"
        )
        || lower.starts_with("consolas")
        || lower.starts_with("courier")
        || lower.starts_with("cascadia")
        || lower.starts_with("jetbrains")
    {
        FontChoice::Mono
    } else {
        FontChoice::Inter
    }
}

fn read_utf16_z(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
            if len >= 1024 {
                break;
            }
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
    }
}

/// The text state both D2D `DrawText` and GDI `TextOutW` rasterize with.
#[derive(Clone, Copy)]
pub(crate) struct TextState {
    pub size_px: f32,
    pub align: u32,
    pub font: FontChoice,
}

pub(crate) struct Rasterized {
    pub pixels: Vec<u8>,
    pub width: i32,
    pub height: i32,
    #[allow(
        dead_code,
        reason = "baseline offset within the cell, read by tests and GDI text placement"
    )]
    pub ascent: f32,
}

fn blend_over(dst: &mut [u8], at: usize, src: [u8; 4], coverage: f32) {
    if coverage <= 0.0 || at + 4 > dst.len() {
        return;
    }
    let inv = 1.0 - coverage * (src[3] as f32 / 255.0);
    for channel in 0..4 {
        let value = src[channel] as f32 * coverage + dst[at + channel] as f32 * inv;
        dst[at + channel] = value.round().clamp(0.0, 255.0) as u8;
    }
}

/// Lay out one line by advances (no kerning) at `origin`, baseline y=0.
fn laid_out(text: &str, scale: PxScale, choice: FontChoice) -> Vec<Glyph> {
    let font = font_for(choice);
    let scaled = font.as_scaled(scale);
    let mut pen_x = 0.0f32;
    let mut glyphs = Vec::with_capacity(text.len());
    for character in text.chars() {
        let id = font.glyph_id(character);
        glyphs.push(Glyph {
            id,
            scale,
            position: point(pen_x, 0.0),
        });
        pen_x += scaled.h_advance(id);
    }
    glyphs
}

/// Rasterize one line into a fresh premultiplied BGRA cell whose top row is
/// `ascent` above the baseline. `brush_bgra` is premultiplied.
pub(crate) fn rasterize_with_font(
    text: &str,
    size_px: f32,
    brush_bgra: [u8; 4],
    choice: FontChoice,
) -> Rasterized {
    let font = font_for(choice);
    let scale = PxScale::from(size_px.max(1.0));
    let scaled = font.as_scaled(scale);
    let ascent = scaled.ascent();
    let descent = scaled.descent();
    // +1: a descender's last AA row can round past ascent - descent.
    let cell_h = (ascent - descent).ceil().max(1.0) as i32 + 1;
    let glyphs = laid_out(text, scale, choice);
    let width_f = glyphs
        .last()
        .map(|glyph| glyph.position.x + scaled.h_advance(glyph.id))
        .unwrap_or(0.0);
    let width = width_f.ceil().max(0.0) as i32;
    let mut pixels = vec![0u8; (width.max(0) * cell_h.max(0) * 4) as usize];
    for glyph in &glyphs {
        let Some(outline) = font.outline_glyph(glyph.clone()) else {
            continue;
        };
        let bounds = outline.px_bounds();
        outline.draw(|x, y, coverage| {
            let sx = bounds.min.x + x as f32;
            // px_bounds are y-down pixel coords from the baseline (min.y is
            // above it, negative), and the closure's y counts down from
            // min.y; the cell's row 0 is the ascent line.
            let sy = ascent + bounds.min.y + y as f32;
            let (px, py) = (sx.round() as i32, sy.round() as i32);
            if px < 0 || py < 0 || px >= width || py >= cell_h {
                return;
            }
            let at = (py as usize * width as usize + px as usize) * 4;
            blend_over(&mut pixels, at, brush_bgra, coverage);
        });
    }
    Rasterized {
        pixels,
        width,
        height: cell_h,
        ascent,
    }
}

/// Rasterize one line using the default proportional UI font (Inter).
pub(crate) fn rasterize(text: &str, size_px: f32, brush_bgra: [u8; 4]) -> Rasterized {
    rasterize_with_font(text, size_px, brush_bgra, FontChoice::Inter)
}

/// Advance width of one line at `size_px` using the selected font.
pub(crate) fn measure_with_font(text: &str, size_px: f32, choice: FontChoice) -> f32 {
    let font = font_for(choice);
    let scale = PxScale::from(size_px.max(1.0));
    let scaled = font.as_scaled(scale);
    laid_out(text, scale, choice)
        .last()
        .map(|glyph| glyph.position.x + scaled.h_advance(glyph.id))
        .unwrap_or(0.0)
}

/// Draw one line into a top-down premultiplied BGRA surface.
#[allow(
    clippy::too_many_arguments,
    reason = "flat list mirrors the COM-style call sites; grouping would churn every caller"
)]
pub(crate) fn draw_text(
    surface: &mut [u8],
    surf_w: i32,
    surf_h: i32,
    text: &[u16],
    state: &TextState,
    rect: [f32; 4],
    brush_bgra: [u8; 4],
    clip: bool,
    transform: [f32; 6],
    target_clip: [f32; 4],
) {
    let text = String::from_utf16_lossy(text);
    let raster = rasterize_with_font(&text, state.size_px, brush_bgra, state.font);
    let box_w = rect[2] - rect[0];
    let start_x = match state.align {
        1 => rect[2] - raster.width as f32,
        2 => rect[0] + (box_w - raster.width as f32) / 2.0,
        _ => rect[0],
    };
    // D2D clips to the layout rect only with D2D1_DRAW_TEXT_OPTIONS_CLIP;
    // wrapping mode does not clip (single line here never wraps).
    let (clip_x0, clip_x1, clip_y0, clip_y1) = if clip {
        (
            rect[0].ceil() as i32,
            rect[2].ceil() as i32,
            rect[1].ceil() as i32,
            rect[3].ceil() as i32,
        )
    } else {
        (i32::MIN, i32::MAX, i32::MIN, i32::MAX)
    };
    let origin_x = start_x.round();
    let origin_y = rect[1].round();
    let [a, b, c, d, e, f] = transform;
    let det = a * d - b * c;
    if det.abs() < 1e-12 {
        return;
    }
    let [min_x, min_y, max_x, max_y] = crate::d2d1::transform_aabb(
        transform,
        [
            origin_x,
            origin_y,
            origin_x + raster.width as f32,
            origin_y + raster.height as f32,
        ],
    );
    let x0 = (min_x.max(target_clip[0]).floor() as i32).max(0);
    let y0 = (min_y.max(target_clip[1]).floor() as i32).max(0);
    let x1 = (max_x.min(target_clip[2]).ceil() as i32).min(surf_w);
    let y1 = (max_y.min(target_clip[3]).ceil() as i32).min(surf_h);
    for dy in y0..y1 {
        let py = dy as f32 + 0.5;
        if py < target_clip[1] || py >= target_clip[3] {
            continue;
        }
        for dx in x0..x1 {
            let px = dx as f32 + 0.5;
            if px < target_clip[0] || px >= target_clip[2] {
                continue;
            }
            let tx = px - e;
            let ty = py - f;
            let lx = (tx * d - ty * c) / det;
            let ly = (-tx * b + ty * a) / det;
            if clip {
                let ix = lx.floor() as i32;
                let iy = ly.floor() as i32;
                if ix < clip_x0 || ix >= clip_x1 || iy < clip_y0 || iy >= clip_y1 {
                    continue;
                }
            }
            let column = (lx - origin_x).floor() as i32;
            let row = (ly - origin_y).floor() as i32;
            if column < 0 || column >= raster.width || row < 0 || row >= raster.height {
                continue;
            }
            let at = (row as usize * raster.width as usize + column as usize) * 4;
            if raster.pixels[at + 3] == 0 {
                continue;
            }
            let target = (dy as usize * surf_w as usize + dx as usize) * 4;
            let src = [
                raster.pixels[at],
                raster.pixels[at + 1],
                raster.pixels[at + 2],
                raster.pixels[at + 3],
            ];
            blend_over(surface, target, src, 1.0);
        }
    }
}

// --- COM objects -----------------------------------------------------------

pub(crate) fn addref_count(this: *mut c_void) -> u32 {
    let refs = unsafe { &*(this.cast::<u8>().add(8).cast::<AtomicU32>()) };
    refs.fetch_add(1, Ordering::Relaxed) + 1
}

pub(crate) fn release_count(this: *mut c_void) -> u32 {
    let refs = unsafe { &*(this.cast::<u8>().add(8).cast::<AtomicU32>()) };
    refs.fetch_sub(1, Ordering::AcqRel) - 1
}

pub(crate) fn query(
    this: *mut c_void,
    riid: *const Guid,
    out: *mut *mut c_void,
    accepted: &[Guid],
) -> i32 {
    if out.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let want = unsafe { *riid };
    if accepted.contains(&want) {
        addref_count(this);
        unsafe { *out = this };
        S_OK
    } else {
        unsafe { *out = std::ptr::null_mut() };
        E_NOINTERFACE
    }
}

macro_rules! stub_hr {
    ($name:ident, $ty:ty) => {
        unsafe extern "win64" fn $name(_this: *mut $ty) -> HRESULT {
            E_NOTIMPL
        }
    };
}

type QueryFn<T> = unsafe extern "win64" fn(*mut T, *const Guid, *mut *mut c_void) -> HRESULT;
type AddRefFn<T> = unsafe extern "win64" fn(*mut T) -> u32;
type ReleaseFn<T> = unsafe extern "win64" fn(*mut T) -> u32;
type STHr<T> = unsafe extern "win64" fn(*mut T) -> HRESULT;

#[allow(
    dead_code,
    reason = "COM layout fields are accessed through the shared offset helpers"
)]
pub struct WriteFactory {
    pub(crate) vtbl: *const WriteFactoryVtbl,
    refs: AtomicU32,
}

#[repr(C)]
pub(crate) struct WriteFactoryVtbl {
    pub QueryInterface: QueryFn<WriteFactory>,
    pub AddRef: AddRefFn<WriteFactory>,
    pub Release: ReleaseFn<WriteFactory>,
    pub GetSystemFontCollection: STHr<WriteFactory>,
    pub CreateCustomFontCollection: STHr<WriteFactory>,
    pub RegisterFontCollectionLoader: STHr<WriteFactory>,
    pub UnregisterFontCollectionLoader: STHr<WriteFactory>,
    pub CreateFontFileReference: STHr<WriteFactory>,
    pub CreateCustomFontFileReference: STHr<WriteFactory>,
    pub CreateFontFace: STHr<WriteFactory>,
    pub CreateRenderingParams: STHr<WriteFactory>,
    pub CreateMonitorRenderingParams: STHr<WriteFactory>,
    pub CreateCustomRenderingParams: STHr<WriteFactory>,
    pub RegisterFontFileLoader: STHr<WriteFactory>,
    pub UnregisterFontFileLoader: STHr<WriteFactory>,
    pub CreateTextFormat: unsafe extern "win64" fn(
        *mut WriteFactory,
        *const u16,
        *const c_void,
        u32,
        u32,
        u32,
        f32,
        *const u16,
        *mut *mut c_void,
    ) -> HRESULT,
    pub CreateTypography: STHr<WriteFactory>,
    pub GetGdiInterop: STHr<WriteFactory>,
    pub CreateTextLayout: unsafe extern "win64" fn(
        *mut WriteFactory,
        *const u16,
        u32,
        *mut c_void,
        f32,
        f32,
        *mut *mut c_void,
    ) -> HRESULT,
    pub CreateGdiCompatibleTextLayout: STHr<WriteFactory>,
    pub CreateEllipsisTrimmingSign: STHr<WriteFactory>,
    pub CreateTextAnalyzer: STHr<WriteFactory>,
    pub CreateNumberSubstitution: STHr<WriteFactory>,
    pub CreateGlyphRunAnalysis: STHr<WriteFactory>,
}

stub_hr!(write_factory_stub, WriteFactory);

static WRITE_FACTORY_VTBL: WriteFactoryVtbl = WriteFactoryVtbl {
    QueryInterface: write_factory_qi,
    AddRef: write_factory_addref,
    Release: write_factory_release,
    GetSystemFontCollection: write_factory_stub,
    CreateCustomFontCollection: write_factory_stub,
    RegisterFontCollectionLoader: write_factory_stub,
    UnregisterFontCollectionLoader: write_factory_stub,
    CreateFontFileReference: write_factory_stub,
    CreateCustomFontFileReference: write_factory_stub,
    CreateFontFace: write_factory_stub,
    CreateRenderingParams: write_factory_stub,
    CreateMonitorRenderingParams: write_factory_stub,
    CreateCustomRenderingParams: write_factory_stub,
    RegisterFontFileLoader: write_factory_stub,
    UnregisterFontFileLoader: write_factory_stub,
    CreateTextFormat: create_text_format,
    CreateTypography: write_factory_stub,
    GetGdiInterop: write_factory_stub,
    CreateTextLayout: create_text_layout,
    CreateGdiCompatibleTextLayout: write_factory_stub,
    CreateEllipsisTrimmingSign: write_factory_stub,
    CreateTextAnalyzer: write_factory_stub,
    CreateNumberSubstitution: write_factory_stub,
    CreateGlyphRunAnalysis: write_factory_stub,
};

unsafe extern "win64" fn write_factory_qi(
    this: *mut WriteFactory,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    query(this.cast(), riid, out, &[IID_IDWRITE_FACTORY, IID_IUNKNOWN])
}

unsafe extern "win64" fn write_factory_addref(this: *mut WriteFactory) -> u32 {
    addref_count(this.cast())
}

unsafe extern "win64" fn write_factory_release(this: *mut WriteFactory) -> u32 {
    let count = release_count(this.cast());
    if count == 0 {
        unsafe { drop(Box::from_raw(this)) };
    }
    count
}

#[repr(C)]
#[allow(
    dead_code,
    reason = "COM layout fields are accessed through the shared offset helpers"
)]
pub struct TextFormat {
    pub(crate) vtbl: *const TextFormatVtbl,
    refs: AtomicU32,
    pub(crate) size_px: f32,
    pub(crate) align: u32,
    pub(crate) wrapping: u32,
    pub(crate) weight: u32,
    pub(crate) font: FontChoice,
}

#[allow(clippy::too_many_arguments)]
#[repr(C)]
pub(crate) struct TextFormatVtbl {
    pub QueryInterface: QueryFn<TextFormat>,
    pub AddRef: AddRefFn<TextFormat>,
    pub Release: ReleaseFn<TextFormat>,
    pub SetTextAlignment: unsafe extern "win64" fn(*mut TextFormat, u32) -> HRESULT,
    pub SetParagraphAlignment: unsafe extern "win64" fn(*mut TextFormat, u32) -> HRESULT,
    pub SetWordWrapping: unsafe extern "win64" fn(*mut TextFormat, u32) -> HRESULT,
    pub SetReadingDirection: unsafe extern "win64" fn(*mut TextFormat, u32) -> HRESULT,
    pub SetFlowDirection: unsafe extern "win64" fn(*mut TextFormat, u32) -> HRESULT,
    pub SetIncrementalTabStop: unsafe extern "win64" fn(*mut TextFormat, f32) -> HRESULT,
    pub SetTrimming: STHr<TextFormat>,
    pub SetLineSpacing: STHr<TextFormat>,
    pub GetTextAlignment: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetParagraphAlignment: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetWordWrapping: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetReadingDirection: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetFlowDirection: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetIncrementalTabStop: unsafe extern "win64" fn(*mut TextFormat) -> f32,
    pub GetTrimming: STHr<TextFormat>,
    pub GetLineSpacing: STHr<TextFormat>,
    pub GetFontCollection: STHr<TextFormat>,
    pub GetFontFamilyNameLength: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetFontFamilyName: STHr<TextFormat>,
    pub GetFontWeight: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetFontStyle: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetFontStretch: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetFontSize: unsafe extern "win64" fn(*mut TextFormat) -> f32,
    pub GetLocaleNameLength: unsafe extern "win64" fn(*mut TextFormat) -> u32,
    pub GetLocaleName: STHr<TextFormat>,
}

stub_hr!(text_format_stub, TextFormat);

fn text_format_of(this: *mut c_void) -> TextState {
    let format = unsafe { &*(this.cast::<TextFormat>()) };
    TextState {
        size_px: format.size_px,
        align: format.align,
        font: format.font,
    }
}

/// The state a render target reads back from a format/layout pointer.
pub(crate) fn state_of(this: *mut c_void) -> TextState {
    text_format_of(this)
}

unsafe extern "win64" fn format_qi(
    this: *mut TextFormat,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    query(
        this.cast(),
        riid,
        out,
        &[IID_IDWRITE_TEXT_FORMAT, IID_IUNKNOWN],
    )
}

unsafe extern "win64" fn format_addref(this: *mut TextFormat) -> u32 {
    addref_count(this.cast())
}

unsafe extern "win64" fn format_release(this: *mut TextFormat) -> u32 {
    let count = release_count(this.cast());
    if count == 0 {
        unsafe { drop(Box::from_raw(this)) };
    }
    count
}

unsafe extern "win64" fn format_set_alignment(this: *mut TextFormat, alignment: u32) -> HRESULT {
    unsafe { &mut *this }.align = alignment;
    S_OK
}

unsafe extern "win64" fn format_set_wrapping(this: *mut TextFormat, wrapping: u32) -> HRESULT {
    unsafe { &mut *this }.wrapping = wrapping;
    S_OK
}

unsafe extern "win64" fn format_noop_u32(_this: *mut TextFormat, _value: u32) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn format_noop_f32(_this: *mut TextFormat, _value: f32) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn format_get_alignment(this: *mut TextFormat) -> u32 {
    unsafe { (*this).align }
}

unsafe extern "win64" fn format_get_wrapping(this: *mut TextFormat) -> u32 {
    unsafe { (*this).wrapping }
}

unsafe extern "win64" fn format_get_size(this: *mut TextFormat) -> f32 {
    unsafe { (*this).size_px }
}

unsafe extern "win64" fn format_get_weight(this: *mut TextFormat) -> u32 {
    unsafe { (*this).weight }
}

unsafe extern "win64" fn format_zero_u32(_this: *mut TextFormat) -> u32 {
    0
}

unsafe extern "win64" fn format_zero_f32(_this: *mut TextFormat) -> f32 {
    0.0
}

unsafe extern "win64" fn format_normal(_this: *mut TextFormat) -> u32 {
    5 // DWRITE_FONT_STRETCH_NORMAL
}

macro_rules! format_vtbl {
    ($qi:expr, $release:expr) => {
        TextFormatVtbl {
            QueryInterface: $qi,
            AddRef: format_addref,
            Release: $release,
            SetTextAlignment: format_set_alignment,
            SetParagraphAlignment: format_noop_u32,
            SetWordWrapping: format_set_wrapping,
            SetReadingDirection: format_noop_u32,
            SetFlowDirection: format_noop_u32,
            SetIncrementalTabStop: format_noop_f32,
            SetTrimming: text_format_stub,
            SetLineSpacing: text_format_stub,
            GetTextAlignment: format_get_alignment,
            GetParagraphAlignment: format_zero_u32,
            GetWordWrapping: format_get_wrapping,
            GetReadingDirection: format_zero_u32,
            GetFlowDirection: format_zero_u32,
            GetIncrementalTabStop: format_zero_f32,
            GetTrimming: text_format_stub,
            GetLineSpacing: text_format_stub,
            GetFontCollection: text_format_stub,
            GetFontFamilyNameLength: format_zero_u32,
            GetFontFamilyName: text_format_stub,
            GetFontWeight: format_get_weight,
            GetFontStyle: format_zero_u32,
            GetFontStretch: format_normal,
            GetFontSize: format_get_size,
            GetLocaleNameLength: format_zero_u32,
            GetLocaleName: text_format_stub,
        }
    };
}

static TEXT_FORMAT_VTBL: TextFormatVtbl = format_vtbl!(format_qi, format_release);

#[repr(C)]
#[allow(
    dead_code,
    reason = "COM layout fields are accessed through the shared offset helpers"
)]
pub struct TextLayout {
    // TextFormat prefix (slots 0..28 shared).
    pub(crate) vtbl: *const TextLayoutVtbl,
    refs: AtomicU32,
    size_px: f32,
    align: u32,
    wrapping: u32,
    weight: u32,
    font: FontChoice,
    #[allow(
        dead_code,
        reason = "held only for release pairing; layout carries its own state copy"
    )]
    format: *mut c_void,
    text: Vec<u16>,
    max_width: f32,
    max_height: f32,
}

#[allow(clippy::too_many_arguments)]
#[repr(C)]
pub(crate) struct TextLayoutVtbl {
    pub base: TextFormatVtbl,
    pub SetMaxWidth: unsafe extern "win64" fn(*mut TextLayout, f32) -> HRESULT,
    pub SetMaxHeight: unsafe extern "win64" fn(*mut TextLayout, f32) -> HRESULT,
    pub SetFontCollection: STHr<TextLayout>,
    pub SetFontFamilyName: STHr<TextLayout>,
    pub SetFontWeight: STHr<TextLayout>,
    pub SetFontStyle: STHr<TextLayout>,
    pub SetFontStretch: STHr<TextLayout>,
    pub SetFontSize: STHr<TextLayout>,
    pub SetUnderline: STHr<TextLayout>,
    pub SetStrikethrough: STHr<TextLayout>,
    pub SetDrawingEffect: STHr<TextLayout>,
    pub SetInlineObject: STHr<TextLayout>,
    pub SetTypography: STHr<TextLayout>,
    pub SetLocaleName: STHr<TextLayout>,
    pub GetMaxWidth: unsafe extern "win64" fn(*mut TextLayout) -> f32,
    pub GetMaxHeight: unsafe extern "win64" fn(*mut TextLayout) -> f32,
    pub GetFontCollection: STHr<TextLayout>,
    pub GetFontFamilyNameLength: unsafe extern "win64" fn(*mut TextLayout) -> u32,
    pub GetFontFamilyName: STHr<TextLayout>,
    pub GetFontWeight: unsafe extern "win64" fn(*mut TextLayout) -> u32,
    pub GetFontStyle: unsafe extern "win64" fn(*mut TextLayout) -> u32,
    pub GetFontStretch: unsafe extern "win64" fn(*mut TextLayout) -> u32,
    pub GetFontSize: unsafe extern "win64" fn(*mut TextLayout) -> f32,
    pub GetUnderline: STHr<TextLayout>,
    pub GetStrikethrough: STHr<TextLayout>,
    pub GetDrawingEffect: STHr<TextLayout>,
    pub GetInlineObject: STHr<TextLayout>,
    pub GetTypography: STHr<TextLayout>,
    pub GetLocaleNameLength: unsafe extern "win64" fn(*mut TextLayout) -> u32,
    pub GetLocaleName: STHr<TextLayout>,
    pub Draw:
        unsafe extern "win64" fn(*mut TextLayout, *mut c_void, *const c_void, u64) -> HRESULT,
    pub GetLineMetrics: STHr<TextLayout>,
    pub GetMetrics: unsafe extern "win64" fn(*mut TextLayout, *mut u8) -> HRESULT,
    pub GetOverhangMetrics: STHr<TextLayout>,
    pub GetClusterMetrics: STHr<TextLayout>,
    pub DetermineMinWidth: unsafe extern "win64" fn(*mut TextLayout, *mut f32) -> HRESULT,
    pub HitTestPoint: STHr<TextLayout>,
    pub HitTestTextPosition: STHr<TextLayout>,
    pub HitTestTextRange: STHr<TextLayout>,
}

stub_hr!(layout_stub, TextLayout);

unsafe extern "win64" fn layout_qi(
    this: *mut TextFormat,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    query(
        this.cast(),
        riid,
        out,
        &[
            IID_IDWRITE_TEXT_LAYOUT,
            IID_IDWRITE_TEXT_FORMAT,
            IID_IUNKNOWN,
        ],
    )
}

unsafe extern "win64" fn format_release_layout(this: *mut TextFormat) -> u32 {
    unsafe { layout_release(this.cast::<TextLayout>()) }
}

unsafe extern "win64" fn layout_release(this: *mut TextLayout) -> u32 {
    let count = release_count(this.cast());
    if count == 0 {
        unsafe {
            let layout = Box::from_raw(this);
            if !layout.format.is_null() {
                format_release(layout.format.cast::<TextFormat>());
            }
            drop(layout);
        }
    }
    count
}

unsafe extern "win64" fn layout_set_max_width(this: *mut TextLayout, value: f32) -> HRESULT {
    unsafe { &mut *this }.max_width = value;
    S_OK
}

unsafe extern "win64" fn layout_set_max_height(this: *mut TextLayout, value: f32) -> HRESULT {
    unsafe { &mut *this }.max_height = value;
    S_OK
}

unsafe extern "win64" fn layout_get_max_width(this: *mut TextLayout) -> f32 {
    unsafe { (*this).max_width }
}

unsafe extern "win64" fn layout_get_max_height(this: *mut TextLayout) -> f32 {
    unsafe { (*this).max_height }
}

unsafe extern "win64" fn layout_get_weight(this: *mut TextLayout) -> u32 {
    unsafe { (*this).weight }
}

unsafe extern "win64" fn layout_get_size(this: *mut TextLayout) -> f32 {
    unsafe { (*this).size_px }
}

unsafe extern "win64" fn layout_draw(
    _this: *mut TextLayout,
    _context: *mut c_void,
    _renderer: *const c_void,
    _origin: u64,
) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn layout_get_metrics(this: *mut TextLayout, out: *mut u8) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let layout = unsafe { &*this };
    let text = String::from_utf16_lossy(&layout.text);
    let width = measure_with_font(&text, layout.size_px, layout.font);
    let font = font_for(layout.font);
    let scaled = font.as_scaled(PxScale::from(layout.size_px.max(1.0)));
    let height = scaled.ascent() - scaled.descent();
    // SAFETY: DWRITE_TEXT_METRICS is 28 bytes at `out` (caller-guaranteed).
    unsafe {
        (out.cast::<f32>()).write_unaligned(0.0);
        (out.add(4).cast::<f32>()).write_unaligned(0.0);
        (out.add(8).cast::<f32>()).write_unaligned(width);
        (out.add(12).cast::<f32>()).write_unaligned(width);
        (out.add(16).cast::<f32>()).write_unaligned(height);
        (out.add(20).cast::<u32>()).write_unaligned(1);
        (out.add(24).cast::<f32>()).write_unaligned(0.0);
    }
    S_OK
}

unsafe extern "win64" fn layout_determine_min_width(
    this: *mut TextLayout,
    out: *mut f32,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let layout = unsafe { &*this };
    let text = String::from_utf16_lossy(&layout.text);
    let width = text
        .split_whitespace()
        .map(|word| measure_with_font(word, layout.size_px, layout.font))
        .fold(0.0f32, f32::max);
    unsafe { *out = width };
    S_OK
}

unsafe extern "win64" fn layout_zero_u32(_this: *mut TextLayout) -> u32 {
    0
}

unsafe extern "win64" fn layout_normal(_this: *mut TextLayout) -> u32 {
    5 // DWRITE_FONT_STRETCH_NORMAL
}

static TEXT_LAYOUT_VTBL: TextLayoutVtbl = TextLayoutVtbl {
    base: format_vtbl!(layout_qi, format_release_layout),
    SetMaxWidth: layout_set_max_width,
    SetMaxHeight: layout_set_max_height,
    SetFontCollection: layout_stub,
    SetFontFamilyName: layout_stub,
    SetFontWeight: layout_stub,
    SetFontStyle: layout_stub,
    SetFontStretch: layout_stub,
    SetFontSize: layout_stub,
    SetUnderline: layout_stub,
    SetStrikethrough: layout_stub,
    SetDrawingEffect: layout_stub,
    SetInlineObject: layout_stub,
    SetTypography: layout_stub,
    SetLocaleName: layout_stub,
    GetMaxWidth: layout_get_max_width,
    GetMaxHeight: layout_get_max_height,
    GetFontCollection: layout_stub,
    GetFontFamilyNameLength: layout_zero_u32,
    GetFontFamilyName: layout_stub,
    GetFontWeight: layout_get_weight,
    GetFontStyle: layout_zero_u32,
    GetFontStretch: layout_normal,
    GetFontSize: layout_get_size,
    GetUnderline: layout_stub,
    GetStrikethrough: layout_stub,
    GetDrawingEffect: layout_stub,
    GetInlineObject: layout_stub,
    GetTypography: layout_stub,
    GetLocaleNameLength: layout_zero_u32,
    GetLocaleName: layout_stub,
    Draw: layout_draw,
    GetLineMetrics: layout_stub,
    GetMetrics: layout_get_metrics,
    GetOverhangMetrics: layout_stub,
    GetClusterMetrics: layout_stub,
    DetermineMinWidth: layout_determine_min_width,
    HitTestPoint: layout_stub,
    HitTestTextPosition: layout_stub,
    HitTestTextRange: layout_stub,
};

/// The live text and box of a layout, for the render target's DrawTextLayout.
pub(crate) fn layout_text(this: *mut c_void) -> (Vec<u16>, f32, f32) {
    let layout = unsafe { &*(this.cast::<TextLayout>()) };
    (layout.text.clone(), layout.max_width, layout.max_height)
}

unsafe extern "win64" fn create_text_format(
    _this: *mut WriteFactory,
    family: *const u16,
    _collection: *const c_void,
    weight: u32,
    _style: u32,
    _stretch: u32,
    size: f32,
    _locale: *const u16,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let font = read_utf16_z(family).map_or(FontChoice::Inter, |name| select_font_family(&name));
    let format = Box::new(TextFormat {
        vtbl: &TEXT_FORMAT_VTBL,
        refs: AtomicU32::new(1),
        size_px: size,
        align: 0,
        wrapping: 0,
        weight,
        font,
    });
    unsafe { *out = Box::into_raw(format).cast::<c_void>() };
    S_OK
}

unsafe extern "win64" fn create_text_layout(
    _this: *mut WriteFactory,
    text: *const u16,
    text_len: u32,
    format: *mut c_void,
    max_width: f32,
    max_height: f32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || text.is_null() || format.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's string and format object.
    let state = unsafe { &*(format.cast::<TextFormat>()) };
    let (size_px, align, wrapping, weight, font) = (
        state.size_px,
        state.align,
        state.wrapping,
        state.weight,
        state.font,
    );
    // SAFETY: format is a live TextFormat from this factory.
    let slice = unsafe { std::slice::from_raw_parts(text, text_len as usize) };
    unsafe { format_addref(format.cast::<TextFormat>()) };
    let layout = Box::new(TextLayout {
        vtbl: &TEXT_LAYOUT_VTBL,
        refs: AtomicU32::new(1),
        size_px,
        align,
        wrapping,
        weight,
        font,
        format,
        text: slice.to_vec(),
        max_width,
        max_height,
    });
    unsafe { *out = Box::into_raw(layout).cast::<c_void>() };
    S_OK
}

/// # Safety
/// Standard `DWriteCreateFactory` contract.
pub unsafe extern "win64" fn DWriteCreateFactory(
    _factory_type: u32,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || riid.is_null() {
        return E_POINTER;
    }
    if unsafe { *riid } != IID_IDWRITE_FACTORY {
        return E_NOINTERFACE;
    }
    let factory = Box::new(WriteFactory {
        vtbl: &WRITE_FACTORY_VTBL,
        refs: AtomicU32::new(1),
    });
    unsafe { *out = Box::into_raw(factory).cast::<c_void>() };
    S_OK
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    if dll.eq_ignore_ascii_case("dwrite.dll") && name == "DWriteCreateFactory" {
        Some(DWriteCreateFactory as *const () as usize)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_guids_match_the_spec() {
        // Field-wise against the mingw-w64 headers (see d2d1's twin test).
        fn fields(guid: &Guid) -> (u32, u16, u16, [u8; 8]) {
            (guid.data1, guid.data2, guid.data3, guid.data4)
        }
        assert_eq!(
            fields(&IID_IDWRITE_FACTORY),
            (0xb859_ee5a, 0xd838, 0x4b5b, [0xa2, 0xe8, 0x1a, 0xdc, 0x7d, 0x93, 0xdb, 0x48])
        );
        assert_eq!(
            fields(&IID_IDWRITE_TEXT_FORMAT),
            (0x9c90_6818, 0x31d7, 0x4fd3, [0xa1, 0x51, 0x7c, 0x5e, 0x22, 0x5d, 0xb5, 0x5a])
        );
        assert_eq!(
            fields(&IID_IDWRITE_TEXT_LAYOUT),
            (0x5373_7037, 0x6d14, 0x410b, [0x9b, 0xfe, 0x0b, 0x18, 0x2b, 0xb7, 0x09, 0x61])
        );
        assert_eq!(
            fields(&IID_IUNKNOWN),
            (0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46])
        );
    }

    #[test]
    fn rasterize_l_foot_sits_on_baseline_and_g_descends_below_it() {
        fn row_span(raster: &Rasterized, row: i32) -> (i32, i32) {
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            for x in 0..raster.width {
                let at = (row as usize * raster.width as usize + x as usize) * 4;
                if raster.pixels[at + 3] > 0 {
                    lo = lo.min(x);
                    hi = hi.max(x);
                }
            }
            (lo, hi)
        }
        fn ink_rows(raster: &Rasterized) -> (i32, i32) {
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            for y in 0..raster.height {
                if row_span(raster, y).0 != i32::MAX {
                    lo = lo.min(y);
                    hi = hi.max(y);
                }
            }
            (lo, hi)
        }

        // "L": narrow stem at the top, wide foot on the baseline. A vertical
        // flip swaps the spans; placing from bounds.max.y instead of min.y
        // pushed the foot past the cell bottom, leaving only the stem top.
        let l = rasterize("L", 40.0, [255, 255, 255, 255]);
        let (top, foot) = ink_rows(&l);
        assert!(top < (l.ascent / 2.0) as i32, "L top {top} vs ascent {}", l.ascent);
        assert!(foot <= l.ascent as i32, "L foot below baseline: {foot} vs ascent {}", l.ascent);
        assert!(
            foot >= l.ascent as i32 - 2,
            "L foot floats above baseline: {foot} vs ascent {}",
            l.ascent
        );
        let (stem_lo, stem_hi) = row_span(&l, top);
        let (foot_lo, foot_hi) = row_span(&l, foot);
        let stem_span = stem_hi - stem_lo + 1;
        let foot_span = foot_hi - foot_lo + 1;
        assert!(
            stem_span * 2 < l.width,
            "top row wider than the stem: {stem_span} vs width {}",
            l.width
        );
        assert!(
            foot_span > l.width / 2,
            "bottom row is not the L foot: {foot_span} vs width {}",
            l.width
        );
        assert!(foot_span > stem_span * 2, "foot {foot_span} vs stem {stem_span}");

        // The descender crosses the same baseline but stays inside the cell.
        let g = rasterize("g", 40.0, [255, 255, 255, 255]);
        let (g_top, g_bottom) = ink_rows(&g);
        assert!(g_top < g.ascent as i32, "g top {g_top} vs ascent {}", g.ascent);
        assert!(
            g_bottom > g.ascent as i32,
            "g descender missing: {g_bottom} vs ascent {}",
            g.ascent
        );
        assert!(
            g_bottom < g.height,
            "g descender clipped: {g_bottom} vs height {}",
            g.height
        );
    }

    #[test]
    fn font_family_routing_matches_monospace_and_proportional_names() {
        let cases = [
            ("Consolas", FontChoice::Mono),
            ("consolas", FontChoice::Mono),
            ("Courier", FontChoice::Mono),
            ("Courier New", FontChoice::Mono),
            ("Cascadia", FontChoice::Mono),
            ("Cascadia Code", FontChoice::Mono),
            ("JetBrains", FontChoice::Mono),
            ("JetBrains Mono", FontChoice::Mono),
            ("Menlo", FontChoice::Mono),
            ("Monaco", FontChoice::Mono),
            ("Fixedsys", FontChoice::Mono),
            ("Terminal", FontChoice::Mono),
            ("monospace", FontChoice::Mono),
            ("Fira Mono", FontChoice::Mono),
            ("Segoe UI", FontChoice::Inter),
            ("Arial", FontChoice::Inter),
            ("Inter", FontChoice::Inter),
            ("", FontChoice::Inter),
        ];
        for (family, want) in cases {
            assert_eq!(select_font_family(family), want, "family {family:?}");
        }
    }

    #[test]
    fn create_text_format_selects_mono_for_consolas_and_proportional_for_segoe_ui() {
        fn w(s: &str) -> Vec<u16> {
            s.encode_utf16().chain([0]).collect()
        }
        fn measure_layout_width(
            factory: *mut WriteFactory,
            format: *mut c_void,
            s: &str,
        ) -> f32 {
            unsafe {
                let fvtbl = &*(*factory).vtbl;
                let units: Vec<u16> = s.encode_utf16().collect();
                let mut layout_ptr: *mut c_void = std::ptr::null_mut();
                assert_eq!(
                    (fvtbl.CreateTextLayout)(
                        factory,
                        units.as_ptr(),
                        units.len() as u32,
                        format,
                        500.0,
                        100.0,
                        &mut layout_ptr,
                    ),
                    S_OK
                );
                let layout = layout_ptr.cast::<TextLayout>();
                let lvtbl = &*(*layout).vtbl;
                let mut metrics = [0u8; 28];
                assert_eq!((lvtbl.GetMetrics)(layout, metrics.as_mut_ptr()), S_OK);
                let width = f32::from_ne_bytes(metrics[8..12].try_into().unwrap());
                assert_eq!((lvtbl.base.Release)(layout_ptr.cast()), 0);
                width
            }
        }

        unsafe {
            let mut factory_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                DWriteCreateFactory(0, &IID_IDWRITE_FACTORY, &mut factory_ptr),
                S_OK
            );
            let factory = factory_ptr.cast::<WriteFactory>();
            let fvtbl = &*(*factory).vtbl;

            let locale = w("en-us");
            let consolas = w("Consolas");
            let segoe = w("Segoe UI");

            let mut mono_fmt: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (fvtbl.CreateTextFormat)(
                    factory,
                    consolas.as_ptr(),
                    std::ptr::null(),
                    400,
                    0,
                    5,
                    24.0,
                    locale.as_ptr(),
                    &mut mono_fmt,
                ),
                S_OK
            );
            let mut prop_fmt: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (fvtbl.CreateTextFormat)(
                    factory,
                    segoe.as_ptr(),
                    std::ptr::null(),
                    400,
                    0,
                    5,
                    24.0,
                    locale.as_ptr(),
                    &mut prop_fmt,
                ),
                S_OK
            );

            assert_eq!(state_of(mono_fmt).font, FontChoice::Mono);
            assert_eq!(state_of(prop_fmt).font, FontChoice::Inter);

            let mono_i = measure_layout_width(factory, mono_fmt, "i");
            let mono_w = measure_layout_width(factory, mono_fmt, "W");
            assert!(mono_i > 0.0);
            assert!(
                (mono_i - mono_w).abs() < 0.01,
                "JetBrains Mono must give equal advances for 'i' ({mono_i}) and 'W' ({mono_w})"
            );

            let prop_i = measure_layout_width(factory, prop_fmt, "i");
            let prop_w = measure_layout_width(factory, prop_fmt, "W");
            assert!(prop_i > 0.0);
            assert!(
                prop_i < prop_w * 0.6,
                "Inter must give distinct proportional advances for 'i' ({prop_i}) vs 'W' ({prop_w})"
            );

            // Rasterization also honors the chosen font face.
            let mono_raster_i = rasterize_with_font("i", 24.0, [255; 4], FontChoice::Mono);
            let mono_raster_w = rasterize_with_font("W", 24.0, [255; 4], FontChoice::Mono);
            assert_eq!(mono_raster_i.width, mono_raster_w.width);

            let prop_raster_i = rasterize_with_font("i", 24.0, [255; 4], FontChoice::Inter);
            let prop_raster_w = rasterize_with_font("W", 24.0, [255; 4], FontChoice::Inter);
            assert!(prop_raster_i.width < prop_raster_w.width);

            let fmt_vtbl = &*(*mono_fmt.cast::<TextFormat>()).vtbl;
            assert_eq!((fmt_vtbl.Release)(mono_fmt.cast()), 0);
            assert_eq!((fmt_vtbl.Release)(prop_fmt.cast()), 0);
            assert_eq!((fvtbl.Release)(factory), 0);
        }
    }
}
