//! aim marker in physical output pixels. keep an even footprint so its
//! centre falls between the four central pixels on a normal desktop.
pub fn side(height: u32) -> u32 {
    2 * ((height as f32 / 270.).round() as u32).clamp(3, 10)
}

/// white core with a fine dark edge, premultiplied for both compositors.
pub fn pixel(side: u32, x: u32, y: u32) -> ([u8; 3], u8) {
    let r = side as f32 * 0.5;
    let d = (x as f32 + 0.5 - r).hypot(y as f32 + 0.5 - r);
    let core = (r * 0.48 + 0.5 - d).clamp(0., 1.);
    let border = (r * 0.78 + 0.5 - d).clamp(0., 1.) * 0.78;
    let alpha = core + (1. - core) * border;
    ([(255. * core + 0.5) as u8; 3], (255. * alpha + 0.5) as u8)
}

/// modes presented in the native Morfin settings, in the same order.
pub const OFF: u8 = 0;
pub const AIM: u8 = 1;
pub const AIM_FIRE: u8 = 2;

#[derive(Default)]
pub struct Visibility {
    last_shot: Option<std::time::Instant>,
}
impl Visibility {
    /// a brief hold bridges bursts without changing the size or position.
    /// losing gameplay focus must clear it even while a trigger is down.
    pub fn visible(
        &mut self,
        mode: u8,
        in_game: bool,
        aim: bool,
        fire: bool,
        now: std::time::Instant,
    ) -> bool {
        if !in_game || mode != AIM_FIRE {
            self.last_shot = None;
        } else if fire {
            self.last_shot = Some(now);
        }
        in_game
            && mode != OFF
            && (aim
                || self
                    .last_shot
                    .is_some_and(|t| now.saturating_duration_since(t).as_millis() < 160))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn firing_stays_stable_across_bursts_but_not_pause() {
        use std::time::{Duration, Instant};
        let mut state = Visibility::default();
        let now = Instant::now();
        assert!(!state.visible(OFF, true, true, true, now));
        assert!(!state.visible(AIM, true, false, true, now));
        assert!(state.visible(AIM, true, true, false, now));
        assert!(state.visible(AIM_FIRE, true, false, true, now));
        assert!(state.visible(
            AIM_FIRE,
            true,
            false,
            false,
            now + Duration::from_millis(90)
        ));
        assert!(!state.visible(
            AIM_FIRE,
            true,
            false,
            false,
            now + Duration::from_millis(160)
        ));
        assert!(state.visible(AIM_FIRE, true, false, true, now));
        assert!(!state.visible(AIM_FIRE, false, true, true, now));
        assert!(!state.visible(AIM_FIRE, true, false, false, now));
    }

    #[test]
    fn dot_is_centered_and_transparent_outside() {
        for h in [720, 1080, 1440, 2160] {
            let n = side(h);
            assert_eq!(pixel(n, 0, 0), ([0; 3], 0));
            assert_eq!(pixel(n, n / 2, n / 2), ([255; 3], 255));
            for x in 0..n {
                for y in 0..n {
                    let p = pixel(n, x, y);
                    assert_eq!(p, pixel(n, n - 1 - x, n - 1 - y));
                    assert!(p.0[0] <= p.1);
                }
            }
        }
    }
}
