//! The Windows backend uses the native SettingsVM and the PengVIn pause menu.
#![allow(dead_code)]
#[path = "hook.rs"]
mod hook;
#[path = "icon.rs"]
mod icon;
#[path = "icon_data.rs"]
mod icon_data;
#[path = "menu.rs"]
mod menu;

mod sys {
    pub use windows_sys::Win32::System::{
        Diagnostics::Debug::FlushInstructionCache,
        Memory::{VirtualAlloc, VirtualProtect},
        Threading::GetCurrentProcess,
    };
    pub fn peek(addr: usize, n: usize) -> Option<Vec<u8>> {
        if addr < 0x10000 || n > 4096 {
            return None;
        }
        let mut bytes = vec![0; n];
        let mut read = 0;
        // Only the running title's UI nodes. They can already have been
        // released by the time the pause view is detached.
        let ok = unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
                GetCurrentProcess(),
                addr as *const _,
                bytes.as_mut_ptr().cast(),
                n,
                &mut read,
            )
        };
        (ok != 0 && read == n).then_some(bytes)
    }
}

mod config {
    pub fn icon_opacity() -> f32 {
        1.0
    }
    pub fn icon_size_preset() -> i32 {
        1
    }
    pub fn icon_size_scale(_: i32) -> f32 {
        1.0
    }
    pub fn icon_color() -> i32 {
        0
    }
    pub fn icon_color_rgb(_: i32) -> u32 {
        0x00ff_ffff
    }
    pub fn solid_unfocused_icon() -> bool {
        false
    }
    pub fn icon_stroke_width() -> f32 {
        3.0
    }
}
fn log(line: &str) {
    tracing::info!(target:"morfin::pause","{line}");
}
#[path = "windows_page.rs"]
mod page;
#[path = "theme.rs"]
mod theme;
pub fn install(base: usize) {
    hook::install_at(base);
}
