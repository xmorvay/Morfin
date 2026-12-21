//! Windows Imaging Component (`windowscodecs.dll`) slice: `IWICImagingFactory` /
//! `IWICImagingFactory2`, `IWICStream`, `IWICBitmapDecoder`, `IWICBitmapFrameDecode`,
//! and `IWICFormatConverter`. Decodes PNG, JPEG, and BMP via `image`.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use crate::com::{Guid, HResult as HRESULT, REGDB_E_CLASSNOTREG, S_OK};
use crate::dwrite::{addref_count, query, release_count};

const S_FALSE: HRESULT = 1;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const STG_E_INVALIDFUNCTION: HRESULT = 0x8003_0001_u32 as i32;
const WINCODEC_ERR_WRONGSTATE: HRESULT = 0x8898_2F04_u32 as i32;
const WINCODEC_ERR_PALETTEUNAVAILABLE: HRESULT = 0x8898_2F45_u32 as i32;
const WINCODEC_ERR_COMPONENTNOTFOUND: HRESULT = 0x8898_2F50_u32 as i32;
const WINCODEC_ERR_BADIMAGE: HRESULT = 0x8898_2F60_u32 as i32;
const WINCODEC_ERR_FRAMEMISSING: HRESULT = 0x8898_2F62_u32 as i32;
const WINCODEC_ERR_UNSUPPORTEDPIXELFORMAT: HRESULT = 0x8898_2F80_u32 as i32;
const WINCODEC_ERR_INSUFFICIENTBUFFER: HRESULT = 0x8898_2F8C_u32 as i32;

const MAX_STREAM_BYTES: usize = 128 * 1024 * 1024;
const MAX_IMAGE_DIM: u32 = 16_384;

pub const IID_IUNKNOWN: Guid = Guid::from_fields(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
pub const CLSID_WIC_IMAGING_FACTORY: Guid =
    Guid::from_fields(0xcaca_f262, 0x9370, 0x4615, [0xa1, 0x3b, 0x9f, 0x55, 0x39, 0xda, 0x4c, 0x0a]);
pub const CLSID_WIC_IMAGING_FACTORY2: Guid =
    Guid::from_fields(0x317d_06e8, 0x5f24, 0x433d, [0xbd, 0xf7, 0x79, 0xce, 0x68, 0xd8, 0xab, 0xc2]);
pub const IID_IWIC_IMAGING_FACTORY: Guid =
    Guid::from_fields(0xec5e_c8a9, 0xc395, 0x4314, [0x9c, 0x77, 0x54, 0xd7, 0xa9, 0x35, 0xff, 0x70]);
pub const IID_IWIC_IMAGING_FACTORY2: Guid =
    Guid::from_fields(0x7b81_6b45, 0x1996, 0x4476, [0xb1, 0x32, 0xde, 0x9e, 0x24, 0x7c, 0x8a, 0xf0]);
pub const IID_ISEQUENTIAL_STREAM: Guid =
    Guid::from_fields(0x0c73_3a30, 0x2a1c, 0x11ce, [0xad, 0xe5, 0x00, 0xaa, 0x00, 0x44, 0x77, 0x3d]);
pub const IID_ISTREAM: Guid =
    Guid::from_fields(0x0000_000c, 0x0000, 0x0000, [0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46]);
pub const IID_IWIC_STREAM: Guid =
    Guid::from_fields(0x135f_f860, 0x22b7, 0x4ddf, [0xb0, 0xf6, 0x21, 0x8f, 0x4f, 0x29, 0x9a, 0x43]);
pub const IID_IWIC_BITMAP_DECODER: Guid =
    Guid::from_fields(0x9edd_e9e7, 0x8dee, 0x47ea, [0x99, 0xdf, 0xe6, 0xfa, 0xf2, 0xed, 0x44, 0xbf]);
pub const IID_IWIC_BITMAP_SOURCE: Guid =
    Guid::from_fields(0x0000_0120, 0xa8f2, 0x4877, [0xba, 0x0a, 0xfd, 0x2b, 0x66, 0x45, 0xfb, 0x94]);
pub const IID_IWIC_BITMAP_FRAME_DECODE: Guid =
    Guid::from_fields(0x3b16_811b, 0x6a43, 0x4ec9, [0xa8, 0x13, 0x3d, 0x93, 0x0c, 0x13, 0xb9, 0x40]);
pub const IID_IWIC_FORMAT_CONVERTER: Guid =
    Guid::from_fields(0x0000_0301, 0xa8f2, 0x4877, [0xba, 0x0a, 0xfd, 0x2b, 0x66, 0x45, 0xfb, 0x94]);

pub const GUID_WIC_PIXEL_FORMAT_24BPP_BGR: Guid =
    Guid::from_fields(0x6fdd_c324, 0x4e03, 0x4bfe, [0xb1, 0x85, 0x3d, 0x77, 0x76, 0x8d, 0xc9, 0x0c]);
pub const GUID_WIC_PIXEL_FORMAT_24BPP_RGB: Guid =
    Guid::from_fields(0x6fdd_c324, 0x4e03, 0x4bfe, [0xb1, 0x85, 0x3d, 0x77, 0x76, 0x8d, 0xc9, 0x0d]);
pub const GUID_WIC_PIXEL_FORMAT_32BPP_BGR: Guid =
    Guid::from_fields(0x6fdd_c324, 0x4e03, 0x4bfe, [0xb1, 0x85, 0x3d, 0x77, 0x76, 0x8d, 0xc9, 0x0e]);
pub const GUID_WIC_PIXEL_FORMAT_32BPP_BGRA: Guid =
    Guid::from_fields(0x6fdd_c324, 0x4e03, 0x4bfe, [0xb1, 0x85, 0x3d, 0x77, 0x76, 0x8d, 0xc9, 0x0f]);
pub const GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA: Guid =
    Guid::from_fields(0x6fdd_c324, 0x4e03, 0x4bfe, [0xb1, 0x85, 0x3d, 0x77, 0x76, 0x8d, 0xc9, 0x10]);
pub const GUID_WIC_PIXEL_FORMAT_32BPP_RGBA: Guid =
    Guid::from_fields(0xf5c7_ad2d, 0x6a8d, 0x43dd, [0xa7, 0xa8, 0xa2, 0x99, 0x35, 0x26, 0x1a, 0xe9]);
pub const GUID_WIC_PIXEL_FORMAT_32BPP_PRGBA: Guid =
    Guid::from_fields(0x3cc4_a650, 0xa527, 0x4d37, [0xa9, 0x16, 0x31, 0x42, 0xc7, 0xeb, 0xed, 0xba]);

pub const GUID_CONTAINER_FORMAT_BMP: Guid =
    Guid::from_fields(0x0af1_d87e, 0xfcfe, 0x4188, [0xbd, 0xeb, 0xa7, 0x90, 0x64, 0x71, 0xcb, 0xe3]);
pub const GUID_CONTAINER_FORMAT_PNG: Guid =
    Guid::from_fields(0x1b7c_faf4, 0x713f, 0x473c, [0xbb, 0xcd, 0x61, 0x37, 0x42, 0x5f, 0xae, 0xaf]);
pub const GUID_CONTAINER_FORMAT_JPEG: Guid =
    Guid::from_fields(0x19e4_a5aa, 0x5662, 0x4fc5, [0xa0, 0xc0, 0x17, 0x58, 0x02, 0x8e, 0x10, 0x57]);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WicRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[repr(C)]
pub struct StatStg {
    pub pwcsName: *mut u16,
    pub type_: u32,
    pub _pad0: u32,
    pub cbSize: u64,
    pub mtime: [u32; 2],
    pub ctime: [u32; 2],
    pub atime: [u32; 2],
    pub grfMode: u32,
    pub grfLocksSupported: u32,
    pub clsid: Guid,
    pub grfStateBits: u32,
    pub reserved: u32,
}

type QueryFn<T> = unsafe extern "win64" fn(*mut T, *const Guid, *mut *mut c_void) -> HRESULT;
type AddRefFn<T> = unsafe extern "win64" fn(*mut T) -> u32;
type ReleaseFn<T> = unsafe extern "win64" fn(*mut T) -> u32;
type StubHr<T> = unsafe extern "win64" fn(*mut T) -> HRESULT;

unsafe extern "win64" fn com_addref<T>(this: *mut T) -> u32 {
    addref_count(this.cast())
}

unsafe extern "win64" fn com_release<T>(this: *mut T) -> u32 {
    let count = release_count(this.cast());
    if count == 0 {
        // SAFETY: `this` was allocated with `Box::into_raw` and refcount hit 0.
        unsafe { drop(Box::from_raw(this)) };
    }
    count
}

unsafe extern "win64" fn stub_notimpl<T>(_this: *mut T) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn stub_out_notimpl<T>(_this: *mut T, out: *mut *mut c_void) -> HRESULT {
    if !out.is_null() {
        unsafe { *out = std::ptr::null_mut() };
    }
    E_NOTIMPL
}

unsafe extern "win64" fn stub_no_palette<T>(_this: *mut T, _palette: *mut c_void) -> HRESULT {
    WINCODEC_ERR_PALETTEUNAVAILABLE
}

unsafe extern "win64" fn stub_no_color_contexts<T>(
    _this: *mut T,
    _count: u32,
    _contexts: *mut *mut c_void,
    actual_count: *mut u32,
) -> HRESULT {
    if actual_count.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *actual_count = 0 };
    S_OK
}

