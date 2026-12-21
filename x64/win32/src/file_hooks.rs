//! File watchers: a mod claims a file when the title opens it to read, and is then called before
//! and after every read of it. Reads of files nobody claimed never come here. A watcher's calls
//! may still begin shortly after its `unwatch` (see [`unwatch`]).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

/// A watcher of the title's file opens and reads. Its calls come from title threads and from
/// DirectStorage workers, several at once, never under a lock of the registry's. A call may begin
/// just after the watcher's [`unwatch`] returned (see there), so what its methods use must stay
/// alive for the process.
pub trait FileWatch: Send + Sync {
    /// The title opened `path` (as the title named it) to read; `len` is its length now. A
    /// nonzero token claims the file for this watcher; 0 leaves it.
    fn open(&self, path: &str, len: u64) -> u64;
    /// The last holder of a claim is gone; `token` is not used again.
    fn close(&self, token: u64);
    /// Before a read of a claimed file: how to read it, and a cookie handed to [`Self::after`].
    fn before(&self, token: u64, read: &Read<'_>) -> (Plan, u64);
    /// After the bytes are produced: `out` is the whole destination, its first `filled` bytes
    /// from the file or the decoder. None: fail the read. Some(n): n bytes served.
    fn after(
        &self,
        token: u64,
        read: &Read<'_>,
        out: &mut [u8],
        filled: usize,
        cookie: u64,
    ) -> Option<usize>;
}

/// One read of a claimed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Read<'a> {
    pub kind: ReadKind,
    pub compression: u32,
    pub offset: u64,
    pub source_size: u64,
    pub destination_size: u64,
    pub destination: u64,
    pub name: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadKind {
    DirectStorage,
    ReadFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    AsUsual,
    /// Read or decode only the first `n` bytes of the destination.
    Prefix(usize),
    /// Read nothing; the watchers fill the destination.
    Skip,
}

struct Watched {
    watcher: Arc<dyn FileWatch>,
    live: AtomicBool,
}

impl Watched {
    /// The watcher, unless it was unwatched.
    fn get(&self) -> Option<&dyn FileWatch> {
        self.live.load(Ordering::Acquire).then_some(&*self.watcher)
    }
}

struct List {
    next: u64,
    watchers: Vec<(u64, Arc<Watched>)>,
}

struct Registry {
    /// How many watchers are registered; read alone on every open.
    count: AtomicUsize,
    list: RwLock<List>,
}

static REGISTRY: Registry = Registry::new();

/// The claims on one open file, in the order their watchers registered. Shared by the file's
/// handle and the reads in flight; each claim's `close` comes when the last holder drops it.
pub struct Claims {
    held: Vec<(Arc<Watched>, u64)>,
}

const _: fn() = || {
    fn shared_across_threads<T: Send + Sync>() {}
    shared_across_threads::<Claims>();
};

impl Registry {
    const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            list: RwLock::new(List {
                next: 1,
                watchers: Vec::new(),
            }),
        }
    }

    fn list(&self) -> std::sync::RwLockReadGuard<'_, List> {
        self.list.read().unwrap_or_else(|e| e.into_inner())
    }

    fn watch(&self, watcher: Arc<dyn FileWatch>) -> u64 {
        let mut list = self.list.write().unwrap_or_else(|e| e.into_inner());
        let handle = list.next;
        list.next += 1;
        let live = AtomicBool::new(true);
        list.watchers
            .push((handle, Arc::new(Watched { watcher, live })));
        self.count.fetch_add(1, Ordering::Relaxed);
        handle
    }

    /// See [`unwatch`].
    fn unwatch(&self, handle: u64) -> bool {
        let watched = {
            let mut list = self.list.write().unwrap_or_else(|e| e.into_inner());
            let Some(at) = list.watchers.iter().position(|(h, _)| *h == handle) else {
                return false;
            };
            self.count.fetch_sub(1, Ordering::Relaxed);
            list.watchers.remove(at).1
        };
        watched.live.store(false, Ordering::Release);
        // Dropped with the lock released: the watcher's own drop may watch or unwatch.
        drop(watched);
        true
    }

    fn watching(&self) -> bool {
        self.count.load(Ordering::Relaxed) != 0
    }

    fn claim(&self, path: &str, len: u64) -> Option<Arc<Claims>> {
        if !self.watching() {
            return None;
        }
        // The watchers are called with no lock held: one may watch or unwatch from inside.
        let watchers: Vec<Arc<Watched>> = self
            .list()
            .watchers
            .iter()
            .map(|(_, w)| w.clone())
            .collect();
        let held: Vec<_> = watchers
            .into_iter()
            .filter_map(|watched| {
                let token = watched.get()?.open(path, len);
                (token != 0).then_some((watched, token))
            })
            .collect();
        (!held.is_empty()).then(|| Arc::new(Claims { held }))
    }
}

