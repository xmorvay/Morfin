//! ABI v1.3 `texture_layers` table.

use std::sync::atomic::Ordering;

use pengvin_mod::layers::{TextureLayer, TextureLayersApi};

/// The largest side of a layer.
const MAX_SIDE: u32 = 4096;
const MAX_BOXES: u32 = 8192;

/// `ctx` is the mod's pinned `ModContext`.
pub(super) fn api(ctx: usize) -> TextureLayersApi {
    TextureLayersApi { ctx, set: set_ffi, clear: clear_ffi, laid: laid_ffi }
}

unsafe extern "C" fn set_ffi(ctx: usize, layer: *const TextureLayer) -> bool {
    // SAFETY: `ctx` is the pinned `ModContext` this table was built for.
    let Some(c) = (unsafe { super::mod_ctx(ctx) }) else {
        return false;
    };
    // SAFETY: forwarded under the FFI caller's contract.
    let Some((width, height, rgba, boxes)) = (unsafe { read_layer(layer) }) else {
        return false;
    };
    !c.closed.load(Ordering::Acquire) && (c.services.gpu.layer_set)(ctx, width, height, rgba, boxes)
}

unsafe extern "C" fn clear_ffi(ctx: usize, width: u32, height: u32) -> bool {
    // SAFETY: as in `set_ffi`.
    unsafe { super::mod_ctx(ctx) }.is_some_and(|c| (c.services.gpu.layer_clear)(ctx, width, height))
}

unsafe extern "C" fn laid_ffi(ctx: usize, width: u32, height: u32) -> u64 {
    // SAFETY: as in `set_ffi`.
    unsafe { super::mod_ctx(ctx) }.map_or(0, |c| (c.services.gpu.layer_laid)(ctx, width, height))
}

type Read = (u32, u32, Vec<u8>, Vec<[u32; 4]>);

/// The mod's layer, if its sizes hold together; no boxes are one of the whole picture.
///
/// # Safety
/// `layer` is null or names `size` readable bytes, and its pointers as many items as it says.
unsafe fn read_layer(layer: *const TextureLayer) -> Option<Read> {
    if layer.is_null() || !layer.is_aligned() {
        return None;
    }
    // SAFETY: only the size is read before it is known to cover the rest.
    if (unsafe { (&raw const (*layer).size).read() } as usize) < size_of::<TextureLayer>() {
        return None;
    }
    // SAFETY: as above.
    let l = unsafe { layer.read() };
    let sides = 1..=MAX_SIDE;
    if !sides.contains(&l.width)
        || !sides.contains(&l.height)
        || l.rgba.is_null()
        || l.rgba_len != l.width as usize * l.height as usize * 4
        || l.box_count > MAX_BOXES
    {
        return None;
    }
    let boxes = if l.box_count == 0 {
        vec![[0, 0, l.width, l.height]]
    } else {
        if l.boxes.is_null() || !l.boxes.is_aligned() {
            return None;
        }
        // SAFETY: by contract.
        unsafe { std::slice::from_raw_parts(l.boxes, l.box_count as usize) }.to_vec()
    };
    let fits = |&[left, top, right, bottom]: &[u32; 4]| left < right && top < bottom && right <= l.width && bottom <= l.height;
    if !boxes.iter().all(fits) {
        return None;
    }
    // SAFETY: by contract.
    let rgba = unsafe { std::slice::from_raw_parts(l.rgba, l.rgba_len) }.to_vec();
    Some((l.width, l.height, rgba, boxes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layer_whose_sizes_do_not_hold_together_is_refused() {
        let rgba = [7u8; 4 * 2 * 4];
        let boxes = [[1, 0, 4, 1], [0, 0, 5, 2], [2, 1, 2, 2]];
        let good = TextureLayer {
            size: size_of::<TextureLayer>() as u32,
            width: 4,
            height: 2,
            box_count: 1,
            rgba: rgba.as_ptr(),
            rgba_len: rgba.len(),
            boxes: boxes.as_ptr(),
        };
        // SAFETY: every layer here names its own arrays, or is refused before they are read.
        let read = |layer: TextureLayer| unsafe { read_layer(&layer) }.map(|(_, _, _, boxes)| boxes);

        assert_eq!(read(good), Some(vec![[1, 0, 4, 1]]));
        assert_eq!(read(TextureLayer { box_count: 0, boxes: std::ptr::null(), ..good }), Some(vec![[0, 0, 4, 2]]));
        let refused = [
            ("a struct from before the last field", TextureLayer { size: good.size - 8, ..good }),
            ("fewer texels than its size", TextureLayer { rgba_len: rgba.len() - 1, ..good }),
            ("no side", TextureLayer { width: 0, rgba_len: 0, ..good }),
            ("a box past the right edge", TextureLayer { box_count: 2, ..good }),
            ("an empty box", TextureLayer { boxes: &boxes[2], ..good }),
        ];
        for (name, layer) in refused {
            assert_eq!(read(layer), None, "{name}");
        }
    }
}
