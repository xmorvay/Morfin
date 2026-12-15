//! AMD Anti-Lag 2: the Radeon driver holds the title's update thread at the
//! start of a game tick until the card can take the frame that tick makes,
//! so the frame's input is read as late as it can be. AMD's counterpart of
//! Reflex ([`crate::reflex`]), and called at the same places:
//!
//! - [`tick`] just before the game tick reads the pads (`reflex::tick_begin`):
//!   the driver's delay.
//! - [`end_of_frame`] where the title presents (`reflex::present_begin`),
//!   after the frame's work is submitted: a frame generation marker.
//! - [`frame_type`] before each of the layer's frame generation presents
//!   (`crate::dlssfg`): whether the picture is a generated one.
//!
//! The interface is the driver's own (`amdxc64.dll`'s
//! `AmdExtD3DCreateInterface`, `IAmdExtAntiLagApi`), as AMD's Anti-Lag 2 SDK
//! (`ffx_antilag2_dx12.h`, MIT, GPUOpen-LibrariesAndSDKs/AntiLag2-SDK) uses
//! it; the structures and numbers below are that header's. Only on an AMD
//! host, and asked for by the `anti_lag` option (`MORFIN_ANTI_LAG`, default
//! on): what is asked is given to the driver at the next tick.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows::core::{GUID, HRESULT, Interface, s};

/// `IAmdExtAntiLagApi`'s IID.
const IID_ANTI_LAG: GUID = GUID::from_u128(0x44085fbe_e839_40c5_bf38_0ebc5ab4d0a6);

/// `APIData_v1`: the mode (1 on, 2 off) and a frame rate limit (0 none).
#[repr(C)]
struct ApiDataV1 {
    size: u32,
    version: u32,
    mode: u32,
    control: *const u8,
    control_len: u32,
    max_fps: u32,
}

/// `APIData_v2`: the frame generation markers.
#[repr(C)]
struct ApiDataV2 {
    size: u32,
    version: u32,
    flags: u32,
    frame: u64,
    reserved: [u64; 19],
}

const _: () = assert!(size_of::<ApiDataV1>() == 32 && size_of::<ApiDataV2>() == 176);

/// `APIData_v2::Flags` bits.
const SIGNAL_FG_FRAME_TYPE: u32 = 1 << 2;
const IS_INTERPOLATED_FRAME: u32 = 1 << 3;
const SIGNAL_END_OF_FRAME: u32 = 1 << 5;

/// The interface's vtable: IUnknown's three, then `UpdateAntiLagState`.
#[repr(C)]
struct Vtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    update: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

/// The driver's interface (kept for the process: the host device is too).
struct Api(*mut c_void);
// SAFETY: a driver COM object the SDK calls from the update, render and
// present threads alike.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

impl Api {
    fn update(&self, data: *mut c_void) -> HRESULT {
        // SAFETY: a live IAmdExtAntiLagApi and a structure of the version it
        // names, or null (the delay).
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, data)
        }
    }
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// Asked for (0 off, 1 on), given to the driver (`NONE` before the first),
/// and whether the driver took it.
static WANTED: AtomicU8 = AtomicU8::new(1);
static GIVEN: AtomicU8 = AtomicU8::new(NONE);
static ACTIVE: AtomicBool = AtomicBool::new(false);
const NONE: u8 = u8::MAX;

static DELAYS: AtomicU64 = AtomicU64::new(0);
static DELAYED_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Asks for Anti-Lag 2 on or off, from any thread at any time.
pub fn set(on: bool) {
    WANTED.store(u8::from(on), Relaxed);
}

