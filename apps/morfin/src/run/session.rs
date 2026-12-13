//! Session resources are released on normal exit and on startup errors.
const CONTINUOUS: u32 = 0x8000_0000;
const SYSTEM_REQUIRED: u32 = 1;
const DISPLAY_REQUIRED: u32 = 2;

unsafe extern "system" {
    fn SetThreadExecutionState(flags: u32) -> u32;
}

pub(super) struct KeepAwake;
impl KeepAwake {
    pub(super) fn begin() -> Self {
        // SAFETY: request supported execution flags on this thread.
        unsafe {
            SetThreadExecutionState(CONTINUOUS | SYSTEM_REQUIRED | DISPLAY_REQUIRED);
        }
        Self
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: restore automatic display sleep when the session ends.
        unsafe {
            SetThreadExecutionState(CONTINUOUS);
        }
    }
}

// DualSense adaptive triggers, R2 notch, PS5 rumble curve, light bar and
// USB haptics (ported from upstream-runtime #1525/#1380/#1672): hooks into
// the title before it runs, and their release when `run` returns.
pub(super) struct Controllers;
impl Controllers {
    pub(super) fn connect() -> Self {
        morfin_hle::modules::gameinput::install_dualsense_triggers();
        Self
    }
}

impl Drop for Controllers {
    fn drop(&mut self) {
        morfin_hle::modules::gameinput::shutdown();
    }
}
