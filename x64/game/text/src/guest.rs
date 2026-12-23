//! host-independent x86-64 adapter for a retail text entry.
//! the guest uses the Win64 calling convention on every host, including Linux.
//! adapted from the local Morfin proxy, MIT license in the crate root.

use super::Dictionary;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

pub const CALL_RVA: usize = 0x0375_8453;
pub const LOOKUP_RVA: usize = 0x004f_fe10;
pub const CALL_BYTES: [u8; 5] = [0xe8, 0xb8, 0x79, 0xda, 0xfc];
pub const LOOKUP_BYTES: [u8; 16] = [
    0x56, 0x48, 0x83, 0xec, 0x20, 0x89, 0xc8, 0xf7, 0xd0, 0xa9, 0xff, 0xff, 0x3f, 0x00, 0x0f, 0x84,
];

pub type Lookup = unsafe extern "win64" fn(u32, u32) -> *const c_void;

struct Subtitles {
    lookup: Lookup,
    dictionary: Dictionary,
    // the title may keep the returned address after the map grows.
    proxies: Mutex<HashMap<(u32, usize), Box<ProxyTextEntry>>>,
}

static SUBTITLES: OnceLock<Subtitles> = OnceLock::new();

/// publish immutable text storage before a loader installs the callback.
/// no platform memory operations happen in this crate.
///
/// # Safety
/// the original lookup is the verified retail function. its entries and output
/// buffers have the layout of that build, and the image remains loaded for this run.
pub unsafe fn prepare(dictionary: Dictionary, lookup: Lookup) -> Option<Lookup> {
    SUBTITLES
        .set(Subtitles {
            lookup,
            dictionary,
            proxies: Mutex::default(),
        })
        .ok()?;
    Some(find_subtitle)
}

unsafe extern "win64" fn find_subtitle(bank: u32, hash: u32) -> *const c_void {
    let Some(state) = SUBTITLES.get() else {
        return std::ptr::null();
    };
    // SAFETY: the guest entry point retains the original lookup signature.
    let original = unsafe { (state.lookup)(bank, hash) };
    if original.is_null() {
        return original;
    }
    let Some(text) = state.dictionary.lookup(hash) else {
        return original;
    };
    let mut proxies = state.proxies.lock().unwrap_or_else(|e| e.into_inner());
    let entry = proxies.entry((hash, original as usize)).or_insert_with(|| {
        Box::new(ProxyTextEntry {
            vtable: &PROXY_VTABLE,
            orig: original,
            tr_ptr: text.as_ptr().cast(),
        })
    });
    (&**entry as *const ProxyTextEntry).cast()
}

#[repr(C)]
struct ProxyVtable {
    slot0: unsafe extern "win64" fn(*const ProxyTextEntry, u64) -> u64,
    slot1_get_text: unsafe extern "win64" fn(*const ProxyTextEntry, u8, *mut u8) -> u8,
    slot2: unsafe extern "win64" fn(*const ProxyTextEntry) -> u64,
    slot3: unsafe extern "win64" fn(*const ProxyTextEntry) -> u64,
    slot4: unsafe extern "win64" fn(*const ProxyTextEntry) -> u64,
    slot5: unsafe extern "win64" fn(*const ProxyTextEntry) -> u64,
    slot6: unsafe extern "win64" fn(*const ProxyTextEntry, u64, u64, u64) -> u64,
    slot7: unsafe extern "win64" fn(*const ProxyTextEntry, u64, u64, u64) -> u64,
}

#[repr(C)]
struct ProxyTextEntry {
    vtable: *const ProxyVtable,
    orig: *const c_void,
    tr_ptr: *const u8,
}

// SAFETY: `vtable` points to a static Sync table, `orig` is passed through by the title, and `tr_ptr` points into
// `Subtitles::dictionary` which is immutable for the entire process lifetime inside `OnceLock`.
unsafe impl Send for ProxyTextEntry {}
unsafe impl Sync for ProxyTextEntry {}

static PROXY_VTABLE: ProxyVtable = ProxyVtable {
    slot0: proxy_slot0,
    slot1_get_text: proxy_slot1_get_text,
    slot2: proxy_slot2,
    slot3: proxy_slot3,
    slot4: proxy_slot4,
    slot5: proxy_slot5,
    slot6: proxy_slot6,
    slot7: proxy_slot7,
};

unsafe fn orig_vtable_fn(orig: *const c_void, slot: usize) -> usize {
    // SAFETY: `orig` is a valid C++ object with a vtable pointer at offset 0.
    unsafe {
        let vt = *(orig as *const *const usize);
        *vt.add(slot)
    }
}

unsafe extern "win64" fn proxy_slot0(this: *const ProxyTextEntry, a1: u64) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "win64" fn(*const c_void, u64) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 0));
        f(orig, a1)
    }
}

