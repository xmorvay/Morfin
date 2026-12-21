//! A mod's one-off copy of the title's picture (Villain Wear card captures): the planes the title shows, without the
//! mod overlays laid over them at present, read back as 8-bit RGBA once the frame is done. One request at a time.
//! Supports an optional crop rectangle `[x, y, w, h]` so only the card box is composed and transferred back from GPU.

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};

use crate::d3d12x::backend::VkSemaphore;
use crate::vk::Plane;
use crate::vk::ffi::VkExtent2D;

struct Ready {
    seq: u32,
    width: u32,
    height: u32,
    crop: Option<[u32; 4]>,
    rgba: Vec<u8>,
}

static WANT: AtomicU32 = AtomicU32::new(0);
/// Packed optional crop `[x, y, w, h]` as 4 x u16 (0 = full frame). Written before `WANT` (Release).
static WANT_CROP: AtomicU64 = AtomicU64::new(0);
/// Last presented primary plane extent `(width << 32) | height` (0 = unknown).
static LAST_EXTENT: AtomicU64 = AtomicU64::new(0);
static HAS_READY: AtomicBool = AtomicBool::new(false);
static READY: Mutex<Option<Ready>> = Mutex::new(None);
static NOTIFY: OnceLock<fn()> = OnceLock::new();

fn pack_crop(rect: Option<[u32; 4]>) -> u64 {
    let Some([x, y, w, h]) = rect else { return 0 };
    if w == 0 || h == 0 || x > u16::MAX as u32 || y > u16::MAX as u32 || w > u16::MAX as u32 || h > u16::MAX as u32 {
        return 0;
    }
    u64::from(x as u16)
        | (u64::from(y as u16) << 16)
        | (u64::from(w as u16) << 32)
        | (u64::from(h as u16) << 48)
}

fn unpack_crop(v: u64) -> Option<[u32; 4]> {
    if v == 0 {
        return None;
    }
    let x = (v & 0xFFFF) as u32;
    let y = ((v >> 16) & 0xFFFF) as u32;
    let w = ((v >> 32) & 0xFFFF) as u32;
    let h = ((v >> 48) & 0xFFFF) as u32;
    (w > 0 && h > 0).then_some([x, y, w, h])
}

/// Registers a callback invoked whenever a grab finishes (used to wake the capture worker Condvar immediately).
pub fn set_notify(cb: fn()) {
    let _ = NOTIFY.set(cb);
}

/// Last presented frame's `(width, height)`, if a frame has been presented yet.
pub fn last_extent() -> Option<(u32, u32)> {
    let v = LAST_EXTENT.load(Relaxed);
    let (w, h) = ((v >> 32) as u32, v as u32);
    (w > 0 && h > 0).then_some((w, h))
}

/// Whether a finished grab is waiting in `READY`.
pub fn has_ready() -> bool {
    HAS_READY.load(Acquire)
}

/// Asks for the next shown full frame under `seq` (non-zero); a newer ask replaces an unserved one.
pub fn request(seq: u32) {
    request_cropped(seq, None);
}

/// Asks for the next shown frame under `seq` (non-zero), optionally cropped on the GPU to `rect = [x, y, w, h]`.
pub fn request_cropped(seq: u32, rect: Option<[u32; 4]>) {
    WANT_CROP.store(pack_crop(rect), Relaxed);
    WANT.store(seq, Release);
}

/// The finished copy, once: `(seq, width, height, rgba)`; an empty `rgba` means the frame could not be read.
pub fn take() -> Option<(u32, u32, u32, Vec<u8>)> {
    let r = take_cropped()?;
    Some((r.0, r.1, r.2, r.4))
}

/// The finished copy, once: `(seq, width, height, gpu_crop_rect, rgba)`.
/// When `gpu_crop_rect` is `Some([x, y, w, h])`, `rgba` already holds only that cropped region (`w x h`).
pub fn take_cropped() -> Option<(u32, u32, u32, Option<[u32; 4]>, Vec<u8>)> {
    let r = READY.lock().ok()?.take()?;
    HAS_READY.store(false, Release);
    Some((r.seq, r.width, r.height, r.crop, r.rgba))
}

