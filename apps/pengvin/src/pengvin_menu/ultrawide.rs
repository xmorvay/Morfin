#![allow(unsafe_code, non_snake_case)]

use super::config;
use super::gpu_caps::UpscalerBackend;
use super::hook::{hook_inline_n, hook_vtable_slot, read32, read64};
use super::sys;
use pengvin_hle::modules::fidelityfx;
use pengvin_loader::resolution::{self, Fsr4Preset};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

const FN_SET_VIEWPORT_RVA: usize = 0x13CBCA0;
const MOVIE_TABLE_RVA: usize = 0x74E4070;
const MOVIE_REC: usize = 0x1350;
const WRAPPER_VT_RVA: usize = 0x6568900;
const HASH_HUD: u32 = 0x944FA9D9;
const HASH_MINIMAP: u32 = 0x3D88F3F5;

// VI-Ultrawide DisableUpscaling::Full sites + title upscaler vtable slot (`0x7e9440`).
const OWN_SCALE_RVA: usize = 0x28F1E78;
/// The set-up's `vmaxss xmm0, xmm0, [rsi+0x90]`: the largest render scale (`+0x94`) is `max(2/3, scale)`.
const LARGEST_SCALE_RVA: usize = 0x28F1E87;
const LARGEST_SCALE_MAX: [u8; 8] = [0xc5, 0xfa, 0x5f, 0x86, 0x90, 0x00, 0x00, 0x00];
/// `vmovss xmm0, [rsi+0x90]`: the largest render scale is the render scale.
const LARGEST_SCALE_COPY: [u8; 8] = [0xc5, 0xfa, 0x10, 0x86, 0x90, 0x00, 0x00, 0x00];
/// The title's own scale, and the floor its set-up puts under the largest render scale.
const TITLE_SCALE: f32 = 2.0 / 3.0;
const RENDERER_PICK_RVA: usize = 0x007E9421;
const FSR_MODE_RVA: usize = 0x028EF69A;
const FSR_NATIVE_LOAD_RVA: usize = 0x028EF6A8;
const FSR_SCALED_LOAD_RVA: usize = 0x028EF6B2;
const VT_UPSCALER_GET_RENDER_SIZE_SLOT_RVA: usize = 0x6300C40;
const FN_UPSCALER_GET_RENDER_SIZE_RVA: usize = 0x007E9440;
/// The built-in upscaler's largest render size (`vtable 0x6300bf0 + 0x58`), output times `+0x94`, truncated.
const VT_UPSCALER_GET_MAX_RENDER_SIZE_SLOT_RVA: usize = 0x6300C48;
const FN_UPSCALER_GET_MAX_RENDER_SIZE_RVA: usize = 0x007E9380;
const VT_FSR_GET_RENDER_SIZE_SLOT_RVA: usize = 0x6300BA0;
const FN_FSR_GET_RENDER_SIZE_RVA: usize = 0x028EF680;

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_VIEWPORT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);
static ORIG_FSR_GET_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_MAX_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);
static LOGGED_MAX: LoggedOnce = LoggedOnce::new();
static LOGGED_RENDER: LoggedOnce = LoggedOnce::new();
static LOGGED_FSR_RENDER: LoggedOnce = LoggedOnce::new();

/// How many different answers one hook's log remembers.
const LOGGED_SLOTS: usize = 8;

/// The answers one render-size hook has already logged. The title asks for more than one output in a
/// frame (3840x2160 and the window's own size), so remembering only the last answer logs every call.
/// The hooks run on the title's threads every frame: no lock, no allocation.
struct LoggedOnce {
    slots: [AtomicU64; LOGGED_SLOTS],
}

impl LoggedOnce {
    const fn new() -> Self {
        Self { slots: [const { AtomicU64::new(0) }; LOGGED_SLOTS] }
    }

    /// True when `sig` has not been given before, and it is then remembered. 0 marks a free slot: a
    /// real answer is never 0 (an output's width is in its top bits), and 0 is never new. With every
    /// slot taken a further answer is not new either, so the log cannot grow with the frame count.
    fn first_time(&self, sig: u64) -> bool {
        if sig == 0 {
            return false;
        }
        for slot in &self.slots {
            match slot.compare_exchange(0, sig, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(held) if held == sig => return false,
                Err(_) => {}
            }
        }
        false
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SfViewport {
    buf_w: i32,
    buf_h: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    scissor_l: i32,
    scissor_t: i32,
    scissor_w: i32,
    scissor_h: i32,
    flags: u32,
    scale: f32,
    aspect: f32,
}

fn is_hud_movie(movie: usize) -> bool {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 || movie < 0x10000 {
        return false;
    }
    for i in 0..14 {
        let Some(wrapper) = read64(base + MOVIE_TABLE_RVA + i * MOVIE_REC) else { continue };
        if wrapper < 0x10000 || read64(wrapper).unwrap_or(0) != base + WRAPPER_VT_RVA {
            continue;
        }
        if read64(wrapper + 0xc0).unwrap_or(0) == movie {
            let fe = read64(wrapper + 0xb0).unwrap_or(0);
            let hash = if fe > 0x10000 { read32(fe).unwrap_or(0) } else { 0 };
            return hash == HASH_HUD || hash == HASH_MINIMAP;
        }
    }
    false
}

unsafe extern "win64" fn hk_set_viewport(movie: usize, vp_ptr: *const SfViewport) {
    let orig: extern "win64" fn(usize, *const SfViewport) =
        unsafe { std::mem::transmute(ORIG_SET_VIEWPORT.load(Ordering::Acquire)) };
    let hs = config::hud_scale();
    if !vp_ptr.is_null() && (hs - 1.0).abs() > 0.005 && is_hud_movie(movie) {
        let mut vp = unsafe { *vp_ptr };
        if vp.width > 0 && vp.height > 0 && vp.buf_w > 0 && vp.buf_h > 0 {
            let inv = 1.0 / hs;
            let new_w = ((vp.width as f32) * inv).round().clamp(320.0, 16384.0) as i32;
            let new_h = ((vp.height as f32) * inv).round().clamp(180.0, 16384.0) as i32;
            vp.left += (vp.width - new_w) / 2;
            vp.top += (vp.height - new_h) / 2;
            vp.width = new_w;
            vp.height = new_h;
            if vp.scale > 0.0 {
                vp.scale *= hs;
            }
            orig(movie, &vp);
            return;
        }
    }
    orig(movie, vp_ptr);
}

pub fn apply_hud_scale(scale: f32) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let mut dirtied = 0u32;
    for i in 0..14 {
        let Some(wrapper) = read64(base + MOVIE_TABLE_RVA + i * MOVIE_REC) else { continue };
        if wrapper < 0x10000 || read64(wrapper).unwrap_or(0) != base + WRAPPER_VT_RVA {
            continue;
        }
        let fe = read64(wrapper + 0xb0).unwrap_or(0);
        let hash = if fe > 0x10000 { read32(fe).unwrap_or(0) } else { 0 };
        if hash == HASH_HUD || hash == HASH_MINIMAP {
            unsafe {
                let flags_ptr = (wrapper + 0xcc) as *mut u8;
                let cur = std::ptr::read_volatile(flags_ptr);
                std::ptr::write_volatile(flags_ptr, cur | 0x40);
            }
            dirtied += 1;
        }
    }
    super::log(&format!(
        "ultrawide: HUD scale set to {:.2}x (dirtied {dirtied} HUD/minimap wrappers)",
        scale.clamp(0.8, 1.5)
    ));
}

fn write_code_bytes(addr: usize, bytes: &[u8]) -> bool {
    let mut old = 0u32;
    if unsafe { sys::VirtualProtect(addr as *mut c_void, bytes.len(), 0x40, &mut old) } == 0 {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
        sys::VirtualProtect(addr as *mut c_void, bytes.len(), old, &mut old);
        sys::FlushInstructionCache(sys::GetCurrentProcess(), addr as *const c_void, bytes.len());
    }
    true
}

/// Renderer 6 scale: `Off (Native)` is always `1.0`; `Rockstar TAAU` follows `Upscaler Quality`, clamped `0.5..=1.0` (its engine floor).
fn desired_internal_scale() -> f32 {
    internal_scale(config::upscaler_backend(), config::upscaler_quality())
}

pub(super) fn internal_scale(backend: i32, quality: i32) -> f32 {
    let raw = if backend == UpscalerBackend::BuiltIn as i32 {
        config::upscaler_quality_scale(quality)
    } else {
        1.0f32
    };
    raw.clamp(0.5, 1.0)
}

/// The scale the title's upscaler was set to at boot (`f32` bits; 0 before the boot patch).
static BOOT_SCALE_BITS: AtomicU32 = AtomicU32::new(0);

/// Boot render scale written to (or left at) `OWN_SCALE` (`+0x28f1e78`) during `install`.
pub fn boot_render_scale() -> Option<f32> {
    let bits = BOOT_SCALE_BITS.load(Ordering::Acquire);
    (bits != 0).then(|| f32::from_bits(bits))
}

static LIVE_SCALE: AtomicU32 = AtomicU32::new(0);
static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);

