//! ABI v1.2 `input_ext` table: per-key title blocking, synthetic key edges, typed text and pad
//! buttons as `on_key` edges.

use std::time::Instant;

use pengvin_mod::ext::InputExtApi;
use pengvin_mod::input::{
    MOD_ALT, MOD_CTRL, MOD_SHIFT, PAD_A, PAD_B, PAD_DPAD_DOWN, PAD_DPAD_LEFT, PAD_DPAD_RIGHT,
    PAD_DPAD_UP, PAD_LEFT_SHOULDER, PAD_LEFT_THUMB, PAD_MENU, PAD_RIGHT_SHOULDER, PAD_RIGHT_THUMB,
    PAD_VIEW, PAD_X, PAD_Y, VK_GAMEPAD_A, VK_GAMEPAD_B, VK_GAMEPAD_DPAD_DOWN, VK_GAMEPAD_DPAD_LEFT,
    VK_GAMEPAD_DPAD_RIGHT, VK_GAMEPAD_DPAD_UP, VK_GAMEPAD_LEFT_SHOULDER,
    VK_GAMEPAD_LEFT_THUMBSTICK_BUTTON, VK_GAMEPAD_LEFT_TRIGGER, VK_GAMEPAD_MENU,
    VK_GAMEPAD_RIGHT_SHOULDER, VK_GAMEPAD_RIGHT_THUMBSTICK_BUTTON, VK_GAMEPAD_RIGHT_TRIGGER,
    VK_GAMEPAD_VIEW, VK_GAMEPAD_X, VK_GAMEPAD_Y,
};

use super::{KEY_REPEAT_DELAY, KEY_REPEAT_INTERVAL, ModContext, ModRuntime, input};

/// Pad mask bit asking the host to zero the left trigger (buttons use bits 0-13).
pub const PAD_MASK_LEFT_TRIGGER: u32 = 1 << 14;
/// Pad mask bit asking the host to zero the right trigger.
pub const PAD_MASK_RIGHT_TRIGGER: u32 = 1 << 15;
const TRIGGER_THRESHOLD: f32 = 0.5;

const PAD_KEYS: [(u32, u8); 16] = [
    (PAD_MENU, VK_GAMEPAD_MENU),
    (PAD_VIEW, VK_GAMEPAD_VIEW),
    (PAD_A, VK_GAMEPAD_A),
    (PAD_B, VK_GAMEPAD_B),
    (PAD_X, VK_GAMEPAD_X),
    (PAD_Y, VK_GAMEPAD_Y),
    (PAD_DPAD_UP, VK_GAMEPAD_DPAD_UP),
    (PAD_DPAD_DOWN, VK_GAMEPAD_DPAD_DOWN),
    (PAD_DPAD_LEFT, VK_GAMEPAD_DPAD_LEFT),
    (PAD_DPAD_RIGHT, VK_GAMEPAD_DPAD_RIGHT),
    (PAD_LEFT_SHOULDER, VK_GAMEPAD_LEFT_SHOULDER),
    (PAD_RIGHT_SHOULDER, VK_GAMEPAD_RIGHT_SHOULDER),
    (PAD_LEFT_THUMB, VK_GAMEPAD_LEFT_THUMBSTICK_BUTTON),
    (PAD_RIGHT_THUMB, VK_GAMEPAD_RIGHT_THUMBSTICK_BUTTON),
    (PAD_MASK_LEFT_TRIGGER, VK_GAMEPAD_LEFT_TRIGGER),
    (PAD_MASK_RIGHT_TRIGGER, VK_GAMEPAD_RIGHT_TRIGGER),
];

/// Buttons plus the trigger bits for triggers past the threshold.
fn pad_mask(buttons: u32, left: f32, right: f32) -> u32 {
    let mut mask = buttons & PAD_KEYS.iter().fold(0, |all, &(bit, _)| all | bit);
    if left >= TRIGGER_THRESHOLD {
        mask |= PAD_MASK_LEFT_TRIGGER;
    }
    if right >= TRIGGER_THRESHOLD {
        mask |= PAD_MASK_RIGHT_TRIGGER;
    }
    mask
}

