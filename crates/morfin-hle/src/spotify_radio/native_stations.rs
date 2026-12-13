// Adapted for Morfin from fxceless/bbc-mods (GPL-3.0-or-later), modified 2026-12-13.
// https://github.com/fxceless/bbc-mods/blob/bb8d1a4a60ab6babcc72fe759110e43e4cb70560/mods/custom-radio/src/native_stations.rs
//! Native in-game `audRadioStation` registration for Custom Radio & Spotify (build 1.0.2.1).
//!
//! Registers every configured Custom Radio & Spotify station natively inside `g_RadioStationManager`
//! (`base + 0x0AB5_CDF8`), assigning real YouTube, Spotify, and Custom Radio wheel icons via `icons.rs`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::icons;
use super::sdk::{self, read};

pub const MAX_NATIVE_STATIONS: usize = 1;
pub const CUSTOM_STATION_HASH_BASE: u32 = 0xBEBE_3000;
pub const CUSTOM_LABEL_HASH_BASE: u32 = 0xBEBE_3100;

const RVA_INIT_STATIONS: usize = 0x01DF_F060;
const ENTRY_INIT_STATIONS: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xE0, 0x00, 0x00, 0x00,
];

const RVA_GET_UI_DATA: usize = 0x04C0_7E20;
const ENTRY_GET_UI_DATA: &[u8] = &[0x48, 0x8B, 0x05, 0xD1, 0x4F, 0xF5, 0x05];

const RVA_STATION_UPDATE: usize = 0x050E_55F0;
const ENTRY_STATION_UPDATE: &[u8] = &[
    0x56, 0x57, 0x48, 0x81, 0xEC, 0x98, 0x00, 0x00, 0x00, 0x48, 0x89, 0xCE,
];

const RVA_GAME_NEW: usize = 0x04F9_7130;
const ENTRY_GAME_NEW: &[u8] = &[0xBA, 0x10, 0x00, 0x00, 0x00, 0xE9, 0x36, 0x50];

const RVA_STATION_CTOR: usize = 0x0198_4410;
const ENTRY_STATION_CTOR: &[u8] = &[
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x38, 0xC5, 0xF8, 0x29,
];

const RVA_STATION_INIT: usize = 0x0242_ECB0;
const ENTRY_STATION_INIT: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81,
];

const RVA_GET_TIME_PLAYED: usize = 0x04C0_8E80;
const RVA_GET_TIME_REMAINING: usize = 0x04C0_8ED0;
const RVA_GET_TRACK_DURATION: usize = 0x04C0_8F70;
const ENTRY_TRACK_TIME_FN: &[u8] = &[
    0x48, 0x83, 0xEC, 0x38, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20, 0x89, 0xCA,
];

const MGR_UI_TABLE_PTR: usize = 0x08;
const MGR_UI_TABLE_COUNT: usize = 0x10;
const MGR_STATIONS_ARRAY: usize = 0x40;
const MGR_STATIONS_CAP: usize = 256;
const MGR_NUM_STATIONS: usize = 0x840;
const MGR_NUM_WHEEL_STATIONS: usize = 0x964;
const MGR_DIRTY_SORT: usize = 0x978;

const STATION_OBJ_SIZE: usize = 0x660;
const STATION_META_OFF: usize = 0x360;
const UI_ENTRY_STRIDE: usize = 0x18;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_INIT_STATIONS: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_UI_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_STATION_UPDATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_TIME_PLAYED: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_TIME_REMAINING: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_TRACK_DURATION: AtomicUsize = AtomicUsize::new(0);

static HAVE_CREATORS: AtomicBool = AtomicBool::new(false);
static REGISTERED_COUNT: AtomicUsize = AtomicUsize::new(0);

struct NativeSlot {
    station_ptr: AtomicUsize,
    station_hash: AtomicU32,
    label_hash: AtomicU32,
    icon_hash: AtomicU64,
    extra_flags: AtomicU32,
}

impl NativeSlot {
    const fn empty() -> Self {
        Self {
            station_ptr: AtomicUsize::new(0),
            station_hash: AtomicU32::new(0),
            label_hash: AtomicU32::new(0),
            icon_hash: AtomicU64::new(0),
            extra_flags: AtomicU32::new(0),
        }
    }
}

