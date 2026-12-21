//! On a two-wheeler in first person, the eye rises only for a look far to the side, and only as far
//! as the rider's shoulder needs.
//!
//! What the title does (retail build, image offsets): seated on a motorbike, a scooter or a bicycle,
//! a context of the first-person camera (vtable +0x65b5f10, see [`super::eye`]) pushes an entry
//! (its `+0x38` 0xfb370880) whose descriptor (vtable +0x6641380, its vector `+0x20`) is the camera's
//! `+0xa90`, the offset of the point the eye follows (+0x300670 copies it there every frame). A
//! modifier (+0x4253a50, called by +0x42574af) writes that vector each frame: three curves (its
//! `+0x10`, `+0x20`, `+0x30`) give x, y and z at the look's heading from the vehicle's, in radians
//! (+0x4253d50, each curve read by +0x519d310: `+0x14` keys, `+0x18` the segments, 0x60 bytes each,
//! a segment's `+8` its key, x then y), then a spring smooths the vector and it goes to the
//! descriptor (`+0xd8`). The scooter's z curve is 0 up to 0.082 (4.7 degrees), 0.476 m from 0.694
//! (39.8 degrees) on, x and y a few centimetres: the eye is 0.48 m higher for any look past 40
//! degrees, and rises and falls by that much as the stick sweeps across the first 40 (measured in
//! play, the writer named by watching the descriptor). The title never shows its first-person camera
//! on a two-wheeler, so this was never played.
//!
//! So [`super::eye`]'s push notes that descriptor as the context pushes it, and the modifier's call
//! of its curves goes to [`curves`]: for the modifier writing that descriptor, the curves are read at
//! a heading moved so that the z curve's rise falls between the [`Lift`]'s start and full headings
//! in place of its own, and what they give is scaled to the [`Lift`]'s height. The curves' shape,
//! the spring and the rest of the context are the title's; the look's rate is left alone.
//!
//! The lift is the least that clears the rider's shoulder, measured on each kind of two-wheeler by
//! raising the eye in steps at looks from 30 to 178 degrees each side: the shoulder blocks the view
//! from 30 to 45 degrees on a motorbike or a scooter, from 90 on a bicycle; far back a motorbike
//! needs the title's whole 0.48 m, a scooter 0.30, a bicycle 0.18. The kind is read from the
//! player's vehicle as the title finds it (+0x9ad530, +0x4e589b0: the player's `+0x9c` id, its
//! record by +0x4dd7540, a seated rider's vehicle at the record's `+0x898`) and its model's key
//! (+0xc51630: the vehicle's `+0x20` archetype, its `+0x5c` index, the model's record by
//! +0x4e929d0, its key at `+0x60`).
//!
//! Before anything is written: the modifier's call of its curves, the curves' reading, the curve
//! evaluation and its keys' layout, the modifier's write of the descriptor, and the title's reads
//! of the player's vehicle and its model. A curve whose keys do not rise from a level to a higher
//! one leaves the call as the title makes it.

use std::f32::consts::PI;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU64, AtomicUsize};

use pengvin_core::menu_vehicles::{VEHICLES, VehicleCategory};

use super::{DetourError, Patched, failed, fnv};

/// The modifier's call of its curves (image offset, bytes), and the function called: (the curves,
/// where the vector goes, the heading).
pub(super) const SITE: usize = 0x425_3a7c;
const CALL: [u8; 5] = [0xe8, 0xcf, 0x02, 0x00, 0x00];
const CURVES: usize = 0x425_3d50;
type Curves = unsafe extern "win64" fn(usize, usize, f32);

/// Where the modifier keeps its curves and its descriptor; the z curve among the curves.
const MODIFIER_CURVES: usize = 0x10;
const MODIFIER_DESCRIPTOR: usize = 0xd8;
const CURVE_Z: usize = 0x20;
/// A curve's count of keys and its segments, a segment's size and its key.
const KEYS: usize = 0x14;
const SEGMENTS: usize = 0x18;
const SEGMENT: usize = 0x60;
const SEGMENT_KEY: usize = 0x8;
/// More keys than this and the curve is not the one expected.
const MOST_KEYS: usize = 16;

/// The first-person camera's vtable, its binding of the offset, and the two-wheeler's entry.
const CAMERA: usize = 0x65b_5f10;
const OFFSET: usize = 0xa90;
const ENTRY_NAME: usize = 0x38;
const TWO_WHEELER: u32 = 0xfb37_0880;

