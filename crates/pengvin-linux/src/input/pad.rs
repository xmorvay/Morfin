
use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::report::{self, Output};

const VALVE: u16 = 0x28de;
const SONY: u16 = 0x054c;
const DUALSENSE: u16 = 0x0ce6;
const DUALSENSE_EDGE: u16 = 0x0df2;
const DUALSHOCK4: [u16; 2] = [0x05c4, 0x09cc];
/// 8BitDo's vendor id. The Ultimate 2 Wireless / Bluetooth controller and its 2.4G receiver speak
/// 8BitDo's D-Input HID protocol: rumble is Output Report ID 0x05 written to hidraw.
const EIGHTBITDO: u16 = 0x2dc8;
const ULTIMATE2: [u16; 2] = [0x6011, 0x6012];

const BUS_USB: u16 = 0x0003;
const BUS_BLUETOOTH: u16 = 0x0005;

const BTN_JOYSTICK: u16 = 0x120;
const BTN_GAMEPAD: u16 = 0x130;
/// A touchpad's click (hid-playstation's touchpad node reports it as a left button).
const BTN_LEFT: u16 = 0x110;
/// A, Z and Space: keys every keyboard has and no pad reports.
const KEYBOARD_KEYS: [u16; 3] = [30, 44, 57];
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;

/// Bitmap sizes for evdev `EVIOCGBIT` / `EVIOCGKEY`: `KEY_MAX` 0x2ff, `ABS_MAX` 0x3f, `EV_MAX` 0x1f.
pub const KEY_BYTES: usize = 0x300 / 8;
pub const ABS_BYTES: usize = 0x40 / 8;
pub const EV_BYTES: usize = 0x20 / 8;

const ANCESTORS: usize = 8;

const fn ev_ioc(dir: u64, nr: u64, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((b'E' as u64) << 8) | nr
}
const IOC_READ: u64 = 2;
const IOC_WRITE: u64 = 1;

const EVIOCGKEY: u64 = ev_ioc(IOC_READ, 0x18, KEY_BYTES);
const fn eviocgbit(ev: u16, len: usize) -> u64 {
    ev_ioc(IOC_READ, 0x20 + ev as u64, len)
}
const fn eviocgabs(abs: u16) -> u64 {
    ev_ioc(IOC_READ, 0x40 + abs as u64, std::mem::size_of::<AbsInfo>())
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

const _: () = assert!(std::mem::size_of::<AbsInfo>() == 24);

/// `_IOW('E', 0x80, struct ff_effect)` on Linux (x86-64 and arm64).
const EVIOCSFF: u64 = ev_ioc(IOC_WRITE, 0x80, std::mem::size_of::<FfEffect>());

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct FfEffect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger_button: u16,
    trigger_interval: u16,
    replay_length: u16,
    replay_delay: u16,
    hole: u16,
    strong_magnitude: u16,
    weak_magnitude: u16,
    pad: [u16; 2],
    rest: [u64; 3],
}

const _: () = assert!(std::mem::size_of::<FfEffect>() == 48);
const _: () = assert!(std::mem::offset_of!(FfEffect, strong_magnitude) == 16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    DualSense,
    DualSenseEdge,
    DualShock4,
    SteamController2015,
    SteamController2026,
    Ultimate2,
    Other,
}

impl Kind {
    fn of(vendor: u16, product: u16) -> Kind {
        match (vendor, product) {
            (SONY, DUALSENSE) => Kind::DualSense,
            (SONY, DUALSENSE_EDGE) => Kind::DualSenseEdge,
            (SONY, p) if DUALSHOCK4.contains(&p) => Kind::DualShock4,
            (VALVE, 0x1102 | 0x1142) => Kind::SteamController2015,
            (VALVE, 0x1302..=0x1305) => Kind::SteamController2026,
            (EIGHTBITDO, p) if ULTIMATE2.contains(&p) => Kind::Ultimate2,
            _ => Kind::Other,
        }
    }

    fn has_sony_outputs(self) -> bool {
        matches!(
            self,
            Kind::DualSense | Kind::DualSenseEdge | Kind::DualShock4
        )
    }

    /// Whether the pad takes rumble as a raw HID output report written to its hidraw node when its
    /// evdev interface exposes no `EV_FF`.
    pub fn has_hid_rumble(self) -> bool {
        matches!(self, Kind::Ultimate2)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub event: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    /// The input device's version (its firmware, for some pads).
    pub version: u16,
    pub driver: String,
    pub hidraw: Option<PathBuf>,
    /// A Sony pad's touchpad: hid-playstation puts it on an input node of its own under the same HID device.
    pub touchpad: Option<PathBuf>,
    pub rumble: bool,
    /// A joystick, not a gamepad, on a device that is also a keyboard: the analog joystick interface of a
    /// Hall-effect keyboard (a Keychron Q1 HE, or its Link receiver) is one, with every axis at rest in the middle.
    pub keyboard_joystick: bool,
}

impl Found {
    pub fn steam_client(&self) -> Option<&Path> {
        self.hidraw
            .as_deref()
            .filter(|_| self.kind == Kind::SteamController2026 && self.driver == "hid-steam")
    }

    pub fn is_usb(&self) -> bool {
        self.bus == BUS_USB
    }

