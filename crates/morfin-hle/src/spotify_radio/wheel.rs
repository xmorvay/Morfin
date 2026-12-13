// Adapted for Morfin from fxceless/bbc-mods, GPL-3.0-or-later, 2026-12-13.
// https://github.com/fxceless/bbc-mods/blob/bb8d1a4a60ab6babcc72fe759110e43e4cb70560/mods/custom-radio/src/wheel.rs
use super::{
    native_stations::CUSTOM_LABEL_HASH_BASE as FIRST,
    sdk::{self, read},
    text_names,
};
use std::{
    cell::Cell,
    sync::atomic::{AtomicUsize, Ordering},
};
pub const WHEEL_ROOT_HASH: u32 = 0xAAE9_639C;

const RVA_UI_REFRESH_FIELD: usize = 0x044D_1200;
const ENTRY_UI_REFRESH_FIELD: &[u8] = &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89];

// Standalone minimal hooks (verified in `game_scarlett_master.exe` 1.0.2.1):
const RVA_UI_EVENT: usize = 0x056B_6B10;
const ENTRY_UI_EVENT: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x53];
const RVA_UI_REPLY: usize = 0x0230_C540;
const ENTRY_UI_REPLY: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40];

const R_SONG_TITLE: usize = 0x0B8;
const R_ARTIST_NAME: usize = 0x0BC;
const R_AUDIO_ENABLED: usize = 0x0C0;
/// Keeps the station name row while the playback bar is shown (1 on the game's on-demand stations).
const R_PLAYBACK_BAR_VIS: usize = 0x0E2;
const R_SKIP_AVAIL: usize = 0x0E3;
const R_TIME_PLAYED: usize = 0x0E4; // u32 FullMilliseconds (rage::fwuiTimeStringValueConversion)
const R_TIME_REMAINING: usize = 0x0E8; // u32 FullMilliseconds (rage::fwuiTimeStringValueConversion)
const R_PLAYBACK_NORM: usize = 0x0EC; // f32 0.0..=1.0
const R_FOCUSED_TRAY: usize = 0x100;
/// World radio set menu (house / gym radios, on foot): u32 index of the focused station in the set's carousel
/// (stock stations first, custom ones after), and `+0x114` the station count. `R_FOCUSED_TRAY` stays 0 there.
const R_SET_FOCUSED: usize = 0x110;
const R_SET_COUNT: usize = 0x114;
const R_ITEM_COUNTER: usize = 0x118;
const R_QUICK_LEFT: usize = 0x190;
const R_QUICK_RIGHT: usize = 0x1A0;
const ROOT_SIZE: usize = 0x1B0;

static BASE: AtomicUsize = AtomicUsize::new(0);
pub(super) static COUNT: AtomicUsize = AtomicUsize::new(0);
static LABEL: AtomicUsize = AtomicUsize::new(0);
static LAST: std::sync::Mutex<(String, String)> =
    std::sync::Mutex::new((String::new(), String::new()));
