#![windows_subsystem = "windows"]

mod bindings;
mod checks;
mod console;
mod first_run;
mod impact;
mod launch;
mod launcher;
mod library;
mod mods;
mod options;
mod portable;
mod profile;
mod session;
mod settings;
mod upcoming;

use windows::{
    Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW},
    core::{HSTRING, w},
};

fn main() -> std::process::ExitCode {
    let dropped = std::env::args_os().nth(1).map(Into::into);
    let Err(err) = launcher::run(dropped) else {
        return std::process::ExitCode::SUCCESS;
    };
    // SAFETY: both strings are terminated and live for the call.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(format!("{err:#}")),
            w!("Morfin"),
            MB_ICONERROR,
        )
    };
    std::process::ExitCode::FAILURE
}
