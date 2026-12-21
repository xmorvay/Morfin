//! Host-managed hotkey action registry, chord formatting/parsing, cross-mod conflict
//! detection, input-edge arbitration, and `.pengvin/hotkeys.toml` persistence.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pengvin_mod::actions::{ActionDesc, ActionFn, ActionId, KeyChord, PadChord};
use pengvin_mod::input::{
    MOD_ALT, MOD_CTRL, MOD_SHIFT, PAD_A, PAD_ALL_BUTTONS, PAD_B, PAD_DPAD_DOWN, PAD_DPAD_LEFT,
    PAD_DPAD_RIGHT, PAD_DPAD_UP, PAD_LEFT_SHOULDER, PAD_LEFT_THUMB, PAD_MENU, PAD_RIGHT_SHOULDER,
    PAD_RIGHT_THUMB, PAD_VIEW, PAD_X, PAD_Y, VK_0, VK_9, VK_A, VK_ADD, VK_BACK, VK_CAPITAL,
    VK_CONTROL, VK_DECIMAL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F12,
    VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_MENU, VK_MULTIPLY, VK_NEXT,
    VK_NUMPAD0, VK_NUMPAD9, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR, VK_RCONTROL,
    VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_SHIFT, VK_SPACE, VK_SUBTRACT, VK_TAB, VK_UP, VK_Z,
};
use serde::{Deserialize, Serialize};

use super::packages::write_file_atomic;

const MOD_MASK: u8 = MOD_CTRL | MOD_SHIFT | MOD_ALT;
const MAX_ID_BYTES: usize = 128;
const MAX_LABEL_BYTES: usize = 256;
const MAX_DESC_BYTES: usize = 1024;

/// Snapshot of a registered mod action for the native Settings UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisteredAction {
    pub id: ActionId,
    pub mod_id: String,
    pub action_id: String,
    pub label: String,
    pub description: String,
    pub default_key: KeyChord,
    pub default_pad: PadChord,
    pub key: KeyChord,
    pub pad: PadChord,
    pub consume: bool,
}

/// Cross-mod chord clash lists for a single action binding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ConflictInfo {
    pub key_clashes: Vec<String>,
    pub pad_clashes: Vec<String>,
}

impl ConflictInfo {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.key_clashes.is_empty() && self.pad_clashes.is_empty()
    }
}

#[derive(Clone)]
struct ActionEntry {
    info: RegisteredAction,
    callback: Option<ActionFn>,
    user: usize,
    pad_gate: PadGate,
}

/// Progress of a multi-button pad chord toward firing (see [`step_pad_gate`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PadGate {
    #[default]
    Idle,
    /// The first button is held without the rest.
    Armed,
    /// Fired; the rest must be released (first still held) to fire again.
    Active,
}

#[derive(Clone, Copy)]
struct PendingAction {
    id: ActionId,
    callback: ActionFn,
    user: usize,
}

#[derive(Default, Serialize, Deserialize)]
struct HotkeysFile {
    #[serde(default)]
    actions: BTreeMap<String, SavedChord>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct SavedChord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pad: Option<String>,
}

struct ActionState {
    hotkeys_path: PathBuf,
    sealed: bool,
    next_id: ActionId,
    saved_actions: BTreeMap<String, SavedChord>,
    entries: Vec<ActionEntry>,
    held_keys: [bool; 256],
    held_consumed_keys: [bool; 256],
    prev_pad_buttons: u32,
    held_consumed_pad: u32,
    pending: Vec<PendingAction>,
}

/// Host-managed hotkey registry, conflict detector, and script-thread action queue.
///
/// Holds no process-global state; every instance is isolated to its `root` directory.
pub(crate) struct ActionRegistry {
    state: Mutex<ActionState>,
}

impl ActionRegistry {
    /// Creates a registry backed by `<root>/.pengvin/hotkeys.toml`.
    pub(crate) fn new(root: &Path) -> Self {
        let hotkeys_path = root.join(".pengvin").join("hotkeys.toml");
        let loaded = load_hotkeys_file(&hotkeys_path);

        Self {
            state: Mutex::new(ActionState {
                hotkeys_path,
                sealed: false,
                next_id: 1,
                saved_actions: loaded.actions,
                entries: Vec::new(),
                held_keys: [false; 256],
                held_consumed_keys: [false; 256],
                prev_pad_buttons: 0,
                held_consumed_pad: 0,
                pending: Vec::new(),
            }),
        }
    }

    /// Seals registration after mod initialization completes. Later [`Self::register`] calls return `0`.
    pub(crate) fn seal_registration(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.sealed = true;
    }

    /// Registers a named action for `mod_id` during `pengvin_mod_entry`.
    ///
    /// Returns `0` if registration is sealed, `desc` is invalid, or `(mod_id, desc.id)` already exists.
    ///
    /// # Safety
    /// All [`pengvin_mod::Utf8`] pointers inside `desc` must be readable for the duration of this call.
    pub(crate) unsafe fn register(&self, mod_id: &str, desc: &ActionDesc) -> ActionId {
        if mod_id.is_empty() || (desc.size as usize) < size_of::<ActionDesc>() {
            return 0;
        }
        // SAFETY: caller guarantees `desc`'s UTF-8 slices are readable synchronously.
        let Some(action_id) = (unsafe { desc.id.text(MAX_ID_BYTES) }) else {
            return 0;
        };
        if action_id.trim().is_empty() {
            return 0;
        }
        // SAFETY: caller guarantees `desc`'s UTF-8 slices are readable synchronously.
        let Some(label_raw) = (unsafe { desc.label.text(MAX_LABEL_BYTES) }) else {
            return 0;
        };
        // SAFETY: caller guarantees `desc`'s UTF-8 slices are readable synchronously.
        let Some(description) = (unsafe { desc.description.text(MAX_DESC_BYTES) }) else {
            return 0;
        };
        let label = if label_raw.trim().is_empty() {
            action_id
        } else {
            label_raw
        };

        let default_key = normalize_key_chord(desc.default_key);
        let default_pad = normalize_pad_chord(desc.default_pad);

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sealed {
            return 0;
        }
        if state
            .entries
            .iter()
            .any(|e| e.info.mod_id == mod_id && e.info.action_id == action_id)
        {
            return 0;
        }
        let Some(id) = state.next_id.checked_add(0).filter(|&n| n != 0) else {
            return 0;
        };
        let Some(next) = id.checked_add(1) else {
            return 0;
        };
        state.next_id = next;

        let storage_key = action_storage_key(mod_id, action_id);
        let saved = state.saved_actions.get(&storage_key).cloned();

        let key = saved
            .as_ref()
            .and_then(|s| s.key.as_deref())
            .and_then(|text| match Self::parse_key(text) {
                Some(chord) => Some(chord),
                None => {
                    tracing::warn!(
                        action = %storage_key,
                        chord = %text,
                        "mods: invalid key override in hotkeys.toml; using default"
                    );
                    None
                }
            })
            .unwrap_or(default_key);

        let pad = saved
            .as_ref()
            .and_then(|s| s.pad.as_deref())
            .and_then(|text| match Self::parse_pad(text) {
                Some(chord) => Some(chord),
                None => {
                    tracing::warn!(
                        action = %storage_key,
                        chord = %text,
                        "mods: invalid pad override in hotkeys.toml; using default"
                    );
                    None
                }
            })
            .unwrap_or(default_pad);

        state.entries.push(ActionEntry {
            info: RegisteredAction {
                id,
                mod_id: mod_id.to_owned(),
                action_id: action_id.to_owned(),
                label: label.to_owned(),
                description: description.to_owned(),
                default_key,
                default_pad,
                key,
                pad,
                consume: desc.consume,
            },
            callback: desc.callback,
            user: desc.user,
            pad_gate: PadGate::Idle,
        });

        id
    }

