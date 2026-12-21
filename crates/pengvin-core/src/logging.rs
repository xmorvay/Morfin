use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Maximum queued log bytes held in memory before excess lines are dropped with a summary count
/// instead of blocking title threads on stalled disk writeback (#1898 / P193).
const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

/// Upper bound on how long [`flush`] waits for the writer thread to drain before returning.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

struct QueueState {
    pending: Vec<u8>,
    dropped_lines: u64,
    writing: bool,
    started: bool,
    closed: bool,
}

struct AsyncLogInner {
    max_pending: usize,
    state: Mutex<QueueState>,
    /// Dedicated sink lock held by `worker_loop` during writes and by post-shutdown / fallback
    /// direct writers so concurrent threads never race and drop a line.
    sink: Mutex<Box<dyn Write + Send>>,
    work_cv: Condvar,
    drained_cv: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
    has_pending: AtomicBool,
    pending_bytes: AtomicUsize,
    started_flag: AtomicBool,
    /// Whether the writer thread may start. Until it may, lines are written on the calling thread,
    /// so a process that must stay single-threaded (to `unshare` its network) can still log.
    may_start: AtomicBool,
}

impl AsyncLogInner {
    #[cfg(test)]
    fn new(sink: Box<dyn Write + Send>, max_pending: usize) -> Arc<Self> {
        Self::with_start(sink, max_pending, true)
    }

    fn with_start(sink: Box<dyn Write + Send>, max_pending: usize, may_start: bool) -> Arc<Self> {
        Arc::new(Self {
            max_pending,
            state: Mutex::new(QueueState {
                pending: Vec::new(),
                dropped_lines: 0,
                writing: false,
                started: false,
                closed: false,
            }),
            sink: Mutex::new(sink),
            work_cv: Condvar::new(),
            drained_cv: Condvar::new(),
            handle: Mutex::new(None),
            has_pending: AtomicBool::new(false),
            pending_bytes: AtomicUsize::new(0),
            started_flag: AtomicBool::new(false),
            may_start: AtomicBool::new(may_start),
        })
    }

    fn ensure_worker(self: &Arc<Self>) {
        if self.started_flag.load(Ordering::Acquire) {
            return;
        }
        let mut handle_guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if self.started_flag.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || st.started {
                self.started_flag.store(true, Ordering::Release);
                return;
            }
            st.started = true;
        }
        let worker_inner = Arc::clone(self);
        match thread::Builder::new()
            .name("pengvin-log".into())
            .spawn(move || worker_loop(worker_inner))
        {
            Ok(jh) => {
                *handle_guard = Some(jh);
            }
            Err(_) => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.closed = true;
                st.started = false;
                self.has_pending.store(false, Ordering::Release);
                self.pending_bytes.store(0, Ordering::Release);
            }
        }
        self.started_flag.store(true, Ordering::Release);
    }

    fn enqueue(self: &Arc<Self>, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if !self.may_start.load(Ordering::Acquire) {
            let mut sink = self.sink.lock().unwrap_or_else(|e| e.into_inner());
            let _ = sink.write_all(bytes);
            let _ = sink.flush();
            return;
        }
        self.ensure_worker();
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed {
            drop(st);
            let mut sink = self.sink.lock().unwrap_or_else(|e| e.into_inner());
            let _ = sink.write_all(bytes);
            let _ = sink.flush();
            return;
        }
        if st.pending.len().saturating_add(bytes.len()) <= self.max_pending {
            st.pending.extend_from_slice(bytes);
            self.pending_bytes.fetch_add(bytes.len(), Ordering::Release);
        } else {
            st.dropped_lines = st.dropped_lines.saturating_add(1);
        }
        self.has_pending.store(true, Ordering::Release);
        self.work_cv.notify_one();
    }

    fn flush(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.started {
            return;
        }
        while !st.pending.is_empty() || st.dropped_lines != 0 || st.writing {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let (next, res) = self
                .drained_cv
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = next;
            if res.timed_out() {
                break;
            }
        }
    }

    fn shutdown(&self) {
        let handle = {
            let mut h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            self.started_flag.store(true, Ordering::Release);
            self.work_cv.notify_all();
            drop(st);
            h.take()
        };
        if let Some(jh) = handle {
            let _ = jh.join();
        }
    }
}

