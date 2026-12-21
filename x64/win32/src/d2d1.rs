//! Minimal Direct2D slice: factory + DC render target (the only target
//! shape ViceHook-class overlays use), solid brushes, and bitmaps, all
//! painting premultiplied BGRA into an owned surface that `EndDraw`
//! blits into the bound GDI DIB. Unimplemented slots return E_NOTIMPL.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU32;

use crate::com::{Guid, HResult as HRESULT, S_OK};
use crate::dwrite::{addref_count, query, release_count};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;

pub const IID_IUNKNOWN: Guid = Guid::from_fields(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_FACTORY: Guid = Guid::from_fields(
    0x0615_2247,
    0x6f50,
    0x465a,
    [0x92, 0x45, 0x11, 0x8b, 0xfd, 0x3b, 0x60, 0x07],
);
const IID_RESOURCE: Guid = Guid::from_fields(
    0x2cd9_0691,
    0x12e2,
    0x11dc,
    [0x9f, 0xed, 0x00, 0x11, 0x43, 0xa0, 0x55, 0xf9],
);
const IID_RENDER_TARGET: Guid = Guid::from_fields(
    0x2cd9_0694,
    0x12e2,
    0x11dc,
    [0x9f, 0xed, 0x00, 0x11, 0x43, 0xa0, 0x55, 0xf9],
);
const IID_DC_RENDER_TARGET: Guid = Guid::from_fields(
    0x1c51_bc64,
    0xde61,
    0x46fd,
    [0x98, 0x99, 0x63, 0xa5, 0xd8, 0xf0, 0x39, 0x50],
);
const IID_BRUSH: Guid = Guid::from_fields(
    0x2cd9_06a8,
    0x12e2,
    0x11dc,
    [0x9f, 0xed, 0x00, 0x11, 0x43, 0xa0, 0x55, 0xf9],
);
const IID_SOLID_COLOR_BRUSH: Guid = Guid::from_fields(
    0x2cd9_06a9,
    0x12e2,
    0x11dc,
    [0x9f, 0xed, 0x00, 0x11, 0x43, 0xa0, 0x55, 0xf9],
);
const IID_IMAGE: Guid = Guid::from_fields(
    0x6501_9f75,
    0x8da2,
    0x497c,
    [0xb3, 0x2c, 0xdf, 0xa3, 0x4e, 0x48, 0xed, 0xe6],
);
const IID_BITMAP: Guid = Guid::from_fields(
    0xa229_6057,
    0xea42,
    0x4099,
    [0x98, 0x3b, 0x53, 0x9f, 0xb6, 0x50, 0x54, 0x26],
);

const DXGI_FORMAT_UNKNOWN: u32 = 0;
const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
const DXGI_FORMAT_B8G8R8X8_UNORM: u32 = 88;

const D2D1_ALPHA_MODE_UNKNOWN: u32 = 0;
const D2D1_ALPHA_MODE_PREMULTIPLIED: u32 = 1;
const D2D1_ALPHA_MODE_STRAIGHT: u32 = 2;
const D2D1_ALPHA_MODE_IGNORE: u32 = 3;

const D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR: u32 = 0;

const IDENTITY_TRANSFORM: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BitmapProperties {
    pub dxgi_format: u32,
    pub alpha_mode: u32,
    pub dpi_x: f32,
    pub dpi_y: f32,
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

fn premult(color: [f32; 4], opacity: f32) -> [u8; 4] {
    let alpha = (color[3] * opacity).clamp(0.0, 1.0);
    let channel = |value: f32| (value * alpha * 255.0).round().clamp(0.0, 255.0) as u8;
    [
        channel(color[2]),
        channel(color[1]),
        channel(color[0]),
        (alpha * 255.0).round() as u8,
    ]
}

fn blend_px(surface: &mut [u8], width: i32, height: i32, x: i32, y: i32, src: [u8; 4]) {
    if x < 0 || y < 0 || x >= width || y >= height {
        return;
    }
    let at = (y as usize * width as usize + x as usize) * 4;
    if at + 4 > surface.len() {
        return;
    }
    let inv = 1.0 - src[3] as f32 / 255.0;
    for channel in 0..4 {
        let value = src[channel] as f32 + surface[at + channel] as f32 * inv;
        surface[at + channel] = value.round().clamp(0.0, 255.0) as u8;
    }
}

// --- Factory ---------------------------------------------------------------

#[allow(
    dead_code,
    reason = "COM layout fields are accessed through the shared offset helpers"
)]
pub struct Factory {
    vtbl: *const FactoryVtbl,
    refs: AtomicU32,
}

#[repr(C)]
pub(crate) struct FactoryVtbl {
    pub QueryInterface: QueryFn<Factory>,
    pub AddRef: AddRefFn<Factory>,
    pub Release: ReleaseFn<Factory>,
    pub ReloadSystemMetrics: unsafe extern "win64" fn(*mut Factory),
    pub GetDesktopDpi: unsafe extern "win64" fn(*mut Factory, *mut f32, *mut f32),
    pub CreateRectangleGeometry: STHr<Factory>,
    pub CreateRoundedRectangleGeometry: STHr<Factory>,
    pub CreateEllipseGeometry: STHr<Factory>,
    pub CreateGeometryGroup: STHr<Factory>,
    pub CreateTransformedGeometry: STHr<Factory>,
    pub CreatePathGeometry: STHr<Factory>,
    pub CreateStrokeStyle: STHr<Factory>,
    pub CreateDrawingStateBlock: STHr<Factory>,
    pub CreateWicBitmapRenderTarget: STHr<Factory>,
    pub CreateHwndRenderTarget: STHr<Factory>,
    pub CreateDxgiSurfaceRenderTarget: STHr<Factory>,
    pub CreateDCRenderTarget:
        unsafe extern "win64" fn(*mut Factory, *const u8, *mut *mut c_void) -> HRESULT,
}

stub_hr!(factory_stub, Factory);

static FACTORY_VTBL: FactoryVtbl = FactoryVtbl {
    QueryInterface: factory_qi,
    AddRef: factory_addref,
    Release: factory_release,
    ReloadSystemMetrics: factory_noop,
    GetDesktopDpi: factory_get_dpi,
    CreateRectangleGeometry: factory_stub,
    CreateRoundedRectangleGeometry: factory_stub,
    CreateEllipseGeometry: factory_stub,
    CreateGeometryGroup: factory_stub,
    CreateTransformedGeometry: factory_stub,
    CreatePathGeometry: factory_stub,
    CreateStrokeStyle: factory_stub,
    CreateDrawingStateBlock: factory_stub,
    CreateWicBitmapRenderTarget: factory_stub,
    CreateHwndRenderTarget: factory_stub,
    CreateDxgiSurfaceRenderTarget: factory_stub,
    CreateDCRenderTarget: factory_create_dc_target,
};

unsafe extern "win64" fn factory_noop(_this: *mut Factory) {}

unsafe extern "win64" fn factory_get_dpi(_this: *mut Factory, x: *mut f32, y: *mut f32) {
    unsafe {
        if !x.is_null() {
            *x = 96.0;
        }
        if !y.is_null() {
            *y = 96.0;
        }
    }
}

unsafe extern "win64" fn factory_qi(
    this: *mut Factory,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    query(this.cast(), riid, out, &[IID_FACTORY, IID_IUNKNOWN])
}

unsafe extern "win64" fn factory_addref(this: *mut Factory) -> u32 {
    addref_count(this.cast())
}

unsafe extern "win64" fn factory_release(this: *mut Factory) -> u32 {
    let count = release_count(this.cast());
    if count == 0 {
        unsafe { drop(Box::from_raw(this)) };
    }
    count
}

unsafe extern "win64" fn factory_create_dc_target(
    this: *mut Factory,
    _props: *const u8,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    addref_count(this.cast());
    let target = Box::new(DcRenderTarget {
        vtbl: &DC_RENDER_TARGET_VTBL,
        refs: AtomicU32::new(1),
        factory: this.cast::<c_void>(),
        surface: Vec::new(),
        width: 0,
        height: 0,
        dc: 0,
        sub_x: 0,
        sub_y: 0,
        in_draw: false,
        transform: IDENTITY_TRANSFORM,
        clip_stack: Vec::new(),
    });
    unsafe { *out = Box::into_raw(target).cast::<c_void>() };
    S_OK
}

/// # Safety
/// Standard `D2D1CreateFactory` contract (ordinal #1).
pub unsafe extern "win64" fn D2D1CreateFactory(
    _factory_type: u32,
    riid: *const Guid,
    _options: *const c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if !riid.is_null() && unsafe { *riid } != IID_FACTORY {
        unsafe { *out = std::ptr::null_mut() };
        return E_NOINTERFACE;
    }
    let factory = Box::new(Factory {
        vtbl: &FACTORY_VTBL,
        refs: AtomicU32::new(1),
    });
    unsafe { *out = Box::into_raw(factory).cast::<c_void>() };
    S_OK
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    if dll.eq_ignore_ascii_case("d2d1.dll") && (name == "#1" || name == "D2D1CreateFactory") {
        Some(D2D1CreateFactory as *const () as usize)
    } else {
        None
    }
}

// --- Brush -----------------------------------------------------------------