// --- Pixel format helpers --------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixelFormat {
    Bgr24,
    Rgb24,
    Bgr32,
    Bgra32,
    Pbgra32,
    Rgba32,
    Prgba32,
}

const FORMAT_GUIDS: [(PixelFormat, Guid); 7] = [
    (PixelFormat::Bgr24, GUID_WIC_PIXEL_FORMAT_24BPP_BGR),
    (PixelFormat::Rgb24, GUID_WIC_PIXEL_FORMAT_24BPP_RGB),
    (PixelFormat::Bgr32, GUID_WIC_PIXEL_FORMAT_32BPP_BGR),
    (PixelFormat::Bgra32, GUID_WIC_PIXEL_FORMAT_32BPP_BGRA),
    (PixelFormat::Pbgra32, GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA),
    (PixelFormat::Rgba32, GUID_WIC_PIXEL_FORMAT_32BPP_RGBA),
    (PixelFormat::Prgba32, GUID_WIC_PIXEL_FORMAT_32BPP_PRGBA),
];

impl PixelFormat {
    fn from_guid(guid: Guid) -> Option<Self> {
        FORMAT_GUIDS.iter().find(|&&(_, g)| g == guid).map(|&(f, _)| f)
    }

    fn to_guid(self) -> Guid {
        FORMAT_GUIDS.iter().find(|&&(f, _)| f == self).unwrap().1
    }

    fn bpp(self) -> usize {
        match self {
            Self::Bgr24 | Self::Rgb24 => 3,
            _ => 4,
        }
    }
}

#[inline]
fn premul(c: u8, a: u8) -> u8 {
    ((u16::from(c) * u16::from(a) + 127) / 255) as u8
}

#[inline]
fn unpremul(c: u8, a: u8) -> u8 {
    match a {
        0 => 0,
        255 => c,
        _ => ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8,
    }
}

fn convert_pixels(src: &[u8], src_fmt: PixelFormat, dst_fmt: PixelFormat) -> Vec<u8> {
    if src_fmt == dst_fmt {
        return src.to_vec();
    }
    let (sbpp, dbpp) = (src_fmt.bpp(), dst_fmt.bpp());
    let n = src.len() / sbpp;
    let mut out = vec![0u8; n * dbpp];
    for (s, d) in src.chunks_exact(sbpp).zip(out.chunks_exact_mut(dbpp)) {
        if matches!(
            (src_fmt, dst_fmt),
            (PixelFormat::Pbgra32, PixelFormat::Prgba32)
                | (PixelFormat::Prgba32, PixelFormat::Pbgra32)
        ) {
            d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
            continue;
        }
        let (r, g, b, a) = match src_fmt {
            PixelFormat::Bgr24 | PixelFormat::Bgr32 => (s[2], s[1], s[0], 255),
            PixelFormat::Rgb24 => (s[0], s[1], s[2], 255),
            PixelFormat::Bgra32 => (s[2], s[1], s[0], s[3]),
            PixelFormat::Rgba32 => (s[0], s[1], s[2], s[3]),
            PixelFormat::Pbgra32 => (unpremul(s[2], s[3]), unpremul(s[1], s[3]), unpremul(s[0], s[3]), s[3]),
            PixelFormat::Prgba32 => (unpremul(s[0], s[3]), unpremul(s[1], s[3]), unpremul(s[2], s[3]), s[3]),
        };
        match dst_fmt {
            PixelFormat::Bgr24 => d.copy_from_slice(&[b, g, r]),
            PixelFormat::Rgb24 => d.copy_from_slice(&[r, g, b]),
            PixelFormat::Bgr32 => d.copy_from_slice(&[b, g, r, 255]),
            PixelFormat::Bgra32 => d.copy_from_slice(&[b, g, r, a]),
            PixelFormat::Pbgra32 => d.copy_from_slice(&[premul(b, a), premul(g, a), premul(r, a), a]),
            PixelFormat::Rgba32 => d.copy_from_slice(&[r, g, b, a]),
            PixelFormat::Prgba32 => d.copy_from_slice(&[premul(r, a), premul(g, a), premul(b, a), a]),
        }
    }
    out
}

unsafe fn copy_rect_pixels(
    src: &[u8],
    (width, height): (u32, u32),
    bpp: usize,
    prc: *const WicRect,
    cb_stride: u32,
    cb_buffer_size: u32,
    pb_buffer: *mut u8,
) -> HRESULT {
    if pb_buffer.is_null() {
        return E_INVALIDARG;
    }
    let (rx, ry, rw, rh) = if prc.is_null() {
        (0, 0, width, height)
    } else {
        let r = unsafe { *prc };
        if r.x < 0 || r.y < 0 || r.width < 0 || r.height < 0 {
            return E_INVALIDARG;
        }
        let (rx, ry, rw, rh) = (r.x as u32, r.y as u32, r.width as u32, r.height as u32);
        if rx.saturating_add(rw) > width || ry.saturating_add(rh) > height {
            return E_INVALIDARG;
        }
        (rx, ry, rw, rh)
    };
    if rw == 0 || rh == 0 {
        return S_OK;
    }
    let Some(row_bytes) = (rw as usize).checked_mul(bpp) else {
        return E_INVALIDARG;
    };
    let stride = cb_stride as usize;
    if stride < row_bytes {
        return E_INVALIDARG;
    }
    let Some(needed) = (rh as usize - 1).checked_mul(stride).and_then(|v| v.checked_add(row_bytes))
    else {
        return E_INVALIDARG;
    };
    if (cb_buffer_size as usize) < needed {
        return WINCODEC_ERR_INSUFFICIENTBUFFER;
    }
    let src_stride = width as usize * bpp;
    for row in 0..rh as usize {
        let src_off = (ry as usize + row) * src_stride + rx as usize * bpp;
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr().add(src_off), pb_buffer.add(row * stride), row_bytes);
        }
    }
    S_OK
}

// --- File & image decoding helpers -----------------------------------------

