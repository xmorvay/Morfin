#![allow(non_snake_case)]

use pengvin_probe::{Condvar, Mutex};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, OsString, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use crate::settings::WindowSystem;
use crate::wayland;
use crate::x11::{self, Pointer};

#[repr(C)]
pub struct WNDCLASSEXA {
    pub cbSize: u32,
    pub style: u32,
    pub lpfnWndProc: usize,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: usize,
    pub hIcon: usize,
    pub hCursor: usize,
    pub hbrBackground: usize,
    pub lpszMenuName: *const c_char,
    pub lpszClassName: *const c_char,
    pub hIconSm: usize,
}

const WM_NCCREATE: u32 = 0x0081;

struct Class {
    name: String,
    atom: u16,
    procedure: usize,
}

static CLASSES: Mutex<Vec<Class>> = Mutex::new(Vec::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindow {
    Wayland {
        display: *mut c_void,
        surface: *mut c_void,
    },
    X11 {
        connection: *mut c_void,
        window: u32,
    },
}

#[derive(Clone, Copy)]
enum WindowHandle {
    Wayland(usize),
    X11(u32),
}

#[derive(Clone, Copy)]
struct Window {
    hwnd: usize,
    handle: WindowHandle,
    thread: u32,
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);
static SHOWN: AtomicBool = AtomicBool::new(false);
static FULLSCREEN: Mutex<FullscreenMode> = Mutex::new(FullscreenMode { now: None });

/// The mode last sent to the compositor; None before the window opens.
struct FullscreenMode {
    now: Option<bool>,
}

#[derive(Clone, Copy)]
enum ModeChange {
    Set(bool),
    Toggle,
}

/// Records the new mode and sends it in one step, so the last request sent is always the one recorded.
fn change_mode(mode: &Mutex<FullscreenMode>, change: ModeChange, send: impl FnOnce(bool)) -> Option<bool> {
    let mut mode = mode.lock().unwrap_or_else(|e| e.into_inner());
    let fullscreen = match change {
        ModeChange::Set(fullscreen) => fullscreen,
        ModeChange::Toggle => !mode.now?,
    };
    mode.now = Some(fullscreen);
    send(fullscreen);
    Some(fullscreen)
}

pub fn fullscreen() -> Option<bool> {
    FULLSCREEN.lock().unwrap_or_else(|e| e.into_inner()).now
}

/// X11: the back and forward buttons held (bits 0 and 1) and the wheel's notches not yet taken
/// (+ up), from the window's button events; the server's pointer query has neither.
static X11_SIDE: AtomicU8 = AtomicU8::new(0);
static X11_WHEEL: AtomicI32 = AtomicI32::new(0);

fn x11_button(button: u8, pressed: bool) {
    match (button, pressed) {
        (4, true) => {
            X11_WHEEL.fetch_add(1, Ordering::Relaxed);
        }
        (5, true) => {
            X11_WHEEL.fetch_sub(1, Ordering::Relaxed);
        }
        (8 | 9, _) => {
            let bit = 1 << (button - 8);
            if pressed {
                X11_SIDE.fetch_or(bit, Ordering::Relaxed);
            } else {
                X11_SIDE.fetch_and(!bit, Ordering::Relaxed);
            }
        }
        _ => {}
    }
}

enum DisplayServer {
    Wayland(wayland::Display),
    X11(x11::Display),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Server {
    Wayland,
    X11,
}

/// The display server to open first, from `display.window_system` and the environment (`var` reads a variable,
/// empty counting as unset). Under gamescope (`GAMESCOPE_WAYLAND_DISPLAY`) with its Xwayland there, `auto` takes X11:
/// gamescope offers HDR10 to X11 windows only, so a Wayland window there is held to SDR. A `WAYLAND_SOCKET` a parent
/// handed over stays Wayland.
fn server(system: WindowSystem, var: impl Fn(&str) -> Option<OsString>) -> Server {
    let set = |name: &str| var(name).is_some_and(|v| !v.is_empty());
    match system {
        WindowSystem::X11 => Server::X11,
        WindowSystem::Wayland => Server::Wayland,
        WindowSystem::Auto if set("WAYLAND_SOCKET") => Server::Wayland,
        WindowSystem::Auto if !set("WAYLAND_DISPLAY") => Server::X11,
        WindowSystem::Auto if set("GAMESCOPE_WAYLAND_DISPLAY") && set("DISPLAY") => Server::X11,
        WindowSystem::Auto => Server::Wayland,
    }
}

impl DisplayServer {
    /// `wayland` and `x11` open only that server; `auto` falls back to the other one when its pick will not open.
    fn open() -> Result<Self, String> {
        let system = crate::settings::settings().window_system;
        let wayland_there = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        let first = server(system, |name| std::env::var_os(name));
        let opened = match first {
            Server::Wayland => wayland::Display::open().map(Self::Wayland),
            Server::X11 => x11::Display::open().map(Self::X11),
        };
        let err = match opened {
            Ok(d) => {
                if system == WindowSystem::Auto && first == Server::X11 && wayland_there("WAYLAND_DISPLAY") {
                    tracing::info!("under gamescope: the window is on its Xwayland, where gamescope offers HDR10");
                }
                return Ok(d);
            }
            Err(e) if system != WindowSystem::Auto => return Err(e),
            Err(e) => e,
        };
        match first {
            Server::Wayland => {
                tracing::warn!(error = %err, "Wayland unavailable; falling back to X11");
                x11::Display::open().map(Self::X11).map_err(|x| format!("Wayland: {err}; X11 fallback: {x}"))
            }
            Server::X11 if wayland_there("WAYLAND_DISPLAY") => {
                tracing::warn!(error = %err, "gamescope's Xwayland unavailable; falling back to Wayland, without HDR10");
                wayland::Display::open().map(Self::Wayland).map_err(|w| format!("X11: {err}; Wayland fallback: {w}"))
            }
            Server::X11 => Err(err),
        }
    }

    fn screen_size(&self) -> Option<(u16, u16)> {
        match self {
            Self::Wayland(d) => d.screen_size(),
            Self::X11(d) => Some(d.screen_size()),
        }
    }

    fn create_window(
        &self,
        width: u16,
        height: u16,
        name: &str,
        fullscreen: bool,
    ) -> Result<WindowHandle, String> {
        match self {
            Self::Wayland(d) => {
                crate::steam_focus::start();
                d.create_window(width, height, name, fullscreen)
                    .map(|surface| WindowHandle::Wayland(surface as usize))
            }
            Self::X11(d) => d
                .create_window(width, height, name, fullscreen)
                .map(WindowHandle::X11),
        }
    }

    fn map(&self, handle: WindowHandle) {
        match (self, handle) {
            (Self::Wayland(d), WindowHandle::Wayland(_)) => d.map(),
            (Self::X11(d), WindowHandle::X11(xid)) => d.map(xid),
            _ => {}
        }
    }
}

fn display() -> Result<&'static DisplayServer, String> {
    static DISPLAY: OnceLock<Result<DisplayServer, String>> = OnceLock::new();
    DISPLAY
        .get_or_init(DisplayServer::open)
        .as_ref()
        .map_err(Clone::clone)
}

pub fn title_window() -> Option<NativeWindow> {
    let window = (*WINDOW.lock().unwrap_or_else(|e| e.into_inner()))?;
    match (display().ok()?, window.handle) {
        (DisplayServer::Wayland(d), WindowHandle::Wayland(surface)) => {
            Some(NativeWindow::Wayland {
                display: d.raw_display(),
                surface: surface as *mut c_void,
            })
        }
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => Some(NativeWindow::X11 {
            connection: d.connection(),
            window: xid,
        }),
        _ => None,
    }
}

/// A window or surface of the display, not the title's, for `f` to ask a Vulkan surface of it what it offers.
pub fn with_probe_surface<R>(f: impl FnOnce(NativeWindow) -> R) -> Option<R> {
    let made = match display().ok()? {
        DisplayServer::Wayland(d) => d.with_bare_surface(|surface| {
            f(NativeWindow::Wayland { display: d.raw_display(), surface })
        }),
        DisplayServer::X11(d) => d.with_bare_window(|window| {
            f(NativeWindow::X11 { connection: d.connection(), window })
        }),
    };
    made.map_err(|error| tracing::warn!(%error, "no probe surface")).ok()
}

/// The luminances of each output the title may be shown on, with that output: one once its window is on an output
/// or certain to open on one, else every output there is. Wayland only: X11 (gamescope's included) reports none.
pub fn display_luminances() -> Result<Vec<(crate::wayland::Luminance, String)>, String> {
    match display()? {
        DisplayServer::Wayland(d) => d.output_luminances(),
        DisplayServer::X11(_) => Err("X11 reports no display luminance".into()),
    }
}

pub fn screen_size() -> Option<(u32, u32)> {
    let (w, h) = display().ok()?.screen_size()?;
    (w > 0 && h > 0).then_some((u32::from(w), u32::from(h)))
}

pub fn set_fullscreen(fullscreen: bool) {
    // Read before the mode's lock: window creation records the mode under the window's lock.
    let handle = title_handle();
    let Ok(display) = display() else { return };
    change_mode(&FULLSCREEN, ModeChange::Set(fullscreen), |fullscreen| match (display, handle) {
        (DisplayServer::Wayland(d), _) => d.set_fullscreen(fullscreen),
        (DisplayServer::X11(d), Some(WindowHandle::X11(w))) => d.set_fullscreen(w, fullscreen),
        (DisplayServer::X11(_), _) => {}
    });
}

pub fn client_size() -> Option<(u32, u32)> {
    match display().ok()? {
        DisplayServer::Wayland(d) => d.client_size(),
        DisplayServer::X11(_) => None,
    }
}

pub fn size_line() -> Option<String> {
    match display().ok()? {
        DisplayServer::Wayland(d) => Some(d.size_line()),
        DisplayServer::X11(_) => None,
    }
}

fn title_handle() -> Option<WindowHandle> {
    WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|w| w.handle)
}

pub fn focused() -> bool {
    let Some(handle) = title_handle() else {
        return false;
    };
    match (display().ok(), handle) {
        (Some(DisplayServer::Wayland(d)), WindowHandle::Wayland(_)) => d.focused(),
        (Some(DisplayServer::X11(d)), WindowHandle::X11(xid)) => d.focus() == Some(xid),
        _ => false,
    }
}

pub fn keys_down() -> Vec<u8> {
    let mut down = match display().ok() {
        Some(DisplayServer::Wayland(d)) => d.keys_down(),
        Some(DisplayServer::X11(d)) => d
            .keymap()
            .map(|keymap| crate::keys::held(&keymap))
            .unwrap_or_default(),
        None => Vec::new(),
    };
    down.extend(
        INJECTED_KEYS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied(),
    );
    down.sort_unstable();
    down.dedup();
    down
}

/// The letter at a physical gameplay key in the desktop's active layout.
/// Only unavailable layout data falls back to the existing QWERTY mapping.
pub fn key_letter(vk: u8) -> Option<u8> {
    crate::keyboard_layout::letter(layout_character(vk).unwrap_or_else(|| {
        if vk.is_ascii_uppercase() { u32::from(vk) } else { 0 }
    }))
}

/// The character `vk` types in the desktop's layout with the modifiers held now.
/// Without layout data, US QWERTY with `shift`.
pub fn key_text(vk: u8, shift: bool) -> Option<char> {
    match layout_character(vk) {
        Some(c) => char::from_u32(c).filter(|&c| c != '\0'),
        None => char_for(vk, shift),
    }
}

fn layout_character(vk: u8) -> Option<u32> {
    match display().ok() {
        Some(DisplayServer::Wayland(d)) => d.key_character(vk),
        Some(DisplayServer::X11(d)) => d.key_character(vk),
        None => None,
    }
}

/// Whether `vk` is currently down — `keys_down().contains(vk)` without
/// building, sorting and deduping the set per call (plugin input polls call
/// GetAsyncKeyState hundreds of times per frame).
pub fn key_down(vk: u8) -> bool {
    let down = match display().ok() {
        Some(DisplayServer::Wayland(d)) => d.key_down(vk),
        Some(DisplayServer::X11(d)) => d
            .keymap()
            .map(|keymap| crate::keys::held_contains(&keymap, vk))
            .unwrap_or(false),
        None => false,
    };
    down || INJECTED_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&vk)
}

pub fn pointer() -> Option<Pointer> {
    match (display().ok()?, title_handle()?) {
        (DisplayServer::Wayland(d), WindowHandle::Wayland(_)) => d.pointer(),
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => d.pointer(xid).map(|p| {
            let side = X11_SIDE.load(Ordering::Relaxed);
            Pointer {
                side: [side & 1 != 0, side & 2 != 0],
                ..p
            }
        }),
        _ => None,
    }
}

pub fn take_wheel() -> i32 {
    match display().ok() {
        Some(DisplayServer::Wayland(d)) => d.take_wheel(),
        Some(DisplayServer::X11(_)) => X11_WHEEL.swap(0, Ordering::Relaxed),
        None => 0,
    }
}

pub fn warp_pointer(x: i32, y: i32) -> Option<(i32, i32)> {
    match (display().ok()?, title_handle()?) {
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => {
            d.warp_pointer(xid, i16::try_from(x).ok()?, i16::try_from(y).ok()?);
            d.pointer(xid).filter(|p| p.same_screen).map(|p| (p.x, p.y))
        }
        _ => None,
    }
}

pub fn hide_cursor(hidden: bool) {
    match (display().ok(), title_handle()) {
        (Some(DisplayServer::Wayland(d)), Some(WindowHandle::Wayland(_))) => d.hide_cursor(hidden),
        (Some(DisplayServer::X11(d)), Some(WindowHandle::X11(xid))) => d.hide_cursor(xid, hidden),
        _ => {}
    }
}

/// Engages or releases pointer lock (on Wayland, `zwp_pointer_constraints_v1`
/// + hidden cursor; on X11, hidden cursor so Xwayland locks warps).
pub fn set_pointer_locked(locked: bool) {
    match (display().ok(), title_handle()) {
        (Some(DisplayServer::Wayland(d)), Some(WindowHandle::Wayland(_))) => {
            d.set_pointer_locked(locked)
        }
        (Some(DisplayServer::X11(d)), Some(WindowHandle::X11(xid))) => d.hide_cursor(xid, locked),
        _ => {}
    }
}

