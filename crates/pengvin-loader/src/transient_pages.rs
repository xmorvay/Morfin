use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::frame_rate::Patched;
use crate::resolution::{Site, matches, write};

const PAGE: u64 = 1 << 16;
const HELD: usize = 0x75eaeb8;
const TITLE_FLAGS: u64 = 0x280;

pub(crate) const ROOM_PAGES: u64 = 0x2_0000;

const ARRAY_USES: [Site; 4] = [
    Site { at: 0x2473fa1, what: "the transient page array (lea r11)", bytes: &[0x4c, 0x8d, 0x1d, 0x38, 0x6f, 0x17, 0x05] },
    Site { at: 0x2474079, what: "the transient page array (lea r11)", bytes: &[0x4c, 0x8d, 0x1d, 0x60, 0x6e, 0x17, 0x05] },
    Site { at: 0x24740ec, what: "the transient page array (lea r11)", bytes: &[0x4c, 0x8d, 0x1d, 0xed, 0x6d, 0x17, 0x05] },
    Site { at: 0x5eb278d, what: "the transient page array (lea r8)", bytes: &[0x4c, 0x8d, 0x05, 0x4c, 0x87, 0x73, 0x01] },
];

const CHECK: Site = Site {
    at: 0x2473e74,
    what: "the transient pool's check of what a set of render resources asks",
    bytes: &[
        0x48, 0x8b, 0x0d, 0x3d, 0x70, 0x17, 0x05, 0x48, 0x89, 0x45, 0xe0, 0x48, 0xc1, 0xe1, 0x10, 0x48, 0x39, 0xc8,
        0x76, 0x01, 0xcc,
    ],
};

const ALLOCATE: Site = Site {
    at: 0x5f3fcd0,
    what: "the title's call of XMemAllocatePhysicalPages",
    bytes: &[0xff, 0x25, 0x3a, 0x3d, 0x85, 0x00],
};

static BASE: AtomicUsize = AtomicUsize::new(0);
static ARRAY: AtomicUsize = AtomicUsize::new(0);
static GROWING: Mutex<()> = Mutex::new(());

pub(crate) fn room() -> u64 {
    if ARRAY.load(Ordering::Acquire) == 0 { crate::ultrawide::STOCK_POOL_PAGES as u64 } else { ROOM_PAGES }
}

fn lea_code(site: &Site, base: usize, to: usize) -> Option<Vec<u8>> {
    let end = (base + site.at + site.bytes.len()) as i128;
    let disp = i32::try_from(to as i128 - end).ok()?;
    let mut code = site.bytes[..3].to_vec();
    code.extend(disp.to_le_bytes());
    Some(code)
}

fn stub(grow: usize) -> Vec<u8> {
    let mut code = vec![0x50, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xc1, 0x48, 0xb8];
    code.extend((grow as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x20, 0x48, 0x89, 0xc1, 0x58, 0xc3]);
    code
}

extern "win64" fn held_for(asked: u64) -> u64 {
    let base = BASE.load(Ordering::Acquire);
    let array = ARRAY.load(Ordering::Acquire);
    let _growing = GROWING.lock().unwrap_or_else(|e| e.into_inner());
    let held_at = (base + HELD) as *mut u64;
    let held = unsafe { held_at.read() };
    let wanted = asked.div_ceil(PAGE);
    if wanted <= held {
        return held;
    }
    if wanted > ROOM_PAGES {
        tracing::error!(asked_mb = asked >> 20, held_mb = held >> 4, "transient pages: a set of render resources asks more than the page array holds");
        return held;
    }
    let allocate: extern "win64" fn(u64, *mut usize, *mut usize) -> i32 = unsafe { std::mem::transmute(base + ALLOCATE.at) };
    let more = (wanted - held) as usize;
    let mut given = more;
    let pages = unsafe { (array as *mut usize).add(held as usize) };
    if allocate(TITLE_FLAGS, &mut given, pages) != 1 || given != more {
        tracing::error!(asked_mb = asked >> 20, held_mb = held >> 4, "transient pages: no memory for the pages a set of render resources asks");
        return held;
    }
    unsafe { held_at.write(wanted) };
    tracing::info!(from_mb = held >> 4, to_mb = wanted >> 4, "transient pages: grown to what a set of render resources asks");
    wanted
}

