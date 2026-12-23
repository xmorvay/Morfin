//! per-camera field of view on the title's gameplay cameras, in horizontal degrees at 16:9.
//!
//! the title's modular gameplay cameras each end their frame in a finalize routine that computes the vertical field
//! of view in degrees, clamps it and stores it at `cam + 0x70` (with the 0.05 near clip at `cam + 0x74`). there are
//! three of them, one per camera class, each the only pointer to its routine in the image (one vtable slot):
//!
//! | class vtable | slot | finalize    | what it is                                                        |
//! |--------------|------|-------------|-------------------------------------------------------------------|
//! | +0x65b5f10   | 25   | +0x420c260  | first-person modular camera (the routine morfin hooks)                 |
//! | +0x65b60b0   | 32   | +0x0fbcc20  | modular third-person camera, FOV from focal length at cam+0x4970     |
//! | +0x63d96d0   | 32   | +0x3222d50  | derived from +0x65b60b0 (its ctor runs the base ctor), same FOV path |
//!
//! each slot is pointed at a wrapper that calls the title's routine and then, when the row for that camera is not
//! "Game default", rewrites `cam + 0x70` with [`remap`]. a slot is only patched when it still points at the routine
//! and the routine starts with the bytes this build has. scripted shots (cutscenes, the character mirror) use the
//! lens routine (+0x4163180) of the older camera library, which is left stock.
//!
//! **Rows.** Four rows ([`Cam`]): third person on foot / in a vehicle, first person on foot / in a vehicle. each holds
//! a horizontal FOV at 16:9 in degrees (60 to 130 in [`STEP_DEG`] steps), or 0 for "Game default", which writes
//! nothing at all. a camera's hipfire view is mapped exactly to the row's degrees; every other FOV the title gives
//! that camera (aim, scope, sprint and speed kicks) keeps its `tan(vfov / 2)` ratio to hipfire.
//!
//! **Hipfire baseline.** First person: the camera's FOV multiplier (`cam + 0x4464`, about 1.0) and zoom
//! (`cam + 0x1B20`, at least 0.96) mark an unzoomed frame (the test morfin uses); its FOV is kept as hipfire. third
//! person has no such signal known, so [`Dwell`] keeps the FOV the camera spends the most time at while it holds
//! still for at least a second (35° to 95° vertical; aiming, at about 33°, never counts). the on-foot camera starts
//! from the 49.55° measured in play. until a baseline is known the current FOV counts as hipfire.
//!
//! **Foot or vehicle.** A thread reads the local player's vehicle component 20 times a second ([`context`]: the
//! seat read larp ported from Darner for this build, `LOCAL_PLAYER` +0xab56e38, ped components 0x47 / 0x46). every
//! routine takes the vehicle rows while the player is in a vehicle; each change of context is logged.
//!
//! the routines read only `rcx` (the camera) and return a bool in `al`; the wrapper passes all four integer argument
//! registers through and returns `rax` untouched.

#![allow(unsafe_code)]

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::Instant;

use morfin_probe::Mutex;

use super::config;
use super::hook::hook_vtable_slot;
use super::sys;

/// offset of the vertical FOV (degrees, f32) on every camera.
const VFOV_AT: usize = 0x70;
/// first-person camera: FOV multiplier (about 1.0 unzoomed) and horizontal zoom look scale (about 1.0 unzoomed).
const FP_FOV_MULT_AT: usize = 0x4464;
const FP_ZOOM_X_AT: usize = 0x1B20;
/// the title clamps every camera FOV to this range; so do we.
const MIN_VFOV: f32 = 1.0;
const MAX_VFOV: f32 = 130.0;
/// a hipfire baseline is a vertical FOV in this range.
const HIP_MIN: f32 = 35.0;
const HIP_MAX: f32 = 95.0;
/// the on-foot third-person camera's hipfire vertical FOV, measured in play (2026-12-14).
pub const THIRD_FOOT_STOCK_VFOV: f32 = 49.55;
/// the first-person camera's vertical FOV, from one reading in play (104.98° at the old 2.00x scale): about 54°.
/// only used to carry an old Player FOV Scale over; the live baseline comes from the camera itself.
const FIRST_STOCK_VFOV: f32 = 54.0;

