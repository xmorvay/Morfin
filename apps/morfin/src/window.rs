//! a GDI window keeps the DirectX route independent of the Vulkan loader.
use crate::{
    Renderer, library,
    motion::Motion,
    options::{Options, TABS, Tab},
    pacing::{Event, FrameClock},
    ui::{Action, H, Layout, View, W},
};
use anyhow::{Result, ensure};
use std::{
    cell::RefCell,
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::*,
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const LAYOUT_CHANGED: u32 = WM_APP + 9;
const MONITOR_CHANGED: u32 = WM_APP + 10;
const RESIZE_TIMER: usize = 2;
const LEAVE: u32 = 0x02A3; // WM_MOUSELEAVE
const STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_THICKFRAME;

unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the thread dispatches messages only outside frame updates. the
    // descriptor is pinned until WM_DESTROY and always owns its pixel buffer.
    unsafe {
        match msg {
            WM_PAINT => {
                let mut paint = std::mem::zeroed();
                let dc = BeginPaint(hwnd, &mut paint);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Motion>;
                if !dc.is_null()
                    && !ptr.is_null()
                    && let Ok(state) = (*ptr).try_borrow()
                {
                    let frame = &state.frame;
                    let Layout { w, h, .. } = frame.layout;
                    let mut client = RECT::default();
                    GetClientRect(hwnd, &mut client);
                    let mut info: BITMAPINFO = std::mem::zeroed();
                    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                    info.bmiHeader.biWidth = w;
                    info.bmiHeader.biHeight = -h;
                    info.bmiHeader.biPlanes = 1;
                    info.bmiHeader.biBitCount = 32;
                    info.bmiHeader.biCompression = BI_RGB;
                    StretchDIBits(
                        dc,
                        0,
                        0,
                        client.right,
                        client.bottom,
                        0,
                        0,
                        w,
                        h,
                        frame.pixels.as_ptr().cast(),
                        &info,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
                EndPaint(hwnd, &paint);
                return 0;
            }
            WM_GETMINMAXINFO => {
                let limits = &mut *(lp as *mut MINMAXINFO);
                limits.ptMinTrackSize = POINT { x: 680, y: 425 };
                return 0;
            }
            WM_DPICHANGED => {
                if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_POPUP == 0 {
                    let r = &*(lp as *const RECT);
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                return 0;
            }
            WM_MOVE | WM_DISPLAYCHANGE => {
                PostMessageW(hwnd, MONITOR_CHANGED, (msg == WM_DISPLAYCHANGE) as usize, 0);
            }
            WM_SIZE | WM_EXITSIZEMOVE => {
                PostMessageW(hwnd, LAYOUT_CHANGED, 0, 0);
            }
            WM_DESTROY => {
                KillTimer(hwnd, RESIZE_TIMER);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}
/// size the client area in monitor pixels, leaving the taskbar and desktop visible.
fn initial_layout(work: RECT, dpi: u32) -> Layout {
    let width = (work.right - work.left).max(1) as f32 / W as f32;
    let height = (work.bottom - work.top).max(1) as f32 / H as f32;
    let scale = (width * 0.56)
        .min(height * 0.62)
        .max(dpi as f32 / 96.)
        .min(width.min(height) * 0.82);
    Layout::fit(
        (W as f32 * scale).round() as i32,
        (H as f32 * scale).round() as i32,
    )
}
fn center(work: RECT, w: i32, h: i32) -> (i32, i32) {
    (
        work.left + (work.right - work.left - w) / 2,
        work.top + (work.bottom - work.top - h) / 2,
    )
}
fn work_area() -> Result<RECT> {
    // SAFETY: both calls write to initialized stack structures. the primary
    // monitor is used if the cursor position cannot be queried.
    unsafe {
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        ensure!(
            GetMonitorInfoW(monitor, &mut info) != 0,
            "Cannot determine the work area"
        );
        Ok(info.rcWork)
    }
}
fn animations_enabled() -> bool {
    let mut enabled = 1i32;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes a single Windows BOOL.
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0);
    }
    enabled != 0
}
struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: drop runs on the owning thread, before the frame allocation is released.
        unsafe {
            if IsWindow(self.0) != 0 {
                SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
                DestroyWindow(self.0);
            }
        }
    }
}
pub fn choose(mut mode: Renderer) -> Result<Option<(Renderer, PathBuf)>> {
    // SAFETY: set per-monitor scaling only for the launcher UI thread, before creating its HWND.
    let dpi = unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        GetDpiForSystem().clamp(96, 192)
    };
    let work = work_area()?;
    let mut view = View::prepared(initial_layout(work, dpi))?;
    let mut enabled = animations_enabled();
    let mut tracking = false;
    let mut folder = library::current();
    let mut hover = None;
    let mut pressed = None;
    let mut status = None;
    view.render(mode, folder.as_deref(), status);
    let frames = Box::new(RefCell::new(Motion::new(&view)));
    let mut preparing: Option<std::thread::JoinHandle<Result<View>>> = None;
    let host = std::env::current_exe()?.with_file_name("Morfin.exe");
    // SAFETY: the class and message queue belong to this single-use launcher thread.
    // the window is destroyed before the boxed frame descriptor.
    unsafe {
        let instance = GetModuleHandleW(null());
        let name = w!("MorfinLauncher");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(dispatch),
            hInstance: instance,
            lpszClassName: name,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: LoadIconW(instance, std::ptr::without_provenance(1)),
            ..std::mem::zeroed()
        };
        ensure!(RegisterClassW(&wc) != 0, "Window registration failed");
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: view.layout.w,
            bottom: view.layout.h,
        };
        let style = STYLE;
        ensure!(
            AdjustWindowRectExForDpi(&mut rect, style, 0, 0, dpi) != 0,
            "Cannot size window"
        );
        let (x, y) = center(work, rect.right - rect.left, rect.bottom - rect.top);
        let win = Window(CreateWindowExW(
            0,
            name,
            w!("Morfin"),
            style,
            x,
            y,
            rect.right - rect.left,
            rect.bottom - rect.top,
            null_mut(),
            null_mut(),
            instance,
            null(),
        ));
        ensure!(!win.0.is_null(), "Cannot open the launcher");
        // match the sky above the city. older versions of Windows keep their native colors.
        for (attr, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
            (DWMWA_CAPTION_COLOR, 0x0010_090e), // COLORREF, #0e0910
            (DWMWA_TEXT_COLOR, 0x0044_50ff),
        ] {
            let _ = DwmSetWindowAttribute(
                win.0,
                attr as u32,
                (&raw const value).cast(),
                size_of::<u32>() as u32,
            );
        }
        SetWindowLongPtrW(win.0, GWLP_USERDATA, (&raw const *frames) as isize);
        ShowWindow(win.0, SW_SHOW);
        let mut clock = FrameClock::new(win.0);
        loop {
            let animating = frames.borrow().animating();
            let msg = match clock.event(animating)? {
                Event::Quit => return Ok(None),
                Event::Message(msg) => msg,
                Event::Frame => {
                    frames.borrow_mut().tick(&mut view);
                    InvalidateRect(win.0, null(), 0);
                    UpdateWindow(win.0);
                    clock.presented();
                    continue;
                }
            };
            if msg.message == MONITOR_CHANGED && msg.hwnd == win.0 {
                clock.refresh(win.0, msg.wParam != 0);
                continue;
            }
            let mut client = RECT::default();
            GetClientRect(win.0, &mut client);
            let resize_tick =
                msg.message == WM_TIMER && msg.hwnd == win.0 && msg.wParam == RESIZE_TIMER;
            if msg.message == LAYOUT_CHANGED || resize_tick {
                // keep painting the last frame until the SVG and blurred surfaces are
                // ready. only one worker runs while resizing.
                let next = Layout::fit(client.right, client.bottom);
                let mut repaint = false;
                if preparing.as_ref().is_some_and(|task| task.is_finished()) {
                    KillTimer(win.0, RESIZE_TIMER);
                    let ready = preparing
                        .take()
                        .unwrap()
                        .join()
                        .map_err(|_| anyhow::anyhow!("Window preparation failed"))??;
                    if ready.layout == next && view.layout != next {
                        view.adopt(ready);
                        repaint = true;
                    }
                }
                if client.right > 0
                    && client.bottom > 0
                    && view.layout != next
                    && preparing.is_none()
                {
                    ensure!(
                        SetTimer(win.0, RESIZE_TIMER, 16, None) != 0,
                        "Cannot schedule resize"
                    );
                    preparing = Some(
                        std::thread::Builder::new()
                            .name("launcher-layout".into())
                            .spawn(move || View::prepared(next))?,
                    );
                }
                if repaint {
                    hover = None;
                    pressed = None;
                    view.pressed = None;
                    view.render(mode, folder.as_deref(), status);
                    let mut resized = Motion::new(&view);
                    if let Some(i) = view.focus {
                        resized.point(&mut view, Some(Action::Adjust(i, 0)), false);
                    }
                    frames.replace(resized);
                    InvalidateRect(win.0, null(), 0);
                }
                continue;
            }
            let at = view.layout.hit(
                msg.lParam as i16 as i32 * view.layout.w / client.right.max(1),
                (msg.lParam >> 16) as i16 as i32 * view.layout.h / client.bottom.max(1),
                view.settings,
            );
            let from = view.settings;
            let action = match msg.message {
                WM_MOUSEMOVE => {
                    if !tracking {
                        tracking = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: win.0,
                            dwHoverTime: 0,
                        }) != 0;
                    }
                    SetCursor(LoadCursorW(
                        null_mut(),
                        if at.is_some() { IDC_HAND } else { IDC_ARROW },
                    ));
                    if at == hover {
                        continue;
                    }
                    hover = at;
                    view.focus = None;
                    None
                }
                LEAVE => {
                    tracking = false;
                    pressed = None;
                    if hover.take().is_none() {
                        continue;
                    }
                    None
                }
                WM_LBUTTONDOWN => {
                    pressed = at;
                    if at != Some(Action::Play) {
                        continue;
                    }
                    None
                }
                WM_LBUTTONUP => {
                    let old = pressed.take();
                    if old == at {
                        at
                    } else if old == Some(Action::Play) {
                        None
                    } else {
                        continue;
                    }
                }
                WM_KEYDOWN if msg.lParam & (1 << 30) != 0 => continue,
                WM_KEYDOWN if msg.wParam == 9 => match view.settings {
                    None => Some(Action::Toggle),
                    Some(tab) => {
                        let index = TABS.iter().position(|e| e.0 == tab).unwrap();
                        Some(Action::Select(TABS[(index + 1) % TABS.len()].0))
                    }
                },
                WM_KEYDOWN if view.settings.is_some() && matches!(msg.wParam, 27 | 13) => {
                    Some(Action::Toggle)
                }
                WM_KEYDOWN if view.settings == Some(Tab::General) && msg.wParam == 37 => {
                    Some(Action::Vulkan)
                }
                WM_KEYDOWN if view.settings == Some(Tab::General) && msg.wParam == 39 => {
                    Some(Action::Dx12)
                }
                WM_KEYDOWN if !view.options.rows.is_empty() && matches!(msg.wParam, 38 | 40) => {
                    let len = view.options.rows.len();
                    let down = msg.wParam == 40;
                    view.focus = Some(match view.focus {
                        Some(i) => (i + if down { 1 } else { len - 1 }) % len,
                        None if down => 0,
                        None => len - 1,
                    });
                    hover = None;
                    None
                }
                WM_KEYDOWN if !view.options.rows.is_empty() && matches!(msg.wParam, 37 | 39) => {
                    let i = view.focus.unwrap_or(0);
                    view.focus = Some(i);
                    Some(Action::Adjust(i, if msg.wParam == 37 { -1 } else { 1 }))
                }
                WM_KEYDOWN if msg.wParam == 27 => return Ok(None),
                WM_KEYDOWN if msg.wParam == 13 && msg.lParam & (1 << 30) == 0 => Some(Action::Play),
                WM_KEYDOWN
                    if msg.wParam == 79 && matches!(view.settings, None | Some(Tab::General)) =>
                {
                    Some(Action::Browse)
                }
                _ => {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    continue;
                }
            };
            let play_pressed = pressed.filter(|a| *a == Action::Play);
            let press_changed = view.pressed != play_pressed;
            view.pressed = play_pressed;
            if let Some(action) = action {
                status = None;
                match action {
                    Action::Toggle => {
                        view.settings = if view.settings.is_some() {
                            None
                        } else {
                            Some(Tab::General)
                        };
                        view.options = Options::default();
                        view.focus = None;
                        hover = None;
                    }
                    Action::Select(tab) if from == Some(tab) => continue,
                    Action::Select(tab) => {
                        view.settings = Some(tab);
                        view.focus = None;
                        hover = None;
                        view.options =
                            Options::current(tab, folder.as_deref(), mode == Renderer::Dx12).unwrap_or_else(|err| {
                                eprintln!("{err:#}");
                                status = Some(if tab == Tab::Controls {
                                    "Check the input profile."
                                } else {
                                    "Could not read settings."
                                });
                                Options::default()
                            });
                    }
                    Action::Adjust(i, delta) => {
                        if let Some(row) = view.options.rows.get(i) {
                            if row.locked {
                                status = Some("Set by an environment variable.");
                            } else if let Err(err) = view.options.adjust(i, delta) {
                                eprintln!("{err:#}");
                                status = Some("Save failed. Reopen this tab.");
                            }
                        }
                    }
                    Action::Vulkan => mode = Renderer::Vulkan,
                    Action::Dx12 => mode = Renderer::Dx12,
                    _ => {}
                }
                let mut ready = true;
                if action == Action::Browse || (action == Action::Play && folder.is_none()) {
                    match library::choose() {
                        Ok(Some(path)) => folder = Some(path),
                        Ok(None) => ready = false,
                        Err(err) => {
                            eprintln!("{err:#}");
                            status = Some("Choose a 1.0.2.1 game folder.");
                            ready = false;
                        }
                    }
                }
                if ready && action == Action::Play {
                    if !host.is_file() {
                        status = Some("Install the full package to restore Morfin.exe");
                    } else if folder
                        .as_ref()
                        .is_some_and(|p| p.join(morfin_loader::windows::EXECUTABLE).is_file())
                    {
                        return Ok(folder.map(|path| (mode, path)));
                    } else {
                        folder = None;
                        status = Some("Game files moved. Choose the folder again.");
                    }
                }
            }
            if matches!(msg.message, WM_LBUTTONUP | WM_KEYDOWN) {
                enabled = animations_enabled();
            }
            let mut motion = frames.borrow_mut();
            if action.is_some() || press_changed {
                view.render(mode, folder.as_deref(), status);
                motion.begin(&mut view, from, enabled);
            }
            let highlight = view.focus.map(|i| Action::Adjust(i, 0)).or(hover);
            motion.point(&mut view, highlight, enabled);
            if !motion.animating() {
                InvalidateRect(win.0, null(), 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_stays_centered_on_the_active_monitor() {
        for (x, y, w, h, dpi) in [
            (0, 0, 1920, 1040, 96),
            (-2560, -230, 2560, 1400, 144),
            (0, 0, 1366, 700, 120),
            (0, 0, 3840, 2100, 192),
        ] {
            let work = RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
            let layout = initial_layout(work, dpi);
            let (left, top) = center(work, layout.w + 16, layout.h + 40);
            assert!((left - x - (work.right - left - layout.w - 16)).abs() <= 1);
            assert!((top - y - (work.bottom - top - layout.h - 40)).abs() <= 1);
            assert!(left > x && top > y && layout.w < w && layout.h < h);
        }
        assert_eq!(STYLE & WS_MAXIMIZEBOX, 0);
    }
}
