//! Unified ABI v1 mod audio host: 8-slot clips, multi-voice PCM streams, 3D spatial
//! mixer/driver, and APU PCM tap ownership mapped to [`pengvin_mod::audio::AudioApi`].
//!
//! Decoding files and opening streams are synchronous; mods should request playback off
//! the script tick thread.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use libloading::Library;
use pengvin_mod::Utf8;
use pengvin_mod::audio::{AudioApi, PcmTapFn};

pub trait Clip: Send {
    fn volume(&self, level: f32);
    fn is_idle(&self) -> bool {
        false
    }
}
pub type Play = fn(u32, u16, &[f32], f32) -> Option<Box<dyn Clip>>;

pub trait StreamSink: Send {
    fn write(&self, samples: &[f32]) -> usize;
    fn queued_frames(&self) -> usize;
    fn volume(&self, level: f32);
    fn set_paused(&self, _paused: bool) {}
    fn flush(&self) {}
}
pub type OpenStream = fn(u32, u16, f32) -> Option<Box<dyn StreamSink>>;

pub type RegisterPcmTap = fn(PcmTapFn, usize) -> u64;
pub type UnregisterPcmTap = fn(u64) -> bool;

/// Host-supplied audio backend callbacks passed into the mod loader at startup.
#[derive(Clone, Copy)]
pub struct AudioHost {
    pub play_clip: Play,
    pub open_stream: OpenStream,
    pub register_pcm_tap: RegisterPcmTap,
    pub unregister_pcm_tap: UnregisterPcmTap,
}

pub const MAX_STREAMS: usize = 64;
pub const MAX_CLIP_SECONDS: usize = 300;
pub const MAX_CLIP_SLOTS: usize = 8;
pub const MAX_STREAM_WRITE_SAMPLES: usize = 1 << 20;
pub const SPATIAL_SAMPLE_RATE: u32 = 48_000;
pub const MAX_SPATIAL_VOICES: usize = 32;

const _: () = assert!(MAX_STREAM_WRITE_SAMPLES <= (isize::MAX as usize) / size_of::<f32>());

const MAX_FILE_PATH_BYTES: usize = 4096;

pub(crate) struct Channel {
    play: Play,
    state: Mutex<ChannelState>,
}

struct ChannelState {
    closed: bool,
    slots: [Option<Box<dyn Clip>>; MAX_CLIP_SLOTS],
}

impl Channel {
    pub(crate) fn new(play: Play) -> Self {
        Self {
            play,
            state: Mutex::new(ChannelState {
                closed: false,
                slots: std::array::from_fn(|_| None),
            }),
        }
    }

    pub(crate) fn close(&self) {
        let drained = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            std::array::from_fn::<Option<Box<dyn Clip>>, MAX_CLIP_SLOTS, _>(|i| {
                state.slots[i].take()
            })
        };
        drop(drained);
    }

    pub(crate) fn play_pcm_slot(
        &self,
        slot: u32,
        rate: u32,
        channels: u16,
        samples: &[f32],
        gain: f32,
    ) -> bool {
        let Ok(idx) = usize::try_from(slot) else {
            return false;
        };
        if idx >= MAX_CLIP_SLOTS
            || !valid(rate, channels, samples.len())
            || !gain.is_finite()
            || samples.iter().any(|v| !v.is_finite())
        {
            return false;
        }
        let prev = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return false;
            }
            let Some(clip) = (self.play)(rate, channels, samples, gain.clamp(0.0, 1.0)) else {
                return false;
            };
            state.slots[idx].replace(clip)
        };
        drop(prev);
        true
    }

    pub(crate) fn play_file_slot(&self, slot: u32, path: &CStr, gain: f32) -> bool {
        if (slot as usize) >= MAX_CLIP_SLOTS {
            return false;
        }
        use std::os::unix::ffi::OsStrExt;
        if !std::path::Path::new(std::ffi::OsStr::from_bytes(path.to_bytes())).is_file() {
            return false;
        }
        let Some((rate, channels, samples)) = decode(path) else {
            return false;
        };
        self.play_pcm_slot(slot, rate, channels, &samples, gain)
    }

    pub(crate) fn volume_slot(&self, slot: u32, gain: f32) {
        if !gain.is_finite() || (slot as usize) >= MAX_CLIP_SLOTS {
            return;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(clip) = &state.slots[slot as usize] {
            clip.volume(gain.clamp(0.0, 1.0));
        }
    }

    pub(crate) fn stop_slot(&self, slot: u32) {
        if (slot as usize) >= MAX_CLIP_SLOTS {
            return;
        }
        let removed =
            self.state.lock().unwrap_or_else(|e| e.into_inner()).slots[slot as usize].take();
        drop(removed);
    }

    pub(crate) fn is_playing_slot(&self, slot: u32) -> bool {
        if (slot as usize) >= MAX_CLIP_SLOTS {
            return false;
        }
        let mut finished = None;
        let playing = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                false
            } else if let Some(clip) = &state.slots[slot as usize] {
                if clip.is_idle() {
                    finished = state.slots[slot as usize].take();
                    false
                } else {
                    true
                }
            } else {
                false
            }
        };
        drop(finished);
        playing
    }
}

fn valid(rate: u32, channels: u16, len: usize) -> bool {
    let max_len = u64::from(rate) * (MAX_CLIP_SECONDS as u64) * u64::from(channels);
    (8000..=192000).contains(&rate)
        && (1..=2).contains(&channels)
        && len != 0
        && len.is_multiple_of(channels as usize)
        && (len as u64) <= max_len
}

#[derive(Default)]
#[repr(C)]
struct Info {
    frames: i64,
    rate: i32,
    channels: i32,
    format: i32,
    sections: i32,
    seekable: i32,
}

/// libsndfile is optional. Load it only on the first file request, outside
/// the title audio path. A corrupt or unsupported clip leaves playback intact.
fn decode(path: &CStr) -> Option<(u32, u16, Vec<f32>)> {
    type Open = unsafe extern "C" fn(*const c_char, i32, *mut Info) -> *mut c_void;
    type Read = unsafe extern "C" fn(*mut c_void, *mut f32, i64) -> i64;
    type Close = unsafe extern "C" fn(*mut c_void) -> i32;
    struct File(*mut c_void, Close);
    impl Drop for File {
        fn drop(&mut self) {
            // SAFETY: unique handle closed before the library goes away.
            unsafe { (self.1)(self.0) };
        }
    }
    static LIB: std::sync::OnceLock<Option<Library>> = std::sync::OnceLock::new();
    // SAFETY: standard Linux libsndfile ABI. No file pointer escapes this function.
    let lib = LIB
        .get_or_init(|| unsafe { Library::new("libsndfile.so.1") }.ok())
        .as_ref()?;
    let open = unsafe { lib.get::<Open>(b"sf_open\0") }.ok()?;
    let read = unsafe { lib.get::<Read>(b"sf_readf_float\0") }.ok()?;
    let close = unsafe { lib.get::<Close>(b"sf_close\0") }.ok()?;
    let mut info = Info::default();
    let ptr = unsafe { open(path.as_ptr(), 0x10, &mut info) };
    if ptr.is_null() {
        return None;
    }
    let file = File(ptr, *close);
    let channels = u16::try_from(info.channels).ok()?;
    let rate = u32::try_from(info.rate).ok()?;
    let len = usize::try_from(info.frames)
        .ok()?
        .checked_mul(usize::from(channels))?;
    if !valid(rate, channels, len) {
        return None;
    }
    let mut samples = vec![0.0; len];
    // SAFETY: len holds exactly the requested frames in the file's channel layout.
    (unsafe { read(file.0, samples.as_mut_ptr(), info.frames) } == info.frames)
        .then_some((rate, channels, samples))
}

