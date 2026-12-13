// Adapted for Morfin from fxceless/bbc-mods (GPL-3.0-or-later), modified 2026-12-13.
// https://github.com/fxceless/bbc-mods/blob/bb8d1a4a60ab6babcc72fe759110e43e4cb70560/mods/custom-radio/src/tile_store.rs
//! The custom stations' own tiled texture store, registered in the title's store table (build 1.0.2.1).
//!
//! The radio carousel / wheel tiles look their icon up with `FindTiledTexture(id) -> record`, add-ref the record
//! (`0x1400E9BE0`), which creates the record's texture slot keyed by the id read back from the record's store
//! (`0x1450E2130`: `store.ids[(record - store.records) / 8]`), and stream its pages from the store's file.
//! Handing out another station's record made two tiles share one slot (keyed by the lender's id): the lender's
//! icon vanished while ours was shown, and the streaming queue crashed later on. So each custom icon id gets a
//! record of its own, in a store of our own:
//!
//! Store (`0x38` bytes, game heap), as built by the store loader `0x143BDD340`:
//!   `+0x00` records `[u64; n]`, `+0x08` file handle, `+0x10` ids `[u64; n]`, `+0x18` page index of each record
//!   (21 bits, 3 per u64), `+0x20` n, `+0x24` file name hash, `+0x28` id-bucket index (only for big stores),
//!   `+0x30` 1, `+0x31` id mask, `+0x32` id match.
//! Record (`u64`): low 12 bits = texture format descriptor (`0x149C3E1C8 + desc * 0x38`), byte 4 = store index,
//! word 6 = texture slot (0 until the first add-ref).
//! Table: `count` at `0x14929CF18`, stores at `0x14929CF20[i]`, their record arrays at `0x1498D4B40[i + 1]`,
//! guarded by the recursive lock `0x1401B2B80` / `0x1401B2B90`. Stores are unloaded as a stack
//! (`0x143BDD9F0` pops down to a mark, destroying each with `0x143BDDC10`), so ours is re-registered after that.
//!
//! The records copy the format, page and file of a stock icon tile (the template): the streamer reads a valid
//! 128x128 tile into our own slot. What the wheel draws for our ids is our Scaleform RawImage (`icons.rs`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::sdk::{self, read};

const RVA_STORE_COUNT: usize = 0x0929_CF18;
const RVA_STORE_TABLE: usize = 0x0929_CF20;
/// Indexed by store index + 1.
const RVA_STORE_RECORDS: usize = 0x098D_4B40;
const RVA_STORE_LOCK: usize = 0x001B_2B80;
const RVA_STORE_UNLOCK: usize = 0x001B_2B90;
const RVA_GAME_ALLOC: usize = 0x04F9_7130;
const RVA_DESTROY_STORE: usize = 0x03BD_DC10;
/// `push rsi; sub rsp, 0x20` then `mov rdx, [rcx + 8]`.
const ENTRY_DESTROY_STORE: &[u8] = &[0x56, 0x48, 0x83, 0xEC, 0x20];
const ENTRY_DESTROY_STORE_NEXT: &[u8] = &[0x48, 0x8B, 0x51, 0x08];
const MAX_STORES: u32 = 0xFF;
const STORE_SIZE: usize = 0x38;
const OUR_NAME_HASH: u32 = 0xBEBE_5D0F;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_DESTROY_STORE: AtomicUsize = AtomicUsize::new(0);
/// Our registered store (0 = not registered).
static STORE: AtomicUsize = AtomicUsize::new(0);
static REG_LOCK: Mutex<()> = Mutex::new(());
static HOOKED: AtomicUsize = AtomicUsize::new(0);

/// Hooks the store destructor (so an unload of our store never closes the template's file). Call once.
pub fn install(base: usize) -> bool {
    BASE.store(base, Ordering::Release);
    let at = base + RVA_DESTROY_STORE;
    let bytes_ok = unsafe {
        std::slice::from_raw_parts(at as *const u8, ENTRY_DESTROY_STORE.len())
            == ENTRY_DESTROY_STORE
            && std::slice::from_raw_parts((at + 5) as *const u8, 4) == ENTRY_DESTROY_STORE_NEXT
    };
    let ok = bytes_ok
        && unsafe {
            sdk::detour(
                at,
                ENTRY_DESTROY_STORE,
                &[],
                hook_destroy_store as *const () as usize,
                &ORIG_DESTROY_STORE,
            )
        }
        .is_ok();
    HOOKED.store(ok as usize, Ordering::Release);
    tracing::info!("custom-radio tile store: destructor hook placed = {ok}");
    ok
}

unsafe extern "win64" fn hook_destroy_store(store: usize) {
    if store != 0
        && STORE
            .compare_exchange(store, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        // The file handle is the template store's: never close it with ours.
        unsafe { ((store + 8) as *mut u64).write_volatile(u64::MAX) };
        tracing::info!("custom-radio tile store: our store {store:#x} unloaded with the title's");
    }
    type Orig = unsafe extern "win64" fn(usize);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_DESTROY_STORE.load(Ordering::Acquire)) };
    unsafe { orig(store) }
}

fn store_at(base: usize, i: u32) -> usize {
    read::<usize>(base + RVA_STORE_TABLE + i as usize * 8).unwrap_or(0)
}

