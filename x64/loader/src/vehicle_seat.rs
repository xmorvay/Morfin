//! The player's seat and vehicle for keyboard and mouse. The title keeps the driver's and the
//! passengers' actions on in every seat, and every vehicle's actions in every vehicle, so RICO
//! cannot tell a passenger from the driver, or a helicopter from a car, by its actions; this reads
//! both from the title a few times a second.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::script_hook::{Cells, Native, Natives};

/// Frames between reads (a seat change takes the title far longer).
const READ_EVERY: u32 = 6;
/// The driver's seat index of GET_PED_IN_VEHICLE_SEAT.
const DRIVER_SEAT: i32 = -1;

static LAST_READ: AtomicU32 = AtomicU32::new(0);

pub(crate) fn due(frame: u32) -> bool {
    crate::rico_enabled() && frame.wrapping_sub(LAST_READ.load(Ordering::Relaxed)) >= READ_EVERY
}

/// Reads the player on a script the title can identify.
pub(crate) fn tick(frame: u32, ped_exists: bool, n: &Natives<'_>) {
    LAST_READ.store(frame, Ordering::Relaxed);
    let (in_vehicle, driver, aircraft) = if ped_exists { read(n) } else { (false, false, false) };
    rico::keyboard_events::set_vehicle(in_vehicle, driver, aircraft);
}

/// (in a vehicle, in its driver's seat, the vehicle is a helicopter or a plane).
fn read(n: &Natives<'_>) -> (bool, bool, bool) {
    let ped = call(n, Native::PlayerPedId, &[], 2);
    if ped[0] == 0 {
        return (false, false, false);
    }
    let vehicle = call(n, Native::GetVehiclePedIsUsing, &[ped[0], ped[1], 0], 2);
    if vehicle[0] == 0 {
        return (false, false, false);
    }
    let driver = call(
        n,
        Native::SeatOccupant,
        &[vehicle[0], vehicle[1], u64::from(DRIVER_SEAT as u32)],
        2,
    );
    let model = call(n, Native::GetEntityModel, &[vehicle[0], vehicle[1]], 1)[0];
    let yes = |native| call(n, native, &[model], 1)[0] as u32 != 0;
    let aircraft = yes(Native::IsThisModelAHeli) || yes(Native::IsThisModelAPlane);
    // Distinct entities can share the first cell of the handle.
    (true, driver[..2] == ped[..2], aircraft)
}

fn call(n: &Natives<'_>, native: Native, args: &[u64], returns: usize) -> [u64; 16] {
    let mut cells = Cells([0; 16]);
    cells.0[..args.len()].copy_from_slice(args);
    n.call(native, &mut cells, args.len(), returns).0
}