struct ActiveStream {
    handle: u32,
    channels: u16,
    sink: Box<dyn StreamSink>,
}

struct PoolState {
    closed: bool,
    opening: usize,
    next_handle: u32,
    streams: Vec<ActiveStream>,
}

pub(crate) struct StreamPool {
    open: OpenStream,
    state: Mutex<PoolState>,
}

impl StreamPool {
    pub(crate) fn new(open: OpenStream) -> Self {
        Self {
            open,
            state: Mutex::new(PoolState {
                closed: false,
                opening: 0,
                next_handle: 1,
                streams: Vec::new(),
            }),
        }
    }

    pub(crate) fn open_voice(&self, rate: u32, channels: u16, gain: f32) -> u32 {
        if !(8000..=192000).contains(&rate) || !(1..=2).contains(&channels) || !gain.is_finite() {
            return 0;
        }
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed || state.streams.len() + state.opening >= MAX_STREAMS {
                return 0;
            }
            state.opening += 1;
        }
        struct OpeningGuard<'a> {
            state: &'a Mutex<PoolState>,
            active: bool,
        }
        impl Drop for OpeningGuard<'_> {
            fn drop(&mut self) {
                if self.active {
                    self.state.lock().unwrap_or_else(|e| e.into_inner()).opening -= 1;
                }
            }
        }
        let mut guard = OpeningGuard {
            state: &self.state,
            active: true,
        };
        let opened = (self.open)(rate, channels, gain.clamp(0.0, 1.0));
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.opening -= 1;
        guard.active = false;
        drop(guard);

        let Some(sink) = opened else {
            return 0;
        };
        if state.closed || state.streams.len() >= MAX_STREAMS {
            drop(state);
            drop(sink);
            return 0;
        }
        let handle = loop {
            let candidate = state.next_handle;
            state.next_handle = state.next_handle.wrapping_add(1).max(1);
            if !state.streams.iter().any(|s| s.handle == candidate) {
                break candidate;
            }
        };
        state.streams.push(ActiveStream {
            handle,
            channels,
            sink,
        });
        handle
    }

    pub(crate) fn write(&self, handle: u32, samples: &[f32]) -> usize {
        if handle == 0 || samples.is_empty() || samples.iter().any(|v| !v.is_finite()) {
            return 0;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stream) = state.streams.iter().find(|s| s.handle == handle) else {
            return 0;
        };
        if !samples.len().is_multiple_of(usize::from(stream.channels)) {
            return 0;
        }
        stream.sink.write(samples)
    }

    pub(crate) fn queued(&self, handle: u32) -> usize {
        if handle == 0 {
            return 0;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .streams
            .iter()
            .find(|s| s.handle == handle)
            .map_or(0, |s| s.sink.queued_frames())
    }

    pub(crate) fn set_volume(&self, handle: u32, gain: f32) {
        if handle == 0 || !gain.is_finite() {
            return;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stream) = state.streams.iter().find(|s| s.handle == handle) {
            stream.sink.volume(gain.clamp(0.0, 1.0));
        }
    }

    pub(crate) fn set_paused(&self, handle: u32, paused: bool) -> bool {
        if handle == 0 {
            return false;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stream) = state.streams.iter().find(|s| s.handle == handle) else {
            return false;
        };
        stream.sink.set_paused(paused);
        true
    }

    pub(crate) fn flush(&self, handle: u32) -> bool {
        if handle == 0 {
            return false;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stream) = state.streams.iter().find(|s| s.handle == handle) else {
            return false;
        };
        stream.sink.flush();
        true
    }

    pub(crate) fn close_voice(&self, handle: u32) {
        if handle == 0 {
            return;
        }
        let removed = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state
                .streams
                .iter()
                .position(|s| s.handle == handle)
                .map(|idx| state.streams.swap_remove(idx))
        };
        drop(removed);
    }

    pub(crate) fn close_all(&self) {
        let drained = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            std::mem::take(&mut state.streams)
        };
        drop(drained);
    }
}

const SVF_Q_DAMP: f32 = std::f32::consts::SQRT_2;
const SPATIAL_BLOCK_FRAMES: usize = 480;
const SPATIAL_TARGET_QUEUED_FRAMES: usize = SPATIAL_BLOCK_FRAMES * 4;

struct SpatialVoice {
    id: u32,
    samples: Vec<f32>,
    pos: f64,
    step: f64,
    x: f32,
    y: f32,
    z: f32,
    near: f32,
    far: f32,
    volume: f32,
    cutoff_hz: f32,
    svf_low: f32,
    svf_band: f32,
}

impl SpatialVoice {
    fn svf_step(&mut self, input: f32) -> f32 {
        if self.cutoff_hz <= 0.0 {
            return input;
        }
        // 2x oversampled Chamberlin SVF stays unconditionally stable across 20..=15_000 Hz.
        let f = 2.0
            * (std::f32::consts::PI * self.cutoff_hz / (2.0 * SPATIAL_SAMPLE_RATE as f32)).sin();
        for _ in 0..2 {
            self.svf_low += f * self.svf_band;
            let high = input - self.svf_low - SVF_Q_DAMP * self.svf_band;
            self.svf_band += f * high;
        }
        self.svf_low
    }
}

/// Pure-Rust 48 kHz stereo f32 3D spatial audio mixer supporting up to 32 simultaneous emitters.
///
/// Uses right-handed Z-up world coordinates (`+X` right, `+Y` forward at `yaw_rad = 0`, `+Z` up).
pub struct SpatialMixer {
    listener_x: f32,
    listener_y: f32,
    listener_z: f32,
    listener_yaw: f32,
    next_id: u32,
    voices: Vec<SpatialVoice>,
}

impl Default for SpatialMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl SpatialMixer {
    pub fn new() -> Self {
        Self {
            listener_x: 0.0,
            listener_y: 0.0,
            listener_z: 0.0,
            listener_yaw: 0.0,
            next_id: 1,
            voices: Vec::new(),
        }
    }