fn read_utf16_z(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    unsafe {
        while len < 32_768 && *ptr.add(len) != 0 {
            len += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
    }
}

fn read_host_or_win_file(path_str: &str) -> Result<Vec<u8>, HRESULT> {
    if let Ok(mut file) = crate::fs::open_std_file_read(path_str) {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| crate::fs::hresult_from_win32(crate::fs::io_error_to_win32(&e)))?;
        return Ok(bytes);
    }
    std::fs::read(Path::new(path_str))
        .map_err(|e| crate::fs::hresult_from_win32(crate::fs::io_error_to_win32(&e)))
}

struct DecodedImage {
    container: Guid,
    width: u32,
    height: u32,
    /// Straight BGRA8, top-down, `width * height * 4` bytes.
    bgra: Vec<u8>,
}

fn decode_image_bytes(data: &[u8]) -> Result<DecodedImage, HRESULT> {
    let format = image::guess_format(data).map_err(|_err| WINCODEC_ERR_COMPONENTNOTFOUND)?;
    let container = match format {
        image::ImageFormat::Png => GUID_CONTAINER_FORMAT_PNG,
        image::ImageFormat::Jpeg => GUID_CONTAINER_FORMAT_JPEG,
        image::ImageFormat::Bmp => GUID_CONTAINER_FORMAT_BMP,
        _ => return Err(WINCODEC_ERR_COMPONENTNOTFOUND),
    };
    let (width, height) = image::ImageReader::with_format(std::io::Cursor::new(data), format)
        .into_dimensions()
        .map_err(|_err| WINCODEC_ERR_BADIMAGE)?;
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(WINCODEC_ERR_BADIMAGE);
    }
    let rgba = image::load_from_memory_with_format(data, format)
        .map_err(|_err| WINCODEC_ERR_BADIMAGE)?
        .to_rgba8();
    let (decoded_w, decoded_h) = rgba.dimensions();
    if decoded_w != width || decoded_h != height {
        return Err(WINCODEC_ERR_BADIMAGE);
    }
    Ok(DecodedImage {
        container,
        width,
        height,
        bgra: convert_pixels(rgba.as_raw(), PixelFormat::Rgba32, PixelFormat::Bgra32),
    })
}

// --- External IStream & IWICBitmapSource readers ---------------------------

#[repr(C)]
struct IStreamVtbl {
    QueryInterface: QueryFn<c_void>,
    AddRef: AddRefFn<c_void>,
    Release: ReleaseFn<c_void>,
    Read: unsafe extern "win64" fn(*mut c_void, *mut c_void, u32, *mut u32) -> HRESULT,
    Write: unsafe extern "win64" fn(*mut c_void, *const c_void, u32, *mut u32) -> HRESULT,
    Seek: unsafe extern "win64" fn(*mut c_void, i64, u32, *mut u64) -> HRESULT,
}

unsafe fn read_all_from_istream(stream: *mut c_void) -> Result<Vec<u8>, HRESULT> {
    if stream.is_null() {
        return Err(E_INVALIDARG);
    }
    let vtbl = unsafe { *stream.cast::<*const IStreamVtbl>() };
    if vtbl.is_null() {
        return Err(E_INVALIDARG);
    }
    let mut pos = 0u64;
    let _ = unsafe { ((*vtbl).Seek)(stream, 0, 0, &mut pos) };
    let mut out = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let mut got = 0u32;
        let hr = unsafe { ((*vtbl).Read)(stream, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut got) };
        if hr < 0 {
            return Err(hr);
        }
        let n = (got as usize).min(chunk.len());
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > MAX_STREAM_BYTES {
            return Err(E_FAIL);
        }
        out.extend_from_slice(&chunk[..n]);
        if hr == S_FALSE {
            break;
        }
    }
    Ok(out)
}

#[repr(C)]
pub(crate) struct BitmapSourceVtbl {
    pub QueryInterface: QueryFn<c_void>,
    pub AddRef: AddRefFn<c_void>,
    pub Release: ReleaseFn<c_void>,
    pub GetSize: unsafe extern "win64" fn(*mut c_void, *mut u32, *mut u32) -> HRESULT,
    pub GetPixelFormat: unsafe extern "win64" fn(*mut c_void, *mut Guid) -> HRESULT,
    pub GetResolution: unsafe extern "win64" fn(*mut c_void, *mut f64, *mut f64) -> HRESULT,
    pub CopyPalette: unsafe extern "win64" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub CopyPixels:
        unsafe extern "win64" fn(*mut c_void, *const WicRect, u32, u32, *mut u8) -> HRESULT,
}

struct SourcePixels {
    width: u32,
    height: u32,
    dpi_x: f64,
    dpi_y: f64,
    format: PixelFormat,
    pixels: Vec<u8>,
}

unsafe fn read_source_raw(source: *mut c_void) -> Result<SourcePixels, HRESULT> {
    if source.is_null() {
        return Err(E_INVALIDARG);
    }
    let vtbl = unsafe { *source.cast::<*const BitmapSourceVtbl>() };
    if vtbl.is_null() {
        return Err(E_INVALIDARG);
    }
    let (mut width, mut height) = (0u32, 0u32);
    let hr = unsafe { ((*vtbl).GetSize)(source, &mut width, &mut height) };
    if hr < 0 {
        return Err(hr);
    }
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(E_INVALIDARG);
    }
    let mut fmt_guid = Guid::from_fields(0, 0, 0, [0; 8]);
    let hr = unsafe { ((*vtbl).GetPixelFormat)(source, &mut fmt_guid) };
    if hr < 0 {
        return Err(hr);
    }
    let format = PixelFormat::from_guid(fmt_guid).ok_or(WINCODEC_ERR_UNSUPPORTEDPIXELFORMAT)?;
    let (mut dpi_x, mut dpi_y) = (96.0f64, 96.0f64);
    let _ = unsafe { ((*vtbl).GetResolution)(source, &mut dpi_x, &mut dpi_y) };
    if !dpi_x.is_finite() || dpi_x <= 0.0 {
        dpi_x = 96.0;
    }
    if !dpi_y.is_finite() || dpi_y <= 0.0 {
        dpi_y = 96.0;
    }
    let stride = (width as usize)
        .checked_mul(format.bpp())
        .and_then(|v| u32::try_from(v).ok())
        .ok_or(E_INVALIDARG)?;
    let buf_size = (stride as usize)
        .checked_mul(height as usize)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or(E_INVALIDARG)?;
    let mut pixels = vec![0u8; buf_size as usize];
    let hr = unsafe {
        ((*vtbl).CopyPixels)(source, std::ptr::null(), stride, buf_size, pixels.as_mut_ptr())
    };
    if hr < 0 {
        return Err(hr);
    }
    Ok(SourcePixels { width, height, dpi_x, dpi_y, format, pixels })
}

/// Read any `IWICBitmapSource` COM pointer and return `(width, height, premultiplied_bgra8)`.
///
/// # Safety
/// `source` must be null or a valid COM pointer implementing `IWICBitmapSource`.
pub unsafe fn read_source_pbgra(source: *mut c_void) -> Option<(u32, u32, Vec<u8>)> {
    let raw = unsafe { read_source_raw(source) }.ok()?;
    Some((raw.width, raw.height, convert_pixels(&raw.pixels, raw.format, PixelFormat::Pbgra32)))
}

// --- IWICStream ------------------------------------------------------------

#[repr(C)]
#[allow(dead_code, reason = "COM layout fields are accessed through shared offset helpers")]
pub struct WicStream {
    pub(crate) vtbl: *const WicStreamVtbl,
    refs: AtomicU32,
    data: Vec<u8>,
    pos: usize,
    initialized: bool,
}