/// Registers a watcher; it is asked about every later open of a file to read, after the watchers
/// registered before it. Returns a nonzero handle.
pub fn watch(watcher: Arc<dyn FileWatch>) -> u64 {
    REGISTRY.watch(watcher)
}

/// Removes a watcher. After this returns, the watcher is asked about no new open and its claims
/// stop calling it (`close` included), except that a call whose check ran on another thread just
/// before this returned may still begin, once. So whatever the watcher's methods use must stay
/// alive after this: hold it for the process. False if `handle` names no registered watcher.
pub fn unwatch(handle: u64) -> bool {
    REGISTRY.unwatch(handle)
}

/// Whether any watcher is registered: one relaxed load.
pub(crate) fn watching() -> bool {
    REGISTRY.watching()
}

/// Asks the watchers, in registration order, whether they claim the file the title opened as
/// `path`; None if none does. With no watcher registered: one relaxed load.
pub fn claim(path: &str, len: u64) -> Option<Arc<Claims>> {
    REGISTRY.claim(path, len)
}

impl Claims {
    /// Asks the claims in order for a plan; the first that is not [`Plan::AsUsual`] is used and
    /// later claims are not asked. Returns the plan and one cookie per claim (0 if not asked).
    pub fn before(&self, read: &Read<'_>) -> (Plan, Vec<u64>) {
        let mut cookies = vec![0; self.held.len()];
        for ((watched, token), cookie) in self.held.iter().zip(&mut cookies) {
            let Some(watcher) = watched.get() else {
                continue;
            };
            let plan;
            (plan, *cookie) = watcher.before(*token, read);
            if plan != Plan::AsUsual {
                return (plan, cookies);
            }
        }
        (Plan::AsUsual, cookies)
    }

    /// Hands the read's bytes to every claim in order, each seeing the count the previous one
    /// served (the first sees `filled`). None, or a count past `out`, from any of them fails the
    /// read and ends the chain. Returns the count served.
    pub fn after(
        &self,
        read: &Read<'_>,
        out: &mut [u8],
        filled: usize,
        cookies: &[u64],
    ) -> Option<usize> {
        let mut served = filled;
        for (at, (watched, token)) in self.held.iter().enumerate() {
            let Some(watcher) = watched.get() else {
                continue;
            };
            let cookie = cookies.get(at).copied().unwrap_or(0);
            served = watcher
                .after(*token, read, out, served, cookie)
                .filter(|&n| n <= out.len())?;
        }
        Some(served)
    }
}

