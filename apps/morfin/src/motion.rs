//! Interpolate already rendered frames. Idle windows have no timer and do no drawing.
use crate::{
    options::Tab,
    ui::{Layout, View, tab_index},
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
pub struct Motion {
    pub frame: Frame,
    previous: Vec<u8>,
    start: Instant,
    duration: f32,
    effect: Effect,
    range: std::ops::Range<usize>,
    pub active: bool,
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
            start: Instant::now(),
            duration: 0.,
            effect: Effect::Fade,
            range: 0..0,
            active: false,
            tab_position: view.settings.map(tab_index),
        }
    }
    pub fn finish(&mut self, view: &mut View) {
        if self.active
            && matches!(self.effect, Effect::Slide(..))
            && let Some(tab) = view.settings
        {
            view.tabs(tab_index(tab), None);
        }
        self.frame.layout = view.layout;
        self.frame.pixels.clone_from(&view.pixels);
        self.tab_position = view.settings.map(tab_index);
        self.active = false;
    }
    pub fn begin(&mut self, view: &mut View, from: Option<Tab>, enabled: bool) {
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
        self.previous.clone_from(&self.frame.pixels);
        self.start = Instant::now();
        self.duration = duration;
        self.effect = effect;
        self.active = true;
    }
    pub fn tick(&mut self, view: &mut View) {
        let t = self.start.elapsed().as_secs_f32() / self.duration;
        self.at(view, t);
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
        let mut old_shift = 0;
        let mut new_shift = 0;
        let mut sliding = false;
        match self.effect {
            Effect::Open => new_shift = (layout.scale * 14. * (1. - ease)).round() as i32,
            Effect::Close => old_shift = (layout.scale * 10. * t * t).round() as i32,
            Effect::Slide(start, end) => {
                let x = start + (end - start) * t * t * (3. - 2. * t);
                self.tab_position = Some(x);
                view.tabs(x, None);
                sliding = true;
            }
            Effect::Fade => {}
        }
        let alpha = (256. * ease).round() as u16;
        for row in self.range.clone() {
            let y = row as i32;
            let at = row * stride;
            let out = &mut self.frame.pixels[at..at + stride];
            if sliding && (bar0..bar1).contains(&y) {
                out.copy_from_slice(&view.pixels[at..at + stride]);
                continue;
            }
            let shifted = |offset: i32| {
                if offset == 0 || y < top || y >= bottom + offset {
                    at
                } else {
                    (y - offset).max(0) as usize * stride
                }
            };
            let i = shifted(old_shift);
            let j = shifted(new_shift);
            let old = &self.previous[i..i + stride];
            let next = &view.pixels[j..j + stride];
            if old == next && i == at && j == at {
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
        view.render(Renderer::Vulkan, None, None, None);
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
            view.render(Renderer::Vulkan, None, None, None);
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
        view.render(Renderer::Dx12, None, None, None);
        motion.begin(&mut view, None, false);
        assert!(!motion.active);
        assert_eq!(motion.frame.pixels, view.pixels);
    }
}
