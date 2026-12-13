// Radio category readers adapted from fxceless/bbc-mods, GPL-3.0-or-later, 2026-12-13.
// https://github.com/fxceless/bbc-mods/blob/bb8d1a4a60ab6babcc72fe759110e43e4cb70560/mods/custom-radio/src/game_bridge.rs
use super::sdk::read;
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Media::Audio::*,
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::Interface,
};
static BASE: AtomicUsize = AtomicUsize::new(0);
pub(super) fn set_base(b: usize) {
    BASE.store(b, Ordering::Release);
}
const RVA_AUDIO_SLIDER_RADIO: usize = 0x09F1_5E98; // index 1 = Music / Radio slider (0..10)
const RVA_AUDIO_SLIDER_MASTER: usize = 0x09F1_5EAC; // Master volume slider (0..10)
const RVA_CAT_TABLE_COUNT: usize = 0x0AA2_82EC;
const RVA_CAT_TABLE_PTR: usize = 0x0AA2_82F8;
const RVA_RADIO_MUSIC_CAT_PTR: usize = 0x0759_4928; // audCategory* (0x3c496eed)
const RVA_RADIO_EXTRA_CAT_PTR: usize = 0x0759_4930; // audCategory* (0xa6a84701)
const HASH_CAT_RADIO: u32 = 0x6E24_E5B7; // JOAAT("radio")
const HASH_CAT_MUSIC: u32 = 0xC946_49CC; // JOAAT("music")
const CAT_DYNAMIC_DELTA_OFF: usize = 0x70;
const CAT_PARENT_IDX_OFF: usize = 0x108;
const CAT_INDEX_OFF: usize = 0x10A;
const CAT_FLAGS_OFF: usize = 0x13C;
fn find_category_ptr(base: usize, target_hash: u32) -> Option<usize> {
    let count = read::<i32>(base + RVA_CAT_TABLE_COUNT).unwrap_or(0);
    if count <= 0 || count > 8192 {
        return None;
    }
    let table = read::<usize>(base + RVA_CAT_TABLE_PTR).filter(|&p| p > 0x10000)?;
    let mut lo: i32 = 0;
    let mut hi: i32 = count - 1;
    while lo <= hi {
        let mid = ((lo as u32 + hi as u32) >> 1) as i32;
        let entry = table + (mid as usize) * 16;
        let h = read::<u32>(entry + 8)?;
        if h < target_hash {
            lo = mid + 1;
        } else if h > target_hash {
            hi = mid - 1;
        } else {
            return read::<usize>(entry).filter(|&p| p > 0x10000);
        }
    }
    None
}
fn find_category_by_index(base: usize, target_idx: i16) -> Option<usize> {
    if target_idx < 0 {
        return None;
    }
    let count = read::<i32>(base + RVA_CAT_TABLE_COUNT).unwrap_or(0);
    if count <= 0 || count > 8192 {
        return None;
    }
    let table = read::<usize>(base + RVA_CAT_TABLE_PTR).filter(|&p| p > 0x10000)?;
    for i in 0..(count as usize) {
        let entry = table + i * 16;
        let Some(cat_ptr) = read::<usize>(entry).filter(|&p| p > 0x10000) else {
            continue;
        };
        if read::<i16>(cat_ptr + CAT_INDEX_OFF) == Some(target_idx) {
            return Some(cat_ptr);
        }
    }
    None
}
fn build_radio_category_chain(base: usize) -> Option<Vec<usize>> {
    let start = find_category_ptr(base, HASH_CAT_RADIO)
        .or_else(|| find_category_ptr(base, HASH_CAT_MUSIC))?;
    let mut chain = Vec::with_capacity(8);
    let mut cur = start;
    for _ in 0..16 {
        if chain.contains(&cur) {
            break;
        }
        chain.push(cur);
        let flags = read::<u8>(cur + CAT_FLAGS_OFF).unwrap_or(0);
        if flags & 1 != 0 {
            break;
        }
        let parent_idx = read::<i16>(cur + CAT_PARENT_IDX_OFF).unwrap_or(-1);
        if parent_idx < 0 {
            break;
        }
        let Some(parent_ptr) = find_category_by_index(base, parent_idx) else {
            break;
        };
        cur = parent_ptr;
    }
    if chain.is_empty() { None } else { Some(chain) }
}
fn read_cat_dynamic_delta_db(cat_ptr: usize) -> f32 {
    read::<f32>(cat_ptr + CAT_DYNAMIC_DELTA_OFF)
        .filter(|db| db.is_finite() && (-120.0..=12.0).contains(db))
        .unwrap_or(0.0)
}
fn gain(radio: u32, master: u32, db: f32) -> f32 {
    if radio == 0 || master == 0 {
        return 0.;
    }
    if radio > 10 || master > 10 || !db.is_finite() {
        return 1.;
    }
    // Ease middle slider positions. Keep explicit mutes and the original session ceiling.
    let level = ((radio * master) as f32 * 0.01).powf(0.60);
    // Keep short dips subtle and converge to the original fade at -48 dB.
    let db = db.clamp(-96., 0.);
    let duck = if db >= -18. {
        db * 0.35
    } else if db > -48. {
        -6.3 + (db + 18.) * 1.39
    } else {
        db
    };
    level * 10f32.powf(duck / 20.)
}
fn envelope(old: f32, target: f32, seconds: f32, in_vehicle: bool) -> f32 {
    let tau = if target < old {
        if target < 0.05 { 0.075 } else { 0.16 }
    } else if in_vehicle {
        0.38
    } else {
        0.24
    };
    if target == 0. || (target - old).abs() < 0.004 {
        return target;
    }
    old + (target - old) * (1. - (-seconds / tau).exp())
}
fn spotify_process(pid: u32) -> bool {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::*};
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        ok != 0
            && String::from_utf16_lossy(&buf[..len as usize])
                .rsplit('\\')
                .next()
                .is_some_and(|v| v.eq_ignore_ascii_case("Spotify.exe"))
    }
}
// Per-channel relative levels, never touch the endpoint or user master/mute.
struct Track {
    control: IChannelAudioVolume,
    session: IAudioSessionControl,
    original: Vec<f32>,
    last: Vec<f32>,
    factor: f32,
}
impl Track {
    fn find() -> Option<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?;
            let mgr: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None).ok()?;
            let list = mgr.GetSessionEnumerator().ok()?;
            for i in 0..list.GetCount().ok()? {
                let Ok(session) = list.GetSession(i) else {
                    continue;
                };
                if session.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let Ok(id) = session.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                if !id.GetProcessId().is_ok_and(spotify_process) {
                    continue;
                }
                let control = session.cast::<IChannelAudioVolume>().ok()?;
                let n = control.GetChannelCount().ok()?;
                if !(1..=32).contains(&n) {
                    return None;
                }
                let mut original = vec![0.; n as usize];
                control.GetAllVolumes(&mut original).ok()?;
                return Some(Self {
                    control,
                    session,
                    last: original.clone(),
                    original,
                    factor: 1.,
                });
            }
            None
        }
    }
    fn apply(&mut self, value: f32) -> bool {
        unsafe {
            let mut current = self.last.clone();
            if self.control.GetAllVolumes(&mut current).is_err()
                || current
                    .iter()
                    .zip(&self.last)
                    .any(|(a, b)| (a - b).abs() > 0.001)
            {
                return false;
            }
            let levels: Vec<_> = self.original.iter().map(|x| x * value).collect();
            if self
                .control
                .SetAllVolumes(&levels, std::ptr::null())
                .is_err()
            {
                return false;
            }
            self.last = levels;
            self.factor = value;
            true
        }
    }
}
impl Drop for Track {
    fn drop(&mut self) {
        if self.factor != 1. {
            self.apply(1.);
        }
    }
}
pub struct SessionMix {
    track: Option<Track>,
    chain: Vec<usize>,
    next: Instant,
    last_tick: Instant,
}
impl Default for SessionMix {
    fn default() -> Self {
        Self {
            track: None,
            chain: vec![],
            next: Instant::now(),
            last_tick: Instant::now(),
        }
    }
}
impl SessionMix {
    pub fn update(&mut self, enabled: bool) {
        if !enabled {
            self.track = None;
            self.next = Instant::now();
            return;
        }
        let b = BASE.load(Ordering::Acquire);
        if b == 0 || Instant::now() < self.next {
            return;
        }
        if self.track.is_none() {
            self.track = Track::find();
            if self.track.is_none() {
                self.next = Instant::now() + Duration::from_secs(1);
                return;
            }
            self.chain = build_radio_category_chain(b).unwrap_or_default();
            tracing::info!(target:"morfin::music","Spotify radio session mix attached");
        }
        let Some(t) = &mut self.track else { return };
        if unsafe { t.session.GetState() }.ok() != Some(AudioSessionStateActive) {
            self.track = None;
            return;
        }
        let mut db = self
            .chain
            .iter()
            .map(|p| read_cat_dynamic_delta_db(*p))
            .sum::<f32>();
        for off in [RVA_RADIO_MUSIC_CAT_PTR, RVA_RADIO_EXTRA_CAT_PTR] {
            if let Some(p) = read::<usize>(b + off).filter(|p| *p > 65536 && *p < 0x8000_0000_0000)
            {
                db = db.min(read_cat_dynamic_delta_db(p));
            }
        }
        let target = gain(
            read(b + RVA_AUDIO_SLIDER_RADIO).unwrap_or(10),
            read(b + RVA_AUDIO_SLIDER_MASTER).unwrap_or(10),
            db,
        );
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_tick).as_secs_f32().min(0.2);
        self.last_tick = now;
        if target == t.factor {
            return;
        }
        let v = envelope(
            t.factor,
            target,
            elapsed,
            !matches!(crate::vehicle::seat(), crate::vehicle::Seat::None),
        );
        if !t.apply(v) {
            self.track = None;
            self.next = Instant::now() + Duration::from_secs(2);
        }
    }
}
#[test]
fn attenuation_only() {
    assert_eq!(gain(10, 10, 12.), 1.);
    assert_eq!(gain(0, 10, 0.), 0.);
    assert!((0.44..0.47).contains(&gain(5, 8, -6.)));
    assert_eq!(gain(10, 0, -3.), 0.);
    assert!(gain(10, 10, -96.) < 0.0001);
    assert_eq!(envelope(0.8, 0., 0.06, true), 0.);
    let car = envelope(0.2, 1., 0.06, true);
    assert!(car > 0.2 && car < envelope(0.2, 1., 0.06, false));
    assert!((envelope(car, 1., 0.06, true) - envelope(0.2, 1., 0.12, true)).abs() < 0.0001);
}

#[test]
fn music_stays_even_through_short_dips() {
    assert!(gain(10, 10, -6.) > 0.78);
    assert!(gain(10, 10, -48.) < 0.004);
    let mut previous = 1.;
    for step in 0..=960 {
        let level = gain(10, 10, -(step as f32) / 10.);
        assert!(level <= previous && level >= 0.);
        previous = level;
    }
    assert!(envelope(1., 0.7, 0.06, false) > 0.90);
    assert!(envelope(1., 0.01, 0.06, true) < 0.5);
}
