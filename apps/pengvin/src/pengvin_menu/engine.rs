#![allow(unsafe_code, non_snake_case)]

use super::config;
use super::hook::hook_vtable_slot;
use super::shared;
use pengvin_loader::frame_rate::Interval;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

const VT_SETTINGS_MGR_RVA: usize = 0x6194cc0;
const SLOT_NEEDS_UPDATE: usize = 4; // +0x20
const FN_NEEDS_UPDATE_RVA: usize = 0x4f6c90;
const SLOT_SET_OFFSET: usize = 0x40;

const BLOCK_SIZE: usize = 0x6F8;
const OFF_CURRENT_BLOCK: usize = 0x848;
const OFF_PENDING_FLAG: usize = 0x2488;
const OFF_RESTART_FLAG: usize = 0x248B;

const OFF_GAMMA: usize = 0x490;
const OFF_TAA: usize = 0x4CC;
const OFF_MOTION_BLUR: usize = 0x56C;
const OFF_MOTION_BLUR_SCALE: usize = 0x574;
/// `advancedGraphics.lodScale`: the block's settings copy at +0x450, its `advancedGraphics` at +0x90, +0x44 in it.
const OFF_LOD_SCALE: usize = 0x524;
const OFF_OUT_WIDTH: usize = 0x654;
const OFF_OUT_HEIGHT: usize = 0x658;
const OFF_FRAME_RATE: usize = 0x660;
const OFF_SYNC_INTERVAL: usize = 0x664;
/// The title's grassLod (f32).
const OFF_GRASS_LOD: usize = 0x518;
/// The title's small-object size (f32).
const OFF_SMALL_OBJECTS: usize = 0x55C;
/// The title's global illumination quality (i32): 0 has no ray-traced lighting.
const OFF_GI: usize = 0x4A8;

static ORIG_NEEDS_UPDATE: AtomicUsize = AtomicUsize::new(0);
static PENDING_APPLY: AtomicU32 = AtomicU32::new(0);
static SEEN_BOOT_BLOCK: AtomicBool = AtomicBool::new(false);
static BOOT_OUT_W: AtomicU32 = AtomicU32::new(0);
static BOOT_OUT_H: AtomicU32 = AtomicU32::new(0);
static BOOT_FRAME_RATE: AtomicU32 = AtomicU32::new(0);
static BOOT_SYNC_INTERVAL: AtomicU32 = AtomicU32::new(1);
/// The title's own small-object size at boot (f32 bits): the Small Objects row multiplies it.
static BOOT_SMALL_OBJECTS: AtomicU32 = AtomicU32::new(0);
/// The title's own gamma (0 to 30) and anti-aliasing (0 to 2) at boot: what a row config.toml leaves unset shows.
static BOOT_GAMMA: AtomicU32 = AtomicU32::new(15);
static BOOT_TAA: AtomicU32 = AtomicU32::new(2);
/// The title's own `OFF_GI` at boot, which ray-traced lighting back on restores.
static BOOT_GI: AtomicU32 = AtomicU32::new(0);
/// The title's own `OFF_GI` where the launch wrote off over it at load (`launch_without_gi`); `u32::MAX` for none.
static OWN_GI: AtomicU32 = AtomicU32::new(u32::MAX);
/// An output size confirmed in the menu for the title to change to (`w << 32 | h`; 0 for none).
static OUTPUT_ASK: AtomicU64 = AtomicU64::new(0);
/// `PENDING_APPLY`'s bit for `OUTPUT_ASK`, beside `config`'s fields.
const OUTPUT_FIELD: u32 = 1 << 31;

/// The frame rate and VSync picked in the menu this run, on our frame clock and the swapchain. Until one is
/// picked, both run as the config asked at boot.
pub fn sync_gpu_pacing() {
    if config::picked_frame_rate() {
        let live = match config::frame_rate_interval() {
            Interval::Ms(ms) => Some(ms),
            // The title's own timing: the boot pacing, which is it when the run booted with it. A run that booted
            // with a cap keeps that cap until the next launch (`shared::rate_waits_for_restart`); the row says so.
            Interval::Title => None,
        };
        pengvin_gpu::frame::set_live_interval_ms(live);
    }
    if config::picked_vsync() {
        pengvin_gpu::vk::swapchain::set_live_vsync(Some(config::vsync_enabled()));
    }
}

/// The launch starts with the title's global illumination off, written over the preset at load, so the title
/// builds its render targets for it once. A change after boot makes it build them all again while the first set
/// still holds its memory. `own` is the title's value, for ray-traced lighting back on to restore.
pub fn launch_without_gi(own: u32) {
    OWN_GI.store(own, Ordering::Relaxed);
}

