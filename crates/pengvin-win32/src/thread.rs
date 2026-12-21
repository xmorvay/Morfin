#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]

use pengvin_probe::{Condvar, Mutex};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Once, RwLock};
use std::time::{Duration, Instant};

use crate::sync::{
    BOOL, CURRENT_PROCESS_HANDLE, CURRENT_THREAD_HANDLE, CreateEventW, FALSE, HANDLE, HandleEntry,
    MAXIMUM_WAIT_OBJECTS, SetEvent, TRUE, WAIT_ABANDONED, WAIT_ABANDONED_0, WAIT_FAILED,
    WAIT_OBJECT_0, WAIT_TIMEOUT, WaitForSingleObject, WaitableObject, WaitableState,
    abandon_current_thread_mutexes, decode_wide_name, insert_handle, lookup_thread_handle,
};
use crate::time::FILETIME;
use pengvin_linux::clock::Deadline;
use pengvin_linux::futex;

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
pub const E_INVALIDARG: HRESULT = 0x8007_0057u32 as i32;

pub const CREATE_SUSPENDED: u32 = 0x0000_0004;
pub const STACK_SIZE_PARAM_IS_A_RESERVATION: u32 = 0x0001_0000;
pub const STILL_ACTIVE: u32 = 259;

pub const THREAD_PRIORITY_IDLE: i32 = -15;
pub const THREAD_PRIORITY_LOWEST: i32 = -2;
pub const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
pub const THREAD_PRIORITY_NORMAL: i32 = 0;
pub const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
pub const THREAD_PRIORITY_HIGHEST: i32 = 2;
pub const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
pub const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;

pub const TLS_OUT_OF_INDEXES: u32 = 0xFFFF_FFFF;
pub const FLS_OUT_OF_INDEXES: u32 = 0xFFFF_FFFF;

const ERROR_SUCCESS: u32 = 0;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_THREAD_MODE_ALREADY_BACKGROUND: u32 = 400;
const ERROR_THREAD_MODE_NOT_BACKGROUND: u32 = 401;

pub type LPTHREAD_START_ROUTINE = Option<unsafe extern "win64" fn(*mut c_void) -> u32>;
pub type PFLS_CALLBACK_FUNCTION = Option<unsafe extern "win64" fn(*mut c_void)>;

#[derive(Clone, Copy)]
pub struct LastErrorHooks {
    pub get: fn() -> u32,
    pub set: fn(u32),
}

#[derive(Clone, Copy)]
pub struct ThreadHooks {
    pub on_thread_start: fn(tid: u32, stack_low: usize, stack_high: usize),
    pub on_thread_exit: fn(tid: u32, exit_code: u32),
}

static LAST_ERROR_HOOKS: RwLock<Option<LastErrorHooks>> = RwLock::new(None);
static THREAD_HOOKS: RwLock<Option<ThreadHooks>> = RwLock::new(None);

thread_local! {
    static FALLBACK_LAST_ERROR: Cell<u32> = const { Cell::new(0) };
    static CURRENT_TEB: Cell<usize> = const { Cell::new(0) };
    static CACHED_TID: Cell<u32> = const { Cell::new(0) };
    static EXIT_FRAME_CTX: Cell<*mut ExitFrame> = const { Cell::new(ptr::null_mut()) };
}

#[repr(C)]
struct ExitFrame {
    rbx: u64,
    rbp: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
    rsp: u64,
    rip: u64,
    mxcsr: u32,
    fcw: u16,
    _pad: u16,
}

core::arch::global_asm!(
    ".text",
    ".globl pengvin_win32_thread_enter",
    ".hidden pengvin_win32_thread_enter",
    ".type pengvin_win32_thread_enter, @function",
    "pengvin_win32_thread_enter:",
    // CFI so a stack dump walks through this frame; only the `sub`/`add` of rsp changes it.
    ".cfi_startproc",
    // SysV ABI: rdi = start_fn (extern \"win64\"), rsi = param, rdx = *mut ExitFrame
    "mov [rdx + 0],  rbx",
    "mov [rdx + 8],  rbp",
    "mov [rdx + 16], r12",
    "mov [rdx + 24], r13",
    "mov [rdx + 32], r14",
    "mov [rdx + 40], r15",
    "mov [rdx + 48], rsp",
    "lea rax, [rip + .Lpengvin_win32_thread_enter_ret]",
    "mov [rdx + 56], rax",
    "stmxcsr dword ptr [rdx + 64]",
    "fnstcw word ptr [rdx + 68]",
    // Entry rsp % 16 == 8; subtract 40 -> 16-byte aligned + 32-byte Win64 shadow space.
    "sub rsp, 40",
    ".cfi_adjust_cfa_offset 40",
    "mov rcx, rsi",
    "call rdi",
    "add rsp, 40",
    ".cfi_adjust_cfa_offset -40",
    // `ExitThread` jumps here with rsp as it was at entry: the same CFA offset as after the `add`.
    ".Lpengvin_win32_thread_enter_ret:",
    "ret",
    ".cfi_endproc",
    ".size pengvin_win32_thread_enter, . - pengvin_win32_thread_enter",
    ".globl pengvin_win32_thread_exit",
    ".hidden pengvin_win32_thread_exit",
    ".type pengvin_win32_thread_exit, @function",
    "pengvin_win32_thread_exit:",
    // SysV ABI: rdi = *const ExitFrame, esi = exit_code (u32)
    "mov eax, esi",
    "ldmxcsr dword ptr [rdi + 64]",
    "fldcw word ptr [rdi + 68]",
    "mov rbx, [rdi + 0]",
    "mov rbp, [rdi + 8]",
    "mov r12, [rdi + 16]",
    "mov r13, [rdi + 24]",
    "mov r14, [rdi + 32]",
    "mov r15, [rdi + 40]",
    "mov rsp, [rdi + 48]",
    "jmp qword ptr [rdi + 56]",
    ".size pengvin_win32_thread_exit, . - pengvin_win32_thread_exit",
);

unsafe extern "C" {
    fn pengvin_win32_thread_enter(
        start_fn: unsafe extern "win64" fn(*mut c_void) -> u32,
        param: *mut c_void,
        frame: *mut ExitFrame,
    ) -> u32;
    fn pengvin_win32_thread_exit(frame: *const ExitFrame, exit_code: u32) -> !;
}

#[inline(never)]
unsafe fn run_start_catching_exit(
    start_fn: unsafe extern "win64" fn(*mut c_void) -> u32,
    param: *mut c_void,
) -> u32 {
    let mut frame = ExitFrame {
        rbx: 0,
        rbp: 0,
        r12: 0,
        r13: 0,
        r14: 0,
        r15: 0,
        rsp: 0,
        rip: 0,
        mxcsr: 0,
        fcw: 0,
        _pad: 0,
    };
    // A landing pad inside another (title code that runs a closure through
    // [`run_catching_exit`]) gives the outer one back when it is done.
    let outer = EXIT_FRAME_CTX.with(|c| c.replace(&mut frame as *mut ExitFrame));
    // SAFETY: `frame` lives on this stack frame for the entire call; the
    // trampoline returns normally either when `start_fn` returns or when
    // `ExitThread` jumps through `pengvin_win32_thread_exit`.
    let code = unsafe { pengvin_win32_thread_enter(start_fn, param, &mut frame) };
    EXIT_FRAME_CTX.with(|c| c.set(outer));
    code
}

/// What `ExitThread` jumps over is not dropped: `f`'s captures and the frames between leak.
pub fn run_catching_exit<F, T>(f: F) -> Result<T, u32>
where
    F: FnOnce() -> T,
{
    struct Call<F, T> {
        f: Option<F>,
        returned: Option<std::thread::Result<T>>,
    }
    unsafe extern "win64" fn run<F: FnOnce() -> T, T>(param: *mut c_void) -> u32 {
        // SAFETY: `param` is the `Call<F, T>` below, alive for the whole
        // trampoline call.
        let call = unsafe { &mut *param.cast::<Call<F, T>>() };
        if let Some(f) = call.f.take() {
            call.returned = Some(catch_unwind(AssertUnwindSafe(f)));
        }
        0
    }
    let mut call = Call {
        f: Some(f),
        returned: None,
    };
    // SAFETY: `call` outlives the trampoline call, and `run::<F, T>` reads it
    // as the type it is.
    let code = unsafe { run_start_catching_exit(run::<F, T>, (&raw mut call).cast()) };
    match call.returned {
        Some(Ok(value)) => Ok(value),
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        None => Err(code),
    }
}

pub fn register_last_error_hooks(hooks: Option<LastErrorHooks>) {
    *LAST_ERROR_HOOKS.write().unwrap_or_else(|e| e.into_inner()) = hooks;
}

pub fn register_thread_hooks(hooks: Option<ThreadHooks>) {
    *THREAD_HOOKS.write().unwrap_or_else(|e| e.into_inner()) = hooks;
}

pub fn last_error() -> u32 {
    let hook = *LAST_ERROR_HOOKS.read().unwrap_or_else(|e| e.into_inner());
    match hook {
        Some(h) => (h.get)(),
        None => FALLBACK_LAST_ERROR.with(Cell::get),
    }
}

pub fn set_last_error(code: u32) {
    let hook = *LAST_ERROR_HOOKS.read().unwrap_or_else(|e| e.into_inner());
    match hook {
        Some(h) => (h.set)(code),
        None => FALLBACK_LAST_ERROR.with(|c| c.set(code)),
    }
}

pub fn current_teb() -> usize {
    CURRENT_TEB.with(Cell::get)
}

pub fn set_current_teb(addr: usize) {
    CURRENT_TEB.with(|c| c.set(addr));
}

pub fn spawn_title_thread<F, T>(
    name: &str,
    stack: usize,
    f: F,
) -> std::io::Result<std::thread::JoinHandle<Result<T, u32>>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    spawn_with_teb(
        pengvin_linux::thread::Class::Title {
            priority: THREAD_PRIORITY_NORMAL,
        },
        name,
        stack,
        f,
    )
}

pub fn spawn_with_teb<F, T>(
    class: pengvin_linux::thread::Class,
    name: &str,
    stack: usize,
    f: F,
) -> std::io::Result<std::thread::JoinHandle<Result<T, u32>>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    struct Leave {
        tid: u32,
        code: u32,
    }
    impl Drop for Leave {
        fn drop(&mut self) {
            retire_pool_thread(self.tid, self.code);
        }
    }
    pengvin_linux::thread::spawn(class, name, stack, move || {
        let tid = GetCurrentThreadId();
        let (low, high) = current_stack_limits();
        invoke_on_thread_start(tid, low, high);
        let mut leave = Leave { tid, code: 0 };
        let ran = run_catching_exit(f);
        if let Err(code) = ran {
            leave.code = code;
        }
        ran
    })
}

fn invoke_on_thread_start(tid: u32, stack_low: usize, stack_high: usize) {
    let hook = *THREAD_HOOKS.read().unwrap_or_else(|e| e.into_inner());
    match hook {
        Some(h) => (h.on_thread_start)(tid, stack_low, stack_high),
        None => clear_gs(),
    }
}

pub fn clear_gs() {
    unsafe {
        libc::syscall(
            libc::SYS_arch_prctl,
            0x1001 as libc::c_long,
            0 as libc::c_long,
        )
    };
}

fn invoke_on_thread_exit(tid: u32, exit_code: u32) {
    let hook = *THREAD_HOOKS.read().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = hook {
        (h.on_thread_exit)(tid, exit_code);
    }
}

const MAX_SUSPEND_SLOTS: usize = 4096;
const SLOT_PENDING_TID: u32 = u32::MAX;
const SLOT_EXITED_TID: u32 = u32::MAX - 1;
/// Tag placed in `siginfo_t.si_value` via `SYS_rt_tgsigqueueinfo` so our
/// `SIGUSR2` handler distinguishes our suspend signal from any foreign
/// `SIGUSR2` (preventing a fast `SuspendThread`+`ResumeThread` race from
/// chaining our signal to a previous handler).
const SUSPEND_SIG_TAG: usize = 0x5633_3253_5553_5044;

/// Linux x86-64 UAPI `siginfo_t` layout for `SI_QUEUE` (`_rt` union member).
#[repr(C)]
struct RtSigInfo {
    si_signo: libc::c_int,
    si_errno: libc::c_int,
    si_code: libc::c_int,
    _pad0: libc::c_int,
    si_pid: libc::pid_t,
    si_uid: libc::uid_t,
    si_value: usize,
    _pad: [u8; 128 - 32],
}

const _: () = assert!(size_of::<RtSigInfo>() == size_of::<libc::siginfo_t>());

struct SuspendSlot {
    tid: AtomicU32,
    count: AtomicU32,
}

impl SuspendSlot {
    const fn new() -> Self {
        Self {
            tid: AtomicU32::new(0),
            count: AtomicU32::new(0),
        }
    }
}

static SUSPEND_SLOTS: [SuspendSlot; MAX_SUSPEND_SLOTS] =
    [const { SuspendSlot::new() }; MAX_SUSPEND_SLOTS];
static SUSPEND_HIGH_WATER: AtomicUsize = AtomicUsize::new(0);
static SUSPEND_SIG_ONCE: Once = Once::new();
static PREV_SIGUSR2_HANDLER: AtomicUsize = AtomicUsize::new(0);
static PREV_SIGUSR2_FLAGS: AtomicI32 = AtomicI32::new(0);

fn alloc_suspend_slot(initial_count: u32) -> Option<usize> {
    for (idx, slot) in SUSPEND_SLOTS.iter().enumerate() {
        if slot
            .tid
            .compare_exchange(0, SLOT_PENDING_TID, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            slot.count.store(initial_count, Ordering::Release);
            SUSPEND_HIGH_WATER.fetch_max(idx + 1, Ordering::Release);
            return Some(idx);
        }
    }
    None
}

fn free_suspend_slot(idx: usize) {
    let slot = &SUSPEND_SLOTS[idx];
    slot.count.store(0, Ordering::Release);
    futex::wake(&slot.count, u32::MAX);
    slot.tid.store(0, Ordering::Release);
}

/// Async-signal-safe `SIGUSR2` handler: saves/restores `errno`, parks the
/// signaled thread in raw `SYS_futex(FUTEX_WAIT_PRIVATE)` while its suspend
/// count is > 0 when tagged with [`SUSPEND_SIG_TAG`], and chains only foreign
/// `SIGUSR2` signals to any previously installed handler.
extern "C" fn suspend_signal_handler(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    ucontext: *mut c_void,
) {
    // SAFETY: `__errno_location` is async-signal-safe on Linux/glibc.
    let saved_errno = unsafe { *libc::__errno_location() };
    let is_ours = if !info.is_null() {
        // SAFETY: `info` is the kernel-provided `siginfo_t` for `SA_SIGINFO`.
        let rt = unsafe { &*(info as *const RtSigInfo) };
        rt.si_code == libc::SI_QUEUE && rt.si_value == SUSPEND_SIG_TAG
    } else {
        false
    };

    if is_ours {
        let tid = pengvin_linux::sys::tid();
        let limit = SUSPEND_HIGH_WATER
            .load(Ordering::Acquire)
            .min(MAX_SUSPEND_SLOTS);
        for slot in &SUSPEND_SLOTS[..limit] {
            if slot.tid.load(Ordering::Acquire) == tid {
                let mut c = slot.count.load(Ordering::Acquire);
                while c > 0 {
                    // SAFETY: `SYS_futex` is a raw syscall (async-signal-safe)
                    // on `'static` memory.
                    unsafe {
                        libc::syscall(
                            libc::SYS_futex,
                            &slot.count as *const AtomicU32,
                            libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
                            c,
                            ptr::null::<libc::timespec>(),
                            ptr::null::<u32>(),
                            0u32,
                        );
                    }
                    c = slot.count.load(Ordering::Acquire);
                }
                break;
            }
        }
        // SAFETY: restore `errno` before returning.
        unsafe { *libc::__errno_location() = saved_errno };
        return;
    }

    // SAFETY: restore `errno` before chaining to foreign handler.
    unsafe { *libc::__errno_location() = saved_errno };
    let prev = PREV_SIGUSR2_HANDLER.load(Ordering::Acquire);
    if prev != 0 && prev != libc::SIG_DFL && prev != libc::SIG_IGN {
        let flags = PREV_SIGUSR2_FLAGS.load(Ordering::Acquire);
        if (flags & libc::SA_SIGINFO) != 0 {
            // SAFETY: `prev` was recorded from an existing `SA_SIGINFO` handler.
            let f: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut c_void) =
                unsafe { std::mem::transmute(prev) };
            f(sig, info, ucontext);
        } else {
            // SAFETY: `prev` was recorded from an existing simple signal handler.
            let f: extern "C" fn(libc::c_int) = unsafe { std::mem::transmute(prev) };
            f(sig);
        }
    }
}

fn ensure_suspend_signal_handler() {
    SUSPEND_SIG_ONCE.call_once(|| {
        // SAFETY: inspect any existing `SIGUSR2` disposition first and store it
        // for chaining before installing our `SA_SIGINFO | SA_RESTART` handler.
        unsafe {
            let mut old_sa: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGUSR2, ptr::null(), &mut old_sa) == 0 {
                PREV_SIGUSR2_FLAGS.store(old_sa.sa_flags, Ordering::Release);
                PREV_SIGUSR2_HANDLER.store(old_sa.sa_sigaction, Ordering::Release);
            }
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = suspend_signal_handler as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGUSR2, &sa, ptr::null_mut());
        }
    });
}

pub(crate) struct ThreadObj {
    pub(crate) tid: AtomicU32,
    /// The thread's registration in the thread registry, taken on the thread itself
    /// ([`pengvin_linux::thread::current_registration`]): `SetThreadPriority` reaches the registry
    /// only while it is the tid's, so a handle to an exited thread never reaches a later one the
    /// kernel gave its tid.
    registration: AtomicU64,
    pthread: AtomicUsize,
    suspend_slot: usize,
    running: AtomicBool,
    priority: AtomicI32,
    background: AtomicBool,
    ideal_processor: Mutex<PROCESSOR_NUMBER>,
    description: Mutex<String>,
    pub(crate) waitable: Arc<WaitableObject>,
    startup_ready: AtomicU32,
    pub(crate) apc: crate::apc::ApcQueue,
}

impl Drop for ThreadObj {
    fn drop(&mut self) {
        free_suspend_slot(self.suspend_slot);
    }
}

static THREADS_BY_TID: LazyLock<RwLock<HashMap<u32, Arc<ThreadObj>>>> =
    LazyLock::new(Default::default);

pub(crate) fn current_thread_object() -> Arc<ThreadObj> {
    let tid = GetCurrentThreadId();
    if let Some(obj) = THREADS_BY_TID
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&tid)
        .cloned()
    {
        return obj;
    }
    let slot = alloc_suspend_slot(0).expect("suspend slot table full");
    SUSPEND_SLOTS[slot].tid.store(tid, Ordering::Release);
    // SAFETY: `pthread_self` has no preconditions.
    let pthread = unsafe { libc::pthread_self() } as usize;
    let obj = Arc::new(ThreadObj {
        tid: AtomicU32::new(tid),
        registration: AtomicU64::new(pengvin_linux::thread::current_registration()),
        pthread: AtomicUsize::new(pthread),
        suspend_slot: slot,
        running: AtomicBool::new(true),
        priority: AtomicI32::new(THREAD_PRIORITY_NORMAL),
        background: AtomicBool::new(false),
        ideal_processor: Mutex::new(PROCESSOR_NUMBER::default()),
        description: Mutex::new(String::new()),
        waitable: WaitableObject::new(WaitableState::thread()),
        startup_ready: AtomicU32::new(1),
        apc: crate::apc::ApcQueue::new(),
    });
    let mut map = THREADS_BY_TID.write().unwrap_or_else(|e| e.into_inner());
    Arc::clone(map.entry(tid).or_insert(obj))
}

pub(crate) fn resolve_thread_obj(hThread: HANDLE) -> Option<Arc<ThreadObj>> {
    if hThread == CURRENT_THREAD_HANDLE {
        Some(current_thread_object())
    } else {
        lookup_thread_handle(hThread)
    }
}

pub extern "win64" fn GetCurrentProcess() -> HANDLE {
    CURRENT_PROCESS_HANDLE
}

pub extern "win64" fn GetCurrentProcessId() -> u32 {
    std::process::id()
}

pub extern "win64" fn GetProcessId(Process: HANDLE) -> u32 {
    if Process == CURRENT_PROCESS_HANDLE {
        GetCurrentProcessId()
    } else {
        set_last_error(ERROR_INVALID_HANDLE);
        0
    }
}

pub extern "win64" fn GetCurrentThread() -> HANDLE {
    CURRENT_THREAD_HANDLE
}

pub extern "win64" fn GetCurrentThreadId() -> u32 {
    CACHED_TID.with(|cell| {
        let cached = cell.get();
        if cached != 0 {
            return cached;
        }
        let tid = pengvin_linux::sys::tid();
        cell.set(tid);
        tid
    })
}

pub extern "win64" fn GetThreadId(Thread: HANDLE) -> u32 {
    if Thread == CURRENT_THREAD_HANDLE {
        return GetCurrentThreadId();
    }
    match lookup_thread_handle(Thread) {
        Some(t) => t.tid.load(Ordering::Acquire),
        None => {
            set_last_error(ERROR_INVALID_HANDLE);
            0
        }
    }
}

pub extern "win64" fn OpenThread(
    _dwDesiredAccess: u32,
    _bInheritHandle: BOOL,
    dwThreadId: u32,
) -> HANDLE {
    let obj = if dwThreadId == GetCurrentThreadId() {
        Some(current_thread_object())
    } else {
        THREADS_BY_TID
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&dwThreadId)
            .cloned()
    };
    let Some(obj) = obj else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    };
    let Some(h) = insert_handle(HandleEntry::Thread(obj)) else {
        set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return ptr::null_mut();
    };
    h
}

fn current_stack_limits() -> (usize, usize) {
    pengvin_linux::sys::stack().map_or((0, 0), |stack| (stack.start, stack.end))
}

/// # Safety
///
/// `LowLimit` and `HighLimit` must be writable (or null, in which case that
/// output is skipped).
pub unsafe extern "win64" fn GetCurrentThreadStackLimits(
    LowLimit: *mut usize,
    HighLimit: *mut usize,
) {
    let (low, high) = current_stack_limits();
    if !LowLimit.is_null() {
        // SAFETY: caller guarantees `LowLimit` is writable.
        unsafe { LowLimit.write_unaligned(low) };
    }
    if !HighLimit.is_null() {
        // SAFETY: caller guarantees `HighLimit` is writable.
        unsafe { HighLimit.write_unaligned(high) };
    }
}

thread_local! {
    static STACK_GUARANTEE: Cell<u32> = const { Cell::new(0) };
}

/// Remembers the size for the next call to answer and reserves nothing: an exception is given to
/// its handlers on the stack it was raised on, and one raised for want of stack ends the process
/// without reaching them.
///
/// # Safety
///
/// `StackSizeInBytes` must be null or valid to read and write.
pub unsafe extern "win64" fn SetThreadStackGuarantee(StackSizeInBytes: *mut u32) -> BOOL {
    if StackSizeInBytes.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: checked non-null; the caller promises the rest.
    let wanted = unsafe { StackSizeInBytes.read_unaligned() };
    let before = STACK_GUARANTEE.get();
    let (low, high) = current_stack_limits();
    if wanted as usize >= high - low {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // 0 only asks, and a guarantee never shrinks.
    STACK_GUARANTEE.set(before.max(wanted));
    // SAFETY: as above.
    unsafe { StackSizeInBytes.write_unaligned(before) };
    TRUE
}

const STACK_RESERVE_GRANULARITY: usize = 64 * 1024;
const STACK_COMMIT_RESERVE_ROUNDING: usize = 1024 * 1024;
const UNSET_DEFAULT_STACK_RESERVE: usize = 2 * 1024 * 1024;
/// No thread gets less than this, whatever it asks for: Wine's floor
/// (`virtual_alloc_thread_stack`, dlls/ntdll/unix/virtual.c). See
/// [`stack_reserve_for`].
const STACK_RESERVE_FLOOR: usize = 1024 * 1024;

static DEFAULT_STACK_RESERVE: AtomicUsize = AtomicUsize::new(0);

pub fn set_default_stack_reserve(bytes: usize) {
    let rounded = bytes
        .checked_next_multiple_of(STACK_RESERVE_GRANULARITY)
        .unwrap_or(usize::MAX & !(STACK_RESERVE_GRANULARITY - 1));
    DEFAULT_STACK_RESERVE.store(rounded, Ordering::Release);
}

pub fn default_stack_reserve() -> usize {
    match DEFAULT_STACK_RESERVE.load(Ordering::Acquire) {
        0 => UNSET_DEFAULT_STACK_RESERVE,
        n => n,
    }
}

/// Windows' stack reserve rule (a commit at or above the default becomes a 1 MiB-rounded reserve,
/// then 64 KiB rounding), plus Wine's 1 MiB floor ([`STACK_RESERVE_FLOOR`]): HLE and Vulkan driver code run on these threads.
fn stack_reserve_for(dw_stack_size: usize, flags: u32, default_reserve: usize) -> Option<usize> {
    let reserve = if flags & STACK_SIZE_PARAM_IS_A_RESERVATION != 0 && dw_stack_size != 0 {
        dw_stack_size
    } else if dw_stack_size >= default_reserve {
        dw_stack_size.checked_next_multiple_of(STACK_COMMIT_RESERVE_ROUNDING)?
    } else {
        default_reserve
    };
    reserve
        .checked_next_multiple_of(STACK_RESERVE_GRANULARITY)
        .map(|r| r.max(STACK_RESERVE_FLOOR))
}

/// # Safety
///
/// `lpStartAddress` must be a valid callable `win64` thread entrypoint,
/// `lpParameter` must remain valid as required by that entrypoint, and
/// `lpThreadId` (if non-null) must be writable.
pub unsafe extern "win64" fn CreateThread(
    lpThreadAttributes: *const c_void,
    dwStackSize: usize,
    lpStartAddress: LPTHREAD_START_ROUTINE,
    lpParameter: *mut c_void,
    dwCreationFlags: u32,
    lpThreadId: *mut u32,
) -> HANDLE {
    let mut attempt = 0u32;
    loop {
        // SAFETY: forwarding the caller's arguments.
        let handle = unsafe {
            create_thread_with(
                lpThreadAttributes,
                dwStackSize,
                lpStartAddress,
                lpParameter,
                dwCreationFlags,
                lpThreadId,
                ThreadStartAttrs::default(),
            )
        };
        if !handle.is_null() {
            return handle;
        }
        let error = last_error();
        if error != ERROR_NOT_ENOUGH_MEMORY || attempt >= 2 {
            if attempt > 0 || error == ERROR_NOT_ENOUGH_MEMORY {
                tracing::error!(
                    error,
                    stack = dwStackSize,
                    attempt,
                    "CreateThread: the title's thread could not be started"
                );
            }
            return handle;
        }
        attempt += 1;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[derive(Clone, Copy, Default)]
struct ThreadStartAttrs {
    affinity_mask: Option<usize>,
    ideal_processor: Option<PROCESSOR_NUMBER>,
}

const STARTUP_FAILED: u32 = 2;

/// # Safety
///
/// Same requirements as [`CreateThread`].
unsafe fn create_thread_with(
    _lpThreadAttributes: *const c_void,
    dwStackSize: usize,
    lpStartAddress: LPTHREAD_START_ROUTINE,
    lpParameter: *mut c_void,
    dwCreationFlags: u32,
    lpThreadId: *mut u32,
    start_attrs: ThreadStartAttrs,
) -> HANDLE {
    let Some(start_fn) = lpStartAddress else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    };
    let Some(stack) = stack_reserve_for(dwStackSize, dwCreationFlags, default_stack_reserve())
    else {
        set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return ptr::null_mut();
    };
    let suspended = (dwCreationFlags & CREATE_SUSPENDED) != 0;
    let Some(slot) = alloc_suspend_slot(u32::from(suspended)) else {
        set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return ptr::null_mut();
    };

    let obj = Arc::new(ThreadObj {
        tid: AtomicU32::new(0),
        registration: AtomicU64::new(pengvin_linux::thread::NO_REGISTRATION),
        pthread: AtomicUsize::new(0),
        suspend_slot: slot,
        running: AtomicBool::new(false),
        priority: AtomicI32::new(THREAD_PRIORITY_NORMAL),
        background: AtomicBool::new(false),
        ideal_processor: Mutex::new(start_attrs.ideal_processor.unwrap_or_default()),
        description: Mutex::new(String::new()),
        waitable: WaitableObject::new(WaitableState::thread()),
        startup_ready: AtomicU32::new(0),
        apc: crate::apc::ApcQueue::new(),
    });

    let Some(handle) = insert_handle(HandleEntry::Thread(Arc::clone(&obj))) else {
        set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return ptr::null_mut();
    };

    let param_raw = lpParameter as usize;
    let child_obj = Arc::clone(&obj);

    let spawn_res = pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Title {
            priority: THREAD_PRIORITY_NORMAL,
        },
        "title thread",
        stack,
        move || {
            if let Some(mask) = start_attrs.affinity_mask
                && !set_affinity_mask_tid(0, mask)
            {
                child_obj
                    .startup_ready
                    .store(STARTUP_FAILED, Ordering::Release);
                futex::wake(&child_obj.startup_ready, 1);
                return;
            }
            let tid = GetCurrentThreadId();
            // SAFETY: `pthread_self` has no preconditions.
            let pthread = unsafe { libc::pthread_self() } as usize;
            child_obj.registration.store(
                pengvin_linux::thread::current_registration(),
                Ordering::Release,
            );
            child_obj.tid.store(tid, Ordering::Release);
            child_obj.pthread.store(pthread, Ordering::Release);
            SUSPEND_SLOTS[child_obj.suspend_slot]
                .tid
                .store(tid, Ordering::Release);
            THREADS_BY_TID
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(tid, Arc::clone(&child_obj));

            child_obj.startup_ready.store(1, Ordering::Release);
            futex::wake(&child_obj.startup_ready, 1);

            let suspend_counter = &SUSPEND_SLOTS[child_obj.suspend_slot].count;
            loop {
                let c = suspend_counter.load(Ordering::Acquire);
                if c == 0 {
                    break;
                }
                let _ = futex::wait(suspend_counter, c, Deadline::Never);
            }

            child_obj.running.store(true, Ordering::Release);
            let (stack_low, stack_high) = current_stack_limits();
            invoke_on_thread_start(tid, stack_low, stack_high);

            // SAFETY: `run_start_catching_exit` installs a `_setjmp` landing pad
            // for `ExitThread` before invoking `start_fn`.
            let exit_code = unsafe { run_start_catching_exit(start_fn, param_raw as *mut c_void) };

            run_fls_callbacks_for_current_thread();
            abandon_current_thread_mutexes(tid);
            invoke_on_thread_exit(tid, exit_code);

            child_obj.running.store(false, Ordering::Release);
            // Mark exited (not free!) so no signal handler matches this TID and
            // the slot is not reused until `ThreadObj::drop` releases it.
            SUSPEND_SLOTS[child_obj.suspend_slot]
                .tid
                .store(SLOT_EXITED_TID, Ordering::Release);
            SUSPEND_SLOTS[child_obj.suspend_slot]
                .count
                .store(0, Ordering::Release);
            futex::wake(&SUSPEND_SLOTS[child_obj.suspend_slot].count, u32::MAX);
            THREADS_BY_TID
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&tid);
            child_obj.waitable.signal_thread_exit(exit_code);
        },
    );

    if spawn_res.is_err() {
        let _ = crate::sync::CloseHandle(handle);
        set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return ptr::null_mut();
    }

    while obj.startup_ready.load(Ordering::Acquire) == 0 {
        let _ = futex::wait(&obj.startup_ready, 0, Deadline::Never);
    }
    if obj.startup_ready.load(Ordering::Acquire) == STARTUP_FAILED {
        let _ = crate::sync::CloseHandle(handle);
        set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    }

    if !lpThreadId.is_null() {
        // SAFETY: caller guarantees `lpThreadId` is writable.
        unsafe { lpThreadId.write_unaligned(obj.tid.load(Ordering::Acquire)) };
    }
    handle
}