/// For the settings menu: how it stands now.
pub fn status() -> String {
    let wanted = WANTED.load(Relaxed);
    if wanted == 0 {
        return String::new();
    }
    if !morfin_shader::emit::host_is_amd() {
        return "AMD Radeon cards only.".to_owned();
    }
    if crate::xefg::on() {
        return "Paused while XeSS frame generation uses Intel XeLL.".to_owned();
    }
    if crate::dlssfg::running().is_some() && !with_fg() {
        return "Paused while frame generation runs.".to_owned();
    }
    if GIVEN.load(Relaxed) != wanted {
        return "Given to the driver at the title's next frame.".to_owned();
    }
    match API.get() {
        Some(Err(why)) => format!("Not there: {why}."),
        _ if !ACTIVE.load(Relaxed) => "The driver refused it.".to_owned(),
        _ => String::new(),
    }
}

fn load() -> Result<Api, String> {
    let host = crate::host::host().ok_or("no host device")?;
    // SAFETY: a module the D3D12 runtime has loaded for an AMD device.
    let module: HMODULE = unsafe { GetModuleHandleA(s!("amdxc64.dll")) }
        .map_err(|_| "amdxc64.dll is not loaded (not AMD's driver)".to_owned())?;
    // SAFETY: the driver's export, with the SDK's signature.
    let create = unsafe { GetProcAddress(module, s!("AmdExtD3DCreateInterface")) }
        .ok_or("the driver has no AmdExtD3DCreateInterface (update the AMD driver)")?;
    type Create = unsafe extern "C" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
    // SAFETY: as the SDK declares it.
    let create: Create = unsafe { std::mem::transmute(create) };
    let mut api: *mut c_void = std::ptr::null_mut();
    // SAFETY: the host device as the outer object, our out pointer.
    let hr = unsafe { create(host.device.as_raw(), &IID_ANTI_LAG, &mut api) };
    if hr.is_err() || api.is_null() {
        return Err(format!(
            "the driver has no Anti-Lag 2 ({hr:?}; Adrenalin 24.x or newer has it)"
        ));
    }
    let api = Api(api);
    // Off to begin with, as the SDK's Initialize does.
    let hr = api.update(&mut v1(false) as *mut ApiDataV1 as *mut c_void);
    if hr.is_err() {
        // SAFETY: the reference the driver gave us.
        unsafe {
            let vtbl = *(api.0 as *const *const Vtbl);
            ((*vtbl).release)(api.0);
        }
        return Err(format!("the driver refused Anti-Lag 2 ({hr:?})"));
    }
    Ok(api)
}

fn v1(on: bool) -> ApiDataV1 {
    ApiDataV1 {
        size: size_of::<ApiDataV1>() as u32,
        version: 1,
        mode: if on { 1 } else { 2 },
        control: std::ptr::null(),
        control_len: 0,
        max_fps: 0,
    }
}

/// The interface while Anti-Lag 2 is on; a change of what is asked for is
/// given to the driver first.
fn api() -> Option<&'static Api> {
    let wanted = wanted_now();
    if GIVEN.load(Relaxed) != wanted {
        give(wanted);
    }
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    API.get()?.as_ref().ok()
}

/// What is asked for, but off while XeSS frame generation runs Intel's XeLL
/// pacer (two limiters on one frame; Reflex pauses there too).
fn wanted_now() -> u8 {
    let wanted = WANTED.load(Relaxed);
    if wanted != 0 && crate::xefg::on() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!("Anti-Lag 2: paused while XeSS frame generation uses Intel XeLL");
        }
        return 0;
    }
    // And while the layer's own frame generation runs: with it, the driver's
    // delay held every frame about 200 ms (5 fps) on RX 9070 cards
    // (MORFIN_ANTILAG_WITH_FG=1 keeps both, for testing).
    if wanted != 0 && crate::dlssfg::running().is_some() && !with_fg() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!("Anti-Lag 2: paused while frame generation runs");
        }
        return 0;
    }
    wanted
}

fn with_fg() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MORFIN_ANTILAG_WITH_FG").is_some_and(|v| v == "1"))
}