fn request_resize(quality: Fsr4Preset) -> bool {
    let scale = quality.scale();
    let current = LIVE_SCALE.load(Ordering::Acquire);
    if current == scale.to_bits() || (current == 0 && Some(quality) == Fsr4Preset::asked()) {
        return true;
    }
    let base = GAME_BASE.load(Ordering::Acquire);
    let renderer = base + 0x75de450;
    let vtable = base + 0x61ecc90;
    let refresh = base + 0x2473670;
    if base == 0 || ORIG_FSR_GET_RENDER_SIZE.load(Ordering::Acquire) == 0
        || read64(renderer) != Some(vtable) || read64(vtable + 0x98) != Some(refresh)
        || sys::peek(refresh, 8).as_deref() != Some(&[0xc6, 5, 0xa9, 0xad, 0x16, 5, 1, 0xc3])
    {
        tracing::warn!("The title's graphics refresh is unavailable");
        return false;
    }
    let request: extern "win64" fn(usize) = unsafe { std::mem::transmute(refresh) };
    LIVE_SCALE.store(scale.to_bits(), Ordering::Release);
    request(renderer);
    true
}

fn apply_selection() {
    if !REFRESH_PENDING.load(Ordering::Acquire) || super::page::is_active()
        || !REFRESH_PENDING.swap(false, Ordering::AcqRel)
    {
        return;
    }
    let backend = UpscalerBackend::from_i32(config::upscaler_backend());
    let quality = super::shared::quality_of(config::upscaler_quality());
    let backend = super::shared::upscaler_of(backend);
    if backend.fidelityfx(quality).preset().is_some()
        && request_resize(quality)
    {
        fidelityfx::switch(backend, quality, config::dlss_selection());
        remember(config::upscaler_backend(), config::upscaler_quality());
    }
}

const DEVICE_RESET_RVA: usize = 0x75DE420;

fn external(backend: i32) -> bool {
    matches!(UpscalerBackend::from_i32(backend), UpscalerBackend::Fsr3 | UpscalerBackend::Fsr4 | UpscalerBackend::Dlss | UpscalerBackend::XeSS)
}

fn remember(backend: i32, quality: i32) {
    RUNNING_UPSCALER.store(((backend as u64 + 1) << 32) | u64::from(quality as u32), Ordering::Release);
}

/// Whether the title can switch to `picked` at `quality` while it runs. Every upscaler is rebuilt by the title's
/// reset, but FSR needs AMD's DLL served from boot, and an ultrawide boot that sized its pools for a scaled FSR
/// render (`small_pool`) has no room for a full-size one: Off, the title's own (it allocates 1.0x targets) or
/// FSR's Native AA.
pub fn upscaler_swaps_live(fsr_served: bool, small_pool: bool, picked: i32, quality: i32) -> bool {
    let fsr = external(picked);
    (fsr_served || !fsr) && (!small_pool || (fsr && quality != 0))
}

/// The upscaler running now as `(backend, quality)`: the boot's until a live switch (`backend + 1` in the high
/// half; 0 before any).
static RUNNING_UPSCALER: AtomicU64 = AtomicU64::new(0);
/// A menu upscaler waiting for settings to close (or the last switch to settle).
static UPSCALER_ASKED: AtomicBool = AtomicBool::new(false);
/// When the last live switch was asked, in ms since start (`SWITCH_SETTLE_MS` before start: none yet).
static LAST_SWITCH_MS: AtomicU64 = AtomicU64::new(0);
const SWITCH_SETTLE_MS: u64 = 5000;

pub fn ask_upscaler() {
    UPSCALER_ASKED.store(true, Ordering::Release);
}

/// Switches to the menu's upscaler once settings have closed: called on the title's settings poll.
pub fn flush_upscaler() {
    if UPSCALER_ASKED.load(Ordering::Acquire) && !super::page::is_active() && UPSCALER_ASKED.swap(false, Ordering::AcqRel) {
        sync_upscaler_scale();
    }
}