/// # Safety
///
/// Same requirements as [`CreateThread`]; `lpAttributeList` must be null or a
/// list built by [`InitializeProcThreadAttributeList`] /
/// [`UpdateProcThreadAttribute`] whose values are still readable.
pub unsafe extern "win64" fn CreateRemoteThreadEx(
    hProcess: HANDLE,
    lpThreadAttributes: *const c_void,
    dwStackSize: usize,
    lpStartAddress: LPTHREAD_START_ROUTINE,
    lpParameter: *mut c_void,
    dwCreationFlags: u32,
    lpAttributeList: *const c_void,
    lpThreadId: *mut u32,
) -> HANDLE {
    if hProcess != CURRENT_PROCESS_HANDLE && !hProcess.is_null() {
        set_last_error(ERROR_ACCESS_DENIED);
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `lpAttributeList` is null or a built list.
    let start_attrs = match unsafe { thread_start_attrs(lpAttributeList) } {
        Ok(attrs) => attrs,
        Err(code) => {
            set_last_error(code);
            return ptr::null_mut();
        }
    };
    // SAFETY: forwarding caller's arguments.
    unsafe {
        create_thread_with(
            lpThreadAttributes,
            dwStackSize,
            lpStartAddress,
            lpParameter,
            dwCreationFlags,
            lpThreadId,
            start_attrs,
        )
    }
}

/// Jumping back to the trampoline skips intermediate Rust frames without dropping them: HLE code
/// must not hold lock guards or other `Drop` resources across a path that calls `ExitThread`.
pub extern "win64" fn ExitThread(dwExitCode: u32) -> ! {
    let frame = EXIT_FRAME_CTX.with(Cell::get);
    if !frame.is_null() {
        // SAFETY: `frame` was populated by `pengvin_win32_thread_enter` above
        // us on this thread's stack.
        unsafe { pengvin_win32_thread_exit(frame, dwExitCode) };
    }
    let tid = GetCurrentThreadId();
    run_fls_callbacks_for_current_thread();
    abandon_current_thread_mutexes(tid);
    invoke_on_thread_exit(tid, dwExitCode);
    // `pthread_exit` does not come back through the registration's guard: leave the registry here.
    pengvin_linux::thread::forget_current();
    // SAFETY: terminates only the calling external thread.
    unsafe { libc::pthread_exit(dwExitCode as usize as *mut c_void) };
}

pub extern "win64" fn ExitProcess(uExitCode: u32) -> ! {
    std::process::exit(uExitCode as i32)
}

/// # Safety
///
/// `lpExitCode` must be null or point to a writable `u32`.
pub unsafe extern "win64" fn GetExitCodeThread(hThread: HANDLE, lpExitCode: *mut u32) -> BOOL {
    if lpExitCode.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let Some(obj) = resolve_thread_obj(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    let code = obj.waitable.thread_exit_code().unwrap_or(STILL_ACTIVE);
    // SAFETY: caller guarantees `lpExitCode` is writable.
    unsafe { lpExitCode.write_unaligned(code) };
    TRUE
}

pub extern "win64" fn SuspendThread(hThread: HANDLE) -> u32 {
    let Some(obj) = resolve_thread_obj(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return u32::MAX;
    };
    if obj.waitable.thread_exit_code().is_some() {
        set_last_error(ERROR_INVALID_HANDLE);
        return u32::MAX;
    }
    let slot = &SUSPEND_SLOTS[obj.suspend_slot];
    let prev = slot.count.fetch_add(1, Ordering::SeqCst);
    let target_tid = obj.tid.load(Ordering::Acquire);
    if target_tid == GetCurrentThreadId() {
        loop {
            let c = slot.count.load(Ordering::Acquire);
            if c == 0 {
                break;
            }
            let _ = futex::wait(&slot.count, c, Deadline::Never);
        }
        return prev;
    }
    if prev == 0 && obj.running.load(Ordering::Acquire) {
        ensure_suspend_signal_handler();
        // SAFETY: sending a tagged `SIGUSR2` via `SYS_rt_tgsigqueueinfo` to a
        // live thread in our own process; `suspend_signal_handler` checks
        // `SUSPEND_SIG_TAG` so only foreign signals chain to previous handlers.
        unsafe {
            let pid = std::process::id() as libc::pid_t;
            let info = RtSigInfo {
                si_signo: libc::SIGUSR2,
                si_errno: 0,
                si_code: libc::SI_QUEUE,
                _pad0: 0,
                si_pid: pid,
                si_uid: pengvin_linux::sys::uid(),
                si_value: SUSPEND_SIG_TAG,
                _pad: [0; 128 - 32],
            };
            libc::syscall(
                libc::SYS_rt_tgsigqueueinfo,
                pid,
                target_tid as libc::c_int,
                libc::SIGUSR2,
                &info as *const RtSigInfo,
            );
        }
    }
    prev
}

pub extern "win64" fn ResumeThread(hThread: HANDLE) -> u32 {
    let Some(obj) = resolve_thread_obj(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return u32::MAX;
    };
    if obj.waitable.thread_exit_code().is_some() {
        set_last_error(ERROR_INVALID_HANDLE);
        return u32::MAX;
    }
    let slot = &SUSPEND_SLOTS[obj.suspend_slot];
    let mut cur = slot.count.load(Ordering::Acquire);
    loop {
        if cur == 0 {
            return 0;
        }
        match slot
            .count
            .compare_exchange_weak(cur, cur - 1, Ordering::SeqCst, Ordering::Relaxed)
        {
            Ok(_) => {
                if cur == 1 {
                    futex::wake(&slot.count, u32::MAX);
                }
                return cur;
            }
            Err(next) => cur = next,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GROUP_AFFINITY {
    pub Mask: usize,
    pub Group: u16,
    pub Reserved: [u16; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PROCESSOR_NUMBER {
    pub Group: u16,
    pub Number: u8,
    pub Reserved: u8,
}

fn linux_tid_for_handle(hThread: HANDLE) -> Option<libc::pid_t> {
    if hThread == CURRENT_THREAD_HANDLE {
        Some(0)
    } else {
        let obj = lookup_thread_handle(hThread)?;
        if obj.waitable.thread_exit_code().is_some() {
            return None;
        }
        Some(obj.tid.load(Ordering::Acquire) as libc::pid_t)
    }
}

fn get_affinity_mask_tid(tid: libc::pid_t) -> Option<usize> {
    pengvin_linux::sys::affinity(tid)
        .ok()
        .map(|mask| mask[0] as usize)
}

fn set_affinity_mask_tid(tid: libc::pid_t, mask: usize) -> bool {
    if mask == 0 {
        return false;
    }
    let mut set: pengvin_linux::sys::CpuMask = [0; _];
    set[0] = mask as u64;
    if pengvin_linux::sys::set_affinity(tid, &set).is_ok() {
        return true;
    }
    let allowed = pengvin_linux::cpu::host()
        .1
        .all()
        .iter()
        .filter(|&cpu| cpu < 64)
        .fold(0u64, |bits, cpu| bits | 1 << cpu);
    let chosen = match allowed & mask as u64 {
        0 => allowed,
        some => some,
    };
    if chosen == 0 {
        return false;
    }
    set[0] = chosen;
    pengvin_linux::sys::set_affinity(tid, &set).is_ok()
}

pub extern "win64" fn SetThreadAffinityMask(hThread: HANDLE, dwThreadAffinityMask: usize) -> usize {
    let Some(tid) = linux_tid_for_handle(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let Some(prev) = get_affinity_mask_tid(tid) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    if !set_affinity_mask_tid(tid, dwThreadAffinityMask) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    prev
}

/// # Safety
///
/// `GroupAffinity` must be null or point to a writable [`GROUP_AFFINITY`].
pub unsafe extern "win64" fn GetThreadGroupAffinity(
    hThread: HANDLE,
    GroupAffinity: *mut GROUP_AFFINITY,
) -> BOOL {
    if GroupAffinity.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let Some(tid) = linux_tid_for_handle(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    let Some(mask) = get_affinity_mask_tid(tid) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    let out = GROUP_AFFINITY {
        Mask: mask,
        Group: 0,
        Reserved: [0; 3],
    };
    // SAFETY: caller guarantees `GroupAffinity` is writable.
    unsafe { GroupAffinity.write_unaligned(out) };
    TRUE
}

/// # Safety
///
/// `GroupAffinity` must be readable and `PreviousGroupAffinity` (if non-null)
/// must be writable.
pub unsafe extern "win64" fn SetThreadGroupAffinity(
    hThread: HANDLE,
    GroupAffinity: *const GROUP_AFFINITY,
    PreviousGroupAffinity: *mut GROUP_AFFINITY,
) -> BOOL {
    if GroupAffinity.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller guarantees `GroupAffinity` is readable.
    let asked = unsafe { GroupAffinity.read_unaligned() };
    if asked.Group != 0 || asked.Mask == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let Some(tid) = linux_tid_for_handle(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    let Some(prev_mask) = get_affinity_mask_tid(tid) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    if !set_affinity_mask_tid(tid, asked.Mask) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    if !PreviousGroupAffinity.is_null() {
        let prev = GROUP_AFFINITY {
            Mask: prev_mask,
            Group: 0,
            Reserved: [0; 3],
        };
        // SAFETY: caller guarantees `PreviousGroupAffinity` is writable.
        unsafe { PreviousGroupAffinity.write_unaligned(prev) };
    }
    TRUE
}

pub fn linux_tid(hThread: HANDLE) -> Option<libc::pid_t> {
    linux_tid_for_handle(hThread)
}

/// # Safety
///
/// `lpIdealProcessor` must be readable and `lpPreviousIdealProcessor` (if
/// non-null) must be writable.
pub unsafe extern "win64" fn SetThreadIdealProcessorEx(
    hThread: HANDLE,
    lpIdealProcessor: *const PROCESSOR_NUMBER,
    lpPreviousIdealProcessor: *mut PROCESSOR_NUMBER,
) -> BOOL {
    if lpIdealProcessor.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let Some(obj) = resolve_thread_obj(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    // SAFETY: caller guarantees `lpIdealProcessor` is readable.
    let ideal = unsafe { lpIdealProcessor.read_unaligned() };
    let mut slot = obj
        .ideal_processor
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prev = *slot;
    *slot = ideal;
    drop(slot);
    if !lpPreviousIdealProcessor.is_null() {
        // SAFETY: caller guarantees `lpPreviousIdealProcessor` is writable.
        unsafe { lpPreviousIdealProcessor.write_unaligned(prev) };
    }
    TRUE
}

fn is_valid_windows_priority(priority: i32) -> bool {
    matches!(priority, -15..=15)
}

/// Not levels: the calling thread enters or leaves background processing and
/// keeps its level.
const THREAD_MODE_BACKGROUND_BEGIN: i32 = 0x0001_0000;
const THREAD_MODE_BACKGROUND_END: i32 = 0x0002_0000;

fn set_background_mode(hThread: HANDLE, enter: bool) -> BOOL {
    let Some(obj) = resolve_thread_obj(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    // Windows takes these for the calling thread only.
    if obj.tid.load(Ordering::Acquire) != GetCurrentThreadId() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    if obj.background.swap(enter, Ordering::AcqRel) == enter {
        set_last_error(if enter {
            ERROR_THREAD_MODE_ALREADY_BACKGROUND
        } else {
            ERROR_THREAD_MODE_NOT_BACKGROUND
        });
        return FALSE;
    }
    TRUE
}

/// `SetThreadPriority`: validates and records the requested Windows priority
/// level (record-only so unprivileged Linux processes are never irreversibly
/// trapped at a positive `nice` value when a thread later raises priority back).
pub extern "win64" fn SetThreadPriority(hThread: HANDLE, nPriority: i32) -> BOOL {
    if matches!(
        nPriority,
        THREAD_MODE_BACKGROUND_BEGIN | THREAD_MODE_BACKGROUND_END
    ) {
        return set_background_mode(hThread, nPriority == THREAD_MODE_BACKGROUND_BEGIN);
    }
    if !is_valid_windows_priority(nPriority) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let Some(obj) = resolve_thread_obj(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    obj.priority.store(nPriority, Ordering::Release);
    pengvin_linux::thread::set_title_priority(
        obj.tid.load(Ordering::Acquire),
        obj.registration.load(Ordering::Acquire),
        nPriority,
    );
    TRUE
}

pub extern "win64" fn GetThreadPriority(hThread: HANDLE) -> i32 {
    let Some(obj) = resolve_thread_obj(hThread) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return THREAD_PRIORITY_ERROR_RETURN;
    };
    obj.priority.load(Ordering::Acquire)
}

/// # Safety
///
/// `lpThreadDescription` must be null or a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn SetThreadDescription(
    hThread: HANDLE,
    lpThreadDescription: *const u16,
) -> HRESULT {
    let Some(obj) = resolve_thread_obj(hThread) else {
        return E_INVALIDARG;
    };
    // SAFETY: caller guarantees `lpThreadDescription` is null or NUL-terminated UTF-16.
    let desc = unsafe { decode_wide_name(lpThreadDescription) }.unwrap_or_default();
    *obj.description.lock().unwrap_or_else(|e| e.into_inner()) = desc.clone();
    pengvin_probe::name(
        pengvin_probe::NAME_THREAD,
        u64::from(obj.tid.load(Ordering::Acquire)),
        &desc,
    );

    // Linux `pthread_setname_np` limits names to 15 bytes + NUL.
    let mut trunc = desc.as_bytes();
    if trunc.len() > 15 {
        trunc = &trunc[..15];
    }
    let clean: Vec<u8> = trunc.iter().copied().filter(|&b| b != 0).collect();
    if let Ok(cstr) = CString::new(clean) {
        let pthread = obj.pthread.load(Ordering::Acquire) as libc::pthread_t;
        if pthread != 0 && obj.waitable.thread_exit_code().is_none() {
            // SAFETY: live pthread and NUL-terminated <= 15-byte string.
            let _ = unsafe { libc::pthread_setname_np(pthread, cstr.as_ptr()) };
        }
    }
    S_OK
}

pub fn thread_description(hThread: HANDLE) -> Option<String> {
    let obj = resolve_thread_obj(hThread)?;
    Some(
        obj.description
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
    )
}

/// The description the title set on the live thread `tid`, or `None` when it set none.
pub fn description_for_tid(tid: u32) -> Option<String> {
    let obj = THREADS_BY_TID
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&tid)
        .cloned()?;
    let description = obj
        .description
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    (!description.is_empty()).then_some(description)
}

pub extern "win64" fn SetProcessPriorityBoost(
    hProcess: HANDLE,
    _bDisablePriorityBoost: BOOL,
) -> BOOL {
    if hProcess != CURRENT_PROCESS_HANDLE && !hProcess.is_null() {
        set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    }
    TRUE
}

const MAX_TLS_SLOTS: usize = 1088; // Windows: 64 direct + 1024 expansion slots.
const MAX_FLS_SLOTS: usize = 1024;

#[derive(Clone, Copy)]
struct LocalSlot {
    value: *mut c_void,
    generation: u32,
}

impl LocalSlot {
    const EMPTY: Self = Self {
        value: ptr::null_mut(),
        generation: 0,
    };
}

/// Odd generation = allocated; even generation = free.
static TLS_GENERATIONS: [AtomicU32; MAX_TLS_SLOTS] = [const { AtomicU32::new(0) }; MAX_TLS_SLOTS];
static TLS_ALLOC_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static TLS_VALUES: RefCell<Vec<LocalSlot>> = const { RefCell::new(Vec::new()) };
}

pub extern "win64" fn TlsAlloc() -> u32 {
    let _g = TLS_ALLOC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (idx, slot) in TLS_GENERATIONS.iter().enumerate() {
        let generation = slot.load(Ordering::Relaxed);
        if (generation & 1) == 0 {
            let next = generation.wrapping_add(1);
            slot.store(next, Ordering::Release);
            return idx as u32;
        }
    }
    set_last_error(ERROR_NOT_ENOUGH_MEMORY);
    TLS_OUT_OF_INDEXES
}

pub extern "win64" fn TlsFree(dwTlsIndex: u32) -> BOOL {
    let idx = dwTlsIndex as usize;
    if idx >= MAX_TLS_SLOTS {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let _g = TLS_ALLOC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let generation = TLS_GENERATIONS[idx].load(Ordering::Relaxed);
    if (generation & 1) == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // Advance to the next even generation so any thread holding a cached value
    // from this allocation will observe a mismatch if the slot is reused.
    TLS_GENERATIONS[idx].store(generation.wrapping_add(1), Ordering::Release);
    TRUE
}

/// `TlsGetValue`: always clears `LastError` to `0` on a valid index (matching
/// Windows semantics).
pub extern "win64" fn TlsGetValue(dwTlsIndex: u32) -> *mut c_void {
    let idx = dwTlsIndex as usize;
    if idx >= MAX_TLS_SLOTS {
        set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    }
    let generation = TLS_GENERATIONS[idx].load(Ordering::Acquire);
    set_last_error(ERROR_SUCCESS);
    if (generation & 1) == 0 {
        return ptr::null_mut();
    }
    TLS_VALUES.with(|vals| {
        let vals = vals.borrow();
        match vals.get(idx) {
            Some(entry) if entry.generation == generation => entry.value,
            _ => ptr::null_mut(),
        }
    })
}

pub extern "win64" fn TlsSetValue(dwTlsIndex: u32, lpTlsValue: *mut c_void) -> BOOL {
    let idx = dwTlsIndex as usize;
    if idx >= MAX_TLS_SLOTS {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let generation = TLS_GENERATIONS[idx].load(Ordering::Acquire);
    if (generation & 1) == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    TLS_VALUES.with(|vals| {
        let mut vals = vals.borrow_mut();
        if vals.len() <= idx {
            vals.resize(idx + 1, LocalSlot::EMPTY);
        }
        vals[idx] = LocalSlot {
            value: lpTlsValue,
            generation,
        };
    });
    TRUE
}

struct FlsMeta {
    generation: u32,
    callback: PFLS_CALLBACK_FUNCTION,
}

impl FlsMeta {
    const FREE: Self = Self {
        generation: 0,
        callback: None,
    };
}

static FLS_SLOTS: Mutex<[FlsMeta; MAX_FLS_SLOTS]> =
    Mutex::new([const { FlsMeta::FREE }; MAX_FLS_SLOTS]);
static FLS_GENERATIONS: [AtomicU32; MAX_FLS_SLOTS] = [const { AtomicU32::new(0) }; MAX_FLS_SLOTS];

thread_local! {
    static FLS_VALUES: RefCell<Vec<LocalSlot>> = const { RefCell::new(Vec::new()) };
}

/// # Safety
///
/// `lpCallback`, if `Some`, must be a valid `win64` FLS destructor callback.
pub unsafe extern "win64" fn FlsAlloc(lpCallback: PFLS_CALLBACK_FUNCTION) -> u32 {
    let mut slots = FLS_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    for (idx, meta) in slots.iter_mut().enumerate() {
        if (meta.generation & 1) == 0 {
            let next = meta.generation.wrapping_add(1);
            meta.generation = next;
            meta.callback = lpCallback;
            FLS_GENERATIONS[idx].store(next, Ordering::Release);
            return idx as u32;
        }
    }
    set_last_error(ERROR_NOT_ENOUGH_MEMORY);
    FLS_OUT_OF_INDEXES
}

pub extern "win64" fn FlsFree(dwFlsIndex: u32) -> BOOL {
    let idx = dwFlsIndex as usize;
    if idx >= MAX_FLS_SLOTS {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let (old_gen, callback) = {
        let mut slots = FLS_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        let meta = &mut slots[idx];
        if (meta.generation & 1) == 0 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return FALSE;
        }
        let old_gen = meta.generation;
        let cb = meta.callback.take();
        meta.generation = old_gen.wrapping_add(1);
        FLS_GENERATIONS[idx].store(meta.generation, Ordering::Release);
        (old_gen, cb)
    };
    let val = FLS_VALUES.with(|vals| {
        let mut vals = vals.borrow_mut();
        match vals.get_mut(idx) {
            Some(entry) if entry.generation == old_gen => {
                let v = entry.value;
                *entry = LocalSlot::EMPTY;
                v
            }
            _ => ptr::null_mut(),
        }
    });
    if !val.is_null()
        && let Some(cb) = callback
    {
        // SAFETY: invoking caller-registered FLS destructor on non-null value.
        unsafe { cb(val) };
    }
    TRUE
}

pub extern "win64" fn FlsGetValue(dwFlsIndex: u32) -> *mut c_void {
    let idx = dwFlsIndex as usize;
    if idx >= MAX_FLS_SLOTS {
        set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    }
    let generation = FLS_GENERATIONS[idx].load(Ordering::Acquire);
    set_last_error(ERROR_SUCCESS);
    if (generation & 1) == 0 {
        return ptr::null_mut();
    }
    FLS_VALUES.with(|vals| {
        let vals = vals.borrow();
        match vals.get(idx) {
            Some(entry) if entry.generation == generation => entry.value,
            _ => ptr::null_mut(),
        }
    })
}

pub extern "win64" fn FlsSetValue(dwFlsIndex: u32, lpFlsData: *mut c_void) -> BOOL {
    let idx = dwFlsIndex as usize;
    if idx >= MAX_FLS_SLOTS {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let generation = FLS_GENERATIONS[idx].load(Ordering::Acquire);
    if (generation & 1) == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    FLS_VALUES.with(|vals| {
        let mut vals = vals.borrow_mut();
        if vals.len() <= idx {
            vals.resize(idx + 1, LocalSlot::EMPTY);
        }
        vals[idx] = LocalSlot {
            value: lpFlsData,
            generation,
        };
    });
    TRUE
}

fn run_fls_callbacks_for_current_thread() {
    let snapshot: Vec<(usize, *mut c_void, u32)> = FLS_VALUES.with(|vals| {
        let mut vals = vals.borrow_mut();
        let mut out = Vec::new();
        for (idx, entry) in vals.iter_mut().enumerate() {
            if !entry.value.is_null() && (entry.generation & 1) == 1 {
                out.push((idx, entry.value, entry.generation));
                *entry = LocalSlot::EMPTY;
            }
        }
        out
    });
    if snapshot.is_empty() {
        return;
    }
    let callbacks: Vec<(PFLS_CALLBACK_FUNCTION, *mut c_void)> = {
        let slots = FLS_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        snapshot
            .into_iter()
            .filter_map(|(idx, val, generation)| {
                let meta = &slots[idx];
                (meta.generation == generation).then_some((meta.callback, val))
            })
            .collect()
    };
    for (cb, val) in callbacks {
        if let Some(cb) = cb {
            // SAFETY: invoking caller-registered FLS destructor on thread exit.
            unsafe { cb(val) };
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SYSTEM_INFO {
    pub wProcessorArchitecture: u16,
    pub wReserved: u16,
    pub dwPageSize: u32,
    pub lpMinimumApplicationAddress: *mut c_void,
    pub lpMaximumApplicationAddress: *mut c_void,
    pub dwActiveProcessorMask: usize,
    pub dwNumberOfProcessors: u32,
    pub dwProcessorType: u32,
    pub dwAllocationGranularity: u32,
    pub wProcessorLevel: u16,
    pub wProcessorRevision: u16,
}

const PROCESSOR_ARCHITECTURE_AMD64: u16 = 9;
const PROCESSOR_AMD_X8664: u32 = 8664;

/// # Safety
///
/// `lpSystemInfo` must be null or point to a writable [`SYSTEM_INFO`].
pub unsafe extern "win64" fn GetNativeSystemInfo(lpSystemInfo: *mut SYSTEM_INFO) {
    if lpSystemInfo.is_null() {
        return;
    }
    // SAFETY: `sysconf(_SC_NPROCESSORS_ONLN)` has no preconditions.
    let ncpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as u32;
    let mask = if ncpus >= usize::BITS {
        usize::MAX
    } else {
        (1usize << ncpus) - 1
    };
    let info = SYSTEM_INFO {
        wProcessorArchitecture: PROCESSOR_ARCHITECTURE_AMD64,
        wReserved: 0,
        dwPageSize: 4096,
        lpMinimumApplicationAddress: 0x0001_0000usize as *mut c_void,
        lpMaximumApplicationAddress: 0x0000_7FFF_FFFE_FFFFusize as *mut c_void,
        dwActiveProcessorMask: mask,
        dwNumberOfProcessors: ncpus,
        dwProcessorType: PROCESSOR_AMD_X8664,
        dwAllocationGranularity: 65536,
        wProcessorLevel: 6,
        wProcessorRevision: 0,
    };
    // SAFETY: caller guarantees `lpSystemInfo` is writable.
    unsafe { lpSystemInfo.write_unaligned(info) };
}

pub extern "win64" fn IsProcessorFeaturePresent(ProcessorFeature: u32) -> BOOL {
    let supported = match ProcessorFeature {
        2 => true,
        3 => std::arch::is_x86_feature_detected!("mmx"),
        6 => std::arch::is_x86_feature_detected!("sse"),
        8 => true,
        9 => true,
        10 => std::arch::is_x86_feature_detected!("sse2"),
        12 => true,
        13 => std::arch::is_x86_feature_detected!("sse3"),
        14 => std::arch::is_x86_feature_detected!("cmpxchg16b"),
        17 => std::arch::is_x86_feature_detected!("xsave"),
        23 => true,
        28 => std::arch::is_x86_feature_detected!("rdrand"),
        32 => true,
        36 => std::arch::is_x86_feature_detected!("ssse3"),
        37 => std::arch::is_x86_feature_detected!("sse4.1"),
        38 => std::arch::is_x86_feature_detected!("sse4.2"),
        39 => std::arch::is_x86_feature_detected!("avx"),
        40 => std::arch::is_x86_feature_detected!("avx2"),
        _ => false,
    };
    BOOL::from(supported)
}

const MEMBARRIER_CMD_PRIVATE_EXPEDITED: libc::c_int = 1 << 3;
const MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED: libc::c_int = 1 << 4;

static MEMBARRIER_INIT: Once = Once::new();
static MEMBARRIER_SUPPORTED: AtomicBool = AtomicBool::new(false);

pub extern "win64" fn FlushProcessWriteBuffers() {
    MEMBARRIER_INIT.call_once(|| {
        // SAFETY: `SYS_membarrier` registration takes no pointers.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_membarrier,
                MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED,
                0,
                0,
            )
        };
        if rc == 0 {
            MEMBARRIER_SUPPORTED.store(true, Ordering::Release);
        }
    });
    if MEMBARRIER_SUPPORTED.load(Ordering::Acquire) {
        // SAFETY: private expedited membarrier was successfully registered.
        let rc =
            unsafe { libc::syscall(libc::SYS_membarrier, MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0, 0) };
        if rc == 0 {
            return;
        }
    }
    std::sync::atomic::fence(Ordering::SeqCst);
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MEMORYSTATUSEX {
    pub dwLength: u32,
    pub dwMemoryLoad: u32,
    pub ullTotalPhys: u64,
    pub ullAvailPhys: u64,
    pub ullTotalPageFile: u64,
    pub ullAvailPageFile: u64,
    pub ullTotalVirtual: u64,
    pub ullAvailVirtual: u64,
    pub ullAvailExtendedVirtual: u64,
}

const _: () = assert!(size_of::<MEMORYSTATUSEX>() == 64);

fn parse_proc_meminfo_bytes() -> Option<(u64, u64, u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut mem_total = None;
    let mut mem_avail = None;
    let mut swap_total = 0u64;
    let mut swap_free = 0u64;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let kib = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let bytes = kib.saturating_mul(1024);
        match key {
            "MemTotal" => mem_total = Some(bytes),
            "MemAvailable" => mem_avail = Some(bytes),
            "SwapTotal" => swap_total = bytes,
            "SwapFree" => swap_free = bytes,
            _ => {}
        }
    }
    let total = mem_total?;
    let avail = mem_avail.unwrap_or(total);
    Some((
        total,
        avail,
        total.saturating_add(swap_total),
        avail.saturating_add(swap_free),
    ))
}

/// # Safety
///
/// `lpBuffer` must be null or point to a writable [`MEMORYSTATUSEX`] whose
/// `dwLength` is initialized to `size_of::<MEMORYSTATUSEX>()`.
pub unsafe extern "win64" fn GlobalMemoryStatusEx(lpBuffer: *mut MEMORYSTATUSEX) -> BOOL {
    pengvin_probe::tally!("memory: the title asks GlobalMemoryStatusEx", 1);
    if lpBuffer.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller guarantees `lpBuffer` is readable/writable.
    let len = unsafe { (*lpBuffer).dwLength } as usize;
    if len != size_of::<MEMORYSTATUSEX>() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let (total_phys, avail_phys, total_page, avail_page) =
        parse_proc_meminfo_bytes().unwrap_or((16 << 30, 8 << 30, 16 << 30, 8 << 30));
    let load = (total_phys.saturating_sub(avail_phys))
        .saturating_mul(100)
        .checked_div(total_phys)
        .unwrap_or(0)
        .min(100) as u32;
    const USER_VA: u64 = 1u64 << 47;
    let out = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: load,
        ullTotalPhys: total_phys,
        ullAvailPhys: avail_phys,
        ullTotalPageFile: total_page,
        ullAvailPageFile: avail_page,
        ullTotalVirtual: USER_VA,
        ullAvailVirtual: USER_VA,
        ullAvailExtendedVirtual: 0,
    };
    // SAFETY: caller guarantees `lpBuffer` is writable.
    unsafe { lpBuffer.write_unaligned(out) };
    TRUE
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct STARTUPINFOW {
    pub cb: u32,
    pub lpReserved: *mut u16,
    pub lpDesktop: *mut u16,
    pub lpTitle: *mut u16,
    pub dwX: u32,
    pub dwY: u32,
    pub dwXSize: u32,
    pub dwYSize: u32,
    pub dwXCountChars: u32,
    pub dwYCountChars: u32,
    pub dwFillAttribute: u32,
    pub dwFlags: u32,
    pub wShowWindow: u16,
    pub cbReserved2: u16,
    pub lpReserved2: *mut u8,
    pub hStdInput: HANDLE,
    pub hStdOutput: HANDLE,
    pub hStdError: HANDLE,
}

const _: () = assert!(size_of::<STARTUPINFOW>() == 104);

/// # Safety
///
/// `lpStartupInfo` must be null or point to a writable [`STARTUPINFOW`].
pub unsafe extern "win64" fn GetStartupInfoW(lpStartupInfo: *mut STARTUPINFOW) {
    if lpStartupInfo.is_null() {
        return;
    }
    // SAFETY: `STARTUPINFOW` is POD; all-zero with `cb` set is valid.
    let mut info: STARTUPINFOW = unsafe { std::mem::zeroed() };
    info.cb = size_of::<STARTUPINFOW>() as u32;
    // SAFETY: caller guarantees `lpStartupInfo` is writable.
    unsafe { lpStartupInfo.write_unaligned(info) };
}

const ERROR_BAD_LENGTH: u32 = 24;
const ERROR_GEN_FAILURE: u32 = 31;
const ERROR_NOT_SUPPORTED: u32 = 50;
const ERROR_OBJECT_NAME_EXISTS: u32 = 5010;

pub const PROC_THREAD_ATTRIBUTE_NUMBER: usize = 0x0000_FFFF;
pub const PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY: usize = 0x0003_0003;
pub const PROC_THREAD_ATTRIBUTE_IDEAL_PROCESSOR: usize = 0x0003_0005;

/// Header of a `PROC_THREAD_ATTRIBUTE_LIST`, laid out as Wine's
/// `struct _PROC_THREAD_ATTRIBUTE_LIST` (24 bytes, then `size` entries).
#[repr(C)]
#[derive(Clone, Copy)]
struct ProcThreadAttrList {
    mask: u32,
    size: u32,
    count: u32,
    pad: u32,
    unk: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcThreadAttrEntry {
    attr: usize,
    size: usize,
    value: *const c_void,
}

fn proc_thread_attr_size(attr: usize) -> Option<usize> {
    match attr {
        PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY => Some(size_of::<GROUP_AFFINITY>()),
        PROC_THREAD_ATTRIBUTE_IDEAL_PROCESSOR => Some(size_of::<PROCESSOR_NUMBER>()),
        _ => None,
    }
}

/// # Safety
///
/// `list` must be null or a list built by [`InitializeProcThreadAttributeList`]
/// / [`UpdateProcThreadAttribute`] whose values are still readable.
unsafe fn thread_start_attrs(list: *const c_void) -> Result<ThreadStartAttrs, u32> {
    let mut out = ThreadStartAttrs::default();
    if list.is_null() {
        return Ok(out);
    }
    // SAFETY: caller guarantees an initialized list header.
    let hdr = unsafe { (list as *const ProcThreadAttrList).read_unaligned() };
    let entries =
        list.wrapping_byte_add(size_of::<ProcThreadAttrList>()) as *const ProcThreadAttrEntry;
    for i in 0..hdr.count.min(hdr.size) as usize {
        // SAFETY: `i < count <= size`, inside the caller's buffer.
        let e = unsafe { entries.add(i).read_unaligned() };
        if e.value.is_null() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        match e.attr {
            PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY => {
                // SAFETY: `UpdateProcThreadAttribute` checked `cbSize` is 16.
                let ga = unsafe { (e.value as *const GROUP_AFFINITY).read_unaligned() };
                if ga.Group != 0 || ga.Reserved != [0; 3] || ga.Mask == 0 {
                    return Err(ERROR_INVALID_PARAMETER);
                }
                out.affinity_mask = Some(ga.Mask);
            }
            PROC_THREAD_ATTRIBUTE_IDEAL_PROCESSOR => {
                // SAFETY: `UpdateProcThreadAttribute` checked `cbSize` is 4.
                let ideal = unsafe { (e.value as *const PROCESSOR_NUMBER).read_unaligned() };
                out.ideal_processor = Some(ideal);
            }
            _ => return Err(ERROR_NOT_SUPPORTED),
        }
    }
    Ok(out)
}

/// # Safety
///
/// `lpSize` must be writable; when `lpAttributeList` is non-null, it must point
/// to at least `*lpSize` writable bytes.
pub unsafe extern "win64" fn InitializeProcThreadAttributeList(
    lpAttributeList: *mut c_void,
    dwAttributeCount: u32,
    dwFlags: u32,
    lpSize: *mut usize,
) -> BOOL {
    if dwFlags != 0 || lpSize.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let needed = size_of::<ProcThreadAttrList>()
        + (dwAttributeCount as usize) * size_of::<ProcThreadAttrEntry>();
    // SAFETY: caller guarantees `lpSize` is readable/writable.
    let avail = unsafe { lpSize.read_unaligned() };
    unsafe { lpSize.write_unaligned(needed) };
    if lpAttributeList.is_null() || avail < needed {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return FALSE;
    }
    // SAFETY: `lpAttributeList` has at least `needed` writable bytes.
    unsafe {
        ptr::write_bytes(lpAttributeList as *mut u8, 0, needed);
        (lpAttributeList as *mut ProcThreadAttrList).write_unaligned(ProcThreadAttrList {
            mask: 0,
            size: dwAttributeCount,
            count: 0,
            pad: 0,
            unk: 0,
        });
    }
    TRUE
}

/// # Safety
///
/// `lpAttributeList` must have been initialized by
/// [`InitializeProcThreadAttributeList`].
pub unsafe extern "win64" fn UpdateProcThreadAttribute(
    lpAttributeList: *mut c_void,
    dwFlags: u32,
    Attribute: usize,
    lpValue: *const c_void,
    cbSize: usize,
    _lpPreviousValue: *mut c_void,
    _lpReturnSize: *mut usize,
) -> BOOL {
    if lpAttributeList.is_null() || dwFlags != 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let hdr_ptr = lpAttributeList as *mut ProcThreadAttrList;
    // SAFETY: initialized header at start of `lpAttributeList`.
    let mut hdr = unsafe { hdr_ptr.read_unaligned() };
    if hdr.count >= hdr.size {
        set_last_error(ERROR_GEN_FAILURE);
        return FALSE;
    }
    match proc_thread_attr_size(Attribute) {
        None => {
            set_last_error(ERROR_NOT_SUPPORTED);
            return FALSE;
        }
        Some(size) if size != cbSize => {
            set_last_error(ERROR_BAD_LENGTH);
            return FALSE;
        }
        Some(_) => {}
    }
    let bit = 1u32 << (Attribute & PROC_THREAD_ATTRIBUTE_NUMBER);
    if hdr.mask & bit != 0 {
        set_last_error(ERROR_OBJECT_NAME_EXISTS);
        return FALSE;
    }
    let entry = ProcThreadAttrEntry {
        attr: Attribute,
        size: cbSize,
        value: lpValue,
    };
    // SAFETY: `count < size`, so the entry lies inside the caller's buffer.
    unsafe {
        (lpAttributeList.byte_add(size_of::<ProcThreadAttrList>()) as *mut ProcThreadAttrEntry)
            .add(hdr.count as usize)
            .write_unaligned(entry);
    }
    hdr.mask |= bit;
    hdr.count += 1;
    // SAFETY: updating the header in place.
    unsafe { hdr_ptr.write_unaligned(hdr) };
    TRUE
}

/// # Safety
///
/// `lpAttributeList` must be null or initialized by
/// [`InitializeProcThreadAttributeList`].
pub unsafe extern "win64" fn DeleteProcThreadAttributeList(lpAttributeList: *mut c_void) {
    if lpAttributeList.is_null() {
        return;
    }
    // SAFETY: zeroing header of initialized list.
    unsafe {
        (lpAttributeList as *mut ProcThreadAttrList).write_unaligned(ProcThreadAttrList {
            mask: 0,
            size: 0,
            count: 0,
            pad: 0,
            unk: 0,
        });
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
    pub ProcessorMask: usize,
    pub Relationship: i32,
    pub _pad: u32,
    pub Payload: [u64; 2],
}

const _: () = assert!(size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>() == 32);

const RELATION_PROCESSOR_CORE: i32 = 0;
const RELATION_NUMA_NODE: i32 = 1;
const RELATION_CACHE: i32 = 2;
const RELATION_PROCESSOR_PACKAGE: i32 = 3;
const RELATION_GROUP: i32 = 4;
const RELATION_ALL: i32 = 0xFFFF;
const LTP_PC_SMT: u8 = 1;

const CACHE_UNIFIED: i32 = 0;
const CACHE_INSTRUCTION: i32 = 1;
const CACHE_DATA: i32 = 2;
const CACHE_TRACE: i32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CacheDesc {
    level: u8,
    associativity: u8,
    line_size: u16,
    size_bytes: u32,
    cache_type: i32,
    mask: usize,
}

struct HostTopology {
    ncpus: usize,
    all_mask: usize,
    cores: Vec<usize>,
    packages: Vec<usize>,
    caches: Vec<CacheDesc>,
}

fn online_cpu_count() -> usize {
    // SAFETY: `sysconf(_SC_NPROCESSORS_ONLN)` has no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as usize;
    n.min(usize::BITS as usize)
}

fn full_cpu_mask(ncpus: usize) -> usize {
    if ncpus >= usize::BITS as usize {
        usize::MAX
    } else {
        (1usize << ncpus) - 1
    }
}

fn parse_cpu_list(text: &str) -> usize {
    let mut mask = 0usize;
    for part in text.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once('-') {
            if let (Ok(start), Ok(end)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                for cpu in start..=end.min(usize::BITS as usize - 1) {
                    mask |= 1usize << cpu;
                }
            }
        } else if let Ok(cpu) = part.parse::<usize>()
            && cpu < usize::BITS as usize
        {
            mask |= 1usize << cpu;
        }
    }
    mask
}

fn parse_cache_size(text: &str) -> u32 {
    let s = text.trim();
    if let Some(k) = s.strip_suffix('K').or_else(|| s.strip_suffix('k')) {
        k.trim().parse::<u32>().unwrap_or(0).saturating_mul(1024)
    } else if let Some(m) = s.strip_suffix('M').or_else(|| s.strip_suffix('m')) {
        m.trim()
            .parse::<u32>()
            .unwrap_or(0)
            .saturating_mul(1024 * 1024)
    } else {
        s.parse::<u32>().unwrap_or(0)
    }
}

fn parse_cache_type(text: &str) -> i32 {
    match text.trim() {
        "Instruction" => CACHE_INSTRUCTION,
        "Data" => CACHE_DATA,
        "Trace" => CACHE_TRACE,
        _ => CACHE_UNIFIED,
    }
}

fn read_sysfs(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn probe_host_topology() -> HostTopology {
    let ncpus = online_cpu_count();
    let all_mask = full_cpu_mask(ncpus);
    let mut cores: Vec<usize> = Vec::new();
    let mut packages: Vec<usize> = Vec::new();
    let mut caches: Vec<CacheDesc> = Vec::new();

    for cpu in 0..ncpus {
        let core_mask = read_sysfs(&format!(
            "/sys/devices/system/cpu/cpu{cpu}/topology/core_cpus_list"
        ))
        .or_else(|| {
            read_sysfs(&format!(
                "/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"
            ))
        })
        .map(|s| parse_cpu_list(&s) & all_mask)
        .filter(|&m| m != 0)
        .unwrap_or(1usize << cpu);
        if !cores.contains(&core_mask) {
            cores.push(core_mask);
        }

        let pkg_mask = read_sysfs(&format!(
            "/sys/devices/system/cpu/cpu{cpu}/topology/package_cpus_list"
        ))
        .or_else(|| {
            read_sysfs(&format!(
                "/sys/devices/system/cpu/cpu{cpu}/topology/core_siblings_list"
            ))
        })
        .map(|s| parse_cpu_list(&s) & all_mask)
        .filter(|&m| m != 0)
        .unwrap_or(all_mask);
        if !packages.contains(&pkg_mask) {
            packages.push(pkg_mask);
        }

        for idx in 0..16 {
            let base = format!("/sys/devices/system/cpu/cpu{cpu}/cache/index{idx}");
            let Some(level_str) = read_sysfs(&format!("{base}/level")) else {
                break;
            };
            let level = level_str.trim().parse::<u8>().unwrap_or(0);
            if level == 0 {
                continue;
            }
            let cache_type = read_sysfs(&format!("{base}/type"))
                .map(|s| parse_cache_type(&s))
                .unwrap_or(CACHE_UNIFIED);
            let size_bytes = read_sysfs(&format!("{base}/size"))
                .map(|s| parse_cache_size(&s))
                .unwrap_or(0);
            let line_size = read_sysfs(&format!("{base}/coherency_line_size"))
                .and_then(|s| s.trim().parse::<u16>().ok())
                .unwrap_or(64);
            let associativity = read_sysfs(&format!("{base}/ways_of_associativity"))
                .and_then(|s| s.trim().parse::<u32>().ok())
                .map(|w| w.min(0xFF) as u8)
                .unwrap_or(0xFF);
            let mask = read_sysfs(&format!("{base}/shared_cpu_list"))
                .map(|s| parse_cpu_list(&s) & all_mask)
                .filter(|&m| m != 0)
                .unwrap_or(1usize << cpu);
            if !caches
                .iter()
                .any(|c| c.level == level && c.cache_type == cache_type && c.mask == mask)
            {
                caches.push(CacheDesc {
                    level,
                    associativity,
                    line_size,
                    size_bytes,
                    cache_type,
                    mask,
                });
            }
        }
    }

    if cores.is_empty() {
        for cpu in 0..ncpus {
            cores.push(1usize << cpu);
        }
    }
    if packages.is_empty() {
        packages.push(all_mask);
    }

    HostTopology {
        ncpus,
        all_mask,
        cores,
        packages,
        caches,
    }
}

static HOST_TOPOLOGY: LazyLock<HostTopology> = LazyLock::new(probe_host_topology);

/// # Safety
///
/// `ReturnedLength` must be readable/writable; when `Buffer` is non-null, it
/// must point to `*ReturnedLength` writable bytes.
pub unsafe extern "win64" fn GetLogicalProcessorInformation(
    Buffer: *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    ReturnedLength: *mut u32,
) -> BOOL {
    if ReturnedLength.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let records = processor_records(&HOST_TOPOLOGY);
    let needed = (records.len() * size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>()) as u32;
    // SAFETY: caller guarantees `ReturnedLength` is readable/writable.
    let avail = unsafe { ReturnedLength.read_unaligned() };
    unsafe { ReturnedLength.write_unaligned(needed) };
    if Buffer.is_null() || avail < needed {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return FALSE;
    }
    for (i, rec) in records.into_iter().enumerate() {
        // SAFETY: `avail >= needed`, caller guarantees writable buffer.
        unsafe { Buffer.add(i).write_unaligned(rec) };
    }
    TRUE
}

fn processor_records(topo: &HostTopology) -> Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> {
    let mut records =
        Vec::with_capacity(topo.cores.len() + topo.caches.len() + topo.packages.len() + 1);
    for &mask in &topo.cores {
        let smt_flag = u64::from(if mask.count_ones() > 1 { LTP_PC_SMT } else { 0 });
        records.push(SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
            ProcessorMask: mask,
            Relationship: RELATION_PROCESSOR_CORE,
            _pad: 0,
            Payload: [smt_flag, 0],
        });
    }
    for cache in &topo.caches {
        // CACHE_DESCRIPTOR (12 bytes at Payload offset 0):
        // Level: u8, Associativity: u8, LineSize: u16, Size: u32, Type: i32.
        let mut payload_bytes = [0u8; 16];
        payload_bytes[0] = cache.level;
        payload_bytes[1] = cache.associativity;
        payload_bytes[2..4].copy_from_slice(&cache.line_size.to_le_bytes());
        payload_bytes[4..8].copy_from_slice(&cache.size_bytes.to_le_bytes());
        payload_bytes[8..12].copy_from_slice(&cache.cache_type.to_le_bytes());
        let p0 = u64::from_le_bytes(payload_bytes[0..8].try_into().unwrap());
        let p1 = u64::from_le_bytes(payload_bytes[8..16].try_into().unwrap());
        records.push(SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
            ProcessorMask: cache.mask,
            Relationship: RELATION_CACHE,
            _pad: 0,
            Payload: [p0, p1],
        });
    }
    records.push(SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
        ProcessorMask: topo.all_mask,
        Relationship: RELATION_NUMA_NODE,
        _pad: 0,
        Payload: [0, 0],
    });
    for &pkg_mask in &topo.packages {
        records.push(SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
            ProcessorMask: pkg_mask,
            Relationship: RELATION_PROCESSOR_PACKAGE,
            _pad: 0,
            Payload: [0, 0],
        });
    }
    records
}

/// # Safety
///
/// `ReturnedLength` must be readable/writable; when `Buffer` is non-null, it
/// must point to `*ReturnedLength` writable bytes.
pub unsafe extern "win64" fn GetLogicalProcessorInformationEx(
    RelationshipType: i32,
    Buffer: *mut c_void,
    ReturnedLength: *mut u32,
) -> BOOL {
    if ReturnedLength.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let topo = &*HOST_TOPOLOGY;
    let mut bytes: Vec<u8> = Vec::new();

    let push_processor_rel = |buf: &mut Vec<u8>, rel: i32, flags: u8, mask: usize| {
        // Header (8 bytes) + PROCESSOR_RELATIONSHIP (40 bytes with 1 GROUP_AFFINITY) = 48 bytes.
        let start = buf.len();
        buf.resize(start + 48, 0);
        buf[start..start + 4].copy_from_slice(&rel.to_le_bytes());
        buf[start + 4..start + 8].copy_from_slice(&48u32.to_le_bytes());
        buf[start + 8] = flags;
        // GroupCount at offset 8 + 22 = 30 (u16 = 1).
        buf[start + 30..start + 32].copy_from_slice(&1u16.to_le_bytes());
        // GROUP_AFFINITY at offset 32: Mask (u64), Group (u16 = 0), Reserved ([u16; 3]).
        buf[start + 32..start + 40].copy_from_slice(&(mask as u64).to_le_bytes());
    };

    if RelationshipType == RELATION_PROCESSOR_CORE || RelationshipType == RELATION_ALL {
        for &mask in &topo.cores {
            let flags = if mask.count_ones() > 1 { LTP_PC_SMT } else { 0 };
            push_processor_rel(&mut bytes, RELATION_PROCESSOR_CORE, flags, mask);
        }
    }
    if RelationshipType == RELATION_CACHE || RelationshipType == RELATION_ALL {
        // Header (8) + CACHE_RELATIONSHIP (48) = 56 bytes.
        for cache in &topo.caches {
            let start = bytes.len();
            bytes.resize(start + 56, 0);
            bytes[start..start + 4].copy_from_slice(&RELATION_CACHE.to_le_bytes());
            bytes[start + 4..start + 8].copy_from_slice(&56u32.to_le_bytes());
            bytes[start + 8] = cache.level;
            bytes[start + 9] = cache.associativity;
            bytes[start + 10..start + 12].copy_from_slice(&cache.line_size.to_le_bytes());
            bytes[start + 12..start + 16].copy_from_slice(&cache.size_bytes.to_le_bytes());
            bytes[start + 16..start + 20].copy_from_slice(&cache.cache_type.to_le_bytes());
            // GroupCount at offset 8 + 30 = 38 (u16 = 1).
            bytes[start + 38..start + 40].copy_from_slice(&1u16.to_le_bytes());
            // GroupMask at offset 8 + 32 = 40: Mask (u64), Group (u16 = 0), Reserved ([u16; 3]).
            bytes[start + 40..start + 48].copy_from_slice(&(cache.mask as u64).to_le_bytes());
        }
    }
    if RelationshipType == RELATION_PROCESSOR_PACKAGE || RelationshipType == RELATION_ALL {
        for &pkg_mask in &topo.packages {
            push_processor_rel(&mut bytes, RELATION_PROCESSOR_PACKAGE, 0, pkg_mask);
        }
    }
    if RelationshipType == RELATION_NUMA_NODE || RelationshipType == RELATION_ALL {
        // Header (8) + NUMA_NODE_RELATIONSHIP (40) = 48 bytes.
        let start = bytes.len();
        bytes.resize(start + 48, 0);
        bytes[start..start + 4].copy_from_slice(&RELATION_NUMA_NODE.to_le_bytes());
        bytes[start + 4..start + 8].copy_from_slice(&48u32.to_le_bytes());
        // GroupMask at offset 32 (Mask = all_mask, Group = 0).
        bytes[start + 32..start + 40].copy_from_slice(&(topo.all_mask as u64).to_le_bytes());
    }
    if RelationshipType == RELATION_GROUP || RelationshipType == RELATION_ALL {
        // Header (8) + GROUP_RELATIONSHIP (24 header + 48 PROCESSOR_GROUP_INFO) = 80 bytes.
        let start = bytes.len();
        bytes.resize(start + 80, 0);
        bytes[start..start + 4].copy_from_slice(&RELATION_GROUP.to_le_bytes());
        bytes[start + 4..start + 8].copy_from_slice(&80u32.to_le_bytes());
        // MaximumGroupCount = 1, ActiveGroupCount = 1.
        bytes[start + 8..start + 10].copy_from_slice(&1u16.to_le_bytes());
        bytes[start + 10..start + 12].copy_from_slice(&1u16.to_le_bytes());
        // GroupInfo[0] at offset 32: MaximumProcessorCount (u8), ActiveProcessorCount (u8),
        // Reserved[38], ActiveProcessorMask (u64 at +40 => offset 72).
        bytes[start + 32] = topo.ncpus as u8;
        bytes[start + 33] = topo.ncpus as u8;
        bytes[start + 72..start + 80].copy_from_slice(&(topo.all_mask as u64).to_le_bytes());
    }

    let needed = bytes.len() as u32;
    // SAFETY: caller guarantees `ReturnedLength` is readable/writable.
    let avail = unsafe { ReturnedLength.read_unaligned() };
    unsafe { ReturnedLength.write_unaligned(needed) };
    if needed > 0 && (Buffer.is_null() || avail < needed) {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return FALSE;
    }
    if needed > 0 {
        // SAFETY: `avail >= needed` and `Buffer` is non-null and writable.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), Buffer as *mut u8, bytes.len()) };
    }
    TRUE
}

pub type PTP_WORK_CALLBACK =
    Option<unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_WORK)>;
pub type PTP_TIMER_CALLBACK =
    Option<unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_TIMER)>;
pub type PTP_WAIT_CALLBACK =
    Option<unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_WAIT, u32)>;

type PoolJob = Box<dyn FnOnce(&TP_CALLBACK_INSTANCE) + Send + 'static>;

const POOL_MAX_WORKERS: usize = 500;
const POOL_MIN_WORKERS: usize = 2;
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

struct PoolState {
    queue: VecDeque<PoolJob>,
    workers: usize,
    idle: usize,
}

struct WorkerPool {
    state: Mutex<PoolState>,
    cv: Condvar,
    min_workers: usize,
    max_workers: usize,
    idle_timeout: Duration,
}

impl WorkerPool {
    fn new(min_workers: usize, max_workers: usize, idle_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PoolState {
                queue: VecDeque::new(),
                workers: 0,
                idle: 0,
            }),
            cv: Condvar::new(),
            min_workers,
            max_workers: max_workers.max(1),
            idle_timeout,
        })
    }

    fn lock_state(&self) -> pengvin_probe::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn submit(self: &Arc<Self>, job: PoolJob) {
        let start_worker = {
            let mut st = self.lock_state();
            st.queue.push_back(job);
            // Every idle worker will take one queued job; start another worker
            // only for jobs no idle worker is left for.
            let start = st.queue.len() > st.idle && st.workers < self.max_workers;
            if start {
                st.workers += 1;
            }
            start
        };
        self.cv.notify_one();
        if start_worker {
            self.start_worker();
        }
    }

    fn start_worker(self: &Arc<Self>) {
        let pool = Arc::clone(self);
        let spawned = pengvin_linux::thread::spawn(
            pengvin_linux::thread::Class::Title {
                priority: THREAD_PRIORITY_NORMAL,
            },
            "win32-tp-worker",
            0,
            move || pool.worker_main(),
        );
        if spawned.is_err() {
            let mut st = self.lock_state();
            st.workers -= 1;
        }
    }

    fn can_serve_another(&self) -> bool {
        let st = self.lock_state();
        st.idle > 0 || st.workers < self.max_workers
    }

    fn worker_main(self: Arc<Self>) {
        let tid = GetCurrentThreadId();
        let (low, high) = current_stack_limits();
        invoke_on_thread_start(tid, low, high);
        loop {
            let job = {
                let mut st = self.lock_state();
                loop {
                    if let Some(job) = st.queue.pop_front() {
                        break Some(job);
                    }
                    st.idle += 1;
                    let (guard, res) = self
                        .cv
                        .wait_timeout(st, self.idle_timeout)
                        .unwrap_or_else(|e| e.into_inner());
                    st = guard;
                    st.idle -= 1;
                    if res.timed_out() && st.queue.is_empty() && st.workers > self.min_workers {
                        st.workers -= 1;
                        break None;
                    }
                }
            };
            let Some(job) = job else { break };
            let instance = TP_CALLBACK_INSTANCE {
                pool: Arc::as_ptr(&self),
                on_release: Cell::new(None),
            };
            let _ = catch_unwind(AssertUnwindSafe(|| job(&instance)));
            instance.release();
        }
        retire_pool_thread(tid, 0);
    }
}

pub fn retire_current_thread(exit_code: u32) {
    retire_pool_thread(GetCurrentThreadId(), exit_code);
}

fn retire_pool_thread(tid: u32, exit_code: u32) {
    run_fls_callbacks_for_current_thread();
    abandon_current_thread_mutexes(tid);
    invoke_on_thread_exit(tid, exit_code);
    let obj = THREADS_BY_TID
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&tid);
    if let Some(obj) = obj {
        obj.running.store(false, Ordering::Release);
        let slot = &SUSPEND_SLOTS[obj.suspend_slot];
        slot.tid.store(SLOT_EXITED_TID, Ordering::Release);
        slot.count.store(0, Ordering::Release);
        futex::wake(&slot.count, u32::MAX);
        obj.waitable.signal_thread_exit(exit_code);
    }
}

static GLOBAL_POOL: LazyLock<Arc<WorkerPool>> =
    LazyLock::new(|| WorkerPool::new(POOL_MIN_WORKERS, POOL_MAX_WORKERS, POOL_IDLE_TIMEOUT));

struct TP_CALLBACK_INSTANCE {
    pool: *const WorkerPool,
    on_release: Cell<Option<Box<dyn FnOnce()>>>,
}

impl TP_CALLBACK_INSTANCE {
    fn set_on_release(&self, f: Box<dyn FnOnce()>) {
        self.on_release.set(Some(f));
    }

    fn release(&self) {
        if let Some(f) = self.on_release.take() {
            f();
        }
    }

    fn as_raw(&self) -> *mut c_void {
        self as *const Self as *mut c_void
    }
}

/// # Safety
///
/// `Function` must be a valid callable `win64` routine and `Context` must stay
/// valid until it finishes.
pub unsafe extern "win64" fn QueueUserWorkItem(
    Function: LPTHREAD_START_ROUTINE,
    Context: *mut c_void,
    _Flags: u32,
) -> BOOL {
    let Some(func) = Function else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    };
    let ctx = Context as usize;
    GLOBAL_POOL.submit(Box::new(move |_instance| {
        // SAFETY: invoking caller-supplied work item routine.
        unsafe {
            let _ = func(ctx as *mut c_void);
        }
    }));
    TRUE
}

struct TpWorkState {
    pending: u32,
    running: u32,
    cancel_generation: u64,
}

pub struct TP_WORK {
    callback: unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_WORK),
    context: usize,
    state: Mutex<TpWorkState>,
    done_cv: Condvar,
}

/// # Safety
///
/// `pfnwk` must be a valid `win64` work callback.
pub unsafe extern "win64" fn CreateThreadpoolWork(
    pfnwk: PTP_WORK_CALLBACK,
    pv: *mut c_void,
    _pcbe: *const c_void,
) -> *mut TP_WORK {
    let Some(cb) = pfnwk else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    };
    let work = Arc::new(TP_WORK {
        callback: cb,
        context: pv as usize,
        state: Mutex::new(TpWorkState {
            pending: 0,
            running: 0,
            cancel_generation: 0,
        }),
        done_cv: Condvar::new(),
    });
    Arc::into_raw(work) as *mut TP_WORK
}

/// # Safety
///
/// `pwk` must be a live pointer returned by [`CreateThreadpoolWork`].
pub unsafe extern "win64" fn SubmitThreadpoolWork(pwk: *mut TP_WORK) {
    if pwk.is_null() {
        return;
    }
    // SAFETY: `pwk` owns an `Arc` ref until `CloseThreadpoolWork`; increment ref
    // count for the queued job without consuming the caller's ref.
    let work = unsafe {
        Arc::increment_strong_count(pwk);
        Arc::from_raw(pwk)
    };
    let gen_at_submit = {
        let mut st = work.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending += 1;
        st.cancel_generation
    };
    let raw_ptr = pwk as usize;
    GLOBAL_POOL.submit(Box::new(move |instance| {
        {
            let mut st = work.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.cancel_generation != gen_at_submit {
                return;
            }
            st.pending -= 1;
            st.running += 1;
        }
        let done = Arc::clone(&work);
        instance.set_on_release(Box::new(move || {
            let mut st = done.state.lock().unwrap_or_else(|e| e.into_inner());
            st.running -= 1;
            if st.pending == 0 && st.running == 0 {
                done.done_cv.notify_all();
            }
        }));
        // SAFETY: invoking caller's threadpool work callback.
        unsafe {
            (work.callback)(
                instance.as_raw(),
                work.context as *mut c_void,
                raw_ptr as *mut TP_WORK,
            )
        };
    }));
}

/// # Safety
///
/// `pwk` must be a live pointer returned by [`CreateThreadpoolWork`].
pub unsafe extern "win64" fn WaitForThreadpoolWorkCallbacks(
    pwk: *mut TP_WORK,
    fCancelPendingCallbacks: BOOL,
) {
    if pwk.is_null() {
        return;
    }
    // SAFETY: `pwk` is a live `Arc<TP_WORK>` owned by the caller.
    let work = unsafe { &*pwk };
    let mut st = work.state.lock().unwrap_or_else(|e| e.into_inner());
    if fCancelPendingCallbacks != 0 && st.pending > 0 {
        st.pending = 0;
        st.cancel_generation = st.cancel_generation.wrapping_add(1);
    }
    while st.pending > 0 || st.running > 0 {
        st = work.done_cv.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

/// # Safety
///
/// `pwk` must be a live pointer returned by [`CreateThreadpoolWork`], closed
/// at most once.
pub unsafe extern "win64" fn CloseThreadpoolWork(pwk: *mut TP_WORK) {
    if pwk.is_null() {
        return;
    }
    // SAFETY: consumes the `Arc` reference created by `CreateThreadpoolWork`.
    let _ = unsafe { Arc::from_raw(pwk) };
}

struct TpTimerState {
    armed_gen: u64,
    pending: bool,
    running: u32,
    due_at: Option<Instant>,
    period: Option<Duration>,
    closed: bool,
}

pub struct TP_TIMER {
    callback: unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_TIMER),
    context: usize,
    state: Mutex<TpTimerState>,
    done_cv: Condvar,
}

/// What [`TimerService`] serves. An arm is named by its due time and the timer's generation then.
pub(crate) trait Armed: Send + Sync {
    /// Whether that arm still stands. Called with the service's queue locked.
    fn is_current(&self, due: Instant, generation: u64) -> bool;
    /// Its time has come. Called on the service's thread, with nothing locked.
    fn fire(self: Arc<Self>, due: Instant, generation: u64);
}

struct TimerEntry {
    due: Instant,
    generation: u64,
    timer: Arc<dyn Armed>,
}

impl TimerEntry {
    fn is_current(&self) -> bool {
        self.timer.is_current(self.due, self.generation)
    }
}

/// Must not be called with a lock held that [`Armed::is_current`] takes.
pub(crate) fn schedule_timer(due: Instant, generation: u64, timer: Arc<dyn Armed>) {
    TIMERS.schedule(TimerEntry {
        due,
        generation,
        timer,
    });
}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.due == other.due
    }
}

