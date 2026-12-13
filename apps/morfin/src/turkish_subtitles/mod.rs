mod patch;

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

const CALL_RVA: usize = 0x0375_8453;
const LOOKUP_RVA: usize = 0x004f_fe10;
const CALL_BYTES: [u8; 5] = [0xe8, 0xb8, 0x79, 0xda, 0xfc];
const LOOKUP_BYTES: [u8; 16] = [
    0x56, 0x48, 0x83, 0xec, 0x20, 0x89, 0xc8, 0xf7, 0xd0, 0xa9, 0xff, 0xff, 0x3f, 0x00, 0x0f, 0x84,
];

type Lookup = unsafe extern "system" fn(u32, u32) -> *const c_void;
type Proxies = HashMap<(u32, usize), Box<ProxyTextEntry>>;

struct Subtitles {
    lookup: Lookup,
    arena: Vec<u8>,
    offsets: HashMap<u32, u32>,
    proxies: Mutex<Proxies>,
    first_hit: AtomicBool,
    // Retain every returned pointer, including after live key changes.
    action_text: Mutex<HashMap<(u32, u64, u32), Option<std::ffi::CString>>>,
}

static SUBTITLES: OnceLock<Subtitles> = OnceLock::new();

pub fn install(title_hash: &str, base: usize) {
    let Some(dir) = std::env::var_os("MORFIN_NATIVE_SUBTITLES") else {
        return;
    };
    if title_hash != "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93" {
        tracing::warn!("subtitles: unsupported title build");
        return;
    }
    let dir = Path::new(&dir);
    let cfg = patch::Config::load_or_default(dir);
    if !cfg.enabled {
        return;
    }
    let (arena, offsets, files) = patch::load_all_tsv_arena(dir, cfg.safe_font);
    if files == 0 || offsets.is_empty() {
        tracing::warn!("subtitles: no translations found");
        return;
    }
    let at = base + LOOKUP_RVA;
    if unsafe { std::slice::from_raw_parts(at as *const u8, LOOKUP_BYTES.len()) } != LOOKUP_BYTES {
        tracing::warn!("subtitles: title text lookup did not match");
        return;
    }
    let entries = offsets.len();
    let lookup = unsafe { std::mem::transmute::<usize, Lookup>(at) };
    if SUBTITLES
        .set(Subtitles {
            lookup,
            arena,
            offsets,
            proxies: Mutex::default(),
            first_hit: AtomicBool::new(false),
            action_text: Mutex::default(),
        })
        .is_err()
    {
        return;
    }
    match unsafe {
        morfin_loader::call_site(
            base + CALL_RVA,
            &CALL_BYTES,
            find_subtitle as *const () as usize,
        )
    } {
        Ok(()) => tracing::info!(entries, files, "subtitles: native Turkish dialogue loaded"),
        Err(e) => tracing::warn!(error = ?e, "subtitles: title call site did not match"),
    }
}

unsafe extern "system" fn find_subtitle(bank: u32, hash: u32) -> *const c_void {
    let Some(state) = SUBTITLES.get() else {
        return std::ptr::null();
    };
    let original = unsafe { (state.lookup)(bank, hash) };
    if original.is_null() {
        return original;
    }
    let Some(&offset) = state.offsets.get(&hash) else {
        return original;
    };
    let mut proxies = state.proxies.lock().unwrap_or_else(|e| e.into_inner());
    let entry = proxies.entry((hash, original as usize)).or_insert_with(|| {
        Box::new(ProxyTextEntry {
            vtable: &PROXY_VTABLE,
            orig: original,
            hash,
            has_actions: std::ffi::CStr::from_bytes_until_nul(&state.arena[offset as usize..])
                .ok()
                .and_then(|s| s.to_str().ok())
                .is_some_and(|s| s.contains("~INPUT")),
            tr_ptr: unsafe { state.arena.as_ptr().add(offset as usize) },
        })
    });
    (&**entry as *const ProxyTextEntry).cast()
}

#[repr(C)]
struct ProxyVtable {
    slot0: unsafe extern "system" fn(*const ProxyTextEntry, u64) -> u64,
    slot1_get_text: unsafe extern "system" fn(*const ProxyTextEntry, u8, *mut u8) -> u8,
    slot2: unsafe extern "system" fn(*const ProxyTextEntry) -> u64,
    slot3: unsafe extern "system" fn(*const ProxyTextEntry) -> u64,
    slot4: unsafe extern "system" fn(*const ProxyTextEntry) -> u64,
    slot5: unsafe extern "system" fn(*const ProxyTextEntry) -> u64,
    slot6: unsafe extern "system" fn(*const ProxyTextEntry, u64, u64, u64) -> u64,
    slot7: unsafe extern "system" fn(*const ProxyTextEntry, u64, u64, u64) -> u64,
}