#[repr(C)]
pub(crate) struct WicStreamVtbl {
    pub QueryInterface: QueryFn<WicStream>,
    pub AddRef: AddRefFn<WicStream>,
    pub Release: ReleaseFn<WicStream>,
    pub Read: unsafe extern "win64" fn(*mut WicStream, *mut c_void, u32, *mut u32) -> HRESULT,
    pub Write: unsafe extern "win64" fn(*mut WicStream, *const c_void, u32, *mut u32) -> HRESULT,
    pub Seek: unsafe extern "win64" fn(*mut WicStream, i64, u32, *mut u64) -> HRESULT,
    pub SetSize: unsafe extern "win64" fn(*mut WicStream, u64) -> HRESULT,
    pub CopyTo: unsafe extern "win64" fn(*mut WicStream, *mut c_void, u64, *mut u64, *mut u64) -> HRESULT,
    pub Commit: unsafe extern "win64" fn(*mut WicStream, u32) -> HRESULT,
    pub Revert: StubHr<WicStream>,
    pub LockRegion: unsafe extern "win64" fn(*mut WicStream, u64, u64, u32) -> HRESULT,
    pub UnlockRegion: unsafe extern "win64" fn(*mut WicStream, u64, u64, u32) -> HRESULT,
    pub Stat: unsafe extern "win64" fn(*mut WicStream, *mut StatStg, u32) -> HRESULT,
    pub Clone: unsafe extern "win64" fn(*mut WicStream, *mut *mut c_void) -> HRESULT,
    pub InitializeFromIStream: unsafe extern "win64" fn(*mut WicStream, *mut c_void) -> HRESULT,
    pub InitializeFromFilename: unsafe extern "win64" fn(*mut WicStream, *const u16, u32) -> HRESULT,
    pub InitializeFromMemory: unsafe extern "win64" fn(*mut WicStream, *const u8, u32) -> HRESULT,
    pub InitializeFromIStreamRegion:
        unsafe extern "win64" fn(*mut WicStream, *mut c_void, u64, u64) -> HRESULT,
}

static WIC_STREAM_VTBL: WicStreamVtbl = WicStreamVtbl {
    QueryInterface: stream_qi,
    AddRef: com_addref,
    Release: com_release,
    Read: stream_read,
    Write: stream_write,
    Seek: stream_seek,
    SetSize: stream_set_size,
    CopyTo: stream_copy_to,
    Commit: stream_commit,
    Revert: stub_notimpl,
    LockRegion: stream_lock,
    UnlockRegion: stream_lock,
    Stat: stream_stat,
    Clone: stub_out_notimpl,
    InitializeFromIStream: stream_init_from_istream,
    InitializeFromFilename: stream_init_from_filename,
    InitializeFromMemory: stream_init_from_memory,
    InitializeFromIStreamRegion: stream_init_from_istream_region,
};

unsafe extern "win64" fn stream_qi(this: *mut WicStream, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    query(this.cast(), riid, out, &[IID_IWIC_STREAM, IID_ISTREAM, IID_ISEQUENTIAL_STREAM, IID_IUNKNOWN])
}

unsafe extern "win64" fn stream_read(this: *mut WicStream, pv: *mut c_void, cb: u32, pcb_read: *mut u32) -> HRESULT {
    if pv.is_null() {
        return E_POINTER;
    }
    let stream = unsafe { &mut *this };
    let n = (cb as usize).min(stream.data.len().saturating_sub(stream.pos));
    if n > 0 {
        unsafe { std::ptr::copy_nonoverlapping(stream.data.as_ptr().add(stream.pos), pv.cast::<u8>(), n) };
        stream.pos += n;
    }
    if !pcb_read.is_null() {
        unsafe { *pcb_read = n as u32 };
    }
    if n < cb as usize { S_FALSE } else { S_OK }
}

unsafe extern "win64" fn stream_write(_: *mut WicStream, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
    STG_E_INVALIDFUNCTION
}

unsafe extern "win64" fn stream_seek(this: *mut WicStream, dlib_move: i64, dw_origin: u32, plib_new_pos: *mut u64) -> HRESULT {
    let stream = unsafe { &mut *this };
    let base: i64 = match dw_origin {
        0 => 0,
        1 => stream.pos as i64,
        2 => stream.data.len() as i64,
        _ => return E_INVALIDARG,
    };
    let Some(next) = base.checked_add(dlib_move).filter(|&v| v >= 0) else {
        return E_INVALIDARG;
    };
    stream.pos = (next as usize).min(stream.data.len());
    if !plib_new_pos.is_null() {
        unsafe { *plib_new_pos = stream.pos as u64 };
    }
    S_OK
}

unsafe extern "win64" fn stream_set_size(_: *mut WicStream, _: u64) -> HRESULT { E_NOTIMPL }
unsafe extern "win64" fn stream_copy_to(_: *mut WicStream, _: *mut c_void, _: u64, _: *mut u64, _: *mut u64) -> HRESULT { E_NOTIMPL }
unsafe extern "win64" fn stream_commit(_: *mut WicStream, _: u32) -> HRESULT { S_OK }
unsafe extern "win64" fn stream_lock(_: *mut WicStream, _: u64, _: u64, _: u32) -> HRESULT { E_NOTIMPL }

unsafe extern "win64" fn stream_stat(this: *mut WicStream, pstatstg: *mut StatStg, _: u32) -> HRESULT {
    if pstatstg.is_null() {
        return E_POINTER;
    }
    let stream = unsafe { &*this };
    unsafe {
        std::ptr::write_bytes(pstatstg, 0, 1);
        (*pstatstg).type_ = 2; // STGTY_STREAM
        (*pstatstg).cbSize = stream.data.len() as u64;
    }
    S_OK
}

fn stream_set_bytes(stream: &mut WicStream, bytes: Vec<u8>) -> HRESULT {
    stream.data = bytes;
    stream.pos = 0;
    stream.initialized = true;
    S_OK
}

unsafe extern "win64" fn stream_init_from_istream(this: *mut WicStream, p_istream: *mut c_void) -> HRESULT {
    let stream = unsafe { &mut *this };
    if stream.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    match unsafe { read_all_from_istream(p_istream) } {
        Ok(bytes) => stream_set_bytes(stream, bytes),
        Err(hr) => hr,
    }
}

unsafe extern "win64" fn stream_init_from_filename(this: *mut WicStream, filename: *const u16, _: u32) -> HRESULT {
    let stream = unsafe { &mut *this };
    if stream.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    let Some(path) = read_utf16_z(filename) else {
        return E_INVALIDARG;
    };
    match read_host_or_win_file(&path) {
        Ok(bytes) => stream_set_bytes(stream, bytes),
        Err(hr) => hr,
    }
}

unsafe extern "win64" fn stream_init_from_memory(this: *mut WicStream, pb_buffer: *const u8, cb_buffer_size: u32) -> HRESULT {
    let stream = unsafe { &mut *this };
    if stream.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    if pb_buffer.is_null() && cb_buffer_size > 0 {
        return E_INVALIDARG;
    }
    let bytes = if cb_buffer_size == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(pb_buffer, cb_buffer_size as usize) }.to_vec()
    };
    stream_set_bytes(stream, bytes)
}

unsafe extern "win64" fn stream_init_from_istream_region(
    this: *mut WicStream,
    p_istream: *mut c_void,
    ul_offset: u64,
    ul_max_size: u64,
) -> HRESULT {
    let stream = unsafe { &mut *this };
    if stream.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    match unsafe { read_all_from_istream(p_istream) } {
        Ok(bytes) => {
            let start = (ul_offset as usize).min(bytes.len());
            let end = start.saturating_add(ul_max_size as usize).min(bytes.len());
            stream_set_bytes(stream, bytes[start..end].to_vec())
        }
        Err(hr) => hr,
    }
}

// --- IWICBitmapFrameDecode -------------------------------------------------

#[repr(C)]
#[allow(dead_code, reason = "COM layout fields are accessed through shared offset helpers")]
pub struct BitmapFrameDecode {
    pub(crate) vtbl: *const BitmapFrameDecodeVtbl,
    refs: AtomicU32,
    width: u32,
    height: u32,
    bgra: Arc<Vec<u8>>,
}