    pub fn has_hid_rumble(&self) -> bool {
        self.kind.has_hid_rumble() && self.hidraw.is_some()
    }
}

pub fn scan(dev: &Path, sys: &Path) -> Vec<Found> {
    let nodes: Vec<(String, String)> = event_nodes(sys)
        .into_iter()
        .map(|name| {
            let caps = sys
                .join("class/input")
                .join(&name)
                .join("device/capabilities/key");
            (name, fs::read_to_string(caps).unwrap_or_default())
        })
        .collect();
    // Only a plain joystick is ever left out, so keyboards are looked for only when one is there.
    let keyboards: Vec<PathBuf> = if nodes.iter().any(|(_, keys)| joystick_only(keys)) {
        nodes
            .iter()
            .filter(|(_, keys)| KEYBOARD_KEYS.iter().all(|&key| has_bit(keys, key)))
            .filter_map(|(name, _)| {
                physical_device(&sys.join("class/input").join(name).join("device"))
            })
            .collect()
    } else {
        Vec::new()
    };
    nodes
        .iter()
        .filter_map(|(name, keys)| probe(dev, sys, name, keys, &keyboards))
        .collect()
}

fn joystick_only(keys: &str) -> bool {
    has_bit(keys, BTN_JOYSTICK) && !has_bit(keys, BTN_GAMEPAD)
}

fn event_nodes(sys: &Path) -> Vec<String> {
    let mut nodes: Vec<(u32, String)> = fs::read_dir(sys.join("class/input"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let index = name.strip_prefix("event")?.parse::<u32>().ok()?;
            Some((index, name))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().map(|(_, name)| name).collect()
}

/// The device an input node belongs to: for USB HID the USB device, which all its interfaces share;
/// for other HID the HID device itself, since every Bluetooth device hangs under its adapter's USB device.
fn physical_device(device: &Path) -> Option<PathBuf> {
    let hid = hid_device(device);
    let bus = hid.as_ref().and_then(|h| hid_id(h)).map(|(bus, _, _)| bus);
    if hid.is_some() && bus != Some(BUS_USB) {
        return hid;
    }
    let start = fs::canonicalize(device).ok()?;
    start
        .ancestors()
        .take(ANCESTORS)
        .find(|dir| {
            fs::read_to_string(dir.join("uevent"))
                .is_ok_and(|uevent| uevent.lines().any(|line| line == "DEVTYPE=usb_device"))
        })
        .map(Path::to_path_buf)
        .or(hid)
}

fn probe(dev: &Path, sys: &Path, name: &str, keys: &str, keyboards: &[PathBuf]) -> Option<Found> {
    let class = sys.join("class/input").join(name);
    let device = class.join("device");
    if !has_bit(keys, BTN_GAMEPAD) && !has_bit(keys, BTN_JOYSTICK) {
        return None;
    }

    let hid = hid_device(&device);
    let (bus, vendor, product) = match hid.as_ref().and_then(|h| hid_id(h)) {
        Some(ids) => ids,
        None => (
            sysfs_id(&device, "bustype").unwrap_or(0),
            sysfs_id(&device, "vendor").unwrap_or(0),
            sysfs_id(&device, "product").unwrap_or(0),
        ),
    };
    let version = sysfs_id(&device, "version").unwrap_or(0);
    let kind = Kind::of(vendor, product);
    let driver = fs::read_link(device.join("device/driver"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();

    let touchpad = hid
        .as_deref()
        .filter(|_| kind.has_sony_outputs())
        .and_then(|hid| touchpad_node(hid, dev));
    let hidraw = hid.as_deref().and_then(|hid| match kind {
        Kind::SteamController2026 if driver == "hid-steam" => steam_client(hid, dev),
        kind if kind.has_sony_outputs() || kind.has_hid_rumble() => hidraw_node(hid, dev),
        _ => None,
    });
    let ff = fs::read_to_string(device.join("capabilities/ff")).unwrap_or_default();
    let label = fs::read_to_string(device.join("name")).unwrap_or_default();
    let keyboard_joystick = joystick_only(keys)
        && physical_device(&device).is_some_and(|physical| keyboards.contains(&physical));
    Some(Found {
        event: dev.join("input").join(name),
        name: label.trim().to_owned(),
        kind,
        bus,
        vendor,
        product,
        version,
        driver,
        hidraw,
        touchpad,
        rumble: has_bit(&ff, FF_RUMBLE),
        keyboard_joystick,
    })
}

fn hid_device(device: &Path) -> Option<PathBuf> {
    let start = fs::canonicalize(device).ok()?;
    start.ancestors().take(ANCESTORS).find_map(|dir| {
        let uevent = fs::read_to_string(dir.join("uevent")).ok()?;
        uevent
            .lines()
            .any(|line| line.starts_with("HID_ID="))
            .then(|| dir.to_path_buf())
    })
}

fn sysfs_id(device: &Path, field: &str) -> Option<u16> {
    let text = fs::read_to_string(device.join("id").join(field)).ok()?;
    u16::from_str_radix(text.trim().strip_prefix("0x").unwrap_or(text.trim()), 16).ok()
}

fn hid_id(hid: &Path) -> Option<(u16, u16, u16)> {
    let uevent = fs::read_to_string(hid.join("uevent")).ok()?;
    let value = uevent.lines().find_map(|l| l.strip_prefix("HID_ID="))?;
    let mut parts = value.split(':').map(|p| u32::from_str_radix(p, 16).ok());
    let bus = parts.next()??;
    let vendor = parts.next()??;
    let product = parts.next()??;
    Some((bus as u16, vendor as u16, product as u16))
}

/// The event node of the input under HID device `hid` that clicks like a touchpad: a left button and
/// no pad buttons.
fn touchpad_node(hid: &Path, dev: &Path) -> Option<PathBuf> {
    fs::read_dir(hid.join("input")).ok()?.flatten().find_map(|input| {
        let keys = fs::read_to_string(input.path().join("capabilities/key")).unwrap_or_default();
        if !has_bit(&keys, BTN_LEFT) || has_bit(&keys, BTN_GAMEPAD) {
            return None;
        }
        fs::read_dir(input.path())
            .ok()?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("event"))
            .map(|n| dev.join("input").join(n))
    })
}

fn steam_client(hid: &Path, dev: &Path) -> Option<PathBuf> {
    let uevent = fs::read_to_string(hid.join("uevent")).ok()?;
    let id = uevent.lines().find(|s| s.starts_with("HID_ID="))?;
    let phys = uevent.lines().find(|s| s.starts_with("HID_PHYS="))?;
    let mut clients = fs::read_dir(hid.parent()?)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path == hid {
                return None;
            }
            let client = fs::read_to_string(path.join("uevent")).ok()?;
            client.lines().any(|line| line == id).then_some(())?;
            client.lines().any(|line| line == phys).then_some(())?;
            hidraw_node(&path, dev)
        });
    let node = clients.next()?;
    clients.next().is_none().then_some(node)
}

/// The touchpad click in a Sony pad's input report (as hid-playstation reads them): the second bit of the
/// third button byte, which follows the four stick bytes on a DualShock 4 and on a DualSense's short report,
/// and the sticks, triggers and a sequence byte on a DualSense's full report. Bluetooth reports carry one
/// (DualSense 0x31) or two (DualShock 4 0x11) bytes more before them. None for any other report.
fn touchpad_click(kind: Kind, report: &[u8]) -> Option<bool> {
    let at = match (kind, report.first()?) {
        (Kind::DualSense | Kind::DualSenseEdge, 0x01) if report.len() >= 64 => 10,
        (Kind::DualSense | Kind::DualSenseEdge, 0x31) => 11,
        (Kind::DualSense | Kind::DualSenseEdge | Kind::DualShock4, 0x01) => 7,
        (Kind::DualShock4, 0x11) => 9,
        _ => return None,
    };
    report.get(at).map(|buttons| buttons & 0x02 != 0)
}

fn hidraw_node(hid: &Path, dev: &Path) -> Option<PathBuf> {
    fs::read_dir(hid.join("hidraw"))
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("hidraw"))
        .min()
        .map(|n| dev.join(n))
}

/// Whether bit `code` is set in a sysfs capability bitmap: space-separated hex words, the
/// most significant first.
fn has_bit(bits: &str, code: u16) -> bool {
    const WORD: usize = usize::BITS as usize;
    let words: Vec<&str> = bits.split_whitespace().collect();
    let index = usize::from(code) / WORD;
    let Some(word) = words.len().checked_sub(index + 1).map(|i| words[i]) else {
        return false;
    };
    usize::from_str_radix(word, 16).is_ok_and(|w| w & (1 << (usize::from(code) % WORD)) != 0)
}

pub fn access_problem(found: &Found) -> Option<String> {
    if found.kind == Kind::SteamController2026 && found.driver == "hid-steam" {
        let available = found.hidraw.as_ref().is_some_and(|node| {
            let Ok(path) = std::ffi::CString::new(node.as_os_str().as_encoded_bytes()) else {
                return false;
            };
            // SAFETY: `path` is NUL-terminated and outlives the call.
            unsafe { libc::access(path.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
        });
        return (!available).then(|| {
            "Automatic gamepad mode unavailable. Hold Menu for half a second to switch modes."
                .into()
        });
    }
    if found.kind.has_hid_rumble() && !found.rumble {
        let node = found.hidraw.as_ref()?;
        return match OpenOptions::new().write(true).open(node) {
            Ok(_) => None,
            Err(error) => Some(format!(
                "cannot write {}: {error} (install the 8BitDo udev rule, udev/70-8bitdo.rules)",
                node.display()
            )),
        };
    }
    let node = found
        .hidraw
        .as_ref()
        .filter(|_| found.kind.has_sony_outputs())?;
    match OpenOptions::new().write(true).open(node) {
        Ok(_) => None,
        Err(error) => Some(format!(
            "cannot write {}: {error} (install the DualSense udev rule, 70-dualsense.rules)",
            node.display()
        )),
    }
}

/// How long rumble waits after a timed-out upload, on a pad that took uploads before, before trying
/// again.
const RUMBLE_RETRY: std::time::Duration = std::time::Duration::from_secs(2);

/// Motor levels on their way to a pad, handed from the caller to the pad's rumble thread.
#[derive(Debug, Default)]
struct Wanted {
    /// The newest levels asked and not yet taken; older ones still waiting are dropped for it.
    levels: Option<(u16, u16)>,
    /// The levels the motors are known to hold (`None`: unknown, or an upload is under way).
    held: Option<(u16, u16)>,
    /// An upload is under way. It holds the pad's evdev lock, which every ioctl on the pad waits
    /// for: up to the kernel's 30 s on a uinput pad whose maker does not answer.
    uploading: bool,
    /// The pad was let go: the thread ends.
    closed: bool,
}

#[derive(Debug, Default)]
struct RumbleShared {
    wanted: std::sync::Mutex<Wanted>,
    /// Woken for new levels, for the pad let go, and for the rumble thread's end.
    ready: std::sync::Condvar,
    /// The rumble thread has ended (the pad has no usable force feedback, is gone, or was let go):
    /// nothing more is sent to it.
    dead: std::sync::atomic::AtomicBool,
}

/// Marks the rumble thread's end however it ends, a panic included, and wakes whoever waits for it.
struct Ended<'a>(&'a RumbleShared);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.0.dead.store(true, std::sync::atomic::Ordering::Relaxed);
        // Notified under the lock: a waiter that saw the thread still running is already waiting.
        let _wanted = self.0.wanted.lock().unwrap_or_else(|e| e.into_inner());
        self.0.ready.notify_all();
    }
}

/// A pad's rumble, uploaded on a thread of its own. An upload can block for as long as the pad's
/// driver takes to answer: a virtual pad (uinput) whose maker never answers force feedback holds
/// `EVIOCSFF` for the kernel's 30 s, and the caller is a title thread whose stall the title's hang
/// watchdog ends the process for. The upload also holds the pad's evdev lock, so the pad's state is
/// not read by ioctl while one is under way (`Rumbler::quiet`).
#[derive(Debug)]
struct Rumbler {
    shared: std::sync::Arc<RumbleShared>,
}