/// One mod's pad-key edge state.
#[derive(Default)]
pub(crate) struct PadKeys {
    held: u32,
    last_at: [Option<Instant>; 16],
    repeats: [u16; 16],
    consumed: u32,
}

/// A pad-key edge: `(mask bit, vk, down, repeats)`.
type PadEdge = (u32, u8, bool, u16);

impl PadKeys {
    /// Releases, then presses and due repeats, for the pad now showing `mask`.
    fn edges(&mut self, mask: u32, now: Instant) -> Vec<PadEdge> {
        let mut edges = Vec::new();
        for (i, &(bit, vk)) in PAD_KEYS.iter().enumerate() {
            if self.held & bit != 0 && mask & bit == 0 {
                self.last_at[i] = None;
                self.repeats[i] = 0;
                edges.push((bit, vk, false, 0));
            }
        }
        for (i, &(bit, vk)) in PAD_KEYS.iter().enumerate() {
            if mask & bit == 0 {
                continue;
            }
            if self.held & bit == 0 {
                self.last_at[i] = Some(now);
                self.repeats[i] = 0;
                edges.push((bit, vk, true, 0));
            } else if let Some(at) = self.last_at[i] {
                let wait = if self.repeats[i] == 0 {
                    KEY_REPEAT_DELAY
                } else {
                    KEY_REPEAT_INTERVAL
                };
                if now.duration_since(at) >= wait {
                    self.repeats[i] = self.repeats[i].saturating_add(1);
                    self.last_at[i] = Some(now);
                    edges.push((bit, vk, true, self.repeats[i]));
                }
            }
        }
        self.held = mask;
        edges
    }

    /// A consumed press keeps its button from the title until release.
    fn settle(&mut self, bit: u32, down: bool, taken: bool) {
        if !down {
            self.consumed &= !bit;
        } else if taken {
            self.consumed |= bit;
        }
    }
}

impl ModRuntime {
    /// Feeds the merged pad to mods that took pad keys; returns the bits their `on_key` consumed.
    pub(super) fn dispatch_pad_keys(
        &self,
        buttons: u32,
        left: f32,
        right: f32,
        now: Instant,
    ) -> u32 {
        let mask = pad_mask(buttons, left, right);
        let mut consumed = 0;
        for m in &self.loaded {
            let Some(on_key) = m.callbacks.on_key else {
                continue;
            };
            let edges = match m.ctx.input.pad_keys().as_mut() {
                Some(keys) => keys.edges(if self.owns_input(m) { mask } else { 0 }, now),
                None => continue,
            };
            for (bit, vk, down, repeats) in edges {
                // SAFETY: `user` is mod-owned and valid until `shutdown`.
                let taken = unsafe { on_key(m.callbacks.user, vk, down, repeats, 0) };
                if let Some(keys) = m.ctx.input.pad_keys().as_mut() {
                    keys.settle(bit, down, taken);
                }
            }
            consumed |= m
                .ctx
                .input
                .pad_keys()
                .as_ref()
                .map_or(0, |keys| keys.consumed);
        }
        consumed
    }

    /// Queues the character a pressed key types for mods that want text.
    pub(super) fn type_key(&self, vk: u8, modifiers: u8) {
        if !self.input_state.wants_text() || modifiers & (MOD_CTRL | MOD_ALT) == MOD_CTRL {
            return;
        }
        if let Some(c) =
            pengvin_win32::window::key_text(vk, modifiers & MOD_SHIFT != 0).filter(|&c| typeable(c))
        {
            self.input_state.push_char(c);
        }
    }
}

/// Printable characters plus the editing controls WM_CHAR carries.
fn typeable(c: char) -> bool {
    !c.is_control() || matches!(c, '\u{8}' | '\t' | '\r')
}

/// `ctx` is the mod's pinned `ModContext`.
pub(super) fn api(ctx: usize) -> InputExtApi {
    InputExtApi {
        ctx,
        block_key: block_key_ffi,
        inject_key: inject_key_ffi,
        set_want_text: set_want_text_ffi,
        drain_typed: drain_typed_ffi,
        focus_held: focus_held_ffi,
        set_pad_keys: set_pad_keys_ffi,
    }
}

