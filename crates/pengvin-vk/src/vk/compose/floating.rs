use super::*;
use std::sync::Arc;

pub struct Element {
    pub key: (u32, u32),
    pub center: [f32; 2],
    pub size: [f32; 2],
}

pub struct Layout {
    pub canvas: [f32; 2],
    pub image: VkImage,
    pub elements: Vec<Element>,
}

// Present runs behind the title. Look up both endpoints by the frame number
// submitted with the planes, never by the latest draw call.
const SLOTS: usize = 6;
static HISTORY: Mutex<[Option<(u64, Arc<Layout>)>; SLOTS]> = Mutex::new([const { None }; SLOTS]);

pub fn publish(frame: u64, mut layout: Layout) {
    layout.elements.sort_unstable_by_key(|e| e.key);
    HISTORY.lock().unwrap()[frame as usize % SLOTS] = Some((frame, Arc::new(layout)));
}

pub(super) fn motion(
    frame: u64,
    image: VkImage,
    placed: &Placed,
    extent: VkExtent2D,
) -> Option<Motion> {
    let history = HISTORY.lock().unwrap();
    let get = |n: u64| {
        let (tag, layout) = history[n as usize % SLOTS].as_ref()?;
        (*tag == n).then(|| Arc::clone(layout))
    };
    let (previous, current) = (get(frame.checked_sub(1)?)?, get(frame)?);
    drop(history);
    if current.image != image {
        return None;
    }
    Motion::between(&previous, &current, placed, extent)
}

impl Layout {
    // Identical sprites and untextured rows can share a key. Match each
    // occurrence to its closest counterpart in both directions so an icon
    // that just appeared cannot steal the match of a stationary neighbour.
    fn nearest(&self, element: &Element) -> Option<&Element> {
        let start = self.elements.partition_point(|e| e.key < element.key);
        let distance = |e: &Element| {
            let dx = e.center[0] - element.center[0];
            let dy = e.center[1] - element.center[1];
            dx * dx + dy * dy
        };
        self.elements[start..]
            .iter()
            .take_while(|e| e.key == element.key)
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
    }
}

#[derive(Clone, Copy)]
struct Rect(i32, i32, i32, i32);

impl Rect {
    fn valid(self) -> bool {
        self.0 < self.2 && self.1 < self.3
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let r = Self(
            self.0.max(other.0),
            self.1.max(other.1),
            self.2.min(other.2),
            self.3.min(other.3),
        );
        r.valid().then_some(r)
    }

    fn scissor(self) -> VkRect2D {
        VkRect2D {
            offset: VkOffset2D {
                x: self.0,
                y: self.1,
            },
            extent: VkExtent2D {
                width: (self.2 - self.0) as u32,
                height: (self.3 - self.1) as u32,
            },
        }
    }
}

pub(super) struct Motion {
    screen: Rect,
    fixed: Vec<Rect>,
    moving: Vec<(Rect, [f32; 2])>,
}

