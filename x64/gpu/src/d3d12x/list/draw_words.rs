//! shared by the title command list and the Windows Vulkan recorder.
/// `D3d12GraphicsCommandList6_DispatchMesh` reports "ThreadGroupCountY and Z should be 1" and
/// emits a packet (0x4003d500, `xgs12_pc_xs+0xab700`) that carries x and the payload address only.
pub(super) fn console_mesh_groups(x: u32, _y: u32, _z: u32) -> [u32; 3] {
    [x, 1, 1]
}

#[inline]
pub(super) fn push_diff_range<const N: usize>(
    cmd_pushed: &[u32; 64],
    valid_bytes: u32,
    next: &[u32; N],
    bytes: u32,
) -> Option<(u32, u32)> {
    let n = ((bytes / 4) as usize).min(64).min(N);
    if n == 0 {
        return None;
    }
    let valid = ((valid_bytes / 4) as usize).min(n);
    let mut diff = if valid < n {
        let span_mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
        let valid_mask = if valid == 0 { 0 } else { (1u64 << valid) - 1 };
        span_mask & !valid_mask
    } else {
        0u64
    };
    let mut i = 0usize;
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    {
        use std::arch::x86_64::{
            _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_loadu_si256, _mm256_movemask_ps,
        };
        while i + 8 <= valid {
            unsafe {
                let a = _mm256_loadu_si256(cmd_pushed.as_ptr().add(i).cast());
                let b = _mm256_loadu_si256(next.as_ptr().add(i).cast());
                let eq = _mm256_cmpeq_epi32(a, b);
                let eq_mask = _mm256_movemask_ps(_mm256_castsi256_ps(eq)) as u32;
                diff |= u64::from((!eq_mask) & 0xff) << i;
            }
            i += 8;
        }
    }
    #[cfg(all(target_arch = "x86_64", not(target_feature = "avx2")))]
    {
        use std::arch::x86_64::{
            _mm_castsi128_ps, _mm_cmpeq_epi32, _mm_loadu_si128, _mm_movemask_ps,
        };
        while i + 4 <= valid {
            unsafe {
                let a = _mm_loadu_si128(cmd_pushed.as_ptr().add(i).cast());
                let b = _mm_loadu_si128(next.as_ptr().add(i).cast());
                let eq = _mm_cmpeq_epi32(a, b);
                let eq_mask = _mm_movemask_ps(_mm_castsi128_ps(eq)) as u32;
                diff |= u64::from((!eq_mask) & 0xf) << i;
            }
            i += 4;
        }
    }
    while i < valid {
        if next[i] != cmd_pushed[i] {
            diff |= 1u64 << i;
        }
        i += 1;
    }
    if diff == 0 {
        None
    } else {
        Some((diff.trailing_zeros(), 63 - diff.leading_zeros()))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn push_diff_range_tracks_valid_bytes_and_minimal_dirty_span() {
        let mut cur = [0u32; 64];
        let mut next = [0u32; 64];
        next[0] = 10;
        next[5] = 20;

        assert_eq!(super::push_diff_range(&cur, 0, &next, 128), Some((0, 31)));
        assert_eq!(super::push_diff_range(&cur, 0, &next, 256), Some((0, 63)));

        cur[..32].copy_from_slice(&next[..32]);
        assert_eq!(super::push_diff_range(&cur, 128, &next, 128), None);

        assert_eq!(
            super::push_diff_range(&cur, 128, &next, 256),
            Some((32, 63))
        );

        next[4] = 99;
        assert_eq!(super::push_diff_range(&cur, 128, &next, 256), Some((4, 63)));

        cur = next;
        assert_eq!(super::push_diff_range(&cur, 256, &next, 256), None);
        assert_eq!(super::push_diff_range(&cur, 256, &next, 128), None);
        next[7] = 123;
        assert_eq!(super::push_diff_range(&cur, 256, &next, 256), Some((7, 7)));
        next[11] = 456;
        assert_eq!(super::push_diff_range(&cur, 256, &next, 256), Some((7, 11)));
    }
}
