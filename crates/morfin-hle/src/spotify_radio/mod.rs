//! Register one real wheel entry for build 1.0.2.1 before title startup.
//! Only sample the title's selected emitter on its own input thread.
mod icons;
mod mix;
mod native_stations;
mod text_names;
mod tile_store;
mod wheel;
pub use mix::SessionMix;
use std::sync::atomic::{AtomicBool, Ordering};
pub use wheel::publish;

mod sdk {
    pub use morfin_loader::detour;
    use windows_sys::Win32::System::{
        Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess,
    };
    pub(super) fn read<T: Copy + Default>(at: usize) -> Option<T> {
        if !(0x10000..0x8000_0000_0000).contains(&at) {
            return None;
        }
        let mut out = T::default();
        let mut got = 0;
        let len = std::mem::size_of::<T>();
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                at as _,
                (&mut out as *mut T).cast(),
                len,
                &mut got,
            )
        };
        (ok != 0 && got == len).then_some(out)
    }
}
static READY: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}
pub fn install(hash: &str, base: usize) {
    if hash != crate::native_actions::BUILD
        || std::env::var_os("MORFIN_MUSIC_DIR").is_none()
        || std::env::var_os("MORFIN_NO_SPOTIFY").is_some()
    {
        return;
    }
    if sdk::read::<u32>(base + 0x4fd4560) != Some(0xec834856) {
        return;
    }
    let ok = icons::install(base) && text_names::install(base) && native_stations::install(base);
    if ok {
        let metadata = text_names::install_plain(base) && wheel::install(base);
        tracing::info!(target:"morfin::music","Spotify radio metadata ready={metadata}");
        mix::set_base(base);
    }
    READY.store(ok, Ordering::Release);
    tracing::info!("Spotify native station installation ready={ok}");
}

fn live(station: usize, emitter: usize) -> bool {
    if emitter < 0x10000 || emitter >= 0x8000_0000_0000 {
        return false;
    }
    sdk::read::<usize>(emitter + 0x1c0) == Some(station)
        && sdk::read::<u8>(emitter + 0x3d7).is_some_and(|a| a != 0)
        && sdk::read::<u32>(emitter + 0x38c).is_some_and(|a| a != 0)
}

pub(crate) fn sample(base: usize, in_world: bool) {
    if !READY.load(Ordering::Acquire) || native_stations::registered_count() == 0 {
        return;
    }
    let mut playing = false;
    if in_world
        && let Some(station) = native_stations::station_ptr(1)
        && let Some(mgr) = sdk::read::<usize>(base + 0xab5cdf8).filter(|v| *v > 0x10000)
    {
        // Same player emitter getter used by the title's station accessor at 0x127200.
        let get: unsafe extern "win64" fn(usize) -> usize =
            unsafe { std::mem::transmute(base + 0x4fd4560) };
        playing = live(station, unsafe { get(mgr) });
    }
    if ACTIVE.swap(playing, Ordering::AcqRel) != playing {
        tracing::info!("Spotify native station active={playing}");
    }
}
#[test]
fn follows_only_powered_player_emitter() {
    let mut emitter = [0usize; 128];
    let p = emitter.as_mut_ptr() as usize;
    emitter[0x1c0 / 8] = 1234;
    assert!(!live(1234, p));
    unsafe {
        ((p + 0x3d7) as *mut u8).write(1);
        ((p + 0x38c) as *mut u32).write(1);
    }
    assert!(live(1234, p));
    assert!(!live(1235, p));
    std::hint::black_box(emitter);
}