fn worker_loop(inner: Arc<AsyncLogInner>) {
    let mut batch = Vec::new();
    loop {
        let dropped;
        {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.pending.is_empty() && st.dropped_lines == 0 && !st.closed {
                inner.has_pending.store(false, Ordering::Release);
                inner.drained_cv.notify_all();
                st = inner.work_cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if st.pending.is_empty() && st.dropped_lines == 0 && st.closed {
                st.writing = false;
                inner.has_pending.store(false, Ordering::Release);
                inner.drained_cv.notify_all();
                return;
            }
            std::mem::swap(&mut batch, &mut st.pending);
            dropped = std::mem::take(&mut st.dropped_lines);
            st.writing = true;
        }

        // Write completely outside the queue mutex so caller threads never wait on disk writeback.
        let batch_len = batch.len();
        {
            let mut sink = inner.sink.lock().unwrap_or_else(|e| e.into_inner());
            if !batch.is_empty() {
                let _ = sink.write_all(&batch);
                batch.clear();
            }
            if dropped > 0 {
                let _ = writeln!(sink, "pengvin: async log queue full; dropped {dropped} lines");
            }
            let _ = sink.flush();
        }
        if batch_len > 0 {
            inner.pending_bytes.fetch_sub(batch_len, Ordering::Release);
        }

        {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.writing = false;
            if st.pending.is_empty() && st.dropped_lines == 0 {
                inner.has_pending.store(false, Ordering::Release);
                inner.drained_cv.notify_all();
            }
        }
    }
}

/// Per-event line buffer passed to `tracing_subscriber::fmt`: formats in memory and hands the
/// completed line to [`AsyncLogInner`] on drop without touching disk on the caller thread.
struct LineWriter {
    inner: Arc<AsyncLogInner>,
    buf: Vec<u8>,
}

impl Write for LineWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for LineWriter {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            self.inner.enqueue(&self.buf);
        }
    }
}

#[derive(Clone)]
struct AsyncMakeWriter(Arc<AsyncLogInner>);

impl<'a> MakeWriter<'a> for AsyncMakeWriter {
    type Writer = LineWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LineWriter {
            inner: Arc::clone(&self.0),
            buf: Vec::with_capacity(256),
        }
    }
}

static GLOBAL: OnceLock<Arc<AsyncLogInner>> = OnceLock::new();

fn global_logger() -> &'static Arc<AsyncLogInner> {
    GLOBAL.get_or_init(|| AsyncLogInner::with_start(Box::new(io::stderr()), MAX_PENDING_BYTES, false))
}

/// Drains and stops the background log writer when dropped at process exit.
pub struct Guard {
    active: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.active {
            global_logger().shutdown();
        }
    }
}

/// Installs the global tracing subscriber. Lines are written on the calling thread until
/// [`start_writer`] starts the `pengvin-log` thread, so a process can still `unshare` its network
/// (which needs a single thread) after logging.
///
/// Call [`start_writer`] from the main thread, so `pengvin-log` inherits the default process CPU
/// affinity and signal mask rather than a pinned title thread's. Because
/// `tracing` lines are flushed asynchronously on `pengvin-log` while direct `println!`/`eprintln!`
/// calls write synchronously, relative ordering between the two is not strictly interleaved unless
/// [`flush`] is called.
///
/// The returned [`Guard`] drains pending log lines when dropped; panics also flush pending lines
/// before printing the panic message.
pub fn init() -> Guard {
    let inner = Arc::clone(global_logger());
    let installed = tracing_subscriber::registry()
        .with(LevelFilter::INFO)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_writer(AsyncMakeWriter(Arc::clone(&inner))),
        )
        .try_init()
        .is_ok();
    if installed {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            flush();
            prev(info);
        }));
    }
    Guard { active: installed }
}