static SLOTS: [NativeSlot; MAX_NATIVE_STATIONS] =
    [const { NativeSlot::empty() }; MAX_NATIVE_STATIONS];

#[repr(align(16))]
struct AlignedMeta([u8; 128]);

pub fn registered_count() -> usize {
    REGISTERED_COUNT.load(Ordering::Acquire)
}

#[inline]
pub fn lookup_by_ptr(ptr: usize) -> Option<usize> {
    if ptr == 0 {
        return None;
    }
    let n = REGISTERED_COUNT
        .load(Ordering::Acquire)
        .min(MAX_NATIVE_STATIONS);
    for (i, slot) in SLOTS.iter().enumerate().take(n) {
        if slot.station_ptr.load(Ordering::Relaxed) == ptr {
            return Some(i + 1);
        }
    }
    None
}

/// The game's `audRadioStation*` of native custom station `idx_1based` (1 = first configured station).
pub fn station_ptr(idx_1based: usize) -> Option<usize> {
    let n = REGISTERED_COUNT
        .load(Ordering::Acquire)
        .min(MAX_NATIVE_STATIONS);
    (idx_1based >= 1 && idx_1based <= n)
        .then(|| SLOTS[idx_1based - 1].station_ptr.load(Ordering::Relaxed))
        .filter(|&p| p != 0)
}

#[inline]
pub fn lookup_by_hash(hash: u32) -> Option<usize> {
    let n = REGISTERED_COUNT
        .load(Ordering::Acquire)
        .min(MAX_NATIVE_STATIONS);
    if n == 0 || hash < CUSTOM_STATION_HASH_BASE {
        return None;
    }
    let idx = (hash - CUSTOM_STATION_HASH_BASE) as usize;
    if idx < n && SLOTS[idx].station_hash.load(Ordering::Relaxed) == hash {
        Some(idx)
    } else {
        None
    }
}

#[inline]
fn is_visible_wheel_flags(flags: u32) -> bool {
    (flags & 0x0C) != 4 && (flags & 0x30) != 0x10
}

fn harvest_stock_ui_icons(mgr: usize, stock_hashes: &[u32]) -> Vec<(u64, u32)> {
    let mut out = Vec::new();
    let Some(table) = read::<usize>(mgr + MGR_UI_TABLE_PTR).filter(|&p| p > 0x10000) else {
        return out;
    };
    let count = read::<u16>(mgr + MGR_UI_TABLE_COUNT).unwrap_or(0) as usize;
    if count == 0 || count > 512 {
        return out;
    }

    for i in 0..count {
        let entry = table + i * UI_ENTRY_STRIDE;
        let Some(sh) = read::<u32>(entry) else {
            continue;
        };
        let Some(icon) = read::<u64>(entry + 8) else {
            continue;
        };
        let Some(flags) = read::<u32>(entry + 0x10) else {
            continue;
        };
        if icon != 0 && stock_hashes.contains(&sh) {
            out.push((icon, flags));
        }
    }
    if out.is_empty() {
        for i in 0..count {
            let entry = table + i * UI_ENTRY_STRIDE;
            let Some(icon) = read::<u64>(entry + 8) else {
                continue;
            };
            let Some(flags) = read::<u32>(entry + 0x10) else {
                continue;
            };
            if icon != 0 {
                out.push((icon, flags));
            }
        }
    }
    out
}