fn refused(site: &Site, found: Patched) -> String {
    format!("{} at title+{:#x}: {found:?}", site.what, site.at)
}

unsafe fn move_array(base: usize, size: usize) -> Result<usize, String> {
    for site in &ARRAY_USES {
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            return Err(refused(site, found));
        }
    }
    let first = base + ARRAY_USES[0].at;
    let last = base + ARRAY_USES[3].at + ARRAY_USES[3].bytes.len();
    let array = pengvin_linux::mem::near(first..last, (ROOM_PAGES * 8) as usize)
        .map_err(|_refused| "no memory in reach of the page array's users".to_owned())?;
    let to = array.as_ptr() as usize;
    let codes: Option<Vec<_>> = ARRAY_USES.iter().map(|site| lea_code(site, base, to)).collect();
    let Some(codes) = codes else {
        pengvin_linux::mem::unmap_near(array);
        return Err(format!("the array at {to:#x} is out of reach"));
    };
    for (site, code) in ARRAY_USES.iter().zip(&codes) {
        let done = unsafe { write(base, size, site, code) };
        if done != Patched::Done {
            return Err(refused(site, done));
        }
    }
    Ok(to)
}

unsafe fn hook_check(base: usize, size: usize) -> Result<(), String> {
    for site in [&CHECK, &ALLOCATE] {
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            return Err(refused(site, found));
        }
    }
    let grow = held_for as *const () as usize;
    let call = unsafe { crate::near::emit_near_stub("the transient pool's growth", base + CHECK.at, |_| Some(stub(grow))) };
    let Some(mut call) = call else {
        return Err("no stub in reach of the title's check".to_owned());
    };
    call[0] = 0xe8;
    let mut check = call.to_vec();
    check.extend([0x66, 0x90]);
    match unsafe { write(base, size, &CHECK, &check) } {
        Patched::Done => Ok(()),
        left => Err(refused(&CHECK, left)),
    }
}

#[allow(clippy::missing_safety_doc)]
pub unsafe fn install(base: usize, size: usize) {
    let array = match unsafe { move_array(base, size) } {
        Ok(array) => array,
        Err(why) => {
            println!("transient pages: the page array stays the title's: {why}");
            return;
        }
    };
    BASE.store(base, Ordering::Release);
    ARRAY.store(array, Ordering::Release);
    match unsafe { hook_check(base, size) } {
        Ok(()) => println!("transient pages: the pool grows when the title's render resources ask for more than it holds"),
        Err(why) => println!("transient pages: the pool stays at its boot size: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOCK_ARRAY: usize = 0x75eaee0;

    #[test]
    fn the_array_uses_aim_at_the_array_and_can_be_aimed_elsewhere() {
        const IMAGE: usize = 0x1_4000_0000;
        for site in &ARRAY_USES {
            assert_eq!(lea_code(site, IMAGE, IMAGE + STOCK_ARRAY).as_deref(), Some(site.bytes), "{:#x}", site.at);
            let moved = lea_code(site, IMAGE, IMAGE + 0x7000_0000).unwrap();
            assert_eq!(moved[..3], site.bytes[..3]);
            let disp = i32::from_le_bytes(moved[3..].try_into().unwrap()) as i64;
            assert_eq!((IMAGE + site.at + 7) as i64 + disp, (IMAGE + 0x7000_0000) as i64);
        }
        assert_eq!(lea_code(&ARRAY_USES[0], IMAGE, IMAGE + 0x2473fa8 + (1 << 31)), None);
    }

    #[test]
    #[ignore = "title: needs the title's game_scarlett_master.exe in config.toml's game"]
    fn every_site_checks_out_on_the_title() {
        let image = crate::graphics_settings::title_image().expect("game in config.toml holds the title's exe");
        for site in ARRAY_USES.iter().chain([&CHECK, &ALLOCATE]) {
            assert_eq!(unsafe { matches(image.as_ptr() as usize, image.len(), site) }, Patched::Done, "{}", site.what);
        }
    }
}
