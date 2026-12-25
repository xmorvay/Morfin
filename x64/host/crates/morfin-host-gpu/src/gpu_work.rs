//! compare independent GPU changes on one continuous camera. disabled in normal runs.
use std::sync::{OnceLock, atomic::{AtomicU8, AtomicU64, Ordering::Relaxed}};

pub(crate) const MESH: u8 = 1;
pub(crate) const COMPUTE: u8 = 2;
pub(crate) const EMPTY: u8 = 4;
pub(crate) const TAIL: u8 = 8;
pub(crate) const LIGHT: u8 = 16;
const ALL: u8 = MESH | COMPUTE | EMPTY | TAIL | LIGHT;
const TRIAL: u8 = 128;
static ACTIVE: AtomicU8 = AtomicU8::new(0);
static HITS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub(crate) fn configured() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("MORFIN_GPU_WORK").as_deref() {
        Ok("trial") if std::env::var("MORFIN_FRAME_TIMES").as_deref() == Ok("1")
            && std::env::var_os("MORFIN_DATA_DIR").is_some() => TRIAL | ALL,
        Ok("mesh") => MESH,
        Ok("compute") => COMPUTE,
        Ok("empty") => EMPTY,
        Ok("light") => LIGHT,
        Ok("tail") => TAIL,
        Ok("all") => ALL,
        _ => 0,
    })
}

#[inline]
pub(crate) fn enabled(bit: u8) -> bool {
    ACTIVE.load(Relaxed) & bit != 0
}

#[inline]
pub(crate) fn hit(bit: u8) {
    if ACTIVE.load(Relaxed) & TRIAL != 0 {
        HITS[bit.trailing_zeros() as usize].fetch_add(1, Relaxed);
    }
}

fn window(frame: u64) -> u8 {
    match frame.saturating_sub(6400) / 600 {
        1 => MESH,
        3 => COMPUTE,
        5 => LIGHT,
        7 => TAIL,
        9 | 10 => ALL,
        _ => 0,
    }
}

pub(crate) fn present(frame: u64) {
    let mode = configured();
    if mode & TRIAL == 0 {
        if frame == 1 { ACTIVE.store(mode, Relaxed); }
        return;
    }
    if frame >= 6400 && (frame - 6400).is_multiple_of(600) {
        let next = window(frame);
        let prev = ACTIVE.swap(TRIAL | next, Relaxed) & ALL;
        let counts = HITS.each_ref().map(|x| x.swap(0, Relaxed));
        tracing::info!(frame, prev, next, ?counts, "GPU work trial");
    }
}

#[test]
fn trial_restores_the_reference() {
    assert_eq!(window(6399), 0);
    assert_eq!(window(7000), MESH);
    assert_eq!(window(8199), 0);
    assert_eq!(window(8200), COMPUTE);
    assert_eq!(window(9400), LIGHT);
    assert_eq!(window(10600), TAIL);
    assert_eq!(window(11800), ALL);
    assert_eq!(window(12400), ALL);
    assert_eq!(window(13000), 0);
    assert_eq!(window(u64::MAX), 0);
}