impl Eq for TimerEntry {}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other.due.cmp(&self.due)
    }
}

struct TimerQueue {
    heap: std::collections::BinaryHeap<TimerEntry>,
    prune_at: usize,
    thread_started: bool,
}

/// The single OS thread that serves every timer from a deadline heap.
/// Lock order: `TIMERS.queue` before any timer's state.
struct TimerService {
    queue: Mutex<TimerQueue>,
    cv: Condvar,
}

const TIMER_PRUNE_MIN: usize = 64;

static TIMERS: LazyLock<Arc<TimerService>> = LazyLock::new(|| {
    Arc::new(TimerService {
        queue: Mutex::new(TimerQueue {
            heap: std::collections::BinaryHeap::new(),
            prune_at: TIMER_PRUNE_MIN,
            thread_started: false,
        }),
        cv: Condvar::new(),
    })
});

impl TimerService {
    /// Adds an arm. Must not be called with a timer's state locked.
    fn schedule(self: &Arc<Self>, entry: TimerEntry) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.heap.push(entry);
        if q.heap.len() >= q.prune_at {
            q.heap.retain(TimerEntry::is_current);
            q.prune_at = (q.heap.len() * 2).max(TIMER_PRUNE_MIN);
        }
        if !q.thread_started {
            let service = Arc::clone(self);
            let spawned = pengvin_linux::thread::spawn(
                pengvin_linux::thread::Class::Title {
                    priority: THREAD_PRIORITY_NORMAL,
                },
                "win32-tp-timer",
                0,
                move || service.run(),
            );
            q.thread_started = spawned.is_ok();
        }
        drop(q);
        self.cv.notify_one();
    }

    fn run(&self) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            let next_due = q.heap.peek().map(|e| e.due);
            match next_due {
                None => q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner()),
                Some(due) if due > now => {
                    q = self
                        .cv
                        .wait_timeout(q, due - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                Some(_) => {
                    let entry = q.heap.pop().expect("peeked entry");
                    drop(q);
                    entry.timer.fire(entry.due, entry.generation);
                    q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

impl Armed for TP_TIMER {
    fn is_current(&self, due: Instant, generation: u64) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !st.closed && st.armed_gen == generation && st.due_at == Some(due)
    }

    fn fire(self: Arc<Self>, due: Instant, generation: u64) {
        fire_timer(self, due, generation);
    }
}

fn fire_timer(timer: Arc<TP_TIMER>, due: Instant, generation: u64) {
    let next = {
        let mut st = timer.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed || st.armed_gen != generation || st.due_at != Some(due) {
            return;
        }
        if let Some(period) = st.period {
            st.due_at = Some(Instant::now() + period);
        } else {
            st.due_at = None;
            st.pending = false;
        }
        st.running += 1;
        st.due_at
    };
    if let Some(due) = next {
        schedule_timer(due, generation, Arc::clone(&timer) as Arc<dyn Armed>);
    }
    GLOBAL_POOL.submit(Box::new(move |instance| {
        let done = Arc::clone(&timer);
        instance.set_on_release(Box::new(move || {
            let mut st = done.state.lock().unwrap_or_else(|e| e.into_inner());
            st.running -= 1;
            if !st.pending && st.running == 0 {
                done.done_cv.notify_all();
            }
        }));
        // SAFETY: invoking caller's timer callback.
        unsafe {
            (timer.callback)(
                instance.as_raw(),
                timer.context as *mut c_void,
                Arc::as_ptr(&timer) as *mut TP_TIMER,
            );
        }
    }));
}

pub(crate) fn filetime_to_due_instant(ft: FILETIME) -> Instant {
    let raw = ft.to_ticks() as i64;
    if raw == 0 {
        return Instant::now();
    }
    if raw < 0 {
        let ns = raw.unsigned_abs().saturating_mul(100);
        return Instant::now() + Duration::from_nanos(ns);
    }
    let mut now_ft = FILETIME::default();
    // SAFETY: `now_ft` is on our stack.
    unsafe { crate::time::GetSystemTimeAsFileTime(&mut now_ft) };
    let delta_ticks = (raw as u64).saturating_sub(now_ft.to_ticks());
    Instant::now() + Duration::from_nanos(delta_ticks.saturating_mul(100))
}

/// # Safety
///
/// `pfnti` must be a valid `win64` timer callback.
pub unsafe extern "win64" fn CreateThreadpoolTimer(
    pfnti: PTP_TIMER_CALLBACK,
    pv: *mut c_void,
    _pcbe: *const c_void,
) -> *mut TP_TIMER {
    let Some(cb) = pfnti else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    };
    let timer = Arc::new(TP_TIMER {
        callback: cb,
        context: pv as usize,
        state: Mutex::new(TpTimerState {
            armed_gen: 0,
            pending: false,
            running: 0,
            due_at: None,
            period: None,
            closed: false,
        }),
        done_cv: Condvar::new(),
    });
    Arc::into_raw(timer) as *mut TP_TIMER
}

/// # Safety
///
/// `pti` must be a live pointer from [`CreateThreadpoolTimer`]; `pftDueTime`
/// must be null or readable.
pub unsafe extern "win64" fn SetThreadpoolTimer(
    pti: *mut TP_TIMER,
    pftDueTime: *const FILETIME,
    msPeriod: u32,
    _msWindowLength: u32,
) {
    if pti.is_null() {
        return;
    }
    // SAFETY: `pti` is a live `Arc<TP_TIMER>`.
    let timer = unsafe { &*pti };
    let arm = {
        let mut st = timer.state.lock().unwrap_or_else(|e| e.into_inner());
        st.armed_gen = st.armed_gen.wrapping_add(1);
        if pftDueTime.is_null() {
            st.due_at = None;
            st.period = None;
            st.pending = false;
            if st.running == 0 {
                timer.done_cv.notify_all();
            }
            None
        } else {
            // SAFETY: caller guarantees `pftDueTime` is readable.
            let ft = unsafe { pftDueTime.read_unaligned() };
            let due = filetime_to_due_instant(ft);
            st.due_at = Some(due);
            st.period = (msPeriod > 0).then(|| Duration::from_millis(u64::from(msPeriod)));
            st.pending = true;
            Some((due, st.armed_gen))
        }
    };
    if let Some((due, generation)) = arm {
        // SAFETY: `pti` is a live `Arc<TP_TIMER>`; the heap entry takes its own ref.
        let timer = unsafe {
            Arc::increment_strong_count(pti);
            Arc::from_raw(pti)
        };
        schedule_timer(due, generation, timer);
    }
}

/// # Safety
///
/// `pti` must be a live pointer from [`CreateThreadpoolTimer`].
pub unsafe extern "win64" fn WaitForThreadpoolTimerCallbacks(
    pti: *mut TP_TIMER,
    fCancelPendingCallbacks: BOOL,
) {
    if pti.is_null() {
        return;
    }
    // SAFETY: `pti` is a live `Arc<TP_TIMER>`.
    let timer = unsafe { &*pti };
    let mut st = timer.state.lock().unwrap_or_else(|e| e.into_inner());
    if fCancelPendingCallbacks != 0 {
        st.armed_gen = st.armed_gen.wrapping_add(1);
        st.due_at = None;
        st.period = None;
        st.pending = false;
    }
    while st.pending || st.running > 0 {
        st = timer.done_cv.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

/// # Safety
///
/// `pti` must be a live pointer from [`CreateThreadpoolTimer`], closed at most once.
pub unsafe extern "win64" fn CloseThreadpoolTimer(pti: *mut TP_TIMER) {
    if pti.is_null() {
        return;
    }
    // SAFETY: consumes caller's `Arc` ref from `CreateThreadpoolTimer`.
    let timer = unsafe { Arc::from_raw(pti) };
    let mut st = timer.state.lock().unwrap_or_else(|e| e.into_inner());
    st.closed = true;
    st.armed_gen = st.armed_gen.wrapping_add(1);
    st.due_at = None;
    st.period = None;
    st.pending = false;
    if st.running == 0 {
        timer.done_cv.notify_all();
    }
}

struct TpWaitState {
    generation: u64,
    pending: bool,
    running: u32,
}

pub struct TP_WAIT {
    callback: unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_WAIT, u32),
    context: usize,
    state: Mutex<TpWaitState>,
    done_cv: Condvar,
}

/// # Safety
///
/// `pfnwa` must be a valid `win64` wait callback.
pub unsafe extern "win64" fn CreateThreadpoolWait(
    pfnwa: PTP_WAIT_CALLBACK,
    pv: *mut c_void,
    _pcbe: *const c_void,
) -> *mut TP_WAIT {
    let Some(cb) = pfnwa else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    };
    let wait = Arc::new(TP_WAIT {
        callback: cb,
        context: pv as usize,
        state: Mutex::new(TpWaitState {
            generation: 0,
            pending: false,
            running: 0,
        }),
        done_cv: Condvar::new(),
    });
    Arc::into_raw(wait) as *mut TP_WAIT
}

/// # Safety
///
/// `pwa` must be a live pointer from [`CreateThreadpoolWait`]; `pftTimeout`
/// must be null or readable.
pub unsafe extern "win64" fn SetThreadpoolWait(
    pwa: *mut TP_WAIT,
    h: HANDLE,
    pftTimeout: *const FILETIME,
) {
    if pwa.is_null() {
        return;
    }
    // SAFETY: `pwa` is a live `Arc<TP_WAIT>` owned by the caller.
    let wait_ref = unsafe { &*pwa };
    let generation = {
        let mut st = wait_ref.state.lock().unwrap_or_else(|e| e.into_inner());
        st.generation = st.generation.wrapping_add(1);
        if h.is_null() {
            st.pending = false;
            if st.running == 0 {
                wait_ref.done_cv.notify_all();
            }
        } else {
            st.pending = true;
        }
        st.generation
    };
    kick_wait_groups();
    if h.is_null() {
        return;
    }

    // SAFETY: `pwa` is a live `Arc<TP_WAIT>`; the armed entry takes its own ref.
    let wait = unsafe {
        Arc::increment_strong_count(pwa);
        Arc::from_raw(pwa)
    };
    let deadline = if pftTimeout.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `pftTimeout` is readable.
        let ft = unsafe { pftTimeout.read_unaligned() };
        Some(filetime_to_due_instant(ft))
    };

    // The wait thread waits on its own duplicate, as the kernel holds its own
    // reference to the object for a pending wait.
    let mut dup: HANDLE = ptr::null_mut();
    // SAFETY: `dup` is on our stack.
    let duplicated = unsafe {
        crate::sync::DuplicateHandle(
            CURRENT_PROCESS_HANDLE,
            h,
            CURRENT_PROCESS_HANDLE,
            &mut dup,
            0,
            FALSE,
            crate::sync::DUPLICATE_SAME_ACCESS,
        )
    };
    if duplicated == FALSE {
        fire_wait(wait, generation, WAIT_FAILED);
        return;
    }
    let entry = WaitEntry {
        wait,
        generation,
        handle: dup as usize,
        deadline,
    };
    if let Err(entry) = add_wait(entry) {
        let _ = crate::sync::CloseHandle(entry.handle as HANDLE);
        fire_wait(entry.wait, entry.generation, WAIT_FAILED);
    }
}