#[repr(C)]
#[allow(
    dead_code,
    reason = "COM layout fields are accessed through the shared offset helpers"
)]
pub struct SolidColorBrush {
    vtbl: *const SolidColorBrushVtbl,
    refs: AtomicU32,
    factory: *mut c_void,
    color: [f32; 4],
    opacity: f32,
}

#[repr(C)]
pub(crate) struct SolidColorBrushVtbl {
    pub QueryInterface: QueryFn<SolidColorBrush>,
    pub AddRef: AddRefFn<SolidColorBrush>,
    pub Release: ReleaseFn<SolidColorBrush>,
    pub GetFactory: unsafe extern "win64" fn(*mut SolidColorBrush) -> *mut c_void,
    pub SetOpacity: unsafe extern "win64" fn(*mut SolidColorBrush, f32),
    pub SetTransform: unsafe extern "win64" fn(*mut SolidColorBrush, *const c_void),
    pub GetOpacity: unsafe extern "win64" fn(*mut SolidColorBrush) -> f32,
    pub GetTransform: unsafe extern "win64" fn(*mut SolidColorBrush, *mut c_void),
    pub SetColor: unsafe extern "win64" fn(*mut SolidColorBrush, *const [f32; 4]),
    pub GetColor: unsafe extern "win64" fn(*mut SolidColorBrush, *mut [f32; 4]),
}

static BRUSH_VTBL: SolidColorBrushVtbl = SolidColorBrushVtbl {
    QueryInterface: brush_qi,
    AddRef: brush_addref,
    Release: brush_release,
    GetFactory: brush_get_factory,
    SetOpacity: brush_set_opacity,
    SetTransform: brush_noop_transform,
    GetOpacity: brush_get_opacity,
    GetTransform: brush_get_transform,
    SetColor: brush_set_color,
    GetColor: brush_get_color,
};

unsafe extern "win64" fn brush_qi(
    this: *mut SolidColorBrush,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    query(
        this.cast(),
        riid,
        out,
        &[IID_SOLID_COLOR_BRUSH, IID_BRUSH, IID_RESOURCE, IID_IUNKNOWN],
    )
}

unsafe extern "win64" fn brush_addref(this: *mut SolidColorBrush) -> u32 {
    addref_count(this.cast())
}

unsafe extern "win64" fn brush_release(this: *mut SolidColorBrush) -> u32 {
    let count = release_count(this.cast());
    if count == 0 {
        unsafe {
            let brush = Box::from_raw(this);
            if !brush.factory.is_null() {
                factory_release(brush.factory.cast::<Factory>());
            }
            drop(brush);
        }
    }
    count
}

unsafe extern "win64" fn brush_get_factory(this: *mut SolidColorBrush) -> *mut c_void {
    let brush = unsafe { &*this };
    if !brush.factory.is_null() {
        addref_count(brush.factory);
    }
    brush.factory
}

unsafe extern "win64" fn brush_set_opacity(this: *mut SolidColorBrush, opacity: f32) {
    unsafe { &mut *this }.opacity = opacity;
}

unsafe extern "win64" fn brush_noop_transform(
    _this: *mut SolidColorBrush,
    _transform: *const c_void,
) {
}

unsafe extern "win64" fn brush_get_opacity(this: *mut SolidColorBrush) -> f32 {
    unsafe { (*this).opacity }
}

unsafe extern "win64" fn brush_get_transform(_this: *mut SolidColorBrush, out: *mut c_void) {
    if !out.is_null() {
        // SAFETY: D2D1_MATRIX_3X2_F identity (6 floats).
        unsafe {
            let floats = out.cast::<f32>();
            *floats = 1.0;
            *floats.add(1) = 0.0;
            *floats.add(2) = 0.0;
            *floats.add(3) = 1.0;
            *floats.add(4) = 0.0;
            *floats.add(5) = 0.0;
        }
    }
}

unsafe extern "win64" fn brush_set_color(this: *mut SolidColorBrush, color: *const [f32; 4]) {
    if !color.is_null() {
        unsafe { &mut *this }.color = unsafe { *color };
    }
}

unsafe extern "win64" fn brush_get_color(this: *mut SolidColorBrush, out: *mut [f32; 4]) {
    if !out.is_null() {
        unsafe { *out = (*this).color };
    }
}

fn brush_premult(brush: *mut c_void) -> [u8; 4] {
    if brush.is_null() {
        return [0, 0, 0, 0];
    }
    let brush = unsafe { &*(brush.cast::<SolidColorBrush>()) };
    premult(brush.color, brush.opacity)
}

// --- Bitmap ----------------------------------------------------------------

#[inline]
fn premul_u8(c: u8, a: u8) -> u8 {
    ((u16::from(c) * u16::from(a) + 127) / 255) as u8
}

fn convert_row_to_pbgra(
    src_row: &[u8],
    dst_row: &mut [u8],
    dxgi_format: u32,
    alpha_mode: u32,
) {
    let px_count = (src_row.len() / 4).min(dst_row.len() / 4);
    let swap_rb = dxgi_format == DXGI_FORMAT_R8G8B8A8_UNORM;
    let ignore_alpha =
        alpha_mode == D2D1_ALPHA_MODE_IGNORE || dxgi_format == DXGI_FORMAT_B8G8R8X8_UNORM;
    let straight_alpha = alpha_mode == D2D1_ALPHA_MODE_STRAIGHT;

    for i in 0..px_count {
        let off = i * 4;
        let (b, g, r, a) = if swap_rb {
            (src_row[off + 2], src_row[off + 1], src_row[off], src_row[off + 3])
        } else {
            (src_row[off], src_row[off + 1], src_row[off + 2], src_row[off + 3])
        };
        if ignore_alpha {
            dst_row[off] = b;
            dst_row[off + 1] = g;
            dst_row[off + 2] = r;
            dst_row[off + 3] = 255;
        } else if straight_alpha {
            dst_row[off] = premul_u8(b, a);
            dst_row[off + 1] = premul_u8(g, a);
            dst_row[off + 2] = premul_u8(r, a);
            dst_row[off + 3] = a;
        } else {
            dst_row[off] = b;
            dst_row[off + 1] = g;
            dst_row[off + 2] = r;
            dst_row[off + 3] = a;
        }
    }
}

#[repr(C)]
#[allow(
    dead_code,
    reason = "COM layout fields are accessed through the shared offset helpers"
)]
pub struct Bitmap {
    vtbl: *const BitmapVtbl,
    refs: AtomicU32,
    factory: *mut c_void,
    width: u32,
    height: u32,
    dpi_x: f32,
    dpi_y: f32,
    dxgi_format: u32,
    alpha_mode: u32,
    pbgra: Vec<u8>,
}

#[repr(C)]
pub(crate) struct BitmapVtbl {
    pub QueryInterface: QueryFn<Bitmap>,
    pub AddRef: AddRefFn<Bitmap>,
    pub Release: ReleaseFn<Bitmap>,
    pub GetFactory: unsafe extern "win64" fn(*mut Bitmap, *mut *mut c_void),
    pub GetSize: unsafe extern "win64" fn(*mut Bitmap, *mut [f32; 2]) -> *mut [f32; 2],
    pub GetPixelSize: unsafe extern "win64" fn(*mut Bitmap, *mut [u32; 2]) -> *mut [u32; 2],
    pub GetPixelFormat: unsafe extern "win64" fn(*mut Bitmap, *mut [u32; 2]) -> *mut [u32; 2],
    pub GetDpi: unsafe extern "win64" fn(*mut Bitmap, *mut f32, *mut f32),
    pub CopyFromBitmap: unsafe extern "win64" fn(
        *mut Bitmap,
        *const [u32; 2],
        *mut c_void,
        *const [u32; 4],
    ) -> HRESULT,
    pub CopyFromRenderTarget: unsafe extern "win64" fn(
        *mut Bitmap,
        *const [u32; 2],
        *mut c_void,
        *const [u32; 4],
    ) -> HRESULT,
    pub CopyFromMemory:
        unsafe extern "win64" fn(*mut Bitmap, *const [u32; 4], *const c_void, u32) -> HRESULT,
}

static BITMAP_VTBL: BitmapVtbl = BitmapVtbl {
    QueryInterface: bitmap_qi,
    AddRef: bitmap_addref,
    Release: bitmap_release,
    GetFactory: bitmap_get_factory,
    GetSize: bitmap_get_size,
    GetPixelSize: bitmap_get_pixel_size,
    GetPixelFormat: bitmap_get_pixel_format,
    GetDpi: bitmap_get_dpi,
    CopyFromBitmap: bitmap_copy_from_bitmap,
    CopyFromRenderTarget: bitmap_copy_from_render_target,
    CopyFromMemory: bitmap_copy_from_memory,
};

unsafe extern "win64" fn bitmap_qi(
    this: *mut Bitmap,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    query(
        this.cast(),
        riid,
        out,
        &[IID_BITMAP, IID_IMAGE, IID_RESOURCE, IID_IUNKNOWN],
    )
}

unsafe extern "win64" fn bitmap_addref(this: *mut Bitmap) -> u32 {
    addref_count(this.cast())
}

unsafe extern "win64" fn bitmap_release(this: *mut Bitmap) -> u32 {
    let count = release_count(this.cast());
    if count == 0 {
        unsafe {
            let bmp = Box::from_raw(this);
            if !bmp.factory.is_null() {
                factory_release(bmp.factory.cast::<Factory>());
            }
            drop(bmp);
        }
    }
    count
}

