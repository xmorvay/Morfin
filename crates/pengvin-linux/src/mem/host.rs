//! The host's own images: this executable and its shared objects. The table does not hold them,
//! as the dynamic loader mapped them.

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::sync::OnceLock;

use super::{Access, PAGE, Refused};

/// Pages of one image with one access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRun {
    pub image: Range<usize>,
    /// From the page asked about to the end of the run.
    pub run: Range<usize>,
    pub access: Access,
}

/// The page-aligned segments of one image, in address order.
type Segments = Vec<Range<usize>>;

unsafe extern "C" fn each_image(
    info: *mut libc::dl_phdr_info,
    _: usize,
    visit: *mut c_void,
) -> c_int {
    // SAFETY: `dl_iterate_phdr`'s arguments; `visit` is what `images` passed.
    let (info, visit) = unsafe { (&*info, &mut *visit.cast::<&mut dyn FnMut(Segments)>()) };
    if info.dlpi_phdr.is_null() {
        return 0;
    }
    // SAFETY: the object's program headers.
    let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum.into()) };
    let segments: Segments = headers
        .iter()
        .filter(|h| h.p_type == libc::PT_LOAD && h.p_memsz > 0)
        .map(|h| {
            let start = (info.dlpi_addr + h.p_vaddr) as usize;
            start - start % PAGE..(start + h.p_memsz as usize).next_multiple_of(PAGE)
        })
        .collect();
    if !segments.is_empty() {
        visit(segments);
    }
    0
}

fn images(mut visit: impl FnMut(Segments)) {
    let mut visit: &mut dyn FnMut(Segments) = &mut visit;
    // SAFETY: `each_image` gets back the pointer to `visit`, which outlives the call.
    unsafe { libc::dl_iterate_phdr(Some(each_image), (&raw mut visit).cast()) };
}

/// The image with a segment at `at`, and that segment.
fn image_at(at: usize) -> Option<(Range<usize>, Range<usize>)> {
    let mut found = None;
    images(|segments| {
        if let Some(segment) = segments.iter().find(|s| s.contains(&at)) {
            let image = segments[0].start..segments[segments.len() - 1].end;
            found = Some((image, segment.clone()));
        }
    });
    found
}

/// `struct procmap_query` of `linux/fs.h`.
#[repr(C)]
#[derive(Default)]
struct ProcmapQuery {
    size: u64,
    query_flags: u64,
    query_addr: u64,
    vma_start: u64,
    vma_end: u64,
    vma_flags: u64,
    vma_page_size: u64,
    vma_offset: u64,
    inode: u64,
    dev_major: u32,
    dev_minor: u32,
    vma_name_size: u32,
    build_id_size: u32,
    vma_name_addr: u64,
    build_id_addr: u64,
}
const _: () = assert!(size_of::<ProcmapQuery>() == 104);

/// `PROCMAP_QUERY`: `_IOWR('f', 17, struct procmap_query)`.
const PROCMAP_QUERY: libc::c_ulong = 0xC068_6611;

