//! Screens (mod ABI v1.4): pictures the title draws by itself at a size a mod watches, such as the
//! phone's screen. Mods register here; the GPU layer asks [`finished`] what to read and paint each
//! time the title stops drawing one, and hands finished reads to [`deliver`].
//!
//! Pixels live in [`Memory`] the GPU layer makes ([`set_memory`]), so a paint is copied once, from
//! the mod into memory the card reads, and a read is handed to its mod where the card wrote it.

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// The most watchers at once.
pub const MOST_WATCHERS: usize = 64;
/// The widest and tallest screen a watcher may name: D3D12's largest 2D texture.
pub const MOST_SIDE: u32 = 16384;
/// The most bytes one read or one paint may cover: a 4096x4096 region.
pub const MOST_BYTES: usize = 64 << 20;
/// The most screens one watcher may paint on, counting every screen (0) as one.
pub const MOST_SCREENS: usize = 16;
/// Reads waiting for the thread that hands them over; a read past these is dropped.
const READS_WAITING: usize = 4;
/// A screen not read for this long past its watcher's period is forgotten.
const FORGET_AFTER: Duration = Duration::from_secs(10);

/// Bytes of pixels: memory the card copies from or into directly, or ordinary memory before the
/// GPU layer can make that.
pub trait Memory: Any + Send + Sync {
    fn bytes(&self) -> &[u8];
    fn bytes_mut(&mut self) -> &mut [u8];
}

/// Ordinary memory, for a paint made before the GPU layer can make its own.
struct Plain(Box<[u8]>);

impl Memory for Plain {
    fn bytes(&self) -> &[u8] {
        &self.0
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

/// How the GPU layer makes memory of a number of bytes, once it can.
pub type MakeMemory = fn(usize) -> Option<Box<dyn Memory>>;

static MAKE_MEMORY: OnceLock<MakeMemory> = OnceLock::new();

/// Sets how memory for pixels is made. The first call wins.
pub fn set_memory(make: MakeMemory) {
    let _ = MAKE_MEMORY.set(make);
}

/// `bytes` of memory for pixels: the GPU layer's if it can make it now, ordinary otherwise.
pub fn memory(bytes: usize) -> Box<dyn Memory> {
    MAKE_MEMORY
        .get()
        .and_then(|make| make(bytes))
        .unwrap_or_else(|| Box::new(Plain(vec![0; bytes].into_boxed_slice())))
}

/// A region of a screen, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    fn inside(self, width: u32, height: u32) -> bool {
        self.width > 0
            && self.height > 0
            && self
                .x
                .checked_add(self.width)
                .is_some_and(|right| right <= width)
            && self
                .y
                .checked_add(self.height)
                .is_some_and(|bottom| bottom <= height)
    }

    /// Bytes of its pixels in 8-bit RGBA, rows packed.
    pub fn bytes(self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    /// Whether it lies in a `width` x `height` screen and covers at most [`MOST_BYTES`].
    fn fits(self, width: u32, height: u32) -> bool {
        self.inside(width, height) && self.bytes() <= MOST_BYTES
    }
}

/// What a watcher wants of the screens of one size.
#[derive(Clone, Copy, Debug)]
pub struct Wanted {
    pub width: u32,
    pub height: u32,
    pub read: Option<Rect>,
    pub every: Duration,
}

/// The mod's side of a watcher.
pub trait ScreenWatch: Send + Sync {
    /// A read of `screen` is done: the region's rows, packed, lent for the call.
    fn read(&self, screen: u64, rgba: &[u8]);
}

/// A point of a screen and the colour it should have: each of red, green and blue within
/// `tolerance` of `colour`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub x: u32,
    pub y: u32,
    pub colour: [u8; 3],
    pub tolerance: u8,
}

/// The most points a paint's condition may check.
pub const MOST_POINTS: usize = 16;

/// How a paint is laid: over the picture by its alpha (`blend`) or in place of it, and on which
/// frames: those where at least `needed` of the points `when` have their colour (0: all).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub blend: bool,
    pub when: Box<[Point]>,
    pub needed: u32,
}