/// On Wayland, where the locked pointer appears once released, in the title window's surface
/// coordinates (it takes effect at the next present; Wayland lets no client place the pointer
/// otherwise). False elsewhere: X11 places a pointer with [`warp_pointer`].
pub fn set_cursor_position_hint(x: f64, y: f64) -> bool {
    match (display().ok(), title_handle()) {
        (Some(DisplayServer::Wayland(d)), Some(WindowHandle::Wayland(_))) => {
            d.set_cursor_position_hint(x, y);
            true
        }
        _ => false,
    }
}

pub fn set_pointer_confined(confined: bool) -> bool {
    match (display().ok(), title_handle()) {
        (Some(DisplayServer::Wayland(d)), Some(WindowHandle::Wayland(_))) => {
            d.set_pointer_confined(confined);
            true
        }
        _ => false,
    }
}

pub fn take_pointer_delta() -> Option<(i32, i32)> {
    match display().ok()? {
        DisplayServer::Wayland(d) => Some(d.take_pointer_delta()),
        DisplayServer::X11(_) => None,
    }
}

pub(crate) fn inject_pointer_motion(dx: f64, dy: f64) {
    if let Ok(DisplayServer::Wayland(d)) = display() {
        d.inject_pointer_motion(dx, dy);
    }
}

/// # Safety
/// `class` is null or a `WNDCLASSEXA` whose class name is null, an atom or
/// a NUL-terminated string.
pub unsafe extern "win64" fn RegisterClassExA(class: *const WNDCLASSEXA) -> u16 {
    // SAFETY: the caller's contract.
    let Some(class) = (unsafe { class.as_ref() }) else {
        return 0;
    };
    if class.cbSize as usize != size_of::<WNDCLASSEXA>() || class.lpfnWndProc == 0 {
        return 0;
    }
    // SAFETY: the caller's contract.
    let Some(name) = (unsafe { class_name(class.lpszClassName) }) else {
        return 0;
    };
    register(name, class.lpfnWndProc)
}

fn register(name: String, procedure: usize) -> u16 {
    let mut classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner());
    if classes.iter().any(|c| c.name.eq_ignore_ascii_case(&name)) {
        crate::thread::set_last_error(1410); // ERROR_CLASS_ALREADY_EXISTS
        return 0;
    }
    // Registered classes take atoms from 0xC000 up, as on Windows.
    let atom = 0xC000 + classes.len() as u16;
    tracing::info!(
        name,
        atom,
        procedure = format_args!("{procedure:#x}"),
        "window class registered"
    );
    classes.push(Class {
        name,
        atom,
        procedure,
    });
    atom
}

unsafe fn class_name(name: *const c_char) -> Option<String> {
    if (name as usize) <= 0xFFFF {
        return None;
    }
    // SAFETY: the caller's contract: a NUL-terminated string.
    Some(
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .to_lowercase(),
    )
}

unsafe fn class_procedure(class: *const c_char) -> Option<usize> {
    let classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner());
    let found = if (class as usize) <= 0xFFFF {
        classes
            .iter()
            .find(|c| usize::from(c.atom) == class as usize)
    } else {
        // SAFETY: the caller's contract.
        let name = unsafe { class_name(class) }?;
        classes.iter().find(|c| c.name == name)
    };
    found.map(|c| c.procedure)
}

/// # Safety
/// `code` points at 7 readable bytes, and if they are such a jump, its slot
/// is a readable `usize`.
unsafe fn jumps_to(code: *const u8, target: usize) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let code = if *code == 0x48 { code.add(1) } else { code };
        if *code != 0xFF || *code.add(1) != 0x25 {
            return false;
        }
        let rel = code.add(2).cast::<i32>().read_unaligned();
        let slot = code.add(6).wrapping_offset(rel as isize).cast::<usize>();
        pengvin_probe::target(slot.read_unaligned()) == target
    }
}

fn fit(w: i32, h: i32, screen: (u16, u16)) -> (u16, u16) {
    let (aw, ah) = (i32::from(screen.0), i32::from(screen.1));
    if w <= 0 || h <= 0 {
        return (aw.max(1) as u16, ah.max(1) as u16);
    }
    if w <= aw && h <= ah {
        return (w as u16, h as u16);
    }
    let scale = f64::min(f64::from(aw) / f64::from(w), f64::from(ah) / f64::from(h));
    (
        ((f64::from(w) * scale) as i32).max(1) as u16,
        ((f64::from(h) * scale) as i32).max(1) as u16,
    )
}

const TITLE_ICON: &[u8] = include_bytes!("../../pengvin-gui/assets/title-256.png");

/// X11 expects width and height followed by top-down ARGB pixels.
pub(crate) fn icon_cardinals() -> Vec<u32> {
    let Ok(icon) = image::load_from_memory_with_format(TITLE_ICON, image::ImageFormat::Png) else {
        return Vec::new();
    };
    let rgba = icon.into_rgba8();
    let mut out = Vec::with_capacity(2 + rgba.len() / 4);
    out.extend([rgba.width(), rgba.height()]);
    out.extend(rgba.pixels().map(|pixel| {
        let [r, g, b, a] = pixel.0;
        u32::from_be_bytes([a, r, g, b])
    }));
    out
}

pub(crate) fn fullscreen_output() -> Option<String> {
    crate::settings::settings().monitor.as_ref().map(|monitor| monitor.as_str().to_owned())
}

/// The handle the title's window gets; any nonzero value works, since the
/// title only passes it back to [`ShowWindow`].
const TITLE_HWND: usize = 0x10010;

/// # Safety
/// `class` is an atom or a NUL-terminated string; the class's procedure
/// points at readable code (it is the title's).
pub unsafe extern "win64" fn CreateWindowExA(
    ex_style: u32,
    class: *const c_char,
    _name: *const c_char,
    style: u32,
    _x: i32,
    _y: i32,
    width: i32,
    height: i32,
    parent: usize,
    _menu: usize,
    _instance: usize,
    _param: *const c_void,
) -> usize {
    if parent != 0 {
        tracing::error!(
            parent,
            "CreateWindowExA: child windows are not supported natively"
        );
        return 0;
    }
    // SAFETY: the caller's contract.
    let Some(procedure) = (unsafe { class_procedure(class) }) else {
        tracing::error!("CreateWindowExA: unknown window class");
        return 0;
    };
    // SAFETY: the caller's contract.
    if !unsafe { jumps_to(procedure as *const u8, DefWindowProcA as *const () as usize) } {
        tracing::error!(
            procedure = format_args!("{procedure:#x}"),
            "CreateWindowExA: the class procedure is not `jmp [DefWindowProcA]`; this title \
             handles window messages, which the native window does not deliver"
        );
        return 0;
    }
    let mut slot = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some() {
        tracing::error!("CreateWindowExA: a second top-level window is not supported natively");
        return 0;
    }
    let display = match display() {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(e, "CreateWindowExA: no display server");
            return 0;
        }
    };
    let fullscreen = crate::settings::settings().fullscreen;
    let (w, h) = fit(width, height, display.screen_size().unwrap_or((1920, 1080)));
    let handle = match display.create_window(w, h, "PengVIn Title", fullscreen) {
        Ok(handle) => handle,
        Err(e) => {
            tracing::error!(e, "CreateWindowExA: native window not created");
            return 0;
        }
    };
    let (backend, id) = match handle {
        WindowHandle::Wayland(surface) => ("wayland", surface),
        WindowHandle::X11(xid) => ("x11", xid as usize),
    };
    // The title's size is its outer size on Windows; here it is the client size.
    tracing::info!(
        backend,
        width,
        height,
        client = ?(w, h),
        style = format_args!("{style:#x}"),
        ex_style = format_args!("{ex_style:#x}"),
        fullscreen,
        id = format_args!("{id:#x}"),
        "title window created"
    );
    *slot = Some(Window {
        hwnd: TITLE_HWND,
        handle,
        thread: crate::thread::GetCurrentThreadId(),
    });
    change_mode(&FULLSCREEN, ModeChange::Set(fullscreen), |_| {});
    drop(slot);
    if backend == "wayland" {
        crate::steam_input::start();
    }
    pump_events(display, handle);
    TITLE_HWND
}

fn pump_events(display: &'static DisplayServer, handle: WindowHandle) {
    match (display, handle) {
        (DisplayServer::Wayland(display), WindowHandle::Wayland(_)) => {
            pengvin_linux::thread::spawn(
                pengvin_linux::thread::Class::Io,
                "wayland events",
                0,
                move || {
                    while let Some(event) = display.wait_event() {
                        match event {
                            wayland::Event::Close => crate::psm::end_title("window closed"),
                            wayland::Event::ToggleFullscreen => {
                                let fullscreen = change_mode(&FULLSCREEN, ModeChange::Toggle, |fullscreen| {
                                    display.set_fullscreen(fullscreen)
                                });
                                tracing::info!(?fullscreen, "native Wayland window toggled fullscreen");
                            }
                        }
                    }
                    crate::psm::end_title("lost the Wayland connection");
                },
            )
            .expect("spawn the Wayland event thread");
        }
        (DisplayServer::X11(display), WindowHandle::X11(xid)) => {
            pengvin_linux::thread::spawn(
                pengvin_linux::thread::Class::Io,
                "x11 events",
                0,
                move || {
                    let mut return_down = false;
                    let mut last_return_release_time: Option<u32> = None;
                    while let Some(event) = display.wait_event() {
                        match event {
                            x11::Event::Close(window) if window == xid => {
                                crate::psm::end_title("window closed")
                            }
                            x11::Event::KeyPress {
                                window,
                                keycode,
                                state,
                                time,
                            } if window == xid && keycode == x11::KEYCODE_RETURN => {
                                if !return_down && last_return_release_time != Some(time) {
                                    return_down = true;
                                    if (state & x11::MOD1_MASK) != 0 {
                                        let fullscreen = change_mode(&FULLSCREEN, ModeChange::Toggle, |fullscreen| display.set_fullscreen(xid, fullscreen),
                                        );
                                        tracing::info!(?fullscreen, "native X11 window toggled fullscreen");
                                    }
                                }
                            }
                            x11::Event::KeyRelease {
                                window,
                                keycode,
                                time,
                            } if window == xid && keycode == x11::KEYCODE_RETURN => {
                                return_down = false;
                                last_return_release_time = Some(time);
                            }
                            x11::Event::Button {
                                window,
                                button,
                                pressed,
                            } if window == xid => x11_button(button, pressed),
                            x11::Event::Focus { window, focused } if window == xid => {
                                if focused {
                                    display.ignore_held_keys();
                                }
                                x11::keep_display_on(focused)
                            }
                            x11::Event::Error { code, sequence } => {
                                tracing::warn!(code, sequence, "X request refused")
                            }
                            _ => {}
                        }
                    }
                    crate::psm::end_title("lost the X connection");
                },
            )
            .expect("spawn the X event thread");
        }
        _ => {}
    }
}

pub extern "win64" fn ShowWindow(hwnd: usize, show: i32) -> i32 {
    if virtual_present(hwnd) {
        let previous = with_virtual(hwnd, |window| {
            let was = window.visible;
            let now = show != 0;
            window.visible = now;
            if was != now && window.layered.is_some() {
                LAYERED_GENERATION.fetch_add(1, Ordering::Relaxed);
            }
            was
        })
        .unwrap_or(false);
        // Only activating commands take the foreground; SW_SHOWNOACTIVATE (4)
        // and SW_SHOWNA (8) display without activating — layered overlays
        // rely on staying non-foreground while shown.
        if matches!(show, 1 | 2 | 3 | 5 | 9 | 10) {
            FOREGROUND_WINDOW.store(hwnd, Ordering::Relaxed);
        }
        return i32::from(previous);
    }
    let window = *WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(window) = window.filter(|w| w.hwnd == hwnd) else {
        return 0;
    };
    // `show` is honoured as "show" whatever its value: the title has one
    // window and shows it once.
    tracing::info!(show, "title window shown");
    if let Ok(display) = display() {
        display.map(window.handle);
    }
    i32::from(SHOWN.swap(true, Ordering::Relaxed))
}

/// # Safety
/// `msg` is null or a writable 48-byte `MSG`.
pub unsafe extern "win64" fn PeekMessageA(
    msg: *mut c_void,
    hwnd: usize,
    min: u32,
    max: u32,
    remove: u32,
) -> i32 {
    peek_message_inner(msg, hwnd, min, max, remove, true)
}

pub extern "win64" fn TranslateMessage(_msg: *const c_void) -> i32 {
    0
}

/// # Safety
/// `msg` is null or a readable 48-byte `MSG`.
pub unsafe extern "win64" fn DispatchMessageA(msg: *const c_void) -> isize {
    dispatch_message_inner(msg, true)
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn DefWindowProcA(
    hwnd: usize,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    // SAFETY: forwarded with identical contract.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct MONITORINFO {
    pub cbSize: u32,
    pub rcMonitor: RECT,
    pub rcWork: RECT,
    pub dwFlags: u32,
}

const MONITORINFOF_PRIMARY: u32 = 1;
const MONITOR_DEFAULTTOPRIMARY: u32 = 1;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const MONITOR_TAG: usize = 0x4d4f_4e00_0000_0000;

fn unanswered(call: &'static str, what: &str) {
    static SAID: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&call) {
        said.push(call);
        tracing::error!(call, what, "USER32: this host cannot answer, and the call fails");
    }
}

fn title(hwnd: usize) -> Option<Window> {
    (*WINDOW.lock().unwrap_or_else(|e| e.into_inner())).filter(|w| w.hwnd == hwnd)
}

fn x11_window(hwnd: usize, call: &'static str) -> Option<(&'static x11::Display, u32)> {
    let handle = title(hwnd)?.handle;
    match (display().ok()?, handle) {
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => Some((d, xid)),
        _ => {
            unanswered(call, "a Wayland surface has no position on a screen");
            None
        }
    }
}

/// # Safety
/// `callback` is null or a function `EnumWindows` may call with `param`.
pub unsafe extern "win64" fn EnumWindows(callback: Option<unsafe extern "win64" fn(usize, isize) -> i32>, param: isize) -> i32 {
    let Some(callback) = callback else {
        return 0;
    };
    let mut windows: Vec<usize> = Vec::new();
    if title(TITLE_HWND).is_some() {
        windows.push(TITLE_HWND);
    }
    let order = VIRTUAL_ORDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for hwnd in order {
        let top_level = with_virtual(hwnd, |window| window.parent == 0).unwrap_or(false);
        if top_level && !windows.contains(&hwnd) {
            windows.push(hwnd);
        }
    }
    for hwnd in windows {
        // SAFETY: the caller's callback, called as `EnumWindows` does.
        if unsafe { callback(hwnd, param) } == 0 {
            return 0;
        }
    }
    1
}

