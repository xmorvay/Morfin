//! Corner toast notification queue and live hotkey rebind capture state machine for native mods.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pengvin_mod::actions::{ActionId, KeyChord, PadChord};
use pengvin_mod::input::{
    MOD_ALT, MOD_CTRL, MOD_SHIFT, PAD_ALL_BUTTONS, VK_BACK, VK_DELETE, VK_ESCAPE,
};
use pengvin_mod::overlay::Overlay;

use super::actions::{ActionRegistry, is_modifier_vk};

const MOD_MASK: u8 = MOD_CTRL | MOD_SHIFT | MOD_ALT;

const MAX_TOASTS: usize = 5;
const DEFAULT_TOAST_MS: u32 = 5_000;
const MIN_TOAST_MS: u32 = 250;
const MAX_TOAST_MS: u32 = 30_000;
const TOAST_FADE_MS: u64 = 500;
const MAX_TOAST_CHARS: usize = 240;

const COL_TOAST_BG: [f32; 4] = [0.08, 0.10, 0.14, 0.92];
const COL_PANEL_BORDER: [f32; 4] = [0.24, 0.28, 0.36, 0.92];
const COL_ACCENT: [f32; 4] = [0.24, 0.68, 0.96, 1.0];
const COL_TEXT_PRIMARY: [f32; 4] = [0.95, 0.96, 0.98, 1.0];

struct ToastEntry {
    text: String,
    duration: Duration,
    expires_at: Instant,
}

/// Host-managed corner toast notification queue rendered via [`Overlay`].
///
/// Holds up to five active entries with smooth fade-out over the final 500 ms.
/// Calling [`Self::has_active`] when empty is a single relaxed atomic load with zero allocations.
pub(crate) struct ToastQueue {
    active_count: AtomicUsize,
    entries: Mutex<VecDeque<ToastEntry>>,
}

impl Default for ToastQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl ToastQueue {
    pub(crate) fn new() -> Self {
        Self {
            active_count: AtomicUsize::new(0),
            entries: Mutex::new(VecDeque::with_capacity(MAX_TOASTS)),
        }
    }

    /// Pushes a toast with duration clamped to 250 ms–30 s (default 5 s when `duration_ms == 0`).
    pub(crate) fn push(&self, text: &str, duration_ms: u32) {
        self.push_at(text, duration_ms, Instant::now());
    }