pub fn running_upscaler() -> Option<(i32, i32)> {
    let packed = RUNNING_UPSCALER.load(Ordering::Acquire);
    if packed != 0 {
        return Some(((packed >> 32) as i32 - 1, packed as u32 as i32));
    }
    super::boot_state().map(|st| (st.upscaler, st.quality))
}

/// Whether the boot pool is smaller than a native render at `(st.rx, st.ry)` requires.
fn boot_small_pool(st: super::BootAppliedState, heavy_graphics: bool) -> bool {
    if st.native_pool {
        return false;
    }
    if st.use_vi_ultrawide {
        return true;
    }
    let boot_scale = if external(st.upscaler) {
        super::shared::quality_of(st.quality).scale()
    } else {
        internal_scale(st.upscaler, st.quality)
    };
    let native_need = pengvin_loader::pool_sizes::desired_pool_2_mb(Some((st.rx, st.ry)), heavy_graphics);
    let boot_render = pengvin_loader::pool_sizes::render_size((st.rx, st.ry), boot_scale);
    let boot_need = pengvin_loader::pool_sizes::desired_pool_2_mb(Some(boot_render), heavy_graphics);
    native_need > boot_need
}

/// Whether switching live on Series S from the boot upscaler to `(picked, quality)` would outgrow
/// the Series S stock Pool 2 (1,277 MiB) that stayed unpatched at boot.
fn series_s_live_outgrows_pool(
    st: super::BootAppliedState,
    series_s_heavy_graphics: bool,
    picked: i32,
    quality: i32,
) -> bool {
    if st.use_vi_ultrawide {
        return false;
    }
    let output = (st.rx, st.ry);
    let render_for = |backend, qual| {
        let scale = if external(backend) {
            super::shared::quality_of(qual).scale()
        } else {
            internal_scale(backend, qual)
        };
        pengvin_loader::pool_sizes::render_size(output, scale)
    };
    let boot_render = render_for(st.upscaler, st.quality);
    if pengvin_loader::pool_sizes::outgrows_series_s(output, Some(boot_render), series_s_heavy_graphics) {
        return false;
    }
    let picked_render = render_for(picked, quality);
    pengvin_loader::pool_sizes::outgrows_series_s(output, Some(picked_render), series_s_heavy_graphics)
}

/// Whether a pick of `picked` at `quality` would switch the running title now.
pub fn picked_upscaler_swaps_live(picked: i32, quality: i32) -> bool {
    let Some(st) = super::boot_state() else { return false };
    if !fidelityfx::switching() && (matches!(UpscalerBackend::from_i32(picked), UpscalerBackend::Dlss | UpscalerBackend::XeSS)
        || matches!(UpscalerBackend::from_i32(st.upscaler), UpscalerBackend::Dlss | UpscalerBackend::XeSS)) {
        return false;
    }
    let settings = crate::settings::get();
    let heavy_graphics = settings.graphics.needs_larger_pools();
    if settings.title.console == pengvin_gpu::console::Console::SeriesS
        && !heavy_graphics
        && series_s_live_outgrows_pool(st, settings.graphics.exceeds_series_s(), picked, quality)
    {
        return false;
    }
    let small_pool = boot_small_pool(st, heavy_graphics);
    GAME_BASE.load(Ordering::Relaxed) != 0
        // A `display.render_scale` the user gave wins over the menu (not the 1.0 the loader takes for Off), and a
        // mismatched OWN_SCALE left it at 0.
        && BOOT_SCALE_BITS.load(Ordering::Acquire) != 0
        && settings.display.render_scale.is_none()
        && upscaler_swaps_live(pengvin_hle::modules::fidelityfx::serving(), small_pool, picked, quality)
}

/// Switches the running title to the menu's upscaler when it can (`picked_upscaler_swaps_live`). The title's reset
/// does the rest: its re-pick callback (`+0x25f35a0`, while `0x147b977b0` is set, as it stays from boot on)
/// rebuilds the upscaler of the renderer `+0x7e93f0` picks (`+0x290b2a0`: a new renderer is made, the same one is
/// destroyed and made again, so FidelityFX's context and its FSR 3 or 4 come anew), and another (`+0x26192a0`)
/// re-runs the size routine (`+0x7e92f0`) and with it the render size and the largest render size the targets
/// follow (writing `+0x90` alone left those behind, #1990).
fn sync_upscaler_scale() {
    let picked = config::upscaler_backend();
    // Off renders at 1.0 whatever the quality row says: a change there switches nothing.
    let quality = if picked == UpscalerBackend::Native as i32 { 0 } else { config::upscaler_quality() };
    if fidelityfx::switching() && external(picked) && running_upscaler().is_some_and(|(backend, _)| external(backend)) {
        UPSCALER_ASKED.store(false, Ordering::Release);
        REFRESH_PENDING.store(true, Ordering::Release);
        return;
    }
    REFRESH_PENDING.store(false, Ordering::Release);
    let scale = desired_internal_scale();
    let names = || format!("backend={}, quality={}", UpscalerBackend::from_i32(picked).name(), config::upscaler_quality_name(quality));
    if !picked_upscaler_swaps_live(picked, quality) {
        super::log(&format!("ultrawide: upscaler {} chosen; it applies on next launch", names()));
        return;
    }
    if running_upscaler() == Some((picked, quality)) {
        return;
    }
    let base = GAME_BASE.load(Ordering::Relaxed);
    // One switch per settings visit, and never into a reset still under way: a second switch 1.2 s after the
    // first (TAAU then FSR, paused) faulted the title's workers at +0x5387616.
    let now_ms = (super::elapsed_s() * 1000.0) as u64;
    // SAFETY: a byte of the image's data, read as `sync_upscaler_scale`'s write below stores it.
    let resetting = unsafe { std::ptr::read_volatile((base + DEVICE_RESET_RVA) as *const u8) } != 0;
    if super::page::is_active() || resetting || now_ms < LAST_SWITCH_MS.load(Ordering::Acquire) + SWITCH_SETTLE_MS {
        UPSCALER_ASKED.store(true, Ordering::Release);
        return;
    }
    let fsr = external(picked).then(|| super::shared::quality_of(quality));
    if fsr.is_none() {
        let running = f32::from_bits(BOOT_SCALE_BITS.load(Ordering::Acquire));
        let own_addr = base + OWN_SCALE_RVA;
        let Some(cur) = sys::peek(own_addr, 10) else { return };
        match own_scale_step(&cur, None, scale) {
            ScaleStep::Write(want) => write_own_scale(base, own_addr, running, want),
            ScaleStep::Already(_) => {}
            step => {
                super::log(&format!("ultrawide: OWN_SCALE (+0x28f1e78) not rewritten live ({step:?}): {cur:02x?}"));
                return;
            }
        }
    }
    if !pengvin_loader::resolution::apply_live_upscaler(base, fsr) {
        super::log(&format!("ultrawide: upscaler {} not switched live: the title's bytes refused it", names()));
        return;
    }
    if let Some(preset) = fsr {
        fidelityfx::switch(super::shared::upscaler_of(UpscalerBackend::from_i32(picked)), preset, config::dlss_selection());
        fidelityfx::set_prefer_fsr3(picked == UpscalerBackend::Fsr3 as i32);
        LIVE_SCALE.store(preset.scale().to_bits(), Ordering::Release);
    }
    pengvin_gpu::d3d12x::discard_zero::upscaling([0, 0], [0, 0]);
    remember(picked, quality);
    if config::taa_mode() == 0 {
        super::engine::mark_engine_dirty(config::TAA);
    }
    LAST_SWITCH_MS.store(now_ms, Ordering::Release);
    // SAFETY: a byte of the image's data; the title's own setter (`+0x2473670`) stores the same.
    unsafe { std::ptr::write_volatile((base + DEVICE_RESET_RVA) as *mut u8, 1) };
    super::log(&format!("ultrawide: upscaler switched live to {} (scale {scale:.4}); title reset asked", names()));
}