/// # Safety
/// `process` is null or writable.
pub unsafe extern "win64" fn GetWindowThreadProcessId(hwnd: usize, process: *mut u32) -> u32 {
    if let Some(tid) = with_virtual(hwnd, |window| window.owner_tid) {
        if !process.is_null() {
            // SAFETY: the caller's contract.
            unsafe { *process = crate::thread::GetCurrentProcessId() };
        }
        return tid;
    }
    let Some(window) = title(hwnd) else {
        return 0;
    };
    if !process.is_null() {
        // SAFETY: the caller's contract.
        unsafe { *process = crate::thread::GetCurrentProcessId() };
    }
    window.thread
}

pub extern "win64" fn IsWindowVisible(hwnd: usize) -> i32 {
    if let Some(visible) = with_virtual(hwnd, |window| window.visible) {
        return i32::from(visible);
    }
    i32::from(title(hwnd).is_some() && SHOWN.load(Ordering::Relaxed))
}

/// # Safety
/// `rect` is null or writable.
pub unsafe extern "win64" fn GetClientRect(hwnd: usize, rect: *mut RECT) -> i32 {
    if rect.is_null() {
        return 0;
    }
    if let Some([_, _, w, h]) = with_virtual(hwnd, |window| window.rect) {
        // SAFETY: the caller's contract.
        unsafe {
            *rect = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            }
        };
        return 1;
    }
    let size = title(hwnd).and_then(|w| match (display().ok()?, w.handle) {
        (DisplayServer::X11(d), WindowHandle::X11(xid)) => {
            d.size(xid).map(|(w, h)| (i32::from(w), i32::from(h)))
        }
        (DisplayServer::Wayland(d), WindowHandle::Wayland(_)) => {
            d.client_size().map(|(w, h)| (w as i32, h as i32))
        }
        _ => None,
    });
    let Some((right, bottom)) = size.filter(|_| !rect.is_null()) else {
        return 0;
    };
    // SAFETY: the caller's contract.
    unsafe { *rect = RECT { left: 0, top: 0, right, bottom } };
    1
}

/// # Safety
/// `point` is null or a writable `POINT`.
pub unsafe extern "win64" fn ClientToScreen(hwnd: usize, point: *mut [i32; 2]) -> i32 {
    if let Some([x, y, _, _]) = with_virtual(hwnd, |window| window.rect) {
        // SAFETY: the caller's contract.
        let Some(point) = (unsafe { point.as_mut() }) else {
            return 0;
        };
        point[0] += x;
        point[1] += y;
        return 1;
    }
    let Some((d, xid)) = x11_window(hwnd, "ClientToScreen") else {
        return 0;
    };
    // SAFETY: the caller's contract.
    let Some(point) = (unsafe { point.as_mut() }) else {
        return 0;
    };
    let (Ok(x), Ok(y)) = (i16::try_from(point[0]), i16::try_from(point[1])) else {
        return 0;
    };
    let Some((x, y)) = d.to_root(xid, x, y) else {
        return 0;
    };
    *point = [x, y];
    1
}

fn pick(monitors: &[x11::Monitor], window: RECT, flags: u32) -> Option<&x11::Monitor> {
    let overlap = |m: &x11::Monitor| {
        let w = (window.right.min(m.x + m.width) - window.left.max(m.x)).max(0);
        let h = (window.bottom.min(m.y + m.height) - window.top.max(m.y)).max(0);
        i64::from(w) * i64::from(h)
    };
    let gap = |m: &x11::Monitor| {
        let dx = (m.x - window.right).max(window.left - (m.x + m.width)).max(0);
        let dy = (m.y - window.bottom).max(window.top - (m.y + m.height)).max(0);
        i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy)
    };
    match monitors.iter().filter(|m| overlap(m) > 0).max_by_key(|m| overlap(m)) {
        Some(m) => Some(m),
        None if flags == MONITOR_DEFAULTTOPRIMARY => monitors.iter().find(|m| m.primary),
        None if flags == MONITOR_DEFAULTTONEAREST => monitors.iter().min_by_key(|m| gap(m)),
        None => None,
    }
}

fn monitors(call: &'static str, d: &x11::Display) -> Option<Vec<x11::Monitor>> {
    let monitors = d.monitors().filter(|m| !m.is_empty());
    if monitors.is_none() {
        unanswered(call, "the X server lists no monitors (RandR 1.5)");
    }
    monitors
}

pub extern "win64" fn MonitorFromWindow(hwnd: usize, flags: u32) -> usize {
    if virtual_present(hwnd) {
        return MONITOR_TAG;
    }
    const CALL: &str = "MonitorFromWindow";
    let Some((d, xid)) = x11_window(hwnd, CALL) else {
        return 0;
    };
    let (Some((left, top)), Some((w, h)), Some(monitors)) = (d.to_root(xid, 0, 0), d.size(xid), monitors(CALL, d)) else {
        return 0;
    };
    let window = RECT { left, top, right: left + i32::from(w), bottom: top + i32::from(h) };
    pick(&monitors, window, flags).map_or(0, |m| MONITOR_TAG | m.name as usize)
}

/// # Safety
/// `info` is null or a writable `MONITORINFO` whose `cbSize` is set.
pub unsafe extern "win64" fn GetMonitorInfoW(monitor: usize, info: *mut MONITORINFO) -> i32 {
    const CALL: &str = "GetMonitorInfoW";
    // SAFETY: the caller's contract.
    let Some(info) = (unsafe { info.as_mut() }) else {
        return 0;
    };
    if info.cbSize < size_of::<MONITORINFO>() as u32 {
        return 0;
    }
    if (monitor & !0xffff_ffff) != MONITOR_TAG {
        return 0;
    }
    if monitor & 0xffff_ffff == 0 {
        // The one virtual primary monitor (virtual windows, Wayland).
        let (w, h) = client_size().map_or((1920, 1080), |(w, h)| (w as i32, h as i32));
        info.rcMonitor = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        info.rcWork = info.rcMonitor;
        info.dwFlags = MONITORINFOF_PRIMARY;
        if info.cbSize >= 104 {
            let name: Vec<u16> = "DISPLAY1".encode_utf16().chain([0]).collect();
            // SAFETY: cbSize >= 104 guarantees the device-name space at offset 40.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    name.as_ptr(),
                    (info as *mut MONITORINFO).cast::<u8>().add(40) as *mut u16,
                    name.len(),
                )
            };
        }
        return 1;
    }
    // The real-monitor path only fills MONITORINFO; keep the pre-extension
    // refusal for a 104-byte MONITORINFOEXW instead of returning success
    // without writing szDevice.
    if info.cbSize != size_of::<MONITORINFO>() as u32 {
        return 0;
    }
    let Ok(DisplayServer::X11(d)) = display() else {
        return 0;
    };
    let Some(m) = monitors(CALL, d).and_then(|all| {
        all.into_iter().find(|m| m.name as usize == (monitor & 0xffff_ffff))
    }) else {
        return 0;
    };
    let Some([x, y, w, h]) = d.work_area() else {
        unanswered(CALL, "the work area: the window manager publishes no _NET_WORKAREA");
        return 0;
    };
    info.rcMonitor = RECT { left: m.x, top: m.y, right: m.x + m.width, bottom: m.y + m.height };
    info.rcWork = RECT {
        left: m.x.max(x),
        top: m.y.max(y),
        right: info.rcMonitor.right.min(x + w),
        bottom: info.rcMonitor.bottom.min(y + h),
    };
    info.dwFlags = if m.primary { MONITORINFOF_PRIMARY } else { 0 };
    1
}

/// # Safety
/// `rect` is null or writable.
pub unsafe extern "win64" fn OffsetRect(rect: *mut RECT, dx: i32, dy: i32) -> i32 {
    // SAFETY: the caller's contract.
    let Some(r) = (unsafe { rect.as_mut() }) else {
        return 0;
    };
    *r = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
    1
}

/// # Safety
/// `a` and `b` are null or readable.
pub unsafe extern "win64" fn EqualRect(a: *const RECT, b: *const RECT) -> i32 {
    // SAFETY: the caller's contract.
    unsafe { i32::from(a.as_ref().zip(b.as_ref()).is_some_and(|(a, b)| a == b)) }
}

/// A presented layered-window surface (BGRA pixels), captured for the
/// host compositor. Produced by `UpdateLayeredWindow`.
#[derive(Clone)]
pub struct LayeredFrame {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
    pub generation: u64,
}

static LAYERED_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Whether any layered surface has ever been published. Monotonic on
/// purpose: the present path polls it to skip the layered scan entirely
/// in the overwhelmingly common case (no overlay mod loaded), and once
/// an overlay exists the scan cost is already paid for by the overlay.
static LAYERED_EVER_PUBLISHED: AtomicBool = AtomicBool::new(false);

pub fn layered_ever_published() -> bool {
    LAYERED_EVER_PUBLISHED.load(Ordering::Relaxed)
}

/// Publication generation counter bumped on every layered publish so the
/// presenter skips per-present scans while nothing new was published.
pub fn layered_generation() -> u64 {
    LAYERED_GENERATION.load(Ordering::Relaxed)
}

/// Every visible virtual window's latest layered surface, with the offset
/// that rebases it into title-client coordinates (negative parent origin
/// for owned overlays). Cheap to poll: frames are `Arc`s.
pub fn layered_surfaces() -> Vec<(Arc<LayeredFrame>, i32, i32)> {
    let order = VIRTUAL_ORDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut out = Vec::new();
    for hwnd in order {
        let Some((frame, parent)) =
            with_virtual(hwnd, |window| (window.layered.clone(), window.parent))
        else {
            continue;
        };
        let Some(frame) = frame else {
            continue;
        };
        if !with_virtual(hwnd, |window| window.visible).unwrap_or(false) {
            continue;
        }
        let (mut dx, mut dy) = (0, 0);
        if parent != 0
            && parent != TITLE_HWND
            && let Some([px, py, _, _]) = with_virtual(parent, |window| window.rect)
        {
            dx = -px;
            dy = -py;
        }
        out.push((frame, dx, dy));
    }
    out
}

struct VirtualWindow {
    class_name: String,
    rect: [i32; 4],
    visible: bool,
    procedure: usize,
    user_data: isize,
    style: u32,
    exstyle: u32,
    instance: usize,
    id: usize,
    parent: usize,
    owner_tid: u32,
    layered: Option<Arc<LayeredFrame>>,
}

static VIRTUAL_WINDOWS: LazyLock<Mutex<HashMap<usize, Box<VirtualWindow>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static VIRTUAL_ORDER: Mutex<Vec<usize>> = Mutex::new(Vec::new());

struct VirtualMessage {
    target_tid: u32,
    hwnd: usize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: [i32; 2],
}

static MESSAGE_QUEUE: Mutex<VecDeque<VirtualMessage>> = Mutex::new(VecDeque::new());
static QUEUED_MESSAGES: AtomicUsize = AtomicUsize::new(0);
static MESSAGE_READY: Condvar = Condvar::new();
static CLIPBOARD_TEXT: Mutex<Vec<u16>> = Mutex::new(Vec::new());
static CLIPBOARD_OPEN: AtomicUsize = AtomicUsize::new(0);
static FOREGROUND_WINDOW: AtomicUsize = AtomicUsize::new(0);
static INJECTED_KEYS: LazyLock<Mutex<HashSet<u8>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static WINDOW_PROPS: LazyLock<Mutex<HashMap<usize, HashMap<String, usize>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    static KEY_PREV_DOWN: std::cell::RefCell<HashSet<u8>> = std::cell::RefCell::new(HashSet::new());
}

const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_QUIT: u32 = 0x0012;
const WM_NCDESTROY: u32 = 0x0082;
const WM_CHAR: u32 = 0x0102;
const WM_DEADCHAR: u32 = 0x0103;
const WM_SYSCHAR: u32 = 0x0106;
const WM_SYSDEADCHAR: u32 = 0x0107;
const WS_VISIBLE: u32 = 0x1000_0000;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_INVALID_WINDOW_HANDLE: u32 = 1400;
const ERROR_CLASS_DOES_NOT_EXIST: u32 = 1412;
const ERROR_NOT_SUPPORTED: u32 = 50;

fn virtual_present(hwnd: usize) -> bool {
    VIRTUAL_WINDOWS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&hwnd)
}

fn with_virtual<R>(hwnd: usize, f: impl FnOnce(&mut VirtualWindow) -> R) -> Option<R> {
    let mut windows = VIRTUAL_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.get_mut(&hwnd).map(|boxed| f(boxed))
}

fn wide_name(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller's contract: NUL-terminated UTF-16.
    let len = unsafe { crate::crt::wcslen(ptr) };
    // SAFETY: as above.
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(String::from_utf16_lossy(slice))
}

fn virtual_class_procedure(class: *const u16) -> Option<(String, usize)> {
    let classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner());
    if (class as usize) <= 0xFFFF {
        return classes
            .iter()
            .find(|c| usize::from(c.atom) == class as usize)
            .map(|c| (c.name.clone(), c.procedure));
    }
    // SAFETY: the caller's contract.
    let name = wide_name(class)?;
    classes
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(&name))
        .map(|c| (c.name.clone(), c.procedure))
}

fn call_virtual_proc(hwnd: usize, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    let procedure = with_virtual(hwnd, |window| window.procedure)?;
    if procedure == 0 {
        return Some(0);
    }
    type WndProc = unsafe extern "win64" fn(usize, u32, usize, isize) -> isize;
    // SAFETY: the class procedure registered for this window.
    let proc: WndProc = unsafe { std::mem::transmute(procedure) };
    Some(unsafe { proc(hwnd, message, wparam, lparam) })
}

/// # Safety
/// `class` is null or a `WNDCLASSW` whose class name is a NUL-terminated
/// UTF-16 string and whose procedure points at readable code.
pub unsafe extern "win64" fn RegisterClassW(class: *const u16) -> u16 {
    if class.is_null() {
        return 0;
    }
    // SAFETY: the caller's contract; x64 WNDCLASSW layout: proc at 8, name at 64.
    let (procedure, name_ptr) = unsafe {
        (
            (class.cast::<u8>().add(8) as *const usize).read_unaligned(),
            (class.cast::<u8>().add(64) as *const *const u16).read_unaligned(),
        )
    };
    if procedure == 0 {
        return 0;
    }
    // SAFETY: as above.
    let Some(name) = wide_name(name_ptr) else {
        return 0;
    };
    register(name, procedure)
}

