//! Interpolate already rendered frames. Idle windows have no timer and do no drawing.
use crate::{
    options::Tab,
    ui::{Action, Layout, Spot, View, tab_index},
};
use std::time::Instant;

pub struct Frame {
    pub layout: Layout,
    pub pixels: Vec<u8>,
}
#[derive(Clone, Copy)]
enum Effect {
    Open,
    Close,
    Slide(f32, f32),
    Fade,
}
struct Light {
    spot: Spot,
    level: f32,
    on: bool,
    updated: Instant,
}
impl Light {
    fn moving(&self) -> bool {
        if self.on {
            self.level < 1.
        } else {
            self.level > 0.
        }
    }
    fn advance(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated).as_secs_f32();
        self.updated = now;
        let rate = if self.on { 1. / 0.100 } else { -1. / 0.135 };
        self.level = (self.level + elapsed * rate).clamp(0., 1.);
    }
}
pub struct Motion {
    lights: Vec<Light>,
    pub frame: Frame,
    previous: Vec<u8>,
    scanline: Vec<u8>,
    start: Instant,
    duration: f32,
    effect: Effect,
    range: std::ops::Range<usize>,
    active: bool,
    tab_position: Option<f32>,
}
impl Motion {
    pub fn new(view: &View) -> Self {
        Self {
            frame: Frame {
                layout: view.layout,
                pixels: view.pixels.clone(),
            },
            previous: Vec::new(),
            scanline: Vec::new(),
            lights: Vec::new(),
            start: Instant::now(),
            duration: 0.,
            effect: Effect::Fade,
            range: 0..0,
            active: false,
            tab_position: view.settings.map(tab_index),
        }
    }
    fn finish(&mut self, view: &mut View) {
        if self.active
            && matches!(self.effect, Effect::Slide(..))
            && let Some(tab) = view.settings
        {
            view.tabs(tab_index(tab));
        }
        self.frame.layout = view.layout;
        self.frame.pixels.clone_from(&view.pixels);
        self.tab_position = view.settings.map(tab_index);
        self.active = false;
    }
    pub fn begin(&mut self, view: &mut View, from: Option<Tab>, enabled: bool) {
        self.lights.clear();
        let to = view.settings;
        let (effect, duration) = match (from, to) {
            (None, Some(_)) => (Effect::Open, 0.205),
            (Some(_), None) => (Effect::Close, 0.155),
            (Some(a), Some(b)) if a != b => (
                Effect::Slide(
                    self.tab_position.unwrap_or_else(|| tab_index(a)),
                    tab_index(b),
                ),
                0.19,
            ),
            _ => (
                Effect::Fade,
                if view.pressed.is_some() { 0.065 } else { 0.12 },
            ),
        };
        self.active = false;
        if !enabled || self.frame.layout != view.layout {
            self.finish(view);
            return;
        }
        let stride = view.layout.w as usize * 4;
        let rows = self
            .frame
            .pixels
            .chunks_exact(stride)
            .zip(view.pixels.chunks_exact(stride));
        let mut changed = rows
            .enumerate()
            .filter_map(|(y, (a, b))| (a != b).then_some(y));
        let Some(first) = changed.next() else {
            self.finish(view);
            return;
        };
        let last = changed.next_back().unwrap_or(first);
        self.range = first..last + 1;
        if !matches!(effect, Effect::Fade) {
            self.range = 0..view.layout.h as usize;
        }
        self.scanline.resize(stride, 0);
        self.previous.clone_from(&self.frame.pixels);
        self.start = Instant::now();
        self.duration = duration;
        self.effect = effect;
        self.active = true;
    }
    pub fn animating(&self) -> bool {
        self.active || self.lights.iter().any(Light::moving)
    }

    pub fn point(&mut self, view: &mut View, action: Option<Action>, enabled: bool) {
        self.point_at(view, action, enabled, Instant::now());
    }
    fn point_at(&mut self, view: &mut View, action: Option<Action>, enabled: bool, now: Instant) {
        let target = view.spot(action);
        if !enabled {
            self.finish(view);
            self.lights.clear();
            if let Some(spot) = target {
                spot.draw(&mut self.frame.pixels, view.layout, 1.);
            }
            return;
        }
        for light in &mut self.lights {
            let on = Some(light.spot) == target;
            if light.on != on {
                light.advance(now);
                light.on = on;
            }
        }
        if let Some(spot) = target
            && !self.lights.iter().any(|l| l.on)
        {
            self.lights.push(Light {
                spot,
                level: 0.,
                on: true,
                updated: now,
            });
        }
    }

