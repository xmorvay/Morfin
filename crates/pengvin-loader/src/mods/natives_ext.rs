//! ABI v1.2 `natives_ext` table.

use pengvin_mod::Utf8;
use pengvin_mod::ext::NativesExtApi;

use super::natives;

/// `ctx` is the mod's pinned `ModContext`.
pub(super) fn api(ctx: usize) -> NativesExtApi {
    NativesExtApi {
        ctx,
        count: count_ffi,
        name_of: name_of_ffi,
        find_pattern_all: find_pattern_all_ffi,
    }
}

unsafe extern "C" fn count_ffi(_: usize) -> usize {
    natives::count()
}

unsafe extern "C" fn name_of_ffi(_: usize, hash: u64, out: *mut u8, cap: usize) -> usize {
    // SAFETY: forwarded under the FFI caller's contract.
    unsafe { write_name(natives::name_of(hash), out, cap) }
}

unsafe extern "C" fn find_pattern_all_ffi(
    _: usize,
    start: usize,
    len: usize,
    pattern: Utf8,
    out: *mut usize,
    cap: usize,
) -> usize {
    // SAFETY: forwarded under the FFI caller's contract.
    unsafe { find_all(start, len, pattern, out, cap) }
}

/// Copies `name` when it fits in `cap`; returns its full length, 0 when unknown or `out` is unusable.
///
/// # Safety
/// `out` is writable for `cap` bytes when non-null.
unsafe fn write_name(name: Option<&str>, out: *mut u8, cap: usize) -> usize {
    let Some(name) = name else {
        return 0;
    };
    if cap != 0 && out.is_null() {
        return 0;
    }
    let n = name.len().min(cap);
    if n > 0 {
        // SAFETY: `n <= cap` bytes of the caller's writable buffer.
        unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), out, n) };
    }
    name.len()
}

/// Every match of `pattern`, with the first `cap` addresses written to `out`; returns the total.
///
/// # Safety
/// `pattern` is a valid byte view, and `out` is writable for `cap` addresses when non-null.
unsafe fn find_all(start: usize, len: usize, pattern: Utf8, out: *mut usize, cap: usize) -> usize {
    if cap != 0 && (out.is_null() || !out.is_aligned()) {
        return 0;
    }
    // SAFETY: caller lends the pattern bytes for this synchronous scan.
    let Some(pattern) = (unsafe { pattern.text(super::MAX_PATTERN_BYTES) }) else {
        return 0;
    };
    if pattern.is_empty() {
        return 0;
    }
    let mut total = 0usize;
    crate::title_read::for_each_pattern_match(start, len, pattern, |at| {
        if total < cap {
            // SAFETY: `total < cap` addresses of the caller's writable, aligned buffer.
            unsafe { out.add(total).write(at) };
        }
        total += 1;
        true
    });
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_of_reports_full_length_and_copies_only_what_fits() {
        let name = "PLAYER::PLAYER_PED_ID";
        let cases = [
            ("exact", Some(name), name.len(), name.len(), name),
            ("larger", Some(name), 64, name.len(), name),
            ("too small", Some(name), 6, name.len(), "PLAYER"),
            ("length query", Some(name), 0, name.len(), ""),
            ("unknown", None, 64, 0, ""),
        ];
        for (label, known, cap, want_len, want_bytes) in cases {
            let mut buf = vec![0xAAu8; 64];
            let got = unsafe { write_name(known, buf.as_mut_ptr(), cap) };
            assert_eq!(got, want_len, "{label}");
            assert_eq!(&buf[..want_bytes.len()], want_bytes.as_bytes(), "{label}");
            assert!(
                buf[want_bytes.len()..].iter().all(|&b| b == 0xAA),
                "{label} wrote past the copy"
            );
        }
        assert_eq!(
            unsafe { write_name(Some(name), std::ptr::null_mut(), 0) },
            name.len()
        );
        assert_eq!(
            unsafe { write_name(Some(name), std::ptr::null_mut(), 8) },
            0
        );
    }

    #[test]
    fn find_pattern_all_counts_every_match_and_writes_up_to_cap() {
        let mut hay = vec![0u8; 256];
        for at in [10, 100, 200] {
            hay[at..at + 4].copy_from_slice(&[0x48, 0x8B, at as u8, 0xC3]);
        }
        hay[50..53].copy_from_slice(&[0x48, 0x8B, 0x05]);
        let base = hay.as_ptr() as usize;
        let scan = |pattern: &str, cap: usize| {
            let mut out = vec![0usize; cap];
            let total =
                unsafe { find_all(base, hay.len(), Utf8::new(pattern), out.as_mut_ptr(), cap) };
            (out, total)
        };

        let cases: [(&str, &str, usize, &[usize], usize); 6] = [
            ("wildcards", "48 8B ? C3", 8, &[10, 100, 200], 3),
            ("double wildcard", "48 8B ?? C3", 8, &[10, 100, 200], 3),
            ("cap below total", "48 8B ? C3", 2, &[10, 100], 3),
            ("count only", "48 8B ? C3", 0, &[], 3),
            ("exact bytes", "48 8B 64 C3", 8, &[100], 1),
            ("no match", "48 8B ? 90 90", 8, &[], 0),
        ];
        for (label, pattern, cap, want_offsets, want_total) in cases {
            let (out, total) = scan(pattern, cap);
            assert_eq!(total, want_total, "{label}");
            let want: Vec<_> = want_offsets.iter().map(|off| base + off).collect();
            assert_eq!(&out[..want.len()], want, "{label}");
        }

        let pattern = Utf8::new("48 8B");
        assert_eq!(
            unsafe { find_all(base, hay.len(), pattern, std::ptr::null_mut(), 0) },
            4
        );
        assert_eq!(
            unsafe { find_all(base, hay.len(), pattern, std::ptr::null_mut(), 4) },
            0
        );
        assert_eq!(
            unsafe { find_all(base, hay.len(), Utf8::new(""), std::ptr::null_mut(), 0) },
            0
        );
        assert_eq!(
            unsafe { find_all(base, hay.len(), Utf8::new("ZZ"), std::ptr::null_mut(), 0) },
            0
        );
    }
}