fn clean(s: &str) -> String {
    let s = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['~', '<', '>', '\0'], "");
    if s.chars().count() > 44 {
        format!("{}…", s.chars().take(43).collect::<String>())
    } else {
        s
    }
}
pub fn publish(title: &str, artist: &str) {
    let pair = (clean(title), clean(artist));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == pair {
        return;
    }
    let next = if LABEL.load(Ordering::Acquire) == 1 {
        3
    } else {
        1
    };
    if pair.0.is_empty() {
        LABEL.store(0, Ordering::Release);
    } else {
        text_names::set_name(next, &pair.0);
        text_names::set_name(next + 1, &pair.1);
        LABEL.store(next, Ordering::Release);
    }
    if !pair.0.is_empty() {
        tracing::info!(target:"morfin::music","Spotify title and artist received");
    }
    *last = pair;
}
#[unsafe(no_mangle)]
static CR_ORIG_UI_EVENT: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
static CR_ORIG_UI_REPLY: AtomicUsize = AtomicUsize::new(0);
unsafe extern "C" {
    fn cr_ui_event_stub();
    fn cr_ui_reply_stub();
}
std::arch::global_asm!(
    ".p2align 4",
    ".globl cr_ui_event_stub",
    "cr_ui_event_stub:",
    "push rcx", "push rdx", "push r8", "push r9", "push rax", "push r10", "push r11",
    "sub rsp, 0x60",
    "movups [rsp + 0x20], xmm0", "movups [rsp + 0x30], xmm1",
    "movups [rsp + 0x40], xmm2", "movups [rsp + 0x50], xmm3",
    "xor ecx, ecx",
    // rdx = original rdx, r8 = original r8 (still intact!)
    "call {ui_cb}",
    "movups xmm0, [rsp + 0x20]", "movups xmm1, [rsp + 0x30]",
    "movups xmm2, [rsp + 0x40]", "movups xmm3, [rsp + 0x50]",
    "add rsp, 0x60",
    "pop r11", "pop r10", "pop rax", "pop r9", "pop r8", "pop rdx", "pop rcx",
    "jmp qword ptr [rip + CR_ORIG_UI_EVENT]",

    ".p2align 4",
    ".globl cr_ui_reply_stub",
    "cr_ui_reply_stub:",
    "push rcx", "push rdx", "push r8", "push r9", "push rax", "push r10", "push r11",
    "sub rsp, 0x60",
    "movups [rsp + 0x20], xmm0", "movups [rsp + 0x30], xmm1",
    "movups [rsp + 0x40], xmm2", "movups [rsp + 0x50], xmm3",
    "mov ecx, 1",
    "call {ui_cb}",
    "movups xmm0, [rsp + 0x20]", "movups xmm1, [rsp + 0x30]",
    "movups xmm2, [rsp + 0x40]", "movups xmm3, [rsp + 0x50]",
    "add rsp, 0x60",
    "pop r11", "pop r10", "pop rax", "pop r9", "pop r8", "pop rdx", "pop rcx",
    "jmp qword ptr [rip + CR_ORIG_UI_REPLY]",


 ui_cb=sym cr_ui_callback,
);
pub(super) fn install(base: usize) -> bool {
    BASE.store(base, Ordering::Release);
    unsafe {
        if std::slice::from_raw_parts(
            (base + RVA_UI_REFRESH_FIELD) as *const u8,
            ENTRY_UI_REFRESH_FIELD.len(),
        ) != ENTRY_UI_REFRESH_FIELD
        {
            return false;
        }
        let reply = sdk::detour(
            base + RVA_UI_REPLY,
            ENTRY_UI_REPLY,
            &[],
            cr_ui_reply_stub as *const () as usize,
            &CR_ORIG_UI_REPLY,
        )
        .is_ok();
        let event = sdk::detour(
            base + RVA_UI_EVENT,
            ENTRY_UI_EVENT,
            &[],
            cr_ui_event_stub as *const () as usize,
            &CR_ORIG_UI_EVENT,
        )
        .is_ok();
        event || reply
    }
}
fn looks_like_ptr64(v: u64) -> bool {
    (0x0000_0001_0000_0000..=0x0000_7FFF_FFFF_FFFF).contains(&v)
}