fn scene_output(boot: super::BootAppliedState) -> (u32, u32) {
    let live = config::live_output();
    if live != (0, 0) {
        return live;
    }
    if boot.sized { (boot.rx, boot.ry) } else { pengvin_loader::resolution::default_output() }
}

fn publishes_scene_sizes(boot: Option<super::BootAppliedState>, render: (u32, u32), output: (u32, u32)) -> bool {
    let Some(boot) = boot else { return false };
    let selection = RUNNING_UPSCALER.load(Ordering::Acquire);
    let (backend, quality) =
        if selection == 0 { (boot.upscaler, boot.quality) } else { ((selection >> 32) as i32 - 1, selection as u32 as i32) };
    let native_aa = external(backend)
        && super::shared::quality_of(quality) == Fsr4Preset::NativeAA
        && render == resolution::render_size(output, 1.0);
    (backend == UpscalerBackend::BuiltIn as i32 || native_aa) && scene_output(boot) == output
}

/// The bytes of the title's `mov dword [rcx+0x90], imm32` at `OWN_SCALE_RVA` with `scale` as its immediate.
fn own_scale_code(scale: f32) -> [u8; 10] {
    const PREFIX: [u8; 6] = [0xc7, 0x81, 0x90, 0x00, 0x00, 0x00];
    let mut code = [0u8; 10];
    code[..6].copy_from_slice(&PREFIX);
    code[6..].copy_from_slice(&scale.to_le_bytes());
    code
}

/// What the boot patch does at `OWN_SCALE_RVA`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ScaleStep {
    /// The bytes there are not the title's set-up.
    Mismatch,
    /// The loader already wrote the scale `display.render_scale` asks for (or `display.upscaler = "off"`'s 1.0).
    LoaderSet,
    /// The menu's own scale is there already.
    Already(f32),
    /// The scale to write: the asked one when the loader did not write it (an ultrawide output skips the loader's
    /// size patches), the menu's own otherwise.
    Write(f32),
}

fn own_scale_step(cur: &[u8], asked: Option<f32>, desired: f32) -> ScaleStep {
    let want = asked.unwrap_or(desired);
    let full = own_scale_code(want);
    if cur.len() != full.len() || cur[..6] != full[..6] {
        ScaleStep::Mismatch
    } else if cur == full {
        if asked.is_some() { ScaleStep::LoaderSet } else { ScaleStep::Already(want) }
    } else {
        ScaleStep::Write(want)
    }
}

fn write_own_scale(base: usize, own_addr: usize, old_s: f32, want: f32) {
    if write_code_bytes(own_addr, &own_scale_code(want)) {
        BOOT_SCALE_BITS.store(want.to_bits(), Ordering::Release);
        super::log(&format!("ultrawide: OWN_SCALE (+0x28f1e78) {old_s:.4} -> {want:.4}"));
        keep_largest_scale_at_render_scale(base, want);
    } else {
        BOOT_SCALE_BITS.store(old_s.to_bits(), Ordering::Release);
    }
}

/// Whether the set-up must take its largest render scale from `scale` instead of `max(2/3, scale)`.
fn needs_largest_scale_copy(scale: f32) -> bool {
    scale < TITLE_SCALE
}

/// The built-in upscaler's execute (`+0x28f1ea0`) has no entity-mask upscale: only the FidelityFX one
/// (`+0x28ef700` -> `+0x28f0d70`) draws the render-size mask up to the largest render size. So under the
/// built-in upscaler the grade reads the mask the resolve writes only when both sizes agree, as they do at the
/// title's own 2/3. Below 2/3 the set-up would keep the largest size at 2/3 and lose the arc and focus
/// highlights (#1990); there the largest scale follows the render scale. At 2/3 and above the bytes stay stock.
fn keep_largest_scale_at_render_scale(base: usize, scale: f32) {
    if !needs_largest_scale_copy(scale) {
        return;
    }
    let addr = base + LARGEST_SCALE_RVA;
    match sys::peek(addr, LARGEST_SCALE_MAX.len()) {
        Some(cur) if cur[..] == LARGEST_SCALE_COPY => {
            super::log("ultrawide: largest render scale (+0x28f1e87) already follows the render scale");
        }
        Some(cur) if cur[..] == LARGEST_SCALE_MAX => {
            if write_code_bytes(addr, &LARGEST_SCALE_COPY) {
                super::log(&format!(
                    "ultrawide: largest render scale (+0x28f1e87) max(2/3, scale) -> scale ({scale:.4})"
                ));
            }
        }
        cur => super::log(&format!("ultrawide: largest render scale (+0x28f1e87) mismatch: {cur:02x?}")),
    }
}

unsafe extern "win64" fn hk_get_render_size(
    this: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    output_w: u32,
    output_h: u32,
) {
    let render = unsafe { render_size_within(this, out_w, out_h, output_w, output_h) };
    if let Some((rw, rh)) = render {
        let output = (output_w, output_h);
        if publishes_scene_sizes(super::boot_state(), (rw, rh), output) {
            pengvin_gpu::d3d12x::discard_zero::upscaling([rw, rh], [output_w, output_h]);
        } else {
            let selection = RUNNING_UPSCALER.load(Ordering::Acquire);
            let upscaler = if selection == 0 {
                crate::settings::get().display.upscaler
            } else {
                let backend = UpscalerBackend::from_i32((selection >> 32) as i32 - 1);
                super::shared::upscaler_of(backend)
            };
            super::native_extent::render_size_answered(upscaler, output, (rw, rh));
        }
    }
}

