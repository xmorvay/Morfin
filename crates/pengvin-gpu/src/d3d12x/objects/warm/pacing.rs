use std::cell::Cell;
use std::sync::{
    LazyLock,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static LAST: AtomicU64 = AtomicU64::new(0);
static PAUSE: AtomicU64 = AtomicU64::new(0);
static MENU_EXIT: AtomicU64 = AtomicU64::new(u64::MAX);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static TYPICAL: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

pub(in crate::d3d12x) fn back_off() {
    PAUSE.fetch_max(now() + 750_000, Ordering::Relaxed);
}

pub(in crate::d3d12x) fn present() {
    let time = now();
    let previous = LAST.swap(time, Ordering::Relaxed);
    FRAMES.fetch_add(1, Ordering::Relaxed);
    if previous == 0 {
        return;
    }
    let delta = time.saturating_sub(previous);
    let typical = TYPICAL.load(Ordering::Relaxed);
    if delta > typical.saturating_mul(3) / 2 + 2_000 && typical > 0 {
        back_off();
    }
    if (1_000..=150_000).contains(&delta) {
        TYPICAL.store(
            if typical == 0 {
                delta
            } else {
                (typical * 31 + delta) / 32
            },
            Ordering::Relaxed,
        );
    }
}

pub fn frontend(in_menu: bool) {
    let start = if in_menu {
        0
    } else {
        FRAMES.load(Ordering::Relaxed).max(1)
    };
    MENU_EXIT.store(start, Ordering::Relaxed);
}

pub(super) fn phase() -> u8 {
    let frame = FRAMES.load(Ordering::Relaxed);
    match MENU_EXIT.load(Ordering::Relaxed) {
        0 => 1,
        u64::MAX if frame < 600 => 0,
        u64::MAX if frame <= 2400 => 2,
        u64::MAX => 3,
        exit if frame.saturating_sub(exit) < 1800 => 2,
        _ => 3,
    }
}

fn pressure(path: &str) -> f32 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| {
            s.split_whitespace()
                .find_map(|field| field.strip_prefix("avg10=")?.parse().ok())
        })
        .unwrap_or(0.)
}

thread_local! {
    static CHECKED:Cell<u64>=const {Cell::new(0)};
    pub(super) static BACKGROUND:Cell<bool>=const {Cell::new(false)};
}

pub(in crate::d3d12x) fn background() -> bool {
    BACKGROUND.get()
}

pub(in crate::d3d12x) fn yield_to_title() {
    loop {
        let time = now();
        if PAUSE.load(Ordering::Relaxed) <= time {
            if CHECKED.get() > time {
                return;
            }
            if super::available() >= 3 << 30
                && pressure("/proc/pressure/cpu") < 10.
                && pressure("/proc/pressure/memory") < 1.
            {
                CHECKED.set(time + 100_000);
                return;
            }
        }
        std::thread::park_timeout(Duration::from_millis(125));
    }
}

type Save = Box<dyn FnOnce() + Send>;

pub(in crate::d3d12x) fn keep_binary(save: impl FnOnce() + Send + 'static) {
    static WRITER: LazyLock<mpsc::SyncSender<Save>> = LazyLock::new(|| {
        let (tx, rx) = mpsc::sync_channel::<Save>(64);
        let _ = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "shader-save", 0, move || {
            for work in rx {
                work();
            }
        });
        tx
    });
    if let Err(mpsc::TrySendError::Full(save) | mpsc::TrySendError::Disconnected(save)) =
        WRITER.try_send(Box::new(save))
    {
        save();
    }
}
