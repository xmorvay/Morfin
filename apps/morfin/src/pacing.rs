//! Pace animation frames on the window's monitor without changing system timer resolution.
use std::{
    io,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::Threading::*, UI::WindowsAndMessaging::*,
};

pub enum Event {
    Message(MSG),
    Frame,
    Quit,
}

pub struct FrameClock {
    timer: HANDLE,
    monitor: HMONITOR,
    period: Duration,
    next: Option<Instant>,
}

fn period(hz: u32) -> Duration {
    // Windows can report 0 or 1 for a driver-selected default.
    let hz = if (2..=2000).contains(&hz) { hz } else { 60 };
    Duration::from_secs_f64(1. / f64::from(hz))
}

fn next_deadline(due: Instant, now: Instant, step: Duration) -> Instant {
    // Stay on the original time grid. Skip missed frames after a stall.
    let late = now.saturating_duration_since(due);
    now + step.saturating_sub(Duration::from_nanos(
        (late.as_nanos() % step.as_nanos()) as u64,
    ))
}

impl FrameClock {
    pub fn new(hwnd: HWND) -> Self {
        // SAFETY: unnamed, one-shot synchronization timer owned by this thread.
        // The message wait below also works on systems without this timer flag.
        let timer = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        let mut clock = Self {
            timer,
            monitor: null_mut(),
            period: period(60),
            next: None,
        };
        clock.refresh(hwnd, true);
        clock
    }

    pub fn refresh(&mut self, hwnd: HWND, force: bool) {
        // SAFETY: both structures are initialized with the Win32 sizes. GetMonitorInfoW
        // writes a null-terminated device name on success.
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !force && self.monitor == monitor {
                return;
            }
            self.monitor = monitor;
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let hz = if GetMonitorInfoW(monitor, (&raw mut info).cast()) != 0
                && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
                    != 0
            {
                mode.dmDisplayFrequency
            } else {
                60
            };
            self.period = period(hz);
            self.next = None;
        }
    }

    // A slow GDI transfer must not starve input when a frame takes more than
    // one refresh interval. Wait for the next slot instead of catching up.
    pub fn presented(&mut self) {
        let now = Instant::now();
        if let Some(due) = self.next
            && due <= now
        {
            self.next = Some(next_deadline(due, now, self.period));
        }
    }

    pub fn event(&mut self, animating: bool) -> io::Result<Event> {
        let mut msg = MSG::default();
        // SAFETY: the message buffer and the optional timer live for the entire
        // wait. No UI state is borrowed while Windows dispatches sent messages.
        unsafe {
            if !animating {
                self.next = None;
                return match GetMessageW(&mut msg, null_mut(), 0, 0) {
                    -1 => Err(io::Error::last_os_error()),
                    0 => Ok(Event::Quit),
                    _ => Ok(Event::Message(msg)),
                };
            }

            let due = *self
                .next
                .get_or_insert_with(|| Instant::now() + self.period);
            loop {
                let now = Instant::now();
                if now >= due {
                    self.next = Some(next_deadline(due, now, self.period));
                    return Ok(Event::Frame);
                }
                let left = due - now;
                // Negative values are relative deadlines in units of 100 ns.
                let delay = -(left.as_nanos().div_ceil(100) as i64);
                let armed = !self.timer.is_null()
                    && SetWaitableTimer(self.timer, &delay, 0, None, null(), 0) != 0;
                let count = u32::from(armed);
                let wait = MsgWaitForMultipleObjectsEx(
                    count,
                    &self.timer,
                    if armed {
                        INFINITE
                    } else {
                        left.as_nanos().div_ceil(1_000_000) as u32
                    },
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
                if wait == WAIT_FAILED {
                    return Err(io::Error::last_os_error());
                }
                if wait == WAIT_OBJECT_0 + count
                    && PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0
                {
                    return Ok(if msg.message == WM_QUIT {
                        Event::Quit
                    } else {
                        Event::Message(msg)
                    });
                }
            }
        }
    }
}

impl Drop for FrameClock {
    fn drop(&mut self) {
        if !self.timer.is_null() {
            // SAFETY: this is the sole owner of the timer.
            unsafe {
                CloseHandle(self.timer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_the_monitor_period_and_skips_missed_frames_without_drift() {
        let start = Instant::now();
        assert_eq!(period(0), period(60));
        assert_eq!(period(1), period(60));
        for hz in [60, 120, 144, 165, 240, 278, 360] {
            let step = period(hz);
            assert!((step * hz).abs_diff(Duration::from_secs(1)) < Duration::from_micros(1));
            assert_eq!(next_deadline(start, start + step / 3, step), start + step);
            assert_eq!(
                next_deadline(start, start + step * 17 + step / 2, step),
                start + step * 18
            );
        }
    }
}