pub fn mark_engine_dirty(fields: u32) {
    PENDING_APPLY.fetch_or(fields, Ordering::Release);
}

/// The title changes its output to `w`x`h` on the next settings write: its own `set` sees the size change,
/// keeps the block as pending and asks for a device reset, whose callbacks recompute the render sizes, re-pick
/// the upscaler and rebuild the targets.
pub fn request_output(w: u32, h: u32) {
    OUTPUT_ASK.store(u64::from(w) << 32 | u64::from(h), Ordering::Release);
    mark_engine_dirty(OUTPUT_FIELD);
}

pub fn boot_output_size() -> (u32, u32) {
    (BOOT_OUT_W.load(Ordering::Relaxed), BOOT_OUT_H.load(Ordering::Relaxed))
}

pub fn boot_gamma() -> f32 {
    BOOT_GAMMA.load(Ordering::Relaxed).min(30) as f32
}

pub fn boot_taa() -> i32 {
    BOOT_TAA.load(Ordering::Relaxed).min(2) as i32
}

unsafe extern "win64" fn hk_needs_update(manager: usize) -> u8 {
    if manager > 0x10000 {
        if !SEEN_BOOT_BLOCK.swap(true, Ordering::AcqRel) {
            unsafe {
                let cur = (manager + OFF_CURRENT_BLOCK) as *const u8;
                let bw = (cur.add(OFF_OUT_WIDTH) as *const u32).read_unaligned();
                let bh = (cur.add(OFF_OUT_HEIGHT) as *const u32).read_unaligned();
                let fps = (cur.add(OFF_FRAME_RATE) as *const u32).read_unaligned();
                let sync = (cur.add(OFF_SYNC_INTERVAL) as *const u32).read_unaligned();
                let taa = (cur.add(OFF_TAA) as *const u32).read_unaligned();
                let gam = (cur.add(OFF_GAMMA) as *const u32).read_unaligned();
                BOOT_OUT_W.store(bw, Ordering::Relaxed);
                BOOT_OUT_H.store(bh, Ordering::Relaxed);
                BOOT_FRAME_RATE.store(fps, Ordering::Relaxed);
                BOOT_SYNC_INTERVAL.store(sync, Ordering::Relaxed);
                BOOT_SMALL_OBJECTS.store((cur.add(OFF_SMALL_OBJECTS) as *const u32).read_unaligned(), Ordering::Relaxed);
                let gi = (cur.add(OFF_GI) as *const u32).read_unaligned();
                let own_gi = match OWN_GI.load(Ordering::Relaxed) {
                    u32::MAX => gi,
                    own => own,
                };
                BOOT_GI.store(own_gi, Ordering::Relaxed);
                BOOT_GAMMA.store(gam, Ordering::Relaxed);
                BOOT_TAA.store(taa, Ordering::Relaxed);
                config::title_picture(gam, taa);
                if config::title_taa_mode() != taa.min(2) as i32 {
                    mark_engine_dirty(config::TAA);
                }
                if config::small_objects_scale() != 1.0 {
                    mark_engine_dirty(config::SMALL_OBJECTS);
                }
                // Already off where the launch wrote it at load: nothing to change.
                if config::title_gi_off() && gi != 0 {
                    mark_engine_dirty(config::GI);
                }
                super::log(&format!(
                    "engine: SettingsManager observed @{manager:#x} boot_res={bw}x{bh} fps={fps} sync={sync} taa={taa} gamma={gam}"
                ));
            }
        }

        super::ultrawide::flush_upscaler();

        // Flush SettingsManager::set only once PengVIn Settings has closed (or at boot): avoids hitching while cycling AA
        // and the title's "Save Settings?" modal on exit.
        if PENDING_APPLY.load(Ordering::Acquire) != 0 && !super::page::is_active() {
            // A block held for the renderer's listeners is busy too: its flag drops for a moment inside each update,
            // and a set then would put the current block over the held profile.
            let busy = pengvin_loader::hdr_calibration::holding()
                || unsafe {
                    *((manager + OFF_PENDING_FLAG) as *const u8) != 0
                        || *((manager + OFF_RESTART_FLAG) as *const u8) != 0
                };
            if !busy {
                let fields = PENDING_APPLY.swap(0, Ordering::AcqRel);
                apply_block_now(manager, fields);
            }
        }
    }

    let orig: extern "win64" fn(usize) -> u8 =
        unsafe { std::mem::transmute(ORIG_NEEDS_UPDATE.load(Ordering::Acquire)) };
    orig(manager)
}