unsafe extern "win64" fn bitmap_get_factory(this: *mut Bitmap, out: *mut *mut c_void) {
    if out.is_null() {
        return;
    }
    let bmp = unsafe { &*this };
    if !bmp.factory.is_null() {
        addref_count(bmp.factory);
    }
    unsafe { *out = bmp.factory };
}

unsafe extern "win64" fn bitmap_get_size(this: *mut Bitmap, out: *mut [f32; 2]) -> *mut [f32; 2] {
    if !out.is_null() {
        let bmp = unsafe { &*this };
        let w = bmp.width as f32 * 96.0 / bmp.dpi_x;
        let h = bmp.height as f32 * 96.0 / bmp.dpi_y;
        unsafe { *out = [w, h] };
    }
    out
}

unsafe extern "win64" fn bitmap_get_pixel_size(
    this: *mut Bitmap,
    out: *mut [u32; 2],
) -> *mut [u32; 2] {
    if !out.is_null() {
        let bmp = unsafe { &*this };
        unsafe { *out = [bmp.width, bmp.height] };
    }
    out
}

unsafe extern "win64" fn bitmap_get_pixel_format(
    this: *mut Bitmap,
    out: *mut [u32; 2],
) -> *mut [u32; 2] {
    if !out.is_null() {
        let bmp = unsafe { &*this };
        unsafe { *out = [bmp.dxgi_format, bmp.alpha_mode] };
    }
    out
}

unsafe extern "win64" fn bitmap_get_dpi(this: *mut Bitmap, x: *mut f32, y: *mut f32) {
    let bmp = unsafe { &*this };
    unsafe {
        if !x.is_null() {
            *x = bmp.dpi_x;
        }
        if !y.is_null() {
            *y = bmp.dpi_y;
        }
    }
}

impl Bitmap {
    unsafe fn write_memory_rect(
        &mut self,
        dst_rect: [u32; 4],
        src_data: *const c_void,
        pitch: u32,
    ) -> HRESULT {
        if src_data.is_null() {
            return E_INVALIDARG;
        }
        let [left, top, right, bottom] = dst_rect;
        if left > right || top > bottom || right > self.width || bottom > self.height {
            return E_INVALIDARG;
        }
        let rw = (right - left) as usize;
        let rh = (bottom - top) as usize;
        if rw == 0 || rh == 0 {
            return S_OK;
        }
        let row_bytes = rw * 4;
        if (pitch as usize) < row_bytes {
            return E_INVALIDARG;
        }
        let src_ptr = src_data.cast::<u8>();
        let dst_stride = self.width as usize * 4;
        for row in 0..rh {
            let src_row = unsafe { std::slice::from_raw_parts(src_ptr.add(row * pitch as usize), row_bytes) };
            let dst_off = (top as usize + row) * dst_stride + left as usize * 4;
            let dst_row = &mut self.pbgra[dst_off..dst_off + row_bytes];
            convert_row_to_pbgra(src_row, dst_row, self.dxgi_format, self.alpha_mode);
        }
        S_OK
    }

    #[inline]
    fn texel(&self, x: i32, y: i32) -> [f32; 4] {
        let cx = x.clamp(0, self.width as i32 - 1) as usize;
        let cy = y.clamp(0, self.height as i32 - 1) as usize;
        let at = (cy * self.width as usize + cx) * 4;
        [
            self.pbgra[at] as f32,
            self.pbgra[at + 1] as f32,
            self.pbgra[at + 2] as f32,
            self.pbgra[at + 3] as f32,
        ]
    }
}

unsafe extern "win64" fn bitmap_copy_from_bitmap(
    this: *mut Bitmap,
    dest_point: *const [u32; 2],
    bitmap: *mut c_void,
    src_rect: *const [u32; 4],
) -> HRESULT {
    if bitmap.is_null() {
        return E_INVALIDARG;
    }
    let dst = unsafe { &mut *this };
    let src = unsafe { &*(bitmap.cast::<Bitmap>()) };
    if std::ptr::eq(dst, src) {
        return E_INVALIDARG;
    }
    let [dx, dy] = if dest_point.is_null() {
        [0, 0]
    } else {
        unsafe { *dest_point }
    };
    let [sl, st, sr, sb] = if src_rect.is_null() {
        [0, 0, src.width, src.height]
    } else {
        unsafe { *src_rect }
    };
    if sl > sr || st > sb || sr > src.width || sb > src.height {
        return E_INVALIDARG;
    }
    let rw = sr - sl;
    let rh = sb - st;
    if dx.saturating_add(rw) > dst.width || dy.saturating_add(rh) > dst.height {
        return E_INVALIDARG;
    }
    let row_bytes = rw as usize * 4;
    let src_stride = src.width as usize * 4;
    let dst_stride = dst.width as usize * 4;
    for row in 0..rh as usize {
        let s_off = (st as usize + row) * src_stride + sl as usize * 4;
        let d_off = (dy as usize + row) * dst_stride + dx as usize * 4;
        dst.pbgra[d_off..d_off + row_bytes].copy_from_slice(&src.pbgra[s_off..s_off + row_bytes]);
    }
    S_OK
}

unsafe extern "win64" fn bitmap_copy_from_render_target(
    _this: *mut Bitmap,
    _dest_point: *const [u32; 2],
    _render_target: *mut c_void,
    _src_rect: *const [u32; 4],
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn bitmap_copy_from_memory(
    this: *mut Bitmap,
    dst_rect: *const [u32; 4],
    src_data: *const c_void,
    pitch: u32,
) -> HRESULT {
    let bmp = unsafe { &mut *this };
    let rect = if dst_rect.is_null() {
        [0, 0, bmp.width, bmp.height]
    } else {
        unsafe { *dst_rect }
    };
    unsafe { bmp.write_memory_rect(rect, src_data, pitch) }
}


// --- DC render target ------------------------------------------------------

#[repr(C)]
#[allow(
    dead_code,
    reason = "COM layout fields are accessed through the shared offset helpers"
)]
pub struct DcRenderTarget {
    vtbl: *const DcRenderTargetVtbl,
    refs: AtomicU32,
    factory: *mut c_void,
    surface: Vec<u8>,
    width: i32,
    height: i32,
    dc: usize,
    sub_x: i32,
    sub_y: i32,
    in_draw: bool,
    transform: [f32; 6],
    clip_stack: Vec<[f32; 4]>,
}