    /// Deterministic variant of [`Self::push`] accepting an explicit timestamp.
    pub(crate) fn push_at(&self, text: &str, duration_ms: u32, now: Instant) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let message: String = trimmed.chars().take(MAX_TOAST_CHARS).collect();
        let ms = if duration_ms == 0 {
            DEFAULT_TOAST_MS
        } else {
            duration_ms.clamp(MIN_TOAST_MS, MAX_TOAST_MS)
        };
        let duration = Duration::from_millis(u64::from(ms));
        let expires_at = now + duration;

        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        prune_locked(&mut entries, now);
        while entries.len() >= MAX_TOASTS {
            entries.pop_front();
        }
        entries.push_back(ToastEntry {
            text: message,
            duration,
            expires_at,
        });
        self.active_count.store(entries.len(), Ordering::Release);
    }

    /// Returns whether any toast is currently active, pruning expired entries when non-empty.
    pub(crate) fn has_active(&self) -> bool {
        if self.active_count.load(Ordering::Relaxed) == 0 {
            return false;
        }
        self.has_active_at(Instant::now())
    }

    /// Deterministic variant of [`Self::has_active`] accepting an explicit timestamp.
    pub(crate) fn has_active_at(&self, now: Instant) -> bool {
        if self.active_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        prune_locked(&mut entries, now);
        let len = entries.len();
        self.active_count.store(len, Ordering::Release);
        len > 0
    }

    /// Removes expired entries at `now` without rendering.
    #[cfg(test)]
    pub(crate) fn prune_at(&self, now: Instant) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        prune_locked(&mut entries, now);
        self.active_count.store(entries.len(), Ordering::Release);
    }

    /// Renders active toasts in the top-right corner of `surface`.
    pub(crate) fn render(&self, surface: &Overlay) {
        if self.active_count.load(Ordering::Relaxed) == 0 {
            return;
        }
        self.render_at(surface, Instant::now());
    }

    /// Deterministic variant of [`Self::render`] accepting an explicit timestamp.
    pub(crate) fn render_at(&self, surface: &Overlay, now: Instant) {
        if self.active_count.load(Ordering::Acquire) == 0
            || surface.width <= 0.0
            || surface.height <= 0.0
        {
            return;
        }

        let snapshot: Vec<(String, f32)> = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            prune_locked(&mut entries, now);
            self.active_count.store(entries.len(), Ordering::Release);
            entries
                .iter()
                .map(|entry| {
                    let remaining = entry.expires_at.saturating_duration_since(now);
                    let fade_window = entry.duration.min(Duration::from_millis(TOAST_FADE_MS));
                    let alpha = if fade_window.is_zero() {
                        0.0
                    } else if remaining < fade_window {
                        (remaining.as_secs_f32() / fade_window.as_secs_f32()).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    (entry.text.clone(), alpha)
                })
                .collect()
        };

        if snapshot.is_empty() {
            return;
        }

        let s = ui_scale(surface);
        let text_scale = body_text_scale(surface, 0.92);
        let margin = 20.0 * s;
        let gap = 8.0 * s;
        let pad_x = 14.0 * s;
        let pad_y = 9.0 * s;
        let accent_w = 3.5 * s;
        let avail_w = (surface.width - margin * 2.0).max(80.0);
        let max_card_w = (380.0 * s).min(avail_w);
        let min_card_w = (140.0 * s).min(max_card_w);
        let max_text_w = (max_card_w - pad_x * 2.0 - accent_w - 6.0 * s).max(40.0 * s);

        let mut y = margin;
        for (text, alpha) in snapshot {
            if alpha <= 0.001 {
                continue;
            }
            let fitted = truncate_text(surface, &text, text_scale, max_text_w);
            let (tw, th) = surface.measure(&fitted, text_scale);
            let card_w = (tw + pad_x * 2.0 + accent_w + 6.0 * s).clamp(min_card_w, max_card_w);
            let card_h = (th + pad_y * 2.0).max(34.0 * s);
            let x = (surface.width - margin - card_w).max(margin);

            surface.rect(
                x,
                y,
                card_w,
                card_h,
                with_alpha(COL_TOAST_BG, alpha),
                6.0 * s,
            );
            surface.rect(
                x,
                y + 3.0 * s,
                accent_w,
                (card_h - 6.0 * s).max(4.0 * s),
                with_alpha(COL_ACCENT, alpha),
                2.0 * s,
            );
            surface.outline(
                x,
                y,
                card_w,
                card_h,
                with_alpha(COL_PANEL_BORDER, alpha),
                6.0 * s,
                1.0 * s,
            );
            let ty = y + (card_h - th) * 0.5;
            surface.text(
                x + accent_w + pad_x * 0.85,
                ty,
                &fitted,
                text_scale,
                with_alpha(COL_TEXT_PRIMARY, alpha),
                0,
            );
            y += card_h + gap;
        }
    }
}

fn prune_locked(entries: &mut VecDeque<ToastEntry>, now: Instant) {
    entries.retain(|entry| entry.expires_at > now);
}

#[derive(Debug, Clone, Copy)]
struct CaptureState {
    action_id: ActionId,
    wait_pad_release: bool,
    pad_peak: u32,
}

struct CaptureInner {
    active: Option<CaptureState>,
    held_keys: [bool; 256],
    suppressed_keys: [bool; 256],
    suppressed_key_count: usize,
    prev_pad_buttons: u32,
    suppressed_pad: u32,
}