const WAIT_GROUP_CAPACITY: usize = MAXIMUM_WAIT_OBJECTS as usize - 1;

struct WaitEntry {
    wait: Arc<TP_WAIT>,
    generation: u64,
    handle: usize,
    deadline: Option<Instant>,
}

impl WaitEntry {
    fn is_current(&self) -> bool {
        let st = self.wait.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending && st.generation == self.generation
    }
}

/// A wait thread: one `WaitForMultipleObjects` wait-any over its control event
/// and up to [`WAIT_GROUP_CAPACITY`] armed handles. Setting the control event
/// makes it rebuild its handle list (new, re-armed or cancelled waits).
/// Lock order: `WAIT_GROUPS`, then `WaitGroup::entries`, then `TP_WAIT::state`.
struct WaitGroup {
    control: usize,
    entries: Mutex<Vec<WaitEntry>>,
}

static WAIT_GROUPS: Mutex<Vec<Arc<WaitGroup>>> = Mutex::new(Vec::new());

fn kick_wait_groups() {
    let groups = WAIT_GROUPS.lock().unwrap_or_else(|e| e.into_inner());
    for g in groups.iter() {
        SetEvent(g.control as HANDLE);
    }
}

fn add_wait(entry: WaitEntry) -> Result<(), WaitEntry> {
    let mut groups = WAIT_GROUPS.lock().unwrap_or_else(|e| e.into_inner());
    let mut stale = Vec::new();
    let mut entry = Some(entry);
    for g in groups.iter() {
        let mut entries = g.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= WAIT_GROUP_CAPACITY {
            entries.retain(|e| {
                let keep = e.is_current();
                if !keep {
                    stale.push(e.handle);
                }
                keep
            });
        }
        if entries.len() < WAIT_GROUP_CAPACITY {
            entries.extend(entry.take());
            drop(entries);
            SetEvent(g.control as HANDLE);
            break;
        }
    }
    let result = match entry {
        None => Ok(()),
        Some(entry) => {
            // SAFETY: anonymous auto-reset event; null name/attributes are valid.
            let control = unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) };
            if control.is_null() {
                Err(entry)
            } else {
                let group = Arc::new(WaitGroup {
                    control: control as usize,
                    entries: Mutex::new(vec![entry]),
                });
                let runner = Arc::clone(&group);
                let spawned = pengvin_linux::thread::spawn(
                    pengvin_linux::thread::Class::Title {
                        priority: THREAD_PRIORITY_NORMAL,
                    },
                    "win32-tp-wait",
                    0,
                    move || wait_group_main(&runner),
                );
                match spawned {
                    Ok(_) => {
                        groups.push(group);
                        Ok(())
                    }
                    Err(_) => {
                        let _ = crate::sync::CloseHandle(control);
                        let entry = group
                            .entries
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .pop()
                            .expect("entry just added");
                        Err(entry)
                    }
                }
            }
        }
    };
    drop(groups);
    for h in stale {
        let _ = crate::sync::CloseHandle(h as HANDLE);
    }
    result
}

fn fire_wait(wait: Arc<TP_WAIT>, generation: u64, result: u32) {
    {
        let mut st = wait.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.pending || st.generation != generation {
            return;
        }
        st.pending = false;
        st.running += 1;
    }
    GLOBAL_POOL.submit(Box::new(move |instance| {
        let done = Arc::clone(&wait);
        instance.set_on_release(Box::new(move || {
            let mut st = done.state.lock().unwrap_or_else(|e| e.into_inner());
            st.running -= 1;
            if !st.pending && st.running == 0 {
                done.done_cv.notify_all();
            }
        }));
        // SAFETY: invoking caller's threadpool wait callback.
        unsafe {
            (wait.callback)(
                instance.as_raw(),
                wait.context as *mut c_void,
                Arc::as_ptr(&wait) as *mut TP_WAIT,
                result,
            );
        }
    }));
}

fn probe_wait_handle(handle: usize) -> u32 {
    match WaitForSingleObject(handle as HANDLE, 0) {
        r @ (WAIT_OBJECT_0 | WAIT_ABANDONED | WAIT_FAILED) => r,
        _ => WAIT_TIMEOUT,
    }
}

fn wait_group_main(group: &WaitGroup) {
    let mut handles: Vec<HANDLE> = Vec::with_capacity(MAXIMUM_WAIT_OBJECTS as usize);
    loop {
        let mut due = Vec::new();
        let mut stale = Vec::new();
        let mut next_deadline: Option<Instant> = None;
        handles.clear();
        handles.push(group.control as HANDLE);
        {
            let now = Instant::now();
            let mut entries = group.entries.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < entries.len() {
                if !entries[i].is_current() {
                    stale.push(entries.swap_remove(i).handle);
                } else if entries[i].deadline.is_some_and(|d| d <= now) {
                    due.push(entries.swap_remove(i));
                } else {
                    handles.push(entries[i].handle as HANDLE);
                    if let Some(d) = entries[i].deadline {
                        next_deadline = Some(next_deadline.map_or(d, |n| n.min(d)));
                    }
                    i += 1;
                }
            }
        }
        for h in stale {
            let _ = crate::sync::CloseHandle(h as HANDLE);
        }
        if !due.is_empty() {
            for e in due {
                let result = probe_wait_handle(e.handle);
                let _ = crate::sync::CloseHandle(e.handle as HANDLE);
                fire_wait(e.wait, e.generation, result);
            }
            continue;
        }

        let timeout_ms = next_deadline.map_or(crate::time::INFINITE, |d| {
            let rem = d.saturating_duration_since(Instant::now());
            // Round up so the wait never ends just short of the deadline.
            let ms = rem.as_nanos().div_ceil(1_000_000);
            ms.min(u128::from(crate::time::INFINITE - 1)) as u32
        });
        // SAFETY: `handles` holds `handles.len()` (1..=64) handles.
        let r = unsafe {
            crate::sync::WaitForMultipleObjects(
                handles.len() as u32,
                handles.as_ptr(),
                FALSE,
                timeout_ms,
            )
        };
        let n = handles.len() as u32;
        let signaled = match r {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => None,
            r if r > WAIT_OBJECT_0 && r < WAIT_OBJECT_0 + n => {
                Some((handles[(r - WAIT_OBJECT_0) as usize], WAIT_OBJECT_0))
            }
            r if r > WAIT_ABANDONED_0 && r < WAIT_ABANDONED_0 + n => {
                Some((handles[(r - WAIT_ABANDONED_0) as usize], WAIT_ABANDONED_0))
            }
            _ => {
                // A handle that cannot be waited on: find it (and any that are
                // signaled) one by one; the callback gets the failure.
                let mut fired = Vec::new();
                {
                    let mut entries = group.entries.lock().unwrap_or_else(|e| e.into_inner());
                    let mut i = 0;
                    while i < entries.len() {
                        let r = WaitForSingleObject(entries[i].handle as HANDLE, 0);
                        if r == WAIT_TIMEOUT {
                            i += 1;
                        } else {
                            fired.push((entries.swap_remove(i), r));
                        }
                    }
                }
                for (e, r) in fired {
                    let _ = crate::sync::CloseHandle(e.handle as HANDLE);
                    fire_wait(e.wait, e.generation, r);
                }
                None
            }
        };
        if let Some((handle, result)) = signaled {
            let entry = {
                let mut entries = group.entries.lock().unwrap_or_else(|e| e.into_inner());
                entries
                    .iter()
                    .position(|e| e.handle == handle as usize)
                    .map(|i| entries.swap_remove(i))
            };
            if let Some(e) = entry {
                let _ = crate::sync::CloseHandle(e.handle as HANDLE);
                fire_wait(e.wait, e.generation, result);
            }
        }
    }
}

/// # Safety
///
/// `pwa` must be a live pointer from [`CreateThreadpoolWait`].
pub unsafe extern "win64" fn WaitForThreadpoolWaitCallbacks(
    pwa: *mut TP_WAIT,
    fCancelPendingCallbacks: BOOL,
) {
    if pwa.is_null() {
        return;
    }
    // SAFETY: `pwa` is a live `Arc<TP_WAIT>`.
    let wait = unsafe { &*pwa };
    let mut st = wait.state.lock().unwrap_or_else(|e| e.into_inner());
    if fCancelPendingCallbacks != 0 && st.pending {
        st.pending = false;
        st.generation = st.generation.wrapping_add(1);
        drop(st);
        kick_wait_groups();
        st = wait.state.lock().unwrap_or_else(|e| e.into_inner());
    }
    while st.pending || st.running > 0 {
        st = wait.done_cv.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

/// # Safety
///
/// `pwa` must be a live pointer from [`CreateThreadpoolWait`], closed at most once.
pub unsafe extern "win64" fn CloseThreadpoolWait(pwa: *mut TP_WAIT) {
    if pwa.is_null() {
        return;
    }
    // SAFETY: consumes caller's `Arc` ref from `CreateThreadpoolWait`.
    let wait = unsafe { Arc::from_raw(pwa) };
    {
        let mut st = wait.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending = false;
        st.generation = st.generation.wrapping_add(1);
        if st.running == 0 {
            wait.done_cv.notify_all();
        }
    }
    drop(wait);
    kick_wait_groups();
}

pub extern "win64" fn CallbackMayRunLong(pci: *mut c_void) -> BOOL {
    if pci.is_null() {
        return FALSE;
    }
    // SAFETY: `pci` is the live instance passed to the running callback, and
    // its pool outlives the callback (the worker holds an `Arc`).
    let pool = unsafe { &*(*(pci as *const TP_CALLBACK_INSTANCE)).pool };
    BOOL::from(pool.can_serve_another())
}

pub extern "win64" fn DisassociateCurrentThreadFromCallback(pci: *mut c_void) {
    if pci.is_null() {
        return;
    }
    // SAFETY: `pci` is the live instance passed to the running callback; only
    // that callback's thread uses it.
    unsafe { (*(pci as *const TP_CALLBACK_INSTANCE)).release() };
}

pub extern "win64" fn FreeLibraryWhenCallbackReturns(_pci: *mut c_void, _mod_handle: HANDLE) {}

// SAFETY: fibers only ever run (and are only switched) on their owning OS
// thread; the registry mutex guards the transfer between threads.
unsafe impl Send for Fiber {}

struct GuardedFiberStack {
    base: *mut u8,
    total: usize,
    guard: usize,
}

// SAFETY: `GuardedFiberStack` exclusively owns a private anonymous mapping.
unsafe impl Send for GuardedFiberStack {}

impl GuardedFiberStack {
    fn new(usable: usize) -> Option<Self> {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let guard = if page > 0 { page as usize } else { 4096 };
        let usable = usable.max(1 << 16).next_multiple_of(guard);
        let total = guard.checked_add(usable)?;
        // SAFETY: fresh private anonymous mapping for a fiber stack + low guard page.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                total,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED {
            return None;
        }
        // SAFETY: `raw` is page-aligned and `guard` covers the bottom page of the mapping.
        if unsafe { libc::mprotect(raw, guard, libc::PROT_NONE) } != 0 {
            let _ = unsafe { libc::munmap(raw, total) };
            return None;
        }
        Some(Self {
            base: raw.cast::<u8>(),
            total,
            guard,
        })
    }

    fn usable_ptr(&self) -> *mut u8 {
        // SAFETY: `self.guard < self.total` inside the owned mapping.
        unsafe { self.base.add(self.guard) }
    }

    fn usable_len(&self) -> usize {
        self.total - self.guard
    }
}

impl Drop for GuardedFiberStack {
    fn drop(&mut self) {
        // SAFETY: `base` and `total` came from `mmap` in `GuardedFiberStack::new`.
        let _ = unsafe { libc::munmap(self.base.cast(), self.total) };
    }
}

struct Fiber {
    ctx: libc::ucontext_t,
    stack: Option<GuardedFiberStack>,
    entry: usize,
    param: usize,
    return_to: usize,
    started: bool,
    stack_lo: usize,
    stack_hi: usize,
    // Registry ownership (1) plus one per in-flight switch.
    refs: AtomicU32,
}

fn teb_base() -> usize {
    let mut gs = 0usize;
    // SAFETY: arch_prctl writes the current GS base through the pointer.
    // Read fresh every call: a cached base would lie forever if this OS
    // thread's GS ever changed after the first fiber operation.
    unsafe {
        libc::syscall(
            libc::SYS_arch_prctl,
            0x1004 as libc::c_long, // ARCH_GET_GS
            &mut gs as *mut usize as libc::c_ulong,
        );
    }
    gs
}

/// The GS base only counts as this thread's TEB when the stack fields read
/// back through it look like a stack (ordered, bounded, inside one mapped
/// region). Stale GS values inherited from earlier work on this OS thread
/// (test harnesses reuse threads) must never be dereferenced or written.
fn teb_usable(teb: usize) -> bool {
    if teb == 0 {
        return false;
    }
    // Validated once per OS thread: production writers set GS once at
    // thread start and the TEB mapping outlives the thread, so a changed
    // GS base simply misses this cache and revalidates fully.
    if TEB_VALIDATED_BASE.with(|base| base.get()) == teb {
        return true;
    }
    // One 16-byte probe covers StackBase/StackLimit; a same-bytes writev
    // then proves the page writable before any direct write is trusted.
    let mut fields = [0usize; 2];
    let local = libc::iovec {
        iov_base: fields.as_mut_ptr().cast::<c_void>(),
        iov_len: 16,
    };
    let remote = libc::iovec {
        iov_base: (teb + 8) as *mut c_void,
        iov_len: 16,
    };
    // SAFETY: process_vm_readv/writev copy through the iovecs; `fields`
    // holds the same 16 bytes for the write-back probe.
    let copied = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
    if copied != 16 {
        return false;
    }
    let (hi, lo) = (fields[0], fields[1]);
    if !teb_range_ok(teb, lo, hi) {
        return false;
    }
    let written = unsafe { libc::process_vm_writev(libc::getpid(), &local, 1, &remote, 1, 0) };
    if written != 16 {
        return false;
    }
    TEB_VALIDATED_BASE.with(|base| base.set(teb));
    true
}

thread_local! {
    /// (teb, lo, hi) triples this thread's maps check already passed. A
    /// thread's GS base and a fiber's stack bounds never move once set, so
    /// revalidating on every switch would reparse /proc/self/maps (tens of
    /// thousands of lines once the title streams in) per switch.
    static TEB_VALIDATED: RefCell<Vec<(usize, usize, usize)>> =
        const { RefCell::new(Vec::new()) };
    static TEB_VALIDATED_BASE: Cell<usize> = const { Cell::new(0) };
}

fn teb_range_ok(teb: usize, lo: usize, hi: usize) -> bool {
    if !(lo < hi && hi - lo < (1 << 31)) {
        return false;
    }
    if TEB_VALIDATED.with(|ranges| ranges.borrow().contains(&(teb, lo, hi))) {
        return true;
    }
    let ok = memory_regions()
        .iter()
        .any(|(start, end, _)| lo >= *start && hi <= *end);
    if ok {
        TEB_VALIDATED.with(|ranges| {
            let mut ranges = ranges.borrow_mut();
            // Evict one, never clear-all: a clear would make every known
            // fiber reparse /proc/self/maps on its next switch.
            if ranges.len() >= 1024 {
                ranges.remove(0);
            }
            ranges.push((teb, lo, hi));
        });
    }
    ok
}

/// Point the thread's TEB NtTib at a fiber, as Windows does on fiber switch
/// and thread conversion: StackBase/StackLimit (+0x08/+0x10) so __chkstk
/// probes the fiber's stack, and FiberData (+0x20) so the SDK-inline
/// GetCurrentFiber (`mov rax, gs:[0x20]`) — which has no import to resolve —
/// returns the running fiber. `lo == 0` publishes only FiberData (conversion
/// onto the thread's existing stack).
fn teb_set_stack(lo: usize, hi: usize, fiber: usize) {
    let teb = teb_base();
    if teb_usable(teb) {
        // SAFETY: TEB+0x08/+0x10/+0x20 are the stack and FiberData slots, and
        // teb_usable just proved the mapping readable and stack-shaped.
        unsafe {
            if lo != 0 {
                (teb as *mut usize).add(1).write(hi);
                (teb as *mut usize).add(2).write(lo);
            }
            (teb as *mut usize).add(4).write(fiber);
        }
    }
}

fn teb_stack() -> (usize, usize) {
    let teb = teb_base();
    if !teb_usable(teb) {
        return (0, 0);
    }
    // SAFETY: the TEB fields above.
    unsafe {
        (
            (teb as *const usize).add(2).read(),
            (teb as *const usize).add(1).read(),
        )
    }
}

/// Drop one reference; reclaim the allocation at zero (removing it from the
/// registry first when it is still there).
fn fiber_release_ref(handle: usize) {
    let fiber = unsafe { &*(handle as *const Fiber) };
    if fiber.refs.fetch_sub(1, Ordering::AcqRel) == 1 {
        let taken = FIBERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle);
        match taken {
            Some(boxed) => drop(boxed),
            // Orphaned by DeleteFiber: reclaim the leaked allocation.
            None => drop(unsafe { Box::from_raw(handle as *mut Fiber) }),
        }
    }
}