impl Style {
    /// Whether the card has to look at the picture to lay the paint: a plain one is only copied.
    pub fn looks(&self) -> bool {
        self.blend || self.needed > 0
    }
}

/// Pixels a watcher paints: the region's rows, packed, then each point's colour with its tolerance
/// in the top byte. The GPU layer may swap ordinary memory for its own, once.
pub struct Paint {
    pub rect: Rect,
    pub memory: Mutex<Box<dyn Memory>>,
    pub style: Style,
}

impl Paint {
    /// Bytes of memory a paint of `rect` with `points` points needs.
    pub fn bytes(rect: Rect, points: usize) -> usize {
        rect.bytes() + points * 4
    }

    pub fn memory(&self) -> MutexGuard<'_, Box<dyn Memory>> {
        self.memory.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Writes `points`' colours with their tolerances after a paint's pixels, as the card reads them.
pub fn write_points(after_pixels: &mut [u8], points: &[Point]) {
    for (word, point) in after_pixels.as_chunks_mut::<4>().0.iter_mut().zip(points) {
        let [r, g, b] = point.colour;
        word.copy_from_slice(&[r, g, b, point.tolerance]);
    }
}

/// A read the GPU layer is to make: the region, and whom to hand it to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    pub watcher: u64,
    pub rect: Rect,
}

/// What to do on a screen the title has finished drawing: the reads first (they see the title's
/// picture), then the paints, in order.
#[derive(Default)]
pub struct Work {
    pub reads: Vec<Read>,
    pub paints: Vec<Arc<Paint>>,
}

impl Work {
    pub fn is_empty(&self) -> bool {
        self.reads.is_empty() && self.paints.is_empty()
    }
}

struct Watcher {
    handle: u64,
    wanted: Wanted,
    watch: Arc<dyn ScreenWatch>,
    /// Shared with [`deliver`]: false once unwatched; its write lock waits for reads in flight.
    live: Arc<(AtomicBool, RwLock<()>)>,
    /// By screen; 0 is every screen of the size, painted before a screen's own.
    paints: BTreeMap<u64, Arc<Paint>>,
    last_read: HashMap<u64, Instant>,
}

static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(Vec::new());
static ANY: AtomicBool = AtomicBool::new(false);
/// The watched sizes, as [`size_key`], one to a slot and 0 in a free one. Written under the
/// watchers' lock and read without it, so a picture of a size nobody watches costs neither.
static SIZES: [AtomicU64; MOST_WATCHERS] = [const { AtomicU64::new(0) }; MOST_WATCHERS];
static NEXT: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static ON_READ_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn watchers() -> std::sync::MutexGuard<'static, Vec<Watcher>> {
    WATCHERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether any watcher is registered: the GPU layer's one check while none is.
pub fn any() -> bool {
    ANY.load(Ordering::Acquire)
}

fn size_key(width: u32, height: u32) -> u64 {
    (u64::from(width) << 32) | u64::from(height)
}

/// Whether a watcher watches pictures of `width` x `height`: the GPU layer's check before it asks
/// [`finished`] for work.
pub fn watched(width: u32, height: u32) -> bool {
    let key = size_key(width, height);
    SIZES.iter().any(|slot| slot.load(Ordering::Acquire) == key)
}

/// Registers a watcher. 0 if refused: a zero width or height, one past [`MOST_SIDE`], a read
/// region outside the size or past [`MOST_BYTES`], or [`MOST_WATCHERS`] already.
pub fn watch(wanted: Wanted, watch: Arc<dyn ScreenWatch>) -> u64 {
    let side = 1..=MOST_SIDE;
    let size_ok = side.contains(&wanted.width) && side.contains(&wanted.height);
    if !size_ok
        || wanted
            .read
            .is_some_and(|r| !r.fits(wanted.width, wanted.height))
    {
        return 0;
    }
    let mut all = watchers();
    if all.len() >= MOST_WATCHERS {
        return 0;
    }
    let handle = NEXT.fetch_add(1, Ordering::Relaxed);
    let key = size_key(wanted.width, wanted.height);
    if !watched(wanted.width, wanted.height) {
        // A free slot is left: there are fewer watchers, so fewer sizes, than slots.
        if let Some(free) = SIZES.iter().find(|slot| slot.load(Ordering::Relaxed) == 0) {
            free.store(key, Ordering::Release);
        }
    }
    all.push(Watcher {
        handle,
        wanted,
        watch,
        live: Arc::new((AtomicBool::new(true), RwLock::new(()))),
        paints: BTreeMap::new(),
        last_read: HashMap::new(),
    });
    ANY.store(true, Ordering::Release);
    handle
}