/// The player (a global holding the player's character), its id, the title's record of an id, and
/// the record's flag of a seated rider with the vehicle then held.
const PLAYER: usize = 0xab5_6e38;
const ID: usize = 0x9c;
const RECORD: usize = 0x4dd_7540;
const RECORD_FLAGS: usize = 0x10;
const SEATED: u64 = 0x20;
const RECORD_VEHICLE: usize = 0x898;
/// An entity's archetype, the archetype's model index, the model's record, its key.
const ARCHETYPE: usize = 0x20;
const MODEL_INDEX: usize = 0x5c;
const MODEL: usize = 0x4e9_29d0;
const MODEL_KEY: usize = 0x60;
type Record = unsafe extern "win64" fn(u32) -> usize;

/// The Taci Ragno, the title's scooter.
const RAGNO: u64 = 0x5cc6_2112_f58b_4e42;

/// Where the eye starts to rise and where it is fully risen (radians of the look's heading from the
/// vehicle's), and how high (metres).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lift {
    start: f32,
    full: f32,
    height: f32,
}

const fn degrees(d: f32) -> f32 {
    d * PI / 180.0
}

/// A motorbike's rider: the shoulder shows from 30 degrees on one side (0.05 m clears it), 0.20 m
/// at 45, 0.30 at 60 to 75, and the title's whole height is needed from 90 on. The title's curve
/// eases in and out of its rise, so the rise starts and ends early enough that its slow ends still
/// clear these.
const MOTORBIKE: Lift = Lift {
    start: degrees(10.0),
    full: degrees(75.0),
    height: 0.48,
};
/// A scooter's: 0.10 m at 45 degrees, 0.20 at 60, never more than 0.30.
const SCOOTER: Lift = Lift {
    start: degrees(20.0),
    full: degrees(70.0),
    height: 0.30,
};
/// A bicycle's: nothing to 75 degrees, 0.05 m at 90, 0.15 from 120, a little more for the rider's
/// back far behind.
const BICYCLE: Lift = Lift {
    start: degrees(65.0),
    full: degrees(120.0),
    height: 0.18,
};

/// The lift for a rider of the model `key`: a motorbike's for any two-wheeler not measured.
fn lift_of(key: u64) -> Lift {
    let bicycle = VEHICLES
        .iter()
        .any(|v| v.key == key && v.category == VehicleCategory::Bicycles);
    match key {
        RAGNO => SCOOTER,
        _ if bicycle => BICYCLE,
        _ => MOTORBIKE,
    }
}

static BASE: OnceLock<usize> = OnceLock::new();
/// The descriptor the two-wheeler's context pushed last onto the first-person camera's offset.
static DESCRIPTOR: AtomicUsize = AtomicUsize::new(0);
/// The model last logged.
static LOGGED: AtomicU64 = AtomicU64::new(0);

/// The z curve's rise: from `start` to `full` (heading), by `height`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rise {
    start: f32,
    full: f32,
    height: f32,
}

impl Rise {
    /// The rise of a curve whose keys (heading, value) go from a level to a higher one over
    /// headings of 0 and more; none for any other.
    fn of(keys: &[(f32, f32)]) -> Option<Self> {
        let mut side: Vec<(f32, f32)> = keys
            .iter()
            .copied()
            .filter(|&(x, y)| x >= 0.0 && x.is_finite() && y.is_finite())
            .collect();
        side.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (&(_, low), &(_, high)) = (side.first()?, side.last()?);
        if high - low < 0.01 || side.windows(2).any(|w| w[1].1 < w[0].1) {
            return None;
        }
        let start = side.iter().rev().find(|&&(_, y)| y <= low)?.0;
        let full = side.iter().find(|&&(_, y)| y >= high)?.0;
        (start < full && full < PI).then_some(Self {
            start,
            full,
            height: high - low,
        })
    }

    /// The heading the curves are read at for the look's `heading`: the lift's start..full onto
    /// the curve's own rise, what is below and above it in proportion, the side kept.
    fn heading(&self, lift: &Lift, heading: f32) -> f32 {
        let at = heading.abs().min(PI);
        let moved = if at <= lift.start {
            at * self.start / lift.start
        } else if at <= lift.full {
            self.start + (at - lift.start) * (self.full - self.start) / (lift.full - lift.start)
        } else {
            self.full + (at - lift.full) * (PI - self.full) / (PI - lift.full)
        };
        moved.copysign(heading)
    }

    /// What the curves give is scaled by this.
    fn scale(&self, lift: &Lift) -> f32 {
        lift.height / self.height
    }
}

