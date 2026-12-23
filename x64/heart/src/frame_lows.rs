/// the 1% and 0.1% lows use the slowest `ceil(N / 100)` or `ceil(N / 1000)` positive intervals in ascending nanosecond order, with at least 100 or 1,000 samples respectively.
pub fn lows_from_sorted_intervals(sorted: &[u64]) -> (Option<f64>, Option<f64>) {
    (low_fps(sorted, 100), low_fps(sorted, 1_000))
}

fn low_fps(sorted: &[u64], divisor: usize) -> Option<f64> {
    if sorted.len() < divisor {
        return None;
    }
    let slowest = sorted.len().div_ceil(divisor);
    let mean_ns = sorted[sorted.len() - slowest..]
        .iter()
        .copied()
        .map(u128::from)
        .sum::<u128>() as f64
        / slowest as f64;
    Some(1e9 / mean_ns)
}