    /// Removes all actions registered by `mod_id` (used when `pengvin_mod_entry` fails).
    pub(crate) fn rollback_mod(&self, mod_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed_ids = Vec::new();
        state.entries.retain(|entry| {
            if entry.info.mod_id == mod_id {
                removed_ids.push(entry.info.id);
                false
            } else {
                true
            }
        });
        if !removed_ids.is_empty() {
            state.pending.retain(|item| !removed_ids.contains(&item.id));
        }
    }

    /// Returns whether `action_id` refers to a currently registered action.
    pub(crate) fn exists(&self, action_id: ActionId) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.iter().any(|e| e.info.id == action_id)
    }

    /// Rebinds both chords of a registered action and persists `.pengvin/hotkeys.toml` atomically.
    pub(crate) fn rebind(&self, action_id: ActionId, key: KeyChord, pad: PadChord) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = normalize_key_chord(key);
        let pad = normalize_pad_chord(pad);
        let Some(entry) = state.entries.iter_mut().find(|e| e.info.id == action_id) else {
            return false;
        };
        entry.info.key = key;
        entry.info.pad = pad;
        entry.pad_gate = PadGate::Idle;
        let storage_key = action_storage_key(&entry.info.mod_id, &entry.info.action_id);
        let saved = SavedChord {
            key: Some(Self::format_key(key)),
            pad: Some(Self::format_pad(pad)),
        };
        state.saved_actions.insert(storage_key, saved);
        persist_hotkeys(&state);
        true
    }

    /// Rebinds only the keyboard chord of `action_id` (preserving its gamepad chord) and persists atomically.
    pub(crate) fn rebind_key(&self, action_id: ActionId, key: KeyChord) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = normalize_key_chord(key);
        let Some(entry) = state.entries.iter_mut().find(|e| e.info.id == action_id) else {
            return false;
        };
        entry.info.key = key;
        let pad = entry.info.pad;
        let storage_key = action_storage_key(&entry.info.mod_id, &entry.info.action_id);
        let saved = SavedChord {
            key: Some(Self::format_key(key)),
            pad: Some(Self::format_pad(pad)),
        };
        state.saved_actions.insert(storage_key, saved);
        persist_hotkeys(&state);
        true
    }

    /// Rebinds only the gamepad chord of `action_id` (preserving its keyboard chord) and persists atomically.
    pub(crate) fn rebind_pad(&self, action_id: ActionId, pad: PadChord) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let pad = normalize_pad_chord(pad);
        let Some(entry) = state.entries.iter_mut().find(|e| e.info.id == action_id) else {
            return false;
        };
        entry.info.pad = pad;
        entry.pad_gate = PadGate::Idle;
        let key = entry.info.key;
        let storage_key = action_storage_key(&entry.info.mod_id, &entry.info.action_id);
        let saved = SavedChord {
            key: Some(Self::format_key(key)),
            pad: Some(Self::format_pad(pad)),
        };
        state.saved_actions.insert(storage_key, saved);
        persist_hotkeys(&state);
        true
    }

    /// Restores a single registered action to its default chords and persists atomically.
    pub(crate) fn reset_action(&self, action_id: ActionId) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.entries.iter_mut().find(|e| e.info.id == action_id) else {
            return false;
        };
        entry.info.key = entry.info.default_key;
        entry.info.pad = entry.info.default_pad;
        entry.pad_gate = PadGate::Idle;
        let storage_key = action_storage_key(&entry.info.mod_id, &entry.info.action_id);
        state.saved_actions.remove(&storage_key);
        persist_hotkeys(&state);
        true
    }

    /// Restores every registered action to its default chords and persists atomically.
    pub(crate) fn reset_defaults(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &mut state.entries {
            entry.info.key = entry.info.default_key;
            entry.info.pad = entry.info.default_pad;
            entry.pad_gate = PadGate::Idle;
        }
        state.saved_actions.clear();
        persist_hotkeys(&state);
    }

    /// Reports other registered actions sharing a bound chord with `action_id`.
    pub(crate) fn conflicts_for(&self, action_id: ActionId) -> ConflictInfo {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(target) = state.entries.iter().find(|e| e.info.id == action_id) else {
            return ConflictInfo::default();
        };

        let mut info = ConflictInfo::default();
        if target.info.key.is_bound() {
            for other in &state.entries {
                if other.info.id != action_id && other.info.key == target.info.key {
                    info.key_clashes.push(display_action_name(&other.info));
                }
            }
        }

        if target.info.pad.is_bound() {
            for other in &state.entries {
                if other.info.id != action_id && other.info.pad == target.info.pad {
                    info.pad_clashes.push(display_action_name(&other.info));
                }
            }
        }
        info
    }

    /// Returns a point-in-time snapshot of all registered actions.
    pub(crate) fn snapshot(&self) -> Vec<RegisteredAction> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.iter().map(|e| e.info.clone()).collect()
    }

    /// Returns whether the bound keyboard or gamepad chord for `id` is currently held down.
    pub(crate) fn is_action_down(&self, id: ActionId, input: &super::input::InputState) -> bool {
        let Some((key, pad)) = self.get_binding(id) else {
            return false;
        };
        let key_down = key.is_bound()
            && input.is_key_down(key.vk)
            && (input.modifiers() & MOD_MASK) == key.modifiers;
        let pad_down = pad.is_bound()
            && (0..super::input::MAX_PAD_SLOTS).any(|slot| {
                input
                    .pad_state(slot)
                    .is_some_and(|p| (p.buttons & pad.buttons) == pad.buttons)
            });
        key_down || pad_down
    }

    /// Returns the current `(KeyChord, PadChord)` bound to `id`, or `None` if unknown.
    pub(crate) fn get_binding(&self, id: ActionId) -> Option<(KeyChord, PadChord)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .entries
            .iter()
            .find(|e| e.info.id == id)
            .map(|e| (e.info.key, e.info.pad))
    }

    /// Formats the combined human-readable binding for `id` (e.g. `"F5 / RB+DPadLeft"` or `"Unbound"`).
    pub(crate) fn format_binding(&self, id: ActionId) -> Option<String> {
        let (key, pad) = self.get_binding(id)?;
        let key_display = Self::format_key(key);
        let pad_display = Self::format_pad(pad);
        let combined = match (key.is_bound(), pad.is_bound()) {
            (true, true) => format!("{key_display} / {pad_display}"),
            (true, false) => key_display,
            (false, true) => pad_display,
            (false, false) => "Unbound".to_owned(),
        };
        Some(combined)
    }

    /// Processes a keyboard edge from the input layer.
    ///
    /// Consumed keys remain suppressed from the title across repeats and the matching release edge
    /// without getting stuck. When `focus_owner` is `Some(mod_id)`, only actions owned by that
    /// mod fire so a focused mod can still toggle itself closed while blocking other mods' hotkeys.
    /// Action callbacks are queued for [`Self::drain_pending`].
    pub(crate) fn on_key_edge(
        &self,
        vk: u8,
        down: bool,
        modifiers: u8,
        suppressed: bool,
        focus_owner: Option<&str>,
    ) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let idx = vk as usize;

        if !down {
            state.held_keys[idx] = false;
            if state.held_consumed_keys[idx] {
                state.held_consumed_keys[idx] = false;
                return true;
            }
            return false;
        }

        let was_down = state.held_keys[idx];
        state.held_keys[idx] = true;
        if was_down {
            return state.held_consumed_keys[idx];
        }

        let chord = KeyChord::new(vk, modifiers & MOD_MASK);
        if !chord.is_bound() || suppressed {
            return false;
        }

        let mut consumed = false;
        let mut queued = Vec::new();
        for entry in &state.entries {
            if let Some(owner) = focus_owner
                && entry.info.mod_id != owner
            {
                continue;
            }
            if entry.info.key.is_bound() && entry.info.key == chord {
                if let Some(callback) = entry.callback {
                    queued.push(PendingAction {
                        id: entry.info.id,
                        callback,
                        user: entry.user,
                    });
                }
                if entry.info.consume {
                    consumed = true;
                }
            }
        }
        state.pending.extend(queued);
        if consumed {
            state.held_consumed_keys[idx] = true;
        }

        consumed
    }

    /// Processes a polled gamepad button mask and returns the bitmask of buttons consumed from
    /// the title.
    ///
    /// A single-button chord fires on its press edge. A multi-button chord is ordered: it fires
    /// when its first button (see [`pad_chord_first`]) was held before the rest and the rest
    /// complete the chord. When `focus_owner` is `Some(mod_id)`, only actions owned by that mod
    /// fire. Consumed buttons remain masked until released.
    pub(crate) fn on_pad_state(
        &self,
        buttons: u32,
        suppressed: bool,
        focus_owner: Option<&str>,
    ) -> u32 {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let state = &mut *guard;
        let buttons = buttons & PAD_ALL_BUTTONS;

        // Automatically release consumption for any button no longer held.
        state.held_consumed_pad &= buttons;

        let pressed = buttons & !state.prev_pad_buttons;
        state.prev_pad_buttons = buttons;

        for entry in &mut state.entries {
            // Gates follow the pad even while their action may not fire, so order is never lost.
            let triggered = step_pad_gate(&mut entry.pad_gate, entry.info.pad, buttons, pressed);
            if !triggered
                || suppressed
                || focus_owner.is_some_and(|owner| entry.info.mod_id != owner)
            {
                continue;
            }
            if let Some(callback) = entry.callback {
                state.pending.push(PendingAction {
                    id: entry.info.id,
                    callback,
                    user: entry.user,
                });
            }
            if entry.info.consume {
                state.held_consumed_pad |= entry.info.pad.buttons;
            }
        }

        state.held_consumed_pad & buttons
    }

    /// Clears tracked held keys and gamepad buttons (e.g., when the title window loses OS focus).
    pub(crate) fn clear_held(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.held_keys = [false; 256];
        state.held_consumed_keys = [false; 256];
        state.prev_pad_buttons = 0;
        state.held_consumed_pad = 0;
        for entry in &mut state.entries {
            entry.pad_gate = PadGate::Idle;
        }
    }

    /// Synchronizes tracked held state for `vk` without firing chords (used while the menu
    /// captures a replacement binding).
    pub(crate) fn sync_key_held(&self, vk: u8, down: bool) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let idx = vk as usize;
        state.held_keys[idx] = down;
        if !down {
            state.held_consumed_keys[idx] = false;
        }
    }

    /// Synchronizes tracked pad buttons without firing chords (used while the menu captures a bind).
    pub(crate) fn sync_pad_held(&self, buttons: u32) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let state = &mut *guard;
        let buttons = buttons & PAD_ALL_BUTTONS;
        let pressed = buttons & !state.prev_pad_buttons;
        state.prev_pad_buttons = buttons;
        state.held_consumed_pad &= buttons;
        for entry in &mut state.entries {
            step_pad_gate(&mut entry.pad_gate, entry.info.pad, buttons, pressed);
        }
    }

    /// Invokes all queued action callbacks on the script tick thread with all internal locks dropped.
    pub(crate) fn drain_pending(&self) {
        let pending = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut state.pending)
        };
        for item in pending {
            // SAFETY: callback and user pointer were registered by a live mod and stay valid until shutdown.
            unsafe { (item.callback)(item.user, item.id) };
        }
    }

    /// Formats a [`KeyChord`] into a stable human-readable string (e.g. `F8`, `Ctrl+Shift+G`, `Unbound`).
    pub(crate) fn format_key(chord: KeyChord) -> String {
        let chord = normalize_key_chord(chord);
        if !chord.is_bound() {
            return "Unbound".to_owned();
        }
        let mut parts: Vec<String> = Vec::with_capacity(4);
        if (chord.modifiers & MOD_CTRL) != 0 {
            parts.push("Ctrl".to_owned());
        }
        if (chord.modifiers & MOD_SHIFT) != 0 {
            parts.push("Shift".to_owned());
        }
        if (chord.modifiers & MOD_ALT) != 0 {
            parts.push("Alt".to_owned());
        }
        parts.push(format_vk(chord.vk));
        parts.join("+")
    }

    /// Parses a [`KeyChord`] from a string produced by [`Self::format_key`] (case-insensitive).
    pub(crate) fn parse_key(text: &str) -> Option<KeyChord> {
        let trimmed = text.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("unbound")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return Some(KeyChord::UNBOUND);
        }

        let mut modifiers = 0u8;
        let mut vk: Option<u8> = None;

        for raw_token in trimmed.split('+') {
            let token = raw_token.trim();
            if token.is_empty() {
                return None;
            }
            if token.eq_ignore_ascii_case("ctrl") || token.eq_ignore_ascii_case("control") {
                if (modifiers & MOD_CTRL) != 0 {
                    return None;
                }
                modifiers |= MOD_CTRL;
                continue;
            }
            if token.eq_ignore_ascii_case("shift") {
                if (modifiers & MOD_SHIFT) != 0 {
                    return None;
                }
                modifiers |= MOD_SHIFT;
                continue;
            }
            if token.eq_ignore_ascii_case("alt") {
                if (modifiers & MOD_ALT) != 0 {
                    return None;
                }
                modifiers |= MOD_ALT;
                continue;
            }
            if vk.is_some() {
                return None;
            }
            let parsed_vk = parse_vk(token)?;
            if is_modifier_vk(parsed_vk) {
                return None;
            }
            vk = Some(parsed_vk);
        }

        let vk = vk?;
        Some(KeyChord::new(vk, modifiers))
    }

    /// Formats a [`PadChord`] into a stable human-readable string (e.g. `View+LB+RB`, `Unbound`),
    /// listing the button that must be held first first.
    pub(crate) fn format_pad(chord: PadChord) -> String {
        let buttons = chord.buttons & PAD_ALL_BUTTONS;
        if buttons == 0 {
            return "Unbound".to_owned();
        }
        let mut parts = Vec::new();
        for &(bit, name) in PAD_BUTTON_NAMES {
            if (buttons & bit) != 0 {
                parts.push(name);
            }
        }
        parts.join("+")
    }

    /// Parses a [`PadChord`] from a string produced by [`Self::format_pad`] (case-insensitive).
    pub(crate) fn parse_pad(text: &str) -> Option<PadChord> {
        let trimmed = text.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("unbound")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return Some(PadChord::UNBOUND);
        }

        let mut buttons = 0u32;
        for raw_token in trimmed.split('+') {
            let token = raw_token.trim();
            if token.is_empty() {
                return None;
            }
            let bit = parse_pad_button(token)?;
            buttons |= bit;
        }

        (buttons != 0).then_some(PadChord::new(buttons))
    }
}

