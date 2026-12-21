//! A GDI window keeps the DirectX route independent of the Vulkan loader.
use crate::{
    Renderer, library,
    options::{Options, TABS, Tab},
    ui::{Action, H, View, W, hit},
};
use anyhow::{Result, ensure};
use std::{
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the UI thread owns this HWND and its fixed-size BGRA allocation.
    // Painting reads its pixels only during dispatch and never retains a copy of the pointer.
    unsafe {
        if msg == WM_PAINT {
            let mut paint = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut paint);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const std::ffi::c_void;
            if !ptr.is_null() && !dc.is_null() {
                let mut info: BITMAPINFO = std::mem::zeroed();
                info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                info.bmiHeader.biWidth = W;
                info.bmiHeader.biHeight = -H;
                info.bmiHeader.biPlanes = 1;
                info.bmiHeader.biBitCount = 32;
                info.bmiHeader.biCompression = BI_RGB;
                StretchDIBits(
                    dc,
                    0,
                    0,
                    W,
                    H,
                    0,
                    0,
                    W,
                    H,
                    ptr,
                    &info,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
            EndPaint(hwnd, &paint);
            return 0;
        }
        if msg == WM_DESTROY {
            PostQuitMessage(0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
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
    let mut view = View::new()?;
    let mut folder = library::current();
    let mut hover = None;
    let mut pressed = None;
    let mut status = None;
    view.render(mode, folder.as_deref(), status, hover);
    let host = std::env::current_exe()?.with_file_name("MorfinHost.exe");
    // SAFETY: the class and message queue belong to this single-use launcher thread.
    // The window is destroyed before view, whose fixed buffer is never resized.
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
            right: W,
            bottom: H,
        };
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        ensure!(
            AdjustWindowRect(&mut rect, style, 0) != 0,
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
        SetWindowLongPtrW(win.0, GWLP_USERDATA, view.pixels.as_ptr() as isize);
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
            let at = hit(
                msg.lParam as i16 as i32,
                (msg.lParam >> 16) as i16 as i32,
                view.settings,
            );
            let action = match msg.message {
                WM_MOUSEMOVE => {
                    if at.is_some() {
                        SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                    }
                    if at == hover {
                        continue;
                    }
                    hover = at;
                    view.focus = None;
                    None
                }
                WM_LBUTTONDOWN => {
                    pressed = at;
                    continue;
                }
                WM_LBUTTONUP => {
                    if pressed.take() != at {
                        continue;
                    }
                    at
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
                        Ok(None) => continue,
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
            view.render(mode, folder.as_deref(), status, hover);
            InvalidateRect(win.0, null(), 0);
        }
    }
}
