//! Native ABI v1 file watcher bridge between [`pengvin_mod::events::FileWatcher`] and
//! `pengvin_win32::file_hooks`.

use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::LazyLock;
use std::sync::{Arc, Mutex};

use pengvin_mod::events::{
    FileWatcher, PATH_DSTORAGE, PATH_READFILE, PLAN_PREFIX, PLAN_SKIP, ReadInfo,
};
use pengvin_win32::file_hooks::{self, FileWatch, Plan, Read, ReadKind};

/// A mod's watcher, copied out of the mod's table at `watch`. The registry and every claim hold
/// it; nothing beyond the `Arc` is freed when it is unwatched.
struct Ffi {
    w: FileWatcher,
    user: usize,
}

/// The read as the mod sees it; `name` points into `read` and is valid only while it lives.
fn info(read: &Read<'_>) -> ReadInfo {
    ReadInfo {
        size: size_of::<ReadInfo>() as u32,
        path_kind: match read.kind {
            ReadKind::DirectStorage => PATH_DSTORAGE,
            ReadKind::ReadFile => PATH_READFILE,
        },
        compression: read.compression,
        offset: read.offset,
        source_size: read.source_size,
        destination_size: read.destination_size,
        destination: read.destination,
        name: read.name.as_ptr(),
        name_len: read.name.len(),
    }
}

// The callbacks' thread safety and their not unwinding are the mod's side of the table's contract.
impl FileWatch for Ffi {
    fn open(&self, path: &str, len: u64) -> u64 {
        let Some(on_open) = self.w.on_open else {
            return 0;
        };
        // SAFETY: the path is lent for this call only.
        unsafe { on_open(self.user, path.as_ptr(), path.len(), len) }
    }

    fn close(&self, token: u64) {
        if let Some(on_close) = self.w.on_close {
            // SAFETY: `user` is mod-owned and valid for the watcher's lifetime.
            unsafe { on_close(self.user, token) };
        }
    }

    fn before(&self, token: u64, read: &Read<'_>) -> (Plan, u64) {
        let Some(before_read) = self.w.before_read else {
            return (Plan::AsUsual, 0);
        };
        let info = info(read);
        // SAFETY: `info` and the name it points at are lent for this call only.
        let plan = unsafe { before_read(self.user, token, &info) };
        let kind = match plan.kind {
            PLAN_PREFIX => Plan::Prefix(plan.len as usize),
            PLAN_SKIP => Plan::Skip,
            // PLAN_AS_USUAL, and kinds this host does not know.
            _ => Plan::AsUsual,
        };
        (kind, plan.cookie)
    }

    fn after(
        &self,
        token: u64,
        read: &Read<'_>,
        out: &mut [u8],
        filled: usize,
        cookie: u64,
    ) -> Option<usize> {
        let Some(after_read) = self.w.after_read else {
            return Some(filled);
        };
        let info = info(read);
        // SAFETY: `info`, its name and `out` are lent for this call only; `out` is writable for
        // its length.
        let served = unsafe {
            after_read(
                self.user,
                token,
                &info,
                out.as_mut_ptr(),
                out.len(),
                filled,
                cookie,
            )
        };
        // A negative count fails the read; the registry refuses one past `out`.
        usize::try_from(served).ok()
    }
}

// A grown `FileWatcher` needs a read of only the fields a mod's `size` covers.
const _: () = assert!(size_of::<FileWatcher>() == FileWatcher::SIZE_V1 as usize);

unsafe fn copy_watcher(watcher: *const FileWatcher) -> Option<FileWatcher> {
    if watcher.is_null() {
        return None;
    }
    // SAFETY: the mod lends a table that starts with its `size`, for this call only.
    let size = unsafe { watcher.cast::<u32>().read_unaligned() };
    if size < FileWatcher::SIZE_V1 {
        return None;
    }
    // SAFETY: `size` says the ABI v1 fields are present; they are copied before returning.
    Some(unsafe { watcher.read_unaligned() })
}

/// Per-mod tracker for active file watcher handles, enforcing ownership on `unwatch` and
/// cleaning up all handles on shutdown via [`Self::unwatch_all`].
pub(crate) struct Watchers {
    closed: AtomicBool,
    handles: Mutex<Vec<u64>>,
}