#[repr(C)]
pub(crate) struct BitmapFrameDecodeVtbl {
    pub QueryInterface: QueryFn<BitmapFrameDecode>,
    pub AddRef: AddRefFn<BitmapFrameDecode>,
    pub Release: ReleaseFn<BitmapFrameDecode>,
    pub GetSize: unsafe extern "win64" fn(*mut BitmapFrameDecode, *mut u32, *mut u32) -> HRESULT,
    pub GetPixelFormat: unsafe extern "win64" fn(*mut BitmapFrameDecode, *mut Guid) -> HRESULT,
    pub GetResolution: unsafe extern "win64" fn(*mut BitmapFrameDecode, *mut f64, *mut f64) -> HRESULT,
    pub CopyPalette: unsafe extern "win64" fn(*mut BitmapFrameDecode, *mut c_void) -> HRESULT,
    pub CopyPixels: unsafe extern "win64" fn(*mut BitmapFrameDecode, *const WicRect, u32, u32, *mut u8) -> HRESULT,
    pub GetMetadataQueryReader: unsafe extern "win64" fn(*mut BitmapFrameDecode, *mut *mut c_void) -> HRESULT,
    pub GetColorContexts: unsafe extern "win64" fn(*mut BitmapFrameDecode, u32, *mut *mut c_void, *mut u32) -> HRESULT,
    pub GetThumbnail: unsafe extern "win64" fn(*mut BitmapFrameDecode, *mut *mut c_void) -> HRESULT,
}

static FRAME_DECODE_VTBL: BitmapFrameDecodeVtbl = BitmapFrameDecodeVtbl {
    QueryInterface: frame_qi,
    AddRef: com_addref,
    Release: com_release,
    GetSize: frame_get_size,
    GetPixelFormat: frame_get_pixel_format,
    GetResolution: frame_get_resolution,
    CopyPalette: stub_no_palette,
    CopyPixels: frame_copy_pixels,
    GetMetadataQueryReader: stub_out_notimpl,
    GetColorContexts: stub_no_color_contexts,
    GetThumbnail: stub_out_notimpl,
};

unsafe extern "win64" fn frame_qi(this: *mut BitmapFrameDecode, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    query(this.cast(), riid, out, &[IID_IWIC_BITMAP_FRAME_DECODE, IID_IWIC_BITMAP_SOURCE, IID_IUNKNOWN])
}

unsafe extern "win64" fn frame_get_size(this: *mut BitmapFrameDecode, w: *mut u32, h: *mut u32) -> HRESULT {
    if w.is_null() || h.is_null() {
        return E_INVALIDARG;
    }
    let f = unsafe { &*this };
    unsafe { (*w, *h) = (f.width, f.height) };
    S_OK
}

unsafe extern "win64" fn frame_get_pixel_format(_: *mut BitmapFrameDecode, fmt: *mut Guid) -> HRESULT {
    if fmt.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *fmt = GUID_WIC_PIXEL_FORMAT_32BPP_BGRA };
    S_OK
}

unsafe extern "win64" fn frame_get_resolution(_: *mut BitmapFrameDecode, x: *mut f64, y: *mut f64) -> HRESULT {
    if x.is_null() || y.is_null() {
        return E_INVALIDARG;
    }
    unsafe { (*x, *y) = (96.0, 96.0) };
    S_OK
}

unsafe extern "win64" fn frame_copy_pixels(
    this: *mut BitmapFrameDecode,
    prc: *const WicRect,
    stride: u32,
    size: u32,
    buf: *mut u8,
) -> HRESULT {
    let f = unsafe { &*this };
    unsafe { copy_rect_pixels(&f.bgra, (f.width, f.height), 4, prc, stride, size, buf) }
}

// --- IWICBitmapDecoder -----------------------------------------------------

#[repr(C)]
#[allow(dead_code, reason = "COM layout fields are accessed through shared offset helpers")]
pub struct BitmapDecoder {
    pub(crate) vtbl: *const BitmapDecoderVtbl,
    refs: AtomicU32,
    container: Guid,
    width: u32,
    height: u32,
    bgra: Arc<Vec<u8>>,
}

#[repr(C)]
pub(crate) struct BitmapDecoderVtbl {
    pub QueryInterface: QueryFn<BitmapDecoder>,
    pub AddRef: AddRefFn<BitmapDecoder>,
    pub Release: ReleaseFn<BitmapDecoder>,
    pub QueryCapability: unsafe extern "win64" fn(*mut BitmapDecoder, *mut c_void, *mut u32) -> HRESULT,
    pub Initialize: unsafe extern "win64" fn(*mut BitmapDecoder, *mut c_void, u32) -> HRESULT,
    pub GetContainerFormat: unsafe extern "win64" fn(*mut BitmapDecoder, *mut Guid) -> HRESULT,
    pub GetDecoderInfo: unsafe extern "win64" fn(*mut BitmapDecoder, *mut *mut c_void) -> HRESULT,
    pub CopyPalette: unsafe extern "win64" fn(*mut BitmapDecoder, *mut c_void) -> HRESULT,
    pub GetMetadataQueryReader: unsafe extern "win64" fn(*mut BitmapDecoder, *mut *mut c_void) -> HRESULT,
    pub GetPreview: unsafe extern "win64" fn(*mut BitmapDecoder, *mut *mut c_void) -> HRESULT,
    pub GetColorContexts: unsafe extern "win64" fn(*mut BitmapDecoder, u32, *mut *mut c_void, *mut u32) -> HRESULT,
    pub GetThumbnail: unsafe extern "win64" fn(*mut BitmapDecoder, *mut *mut c_void) -> HRESULT,
    pub GetFrameCount: unsafe extern "win64" fn(*mut BitmapDecoder, *mut u32) -> HRESULT,
    pub GetFrame: unsafe extern "win64" fn(*mut BitmapDecoder, u32, *mut *mut c_void) -> HRESULT,
}

static DECODER_VTBL: BitmapDecoderVtbl = BitmapDecoderVtbl {
    QueryInterface: decoder_qi,
    AddRef: com_addref,
    Release: com_release,
    QueryCapability: decoder_query_capability,
    Initialize: decoder_initialize,
    GetContainerFormat: decoder_get_container_format,
    GetDecoderInfo: stub_out_notimpl,
    CopyPalette: stub_no_palette,
    GetMetadataQueryReader: stub_out_notimpl,
    GetPreview: stub_out_notimpl,
    GetColorContexts: stub_no_color_contexts,
    GetThumbnail: stub_out_notimpl,
    GetFrameCount: decoder_get_frame_count,
    GetFrame: decoder_get_frame,
};

unsafe extern "win64" fn decoder_qi(this: *mut BitmapDecoder, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    query(this.cast(), riid, out, &[IID_IWIC_BITMAP_DECODER, IID_IUNKNOWN])
}

unsafe extern "win64" fn decoder_query_capability(_: *mut BitmapDecoder, _: *mut c_void, cap: *mut u32) -> HRESULT {
    if cap.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *cap = 0x2 }; // WICBitmapDecoderCapabilityCanDecodeSomeImages
    S_OK
}

unsafe extern "win64" fn decoder_initialize(this: *mut BitmapDecoder, p_istream: *mut c_void, _: u32) -> HRESULT {
    let bytes = match unsafe { read_all_from_istream(p_istream) } {
        Ok(b) => b,
        Err(hr) => return hr,
    };
    let decoded = match decode_image_bytes(&bytes) {
        Ok(d) => d,
        Err(hr) => return hr,
    };
    let decoder = unsafe { &mut *this };
    decoder.container = decoded.container;
    decoder.width = decoded.width;
    decoder.height = decoded.height;
    decoder.bgra = Arc::new(decoded.bgra);
    S_OK
}