impl Default for CaptureInner {
    fn default() -> Self {
        Self {
            active: None,
            held_keys: [false; 256],
            suppressed_keys: [false; 256],
            suppressed_key_count: 0,
            prev_pad_buttons: 0,
            suppressed_pad: 0,
        }
    }
}

/// Live hotkey rebind capture state machine shared between the input thread and the native
/// Settings → PengVIn → Mods UI.
///
/// Tracks currently held keyboard keys and gamepad buttons across polls so the activating
/// `Enter`/`Space`/`A` press never self-binds, and keeps cancelling/binding keys and buttons
/// suppressed until release so they never leak into the Pause Settings menu.
pub(crate) struct HotkeyCapture {
    active_flag: AtomicBool,
    suppressed_key_count: AtomicUsize,
    dirty: AtomicBool,
    inner: Mutex<CaptureInner>,
}

impl Default for HotkeyCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl HotkeyCapture {
    pub(crate) fn new() -> Self {
        Self {
            active_flag: AtomicBool::new(false),
            suppressed_key_count: AtomicUsize::new(0),
            dirty: AtomicBool::new(false),
            inner: Mutex::new(CaptureInner::default()),
        }
    }

    /// Lock-free check for whether a hotkey rebind capture is currently active.
    pub(crate) fn is_active(&self) -> bool {
        self.active_flag.load(Ordering::Acquire)
    }

    /// Returns the `ActionId` currently being captured, if any.
    pub(crate) fn target(&self) -> Option<ActionId> {
        if !self.is_active() {
            return None;
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .map(|c| c.action_id)
    }

    /// Returns `true` once after a capture finishes or cancels so the native Settings UI can
    /// immediately refresh the hotkey row.
    pub(crate) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    /// Starts capturing a replacement binding for `action_id`.
    ///
    /// Any currently held keyboard keys (`Enter`/`Space`/etc.) are already marked in `held_keys`
    /// so their repeats and release edges cannot self-bind; any currently held gamepad buttons
    /// (`A`/etc.) set `wait_pad_release` until all buttons are released.
    pub(crate) fn start(&self, action_id: ActionId) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let wait_pad_release = inner.prev_pad_buttons != 0;
        inner.active = Some(CaptureState {
            action_id,
            wait_pad_release,
            pad_peak: 0,
        });
        self.active_flag.store(true, Ordering::Release);
    }

    /// Cancels an active capture, suppressing any currently held keys/buttons until released and
    /// flagging the Settings UI as dirty.
    pub(crate) fn cancel(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.active.is_none() {
            return false;
        }
        let pad = inner.prev_pad_buttons;
        self.finish_locked(&mut inner, pad);
        true
    }

    /// Clears all active and held state on runtime shutdown.
    pub(crate) fn reset(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *inner = CaptureInner::default();
        self.active_flag.store(false, Ordering::Release);
        self.suppressed_key_count.store(0, Ordering::Release);
        self.dirty.store(false, Ordering::Release);
    }

    /// Returns whether `vk` must be withheld from the title and Pause Settings (either because
    /// capture is active or because `vk` ended/cancelled capture and has not been released yet).
    pub(crate) fn captures_key(&self, vk: u8) -> bool {
        if self.active_flag.load(Ordering::Acquire) {
            return true;
        }
        if self.suppressed_key_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .suppressed_keys[vk as usize]
    }