/// Removes the watcher and its paints. Once it returns no read of it is handed over, unless it is
/// called from the watcher's own read callback.
pub fn unwatch(handle: u64) -> bool {
    let removed = {
        let mut all = watchers();
        let at = all.iter().position(|w| w.handle == handle);
        let removed = at.map(|at| all.remove(at));
        if let Some(gone) = &removed {
            let key = size_key(gone.wanted.width, gone.wanted.height);
            if !all
                .iter()
                .any(|w| size_key(w.wanted.width, w.wanted.height) == key)
            {
                SIZES
                    .iter()
                    .filter(|slot| slot.load(Ordering::Relaxed) == key)
                    .for_each(|slot| slot.store(0, Ordering::Release));
            }
        }
        ANY.store(!all.is_empty(), Ordering::Release);
        removed
    };
    let Some(removed) = removed else {
        return false;
    };
    removed.live.0.store(false, Ordering::Release);
    if !ON_READ_THREAD.get() {
        drop(removed.live.1.write().unwrap_or_else(|e| e.into_inner()));
    }
    true
}

/// Whether `handle` may paint `rect` laid as `style`: it is a watcher whose size holds the region,
/// within [`MOST_BYTES`], and the points, at most [`MOST_POINTS`] of them and no more needed than
/// there are. Checked before the pixels are copied.
pub fn may_paint(handle: u64, rect: Rect, style: &Style) -> bool {
    let all = watchers();
    let Some(w) = all.iter().find(|w| w.handle == handle) else {
        return false;
    };
    let (width, height) = (w.wanted.width, w.wanted.height);
    let when_ok = style.when.len() <= MOST_POINTS
        && style.needed as usize <= style.when.len()
        && style.when.iter().all(|p| p.x < width && p.y < height);
    rect.fits(width, height) && when_ok
}

/// Sets what `handle` paints on `screen` (0: every screen of its size): `memory` at `rect`, laid as
/// `style` says, or nothing when it is `None`. False if [`may_paint`] refuses it, the memory is not
/// [`Paint::bytes`] long, or the watcher paints on [`MOST_SCREENS`] other screens already.
pub fn paint(
    handle: u64,
    screen: u64,
    rect: Rect,
    paint: Option<(Box<dyn Memory>, Style)>,
) -> bool {
    let Some((memory, style)) = paint else {
        let mut all = watchers();
        let Some(w) = all.iter_mut().find(|w| w.handle == handle) else {
            return false;
        };
        w.paints.remove(&screen);
        return true;
    };
    if !may_paint(handle, rect, &style)
        || memory.bytes().len() != Paint::bytes(rect, style.when.len())
    {
        return false;
    }
    let mut all = watchers();
    let Some(w) = all.iter_mut().find(|w| w.handle == handle) else {
        return false;
    };
    if !w.paints.contains_key(&screen) && w.paints.len() >= MOST_SCREENS {
        return false;
    }
    let paint = Paint {
        rect,
        memory: Mutex::new(memory),
        style,
    };
    w.paints.insert(screen, Arc::new(paint));
    true
}

/// The title has finished drawing `screen`, a `width` x `height` picture, at `now`: the reads that
/// are due and the paints to lay over it.
pub fn finished(width: u32, height: u32, screen: u64, now: Instant) -> Work {
    let mut work = Work::default();
    for w in watchers().iter_mut() {
        if w.wanted.width != width || w.wanted.height != height {
            continue;
        }
        if let Some(rect) = w.wanted.read {
            let forget = w.wanted.every + FORGET_AFTER;
            w.last_read
                .retain(|_, at| now.saturating_duration_since(*at) < forget);
            let due = w
                .last_read
                .get(&screen)
                .is_none_or(|at| now.saturating_duration_since(*at) >= w.wanted.every);
            if due {
                w.last_read.insert(screen, now);
                work.reads.push(Read {
                    watcher: w.handle,
                    rect,
                });
            }
        }
        let own = (screen != 0).then(|| w.paints.get(&screen)).flatten();
        work.paints
            .extend(w.paints.get(&0).into_iter().chain(own).cloned());
    }
    work
}