#[allow(clippy::too_many_arguments)]
#[repr(C)]
pub(crate) struct DcRenderTargetVtbl {
    pub QueryInterface: QueryFn<DcRenderTarget>,
    pub AddRef: AddRefFn<DcRenderTarget>,
    pub Release: ReleaseFn<DcRenderTarget>,
    pub GetFactory: unsafe extern "win64" fn(*mut DcRenderTarget) -> *mut c_void,
    pub CreateBitmap: unsafe extern "win64" fn(
        *mut DcRenderTarget,
        u64,
        *const c_void,
        u32,
        *const BitmapProperties,
        *mut *mut c_void,
    ) -> HRESULT,
    pub CreateBitmapFromWicBitmap: unsafe extern "win64" fn(
        *mut DcRenderTarget,
        *mut c_void,
        *const BitmapProperties,
        *mut *mut c_void,
    ) -> HRESULT,
    pub CreateSharedBitmap: STHr<DcRenderTarget>,
    pub CreateBitmapBrush: STHr<DcRenderTarget>,
    pub CreateSolidColorBrush: unsafe extern "win64" fn(
        *mut DcRenderTarget,
        *const [f32; 4],
        *const c_void,
        *mut *mut c_void,
    ) -> HRESULT,
    pub CreateGradientStopCollection: STHr<DcRenderTarget>,
    pub CreateLinearGradientBrush: STHr<DcRenderTarget>,
    pub CreateRadialGradientBrush: STHr<DcRenderTarget>,
    pub CreateCompatibleRenderTarget: STHr<DcRenderTarget>,
    pub CreateLayer: STHr<DcRenderTarget>,
    pub CreateMesh: STHr<DcRenderTarget>,
    pub DrawLine: STHr<DcRenderTarget>,
    pub DrawRectangle: STHr<DcRenderTarget>,
    pub FillRectangle: unsafe extern "win64" fn(*mut DcRenderTarget, *const [f32; 4], *mut c_void),
    pub DrawRoundedRectangle: STHr<DcRenderTarget>,
    pub FillRoundedRectangle: STHr<DcRenderTarget>,
    pub DrawEllipse: STHr<DcRenderTarget>,
    pub FillEllipse: STHr<DcRenderTarget>,
    pub DrawGeometry: STHr<DcRenderTarget>,
    pub FillGeometry: STHr<DcRenderTarget>,
    pub FillMesh: STHr<DcRenderTarget>,
    pub FillOpacityMask: STHr<DcRenderTarget>,
    pub DrawBitmap: unsafe extern "win64" fn(
        *mut DcRenderTarget,
        *mut c_void,
        *const [f32; 4],
        f32,
        u32,
        *const [f32; 4],
    ),
    pub DrawText: unsafe extern "win64" fn(
        *mut DcRenderTarget,
        *const u16,
        u32,
        *mut c_void,
        *const [f32; 4],
        *mut c_void,
        u32,
        u32,
    ),
    pub DrawTextLayout:
        unsafe extern "win64" fn(*mut DcRenderTarget, u64, *mut c_void, *mut c_void, u32),
    pub DrawGlyphRun: STHr<DcRenderTarget>,
    pub SetTransform: unsafe extern "win64" fn(*mut DcRenderTarget, *const c_void),
    pub GetTransform: unsafe extern "win64" fn(*mut DcRenderTarget, *mut c_void),
    pub SetAntialiasMode: unsafe extern "win64" fn(*mut DcRenderTarget, u32),
    pub GetAntialiasMode: unsafe extern "win64" fn(*mut DcRenderTarget) -> u32,
    pub SetTextAntialiasMode: unsafe extern "win64" fn(*mut DcRenderTarget, u32),
    pub GetTextAntialiasMode: unsafe extern "win64" fn(*mut DcRenderTarget) -> u32,
    pub SetTextRenderingParams: STHr<DcRenderTarget>,
    pub GetTextRenderingParams: STHr<DcRenderTarget>,
    pub SetTags: STHr<DcRenderTarget>,
    pub GetTags: STHr<DcRenderTarget>,
    pub PushLayer: STHr<DcRenderTarget>,
    pub PopLayer: STHr<DcRenderTarget>,
    pub Flush: unsafe extern "win64" fn(*mut DcRenderTarget) -> HRESULT,
    pub SaveDrawingState: STHr<DcRenderTarget>,
    pub RestoreDrawingState: STHr<DcRenderTarget>,
    pub PushAxisAlignedClip: unsafe extern "win64" fn(*mut DcRenderTarget, *const [f32; 4], u32),
    pub PopAxisAlignedClip: unsafe extern "win64" fn(*mut DcRenderTarget),
    pub Clear: unsafe extern "win64" fn(*mut DcRenderTarget, *const [f32; 4]),
    pub BeginDraw: unsafe extern "win64" fn(*mut DcRenderTarget),
    pub EndDraw: unsafe extern "win64" fn(*mut DcRenderTarget, *mut u64, *mut u64) -> HRESULT,
    pub GetPixelFormat: unsafe extern "win64" fn(*mut DcRenderTarget) -> u64,
    pub SetDpi: unsafe extern "win64" fn(*mut DcRenderTarget, f32, f32),
    pub GetDpi: unsafe extern "win64" fn(*mut DcRenderTarget, *mut f32, *mut f32),
    pub GetSize: unsafe extern "win64" fn(*mut DcRenderTarget, *mut [f32; 2]),
    pub GetPixelSize: unsafe extern "win64" fn(*mut DcRenderTarget) -> u64,
    pub GetMaximumBitmapSize: unsafe extern "win64" fn(*mut DcRenderTarget) -> u32,
    pub IsSupported: unsafe extern "win64" fn(*mut DcRenderTarget, *const c_void) -> i32,
    pub BindDC:
        unsafe extern "win64" fn(*mut DcRenderTarget, *mut c_void, *const [i32; 4]) -> HRESULT,
}

stub_hr!(dcrt_stub, DcRenderTarget);

static DC_RENDER_TARGET_VTBL: DcRenderTargetVtbl = DcRenderTargetVtbl {
    QueryInterface: dcrt_qi,
    AddRef: dcrt_addref,
    Release: dcrt_release,
    GetFactory: dcrt_get_factory,
    CreateBitmap: dcrt_create_bitmap,
    CreateBitmapFromWicBitmap: dcrt_create_bitmap_from_wic,
    CreateSharedBitmap: dcrt_stub,
    CreateBitmapBrush: dcrt_stub,
    CreateSolidColorBrush: dcrt_create_solid_brush,
    CreateGradientStopCollection: dcrt_stub,
    CreateLinearGradientBrush: dcrt_stub,
    CreateRadialGradientBrush: dcrt_stub,
    CreateCompatibleRenderTarget: dcrt_stub,
    CreateLayer: dcrt_stub,
    CreateMesh: dcrt_stub,
    DrawLine: dcrt_stub,
    DrawRectangle: dcrt_stub,
    FillRectangle: dcrt_fill_rectangle,
    DrawRoundedRectangle: dcrt_stub,
    FillRoundedRectangle: dcrt_stub,
    DrawEllipse: dcrt_stub,
    FillEllipse: dcrt_stub,
    DrawGeometry: dcrt_stub,
    FillGeometry: dcrt_stub,
    FillMesh: dcrt_stub,
    FillOpacityMask: dcrt_stub,
    DrawBitmap: dcrt_draw_bitmap,
    DrawText: dcrt_draw_text,
    DrawTextLayout: dcrt_draw_text_layout,
    DrawGlyphRun: dcrt_stub,
    SetTransform: dcrt_set_transform,
    GetTransform: dcrt_get_transform,
    SetAntialiasMode: dcrt_noop_u32,
    GetAntialiasMode: dcrt_zero_u32,
    SetTextAntialiasMode: dcrt_noop_u32,
    GetTextAntialiasMode: dcrt_zero_u32,
    SetTextRenderingParams: dcrt_stub,
    GetTextRenderingParams: dcrt_stub,
    SetTags: dcrt_stub,
    GetTags: dcrt_stub,
    PushLayer: dcrt_stub,
    PopLayer: dcrt_stub,
    Flush: dcrt_flush,
    SaveDrawingState: dcrt_stub,
    RestoreDrawingState: dcrt_stub,
    PushAxisAlignedClip: dcrt_push_axis_aligned_clip,
    PopAxisAlignedClip: dcrt_pop_axis_aligned_clip,
    Clear: dcrt_clear,
    BeginDraw: dcrt_begin_draw,
    EndDraw: dcrt_end_draw,
    GetPixelFormat: dcrt_get_pixel_format,
    SetDpi: factory_noop_dpi,
    GetDpi: dcrt_get_dpi,
    GetSize: dcrt_get_size,
    GetPixelSize: dcrt_get_pixel_size,
    GetMaximumBitmapSize: dcrt_max_bitmap,
    IsSupported: dcrt_is_supported,
    BindDC: dcrt_bind_dc,
};

unsafe extern "win64" fn factory_noop_dpi(_this: *mut DcRenderTarget, _x: f32, _y: f32) {}

unsafe extern "win64" fn dcrt_qi(
    this: *mut DcRenderTarget,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    query(
        this.cast(),
        riid,
        out,
        &[
            IID_DC_RENDER_TARGET,
            IID_RENDER_TARGET,
            IID_RESOURCE,
            IID_IUNKNOWN,
        ],
    )
}

unsafe extern "win64" fn dcrt_addref(this: *mut DcRenderTarget) -> u32 {
    addref_count(this.cast())
}

unsafe extern "win64" fn dcrt_release(this: *mut DcRenderTarget) -> u32 {
    let count = release_count(this.cast());
    if count == 0 {
        unsafe {
            let target = Box::from_raw(this);
            if !target.factory.is_null() {
                factory_release(target.factory.cast::<Factory>());
            }
            drop(target);
        }
    }
    count
}

unsafe extern "win64" fn dcrt_get_factory(this: *mut DcRenderTarget) -> *mut c_void {
    let target = unsafe { &*this };
    if !target.factory.is_null() {
        addref_count(target.factory);
    }
    target.factory
}

unsafe extern "win64" fn dcrt_create_solid_brush(
    this: *mut DcRenderTarget,
    color: *const [f32; 4],
    props: *const c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let target = unsafe { &*this };
    if !target.factory.is_null() {
        addref_count(target.factory);
    }
    let opacity = if props.is_null() {
        1.0
    } else {
        unsafe { *(props.cast::<f32>()) }
    };
    let brush = Box::new(SolidColorBrush {
        vtbl: &BRUSH_VTBL,
        refs: AtomicU32::new(1),
        factory: target.factory,
        color: if color.is_null() {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            unsafe { *color }
        },
        opacity,
    });
    unsafe { *out = Box::into_raw(brush).cast::<c_void>() };
    S_OK
}

fn transform_point(m: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    (x * m[0] + y * m[2] + m[4], x * m[1] + y * m[3] + m[5])
}

