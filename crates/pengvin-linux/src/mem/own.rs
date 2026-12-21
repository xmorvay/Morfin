//! Copies of our own memory that stop at the first byte they cannot copy instead of faulting.
//!
//! The kernel's copy (`process_vm_readv`) refuses the card driver's mappings
//! (`VM_PFNMAP | VM_IO`), which much of the title's memory is. Where it stops, the mapping's access
//! decides: a page that has it is copied through the guard, so that only a page that goes away
//! meanwhile can fault.

use std::ffi::{c_int, c_void};

use super::{PAGE, host};
use crate::{fault, sys};

/// The end of what may be copied through the guard from `at` on, up to `end`.
fn allowed(at: usize, end: usize, access: c_int) -> Option<usize> {
    match host::mapping_at(at) {
        Ok((mapped, prot)) => (prot & access != 0).then(|| mapped.min(end)),
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => None,
        // A kernel that does not answer for one mapping: the guard alone decides.
        Err(_) => Some(end),
    }
}

/// Copies `len` bytes from `at` on with `kernel`, and with `guarded` a page at a time what that
/// refuses: each is told where it starts and how many bytes. Says how many were copied.
fn copy(
    at: usize,
    len: usize,
    access: c_int,
    mut kernel: impl FnMut(usize, usize) -> usize,
    mut guarded: impl FnMut(usize, usize) -> bool,
) -> usize {
    let Some(end) = at.checked_add(len) else {
        return 0;
    };
    let mut next = at;
    while next < end {
        next += kernel(next, end - next);
        if next >= end {
            break;
        }
        let Some(until) = allowed(next, end, access) else {
            break;
        };
        while next < until {
            let n = (PAGE - next % PAGE).min(until - next);
            if !guarded(next, n) {
                return next - at;
            }
            next += n;
        }
    }
    next - at
}

/// Copies our own memory at `at` into `into`, up to the first page that is not readable. Says how
/// many bytes it copied.
pub fn copy_from(at: usize, into: &mut [u8]) -> usize {
    let len = into.len();
    let into = std::cell::RefCell::new(into);
    copy(
        at,
        len,
        libc::PROT_READ,
        |from, n| {
            let into = &mut into.borrow_mut()[from - at..][..n];
            loop {
                match sys::read_own(from, into) {
                    Err(error) if error.raw_os_error() == Some(libc::EINTR) => {}
                    read => break read.unwrap_or(0),
                }
            }
        },
        |from, n| fault::read(from, &mut into.borrow_mut()[from - at..][..n]),
    )
}