type Delivery = (
    Arc<dyn ScreenWatch>,
    Arc<(AtomicBool, RwLock<()>)>,
    u64,
    Box<dyn Memory>,
);

/// One thread hands every finished read to its watcher, off the title and GPU threads, with at
/// most [`READS_WAITING`] waiting.
static READS: LazyLock<Option<Mutex<SyncSender<Delivery>>>> = LazyLock::new(|| {
    let (send, receive) = mpsc::sync_channel::<Delivery>(READS_WAITING);
    let spawned = std::thread::Builder::new()
        .name("mod-screens".into())
        .spawn(move || {
            ON_READ_THREAD.set(true);
            for (watch, live, screen, rgba) in receive {
                let _reading = live.1.read().unwrap_or_else(|e| e.into_inner());
                if live.0.load(Ordering::Acquire) {
                    watch.read(screen, rgba.bytes());
                }
            }
        });
    spawned.ok().map(|_| Mutex::new(send))
});

/// A read the GPU layer made is done: hands it to its watcher, unless it was unwatched since or the
/// watchers are [`READS_WAITING`] reads behind, and the memory goes back once the watcher has it.
pub fn deliver(watcher: u64, screen: u64, rgba: Box<dyn Memory>) {
    let found = watchers()
        .iter()
        .find(|w| w.handle == watcher)
        .map(|w| (Arc::clone(&w.watch), Arc::clone(&w.live)));
    let (Some((watch, live)), Some(reads)) = (found, READS.as_ref()) else {
        return;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            watcher,
            screen,
            "screens: the first read is handed to a mod"
        )
    });
    let reads = reads.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(TrySendError::Full(_)) = reads.try_send((watch, live, screen, rgba)) {
        static BEHIND: std::sync::Once = std::sync::Once::new();
        BEHIND.call_once(|| {
            tracing::info!(
                watcher,
                "screens: a read was dropped: the mods are reads behind"
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender};

    /// The registry is process-wide: tests use sizes no other test uses.
    struct Seen(Mutex<Sender<(u64, Vec<u8>)>>);

    impl ScreenWatch for Seen {
        fn read(&self, screen: u64, rgba: &[u8]) {
            let _ = self.0.lock().unwrap().send((screen, rgba.to_vec()));
        }
    }

    fn mem(bytes: &[u8]) -> Box<dyn Memory> {
        let mut m = memory(bytes.len());
        m.bytes_mut().copy_from_slice(bytes);
        m
    }

    fn seen() -> (Arc<Seen>, Receiver<(u64, Vec<u8>)>) {
        let (send, receive) = mpsc::channel();
        (Arc::new(Seen(Mutex::new(send))), receive)
    }

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn wanted(width: u32, height: u32, read: Option<Rect>, every_ms: u64) -> Wanted {
        Wanted {
            width,
            height,
            read,
            every: Duration::from_millis(every_ms),
        }
    }

    #[test]
    fn a_size_is_watched_while_any_watcher_of_it_is() {
        let (watch, _) = seen();
        let first = super::watch(wanted(107, 5, None, 0), watch.clone());
        let second = super::watch(wanted(107, 5, None, 0), watch);
        let watching = |step: &str, want: bool| {
            assert_eq!(watched(107, 5), want, "{step}");
            assert!(!watched(5, 107), "{step}: the size turned is another");
        };
        watching("two watchers", true);
        assert!(unwatch(first));
        watching("one left", true);
        assert!(unwatch(second));
        watching("none left", false);
    }

    #[test]
    fn a_watcher_is_refused_without_a_size_or_with_a_read_outside_it() {
        let cases = [
            ("no width", wanted(0, 8, None, 0), false),
            ("no height", wanted(8, 0, None, 0), false),
            (
                "read past the right",
                wanted(8, 8, Some(rect(4, 0, 5, 1)), 0),
                false,
            ),
            (
                "read past the bottom",
                wanted(8, 8, Some(rect(0, 8, 1, 1)), 0),
                false,
            ),
            ("empty read", wanted(8, 8, Some(rect(0, 0, 0, 1)), 0), false),
            (
                "whole screen",
                wanted(8, 8, Some(rect(0, 0, 8, 8)), 0),
                true,
            ),
            ("widest", wanted(MOST_SIDE, 1, None, 0), true),
            ("too wide", wanted(MOST_SIDE + 1, 1, None, 0), false),
            ("too tall", wanted(1, MOST_SIDE + 1, None, 0), false),
            (
                "the largest read",
                wanted(4096, 4096, Some(rect(0, 0, 4096, 4096)), 0),
                true,
            ),
            (
                "a read past the largest",
                wanted(4096, 4097, Some(rect(0, 0, 4096, 4097)), 0),
                false,
            ),
            ("no read", wanted(8, 8, None, 0), true),
        ];
        for (name, wanted, accepted) in cases {
            let handle = watch(wanted, seen().0);
            assert_eq!(handle != 0, accepted, "{name}");
            if handle != 0 {
                assert!(unwatch(handle), "{name}");
            }
        }
    }

    #[test]
    fn reads_come_per_screen_at_most_once_a_period() {
        let handle = watch(wanted(101, 7, Some(rect(1, 2, 3, 4)), 100), seen().0);
        let t0 = Instant::now();
        let reads =
            |screen, at_ms| finished(101, 7, screen, t0 + Duration::from_millis(at_ms)).reads;
        let one = vec![Read {
            watcher: handle,
            rect: rect(1, 2, 3, 4),
        }];
        assert_eq!(reads(5, 0), one, "first read of screen 5");
        assert_eq!(reads(6, 10), one, "screen 6 has its own period");
        assert_eq!(reads(5, 50), vec![], "screen 5 within its period");
        assert_eq!(reads(5, 100), one, "screen 5 after its period");
        assert!(
            finished(101, 8, 5, t0 + Duration::from_secs(9)).is_empty(),
            "another size"
        );
        assert!(unwatch(handle));
        assert!(
            finished(101, 7, 5, t0 + Duration::from_secs(9)).is_empty(),
            "unwatched"
        );
    }

    #[test]
    fn paints_for_every_screen_come_before_a_screen_s_own_and_replace_earlier_ones() {
        let handle = watch(wanted(102, 7, None, 0), seen().0);
        let px = |n: u8| Some((mem(&[n; 4]), Style::default()));
        assert!(paint(handle, 0, rect(0, 0, 1, 1), px(1)));
        assert!(paint(handle, 9, rect(1, 1, 1, 1), px(2)));
        assert!(
            paint(handle, 9, rect(2, 2, 1, 1), px(3)),
            "replaces screen 9's"
        );
        assert!(
            !paint(
                handle,
                9,
                rect(101, 0, 2, 1),
                Some((mem(&[0; 8]), Style::default()))
            ),
            "outside"
        );
        assert!(!paint(handle, 9, rect(0, 0, 2, 1), px(4)), "too few pixels");

        let painted = |screen| -> Vec<(Rect, u8)> {
            let work = finished(102, 7, screen, Instant::now());
            let first = |p: &Arc<Paint>| p.memory().bytes()[0];
            work.paints.iter().map(|p| (p.rect, first(p))).collect()
        };
        assert_eq!(painted(9), [(rect(0, 0, 1, 1), 1), (rect(2, 2, 1, 1), 3)]);
        assert_eq!(
            painted(8),
            [(rect(0, 0, 1, 1), 1)],
            "another screen gets only the shared one"
        );

        assert!(paint(handle, 0, rect(0, 0, 1, 1), None), "cleared");
        assert_eq!(painted(9), [(rect(2, 2, 1, 1), 3)]);
        assert!(unwatch(handle));
        assert!(!paint(handle, 9, rect(0, 0, 1, 1), px(5)), "unknown handle");
    }

    #[test]
    fn a_paint_s_condition_is_refused_outside_the_screen_or_past_its_points() {
        let handle = watch(wanted(104, 7, None, 0), seen().0);
        let point = |x, y| Point {
            x,
            y,
            colour: [1, 2, 3],
            tolerance: 4,
        };
        let cases = [
            ("no condition", vec![], 0, true),
            ("a point in the corner", vec![point(103, 6)], 1, true),
            ("a point past the right", vec![point(104, 0)], 1, false),
            ("a point past the bottom", vec![point(0, 7)], 1, false),
            ("more needed than there are", vec![point(0, 0)], 2, false),
            (
                "as many points as allowed",
                vec![point(0, 0); MOST_POINTS],
                1,
                true,
            ),
            (
                "too many points",
                vec![point(0, 0); MOST_POINTS + 1],
                1,
                false,
            ),
        ];
        for (name, when, needed, ok) in cases {
            let style = Style {
                blend: true,
                when: when.into(),
                needed,
            };
            let rgba = mem(&vec![0; Paint::bytes(rect(0, 0, 1, 1), style.when.len())]);
            assert_eq!(
                paint(handle, 0, rect(0, 0, 1, 1), Some((rgba, style))),
                ok,
                "{name}"
            );
        }
        assert!(unwatch(handle));
    }

    #[test]
    fn a_read_reaches_its_watcher_only_while_it_is_watched() {
        let (watcher, got) = seen();
        let gone = watch(wanted(103, 7, Some(rect(0, 0, 1, 1)), 0), watcher.clone());
        let kept = watch(wanted(103, 7, Some(rect(0, 0, 1, 1)), 0), watcher);
        let wait = || got.recv_timeout(Duration::from_secs(5));
        deliver(gone, 4, mem(&[1, 2, 3, 4]));
        assert_eq!(wait(), Ok((4, vec![1, 2, 3, 4])));
        assert!(unwatch(gone));
        // One thread hands reads over in order: screen 5's arriving first means 4's never will.
        deliver(gone, 4, mem(&[5; 4]));
        deliver(kept, 5, mem(&[6; 4]));
        assert_eq!(
            wait(),
            Ok((5, vec![6; 4])),
            "the unwatched one's read is dropped"
        );
        assert!(unwatch(kept));
    }

    #[test]
    fn a_watcher_paints_on_at_most_its_number_of_screens() {
        let handle = watch(wanted(105, 7, None, 0), seen().0);
        let px = || Some((mem(&[1; 4]), Style::default()));
        for screen in 0..MOST_SCREENS as u64 {
            assert!(
                paint(handle, screen, rect(0, 0, 1, 1), px()),
                "screen {screen}"
            );
        }
        let past = MOST_SCREENS as u64;
        assert!(
            !paint(handle, past, rect(0, 0, 1, 1), px()),
            "one screen too many"
        );
        assert!(
            paint(handle, 0, rect(0, 0, 1, 1), px()),
            "a screen it paints already"
        );
        assert!(paint(handle, 1, rect(0, 0, 1, 1), None), "cleared");
        assert!(paint(handle, past, rect(0, 0, 1, 1), px()), "room again");
        assert!(unwatch(handle));
    }

    #[test]
    fn a_screen_not_read_for_a_while_is_forgotten() {
        let handle = watch(wanted(106, 7, Some(rect(0, 0, 1, 1)), 100), seen().0);
        let t0 = Instant::now();
        let reads = |screen, at: Duration| finished(106, 7, screen, t0 + at).reads.len();
        assert_eq!(reads(1, Duration::ZERO), 1);
        assert_eq!(reads(2, Duration::ZERO), 1);
        let later = Duration::from_millis(100) + FORGET_AFTER;
        assert_eq!(reads(2, later), 1, "screen 2 is read again");
        let kept = |at| {
            let all = watchers();
            let w = all.iter().find(|w| w.handle == handle).unwrap();
            w.last_read.contains_key(&at)
        };
        assert!(!kept(1), "screen 1 is forgotten");
        assert!(kept(2), "screen 2 is kept");
        assert!(unwatch(handle));
    }
}
