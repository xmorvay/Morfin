use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};

/// Maximum number of threads (caller + background workers) participating in a shared feed/scan
/// parallel dispatch.
pub const MAX_THREADS: usize = 8;

#[derive(Clone, Copy)]
struct Task {
    invoke: unsafe fn(*const (), usize),
    data: *const (),
    active: usize,
}

// SAFETY: `Task::data` points to an `F: Fn(usize) + Sync` closure on the caller's stack that stays
// live until all active workers finish and `state.task` is cleared to `None`.
unsafe impl Send for Task {}
// SAFETY: See `Send` above (`F: Sync`).
unsafe impl Sync for Task {}

struct State {
    generation: u64,
    task: Option<Task>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    done: Condvar,
    remaining: AtomicUsize,
}

struct WorkPool {
    dispatch_lock: Mutex<()>,
    threads: usize,
    shared: &'static Shared,
}

impl WorkPool {
    fn dispatch<F: Fn(usize) + Sync>(&self, active: usize, work: &F) {
        let active = active.clamp(1, self.threads);
        let active_workers = active - 1;
        if active_workers == 0 {
            work(0);
            return;
        }
        unsafe fn invoke<F: Fn(usize) + Sync>(data: *const (), tid: usize) {
            // SAFETY: `data` points to a live `&F` owned by `dispatch` until all workers return.
            let f = unsafe { &*data.cast::<F>() };
            f(tid);
        }
        let _guard = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
        let task = Task {
            invoke: invoke::<F>,
            data: (work as *const F).cast(),
            active,
        };
        self.shared.remaining.store(active_workers, Ordering::Release);
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.generation = state.generation.wrapping_add(1);
            state.task = Some(task);
            self.shared.wake.notify_all();
        }
        // Calling thread participates as `tid = 0`.
        work(0);
        for _ in 0..512 {
            if self.shared.remaining.load(Ordering::Acquire) == 0 {
                break;
            }
            std::hint::spin_loop();
        }
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while self.shared.remaining.load(Ordering::Acquire) != 0 {
            state = self.shared.done.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.task = None;
    }
}

static POOL: LazyLock<WorkPool> = LazyLock::new(|| {
    // Use at most half the host's hardware threads (capped at MAX_THREADS) so feed diffing and
    // page-table scanning share one worker pool and leave headroom for the title and compile pool.
    let max_workers = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        / 2)
        .clamp(1, MAX_THREADS)
        - 1;
    let shared: &'static Shared = Box::leak(Box::new(Shared {
        state: Mutex::new(State {
            generation: 0,
            task: None,
        }),
        wake: Condvar::new(),
        done: Condvar::new(),
        remaining: AtomicUsize::new(0),
    }));
    // Count only workers that actually spawned so `dispatch` never waits on a missing thread.
    let mut threads = 1usize;
    for wid in 0..max_workers {
        let tid = threads;
        let spawned = std::thread::Builder::new()
            .name(format!("pengvin-feed-{wid}"))
            .spawn(move || {
                let mut seen_gen = 0u64;
                loop {
                    let task = {
                        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                        while state.generation == seen_gen || state.task.is_none() {
                            state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                        seen_gen = state.generation;
                        state.task.unwrap()
                    };
                    if tid < task.active {
                        // SAFETY: `task.data` stays live until `remaining` reaches 0.
                        unsafe { (task.invoke)(task.data, tid) };
                        if shared.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                            let _state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                            shared.done.notify_one();
                        }
                    }
                }
            });
        match spawned {
            Ok(_) => threads += 1,
            Err(error) => {
                tracing::warn!(
                    wid,
                    %error,
                    "feed worker thread failed to spawn; continuing with fewer workers"
                );
            }
        }
    }
    WorkPool {
        dispatch_lock: Mutex::new(()),
        threads,
        shared,
    }
});

/// Total threads available in the shared feed/scan pool (caller + spawned background workers).
pub fn threads() -> usize {
    POOL.threads
}

/// Runs `work(tid)` across `active.clamp(1, threads())` threads (`tid = 0` on the caller,
/// `1..active` on the shared background workers), blocking until every active thread finishes.
pub fn run<F: Fn(usize) + Sync>(active: usize, work: F) {
    POOL.dispatch(active, &work);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_thread_pool_runs_inline_without_workers() {
        let shared: &'static Shared = Box::leak(Box::new(Shared {
            state: Mutex::new(State {
                generation: 0,
                task: None,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
            remaining: AtomicUsize::new(0),
        }));
        let pool = WorkPool {
            dispatch_lock: Mutex::new(()),
            threads: 1,
            shared,
        };
        let ran = AtomicUsize::new(0);
        pool.dispatch(4, &|tid| {
            assert_eq!(tid, 0);
            ran.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(ran.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn shared_pool_runs_every_active_tid_once() {
        let active = threads();
        let hits: Vec<AtomicUsize> = (0..active).map(|_| AtomicUsize::new(0)).collect();
        run(active, |tid| {
            hits[tid].fetch_add(1, Ordering::Relaxed);
        });
        for (tid, hit) in hits.iter().enumerate() {
            assert_eq!(hit.load(Ordering::Relaxed), 1, "tid {tid} did not run once");
        }
    }
}