unsafe extern "win64" fn proxy_slot1_get_text(
    this: *const ProxyTextEntry,
    variant: u8,
    out_buf: *mut u8,
) -> u8 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() || out_buf.is_null() {
            return 0;
        }
        let f: unsafe extern "win64" fn(*const c_void, u8, *mut u8) -> u8 =
            std::mem::transmute(orig_vtable_fn(orig, 1));
        let ok = f(orig, variant, out_buf);
        if ok != 0 && !(*this).tr_ptr.is_null() {
            // keep the variant and all metadata supplied by the title.
            // only the UTF-8 pointer in the successful output changes.
            out_buf
                .add(0x18)
                .cast::<*const u8>()
                .write_unaligned((*this).tr_ptr);
        }
        ok
    }
}

unsafe extern "win64" fn proxy_slot2(this: *const ProxyTextEntry) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "win64" fn(*const c_void) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 2));
        f(orig)
    }
}

unsafe extern "win64" fn proxy_slot3(this: *const ProxyTextEntry) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "win64" fn(*const c_void) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 3));
        f(orig)
    }
}

unsafe extern "win64" fn proxy_slot4(this: *const ProxyTextEntry) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "win64" fn(*const c_void) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 4));
        f(orig)
    }
}

unsafe extern "win64" fn proxy_slot5(this: *const ProxyTextEntry) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "win64" fn(*const c_void) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 5));
        f(orig)
    }
}

unsafe extern "win64" fn proxy_slot6(
    this: *const ProxyTextEntry,
    a1: u64,
    a2: u64,
    a3: u64,
) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "win64" fn(*const c_void, u64, u64, u64) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 6));
        f(orig, a1, a2, a3)
    }
}

unsafe extern "win64" fn proxy_slot7(
    this: *const ProxyTextEntry,
    a1: u64,
    a2: u64,
    a3: u64,
) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "win64" fn(*const c_void, u64, u64, u64) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 7));
        f(orig, a1, a2, a3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn known_call_names_the_checked_lookup() {
        let displacement = i32::from_le_bytes(CALL_BYTES[1..].try_into().unwrap());
        assert_eq!(CALL_BYTES[0], 0xe8);
        assert_eq!(
            (CALL_RVA + CALL_BYTES.len()).checked_add_signed(displacement as isize),
            Some(LOOKUP_RVA)
        );
    }

    #[repr(C)]
    struct Methods {
        unused: usize,
        text: unsafe extern "win64" fn(*const c_void, u8, *mut u8) -> u8,
        id: unsafe extern "win64" fn(*const c_void) -> u64,
    }

    #[repr(C)]
    struct Mock(&'static Methods, u64);

    static TABLE: Methods = Methods {
        unused: 0,
        text,
        id,
    };
    static FIRST: Mock = Mock(&TABLE, 12);
    static SECOND: Mock = Mock(&TABLE, 34);

    unsafe extern "win64" fn original(bank: u32, _: u32) -> *const c_void {
        match bank {
            0 => std::ptr::null(),
            1 => (&raw const FIRST).cast(),
            _ => (&raw const SECOND).cast(),
        }
    }

    unsafe extern "win64" fn text(_entry: *const c_void, variant: u8, out: *mut u8) -> u8 {
        // SAFETY: the test passes 32 writable bytes to the proxy.
        unsafe { out.write(variant) };
        u8::from(variant != 0)
    }

    unsafe extern "win64" fn id(entry: *const c_void) -> u64 {
        // SAFETY: the mock lookup returns only static Mock objects or null.
        unsafe { (*entry.cast::<Mock>()).1 }
    }

    #[test]
    fn guest_proxy_forwards_untranslated_entries_variants_and_other_methods() {
        let mut dictionary = Dictionary::default();
        dictionary
            .append("00000001\tAyır ~INPUT_AIM~\n", false)
            .unwrap();
        // SAFETY: the mock table contains the two methods exercised below,
        // both static entries live for the process and out holds 32 bytes.
        unsafe {
            let callback = prepare(dictionary, original).unwrap();
            assert!(callback(0, 1).is_null());
            assert_eq!(callback(1, 2), original(1, 2));
            let translated = callback(1, 1).cast::<ProxyTextEntry>();
            assert_ne!(translated.cast(), original(1, 1));
            assert_eq!(translated, callback(1, 1).cast());
            assert_eq!((PROXY_VTABLE.slot2)(translated), 12);
            assert_eq!((PROXY_VTABLE.slot2)(callback(2, 1).cast()), 34);
            let mut out = [0u8; 32];
            let get = PROXY_VTABLE.slot1_get_text;
            assert_eq!(get(translated, 0, out.as_mut_ptr()), 0);
            assert_eq!(out, [0; 32]);
            assert_eq!(get(translated, 7, out.as_mut_ptr()), 1);
            assert_eq!(out[0], 7);
            let text = out
                .as_ptr()
                .add(0x18)
                .cast::<*const std::ffi::c_char>()
                .read_unaligned();
            assert_eq!(CStr::from_ptr(text).to_str().unwrap(), "Ayır ~INPUT_AIM~");
        }
    }
}