/// Chord order: XInput bit order with the D-pad last, so a chord's first entry is the button held
/// before the rest (the D-pad is the tap that completes a chord), as Villain Wear's `bound_chord`.
const PAD_BUTTON_NAMES: &[(u32, &str)] = &[
    (PAD_MENU, "Menu"),
    (PAD_VIEW, "View"),
    (PAD_LEFT_THUMB, "LS"),
    (PAD_RIGHT_THUMB, "RS"),
    (PAD_LEFT_SHOULDER, "LB"),
    (PAD_RIGHT_SHOULDER, "RB"),
    (PAD_A, "A"),
    (PAD_B, "B"),
    (PAD_X, "X"),
    (PAD_Y, "Y"),
    (PAD_DPAD_UP, "DPadUp"),
    (PAD_DPAD_DOWN, "DPadDown"),
    (PAD_DPAD_LEFT, "DPadLeft"),
    (PAD_DPAD_RIGHT, "DPadRight"),
];

fn normalize_key_chord(chord: KeyChord) -> KeyChord {
    if is_modifier_vk(chord.vk) {
        KeyChord::UNBOUND
    } else {
        chord.normalized()
    }
}

fn normalize_pad_chord(chord: PadChord) -> PadChord {
    PadChord::new(chord.buttons & PAD_ALL_BUTTONS)
}