/// The end and access of the mapping at `at`, from a kernel that answers for one (6.11 on):
/// `ENOENT` where nothing is mapped.
pub(super) fn mapping_at(at: usize) -> io::Result<(usize, c_int)> {
    static MAPS: OnceLock<Option<File>> = OnceLock::new();
    let maps = MAPS
        .get_or_init(|| File::open("/proc/self/maps").ok())
        .as_ref()
        .ok_or(io::ErrorKind::Unsupported)?;
    let mut query = ProcmapQuery {
        size: size_of::<ProcmapQuery>() as u64,
        query_addr: at as u64,
        ..Default::default()
    };
    // SAFETY: the call reads and writes `query`, whose size it is told.
    if unsafe { libc::ioctl(maps.as_raw_fd(), PROCMAP_QUERY, &raw mut query) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let prot = [libc::PROT_READ, libc::PROT_WRITE, libc::PROT_EXEC]
        .iter()
        .enumerate()
        .filter(|&(bit, _)| query.vma_flags & (1 << bit) != 0)
        .fold(libc::PROT_NONE, |prot, (_, &bit)| prot | bit);
    Ok((query.vma_end as usize, prot))
}

/// The end and access of the run of pages at `page`, up to `end`. The list of all mappings is
/// tens of thousands of lines long in a running title, so it is read only where the kernel
/// answers no single one.
fn run_at(page: usize, end: usize) -> Option<(usize, Access)> {
    let Ok((first, prot)) = mapping_at(page) else {
        let parts = super::protections(&(page..end)).ok()?;
        return Some((parts.first()?.0.end, access_of(parts.first()?.1)));
    };
    Some((first.min(end), access_of(prot)))
}

fn access_of(prot: c_int) -> Access {
    let has = |bit| prot & bit != 0;
    match (
        has(libc::PROT_READ),
        has(libc::PROT_WRITE),
        has(libc::PROT_EXEC),
    ) {
        (false, false, false) => Access::None,
        (_, false, false) => Access::Read,
        (_, true, false) => Access::ReadWrite,
        (_, false, true) => Access::ReadExecute,
        (_, true, true) => Access::ReadWriteExecute,
    }
}

/// The run of a host image's pages that `at` is in. It asks the kernel, as a segment's access is
/// not what its header says once it is relocated.
pub fn host_run(at: usize) -> Option<HostRun> {
    let (image, segment) = image_at(at)?;
    let page = at - at % PAGE;
    let (end, access) = run_at(page, segment.end)?;
    Some(HostRun {
        image,
        run: page..end,
        access,
    })
}

/// The start of the first segment of a host image after `at`. Some images have holes between
/// theirs.
pub fn next_host_segment(at: usize) -> Option<usize> {
    let mut next = None;
    images(|segments| {
        let starts = segments.iter().map(|segment| segment.start);
        next = starts.filter(|&start| start > at).chain(next).min();
    });
    next
}

/// Changes the access of pages of one segment of a host image, and answers the first page's
/// before.
pub fn protect_host(at: usize, len: usize, access: Access) -> Result<Access, Refused> {
    let end = at
        .checked_add(len)
        .and_then(|end| end.checked_next_multiple_of(PAGE))
        .filter(|_| len > 0)
        .ok_or(Refused::Asked)?;
    let range = at - at % PAGE..end;
    let (_, segment) = image_at(at).ok_or(Refused::NotReserved)?;
    if range.end > segment.end {
        return Err(Refused::NotReserved);
    }
    let (_, before) = run_at(range.start, range.end).ok_or(Refused::NotCommitted)?;
    super::set_protection(&range, access.bits())
        .map_err(|e| Refused::Kernel(e.raw_os_error().unwrap_or(libc::EINVAL)))?;
    Ok(before)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relocated at start, so it is in pages the loader makes read-only afterwards.
    static TABLE: [fn(); 1] = [|| {}];

    #[test]
    fn a_host_image_answers_for_its_code_and_data() {
        let code = host_run(host_run as *const () as usize + 1).expect("our own code");
        assert_eq!(code.access, Access::ReadExecute);
        let at = host_run as *const () as usize + 1;
        assert!(
            code.run.contains(&at) && code.run.start == at - at % PAGE,
            "{code:x?}"
        );
        assert!(code.image.start <= code.run.start && code.run.end <= code.image.end);

        let libc = host_run(libc::getpid as *const () as usize).expect("the C library's code");
        assert_eq!(libc.access, Access::ReadExecute);
        assert_ne!(libc.image, code.image);
        assert!(next_host_segment(0).is_some_and(|first| first <= code.image.start));
        let mut own = Vec::new();
        images(|segments| {
            if segments[0].start == code.image.start {
                own = segments;
            }
        });
        assert!(own.len() > 1);
        for pair in own.windows(2) {
            assert_eq!(next_host_segment(pair[0].start), Some(pair[1].start));
        }

        let parts = super::super::protections(&code.run).unwrap();
        assert_eq!(
            parts[0],
            (code.run.clone(), code.access.bits()),
            "as the whole list has it"
        );

        let heap = Box::new(0u8);
        assert_eq!(host_run(&raw const *heap as usize), None);
        assert_eq!(host_run(0), None);
    }

    #[test]
    fn a_host_table_takes_a_write_once_it_is_made_writable() {
        let at = std::hint::black_box(&TABLE).as_ptr() as usize;
        assert_eq!(host_run(at).unwrap().access, Access::Read);
        assert_eq!(protect_host(at, 8, Access::ReadWrite), Ok(Access::Read));
        assert_eq!(host_run(at).unwrap().access, Access::ReadWrite);
        // SAFETY: writable now; the same value goes back.
        unsafe {
            let word = at as *mut usize;
            word.write_volatile(word.read_volatile());
        }
        assert_eq!(protect_host(at, 8, Access::Read), Ok(Access::ReadWrite));
        assert_eq!(host_run(at).unwrap().access, Access::Read);

        assert_eq!(protect_host(at, 0, Access::Read), Err(Refused::Asked));
        assert_eq!(
            protect_host(at, 1 << 40, Access::Read),
            Err(Refused::NotReserved)
        );
        assert_eq!(protect_host(0, 8, Access::Read), Err(Refused::NotReserved));
    }
}