impl Motion {
    fn between(
        previous: &Layout,
        current: &Layout,
        placed: &Placed,
        extent: VkExtent2D,
    ) -> Option<Self> {
        if current.canvas != previous.canvas
            || !current.canvas.into_iter().all(|n| n.is_finite() && n > 0.0)
        {
            return None;
        }
        let v = placed.viewport;
        let [u0, v0, u1, v1] = placed.uv;
        if u1 <= u0 || v1 <= v0 {
            return None;
        }
        let w = v.width / (u1 - u0);
        let h = v.height / (v1 - v0);
        let [cw, ch] = current.canvas;
        let sx = w / cw;
        let sy = h / ch;
        let left = v.x - u0 * w;
        let top = v.y - v0 * h;
        let screen = Rect(0, 0, extent.width as i32, extent.height as i32);
        let mut boxes = Vec::new();
        for element in &current.elements {
            let [x, y] = element.center;
            let [width, height] = element.size;
            if !x.is_finite() || !y.is_finite() || !(width > 0.0 && height > 0.0) {
                continue;
            }
            // Large panels and full-screen effects are not floating widgets.
            if width * height > cw * ch / 20.0 {
                continue;
            }
            let x0 = left + (x - width * 0.5) * sx;
            let y0 = top + (y - height * 0.5) * sy;
            let bounds = Rect(
                x0.floor() as i32,
                y0.floor() as i32,
                (x0 + width * sx).ceil() as i32,
                (y0 + height * sy).ceil() as i32,
            );
            let Some(rect) = bounds.intersect(screen) else {
                continue;
            };
            let delta = previous
                .nearest(element)
                .filter(|old| {
                    current
                        .nearest(old)
                        .is_some_and(|e| std::ptr::eq(e, element))
                })
                .filter(|old| {
                    (old.size[0] - width).abs() * sx <= 2.0
                        && (old.size[1] - height).abs() * sy <= 2.0
                })
                .map(|old| [(old.center[0] - x) * sx, (old.center[1] - y) * sy])
                .filter(|[dx, dy]| {
                    dx.abs() <= w * 0.25
                        && dy.abs() <= h * 0.25
                        && (dx.abs() >= 0.01 || dy.abs() >= 0.01)
                });
            boxes.push((rect, delta));
        }
        let mut motion = Self {
            screen,
            fixed: vec![screen],
            moving: Vec::new(),
        };
        let mut rest = Vec::new();
        let mut candidates = 0;
        for &(bounds, delta) in &boxes {
            let Some(offset) = delta else { continue };
            candidates += 1;
            // Keep the draw count bounded on exceptionally dense HUDs.
            if candidates > 64 {
                return None;
            }
            // A flattened plane cannot separate two overlapping widgets that
            // moved differently. Leave those pixels in the ordinary UI.
            if boxes
                .iter()
                .any(|&(r, d)| d != delta && r.intersect(bounds).is_some())
            {
                continue;
            }
            // Remove each moving region exactly once, including where two
            // widgets moving together share translucent pixels.
            for rect in motion.fixed.drain(..) {
                let Some(cut) = rect.intersect(bounds) else {
                    rest.push(rect);
                    continue;
                };
                motion.moving.push((cut, offset));
                rest.extend(
                    [
                        Rect(rect.0, rect.1, rect.2, cut.1),
                        Rect(rect.0, cut.3, rect.2, rect.3),
                        Rect(rect.0, cut.1, cut.0, cut.3),
                        Rect(cut.2, cut.1, rect.2, cut.3),
                    ]
                    .into_iter()
                    .filter(|r| r.valid()),
                );
            }
            std::mem::swap(&mut rest, &mut motion.fixed);
            if motion.fixed.len() + motion.moving.len() > 256 {
                return None;
            }
        }
        (!motion.moving.is_empty()).then_some(motion)
    }

    pub(super) fn draw(
        &self,
        composer: &Composer,
        cmd: VkCommandBuffer,
        onto: usize,
        plane: &Plane,
        placed: &Placed,
        remaining: f32,
    ) {
        let scissor =
            |r: Rect| unsafe { (composer.ctx.dev.cmd_set_scissor)(cmd, 0, 1, &r.scissor()) };
        for &rect in &self.fixed {
            scissor(rect);
            composer.draw_plane(cmd, onto, true, plane, placed);
        }
        for &(r, delta) in &self.moving {
            let shift = delta.map(|d| d * remaining);
            let [dx, dy] = shift.map(|d| d.round() as i32);
            let Some(dest) = Rect(r.0 + dx, r.1 + dy, r.2 + dx, r.3 + dy).intersect(self.screen)
            else {
                continue;
            };
            let mut shifted = *placed;
            shifted.viewport.x += shift[0];
            shifted.viewport.y += shift[1];
            scissor(dest);
            composer.draw_plane(cmd, onto, true, plane, &shifted);
        }
        scissor(self.screen);
    }
}