pub(crate) fn is_modifier_vk(vk: u8) -> bool {
    matches!(
        vk,
        VK_SHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
    )
}

/// The button of `buttons` that must be held before the rest: its first in [`PAD_BUTTON_NAMES`].
fn pad_chord_first(buttons: u32) -> u32 {
    PAD_BUTTON_NAMES
        .iter()
        .map(|&(bit, _)| bit)
        .find(|&bit| buttons & bit != 0)
        .unwrap_or(0)
}

/// Advances `gate` by one pad sample and returns whether `chord` fires on it.
///
/// A multi-button chord arms when its first button is held without the rest, fires when the rest
/// complete it while the first stays held, and resets when the first is released. Holding the
/// rest first (D-pad Left for the radio, then RB) never fires `RB+DPadLeft`.
fn step_pad_gate(gate: &mut PadGate, chord: PadChord, buttons: u32, pressed: u32) -> bool {
    let first = pad_chord_first(chord.buttons);
    let rest = chord.buttons & !first;
    if rest == 0 {
        *gate = PadGate::Idle;
        return first != 0 && buttons & first != 0 && pressed & first != 0;
    }
    let rest_held = buttons & rest;
    let (next, fire) = match *gate {
        _ if buttons & first == 0 => (PadGate::Idle, false),
        PadGate::Idle if rest_held == 0 => (PadGate::Armed, false),
        PadGate::Idle => (PadGate::Idle, false),
        PadGate::Armed if rest_held == rest => (PadGate::Active, true),
        PadGate::Armed => (PadGate::Armed, false),
        PadGate::Active if rest_held == 0 => (PadGate::Armed, false),
        PadGate::Active => (PadGate::Active, false),
    };
    *gate = next;
    fire
}

fn action_storage_key(mod_id: &str, action_id: &str) -> String {
    format!("{mod_id}:{action_id}")
}

fn display_action_name(action: &RegisteredAction) -> String {
    format!("{} — {}", action.mod_id, action.label)
}

fn load_hotkeys_file(path: &Path) -> HotkeysFile {
    let raw = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return HotkeysFile::default(),
        Err(why) => {
            tracing::warn!(path = %path.display(), %why, "mods: could not read hotkeys.toml; using defaults");
            return HotkeysFile::default();
        }
    };
    match toml::from_str::<HotkeysFile>(&raw) {
        Ok(file) => file,
        Err(why) => {
            tracing::warn!(path = %path.display(), %why, "mods: malformed hotkeys.toml; using defaults");
            HotkeysFile::default()
        }
    }
}

fn persist_hotkeys(state: &ActionState) {
    let file = HotkeysFile {
        actions: state.saved_actions.clone(),
    };
    match toml::to_string_pretty(&file) {
        Ok(serialized) => {
            if let Err(why) = write_file_atomic(&state.hotkeys_path, serialized.as_bytes()) {
                tracing::warn!(
                    path = %state.hotkeys_path.display(),
                    %why,
                    "mods: failed writing hotkeys.toml"
                );
            }
        }
        Err(why) => {
            tracing::warn!(%why, "mods: failed serializing hotkeys.toml");
        }
    }
}

fn format_vk(vk: u8) -> String {
    match vk {
        VK_0..=VK_9 => (vk as char).to_string(),
        VK_A..=VK_Z => (vk as char).to_string(),
        VK_F1..=VK_F12 => format!("F{}", vk - VK_F1 + 1),
        VK_NUMPAD0..=VK_NUMPAD9 => format!("Numpad{}", vk - VK_NUMPAD0),
        VK_BACK => "Backspace".to_owned(),
        VK_TAB => "Tab".to_owned(),
        VK_RETURN => "Enter".to_owned(),
        VK_PAUSE => "Pause".to_owned(),
        VK_CAPITAL => "CapsLock".to_owned(),
        VK_ESCAPE => "Esc".to_owned(),
        VK_SPACE => "Space".to_owned(),
        VK_PRIOR => "PageUp".to_owned(),
        VK_NEXT => "PageDown".to_owned(),
        VK_END => "End".to_owned(),
        VK_HOME => "Home".to_owned(),
        VK_LEFT => "Left".to_owned(),
        VK_UP => "Up".to_owned(),
        VK_RIGHT => "Right".to_owned(),
        VK_DOWN => "Down".to_owned(),
        VK_INSERT => "Insert".to_owned(),
        VK_DELETE => "Delete".to_owned(),
        VK_MULTIPLY => "NumpadMul".to_owned(),
        VK_ADD => "NumpadAdd".to_owned(),
        VK_SUBTRACT => "NumpadSub".to_owned(),
        VK_DECIMAL => "NumpadDec".to_owned(),
        VK_DIVIDE => "NumpadDiv".to_owned(),
        VK_OEM_1 => "Semicolon".to_owned(),
        VK_OEM_PLUS => "Equals".to_owned(),
        VK_OEM_COMMA => "Comma".to_owned(),
        VK_OEM_MINUS => "Minus".to_owned(),
        VK_OEM_PERIOD => "Period".to_owned(),
        VK_OEM_2 => "Slash".to_owned(),
        VK_OEM_3 => "Grave".to_owned(),
        VK_OEM_4 => "LeftBracket".to_owned(),
        VK_OEM_5 => "Backslash".to_owned(),
        VK_OEM_6 => "RightBracket".to_owned(),
        VK_OEM_7 => "Quote".to_owned(),
        other => format!("VK_0x{other:02X}"),
    }
}