fn qword(at: usize) -> Option<u64> {
    let mut bytes = [0; 8];
    crate::title_read::read(at as u64, &mut bytes).then(|| u64::from_le_bytes(bytes))
}

/// The keys of the curve at `curve`: (heading, value).
fn keys(curve: usize, read: impl Fn(usize) -> Option<u64>) -> Option<Vec<(f32, f32)>> {
    let count = read(curve + KEYS)? as u32 as usize;
    let segments = read(curve + SEGMENTS)? as usize;
    if count == 0 || count > MOST_KEYS {
        return None;
    }
    (0..count)
        .map(|i| {
            let key = read(segments + i * SEGMENT + SEGMENT_KEY)? as usize;
            let both = read(key)?;
            Some((
                f32::from_bits(both as u32),
                f32::from_bits((both >> 32) as u32),
            ))
        })
        .collect()
}

/// The model key of the vehicle the player rides, from `read` (a qword of the title's memory) and
/// the title's records of an id and of a model index.
fn ridden(
    base: usize,
    read: impl Fn(usize) -> Option<u64>,
    record: impl Fn(u32) -> usize,
    model: impl Fn(u32) -> usize,
) -> Option<u64> {
    let player = read(base + PLAYER)? as usize;
    if player == 0 {
        return None;
    }
    let held = record(read(player + ID)? as u32);
    if held == 0 || read(held + RECORD_FLAGS)? & SEATED == 0 {
        return None;
    }
    let vehicle = read(held + RECORD_VEHICLE)? as usize;
    let archetype = read(vehicle.checked_add(ARCHETYPE)?)? as usize;
    let at = model(read(archetype.checked_add(MODEL_INDEX)?)? as u32);
    if at == 0 {
        return None;
    }
    read(at + MODEL_KEY).filter(|&key| key != 0)
}

/// Notes `descriptor` where it is the two-wheeler's offset pushed onto the first-person camera.
/// `read` reads a qword of the title's memory (none: unreadable); `base` is the image's.
pub(super) fn note(
    binding: usize,
    descriptor: usize,
    entry: usize,
    base: usize,
    read: impl Fn(usize) -> Option<u64>,
) {
    let camera = binding.checked_sub(OFFSET).and_then(&read) == Some((base + CAMERA) as u64);
    let two_wheeler = entry
        .checked_add(ENTRY_NAME)
        .and_then(&read)
        .is_some_and(|name| name as u32 == TWO_WHEELER);
    if camera && two_wheeler {
        DESCRIPTOR.store(descriptor, Relaxed);
    }
}

/// The modifier's call of its curves.
unsafe extern "win64" fn curves(at: usize, out: usize, heading: f32) {
    let Some(&base) = BASE.get() else {
        return;
    };
    // SAFETY: the checked function, the call's own target.
    let title = unsafe { std::mem::transmute::<usize, Curves>(base + CURVES) };
    let ours = DESCRIPTOR.load(Relaxed);
    let rise = (ours != 0
        && qword(at - MODIFIER_CURVES + MODIFIER_DESCRIPTOR) == Some(ours as u64))
    .then(|| {
        qword(at + CURVE_Z)
            .and_then(|curve| keys(curve as usize, qword))
            .and_then(|k| Rise::of(&k))
    })
    .flatten();
    let Some(rise) = rise else {
        // SAFETY: the title's call, with its arguments.
        return unsafe { title(at, out, heading) };
    };
    // SAFETY: the checked functions, pure reads of the title's tables.
    let (record, model) = unsafe {
        (
            std::mem::transmute::<usize, Record>(base + RECORD),
            std::mem::transmute::<usize, Record>(base + MODEL),
        )
    };
    // SAFETY: as the title calls them, with a u32 each.
    let key = ridden(
        base,
        qword,
        |id| unsafe { record(id) },
        |i| unsafe { model(i) },
    )
    .unwrap_or(0);
    let lift = lift_of(key);
    if LOGGED.swap(key, Relaxed) != key {
        tracing::info!(
            model = format_args!("{key:#018x}"),
            start = rise.start.to_degrees(),
            full = rise.full.to_degrees(),
            height = rise.height,
            "first person: a two-wheeler's eye rise moved to {:.0} to {:.0} degrees, {} m",
            lift.start.to_degrees(),
            lift.full.to_degrees(),
            lift.height
        );
    }
    // SAFETY: the title's call, at another heading.
    unsafe { title(at, out, rise.heading(&lift, heading)) };
    // SAFETY: the vector the call just wrote (16-byte aligned on the modifier's stack).
    let vector = unsafe { &mut *(out as *mut [f32; 4]) };
    for v in vector.iter_mut() {
        *v *= rise.scale(&lift);
    }
}

