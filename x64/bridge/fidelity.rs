//! Interpret the measured G-buffer channels separately from byte equality.
//! An octahedral normal uses two 12-bit coordinates across G, B and A.
//! A carry across a byte boundary can be a single quantization step.
fn normal(p: &[u8]) -> [f64; 3] {
    let bits = u32::from_le_bytes([p[1], p[2], p[3], 0]);
    let mut x = (bits & 4095) as f64 / 2047.5 - 1.0;
    let mut y = (bits >> 12) as f64 / 2047.5 - 1.0;
    let z = 1.0 - x.abs() - y.abs();
    if z < 0.0 {
        x += z.copysign(-x);
        y += z.copysign(-y);
    }
    let inv = (x * x + y * y + z * z).sqrt().recip();
    [x * inv, y * inv, z * inv]
}
fn angle(a: &[u8], b: &[u8]) -> f64 {
    if a[1..] == b[1..] {
        return 0.;
    }
    let a = normal(a);
    let b = normal(b);
    (a[0] * b[0] + a[1] * b[1] + a[2] * b[2])
        .clamp(-1., 1.)
        .acos()
        .to_degrees()
}

#[derive(Default, Debug)]
pub(super) struct Metrics {
    pub shared: usize,
    pub mask_delta: usize,
    pub depth_peak: f64,
    pub invalid: usize,
    pub normal_sum: f64,
    pub normals: usize,
    pub normal_peak: f64,
    pub within_two: usize,
    pub signed_rgb: [i64; 3],
}

pub(super) fn measure(before: &[u8], host: &[u8], vk: &[u8], n: usize) -> Option<Metrics> {
    if n == 0
        || n.checked_mul(29)? != before.len()
        || before.len() != vk.len()
        || before.len() != host.len()
    {
        return None;
    }
    let mut m = Metrics::default();
    for start in (0..n).step_by(64) {
        let stop = (start + 64).min(n);
        let range = 5 * n + start * 4..5 * n + stop * 4;
        if before[range.clone()] == host[range.clone()] && host[range.clone()] == vk[range] {
            continue;
        }
        for i in start..stop {
            let at = i * 4;
            let c = 5 * n + at;
            let color = c..c + 4;
            let a = host[color.clone()] != before[color.clone()];
            let b = vk[color.clone()] != before[color];
            if !a && !b {
                continue;
            }
            if a != b {
                m.mask_delta += 1;
                continue;
            }
            m.shared += 1;
            let mut peak = 0;
            for k in 0..3 {
                m.signed_rgb[k] += i64::from(vk[c + k]) - i64::from(host[c + k]);
                peak = peak.max(vk[c + k].abs_diff(host[c + k]));
            }
            m.within_two += usize::from(peak <= 2);
            let depth = |p: &[u8]| f32::from_le_bytes(p[at..at + 4].try_into().unwrap());
            let (a, b) = (depth(host), depth(vk));
            if !(0.0..=1.0).contains(&a) || !(0.0..=1.0).contains(&b) {
                m.invalid += 1;
            } else {
                m.depth_peak = m.depth_peak.max((f64::from(a) - f64::from(b)).abs());
            }
            let r = 9 * n + at..9 * n + at + 4;
            if host[r.clone()] != before[r.clone()] && vk[r.clone()] != before[r.clone()] {
                let difference = angle(&host[r.clone()], &vk[r]);
                m.normal_sum += difference;
                m.normal_peak = m.normal_peak.max(difference);
                m.normals += 1;
            }
        }
    }
    Some(m)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packed_normal_carry_and_roughness_are_not_large_turns() {
        assert!(angle(&[1, 255, 0x87, 127], &[1, 0, 0x88, 127]) < 0.05);
        assert_eq!(angle(&[1, 54, 123, 49], &[55, 54, 123, 49]), 0.);
        assert!(angle(&[1, 255, 247, 127], &[0, 255, 255, 255]) > 179.);
    }
    #[test]
    fn material_measurement_tracks_unmatched_pixels_and_depth_separately() {
        let before = vec![0; 29 * 65];
        let mut a = before.clone();
        let mut b = before.clone();
        a[5 * 65] = 9;
        a[5 * 65 + 256] = 100;
        b[5 * 65 + 256] = 99;
        a[256..260].copy_from_slice(&0.5f32.to_le_bytes());
        b[256..260].copy_from_slice(&0.25f32.to_le_bytes());
        let m = measure(&before, &a, &b, 65).unwrap();
        assert_eq!(
            (m.shared, m.mask_delta, m.within_two, m.normals),
            (1, 1, 1, 0)
        );
        assert_eq!(m.depth_peak, 0.25);
        assert_eq!(m.signed_rgb, [-1, 0, 0]);
        assert!(measure(&before, &a, &b[..100], 65).is_none());
    }
}