fn parse_vk(token: &str) -> Option<u8> {
    let bytes = token.as_bytes();
    if bytes.len() == 1 {
        let ch = bytes[0].to_ascii_uppercase();
        if ch.is_ascii_digit() || ch.is_ascii_uppercase() {
            return Some(ch);
        }
    }

    if let Some(rest) = token.strip_prefix('F').or_else(|| token.strip_prefix('f'))
        && let Ok(num) = rest.parse::<u8>()
        && (1..=12).contains(&num)
    {
        return Some(VK_F1 + (num - 1));
    }

    let upper = token.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("NUMPAD")
        && rest.len() == 1
        && rest.as_bytes()[0].is_ascii_digit()
    {
        return Some(VK_NUMPAD0 + (rest.as_bytes()[0] - b'0'));
    }

    match upper.as_str() {
        "BACKSPACE" | "BACK" => Some(VK_BACK),
        "TAB" => Some(VK_TAB),
        "ENTER" | "RETURN" => Some(VK_RETURN),
        "PAUSE" => Some(VK_PAUSE),
        "CAPSLOCK" | "CAPS" => Some(VK_CAPITAL),
        "ESC" | "ESCAPE" => Some(VK_ESCAPE),
        "SPACE" => Some(VK_SPACE),
        "PAGEUP" | "PGUP" => Some(VK_PRIOR),
        "PAGEDOWN" | "PGDN" => Some(VK_NEXT),
        "END" => Some(VK_END),
        "HOME" => Some(VK_HOME),
        "LEFT" => Some(VK_LEFT),
        "UP" => Some(VK_UP),
        "RIGHT" => Some(VK_RIGHT),
        "DOWN" => Some(VK_DOWN),
        "INSERT" | "INS" => Some(VK_INSERT),
        "DELETE" | "DEL" => Some(VK_DELETE),
        "NUMPADMUL" => Some(VK_MULTIPLY),
        "NUMPADADD" => Some(VK_ADD),
        "NUMPADSUB" => Some(VK_SUBTRACT),
        "NUMPADDEC" => Some(VK_DECIMAL),
        "NUMPADDIV" => Some(VK_DIVIDE),
        "SEMICOLON" => Some(VK_OEM_1),
        "EQUALS" => Some(VK_OEM_PLUS),
        "COMMA" => Some(VK_OEM_COMMA),
        "MINUS" => Some(VK_OEM_MINUS),
        "PERIOD" => Some(VK_OEM_PERIOD),
        "SLASH" => Some(VK_OEM_2),
        "GRAVE" | "TILDE" => Some(VK_OEM_3),
        "LEFTBRACKET" => Some(VK_OEM_4),
        "BACKSLASH" => Some(VK_OEM_5),
        "RIGHTBRACKET" => Some(VK_OEM_6),
        "QUOTE" => Some(VK_OEM_7),
        _ => {
            let hex = upper
                .strip_prefix("VK_0X")
                .or_else(|| upper.strip_prefix("0X"))?;
            let val = u8::from_str_radix(hex, 16).ok()?;
            (val != 0).then_some(val)
        }
    }
}