impl Default for Watchers {
    fn default() -> Self {
        Self::new()
    }
}

impl Watchers {
    pub(crate) fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            handles: Mutex::new(Vec::new()),
        }
    }

    /// Registers a watcher owned by this tracker. Returns `0` if closed, null, or undersized.
    ///
    /// # Safety
    /// If non-null, `watcher` must be readable for at least its leading `size` field, and when
    /// `size >= FileWatcher::SIZE_V1`, for all ABI v1 fields.
    pub(crate) unsafe fn watch(&self, watcher: *const FileWatcher, user: usize) -> u64 {
        let Some(w) = (unsafe { copy_watcher(watcher) }) else {
            return 0;
        };
        if self.closed.load(Ordering::Acquire) {
            return 0;
        }
        let mut handles = self.handles.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return 0;
        }
        let handle = file_hooks::watch(Arc::new(Ffi { w, user }));
        if handle != 0 {
            handles.push(handle);
        }
        handle
    }

    /// Unregisters `handle` if owned by this tracker.
    pub(crate) fn unwatch(&self, handle: u64) -> bool {
        if handle == 0 {
            return false;
        }
        {
            let mut handles = self.handles.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pos) = handles.iter().position(|&h| h == handle) else {
                return false;
            };
            handles.swap_remove(pos);
        }
        file_hooks::unwatch(handle)
    }

    /// Closes this tracker and unregisters every watcher it owns.
    pub(crate) fn unwatch_all(&self) {
        self.closed.store(true, Ordering::Release);
        let drained = std::mem::take(&mut *self.handles.lock().unwrap_or_else(|e| e.into_inner()));
        for handle in drained {
            file_hooks::unwatch(handle);
        }
    }
}

#[cfg(test)]
static GLOBAL_HANDLES: LazyLock<Mutex<Vec<u64>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Registers a copy of the mod's watcher. Returns `0` if `watcher` is null or its `size` is
/// below [`FileWatcher::SIZE_V1`]; a larger `size` from a newer mod is accepted and only the
/// ABI v1 fields are read.
#[cfg(test)]
pub(super) unsafe extern "C" fn watch(
    _ctx: usize,
    watcher: *const FileWatcher,
    user: usize,
) -> u64 {
    let Some(w) = (unsafe { copy_watcher(watcher) }) else {
        return 0;
    };
    let handle = file_hooks::watch(Arc::new(Ffi { w, user }));
    if handle != 0 {
        GLOBAL_HANDLES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handle);
    }
    handle
}