/// The title's answer held within the output; it publishes nothing, so the largest-size query can ask too.
unsafe fn render_size_within(
    this: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    output_w: u32,
    output_h: u32,
) -> Option<(u32, u32)> {
    let orig: extern "win64" fn(usize, *mut u32, *mut u32, u32, u32) =
        unsafe { std::mem::transmute(ORIG_GET_RENDER_SIZE.load(Ordering::Acquire)) };
    orig(this, out_w, out_h, output_w, output_h);
    if !out_w.is_null() && !out_h.is_null() {
        let (rw, rh) = unsafe { (*out_w, *out_h) };
        if rw > output_w && output_w > 0 {
            unsafe { *out_w = output_w };
        }
        if rh > output_h && output_h > 0 {
            unsafe { *out_h = output_h };
        }
        let (rw, rh) = unsafe { (*out_w, *out_h) };
        let sig = ((output_w as u64) << 48)
            | ((output_h as u64) << 32)
            | ((rw as u64) << 16)
            | (rh as u64);
        if LOGGED_RENDER.first_time(sig) {
            super::log(&format!(
                "ultrawide: render_size output={output_w}x{output_h} -> render={rw}x{rh} (scale={:.4}, built_in_upscaler={})",
                f32::from_bits(BOOT_SCALE_BITS.load(Ordering::Acquire)),
                if config::upscaler_backend() == UpscalerBackend::BuiltIn as i32 {
                    "ON"
                } else {
                    "OFF"
                }
            ));
        }
        return Some((rw, rh));
    }
    None
}

/// The built-in upscaler's largest render size is its render size, to the pixel. The title's size routine
/// (`+0x7e92f0`) takes the two from vtable `+0x50` and `+0x58`, and its post path (`+0x575a620`) tests them for
/// equality in pixels: the render size is rounded down (to even, or a multiple of 16 for a wide output, by the
/// loader) while `+0x58` only truncates, so equal scales can still differ by a pixel and lose the entity mask
/// (#1990). The title's own sizes at 2/3 already agree, so on the console's sizes this returns what it did.
unsafe extern "win64" fn hk_get_max_render_size(
    this: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    output_w: u32,
    output_h: u32,
) {
    let orig: extern "win64" fn(usize, *mut u32, *mut u32, u32, u32) =
        unsafe { std::mem::transmute(ORIG_GET_MAX_RENDER_SIZE.load(Ordering::Acquire)) };
    let (mut mw, mut mh) = (0u32, 0u32);
    orig(this, &mut mw, &mut mh, output_w, output_h);
    if out_w.is_null() || out_h.is_null() {
        return;
    }
    let (mut rw, mut rh) = (mw, mh);
    if ORIG_GET_RENDER_SIZE.load(Ordering::Acquire) != 0 {
        unsafe { render_size_within(this, &mut rw, &mut rh, output_w, output_h) };
    }
    unsafe {
        *out_w = rw;
        *out_h = rh;
    }
    let sig = ((mw as u64) << 48) | ((mh as u64) << 32) | ((rw as u64) << 16) | (rh as u64);
    if LOGGED_MAX.first_time(sig) {
        super::log(&format!(
            "ultrawide: largest render size output={output_w}x{output_h}: title's {mw}x{mh} -> render size {rw}x{rh}"
        ));
    }
}

unsafe extern "win64" fn hk_fsr_get_render_size(
    this: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    output_w: u32,
    output_h: u32,
) {
    let orig: extern "win64" fn(usize, *mut u32, *mut u32, u32, u32) =
        unsafe { std::mem::transmute(ORIG_FSR_GET_RENDER_SIZE.load(Ordering::Acquire)) };
    orig(this, out_w, out_h, output_w, output_h);
    if !out_w.is_null() && !out_h.is_null() {
        apply_selection();
        let scale = LIVE_SCALE.load(Ordering::Acquire);
        if scale != 0 && output_w > 0 && output_h > 0 {
            let size = resolution::fidelityfx_render_size((output_w, output_h), f32::from_bits(scale));
            unsafe { (*out_w, *out_h) = size };
        }
        let (mut rw, mut rh) = unsafe { (*out_w, *out_h) };
        if rw > output_w && output_w > 0 {
            rw = output_w;
            unsafe { *out_w = rw };
        }
        if rh > output_h && output_h > 0 {
            rh = output_h;
            unsafe { *out_h = rh };
        }
        let sig = ((output_w as u64) << 48)
            | ((output_h as u64) << 32)
            | ((rw as u64) << 16)
            | (rh as u64);
        if LOGGED_FSR_RENDER.first_time(sig) {
            super::log(&format!(
                "ultrawide: FidelityFX FSR render_size output={output_w}x{output_h} -> render={rw}x{rh} (backend={}, quality={})",
                UpscalerBackend::from_i32(config::upscaler_backend()).name(),
                config::upscaler_quality_name(config::upscaler_quality())
            ));
        }
    }
}