/// # Safety
/// `ctx` is 0 or a live pinned `ModContext`.
unsafe fn client<'a>(ctx: usize) -> Option<&'a input::Client> {
    // SAFETY: the caller's contract.
    (ctx != 0)
        .then(|| unsafe { &(*(ctx as *const ModContext)).input })
        .filter(|c| !c.is_closed())
}

unsafe extern "C" fn block_key_ffi(ctx: usize, vk: u8) {
    // SAFETY: the host passes the pinned `ModContext` as `ctx`.
    if let Some(c) = unsafe { client(ctx) } {
        c.state().block_key(vk);
    }
}

unsafe extern "C" fn inject_key_ffi(ctx: usize, vk: u8, down: bool) -> bool {
    // SAFETY: as in `block_key_ffi`.
    unsafe { client(ctx) }.is_some_and(|c| c.state().inject_key(vk, down))
}

unsafe extern "C" fn set_want_text_ffi(ctx: usize, want: bool) {
    // SAFETY: as in `block_key_ffi`.
    if let Some(c) = unsafe { client(ctx) } {
        c.state().set_want_text(c.owner_id(), want);
    }
}

unsafe extern "C" fn drain_typed_ffi(ctx: usize, out: *mut u32, cap: usize) -> usize {
    if out.is_null() || !out.is_aligned() || cap == 0 {
        return 0;
    }
    // SAFETY: as in `block_key_ffi`.
    let Some(c) = (unsafe { client(ctx) }) else {
        return 0;
    };
    // SAFETY: the caller lends `cap` writable `u32`s at `out`, checked non-null and aligned.
    let out = unsafe { std::slice::from_raw_parts_mut(out, cap) };
    c.state().drain_typed(c.owner_id(), out)
}

unsafe extern "C" fn focus_held_ffi(ctx: usize) -> bool {
    // SAFETY: as in `block_key_ffi`.
    unsafe { client(ctx) }.is_some_and(|c| c.state().focus_owner() != 0)
}