fn finish(seq: u32, width: u32, height: u32, crop: Option<[u32; 4]>, rgba: Vec<u8>) {
    if let Ok(mut r) = READY.lock() {
        *r = Some(Ready { seq, width, height, crop, rgba });
        HAS_READY.store(true, Release);
    }
    if let Some(&cb) = NOTIFY.get() {
        cb();
    }
}

fn crop_planes<'a>(planes: &[Plane<'a>], fw: u32, fh: u32, rect: [u32; 4]) -> Option<Vec<Plane<'a>>> {
    let [cx, cy, cw, ch] = rect;
    if fw == 0 || fh == 0 || cw == 0 || ch == 0 || cx.checked_add(cw)? > fw || cy.checked_add(ch)? > fh {
        return None;
    }
    if planes.iter().any(|p| p.placement.is_some_and(|pl| pl != [0.0, 0.0, 1.0, 1.0])) {
        return None;
    }
    let u0 = cx as f32 / fw as f32;
    let v0 = cy as f32 / fh as f32;
    let u1 = (cx + cw) as f32 / fw as f32;
    let v1 = (cy + ch) as f32 / fh as f32;
    let mut out = Vec::with_capacity(planes.len());
    for &p in planes {
        let pw = p.image.desc.width as i32;
        let ph = p.image.desc.height as i32;
        let [sx0, sy0, sx1, sy1] = p.source.unwrap_or([0, 0, pw, ph]);
        let sw = (sx1 - sx0) as f32;
        let sh = (sy1 - sy0) as f32;
        let nx0 = (sx0 + (sw * u0).round() as i32).clamp(0, pw);
        let ny0 = (sy0 + (sh * v0).round() as i32).clamp(0, ph);
        let nx1 = (sx0 + (sw * u1).round() as i32).clamp(0, pw);
        let ny1 = (sy0 + (sh * v1).round() as i32).clamp(0, ph);
        if nx1 <= nx0 || ny1 <= ny0 {
            return None;
        }
        out.push(Plane { source: Some([nx0, ny0, nx1, ny1]), placement: None, ..p });
    }
    Some(out)
}

/// Present thread, after the frame is submitted: serves a pending ask from `planes`.
pub(crate) fn serve(planes: &[Plane<'_>], waits: Option<&[(VkSemaphore, u64)]>) {
    if let Some(first) = planes.first() {
        let packed = (u64::from(first.image.desc.width) << 32) | u64::from(first.image.desc.height);
        if LAST_EXTENT.load(Relaxed) != packed {
            LAST_EXTENT.store(packed, Relaxed);
        }
    }
    let seq = WANT.load(Acquire);
    if seq == 0 {
        return;
    }
    let crop = unpack_crop(WANT_CROP.load(Relaxed));
    if WANT.compare_exchange(seq, 0, AcqRel, Relaxed).is_err() {
        return;
    }
    let (Some(waits), Some(first)) = (waits, planes.first()) else {
        finish(seq, 0, 0, None, Vec::new());
        return;
    };
    let (fw, fh) = (first.image.desc.width, first.image.desc.height);
    if let Some(rect) = crop
        && let Some(cropped) = crop_planes(planes, fw, fh, rect)
    {
        let extent = VkExtent2D { width: rect[2], height: rect[3] };
        let done = Box::new(move |w: u32, h: u32, rgba: &[u8]| finish(seq, w, h, Some(rect), rgba.to_vec()));
        if let Err(why) = crate::d3d12x::capture::read_planes(&cropped, extent, waits, done) {
            tracing::warn!(%why, "card_grab: cropped frame not read");
            finish(seq, 0, 0, None, Vec::new());
        }
        return;
    }
    let extent = VkExtent2D { width: fw, height: fh };
    let done = Box::new(move |w: u32, h: u32, rgba: &[u8]| finish(seq, w, h, None, rgba.to_vec()));
    if let Err(why) = crate::d3d12x::capture::read_planes(planes, extent, waits, done) {
        tracing::warn!(%why, "card_grab: frame not read");
        finish(seq, 0, 0, None, Vec::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_and_unpack_crop_roundtrip() {
        assert_eq!(unpack_crop(pack_crop(None)), None);
        assert_eq!(unpack_crop(pack_crop(Some([0, 0, 0, 100]))), None);
        let rect = [796, 115, 968, 1210];
        assert_eq!(unpack_crop(pack_crop(Some(rect))), Some(rect));
    }
}
