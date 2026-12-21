//! Guarded title memory access, pattern scanning, Win64 fault-recovered calls, and thread context helpers.
//!
//! Not `process_vm_readv`: it refuses `VM_PFNMAP | VM_IO` mappings, which the card driver's mappings of title memory are.

use std::cell::Cell;
use std::mem::offset_of;
use std::sync::Once;

use libc::{SIGBUS, SIGFPE, SIGILL, SIGSEGV, c_int, ucontext_t};

const MIN_VALID_ADDR: usize = 0x1_0000;

/// Suspends active guarded-call recovery while an intentional guarded memory probe runs so
/// expected read/write faults return `false` via `pengvin_linux::fault` instead of aborting
/// an enclosing [`call_win64_guarded`].
struct SuspendCallRecovery(*mut CallRecovery);

impl SuspendCallRecovery {
    #[inline]
    fn enter() -> Self {
        let prev = CURRENT_RECOVERY.with(|slot| slot.replace(std::ptr::null_mut()));
        Self(prev)
    }
}

impl Drop for SuspendCallRecovery {
    #[inline]
    fn drop(&mut self) {
        if !self.0.is_null() {
            CURRENT_RECOVERY.with(|slot| slot.set(self.0));
        }
    }
}

pub fn read(at: u64, out: &mut [u8]) -> bool {
    let _suspend = SuspendCallRecovery::enter();
    let read = at >= MIN_VALID_ADDR as u64 && pengvin_linux::fault::read(at as usize, out);
    #[cfg(feature = "diagnostics")]
    if read {
        refused::note(at);
    }
    read
}

/// Safely writes `data` into `address` using guarded memory access, returning `false` on
/// unmapped or read-only pages without terminating the process.
pub fn write(address: usize, data: &[u8]) -> bool {
    if address < MIN_VALID_ADDR || address.checked_add(data.len()).is_none() {
        return false;
    }
    if data.is_empty() {
        return true;
    }
    let _suspend = SuspendCallRecovery::enter();
    // SAFETY: guarded byte copy via `pengvin_linux::title::write_unchecked`; unmapped or
    // read-only pages fault cleanly inside the guarded region and return `Err`.
    unsafe { pengvin_linux::title::write_unchecked(address, data).is_ok() }
}

/// Probes whether `[address, address + len)` is readable across all spanned pages without
/// copying the entire range.
pub fn is_readable(address: usize, len: usize) -> bool {
    if address < MIN_VALID_ADDR {
        return false;
    }
    let Some(end) = address.checked_add(len) else {
        return false;
    };
    if len == 0 {
        return true;
    }
    let page = pengvin_linux::mem::page_size();
    let mut probe = [0u8; 1];
    let mut cur = address;
    loop {
        if !read(cur as u64, &mut probe) {
            return false;
        }
        let next_page = (cur & !(page - 1)).checked_add(page);
        match next_page {
            Some(next) if next < end => cur = next,
            _ => break,
        }
    }
    true
}

/// Reads the emulated Win32 thread ID from the current thread's TEB (`gs:[0x48]`),
/// returning `0` when no title TEB is active on this thread.
pub fn win32_tid() -> u32 {
    if crate::teb_peb::teb_stack().is_none() {
        return 0;
    }
    let tid: usize;
    // SAFETY: `teb_stack()` confirmed a live title TEB is installed at GS base; offset 0x48 is
    // `Teb::thread_id` (checked statically in `teb_peb.rs`).
    unsafe {
        std::arch::asm!(
            "mov {}, gs:[0x48]",
            out(reg) tid,
            options(nostack, readonly, preserves_flags),
        );
    }
    tid as u32
}

/// Returns the current thread's title static TLS block address, or `0` if unavailable.
pub fn title_tls_block() -> usize {
    if crate::teb_peb::teb_stack().is_none() {
        return 0;
    }
    crate::title_tls::title_block().unwrap_or(0)
}