static FIBERS: LazyLock<Mutex<HashMap<usize, Box<Fiber>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    static FIBER_STACK: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static FIBER_NEXT: Cell<usize> = const { Cell::new(0) };
}

extern "C" fn fiber_trampoline() {
    let handle = FIBER_NEXT.with(|next| next.get());
    let (entry, param) = {
        let fibers = FIBERS.lock().unwrap_or_else(|e| e.into_inner());
        fibers
            .get(&handle)
            .map(|fiber| (fiber.entry, fiber.param))
            .unwrap_or((0, 0))
    };
    if entry != 0 {
        let entry_fn: unsafe extern "win64" fn(*mut c_void) = unsafe { std::mem::transmute(entry) };
        unsafe { entry_fn(param as *mut c_void) };
    }
    // The entry returned: bounce back to whoever switched to us. A later
    // switch into this finished fiber resumes here; bounce again rather
    // than falling through (return_to is refreshed by each switch).
    loop {
        let back = FIBERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&handle)
            .map(|fiber| fiber.return_to)
            .unwrap_or(0);
        if back == 0 || !fiber_switch(back) {
            ExitProcess(0);
        }
    }
}

fn convert_current_thread(param: usize) -> usize {
    let (stack_lo, stack_hi) = teb_stack();
    let mut fiber = Box::new(Fiber {
        ctx: unsafe { std::mem::zeroed() },
        stack: None,
        entry: 0,
        param,
        return_to: 0,
        started: true,
        stack_lo,
        stack_hi,
        refs: AtomicU32::new(1),
    });
    unsafe { libc::getcontext(&mut fiber.ctx) };
    let handle = &*fiber as *const Fiber as usize;
    FIBERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle, fiber);
    FIBER_STACK.with(|stack| stack.borrow_mut().push(handle));
    teb_set_stack(0, 0, handle);
    handle
}

fn fiber_switch(target: usize) -> bool {
    let current = FIBER_STACK
        .with(|stack| stack.borrow().last().copied())
        .unwrap_or(0);
    let current = if current == 0 {
        convert_current_thread(0)
    } else {
        current
    };
    if current == target {
        return true;
    }
    FIBER_NEXT.with(|next| next.set(target));
    let (cur_ctx, tgt_ctx, tgt_bounds) = {
        let mut fibers = FIBERS.lock().unwrap_or_else(|e| e.into_inner());
        let ((tgt_ctx, tgt_ptr), tgt_bounds) = {
            let Some(tgt) = fibers.get_mut(&target) else {
                return false;
            };
            tgt.return_to = current;
            if !tgt.started {
                unsafe { libc::getcontext(&mut tgt.ctx) };
                if let Some(stack) = tgt.stack.as_ref() {
                    tgt.ctx.uc_stack.ss_sp = stack.usable_ptr() as *mut c_void;
                    tgt.ctx.uc_stack.ss_size = stack.usable_len();
                    tgt.ctx.uc_stack.ss_flags = 0;
                }
                tgt.ctx.uc_link = std::ptr::null_mut();
                unsafe { libc::makecontext(&mut tgt.ctx, fiber_trampoline, 0) };
                tgt.started = true;
            }
            tgt.refs.fetch_add(1, Ordering::Relaxed);
            let tgt_ptr: *const Fiber = &**tgt;
            let tgt_bounds = (tgt.stack_lo, tgt.stack_hi);
            ((&raw mut tgt.ctx, tgt_ptr as usize), tgt_bounds)
        };
        let Some(cur) = fibers.get_mut(&current) else {
            unsafe { &*(tgt_ptr as *const Fiber) }
                .refs
                .fetch_sub(1, Ordering::Relaxed);
            return false;
        };
        cur.refs.fetch_add(1, Ordering::Relaxed);
        (&raw mut cur.ctx, tgt_ctx, tgt_bounds)
    };
    FIBER_STACK.with(|stack| {
        let mut stack = stack.borrow_mut();
        stack.retain(|handle| *handle != target);
        stack.push(target);
    });
    teb_set_stack(tgt_bounds.0, tgt_bounds.1, target);
    unsafe { libc::swapcontext(cur_ctx, tgt_ctx) };
    fiber_release_ref(target);
    fiber_release_ref(current);
    true
}

/// # Safety
/// `entry` is a valid fiber entry point when non-null.
pub unsafe extern "win64" fn CreateFiber(
    stack_size: usize,
    entry: usize,
    param: *mut c_void,
) -> HANDLE {
    if entry == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return std::ptr::null_mut();
    }
    if stack_size > (256 << 20) {
        set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return std::ptr::null_mut();
    }
    let Some(stack) = GuardedFiberStack::new(stack_size) else {
        set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        return std::ptr::null_mut();
    };
    let stack_lo = stack.usable_ptr() as usize;
    let stack_hi = stack_lo + stack.usable_len();
    let fiber = Box::new(Fiber {
        ctx: unsafe { std::mem::zeroed() },
        stack: Some(stack),
        entry,
        param: param as usize,
        return_to: 0,
        started: false,
        stack_lo,
        stack_hi,
        refs: AtomicU32::new(1),
    });
    let handle = &*fiber as *const Fiber as usize;
    FIBERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(handle, fiber);
    handle as HANDLE
}

/// # Safety
/// `fiber` came from `CreateFiber`/`ConvertThreadToFiber` on this thread family.
pub unsafe extern "win64" fn DeleteFiber(fiber: HANDLE) {
    let handle = fiber as usize;
    let is_current =
        FIBER_STACK.with(|stack| stack.borrow().last().is_some_and(|top| *top == handle));
    if is_current {
        // Deleting the running fiber is undefined on Windows; refuse it.
        set_last_error(ERROR_INVALID_PARAMETER);
        return;
    }
    let taken = FIBERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&handle);
    FIBER_STACK.with(|stack| stack.borrow_mut().retain(|candidate| *candidate != handle));
    if let Some(boxed) = taken {
        let ptr = Box::into_raw(boxed);
        let fiber_ref = unsafe { &*ptr };
        if fiber_ref.refs.fetch_sub(1, Ordering::AcqRel) == 1 {
            drop(unsafe { Box::from_raw(ptr) });
        }
        // Otherwise orphaned: the last in-flight switch release reclaims it.
    }
}

/// # Safety
/// `fiber` came from `CreateFiber`/`ConvertThreadToFiber`.
pub unsafe extern "win64" fn SwitchToFiber(fiber: HANDLE) {
    if !fiber_switch(fiber as usize) {
        set_last_error(ERROR_INVALID_PARAMETER);
    }
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn ConvertThreadToFiber(param: *mut c_void) -> HANDLE {
    let current = FIBER_STACK
        .with(|stack| stack.borrow().last().copied())
        .unwrap_or(0);
    let handle = if current == 0 {
        convert_current_thread(param as usize)
    } else {
        current
    };
    handle as HANDLE
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetCurrentFiber() -> HANDLE {
    FIBER_STACK.with(|stack| {
        stack
            .borrow()
            .last()
            .map_or(std::ptr::null_mut(), |&handle| handle as HANDLE)
    })
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn IsThreadAFiber() -> BOOL {
    BOOL::from(FIBER_STACK.with(|stack| !stack.borrow().is_empty()))
}

struct ModuleSnap {
    base: usize,
    size: u32,
    name: String,
    path: String,
}

fn module_snap(image: crate::loader::ModuleImage) -> ModuleSnap {
    let path = module_full_path(image.base).unwrap_or_else(|| image.name.clone());
    ModuleSnap {
        base: image.base,
        size: image.size,
        name: image.name,
        path,
    }
}

enum SnapshotData {
    Threads(Vec<u32>, usize),
    Modules(Vec<ModuleSnap>, usize),
}

static SNAPSHOTS: LazyLock<std::sync::Mutex<HashMap<usize, SnapshotData>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE {
    if pid != 0 && pid != std::process::id() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return usize::MAX as HANDLE;
    }
    let data = if flags & 0x8 != 0 {
        // TH32CS_SNAPMODULE: PE images in this process.
        let modules = module_images().into_iter().map(module_snap).collect();
        SnapshotData::Modules(modules, 0)
    } else {
        let mut tids: Vec<u32> = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/proc/self/task") {
            for entry in entries.flatten() {
                if let Ok(tid) = entry.file_name().to_string_lossy().parse::<u32>() {
                    tids.push(tid);
                }
            }
        }
        tids.sort_unstable();
        SnapshotData::Threads(tids, 0)
    };
    let handle = Box::leak(Box::new(0u64)) as *mut u64 as usize;
    let mut snapshots = SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
    snapshots.insert(handle, data);
    // Bound the table: snapshot handles cannot be closed through CloseHandle
    // (they are not sync-table handles), so evict old snapshots instead of
    // leaking without limit. An evicted handle then reads as invalid.
    while snapshots.len() > 8 {
        let victim = *snapshots.keys().next().expect("non-empty above 8");
        if victim == handle {
            break;
        }
        snapshots.remove(&victim);
    }
    handle as HANDLE
}

unsafe fn thread_entry_next(snapshot: HANDLE, entry: *mut u8, rewind: bool) -> BOOL {
    if entry.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: the caller guarantees a THREADENTRY32 (dwSize first member).
    let size = unsafe { (entry as *const u32).read_unaligned() };
    if size < 28 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let mut snapshots = SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(SnapshotData::Threads(threads, index)) = snapshots.get_mut(&(snapshot as usize))
    else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    if rewind {
        *index = 0;
    }
    let Some(&tid) = threads.get(*index) else {
        set_last_error(18); // ERROR_NO_MORE_FILES
        return 0;
    };
    *index += 1;
    // SAFETY: the caller guarantees at least `dwSize` writable bytes.
    unsafe {
        (entry.add(4) as *mut u32).write_unaligned(0);
        (entry.add(8) as *mut u32).write_unaligned(tid);
        (entry.add(12) as *mut u32).write_unaligned(std::process::id());
        (entry.add(16) as *mut i32).write_unaligned(8);
        (entry.add(20) as *mut i32).write_unaligned(0);
        (entry.add(24) as *mut u32).write_unaligned(0);
    }
    1
}

/// # Safety
/// `entry` points to a `THREADENTRY32` whose `dwSize` is set by the caller.
pub unsafe extern "win64" fn Thread32First(snapshot: HANDLE, entry: *mut u8) -> BOOL {
    unsafe { thread_entry_next(snapshot, entry, true) }
}

/// # Safety
/// `entry` points to a `THREADENTRY32` whose `dwSize` is set by the caller.
pub unsafe extern "win64" fn Thread32Next(snapshot: HANDLE, entry: *mut u8) -> BOOL {
    unsafe { thread_entry_next(snapshot, entry, false) }
}

/// # Safety
/// `context` holds a 1232-byte x64 `CONTEXT` when `thread` is the caller.
pub unsafe extern "win64" fn GetThreadContext(thread: HANDLE, context: *mut c_void) -> BOOL {
    if context.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if thread != GetCurrentThread() {
        set_last_error(ERROR_ACCESS_DENIED);
        return 0;
    }
    let mut uc: libc::ucontext_t = unsafe { std::mem::zeroed() };
    unsafe { libc::getcontext(&mut uc) };
    let gregs = &uc.uc_mcontext.gregs;
    // SAFETY: the caller guarantees 1232 writable bytes at `context`.
    unsafe {
        std::ptr::write_bytes(context.cast::<u8>(), 0, 1232);
        let put = |offset: usize, value: u64| {
            (context.cast::<u8>().add(offset) as *mut u64).write_unaligned(value);
        };
        (context.cast::<u8>().add(48) as *mut u32).write_unaligned(0x100003);
        put(120, gregs[libc::REG_RAX as usize] as u64);
        put(128, gregs[libc::REG_RCX as usize] as u64);
        put(136, gregs[libc::REG_RDX as usize] as u64);
        put(144, gregs[libc::REG_RBX as usize] as u64);
        put(152, gregs[libc::REG_RSP as usize] as u64);
        put(160, gregs[libc::REG_RBP as usize] as u64);
        put(168, gregs[libc::REG_RSI as usize] as u64);
        put(176, gregs[libc::REG_RDI as usize] as u64);
        for slot in 0..8 {
            put(184 + slot * 8, gregs[libc::REG_R8 as usize + slot] as u64);
        }
        put(248, gregs[libc::REG_RIP as usize] as u64);
    }
    1
}

/// `CONTEXT` application to a running thread is not attempted: the caller
/// (self) succeeds as a no-op, others are refused.
///
/// # Safety
/// `context` is null or a readable `CONTEXT` (1232 bytes).
pub unsafe extern "win64" fn SetThreadContext(thread: HANDLE, context: *const c_void) -> BOOL {
    if context.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if thread == GetCurrentThread() {
        return 1;
    }
    set_last_error(ERROR_ACCESS_DENIED);
    0
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn OpenProcess(_access: u32, _inherit: BOOL, pid: u32) -> HANDLE {
    if pid == std::process::id() {
        return GetCurrentProcess();
    }
    set_last_error(ERROR_ACCESS_DENIED);
    std::ptr::null_mut()
}

/// # Safety
/// `buffer`/`size` follow the `QueryFullProcessImageNameW` contract.
pub unsafe extern "win64" fn QueryFullProcessImageNameW(
    process: HANDLE,
    _flags: u32,
    buffer: *mut u16,
    size: *mut u32,
) -> BOOL {
    if size.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if process != GetCurrentProcess() && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    let text = std::fs::read_link("/proc/self/exe")
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let units: Vec<u16> = text.encode_utf16().collect();
    let needed = units.len() + 1;
    if buffer.is_null() || (unsafe { *size } as usize) < needed {
        // SAFETY: the caller's promise.
        unsafe { *size = needed as u32 };
        set_last_error(122);
        return 0;
    }
    // SAFETY: the caller's promise.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), buffer, units.len());
        *buffer.add(units.len()) = 0;
        *size = units.len() as u32;
    }
    1
}

fn memory_regions() -> Vec<(usize, usize, String)> {
    let mut regions = Vec::new();
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        return regions;
    };
    for line in maps.lines() {
        let Some((range, rest)) = line.split_once(' ') else {
            continue;
        };
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (
            usize::from_str_radix(start, 16),
            usize::from_str_radix(end, 16),
        ) else {
            continue;
        };
        if rest.contains("---p") {
            continue;
        }
        let path = rest
            .rsplit_once("  ")
            .map(|(_, path)| path.trim().to_string())
            .unwrap_or_default();
        regions.push((start, end, path));
    }
    regions.sort_unstable_by_key(|&(start, _, _)| start);
    regions
}

/// Whether `len` bytes from `addr` lie inside one region. `regions` is sorted by start and does
/// not overlap, as `memory_regions` leaves it, so only the last region that starts at or before
/// `addr` can hold them. A module scan asks this for every region, so searching the whole list
/// each time made the scan quadratic.
fn region_holds(regions: &[(usize, usize, String)], addr: usize, len: usize) -> bool {
    let after = regions.partition_point(|&(start, _, _)| start <= addr);
    after > 0
        && addr
            .checked_add(len)
            .is_some_and(|last| last <= regions[after - 1].1)
}

fn pe_info_at(
    base: usize,
    regions: &[(usize, usize, String)],
) -> Option<(u32, u32, Option<String>)> {
    fn read<T: Copy>(regions: &[(usize, usize, String)], addr: usize) -> Option<T> {
        if !region_holds(regions, addr, std::mem::size_of::<T>()) {
            return None;
        }
        // process_vm_readv, not a direct deref: the maps snapshot can lag a
        // concurrent munmap (the loader maps/unmaps during startup), and a
        // direct read would fault the host instead of reporting no image.
        let mut value = std::mem::MaybeUninit::<T>::uninit();
        let local = libc::iovec {
            iov_base: value.as_mut_ptr().cast::<c_void>(),
            iov_len: std::mem::size_of::<T>(),
        };
        let remote = libc::iovec {
            iov_base: addr as *mut c_void,
            iov_len: std::mem::size_of::<T>(),
        };
        let copied = unsafe {
            libc::process_vm_readv(
                libc::getpid(),
                &local,
                1,
                &remote,
                1,
                0,
            )
        };
        if copied == std::mem::size_of::<T>() as isize {
            // SAFETY: process_vm_readv filled the whole value.
            Some(unsafe { value.assume_init() })
        } else {
            None
        }
    }
    if read::<u16>(regions, base)? != 0x5A4D {
        return None;
    }
    let lfanew = read::<i32>(regions, base + 0x3C)? as usize;
    if lfanew > 4096 {
        return None;
    }
    if read::<u32>(regions, base + lfanew)? != 0x0000_4550 {
        return None;
    }
    if read::<u16>(regions, base + lfanew + 4)? != 0x8664 {
        return None;
    }
    let opt = base + lfanew + 24;
    let entry = read::<u32>(regions, opt + 16)?;
    let size_of_image = read::<u32>(regions, opt + 56)?;
    if size_of_image == 0 {
        return None;
    }
    // CodeView PDB path from the debug directory (entry 6 at opt+160).
    let mut pdb = None;
    if let (Some(debug_rva), Some(debug_size)) = (
        read::<u32>(regions, opt + 160),
        read::<u32>(regions, opt + 164),
    ) && debug_rva != 0
        && debug_size >= 28
    {
        let count = (debug_size / 28) as usize;
        for index in 0..count.min(64) {
            let entry_at = base + debug_rva as usize + index * 28;
            let Some(kind) = read::<u32>(regions, entry_at + 12) else {
                break;
            };
            if kind != 2 {
                continue;
            }
            let Some(data_rva) = read::<u32>(regions, entry_at + 20) else {
                break;
            };
            let at = base + data_rva as usize;
            if read::<u32>(regions, at) == Some(0x5344_5352) {
                let mut path = String::new();
                for offset in 24..24 + 1024 {
                    match read::<u8>(regions, at + offset) {
                        Some(0) | None => break,
                        Some(byte) => path.push(byte as char),
                    }
                }
                pdb = Some(path);
            }
            break;
        }
    }
    Some((size_of_image, entry, pdb))
}

/// Windows places every image on a 64 KiB boundary and the loader maps them that way, so a region
/// starting anywhere else is not worth a read: most regions are skipped without a system call.
const IMAGE_ALIGNMENT: usize = 64 << 10;

fn module_bases(regions: &[(usize, usize, String)]) -> Vec<usize> {
    let mut bases: Vec<usize> = regions
        .iter()
        .map(|&(start, _, _)| start)
        .filter(|&start| start % IMAGE_ALIGNMENT == 0 && pe_info_at(start, regions).is_some())
        .collect();
    bases.sort_unstable();
    bases.dedup();
    bases
}

fn module_images_with(
    registered: Option<Vec<crate::loader::ModuleImage>>,
    regions: &[(usize, usize, String)],
) -> Vec<crate::loader::ModuleImage> {
    let mut images: Vec<crate::loader::ModuleImage> = match registered {
        Some(images) => images,
        None => module_bases(regions)
            .into_iter()
            .filter_map(|base| {
                let (size, entry, _) = pe_info_at(base, regions)?;
                let (name, _) = module_display_name(base, regions);
                Some(crate::loader::ModuleImage {
                    base,
                    size,
                    entry,
                    name,
                })
            })
            .collect(),
    };
    images.sort_unstable_by_key(|image| image.base);
    images.dedup_by_key(|image| image.base);
    images
}

fn module_images() -> Vec<crate::loader::ModuleImage> {
    let Some(images) = crate::loader::images() else {
        return module_images_with(None, &memory_regions());
    };
    let mut images = module_images_with(Some(images), &[]);
    if let Some(main) = crate::loader::main()
        && let Some(at) = images.iter().position(|image| image.base == main)
    {
        images[..=at].rotate_right(1);
    }
    images
}

fn module_name(base: usize) -> Option<String> {
    if let Some(image) = crate::loader::image(base)
        && !image.name.is_empty()
    {
        return Some(image.name);
    }
    if let Some(path) = crate::loader::module_path(base)
        && let Some(name) = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
    {
        return Some(name.to_string());
    }
    let regions = memory_regions();
    let (name, _) = module_display_name(base, &regions);
    (!name.is_empty()).then_some(name)
}

/// # Safety
/// Buffer pointers follow the `K32EnumProcessModules` contract.
pub unsafe extern "win64" fn K32EnumProcessModules(
    process: HANDLE,
    modules: *mut usize,
    cb: u32,
    needed: *mut u32,
) -> BOOL {
    if process != GetCurrentProcess() && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    let bases: Vec<usize> = module_images()
        .into_iter()
        .map(|image| image.base)
        .collect();
    if !needed.is_null() {
        // SAFETY: the caller's promise.
        unsafe { *needed = (bases.len() * std::mem::size_of::<usize>()) as u32 };
    }
    if modules.is_null() {
        return 1;
    }
    let count = ((cb as usize) / std::mem::size_of::<usize>()).min(bases.len());
    // SAFETY: the caller guarantees `cb` bytes at `modules`.
    unsafe { std::ptr::copy_nonoverlapping(bases.as_ptr(), modules, count) };
    1
}

/// # Safety
/// `info` holds a 24-byte `MODULEINFO` when `size` >= 24.
pub unsafe extern "win64" fn K32GetModuleInformation(
    process: HANDLE,
    module: *mut c_void,
    info: *mut u8,
    size: u32,
) -> BOOL {
    if process != GetCurrentProcess() && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    if info.is_null() || size < 24 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let base = module as usize;
    let image = crate::loader::image(base).or_else(|| {
        if crate::loader::images().is_some() {
            return None;
        }
        let regions = memory_regions();
        module_images_with(None, &regions)
            .into_iter()
            .find(|image| image.base == base)
    });
    let Some(image) = image else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    let entry = match image.entry {
        0 => 0,
        rva => base + rva as usize,
    };
    // SAFETY: the caller's promise.
    unsafe {
        (info as *mut usize).write_unaligned(base);
        (info.add(8) as *mut u32).write_unaligned(image.size);
        (info.add(16) as *mut usize).write_unaligned(entry);
    }
    1
}

/// (display name, exe path) for a module base: CodeView PDB stem with an
/// `.exe` suffix wins, then the mapped file's basename; the path is the
/// mapped pathname, falling back to the name for anonymous images.
fn module_display_name(base: usize, regions: &[(usize, usize, String)]) -> (String, String) {
    let pdb_name = pe_info_at(base, regions)
        .and_then(|(_, _, pdb)| pdb)
        .map(|pdb| {
            let file = pdb.rsplit(['\\', '/']).next().unwrap_or(&pdb);
            file.strip_suffix(".pdb")
                .map(|stem| format!("{stem}.exe"))
                .unwrap_or_else(|| file.to_string())
        });
    let mapped_path = regions
        .iter()
        .find(|(start, end, path)| !path.is_empty() && base >= *start && base < *end)
        .map(|(_, _, path)| path.clone())
        .unwrap_or_default();
    // The registered module path's real file name wins: it is the name the
    // guest loaded the image by, unlike the PDB stem (a title DLL would
    // otherwise present as `<stem>.exe`).
    let registered = crate::loader::module_path(base)
        .and_then(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
        })
        .filter(|name| !name.is_empty());
    let name = registered
        .or_else(|| pdb_name.filter(|name| !name.is_empty()))
        .or_else(|| {
            mapped_path
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default();
    let path = if mapped_path.is_empty() { name.clone() } else { mapped_path };
    (name, path)
}

unsafe fn module_entry_next(snapshot: HANDLE, entry: *mut u8, wide: bool, rewind: bool) -> BOOL {
    if entry.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: the caller guarantees a MODULEENTRY32 (dwSize first member);
    // the wide layout needs 1080 bytes, the ANSI one 564.
    let size = unsafe { (entry as *const u32).read_unaligned() };
    if size < if wide { 1080 } else { 564 } {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let mut snapshots = SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(SnapshotData::Modules(modules, index)) = snapshots.get_mut(&(snapshot as usize))
    else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    if rewind {
        *index = 0;
    }
    let Some(module) = modules.get(*index) else {
        set_last_error(18); // ERROR_NO_MORE_FILES
        return 0;
    };
    *index += 1;
    let (base, image_size, name, path) = (module.base, module.size, module.name.clone(), module.path.clone());
    drop(snapshots);
    let write_wide = |offset: usize, text: &str, cap: usize| {
        let units: Vec<u16> = text.encode_utf16().take(cap - 1).collect();
        // SAFETY: the caller guarantees `dwSize` writable bytes at `entry`.
        unsafe {
            std::ptr::copy_nonoverlapping(units.as_ptr(), entry.add(offset) as *mut u16, units.len());
            *entry.add(offset + units.len() * 2) = 0;
        }
    };
    // SAFETY: as above.
    unsafe {
        (entry.add(4) as *mut u32).write_unaligned(0);
        (entry.add(8) as *mut u32).write_unaligned(std::process::id());
        (entry.add(12) as *mut u32).write_unaligned(0);
        (entry.add(16) as *mut u32).write_unaligned(0);
        (entry.add(24) as *mut usize).write_unaligned(base);
        (entry.add(32) as *mut u32).write_unaligned(image_size);
        (entry.add(40) as *mut usize).write_unaligned(base);
    }
    if wide {
        write_wide(48, &name, 256);
        write_wide(560, &path, 260);
    } else {
        // MODULEENTRY32A: szModule[256] at 48, szExePath[260] at 304.
        let write_narrow = |offset: usize, text: &str, cap: usize| {
            let bytes: Vec<u8> = text.bytes().take(cap - 1).collect();
            // SAFETY: the caller guarantees `dwSize` writable bytes at `entry`.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), entry.add(offset), bytes.len());
                *entry.add(offset + bytes.len()) = 0;
            }
        };
        write_narrow(48, &name, 256);
        write_narrow(304, &path, 260);
    }
    1
}

/// # Safety
/// `entry` points to a `MODULEENTRY32W` whose `dwSize` is set by the caller.
pub unsafe extern "win64" fn Module32FirstW(snapshot: HANDLE, entry: *mut u8) -> BOOL {
    unsafe { module_entry_next(snapshot, entry, true, true) }
}

/// # Safety
/// `entry` points to a `MODULEENTRY32W` whose `dwSize` is set by the caller.
pub unsafe extern "win64" fn Module32NextW(snapshot: HANDLE, entry: *mut u8) -> BOOL {
    unsafe { module_entry_next(snapshot, entry, true, false) }
}

/// # Safety
/// `entry` points to a `MODULEENTRY32A` whose `dwSize` is set by the caller.
pub unsafe extern "win64" fn Module32FirstA(snapshot: HANDLE, entry: *mut u8) -> BOOL {
    unsafe { module_entry_next(snapshot, entry, false, true) }
}

/// # Safety
/// `entry` points to a `MODULEENTRY32A` whose `dwSize` is set by the caller.
pub unsafe extern "win64" fn Module32NextA(snapshot: HANDLE, entry: *mut u8) -> BOOL {
    unsafe { module_entry_next(snapshot, entry, false, false) }
}

/// # Safety
/// `buffer` holds `nchars` UTF-16 units when non-null.
pub unsafe extern "win64" fn K32GetModuleBaseNameW(
    process: HANDLE,
    module: *mut c_void,
    buffer: *mut u16,
    nchars: u32,
) -> u32 {
    if process != GetCurrentProcess() && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    if buffer.is_null() || nchars == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let base = module as usize;
    let name = module_name(base).unwrap_or_default();
    let units: Vec<u16> = name.encode_utf16().collect();
    let count = ((nchars as usize).saturating_sub(1)).min(units.len());
    // SAFETY: the caller's promise.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), buffer, count);
        *buffer.add(count) = 0;
    }
    count as u32
}

fn module_full_path(base: usize) -> Option<String> {
    if let Some(path) = crate::loader::module_path(base) {
        return Some(crate::fs::host_to_win_path(&path));
    }
    if let Some(image) = crate::loader::image(base)
        && !image.name.is_empty()
    {
        return Some(image.name);
    }
    let (_, path) = module_display_name(base, &memory_regions());
    (!path.is_empty()).then_some(path)
}

/// # Safety
/// `buffer` holds `size` UTF-16 units when non-null.
pub unsafe extern "win64" fn K32GetModuleFileNameExW(
    process: HANDLE,
    module: *mut c_void,
    buffer: *mut u16,
    size: u32,
) -> u32 {
    if process != GetCurrentProcess() && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    if buffer.is_null() || size == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(path) = module_full_path(module as usize) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let units: Vec<u16> = path.encode_utf16().collect();
    let count = ((size as usize).saturating_sub(1)).min(units.len());
    // SAFETY: the caller's promise.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), buffer, count);
        *buffer.add(count) = 0;
    }
    count as u32
}

/// # Safety
/// `buffer` holds `size` bytes when non-null.
pub unsafe extern "win64" fn K32GetModuleFileNameExA(
    process: HANDLE,
    module: *mut c_void,
    buffer: *mut u8,
    size: u32,
) -> u32 {
    if process != GetCurrentProcess() && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    if buffer.is_null() || size == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(path) = module_full_path(module as usize) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let bytes: Vec<u8> = path.bytes().collect();
    let count = ((size as usize).saturating_sub(1)).min(bytes.len());
    // SAFETY: the caller's promise.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, count);
        *buffer.add(count) = 0;
    }
    count as u32
}