#[cfg(test)]
pub(super) extern "C" fn unwatch(_ctx: usize, handle: u64) -> bool {
    if handle == 0 {
        return false;
    }
    let mut handles = GLOBAL_HANDLES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = handles.iter().position(|&h| h == handle) {
        handles.swap_remove(pos);
    }
    drop(handles);
    file_hooks::unwatch(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_mod::events::{PLAN_AS_USUAL, ReadPlan};
    use pengvin_win32::fs::{
        CreateFileW, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE, OPEN_EXISTING, ReadFile,
    };
    use std::path::Path;
    use std::sync::atomic::AtomicU64;

    const TOKEN: u64 = 7;
    const COOKIE: u64 = 42;

    /// (path kind, offset, source size, destination, out len, filled, token, cookie) per
    /// `after_read`.
    type ReadRecord = (u32, u64, u64, u64, usize, usize, u64, u64);

    /// What a test watcher's `user` points at. Leaked: a watcher's calls may begin just after
    /// its `unwatch`, so what they use lives for the process.
    struct Probe {
        path: String,
        reads: Mutex<Vec<ReadRecord>>,
        closed: AtomicU64,
    }

    fn probe(path: &Path) -> &'static Probe {
        Box::leak(Box::new(Probe {
            path: path.to_str().unwrap().into(),
            reads: Mutex::default(),
            closed: AtomicU64::new(0),
        }))
    }

    /// # Safety
    /// `user` is a `&'static Probe`.
    unsafe fn probe_of(user: usize) -> &'static Probe {
        // SAFETY: caller's promise.
        unsafe { &*(user as *const Probe) }
    }

    unsafe extern "C" fn claim_own(user: usize, path: *const u8, len: usize, _size: u64) -> u64 {
        // SAFETY: the host lends the path for this call; `user` is a leaked Probe.
        let path = unsafe { std::slice::from_raw_parts(path, len) };
        u64::from(path == unsafe { probe_of(user) }.path.as_bytes()) * TOKEN
    }

    unsafe extern "C" fn note_close(user: usize, token: u64) {
        // SAFETY: `user` is a leaked Probe.
        unsafe { probe_of(user) }
            .closed
            .store(token, Ordering::Relaxed);
    }

    unsafe extern "C" fn plan_with_cookie(
        _user: usize,
        _token: u64,
        _info: *const ReadInfo,
    ) -> ReadPlan {
        ReadPlan {
            kind: PLAN_AS_USUAL,
            len: 0,
            cookie: COOKIE,
        }
    }

    /// Writes 0xAA over the first byte, if there is one, notes the read, serves what was filled.
    unsafe extern "C" fn mark(
        user: usize,
        token: u64,
        info: *const ReadInfo,
        out: *mut u8,
        out_len: usize,
        filled: usize,
        cookie: u64,
    ) -> i64 {
        // SAFETY: the host lends `info` and `out` for this call.
        let info = unsafe { &*info };
        if out_len > 0 {
            // SAFETY: `out` is writable for `out_len` bytes.
            unsafe { *out = 0xAA };
        }
        let read = (
            info.path_kind,
            info.offset,
            info.source_size,
            info.destination,
            out_len,
            filled,
            token,
            cookie,
        );
        // SAFETY: `user` is a leaked Probe.
        unsafe { probe_of(user) }.reads.lock().unwrap().push(read);
        filled as i64
    }

    unsafe extern "C" fn fail(
        _: usize,
        _: u64,
        _: *const ReadInfo,
        _: *mut u8,
        _: usize,
        _: usize,
        _: u64,
    ) -> i64 {
        -1
    }

    unsafe extern "C" fn overrun(
        _: usize,
        _: u64,
        _: *const ReadInfo,
        _: *mut u8,
        out_len: usize,
        _: usize,
        _: u64,
    ) -> i64 {
        out_len as i64 + 1
    }

    fn watcher() -> FileWatcher {
        FileWatcher::default()
    }

    /// A watch through the table, unwatched through it on drop so a failed assertion leaves the
    /// global registry clean.
    struct Watching(u64);

    impl Drop for Watching {
        fn drop(&mut self) {
            unwatch(0, self.0);
        }
    }

    /// A 32-byte file holding 0, 1, ..., 31.
    fn data_file(dir: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, (0..32).collect::<Vec<u8>>()).unwrap();
        path
    }

    /// Opens `path` to read as the title would.
    fn open(path: &Path) -> HANDLE {
        let wide: Vec<u16> = path.to_str().unwrap().encode_utf16().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(h, INVALID_HANDLE_VALUE);
        h
    }

    /// Reads 8 bytes at the file position: (succeeded, count, bytes).
    fn read_8(h: HANDLE) -> (bool, u32, [u8; 8]) {
        let mut buf = [0u8; 8];
        let mut n = 0u32;
        // SAFETY: `buf` is writable for its length; `n` is a live local.
        let ok = unsafe { ReadFile(h, buf.as_mut_ptr().cast(), 8, &mut n, std::ptr::null_mut()) };
        (ok != 0, n, buf)
    }

    fn close(h: HANDLE) {
        assert_eq!(pengvin_win32::sync::CloseHandle(h), 1);
    }

    #[test]
    fn an_ffi_watcher_reaches_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let path = data_file(&dir, "reached.bin");
        let probe = probe(&path);
        let w = FileWatcher {
            on_open: Some(claim_own),
            on_close: Some(note_close),
            before_read: Some(plan_with_cookie),
            after_read: Some(mark),
            ..watcher()
        };
        // SAFETY: `w` is a live FileWatcher; `user` is a leaked Probe.
        let handle = unsafe { watch(0, &w, std::ptr::from_ref(probe) as usize) };
        assert_ne!(handle, 0, "an ABI v1 watcher is accepted");
        let _watching = Watching(handle);

        let h = open(&path);
        let (ok, n, bytes) = read_8(h);
        assert!(ok);
        assert_eq!((n, bytes), (8, [0xAA, 1, 2, 3, 4, 5, 6, 7]));
        let reads = probe.reads.lock().unwrap().clone();
        assert_eq!(reads.len(), 1);
        let (kind, offset, source_size, destination, out_len, filled, token, cookie) = reads[0];
        assert_eq!(
            (kind, offset, source_size, out_len, filled, token, cookie),
            (PATH_READFILE, 0, 8, 8, 8, TOKEN, COOKIE)
        );
        assert_ne!(destination, 0, "ReadFile's buffer is the destination");
        assert_eq!(probe.closed.load(Ordering::Relaxed), 0);
        close(h);
        assert_eq!(
            probe.closed.load(Ordering::Relaxed),
            TOKEN,
            "the claim's close"
        );
    }

    #[test]
    fn a_read_and_a_plan_cross_the_table_field_by_field() {
        type Seen = (u32, u32, u32, u64, u64, u64, u64, String);
        struct Asked {
            plan: ReadPlan,
            seen: Mutex<Option<Seen>>,
        }
        unsafe extern "C" fn plan_at(user: usize, _: u64, info: *const ReadInfo) -> ReadPlan {
            // SAFETY: `user` points at a live Asked; the host lends `info` and its name.
            let (asked, i) = unsafe { (&*(user as *const Asked), &*info) };
            let name = unsafe { std::slice::from_raw_parts(i.name, i.name_len) };
            *asked.seen.lock().unwrap() = Some((
                i.size,
                i.path_kind,
                i.compression,
                i.offset,
                i.source_size,
                i.destination_size,
                i.destination,
                String::from_utf8(name.to_vec()).unwrap(),
            ));
            asked.plan
        }
        let read = Read {
            kind: ReadKind::DirectStorage,
            compression: 3,
            offset: 5,
            source_size: 16,
            destination_size: 64,
            destination: 0x1000,
            name: "a request",
        };
        let seen: Seen = (64, PATH_DSTORAGE, 3, 5, 16, 64, 0x1000, "a request".into());
        let cases = [
            ("as usual", PLAN_AS_USUAL, Plan::AsUsual),
            ("prefix", PLAN_PREFIX, Plan::Prefix(12)),
            ("skip", PLAN_SKIP, Plan::Skip),
            ("an unknown kind reads as usual", 9, Plan::AsUsual),
        ];
        for (case, kind, want) in cases {
            let asked = Asked {
                plan: ReadPlan {
                    kind,
                    len: 12,
                    cookie: COOKIE,
                },
                seen: Mutex::default(),
            };
            let ffi = Ffi {
                w: FileWatcher {
                    before_read: Some(plan_at),
                    ..watcher()
                },
                user: std::ptr::from_ref(&asked) as usize,
            };
            assert_eq!(ffi.before(TOKEN, &read), (want, COOKIE), "case {case}");
            assert_eq!(
                asked.seen.lock().unwrap().as_ref(),
                Some(&seen),
                "case {case}"
            );
        }
    }

    #[test]
    fn a_negative_after_read_count_fails_the_read() {
        unsafe extern "C" fn three(
            _: usize,
            _: u64,
            _: *const ReadInfo,
            _: *mut u8,
            _: usize,
            _: usize,
            _: u64,
        ) -> i64 {
            3
        }
        type After =
            unsafe extern "C" fn(usize, u64, *const ReadInfo, *mut u8, usize, usize, u64) -> i64;
        let read = Read {
            kind: ReadKind::ReadFile,
            compression: 0,
            offset: 0,
            source_size: 8,
            destination_size: 8,
            destination: 0,
            name: "",
        };
        let cases: [(&str, After, Option<usize>); 2] = [
            ("-1 fails the read", fail, None),
            ("a count is served", three, Some(3)),
        ];
        for (case, after_read, want) in cases {
            let ffi = Ffi {
                w: FileWatcher {
                    after_read: Some(after_read),
                    ..watcher()
                },
                user: 0,
            };
            let mut out = [0u8; 8];
            assert_eq!(
                ffi.after(TOKEN, &read, &mut out, 8, COOKIE),
                want,
                "case {case}"
            );
        }
    }

    #[test]
    fn a_short_or_absent_watcher_is_handled() {
        type After =
            unsafe extern "C" fn(usize, u64, *const ReadInfo, *mut u8, usize, usize, u64) -> i64;
        const V1: u32 = FileWatcher::SIZE_V1;
        const UNCHANGED: (bool, u32, [u8; 8]) = (true, 8, [0, 1, 2, 3, 4, 5, 6, 7]);
        const MARKED: (bool, u32, [u8; 8]) = (true, 8, [0xAA, 1, 2, 3, 4, 5, 6, 7]);
        const FAILED: (bool, u32, [u8; 8]) = (false, 0, [0; 8]);
        let cases: [(&str, u32, bool, Option<After>, Option<_>); 6] = [
            (
                "one byte short of v1 is refused",
                V1 - 1,
                true,
                Some(mark),
                None,
            ),
            (
                "a newer mod's larger size",
                64,
                true,
                Some(mark),
                Some(MARKED),
            ),
            (
                "no on_open never claims",
                V1,
                false,
                Some(mark),
                Some(UNCHANGED),
            ),
            (
                "no before_read or after_read",
                V1,
                true,
                None,
                Some(UNCHANGED),
            ),
            (
                "after_read returning -1",
                V1,
                true,
                Some(fail),
                Some(FAILED),
            ),
            (
                "after_read past the buffer",
                V1,
                true,
                Some(overrun),
                Some(FAILED),
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (at, (case, size, claims, after_read, want)) in cases.into_iter().enumerate() {
            let path = data_file(&dir, &format!("case-{at}.bin"));
            let probe = probe(&path);
            let w = FileWatcher {
                size,
                on_open: if claims { Some(claim_own) } else { None },
                after_read,
                ..watcher()
            };
            // SAFETY: `w` is a live FileWatcher; `user` is a leaked Probe.
            let handle = unsafe { watch(0, &w, std::ptr::from_ref(probe) as usize) };
            let Some(want) = want else {
                assert_eq!(handle, 0, "case {case}");
                continue;
            };
            assert_ne!(handle, 0, "case {case}");
            let _watching = Watching(handle);
            let h = open(&path);
            let (ok, n, bytes) = read_8(h);
            close(h);
            let got = (ok, n, if ok { bytes } else { [0; 8] });
            assert_eq!(got, want, "case {case}");
        }
        // SAFETY: a null watcher is refused before it is read.
        assert_eq!(
            unsafe { watch(0, std::ptr::null(), 0) },
            0,
            "a null watcher is refused"
        );
    }

    #[test]
    fn watchers_tracker_enforces_ownership_and_unwatches_all_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let path = data_file(&dir, "tracked.bin");
        let probe = probe(&path);
        let w = FileWatcher {
            on_open: Some(claim_own),
            after_read: Some(mark),
            ..watcher()
        };

        let owner_a = Watchers::new();
        let owner_b = Watchers::new();
        // SAFETY: `w` is live; `probe` is leaked for the process.
        let handle = unsafe { owner_a.watch(&w, std::ptr::from_ref(probe) as usize) };
        assert_ne!(handle, 0);
        // Foreign tracker cannot remove `owner_a`'s watcher.
        assert!(!owner_b.unwatch(handle));

        let h1 = open(&path);
        let (ok, _, bytes) = read_8(h1);
        close(h1);
        assert!(ok && bytes[0] == 0xAA);

        // `unwatch_all` removes all watchers owned by `owner_a` and rejects new ones.
        owner_a.unwatch_all();
        assert!(!owner_a.unwatch(handle));
        assert_eq!(
            unsafe { owner_a.watch(&w, std::ptr::from_ref(probe) as usize) },
            0
        );

        let h2 = open(&path);
        let (ok, _, bytes) = read_8(h2);
        close(h2);
        assert!(ok && bytes[0] == 0);
    }
}
