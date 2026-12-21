//! A GDI window keeps the DirectX route independent of the Vulkan loader.
use crate::{
    Renderer, library,
    motion::Motion,
    options::{Options, TABS, Tab},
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
const FRAME_TIMER: usize = 1;
const RESIZE_TIMER: usize = 2;
const LEAVE: u32 = 0x02A3; // WM_MOUSELEAVE
const STYLE: u32 = WS_OVERLAPPEDWINDOW;

unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the thread dispatches messages only outside frame updates. The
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
            WM_SIZE | WM_EXITSIZEMOVE | WM_DISPLAYCHANGE => {
                PostMessageW(hwnd, LAYOUT_CHANGED, 0, 0);
            }
            WM_DESTROY => {
                KillTimer(hwnd, FRAME_TIMER);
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
#[derive(Default)]
struct Fullscreen(Option<(WINDOWPLACEMENT, u32)>);
impl Fullscreen {
    fn toggle(&mut self, hwnd: HWND) -> Result<()> {
        // SAFETY: this window is live and owned by the current UI thread.
        unsafe {
            if let Some((old, style)) = self.0.take() {
                SetWindowLongW(hwnd, GWL_STYLE, style as i32);
                ensure!(SetWindowPlacement(hwnd, &old) != 0, "Cannot restore window");
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                );
            } else {
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                ensure!(
                    GetMonitorInfoW(monitor, &mut info) != 0,
                    "Cannot determine monitor size"
                );
                let mut old = WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                ensure!(
                    GetWindowPlacement(hwnd, &mut old) != 0,
                    "Cannot read window placement"
                );
                let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                let r = info.rcMonitor;
                SetWindowLongW(
                    hwnd,
                    GWL_STYLE,
                    ((style & !(STYLE | WS_MAXIMIZE)) | WS_POPUP) as i32,
                );
                if SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                ) == 0
                {
                    SetWindowLongW(hwnd, GWL_STYLE, style as i32);
                    SetWindowPlacement(hwnd, &old);
                    anyhow::bail!("Cannot enter fullscreen");
                }
                self.0 = Some((old, style));
            }
        }
        Ok(())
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
    let mut view = View::prepared(Layout::fit(W * dpi as i32 / 96, H * dpi as i32 / 96))?;
    let mut fullscreen = Fullscreen::default();
    let mut enabled = animations_enabled();
    let mut tracking = false;
    let mut folder = library::current();
    let mut hover = None;
    let mut pressed = None;
    let mut status = None;
    view.render(mode, folder.as_deref(), status, hover);
    let frames = Box::new(RefCell::new(Motion::new(&view)));
    let mut preparing: Option<std::thread::JoinHandle<Result<View>>> = None;
    let host = std::env::current_exe()?.with_file_name("MorfinHost.exe");
    // SAFETY: the class and message queue belong to this single-use launcher thread.
    // The window is destroyed before the boxed frame descriptor.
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
        let win = Window(CreateWindowExW(
            0,
            name,
            w!("Morfin"),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            null_mut(),
            null_mut(),
            instance,
            null(),
        ));
        ensure!(!win.0.is_null(), "Cannot open the launcher");
        // Match the sky above the city. Older versions of Windows keep their native colors.
        for (attr, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
            (DWMWA_CAPTION_COLOR, 0x0020_0c12), // COLORREF, #120c20
            (DWMWA_TEXT_COLOR, 0x00ff_f1f6),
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
        let mut msg = std::mem::zeroed();
        loop {
            let result = GetMessageW(&mut msg, null_mut(), 0, 0);
            if result < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            if result == 0 {
                return Ok(None);
            }
            if msg.message == WM_TIMER && msg.hwnd == win.0 && msg.wParam == FRAME_TIMER {
                let mut motion = frames.borrow_mut();
                if motion.active {
                    motion.tick(&mut view);
                    InvalidateRect(win.0, null(), 0);
                }
                if !motion.active {
                    KillTimer(win.0, FRAME_TIMER);
                }
                continue;
            }
            let mut client = RECT::default();
            GetClientRect(win.0, &mut client);
            let resize_tick =
                msg.message == WM_TIMER && msg.hwnd == win.0 && msg.wParam == RESIZE_TIMER;
            if msg.message == LAYOUT_CHANGED || resize_tick {
                // Keep painting the last frame until the SVG and blurred surfaces are
                // ready. Only one worker runs during dragging or repeated F11 presses.
                let next = Layout::fit(client.right, client.bottom);
                let mut repaint = view.fullscreen != fullscreen.0.is_some();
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
                    KillTimer(win.0, FRAME_TIMER);
                    view.fullscreen = fullscreen.0.is_some();
                    hover = None;
                    pressed = None;
                    view.pressed = None;
                    view.render(mode, folder.as_deref(), status, hover);
                    frames.replace(Motion::new(&view));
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
                WM_SYSKEYDOWN if msg.wParam == 13 && msg.lParam & (1 << 29) != 0 => {
                    if msg.lParam & (1 << 30) != 0 {
                        continue;
                    }
                    Some(Action::Fullscreen)
                }
                WM_KEYDOWN if msg.lParam & (1 << 30) != 0 => continue,
                WM_KEYDOWN if msg.wParam == 0x7a => Some(Action::Fullscreen), // F11
                WM_KEYDOWN if msg.wParam == 27 && view.settings.is_none() && view.fullscreen => {
                    Some(Action::Fullscreen)
                }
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
            view.pressed = pressed;
            if let Some(action) = action {
                status = None;
                match action {
                    Action::Fullscreen => {
                        fullscreen.toggle(win.0)?;
                        PostMessageW(win.0, LAYOUT_CHANGED, 0, 0);
                        continue;
                    }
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
                    Action::Select(tab) => {
                        view.settings = Some(tab);
                        view.focus = None;
                        hover = None;
                        view.options =
                            Options::current(tab, folder.as_deref()).unwrap_or_else(|err| {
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
                        status = Some("MorfinHost.exe is missing. Install the full package.");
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
            view.render(mode, folder.as_deref(), status, hover);
            let mut motion = frames.borrow_mut();
            motion.begin(&mut view, from, enabled);
            if motion.active && SetTimer(win.0, FRAME_TIMER, 10, None) != 0 {
                continue;
            }
            KillTimer(win.0, FRAME_TIMER);
            if motion.active {
                motion.finish(&mut view);
            }
            InvalidateRect(win.0, null(), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_window_round_trips_its_native_bounds() -> Result<()> {
        // SAFETY: this test creates and destroys its own hidden, non-activating
        // static window on the test thread. It sends no input to any other window.
        unsafe {
            let win = Window(CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!(""),
                STYLE,
                75,
                75,
                720,
                440,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            ));
            ensure!(!win.0.is_null(), "No desktop available for Win32 test");
            let mut old = RECT::default();
            ensure!(GetWindowRect(win.0, &mut old) != 0, "No window bounds");
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            ensure!(
                GetMonitorInfoW(
                    MonitorFromWindow(win.0, MONITOR_DEFAULTTONEAREST),
                    &mut info
                ) != 0,
                "No display"
            );
            let mut fullscreen = Fullscreen::default();
            let coords = |r: RECT| (r.left, r.top, r.right, r.bottom);
            for _ in 0..2 {
                fullscreen.toggle(win.0)?;
                let mut area = RECT::default();
                GetWindowRect(win.0, &mut area);
                assert_eq!(coords(area), coords(info.rcMonitor));
                assert_eq!(GetWindowLongW(win.0, GWL_STYLE) as u32 & WS_CAPTION, 0);
                // A hidden window can report SW_SHOWNORMAL in WINDOWPLACEMENT.
                fullscreen.0.as_mut().unwrap().0.showCmd = SW_HIDE as u32;
                fullscreen.toggle(win.0)?;
                GetWindowRect(win.0, &mut area);
                assert_eq!(coords(area), coords(old));
                assert_eq!(GetWindowLongW(win.0, GWL_STYLE) as u32 & STYLE, STYLE);
                assert_eq!(IsWindowVisible(win.0), 0);
            }
        }
        Ok(())
    }
}