unsafe extern "win64" fn hook_init_stations(mgr: usize) {
    type Orig = unsafe extern "win64" fn(usize);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_INIT_STATIONS.load(Ordering::Acquire)) };
    unsafe { orig(mgr) };

    if !HAVE_CREATORS.load(Ordering::Acquire) || mgr < 0x10000 {
        return;
    }
    if let Some(previous) = station_ptr(1) {
        let count = read::<u32>(mgr + MGR_NUM_STATIONS).unwrap_or(0) as usize;
        if (0..count.min(MGR_STATIONS_CAP))
            .any(|i| read::<usize>(mgr + MGR_STATIONS_ARRAY + i * 8) == Some(previous))
        {
            return;
        }
        REGISTERED_COUNT.store(0, Ordering::Release);
    }

    let base = BASE.load(Ordering::Acquire);
    let stock_num = read::<u32>(mgr + MGR_NUM_STATIONS).unwrap_or(0) as usize;
    let stock_wheel = read::<u32>(mgr + MGR_NUM_WHEEL_STATIONS).unwrap_or(0) as usize;

    if stock_num == 0 || stock_num >= MGR_STATIONS_CAP - 1 {
        tracing::warn!(
            "custom-radio: InitStations unexpected stock_num={stock_num}; skipping native registration"
        );
        return;
    }

    let mut template_meta: usize = 0;
    let mut max_wheel_pos: u32 = 0;
    let mut visible_stock_hashes: Vec<u32> = Vec::new();
    for i in 0..stock_num {
        let Some(st_ptr) = read::<usize>(mgr + MGR_STATIONS_ARRAY + i * 8).filter(|&p| p > 0x10000)
        else {
            continue;
        };
        let Some(meta_ptr) = read::<usize>(st_ptr + STATION_META_OFF).filter(|&p| p > 0x10000)
        else {
            continue;
        };
        let Some(flags) = read::<u32>(meta_ptr + 1) else {
            continue;
        };
        if is_visible_wheel_flags(flags) {
            if template_meta == 0 {
                template_meta = meta_ptr;
            }
            if let Some(pos) = read::<u32>(meta_ptr + 0x0C)
                && pos < 100_000
                && pos > max_wheel_pos
            {
                max_wheel_pos = pos;
            }
            if let Some(sh) = read::<u32>(meta_ptr + 0x08) {
                visible_stock_hashes.push(sh);
            }
        }
    }

    if template_meta == 0 {
        tracing::warn!("custom-radio: InitStations found no visible stock station template");
        return;
    }

    let stock_icons = harvest_stock_ui_icons(mgr, &visible_stock_hashes);
    // A stock station icon tile, as the record template of the custom stations' own tile store
    // (`tile_store.rs`): same format and size. Its record itself is never handed out.
    match stock_icons.first() {
        Some(&(icon, _)) => {
            icons::set_template_icon_id(icon);
            tracing::info!(
                "custom-radio icons: stock tile {icon:#x} is the custom stations' tile record template"
            );
        }
        None => tracing::warn!(
            "custom-radio icons: no stock station icon tile; custom stations show none"
        ),
    }
    let use_custom_icons = icons::icons_ready();

    if !use_custom_icons || stock_wheel > stock_num {
        return;
    }
    super::wheel::COUNT.store(stock_wheel + 1, Ordering::Release);
    let stations = ["Spotify"];
    if stations.is_empty() {
        tracing::info!("custom-radio: 0 custom stations configured; native wheel left stock");
        return;
    }

    let max_to_add = stations
        .len()
        .min(MAX_NATIVE_STATIONS)
        .min((MGR_STATIONS_CAP - 4).saturating_sub(stock_num));

    type GameNew = unsafe extern "win64" fn(usize) -> usize;
    type StationCtor = unsafe extern "win64" fn(usize, usize) -> usize;
    type StationInit = unsafe extern "win64" fn(usize);
    let game_new: GameNew = unsafe { std::mem::transmute(base + RVA_GAME_NEW) };
    let station_ctor: StationCtor = unsafe { std::mem::transmute(base + RVA_STATION_CTOR) };
    let station_init: StationInit = unsafe { std::mem::transmute(base + RVA_STATION_INIT) };

    let mut cur_num = stock_num;
    let mut cur_wheel = stock_wheel;
    let mut added: usize = 0;

    for (i, name) in stations.iter().take(max_to_add).enumerate() {
        let mut meta_buf = Box::new(AlignedMeta([0u8; 128]));
        unsafe {
            std::ptr::copy_nonoverlapping(
                template_meta as *const u8,
                meta_buf.0.as_mut_ptr(),
                0x40,
            );
        }
        let mut flags = u32::from_le_bytes(meta_buf.0[1..5].try_into().unwrap());
        flags &= !0x3C;
        meta_buf.0[1..5].copy_from_slice(&flags.to_le_bytes());

        let station_hash = CUSTOM_STATION_HASH_BASE + i as u32;
        let label_hash = CUSTOM_LABEL_HASH_BASE + i as u32;
        let wheel_pos = max_wheel_pos.saturating_add(1 + i as u32);

        meta_buf.0[0x08..0x0C].copy_from_slice(&station_hash.to_le_bytes());
        meta_buf.0[0x0C..0x10].copy_from_slice(&wheel_pos.to_le_bytes());
        meta_buf.0[0x3C..0x40].copy_from_slice(&0u32.to_le_bytes());

        let meta_leaked: &'static mut AlignedMeta = Box::leak(meta_buf);
        let meta_ptr = meta_leaked.0.as_ptr() as usize;

        let st_ptr = unsafe { game_new(STATION_OBJ_SIZE) };
        if st_ptr == 0 {
            tracing::warn!("custom-radio: game_new(0x660) failed at station {i}");
            break;
        }
        unsafe {
            station_ctor(st_ptr, meta_ptr);
            station_init(st_ptr);
        }

        super::text_names::set_name(i, name);

        let extra_flags = stock_icons
            .get(i % stock_icons.len().max(1))
            .map_or(0, |&(_, f)| f);
        // Never a visible stock station's own tile (shared tile = vanishing icon + streaming crash).
        let icon_hash = if use_custom_icons {
            icons::SPOTIFY_ICON_ID
        } else {
            0
        };

        SLOTS[added]
            .station_hash
            .store(station_hash, Ordering::Relaxed);
        SLOTS[added].label_hash.store(label_hash, Ordering::Relaxed);
        SLOTS[added].icon_hash.store(icon_hash, Ordering::Relaxed);
        SLOTS[added]
            .extra_flags
            .store(extra_flags, Ordering::Relaxed);
        SLOTS[added].station_ptr.store(st_ptr, Ordering::Release);

        unsafe {
            ((mgr + MGR_STATIONS_ARRAY + cur_num * 8) as *mut usize).write(st_ptr);
        }
        cur_num += 1;
        cur_wheel += 1;
        added += 1;
        REGISTERED_COUNT.store(added, Ordering::Release);
    }

    if added > 0 {
        unsafe {
            ((mgr + MGR_NUM_STATIONS) as *mut u32).write(cur_num as u32);
            ((mgr + MGR_NUM_WHEEL_STATIONS) as *mut u32).write(cur_wheel as u32);
            ((mgr + MGR_DIRTY_SORT) as *mut u8).write(1);
        }
        tracing::info!(
            "custom-radio: registered {added} native audRadioStation entries (stock={stock_num}/{stock_wheel}, total={cur_num}/{cur_wheel}, custom_icons={use_custom_icons})"
        );
    }
}