#[repr(C)]
struct ProxyTextEntry {
    vtable: *const ProxyVtable,
    orig: *const c_void,
    tr_ptr: *const u8,
    hash: u32,
    has_actions: bool,
}

// SAFETY: `vtable` points to a static Sync table, `orig` is passed through by the title, and `tr_ptr` points into
// `PatchState::_arena` which is immutable for the entire process lifetime inside `OnceLock`.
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

unsafe extern "system" fn proxy_slot0(this: *const ProxyTextEntry, a1: u64) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "system" fn(*const c_void, u64) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 0));
        f(orig, a1)
    }
}

unsafe extern "system" fn proxy_slot1_get_text(
    this: *const ProxyTextEntry,
    variant: u8,
    out_buf: *mut u8,
) -> u8 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() || out_buf.is_null() {
            return 0;
        }
        let f: unsafe extern "system" fn(*const c_void, u8, *mut u8) -> u8 =
            std::mem::transmute(orig_vtable_fn(orig, 1));
        let ok = f(orig, variant, out_buf);
        if ok != 0 && !(*this).tr_ptr.is_null() {
            if matches!(
                (*this).hash,
                0x4bb546b9
                    | 0xc28a771e
                    | 0xedb24324
                    | 0x44aac91a
                    | 0x4265348b
                    | 0x9d31af5c
                    | 0x9c0e6b34
            ) {
                morfin_hle::modules::gameinput::mnk::note_dance_prompt();
            }
            // Reading an entry, not merely loading the dictionary, is the hint.
            // Action labels only. Do not arm interaction from help articles or statistics.
            if matches!((*this).hash, 0x196709e7 | 0x47b781be | 0x0201f0c2) {
                morfin_hle::modules::gameinput::mnk::note_hand_prompt();
            }
            if matches!(
                (*this).hash,
                0x2be13e0f | 0xcfca2281 | 0xbad3c330 | 0xf4a42b89 | 0x97043d9e | 0x3a76f5e6
            ) {
                morfin_hle::modules::gameinput::mnk::note_drink_prompt();
            }
            // Both `0x0C3F3E0` and `0x375D280` read the null-terminated UTF-8 string at `out_buf + 0x18`.
            let mut text = (*this).tr_ptr;
            if (*this).has_actions
                && morfin_game::prompts::hook::keyboard_legends()
                && let Ok(source) = std::ffi::CStr::from_ptr(text.cast()).to_str()
                && let Some(state) = SUBTITLES.get()
                && let Some(profile) = morfin_hle::modules::gameinput::mnk::keyboard_labels()
            {
                if source.contains("~INPUT_DANCE~") || source.contains("~INPUT_DANCE|UrgentPulse~")
                {
                    morfin_hle::modules::gameinput::mnk::note_dance_prompt();
                } else if morfin_hle::modules::gameinput::mnk::uses_action_trigger(source) {
                    morfin_hle::modules::gameinput::mnk::note_action_prompt();
                }
                let mut labels = state.action_text.lock().unwrap_or_else(|e| e.into_inner());
                let (revision, native) = profile.cache_key();
                // Keep previously returned strings alive across profile reloads.
                let value = labels
                    .entry(((*this).hash, revision, native))
                    .or_insert_with(|| patch::action_legend(source, |token| profile.label(token)));
                if let Some(rendered) = value {
                    text = rendered.as_ptr().cast();
                }
            }
            *(out_buf.add(0x18) as *mut *const u8) = text;
            if let Some(state) = SUBTITLES.get()
                && !state.first_hit.swap(true, Ordering::Relaxed)
            {
                tracing::info!("subtitles: first Turkish dialogue returned to the title");
            }
        }
        ok
    }
}

unsafe extern "system" fn proxy_slot2(this: *const ProxyTextEntry) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "system" fn(*const c_void) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 2));
        f(orig)
    }
}

unsafe extern "system" fn proxy_slot3(this: *const ProxyTextEntry) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "system" fn(*const c_void) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 3));
        f(orig)
    }
}

unsafe extern "system" fn proxy_slot4(this: *const ProxyTextEntry) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "system" fn(*const c_void) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 4));
        f(orig)
    }
}

unsafe extern "system" fn proxy_slot5(this: *const ProxyTextEntry) -> u64 {
    unsafe {
        let orig = (*this).orig;
        if orig.is_null() {
            return 0;
        }
        let f: unsafe extern "system" fn(*const c_void) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 5));
        f(orig)
    }
}

unsafe extern "system" fn proxy_slot6(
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
        let f: unsafe extern "system" fn(*const c_void, u64, u64, u64) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 6));
        f(orig, a1, a2, a3)
    }
}

unsafe extern "system" fn proxy_slot7(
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
        let f: unsafe extern "system" fn(*const c_void, u64, u64, u64) -> u64 =
            std::mem::transmute(orig_vtable_fn(orig, 7));
        f(orig, a1, a2, a3)
    }
}
