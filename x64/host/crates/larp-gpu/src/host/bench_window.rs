//! Optional in-memory measurement. Print one summary only after the last
//! requested interval, without enabling frame tracing or readback.
pub(super) struct Window {
    ranges: Vec<(u64, u64)>,
    cursor: usize,
    times: Vec<u32>,
    previous_extra: u64,
    extra: u64,
    peak: Option<u64>,
}

impl Window {
    pub(super) fn requested() -> Option<Self> {
        Self::parse(&std::env::var("MORFIN_FPS_RANGES").ok()?)
    }

    fn parse(spec: &str) -> Option<Self> {
        let mut end = 0;
        let mut count = 0u64;
        let mut ranges = Vec::new();
        for part in spec.split(',') {
            let (lo, hi) = part.trim().split_once('-')?;
            let (lo, hi) = (lo.parse::<u64>().ok()?, hi.parse::<u64>().ok()?);
            if lo < 2 || lo <= end || hi < lo {
                return None;
            }
            end = hi;
            count = count.checked_add(hi - lo + 1)?;
            if count > 120_000 {
                return None;
            }
            ranges.push((lo, hi));
        }
        Some(Self {
            ranges,
            cursor: 0,
            times: Vec::with_capacity(count as usize),
            previous_extra: 0,
            extra: 0,
            peak: None,
        })
    }

    /// Returns true once the sample is complete so the caller can drop it.
    pub(super) fn observe(&mut self, frame: u64, us: u32, total_extra: u64) -> bool {
        let additional = total_extra.saturating_sub(self.previous_extra);
        self.previous_extra = total_extra;
        let (lo, hi) = self.ranges[self.cursor];
        if frame < lo {
            return false;
        }
        if frame > hi {
            return true;
        }
        self.times.push(us);
        self.extra += additional;
        if frame == lo || frame == hi || (frame - lo).is_multiple_of(60) {
            if let Some(f) = crate::cardmem::figures() {
                self.peak = self.peak.max(Some((f.used >> 20) as u64));
            }
        }
        if frame != hi {
            return false;
        }
        self.cursor += 1;
        if self.cursor < self.ranges.len() {
            return false;
        }
        let n = self.times.len();
        self.times.sort_unstable_by(|a, b| b.cmp(a));
        let seconds = |slice: &[u32]| slice.iter().map(|&x| x as f64).sum::<f64>() / 1e6;
        let duration = seconds(&self.times);
        let worst = &self.times[..n.div_ceil(100)];
        println!(
            "MORFIN_RESULT n={n} seconds={duration:.6} fps={:.2} low={:.2} extra={} presented_fps={:.2} vram_mib={:?} max_us={} over_25ms={}",
            n as f64 / duration,
            worst.len() as f64 / seconds(worst),
            self.extra,
            (n as f64 + self.extra as f64) / duration,
            self.peak,
            self.times[0],
            self.times.iter().filter(|&&t| t > 25_000).count()
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Window;
    #[test]
    fn ordered_bounded_windows_without_overlaps() {
        for bad in [
            "",
            "1-4",
            "4-3",
            "2-5,5-9",
            "6-10,3-5",
            "2-130000",
            "2-18446744073709551615",
        ] {
            assert!(Window::parse(bad).is_none());
        }
        let w = Window::parse("7118-7528,7718-8128,8318-8728").unwrap();
        assert_eq!(w.ranges.len(), 3);
        assert!(w.times.capacity() >= 1233);
    }
}