pub(crate) fn transform_aabb(m: [f32; 6], rect: [f32; 4]) -> [f32; 4] {
    let corners = [
        transform_point(m, rect[0], rect[1]),
        transform_point(m, rect[2], rect[1]),
        transform_point(m, rect[0], rect[3]),
        transform_point(m, rect[2], rect[3]),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in corners {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    [min_x, min_y, max_x, max_y]
}

impl DcRenderTarget {
    fn effective_clip(&self) -> [f32; 4] {
        let mut clip = [0.0, 0.0, self.width as f32, self.height as f32];
        for r in &self.clip_stack {
            clip[0] = clip[0].max(r[0]);
            clip[1] = clip[1].max(r[1]);
            clip[2] = clip[2].min(r[2]);
            clip[3] = clip[3].min(r[3]);
        }
        clip
    }

    fn blend(&mut self, x: i32, y: i32, src: [u8; 4]) {
        blend_px(&mut self.surface, self.width, self.height, x, y, src);
    }

    fn fill(&mut self, rect: [f32; 4], src: [u8; 4]) {
        let clip = self.effective_clip();
        if clip[2] <= clip[0] || clip[3] <= clip[1] {
            return;
        }
        let m = self.transform;
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() < 1e-12 {
            return;
        }
        let aabb = transform_aabb(m, rect);
        let x0 = (aabb[0].max(clip[0]).floor() as i32).max(0);
        let y0 = (aabb[1].max(clip[1]).floor() as i32).max(0);
        let x1 = (aabb[2].min(clip[2]).ceil() as i32).min(self.width);
        let y1 = (aabb[3].min(clip[3]).ceil() as i32).min(self.height);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            if py < clip[1] || py >= clip[3] {
                continue;
            }
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                if px < clip[0] || px >= clip[2] {
                    continue;
                }
                let tx = px - m[4];
                let ty = py - m[5];
                let lx = (tx * m[3] - ty * m[2]) / det;
                let ly = (-tx * m[1] + ty * m[0]) / det;
                if lx >= rect[0] && lx < rect[2] && ly >= rect[1] && ly < rect[3] {
                    self.blend(x, y, src);
                }
            }
        }
    }

    fn present(&mut self) {
        if self.dc != 0 && self.width > 0 && self.height > 0 {
            crate::stubs::blit_to_dc_at(
                self.dc,
                &self.surface,
                self.width,
                self.height,
                self.sub_x,
                self.sub_y,
            );
        }
    }
}

unsafe extern "win64" fn dcrt_fill_rectangle(
    this: *mut DcRenderTarget,
    rect: *const [f32; 4],
    brush: *mut c_void,
) {
    if rect.is_null() {
        return;
    }
    let target = unsafe { &mut *this };
    target.fill(unsafe { *rect }, brush_premult(brush));
}

unsafe extern "win64" fn dcrt_draw_bitmap(
    this: *mut DcRenderTarget,
    bitmap: *mut c_void,
    dst_rect: *const [f32; 4],
    opacity: f32,
    interpolation: u32,
    src_rect: *const [f32; 4],
) {
    if bitmap.is_null() {
        return;
    }
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let target = unsafe { &mut *this };
    let bmp = unsafe { &*(bitmap.cast::<Bitmap>()) };
    if bmp.width == 0 || bmp.height == 0 || target.width <= 0 || target.height <= 0 {
        return;
    }

    let dip_to_px_x = bmp.dpi_x / 96.0;
    let dip_to_px_y = bmp.dpi_y / 96.0;
    let bmp_dip_w = bmp.width as f32 / dip_to_px_x;
    let bmp_dip_h = bmp.height as f32 / dip_to_px_y;

    let src_dip = if src_rect.is_null() {
        [0.0, 0.0, bmp_dip_w, bmp_dip_h]
    } else {
        unsafe { *src_rect }
    };
    let src_w_dip = src_dip[2] - src_dip[0];
    let src_h_dip = src_dip[3] - src_dip[1];
    if src_w_dip <= 0.0 || src_h_dip <= 0.0 {
        return;
    }

    let dst = if dst_rect.is_null() {
        [0.0, 0.0, src_w_dip, src_h_dip]
    } else {
        unsafe { *dst_rect }
    };
    let dst_w = dst[2] - dst[0];
    let dst_h = dst[3] - dst[1];
    if dst_w <= 0.0 || dst_h <= 0.0 {
        return;
    }

    let clip = target.effective_clip();
    if clip[2] <= clip[0] || clip[3] <= clip[1] {
        return;
    }

    let m = target.transform;
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-12 {
        return;
    }

    let src_px = [
        src_dip[0] * dip_to_px_x,
        src_dip[1] * dip_to_px_y,
        src_dip[2] * dip_to_px_x,
        src_dip[3] * dip_to_px_y,
    ];
    let src_px_w = src_px[2] - src_px[0];
    let src_px_h = src_px[3] - src_px[1];
    let min_sx = (src_px[0].floor() as i32).clamp(0, bmp.width as i32 - 1);
    let max_sx = ((src_px[2].ceil() as i32) - 1).clamp(min_sx, bmp.width as i32 - 1);
    let min_sy = (src_px[1].floor() as i32).clamp(0, bmp.height as i32 - 1);
    let max_sy = ((src_px[3].ceil() as i32) - 1).clamp(min_sy, bmp.height as i32 - 1);

    let aabb = transform_aabb(m, dst);
    let x0 = (aabb[0].max(clip[0]).floor() as i32).max(0);
    let y0 = (aabb[1].max(clip[1]).floor() as i32).max(0);
    let x1 = (aabb[2].min(clip[2]).ceil() as i32).min(target.width);
    let y1 = (aabb[3].min(clip[3]).ceil() as i32).min(target.height);
    let nearest = interpolation == D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR;

    for y in y0..y1 {
        let py = y as f32 + 0.5;
        if py < clip[1] || py >= clip[3] {
            continue;
        }
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            if px < clip[0] || px >= clip[2] {
                continue;
            }
            let tx = px - m[4];
            let ty = py - m[5];
            let lx = (tx * m[3] - ty * m[2]) / det;
            let ly = (-tx * m[1] + ty * m[0]) / det;
            if lx < dst[0] || lx >= dst[2] || ly < dst[1] || ly >= dst[3] {
                continue;
            }
            let u = (lx - dst[0]) / dst_w;
            let v = (ly - dst[1]) / dst_h;
            let sx = src_px[0] + u * src_px_w;
            let sy = src_px[1] + v * src_px_h;

            let sampled = if nearest {
                let ix = (sx.floor() as i32).clamp(min_sx, max_sx);
                let iy = (sy.floor() as i32).clamp(min_sy, max_sy);
                bmp.texel(ix, iy)
            } else {
                let fx = sx - 0.5;
                let fy = sy - 0.5;
                let ix0 = fx.floor() as i32;
                let iy0 = fy.floor() as i32;
                let wx = fx - ix0 as f32;
                let wy = fy - iy0 as f32;
                let c00 = bmp.texel(ix0.clamp(min_sx, max_sx), iy0.clamp(min_sy, max_sy));
                let c10 = bmp.texel((ix0 + 1).clamp(min_sx, max_sx), iy0.clamp(min_sy, max_sy));
                let c01 = bmp.texel(ix0.clamp(min_sx, max_sx), (iy0 + 1).clamp(min_sy, max_sy));
                let c11 = bmp.texel(
                    (ix0 + 1).clamp(min_sx, max_sx),
                    (iy0 + 1).clamp(min_sy, max_sy),
                );
                let mut out = [0.0f32; 4];
                for c in 0..4 {
                    let top = c00[c] + (c10[c] - c00[c]) * wx;
                    let bot = c01[c] + (c11[c] - c01[c]) * wx;
                    out[c] = top + (bot - top) * wy;
                }
                out
            };

            let src_pixel = [
                (sampled[0] * opacity).round().clamp(0.0, 255.0) as u8,
                (sampled[1] * opacity).round().clamp(0.0, 255.0) as u8,
                (sampled[2] * opacity).round().clamp(0.0, 255.0) as u8,
                (sampled[3] * opacity).round().clamp(0.0, 255.0) as u8,
            ];
            if src_pixel[3] == 0 && src_pixel[0] == 0 && src_pixel[1] == 0 && src_pixel[2] == 0 {
                continue;
            }
            blend_px(&mut target.surface, target.width, target.height, x, y, src_pixel);
        }
    }
}

unsafe extern "win64" fn dcrt_draw_text(
    this: *mut DcRenderTarget,
    text: *const u16,
    text_length: u32,
    format: *mut c_void,
    layout_rect: *const [f32; 4],
    brush: *mut c_void,
    options: u32,
    _measuring_mode: u32,
) {
    if text.is_null() || format.is_null() || layout_rect.is_null() {
        return;
    }
    let target = unsafe { &mut *this };
    let state = crate::dwrite::state_of(format);
    // SAFETY: the caller's string.
    let slice = unsafe { std::slice::from_raw_parts(text, text_length as usize) };
    let transform = target.transform;
    let clip = target.effective_clip();
    crate::dwrite::draw_text(
        &mut target.surface,
        target.width,
        target.height,
        slice,
        &state,
        unsafe { *layout_rect },
        brush_premult(brush),
        options & 0x2 != 0,
        transform,
        clip,
    );
}

unsafe extern "win64" fn dcrt_draw_text_layout(
    this: *mut DcRenderTarget,
    origin: u64,
    layout: *mut c_void,
    brush: *mut c_void,
    options: u32,
) {
    // D2D1_POINT_2F origin travels packed in one register (x low, y high).
    let origin_x = f32::from_bits(origin as u32);
    let origin_y = f32::from_bits((origin >> 32) as u32);
    if layout.is_null() {
        return;
    }
    let target = unsafe { &mut *this };
    let (text, max_w, max_h) = crate::dwrite::layout_text(layout);
    let state = crate::dwrite::state_of(layout);
    let transform = target.transform;
    let clip = target.effective_clip();
    crate::dwrite::draw_text(
        &mut target.surface,
        target.width,
        target.height,
        &text,
        &state,
        [origin_x, origin_y, origin_x + max_w, origin_y + max_h],
        brush_premult(brush),
        options & 0x2 != 0,
        transform,
        clip,
    );
}