/// # Safety
/// `buffer` holds `nchars` bytes when non-null.
pub unsafe extern "win64" fn K32GetModuleBaseNameA(
    process: HANDLE,
    module: *mut c_void,
    buffer: *mut u8,
    nchars: u32,
) -> u32 {
    if process != GetCurrentProcess() && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    if buffer.is_null() || nchars == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let name = module_name(module as usize).unwrap_or_default();
    let bytes: Vec<u8> = name.bytes().collect();
    let count = ((nchars as usize).saturating_sub(1)).min(bytes.len());
    // SAFETY: the caller's promise.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, count);
        *buffer.add(count) = 0;
    }
    count as u32
}

/// # Safety
/// `buffer` holds `size` bytes and `base_address` is writable for `size`
/// bytes in this process (the only process accepted).
pub unsafe extern "win64" fn WriteProcessMemory(
    process: HANDLE,
    base_address: *mut c_void,
    buffer: *const c_void,
    size: usize,
    bytes_written: *mut usize,
) -> BOOL {
    let current = GetCurrentProcess();
    if process != current && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    if base_address.is_null() || buffer.is_null() {
        set_last_error(998); // ERROR_NOACCESS
        return 0;
    }
    if size == 0 || size > isize::MAX as usize {
        if !bytes_written.is_null() {
            // SAFETY: caller passed a writable out-pointer.
            unsafe { *bytes_written = 0 };
        }
        if size == 0 {
            return 1;
        }
        set_last_error(998); // ERROR_NOACCESS
        return 0;
    }
    let base = base_address as usize;
    let mut copied = 0;
    while copied < size {
        let at = base.wrapping_add(copied);
        let wrote = write_self_piece(at, buffer.wrapping_byte_add(copied), size - copied);
        if wrote == 0 {
            break;
        }
        copied += wrote;
    }
    if !bytes_written.is_null() {
        // SAFETY: caller passed a writable out-pointer.
        unsafe { *bytes_written = copied };
    }
    if copied < size {
        tracing::warn!(
            address = base,
            size,
            copied,
            "WriteProcessMemory refused: the destination is not writable"
        );
        set_last_error(if copied == 0 { 998 } else { 299 });
        return 0;
    }
    1
}

fn write_self(at: usize, from: *const c_void, len: usize) -> usize {
    // The kernel and the guard write there: write-watched card pages are opened for them.
    let _opened = pengvin_linux::mem::dirty::open(at, len);
    // SAFETY: the caller of `WriteProcessMemory` promised `len` bytes at `from`, and that the
    // memory at `at` is its own to write.
    unsafe {
        let bytes = std::slice::from_raw_parts(from.cast::<u8>(), len);
        pengvin_linux::mem::copy_to(at, bytes)
    }
}