fn apply_block_now(manager: usize, fields: u32) {
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let blk = copy.as_mut_ptr() as *mut u8;
    unsafe {
        std::ptr::copy_nonoverlapping((manager + OFF_CURRENT_BLOCK) as *const u8, blk, BLOCK_SIZE);

        let has_boot = SEEN_BOOT_BLOCK.load(Ordering::Acquire);

        if config::picked_frame_rate() {
            match shared::title_rate(config::frame_rate_interval()) {
                Some(fps) => (blk.add(OFF_FRAME_RATE) as *mut u32).write_unaligned(fps),
                None if has_boot => {
                    (blk.add(OFF_FRAME_RATE) as *mut u32).write_unaligned(BOOT_FRAME_RATE.load(Ordering::Relaxed));
                }
                None => {}
            }
        }

        if config::picked_vsync() {
            let sync: u32 = u32::from(config::vsync_enabled());
            (blk.add(OFF_SYNC_INTERVAL) as *mut u32).write_unaligned(sync.max(1));
        }

        // Past the title's parser, which keeps both at 1.0 at most.
        if fields & config::LOD != 0 {
            (blk.add(OFF_LOD_SCALE) as *mut f32).write_unaligned(config::lod_scale());
        }
        if fields & config::GRASS != 0 {
            (blk.add(OFF_GRASS_LOD) as *mut f32).write_unaligned(config::grass_lod());
        }

        if has_boot {
            let own = f32::from_bits(BOOT_SMALL_OBJECTS.load(Ordering::Relaxed));
            // A value the title never set stays as it is: 0 would leave nothing out.
            if fields & config::SMALL_OBJECTS != 0 && own.is_finite() && own > 0.0 {
                (blk.add(OFF_SMALL_OBJECTS) as *mut f32).write_unaligned(own * config::small_objects_scale());
            }
            if fields & config::GI != 0 {
                let gi = if config::title_gi_off() { 0 } else { BOOT_GI.load(Ordering::Relaxed) };
                (blk.add(OFF_GI) as *mut u32).write_unaligned(gi);
            }
        }

        let gamma = (config::gamma().round() as i32).clamp(0, 30) as u32;
        if fields & config::GAMMA != 0 {
            (blk.add(OFF_GAMMA) as *mut u32).write_unaligned(gamma);
        }

        let taa = config::title_taa_mode().clamp(0, 2) as u32;
        if fields & config::TAA != 0 {
            (blk.add(OFF_TAA) as *mut u32).write_unaligned(taa);
        }

        let mb = u8::from(config::motion_blur());
        if fields & config::BLUR != 0 {
            blk.add(OFF_MOTION_BLUR).write_unaligned(mb);
        }
        let mb_scale = config::motion_blur_scale();
        if fields & config::BLUR_SCALE != 0 {
            (blk.add(OFF_MOTION_BLUR_SCALE) as *mut f32).write_unaligned(mb_scale);
        }

        let ask = OUTPUT_ASK.swap(0, Ordering::AcqRel);
        if ask != 0 {
            let (w, h) = ((ask >> 32) as u32, ask as u32);
            let was = ((blk.add(OFF_OUT_WIDTH) as *const u32).read_unaligned(), (blk.add(OFF_OUT_HEIGHT) as *const u32).read_unaligned());
            if super::apply_live_output(w, h) {
                (blk.add(OFF_OUT_WIDTH) as *mut u32).write_unaligned(w);
                (blk.add(OFF_OUT_HEIGHT) as *mut u32).write_unaligned(h);
                config::output_applied(w, h);
                super::log(&format!("engine: output {}x{} -> {w}x{h}", was.0, was.1));
            } else {
                super::log(&format!("engine: output {w}x{h} applies on the next launch"));
            }
        }

        let vtable = *(manager as *const usize);
        let set_fn: extern "win64" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + SLOT_SET_OFFSET) as *const usize));
        let changed = set_fn(manager, blk as usize);
        super::log(&format!(
            "engine: SettingsManager::set -> changed={} fields={fields:#x} lod={} grass={} small_objects={} gi_off={}",
            changed & 1,
            config::lod_scale(),
            config::grass_lod(),
            config::small_objects_scale(),
            config::title_gi_off()
        ));
    }
}

pub fn install(base: usize) {
    hook_vtable_slot(
        "SettingsManager::needs_update",
        base + VT_SETTINGS_MGR_RVA,
        SLOT_NEEDS_UPDATE,
        base + FN_NEEDS_UPDATE_RVA,
        hk_needs_update as *const () as usize,
        &ORIG_NEEDS_UPDATE,
    );
}