fn install_upscaler_disable_patches(base: usize) {
    // 1. The title's upscaler set-up stores its scale at OWN_SCALE (+0x28f1e78); its render size and its
    //    largest render size (+0x94, which sizes the post path) both come from it. The chosen scale goes there,
    //    as `display.render_scale` does in the loader, and below 2/3 the largest scale follows it, so both sizes
    //    agree as on the console (#1990).
    let own_addr = base + OWN_SCALE_RVA;
    if let Some(cur) = sys::peek(own_addr, 10) {
        let asked = pengvin_loader::settings::settings().render_scale.map(|scale| scale.get());
        let step = own_scale_step(&cur, asked, desired_internal_scale());
        let old_s = f32::from_le_bytes([cur[6], cur[7], cur[8], cur[9]]);
        match step {
            ScaleStep::Mismatch => super::log(&format!("ultrawide: OWN_SCALE (+0x28f1e78) mismatch: {cur:02x?}")),
            ScaleStep::LoaderSet => {
                BOOT_SCALE_BITS.store(old_s.to_bits(), Ordering::Release);
                super::log(&format!(
                    "ultrawide: OWN_SCALE (+0x28f1e78) left at {old_s:.4}: display.render_scale set it"
                ));
            }
            ScaleStep::Already(want) => {
                BOOT_SCALE_BITS.store(want.to_bits(), Ordering::Release);
                super::log(&format!("ultrawide: OWN_SCALE (+0x28f1e78) already {want:.4}"));
                keep_largest_scale_at_render_scale(base, want);
            }
            ScaleStep::Write(want) => write_own_scale(base, own_addr, old_s, want),
        }
    }

    // Disable forced FSR 4K renderer 7 unless `display.upscaler` asks for FidelityFX.
    let explicit_fsr4 = crate::settings::get().display.fidelityfx().preset().is_some();
    if !explicit_fsr4 && config::upscaler_backend() != UpscalerBackend::BuiltIn as i32 {
        let pick_addr = base + RENDERER_PICK_RVA;
        if sys::peek(pick_addr, 8).as_deref() == Some(&[0xb8, 0x07, 0, 0, 0, 0x90, 0x90, 0x90]) {
            let _ = write_code_bytes(pick_addr, &[0xb8, 0x06, 0, 0, 0, 0x0f, 0x45, 0xc1]);
            super::log("ultrawide: DisableUpscaling::Full reverted forced renderer 7 -> 6 at +0x7e9421");
        }
        let mode_addr = base + FSR_MODE_RVA;
        if let Some(cur) = sys::peek(mode_addr, 14)
            && cur[0] == 0xb8
                && cur[5..14] == [0x41, 0x89, 0x86, 0x90, 0x00, 0x00, 0x00, 0xeb, 0x0a]
            {
                let _ = write_code_bytes(
                    mode_addr,
                    &[0x0f, 0xb6, 0xc0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0x84, 0xc0, 0x75, 0x0a],
                );
                let _ = write_code_bytes(
                    base + FSR_NATIVE_LOAD_RVA,
                    &[0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08],
                );
                let _ = write_code_bytes(
                    base + FSR_SCALED_LOAD_RVA,
                    &[0xc5, 0xfa, 0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03],
                );
                super::log("ultrawide: DisableUpscaling::Full restored stock FSR sizing branch at +0x28ef69a");
            }
    }

    hook_vtable_slot(
        "Upscaler::GetRenderSize",
        base + VT_UPSCALER_GET_RENDER_SIZE_SLOT_RVA,
        0,
        base + FN_UPSCALER_GET_RENDER_SIZE_RVA,
        hk_get_render_size as *const () as usize,
        &ORIG_GET_RENDER_SIZE,
    );
    hook_vtable_slot(
        "Upscaler::GetMaxRenderSize",
        base + VT_UPSCALER_GET_MAX_RENDER_SIZE_SLOT_RVA,
        0,
        base + FN_UPSCALER_GET_MAX_RENDER_SIZE_RVA,
        hk_get_max_render_size as *const () as usize,
        &ORIG_GET_MAX_RENDER_SIZE,
    );
    hook_vtable_slot(
        "FidelityFX::GetRenderSize",
        base + VT_FSR_GET_RENDER_SIZE_SLOT_RVA,
        0,
        base + FN_FSR_GET_RENDER_SIZE_RVA,
        hk_fsr_get_render_size as *const () as usize,
        &ORIG_FSR_GET_RENDER_SIZE,
    );
}