fn write_self_piece(at: usize, from: *const c_void, len: usize) -> usize {
    use pengvin_linux::mem::{self, Access, PAGE, State};
    let run = mem::query(at).filter(|run| run.state == State::Committed && run.run.end > at);
    let Some(run) = run else {
        return write_self(at, from, len);
    };
    let len = len.min(run.run.end - at);
    if run.access != Access::ReadExecute {
        return write_self(at, from, len);
    }
    let page = at - at % PAGE;
    let span = (at + len).next_multiple_of(PAGE) - page;
    if mem::protect(page, span, Access::ReadWriteExecute).is_err() {
        return 0;
    }
    let wrote = write_self(at, from, len);
    if let Err(why) = mem::protect(page, span, Access::ReadExecute) {
        tracing::warn!(address = page, size = span, %why, "WriteProcessMemory left code writable");
    }
    wrote
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn CreateProcessW(
    _application_name: *const u16,
    _command_line: *mut u16,
    _process_attributes: *const c_void,
    _thread_attributes: *const c_void,
    _inherit_handles: BOOL,
    _creation_flags: u32,
    _environment: *mut c_void,
    _current_directory: *const u16,
    _startup_info: *const c_void,
    _process_information: *mut c_void,
) -> BOOL {
    // A mod spawning an arbitrary host process is not part of this runtime's
    // guest contract; refuse explicitly rather than reporting success.
    tracing::warn!("CreateProcessW refused: the host does not spawn guest processes");
    set_last_error(120); // ERROR_CALL_NOT_IMPLEMENTED
    0
}

/// # Safety
/// `exit_code` is null or writable.
pub unsafe extern "win64" fn GetExitCodeProcess(process: HANDLE, exit_code: *mut u32) -> BOOL {
    if exit_code.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if process == GetCurrentProcess() || process as usize == usize::MAX {
        // SAFETY: checked non-null; caller passes writable storage.
        unsafe { exit_code.write_unaligned(STILL_ACTIVE) };
        return 1;
    }
    set_last_error(ERROR_INVALID_HANDLE);
    0
}

/// # Safety
/// `buffer` holds `size` bytes and `base_address` is readable for `size`
/// bytes in this process (the only process accepted).
pub unsafe extern "win64" fn ReadProcessMemory(
    process: HANDLE,
    base_address: *const c_void,
    buffer: *mut c_void,
    size: usize,
    bytes_read: *mut usize,
) -> BOOL {
    let current = GetCurrentProcess();
    if process != current && process as usize != usize::MAX {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    if base_address.is_null() || buffer.is_null() {
        set_last_error(998); // ERROR_NOACCESS
        return 0;
    }
    if size == 0 {
        if !bytes_read.is_null() {
            // SAFETY: caller passed a writable out-pointer.
            unsafe { *bytes_read = 0 };
        }
        return 1;
    }
    // Probing unmapped or `PROT_NONE` pages returns `FALSE` (`ERROR_PARTIAL_COPY`) instead of
    // raising `SIGSEGV`, matching Windows `ReadProcessMemory` semantics.
    let copied = if size > isize::MAX as usize {
        0
    } else {
        // SAFETY: the caller's `buffer` holds `size` bytes.
        let into = unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u8>(), size) };
        // As in `write_self`.
        let _opened = pengvin_linux::mem::dirty::open(buffer as usize, size);
        pengvin_linux::mem::copy_from(base_address as usize, into)
    };
    if !bytes_read.is_null() {
        // SAFETY: caller passed a writable out-pointer.
        unsafe { *bytes_read = copied };
    }
    if copied < size {
        set_last_error(299); // ERROR_PARTIAL_COPY
        return 0;
    }
    1
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "ReadProcessMemory" => ReadProcessMemory as *const () as usize,
        "WriteProcessMemory" => WriteProcessMemory as *const () as usize,
        "CreateProcessW" => CreateProcessW as *const () as usize,
        "GetExitCodeProcess" => GetExitCodeProcess as *const () as usize,
        "CreateFiber" => CreateFiber as *const () as usize,
        "DeleteFiber" => DeleteFiber as *const () as usize,
        "SwitchToFiber" => SwitchToFiber as *const () as usize,
        "ConvertThreadToFiber" => ConvertThreadToFiber as *const () as usize,
        "IsThreadAFiber" => IsThreadAFiber as *const () as usize,
        "GetCurrentFiber" => GetCurrentFiber as *const () as usize,
        "CreateToolhelp32Snapshot" => CreateToolhelp32Snapshot as *const () as usize,
        "Thread32First" => Thread32First as *const () as usize,
        "Thread32Next" => Thread32Next as *const () as usize,
        "Module32FirstW" => Module32FirstW as *const () as usize,
        "Module32NextW" => Module32NextW as *const () as usize,
        "Module32FirstA" => Module32FirstA as *const () as usize,
        "Module32NextA" => Module32NextA as *const () as usize,
        "GetThreadContext" => GetThreadContext as *const () as usize,
        "SetThreadContext" => SetThreadContext as *const () as usize,
        "OpenProcess" => OpenProcess as *const () as usize,
        "QueryFullProcessImageNameW" => QueryFullProcessImageNameW as *const () as usize,
        "K32EnumProcessModules" => K32EnumProcessModules as *const () as usize,
        "K32GetModuleInformation" => K32GetModuleInformation as *const () as usize,
        "K32GetModuleBaseNameW" => K32GetModuleBaseNameW as *const () as usize,
        "K32GetModuleBaseNameA" => K32GetModuleBaseNameA as *const () as usize,
        "K32GetModuleFileNameExW" => K32GetModuleFileNameExW as *const () as usize,
        "K32GetModuleFileNameExA" => K32GetModuleFileNameExA as *const () as usize,
        // The extra filter-flag argument sits past the four the K32 form
        // reads, so the Ex entry-point aliases safely.
        "K32EnumProcessModulesEx" => K32EnumProcessModules as *const () as usize,
        "GetCurrentProcess" => GetCurrentProcess as *const () as usize,
        "GetCurrentProcessId" => GetCurrentProcessId as *const () as usize,
        "GetProcessId" => GetProcessId as *const () as usize,
        "GetCurrentThread" => GetCurrentThread as *const () as usize,
        "GetCurrentThreadId" => GetCurrentThreadId as *const () as usize,
        "GetThreadId" => GetThreadId as *const () as usize,
        "OpenThread" => OpenThread as *const () as usize,
        "SetThreadStackGuarantee" => SetThreadStackGuarantee as *const () as usize,
        "GetCurrentThreadStackLimits" => GetCurrentThreadStackLimits as *const () as usize,
        "CreateThread" => CreateThread as *const () as usize,
        "CreateRemoteThreadEx" => CreateRemoteThreadEx as *const () as usize,
        "ExitThread" => ExitThread as *const () as usize,
        "ExitProcess" => ExitProcess as *const () as usize,
        "GetExitCodeThread" => GetExitCodeThread as *const () as usize,
        "SuspendThread" => SuspendThread as *const () as usize,
        "ResumeThread" => ResumeThread as *const () as usize,
        "QueueUserAPC" => crate::apc::QueueUserAPC as *const () as usize,
        "SetThreadAffinityMask" => SetThreadAffinityMask as *const () as usize,
        "GetThreadGroupAffinity" => GetThreadGroupAffinity as *const () as usize,
        "SetThreadGroupAffinity" => SetThreadGroupAffinity as *const () as usize,
        "SetThreadIdealProcessorEx" => SetThreadIdealProcessorEx as *const () as usize,
        "SetThreadPriority" => SetThreadPriority as *const () as usize,
        "GetThreadPriority" => GetThreadPriority as *const () as usize,
        "SetThreadDescription" => SetThreadDescription as *const () as usize,
        "SetProcessPriorityBoost" => SetProcessPriorityBoost as *const () as usize,
        "TlsAlloc" => TlsAlloc as *const () as usize,
        "TlsFree" => TlsFree as *const () as usize,
        "TlsGetValue" => TlsGetValue as *const () as usize,
        "TlsSetValue" => TlsSetValue as *const () as usize,
        "FlsAlloc" => FlsAlloc as *const () as usize,
        "FlsFree" => FlsFree as *const () as usize,
        "FlsGetValue" => FlsGetValue as *const () as usize,
        "FlsSetValue" => FlsSetValue as *const () as usize,
        "GetNativeSystemInfo" => GetNativeSystemInfo as *const () as usize,
        // api-ms-win-core-sysinfo routes to this slice (N04); the winmem
        // arm serves kernel32's mixed-DLL route (N03). Both delegate here.
        "GlobalMemoryStatusEx" => GlobalMemoryStatusEx as *const () as usize,
        "IsProcessorFeaturePresent" => IsProcessorFeaturePresent as *const () as usize,
        "FlushProcessWriteBuffers" => FlushProcessWriteBuffers as *const () as usize,
        "GetStartupInfoW" => GetStartupInfoW as *const () as usize,
        "InitializeProcThreadAttributeList" => {
            InitializeProcThreadAttributeList as *const () as usize
        }
        "UpdateProcThreadAttribute" => UpdateProcThreadAttribute as *const () as usize,
        "DeleteProcThreadAttributeList" => DeleteProcThreadAttributeList as *const () as usize,
        "GetLogicalProcessorInformation" => GetLogicalProcessorInformation as *const () as usize,
        "GetLogicalProcessorInformationEx" => {
            GetLogicalProcessorInformationEx as *const () as usize
        }
        "QueueUserWorkItem" => QueueUserWorkItem as *const () as usize,
        "CreateThreadpoolWork" => CreateThreadpoolWork as *const () as usize,
        "SubmitThreadpoolWork" => SubmitThreadpoolWork as *const () as usize,
        "WaitForThreadpoolWorkCallbacks" => WaitForThreadpoolWorkCallbacks as *const () as usize,
        "CloseThreadpoolWork" => CloseThreadpoolWork as *const () as usize,
        "CreateThreadpoolTimer" => CreateThreadpoolTimer as *const () as usize,
        "SetThreadpoolTimer" => SetThreadpoolTimer as *const () as usize,
        "WaitForThreadpoolTimerCallbacks" => WaitForThreadpoolTimerCallbacks as *const () as usize,
        "CloseThreadpoolTimer" => CloseThreadpoolTimer as *const () as usize,
        "CreateThreadpoolWait" => CreateThreadpoolWait as *const () as usize,
        "SetThreadpoolWait" => SetThreadpoolWait as *const () as usize,
        "WaitForThreadpoolWaitCallbacks" => WaitForThreadpoolWaitCallbacks as *const () as usize,
        "CloseThreadpoolWait" => CloseThreadpoolWait as *const () as usize,
        "CallbackMayRunLong" => CallbackMayRunLong as *const () as usize,
        "DisassociateCurrentThreadFromCallback" => {
            DisassociateCurrentThreadFromCallback as *const () as usize
        }
        "FreeLibraryWhenCallbackReturns" => FreeLibraryWhenCallbackReturns as *const () as usize,
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{
        CloseHandle, CreateEventW, SetEvent, WAIT_OBJECT_0, WaitForSingleObject, parked,
    };
    use crate::time::INFINITE;

    static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn create_thread_wait_exit_code_and_n02_hooks() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        static TARGET_TID: AtomicU32 = AtomicU32::new(0);
        static TARGET_STARTS: AtomicU32 = AtomicU32::new(0);
        static TARGET_EXITS: AtomicU32 = AtomicU32::new(0);
        static TARGET_EXIT_CODE: AtomicU32 = AtomicU32::new(0);
        static TARGET_STACK_VALID: AtomicBool = AtomicBool::new(false);

        fn on_start(tid: u32, low: usize, high: usize) {
            if tid == TARGET_TID.load(Ordering::Acquire) {
                TARGET_STARTS.fetch_add(1, Ordering::SeqCst);
                if low > 0 && high > low {
                    TARGET_STACK_VALID.store(true, Ordering::SeqCst);
                }
            }
        }
        fn on_exit(tid: u32, code: u32) {
            if tid == TARGET_TID.load(Ordering::Acquire) {
                TARGET_EXIT_CODE.store(code, Ordering::SeqCst);
                TARGET_EXITS.fetch_add(1, Ordering::SeqCst);
            }
        }

        TARGET_TID.store(0, Ordering::SeqCst);
        TARGET_STARTS.store(0, Ordering::SeqCst);
        TARGET_EXITS.store(0, Ordering::SeqCst);
        TARGET_EXIT_CODE.store(0, Ordering::SeqCst);
        TARGET_STACK_VALID.store(false, Ordering::SeqCst);
        register_thread_hooks(Some(ThreadHooks {
            on_thread_start: on_start,
            on_thread_exit: on_exit,
        }));

        unsafe extern "win64" fn worker(param: *mut c_void) -> u32 {
            let ev = param as HANDLE;
            assert_eq!(WaitForSingleObject(ev, INFINITE), WAIT_OBJECT_0);
            42
        }

        let gate = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        let mut tid = 0u32;
        let th = unsafe {
            CreateThread(
                ptr::null(),
                0,
                Some(worker),
                gate,
                CREATE_SUSPENDED,
                &mut tid,
            )
        };
        assert!(!th.is_null());
        assert_ne!(tid, 0);
        assert_ne!(tid, GetCurrentThreadId());
        assert_eq!(GetThreadId(th), tid);
        TARGET_TID.store(tid, Ordering::Release);
        assert_eq!(ResumeThread(th), 1);

        let opened = OpenThread(0, FALSE, tid);
        assert!(!opened.is_null());
        assert_eq!(GetThreadId(opened), tid);

        let mut code = 0u32;
        assert_eq!(unsafe { GetExitCodeThread(th, &mut code) }, TRUE);
        assert_eq!(code, STILL_ACTIVE);

        assert_eq!(SetEvent(gate), TRUE);
        assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
        assert_eq!(unsafe { GetExitCodeThread(th, &mut code) }, TRUE);
        assert_eq!(code, 42);

        register_thread_hooks(None);
        assert_eq!(TARGET_STARTS.load(Ordering::SeqCst), 1);
        assert_eq!(TARGET_EXITS.load(Ordering::SeqCst), 1);
        assert_eq!(TARGET_EXIT_CODE.load(Ordering::SeqCst), 42);
        assert!(TARGET_STACK_VALID.load(Ordering::SeqCst));

        assert_eq!(CloseHandle(opened), TRUE);
        assert_eq!(CloseHandle(th), TRUE);
        assert_eq!(CloseHandle(gate), TRUE);
    }

    #[test]
    fn exit_thread_unwinds_and_invokes_fls_callbacks() {
        static FLS_DESTROYED_VAL: AtomicUsize = AtomicUsize::new(0);
        static FLS_IDX: AtomicU32 = AtomicU32::new(FLS_OUT_OF_INDEXES);
        static DTOR_MXCSR: AtomicU32 = AtomicU32::new(0);

        unsafe extern "win64" fn fls_dtor(val: *mut c_void) {
            let mut mxcsr = 0u32;
            // SAFETY: reading the thread's MXCSR control register.
            unsafe { core::arch::asm!("stmxcsr [{}]", in(reg) &mut mxcsr, options(nostack)) };
            DTOR_MXCSR.store(mxcsr, Ordering::SeqCst);
            FLS_DESTROYED_VAL.store(val as usize, Ordering::SeqCst);
        }

        unsafe extern "win64" fn exiter(_param: *mut c_void) -> u32 {
            let idx = FLS_IDX.load(Ordering::Acquire);
            assert_eq!(FlsSetValue(idx, 0xCAFE_BABEusize as *mut c_void), TRUE);
            assert_eq!(FlsGetValue(idx), 0xCAFE_BABEusize as *mut c_void);
            // Set FTZ (bit 15) + DAZ (bit 6) in MXCSR; ExitThread trampoline must restore it.
            let mut mxcsr = 0u32;
            unsafe {
                core::arch::asm!("stmxcsr [{}]", in(reg) &mut mxcsr, options(nostack));
                let dirty = mxcsr | 0x8040;
                core::arch::asm!("ldmxcsr [{}]", in(reg) &dirty, options(nostack));
            }
            ExitThread(0xBEEF);
        }

        let idx = unsafe { FlsAlloc(Some(fls_dtor)) };
        assert_ne!(idx, FLS_OUT_OF_INDEXES);
        FLS_IDX.store(idx, Ordering::Release);
        FLS_DESTROYED_VAL.store(0, Ordering::SeqCst);
        DTOR_MXCSR.store(0x8040, Ordering::SeqCst);

        let th = unsafe {
            CreateThread(
                ptr::null(),
                0,
                Some(exiter),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            )
        };
        assert!(!th.is_null());
        assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
        let mut code = 0u32;
        assert_eq!(unsafe { GetExitCodeThread(th, &mut code) }, TRUE);
        assert_eq!(code, 0xBEEF);
        assert_eq!(FLS_DESTROYED_VAL.load(Ordering::SeqCst), 0xCAFE_BABE);
        assert_eq!(
            DTOR_MXCSR.load(Ordering::SeqCst) & 0x8040,
            0,
            "ExitThread trampoline failed to restore MXCSR before FLS destructors"
        );

        assert_eq!(FlsFree(idx), TRUE);
        assert_eq!(CloseHandle(th), TRUE);
    }

    #[test]
    fn a_title_thread_is_in_the_thread_registry_while_it_runs() {
        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let handle = spawn_title_thread("title thread", 0, move || {
            tid_tx.send(GetCurrentThreadId()).unwrap();
            done_rx.recv().unwrap();
        })
        .unwrap();
        let tid = tid_rx.recv().unwrap();
        let entry = pengvin_linux::thread::info(tid).expect("the title thread is registered");
        assert_eq!(
            entry.class,
            pengvin_linux::thread::Class::Title {
                priority: THREAD_PRIORITY_NORMAL
            }
        );
        assert_eq!(entry.name(), "title thread");
        assert!(entry.has_stack());
        done_tx.send(()).unwrap();
        handle.join().unwrap().unwrap();
        assert!(
            pengvin_linux::thread::info(tid).is_none(),
            "the exited thread is registered"
        );
    }

    #[test]
    fn a_thread_description_is_readable_by_its_tid_while_the_thread_lives() {
        static GO: AtomicU32 = AtomicU32::new(0);
        unsafe extern "win64" fn wait(_: *mut c_void) -> u32 {
            while GO.load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            0
        }
        GO.store(0, Ordering::SeqCst);
        let mut tid = 0u32;
        let th = unsafe { CreateThread(ptr::null(), 0, Some(wait), ptr::null_mut(), 0, &mut tid) };
        assert!(!th.is_null());
        assert_eq!(description_for_tid(tid), None);

        let description: Vec<u16> = "gust of wind\0".encode_utf16().collect();
        assert_eq!(
            unsafe { SetThreadDescription(th, description.as_ptr()) },
            S_OK
        );
        assert_eq!(description_for_tid(tid).as_deref(), Some("gust of wind"));

        GO.store(1, Ordering::SeqCst);
        assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
        assert_eq!(
            description_for_tid(tid),
            None,
            "an exited thread has no description"
        );
        assert_eq!(CloseHandle(th), TRUE);
    }

    #[test]
    fn exit_thread_on_a_title_thread_lands_on_its_pad_and_leaves_the_registry() {
        let _hooks = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        static GIVEN_BACK: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "win64" fn fls_dtor(val: *mut c_void) {
            GIVEN_BACK.store(val as usize, Ordering::SeqCst);
        }
        let idx = unsafe { FlsAlloc(Some(fls_dtor)) };
        assert_ne!(idx, FLS_OUT_OF_INDEXES);
        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        let ended = spawn_title_thread("title thread", 0, move || -> u32 {
            tid_tx.send(GetCurrentThreadId()).unwrap();
            assert_eq!(FlsSetValue(idx, 0x0E71 as *mut c_void), TRUE);
            ExitThread(0x7E57)
        })
        .unwrap()
        .join()
        .expect("ExitThread ends the thread, not the process");
        assert_eq!(ended, Err(0x7E57));
        let tid = tid_rx.recv().unwrap();
        assert!(
            pengvin_linux::thread::info(tid).is_none(),
            "the registration outlived ExitThread"
        );
        assert_eq!(
            GIVEN_BACK.load(Ordering::SeqCst),
            0x0E71,
            "FLS callbacks ran"
        );
        assert!(!THREADS_BY_TID.read().unwrap().contains_key(&tid));
        assert_eq!(FlsFree(idx), TRUE);
    }

    #[test]
    fn a_thread_started_on_a_teb_keeps_the_class_it_was_given() {
        let _hooks = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let class = spawn_with_teb(
            pengvin_linux::thread::Class::Present,
            "host thread",
            0,
            || pengvin_linux::thread::info(pengvin_linux::thread::tid()).map(|i| i.class),
        )
        .unwrap()
        .join()
        .unwrap();
        assert_eq!(class, Ok(Some(pengvin_linux::thread::Class::Present)));
    }

    #[test]
    fn exit_thread_on_a_thread_started_as_the_titles_main_lands_on_its_pad() {
        let ended = std::thread::spawn(|| {
            let registration = pengvin_linux::thread::register_current(
                pengvin_linux::thread::Class::Title { priority: 0 },
                "title main",
            )
            .unwrap();
            let tid = GetCurrentThreadId();
            assert!(pengvin_linux::thread::info(tid).is_some());
            let ran = run_catching_exit(|| -> u32 { ExitThread(3) });
            if let Err(code) = ran {
                retire_current_thread(code);
            }
            drop(registration);
            (tid, ran)
        })
        .join()
        .expect("ExitThread ends the thread, not the process");
        let (tid, ran) = ended;
        assert_eq!(ran, Err(3));
        assert!(pengvin_linux::thread::info(tid).is_none());
        assert_eq!(run_catching_exit(|| 5), Ok(5), "a return is not an exit");
    }

    #[test]
    fn set_thread_priority_reaches_the_thread_registry() {
        let tid = spawn_title_thread("title thread", 0, || {
            assert_eq!(SetThreadPriority(CURRENT_THREAD_HANDLE, 2), TRUE);
            let entry = pengvin_linux::thread::info(GetCurrentThreadId()).unwrap();
            assert_eq!(
                entry.class,
                pengvin_linux::thread::Class::Title { priority: 2 }
            );
            GetCurrentThreadId()
        })
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
        assert!(pengvin_linux::thread::info(tid).is_none());
    }

    #[test]
    fn a_title_thread_runs_fls_callbacks_and_abandons_its_mutexes_when_it_ends() {
        let _hooks = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        static GIVEN_BACK: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "win64" fn fls_dtor(val: *mut c_void) {
            GIVEN_BACK.store(val as usize, Ordering::SeqCst);
        }
        let idx = unsafe { FlsAlloc(Some(fls_dtor)) };
        assert_ne!(idx, FLS_OUT_OF_INDEXES);
        let mutex = unsafe { crate::sync::CreateMutexW(ptr::null(), FALSE, ptr::null()) } as usize;
        assert_ne!(mutex, 0);
        let tid = spawn_title_thread("title thread", 0, move || {
            assert_eq!(FlsSetValue(idx, 0x5EED as *mut c_void), TRUE);
            assert_eq!(WaitForSingleObject(mutex as HANDLE, 0), WAIT_OBJECT_0);
            GetCurrentThreadId()
        })
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
        assert_eq!(GIVEN_BACK.load(Ordering::SeqCst), 0x5EED);
        assert_eq!(
            WaitForSingleObject(mutex as HANDLE, 0),
            crate::sync::WAIT_ABANDONED
        );
        assert!(!THREADS_BY_TID.read().unwrap().contains_key(&tid));
        assert_eq!(FlsFree(idx), TRUE);
        assert_eq!(CloseHandle(mutex as HANDLE), TRUE);
    }

    #[test]
    fn a_title_thread_with_no_teb_to_take_runs_on_no_gs_rather_than_its_parents() {
        let _hooks = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        register_thread_hooks(None);
        let gs = || {
            let mut base = 0usize;
            unsafe {
                libc::syscall(
                    libc::SYS_arch_prctl,
                    0x1004 as libc::c_long,
                    &mut base as *mut usize,
                )
            };
            base
        };
        let parent = std::thread::spawn(move || {
            let stand_in = Box::leak(Box::new([0u8; 64])).as_ptr() as libc::c_long;
            unsafe { libc::syscall(libc::SYS_arch_prctl, 0x1001 as libc::c_long, stand_in) };
            let child = spawn_title_thread("title thread", 0, gs)
                .unwrap()
                .join()
                .unwrap()
                .unwrap();
            let own = gs();
            clear_gs();
            (own, child)
        });
        let (own, child) = parent.join().unwrap();
        assert_ne!(own, 0);
        assert_eq!(child, 0);
    }

    #[test]
    fn create_suspended_affinity_and_resume() {
        static RAN: AtomicBool = AtomicBool::new(false);
        static OBSERVED_MASK: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "win64" fn check_affinity(_param: *mut c_void) -> u32 {
            let mut ga = GROUP_AFFINITY::default();
            assert_eq!(
                unsafe { GetThreadGroupAffinity(GetCurrentThread(), &mut ga) },
                TRUE
            );
            OBSERVED_MASK.store(ga.Mask, Ordering::SeqCst);
            RAN.store(true, Ordering::SeqCst);
            7
        }

        RAN.store(false, Ordering::SeqCst);
        OBSERVED_MASK.store(0, Ordering::SeqCst);

        let mut cur_ga = GROUP_AFFINITY::default();
        assert_eq!(
            unsafe { GetThreadGroupAffinity(GetCurrentThread(), &mut cur_ga) },
            TRUE
        );
        let single_cpu = cur_ga.Mask & cur_ga.Mask.wrapping_neg();
        assert_ne!(single_cpu, 0);

        let mut tid = 0u32;
        let th = unsafe {
            CreateThread(
                ptr::null(),
                0,
                Some(check_affinity),
                ptr::null_mut(),
                CREATE_SUSPENDED,
                &mut tid,
            )
        };
        assert!(!th.is_null());
        parked::on_futex(tid);
        assert!(
            !RAN.load(Ordering::SeqCst),
            "suspended thread ran before ResumeThread"
        );

        let prev = SetThreadAffinityMask(th, single_cpu);
        assert_ne!(prev, 0);
        assert_eq!(ResumeThread(th), 1);
        assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
        assert!(RAN.load(Ordering::SeqCst));
        assert_eq!(OBSERVED_MASK.load(Ordering::SeqCst), single_cpu);

        let mut code = 0u32;
        assert_eq!(unsafe { GetExitCodeThread(th, &mut code) }, TRUE);
        assert_eq!(code, 7);
        assert_eq!(CloseHandle(th), TRUE);
    }

    fn update_attr(list: &mut [u8], attr: usize, value: *const c_void, size: usize) -> (BOOL, u32) {
        set_last_error(0);
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list.as_mut_ptr().cast(),
                0,
                attr,
                value,
                size,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        (ok, last_error())
    }

    fn new_attr_list(count: u32) -> Vec<u8> {
        let mut size = 0usize;
        assert_eq!(
            unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &mut size) },
            FALSE
        );
        let mut buf = vec![0u8; size];
        assert_eq!(
            unsafe {
                InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), count, 0, &mut size)
            },
            TRUE
        );
        buf
    }

    #[test]
    fn attribute_list_sizes_stores_and_validates_like_windows() {
        // Windows x64 / Wine: 24-byte header + 24 bytes per entry.
        for (count, want) in [(0u32, 24usize), (1, 48), (2, 72)] {
            let mut size = 0usize;
            unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &mut size) };
            assert_eq!(size, want, "size for {count} entries");
        }

        let mut list = new_attr_list(2);
        let ga = GROUP_AFFINITY {
            Mask: 0b10,
            Group: 0,
            Reserved: [0; 3],
        };
        let ideal = PROCESSOR_NUMBER {
            Group: 0,
            Number: 1,
            Reserved: 0,
        };
        let ga_ptr = (&ga as *const GROUP_AFFINITY).cast::<c_void>();
        let ideal_ptr = (&ideal as *const PROCESSOR_NUMBER).cast::<c_void>();

        set_last_error(0);
        let flagged = unsafe {
            UpdateProcThreadAttribute(
                list.as_mut_ptr().cast(),
                1,
                PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY,
                ga_ptr,
                16,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!((flagged, last_error()), (FALSE, ERROR_INVALID_PARAMETER));

        // `PROC_THREAD_ATTRIBUTE_PARENT_PROCESS`: valid on Windows, not applied here.
        let parent = 0usize;
        let parent_ptr = (&parent as *const usize).cast::<c_void>();
        assert_eq!(
            update_attr(&mut list, 0x0002_0000, parent_ptr, 8),
            (FALSE, ERROR_NOT_SUPPORTED)
        );
        assert_eq!(
            update_attr(&mut list, PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY, ga_ptr, 8),
            (FALSE, ERROR_BAD_LENGTH)
        );
        assert_eq!(
            update_attr(
                &mut list,
                PROC_THREAD_ATTRIBUTE_IDEAL_PROCESSOR,
                ideal_ptr,
                8
            ),
            (FALSE, ERROR_BAD_LENGTH)
        );

        assert_eq!(
            update_attr(&mut list, PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY, ga_ptr, 16).0,
            TRUE
        );
        assert_eq!(
            update_attr(&mut list, PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY, ga_ptr, 16),
            (FALSE, ERROR_OBJECT_NAME_EXISTS)
        );
        assert_eq!(
            update_attr(
                &mut list,
                PROC_THREAD_ATTRIBUTE_IDEAL_PROCESSOR,
                ideal_ptr,
                4
            )
            .0,
            TRUE
        );
        assert_eq!(
            update_attr(
                &mut list,
                PROC_THREAD_ATTRIBUTE_IDEAL_PROCESSOR,
                ideal_ptr,
                4
            ),
            (FALSE, ERROR_GEN_FAILURE)
        );

        let stored = unsafe { thread_start_attrs(list.as_ptr().cast()) }.unwrap();
        assert_eq!(stored.affinity_mask, Some(0b10));
        assert_eq!(stored.ideal_processor, Some(ideal));
        unsafe { DeleteProcThreadAttributeList(list.as_mut_ptr().cast()) };
    }

    #[test]
    fn create_remote_thread_ex_applies_group_affinity_and_ideal_processor() {
        struct Seen {
            cpus: AtomicU32,
            first_cpu: AtomicU32,
        }

        unsafe extern "win64" fn report_affinity(param: *mut c_void) -> u32 {
            let seen = unsafe { &*(param as *const Seen) };
            let set = pengvin_linux::sys::affinity(0).unwrap();
            let count: u32 = set.iter().map(|word| word.count_ones()).sum();
            seen.cpus.store(count, Ordering::SeqCst);
            let first = (set.iter().enumerate())
                .find_map(|(i, &word)| (word != 0).then(|| i * 64 + word.trailing_zeros() as usize))
                .unwrap_or(usize::MAX);
            seen.first_cpu.store(first as u32, Ordering::SeqCst);
            0
        }

        let allowed = get_affinity_mask_tid(0).unwrap();
        assert_ne!(allowed, 0);
        let cpu = usize::BITS - 1 - allowed.leading_zeros();

        let mut list = new_attr_list(2);
        let ga = GROUP_AFFINITY {
            Mask: 1usize << cpu,
            Group: 0,
            Reserved: [0; 3],
        };
        let ideal = PROCESSOR_NUMBER {
            Group: 0,
            Number: cpu as u8,
            Reserved: 0,
        };
        assert_eq!(
            update_attr(
                &mut list,
                PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY,
                (&ga as *const GROUP_AFFINITY).cast(),
                16
            )
            .0,
            TRUE
        );
        assert_eq!(
            update_attr(
                &mut list,
                PROC_THREAD_ATTRIBUTE_IDEAL_PROCESSOR,
                (&ideal as *const PROCESSOR_NUMBER).cast(),
                4
            )
            .0,
            TRUE
        );

        let seen = Seen {
            cpus: AtomicU32::new(0),
            first_cpu: AtomicU32::new(u32::MAX),
        };
        let mut tid = 0u32;
        let th = unsafe {
            CreateRemoteThreadEx(
                GetCurrentProcess(),
                ptr::null(),
                0,
                Some(report_affinity),
                (&seen as *const Seen).cast_mut().cast(),
                0,
                list.as_ptr().cast(),
                &mut tid,
            )
        };
        assert!(!th.is_null());
        assert_ne!(tid, 0);
        assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
        assert_eq!(seen.cpus.load(Ordering::SeqCst), 1);
        assert_eq!(seen.first_cpu.load(Ordering::SeqCst), cpu);

        let obj = lookup_thread_handle(th).unwrap();
        assert_eq!(
            *obj.ideal_processor
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            ideal
        );
        drop(obj);
        assert_eq!(CloseHandle(th), TRUE);
        unsafe { DeleteProcThreadAttributeList(list.as_mut_ptr().cast()) };
    }

    #[test]
    fn a_range_is_held_only_by_one_region_whole() {
        let regions: Vec<(usize, usize, String)> =
            [(0x1000, 0x2000), (0x2000, 0x3000), (0x5000, 0x6000)]
                .map(|(start, end)| (start, end, String::new()))
                .into();
        let cases = [
            ("the whole of a region", 0x1000, 0x1000, true),
            ("up to a region's end", 0x1ff0, 0x10, true),
            ("across two regions that touch", 0x1ff0, 0x11, false),
            ("before the first", 0x0fff, 1, false),
            ("in a gap", 0x3000, 1, false),
            ("the last byte of the last", 0x5fff, 1, true),
            ("past the last", 0x6000, 1, false),
            ("nothing, inside a region", 0x2500, 0, true),
            ("an address that wraps", usize::MAX - 1, 8, false),
        ];
        for (what, addr, len, want) in cases {
            assert_eq!(region_holds(&regions, addr, len), want, "{what}");
        }
    }

    #[test]
    fn only_images_on_a_64k_boundary_are_modules() {
        const MAP: usize = 4 * IMAGE_ALIGNMENT;
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                MAP,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        } as usize;
        assert_ne!(map, libc::MAP_FAILED as usize);
        let aligned = map.next_multiple_of(IMAGE_ALIGNMENT);
        let off_boundary = aligned + IMAGE_ALIGNMENT + 0x1000;
        for base in [aligned, off_boundary] {
            // SAFETY: both lie inside the mapping above.
            unsafe {
                *(base as *mut u16) = 0x5A4D;
                *((base + 0x3C) as *mut i32) = 0x80;
                *((base + 0x80) as *mut u32) = 0x0000_4550;
                *((base + 0x84) as *mut u16) = 0x8664;
                // SizeOfImage, at 24 + 56 into the NT headers.
                *((base + 0x80 + 24 + 56) as *mut u32) = 0x2000;
            }
        }
        // A region of its own at each start, as the loader's per-section protections leave them.
        for base in [aligned, off_boundary] {
            unsafe { libc::mprotect(base as *mut c_void, 0x1000, libc::PROT_READ) };
        }
        let bases = module_bases(&memory_regions());
        unsafe { libc::munmap(map as *mut c_void, MAP) };
        assert!(bases.contains(&aligned), "the aligned image is a module");
        assert!(!bases.contains(&off_boundary), "one off the boundary is not");
    }

    #[test]
    fn create_remote_thread_ex_refuses_group_affinity_it_cannot_apply() {
        unsafe extern "win64" fn must_not_run(param: *mut c_void) -> u32 {
            unsafe { &*(param as *const AtomicBool) }.store(true, Ordering::SeqCst);
            0
        }

        let allowed = get_affinity_mask_tid(0).unwrap();
        let in_set = allowed.isolate_lowest_one();
        let cases = [
            GROUP_AFFINITY {
                Mask: in_set,
                Group: 1,
                Reserved: [0; 3],
            },
            GROUP_AFFINITY {
                Mask: in_set,
                Group: 0,
                Reserved: [0, 1, 0],
            },
            GROUP_AFFINITY {
                Mask: 0,
                Group: 0,
                Reserved: [0; 3],
            },
        ];

        for ga in cases {
            let mut list = new_attr_list(1);
            assert_eq!(
                update_attr(
                    &mut list,
                    PROC_THREAD_ATTRIBUTE_GROUP_AFFINITY,
                    (&ga as *const GROUP_AFFINITY).cast(),
                    16
                )
                .0,
                TRUE
            );
            let ran = AtomicBool::new(false);
            set_last_error(0);
            let th = unsafe {
                CreateRemoteThreadEx(
                    GetCurrentProcess(),
                    ptr::null(),
                    0,
                    Some(must_not_run),
                    (&ran as *const AtomicBool).cast_mut().cast(),
                    0,
                    list.as_ptr().cast(),
                    ptr::null_mut(),
                )
            };
            assert!(th.is_null(), "{ga:?} was accepted");
            assert_eq!(last_error(), ERROR_INVALID_PARAMETER, "{ga:?}");
            assert!(!ran.load(Ordering::SeqCst), "{ga:?} ran the start routine");
        }
    }

    #[test]
    fn suspend_and_resume_live_thread() {
        struct Shared {
            ticks: AtomicU32,
            stop: AtomicBool,
            errno_clobbered: AtomicBool,
        }
        let shared = Arc::new(Shared {
            ticks: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            errno_clobbered: AtomicBool::new(false),
        });

        unsafe extern "win64" fn spinner(param: *mut c_void) -> u32 {
            let s = unsafe { &*(param as *const Shared) };
            const SENTINEL_ERRNO: libc::c_int = libc::ENOENT;
            unsafe { *libc::__errno_location() = SENTINEL_ERRNO };
            while !s.stop.load(Ordering::Acquire) {
                s.ticks.fetch_add(1, Ordering::Relaxed);
                for _ in 0..200_000 {
                    std::hint::spin_loop();
                }
                if unsafe { *libc::__errno_location() } != SENTINEL_ERRNO {
                    s.errno_clobbered.store(true, Ordering::SeqCst);
                }
            }
            0
        }

        let mut tid = 0u32;
        let th = unsafe {
            CreateThread(
                ptr::null(),
                0,
                Some(spinner),
                Arc::as_ptr(&shared) as *mut c_void,
                0,
                &mut tid,
            )
        };
        assert!(!th.is_null());

        parked::until("the spinner ticks", || {
            shared.ticks.load(Ordering::Relaxed) >= 3
        });

        assert_eq!(SuspendThread(th), 0);
        // The spinner makes no futex call of its own: this is the suspend handler holding it.
        parked::on_futex(tid);
        let frozen = shared.ticks.load(Ordering::Relaxed);
        for _ in 0..100 {
            std::thread::yield_now();
        }
        assert_eq!(
            shared.ticks.load(Ordering::Relaxed),
            frozen,
            "suspended thread kept ticking"
        );

        assert_eq!(ResumeThread(th), 1);
        parked::until("the resumed thread advances", || {
            shared.ticks.load(Ordering::Relaxed) != frozen
        });

        shared.stop.store(true, Ordering::Release);
        assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
        assert!(
            !shared.errno_clobbered.load(Ordering::SeqCst),
            "SIGUSR2 suspend handler clobbered errno"
        );
        assert_eq!(CloseHandle(th), TRUE);
    }

    #[test]
    fn stack_reserve_follows_the_windows_rule() {
        const K: usize = 1024;
        const M: usize = 1024 * 1024;
        const FLAG: u32 = STACK_SIZE_PARAM_IS_A_RESERVATION;
        let cases = [
            (0, 0, M, M),
            (0, FLAG, M, M),
            (0, 0, 2 * M, 2 * M),
            (64 * K, 0, M, M),
            (M - 1, 0, M, M),
            (M, 0, M, M),
            (M + 1, 0, M, 2 * M),
            (3 * M, 0, M, 3 * M),
            (5 * M / 2, 0, M, 3 * M),
            (3 * M, 0, 4 * M, 4 * M),
            (M + 1, FLAG, 2 * M, M + 64 * K),
            (3 * M, FLAG, M, 3 * M),
            // A default that is not a multiple of 64 KiB is rounded too.
            (0, 0, M + 1, M + 64 * K),
            (256 * K, FLAG, M, M),
            (256 * K + 1, FLAG, 2 * M, M),
            (1, FLAG, M, M),
            (0, 0, 512 * K, M),
            (64 * K, 0, 512 * K, M),
        ];
        for (size, flags, default, want) in cases {
            assert_eq!(
                stack_reserve_for(size, flags, default),
                Some(want),
                "dwStackSize {size:#x} flags {flags:#x} default {default:#x}"
            );
        }
        assert_eq!(stack_reserve_for(usize::MAX, 0, M), None);
        assert_eq!(stack_reserve_for(usize::MAX, FLAG, M), None);
    }

    static STACK_RESERVE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn default_stack_reserve_rounds_and_clears() {
        let _guard = STACK_RESERVE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set_default_stack_reserve(0);
        assert_eq!(default_stack_reserve(), 2 * 1024 * 1024);
        set_default_stack_reserve(1024 * 1024 + 1);
        assert_eq!(default_stack_reserve(), 1024 * 1024 + 64 * 1024);
        set_default_stack_reserve(4096);
        assert_eq!(default_stack_reserve(), 64 * 1024);
        set_default_stack_reserve(usize::MAX);
        assert_eq!(default_stack_reserve() % (64 * 1024), 0);
        set_default_stack_reserve(0);
        assert_eq!(default_stack_reserve(), 2 * 1024 * 1024);
    }

    #[test]
    fn process_memory_calls_write_into_the_card_driver_s_watched_pages() {
        use crate::winmem::tests::{DriverPages, serial};
        const PAGE: usize = pengvin_linux::mem::PAGE;
        let _serial = serial();
        let pages = DriverPages::new();
        let data: Vec<u8> = (0..PAGE).map(|i| (i % 251) as u8).collect();
        let this = GetCurrentProcess();
        let mut done = 0;
        let (read, written) = (
            pages.at as *mut c_void,
            (pages.at + 2 * PAGE) as *mut c_void,
        );
        // SAFETY: committed read-write pages of the test and locals that outlive the calls.
        unsafe {
            let from = data.as_ptr().cast::<c_void>();
            assert_eq!(ReadProcessMemory(this, from, read, PAGE, &mut done), 1);
            assert_eq!(done, PAGE);
            assert_eq!(WriteProcessMemory(this, written, from, PAGE, &mut done), 1);
            assert_eq!(done, PAGE);
            for at in [read, written] {
                assert_eq!(std::slice::from_raw_parts(at.cast::<u8>(), PAGE), data);
            }
            assert_eq!(pages.listed(), [0, 2 * PAGE], "both read as written");

            assert_eq!(
                WriteProcessMemory(this, written, from, usize::MAX / 2 + 1, &mut done),
                0
            );
            assert_eq!((done, last_error()), (0, 998), "no size of a buffer");
        }
    }

    #[test]
    fn a_stack_guarantee_answers_the_one_before() {
        std::thread::spawn(|| {
            let set = |size: u32| {
                let mut size = size;
                // SAFETY: a local to read and write.
                let ok = unsafe { SetThreadStackGuarantee(&mut size) };
                (ok, size)
            };
            assert_eq!(set(0x5000), (TRUE, 0));
            assert_eq!(set(0), (TRUE, 0x5000));
            assert_eq!(set(0x1000), (TRUE, 0x5000));
            assert_eq!(set(0), (TRUE, 0x5000), "it did not shrink");
            assert_eq!(set(u32::MAX).0, FALSE, "more than the stack");
            assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn create_thread_stack_is_the_windows_reserve() {
        const K: usize = 1024;
        const M: usize = 1024 * 1024;
        let _guard = STACK_RESERVE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        unsafe extern "win64" fn report_stack(param: *mut c_void) -> u32 {
            let mut low = 0usize;
            let mut high = 0usize;
            unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
            let local = (&low as *const usize) as usize;
            let size = if low < local && local < high {
                high - low
            } else {
                0
            };
            // SAFETY: the test passes a live `AtomicUsize` and joins the thread.
            unsafe { &*(param as *const AtomicUsize) }.store(size, Ordering::SeqCst);
            0
        }
        let stack_of = |size: usize, flags: u32| -> usize {
            let got = AtomicUsize::new(usize::MAX);
            let th = unsafe {
                CreateThread(
                    ptr::null(),
                    size,
                    Some(report_stack),
                    &got as *const AtomicUsize as *mut c_void,
                    flags,
                    ptr::null_mut(),
                )
            };
            assert!(!th.is_null());
            assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
            assert_eq!(CloseHandle(th), TRUE);
            got.load(Ordering::SeqCst)
        };

        // glibc hands a new thread the smallest cached stack of an exited
        // thread that is at least the size asked for and at most 4 times it,
        // and the test harness and the other tests leave 2 MiB stacks there,
        // so a 1 MiB request can come back as 2 MiB. Every size asked for
        // below is over 2 MiB, and they run in ascending order so none of our
        // own earlier stacks fits a later one.
        const DEFAULT: usize = 2 * M + 256 * K;
        set_default_stack_reserve(DEFAULT);
        let results = [
            (0, 0, DEFAULT),
            (64 * K, 0, DEFAULT),
            (5 * M / 2, STACK_SIZE_PARAM_IS_A_RESERVATION, 5 * M / 2),
            (5 * M / 2, 0, 3 * M),
        ]
        .map(|(size, flags, want)| (size, flags, want, stack_of(size, flags)));
        // The floor, last: a 256 KiB reservation must get at least 1 MiB. The
        // glibc cache may hand it a larger stack, so only the lower bound is
        // exact here; `stack_reserve_follows_the_windows_rule` pins the value.
        let floored = stack_of(256 * K, STACK_SIZE_PARAM_IS_A_RESERVATION);
        set_default_stack_reserve(0);
        assert!(
            floored + 64 * K >= M,
            "a 256 KiB reservation got a {floored:#x} stack, below the 1 MiB floor"
        );

        // glibc reports exactly the size it was given; the slack only allows
        // a libc that leaves its guard page or static TLS out of the report.
        const SLACK: usize = 64 * K;
        for (size, flags, want, got) in results {
            assert!(
                got.abs_diff(want) <= SLACK,
                "dwStackSize {size:#x} flags {flags:#x}: stack {got:#x}, want {want:#x}"
            );
        }
    }

    #[test]
    fn tls_isolation_and_slot_reuse_safety() {
        let slot = TlsAlloc();
        assert_ne!(slot, TLS_OUT_OF_INDEXES);

        set_last_error(1234);
        assert!(TlsGetValue(slot).is_null());
        assert_eq!(
            last_error(),
            ERROR_SUCCESS,
            "TlsGetValue must clear LastError"
        );

        assert_eq!(TlsSetValue(slot, 0x1111usize as *mut c_void), TRUE);
        assert_eq!(TlsGetValue(slot), 0x1111usize as *mut c_void);

        let other = std::thread::spawn(move || {
            assert!(TlsGetValue(slot).is_null());
            assert_eq!(TlsSetValue(slot, 0x2222usize as *mut c_void), TRUE);
            assert_eq!(TlsGetValue(slot), 0x2222usize as *mut c_void);
        });
        other.join().unwrap();
        assert_eq!(TlsGetValue(slot), 0x1111usize as *mut c_void);

        assert_eq!(TlsFree(slot), TRUE);
        let reused = TlsAlloc();
        assert_ne!(reused, TLS_OUT_OF_INDEXES);
        assert!(TlsGetValue(reused).is_null());
        assert_eq!(TlsFree(reused), TRUE);
    }

    #[test]
    fn sysinfo_cpuid_memstatus_membarrier_and_topology() {
        let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        unsafe { GetNativeSystemInfo(&mut info) };
        assert_eq!(info.wProcessorArchitecture, PROCESSOR_ARCHITECTURE_AMD64);
        assert_eq!(info.dwPageSize, 4096);
        assert_eq!(info.dwAllocationGranularity, 65536);
        assert!(info.dwNumberOfProcessors >= 1);

        assert_eq!(IsProcessorFeaturePresent(10), TRUE); // SSE2
        assert_eq!(IsProcessorFeaturePresent(8), TRUE); // RDTSC

        FlushProcessWriteBuffers();

        let mut ms = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        assert_eq!(unsafe { GlobalMemoryStatusEx(&mut ms) }, TRUE);
        assert!(ms.ullTotalPhys > 0 && ms.ullAvailPhys <= ms.ullTotalPhys);

        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        unsafe { GetStartupInfoW(&mut si) };
        assert_eq!(si.cb as usize, size_of::<STARTUPINFOW>());

        let mut size = 0usize;
        assert_eq!(
            unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut size) },
            FALSE
        );
        assert_eq!(last_error(), ERROR_INSUFFICIENT_BUFFER);
        let mut buf = vec![0u8; size];
        assert_eq!(
            unsafe { InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), 2, 0, &mut size) },
            TRUE
        );
        unsafe { DeleteProcThreadAttributeList(buf.as_mut_ptr().cast()) };

        let mut len = 0u32;
        assert_eq!(
            unsafe { GetLogicalProcessorInformation(ptr::null_mut(), &mut len) },
            FALSE
        );
        assert_eq!(last_error(), ERROR_INSUFFICIENT_BUFFER);
        let count = len as usize / size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
        let mut recs = vec![
            SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
                ProcessorMask: 0,
                Relationship: 0,
                _pad: 0,
                Payload: [0; 2],
            };
            count
        ];
        assert_eq!(
            unsafe { GetLogicalProcessorInformation(recs.as_mut_ptr(), &mut len) },
            TRUE
        );
        assert!(count >= 3);

        let mut ex_len = 0u32;
        assert_eq!(
            unsafe { GetLogicalProcessorInformationEx(RELATION_ALL, ptr::null_mut(), &mut ex_len) },
            FALSE
        );
        assert_eq!(last_error(), ERROR_INSUFFICIENT_BUFFER);
        let mut ex_buf = vec![0u8; ex_len as usize];
        assert_eq!(
            unsafe {
                GetLogicalProcessorInformationEx(
                    RELATION_ALL,
                    ex_buf.as_mut_ptr().cast(),
                    &mut ex_len,
                )
            },
            TRUE
        );

        assert_eq!(parse_cpu_list("0,4"), (1 << 0) | (1 << 4));
        assert_eq!(parse_cpu_list("0-3,8-9"), 0b11_0000_1111);
        assert_eq!(parse_cache_size("48K"), 48 * 1024);
        assert_eq!(parse_cache_size("32M"), 32 * 1024 * 1024);
        assert_eq!(parse_cache_type("Data"), CACHE_DATA);
        assert_eq!(parse_cache_type("Instruction"), CACHE_INSTRUCTION);
        assert_eq!(parse_cache_type("Unified"), CACHE_UNIFIED);

        let mut at = 0;
        while at < ex_len as usize {
            let word = |o: usize| u32::from_le_bytes(ex_buf[o..o + 4].try_into().unwrap());
            let (relation, size) = (word(at), word(at + 4) as usize);
            assert!(size >= 8, "record of {size} bytes at {at}");
            if relation == RELATION_CACHE as u32 {
                assert_eq!(size, 56);
            }
            at += size;
        }
        assert_eq!(at, ex_len as usize);
    }

    #[test]
    fn processor_records_list_cores_caches_the_node_then_packages() {
        let topo = HostTopology {
            ncpus: 4,
            all_mask: 0b1111,
            cores: vec![0b0101, 0b0010],
            packages: vec![0b1111],
            caches: vec![CacheDesc {
                level: 1,
                associativity: 12,
                line_size: 64,
                size_bytes: 48 * 1024,
                cache_type: CACHE_DATA,
                mask: 0b0101,
            }],
        };
        let got: Vec<_> = processor_records(&topo)
            .iter()
            .map(|r| (r.ProcessorMask, r.Relationship, r.Payload))
            .collect();
        // CACHE_DESCRIPTOR: level, associativity, line size u16, size u32, then the type.
        let cache = [
            u64::from_le_bytes([1, 12, 64, 0, 0, 0xC0, 0, 0]),
            CACHE_DATA as u64,
        ];
        assert_eq!(
            got,
            [
                (0b0101, RELATION_PROCESSOR_CORE, [u64::from(LTP_PC_SMT), 0]),
                (0b0010, RELATION_PROCESSOR_CORE, [0, 0]),
                (0b0101, RELATION_CACHE, cache),
                (0b1111, RELATION_NUMA_NODE, [0, 0]),
                (0b1111, RELATION_PROCESSOR_PACKAGE, [0, 0]),
            ]
        );
    }

    #[test]
    fn threadpool_work_timer_wait_and_queue_user_work_item() {
        let ev = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        unsafe extern "win64" fn quwi_cb(ctx: *mut c_void) -> u32 {
            SetEvent(ctx as HANDLE);
            0
        }
        assert_eq!(unsafe { QueueUserWorkItem(Some(quwi_cb), ev, 0) }, TRUE);
        assert_eq!(WaitForSingleObject(ev, 2_000), WAIT_OBJECT_0);
        assert_eq!(CloseHandle(ev), TRUE);

        static WORK_DONE: AtomicU32 = AtomicU32::new(0);
        unsafe extern "win64" fn work_cb(
            _inst: *mut c_void,
            _ctx: *mut c_void,
            _work: *mut TP_WORK,
        ) {
            WORK_DONE.fetch_add(1, Ordering::Relaxed);
        }
        WORK_DONE.store(0, Ordering::SeqCst);
        let work = unsafe { CreateThreadpoolWork(Some(work_cb), ptr::null_mut(), ptr::null()) };
        assert!(!work.is_null());
        for _ in 0..64 {
            unsafe { SubmitThreadpoolWork(work) };
        }
        unsafe {
            WaitForThreadpoolWorkCallbacks(work, FALSE);
            CloseThreadpoolWork(work);
        }
        assert_eq!(WORK_DONE.load(Ordering::SeqCst), 64);

        static TIMER_FIRED: AtomicU32 = AtomicU32::new(0);
        unsafe extern "win64" fn timer_cb(
            _inst: *mut c_void,
            _ctx: *mut c_void,
            _t: *mut TP_TIMER,
        ) {
            TIMER_FIRED.fetch_add(1, Ordering::SeqCst);
        }
        TIMER_FIRED.store(0, Ordering::SeqCst);
        let timer = unsafe { CreateThreadpoolTimer(Some(timer_cb), ptr::null_mut(), ptr::null()) };
        let due = FILETIME::from_ticks((-100_000i64) as u64); // 10 ms relative
        unsafe {
            SetThreadpoolTimer(timer, &due, 0, 0);
            WaitForThreadpoolTimerCallbacks(timer, FALSE);
            CloseThreadpoolTimer(timer);
        }
        assert_eq!(TIMER_FIRED.load(Ordering::SeqCst), 1);

        static WAIT_RESULT: AtomicU32 = AtomicU32::new(u32::MAX);
        unsafe extern "win64" fn wait_cb(
            _inst: *mut c_void,
            _ctx: *mut c_void,
            _w: *mut TP_WAIT,
            res: u32,
        ) {
            WAIT_RESULT.store(res, Ordering::SeqCst);
        }
        WAIT_RESULT.store(u32::MAX, Ordering::SeqCst);
        let wev = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        let tpw = unsafe { CreateThreadpoolWait(Some(wait_cb), ptr::null_mut(), ptr::null()) };
        unsafe { SetThreadpoolWait(tpw, wev, ptr::null()) };
        assert_eq!(tp_wait_strong_count(tpw), 2, "the arm is registered");
        assert_eq!(SetEvent(wev), TRUE);
        unsafe {
            WaitForThreadpoolWaitCallbacks(tpw, FALSE);
            CloseThreadpoolWait(tpw);
        }
        assert_eq!(WAIT_RESULT.load(Ordering::SeqCst), WAIT_OBJECT_0);
        assert_eq!(CloseHandle(wev), TRUE);
    }

    fn wait_until(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if cond() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
    }

    fn threads_named(name: &str) -> usize {
        std::fs::read_dir("/proc/self/task")
            .expect("read /proc/self/task")
            .filter_map(Result::ok)
            .filter(|t| {
                std::fs::read_to_string(t.path().join("comm"))
                    .is_ok_and(|comm| comm.trim_end() == name)
            })
            .count()
    }

    #[test]
    fn threadpool_work_items_waiting_on_each_other_all_run() {
        const ITEMS: u32 = 32;
        struct Rendezvous {
            started: Mutex<u32>,
            all_started: pengvin_probe::Condvar,
            met: AtomicU32,
        }
        unsafe extern "win64" fn cb(_inst: *mut c_void, ctx: *mut c_void, _w: *mut TP_WORK) {
            // SAFETY: `ctx` is the `Rendezvous` the test keeps alive.
            let r = unsafe { &*(ctx as *const Rendezvous) };
            let mut started = r.started.lock().unwrap();
            *started += 1;
            r.all_started.notify_all();
            let (started, waited) = r
                .all_started
                .wait_timeout_while(started, Duration::from_secs(10), |n| *n < ITEMS)
                .unwrap();
            drop(started);
            if !waited.timed_out() {
                r.met.fetch_add(1, Ordering::SeqCst);
            }
        }
        let r = Rendezvous {
            started: Mutex::new(0),
            all_started: pengvin_probe::Condvar::new(),
            met: AtomicU32::new(0),
        };
        let work = unsafe {
            CreateThreadpoolWork(
                Some(cb),
                &r as *const Rendezvous as *mut c_void,
                ptr::null(),
            )
        };
        assert!(!work.is_null());
        for _ in 0..ITEMS {
            unsafe { SubmitThreadpoolWork(work) };
        }
        unsafe {
            WaitForThreadpoolWorkCallbacks(work, FALSE);
            CloseThreadpoolWork(work);
        }
        assert_eq!(r.met.load(Ordering::SeqCst), ITEMS);
    }

    #[test]
    fn threadpool_timers_share_one_thread_and_periodic_timers_repeat() {
        unsafe extern "win64" fn never_cb(_i: *mut c_void, ctx: *mut c_void, _t: *mut TP_TIMER) {
            // SAFETY: `ctx` is the counter the test keeps alive.
            unsafe { &*(ctx as *const AtomicU32) }.fetch_add(1, Ordering::SeqCst);
        }
        let fired = AtomicU32::new(0);
        let ctx = &fired as *const AtomicU32 as *mut c_void;
        let far = FILETIME::from_ticks((-600_000_000i64) as u64); // 60 s relative
        let timers: Vec<_> = (0..64)
            .map(|_| {
                let t = unsafe { CreateThreadpoolTimer(Some(never_cb), ctx, ptr::null()) };
                assert!(!t.is_null());
                unsafe { SetThreadpoolTimer(t, &far, 0, 0) };
                t
            })
            .collect();
        let one_timer_thread = || threads_named("win32-tp-timer") == 1;
        assert!(wait_until(Duration::from_secs(5), one_timer_thread));

        let soon = FILETIME::from_ticks((-100_000i64) as u64); // 10 ms
        unsafe { SetThreadpoolTimer(timers[0], &soon, 0, 0) };
        unsafe { SetThreadpoolTimer(timers[0], &far, 0, 0) };
        unsafe { SetThreadpoolTimer(timers[1], &soon, 0, 0) };
        unsafe { SetThreadpoolTimer(timers[1], ptr::null(), 0, 0) };
        let ticks = AtomicU32::new(0);
        let periodic = unsafe {
            CreateThreadpoolTimer(
                Some(never_cb),
                &ticks as *const AtomicU32 as *mut c_void,
                ptr::null(),
            )
        };
        unsafe { SetThreadpoolTimer(periodic, &soon, 5, 0) };
        let three_ticks = || ticks.load(Ordering::SeqCst) >= 3;
        assert!(wait_until(Duration::from_secs(5), three_ticks));
        unsafe { WaitForThreadpoolTimerCallbacks(periodic, TRUE) };
        let after_cancel = ticks.load(Ordering::SeqCst);
        // A later timer fires only after the service is past every earlier deadline, cancelled ones too.
        let passed = AtomicU32::new(0);
        let later = FILETIME::from_ticks((-200_000i64) as u64); // 20 ms
        unsafe {
            let sentinel = CreateThreadpoolTimer(
                Some(never_cb),
                &passed as *const AtomicU32 as *mut c_void,
                ptr::null(),
            );
            SetThreadpoolTimer(sentinel, &later, 0, 0);
            WaitForThreadpoolTimerCallbacks(sentinel, FALSE);
            CloseThreadpoolTimer(sentinel);
            WaitForThreadpoolTimerCallbacks(periodic, FALSE);
        }
        assert_eq!(passed.load(Ordering::SeqCst), 1);
        assert_eq!(ticks.load(Ordering::SeqCst), after_cancel);
        unsafe { CloseThreadpoolTimer(periodic) };

        for t in timers {
            unsafe {
                SetThreadpoolTimer(t, ptr::null(), 0, 0);
                WaitForThreadpoolTimerCallbacks(t, TRUE);
                CloseThreadpoolTimer(t);
            }
        }
        assert_eq!(fired.load(Ordering::SeqCst), 0);
    }

    struct WaitLog {
        fired: AtomicU32,
        result: AtomicU32,
    }

    unsafe extern "win64" fn logging_wait_cb(
        _inst: *mut c_void,
        ctx: *mut c_void,
        _w: *mut TP_WAIT,
        res: u32,
    ) {
        // SAFETY: `ctx` is the `WaitLog` the test keeps alive.
        let log = unsafe { &*(ctx as *const WaitLog) };
        log.result.store(res, Ordering::SeqCst);
        log.fired.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn threadpool_wait_rearm_cancel_and_timeout_never_fire_stale_arms() {
        let log = WaitLog {
            fired: AtomicU32::new(0),
            result: AtomicU32::new(u32::MAX),
        };
        let ctx = &log as *const WaitLog as *mut c_void;
        let tpw = unsafe { CreateThreadpoolWait(Some(logging_wait_cb), ctx, ptr::null()) };
        assert!(!tpw.is_null());
        let auto_event = || unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) };
        // Once the wait thread drops a stale arm's reference, that arm's handle is off its list.
        let live_arms = |n: usize| {
            let dropped = || tp_wait_strong_count(tpw) == 1 + n;
            assert!(wait_until(Duration::from_secs(5), dropped), "{n} arms left");
        };
        let fires_reach = |n: u32| {
            let fired = || log.fired.load(Ordering::SeqCst) == n;
            wait_until(Duration::from_secs(5), fired)
        };

        let a = auto_event();
        unsafe { SetThreadpoolWait(tpw, a, ptr::null()) };
        unsafe { SetThreadpoolWait(tpw, a, ptr::null()) };
        live_arms(1);
        assert_eq!(SetEvent(a), TRUE);
        assert!(fires_reach(1));
        unsafe { WaitForThreadpoolWaitCallbacks(tpw, FALSE) };
        live_arms(0);
        assert_eq!(log.fired.load(Ordering::SeqCst), 1);
        assert_eq!(log.result.load(Ordering::SeqCst), WAIT_OBJECT_0);

        let b = auto_event();
        unsafe { SetThreadpoolWait(tpw, b, ptr::null()) };
        unsafe { SetThreadpoolWait(tpw, ptr::null_mut(), ptr::null()) };
        live_arms(0);
        assert_eq!(SetEvent(b), TRUE);
        assert_eq!(log.fired.load(Ordering::SeqCst), 1);
        assert_eq!(WaitForSingleObject(b, 0), WAIT_OBJECT_0);

        let c = auto_event();
        let d = auto_event();
        unsafe { SetThreadpoolWait(tpw, c, ptr::null()) };
        unsafe { SetThreadpoolWait(tpw, d, ptr::null()) };
        live_arms(1);
        assert_eq!(SetEvent(c), TRUE);
        assert_eq!(log.fired.load(Ordering::SeqCst), 1);
        assert_eq!(WaitForSingleObject(c, 0), WAIT_OBJECT_0);
        assert_eq!(SetEvent(d), TRUE);
        assert!(fires_reach(2));
        assert_eq!(log.result.load(Ordering::SeqCst), WAIT_OBJECT_0);

        let e = auto_event();
        let timeout = FILETIME::from_ticks((-300_000i64) as u64); // 30 ms relative
        unsafe { SetThreadpoolWait(tpw, e, &timeout) };
        assert!(fires_reach(3));
        assert_eq!(log.result.load(Ordering::SeqCst), WAIT_TIMEOUT);
        unsafe { WaitForThreadpoolWaitCallbacks(tpw, FALSE) };
        live_arms(0);
        assert_eq!(log.fired.load(Ordering::SeqCst), 3);

        unsafe {
            WaitForThreadpoolWaitCallbacks(tpw, TRUE);
            CloseThreadpoolWait(tpw);
        }
        for h in [a, b, c, d, e] {
            assert_eq!(CloseHandle(h), TRUE);
        }
    }

    fn tp_wait_strong_count(pwa: *mut TP_WAIT) -> usize {
        // SAFETY: `pwa` is a live `Arc<TP_WAIT>`; the probe ref is dropped here.
        let probe = unsafe {
            Arc::increment_strong_count(pwa);
            Arc::from_raw(pwa)
        };
        Arc::strong_count(&probe) - 1
    }

    #[test]
    fn threadpool_wait_disarm_releases_references() {
        unsafe extern "win64" fn cb(_i: *mut c_void, _c: *mut c_void, _w: *mut TP_WAIT, _r: u32) {}
        let tpw = unsafe { CreateThreadpoolWait(Some(cb), ptr::null_mut(), ptr::null()) };
        assert_eq!(tp_wait_strong_count(tpw), 1);
        for _ in 0..3 {
            unsafe { SetThreadpoolWait(tpw, ptr::null_mut(), ptr::null()) };
        }
        assert_eq!(tp_wait_strong_count(tpw), 1);

        let ev = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        unsafe { SetThreadpoolWait(tpw, ev, ptr::null()) };
        assert_eq!(tp_wait_strong_count(tpw), 2);
        unsafe { SetThreadpoolWait(tpw, ptr::null_mut(), ptr::null()) };
        let released = || tp_wait_strong_count(tpw) == 1;
        assert!(wait_until(Duration::from_secs(5), released));

        unsafe { CloseThreadpoolWait(tpw) };
        assert_eq!(CloseHandle(ev), TRUE);
    }

    #[test]
    fn callback_instance_reports_may_run_long_and_disassociates() {
        struct Seen {
            instance: AtomicUsize,
            may_run_long: AtomicI32,
        }
        unsafe extern "win64" fn cb(inst: *mut c_void, ctx: *mut c_void, _w: *mut TP_WORK) {
            // SAFETY: `ctx` is the `Seen` the test keeps alive.
            let seen = unsafe { &*(ctx as *const Seen) };
            seen.instance.store(inst as usize, Ordering::SeqCst);
            let may_run_long = CallbackMayRunLong(inst);
            seen.may_run_long.store(may_run_long, Ordering::SeqCst);
        }
        let seen = Seen {
            instance: AtomicUsize::new(0),
            may_run_long: AtomicI32::new(-1),
        };
        let work = unsafe {
            CreateThreadpoolWork(Some(cb), &seen as *const Seen as *mut c_void, ptr::null())
        };
        unsafe {
            SubmitThreadpoolWork(work);
            WaitForThreadpoolWorkCallbacks(work, FALSE);
            CloseThreadpoolWork(work);
        }
        assert_ne!(seen.instance.load(Ordering::SeqCst), 0);
        assert_eq!(seen.may_run_long.load(Ordering::SeqCst), TRUE);
        assert_eq!(CallbackMayRunLong(ptr::null_mut()), FALSE);

        let capped = WorkerPool::new(0, 1, Duration::from_millis(50));
        let (tx, rx) = std::sync::mpsc::channel();
        capped.submit(Box::new(move |inst| {
            let _ = tx.send(CallbackMayRunLong(inst.as_raw()));
        }));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(FALSE));

        struct Gate {
            started: std::sync::mpsc::Sender<()>,
            release: Mutex<std::sync::mpsc::Receiver<()>>,
        }
        unsafe extern "win64" fn detached(inst: *mut c_void, ctx: *mut c_void, _w: *mut TP_WORK) {
            // SAFETY: `ctx` is the `Gate` the test keeps alive until we return.
            let gate = unsafe { &*(ctx as *const Gate) };
            DisassociateCurrentThreadFromCallback(inst);
            let _ = gate.started.send(());
            let _ = gate
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate = Arc::new(Gate {
            started: started_tx,
            release: Mutex::new(release_rx),
        });
        // The callback's reference is leaked on purpose: nothing waits for the
        // callback to return once it is disassociated.
        let gate_ctx = Arc::into_raw(Arc::clone(&gate)) as *mut c_void;
        let work = unsafe { CreateThreadpoolWork(Some(detached), gate_ctx, ptr::null()) };
        unsafe { SubmitThreadpoolWork(work) };
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the callback starts");
        let work_raw = work as usize;
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            unsafe { WaitForThreadpoolWorkCallbacks(work_raw as *mut TP_WORK, FALSE) };
            let _ = tx.send(());
        });
        let returned = rx.recv_timeout(Duration::from_secs(5)).is_ok();
        release_tx.send(()).unwrap();
        waiter.join().expect("waiter thread");
        unsafe { CloseThreadpoolWork(work) };
        assert!(
            returned,
            "WaitForThreadpoolWorkCallbacks waited for a disassociated callback"
        );
    }

    #[test]
    fn idle_pool_workers_retire_with_n02_exit_hooks() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        static EVENTS: Mutex<Vec<(u32, bool)>> = Mutex::new(Vec::new());
        fn on_start(tid: u32, _low: usize, _high: usize) {
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((tid, true));
        }
        fn on_exit(tid: u32, _code: u32) {
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((tid, false));
        }
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        register_thread_hooks(Some(ThreadHooks {
            on_thread_start: on_start,
            on_thread_exit: on_exit,
        }));

        const JOBS: usize = 3;
        let pool = WorkerPool::new(0, 8, Duration::from_millis(50));
        let rendezvous = Arc::new(std::sync::Barrier::new(JOBS));
        let (worker_tx, worker_rx) = std::sync::mpsc::channel();
        for _ in 0..JOBS {
            let rendezvous = Arc::clone(&rendezvous);
            let worker = worker_tx.clone();
            pool.submit(Box::new(move |_inst| {
                let _ = current_thread_object();
                let mut handle: HANDLE = ptr::null_mut();
                // SAFETY: `handle` is a local the duplicate is written to.
                let ok = unsafe {
                    crate::sync::DuplicateHandle(
                        GetCurrentProcess(),
                        GetCurrentThread(),
                        GetCurrentProcess(),
                        &mut handle,
                        0,
                        FALSE,
                        0,
                    )
                };
                assert_eq!(ok, TRUE);
                worker
                    .send((GetCurrentThreadId(), handle as usize))
                    .unwrap();
                rendezvous.wait();
            }));
        }
        let workers: Vec<(u32, usize)> = (0..JOBS)
            .map(|_| {
                worker_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("a worker per job")
            })
            .collect();
        // A retiring worker signals its thread object after its hooks and its registry removal.
        let retired = workers
            .iter()
            .all(|&(_, h)| WaitForSingleObject(h as HANDLE, 5_000) == WAIT_OBJECT_0);
        register_thread_hooks(None);
        assert!(retired, "idle workers did not retire");
        assert_eq!(pool.lock_state().workers, 0);
        for &(tid, h) in &workers {
            assert!(
                !THREADS_BY_TID
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(&tid)
            );
            assert_eq!(CloseHandle(h as HANDLE), TRUE);
        }

        let events = EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (tid, _) in workers {
            let starts = events.iter().filter(|&&(t, s)| t == tid && s).count();
            let exits = events.iter().filter(|&&(t, s)| t == tid && !s).count();
            assert_eq!((starts, exits), (1, 1), "hooks for worker {tid}");
        }
    }

    #[test]
    fn fiber_switch_round_trip() {
        static VALUE: AtomicU32 = AtomicU32::new(0);
        static SELF_FIBER: AtomicUsize = AtomicUsize::new(0);
        static SEEN_SELF: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "win64" fn entry(param: *mut c_void) {
            let host = param as usize;
            VALUE.store(42, Ordering::Relaxed);
            SEEN_SELF.store(unsafe { GetCurrentFiber() } as usize, Ordering::Relaxed);
            unsafe { SwitchToFiber(host as HANDLE) };
            VALUE.store(43, Ordering::Relaxed);
            unsafe { SwitchToFiber(host as HANDLE) };
        }

        let host = unsafe { ConvertThreadToFiber(std::ptr::null_mut()) };
        assert!(!host.is_null());
        assert_eq!(unsafe { IsThreadAFiber() }, TRUE);
        let fiber = unsafe { CreateFiber(0, entry as *const () as usize, host.cast::<c_void>()) };
        assert!(!fiber.is_null());
        SELF_FIBER.store(fiber as usize, Ordering::Relaxed);
        unsafe { SwitchToFiber(fiber) };
        assert_eq!(VALUE.load(Ordering::Relaxed), 42);
        assert_eq!(SEEN_SELF.load(Ordering::Relaxed), SELF_FIBER.load(Ordering::Relaxed));
        unsafe { SwitchToFiber(fiber) };
        assert_eq!(VALUE.load(Ordering::Relaxed), 43);
        unsafe { DeleteFiber(fiber) };
    }

    #[test]
    fn fiber_data_published_in_teb() {
        // The SDK-inline GetCurrentFiber reads TEB+0x20 (FiberData) directly
        // — no import resolves it — so conversion and every switch must
        // publish the running fiber there, not only host-side. The stack
        // fields (+0x08/+0x10) follow the running fiber's stack likewise.
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        static SEEN_LO: AtomicUsize = AtomicUsize::new(0);
        static SEEN_HI: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "win64" fn entry(param: *mut c_void) {
            let host = param as usize;
            let teb = teb_base();
            // SAFETY: the test TEB page stays mapped for the whole test.
            unsafe {
                SEEN.store((teb as *const usize).add(4).read(), Ordering::Relaxed);
                SEEN_HI.store((teb as *const usize).add(1).read(), Ordering::Relaxed);
                SEEN_LO.store((teb as *const usize).add(2).read(), Ordering::Relaxed);
            }
            unsafe { SwitchToFiber(host as HANDLE) };
        }

        // Restores this thread's GS on drop (including panic paths), so a
        // failed assert cannot leave the harness thread with a dangling GS.
        struct GsRestore(usize);
        impl Drop for GsRestore {
            fn drop(&mut self) {
                // SAFETY: restoring the saved GS base of this test thread.
                unsafe {
                    libc::syscall(
                        libc::SYS_arch_prctl,
                        0x1001 as libc::c_long,
                        self.0 as libc::c_ulong,
                    );
                }
            }
        }

        let page = vec![0u8; 0x4_0000].into_boxed_slice();
        let base = page.as_ptr() as usize;
        let mut saved_gs = 0usize;
        // SAFETY: get/set GS on this per-test thread; the guard restores it.
        // The stand-in TEB's stack fields point inside the page mapping.
        unsafe {
            (base as *mut usize).add(1).write(base + 0x3_0000);
            (base as *mut usize).add(2).write(base + 0x1000);
            let rc = libc::syscall(
                libc::SYS_arch_prctl,
                0x1004 as libc::c_long,
                &mut saved_gs as *mut usize as libc::c_ulong,
            );
            assert_eq!(rc, 0, "ARCH_GET_GS");
            let rc =
                libc::syscall(libc::SYS_arch_prctl, 0x1001 as libc::c_long, base as libc::c_ulong);
            assert_eq!(rc, 0, "ARCH_SET_GS");
        }
        let _restore = GsRestore(saved_gs);
        let read_field = |slot: usize| -> usize {
            // SAFETY: the stand-in TEB page stays mapped.
            unsafe { (base as *const usize).add(slot).read() }
        };
        let host = unsafe { ConvertThreadToFiber(std::ptr::null_mut()) };
        assert!(!host.is_null());
        assert_eq!(read_field(4), host as usize, "conversion publishes FiberData");
        assert_eq!(read_field(1), base + 0x3_0000, "conversion keeps StackBase");
        assert_eq!(read_field(2), base + 0x1000, "conversion keeps StackLimit");
        let fiber =
            unsafe { CreateFiber(0, entry as *const () as usize, host.cast::<c_void>()) };
        assert!(!fiber.is_null());
        unsafe { SwitchToFiber(fiber) };
        assert_eq!(SEEN.load(Ordering::Relaxed), fiber as usize, "switch publishes FiberData");
        assert_eq!(read_field(4), host as usize, "switch back restores FiberData");
        let (lo, hi) = (SEEN_LO.load(Ordering::Relaxed), SEEN_HI.load(Ordering::Relaxed));
        assert!(lo < hi, "fiber stack fields ordered: {lo:#x}..{hi:#x}");
        assert_ne!(lo, base + 0x1000, "switch publishes the fiber stack, not the host stack");
        assert_eq!(read_field(1), base + 0x3_0000, "switch back restores StackBase");
        assert_eq!(read_field(2), base + 0x1000, "switch back restores StackLimit");
        unsafe { DeleteFiber(fiber) };
    }

    #[test]
    fn get_module_file_name_ex_returns_the_registered_path_truncated() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = 0x7ff0_1234_0000usize;
        crate::loader::register_module_path(
            base,
            std::path::PathBuf::from("/mods/plugins/helper.dll"),
        );
        let process = GetCurrentProcess();
        let mut buffer = [0xffffu16; 8];
        let written = unsafe {
            K32GetModuleFileNameExW(
                process,
                base as *mut c_void,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
            )
        };
        let expected: Vec<u16> =
            crate::fs::host_to_win_path(std::path::Path::new("/mods/plugins/helper.dll"))
                .encode_utf16()
                .collect();
        assert_eq!(written as usize, buffer.len() - 1);
        assert_eq!(&buffer[..buffer.len() - 1], &expected[..buffer.len() - 1]);
        assert_eq!(buffer[buffer.len() - 1], 0);
        // An unregistered, unmapped base is an invalid handle, not a path.
        let mut narrow = [0u8; 16];
        let missing = unsafe {
            K32GetModuleFileNameExA(
                process,
                (base + 0x1000) as *mut c_void,
                narrow.as_mut_ptr(),
                narrow.len() as u32,
            )
        };
        crate::loader::forget_module_path(base);
        assert_eq!(missing, 0);
    }

    #[test]
    fn module_snapshot_path_uses_the_full_module_path() {
        let base = 0x7ff0_1234_0000usize;
        crate::loader::register_module_path(
            base,
            std::path::PathBuf::from("/mods/plugins/ViceHook.dll"),
        );
        let snap = module_snap(crate::loader::ModuleImage {
            base,
            size: 0x100,
            entry: 0x10,
            name: "ViceHook.dll".into(),
        });
        crate::loader::forget_module_path(base);
        assert_eq!(snap.name, "ViceHook.dll");
        assert_eq!(
            snap.path,
            crate::fs::host_to_win_path(std::path::Path::new("/mods/plugins/ViceHook.dll"))
        );
    }

    #[test]
    fn module_images_prefer_the_loader_registry_and_parse_mapped_pe_fallback() {
        let registered = vec![
            crate::loader::ModuleImage {
                base: 0x2000,
                size: 0x200,
                entry: 0x20,
                name: "two.dll".into(),
            },
            crate::loader::ModuleImage {
                base: 0x1000,
                size: 0x100,
                entry: 0x10,
                name: "one.dll".into(),
            },
        ];
        let images = module_images_with(Some(registered), &[]);
        assert_eq!(
            images
                .iter()
                .map(|image| (image.base, image.name.as_str()))
                .collect::<Vec<_>>(),
            vec![(0x1000, "one.dll"), (0x2000, "two.dll")],
            "the loader registry is used without a maps scan"
        );

        let mut storage = vec![0u8; IMAGE_ALIGNMENT + 0x2000];
        let base = (storage.as_ptr() as usize).next_multiple_of(IMAGE_ALIGNMENT);
        let offset = base - storage.as_ptr() as usize;
        let pe = &mut storage[offset..offset + 0x2000];
        pe[0..2].copy_from_slice(&0x5A4D_u16.to_le_bytes());
        pe[0x3C..0x40].copy_from_slice(&0x80_i32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664_u16.to_le_bytes());
        let opt = 0x80 + 24;
        pe[opt + 16..opt + 20].copy_from_slice(&0x4321_u32.to_le_bytes());
        pe[opt + 56..opt + 60].copy_from_slice(&0x3000_u32.to_le_bytes());
        let regions = vec![(base, base + 0x2000, "/tmp/fake.exe".to_owned())];
        let fallback = module_images_with(None, &regions);
        assert_eq!(
            fallback,
            vec![crate::loader::ModuleImage {
                base,
                size: 0x3000,
                entry: 0x4321,
                name: "fake.exe".into(),
            }],
            "without a loader registry the maps fallback still finds a mapped PE"
        );
    }

    #[test]
    fn first_snapshot_entries_rewind_after_next() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let threads_handle = 0x7ff0_0000_1000usize as HANDLE;
        let modules_handle = 0x7ff0_0000_2000usize as HANDLE;
        {
            let mut snapshots = SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
            snapshots.insert(
                threads_handle as usize,
                SnapshotData::Threads(vec![11, 22], 0),
            );
            snapshots.insert(
                modules_handle as usize,
                SnapshotData::Modules(
                    vec![
                        ModuleSnap {
                            base: 0x1000,
                            size: 0x100,
                            name: "one.dll".into(),
                            path: r"C:\one.dll".into(),
                        },
                        ModuleSnap {
                            base: 0x2000,
                            size: 0x200,
                            name: "two.dll".into(),
                            path: r"C:\two.dll".into(),
                        },
                    ],
                    0,
                ),
            );
        }
        let mut thread_entry = [0u8; 28];
        thread_entry[0..4].copy_from_slice(&28u32.to_ne_bytes());
        let tid = |entry: &[u8]| u32::from_ne_bytes(entry[8..12].try_into().unwrap());
        let mut wide_entry = [0u8; 1080];
        wide_entry[0..4].copy_from_slice(&1080u32.to_ne_bytes());
        let wide_name = |entry: &[u8]| {
            let units: Vec<u16> = entry[48..560]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_ne_bytes(*pair))
                .take_while(|&unit| unit != 0)
                .collect();
            String::from_utf16_lossy(&units)
        };
        let mut ansi_entry = [0u8; 564];
        ansi_entry[0..4].copy_from_slice(&564u32.to_ne_bytes());
        let ansi_name = |entry: &[u8]| {
            let bytes: Vec<u8> = entry[48..304]
                .iter()
                .copied()
                .take_while(|&byte| byte != 0)
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        unsafe {
            assert_eq!(Thread32First(threads_handle, thread_entry.as_mut_ptr()), 1);
            assert_eq!(tid(&thread_entry), 11);
            assert_eq!(Thread32Next(threads_handle, thread_entry.as_mut_ptr()), 1);
            assert_eq!(tid(&thread_entry), 22);
            assert_eq!(Thread32Next(threads_handle, thread_entry.as_mut_ptr()), 0);
            assert_eq!(Thread32First(threads_handle, thread_entry.as_mut_ptr()), 1);
            assert_eq!(tid(&thread_entry), 11, "First rewinds the thread snapshot");

            assert_eq!(Module32FirstW(modules_handle, wide_entry.as_mut_ptr()), 1);
            assert_eq!(wide_name(&wide_entry), "one.dll");
            assert_eq!(Module32NextW(modules_handle, wide_entry.as_mut_ptr()), 1);
            assert_eq!(wide_name(&wide_entry), "two.dll");
            assert_eq!(Module32NextW(modules_handle, wide_entry.as_mut_ptr()), 0);
            assert_eq!(Module32FirstW(modules_handle, wide_entry.as_mut_ptr()), 1);
            assert_eq!(
                wide_name(&wide_entry),
                "one.dll",
                "FirstW rewinds the snapshot"
            );

            assert_eq!(Module32FirstA(modules_handle, ansi_entry.as_mut_ptr()), 1);
            assert_eq!(ansi_name(&ansi_entry), "one.dll");
            assert_eq!(Module32NextA(modules_handle, ansi_entry.as_mut_ptr()), 1);
            assert_eq!(ansi_name(&ansi_entry), "two.dll");
            assert_eq!(Module32NextA(modules_handle, ansi_entry.as_mut_ptr()), 0);
            assert_eq!(Module32FirstA(modules_handle, ansi_entry.as_mut_ptr()), 1);
            assert_eq!(
                ansi_name(&ansi_entry),
                "one.dll",
                "FirstA rewinds the snapshot"
            );
        }
        let mut snapshots = SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
        snapshots.remove(&(threads_handle as usize));
        snapshots.remove(&(modules_handle as usize));
    }

    #[test]
    fn create_fiber_places_a_prot_none_guard_page_below_usable_stack() {
        unsafe extern "win64" fn noop_entry(_param: *mut c_void) {}
        let handle = unsafe { CreateFiber(64 * 1024, noop_entry as *const () as usize, std::ptr::null_mut()) };
        assert!(!handle.is_null());
        let (stack_lo, stack_hi, guard_base) = {
            let fibers = FIBERS.lock().unwrap_or_else(|e| e.into_inner());
            let fiber = fibers.get(&(handle as usize)).expect("registered fiber");
            let stack = fiber.stack.as_ref().expect("guarded stack");
            (fiber.stack_lo, fiber.stack_hi, stack.base as usize)
        };
        assert!(stack_lo > guard_base, "guard page must precede stack_lo");
        assert!(stack_hi >= stack_lo + 64 * 1024);
        let mut byte = [0u8; 1];
        let mut read = 0usize;
        // Guard page is PROT_NONE so ReadProcessMemory must fail cleanly.
        let guard_ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                guard_base as *const c_void,
                byte.as_mut_ptr().cast(),
                1,
                &mut read,
            )
        };
        assert_eq!(guard_ok, 0, "guard page must not be readable");
        // Usable stack right above guard page is readable.
        let stack_ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                stack_lo as *const c_void,
                byte.as_mut_ptr().cast(),
                1,
                &mut read,
            )
        };
        assert_ne!(stack_ok, 0, "usable fiber stack must be readable");
        assert_eq!(read, 1);
        let mut byte = 0u8;
        let one = 1u8;
        let mut written = 0usize;
        // Usable stack is writable; the PROT_NONE guard refuses cleanly.
        let write_ok = unsafe {
            WriteProcessMemory(
                GetCurrentProcess(),
                (&mut byte as *mut u8).cast(),
                (&one as *const u8).cast(),
                1,
                &mut written,
            )
        };
        assert_eq!(write_ok, 1);
        assert_eq!((byte, written), (1, 1));
        written = 0;
        let guard_write = unsafe {
            WriteProcessMemory(
                GetCurrentProcess(),
                guard_base as *mut c_void,
                (&one as *const u8).cast(),
                1,
                &mut written,
            )
        };
        assert_eq!(guard_write, 0, "guard page must not be writable");
        assert_eq!((last_error(), written), (998, 0));
        unsafe { DeleteFiber(handle) };
    }

    #[test]
    fn create_process_is_refused_and_current_process_reports_still_active() {
        let mut code = 0u32;
        assert_eq!(
            unsafe { GetExitCodeProcess(GetCurrentProcess(), &mut code) },
            1
        );
        assert_eq!(code, STILL_ACTIVE);
        assert_eq!(
            unsafe { GetExitCodeProcess(GetCurrentProcess(), std::ptr::null_mut()) },
            0
        );
        assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
        let refused = unsafe {
            CreateProcessW(
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(refused, 0);
        assert_eq!(last_error(), 120);
    }

    #[test]
    fn an_affinity_mask_naming_only_absent_processors_keeps_the_thread_alive() {
        let _hooks = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if pengvin_linux::cpu::allowed().contains(63) {
            return;
        }
        let before = get_affinity_mask_tid(0).expect("the calling thread has an affinity");
        assert!(set_affinity_mask_tid(0, 1usize << 63), "the mask falls back to allowed processors");
        let after = get_affinity_mask_tid(0).expect("the calling thread still has an affinity");
        assert_ne!(after, 0);
        assert_eq!(after & (1usize << 63), 0, "an absent processor was selected");
        assert!(set_affinity_mask_tid(0, before), "the previous mask is restored");
    }
}
