
use std::cell::UnsafeCell;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use crate::mem::PAGE;

const UFFD_USER_MODE_ONLY: libc::c_int = 1;
const UFFD_API: u64 = 0xAA;
const UFFD_FEATURE_SIGBUS: u64 = 1 << 7;
const UFFD_FEATURE_WP_UNPOPULATED: u64 = 1 << 13;
const UFFD_FEATURE_WP_ASYNC: u64 = 1 << 15;
const UFFDIO_REGISTER_MODE_WP: u64 = 1 << 1;
const UFFDIO_WRITEPROTECT_MODE_WP: u64 = 1;
const IS_WPALLOWED: u64 = 1;
const IS_WRITTEN: u64 = 1 << 1;
const PM_SCAN_WP_MATCHING: u64 = 1;
const PM_SCAN_CHECK_WPASYNC: u64 = 1 << 1;

#[repr(C)]
struct UffdioApi {
    api: u64,
    features: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioRegister {
    start: u64,
    len: u64,
    mode: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioWriteprotect {
    start: u64,
    len: u64,
    mode: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PageRegion {
    start: u64,
    end: u64,
    categories: u64,
}

#[repr(C)]
struct PmScanArg {
    size: u64,
    flags: u64,
    start: u64,
    end: u64,
    walk_end: u64,
    vec: u64,
    vec_len: u64,
    max_pages: u64,
    category_inverted: u64,
    category_mask: u64,
    category_anyof_mask: u64,
    return_mask: u64,
}

const fn iowr<T>(kind: u8, nr: u8) -> libc::c_ulong {
    (3 << 30)
        | ((size_of::<T>() as libc::c_ulong) << 16)
        | ((kind as libc::c_ulong) << 8)
        | nr as libc::c_ulong
}

const UFFDIO_API: libc::c_ulong = iowr::<UffdioApi>(0xAA, 0x3F);
const UFFDIO_REGISTER: libc::c_ulong = iowr::<UffdioRegister>(0xAA, 0x00);
const UFFDIO_WRITEPROTECT: libc::c_ulong = iowr::<UffdioWriteprotect>(0xAA, 0x06);
const PAGEMAP_SCAN: libc::c_ulong = iowr::<PmScanArg>(b'f', 16);

struct Fds {
    uffd: OwnedFd,
    pagemap: OwnedFd,
}

fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

fn userfaultfd(features: u64) -> Result<OwnedFd, i32> {
    let flags = libc::O_CLOEXEC | libc::O_NONBLOCK | UFFD_USER_MODE_ONLY;
    // SAFETY: a system call that only returns a descriptor.
    let raw = unsafe { libc::syscall(libc::SYS_userfaultfd, flags) };
    if raw < 0 {
        return Err(errno());
    }
    // SAFETY: a fresh descriptor, ours alone.
    let uffd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
    let mut api = UffdioApi {
        api: UFFD_API,
        features,
        ioctls: 0,
    };
    // SAFETY: the argument is the struct the request names.
    if unsafe { libc::ioctl(uffd.as_raw_fd(), UFFDIO_API, &mut api) } < 0 {
        return Err(errno());
    }
    Ok(uffd)
}

fn open() -> Result<Fds, i32> {
    let uffd = userfaultfd(UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED)?;
    let pagemap = std::fs::File::open("/proc/self/pagemap")
        .map_err(|error| error.raw_os_error().unwrap_or(libc::EIO))?
        .into();
    Ok(Fds { uffd, pagemap })
}

/// The userfaultfd (kept open for the life of the process: closing it would drop every
/// registration) and `/proc/self/pagemap`.
fn fds() -> io::Result<&'static Fds> {
    static FDS: OnceLock<Result<Fds, i32>> = OnceLock::new();
    FDS.get_or_init(open)
        .as_ref()
        .map_err(|&e| io::Error::from_raw_os_error(e))
}

pub fn available() -> io::Result<()> {
    fds().map(|_| ())
}

fn span(at: usize, len: usize) -> io::Result<(usize, usize)> {
    match at.checked_add(len) {
        Some(end) if len > 0 && at.is_multiple_of(PAGE) && len.is_multiple_of(PAGE) => {
            Ok((at, end))
        }
        _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
    }
}

pub fn register(at: usize, len: usize) -> io::Result<()> {
    let (at, end) = span(at, len)?;
    let mut arg = UffdioRegister {
        start: at as u64,
        len: (end - at) as u64,
        mode: UFFDIO_REGISTER_MODE_WP,
        ioctls: 0,
    };
    // SAFETY: the argument is the struct the request names.
    if unsafe { libc::ioctl(fds()?.uffd.as_raw_fd(), UFFDIO_REGISTER, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

static SIGNALLED: AtomicI32 = AtomicI32::new(-1);

/// The userfaultfd whose write protection the kernel does not resolve: the first write to a
/// protected page is a `SIGBUS` at the writing thread. Kept open for the life of the process.
pub fn signalled() -> io::Result<()> {
    static OPENED: OnceLock<Result<(), i32>> = OnceLock::new();
    OPENED
        .get_or_init(|| {
            let uffd = userfaultfd(UFFD_FEATURE_SIGBUS | UFFD_FEATURE_WP_UNPOPULATED)?;
            SIGNALLED.store(uffd.into_raw_fd(), Ordering::Release);
            Ok(())
        })
        .map_err(io::Error::from_raw_os_error)
}

pub fn register_signalled(at: usize, len: usize) -> io::Result<()> {
    signalled()?;
    let (at, end) = span(at, len)?;
    let mut arg = UffdioRegister {
        start: at as u64,
        len: (end - at) as u64,
        mode: UFFDIO_REGISTER_MODE_WP,
        ioctls: 0,
    };
    // SAFETY: the argument is the struct the request names.
    if unsafe { libc::ioctl(SIGNALLED.load(Ordering::Acquire), UFFDIO_REGISTER, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Takes (`away`) or gives back the write access of `[at, end)` through the signalled userfaultfd.
pub fn signalled_write(at: usize, end: usize, away: bool) -> bool {
    let mut arg = UffdioWriteprotect {
        start: at as u64,
        len: (end - at) as u64,
        mode: if away { UFFDIO_WRITEPROTECT_MODE_WP } else { 0 },
    };
    let uffd = SIGNALLED.load(Ordering::Acquire);
    // SAFETY: SIGNALLED keeps the descriptor open, and arg is writable with the layout this ioctl expects.
    uffd >= 0 && unsafe { libc::ioctl(uffd, UFFDIO_WRITEPROTECT, &mut arg) } == 0
}

fn scan(
    at: usize,
    end: usize,
    flags: u64,
    mask: u64,
    max_pages: usize,
    each: impl FnMut(usize, usize),
) -> io::Result<usize> {
    let mut regions = [PageRegion::default(); 256];
    scan_with(at, end, flags, mask, max_pages, &mut regions, each)
}

fn scan_with(
    at: usize,
    end: usize,
    flags: u64,
    mask: u64,
    max_pages: usize,
    regions: &mut [PageRegion],
    mut each: impl FnMut(usize, usize),
) -> io::Result<usize> {
    let pagemap = fds()?.pagemap.as_raw_fd();
    let (mut from, mut left) = (at, max_pages);
    while from < end {
        let mut arg = PmScanArg {
            size: size_of::<PmScanArg>() as u64,
            flags,
            start: from as u64,
            end: end as u64,
            walk_end: 0,
            vec: regions.as_mut_ptr() as u64,
            vec_len: regions.len() as u64,
            max_pages: left as u64,
            category_inverted: 0,
            category_mask: mask,
            category_anyof_mask: 0,
            return_mask: mask,
        };
        // SAFETY: the argument is the struct the request names, and `vec` has room for `vec_len`
        // regions.
        let n = unsafe { libc::ioctl(pagemap, PAGEMAP_SCAN, &mut arg) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        for region in &regions[..n as usize] {
            let (start, stop) = (region.start as usize, region.end as usize);
            each(start, stop);
            if max_pages != 0 {
                left -= (stop - start) / PAGE;
            }
        }
        #[cfg(test)]
        if tests::FAIL_AFTER_WALK.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        let walked = arg.walk_end as usize;
        if max_pages != 0 && left == 0 {
            return Ok(walked);
        }
        if walked <= from {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        from = walked;
    }
    Ok(end)
}

// Before 6.8.10 (and in early 6.9 release candidates), the IS_WRITTEN-only scan could skip
// written, non-present pages (upstream 2c7ad9a590d1 / stable 754a1b3e6590).
pub(super) fn fast_drain_release(release: &str) -> bool {
    let end = release
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(release.len());
    let (version, rest) = release.split_at(end);
    let mut parts = version.split('.');
    let mut number = || parts.next()?.parse::<u32>().ok();
    match (number(), number(), number()) {
        (Some(6), Some(9), Some(0)) if rest.starts_with("-rc") => false,
        (Some(major), Some(minor), Some(patch)) => (major, minor, patch) >= (6, 8, 10),
        _ => false,
    }
}

pub(super) fn fast_drain_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let mut name = std::mem::MaybeUninit::uninit();
        // SAFETY: uname fills the utsname on success, including a nul-terminated release.
        let release = unsafe {
            if libc::uname(name.as_mut_ptr()) != 0 {
                return false;
            }
            std::ffi::CStr::from_ptr((*name.as_ptr()).release.as_ptr())
        };
        release.to_str().is_ok_and(fast_drain_release)
    })
}

const MIN_PARALLEL_SCAN: usize = 16 << 20;
const MIN_CHUNK_BYTES: usize = 8 << 20;
const MAX_CHUNK_BYTES: usize = 32 << 20;
const PMD_ALIGN: usize = 2 << 20;
const WORKER_REGION_BUF: usize = 2048;

struct ScanWorkerOut {
    pages: Vec<usize>,
    regions: Vec<PageRegion>,
}

impl ScanWorkerOut {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            regions: vec![PageRegion::default(); WORKER_REGION_BUF],
        }
    }
}

struct ScanCell(UnsafeCell<ScanWorkerOut>);

// SAFETY: Worker `tid` exclusively mutates `outs[tid]` while `work_pool::run` is active; the
// caller reads `outs[..active]` only after `work_pool::run` returns while holding `lock`.
unsafe impl Sync for ScanCell {}

#[derive(Clone, Copy, Default)]
struct ScanChunkEntry {
    off: u32,
    len: u32,
    worker: u8,
    err: i32,
}

struct ScanScratch {
    lock: Mutex<()>,
    next_chunk: AtomicUsize,
    outs: Box<[ScanCell]>,
    chunks: UnsafeCell<Vec<(usize, usize)>>,
    entries: UnsafeCell<Vec<ScanChunkEntry>>,
}

// SAFETY: `chunks` and `entries` are resized/filled only by the caller under `lock` before
// `work_pool::run`; workers read `chunks` immutably and write pairwise-disjoint `entries[idx]`
// via `next_chunk.fetch_add`; caller reads `entries` after `work_pool::run` returns.
unsafe impl Sync for ScanScratch {}

static SCAN_SCRATCH: LazyLock<ScanScratch> = LazyLock::new(|| {
    let threads = crate::work_pool::threads();
    let outs: Box<[ScanCell]> = (0..threads)
        .map(|_| ScanCell(UnsafeCell::new(ScanWorkerOut::new())))
        .collect();
    ScanScratch {
        lock: Mutex::new(()),
        next_chunk: AtomicUsize::new(0),
        outs,
        chunks: UnsafeCell::new(Vec::with_capacity(64)),
        entries: UnsafeCell::new(Vec::with_capacity(64)),
    }
});

fn split_pmd_chunks(at: usize, end: usize, threads: usize, chunks: &mut Vec<(usize, usize)>) {
    chunks.clear();
    let total_bytes = end.saturating_sub(at);
    let target = (total_bytes / (threads.max(1) * 2)).clamp(MIN_CHUNK_BYTES, MAX_CHUNK_BYTES);
    let target = (target + PMD_ALIGN - 1) & !(PMD_ALIGN - 1);
    let mut cur = at;
    while cur < end {
        let rem = end - cur;
        let next = if rem <= target + PMD_ALIGN {
            end
        } else {
            let raw = cur + target;
            let aligned = (raw + PMD_ALIGN - 1) & !(PMD_ALIGN - 1);
            aligned.clamp(cur + PAGE, end)
        };
        chunks.push((cur, next));
        cur = next;
    }
}

fn drain_parallel(at: usize, end: usize, threads: usize, pages: &mut Vec<usize>) -> io::Result<usize> {
    let scratch = &*SCAN_SCRATCH;
    let _guard = scratch.lock.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: `lock` serializes all access to `chunks` and `entries`.
    let chunks = unsafe { &mut *scratch.chunks.get() };
    // SAFETY: `lock` serializes all access to `chunks` and `entries`.
    let entries = unsafe { &mut *scratch.entries.get() };
    split_pmd_chunks(at, end, threads, chunks);
    entries.resize(chunks.len(), ScanChunkEntry::default());
    let active = threads.min(chunks.len()).max(1);
    scratch.next_chunk.store(0, Ordering::Relaxed);
    let chunks_slice: &[(usize, usize)] = chunks;
    let entries_addr = entries.as_mut_ptr() as usize;
    let flags = PM_SCAN_WP_MATCHING | PM_SCAN_CHECK_WPASYNC;

    crate::work_pool::run(active, |tid| {
        // SAFETY: `tid < active <= outs.len()`, exclusive to this thread during `work_pool::run`.
        let out = unsafe { &mut *scratch.outs[tid].0.get() };
        out.pages.clear();
        let entries_ptr = entries_addr as *mut ScanChunkEntry;
        loop {
            let idx = scratch.next_chunk.fetch_add(1, Ordering::Relaxed);
            if idx >= chunks_slice.len() {
                break;
            }
            let (lo, hi) = chunks_slice[idx];
            let off = out.pages.len() as u32;
            let err = match scan_with(
                lo,
                hi,
                flags,
                IS_WRITTEN,
                usize::MAX,
                &mut out.regions,
                |start, stop| {
                    out.pages.extend((start..stop).step_by(PAGE));
                },
            ) {
                Ok(_) => 0,
                Err(e) => e.raw_os_error().unwrap_or(libc::EIO),
            };
            let len = (out.pages.len() as u32).saturating_sub(off);
            // SAFETY: `idx` is uniquely claimed via `next_chunk.fetch_add`.
            unsafe {
                entries_ptr.add(idx).write(ScanChunkEntry {
                    off,
                    len,
                    worker: tid as u8,
                    err,
                });
            }
        }
    });

    for entry in entries.iter() {
        if entry.err != 0 {
            return Err(io::Error::from_raw_os_error(entry.err));
        }
    }
    for entry in entries.iter() {
        if entry.len == 0 {
            continue;
        }
        // SAFETY: `work_pool::run` completed and synchronized all worker writes; `lock` is held.
        let out = unsafe { &*scratch.outs[entry.worker as usize].0.get() };
        let start = entry.off as usize;
        pages.extend_from_slice(&out.pages[start..start + entry.len as usize]);
    }
    Ok(end)
}

// The kernel has a fast path for IS_WRITTEN alone. Reject a lost registration
// instead of silently omitting writes from a replacement mapping.
pub(super) fn drain(at: usize, end: usize, pages: &mut Vec<usize>) -> io::Result<usize> {
    let _draining = pengvin_probe::span!("dirty: kernel::drain");
    let threads = crate::work_pool::threads();
    if end.saturating_sub(at) >= MIN_PARALLEL_SCAN && threads > 1 {
        return drain_parallel(at, end, threads, pages);
    }
    let flags = PM_SCAN_WP_MATCHING | PM_SCAN_CHECK_WPASYNC;
    scan(at, end, flags, IS_WRITTEN, usize::MAX, |start, stop| {
        pages.extend((start..stop).step_by(PAGE));
    })
}

#[cfg(test)]
pub(super) fn drain_parallel_for_test(at: usize, end: usize, pages: &mut Vec<usize>) -> io::Result<usize> {
    drain_parallel(at, end, crate::work_pool::threads().max(1), pages)
}

const WATCHED_AND_WRITTEN: u64 = IS_WRITTEN | IS_WPALLOWED;

pub fn written(at: usize, len: usize, reset: bool, max: usize) -> io::Result<(Vec<usize>, usize)> {
    let (at, end) = span(at, len)?;
    let flags = if reset { PM_SCAN_WP_MATCHING } else { 0 };
    let mut pages = Vec::new();
    let stopped = scan(at, end, flags, WATCHED_AND_WRITTEN, max, |start, stop| {
        pages.extend((start..stop).step_by(PAGE))
    })?;
    Ok((pages, stopped))
}

#[cfg(test)]
pub fn reset(at: usize, len: usize) -> io::Result<()> {
    let (at, end) = span(at, len)?;
    scan(
        at,
        end,
        PM_SCAN_WP_MATCHING,
        WATCHED_AND_WRITTEN,
        0,
        |_, _| {},
    )
    .map(|_| ())
}

pub fn unprotect(at: usize, len: usize) -> io::Result<()> {
    let mut arg = UffdioWriteprotect {
        start: at as u64,
        len: len as u64,
        mode: 0,
    };
    // SAFETY: the argument is the struct the request names.
    if unsafe { libc::ioctl(fds()?.uffd.as_raw_fd(), UFFDIO_WRITEPROTECT, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The stretches of `[at, at + len)` not under a registration: never registered, replaced since
/// (`MAP_FIXED`, `mremap`), refused (the card driver's mappings), or not mapped at all.
pub fn unwatched(at: usize, len: usize) -> io::Result<Vec<(usize, usize)>> {
    let (at, end) = span(at, len)?;
    let mut gaps = Vec::new();
    let mut from = at;
    scan(at, end, 0, IS_WPALLOWED, 0, |start, stop| {
        if start > from {
            gaps.push((from, start));
        }
        from = from.max(stop);
    })?;
    if from < end {
        gaps.push((from, end));
    }
    Ok(gaps)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::mem::{self, Mapping};
    use std::ffi::c_void;
    use std::sync::atomic::AtomicBool;

    pub(crate) static FAIL_AFTER_WALK: AtomicBool = AtomicBool::new(false);

    pub(crate) fn serial() -> pengvin_probe::MutexGuard<'static, ()> {
        static SERIAL: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    const N: usize = 16;

    struct Pages(Mapping);

    impl Pages {
        fn new() -> Pages {
            Pages(Mapping::anonymous(N * PAGE, mem::Access::ReadWrite).unwrap())
        }

        fn at(&self) -> usize {
            self.0.addr()
        }

        fn write(&mut self, pages: &[usize]) {
            let bytes = self.0.as_mut_slice().unwrap();
            for &p in pages {
                bytes[p * PAGE + 7] = 9;
            }
        }

        fn written(&self, reset: bool) -> Vec<usize> {
            let (pages, stopped) = written(self.at(), N * PAGE, reset, 0).unwrap();
            assert_eq!(stopped, self.at() + N * PAGE);
            pages.iter().map(|p| (p - self.at()) / PAGE).collect()
        }
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn written_pages_are_listed_exactly_and_reset_clears_them() {
        let _serial = serial();
        let mut pages = Pages::new();
        register(pages.at(), N * PAGE).unwrap();
        reset(pages.at(), N * PAGE).unwrap();
        assert_eq!(pages.written(false), [0usize; 0], "untouched pages listed");
        pages.write(&[2, 5]);
        assert_eq!(pages.written(false), [2, 5]);
        assert_eq!(pages.written(false), [2, 5], "a plain read reset them");
        assert_eq!(pages.written(true), [2, 5]);
        assert_eq!(
            pages.written(false),
            [0usize; 0],
            "the reset left pages written"
        );
        pages.write(&[5]);
        assert_eq!(
            pages.written(false),
            [5],
            "a write after the reset was missed"
        );
        reset(pages.at(), N * PAGE).unwrap();
        assert_eq!(pages.written(false), [0usize; 0]);
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn a_fresh_registration_reads_as_written_and_keeps_what_was_watched() {
        let _serial = serial();
        let mut pages = Pages::new();
        register(pages.at(), N * PAGE).unwrap();
        assert_eq!(pages.written(false), (0..N).collect::<Vec<_>>());
        reset(pages.at(), N * PAGE).unwrap();
        pages.write(&[3]);
        register(pages.at(), N * PAGE).unwrap();
        assert_eq!(pages.written(false), [3]);
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn a_write_by_the_kernel_is_seen() {
        let _serial = serial();
        let mut pages = Pages::new();
        register(pages.at(), N * PAGE).unwrap();
        reset(pages.at(), N * PAGE).unwrap();
        let mut zero = std::fs::File::open("/dev/zero").unwrap();
        let into = &mut pages.0.as_mut_slice().unwrap()[6 * PAGE..][..16];
        assert_eq!(std::io::Read::read(&mut zero, into).unwrap(), 16);
        assert_eq!(pages.written(false), [6]);
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn a_mapping_put_over_a_watched_range_is_unwatched_until_registered() {
        let _serial = serial();
        let mut pages = Pages::new();
        register(pages.at(), N * PAGE).unwrap();
        reset(pages.at(), N * PAGE).unwrap();
        assert_eq!(unwatched(pages.at(), N * PAGE).unwrap(), []);
        let mid = pages.at() + 8 * PAGE;
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: over our own mapping, as the card driver maps over ours.
        let got = unsafe { libc::mmap(mid as *mut c_void, 4 * PAGE, prot, flags, -1, 0) };
        assert_eq!(got as usize, mid);
        pages.write(&[1, 9]);
        // The kernel skips the new mapping: page 9's write is not listed...
        assert_eq!(pages.written(false), [1]);
        assert_eq!(
            unwatched(pages.at(), N * PAGE).unwrap(),
            [(mid, mid + 4 * PAGE)]
        );
        register(mid, 4 * PAGE).unwrap();
        assert_eq!(unwatched(pages.at(), N * PAGE).unwrap(), []);
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn a_limit_stops_the_walk_and_a_reset_covers_only_what_was_listed() {
        let _serial = serial();
        let mut pages = Pages::new();
        register(pages.at(), N * PAGE).unwrap();
        reset(pages.at(), N * PAGE).unwrap();
        pages.write(&[1, 3, 9, 11]);
        let (first, stopped) = written(pages.at(), N * PAGE, true, 2).unwrap();
        assert_eq!(first, [pages.at() + PAGE, pages.at() + 3 * PAGE]);
        assert!(
            stopped > pages.at() + 3 * PAGE && stopped <= pages.at() + 9 * PAGE,
            "stopped at page {}",
            (stopped - pages.at()) / PAGE
        );
        assert_eq!(
            pages.written(false),
            [9, 11],
            "pages past the limit were reset"
        );
        unprotect(pages.at() + 4 * PAGE, PAGE).unwrap();
        assert_eq!(
            pages.written(false),
            [4, 9, 11],
            "an unprotected page reads unwritten"
        );
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn four_writes_on_a_memfd_pool_across_a_remap() {
        let _serial = serial();
        let len = 64 << 10;
        let place = mem::Place::Anywhere;
        let base = mem::reserve(place, 2 * len, len, mem::Owner::Title).unwrap();
        let (pool, target) = (base, base + len);
        let file = crate::mem::table::memfd(c"u35-test", 0, len).unwrap();
        let flags = libc::MAP_SHARED | libc::MAP_FIXED;
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: MAP_FIXED over `pool`, the first half of the test's own fresh reservation.
        let got = unsafe { libc::mmap(pool as *mut c_void, len, prot, flags, file.as_raw_fd(), 0) };
        assert_eq!(got as usize, pool);
        drop(file);
        register(pool, len).unwrap();
        reset(pool, len).unwrap();
        let write_four = |at: usize| {
            for p in 0..4 {
                // SAFETY: `at` is `pool` or `target`, each `len` (16 pages) mapped read-write here.
                unsafe { std::ptr::write_volatile((at + p * PAGE + 7) as *mut u8, 9) };
            }
        };
        write_four(pool);
        let (before, _) = written(pool, len, false, 0).unwrap();
        let pages: Vec<usize> = before.into_iter().map(|p| (p - pool) / PAGE).collect();
        assert_eq!(
            pages,
            [0, 1, 2, 3],
            "the four writes are listed before the remap"
        );
        // SAFETY: moves our shared mapping at `pool` onto `target`, the reservation's other half.
        let moved = unsafe {
            libc::mremap(
                pool as *mut c_void,
                len,
                len,
                libc::MREMAP_MAYMOVE | libc::MREMAP_FIXED,
                target as *mut c_void,
            )
        };
        assert_eq!(moved as usize, target);
        reset(target, len).unwrap();
        write_four(target);
        let (after, _) = written(target, len, false, 0).unwrap();
        assert_eq!(after.len(), 0, "writes across the remap are not listed");
        assert_eq!(unwatched(target, len).unwrap(), [(target, target + len)]);
        // SAFETY: `target` is the test's own mapping, used no more.
        unsafe { libc::munmap(target as *mut c_void, len) };
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED;
        for half in [pool, target] {
            // SAFETY: MAP_FIXED back over a half of the test's own reservation, as `release` expects.
            let held =
                unsafe { libc::mmap(half as *mut c_void, len, libc::PROT_NONE, flags, -1, 0) };
            assert_eq!(held as usize, half);
        }
        assert_eq!(mem::release(base), Ok(mem::Released::Now));
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd asynchronous write protection"]
    fn a_walk_that_fails_after_its_first_walk_has_listed_and_protected_pages_already() {
        let _serial = serial();
        let mut pages = Pages::new();
        register(pages.at(), N * PAGE).unwrap();
        reset(pages.at(), N * PAGE).unwrap();
        pages.write(&[1, 5]);
        FAIL_AFTER_WALK.store(true, std::sync::atomic::Ordering::Relaxed);
        let failed = written(pages.at(), N * PAGE, true, 0);
        FAIL_AFTER_WALK.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(failed.is_err());
        assert_eq!(
            pages.written(false),
            [0usize; 0],
            "the failed walk did not reset what it found: whoever asked must give it back"
        );
    }
}