unsafe extern "win64" fn decoder_get_container_format(this: *mut BitmapDecoder, out: *mut Guid) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *out = (*this).container };
    S_OK
}

unsafe extern "win64" fn decoder_get_frame_count(this: *mut BitmapDecoder, count: *mut u32) -> HRESULT {
    if count.is_null() {
        return E_INVALIDARG;
    }
    let d = unsafe { &*this };
    unsafe { *count = u32::from(d.width > 0 && d.height > 0) };
    S_OK
}

unsafe extern "win64" fn decoder_get_frame(this: *mut BitmapDecoder, index: u32, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    let d = unsafe { &*this };
    if index != 0 || d.width == 0 || d.height == 0 {
        return WINCODEC_ERR_FRAMEMISSING;
    }
    let frame = Box::new(BitmapFrameDecode {
        vtbl: &FRAME_DECODE_VTBL,
        refs: AtomicU32::new(1),
        width: d.width,
        height: d.height,
        bgra: Arc::clone(&d.bgra),
    });
    unsafe { *out = Box::into_raw(frame).cast::<c_void>() };
    S_OK
}

fn box_decoder(decoded: DecodedImage) -> *mut c_void {
    Box::into_raw(Box::new(BitmapDecoder {
        vtbl: &DECODER_VTBL,
        refs: AtomicU32::new(1),
        container: decoded.container,
        width: decoded.width,
        height: decoded.height,
        bgra: Arc::new(decoded.bgra),
    }))
    .cast::<c_void>()
}

// --- IWICFormatConverter ---------------------------------------------------

#[repr(C)]
#[allow(dead_code, reason = "COM layout fields are accessed through shared offset helpers")]
pub struct FormatConverter {
    pub(crate) vtbl: *const FormatConverterVtbl,
    refs: AtomicU32,
    initialized: bool,
    width: u32,
    height: u32,
    dpi_x: f64,
    dpi_y: f64,
    format: PixelFormat,
    pixels: Vec<u8>,
}

#[repr(C)]
pub(crate) struct FormatConverterVtbl {
    pub QueryInterface: QueryFn<FormatConverter>,
    pub AddRef: AddRefFn<FormatConverter>,
    pub Release: ReleaseFn<FormatConverter>,
    pub GetSize: unsafe extern "win64" fn(*mut FormatConverter, *mut u32, *mut u32) -> HRESULT,
    pub GetPixelFormat: unsafe extern "win64" fn(*mut FormatConverter, *mut Guid) -> HRESULT,
    pub GetResolution: unsafe extern "win64" fn(*mut FormatConverter, *mut f64, *mut f64) -> HRESULT,
    pub CopyPalette: unsafe extern "win64" fn(*mut FormatConverter, *mut c_void) -> HRESULT,
    pub CopyPixels: unsafe extern "win64" fn(*mut FormatConverter, *const WicRect, u32, u32, *mut u8) -> HRESULT,
    pub Initialize: unsafe extern "win64" fn(*mut FormatConverter, *mut c_void, *const Guid, u32, *mut c_void, f64, u32) -> HRESULT,
    pub CanConvert: unsafe extern "win64" fn(*mut FormatConverter, *const Guid, *const Guid, *mut i32) -> HRESULT,
}

static CONVERTER_VTBL: FormatConverterVtbl = FormatConverterVtbl {
    QueryInterface: converter_qi,
    AddRef: com_addref,
    Release: com_release,
    GetSize: converter_get_size,
    GetPixelFormat: converter_get_pixel_format,
    GetResolution: converter_get_resolution,
    CopyPalette: stub_no_palette,
    CopyPixels: converter_copy_pixels,
    Initialize: converter_initialize,
    CanConvert: converter_can_convert,
};

unsafe extern "win64" fn converter_qi(this: *mut FormatConverter, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    query(this.cast(), riid, out, &[IID_IWIC_FORMAT_CONVERTER, IID_IWIC_BITMAP_SOURCE, IID_IUNKNOWN])
}

unsafe extern "win64" fn converter_get_size(this: *mut FormatConverter, w: *mut u32, h: *mut u32) -> HRESULT {
    if w.is_null() || h.is_null() {
        return E_INVALIDARG;
    }
    let c = unsafe { &*this };
    if !c.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    unsafe { (*w, *h) = (c.width, c.height) };
    S_OK
}

unsafe extern "win64" fn converter_get_pixel_format(this: *mut FormatConverter, fmt: *mut Guid) -> HRESULT {
    if fmt.is_null() {
        return E_INVALIDARG;
    }
    let c = unsafe { &*this };
    if !c.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    unsafe { *fmt = c.format.to_guid() };
    S_OK
}

unsafe extern "win64" fn converter_get_resolution(this: *mut FormatConverter, x: *mut f64, y: *mut f64) -> HRESULT {
    if x.is_null() || y.is_null() {
        return E_INVALIDARG;
    }
    let c = unsafe { &*this };
    if !c.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    unsafe { (*x, *y) = (c.dpi_x, c.dpi_y) };
    S_OK
}

unsafe extern "win64" fn converter_copy_pixels(
    this: *mut FormatConverter,
    prc: *const WicRect,
    stride: u32,
    size: u32,
    buf: *mut u8,
) -> HRESULT {
    let c = unsafe { &*this };
    if !c.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    unsafe { copy_rect_pixels(&c.pixels, (c.width, c.height), c.format.bpp(), prc, stride, size, buf) }
}

unsafe extern "win64" fn converter_initialize(
    this: *mut FormatConverter,
    p_source: *mut c_void,
    dst_format: *const Guid,
    _: u32,
    _: *mut c_void,
    _: f64,
    _: u32,
) -> HRESULT {
    if p_source.is_null() || dst_format.is_null() {
        return E_INVALIDARG;
    }
    let c = unsafe { &mut *this };
    if c.initialized {
        return WINCODEC_ERR_WRONGSTATE;
    }
    let Some(dst_fmt) = PixelFormat::from_guid(unsafe { *dst_format }) else {
        return WINCODEC_ERR_UNSUPPORTEDPIXELFORMAT;
    };
    let raw = match unsafe { read_source_raw(p_source) } {
        Ok(r) => r,
        Err(hr) => return hr,
    };
    c.width = raw.width;
    c.height = raw.height;
    c.dpi_x = raw.dpi_x;
    c.dpi_y = raw.dpi_y;
    c.format = dst_fmt;
    c.pixels = convert_pixels(&raw.pixels, raw.format, dst_fmt);
    c.initialized = true;
    S_OK
}

unsafe extern "win64" fn converter_can_convert(
    _: *mut FormatConverter,
    src_format: *const Guid,
    dst_format: *const Guid,
    pf_can_convert: *mut i32,
) -> HRESULT {
    if src_format.is_null() || dst_format.is_null() || pf_can_convert.is_null() {
        return E_INVALIDARG;
    }
    let ok = PixelFormat::from_guid(unsafe { *src_format }).is_some()
        && PixelFormat::from_guid(unsafe { *dst_format }).is_some();
    unsafe { *pf_can_convert = i32::from(ok) };
    S_OK
}

// --- IWICImagingFactory / IWICImagingFactory2 ------------------------------

#[repr(C)]
#[allow(dead_code, reason = "COM layout fields are accessed through shared offset helpers")]
pub struct ImagingFactory {
    pub(crate) vtbl: *const ImagingFactoryVtbl,
    refs: AtomicU32,
}