/// # Safety
/// `class` is a `WNDCLASSEXW` (80 bytes) with a UTF-16 class name.
pub unsafe extern "win64" fn RegisterClassExW(class: *const u16) -> u16 {
    if class.is_null() {
        return 0;
    }
    // SAFETY: the caller's contract; WNDCLASSEXW layout: cbSize 0, proc 8, name 64.
    let (cb_size, procedure, name_ptr) = unsafe {
        (
            (class.cast::<u8>() as *const u32).read_unaligned(),
            (class.cast::<u8>().add(8) as *const usize).read_unaligned(),
            (class.cast::<u8>().add(64) as *const *const u16).read_unaligned(),
        )
    };
    if cb_size != 80 || procedure == 0 {
        return 0;
    }
    // SAFETY: as above.
    let Some(name) = wide_name(name_ptr) else {
        return 0;
    };
    register(name, procedure)
}

/// # Safety
/// `name` is an atom or a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn UnregisterClassExW(name: *const u16, instance: usize) -> i32 {
    unsafe { UnregisterClassW(name, instance) }
}

/// # Safety
/// `name` is null, an atom, or a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn UnregisterClassW(name: *const u16, _instance: usize) -> i32 {
    let mut classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner());
    let removed = if (name as usize) <= 0xFFFF {
        let atom = name as u16;
        let before = classes.len();
        classes.retain(|c| c.atom != atom);
        classes.len() != before
    } else {
        // SAFETY: the caller's contract.
        match wide_name(name) {
            Some(name) => {
                let before = classes.len();
                classes.retain(|c| !c.name.eq_ignore_ascii_case(&name));
                classes.len() != before
            }
            None => false,
        }
    };
    if removed {
        1
    } else {
        crate::thread::set_last_error(ERROR_CLASS_DOES_NOT_EXIST);
        0
    }
}

/// # Safety
/// `class` is an atom or NUL-terminated UTF-16; the class procedure points
/// at readable code (the plugin's own window procedure).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "win64" fn CreateWindowExW(
    exstyle: u32,
    class: *const u16,
    name: *const u16,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: usize,
    menu: usize,
    instance: usize,
    param: *const c_void,
) -> usize {
    // SAFETY: the caller's contract.
    let Some((class_name, procedure)) = virtual_class_procedure(class) else {
        crate::thread::set_last_error(ERROR_CLASS_DOES_NOT_EXIST);
        return 0;
    };
    let defaulted = |value: i32, fallback: i32| {
        if value == i32::MIN { fallback } else { value }
    };
    let state = Box::new(VirtualWindow {
        class_name,
        rect: [
            defaulted(x, 0),
            defaulted(y, 0),
            defaulted(width, 800).max(0),
            defaulted(height, 600).max(0),
        ],
        visible: style & WS_VISIBLE != 0,
        procedure,
        user_data: 0,
        style,
        exstyle,
        instance,
        id: if parent == 0 { menu } else { 0 },
        parent,
        owner_tid: crate::thread::GetCurrentThreadId(),
        layered: None,
    });
    let hwnd = &*state as *const VirtualWindow as usize;
    VIRTUAL_WINDOWS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(hwnd, state);
    VIRTUAL_ORDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(hwnd);
    // CREATESTRUCTW (80 bytes on x64): params, instance, menu, parent,
    // cy/cx/y/x, style, name, class, background.
    let mut create = [0u8; 80];
    create[0..8].copy_from_slice(&(param as u64).to_ne_bytes());
    create[8..16].copy_from_slice(&(instance as u64).to_ne_bytes());
    create[16..24].copy_from_slice(&(menu as u64).to_ne_bytes());
    create[24..32].copy_from_slice(&(parent as u64).to_ne_bytes());
    create[32..36].copy_from_slice(&state_rect(hwnd, 3).to_ne_bytes());
    create[36..40].copy_from_slice(&state_rect(hwnd, 2).to_ne_bytes());
    create[40..44].copy_from_slice(&state_rect(hwnd, 1).to_ne_bytes());
    create[44..48].copy_from_slice(&state_rect(hwnd, 0).to_ne_bytes());
    create[48..52].copy_from_slice(&style.to_ne_bytes());
    create[56..64].copy_from_slice(&(name as u64).to_ne_bytes());
    create[64..72].copy_from_slice(&(class as u64).to_ne_bytes());
    create[72..76].copy_from_slice(&exstyle.to_ne_bytes());
    let create_ptr = create.as_ptr() as isize;
    if call_virtual_proc(hwnd, WM_NCCREATE, 0, create_ptr) == Some(0) {
        destroy_virtual(hwnd);
        return 0;
    }
    if call_virtual_proc(hwnd, WM_CREATE, 0, create_ptr) == Some(-1) {
        destroy_virtual(hwnd);
        return 0;
    }
    let shown = with_virtual(hwnd, |window| window.visible).unwrap_or(false);
    if shown {
        FOREGROUND_WINDOW.store(hwnd, Ordering::Relaxed);
    }
    hwnd
}

fn state_rect(hwnd: usize, index: usize) -> i32 {
    with_virtual(hwnd, |window| window.rect[index]).unwrap_or(0)
}

fn destroy_virtual(hwnd: usize) -> bool {
    // Claim the entry first so a concurrent or reentrant destroy cannot
    // fire WM_DESTROY twice; the state allocation outlives the callbacks.
    let claimed = VIRTUAL_WINDOWS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&hwnd);
    let Some(claimed) = claimed else {
        return hwnd == TITLE_HWND;
    };
    let bump_layered = claimed.visible && claimed.layered.is_some();
    if claimed.procedure != 0 {
        type WndProc = unsafe extern "win64" fn(usize, u32, usize, isize) -> isize;
        // SAFETY: the class procedure registered for this window.
        let proc_: WndProc = unsafe { std::mem::transmute(claimed.procedure) };
        unsafe {
            proc_(hwnd, WM_DESTROY, 0, 0);
            proc_(hwnd, WM_NCDESTROY, 0, 0);
        }
    }
    drop(claimed);
    VIRTUAL_ORDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|candidate| *candidate != hwnd);
    if FOREGROUND_WINDOW.load(Ordering::Relaxed) == hwnd {
        FOREGROUND_WINDOW.store(0, Ordering::Relaxed);
    }
    WINDOW_PROPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&hwnd);
    if bump_layered {
        LAYERED_GENERATION.fetch_add(1, Ordering::Relaxed);
    }
    MESSAGE_READY.notify_all();
    true
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn DestroyWindow(hwnd: usize) -> i32 {
    if destroy_virtual(hwnd) {
        1
    } else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        0
    }
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn DefWindowProcW(
    hwnd: usize,
    message: u32,
    _wparam: usize,
    _lparam: isize,
) -> isize {
    match message {
        WM_NCCREATE => 1,
        WM_CLOSE => {
            destroy_virtual(hwnd);
            0
        }
        _ => 0,
    }
}

/// The latest layered surface presented for a virtual window, for the host
/// compositor. `None` when nothing was presented.
pub fn layered_surface(hwnd: usize) -> Option<Arc<LayeredFrame>> {
    with_virtual(hwnd, |window| window.layered.clone()).flatten()
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn IsIconic(_hwnd: usize) -> i32 {
    0
}

/// # Safety
/// `out` is writable; `a`/`b` are readable RECTs.
pub unsafe extern "win64" fn IntersectRect(out: *mut RECT, a: *const RECT, b: *const RECT) -> i32 {
    if out.is_null() || a.is_null() || b.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: the caller's contract.
    let (a, b) = unsafe { (*a, *b) };
    let rect = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    let nonempty = rect.right > rect.left && rect.bottom > rect.top;
    // SAFETY: as above.
    unsafe {
        *out = if nonempty {
            rect
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            }
        }
    };
    i32::from(nonempty)
}

/// # Safety
/// `rect` is null or writable.
pub unsafe extern "win64" fn GetWindowRect(hwnd: usize, rect: *mut RECT) -> i32 {
    if rect.is_null() {
        return 0;
    }
    if let Some([x, y, w, h]) = with_virtual(hwnd, |window| window.rect) {
        // SAFETY: the caller's contract.
        unsafe {
            *rect = RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            }
        };
        return 1;
    }
    if hwnd == TITLE_HWND && title(hwnd).is_some() {
        // SAFETY: forwarded with the caller's contract.
        return unsafe { GetClientRect(hwnd, rect) };
    }
    crate::thread::set_last_error(ERROR_INVALID_HANDLE);
    0
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn IsWindow(hwnd: usize) -> i32 {
    i32::from(virtual_present(hwnd) || title(hwnd).is_some())
}

const GW_HWNDFIRST: u32 = 0;
const GW_HWNDLAST: u32 = 1;
const GW_HWNDNEXT: u32 = 2;
const GW_HWNDPREV: u32 = 3;
const GW_OWNER: u32 = 4;
const GW_CHILD: u32 = 5;

