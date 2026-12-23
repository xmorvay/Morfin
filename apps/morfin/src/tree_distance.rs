//! shared launch and host validation. only extend the existing 1–10 range
//! in quarter steps so that a small tree adjustment need not double its reach.
pub const MIN: f32 = 1.0;
pub const MAX: f32 = 10.0;
pub const STEP: f32 = 0.25;

pub fn parse(text: &str) -> Option<f32> {
    let value: f32 = text.trim().parse().ok()?;
    ((MIN..=MAX).contains(&value) && (value / STEP).fract() == 0.0).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_quarter_steps_and_rejects_invalid_overrides() {
        for tick in 4..=40 {
            let scale = tick as f32 * STEP;
            assert_eq!(parse(&scale.to_string()), Some(scale));
        }
        for input in ["0.75", "1.23", "10.25", "999", "NaN", "inf", ""] {
            assert_eq!(parse(input), None);
        }
    }
}