/// # Safety
/// As [`super::apply_asked`], and [`super::eye`]'s push patched.
pub(super) unsafe fn apply(base: usize, size: usize) -> Result<Patched, DetourError> {
    let regions = [
        (0x425_3a50, 0x31, 0x7f5d_b156_246d_f7eb), // the modifier: its curves (+0x10), the call
        (CURVES, 0x90, 0x9dda_aa32_c8df_3359),     // the three curves at the heading
        (0x425_3d1f, 0x15, 0x1e22_3343_94d5_c807), // the write of the descriptor (+0xd8)
        (0x519_d310, 0x65, 0x33d9_5937_49c0_ff3b), // a curve read: its keys
        (0x519_d380, 0xa9, 0x2d64_6182_e22a_1e69), // a segment's value
        (0x519_d430, 0x45, 0x402c_a16a_3fd1_17af), // a segment's place: its key's heading
        (0x519_d480, 0xae, 0x0fd9_df14_d406_d16e), // the segment of a heading
        (0x9a_d530, 0x23, 0xf358_113b_d6f5_4185),  // a ped's id (+0x9c) to its record
        (0x4e5_89b0, 0x21, 0x579b_6925_d59e_f423), // a seated rider's vehicle (+0x10, +0x898)
        (RECORD, 0x4b, 0x299e_5518_0c17_befd),     // the record of an id
        (0xc5_1630, 0x4c, 0x84bf_daed_ed64_348a),  // an entity's model key (+0x20, +0x5c, +0x60)
        (MODEL, 0x57, 0xdd09_0d0c_3054_bc66),      // the record of a model index
    ];
    for (at, len, hash) in regions {
        if at + len > size {
            return Ok(Patched::Failed("outside the image"));
        }
        // SAFETY: inside the mapped image (checked above).
        if fnv(unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) }) != hash {
            return Ok(Patched::Differs);
        }
    }
    BASE.get_or_init(|| base);
    // SAFETY: the direct call, its arguments and its target were checked above; nothing runs yet.
    match unsafe { crate::detour::call_site(base + SITE, &CALL, curves as *const () as usize) } {
        Ok(()) => Ok(Patched::Done),
        Err(error) => failed(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEG: f32 = PI / 180.0;
    /// The scooter's z curve as read in play: level to 4.7 degrees, 0.476 m from 39.8 on.
    const TITLE_CURVE: [(f32, f32); 4] =
        [(0.0, 0.0), (0.0824, 0.0), (0.6941, 0.4759), (PI, 0.4759)];

    #[test]
    fn a_rise_is_found_only_in_a_curve_that_climbs_from_a_level() {
        let mirrored = [
            (-PI, 0.4759),
            (-0.6941, 0.4759),
            (-0.0824, 0.0),
            (0.0, 0.0),
            (0.0824, 0.0),
            (0.6941, 0.4759),
            (PI, 0.4759),
        ];
        let scooter = Some(Rise {
            start: 0.0824,
            full: 0.6941,
            height: 0.4759,
        });
        type Case<'a> = (&'a str, &'a [(f32, f32)], Option<Rise>);
        let cases: [Case; 6] = [
            ("the scooter's", &TITLE_CURVE, scooter),
            ("both sides", &mirrored, scooter),
            ("flat", &[(0.0, 0.1), (PI, 0.1)], None),
            ("falling", &[(0.0, 0.4), (0.5, 0.0)], None),
            ("up then down", &[(0.0, 0.0), (0.5, 0.4), (1.0, 0.2)], None),
            ("none", &[], None),
        ];
        for (name, keys, want) in cases {
            assert_eq!(Rise::of(keys), want, "{name}");
        }
    }

    #[test]
    fn each_lift_moves_the_curves_rise_between_its_start_and_full_with_the_sides_kept() {
        let rise = Rise::of(&TITLE_CURVE).unwrap();
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        for (name, lift) in [
            ("motorbike", MOTORBIKE),
            ("scooter", SCOOTER),
            ("bicycle", BICYCLE),
        ] {
            let at = |h: f32| rise.heading(&lift, h);
            assert!(
                near(at(lift.start), rise.start) && near(at(-lift.start), -rise.start),
                "{name}"
            );
            assert!(
                near(at(lift.full), rise.full) && near(at(-lift.full), -rise.full),
                "{name}"
            );
            assert!(near(at(PI), PI) && near(at(0.0), 0.0), "{name}");
            // Below the start the curve stays level: the eye does not move for a look ahead.
            assert!(at(lift.start - DEG) < rise.start, "{name}");
            let headings: Vec<f32> = (0..=180).map(|d| at(d as f32 * DEG)).collect();
            assert!(
                headings.windows(2).all(|w| w[1] > w[0]),
                "{name}: the order of headings is kept"
            );
            assert!(near(rise.scale(&lift) * rise.height, lift.height), "{name}");
        }
    }

    #[test]
    fn each_kind_of_two_wheeler_gets_its_own_lift() {
        let cases = [
            ("the Ragno, a scooter", RAGNO, SCOOTER),
            ("the Tuff BMX", 0x70d5_4e4d_4361_6bcb, BICYCLE),
            (
                "the Del Perro Scorcher, a bicycle",
                0xb8a9_409b_d69c_586c,
                BICYCLE,
            ),
            ("the Maibatsu Sanchez", 0x10d3_23d5_55ac_74db, MOTORBIKE),
            ("the Bravado Aphid", 0x64c0_0b97_dcd6_5192, MOTORBIKE),
            ("a model not found", 0, MOTORBIKE),
        ];
        for (name, key, want) in cases {
            assert_eq!(lift_of(key), want, "{name}");
        }
    }

    #[test]
    fn the_model_is_the_seated_players_vehicles() {
        const IMAGE: usize = 0x1_4000_0000;
        const PED: usize = 0x9_0000_0000;
        const HELD: usize = 0x9_1000_0000;
        const VEHICLE: usize = 0x9_2000_0000;
        const ARCH: usize = 0x9_3000_0000;
        const MODEL_AT: usize = 0x9_4000_0000;
        let memory = |ped: usize, flags: u64| {
            move |at: usize| match at {
                _ if at == IMAGE + PLAYER => Some(ped as u64),
                _ if at == PED + ID => Some(0x0006_0007),
                _ if at == HELD + RECORD_FLAGS => Some(flags),
                _ if at == HELD + RECORD_VEHICLE => Some(VEHICLE as u64),
                _ if at == VEHICLE + ARCHETYPE => Some(ARCH as u64),
                _ if at == ARCH + MODEL_INDEX => Some(0xdead_0042),
                _ if at == MODEL_AT + MODEL_KEY => Some(RAGNO),
                _ => None,
            }
        };
        let record = |id: u32| if id == 0x0006_0007 { HELD } else { 0 };
        let model = |index: u32| if index == 0xdead_0042 { MODEL_AT } else { 0 };
        let cases = [
            ("seated", PED, SEATED, Some(RAGNO)),
            ("on foot", PED, 0, None),
            ("another hold", PED, 0x800, None),
            ("no player", 0, SEATED, None),
        ];
        for (name, ped, flags, want) in cases {
            assert_eq!(
                ridden(IMAGE, memory(ped, flags), record, model),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn only_the_two_wheelers_push_onto_the_cameras_offset_is_noted() {
        const IMAGE: usize = 0x1_4000_0000;
        const CAM: usize = 0x9_0000_0000;
        const ENTRY: usize = 0x9_1000_0000;
        let memory = |camera: usize, name: u32| {
            move |at: usize| match at {
                CAM => Some(camera as u64),
                _ if at == ENTRY + ENTRY_NAME => Some(0x3f80_0000_0000_0000 | u64::from(name)),
                _ => None,
            }
        };
        let cases = [
            (
                "the two-wheeler's offset",
                CAM + OFFSET,
                IMAGE + CAMERA,
                TWO_WHEELER,
                true,
            ),
            (
                "another entry",
                CAM + OFFSET,
                IMAGE + CAMERA,
                0x1234_5678,
                false,
            ),
            (
                "another binding",
                CAM + 0x2090,
                IMAGE + CAMERA,
                TWO_WHEELER,
                false,
            ),
            (
                "another camera",
                CAM + OFFSET,
                IMAGE + 0x65b_5f18,
                TWO_WHEELER,
                false,
            ),
        ];
        for (i, (name, binding, camera, entry_name, want)) in cases.into_iter().enumerate() {
            let descriptor = 0x8_0000_0000 + i * 0x100;
            note(
                binding,
                descriptor,
                ENTRY,
                IMAGE,
                memory(camera, entry_name),
            );
            assert_eq!(DESCRIPTOR.load(Relaxed) == descriptor, want, "{name}");
        }
    }
}
