/// The process's allocator: mimalloc v3 (3.3.2), whose per-thread heaps
/// keep the translation workers and the recording threads from queueing on
/// the system heap's locks. Only Rust's global allocator goes through
/// mimalloc; the title's CRT `malloc`, `XMemVirtualAlloc`, D3D12 and the
/// driver keep the system's heaps and `VirtualAlloc`.
#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(feature = "diagnostics")]
#[global_allocator]
static HEAP: morfin_gpu::Counting<mimalloc::MiMalloc> = morfin_gpu::Counting(mimalloc::MiMalloc);

/// mimalloc commit tuning, from DarlingLucia `03ad2d8` (on the MiniXS
/// v2.1 base): purge freed pages after 200 ms instead of v3's 1000 ms and
/// commit page memory on demand, part of the lower commit charge of
/// DarlingLucia's v2.1.1 low-spec preset. Enum ids of `mi_option_e` in the mimalloc v3 the
/// `mimalloc` 0.1.52 / `libmimalloc-sys` 0.1.49 crates build (their default;
/// no `v2` feature here), checked against `c_src/mimalloc/v3/include/mimalloc.h`:
/// `mi_option_purge_delay` = 15, `mi_option_page_commit_on_demand` = 40.
/// Recheck both when bumping `libmimalloc-sys` (v2 has no
/// `page_commit_on_demand`; its option list ends at 38).
#[cfg(windows)]
const MI_OPTION_PURGE_DELAY: i32 = 15;
#[cfg(windows)]
const MI_OPTION_PAGE_COMMIT_ON_DEMAND: i32 = 40;

#[cfg(windows)]
unsafe extern "C" {
    // Exported by the mimalloc library the `mimalloc` crate links (without
    // its `extended` feature the binding is not re-exported).
    fn mi_option_set_default(option: i32, value: std::ffi::c_long);
}

/// Sets mimalloc's defaults (DarlingLucia / MiniXS tuning above). Defaults
/// only: a `MIMALLOC_PURGE_DELAY` / `MIMALLOC_PAGE_COMMIT_ON_DEMAND`
/// environment variable marks its option initialised and still wins.
#[cfg(windows)]
pub(super) fn tune() {
    // SAFETY: writes mimalloc's option table for valid v3 option ids only.
    unsafe {
        mi_option_set_default(MI_OPTION_PURGE_DELAY, 200);
        mi_option_set_default(MI_OPTION_PAGE_COMMIT_ON_DEMAND, 1);
    }
}