/// Starts the `pengvin-log` thread; from then on lines are queued and title threads no longer
/// wait on the disk to log. A process that isolates its network calls this after it has.
pub fn start_writer() {
    let inner = global_logger();
    inner.may_start.store(true, Ordering::Release);
    inner.ensure_worker();
}

/// Waits briefly for all queued log lines to be written to stderr.
///
/// Registered with `pengvin_linux::sys::register_exit_flush` so `exit_now`, `abort_now`, `exec`,
/// and `std::process::exit` (via `atexit`) drain queued lines automatically.
pub fn flush() {
    if let Some(inner) = GLOBAL.get() {
        inner.flush(FLUSH_TIMEOUT);
    }
}

/// Async-signal-safe indicator that queued or in-flight log lines have not finished draining yet.
///
/// Crash handlers can poll this flag briefly without taking any lock so pre-crash log lines reach
/// stderr before the crash dump is emitted.
pub fn pending_flag() -> &'static AtomicBool {
    &global_logger().has_pending
}

/// Async-signal-safe byte count of log lines currently queued or being written to stderr.
pub fn pending_bytes() -> &'static AtomicUsize {
    &global_logger().pending_bytes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub level: Option<Level>,
    pub text: String,
}

/// The bytes without their colour codes (`ESC [ ... final byte`, or `ESC` and the next character).
/// A code cut off by the end of the input or of a line is dropped; the line end is always kept.
/// Every other byte is kept as it is.
pub fn without_codes(raw: &[u8]) -> Cow<'_, [u8]> {
    let Some(first) = raw.iter().position(|&byte| byte == 0x1b) else {
        return Cow::Borrowed(raw);
    };
    let mut kept = Vec::with_capacity(raw.len());
    kept.extend_from_slice(&raw[..first]);
    let mut bytes = raw[first..].iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        if byte != 0x1b {
            kept.push(byte);
        } else if bytes.next_if_eq(&b'[').is_some() {
            while let Some(byte) = bytes.next_if(|byte| !matches!(byte, b'\n' | b'\r')) {
                if (0x40..=0x7e).contains(&byte) {
                    break;
                }
            }
        } else if bytes.next_if(|byte| !matches!(byte, b'\n' | b'\r')).is_some() {
            while bytes.next_if(|byte| byte & 0xc0 == 0x80).is_some() {}
        }
    }
    Cow::Owned(kept)
}