unsafe extern "win64" fn hook_station_update(station_ptr: usize) {
    if lookup_by_ptr(station_ptr).is_some() {
        return;
    }
    type Orig = unsafe extern "win64" fn(usize);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_STATION_UPDATE.load(Ordering::Acquire)) };
    unsafe { orig(station_ptr) };
}

unsafe extern "win64" fn hook_get_ui_data(station_hash: u32, out_ptr: *mut u8) {
    if !out_ptr.is_null()
        && let Some(idx) = lookup_by_hash(station_hash)
    {
        let slot = &SLOTS[idx];
        let label_hash = slot.label_hash.load(Ordering::Relaxed);
        let icon_hash = slot.icon_hash.load(Ordering::Relaxed);
        let extra_flags = slot.extra_flags.load(Ordering::Relaxed);
        unsafe {
            (out_ptr as *mut u32).write_unaligned(station_hash);
            (out_ptr.add(4) as *mut u32).write_unaligned(label_hash);
            (out_ptr.add(8) as *mut u64).write_unaligned(icon_hash);
            (out_ptr.add(0x10) as *mut u32).write_unaligned(extra_flags);
        }
        return;
    }
    type Orig = unsafe extern "win64" fn(u32, *mut u8);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_GET_UI_DATA.load(Ordering::Acquire)) };
    unsafe { orig(station_hash, out_ptr) };
}

fn active_custom_timing(station_hash: u32) -> Option<(f32, f32, f32)> {
    lookup_by_hash(station_hash).map(|_| (0., 0., 0.))
}

unsafe extern "win64" fn hook_get_time_played(station_hash: u32) -> f32 {
    if let Some((played, _, _)) = active_custom_timing(station_hash) {
        return played;
    }
    type Orig = unsafe extern "win64" fn(u32) -> f32;
    let orig: Orig = unsafe { std::mem::transmute(ORIG_GET_TIME_PLAYED.load(Ordering::Acquire)) };
    unsafe { orig(station_hash) }
}

