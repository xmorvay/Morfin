//! attribute only the worker time overlapping a Present drain. the GPU may
//! still be running during preparation and driver calls. "Retire" includes
//! relay bookkeeping and scheduling, not just device execution.
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering::Relaxed},
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Other,
    Prepare,
    Driver,
    Capacity,
    Read,
    Retire,
    Lock,
}

const COUNT: usize = 7;

struct Window {
    target: u64,
    since: Instant,
}

struct Trace {
    phase: Phase,
    windows: Vec<Window>,
    totals: [Duration; COUNT],
    drains: u64,
}

impl Trace {
    const fn new() -> Self {
        Self {
            phase: Phase::Other,
            windows: Vec::new(),
            totals: [Duration::ZERO; COUNT],
            drains: 0,
        }
    }

    fn change(&mut self, next: Phase, now: Instant) -> Phase {
        let prev = std::mem::replace(&mut self.phase, next);
        for w in &mut self.windows {
            self.totals[prev as usize] += now.saturating_duration_since(w.since);
            w.since = now;
        }
        prev
    }

    fn completed(&mut self, done: u64, now: Instant) {
        if !self.windows.iter().any(|w| w.target <= done) {
            return;
        }
        self.change(self.phase, now);
        self.windows.retain(|w| w.target > done);
    }
}

// the submit line is locked at registration and completion. never acquire
// the line or a host lock while holding TRACE.
static ENABLED: AtomicBool = AtomicBool::new(false);
static TRACE: Mutex<Trace> = Mutex::new(Trace::new());

pub(super) fn configure() {
    ENABLED.store(
        std::env::var("MORFIN_QUEUE_TIMING").as_deref() == Ok("1"),
        Relaxed,
    );
}

fn trace() -> std::sync::MutexGuard<'static, Trace> {
    TRACE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn begin(target: u64) {
    if ENABLED.load(Relaxed) {
        let mut t = trace();
        t.windows.push(Window {
            target,
            since: Instant::now(),
        });
        t.drains += 1;
    }
}

pub(super) fn complete(done: u64) {
    if ENABLED.load(Relaxed) {
        let mut t = trace();
        t.completed(done, Instant::now());
    }
}

pub(crate) struct Scope(Option<Phase>);

#[inline]
pub(crate) fn enter(next: Phase) -> Scope {
    if ENABLED.load(Relaxed) && super::on_worker() {
        let mut t = trace();
        return Scope(Some(t.change(next, Instant::now())));
    }
    Scope(None)
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            let mut t = trace();
            t.change(previous, Instant::now());
        }
    }
}

pub(super) fn report(frames: f64) {
    if !ENABLED.load(Relaxed) {
        return;
    }
    let (durations, drains) = {
        let mut t = trace();
        (std::mem::take(&mut t.totals), std::mem::take(&mut t.drains))
    };
    let [other, prepare, driver, capacity, read, retire, lock] =
        durations.map(|v| v.as_secs_f64() * 1000.0 / frames);
    tracing::info!(
        "present overlap frames={frames:.0} drains={drains} ms/frame prepare={prepare:.3} driver={driver:.3} \
         capacity={capacity:.3} read={read:.3} retire={retire:.3} lock={lock:.3} other={other:.3}"
    );
}

#[test]
fn clips_nested_worker_phases_to_each_requested_prefix() {
    let mut t = Trace::new();
    let at = Instant::now();
    let ms = Duration::from_millis;
    t.change(Phase::Prepare, at);
    t.windows.push(Window {
        target: 3,
        since: at + ms(7),
    });
    let prev = t.change(Phase::Capacity, at + ms(8));
    t.windows.push(Window {
        target: 4,
        since: at + ms(9),
    });
    t.change(prev, at + ms(11));
    t.completed(2, at + ms(12));
    t.completed(3, at + ms(13));
    t.change(Phase::Driver, at + ms(15));
    t.completed(4, at + ms(16));
    t.change(Phase::Other, at + ms(20));
    assert!(t.windows.is_empty());
    assert_eq!(t.totals[Phase::Capacity as usize], ms(5));
    assert_eq!(t.totals[Phase::Prepare as usize], ms(7));
    assert_eq!(t.totals[Phase::Driver as usize], ms(1));
    assert_eq!(t.totals.iter().sum::<Duration>(), ms(13));
}
