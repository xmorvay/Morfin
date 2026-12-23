//! F10 and the settings chord use the game's own pause flow. Do not attach the
//! standalone settings overlay to the input loop, including during startup.
//! Only the title UI thread can dispatch a navigation event. GameInput can ask
//! it to do so, but never owns a title context or a UI pointer.
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static PAUSE: AtomicBool = AtomicBool::new(false);
static SETTINGS: AtomicBool = AtomicBool::new(false);
static HELD: AtomicBool = AtomicBool::new(false);
static REQUEST: Mutex<Option<Request>> = Mutex::new(None);

#[derive(Clone, Copy)]
enum Request {
    Opening(Instant),
    Waiting(Instant),
    Selecting(Instant),
    Back(Instant),
}

pub fn attached(ready: bool) {
    PAUSE.store(ready, Ordering::Release);
    let mut pending = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    *pending = match *pending {
        Some(Request::Opening(t)) if ready && t.elapsed() < Duration::from_secs(2) => {
            Some(Request::Waiting(Instant::now()))
        }
        _ => None,
    };
}

pub fn settings(active: bool) {
    SETTINGS.store(active, Ordering::Release);
    *REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = None;
    morfin_host_gpu::overlay::perf::native_settings(active);
}

pub fn consume_selection() -> bool {
    let mut state = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*state, Some(Request::Selecting(t)) if t.elapsed() < Duration::from_millis(220))
        && PAUSE.load(Ordering::Acquire)
        && !SETTINGS.load(Ordering::Acquire)
    {
        *state = None;
        return true;
    }
    false
}

pub(crate) enum Action {
    Pause,
    Select,
    Back,
}

pub(crate) fn poll(down: bool, cancel: bool) -> Option<Action> {
    let edge = HELD.swap(down, Ordering::Relaxed) != down && down;
    let now = Instant::now();
    let mut guard = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    if cancel {
        *guard = None;
        return None;
    }
    let pause = PAUSE.load(Ordering::Acquire);
    if edge {
        *guard = if SETTINGS.load(Ordering::Acquire) {
            Some(Request::Back(now))
        } else if pause {
            Some(Request::Waiting(now))
        } else if crate::vehicle::in_world() && crate::mouselook::menu_or_paused().is_none() {
            Some(Request::Opening(now))
        } else {
            None
        };
    }
    let ms = |start: Instant| now.saturating_duration_since(start).as_millis();
    match (*guard)? {
        Request::Opening(t) if ms(t) < 110 => return Some(Action::Pause),
        Request::Opening(t) if ms(t) < 2000 => return None,
        Request::Waiting(t) if pause && ms(t) < 480 => return None,
        Request::Waiting(t) if pause && ms(t) < 800 => {
            *guard = Some(Request::Selecting(now));
            return Some(Action::Select);
        }
        Request::Selecting(t) if pause && ms(t) < 85 => return Some(Action::Select),
        Request::Selecting(t) if pause && ms(t) < 220 => return None,
        Request::Back(t) if ms(t) < 100 => return Some(Action::Back),
        _ => *guard = None,
    }
    None
}