impl Rumbler {
    /// `motors`: the levels the motors are known to hold now (`None`: unknown, so the first levels
    /// asked are always sent). `upload` sends levels to the pad and runs only on the rumble thread.
    fn spawn(
        path: PathBuf,
        motors: Option<(u16, u16)>,
        upload: impl FnMut(u16, u16) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Rumbler> {
        let shared = std::sync::Arc::new(RumbleShared {
            wanted: std::sync::Mutex::new(Wanted {
                held: motors,
                ..Wanted::default()
            }),
            ..RumbleShared::default()
        });
        let thread_shared = shared.clone();
        std::thread::Builder::new()
            .name("pad rumble".into())
            .spawn(move || {
                let _ended = Ended(&thread_shared);
                run_rumble(&thread_shared, &path, upload);
            })?;
        Ok(Rumbler { shared })
    }

    /// Asks for these levels without waiting for the pad.
    fn post(&self, levels: (u16, u16)) {
        let mut wanted = self.shared.wanted.lock().unwrap_or_else(|e| e.into_inner());
        if wanted.held == Some(levels) {
            // The motors hold them already: nothing to send, and older levels still waiting are
            // dropped for them.
            wanted.levels = None;
            return;
        }
        wanted.levels = Some(levels);
        self.shared.ready.notify_all();
    }

    /// Keeps uploads from starting while held, so an ioctl on the pad does not wait for one; `None`
    /// while an upload is under way.
    fn quiet(&self) -> Option<std::sync::MutexGuard<'_, Wanted>> {
        let wanted = self.shared.wanted.lock().unwrap_or_else(|e| e.into_inner());
        (!wanted.uploading).then_some(wanted)
    }

    fn dead(&self) -> bool {
        self.shared.dead.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for Rumbler {
    fn drop(&mut self) {
        let mut wanted = self.shared.wanted.lock().unwrap_or_else(|e| e.into_inner());
        wanted.closed = true;
        self.shared.ready.notify_all();
    }
}

/// The rumble thread: sends the newest levels asked, one upload at a time, until the pad is let go,
/// is gone, or shows it has no force feedback.
fn run_rumble(shared: &RumbleShared, path: &Path, mut upload: impl FnMut(u16, u16) -> io::Result<()>) {
    let mut retry: Option<(u16, u16)> = None;
    // After a timed-out upload: until then only a stop is sent, which takes no upload.
    let mut pause: Option<std::time::Instant> = None;
    let mut answered = false;
    let mut last_error: Option<i32> = None;
    loop {
        let levels = {
            let mut wanted = shared.wanted.lock().unwrap_or_else(|e| e.into_inner());
            let levels = loop {
                if wanted.closed {
                    return;
                }
                let now = std::time::Instant::now();
                pause = pause.filter(|&until| now < until);
                let Some(until) = pause else {
                    // Newer levels asked replace the ones a timed-out upload left to try again.
                    if let Some(levels) = wanted.levels.take() {
                        retry = None;
                        break levels;
                    }
                    if let Some(levels) = retry.take() {
                        break levels;
                    }
                    wanted = shared.ready.wait(wanted).unwrap_or_else(|e| e.into_inner());
                    continue;
                };
                // The effect the timed-out upload meant to replace is still playing: a stop asked
                // during the pause reaches it at once.
                if wanted.levels == Some((0, 0)) {
                    wanted.levels = None;
                    retry = None;
                    break (0, 0);
                }
                // Woken early by a stop asked or the pad let go.
                wanted = shared
                    .ready
                    .wait_timeout(wanted, until - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            };
            wanted.uploading = true;
            wanted.held = None;
            levels
        };
        let result = upload(levels.0, levels.1);
        {
            let mut wanted = shared.wanted.lock().unwrap_or_else(|e| e.into_inner());
            wanted.uploading = false;
            // Only levels the pad took count as held: a failed upload is sent again when asked again.
            if result.is_ok() {
                wanted.held = Some(levels);
                if wanted.levels == Some(levels) {
                    wanted.levels = None;
                }
            }
            shared.ready.notify_all();
        }
        let Err(error) = result else {
            answered = true;
            last_error = None;
            continue;
        };
        let code = error.raw_os_error();
        if code != last_error {
            tracing::warn!(path = %path.display(), %error, "evdev pad refused rumble");
            last_error = code;
        }
        match code {
            // The pad has no usable force feedback, or is gone: never asked again (the thread's end
            // marks the pad dead).
            Some(libc::EINVAL | libc::ENOSYS | libc::ENODEV) => return,
            // A uinput pad whose maker never answers force feedback (a remapper's virtual pad) times
            // out every upload after the kernel's 30 s, holding the pad's evdev lock throughout: a
            // pad that never took an upload is not asked again.
            Some(libc::ETIMEDOUT) if !answered => return,
            // One that did is asked again with the newest levels after a pause, which the pad let
            // go ends early.
            Some(libc::ETIMEDOUT) => {
                retry = Some(levels);
                pause = Some(std::time::Instant::now() + RUMBLE_RETRY);
            }
            _ => {}
        }
    }
}

/// 8BitDo's D-Input rumble packet (Output Report ID 0x05), matching SDL's `SDL_hidapi_8bitdo.c`.
fn ultimate2_rumble_report(strong: u16, weak: u16) -> [u8; 5] {
    [0x05, (strong >> 8) as u8, (weak >> 8) as u8, 0, 0]
}

/// Open hidraw rumble descriptors with motors currently running.
/// Cleared before closing the file in `HidRumble::drop`, and stopped from `sys::flush_before_exit()`
/// because the live `Controllers` sits in a leaked static `Hub` and `end_title` exits via
/// `exit_now()` without running destructors.
static ACTIVE_HID_RUMBLE: Mutex<Vec<RawFd>> = Mutex::new(Vec::new());

fn track_hid_rumble(fd: RawFd, active: bool) {
    let mut fds = ACTIVE_HID_RUMBLE.lock().unwrap_or_else(|e| e.into_inner());
    if active {
        if !fds.contains(&fd) {
            fds.push(fd);
        }
        drop(fds);
        crate::sys::ensure_exit_flush();
    } else {
        fds.retain(|&open| open != fd);
    }
}

fn take_tracked_hid_rumble(fd: RawFd) -> bool {
    let mut fds = ACTIVE_HID_RUMBLE.lock().unwrap_or_else(|e| e.into_inner());
    let before = fds.len();
    fds.retain(|&open| open != fd);
    fds.len() != before
}

/// Sends a zero rumble report to every hidraw-rumble pad whose motors are still running.
pub(crate) fn stop_active_hid_rumble() {
    let mut fds = ACTIVE_HID_RUMBLE.lock().unwrap_or_else(|e| e.into_inner());
    let stop = ultimate2_rumble_report(0, 0);
    for fd in fds.drain(..) {
        // SAFETY: `fd` belongs to a live `HidRumble` whose `Drop` cannot close it while
        // `ACTIVE_HID_RUMBLE` is locked; `stop` is a valid 5-byte buffer.
        unsafe {
            libc::write(fd, stop.as_ptr().cast(), stop.len());
        }
    }
}

struct HidRumble {
    file: File,
    last: Option<[u8; 5]>,
}

impl HidRumble {
    fn upload(&mut self, strong: u16, weak: u16) -> io::Result<()> {
        let report = ultimate2_rumble_report(strong, weak);
        if self.last == Some(report) {
            return Ok(());
        }
        let stop = report == ultimate2_rumble_report(0, 0);
        let fd = self.file.as_raw_fd();
        self.last = None;
        match self.file.write(&report) {
            Ok(n) if n == report.len() => {
                self.last = Some(report);
                track_hid_rumble(fd, !stop);
                Ok(())
            }
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short write on hidraw rumble report",
            )),
            Err(error) => Err(error),
        }
    }
}

impl Drop for HidRumble {
    fn drop(&mut self) {
        if take_tracked_hid_rumble(self.file.as_raw_fd()) {
            let _ = self.file.write(&ultimate2_rumble_report(0, 0));
        }
    }
}

fn open_hid_rumble(found: &Found) -> Option<File> {
    found
        .hidraw
        .as_ref()
        .filter(|_| found.kind.has_hid_rumble() && !found.rumble)
        .and_then(|node| {
            OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(node)
                .ok()
        })
}

/// Sends `strong`/`weak` to the pad's one rumble effect and plays it. Levels above rest are
/// uploaded (the effect is made on the first upload, changed after). Rest stops the effect by its
/// id, which takes no upload; before the first upload there is nothing to stop.
fn upload_rumble(event: &File, effect_id: &mut Option<i16>, strong: u16, weak: u16) -> io::Result<()> {
    if (strong, weak) == (0, 0) {
        return match *effect_id {
            Some(id) => play_effect(event, id, false),
            None => Ok(()),
        };
    }
    let mut effect = FfEffect {
        kind: FF_RUMBLE,
        id: effect_id.unwrap_or(-1),
        // Until changed: a length-0 effect never stops on its own.
        replay_length: 0,
        strong_magnitude: strong,
        weak_magnitude: weak,
        ..Default::default()
    };
    // SAFETY: `effect` is a `struct ff_effect`; the kernel writes the id back into it.
    if unsafe { libc::ioctl(event.as_raw_fd(), EVIOCSFF, &raw mut effect) } < 0 {
        return Err(io::Error::last_os_error());
    }
    *effect_id = Some(effect.id);
    // Played after each upload: the kernel copies a new effect in only after the driver's
    // upload returns, so a playing effect could keep its old levels.
    play_effect(event, effect.id, true)
}

/// Starts or stops the effect `id` with an `EV_FF` event.
fn play_effect(mut event: &File, id: i16, start: bool) -> io::Result<()> {
    let mut play = [0u8; 24];
    play[16..18].copy_from_slice(&EV_FF.to_ne_bytes());
    play[18..20].copy_from_slice(&(id as u16).to_ne_bytes());
    play[20..24].copy_from_slice(&i32::from(start).to_ne_bytes());
    event.write_all(&play)
}

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
const ABS_COUNT: usize = ABS_BYTES * 8;
/// `struct input_event` on a 64-bit kernel: a `timeval`, then type, code and value.
const EVENT_BYTES: usize = 24;

/// A pad's buttons and axes as last read: by ioctl, or from its event stream while an upload holds
/// the pad's evdev lock (reading events does not take it).
#[derive(Debug)]
struct Input {
    keys: [u8; KEY_BYTES],
    /// Each axis the pad has, with its range.
    abs: [Option<AbsInfo>; ABS_COUNT],
    /// Events since the last `SYN_REPORT`, applied together at the next.
    packet: Vec<(u16, u16, i32)>,
    /// Events were lost (`SYN_DROPPED`): the stream is not followed again until the next ioctl read.
    dropped: bool,
}

impl Default for Input {
    fn default() -> Input {
        Input {
            keys: [0; KEY_BYTES],
            abs: [None; ABS_COUNT],
            packet: Vec::new(),
            dropped: false,
        }
    }
}

impl Input {
    fn event(&mut self, kind: u16, code: u16, value: i32) {
        match (kind, code) {
            (EV_SYN, SYN_REPORT) => {
                let mut packet = std::mem::take(&mut self.packet);
                if !self.dropped {
                    for &(kind, code, value) in &packet {
                        self.apply(kind, code, value);
                    }
                }
                packet.clear();
                self.packet = packet;
            }
            (EV_SYN, SYN_DROPPED) => {
                self.dropped = true;
                self.packet.clear();
            }
            (EV_KEY | EV_ABS, _) if !self.dropped => self.packet.push((kind, code, value)),
            _ => {}
        }
    }