unsafe extern "win64" fn dcrt_clear(this: *mut DcRenderTarget, color: *const [f32; 4]) {
    let target = unsafe { &mut *this };
    let src = if color.is_null() {
        [0, 0, 0, 0]
    } else {
        premult(unsafe { *color }, 1.0)
    };
    // Clear replaces the retained surface; it does not composite over it.
    for pixel in target.surface.as_chunks_mut::<4>().0 {
        *pixel = src;
    }
}

unsafe extern "win64" fn dcrt_begin_draw(this: *mut DcRenderTarget) {
    unsafe { &mut *this }.in_draw = true;
}

unsafe extern "win64" fn dcrt_end_draw(
    this: *mut DcRenderTarget,
    tag1: *mut u64,
    tag2: *mut u64,
) -> HRESULT {
    let target = unsafe { &mut *this };
    target.in_draw = false;
    target.present();
    if !tag1.is_null() {
        unsafe { *tag1 = 0 };
    }
    if !tag2.is_null() {
        unsafe { *tag2 = 0 };
    }
    S_OK
}

unsafe extern "win64" fn dcrt_flush(this: *mut DcRenderTarget) -> HRESULT {
    unsafe { &mut *this }.present();
    S_OK
}

fn unpack_bitmap_props(props: *const BitmapProperties) -> (u32, u32, f32, f32) {
    if props.is_null() {
        return (
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D2D1_ALPHA_MODE_PREMULTIPLIED,
            96.0,
            96.0,
        );
    }
    let p = unsafe { *props };
    let dxgi_format = if p.dxgi_format == DXGI_FORMAT_UNKNOWN {
        DXGI_FORMAT_B8G8R8A8_UNORM
    } else {
        p.dxgi_format
    };
    let alpha_mode = if p.alpha_mode == D2D1_ALPHA_MODE_UNKNOWN {
        D2D1_ALPHA_MODE_PREMULTIPLIED
    } else {
        p.alpha_mode
    };
    let dpi_x = if p.dpi_x.is_finite() && p.dpi_x > 0.0 {
        p.dpi_x
    } else {
        96.0
    };
    let dpi_y = if p.dpi_y.is_finite() && p.dpi_y > 0.0 {
        p.dpi_y
    } else {
        96.0
    };
    (dxgi_format, alpha_mode, dpi_x, dpi_y)
}

unsafe extern "win64" fn dcrt_create_bitmap(
    this: *mut DcRenderTarget,
    size: u64,
    src_data: *const c_void,
    pitch: u32,
    props: *const BitmapProperties,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    let width = size as u32;
    let height = (size >> 32) as u32;
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return E_INVALIDARG;
    }
    let (dxgi_format, alpha_mode, dpi_x, dpi_y) = unpack_bitmap_props(props);
    if !matches!(
        dxgi_format,
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8X8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM
    ) {
        return E_INVALIDARG;
    }
    let Some(byte_len) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|v| v.checked_mul(4))
    else {
        return E_INVALIDARG;
    };
    let target = unsafe { &*this };
    let mut bmp = Box::new(Bitmap {
        vtbl: &BITMAP_VTBL,
        refs: AtomicU32::new(1),
        factory: target.factory,
        width,
        height,
        dpi_x,
        dpi_y,
        dxgi_format,
        alpha_mode,
        pbgra: vec![0u8; byte_len],
    });
    if !src_data.is_null() {
        let hr = unsafe { bmp.write_memory_rect([0, 0, width, height], src_data, pitch) };
        if hr < 0 {
            return hr;
        }
    }
    if !target.factory.is_null() {
        addref_count(target.factory);
    }
    unsafe { *out = Box::into_raw(bmp).cast::<c_void>() };
    S_OK
}