unsafe extern "C" fn set_pad_keys_ffi(ctx: usize, on: bool) {
    // SAFETY: as in `block_key_ffi`.
    if let Some(c) = unsafe { client(ctx) } {
        let mut keys = c.pad_keys();
        if on {
            keys.get_or_insert_with(PadKeys::default);
        } else {
            *keys = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use pengvin_mod::input::VK_A;
    use pengvin_mod::{HostApi, ModCallbacks};

    use super::super::{HostServices, InitEnv};
    use super::*;

    #[test]
    fn blocked_keys_lapse_after_an_unrenewed_tick() {
        let state = input::InputState::new();
        assert!(!state.blocks_key(VK_A));
        state.block_key(VK_A);
        state.block_key(255);
        assert!(state.blocks_key(VK_A) && state.blocks_key(255) && !state.blocks_key(VK_A + 1));
        state.end_tick();
        assert!(
            state.blocks_key(VK_A),
            "held through the tick it was asked in"
        );
        state.end_tick();
        assert!(!state.blocks_key(VK_A) && !state.blocks_key(255));
        state.block_key(VK_A);
        state.clear();
        assert!(!state.blocks_key(VK_A));
    }

    #[test]
    fn injected_keys_queue_in_order_and_refuse_when_full() {
        let state = input::InputState::new();
        assert!(state.inject_key(VK_A, true));
        assert!(state.inject_key(VK_A, false));
        assert_eq!(
            state.drain_injected_keys(),
            vec![(VK_A, true), (VK_A, false)]
        );
        assert!(state.drain_injected_keys().is_empty());
        let mut sent = 0;
        while state.inject_key(VK_A, true) {
            sent += 1;
        }
        assert_eq!(sent, 256);
        assert_eq!(state.drain_injected_keys().len(), 256);
        assert!(state.inject_key(VK_A, true));
    }

    #[test]
    fn typed_text_reaches_only_mods_that_want_it() {
        let state = input::InputState::new();
        let (a, b) = (state.client(1), state.client(2));
        state.push_char('x');
        assert!(!state.wants_text());

        state.set_want_text(a.owner_id(), true);
        assert!(state.wants_text());
        for c in "hé😀".chars() {
            state.push_char(c);
        }
        let mut out = [0u32; 2];
        assert_eq!(state.drain_typed(1, &mut out), 2);
        assert_eq!(out, ['h' as u32, 'é' as u32]);
        assert_eq!(state.drain_typed(1, &mut out), 1);
        assert_eq!(out[0], '😀' as u32);
        assert_eq!(state.drain_typed(1, &mut out), 0);
        assert_eq!(state.drain_typed(2, &mut out), 0);

        // Another mod's focus shuts the others out.
        state.set_want_text(b.owner_id(), true);
        assert!(b.focus(true));
        state.push_char('q');
        assert_eq!(state.drain_typed(1, &mut out), 0);
        assert_eq!(state.drain_typed(2, &mut out), 1);
        assert!(b.focus(false));

        // Turning it off drops what was queued; closing a mod does too.
        state.push_char('z');
        state.set_want_text(a.owner_id(), false);
        assert_eq!(state.drain_typed(1, &mut out), 0);
        b.close();
        assert!(!state.wants_text());

        // A full queue keeps the newest characters.
        state.set_want_text(1, true);
        for i in 0..300u32 {
            state.push_char(char::from_u32('a' as u32 + i % 26).unwrap());
        }
        let mut all = [0u32; 400];
        assert_eq!(state.drain_typed(1, &mut all), 256);
        assert_eq!(all[255], 'a' as u32 + 299 % 26);
    }

    #[test]
    fn typeable_keeps_printables_and_editing_controls() {
        assert!(typeable('a') && typeable(' ') && typeable('\u{8}') && typeable('\r'));
        assert!(!typeable('\u{1b}') && !typeable('\u{7f}') && !typeable('\u{1}'));
    }

    #[test]
    fn pad_edges_press_repeat_release_and_trigger_threshold() {
        let mut keys = PadKeys::default();
        let t0 = Instant::now();
        assert_eq!(
            keys.edges(pad_mask(PAD_A, 0.49, 0.0), t0),
            vec![(PAD_A, VK_GAMEPAD_A, true, 0)]
        );
        // Unknown bits are ignored.
        assert!(
            keys.edges(pad_mask(PAD_A | 1 << 20, 0.0, 0.0), t0)
                .is_empty()
        );
        let at = |ms| t0 + Duration::from_millis(ms);
        assert!(keys.edges(PAD_A, at(399)).is_empty());
        assert_eq!(
            keys.edges(PAD_A, at(400)),
            vec![(PAD_A, VK_GAMEPAD_A, true, 1)]
        );
        assert!(keys.edges(PAD_A, at(459)).is_empty());
        assert_eq!(
            keys.edges(PAD_A, at(460)),
            vec![(PAD_A, VK_GAMEPAD_A, true, 2)]
        );

        let both = pad_mask(0, 0.5, 1.0);
        assert_eq!(
            keys.edges(both, at(461)),
            vec![
                (PAD_A, VK_GAMEPAD_A, false, 0),
                (PAD_MASK_LEFT_TRIGGER, VK_GAMEPAD_LEFT_TRIGGER, true, 0),
                (PAD_MASK_RIGHT_TRIGGER, VK_GAMEPAD_RIGHT_TRIGGER, true, 0),
            ]
        );
        assert_eq!(
            keys.edges(pad_mask(0, 0.2, 1.0), at(462)),
            vec![(PAD_MASK_LEFT_TRIGGER, VK_GAMEPAD_LEFT_TRIGGER, false, 0)]
        );

        keys.settle(PAD_MASK_RIGHT_TRIGGER, true, true);
        keys.settle(PAD_A, true, false);
        assert_eq!(keys.consumed, PAD_MASK_RIGHT_TRIGGER);
        keys.settle(PAD_MASK_RIGHT_TRIGGER, false, false);
        assert_eq!(keys.consumed, 0);
    }

    struct Seen {
        on: bool,
        edges: Mutex<Vec<(u8, bool, u16)>>,
    }

    static SEEN: [Seen; 2] = [
        Seen {
            on: true,
            edges: Mutex::new(Vec::new()),
        },
        Seen {
            on: false,
            edges: Mutex::new(Vec::new()),
        },
    ];

    unsafe extern "C" fn on_key(user: usize, vk: u8, down: bool, repeats: u16, _mods: u8) -> bool {
        SEEN[user].edges.lock().unwrap().push((vk, down, repeats));
        vk == VK_GAMEPAD_A
    }

    unsafe extern "C" fn entry(host: *const HostApi, callbacks: *mut ModCallbacks) -> bool {
        // SAFETY: the host hands live tables for the call.
        let (api, cb) = unsafe { (&*host, &mut *callbacks) };
        // SAFETY: `mod_id` is pinned for the mod's lifetime.
        let user = usize::from(unsafe { api.mod_id.text(64) } == Some("plain"));
        // SAFETY: `ctx` is the mod's pinned context.
        unsafe { (api.input_ext.set_pad_keys)(api.input_ext.ctx, SEEN[user].on) };
        cb.user = user;
        cb.on_key = Some(on_key);
        true
    }

    #[test]
    fn pad_keys_reach_only_mods_that_opt_in_and_consume_from_the_title() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = InitEnv::new(
            dir.path(),
            0x10000,
            0x1000,
            0,
            HostServices::noop(),
            input::InputState::new(),
        );
        let opted = env
            .init_with_entry("opted", &dir.path().join("opted"), entry, None)
            .unwrap();
        let plain = env
            .init_with_entry("plain", &dir.path().join("plain"), entry, None)
            .unwrap();
        let runtime = env
            .finish(
                Vec::new(),
                vec![opted, plain],
                Vec::new(),
                false,
                |_| Ok(()),
            )
            .unwrap();

        let t0 = Instant::now();
        let mask = runtime.dispatch_pad_keys(PAD_A | PAD_B, 0.0, 0.9, t0);
        assert_eq!(mask, PAD_A, "A was taken, B and the trigger were not");
        let mask = runtime.dispatch_pad_keys(PAD_A, 0.0, 0.0, t0 + KEY_REPEAT_DELAY);
        assert_eq!(mask, PAD_A);
        assert_eq!(
            runtime.dispatch_pad_keys(0, 0.0, 0.0, t0 + KEY_REPEAT_DELAY),
            0
        );
        assert_eq!(
            *SEEN[0].edges.lock().unwrap(),
            vec![
                (VK_GAMEPAD_A, true, 0),
                (VK_GAMEPAD_B, true, 0),
                (VK_GAMEPAD_RIGHT_TRIGGER, true, 0),
                (VK_GAMEPAD_B, false, 0),
                (VK_GAMEPAD_RIGHT_TRIGGER, false, 0),
                (VK_GAMEPAD_A, true, 1),
                (VK_GAMEPAD_A, false, 0),
            ]
        );
        assert!(SEEN[1].edges.lock().unwrap().is_empty());

        // Turning it off stops the edges.
        let ctx = std::ptr::from_ref(&*runtime.loaded[0].ctx) as usize;
        // SAFETY: `ctx` is the loaded mod's pinned context.
        unsafe { set_pad_keys_ffi(ctx, false) };
        assert_eq!(runtime.dispatch_pad_keys(PAD_A, 0.0, 0.0, t0), 0);
        assert_eq!(SEEN[0].edges.lock().unwrap().len(), 7);

        // The table's calls reach the shared state.
        unsafe {
            block_key_ffi(ctx, VK_A);
            assert!(runtime.captures(VK_A));
            assert!(inject_key_ffi(ctx, VK_A, true));
            assert_eq!(
                runtime.input_state.drain_injected_keys(),
                vec![(VK_A, true)]
            );
            assert!(!focus_held_ffi(ctx));
            assert!(runtime.loaded[1].ctx.input.focus(true));
            assert!(focus_held_ffi(ctx));
            set_want_text_ffi(ctx, true);
            runtime
                .input_state
                .focus(runtime.loaded[1].ctx.input.owner_id(), false);
            runtime.input_state.push_char('k');
            let mut out = [0u32; 4];
            assert_eq!(drain_typed_ffi(ctx, out.as_mut_ptr(), out.len()), 1);
            assert_eq!(out[0], 'k' as u32);
            assert_eq!(drain_typed_ffi(ctx, std::ptr::null_mut(), 4), 0);
            assert_eq!(drain_typed_ffi(0, out.as_mut_ptr(), 4), 0);
        }
    }
}