    /// Processes a keyboard edge from the input layer.
    ///
    /// Returns `(consumed, now_active)`. When `consumed` is `true`, the caller must withhold `vk`
    /// from the title, Pause Settings, `ActionRegistry`, and mod callbacks.
    pub(crate) fn handle_key(
        &self,
        vk: u8,
        down: bool,
        modifiers: u8,
        actions: &ActionRegistry,
    ) -> (bool, bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = vk as usize;
        let was_down = inner.held_keys[idx];
        inner.held_keys[idx] = down;

        if let Some(capture) = inner.active {
            if !down {
                if inner.suppressed_keys[idx] {
                    inner.suppressed_keys[idx] = false;
                    inner.suppressed_key_count = inner.suppressed_key_count.saturating_sub(1);
                    self.suppressed_key_count
                        .store(inner.suppressed_key_count, Ordering::Release);
                }
                return (true, true);
            }
            if was_down {
                return (true, true);
            }

            if vk == VK_ESCAPE {
                let pad = inner.prev_pad_buttons;
                self.finish_locked(&mut inner, pad);
                return (true, false);
            }
            if vk == VK_BACK || vk == VK_DELETE {
                actions.rebind(capture.action_id, KeyChord::UNBOUND, PadChord::UNBOUND);
                let pad = inner.prev_pad_buttons;
                self.finish_locked(&mut inner, pad);
                return (true, false);
            }
            if vk == 0 || is_modifier_vk(vk) {
                return (true, true);
            }

            let new_key = KeyChord::new(vk, modifiers & MOD_MASK);
            actions.rebind_key(capture.action_id, new_key);
            let pad = inner.prev_pad_buttons;
            self.finish_locked(&mut inner, pad);
            return (true, false);
        }

        if !down {
            if inner.suppressed_keys[idx] {
                inner.suppressed_keys[idx] = false;
                inner.suppressed_key_count = inner.suppressed_key_count.saturating_sub(1);
                self.suppressed_key_count
                    .store(inner.suppressed_key_count, Ordering::Release);
                return (true, false);
            }
            return (false, false);
        }

        (inner.suppressed_keys[idx], false)
    }

    /// Processes a polled gamepad button mask.
    ///
    /// Returns `(suppressed_mask, handled_during_capture, now_active)`.
    pub(crate) fn handle_pad(&self, buttons: u32, actions: &ActionRegistry) -> (u32, bool, bool) {
        let buttons = buttons & PAD_ALL_BUTTONS;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.prev_pad_buttons = buttons;
        inner.suppressed_pad &= buttons;

        if let Some(mut capture) = inner.active {
            if capture.wait_pad_release {
                if buttons == 0 {
                    capture.wait_pad_release = false;
                    inner.active = Some(capture);
                }
                return (buttons, true, true);
            }

            if buttons != 0 && (buttons & capture.pad_peak) == capture.pad_peak {
                capture.pad_peak |= buttons;
                inner.active = Some(capture);
                return (buttons, true, true);
            }

            if capture.pad_peak != 0 {
                let bound = PadChord::new(capture.pad_peak);
                actions.rebind_pad(capture.action_id, bound);
                self.finish_locked(&mut inner, buttons);
                return (buttons, true, false);
            }

            return (0, true, true);
        }

        (inner.suppressed_pad & buttons, false, false)
    }