#[repr(C)]
#[allow(clippy::too_many_arguments)]
pub(crate) struct ImagingFactoryVtbl {
    pub QueryInterface: QueryFn<ImagingFactory>,
    pub AddRef: AddRefFn<ImagingFactory>,
    pub Release: ReleaseFn<ImagingFactory>,
    pub CreateDecoderFromFilename:
        unsafe extern "win64" fn(*mut ImagingFactory, *const u16, *const Guid, u32, u32, *mut *mut c_void) -> HRESULT,
    pub CreateDecoderFromStream:
        unsafe extern "win64" fn(*mut ImagingFactory, *mut c_void, *const Guid, u32, *mut *mut c_void) -> HRESULT,
    pub CreateDecoderFromFileHandle: StubHr<ImagingFactory>,
    pub CreateComponentInfo: StubHr<ImagingFactory>,
    pub CreateDecoder: StubHr<ImagingFactory>,
    pub CreateEncoder: StubHr<ImagingFactory>,
    pub CreatePalette: StubHr<ImagingFactory>,
    pub CreateFormatConverter: unsafe extern "win64" fn(*mut ImagingFactory, *mut *mut c_void) -> HRESULT,
    pub CreateBitmapScaler: StubHr<ImagingFactory>,
    pub CreateBitmapClipper: StubHr<ImagingFactory>,
    pub CreateBitmapFlipRotator: StubHr<ImagingFactory>,
    pub CreateStream: unsafe extern "win64" fn(*mut ImagingFactory, *mut *mut c_void) -> HRESULT,
    pub CreateColorContext: StubHr<ImagingFactory>,
    pub CreateColorTransformer: StubHr<ImagingFactory>,
    pub CreateBitmap: StubHr<ImagingFactory>,
    pub CreateBitmapFromSource: StubHr<ImagingFactory>,
    pub CreateBitmapFromSourceRect: StubHr<ImagingFactory>,
    pub CreateBitmapFromMemory: StubHr<ImagingFactory>,
    pub CreateBitmapFromHBITMAP: StubHr<ImagingFactory>,
    pub CreateBitmapFromHICON: StubHr<ImagingFactory>,
    pub CreateComponentEnumerator: StubHr<ImagingFactory>,
    pub CreateFastMetadataEncoderFromDecoder: StubHr<ImagingFactory>,
    pub CreateFastMetadataEncoderFromFrameDecode: StubHr<ImagingFactory>,
    pub CreateQueryWriter: StubHr<ImagingFactory>,
    pub CreateQueryWriterFromReader: StubHr<ImagingFactory>,
    pub CreateImageEncoder: StubHr<ImagingFactory>,
}

static IMAGING_FACTORY_VTBL: ImagingFactoryVtbl = ImagingFactoryVtbl {
    QueryInterface: factory_qi,
    AddRef: com_addref,
    Release: com_release,
    CreateDecoderFromFilename: factory_create_decoder_from_filename,
    CreateDecoderFromStream: factory_create_decoder_from_stream,
    CreateDecoderFromFileHandle: stub_notimpl,
    CreateComponentInfo: stub_notimpl,
    CreateDecoder: stub_notimpl,
    CreateEncoder: stub_notimpl,
    CreatePalette: stub_notimpl,
    CreateFormatConverter: factory_create_format_converter,
    CreateBitmapScaler: stub_notimpl,
    CreateBitmapClipper: stub_notimpl,
    CreateBitmapFlipRotator: stub_notimpl,
    CreateStream: factory_create_stream,
    CreateColorContext: stub_notimpl,
    CreateColorTransformer: stub_notimpl,
    CreateBitmap: stub_notimpl,
    CreateBitmapFromSource: stub_notimpl,
    CreateBitmapFromSourceRect: stub_notimpl,
    CreateBitmapFromMemory: stub_notimpl,
    CreateBitmapFromHBITMAP: stub_notimpl,
    CreateBitmapFromHICON: stub_notimpl,
    CreateComponentEnumerator: stub_notimpl,
    CreateFastMetadataEncoderFromDecoder: stub_notimpl,
    CreateFastMetadataEncoderFromFrameDecode: stub_notimpl,
    CreateQueryWriter: stub_notimpl,
    CreateQueryWriterFromReader: stub_notimpl,
    CreateImageEncoder: stub_notimpl,
};

unsafe extern "win64" fn factory_qi(this: *mut ImagingFactory, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    query(this.cast(), riid, out, &[IID_IWIC_IMAGING_FACTORY, IID_IWIC_IMAGING_FACTORY2, IID_IUNKNOWN])
}

unsafe extern "win64" fn factory_create_decoder_from_filename(
    _: *mut ImagingFactory,
    wz_filename: *const u16,
    _: *const Guid,
    _: u32,
    _: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    let Some(path) = read_utf16_z(wz_filename) else {
        return E_INVALIDARG;
    };
    let bytes = match read_host_or_win_file(&path) {
        Ok(b) => b,
        Err(hr) => return hr,
    };
    match decode_image_bytes(&bytes) {
        Ok(decoded) => {
            unsafe { *out = box_decoder(decoded) };
            S_OK
        }
        Err(hr) => hr,
    }
}

unsafe extern "win64" fn factory_create_decoder_from_stream(
    _: *mut ImagingFactory,
    p_istream: *mut c_void,
    _: *const Guid,
    _: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    let bytes = match unsafe { read_all_from_istream(p_istream) } {
        Ok(b) => b,
        Err(hr) => return hr,
    };
    match decode_image_bytes(&bytes) {
        Ok(decoded) => {
            unsafe { *out = box_decoder(decoded) };
            S_OK
        }
        Err(hr) => hr,
    }
}

unsafe extern "win64" fn factory_create_stream(_: *mut ImagingFactory, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let stream = Box::new(WicStream {
        vtbl: &WIC_STREAM_VTBL,
        refs: AtomicU32::new(1),
        data: Vec::new(),
        pos: 0,
        initialized: false,
    });
    unsafe { *out = Box::into_raw(stream).cast::<c_void>() };
    S_OK
}

unsafe extern "win64" fn factory_create_format_converter(_: *mut ImagingFactory, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let converter = Box::new(FormatConverter {
        vtbl: &CONVERTER_VTBL,
        refs: AtomicU32::new(1),
        initialized: false,
        width: 0,
        height: 0,
        dpi_x: 96.0,
        dpi_y: 96.0,
        format: PixelFormat::Pbgra32,
        pixels: Vec::new(),
    });
    unsafe { *out = Box::into_raw(converter).cast::<c_void>() };
    S_OK
}

// --- Entry points ----------------------------------------------------------

/// Create an `IWICImagingFactory` / `IWICImagingFactory2` instance for `CoCreateInstance`.
///
/// # Safety
/// `clsid`, `iid`, and `ppv` must be null or valid pointers following `CoCreateInstance`.
pub unsafe fn create_factory_instance(
    clsid: *const Guid,
    iid: *const Guid,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = std::ptr::null_mut() };
    if clsid.is_null() || iid.is_null() {
        return E_POINTER;
    }
    let clsid_val = unsafe { *clsid };
    if clsid_val != CLSID_WIC_IMAGING_FACTORY && clsid_val != CLSID_WIC_IMAGING_FACTORY2 {
        return REGDB_E_CLASSNOTREG;
    }
    let iid_val = unsafe { *iid };
    if iid_val != IID_IWIC_IMAGING_FACTORY && iid_val != IID_IWIC_IMAGING_FACTORY2 && iid_val != IID_IUNKNOWN {
        return E_NOINTERFACE;
    }
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::info!("win32/wic: IWICImagingFactory instantiated");
    });
    let factory = Box::new(ImagingFactory {
        vtbl: &IMAGING_FACTORY_VTBL,
        refs: AtomicU32::new(1),
    });
    unsafe { *ppv = Box::into_raw(factory).cast::<c_void>() };
    S_OK
}