/// the rows' range, in horizontal degrees at 16:9; 0 is "Game default".
pub const MIN_DEG: u32 = 60;
pub const MAX_DEG: u32 = 130;
pub const STEP_DEG: u32 = 2;
/// stepper positions: "Game default", then MIN_DEG..=MAX_DEG.
pub const OPTIONS: usize = 1 + ((MAX_DEG - MIN_DEG) / STEP_DEG) as usize + 1;

/// the four FOV rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cam {
    ThirdFoot = 0,
    ThirdVehicle = 1,
    FirstFoot = 2,
    FirstVehicle = 3,
}

impl Cam {
    pub const ALL: [Cam; 4] = [Cam::ThirdFoot, Cam::ThirdVehicle, Cam::FirstFoot, Cam::FirstVehicle];

    /// the row's title on the page.
    pub fn title(self) -> &'static str {
        match self {
            Cam::ThirdFoot => "Third-Person FOV on Foot",
            Cam::ThirdVehicle => "Third-Person FOV in Vehicles",
            Cam::FirstFoot => "First-Person FOV on Foot",
            Cam::FirstVehicle => "First-Person FOV in Vehicles",
        }
    }

    /// the key the old pengvin-menu.ini kept this camera under, which the move to config.toml reads.
    pub fn key(self) -> &'static str {
        match self {
            Cam::ThirdFoot => "fov_third_person_foot",
            Cam::ThirdVehicle => "fov_third_person_vehicle",
            Cam::FirstFoot => "fov_first_person_foot",
            Cam::FirstVehicle => "fov_first_person_vehicle",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Cam::ThirdFoot => "3p-foot",
            Cam::ThirdVehicle => "3p-vehicle",
            Cam::FirstFoot => "1p-foot",
            Cam::FirstVehicle => "1p-vehicle",
        }
    }
}

// ---- degrees, stepper positions and the remap (pure) ----

/// `deg` on the rows' grid: 0 stays "Game default", anything else lands on a step inside MIN_DEG..=MAX_DEG.
pub fn snap_degrees(deg: u32) -> u32 {
    if deg == 0 {
        return 0;
    }
    let d = deg.clamp(MIN_DEG, MAX_DEG);
    MIN_DEG + ((d - MIN_DEG + STEP_DEG / 2) / STEP_DEG) * STEP_DEG
}

/// the degrees at stepper position `index` (0 = "Game default").
pub fn degrees_of_index(index: i32) -> u32 {
    if index <= 0 {
        return 0;
    }
    (MIN_DEG + (index as u32 - 1) * STEP_DEG).min(MAX_DEG)
}

/// the stepper position of `deg` (0 = "Game default").
pub fn index_of_degrees(deg: u32) -> i32 {
    match snap_degrees(deg) {
        0 => 0,
        d => ((d - MIN_DEG) / STEP_DEG) as i32 + 1,
    }
}

/// vertical FOV for a horizontal FOV at 16:9 (both in degrees).
pub fn hfov_to_vfov(hfov: f32) -> f32 {
    ((hfov * 0.5).to_radians().tan() * (9.0 / 16.0)).atan().to_degrees() * 2.0
}

/// horizontal FOV at 16:9 for a vertical FOV (both in degrees).
pub fn vfov_to_hfov(vfov: f32) -> f32 {
    ((vfov * 0.5).to_radians().tan() * (16.0 / 9.0)).atan().to_degrees() * 2.0
}

fn tan_half(v: f32) -> f32 {
    (v * 0.5).to_radians().tan()
}

/// the FOV to store for a camera the title gave `vfov`, whose hipfire is `hip`, with the row at `target_deg`
/// (horizontal at 16:9). `None` writes nothing: the row is at "Game default" (0), or the title's value is outside
/// its own range. hipfire lands exactly on the target; any other FOV keeps its `tan` ratio to hipfire.
pub fn remap(vfov: f32, hip: f32, target_deg: u32) -> Option<f32> {
    if target_deg == 0 || !vfov.is_finite() || !(MIN_VFOV..=MAX_VFOV).contains(&vfov) {
        return None;
    }
    let hip = if hip.is_finite() && (MIN_VFOV..=MAX_VFOV).contains(&hip) { hip } else { vfov };
    let target = hfov_to_vfov(snap_degrees(target_deg) as f32);
    let ratio = (tan_half(vfov) / tan_half(hip).max(1e-4)).clamp(1.0 / 16.0, 2.0);
    Some(((tan_half(target) * ratio).atan().to_degrees() * 2.0).clamp(MIN_VFOV, MAX_VFOV))
}