/// Copies `bytes` to our own memory at `at`, up to the first page that is not writable. Says how
/// many bytes it copied.
///
/// # Safety
/// What is there holds no Rust object, nor bytes any live reference covers.
pub unsafe fn copy_to(at: usize, bytes: &[u8]) -> usize {
    copy(
        at,
        bytes.len(),
        libc::PROT_WRITE,
        |to, n| {
            let from = &bytes[to - at..][..n];
            let local = libc::iovec {
                iov_base: from.as_ptr().cast_mut().cast(),
                iov_len: n,
            };
            let remote = libc::iovec {
                iov_base: to as *mut c_void,
                iov_len: n,
            };
            loop {
                // SAFETY: the kernel reads `from` and checks the remote side, which the caller
                // vouches for.
                let wrote =
                    unsafe { libc::process_vm_writev(libc::getpid(), &local, 1, &remote, 1, 0) };
                if wrote >= 0 {
                    break wrote as usize;
                }
                if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    break 0;
                }
            }
        },
        // SAFETY: the caller's promise.
        |to, n| unsafe { fault::write(to, &bytes[to - at..][..n]) },
    )
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd};

    use super::*;
    use crate::mem::{Access, Mapping};

    #[test]
    fn a_copy_stops_at_the_first_page_without_the_access() {
        let mut pages = Mapping::anonymous(2 * PAGE, Access::ReadWrite).unwrap();
        pages.as_mut_slice().unwrap().fill(7);
        let at = pages.addr();
        // SAFETY: our own page, which nothing refers into.
        let hidden = unsafe { libc::mprotect((at + PAGE) as *mut c_void, PAGE, libc::PROT_NONE) };
        assert_eq!(hidden, 0);
        let mut into = [0u8; 32];
        assert_eq!(copy_from(at + PAGE - 10, &mut into), 10);
        assert_eq!(into[..11], [7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 0]);
        assert_eq!(copy_from(at + PAGE, &mut into), 0);
        assert_eq!(copy_from(usize::MAX - 8, &mut into), 0);
        // SAFETY: our own pages, which nothing refers into.
        unsafe {
            assert_eq!(copy_to(at + PAGE - 10, &[9; 32]), 10);
            assert_eq!(copy_to(at + PAGE, &[9; 32]), 0);
        }
        assert_eq!(copy_from(at + PAGE - 11, &mut into[..2]), 2);
        assert_eq!(into[..2], [7, 9]);
    }

    #[test]
    fn the_guard_copies_the_pages_the_kernel_refuses() {
        let pages = Mapping::anonymous(4 * PAGE, Access::ReadWrite).unwrap();
        let at = pages.addr();
        let refused = at + PAGE..at + 3 * PAGE;
        let guarded = std::cell::RefCell::new(Vec::new());
        let copied = copy(
            at + 8,
            4 * PAGE - 8,
            libc::PROT_READ,
            |from, n| {
                if refused.contains(&from) {
                    0
                } else if from < refused.start {
                    n.min(refused.start - from)
                } else {
                    n
                }
            },
            |from, n| {
                guarded.borrow_mut().push((from, n));
                from != at + 3 * PAGE
            },
        );
        assert_eq!(copied, 3 * PAGE - 8, "up to the page the guard gave up on");
        let expected = [1, 2, 3].map(|page| (at + page * PAGE, PAGE));
        assert_eq!(guarded.into_inner(), expected);
    }

    #[test]
    #[ignore = "kernel: needs access to /dev/udmabuf"]
    fn a_card_buffer_between_other_pages_is_read_and_written() {
        /// `struct udmabuf_create` of `linux/udmabuf.h`.
        #[repr(C)]
        struct Create {
            memfd: u32,
            flags: u32,
            offset: u64,
            size: u64,
        }
        /// `UDMABUF_CREATE`: `_IOW('u', 0x42, struct udmabuf_create)`.
        const UDMABUF_CREATE: libc::c_ulong = 0x4018_7542;

        let device = File::options()
            .read(true)
            .write(true)
            .open("/dev/udmabuf")
            .unwrap();
        let pages = Mapping::anonymous(3 * PAGE, Access::ReadWrite).unwrap();
        let (at, middle) = (pages.addr(), pages.addr() + PAGE);
        // SAFETY: a new file, whose descriptors are ours; its buffer is mapped over our own page,
        // which nothing refers into.
        let _buffer = unsafe {
            let memory = File::from_raw_fd(libc::memfd_create(
                c"buffer".as_ptr(),
                libc::MFD_ALLOW_SEALING,
            ));
            memory.set_len(PAGE as u64).unwrap();
            let sealed = libc::fcntl(memory.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK);
            assert_eq!(sealed, 0);
            let create = Create {
                memfd: memory.as_raw_fd() as u32,
                flags: 0,
                offset: 0,
                size: PAGE as u64,
            };
            let made = libc::ioctl(device.as_raw_fd(), UDMABUF_CREATE, &raw const create);
            assert!(made >= 0, "{}", std::io::Error::last_os_error());
            let buffer = File::from_raw_fd(made);
            let got = libc::mmap(
                middle as *mut c_void,
                PAGE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                buffer.as_raw_fd(),
                0,
            );
            assert_eq!(got as usize, middle);
            buffer
        };
        assert!(sys::read_own(middle, &mut [0; 8]).is_err());

        let bytes: Vec<u8> = (0..3 * PAGE - 6).map(|i| (i % 251) as u8).collect();
        // SAFETY: our own pages, which nothing refers into.
        assert_eq!(unsafe { copy_to(at + 3, &bytes) }, bytes.len());
        let mut back = vec![0; bytes.len()];
        assert_eq!(copy_from(at + 3, &mut back), bytes.len());
        assert!(back == bytes);
    }
}