unsafe extern "win64" fn dcrt_create_bitmap_from_wic(
    this: *mut DcRenderTarget,
    wic_bitmap: *mut c_void,
    props: *const BitmapProperties,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    let Some((width, height, mut pbgra)) = (unsafe { crate::wic::read_source_pbgra(wic_bitmap) })
    else {
        return E_INVALIDARG;
    };
    let (dxgi_format, alpha_mode, dpi_x, dpi_y) = unpack_bitmap_props(props);
    if alpha_mode == D2D1_ALPHA_MODE_IGNORE || dxgi_format == DXGI_FORMAT_B8G8R8X8_UNORM {
        for px in pbgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    let target = unsafe { &*this };
    if !target.factory.is_null() {
        addref_count(target.factory);
    }
    let bmp = Box::new(Bitmap {
        vtbl: &BITMAP_VTBL,
        refs: AtomicU32::new(1),
        factory: target.factory,
        width,
        height,
        dpi_x,
        dpi_y,
        dxgi_format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alpha_mode: if alpha_mode == D2D1_ALPHA_MODE_IGNORE {
            D2D1_ALPHA_MODE_IGNORE
        } else {
            D2D1_ALPHA_MODE_PREMULTIPLIED
        },
        pbgra,
    });
    unsafe { *out = Box::into_raw(bmp).cast::<c_void>() };
    S_OK
}

unsafe extern "win64" fn dcrt_set_transform(this: *mut DcRenderTarget, transform: *const c_void) {
    let target = unsafe { &mut *this };
    if transform.is_null() {
        target.transform = IDENTITY_TRANSFORM;
    } else {
        target.transform = unsafe { *(transform.cast::<[f32; 6]>()) };
    }
}

unsafe extern "win64" fn dcrt_get_transform(this: *mut DcRenderTarget, out: *mut c_void) {
    if !out.is_null() {
        let target = unsafe { &*this };
        unsafe { *(out.cast::<[f32; 6]>()) = target.transform };
    }
}

unsafe extern "win64" fn dcrt_noop_u32(_this: *mut DcRenderTarget, _value: u32) {}

unsafe extern "win64" fn dcrt_zero_u32(_this: *mut DcRenderTarget) -> u32 {
    0
}

unsafe extern "win64" fn dcrt_push_axis_aligned_clip(
    this: *mut DcRenderTarget,
    rect: *const [f32; 4],
    _mode: u32,
) {
    if rect.is_null() {
        return;
    }
    let target = unsafe { &mut *this };
    let transformed = transform_aabb(target.transform, unsafe { *rect });
    target.clip_stack.push(transformed);
}

unsafe extern "win64" fn dcrt_pop_axis_aligned_clip(this: *mut DcRenderTarget) {
    let target = unsafe { &mut *this };
    target.clip_stack.pop();
}

unsafe extern "win64" fn dcrt_get_dpi(_this: *mut DcRenderTarget, x: *mut f32, y: *mut f32) {
    unsafe { factory_get_dpi(std::ptr::null_mut(), x, y) };
}

unsafe extern "win64" fn dcrt_get_size(this: *mut DcRenderTarget, out: *mut [f32; 2]) {
    if !out.is_null() {
        let target = unsafe { &*this };
        unsafe { *out = [target.width as f32, target.height as f32] };
    }
}

unsafe extern "win64" fn dcrt_get_pixel_size(this: *mut DcRenderTarget) -> u64 {
    let target = unsafe { &*this };
    (target.width.max(0) as u64) | ((target.height.max(0) as u64) << 32)
}

unsafe extern "win64" fn dcrt_get_pixel_format(_this: *mut DcRenderTarget) -> u64 {
    // DXGI_FORMAT_B8G8R8A8_UNORM (87) low, D2D1_ALPHA_MODE_PREMULTIPLIED (1) high.
    87 | (1u64 << 32)
}

unsafe extern "win64" fn dcrt_max_bitmap(_this: *mut DcRenderTarget) -> u32 {
    16384
}

unsafe extern "win64" fn dcrt_is_supported(
    _this: *mut DcRenderTarget,
    _props: *const c_void,
) -> i32 {
    1
}

unsafe extern "win64" fn dcrt_bind_dc(
    this: *mut DcRenderTarget,
    dc: *mut c_void,
    subrect: *const [i32; 4],
) -> HRESULT {
    let target = unsafe { &mut *this };
    let Some((dib_w, dib_h)) = crate::stubs::dc_bitmap_size(dc as usize) else {
        return E_INVALIDARG;
    };
    let rect = if subrect.is_null() {
        [0, 0, dib_w, dib_h]
    } else {
        unsafe { *subrect }
    };
    let x = rect[0].max(0);
    let y = rect[1].max(0);
    let w = (rect[2] - rect[0]).min(dib_w - x).max(0);
    let h = (rect[3] - rect[1]).min(dib_h - y).max(0);
    if w == 0 || h == 0 {
        return E_INVALIDARG;
    }
    if target.width != w || target.height != h {
        target.surface = vec![0u8; (w * h * 4) as usize];
        target.width = w;
        target.height = h;
    }
    target.dc = dc as usize;
    target.sub_x = x;
    target.sub_y = y;
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_guids_match_the_spec() {
        // Field-wise against the mingw-w64 headers: a from_fields() swap
        // would corrupt both sides of a whole-value compare equally.
        fn fields(guid: &Guid) -> (u32, u16, u16, [u8; 8]) {
            (guid.data1, guid.data2, guid.data3, guid.data4)
        }
        assert_eq!(
            fields(&IID_FACTORY),
            (0x0615_2247, 0x6f50, 0x465a, [0x92, 0x45, 0x11, 0x8b, 0xfd, 0x3b, 0x60, 0x07])
        );
        assert_eq!(
            fields(&IID_RESOURCE),
            (0x2cd9_0691, 0x12e2, 0x11dc, [0x9f, 0xed, 0x00, 0x11, 0x43, 0xa0, 0x55, 0xf9])
        );
        assert_eq!(
            fields(&IID_RENDER_TARGET),
            (0x2cd9_0694, 0x12e2, 0x11dc, [0x9f, 0xed, 0x00, 0x11, 0x43, 0xa0, 0x55, 0xf9])
        );
        assert_eq!(
            fields(&IID_DC_RENDER_TARGET),
            (0x1c51_bc64, 0xde61, 0x46fd, [0x98, 0x99, 0x63, 0xa5, 0xd8, 0xf0, 0x39, 0x50])
        );
        assert_eq!(
            fields(&IID_BRUSH),
            (0x2cd9_06a8, 0x12e2, 0x11dc, [0x9f, 0xed, 0x00, 0x11, 0x43, 0xa0, 0x55, 0xf9])
        );
        assert_eq!(
            fields(&IID_SOLID_COLOR_BRUSH),
            (0x2cd9_06a9, 0x12e2, 0x11dc, [0x9f, 0xed, 0x00, 0x11, 0x43, 0xa0, 0x55, 0xf9])
        );
        assert_eq!(
            fields(&IID_IMAGE),
            (0x6501_9f75, 0x8da2, 0x497c, [0xb3, 0x2c, 0xdf, 0xa3, 0x4e, 0x48, 0xed, 0xe6])
        );
        assert_eq!(
            fields(&IID_BITMAP),
            (0xa229_6057, 0xea42, 0x4099, [0x98, 0x3b, 0x53, 0x9f, 0xb6, 0x50, 0x54, 0x26])
        );
    }

    #[test]
    fn create_bitmap_from_wic_and_draw_bitmap_blends_scales_clips_and_transforms() {
        use crate::stubs::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, dc_pixels,
        };
        use crate::wic::{
            BitmapDecoder, CLSID_WIC_IMAGING_FACTORY, FormatConverter,
            GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA, IID_IWIC_IMAGING_FACTORY, ImagingFactory, WicStream,
        };
        use image::{ImageBuffer, Rgba};
        use std::io::Cursor;

        // 2x2 opaque PNG:
        // (0,0) red   (200, 0, 0, 255)
        // (1,0) green (0, 200, 0, 255)
        // (0,1) blue  (0, 0, 200, 255)
        // (1,1) white (200, 200, 200, 255)
        let img = ImageBuffer::<Rgba<u8>, _>::from_raw(
            2,
            2,
            vec![
                200, 0, 0, 255, 0, 200, 0, 255, // row 0
                0, 0, 200, 255, 200, 200, 200, 255, // row 1
            ],
        )
        .expect("valid rgba");
        let mut png = Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .expect("encode png");
        let png = png.into_inner();

        unsafe {
            // Decode PNG through WIC into a 32bppPBGRA format converter.
            let mut wic_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                crate::com::CoCreateInstance(
                    &CLSID_WIC_IMAGING_FACTORY,
                    std::ptr::null_mut(),
                    1,
                    &IID_IWIC_IMAGING_FACTORY,
                    &mut wic_ptr,
                ),
                S_OK
            );
            let wic = wic_ptr.cast::<ImagingFactory>();
            let wvtbl = &*(*wic).vtbl;

            let mut stream_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!((wvtbl.CreateStream)(wic, &mut stream_ptr), S_OK);
            let stream = stream_ptr.cast::<WicStream>();
            assert_eq!(
                ((*(*stream).vtbl).InitializeFromMemory)(stream, png.as_ptr(), png.len() as u32),
                S_OK
            );

            let mut dec_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (wvtbl.CreateDecoderFromStream)(
                    wic,
                    stream_ptr,
                    std::ptr::null(),
                    0,
                    &mut dec_ptr,
                ),
                S_OK
            );
            let dec = dec_ptr.cast::<BitmapDecoder>();
            let mut frame_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(((*(*dec).vtbl).GetFrame)(dec, 0, &mut frame_ptr), S_OK);

            let mut conv_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!((wvtbl.CreateFormatConverter)(wic, &mut conv_ptr), S_OK);
            let conv = conv_ptr.cast::<FormatConverter>();
            let cvtbl = &*(*conv).vtbl;
            assert_eq!(
                (cvtbl.Initialize)(
                    conv,
                    frame_ptr,
                    &GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA,
                    0,
                    std::ptr::null_mut(),
                    0.0,
                    0,
                ),
                S_OK
            );

            // Create D2D1 factory + DC render target bound to an 8x8 top-down 32bpp DIB.
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            let mut bmi = [0u8; 40];
            bmi[0..4].copy_from_slice(&40u32.to_ne_bytes());
            bmi[4..8].copy_from_slice(&8i32.to_ne_bytes());
            bmi[8..12].copy_from_slice(&(-8i32).to_ne_bytes()); // top-down
            bmi[12..14].copy_from_slice(&1u16.to_ne_bytes());
            bmi[14..16].copy_from_slice(&32u16.to_ne_bytes());
            let mut dib_bits: *mut c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(dc, bmi.as_ptr(), 0, &mut dib_bits, std::ptr::null_mut(), 0);
            assert!(!dib.is_null());
            SelectObject(dc, dib);

            let mut factory_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                D2D1CreateFactory(0, &IID_FACTORY, std::ptr::null(), &mut factory_ptr),
                S_OK
            );
            let factory = factory_ptr.cast::<Factory>();
            let fvtbl = &*(*factory).vtbl;

            let mut rt_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (fvtbl.CreateDCRenderTarget)(factory, std::ptr::null(), &mut rt_ptr),
                S_OK
            );
            let rt = rt_ptr.cast::<DcRenderTarget>();
            let rvtbl = &*(*rt).vtbl;
            let bind_rect = [0i32, 0, 8, 8];
            assert_eq!((rvtbl.BindDC)(rt, dc, &bind_rect), S_OK);

            // CreateBitmapFromWicBitmap + inspect metadata.
            let mut bmp_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (rvtbl.CreateBitmapFromWicBitmap)(rt, conv_ptr, std::ptr::null(), &mut bmp_ptr),
                S_OK
            );
            let bmp = bmp_ptr.cast::<Bitmap>();
            let bvtbl = &*(*bmp).vtbl;
            let mut sz_f = [0.0f32; 2];
            assert_eq!((bvtbl.GetSize)(bmp, &mut sz_f), &mut sz_f as *mut _);
            assert_eq!(sz_f, [2.0, 2.0]);
            let mut sz_u = [0u32; 2];
            assert_eq!((bvtbl.GetPixelSize)(bmp, &mut sz_u), &mut sz_u as *mut _);
            assert_eq!(sz_u, [2, 2]);
            let mut pfmt = [0u32; 2];
            assert_eq!((bvtbl.GetPixelFormat)(bmp, &mut pfmt), &mut pfmt as *mut _);
            assert_eq!(pfmt, [DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_PREMULTIPLIED]);
            let (mut dx, mut dy) = (0.0f32, 0.0f32);
            (bvtbl.GetDpi)(bmp, &mut dx, &mut dy);
            assert_eq!((dx, dy), (96.0, 96.0));

            // Pass 1: Clear to opaque blue (B=200,G=0,R=0,A=255), draw 2x2 bitmap scaled to
            // [0, 0, 4, 4] at opacity 0.5 with nearest-neighbor sampling.
            (rvtbl.BeginDraw)(rt);
            let clear_blue = [0.0f32, 0.0, 200.0 / 255.0, 1.0];
            (rvtbl.Clear)(rt, &clear_blue);
            let dst1 = [0.0f32, 0.0, 4.0, 4.0];
            (rvtbl.DrawBitmap)(
                rt,
                bmp_ptr,
                &dst1,
                0.5,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                std::ptr::null(),
            );

            // Pass 2: Draw ONLY the green source pixel [1,0,2,1] into [4,4,8,8] via a
            // translation transform (4,4) + clip [5,5,7,7] at full opacity.
            let xlate = [1.0f32, 0.0, 0.0, 1.0, 4.0, 4.0];
            (rvtbl.SetTransform)(rt, xlate.as_ptr().cast());
            let mut got_xform = [0.0f32; 6];
            (rvtbl.GetTransform)(rt, got_xform.as_mut_ptr().cast());
            assert_eq!(got_xform, xlate);

            let clip_local = [1.0f32, 1.0, 3.0, 3.0]; // screen [5, 5, 7, 7]
            (rvtbl.PushAxisAlignedClip)(rt, &clip_local, 0);
            let dst2 = [0.0f32, 0.0, 4.0, 4.0]; // screen [4, 4, 8, 8]
            let src_green = [1.0f32, 0.0, 2.0, 1.0];
            (rvtbl.DrawBitmap)(
                rt,
                bmp_ptr,
                &dst2,
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                &src_green,
            );
            (rvtbl.PopAxisAlignedClip)(rt);
            (rvtbl.SetTransform)(rt, IDENTITY_TRANSFORM.as_ptr().cast());

            // Pass 3: CreateBitmap + CopyFromMemory (1x1 straight RGBA) drawn at (7, 0).
            let props = BitmapProperties {
                dxgi_format: DXGI_FORMAT_R8G8B8A8_UNORM,
                alpha_mode: D2D1_ALPHA_MODE_STRAIGHT,
                dpi_x: 96.0,
                dpi_y: 96.0,
            };
            let mut mem_bmp_ptr: *mut c_void = std::ptr::null_mut();
            let size_1x1 = 1u64 | (1u64 << 32);
            assert_eq!(
                (rvtbl.CreateBitmap)(
                    rt,
                    size_1x1,
                    std::ptr::null(),
                    0,
                    &props,
                    &mut mem_bmp_ptr,
                ),
                S_OK
            );
            let mem_bmp = mem_bmp_ptr.cast::<Bitmap>();
            let straight_rgba = [10u8, 20, 30, 255];
            assert_eq!(
                ((*(*mem_bmp).vtbl).CopyFromMemory)(
                    mem_bmp,
                    std::ptr::null(),
                    straight_rgba.as_ptr().cast(),
                    4,
                ),
                S_OK
            );
            let dst3 = [7.0f32, 0.0, 8.0, 1.0];
            (rvtbl.DrawBitmap)(rt, mem_bmp_ptr, &dst3, 1.0, 1, std::ptr::null());

            assert_eq!((rvtbl.EndDraw)(rt, std::ptr::null_mut(), std::ptr::null_mut()), S_OK);

            // Inspect bound DIB pixels.
            let (px, w, h) = dc_pixels(dc as usize).expect("dib pixels");
            assert_eq!((w, h), (8, 8));
            let at = |x: usize, y: usize| -> [u8; 4] {
                let i = (y * 8 + x) * 4;
                [px[i], px[i + 1], px[i + 2], px[i + 3]]
            };

            // Scaled 2x2 -> 4x4 top-left quadrant (red [0,0,200,255] @ 0.5 over blue [200,0,0,255]):
            // src = [0, 0, 100, 128], inv = 127/255 -> B = round(200*127/255)=100, R = 100, A = 255.
            assert_eq!(at(0, 0), [100, 0, 100, 255]);
            assert_eq!(at(1, 1), [100, 0, 100, 255]);
            // Top-right quadrant (green [0,200,0,255] @ 0.5 over blue [200,0,0,255]):
            assert_eq!(at(2, 0), [100, 100, 0, 255]);
            assert_eq!(at(3, 1), [100, 100, 0, 255]);
            // Bottom-right quadrant (white [200,200,200,255] @ 0.5 over blue [200,0,0,255]):
            assert_eq!(at(2, 2), [200, 100, 100, 255]);

            // Clipped + translated green sub-rect: inside [5,5,7,7] is opaque green; (4,4) & (7,7) stay clear blue.
            assert_eq!(at(5, 5), [0, 200, 0, 255]);
            assert_eq!(at(6, 6), [0, 200, 0, 255]);
            assert_eq!(at(4, 4), [200, 0, 0, 255]);
            assert_eq!(at(7, 7), [200, 0, 0, 255]);

            // CreateBitmap + CopyFromMemory RGBA (10,20,30,255) -> BGRA (30,20,10,255) at (7,0).
            assert_eq!(at(7, 0), [30, 20, 10, 255]);

            // Clean release of every COM and GDI object.
            assert_eq!(((*(*mem_bmp).vtbl).Release)(mem_bmp), 0);
            assert_eq!((bvtbl.Release)(bmp), 0);
            assert_eq!((rvtbl.Release)(rt), 0);
            assert_eq!((fvtbl.Release)(factory), 0);
            assert_eq!((cvtbl.Release)(conv), 0);
            let frame_vtbl = &*(*frame_ptr.cast::<crate::wic::BitmapFrameDecode>()).vtbl;
            assert_eq!((frame_vtbl.Release)(frame_ptr.cast()), 0);
            assert_eq!(((*(*dec).vtbl).Release)(dec), 0);
            assert_eq!(((*(*stream).vtbl).Release)(stream), 0);
            assert_eq!((wvtbl.Release)(wic), 0);
            assert_eq!(DeleteObject(dib), 1);
            assert_eq!(DeleteDC(dc), 1);
        }
    }

    #[test]
    fn draw_text_layout_applies_the_target_transform_inside_a_bound_subrect() {
        use crate::dwrite::{
            DWriteCreateFactory, IID_IDWRITE_FACTORY, TextFormat, TextLayout, WriteFactory,
        };
        use crate::stubs::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, dc_pixels,
        };
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            let mut bmi = [0u8; 40];
            bmi[0..4].copy_from_slice(&40u32.to_ne_bytes());
            bmi[4..8].copy_from_slice(&64i32.to_ne_bytes());
            bmi[8..12].copy_from_slice(&(-48i32).to_ne_bytes()); // top-down
            bmi[12..14].copy_from_slice(&1u16.to_ne_bytes());
            bmi[14..16].copy_from_slice(&32u16.to_ne_bytes());
            let mut bits: *mut c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(dc, bmi.as_ptr(), 0, &mut bits, std::ptr::null_mut(), 0);
            assert!(!dib.is_null());
            SelectObject(dc, dib);

            let mut factory_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                D2D1CreateFactory(0, &IID_FACTORY, std::ptr::null(), &mut factory_ptr),
                S_OK
            );
            let factory = factory_ptr.cast::<Factory>();
            let fvtbl = &*(*factory).vtbl;
            let mut rt_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (fvtbl.CreateDCRenderTarget)(factory, std::ptr::null(), &mut rt_ptr),
                S_OK
            );
            let rt = rt_ptr.cast::<DcRenderTarget>();
            let rvtbl = &*(*rt).vtbl;

            let mut dw_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                DWriteCreateFactory(0, &IID_IDWRITE_FACTORY, &mut dw_ptr),
                S_OK
            );
            let dw = dw_ptr.cast::<WriteFactory>();
            let dvtbl = &*(*dw).vtbl;
            let family: Vec<u16> = "Inter".encode_utf16().chain([0]).collect();
            let mut fmt_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (dvtbl.CreateTextFormat)(
                    dw,
                    family.as_ptr(),
                    std::ptr::null(),
                    400,
                    5,
                    5,
                    18.0,
                    std::ptr::null(),
                    &mut fmt_ptr,
                ),
                S_OK
            );
            let units: Vec<u16> = "M".encode_utf16().collect();
            let mut layout_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (dvtbl.CreateTextLayout)(
                    dw,
                    units.as_ptr(),
                    units.len() as u32,
                    fmt_ptr,
                    40.0,
                    24.0,
                    &mut layout_ptr,
                ),
                S_OK
            );
            let mut brush_ptr: *mut c_void = std::ptr::null_mut();
            let white = [1.0f32, 1.0, 1.0, 1.0];
            assert_eq!(
                (rvtbl.CreateSolidColorBrush)(rt, &white, std::ptr::null(), &mut brush_ptr),
                S_OK
            );

            // Dirty subrect [0,16..64,48): the paint translates absolute menu
            // coordinates by its origin before drawing.
            let bind = [0i32, 16, 64, 48];
            assert_eq!((rvtbl.BindDC)(rt, dc, &bind), S_OK);
            (rvtbl.BeginDraw)(rt);
            let clear = [0.0f32; 4];
            (rvtbl.Clear)(rt, &clear);
            let shift = [1.0f32, 0.0, 0.0, 1.0, 0.0, -16.0];
            (rvtbl.SetTransform)(rt, shift.as_ptr().cast());
            let origin = u64::from(8.0f32.to_bits()) | (u64::from(20.0f32.to_bits()) << 32);
            (rvtbl.DrawTextLayout)(rt, origin, layout_ptr, brush_ptr, 0);
            assert_eq!(
                (rvtbl.EndDraw)(rt, std::ptr::null_mut(), std::ptr::null_mut()),
                S_OK
            );

            let (pixels, w, h) = dc_pixels(dc as usize).expect("dib pixels");
            assert_eq!((w, h), (64, 48));
            let alpha_at = |x: usize, y: usize| pixels[(y * 64 + x) * 4 + 3];
            let (mut expected, mut shifted) = (0u32, 0u32);
            for y in 0..48 {
                for x in 0..64 {
                    if alpha_at(x, y) != 0 {
                        if (20..36).contains(&y) {
                            expected += 1;
                        }
                        if y >= 36 {
                            shifted += 1;
                        }
                    }
                }
            }
            assert!(expected > 0, "text drawn in the transformed location");
            assert_eq!(
                shifted, 0,
                "no text shifted below the bound subrect's local origin"
            );

            let brush = brush_ptr.cast::<SolidColorBrush>();
            assert_eq!(((*(*brush).vtbl).Release)(brush), 0);
            let layout = layout_ptr.cast::<TextLayout>();
            assert_eq!(((*(*layout).vtbl).base.Release)(layout_ptr.cast()), 0);
            let format = fmt_ptr.cast::<TextFormat>();
            assert_eq!(((*(*format).vtbl).Release)(format), 0);
            assert_eq!((dvtbl.Release)(dw), 0);
            assert_eq!((rvtbl.Release)(rt), 0);
            assert_eq!((fvtbl.Release)(factory), 0);
            assert_eq!(DeleteObject(dib), 1);
            assert_eq!(DeleteDC(dc), 1);
        }
    }
}