/// which row a routine's camera takes: routine 0 is first person, 1 and 2 third person.
pub fn route(routine: usize, in_vehicle: bool) -> Cam {
    match (routine == 0, in_vehicle) {
        (true, false) => Cam::FirstFoot,
        (true, true) => Cam::FirstVehicle,
        (false, false) => Cam::ThirdFoot,
        (false, true) => Cam::ThirdVehicle,
    }
}

/// the degrees an old Player FOV Scale `k` gave a camera whose stock vertical FOV is `stock` (the old tan-space
/// scale, reference 50° vertical), on the rows' grid; 0 when the scale was 1.00.
fn degrees_of_old_scale(stock: f32, k: f32) -> u32 {
    if !k.is_finite() || (k - 1.0).abs() < 1e-3 {
        return 0;
    }
    const REF: f32 = 50.0;
    let k = k.clamp(0.5, 2.0);
    let factor = tan_half((REF * k).clamp(MIN_VFOV, MAX_VFOV)) / tan_half(REF);
    let v = ((tan_half(stock) * factor).atan().to_degrees() * 2.0).clamp(MIN_VFOV, MAX_VFOV);
    snap_degrees(vfov_to_hfov(v).round() as u32)
}

/// pengvin-menu.ini's old `fov_scale` as the on-foot rows: (third person, first person) degrees.
pub fn migrate_old_scale(k: f32) -> (u32, u32) {
    (degrees_of_old_scale(THIRD_FOOT_STOCK_VFOV, k), degrees_of_old_scale(FIRST_STOCK_VFOV, k))
}

/// the hipfire baseline of a camera without an unzoomed signal: the vertical FOV it spends the most time at while
/// holding still for at least [`Dwell::SETTLE`] seconds, within [`HIP_MIN`]..=[`HIP_MAX`]. aim (narrower) and
/// sprint (wider) plateaus are shorter than the time spent at hipfire, so they lose; a seed is used until a plateau
/// has been held for a second.
#[derive(Debug, Clone, Copy)]
pub struct Dwell {
    seed: Option<f32>,
    run_v: f32,
    run_since: f64,
    last: f64,
    /// (vertical FOV, seconds held there).
    seen: [(f32, f32); 4],
}

impl Dwell {
    const SETTLE: f64 = 1.0;
    /// two frames' FOVs this close are the same plateau.
    const STILL: f32 = 0.05;
    /// plateaus this close are the same one.
    const SAME: f32 = 0.25;
    /// credit stops here, so a new hipfire (a title option, a patch) takes over within two minutes.
    const CAP: f32 = 120.0;

    pub const fn new(seed: Option<f32>) -> Self {
        Dwell { seed, run_v: f32::NAN, run_since: 0.0, last: 0.0, seen: [(0.0, 0.0); 4] }
    }

    pub fn observe(&mut self, v: f32, now: f64) {
        let dt = (now - self.last).clamp(0.0, 0.25) as f32;
        self.last = now;
        if !v.is_finite() || (v - self.run_v).abs() > Self::STILL || self.run_v.is_nan() {
            self.run_v = v;
            self.run_since = now;
            return;
        }
        if now - self.run_since < Self::SETTLE || !(HIP_MIN..=HIP_MAX).contains(&v) {
            return;
        }
        if let Some(slot) = self.seen.iter_mut().find(|s| s.1 > 0.0 && (s.0 - v).abs() < Self::SAME) {
            slot.0 = v;
            slot.1 = (slot.1 + dt).min(Self::CAP);
        } else if let Some(slot) =
            self.seen.iter_mut().min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        {
            *slot = (v, dt);
        }
    }

    /// the baseline: the plateau held longest (once one has a second), else the seed.
    pub fn hip(&self) -> Option<f32> {
        self.seen
            .iter()
            .filter(|s| s.1 >= Self::SETTLE as f32)
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|s| s.0)
            .or(self.seed)
    }
}

/// whether a first-person frame is unzoomed hipfire (the test morfin uses on the multiplier and zoom).
pub fn first_person_unzoomed(mult: f32, zoom: f32, vfov: f32) -> bool {
    mult.is_finite() && (mult - 1.0).abs() < 0.03 && (!zoom.is_finite() || zoom >= 0.96) && vfov >= HIP_MIN
}

// ---- the routines ----

struct Routine {
    name: &'static str,
    vtable_rva: usize,
    slot: usize,
    rva: usize,
    prologue: [u8; 9],
}

