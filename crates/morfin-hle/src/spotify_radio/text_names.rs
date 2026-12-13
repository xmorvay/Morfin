// Adapted for Morfin from fxceless/bbc-mods (GPL-3.0-or-later), modified 2026-12-13.
// https://github.com/fxceless/bbc-mods/blob/bb8d1a4a60ab6babcc72fe759110e43e4cb70560/mods/custom-radio/src/text_names.rs
//! Station names for the game's cached text handles (build 1.0.2.1).
//!
//! The host's dynamic labels hook the plain text lookup `0x14375D280`, but the radio menu's station name row goes
//! through a cached text handle: `0x140C3F3E0` resolves the handle's key with `0x140C3F5D0(key, hash, ref)`, which
//! calls the text store lookup `0x1437580D0` directly and so never sees our labels: the custom stations showed no
//! name. For our station label hashes this hook returns a text entry of our own (the same contract as the game's:
//! virtual `+0x08 (this, 0, buf) -> bool` puts the string pointer at `buf + 0x18`; `+0x10`, `+0x18` give the
//! entry's flags; `+0x20`, `+0x28` "needs a fallback" checks, all 0 here).

use std::ffi::CString;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::native_stations::CUSTOM_LABEL_HASH_BASE;
const LABELS: usize = 5;
use super::sdk;

const RVA_RESOLVE_TEXT: usize = 0x00C3_F5D0;
/// `push r14; push rsi; push rdi; push rbx; sub rsp, 0x28` (then `lea r14, [rip + ..]`).
const ENTRY_RESOLVE_TEXT: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28];

static ORIG_RESOLVE_TEXT: AtomicUsize = AtomicUsize::new(0);
static LOGGED: AtomicU32 = AtomicU32::new(0);
/// A text every build has loaded with the radio menu ("Off"), used only for a valid handle key.
const KEY_DONOR_HASH: u32 = 0x9D0E_24FD;
/// One text entry per custom station label: `vtable` first, then the station name.
#[repr(C)]
struct Entry {
    vtable: AtomicUsize,
    text: AtomicUsize,
}
unsafe impl Sync for Entry {}

static VTABLE_FNS: OnceLock<[usize; 8]> = OnceLock::new();
static ENTRIES: [Entry; LABELS] = [const {
    Entry {
        vtable: AtomicUsize::new(0),
        text: AtomicUsize::new(0),
    }
}; LABELS];
/// Owned station name strings (kept alive: the game keeps the pointers it read).
static NAMES: Mutex<Vec<CString>> = Mutex::new(Vec::new());

unsafe extern "win64" fn v_noop(_this: usize) -> usize {
    0
}

unsafe extern "win64" fn v_get(this: usize, _flags: u32, buf: usize) -> bool {
    let text = unsafe { (*(this as *const Entry)).text.load(Ordering::Acquire) };
    if text == 0 || buf < 0x10000 {
        return false;
    }
    unsafe { ((buf + 0x18) as *mut usize).write(text) };
    true
}

fn vtable() -> usize {
    let tbl = VTABLE_FNS.get_or_init(|| {
        let mut fns = [v_noop as *const () as usize; 8];
        fns[1] = v_get as *const () as usize;
        fns
    });
    (tbl as *const [usize; 8]) as usize
}

/// Sets the name served for custom station `idx` (its label hash is `CUSTOM_LABEL_HASH_BASE + idx`).
pub fn set_name(idx: usize, name: &str) {
    if idx >= LABELS {
        return;
    }
    let Ok(c) = CString::new(name.replace('\0', "")) else {
        return;
    };
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let ptr = if let Some(old) = names.iter().find(|old| **old == c) {
        old.as_ptr() as usize
    } else {
        let ptr = c.as_ptr() as usize;
        names.push(c);
        ptr
    };
    ENTRIES[idx].text.store(ptr, Ordering::Release);
}

unsafe extern "win64" fn hook_resolve_text(key: usize, hash: u32, r: usize) -> usize {
    let idx = hash.wrapping_sub(CUSTOM_LABEL_HASH_BASE) as usize;
    if idx < LABELS && ENTRIES[idx].text.load(Ordering::Acquire) != 0 {
        ENTRIES[idx].vtable.store(vtable(), Ordering::Release);
        let e = &ENTRIES[idx] as *const Entry;
        // The handle's key (`r`: text slot, text store) stays invalid (slot 0) for a text the stores lack, and the
        // name row shows nothing then (stock names keep a valid key). Let the game resolve a text it has
        // ("Off" in the radio menu) only to fill in a valid key; the text served stays ours.
        {
            type Orig = unsafe extern "win64" fn(usize, u32, usize) -> usize;
            let orig: Orig =
                unsafe { std::mem::transmute(ORIG_RESOLVE_TEXT.load(Ordering::Acquire)) };
            let _ = unsafe { orig(key, KEY_DONOR_HASH, r) };
        }
        if LOGGED.fetch_add(1, Ordering::Relaxed) < 3 {
            tracing::info!("custom-radio text: station name {hash:#x} served to the radio menu");
        }
        return e as usize;
    }
    type Orig = unsafe extern "win64" fn(usize, u32, usize) -> usize;
    let orig: Orig = unsafe { std::mem::transmute(ORIG_RESOLVE_TEXT.load(Ordering::Acquire)) };
    unsafe { orig(key, hash, r) }
}

pub fn install(base: usize) -> bool {
    let at = base + RVA_RESOLVE_TEXT;
    let ok = unsafe {
        std::slice::from_raw_parts(at as *const u8, ENTRY_RESOLVE_TEXT.len()) == ENTRY_RESOLVE_TEXT
    } && unsafe {
        sdk::detour(
            at,
            ENTRY_RESOLVE_TEXT,
            &[],
            hook_resolve_text as *const () as usize,
            &ORIG_RESOLVE_TEXT,
        )
    }
    .is_ok();
    tracing::info!("custom-radio text: cached text handle hook placed = {ok}");
    ok
}

// Radio UI also resolves plain labels outside the cached-handle path.
static PLAIN: AtomicUsize = AtomicUsize::new(0);
unsafe extern "win64" fn plain(store: usize, hash: u32, flags: u32) -> usize {
    if let Some(e) = ENTRIES.get(hash.wrapping_sub(CUSTOM_LABEL_HASH_BASE) as usize) {
        let text = e.text.load(Ordering::Acquire);
        if text != 0 {
            return text;
        }
    }
    let orig: unsafe extern "win64" fn(usize, u32, u32) -> usize =
        unsafe { std::mem::transmute(PLAIN.load(Ordering::Acquire)) };
    unsafe { orig(store, hash, flags) }
}
pub(super) fn install_plain(base: usize) -> bool {
    unsafe {
        sdk::detour(
            base + 0x375d280,
            &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40],
            &[],
            plain as *const () as usize,
            &PLAIN,
        )
    }
    .is_ok()
}