    fn apply(&mut self, kind: u16, code: u16, value: i32) {
        let code = usize::from(code);
        match kind {
            EV_KEY => {
                if let Some(byte) = self.keys.get_mut(code / 8) {
                    let bit = 1 << (code % 8);
                    // 1 is a press and 2 a repeat of one; 0 a release.
                    if value != 0 { *byte |= bit } else { *byte &= !bit }
                }
            }
            EV_ABS => {
                if let Some(Some(info)) = self.abs.get_mut(code) {
                    info.value = value;
                }
            }
            _ => {}
        }
    }

    /// Reads the pad's whole state by ioctl, the authority the event stream is followed from.
    fn read(&mut self, event: &File) -> io::Result<()> {
        let fd = event.as_raw_fd();
        // SAFETY: `keys` has room for `KEY_BYTES`, matching `EVIOCGKEY`.
        if unsafe { libc::ioctl(fd, EVIOCGKEY, self.keys.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut axes = [0u8; ABS_BYTES];
        // SAFETY: `axes` has room for `ABS_BYTES`, the length `eviocgbit` tells the kernel.
        if unsafe { libc::ioctl(fd, eviocgbit(EV_ABS, ABS_BYTES), axes.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        for (code, slot) in self.abs.iter_mut().enumerate() {
            *slot = None;
            if axes[code / 8] & (1 << (code % 8)) == 0 {
                continue;
            }
            let mut info = AbsInfo::default();
            // SAFETY: `info` is `struct input_absinfo`, matching `eviocgabs(code)`.
            if unsafe { libc::ioctl(fd, eviocgabs(code as u16), &raw mut info) } < 0 {
                return Err(io::Error::last_os_error());
            }
            *slot = Some(info);
        }
        self.dropped = false;
        self.packet.clear();
        Ok(())
    }
}

/// Reads every event waiting on a pad's non-blocking event node, handing each to `each`.
fn drain_events(event: &File, mut each: impl FnMut(u16, u16, i32)) -> io::Result<()> {
    let mut buffer = [0u8; EVENT_BYTES * 64];
    loop {
        match (&*event).read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                for e in buffer[..n].as_chunks::<EVENT_BYTES>().0 {
                    let kind = u16::from_ne_bytes([e[16], e[17]]);
                    let code = u16::from_ne_bytes([e[18], e[19]]);
                    let value = i32::from_ne_bytes([e[20], e[21], e[22], e[23]]);
                    each(kind, code, value);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[derive(Debug)]
pub struct Pad {
    pub found: Found,
    event: File,
    hid: Option<File>,
    hid_rumble: Option<File>,
    touchpad: Option<File>,
    /// The pad's hidraw node, read for the touchpad click when the touchpad's own node cannot be opened.
    raw_touchpad: Option<File>,
    raw_clicked: Cell<Option<bool>>,
    sent: Option<Output>,
    seq: u8,
    /// The levels the motors are known to hold before the first rumble (`None`: unknown).
    motors: Option<(u16, u16)>,
    /// Started on the first rumble asked.
    rumbler: Option<Rumbler>,
    /// The buttons and axes `refresh` last read.
    input: Input,
}

impl Pad {
    pub fn open(found: Found) -> io::Result<Pad> {
        let event = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&found.event)?;
        let hid = found
            .hidraw
            .as_ref()
            .filter(|_| found.kind.has_sony_outputs())
            .and_then(|node| OpenOptions::new().write(true).open(node).ok());
        let hid_rumble = open_hid_rumble(&found);
        Ok(Pad {
            found,
            event,
            hid,
            hid_rumble,
            touchpad: None,
            raw_touchpad: None,
            raw_clicked: Cell::new(None),
            sent: None,
            seq: 0,
            motors: None,
            rumbler: None,
            input: Input::default(),
        })
    }

    pub fn open_input(mut found: Found) -> io::Result<Pad> {
        let open = |write| {
            OpenOptions::new()
                .read(true)
                .write(write)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(&found.event)
        };
        let event = match open(true) {
            Ok(f) => f,
            Err(_) => {
                found.rumble = false;
                open(false)?
            }
        };
        let touchpad = found.touchpad.as_ref().and_then(|node| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(node)
                .ok()
        });
        // Without read access to the touchpad's node, the hidraw node (the one the pad's outputs go to,
        // which udev rules for these pads commonly open to the user) carries the click in its reports.
        let raw_touchpad = found
            .hidraw
            .as_ref()
            .filter(|_| touchpad.is_none() && found.kind.has_sony_outputs())
            .and_then(|node| {
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                    .open(node)
                    .ok()
            });
        let hid_rumble = open_hid_rumble(&found);
        Ok(Pad {
            found,
            event,
            hid: None,
            hid_rumble,
            touchpad,
            raw_touchpad,
            raw_clicked: Cell::new(None),
            sent: None,
            seq: 0,
            motors: Some((0, 0)),
            rumbler: None,
            input: Input::default(),
        })
    }

    pub fn can_rumble(&self) -> bool {
        (self.found.rumble || self.hid_rumble.is_some() || self.rumbler.is_some())
            && !self.rumbler.as_ref().is_some_and(Rumbler::dead)
    }

    pub fn event_bits(&self) -> io::Result<[u8; EV_BYTES]> {
        self.bits(0)
    }

    pub fn key_bits(&self) -> io::Result<[u8; KEY_BYTES]> {
        self.bits(0x01)
    }

    pub fn abs_bits(&self) -> io::Result<[u8; ABS_BYTES]> {
        self.bits(0x03)
    }

    fn bits<const N: usize>(&self, ev: u16) -> io::Result<[u8; N]> {
        let mut bits = [0u8; N];
        // SAFETY: `bits` has room for `N` bytes, the length `eviocgbit(ev, N)` tells the kernel.
        if unsafe { libc::ioctl(self.event.as_raw_fd(), eviocgbit(ev, N), bits.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(bits)
    }

    /// Whether the touchpad's click can be read, from its own node or from the pad's hidraw reports, so it
    /// can stand for View beside Create.
    pub fn has_touchpad(&self) -> bool {
        self.touchpad.is_some() || self.raw_touchpad.is_some()
    }

    /// Whether the touchpad is clicked down now; `None` without one, or when this read failed (a failed
    /// read is not a released button).
    pub fn touchpad_state(&self) -> Option<bool> {
        let Some(touchpad) = &self.touchpad else {
            return self.raw_touchpad_state();
        };
        let mut keys = [0u8; KEY_BYTES];
        // SAFETY: `keys` has room for `KEY_BYTES`, matching `EVIOCGKEY`.
        if unsafe { libc::ioctl(touchpad.as_raw_fd(), EVIOCGKEY, keys.as_mut_ptr()) } < 0 {
            return None;
        }
        Some(keys.get(usize::from(BTN_LEFT / 8)).is_some_and(|b| b & (1 << (BTN_LEFT % 8)) != 0))
    }

    /// Keep Create available until a recognised report arrives. A quiet node keeps
    /// the last sample, but a failed read invalidates it until the next report.
    fn raw_touchpad_state(&self) -> Option<bool> {
        let mut raw = self.raw_touchpad.as_ref()?;
        let mut report = [0u8; 128];
        loop {
            match raw.read(&mut report) {
                Ok(0) => break,
                Ok(n) => {
                    if let Some(clicked) = touchpad_click(self.found.kind, &report[..n]) {
                        self.raw_clicked.set(Some(clicked));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return self.raw_clicked.get(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        self.raw_clicked.set(None);
        None
    }

    /// Reads the pad's buttons and axes (a pad from `open_input`) without waiting for its rumble: by
    /// ioctl, or, while a rumble upload holds the pad's evdev lock that every ioctl waits for, from
    /// the events since the last read.
    pub fn refresh(&mut self) -> io::Result<()> {
        // Held through the ioctls, so no upload starts under them.
        let quiet = self.rumbler.as_ref().map(Rumbler::quiet);
        if let Some(None) = quiet {
            let input = &mut self.input;
            return drain_events(&self.event, |kind, code, value| input.event(kind, code, value));
        }
        // Events up to now are in the ioctl read; replaying them later would step back.
        drain_events(&self.event, |_, _, _| {})?;
        self.input.read(&self.event)
    }

    /// The pad's buttons as `refresh` last read them (`EVIOCGKEY`'s bitmap).
    pub fn keys(&self) -> &[u8; KEY_BYTES] {
        &self.input.keys
    }

    /// An axis as `refresh` last read it; `None` for one the pad lacks.
    pub fn abs(&self, code: u16) -> Option<AbsInfo> {
        self.input.abs.get(usize::from(code)).copied().flatten()
    }

    pub fn has_outputs(&self) -> bool {
        self.hid.is_some()
    }

    pub fn set_outputs(&mut self, out: &Output) -> io::Result<bool> {
        if self.sent.as_ref() == Some(out) {
            return Ok(false);
        }
        let Some(hid) = self.hid.as_mut() else {
            return Ok(false);
        };
        let bytes: Vec<u8> = match (self.found.kind, self.found.bus) {
            (Kind::DualSense | Kind::DualSenseEdge, BUS_USB) => report::usb_report(out).to_vec(),
            (Kind::DualSense | Kind::DualSenseEdge, BUS_BLUETOOTH) => {
                let r = report::bluetooth_report(out, self.seq).to_vec();
                self.seq = (self.seq + 1) & 0x0f;
                r
            }
            (Kind::DualShock4, BUS_USB) => report::dualshock4_usb_report(out).to_vec(),
            (Kind::DualShock4, BUS_BLUETOOTH) => report::dualshock4_bluetooth_report(out).to_vec(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no output report for this pad's kind and bus",
                ));
            }
        };
        hid.write_all(&bytes)?;
        self.sent = Some(*out);
        Ok(true)
    }

    /// Asks the pad for these motor levels and returns at once: the upload runs on the pad's rumble
    /// thread, which also logs what the pad refuses.
    pub fn rumble(&mut self, strong: u16, weak: u16) -> io::Result<()> {
        if !self.can_rumble() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the pad offers no force feedback",
            ));
        }
        if self.rumbler.is_none() {
            // Nothing is playing before the first upload, so rest needs no stop.
            if (strong, weak) == (0, 0) {
                self.motors = Some((0, 0));
            }
            // The levels the motors already hold need no thread (a pad that is only ever asked to
            // stay at rest).
            if self.motors == Some((strong, weak)) {
                return Ok(());
            }
            if !self.found.rumble && self.hid_rumble.is_some() {
                let last = self.motors.map(|(s, w)| ultimate2_rumble_report(s, w));
                if last == Some(ultimate2_rumble_report(strong, weak)) {
                    return Ok(());
                }
                let file = self.hid_rumble.take().unwrap();
                let mut hid_rumble = HidRumble { file, last };
                let path = self
                    .found
                    .hidraw
                    .clone()
                    .unwrap_or_else(|| self.found.event.clone());
                self.rumbler = Some(Rumbler::spawn(path, self.motors, move |strong, weak| {
                    hid_rumble.upload(strong, weak)
                })?);
            } else {
                let event = self.event.try_clone()?;
                let mut effect_id = None;
                self.rumbler = Some(Rumbler::spawn(
                    self.found.event.clone(),
                    self.motors,
                    move |strong, weak| upload_rumble(&event, &mut effect_id, strong, weak),
                )?);
            }
        }
        if let Some(rumbler) = &self.rumbler {
            rumbler.post((strong, weak));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_touchpad_needs_a_valid_report_before_it_can_replace_create() {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let hid = "0003:054C:0CE6.0001";
        node(root, "event8", "usb1/1-1", "1-1:1.0", hid, "7fdb000000000000 0 0 0 0");
        node(root, "event9", "usb1/1-1", "1-1:1.0", hid, "2420 10000 0 0 0 0");
        let device = root.join("devices/usb1/1-1/1-1:1.0").join(hid);
        fs::create_dir_all(device.join("hidraw/hidraw3")).unwrap();
        fs::create_dir(root.join("input")).unwrap();
        File::create(root.join("input/event8")).unwrap();
        // The touchpad is listed but cannot be opened. Feed the hidraw fallback one
        // report per poll, keeping the pipe open for quiet reads between reports.
        let raw = root.join("hidraw3");
        let name = CString::new(raw.as_os_str().as_bytes()).unwrap();
        // SAFETY: name is a live, nul-terminated path in the temporary directory.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let found = scan(root, root).pop().unwrap();
        let pad = Pad::open_input(found).unwrap();
        let connect = || OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&raw).unwrap();
        let mut writer = connect();

        assert_eq!(pad.touchpad_state(), None);
        writer.write_all(&[0x05; 64]).unwrap();
        assert_eq!(pad.touchpad_state(), None);
        let mut report = [0; 64];
        report[0] = 1;
        writer.write_all(&report).unwrap();
        assert_eq!(pad.touchpad_state(), Some(false));
        report[10] = 2;
        writer.write_all(&report).unwrap();
        assert_eq!(pad.touchpad_state(), Some(true));
        assert_eq!(pad.touchpad_state(), Some(true));
        drop(writer);
        assert_eq!(pad.touchpad_state(), None);
        let _quiet = connect();
        assert_eq!(pad.touchpad_state(), None);
    }

    #[test]
    fn touchpad_click_in_sony_reports() {
        let report = |id: u8, len: usize, at: usize, byte: u8| {
            let mut r = vec![0u8; len];
            r[0] = id;
            r[at] = byte;
            r
        };
        // DualSense over USB: the full report, touchpad with the PS button (bit 0) beside it.
        assert_eq!(touchpad_click(Kind::DualSense, &report(0x01, 64, 10, 0x03)), Some(true));
        assert_eq!(touchpad_click(Kind::DualSense, &report(0x01, 64, 10, 0x01)), Some(false));
        // DualSense over Bluetooth, the full report and the short one before the driver asks for it.
        assert_eq!(touchpad_click(Kind::DualSenseEdge, &report(0x31, 78, 11, 0x02)), Some(true));
        assert_eq!(touchpad_click(Kind::DualSense, &report(0x01, 10, 7, 0x02)), Some(true));
        // DualShock 4 over USB and over Bluetooth.
        assert_eq!(touchpad_click(Kind::DualShock4, &report(0x01, 64, 7, 0x02)), Some(true));
        assert_eq!(touchpad_click(Kind::DualShock4, &report(0x11, 78, 9, 0x02)), Some(true));
        assert_eq!(touchpad_click(Kind::DualShock4, &report(0x11, 78, 9, 0x00)), Some(false));
        // Reports with no buttons in them, and pads that are not Sony's.
        assert_eq!(touchpad_click(Kind::DualSense, &report(0x05, 41, 10, 0x02)), None);
        assert_eq!(touchpad_click(Kind::DualSense, &[0x01]), None);
        assert_eq!(touchpad_click(Kind::Other, &report(0x01, 64, 10, 0x02)), None);
    }

    const WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

    /// A rumble thread whose uploads report each levels asked on the returned channel, then wait for
    /// the gate: a pad whose driver answers only when the test lets it.
    fn held_rumbler(
        motors: Option<(u16, u16)>,
    ) -> (Rumbler, std::sync::mpsc::Receiver<(u16, u16)>, std::sync::mpsc::Sender<()>) {
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        let rumbler = Rumbler::spawn(PathBuf::from("/dev/input/event99"), motors, move |strong, weak| {
            seen_tx.send((strong, weak)).ok();
            gate_rx.recv().ok();
            Ok(())
        })
        .unwrap();
        (rumbler, seen_rx, gate_tx)
    }

    /// Whether `done` holds within `within`, woken by the rumble thread rather than polled.
    fn waited_for(shared: &RumbleShared, within: std::time::Duration, done: impl Fn(&Wanted) -> bool) -> bool {
        let wanted = shared.wanted.lock().unwrap();
        let (_wanted, waited) = shared.ready.wait_timeout_while(wanted, within, |w| !done(w)).unwrap();
        !waited.timed_out()
    }

    /// Whether the rumble thread ends within `within`.
    fn ended_within(shared: &RumbleShared, within: std::time::Duration) -> bool {
        waited_for(shared, within, |_| shared.dead.load(std::sync::atomic::Ordering::Relaxed))
    }

    #[test]
    fn rumble_never_waits_for_the_pad_and_sends_the_newest_levels() {
        let (rumbler, seen_rx, gate_tx) = held_rumbler(Some((0, 0)));
        rumbler.post((1, 1));
        assert_eq!(seen_rx.recv_timeout(WITHIN), Ok((1, 1)));
        // Asked from another thread, so asking that waited for the held upload shows as no answer
        // rather than as this test hanging.
        let (posted_tx, posted_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                rumbler.post((2, 2));
                rumbler.post((3, 3));
                posted_tx.send(()).ok();
            });
            let posted = posted_rx.recv_timeout(WITHIN);
            gate_tx.send(()).unwrap();
            assert!(posted.is_ok(), "asking waited for the held upload");
        });
        assert_eq!(
            seen_rx.recv_timeout(WITHIN),
            Ok((3, 3)),
            "levels asked during a held upload collapse to the newest"
        );
    }

    #[test]
    fn levels_the_motors_hold_are_not_sent_again() {
        let (rumbler, seen_rx, gate_tx) = held_rumbler(Some((0, 0)));
        // Known before any upload: a pad opened at rest.
        rumbler.post((0, 0));
        assert_eq!(rumbler.shared.wanted.lock().unwrap().levels, None, "asked again at rest");
        // Taken by the pad while asked again.
        rumbler.post((1, 1));
        assert_eq!(seen_rx.recv_timeout(WITHIN), Ok((1, 1)));
        rumbler.post((1, 1));
        gate_tx.send(()).unwrap();
        // A thread that sent (1, 1) again would be uploading it, held at the gate, and never get here.
        assert!(
            waited_for(&rumbler.shared, WITHIN, |w| !w.uploading && w.held == Some((1, 1))),
            "the levels the pad took were sent again"
        );
        assert_eq!(rumbler.shared.wanted.lock().unwrap().levels, None, "asked again after the upload");
    }

    #[test]
    fn the_pad_is_not_read_by_ioctl_while_an_upload_holds_it() {
        let (rumbler, seen_rx, gate_tx) = held_rumbler(None);
        assert!(rumbler.quiet().is_some());
        rumbler.post((1, 1));
        assert_eq!(seen_rx.recv_timeout(WITHIN), Ok((1, 1)));
        assert!(rumbler.quiet().is_none(), "an ioctl read would wait for the held upload");
        gate_tx.send(()).unwrap();
        assert!(waited_for(&rumbler.shared, WITHIN, |w| !w.uploading));
        assert!(rumbler.quiet().is_some());
    }

    #[test]
    fn a_pad_whose_rumble_cannot_work_stops_rumbling() {
        // No usable force feedback (EINVAL, ENOSYS), a pad gone (ENODEV), and a pad that never took
        // an upload timing out (ETIMEDOUT: a uinput pad whose maker never answers).
        for code in [libc::EINVAL, libc::ENOSYS, libc::ENODEV, libc::ETIMEDOUT] {
            let rumbler = Rumbler::spawn(PathBuf::from("/dev/input/event99"), None, move |_, _| {
                Err(io::Error::from_raw_os_error(code))
            })
            .unwrap();
            assert!(!rumbler.dead(), "errno {code}");
            rumbler.post((1, 1));
            assert!(ended_within(&rumbler.shared, WITHIN), "errno {code}");
            assert!(rumbler.dead(), "errno {code}");
        }
    }

    #[test]
    fn letting_go_of_a_pad_ends_its_wait_after_a_timed_out_upload() {
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        // A pad that took an upload, then timed out: it is asked again after a pause.
        let mut answered = false;
        let rumbler = Rumbler::spawn(PathBuf::from("/dev/input/event99"), None, move |_, _| {
            seen_tx.send(()).ok();
            if std::mem::replace(&mut answered, true) {
                Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
            } else {
                Ok(())
            }
        })
        .unwrap();
        rumbler.post((1, 1));
        seen_rx.recv_timeout(WITHIN).unwrap();
        rumbler.post((2, 2));
        seen_rx.recv_timeout(WITHIN).unwrap();
        let shared = rumbler.shared.clone();
        drop(rumbler);
        assert!(
            ended_within(&shared, RUMBLE_RETRY / 2),
            "the rumble thread outlived its pad for the whole retry pause"
        );
    }

    #[test]
    fn events_count_in_whole_packets_and_not_after_a_drop() {
        let mut input = Input::default();
        input.abs[0] = Some(AbsInfo { maximum: 255, ..AbsInfo::default() });
        input.event(EV_KEY, BTN_GAMEPAD, 1);
        input.event(EV_ABS, 0, 200);
        // An axis the pad lacks.
        input.event(EV_ABS, 1, 7);
        assert!(!bit(&input.keys, BTN_GAMEPAD), "applied before the packet ended");
        input.event(EV_SYN, SYN_REPORT, 0);
        assert!(bit(&input.keys, BTN_GAMEPAD));
        assert_eq!(input.abs[0].map(|a| a.value), Some(200));
        assert!(input.abs[1].is_none());
        input.event(EV_KEY, BTN_GAMEPAD, 0);
        input.event(EV_SYN, SYN_REPORT, 0);
        assert!(!bit(&input.keys, BTN_GAMEPAD), "a release");
        // Lost events: what follows is not a full account until the pad is read again.
        input.event(EV_KEY, BTN_GAMEPAD, 1);
        input.event(EV_SYN, SYN_DROPPED, 0);
        input.event(EV_SYN, SYN_REPORT, 0);
        input.event(EV_ABS, 0, 50);
        input.event(EV_SYN, SYN_REPORT, 0);
        assert!(!bit(&input.keys, BTN_GAMEPAD));
        assert_eq!(input.abs[0].map(|a| a.value), Some(200));
    }

    fn bit(bits: &[u8], code: u16) -> bool {
        bits[usize::from(code / 8)] & (1 << (code % 8)) != 0
    }

    /// A pad opened on `/dev/null`: no ioctl works on it.
    fn null_pad() -> Pad {
        Pad::open_input(Found {
            event: PathBuf::from("/dev/null"),
            name: String::new(),
            kind: Kind::Other,
            bus: 0,
            vendor: 0,
            product: 0,
            version: 0,
            driver: String::new(),
            hidraw: None,
            touchpad: None,
            rumble: true,
            keyboard_joystick: false,
        })
        .unwrap()
    }

    #[test]
    fn a_pad_read_during_a_held_upload_follows_its_events() {
        use std::os::fd::FromRawFd;
        let mut pad = null_pad();
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the pipe's two descriptors.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) }, 0);
        // SAFETY: both descriptors were just made and are owned by nothing else.
        let (read_end, mut write_end) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
        // The pipe stands for the pad's event node: it carries events, and every ioctl fails on it.
        pad.event = read_end;
        let (rumbler, seen_rx, gate_tx) = held_rumbler(Some((0, 0)));
        pad.rumbler = Some(rumbler);
        pad.rumble(1, 1).unwrap();
        assert_eq!(seen_rx.recv_timeout(WITHIN), Ok((1, 1)));
        let mut events = Vec::new();
        for (kind, code, value) in [(EV_KEY, BTN_GAMEPAD, 1), (EV_SYN, SYN_REPORT, 0)] {
            events.extend_from_slice(&[0u8; 16]);
            events.extend_from_slice(&kind.to_ne_bytes());
            events.extend_from_slice(&code.to_ne_bytes());
            events.extend_from_slice(&i32::to_ne_bytes(value));
        }
        write_end.write_all(&events).unwrap();
        // An ioctl here would fail on the pipe, as on the pad it would wait for the upload.
        pad.refresh().unwrap();
        assert!(bit(pad.keys(), BTN_GAMEPAD), "the press in the pad's events");
        gate_tx.send(()).unwrap();
        let shared = pad.rumbler.as_ref().unwrap().shared.clone();
        assert!(waited_for(&shared, WITHIN, |w| !w.uploading));
        assert!(pad.refresh().is_err(), "with no upload under way, the pad is read by ioctl");
    }

    #[test]
    fn a_pad_at_rest_starts_its_rumble_thread_only_when_asked_to_move() {
        let mut pad = null_pad();
        pad.rumble(0, 0).unwrap();
        assert!(pad.rumbler.is_none(), "asked to stay at rest");
        pad.rumble(1, 0).unwrap();
        assert!(pad.rumbler.is_some(), "asked to move");
    }

    #[test]
    fn a_rumble_stop_reaches_the_playing_effect_during_upload_backoff() {
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        // A pad that took an upload, then timed out on the next: an effect is playing through the
        // pause before it is asked again.
        let mut uploads = 0;
        let rumbler = Rumbler::spawn(PathBuf::from("/dev/input/event99"), None, move |strong, weak| {
            uploads += 1;
            seen_tx.send((strong, weak)).ok();
            if uploads == 2 {
                Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
            } else {
                Ok(())
            }
        })
        .unwrap();
        rumbler.post((1, 1));
        assert_eq!(seen_rx.recv_timeout(WITHIN), Ok((1, 1)));
        // The pause starts after this, when the upload has timed out.
        let before_pause = std::time::Instant::now();
        rumbler.post((2, 2));
        assert_eq!(seen_rx.recv_timeout(WITHIN), Ok((2, 2)));
        rumbler.post((0, 0));
        assert_eq!(
            seen_rx.recv_timeout(RUMBLE_RETRY / 2),
            Ok((0, 0)),
            "the stop waited out the pause"
        );
        // Levels above rest still wait for the pause's end, and the levels that timed out are not
        // sent again after the stop.
        rumbler.post((3, 3));
        assert_eq!(seen_rx.recv_timeout(WITHIN), Ok((3, 3)));
        assert!(before_pause.elapsed() >= RUMBLE_RETRY, "an upload was made during the pause");
    }

    #[test]
    fn a_rumble_stop_takes_no_upload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("event1");
        // A regular file refuses the upload's ioctl, so a stop that succeeds on it made none.
        let event = OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        let mut effect = None;
        assert_eq!(upload_rumble(&event, &mut effect, 1, 2).unwrap_err().raw_os_error(), Some(libc::ENOTTY));
        // Nothing is playing before the first upload.
        upload_rumble(&event, &mut effect, 0, 0).unwrap();
        assert_eq!(event.metadata().unwrap().len(), 0);
        let mut effect = Some(7);
        // A stop the pad does not take is an error, so it is not counted as held.
        assert!(upload_rumble(&File::open(&path).unwrap(), &mut effect, 0, 0).is_err());
        upload_rumble(&event, &mut effect, 0, 0).unwrap();
        assert_eq!(effect, Some(7));
        let stop = fs::read(&path).unwrap();
        assert_eq!(stop.len(), 24);
        assert_eq!(stop[16..18], EV_FF.to_ne_bytes());
        assert_eq!(stop[18..20], 7u16.to_ne_bytes());
        assert_eq!(stop[20..24], 0i32.to_ne_bytes());
        play_effect(&event, 7, true).unwrap();
        let events = fs::read(&path).unwrap();
        assert_eq!(events[40..44], stop[16..20]);
        assert_eq!(events[44..48], 1i32.to_ne_bytes());
    }

    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!(EVIOCGKEY, 0x8060_4518);
        assert_eq!(eviocgbit(0, EV_BYTES), 0x8004_4520);
        assert_eq!(eviocgbit(0x01, KEY_BYTES), 0x8060_4521);
        assert_eq!(eviocgabs(0), 0x8018_4540);
        assert_eq!(EVIOCSFF, 0x4030_4580);
    }

    /// One input node in a fake sysfs: `usb` is its USB device's directory, `interface` the interface under it.
    fn node(sys: &Path, event: &str, usb: &str, interface: &str, hid: &str, keys: &str) {
        let usb_dir = sys.join("devices").join(usb);
        let hid_dir = usb_dir.join(interface).join(hid);
        let input = hid_dir.join("input").join(format!("input-{event}"));
        fs::create_dir_all(input.join("capabilities")).unwrap();
        fs::create_dir_all(input.join(event)).unwrap();
        fs::write(usb_dir.join("uevent"), "DEVTYPE=usb_device\n").unwrap();
        let ids: Vec<&str> = hid.split(['.', ':']).collect();
        fs::write(
            hid_dir.join("uevent"),
            format!("HID_ID={}:0000{}:0000{}\n", ids[0], ids[1], ids[2]),
        )
        .unwrap();
        fs::write(input.join("capabilities/key"), keys).unwrap();
        fs::write(input.join("name"), event).unwrap();
        let class = sys.join("class/input").join(event);
        fs::create_dir_all(&class).unwrap();
        std::os::unix::fs::symlink(&input, class.join("device")).unwrap();
    }

    #[test]
    fn only_a_joystick_beside_a_keyboard_on_one_usb_device_is_marked() {
        // Bits 30, 44 and 57 (A, Z, Space) in the lowest word; BTN_JOYSTICK (0x120) and
        // BTN_GAMEPAD (0x130) in the fifth.
        const KEYBOARD: &str = "200100040000000";
        const JOYSTICK: &str = "100000000 0 0 0 0";
        const GAMEPAD: &str = "1000000000000 0 0 0 0";
        // (node, USB device, interface, HID device, keys, marked)
        let cases = [
            // A Q1 HE on its cable: keyboard and joystick on one interface.
            (
                "event1",
                "usb1/1-1",
                "1-1:1.0",
                "0003:3434:0B11.0001",
                KEYBOARD,
                None,
            ),
            (
                "event2",
                "usb1/1-1",
                "1-1:1.0",
                "0003:3434:0B11.0001",
                JOYSTICK,
                Some(true),
            ),
            // The Link receiver: keyboard and joystick on two interfaces of one device.
            (
                "event3",
                "usb1/1-2",
                "1-2:1.2",
                "0003:3434:D030.0003",
                KEYBOARD,
                None,
            ),
            (
                "event4",
                "usb1/1-2",
                "1-2:1.1",
                "0003:3434:D030.0002",
                JOYSTICK,
                Some(true),
            ),
            // A flight stick and a gamepad on their own.
            (
                "event5",
                "usb1/1-3",
                "1-3:1.0",
                "0003:044F:B10A.0004",
                JOYSTICK,
                Some(false),
            ),
            (
                "event6",
                "usb1/1-4",
                "1-4:1.0",
                "0003:054C:0CE6.0005",
                GAMEPAD,
                Some(false),
            ),
            // A gamepad beside a keyboard on one device stays a pad.
            (
                "event7",
                "usb1/1-5",
                "1-5:1.0",
                "0003:1234:5678.0007",
                KEYBOARD,
                None,
            ),
            (
                "event8",
                "usb1/1-5",
                "1-5:1.1",
                "0003:1234:5678.0008",
                "1000100000000 0 0 0 0",
                Some(false),
            ),
            // A Bluetooth keyboard and joystick behind one adapter are two devices.
            (
                "event9",
                "usb2/2-1",
                "2-1:1.0/bluetooth/hci0/hci0:1",
                "0005:046D:B342.0009",
                KEYBOARD,
                None,
            ),
            (
                "event10",
                "usb2/2-1",
                "2-1:1.0/bluetooth/hci0/hci0:2",
                "0005:044F:B10A.000A",
                JOYSTICK,
                Some(false),
            ),
        ];
        let root = tempfile::tempdir().unwrap();
        for (event, usb, interface, hid, keys, _) in cases {
            node(root.path(), event, usb, interface, hid, keys);
        }

        let found = scan(Path::new("/dev"), root.path());

        let marked: Vec<(&str, bool)> = found
            .iter()
            .map(|f| (f.name.as_str(), f.keyboard_joystick))
            .collect();
        let want: Vec<(&str, bool)> = cases
            .iter()
            .filter_map(|&(event, .., marked)| marked.map(|m| (event, m)))
            .collect();
        assert_eq!(marked, want);
    }

    #[test]
    fn a_sony_pad_finds_the_touchpad_beside_it_and_other_pads_do_not() {
        // Keys as a DualSense reports them: the pad's buttons from BTN_SOUTH (0x130) up; its
        // touchpad node's BTN_LEFT (0x110), BTN_TOOL_FINGER, BTN_TOUCH and BTN_TOOL_DOUBLETAP.
        const PAD: &str = "7fdb000000000000 0 0 0 0";
        const TOUCHPAD: &str = "2420 10000 0 0 0 0";
        let root = tempfile::tempdir().unwrap();
        // (node, USB device, HID device, keys)
        let nodes = [
            ("event8", "usb1/1-1", "0003:054C:0CE6.0001", PAD),
            ("event9", "usb1/1-1", "0003:054C:0CE6.0001", "0"),
            ("event10", "usb1/1-1", "0003:054C:0CE6.0001", TOUCHPAD),
            // A pad not of Sony's with a touchpad-like node beside it.
            ("event20", "usb1/1-2", "0003:1234:5678.0002", PAD),
            ("event21", "usb1/1-2", "0003:1234:5678.0002", TOUCHPAD),
        ];
        for (event, usb, hid, keys) in nodes {
            node(root.path(), event, usb, "1-x:1.3", hid, keys);
        }

        let found = scan(Path::new("/dev"), root.path());

        let touchpads: Vec<(&str, Option<PathBuf>)> =
            found.iter().map(|f| (f.name.as_str(), f.touchpad.clone())).collect();
        assert_eq!(
            touchpads,
            [
                ("event8", Some(PathBuf::from("/dev/input/event10"))),
                ("event20", None),
            ]
        );
    }

    #[test]
    fn ultimate2_pads_keep_their_hidraw_node_without_ev_ff() {
        const PAD: &str = "7fdb000000000000 0 0 0 0";
        let cases = [
            (
                "event30",
                "usb1/1-3",
                "1-3:1.0",
                "0003:2DC8:6012.0001",
                "hidraw5",
                Kind::Ultimate2,
                Some(PathBuf::from("/dev/hidraw5")),
            ),
            (
                "event31",
                "usb2/2-1",
                "2-1:1.0/bluetooth/hci0/hci0:1",
                "0005:2DC8:6011.0002",
                "hidraw6",
                Kind::Ultimate2,
                Some(PathBuf::from("/dev/hidraw6")),
            ),
            (
                "event32",
                "usb1/1-4",
                "1-4:1.0",
                "0003:1234:5678.0003",
                "hidraw7",
                Kind::Other,
                None,
            ),
        ];
        let root = tempfile::tempdir().unwrap();
        for (event, usb, interface, hid, hidraw, ..) in &cases {
            node(root.path(), event, usb, interface, hid, PAD);
            let hid_dir = root.path().join("devices").join(usb).join(interface).join(hid);
            fs::create_dir_all(hid_dir.join("hidraw").join(hidraw)).unwrap();
        }

        let found = scan(Path::new("/dev"), root.path());
        let got: Vec<(&str, Kind, bool, bool, Option<PathBuf>)> = found
            .iter()
            .map(|p| (p.name.as_str(), p.kind, p.rumble, p.has_hid_rumble(), p.hidraw.clone()))
            .collect();
        let want: Vec<(&str, Kind, bool, bool, Option<PathBuf>)> = cases
            .iter()
            .map(|(event, _, _, _, _, kind, hidraw)| {
                (*event, *kind, false, hidraw.is_some(), hidraw.clone())
            })
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn ultimate2_hidraw_rumble_sends_report_05_deduplicates_and_stops_on_exit_and_drop() {
        let root = tempfile::tempdir().unwrap();
        let event = root.path().join("event30");
        let hidraw = root.path().join("hidraw5");
        let hidraw_drop = root.path().join("hidraw6");
        fs::write(&event, []).unwrap();
        fs::write(&hidraw, []).unwrap();
        fs::write(&hidraw_drop, []).unwrap();
        let make_found = |node: PathBuf| Found {
            event: event.clone(),
            name: "8BitDo Ultimate 2".into(),
            kind: Kind::Ultimate2,
            bus: BUS_USB,
            vendor: EIGHTBITDO,
            product: 0x6012,
            version: 0x0111,
            driver: "hid-generic".into(),
            hidraw: Some(node),
            touchpad: None,
            rumble: false,
            keyboard_joystick: false,
        };

        // Report encoding, lower-byte deduplication, and exit-flush cleanup while the Pad is
        // still live (as inside the leaked static GameInput Hub).
        {
            let mut pad = Pad::open_input(make_found(hidraw.clone())).unwrap();
            assert!(pad.can_rumble());
            assert!(!pad.has_outputs());
            pad.rumble(0xff00, 0x7f00).unwrap();
            let shared = pad.rumbler.as_ref().unwrap().shared.clone();
            assert!(waited_for(&shared, WITHIN, |w| !w.uploading && w.held == Some((0xff00, 0x7f00))));
            // Lower-byte changes map to the same 8-bit report and are skipped.
            pad.rumble(0xff80, 0x7f10).unwrap();
            assert!(waited_for(&shared, WITHIN, |w| !w.uploading && w.held == Some((0xff80, 0x7f10))));
            pad.rumble(0, 0).unwrap();
            assert!(waited_for(&shared, WITHIN, |w| !w.uploading && w.held == Some((0, 0))));
            pad.rumble(0x6000, 0x3000).unwrap();
            assert!(waited_for(&shared, WITHIN, |w| !w.uploading && w.held == Some((0x6000, 0x3000))));
            // Process exit path (`end_title` / `exit_now` / `atexit`) stops motors without Drop.
            crate::sys::flush_before_exit();
            // Dropping afterwards must not emit a duplicate stop packet.
            drop(pad);
            assert!(ended_within(&shared, WITHIN));
        }

        // Dropping a rumbling Pad without a prior exit flush also stops the motors.
        {
            let mut pad = Pad::open_input(make_found(hidraw_drop.clone())).unwrap();
            pad.rumble(0x4000, 0x2000).unwrap();
            let shared = pad.rumbler.as_ref().unwrap().shared.clone();
            assert!(waited_for(&shared, WITHIN, |w| !w.uploading && w.held == Some((0x4000, 0x2000))));
            drop(pad);
            assert!(ended_within(&shared, WITHIN));
        }

        assert_eq!(
            fs::read(&hidraw).unwrap(),
            [
                0x05, 0xff, 0x7f, 0x00, 0x00,
                0x05, 0x00, 0x00, 0x00, 0x00,
                0x05, 0x60, 0x30, 0x00, 0x00,
                0x05, 0x00, 0x00, 0x00, 0x00,
            ]
        );
        assert_eq!(
            fs::read(&hidraw_drop).unwrap(),
            [
                0x05, 0x40, 0x20, 0x00, 0x00,
                0x05, 0x00, 0x00, 0x00, 0x00,
            ]
        );
    }

    #[test]
    fn ultimate2_without_writable_hidraw_cannot_rumble_and_reports_access_problem() {
        let root = tempfile::tempdir().unwrap();
        let event = root.path().join("event30");
        fs::write(&event, []).unwrap();
        let found = Found {
            event,
            name: "8BitDo Ultimate 2".into(),
            kind: Kind::Ultimate2,
            bus: BUS_USB,
            vendor: EIGHTBITDO,
            product: 0x6012,
            version: 0x0111,
            driver: "hid-generic".into(),
            hidraw: Some(root.path().join("missing-hidraw")),
            touchpad: None,
            rumble: false,
            keyboard_joystick: false,
        };

        assert!(access_problem(&found).is_some());
        let mut pad = Pad::open_input(found).unwrap();
        assert!(!pad.can_rumble());
        assert_eq!(
            pad.rumble(u16::MAX, u16::MAX).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}