pub fn install(base: usize, cave_cursor: &mut usize) {
    GAME_BASE.store(base, Ordering::SeqCst);
    super::gameplay_fov::install(base);
    install_upscaler_disable_patches(base);

    // If vi_ultrawide already installed menu_cave at SetViewport (0x13CBCA0 -> 0xe9 ...),
    // skip our duplicate SetViewport hook so 4K-proportion submenu scaling stays intact!
    if sys::peek(base + FN_SET_VIEWPORT_RVA, 1).as_deref() == Some(&[0xe9]) {
        super::log("ultrawide: SetViewport already owned by vi_ultrawide::menu_cave -> keeping 4K submenu scaling");
    } else {
        hook_inline_n(
            "Scaleform::MovieImpl::SetViewport",
            base + FN_SET_VIEWPORT_RVA,
            &[0x56, 0x57, 0x48, 0x83, 0xec, 0x68],
            hk_set_viewport as *const () as usize,
            &ORIG_SET_VIEWPORT,
            cave_cursor,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type SizeQuery = unsafe extern "win64" fn(usize, *mut u32, *mut u32, u32, u32);

    /// Stands in for the title's size query; `this` divides the output into the render size.
    unsafe extern "win64" fn title_size(this: usize, w: *mut u32, h: *mut u32, output_w: u32, output_h: u32) {
        unsafe {
            *w = output_w / this as u32;
            *h = output_h / this as u32;
        }
    }

    fn query_the_patched_slots_at_native() {
        use pengvin_gpu::d3d12x::discard_zero::sizes;
        let logs = tempfile::tempdir().expect("a temporary folder");
        let _ = super::super::DATA_DIR.set(logs.path().to_path_buf());
        let mut settings = crate::settings::Settings::default();
        settings.display.upscaler = pengvin_loader::resolution::Upscaler::Off;
        crate::settings::install(&settings, &crate::settings::Decided::outside_a_run(&settings.experiments));

        // Only the two vtable slots hold what the boot patch expects; the zeroed rest matches no code site.
        let mut image = vec![0u64; VT_UPSCALER_GET_MAX_RENDER_SIZE_SLOT_RVA / 8 + 1];
        let base = image.as_mut_ptr() as usize;
        let largest = VT_UPSCALER_GET_MAX_RENDER_SIZE_SLOT_RVA;
        let scene = VT_UPSCALER_GET_RENDER_SIZE_SLOT_RVA;
        for (slot, function) in [(scene, FN_UPSCALER_GET_RENDER_SIZE_RVA), (largest, FN_UPSCALER_GET_MAX_RENDER_SIZE_RVA)] {
            unsafe { ((base + slot) as *mut usize).write(base + function) };
        }
        install_upscaler_disable_patches(base);
        let title = title_size as *const () as usize;
        ORIG_GET_RENDER_SIZE.store(title, Ordering::Release);
        ORIG_GET_MAX_RENDER_SIZE.store(title, Ordering::Release);
        crate::pengvin_menu::native_extent::output_applied(Some((3840, 2160)));

        let unknown = ((0, 0), (0, 0));
        let native = ((3840, 2160), (3840, 2160));
        let steps = [
            ("the largest-size query", largest, 1, (3840, 2160), unknown),
            ("another output before the scene's", scene, 1, (1920, 1080), unknown),
            ("the scene's output", scene, 1, (3840, 2160), native),
            ("another output keeps the sizes", scene, 1, (2560, 1440), native),
            ("a smaller render size forgets them", scene, 2, (3840, 2160), unknown),
        ];
        for (step, slot, this, (output_w, output_h), want) in steps {
            let query: SizeQuery = unsafe { std::mem::transmute(((base + slot) as *const usize).read_volatile()) };
            let (mut w, mut h) = (0, 0);
            unsafe { query(this, &mut w, &mut h, output_w, output_h) };
            assert_eq!((w, h), (output_w / this as u32, output_h / this as u32), "{step}: the title's answer");
            assert_eq!(sizes(), want, "{step}: the discard table's render and output sizes");
        }
    }

    #[test]
    fn native_rendering_names_the_discard_tables_sizes_through_the_titles_size_query() {
        const NAME: &str = "pengvin_menu::ultrawide::tests::native_rendering_names_the_discard_tables_sizes_through_the_titles_size_query";
        const CHILD: &str = "own-process";
        // A child that ran no test also exits 0.
        const RAN: i32 = 42;
        // Settings and the discard sizes are process-wide, so the queries run in a process of their own.
        if std::env::args().any(|a| a == CHILD) {
            query_the_patched_slots_at_native();
            std::process::exit(RAN);
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture", "--test-threads=1", CHILD])
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(RAN), "{}\n{text}", out.status);
    }

    #[test]
    fn an_upscaler_switches_live_unless_fsr_is_unserved_or_the_pools_are_too_small() {
        use UpscalerBackend as B;
        // (AMD's DLL served, pools sized for a scaled FSR render, picked, quality, live)
        let cases = [
            (true, false, B::Native, 0, true),
            (false, false, B::BuiltIn, 3, true),
            (true, false, B::Fsr4, 0, true),
            (true, false, B::Fsr3, 4, true),
            (false, false, B::Fsr4, 2, false),
            (true, true, B::Fsr4, 2, true),
            (true, true, B::Fsr3, 5, true),
            (true, true, B::Fsr4, 0, false),
            (true, true, B::Native, 0, false),
            (true, true, B::BuiltIn, 4, false),
        ];
        for (served, small, picked, quality, live) in cases {
            assert_eq!(upscaler_swaps_live(served, small, picked as i32, quality), live, "served={served} small={small} {picked:?} q{quality}");
        }
        assert_eq!(super::super::shared::quality_of(0), pengvin_loader::resolution::Fsr4Preset::NativeAA, "quality 0 is the full-size one");
    }

    #[test]
    fn own_scale_code_at_two_thirds_is_the_titles_own_bytes() {
        assert_eq!(own_scale_code(2.0 / 3.0), [0xc7, 0x81, 0x90, 0, 0, 0, 0xab, 0xaa, 0x2a, 0x3f]);
        assert_eq!(own_scale_code(1.0), [0xc7, 0x81, 0x90, 0, 0, 0, 0x00, 0x00, 0x80, 0x3f]);
    }

    #[test]
    fn the_boot_patch_writes_an_asked_scale_the_loader_left_alone() {
        let stock = own_scale_code(2.0 / 3.0);
        let native = own_scale_code(1.0);
        let cases: [(&str, [u8; 10], Option<f32>, f32, ScaleStep); 6] = [
            ("off on an ultrawide output: the loader skipped it", stock, Some(1.0), 0.5, ScaleStep::Write(1.0)),
            ("render_scale the loader wrote", own_scale_code(0.75), Some(0.75), 1.0, ScaleStep::LoaderSet),
            ("off the loader wrote", native, Some(1.0), 0.5, ScaleStep::LoaderSet),
            ("nothing asked: the menu's own scale", stock, None, 1.0, ScaleStep::Write(1.0)),
            ("nothing asked, already there", native, None, 1.0, ScaleStep::Already(1.0)),
            ("another build", [0u8; 10], Some(1.0), 1.0, ScaleStep::Mismatch),
        ];
        for (case, cur, asked, desired, want) in cases {
            assert_eq!(own_scale_step(&cur, asked, desired), want, "{case}");
        }
    }

    #[test]
    fn the_builtin_upscaler_takes_its_quality_and_every_other_backend_renders_native() {
        let builtin = UpscalerBackend::BuiltIn as i32;
        assert_eq!(internal_scale(builtin, 2), 2.0 / 3.0);
        assert_eq!(internal_scale(builtin, 0), 1.0);
        assert_eq!(internal_scale(builtin, 5), 0.5);
        assert_eq!(internal_scale(UpscalerBackend::Native as i32, 2), 1.0);
        assert_eq!(internal_scale(UpscalerBackend::Fsr4 as i32, 4), 1.0);
    }

    #[test]
    fn only_the_scenes_sizes_reach_the_discard_table_when_no_fidelityfx_dispatch_publishes_them() {
        let boot = |upscaler: UpscalerBackend, quality: i32, sized: bool, (rx, ry): (u32, u32)| {
            Some(super::super::BootAppliedState {
                upscaler: upscaler as i32,
                fsr_missing: false,
                quality,
                aspect: 0,
                rx,
                ry,
                sized,
                aspect_override: None,
                use_vi_ultrawide: false,
                hud_scale: 1.0,
                native_pool: true,
            })
        };
        let (uhd, qhd, wide) = ((3840, 2160), (2560, 1440), (5120, 1440));
        let (title, fsr4, native, quality) = (UpscalerBackend::BuiltIn, UpscalerBackend::Fsr4, 0, 2);
        let cases = [
            ("no boot state", None, uhd, uhd, false),
            ("4K", boot(title, quality, true, uhd), (2560, 1440), uhd, true),
            ("1440p", boot(title, quality, true, qhd), (1706, 960), qhd, true),
            ("1440p, the title's 4K UI", boot(title, quality, true, qhd), uhd, uhd, false),
            ("ultrawide, the title's 4K UI", boot(title, quality, true, wide), uhd, uhd, false),
            ("the title's modes run at 4K", boot(title, quality, false, qhd), uhd, uhd, true),
            ("the title's modes, another size", boot(title, quality, false, qhd), qhd, qhd, false),
            ("FSR 4 quality: its dispatch publishes", boot(fsr4, quality, true, uhd), (2560, 1440), uhd, false),
            ("FSR 3 quality: its dispatch publishes", boot(UpscalerBackend::Fsr3, quality, true, uhd), (2560, 1440), uhd, false),
            ("off booted", boot(UpscalerBackend::Native, native, true, uhd), uhd, uhd, false),
            ("FSR 4 Native AA", boot(fsr4, native, true, qhd), qhd, qhd, true),
            ("DLSS Native AA", boot(UpscalerBackend::Dlss, native, true, uhd), uhd, uhd, true),
            ("FSR 4 Native AA, the title's 4K UI", boot(fsr4, native, true, qhd), uhd, uhd, false),
            ("FSR 4 Native AA, a smaller render", boot(fsr4, native, true, qhd), (1706, 960), qhd, false),
            ("FSR 4 Native AA, a wide width in whole tiles", boot(fsr4, native, true, (5160, 2160)), (5152, 2160), (5160, 2160), true),
        ];
        for (case, state, render, output, want) in cases {
            assert_eq!(publishes_scene_sizes(state, render, output), want, "{case}");
        }
    }

    #[test]
    fn only_qualities_below_the_titles_two_thirds_change_its_largest_scale() {
        let builtin = UpscalerBackend::BuiltIn as i32;
        // Native, Ultra Quality and Quality (the title's own 2/3) keep the stock `max`.
        for quality in [0, 1, 2] {
            assert!(!needs_largest_scale_copy(internal_scale(builtin, quality)), "quality {quality}");
        }
        // Balanced, Performance and Ultra Performance render below 2/3: the largest scale must follow.
        for quality in [3, 4, 5] {
            assert!(needs_largest_scale_copy(internal_scale(builtin, quality)), "quality {quality}");
        }
        assert!(!needs_largest_scale_copy(internal_scale(UpscalerBackend::Native as i32, 4)));
    }

    #[test]
    fn two_answers_asked_for_in_turn_are_each_new_once() {
        let logged = LoggedOnce::new();
        let (uhd, qhd) = (0x0f00_0870_0f00_0870_u64, 0x0a00_05a0_0a00_05a0_u64);
        let asked = [uhd, qhd, uhd, qhd, uhd, qhd];
        let new: Vec<bool> = asked.into_iter().map(|sig| logged.first_time(sig)).collect();
        assert_eq!(new, [true, true, false, false, false, false]);
    }

    #[test]
    fn zero_and_an_answer_past_the_last_slot_are_never_new() {
        let logged = LoggedOnce::new();
        assert!(!logged.first_time(0), "0 is the free slot's mark, never an answer");
        for sig in 1..=LOGGED_SLOTS as u64 {
            assert!(logged.first_time(sig), "answer {sig} has a slot");
        }
        let ninth = LOGGED_SLOTS as u64 + 1;
        assert!(!logged.first_time(ninth), "no slot is left: it is not logged");
        assert!(!logged.first_time(ninth), "and not on a later call either");
        assert!(!logged.first_time(1), "the answers that have a slot stay known");
    }

    #[test]
    fn scaled_builtin_taau_at_4k_blocks_live_native_switch_when_boot_pool_is_smaller() {
        let mk = |upscaler: UpscalerBackend, quality: i32, (rx, ry): (u32, u32), native_pool: bool| {
            super::super::BootAppliedState {
                upscaler: upscaler as i32,
                fsr_missing: false,
                quality,
                aspect: 0,
                rx,
                ry,
                sized: true,
                aspect_override: None,
                use_vi_ultrawide: false,
                hud_scale: 1.0,
                native_pool,
            }
        };
        // 4K + Built-in TAAU Performance (0.5x -> 1080p) + Ultra overrides: boot pool is 3,840 MiB,
        // native needs 5,888 MiB, so live switch to Off/Native must be deferred to restart.
        let st = mk(UpscalerBackend::BuiltIn, 4, (3840, 2160), false);
        assert!(boot_small_pool(st, true));
        assert!(!upscaler_swaps_live(false, boot_small_pool(st, true), UpscalerBackend::Native as i32, 0));

        // Same at 1440p: both boot and native need 3,840 MiB, so live switch is still safe.
        let qhd = mk(UpscalerBackend::BuiltIn, 4, (2560, 1440), false);
        assert!(!boot_small_pool(qhd, true));

        // 4K + Built-in TAAU Native: booted with native_pool=true.
        let native_boot = mk(UpscalerBackend::BuiltIn, 0, (3840, 2160), true);
        assert!(!boot_small_pool(native_boot, true));
    }

    #[test]
    fn series_s_live_switch_blocks_only_when_boot_kept_stock_pool() {
        let mk = |upscaler: UpscalerBackend, quality: i32, (rx, ry): (u32, u32)| {
            super::super::BootAppliedState {
                upscaler: upscaler as i32,
                fsr_missing: false,
                quality,
                aspect: 0,
                rx,
                ry,
                sized: true,
                aspect_override: None,
                use_vi_ultrawide: false,
                hud_scale: 1.0,
                native_pool: true,
            }
        };
        let cases = [
            // Booted 1080p FSR4 Quality (1280x720 -> stock 1,277 MiB pool 2):
            ("1080p_quality_to_balanced", mk(UpscalerBackend::Fsr4, 2, (1920, 1080)), false, UpscalerBackend::Fsr4, 3, false),
            ("1080p_quality_to_ultra_quality", mk(UpscalerBackend::Fsr4, 2, (1920, 1080)), false, UpscalerBackend::Fsr4, 1, true),
            ("1080p_quality_to_native", mk(UpscalerBackend::Fsr4, 2, (1920, 1080)), false, UpscalerBackend::Fsr4, 0, true),
            ("1080p_quality_to_off", mk(UpscalerBackend::Fsr4, 2, (1920, 1080)), false, UpscalerBackend::Native, 0, true),
            // Booted 1080p FSR4 Ultra Quality (1476x830 -> 2,199 MiB pool 2): live switch to Native is safe.
            ("1080p_ultra_quality_to_native", mk(UpscalerBackend::Fsr4, 1, (1920, 1080)), false, UpscalerBackend::Fsr4, 0, false),
            // Booted 1080p Quality with graphics above Series S (2,199 MiB pool 2): live switch is safe.
            ("1080p_quality_heavy_to_native", mk(UpscalerBackend::Fsr4, 2, (1920, 1080)), true, UpscalerBackend::Fsr4, 0, false),
            // Booted 1440p Performance (output > 1080p -> 2,199 MiB pool 2): live switch is safe.
            ("1440p_perf_to_native", mk(UpscalerBackend::Fsr4, 4, (2560, 1440)), false, UpscalerBackend::Fsr4, 0, false),
        ];
        for (name, st, s_heavy, picked, quality, want) in cases {
            assert_eq!(series_s_live_outgrows_pool(st, s_heavy, picked as i32, quality), want, "case {name}");
        }
    }
}