unsafe extern "win64" fn hook_get_time_remaining(station_hash: u32) -> f32 {
    if let Some((_, rem, _)) = active_custom_timing(station_hash) {
        return rem;
    }
    type Orig = unsafe extern "win64" fn(u32) -> f32;
    let orig: Orig =
        unsafe { std::mem::transmute(ORIG_GET_TIME_REMAINING.load(Ordering::Acquire)) };
    unsafe { orig(station_hash) }
}

unsafe extern "win64" fn hook_get_track_duration(station_hash: u32) -> f32 {
    if let Some((_, _, dur)) = active_custom_timing(station_hash) {
        return dur;
    }
    type Orig = unsafe extern "win64" fn(u32) -> f32;
    let orig: Orig =
        unsafe { std::mem::transmute(ORIG_GET_TRACK_DURATION.load(Ordering::Acquire)) };
    unsafe { orig(station_hash) }
}

pub fn install(base: usize) -> bool {
    BASE.store(base, Ordering::Release);
    let check = |rva: usize, expected: &[u8]| -> bool {
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected }
    };

    let creators_ok = check(RVA_GAME_NEW, ENTRY_GAME_NEW)
        && check(RVA_STATION_CTOR, ENTRY_STATION_CTOR)
        && check(RVA_STATION_INIT, ENTRY_STATION_INIT);
    HAVE_CREATORS.store(creators_ok, Ordering::Release);
    if !creators_ok {
        tracing::warn!(
            "custom-radio: audRadioStation creator bytes differ; native registration disabled"
        );
        return false;
    }

    let place = |name: &str,
                 rva: usize,
                 entry: &[u8],
                 rip_rel: &[usize],
                 hook: usize,
                 orig: &AtomicUsize|
     -> bool {
        if !check(rva, entry) {
            tracing::warn!(
                "custom-radio: {name} bytes differ at {:#x}; skipped",
                base + rva
            );
            return false;
        }
        match unsafe { sdk::detour(base + rva, entry, rip_rel, hook, orig) } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("custom-radio: {name} detour failed: {e}");
                false
            }
        }
    };

    let ok_upd = place(
        "audRadioStation::Update",
        RVA_STATION_UPDATE,
        ENTRY_STATION_UPDATE,
        &[],
        hook_station_update as *const () as usize,
        &ORIG_STATION_UPDATE,
    );
    let ok_ui = place(
        "GetRadioStationUiData",
        RVA_GET_UI_DATA,
        ENTRY_GET_UI_DATA,
        &[3],
        hook_get_ui_data as *const () as usize,
        &ORIG_GET_UI_DATA,
    );
    if !ok_upd || !ok_ui {
        HAVE_CREATORS.store(false, Ordering::Release);
        return false;
    }

    let ok_init = place(
        "InitStations",
        RVA_INIT_STATIONS,
        ENTRY_INIT_STATIONS,
        &[],
        hook_init_stations as *const () as usize,
        &ORIG_INIT_STATIONS,
    );

    let mut timing_ok = 0usize;
    if place(
        "GetTimePlayed",
        RVA_GET_TIME_PLAYED,
        ENTRY_TRACK_TIME_FN,
        &[],
        hook_get_time_played as *const () as usize,
        &ORIG_GET_TIME_PLAYED,
    ) {
        timing_ok += 1;
    }
    if place(
        "GetTimeRemaining",
        RVA_GET_TIME_REMAINING,
        ENTRY_TRACK_TIME_FN,
        &[],
        hook_get_time_remaining as *const () as usize,
        &ORIG_GET_TIME_REMAINING,
    ) {
        timing_ok += 1;
    }
    if place(
        "GetTrackDuration",
        RVA_GET_TRACK_DURATION,
        ENTRY_TRACK_TIME_FN,
        &[],
        hook_get_track_duration as *const () as usize,
        &ORIG_GET_TRACK_DURATION,
    ) {
        timing_ok += 1;
    }

    tracing::info!(
        "custom-radio: native audRadioStation hooks placed (init={ok_init}, update={ok_upd}, ui={ok_ui}, timing={timing_ok}/3)"
    );
    ok_init
}