fn is_valid_root(r: usize) -> bool {
    // Real `WeaponWheelRoot` is always 16-byte aligned in the title's 64-bit UI heap (`0x2_xxxx_xxx0`).
    if (r & 0xF) != 0 || r < 0x1_0000_0000 || r > 0x7FFF_FFFF_F000 {
        return false;
    }
    let Some(ql) = read::<usize>(r + R_QUICK_LEFT) else {
        return false;
    };
    let Some(qr) = read::<usize>(r + R_QUICK_RIGHT) else {
        return false;
    };
    if ql < 0x1_0000_0000 || qr < 0x1_0000_0000 || ql == qr || (ql & 7) != 0 || (qr & 7) != 0 {
        return false;
    }
    let Some(tl) = read::<u64>(ql) else {
        return false;
    };
    let Some(tr) = read::<u64>(qr) else {
        return false;
    };
    if tl == 0 || tl != tr {
        return false;
    }
    // Critical safety invariant: NONE of the header fields we write (`0x0B8..0x0C8`) may hold
    // a 64-bit heap/code pointer! Note: DO NOT run `looks_like_ptr64` on `0x0E0..0x0F0`, because
    // `R_TIME_PLAYED` (u32 ms at +0x0E4) shifted into the high dword of +0x0E0 naturally produces
    // values like `0x0000_2710_0101_0000` which look like 48-bit addresses when playback > 0ms!
    // Instead we strictly validate the exact bool/u32/f32 fields at +0x0C0 and +0x0E2..+0x0EC.
    if read::<u64>(r + R_SONG_TITLE).is_none_or(looks_like_ptr64)
        || read::<u64>(r + R_AUDIO_ENABLED).is_none_or(looks_like_ptr64)
    {
        return false;
    }
    // Sanity-check known boolean, millisecond timer, and normalized progress fields at their exact offsets.
    let b_en = read::<u8>(r + R_AUDIO_ENABLED).unwrap_or(2);
    let b_bar = read::<u8>(r + R_PLAYBACK_BAR_VIS).unwrap_or(2);
    let b_skip = read::<u8>(r + R_SKIP_AVAIL).unwrap_or(2);
    let t_play = read::<u32>(r + R_TIME_PLAYED).unwrap_or(u32::MAX);
    let t_rem = read::<u32>(r + R_TIME_REMAINING).unwrap_or(u32::MAX);
    let norm = read::<f32>(r + R_PLAYBACK_NORM).unwrap_or(-1.0);
    // Reject absurd values (> 24h in ms = 86_400_000) so misaligned pointer halves can never pass.
    const MAX_MS_24H: u32 = 86_400_000;
    b_en <= 1
        && b_bar <= 1
        && b_skip <= 1
        && t_play <= MAX_MS_24H
        && t_rem <= MAX_MS_24H
        && norm.is_finite()
        && (-0.01..=1.01).contains(&norm)
}