    pub fn tick(&mut self, view: &mut View) {
        self.advance(view, Instant::now());
    }

    fn advance(&mut self, view: &mut View, now: Instant) {
        // Restore only rows affected by the last pointer frame. The page's
        // timeline proceeds independently, even while the pointer changes rows.
        for light in &self.lights {
            light.spot.restore(&mut self.frame.pixels, view);
        }
        if self.active {
            self.at(
                view,
                now.saturating_duration_since(self.start).as_secs_f32() / self.duration,
            );
        }
        self.lights.retain_mut(|light| {
            light.advance(now);
            if light.level > 0. {
                let strength = light.level * (2. - light.level);
                light
                    .spot
                    .draw(&mut self.frame.pixels, view.layout, strength);
            }
            light.on || light.level > 0.
        });
    }
    fn at(&mut self, view: &mut View, t: f32) {
        if !self.active {
            return;
        }
        if t >= 1. {
            self.finish(view);
            return;
        }
        let t = t.clamp(0., 1.);
        let ease = 1. - (1. - t).powi(3);
        let layout = view.layout;
        let stride = layout.w as usize * 4;
        let (top, bottom) = layout.sheet_rows();
        let (bar0, bar1) = layout.tab_rows();
        let mut sliding = false;
        let shift = match self.effect {
            Effect::Open => layout.scale * 12. * (1. - ease),
            Effect::Close => layout.scale * 9. * t * t,
            Effect::Slide(start, end) => {
                // Settle gently at the destination, including mid-slide reversals.
                let progress = 1. - (1. - t).powi(3) * (1. + 1.6 * t);
                let x = start + (end - start) * progress;
                self.tab_position = Some(x);
                view.tabs(x);
                sliding = true;
                0.
            }
            Effect::Fade => 0.,
        };
        let opacity = if matches!(self.effect, Effect::Close) {
            t * t * (3. - 2. * t)
        } else {
            ease
        };
        let alpha = (256. * opacity).round() as u16;
        let whole = shift.floor() as usize;
        let fraction = (256. * shift.fract()).round() as u16;
        for row in self.range.clone() {
            let y = row as i32;
            let at = row * stride;
            let out = &mut self.frame.pixels[at..at + stride];
            if sliding && (bar0..bar1).contains(&y) {
                out.copy_from_slice(&view.pixels[at..at + stride]);
                continue;
            }
            let mut old = &self.previous[at..at + stride];
            let mut next = &view.pixels[at..at + stride];
            if shift > 0. && y >= top && y < bottom + shift.ceil() as i32 {
                // Subpixel travel matters when a 12 px lift spans 55+ refreshes.
                // Only one surface moves, so reuse a single interpolated row.
                let opening = matches!(self.effect, Effect::Open);
                let src = if opening {
                    &view.pixels
                } else {
                    &self.previous
                };
                let i = row.saturating_sub(whole) * stride;
                let j = i.saturating_sub(stride);
                blend(
                    &src[i..i + stride],
                    &src[j..j + stride],
                    &mut self.scanline,
                    fraction,
                );
                if opening {
                    next = &self.scanline;
                } else {
                    old = &self.scanline;
                }
            } else if old == next {
                out.copy_from_slice(next);
                continue;
            }
            if sliding && y >= bar1 && y < bottom {
                // Fade through the glass instead of drawing two sets of text over one another.
                let empty = &view.sheet[at..at + stride];
                if t < 0.32 {
                    blend(old, empty, out, (t / 0.32 * 256.).round() as u16);
                } else {
                    let amount = 1. - ((1. - t) / 0.68).powi(3);
                    blend(empty, next, out, (amount * 256.).round() as u16);
                }
            } else {
                blend(old, next, out, alpha);
            }
        }
    }
}
fn blend(old: &[u8], next: &[u8], out: &mut [u8], alpha: u16) {
    for ((a, b), v) in old.iter().zip(next).zip(out) {
        *v = ((u16::from(*a) * (256 - alpha) + u16::from(*b) * alpha + 128) >> 8) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Renderer, options::Options};
    #[test]
    fn animation_retargets_without_a_jump_and_stops_on_the_final_pixel() {
        let mut view = View::new().unwrap();
        view.render(Renderer::Vulkan, None, None);
        let mut motion = Motion::new(&view);
        let home = motion.frame.pixels.clone();
        for page in [
            Some(Tab::General),
            Some(Tab::Graphics),
            Some(Tab::Controls),
            None,
        ] {
            let previous = view.settings;
            let before = motion.frame.pixels.clone();
            view.settings = page;
            view.options = Options::load(page.unwrap_or(Tab::General), None).unwrap();
            view.render(Renderer::Vulkan, None, None);
            let target = view.pixels.clone();
            motion.begin(&mut view, previous, true);
            assert_eq!(motion.frame.pixels, before);
            motion.at(&mut view, 0.48);
            assert_ne!(motion.frame.pixels, target);
            assert_ne!(motion.frame.pixels, before);
            if page != Some(Tab::Graphics) {
                motion.at(&mut view, 1.);
                assert_eq!(motion.frame.pixels, target);
                assert!(!motion.active);
            }
        }
        assert_eq!(motion.frame.pixels, home);
        view.render(Renderer::Dx12, None, None);
        motion.begin(&mut view, None, false);
        assert!(!motion.active);
        assert_eq!(motion.frame.pixels, view.pixels);
    }
    #[test]
    fn pointer_changes_do_not_restart_a_page_or_relight_the_same_row() {
        use std::time::Duration;
        let mut view = View::prepared(Layout::fit(840, 480)).unwrap();
        let mut motion = Motion::new(&view);
        for tab in [Tab::General, Tab::Graphics, Tab::Display, Tab::Controls] {
            let from = view.settings;
            view.settings = Some(tab);
            view.options = Options::load(tab, None).unwrap();
            view.render(Renderer::Vulkan, None, None);
            let target = view.pixels.clone();
            motion.begin(&mut view, from, true);
            let start = motion.start;
            let at = |ms| start + Duration::from_millis(ms);
            for ms in (0..160).step_by(4) {
                let action = if tab == Tab::General {
                    if ms < 80 {
                        Action::Vulkan
                    } else {
                        Action::Dx12
                    }
                } else {
                    Action::Adjust(1, if ms % 8 == 0 { -1 } else { 1 })
                };
                motion.point_at(&mut view, Some(action), true, at(ms));
                motion.advance(&mut view, at(ms));
                assert_eq!(motion.start, start);
                if tab != Tab::General {
                    assert_eq!(motion.lights.len(), 1);
                    if ms >= 104 {
                        assert_eq!(motion.lights[0].level, 1.);
                    }
                }
            }
            motion.advance(&mut view, at(210));
            assert!(!motion.active);
            assert!(!motion.animating());
            assert_ne!(motion.frame.pixels, target);
            motion.point_at(&mut view, None, true, at(215));
            motion.advance(&mut view, at(360));
            assert_eq!(motion.frame.pixels, target);
            assert!(!motion.animating());
        }
    }

    #[test]
    fn hover_reverses_from_its_current_level_and_respects_reduced_motion() {
        use std::time::Duration;
        let mut view = View::prepared(Layout::fit(840, 480)).unwrap();
        let mut motion = Motion::new(&view);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let play = Some(Action::Play);
        motion.point_at(&mut view, play, true, start);
        motion.advance(&mut view, at(50));
        let first = motion.lights[0].level;
        motion.point_at(&mut view, None, true, at(50));
        motion.advance(&mut view, at(70));
        let mid = motion.lights[0].level;
        assert!(mid > 0. && mid < first);
        motion.point_at(&mut view, play, true, at(70));
        motion.advance(&mut view, at(75));
        assert!(motion.lights[0].level > mid);
        motion.point(&mut view, play, false);
        assert_ne!(motion.frame.pixels, view.pixels);
        assert!(!motion.animating());
        motion.point(&mut view, None, false);
        assert_eq!(motion.frame.pixels, view.pixels);
    }
}