fn ordered_virtual() -> Vec<usize> {
    VIRTUAL_ORDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetTopWindow(parent: usize) -> usize {
    if parent != 0 {
        return ordered_virtual()
            .into_iter()
            .find(|&hwnd| with_virtual(hwnd, |w| w.parent == parent).unwrap_or(false))
            .unwrap_or(0);
    }
    ordered_virtual()
        .into_iter()
        .find(|&hwnd| with_virtual(hwnd, |w| w.parent == 0).unwrap_or(false))
        .unwrap_or(if title(TITLE_HWND).is_some() {
            TITLE_HWND
        } else {
            0
        })
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetWindow(hwnd: usize, command: u32) -> usize {
    let exists = virtual_present(hwnd) || title(hwnd).is_some();
    if !exists {
        return 0;
    }
    let order = ordered_virtual();
    let at = order.iter().position(|candidate| *candidate == hwnd);
    match command {
        GW_HWNDNEXT => at
            .and_then(|index| order.get(index + 1))
            .copied()
            .unwrap_or(0),
        GW_HWNDPREV => at
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| order.get(index))
            .copied()
            .unwrap_or(0),
        GW_HWNDFIRST => order.first().copied().unwrap_or(0),
        GW_HWNDLAST => order.last().copied().unwrap_or(0),
        GW_OWNER => with_virtual(hwnd, |window| window.parent).unwrap_or(0),
        GW_CHILD => order
            .iter()
            .copied()
            .find(|&child| with_virtual(child, |w| w.parent == hwnd).unwrap_or(false))
            .unwrap_or(0),
        _ => 0,
    }
}

const GWLP_USERDATA: i32 = -21;
const GWLP_HINSTANCE: i32 = -6;
const GWLP_WNDPROC: i32 = -4;
const GWL_STYLE: i32 = -16;
const GWL_EXSTYLE: i32 = -20;
const GWLP_ID: i32 = -12;

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetWindowLongPtrW(hwnd: usize, index: i32) -> isize {
    if let Some(value) = with_virtual(hwnd, |window| match index {
        GWLP_USERDATA => window.user_data,
        GWLP_HINSTANCE => window.instance as isize,
        GWLP_WNDPROC => window.procedure as isize,
        GWLP_ID => window.id as isize,
        GWL_STYLE => window.style as i32 as isize,
        GWL_EXSTYLE => window.exstyle as i32 as isize,
        _ => 0,
    }) {
        return value;
    }
    if hwnd == TITLE_HWND && index == GWLP_WNDPROC {
        return DefWindowProcA as *const () as isize;
    }
    0
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn SetWindowLongPtrW(hwnd: usize, index: i32, value: isize) -> isize {
    let Some(previous) = with_virtual(hwnd, |window| {
        let previous = match index {
            GWLP_USERDATA => window.user_data,
            GWLP_WNDPROC => window.procedure as isize,
            GWL_STYLE => window.style as i32 as isize,
            GWL_EXSTYLE => window.exstyle as i32 as isize,
            GWLP_ID => window.id as isize,
            _ => return 0,
        };
        match index {
            GWLP_USERDATA => window.user_data = value,
            GWLP_WNDPROC => window.procedure = value as usize,
            GWL_STYLE => window.style = value as u32,
            GWL_EXSTYLE => window.exstyle = value as u32,
            GWLP_ID => window.id = value as usize,
            _ => {}
        }
        previous
    }) else {
        return 0;
    };
    previous
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetWindowLongW(hwnd: usize, index: i32) -> i32 {
    (unsafe { GetWindowLongPtrW(hwnd, index) }) as i32
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn SetWindowLongW(hwnd: usize, index: i32, value: i32) -> i32 {
    (unsafe { SetWindowLongPtrW(hwnd, index, value as isize) }) as i32
}

/// # Safety
/// `buffer` holds `max_count` UTF-16 units when non-null.
pub unsafe extern "win64" fn GetClassNameW(hwnd: usize, buffer: *mut u16, max_count: i32) -> i32 {
    let Some(name) = with_virtual(hwnd, |window| window.class_name.clone()) else {
        return 0;
    };
    if buffer.is_null() || max_count <= 0 {
        return 0;
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    let count = ((max_count as usize).saturating_sub(1)).min(units.len());
    // SAFETY: the caller's contract.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), buffer, count);
        *buffer.add(count) = 0;
    }
    count as i32
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetForegroundWindow() -> usize {
    let hwnd = FOREGROUND_WINDOW.load(Ordering::Relaxed);
    if hwnd != 0 && with_virtual(hwnd, |window| window.visible).unwrap_or(false) {
        return hwnd;
    }
    // The title window is the foreground window while shown; overlay and
    // focus gates key off this comparison.
    if title(TITLE_HWND).is_some() && SHOWN.load(Ordering::Relaxed) {
        return TITLE_HWND;
    }
    0
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "win64" fn SetWindowPos(
    hwnd: usize,
    _after: usize,
    x: i32,
    y: i32,
    cx: i32,
    cy: i32,
    flags: u32,
) -> i32 {
    let Some(ok) = with_virtual(hwnd, |window| {
        if flags & 0x2 == 0 {
            window.rect[0] = x;
            window.rect[1] = y;
        }
        if flags & 0x1 == 0 {
            window.rect[2] = cx.max(0);
            window.rect[3] = cy.max(0);
        }
        true
    }) else {
        return 0;
    };
    i32::from(ok)
}

fn write_message(out: *mut c_void, message: &VirtualMessage) {
    // SAFETY: the caller guarantees a 48-byte MSG at `out`.
    unsafe {
        let base = out.cast::<u8>();
        (base as *mut usize).write_unaligned(message.hwnd);
        (base.add(8) as *mut u32).write_unaligned(message.message);
        (base.add(16) as *mut usize).write_unaligned(message.wparam);
        (base.add(24) as *mut isize).write_unaligned(message.lparam);
        (base.add(32) as *mut u32).write_unaligned(message.time);
        (base.add(36) as *mut i32).write_unaligned(message.pt[0]);
        (base.add(40) as *mut i32).write_unaligned(message.pt[1]);
    }
}

fn utf16_wparam_to_ansi(message: u32, wparam: usize) -> usize {
    if !matches!(
        message,
        WM_CHAR | WM_DEADCHAR | WM_SYSCHAR | WM_SYSDEADCHAR
    ) {
        return wparam;
    }
    if wparam <= 0xFF {
        return wparam;
    }
    match wparam as u32 {
        0x20AC => 0x80,
        0x201A => 0x82,
        0x0192 => 0x83,
        0x201E => 0x84,
        0x2026 => 0x85,
        0x2020 => 0x86,
        0x2021 => 0x87,
        0x02C6 => 0x88,
        0x2030 => 0x89,
        0x0160 => 0x8A,
        0x2039 => 0x8B,
        0x0152 => 0x8C,
        0x017D => 0x8E,
        0x2018 => 0x91,
        0x2019 => 0x92,
        0x201C => 0x93,
        0x201D => 0x94,
        0x2022 => 0x95,
        0x2013 => 0x96,
        0x2014 => 0x97,
        0x02DC => 0x98,
        0x2122 => 0x99,
        0x0161 => 0x9A,
        0x203A => 0x9B,
        0x0153 => 0x9C,
        0x017E => 0x9E,
        0x0178 => 0x9F,
        _ => b'?' as usize,
    }
}

fn find_queued_message(
    queue: &VecDeque<VirtualMessage>,
    tid: u32,
    hwnd: usize,
    min_message: u32,
    max_message: u32,
) -> Option<usize> {
    queue.iter().position(|candidate| {
        candidate.target_tid == tid
            && (hwnd == 0 || candidate.hwnd == hwnd || candidate.message == WM_QUIT)
            && (min_message == 0 && max_message == 0
                || (candidate.message >= min_message && candidate.message <= max_message))
    })
}

fn peek_message_inner(
    msg: *mut c_void,
    hwnd: usize,
    min_message: u32,
    max_message: u32,
    remove: u32,
    ansi: bool,
) -> i32 {
    if msg.is_null() || QUEUED_MESSAGES.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let tid = crate::thread::GetCurrentThreadId();
    let mut queue = MESSAGE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(at) = find_queued_message(&queue, tid, hwnd, min_message, max_message) else {
        return 0;
    };
    let mut message = if remove & 1 != 0 {
        let removed = queue.remove(at).expect("found by position");
        QUEUED_MESSAGES.store(queue.len(), Ordering::Release);
        removed
    } else {
        queue[at].clone_message()
    };
    drop(queue);
    if ansi {
        message.wparam = utf16_wparam_to_ansi(message.message, message.wparam);
    }
    write_message(msg, &message);
    1
}

fn get_message_inner(
    msg: *mut c_void,
    hwnd: usize,
    min_message: u32,
    max_message: u32,
    ansi: bool,
) -> i32 {
    if msg.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return -1;
    }
    let tid = crate::thread::GetCurrentThreadId();
    loop {
        if hwnd != 0 && !virtual_present(hwnd) && title(hwnd).is_none() {
            crate::thread::set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            return -1;
        }
        let mut queue = MESSAGE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = find_queued_message(&queue, tid, hwnd, min_message, max_message) {
            let mut message = queue.remove(at).expect("found by position");
            QUEUED_MESSAGES.store(queue.len(), Ordering::Release);
            drop(queue);
            if ansi {
                message.wparam = utf16_wparam_to_ansi(message.message, message.wparam);
            }
            write_message(msg, &message);
            return i32::from(message.message != WM_QUIT);
        }
        let _guard = MESSAGE_READY
            .wait(queue)
            .unwrap_or_else(|e| e.into_inner());
    }
}

fn dispatch_message_inner(msg: *const c_void, ansi: bool) -> isize {
    if msg.is_null() {
        return 0;
    }
    // SAFETY: the caller's contract.
    let (hwnd, message, raw_wparam, lparam) = unsafe {
        let base = msg.cast::<u8>();
        (
            (base as *const usize).read_unaligned(),
            (base.add(8) as *const u32).read_unaligned(),
            (base.add(16) as *const usize).read_unaligned(),
            (base.add(24) as *const isize).read_unaligned(),
        )
    };
    let wparam = if ansi {
        utf16_wparam_to_ansi(message, raw_wparam)
    } else {
        raw_wparam
    };
    call_virtual_proc(hwnd, message, wparam, lparam).unwrap_or_else(|| {
        // SAFETY: no virtual procedure; default handling.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    })
}

fn send_message_inner(
    hwnd: usize,
    message: u32,
    wparam: usize,
    lparam: isize,
    ansi: bool,
) -> isize {
    if hwnd == 0 {
        crate::thread::set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return 0;
    }
    let wparam = if ansi {
        utf16_wparam_to_ansi(message, wparam)
    } else {
        wparam
    };
    if let Some(result) = call_virtual_proc(hwnd, message, wparam, lparam) {
        return result;
    }
    if title(hwnd).is_some() {
        // SAFETY: default handling for the title window.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    crate::thread::set_last_error(ERROR_INVALID_WINDOW_HANDLE);
    0
}

/// # Safety
/// `msg` is null or a writable 48-byte `MSG`.
pub unsafe extern "win64" fn PeekMessageW(
    msg: *mut c_void,
    hwnd: usize,
    min_message: u32,
    max_message: u32,
    remove: u32,
) -> i32 {
    peek_message_inner(msg, hwnd, min_message, max_message, remove, false)
}

/// # Safety
/// `msg` is null or a writable 48-byte `MSG`.
pub unsafe extern "win64" fn GetMessageW(
    msg: *mut c_void,
    hwnd: usize,
    min_message: u32,
    max_message: u32,
) -> i32 {
    get_message_inner(msg, hwnd, min_message, max_message, false)
}

/// # Safety
/// `msg` is null or a writable 48-byte `MSG`.
pub unsafe extern "win64" fn GetMessageA(
    msg: *mut c_void,
    hwnd: usize,
    min_message: u32,
    max_message: u32,
) -> i32 {
    get_message_inner(msg, hwnd, min_message, max_message, true)
}

impl VirtualMessage {
    fn clone_message(&self) -> VirtualMessage {
        VirtualMessage {
            target_tid: self.target_tid,
            hwnd: self.hwnd,
            message: self.message,
            wparam: self.wparam,
            lparam: self.lparam,
            time: self.time,
            pt: self.pt,
        }
    }
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn PostMessageW(
    hwnd: usize,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> i32 {
    let target_tid = if hwnd == 0 {
        crate::thread::GetCurrentThreadId()
    } else if let Some(tid) = with_virtual(hwnd, |window| window.owner_tid) {
        tid
    } else if title(hwnd).is_some() {
        crate::thread::GetCurrentThreadId()
    } else {
        crate::thread::set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return 0;
    };
    let mut queue = MESSAGE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if queue.len() >= 4096 {
        crate::thread::set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return 0;
    }
    queue.push_back(VirtualMessage {
        target_tid,
        hwnd,
        message,
        wparam,
        lparam,
        time: 0,
        pt: [0, 0],
    });
    QUEUED_MESSAGES.store(queue.len(), Ordering::Release);
    drop(queue);
    MESSAGE_READY.notify_all();
    1
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn PostMessageA(
    hwnd: usize,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> i32 {
    // SAFETY: forwarded with identical contract.
    unsafe { PostMessageW(hwnd, message, wparam, lparam) }
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn SendMessageW(
    hwnd: usize,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    send_message_inner(hwnd, message, wparam, lparam, false)
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn SendMessageA(
    hwnd: usize,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    send_message_inner(hwnd, message, wparam, lparam, true)
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn PostQuitMessage(exit_code: i32) {
    let mut queue = MESSAGE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    queue.push_back(VirtualMessage {
        target_tid: crate::thread::GetCurrentThreadId(),
        hwnd: 0,
        message: WM_QUIT,
        wparam: exit_code as usize,
        lparam: 0,
        time: 0,
        pt: [0, 0],
    });
    QUEUED_MESSAGES.store(queue.len(), Ordering::Release);
    drop(queue);
    MESSAGE_READY.notify_all();
}

/// # Safety
/// `msg` is a readable 48-byte `MSG`.
pub unsafe extern "win64" fn DispatchMessageW(msg: *const c_void) -> isize {
    dispatch_message_inner(msg, false)
}

/// # Safety
/// `msg` is readable; always 0 (no character translation is synthesized).
pub unsafe extern "win64" fn TranslateMessageW(_msg: *const c_void) -> i32 {
    0
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetAsyncKeyState(vkey: i32) -> i16 {
    if !(0..=0xFF).contains(&vkey) {
        return 0;
    }
    let vk = vkey as u8;
    let down = key_down(vk);
    let was_down = KEY_PREV_DOWN.with(|previous| {
        let mut previous = previous.borrow_mut();
        let was = previous.contains(&vk);
        if down {
            previous.insert(vk);
        } else {
            previous.remove(&vk);
        }
        was
    });
    i16::from(down) << 15 | i16::from(down && !was_down)
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetKeyState(vkey: i32) -> i16 {
    if !(0..=0xFF).contains(&vkey) {
        return 0;
    }
    if key_down(vkey as u8) { i16::MIN } else { 0 }
}

fn property_name(name: *const u16) -> Option<String> {
    if name.is_null() {
        return None;
    }
    if (name as usize) <= 0xFFFF {
        return Some(format!("#{}", name as usize));
    }
    // SAFETY: caller passes a NUL-terminated UTF-16 string.
    wide_name(name).map(|name| name.to_lowercase())
}

/// # Safety
/// `name` is null, an atom, or a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn GetPropW(hwnd: usize, name: *const u16) -> usize {
    let Some(name) = property_name(name) else {
        return 0;
    };
    WINDOW_PROPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&hwnd)
        .and_then(|props| props.get(&name))
        .copied()
        .unwrap_or(0)
}

/// # Safety
/// `name` is null, an atom, or a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn SetPropW(hwnd: usize, name: *const u16, data: usize) -> i32 {
    let Some(name) = property_name(name) else {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    if !virtual_present(hwnd) && title(hwnd).is_none() {
        crate::thread::set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return 0;
    }
    let mut props = WINDOW_PROPS.lock().unwrap_or_else(|e| e.into_inner());
    if data == 0 {
        if let Some(window) = props.get_mut(&hwnd) {
            window.remove(&name);
        }
    } else {
        props.entry(hwnd).or_default().insert(name, data);
    }
    1
}

/// # Safety
/// `procedure` is null or a readable `win64` window procedure.
pub unsafe extern "win64" fn CallWindowProcW(
    procedure: usize,
    hwnd: usize,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    if procedure == 0 {
        return 0;
    }
    type WndProc = unsafe extern "win64" fn(usize, u32, usize, isize) -> isize;
    // SAFETY: the caller passes the previous window procedure it stored.
    let proc: WndProc = unsafe { std::mem::transmute(procedure) };
    unsafe { proc(hwnd, message, wparam, lparam) }
}

/// # Safety
/// `rect` is null or writable for a `RECT`.
pub unsafe extern "win64" fn GetClipCursor(rect: *mut RECT) -> i32 {
    let Some(rect) = (unsafe { rect.as_mut() }) else {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    let Some((width, height)) = screen_size() else {
        crate::thread::set_last_error(ERROR_NOT_SUPPORTED);
        return 0;
    };
    *rect = RECT {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    };
    1
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn MapVirtualKeyW(code: u32, map_type: u32) -> u32 {
    match map_type {
        0 => {
            if code > 0xFF {
                0
            } else {
                crate::keys::scan_code(code as u8)
            }
        }
        1 | 3 => (1u32..=0xFF)
            .find(|&vk| crate::keys::scan_code(vk as u8) == code)
            .unwrap_or(0),
        2 => {
            if code > 0xFF {
                0
            } else {
                char_for(code as u8, false).map_or(0, |c| c as u32)
            }
        }
        _ => 0,
    }
}

fn char_for(vk: u8, shift: bool) -> Option<char> {
    match vk {
        0x41..=0x5A => {
            let letter = vk as char;
            Some(if shift {
                letter
            } else {
                letter.to_ascii_lowercase()
            })
        }
        0x30..=0x39 => Some(if shift {
            match vk {
                0x30 => ')',
                0x31 => '!',
                0x32 => '@',
                0x33 => '#',
                0x34 => '$',
                0x35 => '%',
                0x36 => '^',
                0x37 => '&',
                0x38 => '*',
                _ => '(',
            }
        } else {
            vk as char
        }),
        0x60..=0x69 => Some((vk - 0x60 + b'0') as char),
        0x20 => Some(' '),
        0xBA => Some(if shift { ':' } else { ';' }),
        0xBB => Some(if shift { '+' } else { '=' }),
        0xBC => Some(if shift { '<' } else { ',' }),
        0xBD => Some(if shift { '_' } else { '-' }),
        0xBE => Some(if shift { '>' } else { '.' }),
        0xBF => Some(if shift { '?' } else { '/' }),
        0xC0 => Some(if shift { '~' } else { '`' }),
        0xDB => Some(if shift { '{' } else { '[' }),
        0xDC => Some(if shift { '|' } else { '\\' }),
        0xDD => Some(if shift { '}' } else { ']' }),
        0xDE => Some(if shift { '"' } else { '\'' }),
        0x6A => Some('*'),
        0x6B => Some('+'),
        0x6D => Some('-'),
        0x6E => Some('.'),
        0x6F => Some('/'),
        _ => None,
    }
}

/// # Safety
/// `state` is null or a 256-byte keyboard-state array; `buffer` follows the
/// `ToUnicode` contract when non-null.
pub unsafe extern "win64" fn ToUnicode(
    vk: u32,
    _scan: u32,
    state: *const u8,
    buffer: *mut u16,
    buf_size: i32,
    _flags: u32,
) -> i32 {
    if vk > 0xFF {
        return 0;
    }
    let shift = if state.is_null() {
        keys_down()
            .iter()
            .any(|&key| matches!(key, 0x10 | 0xA0 | 0xA1))
    } else {
        // SAFETY: the caller's contract (256-byte state array).
        unsafe {
            *state.add(0x10) & 0x80 != 0
                || *state.add(0xA0) & 0x80 != 0
                || *state.add(0xA1) & 0x80 != 0
        }
    };
    let Some(character) = char_for(vk as u8, shift) else {
        return 0;
    };
    if buffer.is_null() || buf_size < 1 {
        return -1;
    }
    // SAFETY: the caller's contract.
    unsafe { *buffer = character as u16 };
    1
}

const CF_UNICODETEXT: u32 = 13;

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn OpenClipboard(window: usize) -> i32 {
    let token = window | 1;
    if CLIPBOARD_OPEN
        .compare_exchange(0, token, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        crate::thread::set_last_error(5); // ERROR_ACCESS_DENIED
        return 0;
    }
    1
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn CloseClipboard() -> i32 {
    i32::from(CLIPBOARD_OPEN.swap(0, Ordering::AcqRel) != 0)
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn EmptyClipboard() -> i32 {
    CLIPBOARD_TEXT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    1
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn IsClipboardFormatAvailable(format: u32) -> i32 {
    i32::from(
        format == CF_UNICODETEXT
            && !CLIPBOARD_TEXT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty(),
    )
}

/// # Safety
/// The returned handle's wide buffer lives until the next clipboard write.
pub unsafe extern "win64" fn GetClipboardData(format: u32) -> *mut c_void {
    if format != CF_UNICODETEXT {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return std::ptr::null_mut();
    }
    let text = CLIPBOARD_TEXT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if text.is_empty() {
        return std::ptr::null_mut();
    }
    // A leaked copy: the caller may hold this across clipboard writes from
    // other threads, which must not invalidate it.
    Box::leak(text.into_boxed_slice()).as_mut_ptr() as *mut c_void
}

/// # Safety
/// `handle` is a NUL-terminated wide string for `CF_UNICODETEXT`.
pub unsafe extern "win64" fn SetClipboardData(format: u32, handle: *mut c_void) -> *mut c_void {
    if format != CF_UNICODETEXT || handle.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's contract.
    let len = unsafe { crate::crt::wcslen(handle.cast::<u16>()) };
    // SAFETY: as above.
    let slice = unsafe { std::slice::from_raw_parts(handle.cast::<u16>(), len + 1) };
    *CLIPBOARD_TEXT.lock().unwrap_or_else(|e| e.into_inner()) = slice.to_vec();
    handle
}

/// # Safety
/// `hwnd` is null (screen DC) or a known window.
pub unsafe extern "win64" fn GetDC(hwnd: usize) -> *mut c_void {
    if hwnd != 0 && !virtual_present(hwnd) && title(hwnd).is_none() {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return std::ptr::null_mut();
    }
    crate::stubs::create_dc_for_window(hwnd) as *mut c_void
}

/// # Safety
/// `dc` came from `GetDC`/`CreateCompatibleDC`.
pub unsafe extern "win64" fn ReleaseDC(_hwnd: usize, dc: *mut c_void) -> i32 {
    i32::from(crate::stubs::delete_dc(dc as usize))
}

/// # Safety
/// `dc` is a DC from this slice; the layered surface is copied when present.
pub unsafe extern "win64" fn PrintWindow(hwnd: usize, dc: *mut c_void, _flags: u32) -> i32 {
    if !virtual_present(hwnd) && title(hwnd).is_none() {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    if let Some(frame) = layered_surface(hwnd) {
        return i32::from(crate::stubs::blit_to_dc(
            dc as usize,
            &frame.bgra,
            frame.width,
            frame.height,
        ));
    }
    1
}

/// # Safety
/// `inputs` holds `count` INPUT records of `size` bytes each.
pub unsafe extern "win64" fn SendInput(count: u32, inputs: *const u8, size: i32) -> u32 {
    if inputs.is_null() || size < 24 {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let stride = size as usize;
    let mut injected = INJECTED_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let mut processed = 0u32;
    for index in 0..count as usize {
        // SAFETY: the caller's contract (count records of `size` bytes).
        let base = unsafe { inputs.add(index * stride) };
        // SAFETY: as above; INPUT.keyboard reads at fixed offsets.
        let (kind, vk, flags) = unsafe {
            (
                (base as *const u32).read_unaligned(),
                (base.add(8) as *const u16).read_unaligned(),
                (base.add(12) as *const u32).read_unaligned(),
            )
        };
        // Only keyboard input is synthesized; mouse/unicode records are
        // counted as not inserted (the real API reports inserted count).
        if kind == 1 && vk <= 0xFF {
            if flags & 0x0002 != 0 {
                injected.remove(&(vk as u8));
            } else {
                injected.insert(vk as u8);
            }
            processed += 1;
        }
    }
    processed
}

/// # Safety
/// `affinity` is null or writable.
pub unsafe extern "win64" fn GetWindowDisplayAffinity(hwnd: usize, affinity: *mut u32) -> i32 {
    if affinity.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if !virtual_present(hwnd) && title(hwnd).is_none() {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    // SAFETY: the caller's contract.
    unsafe { *affinity = 0 };
    1
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn SetWindowDisplayAffinity(hwnd: usize, _affinity: u32) -> i32 {
    if virtual_present(hwnd) || title(hwnd).is_some() {
        1
    } else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        0
    }
}

/// # Safety
/// `src_dc` is a DC with a selected DIB; point/size pointers follow the
/// `UpdateLayeredWindow` contract when non-null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "win64" fn UpdateLayeredWindow(
    hwnd: usize,
    dst_dc: *mut c_void,
    dst_point: *const [i32; 2],
    size: *const [i32; 2],
    src_dc: *mut c_void,
    src_point: *const [i32; 2],
    color_key: u32,
    blend: *const u8,
    flags: u32,
) -> i32 {
    let info = UpdateLayeredWindowInfo {
        cb_size: std::mem::size_of::<UpdateLayeredWindowInfo>() as u32,
        hdc_dst: dst_dc,
        dst_point,
        size,
        hdc_src: src_dc,
        src_point,
        color_key,
        blend,
        flags,
        prc_dirty: std::ptr::null(),
    };
    unsafe { UpdateLayeredWindowIndirect(hwnd, &info) }
}

/// `UPDATELAYEREDWINDOWINFO` as a Win64 caller passes it.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct UpdateLayeredWindowInfo {
    pub cb_size: u32,
    pub hdc_dst: *mut c_void,
    pub dst_point: *const [i32; 2],
    pub size: *const [i32; 2],
    pub hdc_src: *mut c_void,
    pub src_point: *const [i32; 2],
    pub color_key: u32,
    pub blend: *const u8,
    pub flags: u32,
    pub prc_dirty: *const [i32; 4],
}

/// # Safety
/// `info` is null or points to a readable `UPDATELAYEREDWINDOWINFO` whose
/// pointed-to fields follow the `UpdateLayeredWindow` contract.
pub unsafe extern "win64" fn UpdateLayeredWindowIndirect(
    hwnd: usize,
    info: *const UpdateLayeredWindowInfo,
) -> i32 {
    const ULW_COLORKEY: u32 = 1;
    const ULW_ALPHA: u32 = 2;
    const ULW_OPAQUE: u32 = 4;
    const ULW_EX_NORESIZE: u32 = 8;
    let invalid = || {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        0
    };
    if info.is_null()
        || unsafe { (*info).cb_size } as usize != std::mem::size_of::<UpdateLayeredWindowInfo>()
    {
        return invalid();
    }
    let info = unsafe { &*info };
    if !virtual_present(hwnd) {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    let Some((mut pixels, w, h)) = crate::stubs::dc_pixels(info.hdc_src as usize) else {
        return invalid();
    };
    let [sx, sy] = unsafe { info.src_point.as_ref() }
        .copied()
        .unwrap_or_default();
    if !(0..w).contains(&sx) || !(0..h).contains(&sy) {
        return invalid();
    }
    let [width, height] = unsafe { info.size.as_ref() }
        .copied()
        .unwrap_or([w - sx, h - sy]);
    if !(1..=w - sx).contains(&width) || !(1..=h - sy).contains(&height) {
        return invalid();
    }
    let [left, top, right, bottom] = unsafe { info.prc_dirty.as_ref() }
        .copied()
        .unwrap_or([0, 0, width, height]);
    let (left, top, right, bottom) = (
        left.max(0),
        top.max(0),
        right.min(width),
        bottom.min(height),
    );
    if left >= right || top >= bottom {
        return invalid();
    }
    let dst = unsafe { info.dst_point.as_ref() }.copied();
    let flags = info.flags;
    let (alpha, per_pixel) = if flags & ULW_ALPHA != 0 {
        let Some(&[0, 0, alpha, format @ (0 | 1)]) =
            (unsafe { info.blend.cast::<[u8; 4]>().as_ref() })
        else {
            return invalid();
        };
        (alpha, format == 1)
    } else {
        (255, flags & (ULW_COLORKEY | ULW_OPAQUE) == 0)
    };
    let [r, g, b, _] = info.color_key.to_le_bytes();
    let stride = width as usize * 4;
    let span = (right - left) as usize * 4;
    let first = left as usize * 4;
    let rows = top as usize..bottom as usize;
    for y in rows.clone() {
        let src = ((sy as usize + y) * w as usize + sx as usize) * 4 + first;
        let dst = y * stride + first;
        if src != dst {
            pixels.copy_within(src..src + span, dst);
        }
        if alpha == 255 && per_pixel && flags & ULW_COLORKEY == 0 {
            continue;
        }
        for p in pixels[dst..dst + span].as_chunks_mut::<4>().0 {
            if flags & ULW_COLORKEY != 0 && p[..3] == [b, g, r] {
                p.fill(0);
                continue;
            }
            if !per_pixel {
                p[3] = 255;
            }
            if alpha != 255 {
                for channel in p {
                    *channel = ((*channel as u16 * alpha as u16 + 127) / 255) as u8;
                }
            }
        }
    }
    let len = stride * height as usize;
    pixels.truncate(len);
    let stored = with_virtual(hwnd, |window| {
        let [x, y, old_w, old_h] = window.rect;
        if flags & ULW_EX_NORESIZE != 0 && [old_w, old_h] != [width, height] {
            return invalid();
        }
        let [x, y] = dst.unwrap_or([x, y]);
        if [left, top, right, bottom] != [0, 0, width, height] {
            let mut previous = window
                .layered
                .take()
                .filter(|last| last.width == width && last.height == height)
                .map(|last| Arc::unwrap_or_clone(last).bgra)
                .unwrap_or_else(|| vec![0; len]);
            for y in rows {
                let start = y * stride + first;
                previous[start..start + span].copy_from_slice(&pixels[start..start + span]);
            }
            pixels = previous;
        }
        window.rect = [x, y, width, height];
        window.layered = Some(Arc::new(LayeredFrame {
            x,
            y,
            width,
            height,
            bgra: pixels,
            generation: LAYERED_GENERATION.fetch_add(1, Ordering::Relaxed),
        }));
        LAYERED_EVER_PUBLISHED.store(true, Ordering::Relaxed);
        1
    });
    stored.unwrap_or(0)
}

/// There is no sound scheme here, so every kind of beep is the silent one.
pub extern "win64" fn MessageBeep(_uType: u32) -> i32 {
    1
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "EnumWindows" => EnumWindows as *const () as usize,
        "GetWindowThreadProcessId" => GetWindowThreadProcessId as *const () as usize,
        "IsWindowVisible" => IsWindowVisible as *const () as usize,
        "GetClientRect" => GetClientRect as *const () as usize,
        "ClientToScreen" => ClientToScreen as *const () as usize,
        "MonitorFromWindow" => MonitorFromWindow as *const () as usize,
        "GetMonitorInfoW" => GetMonitorInfoW as *const () as usize,
        "OffsetRect" => OffsetRect as *const () as usize,
        "EqualRect" => EqualRect as *const () as usize,
        "RegisterClassExA" => RegisterClassExA as *const () as usize,
        "CreateWindowExA" => CreateWindowExA as *const () as usize,
        "ShowWindow" => crate::stubs::aligned_export(
            &raw mut crate::stubs::pengvin_win_showwindow_impl_slot,
            ShowWindow as *const () as usize,
            crate::stubs::pengvin_win_showwindow_align as *const () as usize,
        ),
        "PeekMessageA" => PeekMessageA as *const () as usize,
        "GetMessageA" => GetMessageA as *const () as usize,
        "PostMessageA" => PostMessageA as *const () as usize,
        "SendMessageA" => SendMessageA as *const () as usize,
        "TranslateMessage" => TranslateMessage as *const () as usize,
        "DispatchMessageA" => DispatchMessageA as *const () as usize,
        "DefWindowProcA" => DefWindowProcA as *const () as usize,
        "RegisterClassW" => crate::stubs::aligned_export(
            &raw mut crate::stubs::pengvin_win_registerclassw_impl_slot,
            RegisterClassW as *const () as usize,
            crate::stubs::pengvin_win_registerclassw_align as *const () as usize,
        ),
        "RegisterClassExW" => RegisterClassExW as *const () as usize,
        "UnregisterClassExW" => UnregisterClassExW as *const () as usize,
        "UnregisterClassW" => UnregisterClassW as *const () as usize,
        "CreateWindowExW" => crate::stubs::aligned_export(
            &raw mut crate::stubs::pengvin_win_createwindowexw_impl_slot,
            CreateWindowExW as *const () as usize,
            crate::stubs::pengvin_win_createwindowexw_align as *const () as usize,
        ),
        "DestroyWindow" => crate::stubs::aligned_export(
            &raw mut crate::stubs::pengvin_win_destroywindow_impl_slot,
            DestroyWindow as *const () as usize,
            crate::stubs::pengvin_win_destroywindow_align as *const () as usize,
        ),
        "DefWindowProcW" => DefWindowProcW as *const () as usize,
        "GetWindowRect" => GetWindowRect as *const () as usize,
        "IsIconic" => IsIconic as *const () as usize,
        "IntersectRect" => IntersectRect as *const () as usize,
        "IsWindow" => IsWindow as *const () as usize,
        "GetWindow" => GetWindow as *const () as usize,
        "GetTopWindow" => GetTopWindow as *const () as usize,
        "GetWindowLongPtrW" => GetWindowLongPtrW as *const () as usize,
        "SetWindowLongPtrW" => SetWindowLongPtrW as *const () as usize,
        "GetWindowLongW" => GetWindowLongW as *const () as usize,
        "SetWindowLongW" => SetWindowLongW as *const () as usize,
        "GetClassNameW" => GetClassNameW as *const () as usize,
        "GetForegroundWindow" => GetForegroundWindow as *const () as usize,
        "SetWindowPos" => SetWindowPos as *const () as usize,
        "PeekMessageW" => PeekMessageW as *const () as usize,
        "GetMessageW" => GetMessageW as *const () as usize,
        "PostMessageW" => PostMessageW as *const () as usize,
        "SendMessageW" => SendMessageW as *const () as usize,
        "PostQuitMessage" => PostQuitMessage as *const () as usize,
        "DispatchMessageW" => DispatchMessageW as *const () as usize,
        "TranslateMessageW" => TranslateMessageW as *const () as usize,
        "GetAsyncKeyState" => crate::stubs::aligned_export(
            &raw mut crate::stubs::pengvin_win_getasynckeystate_impl_slot,
            GetAsyncKeyState as *const () as usize,
            crate::stubs::pengvin_win_getasynckeystate_align as *const () as usize,
        ),
        "GetKeyState" => GetKeyState as *const () as usize,
        "CallWindowProcW" => CallWindowProcW as *const () as usize,
        "GetPropW" => GetPropW as *const () as usize,
        "SetPropW" => SetPropW as *const () as usize,
        "GetClipCursor" => GetClipCursor as *const () as usize,
        "MapVirtualKeyW" => MapVirtualKeyW as *const () as usize,
        "ToUnicode" => ToUnicode as *const () as usize,
        "OpenClipboard" => OpenClipboard as *const () as usize,
        "CloseClipboard" => CloseClipboard as *const () as usize,
        "EmptyClipboard" => EmptyClipboard as *const () as usize,
        "IsClipboardFormatAvailable" => IsClipboardFormatAvailable as *const () as usize,
        "MessageBeep" => MessageBeep as *const () as usize,
        "GetClipboardData" => GetClipboardData as *const () as usize,
        "SetClipboardData" => SetClipboardData as *const () as usize,
        "GetDC" => GetDC as *const () as usize,
        "ReleaseDC" => ReleaseDC as *const () as usize,
        "PrintWindow" => PrintWindow as *const () as usize,
        "SendInput" => SendInput as *const () as usize,
        "GetWindowDisplayAffinity" => GetWindowDisplayAffinity as *const () as usize,
        "SetWindowDisplayAffinity" => SetWindowDisplayAffinity as *const () as usize,
        "UpdateLayeredWindow" => crate::stubs::aligned_export(
            &raw mut crate::stubs::pengvin_win_updatelayeredwindow_impl_slot,
            UpdateLayeredWindow as *const () as usize,
            crate::stubs::pengvin_win_updatelayeredwindow_align as *const () as usize,
        ),
        "UpdateLayeredWindowIndirect" => crate::stubs::aligned_export(
            &raw mut crate::stubs::pengvin_win_updatelayeredwindowindirect_impl_slot,
            UpdateLayeredWindowIndirect as *const () as usize,
            crate::stubs::pengvin_win_updatelayeredwindowindirect_align as *const () as usize,
        ),
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_takes_wayland_except_under_gamescope_with_its_xwayland() {
        let gamescope = [("WAYLAND_DISPLAY", "gamescope-0"), ("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0"), ("DISPLAY", ":1")];
        let cases: &[(WindowSystem, &[(&str, &str)], Server)] = &[
            (WindowSystem::Auto, &[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")], Server::Wayland),
            (WindowSystem::Auto, &[("WAYLAND_SOCKET", "5")], Server::Wayland),
            // A socket a parent handed over is Wayland, gamescope's variables or not.
            (WindowSystem::Auto, &[("WAYLAND_SOCKET", "5"), ("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0"), ("DISPLAY", ":1")], Server::Wayland),
            (WindowSystem::Auto, &[("WAYLAND_DISPLAY", ""), ("DISPLAY", ":0")], Server::X11),
            (WindowSystem::Auto, &[("DISPLAY", ":0")], Server::X11),
            // gamescope --expose-wayland: its Wayland socket, its Xwayland, and the WSI layer's variable.
            (WindowSystem::Auto, &gamescope, Server::X11),
            // No X server to go to: Wayland is the only window there is.
            (WindowSystem::Auto, &gamescope[..2], Server::Wayland),
            (WindowSystem::Auto, &[gamescope[0], ("GAMESCOPE_WAYLAND_DISPLAY", ""), gamescope[2]], Server::Wayland),
            (WindowSystem::Wayland, &gamescope, Server::Wayland),
            (WindowSystem::X11, &[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")], Server::X11),
        ];
        for &(system, vars, want) in cases {
            let got = server(system, |name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| OsString::from(v)));
            assert_eq!(got, want, "{system:?} with {vars:?}");
        }
    }

    fn opened(fullscreen: bool) -> Mutex<FullscreenMode> {
        let mode = Mutex::new(FullscreenMode { now: None });
        change_mode(&mode, ModeChange::Set(fullscreen), |_| {});
        mode
    }

    #[test]
    fn alt_enter_after_a_menu_change_toggles_from_the_mode_the_menu_set() {
        // Arrange: opened fullscreen, then the menu picked windowed.
        let mode = opened(true);
        change_mode(&mode, ModeChange::Set(false), |_| {});

        // Act
        let mut sent = None;
        change_mode(&mode, ModeChange::Toggle, |fullscreen| {
            sent = Some(fullscreen)
        });

        // Assert: Alt+Enter goes back to fullscreen.
        assert_eq!(sent, Some(true));
    }

    #[test]
    fn a_mode_change_records_and_sends_before_alt_enter_can_read_it() {
        // Arrange: opened fullscreen; the menu's windowed request is being sent.
        let mode = opened(true);
        let mut sent = Vec::new();
        let mut toggle_could_run = None;

        // Act: while the menu's request is on its way, see whether Alt+Enter could take the mode.
        change_mode(&mode, ModeChange::Set(false), |fullscreen| {
            toggle_could_run = Some(mode.try_lock().is_ok());
            sent.push(fullscreen);
        });
        change_mode(&mode, ModeChange::Toggle, |fullscreen| {
            sent.push(fullscreen)
        });

        // Assert: Alt+Enter waits for the send, so the recorded mode is the last one sent.
        assert_eq!(toggle_could_run, Some(false), "the record and its send are one step");
        assert_eq!(sent, [false, true]);
        assert_eq!(mode.lock().unwrap().now, sent.last().copied());
    }

    #[test]
    fn get_monitor_info_refuses_exinfo_on_the_real_monitor_path() {
        // SAFETY: each buffer is at least 104 bytes, enough for MONITORINFOEXW.
        unsafe {
            let mut ex = [0u8; 104];
            ex[0..4].copy_from_slice(&104u32.to_ne_bytes());
            let info = ex.as_mut_ptr().cast::<MONITORINFO>();
            assert_eq!(GetMonitorInfoW(MONITOR_TAG, info), 1);
            let name: Vec<u16> = (0..8)
                .map(|i| u16::from_ne_bytes(ex[40 + i * 2..42 + i * 2].try_into().unwrap()))
                .collect();
            assert_eq!(String::from_utf16_lossy(&name), "DISPLAY1");

            // A real-monitor request for MONITORINFOEXW is refused before the
            // X11 lookup and leaves the caller's buffer untouched.
            let mut real_ex = [0u8; 104];
            real_ex[0..4].copy_from_slice(&104u32.to_ne_bytes());
            let real_info = real_ex.as_mut_ptr().cast::<MONITORINFO>();
            assert_eq!(GetMonitorInfoW(MONITOR_TAG | 1, real_info), 0);
            assert!(real_ex[4..].iter().all(|&b| b == 0));

            // The 40-byte MONITORINFO call still works and leaves the EX
            // device-name area untouched.
            let mut plain = [0u8; 104];
            plain[0..4].copy_from_slice(&40u32.to_ne_bytes());
            let info = plain.as_mut_ptr().cast::<MONITORINFO>();
            assert_eq!(GetMonitorInfoW(MONITOR_TAG, info), 1);
            assert!(plain[40..].iter().all(|&b| b == 0));
        }
    }

    static TEST_GLOBAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static TEST_MSGS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

    unsafe extern "win64" fn test_wndproc(_hwnd: usize, msg: u32, _w: usize, _l: isize) -> isize {
        TEST_MSGS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(msg);
        if msg == WM_NCCREATE { 1 } else { 0 }
    }

    #[test]
    fn virtual_window_lifecycle_messages_and_clipboard() {
        let _guard = TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        TEST_MSGS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let class_name: Vec<u16> = "AsiTestClass".encode_utf16().chain([0]).collect();
        // x64 WNDCLASSW (72 bytes): style@0, lpfnWndProc@8, cbClsExtra@16,
        // cbWndExtra@20, hInstance@24, hIcon@32, hCursor@40, hbrBackground@48,
        // lpszMenuName@56, lpszClassName@64.
        let mut class_buf = [0u8; 72];
        class_buf[8..16].copy_from_slice(&(test_wndproc as *const () as usize).to_ne_bytes());
        class_buf[64..72].copy_from_slice(&(class_name.as_ptr() as u64).to_ne_bytes());
        let atom = unsafe { RegisterClassW(class_buf.as_ptr().cast::<u16>()) };
        assert_ne!(atom, 0);

        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_VISIBLE,
                10,
                20,
                300,
                200,
                0,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(hwnd, 0);
        let msgs = TEST_MSGS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let create_order: Vec<u32> = msgs
            .iter()
            .copied()
            .filter(|m| *m == WM_NCCREATE || *m == WM_CREATE)
            .collect();
        assert_eq!(
            create_order,
            [WM_NCCREATE, WM_CREATE],
            "create messages in order: {msgs:?}"
        );

        let mut rect = RECT::default();
        assert_eq!(unsafe { GetWindowRect(hwnd, &mut rect) }, 1);
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (10, 20, 310, 220)
        );

        let previous = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 4242) };
        assert_eq!(previous, 0);
        assert_eq!(unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }, 4242);

        let mut name_buf = vec![0u16; 32];
        let copied = unsafe { GetClassNameW(hwnd, name_buf.as_mut_ptr(), 32) };
        assert_eq!(
            String::from_utf16_lossy(&name_buf[..copied as usize]),
            "AsiTestClass"
        );

        assert_eq!(unsafe { PostMessageW(hwnd, 0x8001, 7, 8) }, 1);
        let mut msg_buf = [0u8; 48];
        assert_eq!(
            unsafe { PeekMessageW(msg_buf.as_mut_ptr().cast(), hwnd, 0, 0, 1) },
            1
        );
        let seen = unsafe { (msg_buf.as_ptr().add(8) as *const u32).read_unaligned() };
        assert_eq!(seen, 0x8001);
        assert_eq!(
            unsafe { (msg_buf.as_ptr().add(16) as *const usize).read_unaligned() },
            7
        );
        assert_eq!(
            unsafe { (msg_buf.as_ptr().add(24) as *const isize).read_unaligned() },
            8
        );
        assert_eq!(unsafe { DispatchMessageW(msg_buf.as_ptr().cast()) }, 0);
        let msgs = TEST_MSGS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(msgs.contains(&0x8001), "dispatched: {msgs:?}");

        assert_eq!(unsafe { OpenClipboard(0) }, 1);
        let text: Vec<u16> = "hi".encode_utf16().chain([0]).collect();
        let stored = unsafe { SetClipboardData(CF_UNICODETEXT, text.as_ptr() as *mut c_void) };
        assert!(!stored.is_null());
        let fetched = unsafe { GetClipboardData(CF_UNICODETEXT) };
        assert!(!fetched.is_null());
        assert_eq!(unsafe { crate::crt::wcslen(fetched.cast::<u16>()) }, 2);
        let units = unsafe { std::slice::from_raw_parts(fetched.cast::<u16>(), 2) };
        assert_eq!(units, ['h' as u16, 'i' as u16]);
        assert_eq!(unsafe { CloseClipboard() }, 1);

        // A no-activate show must not steal the foreground (layered overlays
        // are shown this way and test GetForegroundWindow against their owner).
        let other = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_VISIBLE,
                0,
                0,
                10,
                10,
                0,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(other, 0);
        assert_eq!(unsafe { GetForegroundWindow() }, other);
        assert_eq!(ShowWindow(hwnd, 4), 1); // SW_SHOWNOACTIVATE
        assert_eq!(unsafe { GetForegroundWindow() }, other);
        let generation = layered_generation();
        assert_eq!(ShowWindow(other, 0), 1);
        assert_eq!(
            layered_generation(),
            generation,
            "hiding a window without a layered frame does not bump the generation"
        );
        assert_eq!(unsafe { DestroyWindow(other) }, 1);

        // Publishing a layered surface flips the present path's skip flag
        // and makes the frame visible to the compositor scan.
        let src_dc = unsafe { crate::stubs::CreateCompatibleDC(std::ptr::null_mut()) };
        assert!(!src_dc.is_null());
        let mut info = [0u8; 40];
        info[0..4].copy_from_slice(&40u32.to_ne_bytes());
        info[4..8].copy_from_slice(&2i32.to_ne_bytes());
        info[8..12].copy_from_slice(&2i32.to_ne_bytes());
        info[12..14].copy_from_slice(&1u16.to_ne_bytes());
        info[14..16].copy_from_slice(&32u16.to_ne_bytes());
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = unsafe {
            crate::stubs::CreateDIBSection(src_dc, info.as_ptr(), 0, &mut bits, std::ptr::null_mut(), 0)
        };
        assert!(!bmp.is_null() && !bits.is_null());
        unsafe { crate::stubs::SelectObject(src_dc, bmp) };
        assert_eq!(
            unsafe {
                UpdateLayeredWindow(
                    hwnd,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    src_dc,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    0,
                )
            },
            1
        );
        assert!(layered_ever_published());
        assert!(
            layered_surfaces().iter().any(|(f, _, _)| f.width == 2 && f.height == 2),
            "published frame is visible to the compositor scan"
        );
        let has_frame = || {
            layered_surfaces()
                .iter()
                .any(|(f, _, _)| f.width == 2 && f.height == 2)
        };
        let generation = layered_generation();
        assert_eq!(ShowWindow(hwnd, 0), 1);
        assert!(
            layered_generation() > generation,
            "hiding a layered window bumps the generation"
        );
        assert!(
            !has_frame(),
            "hidden layered frame is not in the compositor scan"
        );
        let generation = layered_generation();
        assert_eq!(ShowWindow(hwnd, 4), 0);
        assert!(
            layered_generation() > generation,
            "showing a layered window bumps the generation"
        );
        assert!(
            has_frame(),
            "shown layered frame is back in the compositor scan"
        );
        let generation = layered_generation();
        assert_eq!(ShowWindow(hwnd, 4), 1);
        assert_eq!(
            layered_generation(),
            generation,
            "a no-op ShowWindow does not bump the generation"
        );

        let generation = layered_generation();
        assert_eq!(unsafe { DestroyWindow(hwnd) }, 1);
        assert!(
            layered_generation() > generation,
            "destroying a layered window bumps the generation"
        );
        assert_eq!(unsafe { IsWindow(hwnd) }, 0);
        assert_eq!(unsafe { UnregisterClassW(class_name.as_ptr(), 0) }, 1);
    }

    #[test]
    fn update_layered_window_indirect_validates_info_and_publishes() {
        assert_eq!(std::mem::size_of::<UpdateLayeredWindowInfo>(), 80);
        let _guard = TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let indirect_addr = resolve("user32.dll", "UpdateLayeredWindowIndirect")
            .expect("user32!UpdateLayeredWindowIndirect export");
        // SAFETY: the resolved export has the UpdateLayeredWindowIndirect signature.
        let indirect: unsafe extern "win64" fn(usize, *const UpdateLayeredWindowInfo) -> i32 =
            unsafe { std::mem::transmute(indirect_addr) };

        let class_name: Vec<u16> = "AsiIndirectClass".encode_utf16().chain([0]).collect();
        let mut class_buf = [0u8; 72];
        class_buf[8..16].copy_from_slice(&(test_wndproc as *const () as usize).to_ne_bytes());
        class_buf[64..72].copy_from_slice(&(class_name.as_ptr() as u64).to_ne_bytes());
        assert_ne!(
            unsafe { RegisterClassW(class_buf.as_ptr().cast::<u16>()) },
            0
        );
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_VISIBLE,
                10,
                20,
                300,
                200,
                0,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(hwnd, 0);

        let src_dc = unsafe { crate::stubs::CreateCompatibleDC(std::ptr::null_mut()) };
        assert!(!src_dc.is_null());
        let mut dib = [0u8; 40];
        dib[0..4].copy_from_slice(&40u32.to_ne_bytes());
        dib[4..8].copy_from_slice(&2i32.to_ne_bytes());
        dib[8..12].copy_from_slice(&2i32.to_ne_bytes());
        dib[12..14].copy_from_slice(&1u16.to_ne_bytes());
        dib[14..16].copy_from_slice(&32u16.to_ne_bytes());
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = unsafe {
            crate::stubs::CreateDIBSection(
                src_dc,
                dib.as_ptr(),
                0,
                &mut bits,
                std::ptr::null_mut(),
                0,
            )
        };
        assert!(!bmp.is_null() && !bits.is_null());
        unsafe {
            crate::stubs::SelectObject(src_dc, bmp);
            // A bottom-up DIB stores the bottom row first.
            std::ptr::copy_nonoverlapping(
                [10u8, 11, 12, 13, 10, 11, 12, 13].as_ptr(),
                bits.cast::<u8>(),
                8,
            );
            std::ptr::copy_nonoverlapping(
                [20u8, 21, 22, 23, 20, 21, 22, 23].as_ptr(),
                bits.cast::<u8>().add(8),
                8,
            );
        }

        let blend = [0u8, 0, 0xFF, 1];
        let valid = UpdateLayeredWindowInfo {
            cb_size: std::mem::size_of::<UpdateLayeredWindowInfo>() as u32,
            hdc_dst: std::ptr::null_mut(),
            dst_point: std::ptr::null(),
            size: std::ptr::null(),
            hdc_src: src_dc,
            src_point: std::ptr::null(),
            color_key: 0,
            blend: blend.as_ptr(),
            flags: 2,
            prc_dirty: std::ptr::null(),
        };

        crate::thread::set_last_error(0);
        assert_eq!(unsafe { indirect(hwnd, std::ptr::null()) }, 0);
        assert_eq!(crate::thread::last_error(), ERROR_INVALID_PARAMETER);
        crate::thread::set_last_error(0);
        assert_eq!(
            unsafe {
                indirect(
                    hwnd,
                    &UpdateLayeredWindowInfo {
                        cb_size: 0,
                        ..valid
                    },
                )
            },
            0
        );
        assert_eq!(crate::thread::last_error(), ERROR_INVALID_PARAMETER);

        assert_eq!(unsafe { indirect(hwnd, &valid) }, 1);
        let frame = layered_surface(hwnd).expect("layered frame published");
        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(frame.bgra[0..4], [20, 21, 22, 23]);
        assert_eq!(frame.bgra[8..12], [10, 11, 12, 13]);

        assert_eq!(unsafe { DestroyWindow(hwnd) }, 1);
        assert_eq!(unsafe { UnregisterClassW(class_name.as_ptr(), 0) }, 1);
    }

    static ANSI_LOG: Mutex<Vec<(u32, usize, isize)>> = Mutex::new(Vec::new());

    unsafe extern "win64" fn ansi_test_wndproc(
        hwnd: usize,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        ANSI_LOG
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((msg, wparam, lparam));
        match msg {
            0x8010 => (wparam as isize) + lparam,
            _ => unsafe { DefWindowProcA(hwnd, msg, wparam, lparam) },
        }
    }

    #[test]
    fn ansi_message_queue_roundtrips_with_virtual_windows() {
        let _guard = TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ANSI_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
        MESSAGE_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        QUEUED_MESSAGES.store(0, Ordering::Release);

        let class_name: Vec<u16> = "AnsiQueueTestClass".encode_utf16().chain([0]).collect();
        let mut class_buf = [0u8; 72];
        class_buf[8..16].copy_from_slice(&(ansi_test_wndproc as *const () as usize).to_ne_bytes());
        class_buf[64..72].copy_from_slice(&(class_name.as_ptr() as u64).to_ne_bytes());
        assert_ne!(
            unsafe { RegisterClassW(class_buf.as_ptr().cast::<u16>()) },
            0
        );

        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                100,
                100,
                0,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(hwnd, 0);

        // PostMessageA -> PeekMessageA -> DispatchMessageA round-trip.
        assert_eq!(unsafe { PostMessageA(hwnd, 0x8010, 12, 30) }, 1);
        let mut msg_buf = [0u8; 48];
        assert_eq!(
            unsafe { PeekMessageA(msg_buf.as_mut_ptr().cast(), hwnd, 0, 0, 1) },
            1
        );
        assert_eq!(
            unsafe { DispatchMessageA(msg_buf.as_ptr().cast()) },
            42
        );

        // WM_CHAR / WM_SYSCHAR / WM_DEADCHAR UTF-16 -> ANSI single-byte conversion on PeekMessageA.
        let char_cases = [
            ("ascii", WM_CHAR, 'A' as usize, b'A' as usize),
            ("latin1", WM_SYSCHAR, 0x00E9, 0xE9),
            ("cp1252_euro", WM_CHAR, 0x20AC, 0x80),
            ("non_latin_fallback", WM_DEADCHAR, 0x4E2D, b'?' as usize),
        ];
        for (name, msg_id, wide_wparam, want_ansi) in char_cases {
            assert_eq!(
                unsafe { PostMessageW(hwnd, msg_id, wide_wparam, 1) },
                1,
                "post {name}"
            );
            assert_eq!(
                unsafe { PeekMessageA(msg_buf.as_mut_ptr().cast(), hwnd, 0, 0, 1) },
                1,
                "peek {name}"
            );
            let got_wparam = unsafe { (msg_buf.as_ptr().add(16) as *const usize).read_unaligned() };
            assert_eq!(got_wparam, want_ansi, "char conversion {name}");
            unsafe { DispatchMessageA(msg_buf.as_ptr().cast()) };
        }

        // SendMessageA invokes wndproc synchronously without queuing.
        assert_eq!(unsafe { SendMessageA(hwnd, 0x8010, 100, 23) }, 123);
        assert_eq!(
            unsafe { PeekMessageA(msg_buf.as_mut_ptr().cast(), hwnd, 0, 0, 1) },
            0
        );

        // GetMessageA returns 1 for normal messages and 0 for WM_QUIT.
        assert_eq!(unsafe { PostMessageA(hwnd, WM_CHAR, 0x4E2D, 0) }, 1);
        unsafe { PostQuitMessage(7) };
        assert_eq!(
            unsafe { GetMessageA(msg_buf.as_mut_ptr().cast(), hwnd, 0, 0) },
            1
        );
        assert_eq!(
            unsafe { (msg_buf.as_ptr().add(16) as *const usize).read_unaligned() },
            b'?' as usize
        );
        assert_eq!(
            unsafe { GetMessageA(msg_buf.as_mut_ptr().cast(), hwnd, 0, 0) },
            0
        );
        assert_eq!(
            unsafe { (msg_buf.as_ptr().add(8) as *const u32).read_unaligned() },
            WM_QUIT
        );
        assert_eq!(
            unsafe { (msg_buf.as_ptr().add(16) as *const usize).read_unaligned() },
            7
        );

        // DefWindowProcA handles WM_CLOSE by destroying the virtual window.
        assert_eq!(unsafe { SendMessageA(hwnd, WM_CLOSE, 0, 0) }, 0);
        assert_eq!(unsafe { IsWindow(hwnd) }, 0);
        assert_eq!(unsafe { UnregisterClassW(class_name.as_ptr(), 0) }, 1);

        let log = ANSI_LOG.lock().unwrap_or_else(|e| e.into_inner());
        assert!(log.contains(&(0x8010, 12, 30)));
        assert!(log.contains(&(WM_CHAR, b'A' as usize, 1)));
        assert!(log.contains(&(WM_DEADCHAR, b'?' as usize, 1)));
        assert!(log.contains(&(0x8010, 100, 23)));

        for name in [
            "PeekMessageA",
            "PeekMessageW",
            "GetMessageA",
            "GetMessageW",
            "PostMessageA",
            "PostMessageW",
            "SendMessageA",
            "SendMessageW",
            "DispatchMessageA",
            "DispatchMessageW",
            "DefWindowProcA",
            "DefWindowProcW",
        ] {
            assert!(
                resolve("user32.dll", name).is_some(),
                "resolve user32!{name}"
            );
        }
    }

    #[test]
    fn char_and_key_mapping_basics() {
        assert_eq!(char_for(0x41, false), Some('a'));
        assert_eq!(char_for(0x41, true), Some('A'));
        assert_eq!(char_for(0x31, true), Some('!'));
        assert_eq!(char_for(0x20, false), Some(' '));
        assert_eq!(unsafe { MapVirtualKeyW(0x41, 0) }, 0x1E);
        assert_eq!(unsafe { MapVirtualKeyW(0x41, 2) }, u32::from('a'));
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 10,
            bottom: 10,
        };
        let other = RECT {
            left: 5,
            top: 5,
            right: 20,
            bottom: 20,
        };
        assert_eq!(unsafe { IntersectRect(&mut rect, &rect, &other) }, 1);
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (5, 5, 10, 10)
        );
    }

    #[test]
    fn message_queue_isolates_wm_quit_and_window_messages_per_thread() {
        let _guard = TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        MESSAGE_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        QUEUED_MESSAGES.store(0, Ordering::Release);

        let worker_hwnd = std::thread::spawn(|| {
            let class_name: Vec<u16> = "WorkerThreadClass".encode_utf16().chain([0]).collect();
            let mut class_buf = [0u8; 72];
            class_buf[8..16]
                .copy_from_slice(&(DefWindowProcW as *const () as usize).to_ne_bytes());
            class_buf[64..72].copy_from_slice(&(class_name.as_ptr() as u64).to_ne_bytes());
            assert_ne!(
                unsafe { RegisterClassW(class_buf.as_ptr().cast::<u16>()) },
                0
            );
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    std::ptr::null(),
                    0,
                    0,
                    0,
                    64,
                    64,
                    0,
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            assert_ne!(hwnd, 0);
            assert_eq!(unsafe { PostMessageW(hwnd, 0x8020, 1, 2) }, 1);
            unsafe { PostQuitMessage(42) };

            // Worker sees its own messages.
            let mut buf = [0u8; 48];
            assert_eq!(unsafe { PeekMessageW(buf.as_mut_ptr().cast(), 0, 0, 0, 0) }, 1);
            hwnd
        })
        .join()
        .unwrap();

        // Main thread's PeekMessageA(hwnd=0) must NOT dequeue worker's window message or WM_QUIT.
        let mut msg_buf = [0u8; 48];
        assert_eq!(
            unsafe { PeekMessageA(msg_buf.as_mut_ptr().cast(), 0, 0, 0, 1) },
            0
        );

        assert_eq!(unsafe { DestroyWindow(worker_hwnd) }, 1);
        MESSAGE_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        QUEUED_MESSAGES.store(0, Ordering::Release);
    }

    #[test]
    fn window_properties_key_state_and_call_window_proc() {
        let _guard = TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let class_name: Vec<u16> = "AsiPropClass".encode_utf16().chain([0]).collect();
        let mut class_buf = [0u8; 72];
        class_buf[8..16].copy_from_slice(&(test_wndproc as *const () as usize).to_ne_bytes());
        class_buf[64..72].copy_from_slice(&(class_name.as_ptr() as u64).to_ne_bytes());
        assert_ne!(
            unsafe { RegisterClassW(class_buf.as_ptr().cast::<u16>()) },
            0
        );
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                100,
                80,
                0,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(hwnd, 0);

        let prop: Vec<u16> = "tag".encode_utf16().chain([0]).collect();
        assert_eq!(unsafe { GetPropW(hwnd, prop.as_ptr()) }, 0);
        assert_eq!(unsafe { SetPropW(hwnd, prop.as_ptr(), 77) }, 1);
        assert_eq!(unsafe { GetPropW(hwnd, prop.as_ptr()) }, 77);
        assert_eq!(unsafe { SetPropW(hwnd, prop.as_ptr(), 0) }, 1);
        assert_eq!(unsafe { GetPropW(hwnd, prop.as_ptr()) }, 0);

        TEST_MSGS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let result =
            unsafe { CallWindowProcW(test_wndproc as *const () as usize, hwnd, 0x8002, 1, 2) };
        assert_eq!(result, 0);
        assert!(
            TEST_MSGS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&0x8002),
            "CallWindowProcW invokes the passed procedure"
        );

        let mut input = [0u8; 32];
        input[0..4].copy_from_slice(&1u32.to_ne_bytes());
        input[8..10].copy_from_slice(&0x26u16.to_ne_bytes());
        assert_eq!(unsafe { SendInput(1, input.as_ptr(), 32) }, 1);
        assert!(unsafe { GetKeyState(0x26) } < 0);
        input[12..16].copy_from_slice(&2u32.to_ne_bytes());
        assert_eq!(unsafe { SendInput(1, input.as_ptr(), 32) }, 1);
        assert_eq!(unsafe { GetKeyState(0x26) }, 0);
        assert_eq!(unsafe { GetClipCursor(std::ptr::null_mut()) }, 0);
        assert_eq!(crate::thread::last_error(), ERROR_INVALID_PARAMETER);

        assert_eq!(unsafe { DestroyWindow(hwnd) }, 1);
        assert_eq!(unsafe { UnregisterClassW(class_name.as_ptr(), 0) }, 1);
    }
}