/// # Safety
/// `clsid`, `iid`, and `ppv` must be non-null valid pointers.
pub(crate) unsafe fn try_create_factory_instance(
    clsid: *const Guid,
    iid: *const Guid,
    ppv: *mut *mut c_void,
) -> Option<HRESULT> {
    let clsid_val = unsafe { *clsid };
    (clsid_val == CLSID_WIC_IMAGING_FACTORY || clsid_val == CLSID_WIC_IMAGING_FACTORY2)
        .then(|| unsafe { create_factory_instance(clsid, iid, ppv) })
}

/// # Safety
/// Standard `WICCreateImagingFactory_Proxy` contract.
pub unsafe extern "win64" fn WICCreateImagingFactory_Proxy(_: u32, out: *mut *mut c_void) -> HRESULT {
    unsafe { create_factory_instance(&CLSID_WIC_IMAGING_FACTORY, &IID_IWIC_IMAGING_FACTORY, out) }
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    (dll.eq_ignore_ascii_case("windowscodecs.dll") && name == "WICCreateImagingFactory_Proxy")
        .then_some(WICCreateImagingFactory_Proxy as *const () as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use std::io::Cursor;

    fn encode_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let img = ImageBuffer::<Rgba<u8>, _>::from_raw(w, h, rgba.to_vec()).expect("valid rgba");
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).expect("encode png");
        out.into_inner()
    }

    #[test]
    fn png_memory_stream_decode_and_pbgra_conversion_roundtrip() {
        let png = encode_rgba_png(
            2,
            2,
            &[
                255, 0, 0, 255, 0, 200, 0, 128, // row 0
                40, 80, 255, 64, 123, 45, 67, 0, // row 1
            ],
        );
        unsafe {
            let mut factory_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                crate::com::CoCreateInstance(
                    &CLSID_WIC_IMAGING_FACTORY,
                    std::ptr::null_mut(),
                    1,
                    &IID_IWIC_IMAGING_FACTORY,
                    &mut factory_ptr,
                ),
                S_OK
            );
            let factory = factory_ptr.cast::<ImagingFactory>();
            let fvtbl = &*(*factory).vtbl;

            let mut stream_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!((fvtbl.CreateStream)(factory, &mut stream_ptr), S_OK);
            let stream = stream_ptr.cast::<WicStream>();
            let svtbl = &*(*stream).vtbl;
            assert_eq!((svtbl.InitializeFromMemory)(stream, png.as_ptr(), png.len() as u32), S_OK);

            let mut decoder_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (fvtbl.CreateDecoderFromStream)(factory, stream_ptr, std::ptr::null(), 0, &mut decoder_ptr),
                S_OK
            );
            let decoder = decoder_ptr.cast::<BitmapDecoder>();
            let dvtbl = &*(*decoder).vtbl;
            let mut frame_count = 0u32;
            assert_eq!((dvtbl.GetFrameCount)(decoder, &mut frame_count), S_OK);
            assert_eq!(frame_count, 1);

            let mut frame_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!((dvtbl.GetFrame)(decoder, 0, &mut frame_ptr), S_OK);
            assert_eq!((dvtbl.GetFrame)(decoder, 1, &mut std::ptr::null_mut()), WINCODEC_ERR_FRAMEMISSING);

            let mut conv_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!((fvtbl.CreateFormatConverter)(factory, &mut conv_ptr), S_OK);
            let conv = conv_ptr.cast::<FormatConverter>();
            let cvtbl = &*(*conv).vtbl;

            let mut can = 0i32;
            assert_eq!(
                (cvtbl.CanConvert)(conv, &GUID_WIC_PIXEL_FORMAT_32BPP_BGRA, &GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA, &mut can),
                S_OK
            );
            assert_eq!(can, 1);
            assert_eq!(
                (cvtbl.Initialize)(conv, frame_ptr, &GUID_WIC_PIXEL_FORMAT_32BPP_PBGRA, 0, std::ptr::null_mut(), 0.0, 0),
                S_OK
            );

            let (mut w, mut h) = (0u32, 0u32);
            assert_eq!((cvtbl.GetSize)(conv, &mut w, &mut h), S_OK);
            assert_eq!((w, h), (2, 2));

            let mut out = [0u8; 16];
            assert_eq!((cvtbl.CopyPixels)(conv, std::ptr::null(), 8, 16, out.as_mut_ptr()), S_OK);
            assert_eq!(out, [0, 0, 255, 255, 0, 100, 0, 128, 64, 20, 10, 64, 0, 0, 0, 0]);
            assert_eq!(read_source_pbgra(frame_ptr), Some((2, 2, out.to_vec())));
            assert_eq!(read_source_pbgra(conv_ptr), Some((2, 2, out.to_vec())));

            let sub = WicRect { x: 1, y: 0, width: 1, height: 1 };
            let mut px = [0u8; 4];
            assert_eq!((cvtbl.CopyPixels)(conv, &sub, 4, 4, px.as_mut_ptr()), S_OK);
            assert_eq!(px, [0, 100, 0, 128]);

            assert_eq!((cvtbl.Release)(conv), 0);
            let frame_vtbl = &*(*frame_ptr.cast::<BitmapFrameDecode>()).vtbl;
            assert_eq!((frame_vtbl.Release)(frame_ptr.cast()), 0);
            assert_eq!((dvtbl.Release)(decoder), 0);
            assert_eq!((svtbl.Release)(stream), 0);
            assert_eq!((fvtbl.Release)(factory), 0);
        }
    }

    #[test]
    fn bmp_and_filename_loader_roundtrip() {
        let mut bmp24 = vec![0u8; 54 + 8];
        let bmp24_len = bmp24.len() as u32;
        bmp24[0..2].copy_from_slice(b"BM");
        bmp24[2..6].copy_from_slice(&bmp24_len.to_le_bytes());
        bmp24[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp24[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp24[18..22].copy_from_slice(&1i32.to_le_bytes());
        bmp24[22..26].copy_from_slice(&2i32.to_le_bytes());
        bmp24[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp24[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp24[54..57].copy_from_slice(&[10, 20, 30]);
        bmp24[58..61].copy_from_slice(&[40, 50, 60]);

        let dec = decode_image_bytes(&bmp24).expect("decode bmp");
        assert_eq!((dec.width, dec.height, dec.bgra), (1, 2, vec![40, 50, 60, 255, 10, 20, 30, 255]));

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sample.png");
        std::fs::write(&path, encode_rgba_png(1, 1, &[12, 34, 56, 255])).expect("write png");

        assert_eq!(
            resolve("windowscodecs.dll", "WICCreateImagingFactory_Proxy"),
            Some(WICCreateImagingFactory_Proxy as *const () as usize)
        );
        unsafe {
            let mut factory_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(WICCreateImagingFactory_Proxy(0x236, &mut factory_ptr), S_OK);
            let factory = factory_ptr.cast::<ImagingFactory>();
            let fvtbl = &*(*factory).vtbl;
            let wide: Vec<u16> = path.to_str().unwrap().encode_utf16().chain([0]).collect();
            let mut decoder_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                (fvtbl.CreateDecoderFromFilename)(factory, wide.as_ptr(), std::ptr::null(), 0x8000_0000, 0, &mut decoder_ptr),
                S_OK
            );
            let decoder = decoder_ptr.cast::<BitmapDecoder>();
            let dvtbl = &*(*decoder).vtbl;
            let mut frame_ptr: *mut c_void = std::ptr::null_mut();
            assert_eq!((dvtbl.GetFrame)(decoder, 0, &mut frame_ptr), S_OK);
            assert_eq!(read_source_pbgra(frame_ptr), Some((1, 1, vec![56, 34, 12, 255])));
            let frame_vtbl = &*(*frame_ptr.cast::<BitmapFrameDecode>()).vtbl;
            assert_eq!((frame_vtbl.Release)(frame_ptr.cast()), 0);
            assert_eq!((dvtbl.Release)(decoder), 0);
            assert_eq!((fvtbl.Release)(factory), 0);
        }
    }
}