fn parse_pad_button(token: &str) -> Option<u32> {
    match token.to_ascii_uppercase().as_str() {
        "LB" | "L1" | "LEFTSHOULDER" => Some(PAD_LEFT_SHOULDER),
        "RB" | "R1" | "RIGHTSHOULDER" => Some(PAD_RIGHT_SHOULDER),
        "VIEW" | "BACK" | "SELECT" => Some(PAD_VIEW),
        "MENU" | "START" => Some(PAD_MENU),
        "A" => Some(PAD_A),
        "B" => Some(PAD_B),
        "X" => Some(PAD_X),
        "Y" => Some(PAD_Y),
        "DPADUP" | "UP" => Some(PAD_DPAD_UP),
        "DPADDOWN" | "DOWN" => Some(PAD_DPAD_DOWN),
        "DPADLEFT" | "LEFT" => Some(PAD_DPAD_LEFT),
        "DPADRIGHT" | "RIGHT" => Some(PAD_DPAD_RIGHT),
        "LS" | "L3" | "LEFTTHUMB" => Some(PAD_LEFT_THUMB),
        "RS" | "R3" | "RIGHTTHUMB" => Some(PAD_RIGHT_THUMB),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pengvin_mod::Utf8;
    use pengvin_mod::input::{VK_F5, VK_F6, VK_F8, VK_G, VK_K};

    use super::*;

    fn make_desc(
        id: &str,
        label: &str,
        default_key: KeyChord,
        default_pad: PadChord,
        consume: bool,
        callback: Option<ActionFn>,
        user: usize,
    ) -> ActionDesc {
        ActionDesc {
            size: size_of::<ActionDesc>() as u32,
            id: Utf8::new(id),
            label: Utf8::new(label),
            description: Utf8::new("Test action."),
            default_key,
            consume,
            default_pad,
            callback,
            user,
        }
    }

    unsafe extern "C" fn record_trigger(user: usize, id: ActionId) {
        let log = unsafe { &*(user as *const Mutex<Vec<ActionId>>) };
        log.lock().unwrap().push(id);
    }

    unsafe extern "C" fn reentrant_callback(user: usize, _id: ActionId) {
        let (registry, count) = unsafe { &*(user as *const (&ActionRegistry, AtomicUsize)) };
        let _ = registry.snapshot();
        count.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn key_and_pad_chord_format_parse_round_trip_table() {
        let key_cases = [
            ("unbound", KeyChord::UNBOUND, "Unbound"),
            ("f8", KeyChord::key(VK_F8), "F8"),
            (
                "ctrl_shift_g",
                KeyChord::new(VK_G, MOD_CTRL | MOD_SHIFT),
                "Ctrl+Shift+G",
            ),
            ("alt_enter", KeyChord::new(VK_RETURN, MOD_ALT), "Alt+Enter"),
            ("numpad_0", KeyChord::key(VK_NUMPAD0), "Numpad0"),
            ("numpad_add", KeyChord::key(VK_ADD), "NumpadAdd"),
            ("hex_fallback", KeyChord::key(0xF1), "VK_0xF1"),
        ];
        assert_eq!(
            ActionRegistry::parse_key("NumPad0"),
            Some(KeyChord::key(VK_NUMPAD0))
        );
        for (name, chord, want_text) in key_cases {
            let formatted = ActionRegistry::format_key(chord);
            assert_eq!(formatted, want_text, "format_key case {name}");
            assert_eq!(
                ActionRegistry::parse_key(&formatted),
                Some(chord),
                "parse_key case {name}"
            );
            assert_eq!(
                ActionRegistry::parse_key(&formatted.to_ascii_lowercase()),
                Some(chord),
                "parse_key lowercase case {name}"
            );
        }

        for invalid in ["Ctrl", "Ctrl+Shift", "Ctrl++G", "+G", "G+", "A+B", "Bogus"] {
            assert_eq!(
                ActionRegistry::parse_key(invalid),
                None,
                "invalid key {invalid:?}"
            );
        }

        let pad_cases = [
            ("unbound", PadChord::UNBOUND, "Unbound"),
            (
                "three_button",
                PadChord::new(PAD_LEFT_SHOULDER | PAD_RIGHT_SHOULDER | PAD_VIEW),
                "View+LB+RB",
            ),
            (
                "multi_button",
                PadChord::new(PAD_LEFT_SHOULDER | PAD_DPAD_UP | PAD_Y),
                "LB+Y+DPadUp",
            ),
            ("single_a", PadChord::new(PAD_A), "A"),
        ];
        for (name, chord, want_text) in pad_cases {
            let formatted = ActionRegistry::format_pad(chord);
            assert_eq!(formatted, want_text, "format_pad case {name}");
            assert_eq!(
                ActionRegistry::parse_pad(&formatted),
                Some(chord),
                "parse_pad case {name}"
            );
        }

        for invalid in ["LB++RB", "LB+", "+A", "NotAButton"] {
            assert_eq!(
                ActionRegistry::parse_pad(invalid),
                None,
                "invalid pad {invalid:?}"
            );
        }
    }

    #[test]
    fn registration_guards_seal_duplicates_and_rollback() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ActionRegistry::new(tmp.path());

        let d1 = make_desc(
            "toggle",
            "Toggle",
            KeyChord::key(VK_F5),
            PadChord::UNBOUND,
            true,
            None,
            0,
        );
        let id1 = unsafe { reg.register("mod-a", &d1) };
        assert_ne!(id1, 0);

        // Duplicate (mod_id, action_id) is rejected; same action_id on another mod succeeds.
        assert_eq!(unsafe { reg.register("mod-a", &d1) }, 0);
        let id2 = unsafe { reg.register("mod-b", &d1) };
        assert_ne!(id2, 0);
        assert_ne!(id1, id2);

        // Rollback removes only the targeted mod's actions.
        reg.rollback_mod("mod-a");
        let snap = reg.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].mod_id, "mod-b");

        // After seal_registration, any further registration fails with 0.
        reg.seal_registration();
        let d2 = make_desc(
            "after_seal",
            "After Seal",
            KeyChord::key(VK_F6),
            PadChord::UNBOUND,
            true,
            None,
            0,
        );
        assert_eq!(unsafe { reg.register("mod-b", &d2) }, 0);
    }

    #[test]
    fn key_and_pad_edge_arbitration_respects_consume_suppressed_and_release() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ActionRegistry::new(tmp.path());
        let fired: Mutex<Vec<ActionId>> = Mutex::new(Vec::new());
        let user = &raw const fired as usize;

        let d_consume = make_desc(
            "consume_act",
            "Consume Action",
            KeyChord::new(VK_G, MOD_CTRL),
            PadChord::new(PAD_LEFT_SHOULDER | PAD_Y),
            true,
            Some(record_trigger),
            user,
        );
        let d_passthrough = make_desc(
            "pass_act",
            "Passthrough Action",
            KeyChord::key(VK_K),
            PadChord::new(PAD_X),
            false,
            Some(record_trigger),
            user,
        );
        let id_consume = unsafe { reg.register("mod-a", &d_consume) };
        let id_pass = unsafe { reg.register("mod-a", &d_passthrough) };
        reg.seal_registration();

        // While suppressed == true or another mod holds focus, mod-a actions do not fire.
        assert!(!reg.on_key_edge(VK_G, true, MOD_CTRL, true, None));
        assert!(!reg.on_key_edge(VK_G, false, MOD_CTRL, true, None));
        assert!(!reg.on_key_edge(VK_G, true, MOD_CTRL, false, Some("other-mod")));
        assert!(!reg.on_key_edge(VK_G, false, MOD_CTRL, false, Some("other-mod")));
        assert_eq!(reg.on_pad_state(PAD_LEFT_SHOULDER | PAD_Y, true, None), 0);
        assert_eq!(reg.on_pad_state(0, false, None), 0);
        assert_eq!(
            reg.on_pad_state(PAD_LEFT_SHOULDER | PAD_Y, false, Some("other-mod")),
            0
        );
        assert_eq!(reg.on_pad_state(0, false, None), 0);
        reg.drain_pending();
        assert!(fired.lock().unwrap().is_empty());

        // Consuming key chord fires once on press edge, consumes repeats & release even if Ctrl lifts first.
        assert!(reg.on_key_edge(VK_G, true, MOD_CTRL, false, None));
        assert!(reg.on_key_edge(VK_G, true, MOD_CTRL, false, None));
        assert!(reg.on_key_edge(VK_G, false, 0, false, None));
        // After release, pressing plain G without Ctrl is NOT stuck consumed.
        assert!(!reg.on_key_edge(VK_G, true, 0, false, None));
        assert!(!reg.on_key_edge(VK_G, false, 0, false, None));

        // Non-consuming key action fires without consuming the key.
        assert!(!reg.on_key_edge(VK_K, true, 0, false, None));
        assert!(!reg.on_key_edge(VK_K, false, 0, false, None));

        // Multi-button pad chord fires only on the final button press edge and holds consumption until release.
        assert_eq!(reg.on_pad_state(PAD_LEFT_SHOULDER, false, None), 0);
        assert_eq!(
            reg.on_pad_state(PAD_LEFT_SHOULDER | PAD_Y, false, None),
            PAD_LEFT_SHOULDER | PAD_Y
        );
        // Holding still does not re-fire, keeps consuming held chord buttons.
        assert_eq!(
            reg.on_pad_state(PAD_LEFT_SHOULDER | PAD_Y, false, None),
            PAD_LEFT_SHOULDER | PAD_Y
        );
        // Releasing Y releases Y's consumption while LB remains consumed until released.
        assert_eq!(
            reg.on_pad_state(PAD_LEFT_SHOULDER, false, None),
            PAD_LEFT_SHOULDER
        );
        assert_eq!(reg.on_pad_state(0, false, None), 0);

        // Non-consuming pad action fires with consumed_mask == 0.
        assert_eq!(reg.on_pad_state(PAD_X, false, None), 0);
        assert_eq!(reg.on_pad_state(0, false, None), 0);

        // Callbacks were queued and only execute on drain_pending().
        assert!(fired.lock().unwrap().is_empty());
        reg.drain_pending();
        assert_eq!(
            *fired.lock().unwrap(),
            vec![id_consume, id_pass, id_consume, id_pass]
        );
    }

    #[test]
    fn multi_button_pad_chords_fire_only_first_button_then_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ActionRegistry::new(tmp.path());
        let fired: Mutex<Vec<ActionId>> = Mutex::new(Vec::new());
        let user = &raw const fired as usize;

        let studio = PAD_RIGHT_SHOULDER | PAD_DPAD_LEFT;
        let combo = PAD_LEFT_SHOULDER | PAD_X | PAD_Y;
        let d_studio = make_desc(
            "studio",
            "Studio",
            KeyChord::UNBOUND,
            PadChord::new(studio),
            true,
            Some(record_trigger),
            user,
        );
        let d_combo = make_desc(
            "combo",
            "Combo",
            KeyChord::UNBOUND,
            PadChord::new(combo),
            false,
            Some(record_trigger),
            user,
        );
        let d_single = make_desc(
            "single",
            "Single",
            KeyChord::UNBOUND,
            PadChord::new(PAD_DPAD_LEFT),
            false,
            Some(record_trigger),
            user,
        );
        let id_studio = unsafe { reg.register("mod-a", &d_studio) };
        let id_combo = unsafe { reg.register("mod-a", &d_combo) };
        let id_single = unsafe { reg.register("mod-a", &d_single) };
        reg.seal_registration();
        let fired_now = || {
            reg.drain_pending();
            std::mem::take(&mut *fired.lock().unwrap())
        };
        let step = |buttons| reg.on_pad_state(buttons, false, None);

        assert_eq!(
            ActionRegistry::format_pad(PadChord::new(studio)),
            "RB+DPadLeft"
        );
        assert_eq!(ActionRegistry::format_pad(PadChord::new(combo)), "LB+X+Y");

        // Radio wheel: D-pad Left held, then RB for the next station never opens the studio.
        step(PAD_DPAD_LEFT);
        assert_eq!(fired_now(), vec![id_single]);
        assert_eq!(step(studio), 0);
        assert_eq!(step(studio), 0);
        assert_eq!(step(PAD_RIGHT_SHOULDER), 0);
        assert!(fired_now().is_empty());
        // RB now held alone arms the chord; D-pad Left completes it.
        assert_eq!(step(studio), studio);
        assert_eq!(fired_now(), vec![id_studio, id_single]);

        // Re-tapping the rest while the first stays held fires again; releasing the first resets.
        step(PAD_RIGHT_SHOULDER);
        assert_eq!(step(studio), studio);
        // D-pad Left stays consumed until released.
        assert_eq!(step(PAD_DPAD_LEFT), PAD_DPAD_LEFT);
        assert_eq!(step(studio), PAD_DPAD_LEFT);
        assert_eq!(fired_now(), vec![id_studio, id_single]);
        step(0);

        // Both pressed on the same sample is not ordered and does not fire.
        assert_eq!(step(studio), 0);
        step(0);
        assert_eq!(fired_now(), vec![id_single]);

        // Unrelated buttons held around the chord do not matter.
        step(PAD_A | PAD_LEFT_SHOULDER);
        step(PAD_A | PAD_LEFT_SHOULDER | PAD_Y);
        step(PAD_A | PAD_LEFT_SHOULDER | PAD_Y | PAD_RIGHT_SHOULDER);
        step(PAD_A | combo | PAD_RIGHT_SHOULDER);
        assert_eq!(fired_now(), vec![id_combo]);
        // Rest held before the first: Y, then LB, then X never fires.
        step(0);
        step(PAD_Y);
        step(PAD_Y | PAD_LEFT_SHOULDER);
        step(combo);
        assert!(fired_now().is_empty());
        // Losing the first mid-chord resets: LB, LB+X, X, X+LB+Y does not fire.
        step(0);
        step(PAD_LEFT_SHOULDER);
        step(PAD_LEFT_SHOULDER | PAD_X);
        step(PAD_X);
        step(combo);
        assert!(fired_now().is_empty());

        // Focus loss forgets armed chords.
        step(0);
        step(PAD_RIGHT_SHOULDER);
        reg.clear_held();
        step(PAD_DPAD_LEFT);
        assert_eq!(fired_now(), vec![id_single]);
        step(studio);
        assert!(fired_now().is_empty());
    }

    #[test]
    fn conflicts_report_all_clashes_fire_both_mod_actions_and_persist_rebinds_and_resets() {
        let tmp = tempfile::tempdir().unwrap();
        let fired: Mutex<Vec<ActionId>> = Mutex::new(Vec::new());
        let user = &raw const fired as usize;

        let (id_a, id_b);
        {
            let reg = ActionRegistry::new(tmp.path());
            let shared_key = KeyChord::key(VK_F5);
            let shared_pad = PadChord::new(PAD_LEFT_SHOULDER | PAD_A);

            let da = make_desc(
                "act_a",
                "Action A",
                shared_key,
                shared_pad,
                true,
                Some(record_trigger),
                user,
            );
            let db = make_desc(
                "act_b",
                "Action B",
                shared_key,
                shared_pad,
                false,
                Some(record_trigger),
                user,
            );
            id_a = unsafe { reg.register("mod-a", &da) };
            id_b = unsafe { reg.register("mod-b", &db) };
            reg.seal_registration();

            let ca = reg.conflicts_for(id_a);
            let cb = reg.conflicts_for(id_b);
            assert_eq!(ca.key_clashes, vec!["mod-b — Action B"]);
            assert_eq!(ca.pad_clashes, vec!["mod-b — Action B"]);
            assert_eq!(cb.key_clashes, vec!["mod-a — Action A"]);

            // Both conflicting mod actions fire when triggered.
            assert!(reg.on_key_edge(VK_F5, true, 0, false, None));
            reg.on_key_edge(VK_F5, false, 0, false, None);
            reg.drain_pending();
            assert_eq!(*fired.lock().unwrap(), vec![id_a, id_b]);

            // Rebind mod-b key only (preserving pad), then pad only; conflicts clear.
            assert!(reg.rebind_key(id_b, KeyChord::key(VK_F6)));
            assert_eq!(reg.snapshot()[1].pad, shared_pad);
            assert!(reg.rebind_pad(id_b, PadChord::UNBOUND));
            assert_eq!(reg.snapshot()[1].key, KeyChord::key(VK_F6));
            assert!(reg.conflicts_for(id_a).is_empty());

            // Also rebind mod-a so we can verify single-action reset vs reset_defaults.
            assert!(reg.rebind(id_a, KeyChord::key(VK_G), PadChord::new(PAD_X)));
        }

        // Reload from hotkeys.toml and verify persistence.
        let reloaded = ActionRegistry::new(tmp.path());
        let da = make_desc(
            "act_a",
            "Action A",
            KeyChord::key(VK_F5),
            PadChord::new(PAD_LEFT_SHOULDER | PAD_A),
            true,
            None,
            0,
        );
        let db = make_desc(
            "act_b",
            "Action B",
            KeyChord::key(VK_F5),
            PadChord::new(PAD_LEFT_SHOULDER | PAD_A),
            false,
            None,
            0,
        );
        let id_a2 = unsafe { reloaded.register("mod-a", &da) };
        let id_b2 = unsafe { reloaded.register("mod-b", &db) };
        let snap = reloaded.snapshot();
        let ra = snap.iter().find(|a| a.id == id_a2).unwrap();
        let rb = snap.iter().find(|a| a.id == id_b2).unwrap();
        assert_eq!(ra.key, KeyChord::key(VK_G));
        assert_eq!(ra.pad, PadChord::new(PAD_X));
        assert_eq!(rb.key, KeyChord::key(VK_F6));
        assert_eq!(rb.pad, PadChord::UNBOUND);

        // Single-action reset restores only mod-a, leaving mod-b overridden.
        assert!(!reloaded.reset_action(9999));
        assert!(reloaded.reset_action(id_a2));
        let snap_one = reloaded.snapshot();
        assert_eq!(
            snap_one.iter().find(|a| a.id == id_a2).unwrap().key,
            KeyChord::key(VK_F5)
        );
        assert_eq!(
            snap_one.iter().find(|a| a.id == id_a2).unwrap().pad,
            PadChord::new(PAD_LEFT_SHOULDER | PAD_A)
        );
        assert_eq!(
            snap_one.iter().find(|a| a.id == id_b2).unwrap().key,
            KeyChord::key(VK_F6)
        );

        // Reset defaults restores all registered actions.
        reloaded.reset_defaults();
        let snap_reset = reloaded.snapshot();
        assert_eq!(
            snap_reset.iter().find(|a| a.id == id_b2).unwrap().key,
            KeyChord::key(VK_F5)
        );

        // Legacy `[menu]` section in hotkeys.toml is ignored gracefully, and corrupt TOML falls back.
        let path = tmp.path().join(".pengvin/hotkeys.toml");
        fs::write(&path, "[menu]\nkey = \"F8\"\n[actions.\"mod-a:act_a\"]\nkey = \"F6\"\n").unwrap();
        let legacy = ActionRegistry::new(tmp.path());
        let id_leg = unsafe { legacy.register("mod-a", &da) };
        assert_eq!(
            legacy.snapshot().iter().find(|a| a.id == id_leg).unwrap().key,
            KeyChord::key(VK_F6)
        );

        fs::write(&path, "[[[ corrupt").unwrap();
        let recovered = ActionRegistry::new(tmp.path());
        let id_rec = unsafe { recovered.register("mod-a", &da) };
        assert_eq!(
            recovered.snapshot().iter().find(|a| a.id == id_rec).unwrap().key,
            KeyChord::key(VK_F5)
        );
    }

    #[test]
    fn drain_pending_releases_internal_lock_before_invoking_callbacks() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ActionRegistry::new(tmp.path());
        let ctx = (&reg, AtomicUsize::new(0));
        let desc = make_desc(
            "reentrant",
            "Reentrant",
            KeyChord::key(VK_F5),
            PadChord::UNBOUND,
            true,
            Some(reentrant_callback),
            &raw const ctx as usize,
        );
        assert_ne!(unsafe { reg.register("mod-a", &desc) }, 0);
        reg.seal_registration();

        reg.on_key_edge(VK_F5, true, 0, false, None);
        reg.drain_pending();
        assert_eq!(ctx.1.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn self_focus_allows_own_actions_blocks_other_mods_and_queries_bindings() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ActionRegistry::new(tmp.path());
        let fired: Mutex<Vec<ActionId>> = Mutex::new(Vec::new());
        let user = &raw const fired as usize;

        let da = make_desc(
            "toggle",
            "Toggle A",
            KeyChord::new(VK_F5, MOD_CTRL),
            PadChord::new(PAD_RIGHT_SHOULDER | PAD_DPAD_LEFT),
            true,
            Some(record_trigger),
            user,
        );
        let db = make_desc(
            "toggle",
            "Toggle B",
            KeyChord::new(VK_F5, MOD_CTRL),
            PadChord::new(PAD_RIGHT_SHOULDER | PAD_DPAD_LEFT),
            true,
            Some(record_trigger),
            user,
        );
        let dc = make_desc(
            "unbound",
            "Unbound C",
            KeyChord::UNBOUND,
            PadChord::UNBOUND,
            false,
            None,
            0,
        );
        let id_a = unsafe { reg.register("mod-a", &da) };
        let id_b = unsafe { reg.register("mod-b", &db) };
        let id_c = unsafe { reg.register("mod-a", &dc) };
        reg.seal_registration();

        // While mod-a holds exclusive focus, mod-a's own key and pad chords fire, while mod-b's are blocked.
        assert!(reg.on_key_edge(VK_F5, true, MOD_CTRL, false, Some("mod-a")));
        assert!(reg.on_key_edge(VK_F5, false, MOD_CTRL, false, Some("mod-a")));
        assert_eq!(reg.on_pad_state(PAD_RIGHT_SHOULDER, false, Some("mod-a")), 0);
        assert_eq!(
            reg.on_pad_state(PAD_RIGHT_SHOULDER | PAD_DPAD_LEFT, false, Some("mod-a")),
            PAD_RIGHT_SHOULDER | PAD_DPAD_LEFT
        );
        assert_eq!(reg.on_pad_state(0, false, Some("mod-a")), 0);
        reg.drain_pending();
        assert_eq!(*fired.lock().unwrap(), vec![id_a, id_a]);

        // Switching exclusive focus to mod-b fires only mod-b's action.
        assert!(reg.on_key_edge(VK_F5, true, MOD_CTRL, false, Some("mod-b")));
        assert!(reg.on_key_edge(VK_F5, false, MOD_CTRL, false, Some("mod-b")));
        reg.drain_pending();
        assert_eq!(*fired.lock().unwrap(), vec![id_a, id_a, id_b]);

        // Querying bindings & formatted text.
        assert_eq!(
            reg.get_binding(id_a),
            Some((
                KeyChord::new(VK_F5, MOD_CTRL),
                PadChord::new(PAD_RIGHT_SHOULDER | PAD_DPAD_LEFT)
            ))
        );
        assert_eq!(reg.get_binding(9999), None);
        assert_eq!(
            reg.format_binding(id_a).as_deref(),
            Some("Ctrl+F5 / RB+DPadLeft")
        );
        assert_eq!(reg.format_binding(id_c).as_deref(), Some("Unbound"));
        assert_eq!(reg.format_binding(9999), None);

        // Live `is_action_down` checks both key+modifiers and pad chords.
        let input = super::super::input::InputState::new();
        assert!(!reg.is_action_down(id_a, &input));
        assert!(!reg.is_action_down(id_c, &input));
        input.update_held_keys(&[VK_F5]);
        assert!(!reg.is_action_down(id_a, &input), "missing Ctrl modifier");
        input.update_held_keys(&[VK_CONTROL, VK_F5]);
        assert!(reg.is_action_down(id_a, &input));
        input.update_held_keys(&[]);
        assert!(!reg.is_action_down(id_a, &input));

        let mut pad = super::super::input::Pad::default();
        pad.buttons = PAD_RIGHT_SHOULDER;
        input.update_pad(0, Some(pad));
        assert!(!reg.is_action_down(id_a, &input));
        pad.buttons = PAD_RIGHT_SHOULDER | PAD_DPAD_LEFT;
        input.update_pad(0, Some(pad));
        assert!(reg.is_action_down(id_a, &input));
        input.update_pad(0, None);
        assert!(!reg.is_action_down(id_a, &input));
    }
}