fn parse_ida_pattern(pattern: &str) -> Option<Vec<Option<u8>>> {
    let mut out = Vec::new();
    for token in pattern.split_whitespace() {
        if token == "?" || token == "??" {
            out.push(None);
        } else if token.len() == 2 {
            let byte = u8::from_str_radix(token, 16).ok()?;
            out.push(Some(byte));
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Scans `[start, start + len)` for an IDA-style hex pattern (e.g. `"48 8B 05 ? ? ? ? 48 85 C0"`
/// or `"48 8B ?? 10"`) using chunked guarded reads across page boundaries.
pub fn find_pattern(start: usize, len: usize, pattern: &str) -> Option<usize> {
    let mut first = None;
    for_each_pattern_match(start, len, pattern, |at| {
        first = Some(at);
        false
    });
    first
}

/// Like [`find_pattern`], but hands every match, in address order, to `on_match` until it
/// returns `false`. Returns `false` for an invalid range or pattern.
pub fn for_each_pattern_match(
    start: usize,
    len: usize,
    pattern: &str,
    mut on_match: impl FnMut(usize) -> bool,
) -> bool {
    if start < MIN_VALID_ADDR {
        return false;
    }
    let Some(end) = start.checked_add(len) else {
        return false;
    };
    let Some(needle) = parse_ida_pattern(pattern) else {
        return false;
    };
    let pat_len = needle.len();
    if len < pat_len {
        return true;
    }

    let anchor = needle
        .iter()
        .enumerate()
        .find_map(|(i, b)| b.map(|v| (i, v)));
    let page = pengvin_linux::mem::page_size();
    let carry_cap = pat_len - 1;
    let mut buf = vec![0u8; carry_cap + page];
    let mut carry = 0usize;
    let mut cur = start;

    while cur < end {
        let page_end = (cur & !(page - 1))
            .checked_add(page)
            .map_or(end, |next| next.min(end));
        let chunk_len = page_end - cur;
        if !read(cur as u64, &mut buf[carry..carry + chunk_len]) {
            carry = 0;
            cur = page_end;
            continue;
        }
        let total = carry + chunk_len;
        if total >= pat_len {
            let limit = total - pat_len + 1;
            let hay = &buf[..total];
            let mut pos = 0usize;
            while pos < limit {
                if let Some((anchor_off, anchor_byte)) = anchor {
                    let Some(rel) = hay[pos + anchor_off..limit + anchor_off]
                        .iter()
                        .position(|&b| b == anchor_byte)
                    else {
                        break;
                    };
                    pos += rel;
                }
                let matched = needle
                    .iter()
                    .enumerate()
                    .all(|(i, want)| want.is_none_or(|b| hay[pos + i] == b));
                if matched && !on_match(cur - carry + pos) {
                    return true;
                }
                pos += 1;
            }
        }
        let next_carry = carry_cap.min(total);
        if next_carry > 0 {
            buf.copy_within(total - next_carry..total, 0);
        }
        carry = next_carry;
        cur = page_end;
    }
    true
}

// ---------------------------------------------------------------------------
// Fault-guarded Win64 call recovery
// ---------------------------------------------------------------------------

#[repr(C)]
struct CallRecovery {
    rsp: u64,      // 0x00
    rbp: u64,      // 0x08
    rbx: u64,      // 0x10
    r12: u64,      // 0x18
    r13: u64,      // 0x20
    r14: u64,      // 0x28
    r15: u64,      // 0x30
    mxcsr: u32,    // 0x38
    armed: u32,    // 0x3C
    fault_sig: u32, // 0x40
    _pad: u32,     // 0x44
}

const _: () = {
    assert!(offset_of!(CallRecovery, rsp) == 0x00);
    assert!(offset_of!(CallRecovery, rbp) == 0x08);
    assert!(offset_of!(CallRecovery, rbx) == 0x10);
    assert!(offset_of!(CallRecovery, r12) == 0x18);
    assert!(offset_of!(CallRecovery, r13) == 0x20);
    assert!(offset_of!(CallRecovery, r14) == 0x28);
    assert!(offset_of!(CallRecovery, r15) == 0x30);
    assert!(offset_of!(CallRecovery, mxcsr) == 0x38);
    assert!(offset_of!(CallRecovery, armed) == 0x3C);
    assert!(offset_of!(CallRecovery, fault_sig) == 0x40);
};

impl Default for CallRecovery {
    fn default() -> Self {
        Self {
            rsp: 0,
            rbp: 0,
            rbx: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            mxcsr: 0x1F80,
            armed: 0,
            fault_sig: 0,
            _pad: 0,
        }
    }
}

thread_local! {
    static CURRENT_RECOVERY: Cell<*mut CallRecovery> = const { Cell::new(std::ptr::null_mut()) };
}

static CALL_GUARD_INIT: Once = Once::new();

core::arch::global_asm!(
    ".text",
    ".globl pengvin_title_guarded_call",
    ".hidden pengvin_title_guarded_call",
    ".type pengvin_title_guarded_call, @function",
    // System V ABI:
    //   rdi = target (Win64 fn(u64 x 8) -> u64)
    //   rsi = args (*const [u64; 8])
    //   rdx = recovery (*mut CallRecovery)
    //   rcx = out_ret (*mut u64)
    // Returns 0 on success (*out_ret = win64 rax), or non-zero Unix signal on fault.
    "pengvin_title_guarded_call:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov r12, rcx",
    "mov r13, rdx",
    "mov [r13 + 0x00], rsp",
    "mov [r13 + 0x08], rbp",
    "mov [r13 + 0x10], rbx",
    "mov [r13 + 0x18], r12",
    "mov [r13 + 0x20], r13",
    "mov [r13 + 0x28], r14",
    "mov [r13 + 0x30], r15",
    "stmxcsr dword ptr [r13 + 0x38]",
    // Stack is 8 mod 16 after 6 pushes; sub 0x48 aligns to 16 bytes for Win64 call:
    //   [rsp + 0x00..0x20] = 32-byte Win64 shadow space
    //   [rsp + 0x20..0x40] = stack args 4..7
    "sub rsp, 0x48",
    "mov rax, [rsi + 0x20]",
    "mov [rsp + 0x20], rax",
    "mov rax, [rsi + 0x28]",
    "mov [rsp + 0x28], rax",
    "mov rax, [rsi + 0x30]",
    "mov [rsp + 0x30], rax",
    "mov rax, [rsi + 0x38]",
    "mov [rsp + 0x38], rax",
    "mov rcx, [rsi + 0x00]",
    "mov rdx, [rsi + 0x08]",
    "mov r8,  [rsi + 0x10]",
    "mov r9,  [rsi + 0x18]",
    "mov rax, rdi",
    "mov dword ptr [r13 + 0x3C], 1",
    "call rax",
    "mov dword ptr [r13 + 0x3C], 0",
    "add rsp, 0x48",
    "mov [r12], rax",
    "xor eax, eax",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".size pengvin_title_guarded_call, . - pengvin_title_guarded_call",

    ".globl pengvin_title_guarded_call_abort",
    ".hidden pengvin_title_guarded_call_abort",
    ".type pengvin_title_guarded_call_abort, @function",
    // Entered via ucontext/SEH redirect with rsp, rbp, rbx, r12..r15 restored to the saved
    // frame and eax = fault signal.
    "pengvin_title_guarded_call_abort:",
    "mov dword ptr [r13 + 0x3C], 0",
    "ldmxcsr dword ptr [r13 + 0x38]",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".size pengvin_title_guarded_call_abort, . - pengvin_title_guarded_call_abort",
);

unsafe extern "C" {
    fn pengvin_title_guarded_call(
        target: usize,
        args: *const u64,
        recovery: *mut CallRecovery,
        out_ret: *mut u64,
    ) -> u32;
    fn pengvin_title_guarded_call_abort();
}

fn hardware_seh_code_to_signal(code: u32) -> Option<u32> {
    use crate::seh;
    match code {
        seh::EXCEPTION_ACCESS_VIOLATION => Some(SIGSEGV as u32),
        seh::EXCEPTION_IN_PAGE_ERROR | seh::EXCEPTION_DATATYPE_MISALIGNMENT => Some(SIGBUS as u32),
        seh::EXCEPTION_ILLEGAL_INSTRUCTION | seh::EXCEPTION_PRIV_INSTRUCTION => Some(SIGILL as u32),
        seh::EXCEPTION_INT_DIVIDE_BY_ZERO
        | seh::EXCEPTION_INT_OVERFLOW
        | seh::EXCEPTION_FLT_DENORMAL_OPERAND
        | seh::EXCEPTION_FLT_DIVIDE_BY_ZERO
        | seh::EXCEPTION_FLT_INEXACT_RESULT
        | seh::EXCEPTION_FLT_INVALID_OPERATION
        | seh::EXCEPTION_FLT_OVERFLOW
        | seh::EXCEPTION_FLT_STACK_CHECK
        | seh::EXCEPTION_FLT_UNDERFLOW
        | seh::STATUS_FLOAT_MULTIPLE_FAULTS
        | seh::STATUS_FLOAT_MULTIPLE_TRAPS => Some(SIGFPE as u32),
        _ => None,
    }
}

/// Last-chance recovery for unhandled hardware faults in title code during [`call_win64_guarded`].
/// Invoked from `seh::dispatch` only after title vectored and frame SEH handlers have declined.
/// Software/C++ exceptions return `false` so title exception handling is untouched.
///
/// Note: recovery unwinds back to the [`call_win64_guarded`] boundary without running intermediate
/// title destructors; callers quarantine repeatedly faulting targets.
pub(crate) unsafe fn try_recover_guarded_seh(
    record: &crate::seh::ExceptionRecord,
    ctx: &mut crate::seh::Context,
) -> bool {
    use crate::seh;
    let Some(sig) = hardware_seh_code_to_signal(record.code) else {
        return false;
    };
    let Ok(rec_ptr) = CURRENT_RECOVERY.try_with(Cell::get) else {
        return false;
    };
    if rec_ptr.is_null() {
        return false;
    }
    // SAFETY: `rec_ptr` points to this thread's live stack `CallRecovery` frame.
    let rec = unsafe { &mut *rec_ptr };
    if rec.armed == 0 {
        return false;
    }
    rec.armed = 0;
    rec.fault_sig = sig;
    ctx.gpr[seh::RSP] = rec.rsp;
    ctx.gpr[seh::RBP] = rec.rbp;
    ctx.gpr[seh::RBX] = rec.rbx;
    ctx.gpr[seh::R12] = rec.r12;
    ctx.gpr[seh::R13] = rec.r13;
    ctx.gpr[seh::R14] = rec.r14;
    ctx.gpr[seh::R15] = rec.r15;
    ctx.gpr[seh::RAX] = u64::from(sig);
    ctx.eflags &= !0x0400; // clear DF
    ctx.rip = pengvin_title_guarded_call_abort as *const () as u64;
    true
}

/// Signal-level recovery for non-title-SEH hardware faults during [`call_win64_guarded`].
/// Invoked from `seh::fault::on_fault` (`Order::Title`), after `Order::Dirty`,
/// `Order::Instructions`, and `Order::Watches` have already run.
pub(crate) unsafe fn try_recover_guarded_signal(sig: c_int, uc: &mut ucontext_t) -> bool {
    if !matches!(sig, SIGSEGV | SIGBUS | SIGILL | SIGFPE) {
        return false;
    }
    let rec_ptr = CURRENT_RECOVERY
        .try_with(Cell::get)
        .unwrap_or(std::ptr::null_mut());
    if rec_ptr.is_null() {
        return false;
    }
    // SAFETY: `rec_ptr` is this thread's live stack `CallRecovery`.
    let rec = unsafe { &mut *rec_ptr };
    if rec.armed == 0 {
        return false;
    }
    rec.armed = 0;
    rec.fault_sig = sig as u32;
    let g = &mut uc.uc_mcontext.gregs;
    g[libc::REG_RSP as usize] = rec.rsp as i64;
    g[libc::REG_RBP as usize] = rec.rbp as i64;
    g[libc::REG_RBX as usize] = rec.rbx as i64;
    g[libc::REG_R12 as usize] = rec.r12 as i64;
    g[libc::REG_R13 as usize] = rec.r13 as i64;
    g[libc::REG_R14 as usize] = rec.r14 as i64;
    g[libc::REG_R15 as usize] = rec.r15 as i64;
    g[libc::REG_RAX as usize] = i64::from(sig);
    g[libc::REG_EFL as usize] &= !0x0400; // clear DF
    g[libc::REG_RIP as usize] = pengvin_title_guarded_call_abort as *const () as usize as i64;
    true
}

fn ensure_call_guard_installed() {
    CALL_GUARD_INIT.call_once(|| {
        let _ = crate::install_signal_handlers();
    });
}

/// Invokes a Win64 function pointer `extern "win64" fn(u64 x 8) -> u64` inside a fault recovery
/// scope. If `SIGSEGV`, `SIGBUS`, `SIGILL`, or `SIGFPE` is raised during execution, unwinds the
/// call safely and returns `Err(signal)` instead of terminating the process.
///
/// # Safety
/// `target` must point to a valid Win64 callable function expecting at most 8 integer/pointer
/// arguments (or be an address whose fault the caller expects to catch as `Err(sig)`).
pub unsafe fn call_win64_guarded(target: usize, args: &[u64; 8]) -> Result<u64, u32> {
    if target < MIN_VALID_ADDR {
        return Err(SIGSEGV as u32);
    }
    ensure_call_guard_installed();
    let _ = pengvin_linux::fault::alternate_stack();

    struct Restore(*mut CallRecovery);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT_RECOVERY.with(|slot| slot.set(self.0));
        }
    }

    let mut recovery = CallRecovery::default();
    let mut ret = 0u64;
    let prev = CURRENT_RECOVERY.with(|slot| slot.replace(&raw mut recovery));
    let _restore = Restore(prev);

    // SAFETY: `recovery` and `ret` are pinned stack locals valid until return; `CURRENT_RECOVERY`
    // is always restored by `_restore`.
    let sig = unsafe {
        pengvin_title_guarded_call(target, args.as_ptr(), &raw mut recovery, &raw mut ret)
    };
    if sig == 0 {
        Ok(ret)
    } else {
        Err(sig)
    }
}

#[cfg(feature = "diagnostics")]
mod refused {
    use std::sync::atomic::{AtomicBool, Ordering};

    static SEEN: AtomicBool = AtomicBool::new(false);

    pub(super) fn note(at: u64) {
        if !SEEN.load(Ordering::Relaxed) && !vm_readable(at) && !SEEN.swap(true, Ordering::Relaxed) {
            let started = std::time::Instant::now();
            let (line, flags) = mapping(at);
            tracing::info!(
                at = format_args!("{at:#x}"),
                maps = %line,
                vm_flags = %flags,
                took_ms = started.elapsed().as_secs_f64() * 1e3,
                "title memory: process_vm_readv refuses an address the guarded read reads (once)"
            );
        }
    }

    fn vm_readable(at: u64) -> bool {
        pengvin_linux::sys::read_own(at as usize, &mut [0]).is_ok_and(|read| read == 1)
    }

    fn mapping(at: u64) -> (String, String) {
        let holds = |line: &str| {
            let range = line.split_whitespace().next().unwrap_or("");
            let mut ends = range.split('-').map(|v| u64::from_str_radix(v, 16).ok());
            matches!((ends.next(), ends.next()), (Some(Some(lo)), Some(Some(hi))) if lo <= at && at < hi)
        };
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        let line = maps.lines().find(|l| holds(l)).unwrap_or("(none)").to_owned();
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap_or_default();
        let flags = smaps
            .lines()
            .skip_while(|l| !holds(l))
            .find_map(|l| l.strip_prefix("VmFlags:"))
            .map_or_else(|| "(none)".to_owned(), |f| f.trim().to_owned());
        (line, flags)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_linux::mem::{Access, Mapping};

    #[test]
    fn write_updates_writable_pages_and_rejects_readonly_or_unmapped_safely() {
        let page = pengvin_linux::mem::page_size();
        let mut mapping = Mapping::anonymous(2 * page, Access::ReadWrite).unwrap();
        mapping.as_mut_slice().unwrap().fill(0x22);
        mapping.protect(page..2 * page, Access::Read).unwrap();
        let base = mapping.addr();

        assert!(write(base + 16, b"pengvin"));
        let mut back = [0u8; 7];
        assert!(read((base + 16) as u64, &mut back));
        assert_eq!(&back, b"pengvin");

        assert!(!write(base + page + 8, b"ro!"));
        let mut unchanged = [0u8; 3];
        assert!(read((base + page + 8) as u64, &mut unchanged));
        assert_eq!(unchanged, [0x22; 3]);

        assert!(!write(0, b"null"));
        assert!(!write(page, b"low"));
        assert!(!write(usize::MAX - 2, b"overflow"));
    }

    #[test]
    fn is_readable_checks_page_boundaries_and_rejects_unreadable_spans() {
        let page = pengvin_linux::mem::page_size();
        let mut mapping = Mapping::anonymous(3 * page, Access::ReadWrite).unwrap();
        mapping.protect(page..2 * page, Access::None).unwrap();
        let base = mapping.addr();

        let cases = [
            ("null address", 0usize, 1usize, false),
            ("low unmapped page", page, 16, false),
            ("first readable page", base, page, true),
            ("straddling readable into PROT_NONE", base + page - 4, 8, false),
            ("inside PROT_NONE page", base + page + 16, 4, false),
            ("spanning readable-none-readable", base, 3 * page, false),
            ("third readable page", base + 2 * page, page, true),
            ("empty slice at readable addr", base, 0, true),
            ("address overflow", usize::MAX - 4, 16, false),
        ];
        for (name, addr, len, want) in cases {
            assert_eq!(is_readable(addr, len), want, "case {name}");
        }
    }

    #[test]
    fn call_win64_guarded_returns_value_and_recovers_from_faults() {
        extern "win64" fn sum8(
            a0: u64,
            a1: u64,
            a2: u64,
            a3: u64,
            a4: u64,
            a5: u64,
            a6: u64,
            a7: u64,
        ) -> u64 {
            a0 + a1 * 2 + a2 * 3 + a3 * 4 + a4 * 5 + a5 * 6 + a6 * 7 + a7 * 8
        }

        extern "win64" fn null_deref(_: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64) -> u64 {
            // SAFETY: intentional null dereference inside guarded call test.
            unsafe { std::ptr::read_volatile(std::ptr::null::<u64>()) }
        }

        extern "win64" fn illegal_insn(_: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64) -> u64 {
            // SAFETY: intentional ud2 inside guarded call test.
            unsafe {
                std::arch::asm!("ud2", options(noreturn));
            }
        }

        extern "win64" fn div_zero(_: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64) -> u64 {
            let out: u64;
            // SAFETY: intentional integer divide-by-zero inside guarded call test.
            unsafe {
                std::arch::asm!(
                    "xor edx, edx",
                    "xor ecx, ecx",
                    "mov eax, 1",
                    "div ecx",
                    out("rax") out,
                    out("rdx") _,
                    out("rcx") _,
                );
            }
            out
        }

        extern "win64" fn probe_inside_guarded(
            good_addr: u64,
            bad_addr: u64,
            _: u64,
            _: u64,
            _: u64,
            _: u64,
            _: u64,
            _: u64,
        ) -> u64 {
            let mut buf = [0u8; 4];
            let bad = read(bad_addr, &mut buf);
            let good = read(good_addr, &mut buf);
            u64::from(!bad && good) * u64::from(u32::from_le_bytes(buf))
        }

        let args = [1, 2, 3, 4, 5, 6, 7, 8];
        // SAFETY: `sum8` is a valid Win64 function matching the 8-arg signature.
        let ok = unsafe { call_win64_guarded(sum8 as *const () as usize, &args) };
        assert_eq!(ok, Ok(204));

        let fault_cases = [
            ("null target", 0usize, SIGSEGV as u32),
            ("null deref", null_deref as *const () as usize, SIGSEGV as u32),
            ("illegal instruction", illegal_insn as *const () as usize, SIGILL as u32),
            ("divide by zero", div_zero as *const () as usize, SIGFPE as u32),
        ];
        for (name, target, want_sig) in fault_cases {
            // SAFETY: intentional fault tests recovered by `call_win64_guarded`.
            let res = unsafe { call_win64_guarded(target, &[0; 8]) };
            assert_eq!(res, Err(want_sig), "case {name}");
        }

        // Intentional guarded `read` inside `call_win64_guarded` must return false, not abort the call.
        let value = 0x1234_5678u32;
        let probe_args = [&raw const value as u64, 0x1_0000, 0, 0, 0, 0, 0, 0];
        // SAFETY: `probe_inside_guarded` is a valid Win64 function.
        let probed = unsafe {
            call_win64_guarded(probe_inside_guarded as *const () as usize, &probe_args)
        };
        assert_eq!(probed, Ok(0x1234_5678));
    }

    #[test]
    fn find_pattern_matches_exact_wildcards_cross_page_and_skips_unmapped_holes() {
        let page = pengvin_linux::mem::page_size();
        let mut mapping = Mapping::anonymous(3 * page, Access::ReadWrite).unwrap();
        let slice = mapping.as_mut_slice().unwrap();
        slice.fill(0x90);
        // Pattern crossing page 0 -> page 1 boundary.
        let cross_off = page - 2;
        slice[cross_off..cross_off + 6].copy_from_slice(&[0x48, 0x8B, 0x05, 0xAA, 0xBB, 0xCC]);
        // Pattern in page 2 after a PROT_NONE hole we'll create on page 1.
        let tail_off = 2 * page + 0x40;
        slice[tail_off..tail_off + 5].copy_from_slice(&[0xE8, 0x11, 0x22, 0x33, 0x44]);
        let base = mapping.addr();

        let cases = [
            ("cross-page with ? wildcards", "48 8B 05 ? ? CC", Some(base + cross_off)),
            ("cross-page with ?? wildcards", "48 8b ?? ?? bb cc", Some(base + cross_off)),
            ("leading wildcard", "?? 8B 05 AA BB CC", Some(base + cross_off)),
            ("missing bytes", "48 8B 05 00 00 00", None),
            ("invalid hex token", "48 ZZ 05", None),
            ("empty pattern", "   ", None),
        ];
        for (name, pat, want) in cases {
            assert_eq!(find_pattern(base, 3 * page, pat), want, "case {name}");
        }

        // Punch a PROT_NONE hole in page 1: cross-page match disappears, page 2 match still found.
        mapping.protect(page..2 * page, Access::None).unwrap();
        assert_eq!(find_pattern(base, 3 * page, "48 8B 05 ? ? CC"), None);
        assert_eq!(
            find_pattern(base, 3 * page, "E8 ?? 22 ? 44"),
            Some(base + tail_off)
        );
    }

    #[test]
    fn win32_tid_and_title_tls_block_return_zero_without_title_teb() {
        assert_eq!(win32_tid(), 0);
        assert_eq!(title_tls_block(), 0);
    }
}