    fn finish_locked(&self, inner: &mut CaptureInner, suppress_pad: u32) {
        inner.active = None;
        let mut count = 0usize;
        for (held, suppressed) in inner
            .held_keys
            .iter()
            .zip(inner.suppressed_keys.iter_mut())
        {
            if *held {
                *suppressed = true;
            }
            if *suppressed {
                count += 1;
            }
        }
        inner.suppressed_key_count = count;
        inner.suppressed_pad |= suppress_pad;
        self.suppressed_key_count.store(count, Ordering::Release);
        self.active_flag.store(false, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }
}

fn ui_scale(surface: &Overlay) -> f32 {
    let by_h = surface.height / 1080.0;
    let by_w = surface.width / 1920.0;
    by_h.min(by_w).clamp(0.65, 2.5)
}

/// Computes `Overlay::text` scale relative to PengVIn's resolution-aware HUD atlas.
fn body_text_scale(surface: &Overlay, logical: f32) -> f32 {
    let shrink = (surface.height / 1080.0).clamp(0.70, 1.0);
    logical * shrink
}

fn truncate_text(surface: &Overlay, text: &str, scale: f32, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    let (w, _) = surface.measure(text, scale);
    if w <= max_width {
        return text.to_owned();
    }
    let ellipsis = "...";
    let (ew, _) = surface.measure(ellipsis, scale);
    if ew >= max_width {
        return String::new();
    }
    let indices: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let mut lo = 0usize;
    let mut hi = indices.len();
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let byte_end = indices.get(mid).copied().unwrap_or(text.len());
        let candidate = format!("{}{ellipsis}", &text[..byte_end]);
        let (cw, _) = surface.measure(&candidate, scale);
        if cw <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let byte_end = indices.get(lo).copied().unwrap_or(text.len());
    format!("{}{ellipsis}", &text[..byte_end])
}

fn with_alpha(mut color: [f32; 4], alpha: f32) -> [f32; 4] {
    color[3] = (color[3] * alpha).clamp(0.0, 1.0);
    color
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use pengvin_mod::Utf8;
    use pengvin_mod::actions::{ActionDesc, ActionId};
    use pengvin_mod::input::{
        PAD_A, PAD_LEFT_SHOULDER, PAD_RIGHT_SHOULDER, PAD_VIEW, PAD_X, VK_CONTROL, VK_F7, VK_G,
        VK_RETURN, VK_SPACE,
    };
    use pengvin_mod::overlay::MeshVertex;

    use super::*;

    #[derive(Debug, Clone)]
    enum DrawOp {
        Rect,
        Outline,
        Text { text: String, alpha: f32 },
    }

    struct RecordingSurface {
        ops: RefCell<Vec<DrawOp>>,
    }

    impl RecordingSurface {
        fn new() -> Self {
            Self {
                ops: RefCell::new(Vec::new()),
            }
        }

        fn overlay(&self, width: f32, height: f32) -> Overlay {
            Overlay {
                size: size_of::<Overlay>() as u32,
                ctx: (self as *const Self) as usize,
                width,
                height,
                rect: rec_rect,
                outline: rec_outline,
                line: noop_shape,
                text: rec_text,
                measure: rec_measure,
                image: noop_image,
                push_clip: noop_clip,
                pop_clip: noop_pop,
                canvas_create: noop_canvas_create,
                canvas_update: noop_canvas_update,
                canvas_draw: noop_canvas_draw,
                canvas_destroy: noop_canvas_destroy,
                image_add: noop_image,
                image_release: noop_image_release,
                image_load_memory: noop_image_load_mem,
                image_draw_memory: noop_image_draw_mem,
                image_release_memory: noop_image_release_mem,
                canvas_update_rect: noop_canvas_update_rect,
                canvas_draw_add: noop_canvas_draw,
                circle: noop_circle,
                triangle: noop_triangle,
                rect_gradient: noop_rect_gradient,
                draw_mesh: noop_draw_mesh,
            }
        }

        fn texts(&self) -> Vec<String> {
            self.ops
                .borrow()
                .iter()
                .filter_map(|op| match op {
                    DrawOp::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        }

        fn clear(&self) {
            self.ops.borrow_mut().clear();
        }
    }

    unsafe extern "C" fn rec_rect(
        ctx: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
        let rec = unsafe { &*(ctx as *const RecordingSurface) };
        rec.ops.borrow_mut().push(DrawOp::Rect);
    }

    unsafe extern "C" fn rec_outline(
        ctx: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
        let rec = unsafe { &*(ctx as *const RecordingSurface) };
        rec.ops.borrow_mut().push(DrawOp::Outline);
    }

    unsafe extern "C" fn noop_shape(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }

    unsafe extern "C" fn rec_text(
        ctx: usize,
        _: f32,
        _: f32,
        text: Utf8,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        a: f32,
        _: i32,
    ) {
        let rec = unsafe { &*(ctx as *const RecordingSurface) };
        let s = unsafe { text.text(4096) }.unwrap_or("").to_owned();
        rec.ops
            .borrow_mut()
            .push(DrawOp::Text { text: s, alpha: a });
    }

    unsafe extern "C" fn rec_measure(
        _: usize,
        text: Utf8,
        scale: f32,
        w: *mut f32,
        h: *mut f32,
    ) {
        let s = unsafe { text.text(4096) }.unwrap_or("");
        let char_count = s.chars().count() as f32;
        unsafe {
            *w = char_count * 7.5 * scale;
            *h = 15.0 * scale;
        }
    }

    unsafe extern "C" fn noop_clip(_: usize, _: f32, _: f32, _: f32, _: f32) {}
    unsafe extern "C" fn noop_pop(_: usize) {}
    unsafe extern "C" fn noop_image(
        _: usize,
        _: Utf8,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_canvas_create(_: usize, _: u32, _: u32) -> u32 {
        0
    }
    unsafe extern "C" fn noop_canvas_update(
        _: usize,
        _: u32,
        _: *const u8,
        _: usize,
        _: u32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_canvas_draw(
        _: usize,
        _: u32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_canvas_destroy(_: usize, _: u32) {}
    unsafe extern "C" fn noop_image_release(_: usize, _: Utf8) -> i32 {
        0
    }
    unsafe extern "C" fn noop_image_load_mem(
        _: usize,
        _: u64,
        _: *const u8,
        _: usize,
        _: *mut u32,
        _: *mut u32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_image_draw_mem(
        _: usize,
        _: u64,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: i32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_image_release_mem(_: usize, _: u64) -> i32 {
        0
    }
    unsafe extern "C" fn noop_canvas_update_rect(
        _: usize,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: *const u8,
        _: usize,
        _: u32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_circle(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    unsafe extern "C" fn noop_triangle(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    unsafe extern "C" fn noop_rect_gradient(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: *const [f32; 4],
    ) {
    }
    unsafe extern "C" fn noop_draw_mesh(
        _: usize,
        _: u32,
        _: *const MeshVertex,
        _: usize,
        _: *const u32,
        _: usize,
    ) {
    }

    fn register_test_action(
        actions: &ActionRegistry,
        mod_id: &str,
        id: &str,
        label: &str,
        key: KeyChord,
        pad: PadChord,
    ) -> ActionId {
        let desc = ActionDesc {
            size: size_of::<ActionDesc>() as u32,
            id: Utf8::new(id),
            label: Utf8::new(label),
            description: Utf8::new("Test action"),
            default_key: key,
            default_pad: pad,
            consume: true,
            callback: None,
            user: 0,
        };
        unsafe { actions.register(mod_id, &desc) }
    }

    #[test]
    fn toast_queue_caps_at_five_and_expires_entries() {
        let queue = ToastQueue::new();
        let rec = RecordingSurface::new();
        let overlay = rec.overlay(1920.0, 1080.0);
        let t0 = Instant::now();

        assert!(!queue.has_active_at(t0));
        queue.render_at(&overlay, t0);
        assert!(rec.ops.borrow().is_empty());

        for i in 1..=6 {
            queue.push_at(&format!("Toast {i}"), 0, t0);
        }
        assert!(queue.has_active_at(t0));
        queue.render_at(&overlay, t0);
        let texts = rec.texts();
        assert_eq!(texts.len(), 5);
        assert!(!texts.iter().any(|t| t == "Toast 1"));
        assert!(texts.iter().any(|t| t == "Toast 2"));
        assert!(texts.iter().any(|t| t == "Toast 6"));

        rec.clear();
        queue.render_at(&overlay, t0 + Duration::from_millis(4_750));
        let fade_alphas: Vec<f32> = rec
            .ops
            .borrow()
            .iter()
            .filter_map(|op| match op {
                DrawOp::Text { alpha, .. } => Some(*alpha),
                _ => None,
            })
            .collect();
        assert_eq!(fade_alphas.len(), 5);
        assert!(fade_alphas.iter().all(|&a| a > 0.45 && a < 0.55));

        let t_expired = t0 + Duration::from_millis(5_000);
        assert!(!queue.has_active_at(t_expired));
        rec.clear();
        queue.render_at(&overlay, t_expired);
        assert!(rec.ops.borrow().is_empty());

        let t1 = t_expired + Duration::from_millis(10);
        queue.push_at("Short", 50, t1);
        assert!(queue.has_active_at(t1 + Duration::from_millis(249)));
        assert!(!queue.has_active_at(t1 + Duration::from_millis(250)));

        queue.push_at("Long", 120_000, t1);
        assert!(queue.has_active_at(t1 + Duration::from_millis(29_999)));
        queue.prune_at(t1 + Duration::from_millis(30_000));
        assert!(!queue.has_active_at(t1 + Duration::from_millis(30_000)));
    }

    #[test]
    fn hotkey_capture_keyboard_cancel_clear_bind_and_release_suppression() {
        let tmp = tempfile::tempdir().unwrap();
        let actions = ActionRegistry::new(tmp.path());
        let id = register_test_action(
            &actions,
            "alpha",
            "boost",
            "Turbo Boost",
            KeyChord::key(VK_F7),
            PadChord::new(PAD_X),
        );
        actions.seal_registration();

        let cap = HotkeyCapture::new();
        assert!(!cap.is_active());
        assert_eq!(cap.target(), None);
        assert!(!cap.take_dirty());

        // Enter held when activating row -> repeat and release must NOT self-bind.
        assert_eq!(cap.handle_key(VK_RETURN, true, 0, &actions), (false, false));
        cap.start(id);
        assert!(cap.is_active());
        assert_eq!(cap.target(), Some(id));
        assert_eq!(cap.handle_key(VK_RETURN, true, 0, &actions), (true, true));
        assert_eq!(cap.handle_key(VK_RETURN, false, 0, &actions), (true, true));
        assert!(cap.is_active());

        // Esc cancels capture without changing bindings, sets dirty once, and stays suppressed until release.
        assert_eq!(cap.handle_key(VK_ESCAPE, true, 0, &actions), (true, false));
        assert!(!cap.is_active());
        assert!(cap.take_dirty());
        assert!(!cap.take_dirty());
        assert!(cap.captures_key(VK_ESCAPE));
        assert_eq!(cap.handle_key(VK_ESCAPE, true, 0, &actions), (true, false));
        assert_eq!(cap.handle_key(VK_ESCAPE, false, 0, &actions), (true, false));
        assert!(!cap.captures_key(VK_ESCAPE));
        assert_eq!(actions.snapshot()[0].key, KeyChord::key(VK_F7));
        assert_eq!(actions.snapshot()[0].pad, PadChord::new(PAD_X));

        // Space held when activating row -> ignored until release; Ctrl+G binds key and keeps pad.
        assert_eq!(cap.handle_key(VK_SPACE, true, 0, &actions), (false, false));
        cap.start(id);
        assert_eq!(cap.handle_key(VK_SPACE, true, 0, &actions), (true, true));
        assert_eq!(cap.handle_key(VK_SPACE, false, 0, &actions), (true, true));
        assert_eq!(
            cap.handle_key(VK_CONTROL, true, MOD_CTRL, &actions),
            (true, true)
        );
        assert!(cap.is_active(), "modifier-only press must keep capturing");
        assert_eq!(
            cap.handle_key(VK_G, true, MOD_CTRL, &actions),
            (true, false)
        );
        assert!(!cap.is_active());
        assert!(cap.take_dirty());
        assert!(cap.captures_key(VK_G));
        assert!(cap.captures_key(VK_CONTROL));
        assert_eq!(actions.snapshot()[0].key, KeyChord::new(VK_G, MOD_CTRL));
        assert_eq!(actions.snapshot()[0].pad, PadChord::new(PAD_X));
        assert_eq!(cap.handle_key(VK_G, false, MOD_CTRL, &actions), (true, false));
        assert_eq!(cap.handle_key(VK_CONTROL, false, 0, &actions), (true, false));
        assert!(!cap.captures_key(VK_G));
        assert!(!cap.captures_key(VK_CONTROL));

        // Backspace and Delete both clear key and pad chords to Unbound and stay suppressed until release.
        for clear_vk in [VK_BACK, VK_DELETE] {
            actions.rebind(id, KeyChord::key(VK_F7), PadChord::new(PAD_X));
            cap.start(id);
            assert_eq!(cap.handle_key(clear_vk, true, 0, &actions), (true, false));
            assert!(!cap.is_active());
            assert!(cap.take_dirty());
            assert!(cap.captures_key(clear_vk));
            assert_eq!(actions.snapshot()[0].key, KeyChord::UNBOUND);
            assert_eq!(actions.snapshot()[0].pad, PadChord::UNBOUND);
            assert_eq!(cap.handle_key(clear_vk, false, 0, &actions), (true, false));
            assert!(!cap.captures_key(clear_vk));
        }
    }

    #[test]
    fn hotkey_capture_gamepad_waits_for_a_release_commits_peak_and_suppresses_remaining() {
        let tmp = tempfile::tempdir().unwrap();
        let actions = ActionRegistry::new(tmp.path());
        let id = register_test_action(
            &actions,
            "alpha",
            "boost",
            "Turbo Boost",
            KeyChord::key(VK_F7),
            PadChord::UNBOUND,
        );
        actions.seal_registration();

        let cap = HotkeyCapture::new();

        // Pad A is currently held when activating the row.
        assert_eq!(cap.handle_pad(PAD_A, &actions), (0, false, false));
        cap.start(id);
        assert!(cap.is_active());

        // Held A must not self-bind.
        assert_eq!(cap.handle_pad(PAD_A, &actions), (PAD_A, true, true));
        assert!(cap.is_active());
        assert_eq!(cap.handle_pad(0, &actions), (0, true, true));
        assert!(cap.is_active());

        // Build peak chord LB + RB + View, then release View while LB + RB stay held.
        assert_eq!(
            cap.handle_pad(PAD_LEFT_SHOULDER, &actions),
            (PAD_LEFT_SHOULDER, true, true)
        );
        assert_eq!(
            cap.handle_pad(PAD_LEFT_SHOULDER | PAD_RIGHT_SHOULDER, &actions),
            (PAD_LEFT_SHOULDER | PAD_RIGHT_SHOULDER, true, true)
        );
        let peak = PAD_LEFT_SHOULDER | PAD_RIGHT_SHOULDER | PAD_VIEW;
        assert_eq!(cap.handle_pad(peak, &actions), (peak, true, true));
        assert!(cap.is_active());

        // Releasing View commits the peak chord and suppresses still-held LB + RB until released.
        let remaining = PAD_LEFT_SHOULDER | PAD_RIGHT_SHOULDER;
        assert_eq!(cap.handle_pad(remaining, &actions), (remaining, true, false));
        assert!(!cap.is_active());
        assert!(cap.take_dirty());
        assert_eq!(actions.snapshot()[0].key, KeyChord::key(VK_F7));
        assert_eq!(actions.snapshot()[0].pad, PadChord::new(peak));

        // Remaining held buttons stay suppressed until released.
        assert_eq!(cap.handle_pad(remaining, &actions), (remaining, false, false));
        assert_eq!(
            cap.handle_pad(PAD_LEFT_SHOULDER, &actions),
            (PAD_LEFT_SHOULDER, false, false)
        );
        assert_eq!(cap.handle_pad(0, &actions), (0, false, false));
        assert_eq!(cap.handle_pad(PAD_LEFT_SHOULDER, &actions), (0, false, false));
    }
}