    pub fn set_listener(&mut self, x: f32, y: f32, z: f32, yaw_rad: f32) {
        if x.is_finite() && y.is_finite() && z.is_finite() && yaw_rad.is_finite() {
            self.listener_x = x;
            self.listener_y = y;
            self.listener_z = z;
            self.listener_yaw = yaw_rad;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn play_at(
        &mut self,
        pcm: &[f32],
        rate: u32,
        channels: u16,
        x: f32,
        y: f32,
        z: f32,
        near: f32,
        far: f32,
        volume: f32,
    ) -> u32 {
        if self.voices.len() >= MAX_SPATIAL_VOICES
            || !valid(rate, channels, pcm.len())
            || !x.is_finite()
            || !y.is_finite()
            || !z.is_finite()
            || !near.is_finite()
            || !far.is_finite()
            || !volume.is_finite()
            || pcm.iter().any(|s| !s.is_finite())
        {
            return 0;
        }
        let mono = if channels == 1 {
            pcm.to_vec()
        } else {
            pcm.as_chunks::<2>()
                .0
                .iter()
                .map(|lr| 0.5 * (lr[0] + lr[1]))
                .collect()
        };
        let near = near.max(0.001);
        let far = far.max(near + 0.001);
        let id = loop {
            let candidate = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            if !self.voices.iter().any(|v| v.id == candidate) {
                break candidate;
            }
        };
        self.voices.push(SpatialVoice {
            id,
            samples: mono,
            pos: 0.0,
            step: f64::from(rate) / f64::from(SPATIAL_SAMPLE_RATE),
            x,
            y,
            z,
            near,
            far,
            volume: volume.clamp(0.0, 1.0),
            cutoff_hz: 0.0,
            svf_low: 0.0,
            svf_band: 0.0,
        });
        id
    }

    pub fn move_voice(&mut self, id: u32, x: f32, y: f32, z: f32) -> bool {
        if id == 0 || !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return false;
        }
        let Some(voice) = self.voices.iter_mut().find(|v| v.id == id) else {
            return false;
        };
        voice.x = x;
        voice.y = y;
        voice.z = z;
        true
    }

    pub fn set_voice_volume(&mut self, id: u32, vol: f32) -> bool {
        if id == 0 || !vol.is_finite() {
            return false;
        }
        let Some(voice) = self.voices.iter_mut().find(|v| v.id == id) else {
            return false;
        };
        voice.volume = vol.clamp(0.0, 1.0);
        true
    }

    /// Sets the per-voice Chamberlin SVF low-pass cutoff in Hz. Values `<= 0` or `>= 20_000`
    /// bypass the filter; finite values in `20..20_000` enable low-pass filtering.
    pub fn set_voice_filter(&mut self, id: u32, cutoff_hz: f32) -> bool {
        if id == 0 || !cutoff_hz.is_finite() {
            return false;
        }
        let Some(voice) = self.voices.iter_mut().find(|v| v.id == id) else {
            return false;
        };
        voice.cutoff_hz = if cutoff_hz <= 0.0 || cutoff_hz >= 20_000.0 {
            0.0
        } else {
            cutoff_hz.clamp(20.0, 15_000.0)
        };
        true
    }

    pub fn stop_voice(&mut self, id: u32) -> bool {
        if id == 0 {
            return false;
        }
        let Some(idx) = self.voices.iter().position(|v| v.id == id) else {
            return false;
        };
        self.voices.swap_remove(idx);
        true
    }

    pub fn is_voice_playing(&self, id: u32) -> bool {
        id != 0 && self.voices.iter().any(|v| v.id == id)
    }

    pub fn active_voice_count(&self) -> usize {
        self.voices.len()
    }

    /// Renders one interleaved 48 kHz stereo block into `out_stereo`, advancing and retiring
    /// completed voices deterministically.
    pub fn mix_block(&mut self, out_stereo: &mut [f32]) {
        out_stereo.fill(0.0);
        let frames = out_stereo.len() / 2;
        if frames == 0 || self.voices.is_empty() {
            return;
        }
        let fwd_x = -self.listener_yaw.sin();
        let fwd_y = self.listener_yaw.cos();
        let right_x = self.listener_yaw.cos();
        let right_y = self.listener_yaw.sin();
        let (lx, ly, lz) = (self.listener_x, self.listener_y, self.listener_z);

        let mut i = 0;
        while i < self.voices.len() {
            let voice = &mut self.voices[i];
            let dx = voice.x - lx;
            let dy = voice.y - ly;
            let dz = voice.z - lz;
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            let dist_gain = if dist <= voice.near {
                1.0
            } else if dist >= voice.far {
                0.0
            } else {
                let t = (dist - voice.near) / (voice.far - voice.near);
                let inv = 1.0 - t;
                inv * inv
            };
            let (pan, front_dot) = if dist < 1e-4 {
                (0.0, 1.0)
            } else {
                let r = ((dx * right_x + dy * right_y) / dist).clamp(-1.0, 1.0);
                let f = ((dx * fwd_x + dy * fwd_y) / dist).clamp(-1.0, 1.0);
                (r, f)
            };
            let rear_gain = if front_dot < 0.0 {
                1.0 + 0.35 * front_dot
            } else {
                1.0
            };
            let theta = (pan + 1.0) * 0.25 * std::f32::consts::PI;
            let total_gain = voice.volume * dist_gain * rear_gain;
            let gain_l = total_gain * theta.cos();
            let gain_r = total_gain * theta.sin();

            let len = voice.samples.len();
            let mut finished = false;
            for frame in 0..frames {
                let idx = voice.pos as usize;
                if idx >= len {
                    finished = true;
                    break;
                }
                let frac = (voice.pos - idx as f64) as f32;
                let s0 = voice.samples[idx];
                let s1 = if idx + 1 < len {
                    voice.samples[idx + 1]
                } else {
                    0.0
                };
                let sample = s0 + (s1 - s0) * frac;
                let filtered = voice.svf_step(sample);
                out_stereo[frame * 2] += filtered * gain_l;
                out_stereo[frame * 2 + 1] += filtered * gain_r;
                voice.pos += voice.step;
            }
            if finished || (voice.pos as usize) >= len {
                self.voices.swap_remove(i);
            } else {
                i += 1;
            }
        }

        for s in &mut out_stereo[..frames * 2] {
            *s = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
    }

    pub fn spawn_driver(open: OpenStream) -> Option<SpatialDriver> {
        SpatialDriver::start(open)
    }
}

struct SpatialDriverWake {
    stop: AtomicBool,
    lock: Mutex<bool>,
    cv: Condvar,
}

/// Background thread driver that pumps [`SpatialMixer`] blocks into a [`StreamSink`].
pub struct SpatialDriver {
    mixer: Arc<Mutex<SpatialMixer>>,
    wake: Arc<SpatialDriverWake>,
    worker: Option<JoinHandle<()>>,
}

impl SpatialDriver {
    pub fn start(open: OpenStream) -> Option<Self> {
        let sink = open(SPATIAL_SAMPLE_RATE, 2, 1.0)?;
        let mixer = Arc::new(Mutex::new(SpatialMixer::new()));
        let wake = Arc::new(SpatialDriverWake {
            stop: AtomicBool::new(false),
            lock: Mutex::new(false),
            cv: Condvar::new(),
        });
        let thread_mixer = Arc::clone(&mixer);
        let thread_wake = Arc::clone(&wake);
        let worker = thread::Builder::new()
            .name("pengvin spatial mixer".into())
            .spawn(move || {
                let mut block = vec![0.0f32; SPATIAL_BLOCK_FRAMES * 2];
                while !thread_wake.stop.load(Ordering::Acquire) {
                    let has_voices = thread_mixer
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .active_voice_count()
                        > 0;
                    if has_voices && sink.queued_frames() < SPATIAL_TARGET_QUEUED_FRAMES {
                        {
                            let mut m = thread_mixer.lock().unwrap_or_else(|e| e.into_inner());
                            m.mix_block(&mut block);
                        }
                        let _ = sink.write(&block);
                        continue;
                    }
                    let guard = thread_wake.lock.lock().unwrap_or_else(|e| e.into_inner());
                    if thread_wake.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = thread_wake
                        .cv
                        .wait_timeout(guard, Duration::from_millis(5))
                        .unwrap_or_else(|e| e.into_inner());
                }
                drop(sink);
            })
            .ok()?;
        Some(Self {
            mixer,
            wake,
            worker: Some(worker),
        })
    }

    pub fn set_listener(&self, x: f32, y: f32, z: f32, yaw_rad: f32) {
        self.mixer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_listener(x, y, z, yaw_rad);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn play_at(
        &self,
        pcm: &[f32],
        rate: u32,
        channels: u16,
        x: f32,
        y: f32,
        z: f32,
        near: f32,
        far: f32,
        volume: f32,
    ) -> u32 {
        let id = self
            .mixer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .play_at(pcm, rate, channels, x, y, z, near, far, volume);
        if id != 0 {
            let _guard = self.wake.lock.lock().unwrap_or_else(|e| e.into_inner());
            self.wake.cv.notify_one();
        }
        id
    }

    pub fn move_voice(&self, id: u32, x: f32, y: f32, z: f32) -> bool {
        self.mixer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .move_voice(id, x, y, z)
    }

    pub fn set_voice_volume(&self, id: u32, vol: f32) -> bool {
        self.mixer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_voice_volume(id, vol)
    }

    pub fn set_voice_filter(&self, id: u32, cutoff_hz: f32) -> bool {
        self.mixer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_voice_filter(id, cutoff_hz)
    }

    pub fn stop_voice(&self, id: u32) -> bool {
        self.mixer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop_voice(id)
    }

    pub fn is_voice_playing(&self, id: u32) -> bool {
        self.mixer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_voice_playing(id)
    }

    pub fn close(&mut self) {
        self.wake.stop.store(true, Ordering::Release);
        {
            let mut flag = self.wake.lock.lock().unwrap_or_else(|e| e.into_inner());
            *flag = true;
            self.wake.cv.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for SpatialDriver {
    fn drop(&mut self) {
        self.close();
    }
}

/// Per-mod audio service owning 8 clip slots, a stream pool, a lazy spatial driver,
/// and tracked APU PCM tap handles for [`pengvin_mod::audio::AudioApi`].
pub(crate) struct Client {
    clips: Channel,
    streams: StreamPool,
    open_stream: OpenStream,
    spatial: Mutex<Option<SpatialDriver>>,
    register_pcm_tap: RegisterPcmTap,
    unregister_pcm_tap: UnregisterPcmTap,
    apu_taps: Mutex<Vec<u64>>,
    closed: AtomicBool,
}

impl Client {
    pub(crate) fn new(host: AudioHost) -> Self {
        Self {
            clips: Channel::new(host.play_clip),
            streams: StreamPool::new(host.open_stream),
            open_stream: host.open_stream,
            spatial: Mutex::new(None),
            register_pcm_tap: host.register_pcm_tap,
            unregister_pcm_tap: host.unregister_pcm_tap,
            apu_taps: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        }
    }

    /// # Safety
    /// This client must remain pinned and outlive all copies of the returned [`AudioApi`].
    pub(crate) unsafe fn api(&self) -> AudioApi {
        AudioApi {
            ctx: std::ptr::from_ref(self) as usize,
            clip_play_file: clip_play_file_ffi,
            clip_play_pcm: clip_play_pcm_ffi,
            clip_set_volume: clip_set_volume_ffi,
            clip_stop: clip_stop_ffi,
            clip_is_playing: clip_is_playing_ffi,
            stream_open: stream_open_ffi,
            stream_write: stream_write_ffi,
            stream_queued: stream_queued_ffi,
            stream_set_volume: stream_set_volume_ffi,
            stream_set_paused: stream_set_paused_ffi,
            stream_flush: stream_flush_ffi,
            stream_close: stream_close_ffi,
            spatial_set_listener: spatial_set_listener_ffi,
            spatial_play_at: spatial_play_at_ffi,
            spatial_move_voice: spatial_move_voice_ffi,
            spatial_set_volume: spatial_set_volume_ffi,
            spatial_set_filter: spatial_set_filter_ffi,
            spatial_stop_voice: spatial_stop_voice_ffi,
            spatial_is_playing: spatial_is_playing_ffi,
            register_apu_tap: register_apu_tap_ffi,
            unregister_apu_tap: unregister_apu_tap_ffi,
        }
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.clips.close();
        self.streams.close_all();
        let driver = self
            .spatial
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(driver);
        let taps = std::mem::take(&mut *self.apu_taps.lock().unwrap_or_else(|e| e.into_inner()));
        for handle in taps {
            (self.unregister_pcm_tap)(handle);
        }
    }

    fn with_spatial<R>(&self, spawn: bool, f: impl FnOnce(&SpatialDriver) -> R) -> Option<R> {
        let mut guard = self.spatial.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        if guard.is_none() && spawn {
            *guard = SpatialDriver::start(self.open_stream);
        }
        guard.as_ref().map(f)
    }

    fn register_apu_tap(&self, callback: PcmTapFn, user: usize) -> u64 {
        if self.closed.load(Ordering::Acquire) {
            return 0;
        }
        let mut taps = self.apu_taps.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return 0;
        }
        let handle = (self.register_pcm_tap)(callback, user);
        if handle != 0 {
            taps.push(handle);
        }
        handle
    }

    fn unregister_apu_tap(&self, handle: u64) -> bool {
        if handle == 0 {
            return false;
        }
        {
            let mut taps = self.apu_taps.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pos) = taps.iter().position(|&h| h == handle) else {
                return false;
            };
            taps.swap_remove(pos);
        }
        (self.unregister_pcm_tap)(handle)
    }
}

// SAFETY: `ctx` is a live pinned `Client` address when non-zero.
unsafe fn client_ref<'a>(ctx: usize) -> Option<&'a Client> {
    (ctx != 0).then(|| unsafe { &*(ctx as *const Client) })
}

unsafe extern "C" fn clip_play_file_ffi(ctx: usize, slot: u32, path: Utf8, gain: f32) -> bool {
    let Some(c) = (unsafe { client_ref(ctx) }) else {
        return false;
    };
    let Some(text) = (unsafe { path.text(MAX_FILE_PATH_BYTES) }) else {
        return false;
    };
    if text.is_empty() {
        return false;
    }
    let Ok(cstr) = CString::new(text) else {
        return false;
    };
    c.clips.play_file_slot(slot, &cstr, gain)
}

unsafe extern "C" fn clip_play_pcm_ffi(
    ctx: usize,
    slot: u32,
    rate: u32,
    channels: u16,
    samples: *const f32,
    sample_count: usize,
    gain: f32,
) -> bool {
    let Some(c) = (unsafe { client_ref(ctx) }) else {
        return false;
    };
    if samples.is_null() || !samples.is_aligned() || !valid(rate, channels, sample_count) {
        return false;
    }
    // SAFETY: caller lends `sample_count` interleaved samples for this call.
    let slice = unsafe { std::slice::from_raw_parts(samples, sample_count) };
    c.clips.play_pcm_slot(slot, rate, channels, slice, gain)
}

unsafe extern "C" fn clip_set_volume_ffi(ctx: usize, slot: u32, gain: f32) {
    if let Some(c) = unsafe { client_ref(ctx) } {
        c.clips.volume_slot(slot, gain);
    }
}

unsafe extern "C" fn clip_stop_ffi(ctx: usize, slot: u32) {
    if let Some(c) = unsafe { client_ref(ctx) } {
        c.clips.stop_slot(slot);
    }
}

unsafe extern "C" fn clip_is_playing_ffi(ctx: usize, slot: u32) -> bool {
    unsafe { client_ref(ctx) }.is_some_and(|c| c.clips.is_playing_slot(slot))
}

unsafe extern "C" fn stream_open_ffi(ctx: usize, rate: u32, channels: u16, gain: f32) -> u32 {
    unsafe { client_ref(ctx) }.map_or(0, |c| c.streams.open_voice(rate, channels, gain))
}

unsafe extern "C" fn stream_write_ffi(
    ctx: usize,
    handle: u32,
    samples: *const f32,
    sample_count: usize,
) -> usize {
    let Some(c) = (unsafe { client_ref(ctx) }) else {
        return 0;
    };
    if handle == 0
        || sample_count == 0
        || sample_count > MAX_STREAM_WRITE_SAMPLES
        || samples.is_null()
        || !samples.is_aligned()
    {
        return 0;
    }
    // SAFETY: caller lends `sample_count` interleaved samples for this call.
    let slice = unsafe { std::slice::from_raw_parts(samples, sample_count) };
    c.streams.write(handle, slice)
}

unsafe extern "C" fn stream_queued_ffi(ctx: usize, handle: u32) -> usize {
    unsafe { client_ref(ctx) }.map_or(0, |c| c.streams.queued(handle))
}

unsafe extern "C" fn stream_set_volume_ffi(ctx: usize, handle: u32, gain: f32) {
    if let Some(c) = unsafe { client_ref(ctx) } {
        c.streams.set_volume(handle, gain);
    }
}

unsafe extern "C" fn stream_set_paused_ffi(ctx: usize, handle: u32, paused: bool) -> bool {
    unsafe { client_ref(ctx) }.is_some_and(|c| c.streams.set_paused(handle, paused))
}

unsafe extern "C" fn stream_flush_ffi(ctx: usize, handle: u32) -> bool {
    unsafe { client_ref(ctx) }.is_some_and(|c| c.streams.flush(handle))
}

unsafe extern "C" fn stream_close_ffi(ctx: usize, handle: u32) {
    if let Some(c) = unsafe { client_ref(ctx) } {
        c.streams.close_voice(handle);
    }
}

unsafe extern "C" fn spatial_set_listener_ffi(ctx: usize, x: f32, y: f32, z: f32, yaw_rad: f32) {
    if let Some(c) = unsafe { client_ref(ctx) } {
        let _ = c.with_spatial(true, |d| d.set_listener(x, y, z, yaw_rad));
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn spatial_play_at_ffi(
    ctx: usize,
    samples: *const f32,
    sample_count: usize,
    rate: u32,
    channels: u16,
    x: f32,
    y: f32,
    z: f32,
    near: f32,
    far: f32,
    volume: f32,
) -> u32 {
    let Some(c) = (unsafe { client_ref(ctx) }) else {
        return 0;
    };
    if samples.is_null() || !samples.is_aligned() || !valid(rate, channels, sample_count) {
        return 0;
    }
    // SAFETY: caller lends `sample_count` samples for this synchronous call.
    let pcm = unsafe { std::slice::from_raw_parts(samples, sample_count) };
    c.with_spatial(true, |d| {
        d.play_at(pcm, rate, channels, x, y, z, near, far, volume)
    })
    .unwrap_or(0)
}

unsafe extern "C" fn spatial_move_voice_ffi(
    ctx: usize,
    voice: u32,
    x: f32,
    y: f32,
    z: f32,
) -> bool {
    unsafe { client_ref(ctx) }
        .and_then(|c| c.with_spatial(false, |d| d.move_voice(voice, x, y, z)))
        .unwrap_or(false)
}

unsafe extern "C" fn spatial_set_volume_ffi(ctx: usize, voice: u32, volume: f32) -> bool {
    unsafe { client_ref(ctx) }
        .and_then(|c| c.with_spatial(false, |d| d.set_voice_volume(voice, volume)))
        .unwrap_or(false)
}

unsafe extern "C" fn spatial_set_filter_ffi(ctx: usize, voice: u32, cutoff_hz: f32) -> bool {
    unsafe { client_ref(ctx) }
        .and_then(|c| c.with_spatial(false, |d| d.set_voice_filter(voice, cutoff_hz)))
        .unwrap_or(false)
}

unsafe extern "C" fn spatial_stop_voice_ffi(ctx: usize, voice: u32) -> bool {
    unsafe { client_ref(ctx) }
        .and_then(|c| c.with_spatial(false, |d| d.stop_voice(voice)))
        .unwrap_or(false)
}

unsafe extern "C" fn spatial_is_playing_ffi(ctx: usize, voice: u32) -> bool {
    unsafe { client_ref(ctx) }
        .and_then(|c| c.with_spatial(false, |d| d.is_voice_playing(voice)))
        .unwrap_or(false)
}

unsafe extern "C" fn register_apu_tap_ffi(ctx: usize, callback: PcmTapFn, user: usize) -> u64 {
    unsafe { client_ref(ctx) }.map_or(0, |c| c.register_apu_tap(callback, user))
}

unsafe extern "C" fn unregister_apu_tap_ffi(ctx: usize, handle: u64) -> bool {
    unsafe { client_ref(ctx) }.is_some_and(|c| c.unregister_apu_tap(handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_mod::audio::Audio;
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    fn noop_play(_: u32, _: u16, _: &[f32], _: f32) -> Option<Box<dyn Clip>> {
        None
    }

    fn noop_stream(_: u32, _: u16, _: f32) -> Option<Box<dyn StreamSink>> {
        None
    }

    fn noop_reg_tap(_: PcmTapFn, _: usize) -> u64 {
        0
    }

    fn noop_unreg_tap(_: u64) -> bool {
        false
    }

    #[test]
    fn clip_replacement_validates_frames_and_cannot_reopen_a_closed_client() {
        struct Voice;
        impl Clip for Voice {
            fn volume(&self, _: f32) {}
        }
        let client = Client::new(AudioHost {
            play_clip: |_, _, _, gain| {
                assert_eq!(gain, 1.0);
                Some(Box::new(Voice))
            },
            open_stream: noop_stream,
            register_pcm_tap: noop_reg_tap,
            unregister_pcm_tap: noop_unreg_tap,
        });
        let audio = Audio::new(unsafe { client.api() });

        assert!(audio.play_pcm(0, 48000, 2, &[0.0, 1.0], 2.0));
        for (rate, ch, data) in [
            (7999, 2, &[0.0, 1.0][..]),
            (48000, 3, &[0.0, 1.0]),
            (48000, 2, &[0.0]),
            (48000, 2, &[0.0, f32::NAN]),
        ] {
            assert!(!audio.play_pcm(0, rate, ch, data, 1.0));
        }
        assert!(audio.is_clip_playing(0));
        audio.stop_clip(0);
        assert!(!audio.is_clip_playing(0));
        let raw_words = [0u32; 8];
        // SAFETY: offset by 1 byte inside an aligned `[u32; 8]` produces a non-null, unaligned `*const f32`.
        let unaligned_f32 = unsafe { raw_words.as_ptr().cast::<u8>().add(1).cast::<f32>() };
        assert!(!unaligned_f32.is_aligned());
        assert!(!unsafe {
            clip_play_pcm_ffi(
                std::ptr::from_ref(&client) as usize,
                0,
                48000,
                2,
                unaligned_f32,
                2,
                1.0,
            )
        });
        assert!(!audio.is_clip_playing(0));
        client.close();
        audio.stop_clip(0);
        assert!(!audio.play_pcm(0, 48000, 2, &[0.0, 1.0], 1.0));
    }

    #[test]
    fn multi_slot_clips_track_eight_independent_slots_idle_state_and_five_minute_limit() {
        struct IdleVoice(Arc<AtomicBool>);
        impl Clip for IdleVoice {
            fn volume(&self, _: f32) {}
            fn is_idle(&self) -> bool {
                self.0.load(Ordering::Acquire)
            }
        }

        static NEXT_IDLE: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
        let client = Client::new(AudioHost {
            play_clip: |_, _, _, _| {
                let flag = NEXT_IDLE
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
                Some(Box::new(IdleVoice(flag)))
            },
            open_stream: noop_stream,
            register_pcm_tap: noop_reg_tap,
            unregister_pcm_tap: noop_unreg_tap,
        });
        let audio = Audio::new(unsafe { client.api() });

        // 300-second ceiling accepted, 300s + 1 frame rejected.
        assert!(valid(8000, 1, 8000 * 300));
        assert!(!valid(8000, 1, 8000 * 300 + 1));
        assert!(valid(48000, 2, 48000 * 300 * 2));
        assert!(!valid(48000, 2, 48000 * 300 * 2 + 2));

        let flags: Vec<Arc<AtomicBool>> = (0..MAX_CLIP_SLOTS)
            .map(|_| Arc::new(AtomicBool::new(false)))
            .collect();
        for (slot, flag) in flags.iter().enumerate() {
            *NEXT_IDLE.lock().unwrap() = Some(Arc::clone(flag));
            assert!(
                audio.play_pcm(slot as u32, 48000, 2, &[0.25, -0.25], 0.8),
                "slot {slot}"
            );
            assert!(audio.is_clip_playing(slot as u32), "slot {slot}");
        }
        assert!(!audio.play_pcm(MAX_CLIP_SLOTS as u32, 48000, 2, &[0.0, 0.0], 1.0));
        assert!(!audio.is_clip_playing(MAX_CLIP_SLOTS as u32));

        flags[3].store(true, Ordering::Release);
        assert!(!audio.is_clip_playing(3));
        assert!(audio.is_clip_playing(2));
        assert!(audio.is_clip_playing(4));

        audio.stop_clip(0);
        assert!(!audio.is_clip_playing(0));
        assert!(audio.is_clip_playing(7));

        client.close();
        for slot in 0..MAX_CLIP_SLOTS {
            assert!(!audio.is_clip_playing(slot as u32));
        }
    }

    #[test]
    fn stream_pool_caps_concurrency_validates_writes_and_closes_cleanly() {
        static DROPPED: AtomicUsize = AtomicUsize::new(0);
        static LAST_GAIN_BITS: AtomicUsize = AtomicUsize::new(0);

        struct Voice {
            channels: u16,
            buffered: Arc<Mutex<Vec<f32>>>,
            paused: Arc<AtomicBool>,
        }
        impl StreamSink for Voice {
            fn write(&self, samples: &[f32]) -> usize {
                let mut buf = self.buffered.lock().unwrap();
                buf.extend_from_slice(samples);
                samples.len()
            }
            fn queued_frames(&self) -> usize {
                self.buffered.lock().unwrap().len() / usize::from(self.channels)
            }
            fn volume(&self, level: f32) {
                LAST_GAIN_BITS.store(level.to_bits() as usize, Ordering::Relaxed);
            }
            fn set_paused(&self, paused: bool) {
                self.paused.store(paused, Ordering::Release);
            }
            fn flush(&self) {
                self.buffered.lock().unwrap().clear();
            }
        }
        impl Drop for Voice {
            fn drop(&mut self) {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        }

        DROPPED.store(0, Ordering::Relaxed);
        let client = Client::new(AudioHost {
            play_clip: noop_play,
            open_stream: |_, channels, gain| {
                LAST_GAIN_BITS.store(gain.to_bits() as usize, Ordering::Relaxed);
                Some(Box::new(Voice {
                    channels,
                    buffered: Arc::new(Mutex::new(Vec::new())),
                    paused: Arc::new(AtomicBool::new(false)),
                }))
            },
            register_pcm_tap: noop_reg_tap,
            unregister_pcm_tap: noop_unreg_tap,
        });
        let audio = Audio::new(unsafe { client.api() });

        assert_eq!(MAX_STREAMS, 64);

        for (rate, ch, gain) in [
            (7999, 2, 1.0_f32),
            (192001, 2, 1.0),
            (48000, 0, 1.0),
            (48000, 3, 1.0),
            (48000, 2, f32::NAN),
            (48000, 2, f32::INFINITY),
        ] {
            assert_eq!(
                audio.stream_open(rate, ch, gain),
                None,
                "rate={rate} ch={ch}"
            );
        }

        let mut handles = Vec::new();
        for _ in 0..MAX_STREAMS {
            let h = audio.stream_open(48000, 2, 2.0).unwrap();
            assert!(!handles.contains(&h));
            handles.push(h);
        }
        assert_eq!(
            f32::from_bits(LAST_GAIN_BITS.load(Ordering::Relaxed) as u32),
            1.0
        );
        assert_eq!(audio.stream_open(48000, 2, 1.0), None);

        let h0 = handles[0];
        assert_eq!(audio.stream_write(h0, &[0.25, -0.25, 0.5, -0.5]), 4);
        assert_eq!(audio.stream_queued(h0), 2);

        for bad_samples in [
            &[0.25, -0.25, 0.5][..],
            &[0.25, f32::NAN],
            &[f32::INFINITY, 0.0],
            &[0.0, f32::NEG_INFINITY],
        ] {
            assert_eq!(audio.stream_write(h0, bad_samples), 0);
            assert_eq!(audio.stream_queued(h0), 2);
        }

        // Oversized stream writes and unaligned sample pointers are rejected before slicing.
        let ctx = std::ptr::from_ref(&client) as usize;
        let raw_words = [0u32; 8];
        // SAFETY: offset by 1 byte inside an aligned `[u32; 8]` produces a non-null, unaligned `*const f32`.
        let unaligned_f32 = unsafe { raw_words.as_ptr().cast::<u8>().add(1).cast::<f32>() };
        assert!(!unaligned_f32.is_aligned());
        let valid_samples = [0.25_f32, -0.25];
        assert_eq!(
            unsafe {
                stream_write_ffi(
                    ctx,
                    h0,
                    valid_samples.as_ptr(),
                    MAX_STREAM_WRITE_SAMPLES + 1,
                )
            },
            0
        );
        assert_eq!(
            unsafe { stream_write_ffi(ctx, h0, valid_samples.as_ptr(), usize::MAX) },
            0
        );
        assert_eq!(unsafe { stream_write_ffi(ctx, h0, unaligned_f32, 2) }, 0);
        assert_eq!(
            unsafe {
                spatial_play_at_ffi(
                    ctx,
                    unaligned_f32,
                    2,
                    48000,
                    2,
                    0.0,
                    1.0,
                    0.0,
                    1.0,
                    10.0,
                    1.0,
                )
            },
            0
        );
        assert_eq!(audio.stream_queued(h0), 2);

        audio.stream_set_volume(h0, 0.5);
        assert_eq!(
            f32::from_bits(LAST_GAIN_BITS.load(Ordering::Relaxed) as u32),
            0.5
        );
        audio.stream_set_volume(h0, f32::NAN);
        assert_eq!(
            f32::from_bits(LAST_GAIN_BITS.load(Ordering::Relaxed) as u32),
            0.5
        );

        assert!(audio.stream_set_paused(h0, true));
        assert!(audio.stream_set_paused(h0, false));
        assert!(audio.stream_flush(h0));
        assert_eq!(audio.stream_queued(h0), 0);
        assert!(!audio.stream_set_paused(0, true));
        assert!(!audio.stream_set_paused(999_999, true));
        assert!(!audio.stream_flush(0));
        assert!(!audio.stream_flush(999_999));

        audio.stream_close(h0);
        assert_eq!(DROPPED.load(Ordering::Relaxed), 1);
        assert_eq!(audio.stream_write(h0, &[0.25, -0.25]), 0);
        assert_eq!(audio.stream_queued(h0), 0);

        let replacement = audio.stream_open(48000, 1, 0.25).unwrap();
        assert_ne!(replacement, h0);
        assert_eq!(audio.stream_write(replacement, &[0.25, 0.5, 0.75]), 3);
        assert_eq!(audio.stream_queued(replacement), 3);

        client.close();
        assert_eq!(DROPPED.load(Ordering::Relaxed), MAX_STREAMS + 1);
        assert_eq!(audio.stream_queued(replacement), 0);
        assert_eq!(audio.stream_open(48000, 2, 1.0), None);
    }

    #[test]
    fn apu_tap_registration_enforces_client_ownership_and_unregisters_on_close() {
        static NEXT_TAP: AtomicU64 = AtomicU64::new(1);
        static UNREGISTERED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

        unsafe extern "C" fn dummy_tap(_: usize, _: u32, _: u16, _: *mut f32, _: usize) {}

        let host = AudioHost {
            play_clip: noop_play,
            open_stream: noop_stream,
            register_pcm_tap: |_, _| NEXT_TAP.fetch_add(1, Ordering::Relaxed),
            unregister_pcm_tap: |handle| {
                UNREGISTERED.lock().unwrap().push(handle);
                true
            },
        };
        let c1 = Client::new(host);
        let c2 = Client::new(host);
        let a1 = Audio::new(unsafe { c1.api() });
        let a2 = Audio::new(unsafe { c2.api() });

        let h1 = a1.register_apu_tap(dummy_tap, 1).unwrap();
        let h2 = a1.register_apu_tap(dummy_tap, 2).unwrap();
        // Foreign client cannot unregister c1's tap.
        assert!(!a2.unregister_apu_tap(h1));
        assert!(a1.unregister_apu_tap(h1));
        assert!(!a1.unregister_apu_tap(h1));

        // Closing c1 automatically unregisters remaining tap h2 and refuses new registrations.
        c1.close();
        assert!(UNREGISTERED.lock().unwrap().contains(&h2));
        assert_eq!(a1.register_apu_tap(dummy_tap, 3), None);
    }

    #[test]
    fn spatial_mixer_pans_attenuates_filters_and_retires_voices_deterministically() {
        let dc = vec![1.0_f32; 64];

        let spatial_cases = [
            ("hard left", -2.0, 0.0, 0.0, 5.0, 20.0, 1.0, 0.0),
            (
                "center front",
                0.0,
                2.0,
                0.0,
                5.0,
                20.0,
                std::f32::consts::FRAC_1_SQRT_2,
                std::f32::consts::FRAC_1_SQRT_2,
            ),
            ("hard right", 2.0, 0.0, 0.0, 5.0, 20.0, 0.0, 1.0),
            (
                "directly behind applies rear attenuation",
                0.0,
                -2.0,
                0.0,
                5.0,
                20.0,
                0.65 * std::f32::consts::FRAC_1_SQRT_2,
                0.65 * std::f32::consts::FRAC_1_SQRT_2,
            ),
            (
                "mid-distance quadratic rolloff",
                0.0,
                10.0,
                0.0,
                0.0,
                20.0,
                0.25 * std::f32::consts::FRAC_1_SQRT_2,
                0.25 * std::f32::consts::FRAC_1_SQRT_2,
            ),
            (
                "beyond far clips to silence",
                0.0,
                25.0,
                0.0,
                1.0,
                20.0,
                0.0,
                0.0,
            ),
        ];
        for (name, x, y, z, near, far, want_l, want_r) in spatial_cases {
            let mut mixer = SpatialMixer::new();
            mixer.set_listener(0.0, 0.0, 0.0, 0.0);
            let id = mixer.play_at(&dc, SPATIAL_SAMPLE_RATE, 1, x, y, z, near, far, 1.0);
            assert_ne!(id, 0, "case {name}");
            let mut out = [0.0_f32; 16];
            mixer.mix_block(&mut out);
            assert!(
                (out[0] - want_l).abs() < 1e-3 && (out[1] - want_r).abs() < 1e-3,
                "case {name}: got ({}, {}), want ({want_l}, {want_r})",
                out[0],
                out[1]
            );
        }

        let mut rotated = SpatialMixer::new();
        rotated.set_listener(0.0, 0.0, 0.0, -std::f32::consts::FRAC_PI_2);
        let vid = rotated.play_at(&dc, SPATIAL_SAMPLE_RATE, 1, 5.0, 0.0, 0.0, 10.0, 20.0, 1.0);
        let mut block = [0.0_f32; 8];
        rotated.mix_block(&mut block);
        assert!((block[0] - block[1]).abs() < 1e-4 && block[0] > 0.7);
        assert!(rotated.move_voice(vid, 0.0, -5.0, 0.0));
        rotated.mix_block(&mut block);
        assert!(block[1] > 0.99 && block[0].abs() < 1e-3);

        let sine = |freq_hz: f32, frames: usize| -> Vec<f32> {
            (0..frames)
                .map(|i| {
                    (2.0 * std::f32::consts::PI * freq_hz * i as f32 / SPATIAL_SAMPLE_RATE as f32)
                        .sin()
                })
                .collect()
        };
        let rms = |stereo: &[f32]| -> f32 {
            let sum: f32 = stereo.iter().skip(stereo.len() / 2).map(|s| s * s).sum();
            (sum / (stereo.len() / 2) as f32).sqrt()
        };
        let low_tone = sine(150.0, 512);
        let high_tone = sine(10_000.0, 512);

        let mut low_mixer = SpatialMixer::new();
        let low_id = low_mixer.play_at(
            &low_tone,
            SPATIAL_SAMPLE_RATE,
            1,
            0.0,
            1.0,
            0.0,
            5.0,
            20.0,
            1.0,
        );
        assert!(low_mixer.set_voice_filter(low_id, 600.0));
        let mut low_out = vec![0.0_f32; 512 * 2];
        low_mixer.mix_block(&mut low_out);

        let mut high_mixer = SpatialMixer::new();
        let high_id = high_mixer.play_at(
            &high_tone,
            SPATIAL_SAMPLE_RATE,
            1,
            0.0,
            1.0,
            0.0,
            5.0,
            20.0,
            1.0,
        );
        assert!(high_mixer.set_voice_filter(high_id, 600.0));
        let mut high_out = vec![0.0_f32; 512 * 2];
        high_mixer.mix_block(&mut high_out);

        let low_rms = rms(&low_out);
        let high_rms = rms(&high_out);
        assert!(
            low_rms > 0.4 && high_rms < low_rms * 0.1,
            "low-pass should pass 150 Hz ({low_rms}) and strongly attenuate 10 kHz ({high_rms})"
        );
        assert!(!low_mixer.is_voice_playing(low_id));
        assert!(!high_mixer.is_voice_playing(high_id));

        let mut cap_mixer = SpatialMixer::new();
        let mut ids = Vec::new();
        for _ in 0..MAX_SPATIAL_VOICES {
            let id = cap_mixer.play_at(&dc, SPATIAL_SAMPLE_RATE, 1, 0.0, 1.0, 0.0, 5.0, 20.0, 0.5);
            assert_ne!(id, 0);
            ids.push(id);
        }
        assert_eq!(
            cap_mixer.play_at(&dc, SPATIAL_SAMPLE_RATE, 1, 0.0, 1.0, 0.0, 5.0, 20.0, 0.5),
            0
        );
        assert!(cap_mixer.set_voice_volume(ids[0], 0.25));
        assert!(cap_mixer.is_voice_playing(ids[0]));
        assert!(cap_mixer.stop_voice(ids[0]));
        assert!(!cap_mixer.is_voice_playing(ids[0]));
        assert!(!cap_mixer.stop_voice(ids[0]));
        assert_eq!(cap_mixer.active_voice_count(), MAX_SPATIAL_VOICES - 1);
    }

    #[test]
    fn spatial_driver_pumps_mixed_blocks_through_audio_api_and_shuts_down_cleanly() {
        use std::sync::mpsc;

        static TX: Mutex<Option<mpsc::Sender<Vec<f32>>>> = Mutex::new(None);
        struct SinkProbe {
            tx: mpsc::Sender<Vec<f32>>,
            frames: Mutex<usize>,
        }
        impl StreamSink for SinkProbe {
            fn write(&self, samples: &[f32]) -> usize {
                let mut f = self.frames.lock().unwrap();
                *f += samples.len() / 2;
                let _ = self.tx.send(samples.to_vec());
                samples.len()
            }
            fn queued_frames(&self) -> usize {
                *self.frames.lock().unwrap()
            }
            fn volume(&self, _: f32) {}
        }

        let (tx, rx) = mpsc::channel();
        *TX.lock().unwrap() = Some(tx);
        let client = Client::new(AudioHost {
            play_clip: noop_play,
            open_stream: |rate, ch, gain| {
                assert_eq!((rate, ch, gain), (SPATIAL_SAMPLE_RATE, 2, 1.0));
                Some(Box::new(SinkProbe {
                    tx: TX.lock().unwrap().take().unwrap(),
                    frames: Mutex::new(0),
                }))
            },
            register_pcm_tap: noop_reg_tap,
            unregister_pcm_tap: noop_unreg_tap,
        });
        let audio = Audio::new(unsafe { client.api() });

        audio.spatial_set_listener(0.0, 0.0, 0.0, 0.0);
        let id = audio
            .spatial_play_at(
                &vec![0.5_f32; SPATIAL_BLOCK_FRAMES],
                SPATIAL_SAMPLE_RATE,
                1,
                2.0,
                0.0,
                0.0,
                5.0,
                20.0,
                1.0,
            )
            .unwrap();
        assert_ne!(id, 0);

        let mixed = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(mixed.len(), SPATIAL_BLOCK_FRAMES * 2);
        // Hard right emitter at (+2, 0, 0) with amplitude 0.5 -> L≈0, R≈0.5.
        assert!(mixed[0].abs() < 1e-3 && (mixed[1] - 0.5).abs() < 1e-3);
        client.close();
        assert!(!audio.spatial_is_playing(id));
    }
}