const ROUTINES: [Routine; 3] = [
    Routine {
        name: "first-person",
        vtable_rva: 0x65b5f10,
        slot: 25,
        rva: 0x420c260,
        prologue: [0x56, 0x53, 0x48, 0x81, 0xec, 0x98, 0x00, 0x00, 0x00],
    },
    Routine {
        name: "third-person",
        vtable_rva: 0x65b60b0,
        slot: 32,
        rva: 0x0fbcc20,
        prologue: [0x56, 0x48, 0x81, 0xec, 0x90, 0x00, 0x00, 0x00, 0xc5],
    },
    Routine {
        name: "third-person (derived)",
        vtable_rva: 0x63d96d0,
        slot: 32,
        rva: 0x3222d50,
        prologue: [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55],
    },
];

static ORIG: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// first-person hipfire, on foot and in a vehicle (vertical degrees, 0 until seen).
static FP_HIP: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// third-person baselines: routines 1 and 2, on foot and in a vehicle.
static TP_HIP: Mutex<[Dwell; 4]> = Mutex::new([
    Dwell::new(Some(THIRD_FOOT_STOCK_VFOV)),
    Dwell::new(None),
    Dwell::new(Some(THIRD_FOOT_STOCK_VFOV)),
    Dwell::new(None),
]);

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// the local player is in a vehicle (kept by the context thread).
static IN_VEHICLE: AtomicBool = AtomicBool::new(false);

pub fn in_vehicle() -> bool {
    IN_VEHICLE.load(Ordering::Relaxed)
}

/// the hipfire baseline (vertical degrees) the row `cam` is mapped from this run, if one is known: the
/// first-person one once seen, the third-person one of the main routine (+0xfbcc20).
pub fn baseline(cam: Cam) -> Option<f32> {
    let fp = |i: usize| Some(f32::from_bits(FP_HIP[i].load(Ordering::Relaxed))).filter(|v| *v >= HIP_MIN);
    match cam {
        Cam::FirstFoot => fp(0),
        Cam::FirstVehicle => fp(1),
        Cam::ThirdFoot => TP_HIP.lock().ok().and_then(|d| d[0].hip()),
        Cam::ThirdVehicle => TP_HIP.lock().ok().and_then(|d| d[1].hip()),
    }
}

#[inline(always)]
unsafe fn after(i: usize, cam: usize) {
    if cam < 0x10000 {
        return;
    }
    let p = (cam + VFOV_AT) as *mut f32;
    // SAFETY: `cam` is the live camera the title's finalize routine just wrote `cam + 0x70` on.
    let v = unsafe { p.read_volatile() };
    if !v.is_finite() || !(MIN_VFOV..=MAX_VFOV).contains(&v) {
        return;
    }
    let veh = in_vehicle();
    let row = route(i, veh);
    let hip = if i == 0 {
        // SAFETY: the first-person camera object, which holds both fields (morfin reads them on the same call).
        let (mult, zoom) = unsafe {
            (
                ((cam + FP_FOV_MULT_AT) as *const f32).read_volatile(),
                ((cam + FP_ZOOM_X_AT) as *const f32).read_volatile(),
            )
        };
        let slot = &FP_HIP[usize::from(veh)];
        if first_person_unzoomed(mult, zoom, v) {
            slot.store(v.clamp(HIP_MIN, HIP_MAX).to_bits(), Ordering::Relaxed);
        }
        Some(f32::from_bits(slot.load(Ordering::Relaxed))).filter(|h| *h >= HIP_MIN)
    } else {
        let now = START.elapsed().as_secs_f64();
        TP_HIP.lock().ok().and_then(|mut d| {
            let dwell = &mut d[(i - 1) * 2 + usize::from(veh)];
            dwell.observe(v, now);
            dwell.hip()
        })
    };
    if let Some(nv) = remap(v, hip.unwrap_or(v), config::fov_degrees(row)) {
        // SAFETY: as above.
        unsafe { p.write_volatile(nv) };
    }
}

type Finalize = unsafe extern "win64" fn(usize, usize, usize, usize) -> u64;