/// Record of `ids[k]` in our store, registering the store first if needed (`template` = a stock icon record
/// returned by the title's own `FindTiledTexture`). Must run on a title thread (game heap + lock use its TLS).
pub fn record_for(ids: &[u64], k: usize, template: usize) -> usize {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || HOOKED.load(Ordering::Acquire) == 0 || k >= ids.len() {
        return 0;
    }
    let mut store = STORE.load(Ordering::Acquire);
    if store == 0 || !still_registered(base, store) {
        let _guard = REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        store = STORE.load(Ordering::Acquire);
        if store == 0 || !still_registered(base, store) {
            STORE.store(0, Ordering::Release);
            store = unsafe { register(base, ids, template) };
            if store == 0 {
                return 0;
            }
        }
    }
    read::<usize>(store).map_or(0, |recs| recs + k * 8)
}

fn still_registered(base: usize, store: usize) -> bool {
    let n = read::<u32>(base + RVA_STORE_COUNT)
        .unwrap_or(0)
        .min(MAX_STORES);
    (0..n).rev().any(|i| store_at(base, i) == store)
}

unsafe fn register(base: usize, ids: &[u64], template: usize) -> usize {
    type Alloc = unsafe extern "win64" fn(usize) -> usize;
    type Lock = unsafe extern "win64" fn();
    let alloc: Alloc = unsafe { std::mem::transmute(base + RVA_GAME_ALLOC) };
    let lock: Lock = unsafe { std::mem::transmute(base + RVA_STORE_LOCK) };
    let unlock: Lock = unsafe { std::mem::transmute(base + RVA_STORE_UNLOCK) };

    // The template record and its store.
    let Some(t_rec) = read::<u64>(template).filter(|_| template > 0x10000) else {
        return 0;
    };
    let t_idx = ((t_rec >> 32) & 0xFF) as u32;
    let t_store = store_at(base, t_idx);
    let (Some(t_recs), Some(t_file), Some(t_pages)) = (
        read::<usize>(t_store).filter(|&p| p > 0x10000),
        read::<u64>(t_store + 8),
        read::<usize>(t_store + 0x18).filter(|&p| p > 0x10000),
    ) else {
        tracing::warn!(
            "custom-radio tile store: template record {template:#x} has no readable store"
        );
        return 0;
    };
    if template < t_recs || (template - t_recs) % 8 != 0 {
        return 0;
    }
    let t_slot = (template - t_recs) / 8;
    let page = read::<u64>(t_pages + (t_slot / 3) * 8)
        .map_or(0, |w| (w >> ((t_slot % 3) * 21)) & 0x1F_FFFF);

    let n = ids.len();
    let store = unsafe { alloc(STORE_SIZE) };
    let recs = unsafe { alloc(n * 8) };
    let id_arr = unsafe { alloc(n * 8) };
    let pages = unsafe { alloc(n.div_ceil(3) * 8) };
    if store < 0x10000 || recs < 0x10000 || id_arr < 0x10000 || pages < 0x10000 {
        tracing::warn!("custom-radio tile store: game heap allocation failed");
        return 0;
    }
    unsafe {
        std::ptr::write_bytes(store as *mut u8, 0, STORE_SIZE);
        std::ptr::write_bytes(pages as *mut u8, 0, n.div_ceil(3) * 8);
    }

    unsafe { lock() };
    let count = read::<u32>(base + RVA_STORE_COUNT).unwrap_or(MAX_STORES);
    if count >= MAX_STORES {
        unsafe { unlock() };
        tracing::warn!("custom-radio tile store: title store table full ({count})");
        return 0;
    }
    // Same record as the template (format descriptor, flags), but in our store and without a texture slot yet.
    let rec = (t_rec & 0x0000_FF00_FFFF_FFFF) | ((count as u64) << 32);
    unsafe {
        for (k, &id) in ids.iter().enumerate() {
            ((recs + k * 8) as *mut u64).write(rec);
            ((id_arr + k * 8) as *mut u64).write(id);
            let w = (pages + (k / 3) * 8) as *mut u64;
            w.write(w.read() | (page << ((k % 3) * 21)));
        }
        (store as *mut usize).write(recs);
        ((store + 8) as *mut u64).write(t_file);
        ((store + 0x10) as *mut usize).write(id_arr);
        ((store + 0x18) as *mut usize).write(pages);
        ((store + 0x20) as *mut u32).write(n as u32);
        ((store + 0x24) as *mut u32).write(OUR_NAME_HASH);
        ((store + 0x30) as *mut u8).write(1);

        ((base + RVA_STORE_RECORDS + (count as usize + 1) * 8) as *mut usize).write(recs);
        ((base + RVA_STORE_TABLE + count as usize * 8) as *mut usize).write(store);
        std::sync::atomic::fence(Ordering::Release);
        ((base + RVA_STORE_COUNT) as *mut u32).write_volatile(count + 1);
        unlock();
    }
    STORE.store(store, Ordering::Release);
    tracing::info!(
        "custom-radio tile store: registered store #{count} at {store:#x} ({n} records at {recs:#x}, template record \
         {t_rec:#018x} from store #{t_idx} slot {t_slot}, page {page:#x})"
    );
    store
}