fn plain(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    for c in String::from_utf8_lossy(&without_codes(raw.as_bytes())).chars() {
        match c {
            '\t' => text.push_str("    "),
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    text
}

pub fn line(raw: &str) -> Line {
    let text = plain(raw);
    let mut words = text.split_whitespace();
    let stamped = words.next().is_some_and(|stamp| {
        stamp.len() >= 20 && stamp.ends_with('Z') && stamp.as_bytes()[10] == b'T' && stamp.is_char_boundary(10)
    });
    let level = stamped
        .then(|| match words.next()? {
            "ERROR" => Some(Level::Error),
            "WARN" => Some(Level::Warn),
            "INFO" => Some(Level::Info),
            "DEBUG" => Some(Level::Debug),
            "TRACE" => Some(Level::Trace),
            _ => None,
        })
        .flatten();
    Line { level, text }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct GatedSink {
        gate: Arc<(Mutex<GateState>, Condvar)>,
        output: Arc<Mutex<Vec<u8>>>,
    }

    struct GateState {
        blocked: bool,
        entered_write: bool,
    }

    impl Write for GatedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let (mu, cv) = &*self.gate;
            let mut st = mu.lock().unwrap();
            st.entered_write = true;
            cv.notify_all();
            while st.blocked {
                st = cv.wait(st).unwrap();
            }
            drop(st);
            self.output.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct GatedHarness {
        log: Arc<AsyncLogInner>,
        gate: Arc<(Mutex<GateState>, Condvar)>,
        output: Arc<Mutex<Vec<u8>>>,
    }

    fn make_gated_log(max_pending: usize) -> GatedHarness {
        let gate = Arc::new((
            Mutex::new(GateState {
                blocked: true,
                entered_write: false,
            }),
            Condvar::new(),
        ));
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = GatedSink {
            gate: Arc::clone(&gate),
            output: Arc::clone(&output),
        };
        GatedHarness {
            log: AsyncLogInner::new(Box::new(sink), max_pending),
            gate,
            output,
        }
    }

    fn wait_until_writer_stalled(gate: &(Mutex<GateState>, Condvar)) {
        let (mu, cv) = gate;
        let mut st = mu.lock().unwrap();
        while !st.entered_write {
            st = cv.wait(st).unwrap();
        }
    }

    fn release_sink(gate: &(Mutex<GateState>, Condvar)) {
        let (mu, cv) = gate;
        let mut st = mu.lock().unwrap();
        st.blocked = false;
        cv.notify_all();
    }

    #[test]
    fn lines_before_the_writer_may_start_are_written_in_place_without_a_thread() {
        // Arrange: a logger that may not start its thread yet, as a process that still has to
        // `unshare` its network (which needs a single thread).
        let output = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let log = AsyncLogInner::with_start(Box::new(Sink(Arc::clone(&output))), 4096, false);

        // Act
        log.enqueue(b"before\n");

        // Assert: written by the time the call returns, and no writer thread exists.
        assert_eq!(output.lock().unwrap().as_slice(), b"before\n");
        assert!(log.handle.lock().unwrap().is_none(), "a thread started before it was allowed");

        // Once allowed, lines are queued on the writer thread.
        log.may_start.store(true, Ordering::Release);
        log.enqueue(b"after\n");
        assert!(log.handle.lock().unwrap().is_some());
        log.shutdown();
        assert_eq!(output.lock().unwrap().as_slice(), b"before\nafter\n");
    }

    #[test]
    fn caller_enqueue_returns_without_waiting_on_stalled_disk_sink() {
        let GatedHarness { log, gate, output } = make_gated_log(4096);
        let maker = AsyncMakeWriter(Arc::clone(&log));

        // First line wakes the writer thread and stalls it inside `GatedSink::write`.
        {
            let mut w = maker.make_writer();
            w.write_all(b"first\n").unwrap();
        }
        wait_until_writer_stalled(&gate);
        assert!(log.has_pending.load(Ordering::Acquire));

        // While the sink is stalled, subsequent caller writes return immediately without blocking.
        {
            let mut w = maker.make_writer();
            w.write_all(b"second\n").unwrap();
        }
        {
            let mut w = maker.make_writer();
            w.write_all(b"third\n").unwrap();
        }

        // Nothing has reached the stalled sink yet.
        assert!(output.lock().unwrap().is_empty());

        release_sink(&gate);
        log.flush(Duration::from_secs(2));
        assert!(!log.has_pending.load(Ordering::Acquire));
        log.shutdown();

        let written = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert_eq!(written, "first\nsecond\nthird\n");
    }

    #[test]
    fn bounded_queue_drops_overflow_lines_and_emits_drop_summary_when_drained() {
        let GatedHarness { log, gate, output } = make_gated_log(16);
        let maker = AsyncMakeWriter(Arc::clone(&log));

        // Stall writer on the first line so pending buffer starts empty.
        {
            let mut w = maker.make_writer();
            w.write_all(b"first\n").unwrap();
        }
        wait_until_writer_stalled(&gate);

        // Next 10-byte line fits inside the 16-byte queue; the three 10-byte lines after overflow.
        for msg in [b"kept-line\n", b"drop-one!\n", b"drop-two!\n", b"drop-333!\n"] {
            let mut w = maker.make_writer();
            w.write_all(msg).unwrap();
        }

        release_sink(&gate);
        log.shutdown();

        let written = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert_eq!(
            written,
            "first\nkept-line\npengvin: async log queue full; dropped 3 lines\n"
        );
    }

    #[test]
    fn shutdown_without_writes_and_post_shutdown_writes_fall_back_cleanly() {
        let output = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct VecSink(Arc<Mutex<Vec<u8>>>);
        impl Write for VecSink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let log = AsyncLogInner::new(Box::new(VecSink(Arc::clone(&output))), 1024);
        assert!(!log.has_pending.load(Ordering::Acquire));
        log.flush(Duration::from_millis(50));
        log.shutdown();

        // Late writes after shutdown still write directly without dropping or hanging.
        log.enqueue(b"late\n");
        let written = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert_eq!(written, "late\n");
        assert_eq!(log.pending_bytes.load(Ordering::Acquire), 0);
    }

    #[test]
    fn concurrent_post_shutdown_writes_never_drop_lines() {
        let GatedHarness { log, gate, output } = make_gated_log(1024);
        log.shutdown();

        // Thread A enters the gated direct fallback write and blocks inside `GatedSink::write`.
        let log_a = Arc::clone(&log);
        let t_a = thread::spawn(move || log_a.enqueue(b"from-a\n"));
        wait_until_writer_stalled(&gate);

        // Thread B logs concurrently while Thread A holds the sink; neither line may vanish.
        let log_b = Arc::clone(&log);
        let t_b = thread::spawn(move || log_b.enqueue(b"from-b\n"));

        release_sink(&gate);
        t_a.join().unwrap();
        t_b.join().unwrap();

        let written = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        let mut lines: Vec<&str> = written.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, vec!["from-a", "from-b"]);
    }

    #[test]
    fn without_codes_leaves_the_text_and_drops_every_code() {
        // How the fmt layer writes a field: name, "=" and value each in their own code.
        let field = b"\x1b[2m2026-12-10T19:09:12.000000Z\x1b[0m \x1b[32m INFO\x1b[0m \
            \x1b[2mpengvin_core\x1b[0m\x1b[2m:\x1b[0m census \
            \x1b[3mcensus_ms\x1b[0m\x1b[2m=\x1b[0m0";
        let cases: [(&str, &[u8], &[u8]); 10] = [
            (
                "field style",
                field,
                b"2026-12-10T19:09:12.000000Z  INFO pengvin_core: census census_ms=0",
            ),
            ("plain", b"INFO a\tb \xc3\xa9 \xff\n", b"INFO a\tb \xc3\xa9 \xff\n"),
            ("several parameters", b"a\x1b[1;38;5;208mb\x1b[0mc", b"abc"),
            ("ends inside a code", b"text\x1b[38;5", b"text"),
            ("ends on the escape byte", b"text\x1b", b"text"),
            ("empty", b"", b""),
            ("escape before a line end", b"a\x1b\nb\n", b"a\nb\n"),
            ("code cut by a line end", b"a\x1b[38;5\nb\n", b"a\nb\n"),
            ("code cut by a carriage return", b"a\x1b[38;5\r\nb\n", b"a\r\nb\n"),
            ("escape before a carriage return", b"a\x1b\r\nb\n", b"a\r\nb\n"),
        ];
        for (name, raw, want) in cases {
            let got = without_codes(raw);
            assert!(!got.contains(&0x1b), "case {name}: an escape byte is left");
            assert_eq!(&*got, want, "case {name}");
        }
    }

    #[test]
    fn plain_text_of_a_line_still_loses_codes_tabs_and_control_bytes() {
        let line = line("\x1b[31mred\x1b[0m\tone\x07 \x1bXtwo \x1b[7é");
        assert_eq!(line.text, "red    one two ");
    }
}