macro_rules! wrapper {
    ($name:ident, $i:expr) => {
        unsafe extern "win64" fn $name(cam: usize, a: usize, b: usize, c: usize) -> u64 {
            // SAFETY: ORIG[$i] holds the title routine this vtable slot pointed at; the slot is only patched after it is set.
            let orig: Finalize = unsafe { std::mem::transmute(ORIG[$i].load(Ordering::Acquire)) };
            let r = unsafe { orig(cam, a, b, c) };
            unsafe { after($i, cam) };
            r
        }
    };
}
wrapper!(hk_fin0, 0);
wrapper!(hk_fin1, 1);
wrapper!(hk_fin2, 2);

// ---- the rows' texts on the page ----

/// the rows' title and description hashes: `H_TEXT_BASE + 2 * cam` and the next one.
pub const H_TEXT_BASE: u32 = 0x5056_0230;
/// the degree sign every label and description uses.
const DEG: &str = "\u{b0}";

pub fn title_hash(cam: Cam) -> u32 {
    H_TEXT_BASE + 2 * cam as u32
}

pub fn desc_hash(cam: Cam) -> u32 {
    title_hash(cam) + 1
}

/// the label the rows' stepper shows at `index` (0-based), as the page's own steppers write it.
pub fn stepper_label(index: usize) -> Option<&'static [u8]> {
    static LABELS: std::sync::OnceLock<Vec<Box<[u8]>>> = std::sync::OnceLock::new();
    let labels = LABELS.get_or_init(|| {
        (0..OPTIONS)
            .map(|i| {
                let text = match degrees_of_index(i as i32) {
                    0 => "Title default\0".to_owned(),
                    d => format!("{d}{DEG}\0"),
                };
                text.into_bytes().into_boxed_slice()
            })
            .collect()
    });
    labels.get(index).map(|label| &label[..])
}

/// a row's description: what the degrees mean, and the title's own hipfire view for that camera, as seen this run
/// when it has been.
pub fn description(cam: Cam, seen: Option<f32>) -> String {
    let view = match cam {
        Cam::ThirdFoot => "third-person view on foot",
        Cam::ThirdVehicle => "third-person view in vehicles",
        Cam::FirstFoot => "first-person view on foot",
        Cam::FirstVehicle => "first-person view in vehicles",
    };
    let stock = seen.or(match cam {
        Cam::ThirdFoot => Some(THIRD_FOOT_STOCK_VFOV),
        Cam::FirstFoot => Some(FIRST_STOCK_VFOV),
        _ => None,
    });
    match stock {
        Some(v) => format!("How wide the {view} is, with aiming zoomed from it; the title's own is about {:.0}{DEG}.", vfov_to_hfov(v)),
        None => format!("How wide the {view} is, with aiming zoomed from it."),
    }
}

/// a text the page asks for by hash: a row's title or description.
pub fn text(hash: u32) -> Option<String> {
    let index = hash.checked_sub(H_TEXT_BASE)? as usize;
    let cam = *Cam::ALL.get(index / 2)?;
    Some(if index.is_multiple_of(2) { cam.title().to_owned() } else { description(cam, baseline(cam)) })
}

/// logs a row's new value.
pub fn note_changed(cam: Cam, deg: u32) {
    let shown = if deg == 0 { "Game default (title's FOV, nothing written)".to_owned() } else { format!("{deg} deg horizontal at 16:9") };
    super::log(&format!("gameplay fov: {} = {shown}", cam.title()));
}

pub fn install(base: usize) {
    let hooks: [usize; 3] = [
        hk_fin0 as *const () as usize,
        hk_fin1 as *const () as usize,
        hk_fin2 as *const () as usize,
    ];
    let mut done = 0;
    for (i, r) in ROUTINES.iter().enumerate() {
        let target = base + r.rva;
        let Some(cur) = sys::peek(target, r.prologue.len()) else {
            super::log(&format!(
                "gameplay fov: {} +{:#x} unreadable; not hooked",
                r.name, r.rva
            ));
            continue;
        };
        if cur[..] != r.prologue[..] {
            super::log(&format!(
                "gameplay fov: {} +{:#x} starts {:02x?}, expected {:02x?}; not hooked",
                r.name, r.rva, cur, r.prologue
            ));
            continue;
        }
        if hook_vtable_slot(
            &format!("gameplay fov {}", r.name),
            base + r.vtable_rva,
            r.slot,
            target,
            hooks[i],
            &ORIG[i],
        ) {
            done += 1;
            super::log(&format!(
                "gameplay fov: hooked {} finalize +{:#x} (vtable +{:#x}[{}], prologue {:02x?})",
                r.name, r.rva, r.vtable_rva, r.slot, cur
            ));
        } else {
            ORIG[i].store(0, Ordering::Release);
        }
    }
    let rows: Vec<String> = Cam::ALL
        .iter()
        .map(|&c| match config::fov_degrees(c) {
            0 => format!("{}=default", c.short()),
            d => format!("{}={d}", c.short()),
        })
        .collect();
    super::log(&format!(
        "gameplay fov: {done} of {} camera finalize routines hooked; rows {} (horizontal degrees at 16:9)",
        ROUTINES.len(),
        rows.join(" ")
    ));
    if done > 0 {
        context::start(base);
    }
}