#[derive(Clone, Copy, Default)]
struct State {
    root: usize,
    prev: usize,
    saved: [u32; 2],
    busy: bool,
}
thread_local! {static STATE:Cell<State>=Cell::new(State::default());}
fn ours(h: u32) -> bool {
    (1..=4).contains(&h.wrapping_sub(FIRST))
}
fn focused(count: usize, live: usize, set: usize, tray: usize) -> bool {
    count > 1
        && if (count..=count + 16).contains(&live) && set < live && (set != 0 || tray == 0) {
            set + 1 == live
        } else {
            tray + 1 == count
        }
}
extern "C" fn cr_ui_callback(obj: u32, hash: usize, addr: usize) {
    if !crate::native_actions::radio_open() && !super::active() {
        return;
    }
    if STATE.with(|s| s.get().busy)
        || hash < 65536
        || hash >= 0x8000_0000_0000
        || read::<u32>(hash) != Some(WHEEL_ROOT_HASH)
    {
        return;
    }
    let mut s = STATE.with(Cell::get);
    let mut root = s.root;
    if obj != 0 {
        root = addr;
    } else if root == 0 || !(root..root + ROOT_SIZE).contains(&addr) {
        let prev = s.prev;
        s.prev = addr;
        STATE.with(|c| c.set(s));
        let offsets: &[usize] = if prev.checked_add(4) == Some(addr) {
            &[R_ARTIST_NAME, R_AUDIO_ENABLED, R_ITEM_COUNTER]
        } else if prev.checked_add(1) == Some(addr) {
            &[R_SKIP_AVAIL]
        } else {
            return;
        };
        let Some(candidate) = offsets
            .iter()
            .filter_map(|off| addr.checked_sub(*off))
            .find(|&r| is_valid_root(r))
        else {
            return;
        };
        root = candidate;
    }
    if !is_valid_root(root) {
        return;
    }
    if root != s.root {
        s.root = root;
        s.saved = [0; 2];
    }
    let count = COUNT.load(Ordering::Acquire);
    let focus = focused(
        count,
        read::<u32>(root + R_SET_COUNT).unwrap_or(0) as usize,
        read::<u32>(root + R_SET_FOCUSED).unwrap_or(0) as usize,
        read::<u32>(root + R_FOCUSED_TRAY).unwrap_or(0) as usize,
    );
    let label = LABEL.load(Ordering::Acquire);
    let show = focus && super::active() && label != 0;
    s.busy = true;
    STATE.with(|c| c.set(s));
    let refresh: extern "win64" fn(u32, usize) =
        unsafe { std::mem::transmute(BASE.load(Ordering::Acquire) + RVA_UI_REFRESH_FIELD) };
    for (i, off) in [R_SONG_TITLE, R_ARTIST_NAME].into_iter().enumerate() {
        let at = root + off;
        let Some(cur) = read::<u32>(at) else { continue };
        if !ours(cur) {
            s.saved[i] = cur;
        }
        let next = if show {
            FIRST + (label + i) as u32
        } else {
            s.saved[i]
        };
        if next != cur && (show || ours(cur)) {
            if show && i == 0 {
                static FIRST_DRAW: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if !FIRST_DRAW.swap(true, Ordering::Relaxed) {
                    tracing::info!(target:"morfin::music","Spotify track fields applied to radio");
                }
            }
            // Only the two validated, live radio fields on their owning UI thread.
            unsafe {
                (at as *mut u32).write_unaligned(next);
            }
            if obj == 0 && addr != at {
                refresh(WHEEL_ROOT_HASH, at);
            }
        }
    }
    s.busy = false;
    STATE.with(|c| c.set(s));
}
#[test]
fn follows_focused_tile() {
    assert!(focused(23, 23, 22, 0));
    assert!(focused(23, 0, 0, 22));
    assert!(!focused(23, 23, 21, 0));
    assert!(focused(23, 24, 23, 0));
    assert_eq!(clean("  Çığ  \n  öykü~ "), "Çığ öykü");
}

#[test]
fn metadata_switch_and_restore() {
    let mut root = [0u128; 32];
    let r = root.as_mut_ptr() as usize;
    let a = [5u64; 2];
    let b = [5u64; 2];
    unsafe {
        ((r + R_QUICK_LEFT) as *mut usize).write(a.as_ptr() as usize);
        ((r + R_QUICK_RIGHT) as *mut usize).write(b.as_ptr() as usize);
        ((r + R_SET_COUNT) as *mut u32).write(23);
        ((r + R_SET_FOCUSED) as *mut u32).write(22);
        ((r + R_SONG_TITLE) as *mut u32).write(456);
    }
    COUNT.store(23, Ordering::Release);
    super::ACTIVE.store(true, Ordering::Release);
    publish("İstanbul", "Şarkıcı");
    let hash = &WHEEL_ROOT_HASH as *const u32 as usize;
    cr_ui_callback(1, hash, r);
    assert_eq!(read::<u32>(r + R_SONG_TITLE), Some(FIRST + 1));
    assert_eq!(read::<u32>(r + R_ARTIST_NAME), Some(FIRST + 2));
    publish("Yeni", "Sanatçı");
    cr_ui_callback(1, hash, r);
    assert_eq!(read::<u32>(r + R_SONG_TITLE), Some(FIRST + 3));
    unsafe {
        ((r + R_SET_FOCUSED) as *mut u32).write(21);
    }
    cr_ui_callback(1, hash, r);
    assert_eq!(read::<u32>(r + R_SONG_TITLE), Some(456));
    assert_eq!(read::<u32>(r + R_ARTIST_NAME), Some(0));
    super::ACTIVE.store(false, Ordering::Release);
    publish("", "");
    std::hint::black_box((root, a, b));
}