#[cold]
fn give(wanted: u8) {
    static GIVING: Mutex<()> = Mutex::new(());
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Relaxed) == wanted {
        return;
    }
    let on = wanted != 0;
    // Never looked for on another vendor's card, nor while it stays off.
    let api = if on && morfin_shader::emit::host_is_amd() {
        Some(API.get_or_init(load))
    } else {
        API.get()
    };
    let active = match api {
        None => false,
        Some(Err(why)) => {
            if on {
                tracing::info!("Anti-Lag 2: not available: {why}");
            }
            false
        }
        Some(Ok(api)) => {
            let hr = api.update(&mut v1(on) as *mut ApiDataV1 as *mut c_void);
            if hr.is_err() {
                tracing::warn!(?hr, "Anti-Lag 2: the driver refused the mode");
                false
            } else {
                tracing::info!(
                    on,
                    "Anti-Lag 2: {}",
                    if on {
                        "on; the update thread waits before each game tick for as long as the driver says"
                    } else {
                        "off"
                    }
                );
                on
            }
        }
    };
    ACTIVE.store(active, Relaxed);
    GIVEN.store(wanted, Relaxed);
}

/// The title's update thread is about to run a game tick (and read the
/// pads): the driver's delay.
pub(crate) fn tick() {
    let Some(api) = api() else { return };
    let _zone = morfin_tracy::zone!("Anti-Lag 2: the driver's delay before the game tick");
    let before = std::time::Instant::now();
    let hr = api.update(std::ptr::null_mut());
    // S_OK and S_FALSE are both fine (the SDK's Update).
    if hr.is_err() {
        REFUSED.fetch_add(1, Relaxed);
    }
    let waited = before.elapsed().as_micros() as u64;
    DELAYS.fetch_add(1, Relaxed);
    DELAYED_US.fetch_add(waited, Relaxed);
    LONGEST_US.fetch_max(waited, Relaxed);
}

fn mark(flags: u32) {
    let Some(api) = api() else { return };
    let mut data = ApiDataV2 {
        size: size_of::<ApiDataV2>() as u32,
        version: 2,
        flags,
        frame: 0,
        reserved: [0; 19],
    };
    if api
        .update(&mut data as *mut ApiDataV2 as *mut c_void)
        .is_err()
    {
        REFUSED.fetch_add(1, Relaxed);
    }
}

/// The title presents: its frame's work has been submitted (the SDK's
/// `MarkEndOfFrameRendering`; needed with frame generation, harmless without).
pub(crate) fn end_of_frame() {
    mark(SIGNAL_END_OF_FRAME);
}

/// Just before one of frame generation's presents: whether its picture is a
/// generated one (the SDK's `SetFrameGenFrameType`).
pub(crate) fn frame_type(generated: bool) {
    mark(SIGNAL_FG_FRAME_TYPE | if generated { IS_INTERPOLATED_FRAME } else { 0 });
}

/// The log's line of what was counted since the last, while it is on.
pub(crate) fn line() {
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let delays = DELAYS.swap(0, Relaxed);
    tracing::debug!(
        "Anti-Lag 2 since the last line: {} delays before a game tick, {:.1} ms on average, the longest {:.1} ms; calls refused {}",
        delays,
        DELAYED_US.swap(0, Relaxed) as f64 / 1e3 / delays.max(1) as f64,
        LONGEST_US.swap(0, Relaxed) as f64 / 1e3,
        REFUSED.swap(0, Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_are_the_sdk_bitfields() {
        // unused0, unused1, signalFgFrameType, isInterpolatedFrame,
        // signalGetUserInputIdx, signalEndOfFrameIdx: bits 0..5.
        assert_eq!(SIGNAL_FG_FRAME_TYPE, 4);
        assert_eq!(IS_INTERPOLATED_FRAME, 8);
        assert_eq!(SIGNAL_END_OF_FRAME, 32);
        assert_eq!(std::mem::offset_of!(ApiDataV2, frame), 16);
        assert_eq!(std::mem::offset_of!(ApiDataV1, control), 16);
    }
}