/// foot or vehicle: the local player's vehicle, read the way larp's `vehicle::seat` reads it (ported from Darner;
/// GTA VI 1.0.2.1 offsets, the build whose camera routines matched above). every read goes through [`sys::peek`],
/// so a stale pointer reads as "on foot" rather than faulting.
mod context {
    use super::*;

    const LOCAL_PLAYER: usize = 0x0ab5_6e38;
    const PED_COMP_STRIDE: usize = 0x0abb_eecc;
    const PED_COMP_MAP: usize = 0x0abb_eed8;
    const PED_COMP_POOLS: usize = 0x0abb_eee8;
    const PED_COMP_VEH_ALT: usize = 0x46;
    const PED_COMP_VEHICLE: usize = 0x47;
    const PED_IN_VEHICLE_BIT: u32 = 0x20;
    const ENTITY_TYPE_VEHICLE: u8 = 2;
    const ENTITY_TYPE_PED: u8 = 3;
    const INVALID_HANDLE_IDX: u32 = 0x0001_ffff;
    const POLL: std::time::Duration = std::time::Duration::from_millis(50);

    static STARTED: AtomicBool = AtomicBool::new(false);

    fn ptr_ok(at: u64) -> bool {
        at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
    }

    fn u8_at(at: u64) -> Option<u8> {
        sys::peek(at as usize, 1).map(|b| b[0])
    }
    fn u16_at(at: u64) -> Option<u16> {
        sys::peek(at as usize, 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32_at(at: u64) -> Option<u32> {
        sys::peek(at as usize, 4).map(|b| u32::from_le_bytes(b[..4].try_into().unwrap_or_default()))
    }
    fn u64_at(at: u64) -> Option<u64> {
        sys::peek(at as usize, 8).map(|b| u64::from_le_bytes(b[..8].try_into().unwrap_or_default()))
    }

    /// the ped component `comp_id` of the ped with `handle`.
    fn ped_comp(base: u64, handle: u32, comp_id: usize) -> Option<u64> {
        if handle & 0x003e_0000 != 0x0006_0000 {
            return None;
        }
        let idx = (handle & INVALID_HANDLE_IDX) as u64;
        if idx == u64::from(INVALID_HANDLE_IDX) {
            return None;
        }
        let stride = u32_at(base + PED_COMP_STRIDE as u64)? as u64;
        let map = u64_at(base + PED_COMP_MAP as u64)?;
        let pools = u64_at(base + PED_COMP_POOLS as u64)?;
        if !(1..=512).contains(&stride) || comp_id as u64 >= stride || map < 0x1_0000 || map & 1 != 0 || !ptr_ok(pools) {
            return None;
        }
        let slot = u16_at(map + 2 * (idx * stride + comp_id as u64))?;
        if slot == 0xffff {
            return None;
        }
        let pool = u64_at(pools + comp_id as u64 * 16)?;
        let size = u64_at(pools + comp_id as u64 * 16 + 8)?;
        if !ptr_ok(pool) || !(1..=0x4_0000).contains(&size) {
            return None;
        }
        let comp = pool.checked_add(u64::from(slot).checked_mul(size)?)?;
        ptr_ok(comp).then_some(comp)
    }

    fn is_vehicle(veh: u64) -> bool {
        ptr_ok(veh) && u8_at(veh + 0x30) == Some(ENTITY_TYPE_VEHICLE)
    }

    /// whether the local player is in a vehicle; `None` when there is no player to read.
    pub fn in_vehicle_now(base: usize) -> Option<bool> {
        let base = base as u64;
        let player = u64_at(base + LOCAL_PLAYER as u64)?;
        if !ptr_ok(player) || u8_at(player + 0x30)? != ENTITY_TYPE_PED {
            return None;
        }
        let handle = u32_at(player + 0x9c)?;
        if let Some(comp) = ped_comp(base, handle, PED_COMP_VEHICLE)
            && u32_at(comp + 0x10).is_some_and(|flags| flags & PED_IN_VEHICLE_BIT != 0)
            && u64_at(comp + 0x898).is_some_and(is_vehicle)
        {
            return Some(true);
        }
        if let Some(comp) = ped_comp(base, handle, PED_COMP_VEH_ALT)
            && u8_at(comp + 0xdb2).is_some_and(|b| b & 1 != 0)
            && u64_at(comp + 0xda0).is_some_and(is_vehicle)
        {
            return Some(true);
        }
        Some(false)
    }

    pub fn start(base: usize) {
        if STARTED.swap(true, Ordering::SeqCst) {
            return;
        }
        super::super::log(
            "gameplay fov: routing foot/vehicle by the local player's vehicle component (morfin/Darner seat read, 1.0.2.1 \
             offsets), polled every 50 ms; every routine takes the vehicle rows while in a vehicle",
        );
        let _ = std::thread::Builder::new().name("fov-context".into()).spawn(move || {
            let mut seen_player = false;
            loop {
                std::thread::sleep(POLL);
                let now = in_vehicle_now(base);
                if now.is_some() && !seen_player {
                    seen_player = true;
                    super::super::log("gameplay fov: local player found; foot/vehicle routing live");
                }
                let veh = now.unwrap_or(false);
                if IN_VEHICLE.swap(veh, Ordering::Relaxed) != veh {
                    let (from, to) = if veh { ("foot", "vehicle") } else { ("vehicle", "foot") };
                    super::super::log(&format!("gameplay fov: context {from} -> {to}"));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() < eps
    }

    #[test]
    fn degrees_and_vertical_fov_convert_both_ways() {
        assert!(close(hfov_to_vfov(90.0), 58.7155, 0.05));
        assert!(close(hfov_to_vfov(70.0), 42.98, 0.05));
        assert!(close(hfov_to_vfov(120.0), 88.497, 0.05));
        // the measured third-person default.
        assert!(close(vfov_to_hfov(THIRD_FOOT_STOCK_VFOV), 78.7, 0.1), "{}", vfov_to_hfov(THIRD_FOOT_STOCK_VFOV));
        for h in [60.0, 79.4, 90.0, 110.0, 130.0] {
            assert!(close(vfov_to_hfov(hfov_to_vfov(h)), h, 1e-3), "{h}");
        }
    }

    #[test]
    fn stepper_positions_and_degrees() {
        assert_eq!(degrees_of_index(0), 0);
        assert_eq!(degrees_of_index(1), MIN_DEG);
        assert_eq!(degrees_of_index(OPTIONS as i32 - 1), MAX_DEG);
        assert_eq!(degrees_of_index(999), MAX_DEG);
        for i in 0..OPTIONS as i32 {
            assert_eq!(index_of_degrees(degrees_of_index(i)), i);
        }
        assert_eq!(snap_degrees(0), 0);
        assert_eq!(snap_degrees(1), MIN_DEG);
        assert_eq!(snap_degrees(91), 92);
        assert_eq!(snap_degrees(500), MAX_DEG);
        assert_eq!(OPTIONS, 37);
    }

    #[test]
    fn game_default_writes_nothing() {
        for v in [1.0, 32.8, 49.55, 99.0, 130.0] {
            assert_eq!(remap(v, 49.55, 0), None);
        }
        assert_eq!(remap(f32::NAN, 49.55, 90), None);
        assert_eq!(remap(0.5, 49.55, 90), None);
        assert_eq!(remap(131.0, 49.55, 90), None);
    }

    #[test]
    fn hipfire_lands_exactly_on_the_target() {
        for hip in [40.0, THIRD_FOOT_STOCK_VFOV, 54.0, 70.0] {
            for deg in (MIN_DEG..=MAX_DEG).step_by(STEP_DEG as usize) {
                let out = remap(hip, hip, deg).unwrap();
                assert!(close(vfov_to_hfov(out), deg as f32, 0.01), "hip {hip} deg {deg}: {}", vfov_to_hfov(out));
            }
        }
        // an unknown baseline takes the title's FOV as hipfire.
        assert!(close(vfov_to_hfov(remap(50.0, f32::NAN, 100).unwrap()), 100.0, 0.01));
    }

    #[test]
    fn aim_and_sprint_keep_their_ratio_to_hipfire() {
        let hip = THIRD_FOOT_STOCK_VFOV;
        let out_hip = remap(hip, hip, 100).unwrap();
        // 32.8 is the aim FOV seen in play; 1.15 a sprint kick.
        for v in [32.8, 20.0, 5.0, 55.0, (tan_half(hip) * 1.15).atan().to_degrees() * 2.0] {
            let out = remap(v, hip, 100).unwrap();
            let want = tan_half(v) / tan_half(hip);
            let got = tan_half(out) / tan_half(out_hip);
            assert!(close(got, want, 1e-3), "{v}: {got} vs {want}");
        }
    }

    #[test]
    fn routines_route_by_camera_and_context() {
        assert_eq!(route(0, false), Cam::FirstFoot);
        assert_eq!(route(0, true), Cam::FirstVehicle);
        assert_eq!(route(1, false), Cam::ThirdFoot);
        assert_eq!(route(1, true), Cam::ThirdVehicle);
        assert_eq!(route(2, false), Cam::ThirdFoot);
        assert_eq!(route(2, true), Cam::ThirdVehicle);
    }

    #[test]
    fn first_person_unzoomed_signal() {
        assert!(first_person_unzoomed(1.0, 1.0, 54.0));
        assert!(first_person_unzoomed(1.02, f32::NAN, 54.0));
        assert!(!first_person_unzoomed(0.5, 1.0, 54.0), "multiplier off 1");
        assert!(!first_person_unzoomed(1.0, 0.5, 54.0), "zoomed");
        assert!(!first_person_unzoomed(1.0, 1.0, 30.0), "too narrow");
    }

    #[test]
    fn dwell_keeps_the_plateau_held_longest() {
        let mut d = Dwell::new(Some(THIRD_FOOT_STOCK_VFOV));
        assert_eq!(d.hip(), Some(THIRD_FOOT_STOCK_VFOV), "the seed until a plateau is learned");
        let mut t = 0.0;
        let mut run = |d: &mut Dwell, v: f32, secs: f64| {
            let end = t + secs;
            while t < end {
                d.observe(v, t);
                t += 1.0 / 60.0;
            }
        };
        run(&mut d, 52.0, 10.0);
        assert!(close(d.hip().unwrap(), 52.0, 1e-3));
        // aiming (below 35) never counts; a shorter sprint plateau does not win.
        run(&mut d, 32.8, 20.0);
        run(&mut d, 58.0, 5.0);
        assert!(close(d.hip().unwrap(), 52.0, 1e-3));
        // a blend that never settles adds nothing.
        for k in 0..600 {
            d.observe(40.0 + (k % 50) as f32 * 0.3, t);
            t += 1.0 / 60.0;
        }
        assert!(close(d.hip().unwrap(), 52.0, 1e-3));
        // without a seed nothing is known until a plateau is held.
        let mut fresh = Dwell::new(None);
        fresh.observe(50.0, 0.0);
        fresh.observe(50.0, 0.5);
        assert_eq!(fresh.hip(), None);
    }

    #[test]
    fn rows_have_their_texts_and_labels() {
        for cam in Cam::ALL {
            assert_eq!(text(title_hash(cam)).as_deref(), Some(cam.title()));
            assert!(text(desc_hash(cam)).is_some());
        }
        assert_eq!(text(H_TEXT_BASE + 8), None);
        assert_eq!(text(H_TEXT_BASE - 1), None);
        assert_eq!(stepper_label(0), Some(&b"Title default\0"[..]));
        assert_eq!(stepper_label(1), Some("60\u{b0}\0".as_bytes()));
        assert_eq!(stepper_label(OPTIONS - 1), Some("130\u{b0}\0".as_bytes()));
        assert_eq!(stepper_label(OPTIONS), None);
        assert!(description(Cam::ThirdFoot, None).contains("about 79"));
        assert!(description(Cam::ThirdVehicle, Some(hfov_to_vfov(70.0))).contains("about 70"));
    }

    #[test]
    fn an_old_scale_carries_over_to_the_on_foot_rows() {
        assert_eq!(migrate_old_scale(1.0), (0, 0));
        // 2.00 gave 99.42 vertical in third person on foot (seen in play): about 129 degrees horizontal.
        let (third, first) = migrate_old_scale(2.0);
        assert_eq!(third, 130);
        assert_eq!(first, 130);
        let (third, _) = migrate_old_scale(1.2);
        assert!((90..=94).contains(&third), "{third}");
    }
}