impl Drop for Claims {
    fn drop(&mut self) {
        for (watched, token) in &self.held {
            if let Some(watcher) = watched.get() {
                watcher.close(*token);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU64;

    /// What a test watcher's `after` does: write `byte` at `out[filled]` and serve one more, or
    /// fail the read.
    #[derive(Clone, Copy)]
    pub(crate) enum After {
        Append(u8),
        Fail,
        Overrun,
    }

    /// A watcher that logs every call into a log shared by the watchers of one test.
    pub(crate) struct Logged {
        pub(crate) name: &'static str,
        pub(crate) log: Arc<Mutex<Vec<String>>>,
        /// Claims a path starting with this. The first claim's token is this; each later claim's
        /// is 10 more than the one before.
        pub(crate) claims: (String, u64),
        /// How many claims were made.
        claimed: AtomicU64,
        pub(crate) plan: Plan,
        pub(crate) cookie: u64,
        pub(crate) after: After,
        /// Run inside `before`, after it is logged.
        pub(crate) inside_before: Option<Box<dyn Fn() + Send + Sync>>,
        /// Run when the watcher is dropped.
        pub(crate) on_drop: Option<Box<dyn Fn() + Send + Sync>>,
    }

    impl Drop for Logged {
        fn drop(&mut self) {
            if let Some(f) = &self.on_drop {
                f();
            }
        }
    }

    impl Logged {
        pub(crate) fn new(name: &'static str, log: &Arc<Mutex<Vec<String>>>, token: u64) -> Self {
            Self {
                name,
                log: log.clone(),
                claims: (String::new(), token),
                claimed: AtomicU64::new(0),
                plan: Plan::AsUsual,
                cookie: token * 100,
                after: After::Append(name.as_bytes()[0]),
                inside_before: None,
                on_drop: None,
            }
        }

        fn note(&self, line: String) {
            self.log
                .lock()
                .unwrap()
                .push(format!("{} {line}", self.name));
        }
    }

    impl FileWatch for Logged {
        fn open(&self, path: &str, len: u64) -> u64 {
            let (prefix, token) = &self.claims;
            if !path.starts_with(prefix.as_str()) {
                return 0;
            }
            self.note(format!("open {path} {len}"));
            token + 10 * self.claimed.fetch_add(1, Ordering::Relaxed)
        }

        fn close(&self, token: u64) {
            self.note(format!("close {token}"));
        }

        fn before(&self, token: u64, _read: &Read<'_>) -> (Plan, u64) {
            self.note(format!("before {token}"));
            if let Some(f) = &self.inside_before {
                f();
            }
            (self.plan, self.cookie)
        }

        fn after(
            &self,
            token: u64,
            _read: &Read<'_>,
            out: &mut [u8],
            filled: usize,
            cookie: u64,
        ) -> Option<usize> {
            self.note(format!("after {token} {filled} {cookie}"));
            match self.after {
                After::Append(byte) => {
                    out[filled] = byte;
                    Some(filled + 1)
                }
                After::Fail => None,
                After::Overrun => Some(out.len() + 1),
            }
        }
    }

    fn log() -> Arc<Mutex<Vec<String>>> {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn taken(log: &Mutex<Vec<String>>) -> Vec<String> {
        std::mem::take(&mut *log.lock().unwrap())
    }

    const READ: Read<'static> = Read {
        kind: ReadKind::ReadFile,
        compression: 0,
        offset: 0,
        source_size: 8,
        destination_size: 8,
        destination: 0,
        name: "",
    };

    #[test]
    fn no_watcher_or_only_declining_ones_claim_nothing() {
        let registry = Registry::new();
        assert!(registry.claim("G:\\a.bin", 10).is_none(), "no watcher");

        let log = log();
        let mut declines = Logged::new("a", &log, 7);
        declines.claims.0 = "H:\\".into();
        registry.watch(Arc::new(declines));
        assert!(
            registry.claim("G:\\a.bin", 10).is_none(),
            "a declining watcher"
        );
    }

    #[test]
    fn claims_follow_registration_order_and_close_once_each() {
        let registry = Registry::new();
        let log = log();
        let a = registry.watch(Arc::new(Logged::new("a", &log, 7)));
        let b = registry.watch(Arc::new(Logged::new("b", &log, 9)));
        assert!(a != 0 && b != 0 && a != b, "handles {a} and {b}");

        let first = registry.claim("G:\\a.bin", 10).expect("claimed");
        let second = registry.claim("G:\\a.bin", 10).expect("claimed");
        assert_eq!(
            taken(&log),
            [
                "a open G:\\a.bin 10",
                "b open G:\\a.bin 10",
                "a open G:\\a.bin 10",
                "b open G:\\a.bin 10"
            ]
        );
        let held = first.clone();
        drop(first);
        assert!(taken(&log).is_empty(), "a claim still held is not closed");
        drop(held);
        assert_eq!(taken(&log), ["a close 7", "b close 9"], "the first claim");
        drop(second);
        assert_eq!(
            taken(&log),
            ["a close 17", "b close 19"],
            "the second claim"
        );
    }

    #[test]
    fn the_first_plan_wins_and_after_chains() {
        use After::*;
        use Plan::*;
        /// (case, the two watchers' plans and afters, plan, cookies, calls, served, out)
        type Case = (
            &'static str,
            [(Plan, After); 2],
            Plan,
            [u64; 2],
            &'static [&'static str],
            Option<usize>,
            &'static [u8],
        );
        let cases: [Case; 6] = [
            (
                "both as usual",
                [(AsUsual, Append(b'a')), (AsUsual, Append(b'b'))],
                AsUsual,
                [100, 200],
                &[
                    "a before 1",
                    "b before 2",
                    "a after 1 2 100",
                    "b after 2 3 200",
                ],
                Some(4),
                b"..ab....",
            ),
            (
                "the first plan wins; the second is not asked",
                [(Prefix(3), Append(b'a')), (Skip, Append(b'b'))],
                Prefix(3),
                [100, 0],
                &["a before 1", "a after 1 2 100", "b after 2 3 0"],
                Some(4),
                b"..ab....",
            ),
            (
                "a later plan wins over as usual",
                [(AsUsual, Append(b'a')), (Skip, Append(b'b'))],
                Skip,
                [100, 200],
                &[
                    "a before 1",
                    "b before 2",
                    "a after 1 2 100",
                    "b after 2 3 200",
                ],
                Some(4),
                b"..ab....",
            ),
            (
                "the last after fails the read",
                [(AsUsual, Append(b'a')), (AsUsual, Fail)],
                AsUsual,
                [100, 200],
                &[
                    "a before 1",
                    "b before 2",
                    "a after 1 2 100",
                    "b after 2 3 200",
                ],
                None,
                b"..a.....",
            ),
            (
                "a failed after ends the chain",
                [(AsUsual, Fail), (AsUsual, Append(b'b'))],
                AsUsual,
                [100, 200],
                &["a before 1", "b before 2", "a after 1 2 100"],
                None,
                b"........",
            ),
            (
                "serving more than the destination fails the read",
                [(AsUsual, Overrun), (AsUsual, Append(b'b'))],
                AsUsual,
                [100, 200],
                &["a before 1", "b before 2", "a after 1 2 100"],
                None,
                b"........",
            ),
        ];
        for (case, watchers, plan, cookies, calls, served, out) in cases {
            let registry = Registry::new();
            let log = log();
            for (i, (name, (plan, after))) in ["a", "b"].into_iter().zip(watchers).enumerate() {
                let mut w = Logged::new(name, &log, i as u64 + 1);
                w.plan = plan;
                w.after = after;
                registry.watch(Arc::new(w));
            }
            let claims = registry.claim("G:\\a.bin", 8).expect("claimed");
            taken(&log);

            let (got_plan, got_cookies) = claims.before(&READ);
            let mut buf = *b"........";
            let got_served = claims.after(&READ, &mut buf, 2, &got_cookies);

            assert_eq!(
                (got_plan, got_cookies.as_slice()),
                (plan, &cookies[..]),
                "case {case}"
            );
            assert_eq!(taken(&log), calls, "case {case}");
            assert_eq!((got_served, &buf[..]), (served, out), "case {case}");
        }
    }

    #[test]
    fn unwatch_stops_every_call() {
        static REGISTRY: Registry = Registry::new();
        static SELF_HANDLE: AtomicUsize = AtomicUsize::new(0);
        let log = log();
        let mut a = Logged::new("a", &log, 1);
        // `a` unwatches itself from inside a call: no lock of the registry is held there.
        a.inside_before = Some(Box::new(|| {
            assert!(REGISTRY.unwatch(SELF_HANDLE.load(Ordering::Relaxed) as u64));
        }));
        let a = REGISTRY.watch(Arc::new(a));
        SELF_HANDLE.store(a as usize, Ordering::Relaxed);
        let b = REGISTRY.watch(Arc::new(Logged::new("b", &log, 2)));
        let claims = REGISTRY.claim("G:\\a.bin", 8).expect("claimed");
        taken(&log);

        let (_, cookies) = claims.before(&READ);
        assert_eq!(cookies, [100, 200]);
        let mut buf = *b"........";
        assert_eq!(claims.after(&READ, &mut buf, 2, &cookies), Some(3));
        assert!(!REGISTRY.unwatch(a), "a second unwatch finds nothing");
        assert!(
            REGISTRY
                .claim("G:\\b.bin", 8)
                .is_some_and(|c| c.held.len() == 1)
        );
        assert_eq!(
            taken(&log),
            [
                "a before 1",
                "b before 2",
                "b after 2 2 200",
                "b open G:\\b.bin 8",
                "b close 12"
            ],
            "after its unwatch, `a` sees no call, not even its `close`"
        );

        assert!(REGISTRY.unwatch(b));
        assert_eq!(
            claims.after(&READ, &mut buf, 3, &cookies),
            Some(3),
            "no claim left"
        );
        drop(claims);
        assert!(taken(&log).is_empty(), "no call after the last unwatch");
        assert!(REGISTRY.claim("G:\\a.bin", 8).is_none());
    }

    #[test]
    fn an_unwatched_watcher_is_dropped_with_the_registry_unlocked() {
        static REGISTRY: Registry = Registry::new();
        let log = log();
        let unlocked = Arc::new(Mutex::new(Vec::new()));
        let mut w = Logged::new("a", &log, 1);
        let seen = unlocked.clone();
        // A watcher's drop may call into a mod that watches or unwatches.
        w.on_drop = Some(Box::new(move || {
            seen.lock().unwrap().push(REGISTRY.list.try_write().is_ok());
        }));
        let handle = REGISTRY.watch(Arc::new(w));
        assert!(REGISTRY.unwatch(handle));
        assert_eq!(*unlocked.lock().unwrap(), [true]);
    }
}
