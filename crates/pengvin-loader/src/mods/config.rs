//! Host-managed typed mod configuration registry with atomic `.pengvin/config/<mod-id>.toml`
//! persistence and script-thread callback dispatch.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pengvin_mod::config::{
    ConfigBoolFn, ConfigButtonFn, ConfigChoiceFn, ConfigFloatFn, ConfigId, ConfigIntFn,
};

use super::packages::{is_valid_mod_id, write_file_atomic};

const MAX_KEY_BYTES: usize = 128;
const MAX_LABEL_BYTES: usize = 256;
const MAX_DESC_BYTES: usize = 1024;

/// Typed value and constraints of one registered config item.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigKind {
    Bool {
        value: bool,
        default: bool,
    },
    Int {
        value: i64,
        default: i64,
        min: i64,
        max: i64,
        step: i64,
    },
    Float {
        value: f64,
        default: f64,
        min: f64,
        max: f64,
        step: f64,
    },
    Choice {
        value: u32,
        default: u32,
        options: Vec<String>,
    },
    Button,
}

/// Read-only snapshot of one config item for the native Settings UI.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ConfigItemView {
    pub id: ConfigId,
    pub mod_id: String,
    pub key: String,
    pub label: String,
    pub description: String,
    pub kind: ConfigKind,
}

enum StoredKind {
    Bool {
        value: bool,
        default: bool,
        on_change: Option<ConfigBoolFn>,
    },
    Int {
        value: i64,
        default: i64,
        min: i64,
        max: i64,
        step: i64,
        on_change: Option<ConfigIntFn>,
    },
    Float {
        value: f64,
        default: f64,
        min: f64,
        max: f64,
        step: f64,
        on_change: Option<ConfigFloatFn>,
    },
    Choice {
        value: u32,
        default: u32,
        options: Vec<String>,
        on_change: Option<ConfigChoiceFn>,
    },
    Button {
        on_press: Option<ConfigButtonFn>,
    },
}

struct ConfigEntry {
    id: ConfigId,
    mod_id: String,
    key: String,
    label: String,
    description: String,
    user: usize,
    kind: StoredKind,
}

impl ConfigEntry {
    fn to_view(&self) -> ConfigItemView {
        let kind = match &self.kind {
            StoredKind::Bool { value, default, .. } => ConfigKind::Bool {
                value: *value,
                default: *default,
            },
            StoredKind::Int {
                value,
                default,
                min,
                max,
                step,
                ..
            } => ConfigKind::Int {
                value: *value,
                default: *default,
                min: *min,
                max: *max,
                step: *step,
            },
            StoredKind::Float {
                value,
                default,
                min,
                max,
                step,
                ..
            } => ConfigKind::Float {
                value: *value,
                default: *default,
                min: *min,
                max: *max,
                step: *step,
            },
            StoredKind::Choice {
                value,
                default,
                options,
                ..
            } => ConfigKind::Choice {
                value: *value,
                default: *default,
                options: options.clone(),
            },
            StoredKind::Button { .. } => ConfigKind::Button,
        };
        ConfigItemView {
            id: self.id,
            mod_id: self.mod_id.clone(),
            key: self.key.clone(),
            label: self.label.clone(),
            description: self.description.clone(),
            kind,
        }
    }
}

#[derive(Clone, Copy)]
enum PendingCallback {
    Bool {
        callback: ConfigBoolFn,
        user: usize,
        id: ConfigId,
        value: bool,
    },
    Int {
        callback: ConfigIntFn,
        user: usize,
        id: ConfigId,
        value: i64,
    },
    Float {
        callback: ConfigFloatFn,
        user: usize,
        id: ConfigId,
        value: f64,
    },
    Choice {
        callback: ConfigChoiceFn,
        user: usize,
        id: ConfigId,
        index: u32,
    },
    Button {
        callback: ConfigButtonFn,
        user: usize,
        id: ConfigId,
    },
}

impl PendingCallback {
    fn id(&self) -> ConfigId {
        match *self {
            Self::Bool { id, .. }
            | Self::Int { id, .. }
            | Self::Float { id, .. }
            | Self::Choice { id, .. }
            | Self::Button { id, .. } => id,
        }
    }
}

struct ConfigState {
    config_dir: PathBuf,
    sealed: bool,
    next_id: ConfigId,
    entries: Vec<ConfigEntry>,
    loaded_files: HashMap<String, toml::Table>,
    pending: Vec<PendingCallback>,
}

/// Host-managed typed settings registry for all loaded native mods.
///
/// Holds no process-global state; every instance is isolated to its `root` directory.
pub(crate) struct ConfigRegistry {
    state: Mutex<ConfigState>,
}

impl ConfigRegistry {
    /// Creates a registry backed by `<root>/.pengvin/config/<mod-id>.toml`.
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            state: Mutex::new(ConfigState {
                config_dir: root.join(".pengvin").join("config"),
                sealed: false,
                next_id: 1,
                entries: Vec::new(),
                loaded_files: HashMap::new(),
                pending: Vec::new(),
            }),
        }
    }

    /// Seals registration after mod initialization completes. Later `register_*` calls return `0`.
    pub(crate) fn seal_registration(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.sealed = true;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_bool(
        &self,
        mod_id: &str,
        key: &str,
        label: &str,
        description: &str,
        default_val: bool,
        on_change: Option<ConfigBoolFn>,
        user: usize,
    ) -> ConfigId {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some((id, clean_label)) = prepare_registration(&state, mod_id, key, label, description)
        else {
            return 0;
        };

        let saved = load_mod_table(&mut state, mod_id).get(key).cloned();
        let value = match saved {
            Some(toml::Value::Boolean(v)) => v,
            Some(_) => {
                tracing::warn!(
                    mod_id,
                    key,
                    "mods: expected bool in config TOML; using default"
                );
                default_val
            }
            None => default_val,
        };

        state.next_id = id + 1;
        state.entries.push(ConfigEntry {
            id,
            mod_id: mod_id.to_owned(),
            key: key.to_owned(),
            label: clean_label,
            description: description.to_owned(),
            user,
            kind: StoredKind::Bool {
                value,
                default: default_val,
                on_change,
            },
        });
        id
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_int(
        &self,
        mod_id: &str,
        key: &str,
        label: &str,
        description: &str,
        default_val: i64,
        min: i64,
        max: i64,
        step: i64,
        on_change: Option<ConfigIntFn>,
        user: usize,
    ) -> ConfigId {
        if min > max {
            return 0;
        }
        let default = default_val.clamp(min, max);
        let step = if step > 0 { step } else { 1 };

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some((id, clean_label)) = prepare_registration(&state, mod_id, key, label, description)
        else {
            return 0;
        };

        let saved = load_mod_table(&mut state, mod_id).get(key).cloned();
        let value = match saved {
            Some(toml::Value::Integer(v)) => {
                let clamped = v.clamp(min, max);
                if clamped != v {
                    tracing::warn!(
                        mod_id,
                        key,
                        persisted = v,
                        clamped,
                        min,
                        max,
                        "mods: persisted integer out of range in config TOML; clamping"
                    );
                }
                clamped
            }
            Some(_) => {
                tracing::warn!(
                    mod_id,
                    key,
                    "mods: expected integer in config TOML; using default"
                );
                default
            }
            None => default,
        };

        state.next_id = id + 1;
        state.entries.push(ConfigEntry {
            id,
            mod_id: mod_id.to_owned(),
            key: key.to_owned(),
            label: clean_label,
            description: description.to_owned(),
            user,
            kind: StoredKind::Int {
                value,
                default,
                min,
                max,
                step,
                on_change,
            },
        });
        id
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_float(
        &self,
        mod_id: &str,
        key: &str,
        label: &str,
        description: &str,
        default_val: f64,
        min: f64,
        max: f64,
        step: f64,
        on_change: Option<ConfigFloatFn>,
        user: usize,
    ) -> ConfigId {
        if !default_val.is_finite() || !min.is_finite() || !max.is_finite() || min > max {
            return 0;
        }
        let default = default_val.clamp(min, max);
        let step = if step.is_finite() && step > 0.0 {
            step
        } else if max > min {
            (max - min) / 100.0
        } else {
            0.1
        };

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some((id, clean_label)) = prepare_registration(&state, mod_id, key, label, description)
        else {
            return 0;
        };

        let saved = load_mod_table(&mut state, mod_id).get(key).cloned();
        let value = match saved {
            Some(toml::Value::Float(v)) if v.is_finite() => {
                let clamped = v.clamp(min, max);
                if clamped != v {
                    tracing::warn!(
                        mod_id,
                        key,
                        persisted = v,
                        clamped,
                        min,
                        max,
                        "mods: persisted float out of range in config TOML; clamping"
                    );
                }
                clamped
            }
            Some(toml::Value::Integer(v)) => {
                let raw = v as f64;
                let clamped = raw.clamp(min, max);
                if clamped != raw {
                    tracing::warn!(
                        mod_id,
                        key,
                        persisted = v,
                        clamped,
                        min,
                        max,
                        "mods: persisted float out of range in config TOML; clamping"
                    );
                }
                clamped
            }
            Some(_) => {
                tracing::warn!(
                    mod_id,
                    key,
                    "mods: expected float in config TOML; using default"
                );
                default
            }
            None => default,
        };

        state.next_id = id + 1;
        state.entries.push(ConfigEntry {
            id,
            mod_id: mod_id.to_owned(),
            key: key.to_owned(),
            label: clean_label,
            description: description.to_owned(),
            user,
            kind: StoredKind::Float {
                value,
                default,
                min,
                max,
                step,
                on_change,
            },
        });
        id
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_choice(
        &self,
        mod_id: &str,
        key: &str,
        label: &str,
        description: &str,
        options: Vec<String>,
        default_index: u32,
        on_change: Option<ConfigChoiceFn>,
        user: usize,
    ) -> ConfigId {
        if options.is_empty() || (default_index as usize) >= options.len() {
            return 0;
        }

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some((id, clean_label)) = prepare_registration(&state, mod_id, key, label, description)
        else {
            return 0;
        };

        let saved = load_mod_table(&mut state, mod_id).get(key).cloned();
        let value = match saved {
            Some(toml::Value::Integer(v)) if v >= 0 && (v as usize) < options.len() => v as u32,
            Some(_) => {
                tracing::warn!(
                    mod_id,
                    key,
                    "mods: out-of-range or invalid choice in config TOML; using default"
                );
                default_index
            }
            None => default_index,
        };

        state.next_id = id + 1;
        state.entries.push(ConfigEntry {
            id,
            mod_id: mod_id.to_owned(),
            key: key.to_owned(),
            label: clean_label,
            description: description.to_owned(),
            user,
            kind: StoredKind::Choice {
                value,
                default: default_index,
                options,
                on_change,
            },
        });
        id
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_button(
        &self,
        mod_id: &str,
        key: &str,
        label: &str,
        description: &str,
        on_press: Option<ConfigButtonFn>,
        user: usize,
    ) -> ConfigId {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some((id, clean_label)) = prepare_registration(&state, mod_id, key, label, description)
        else {
            return 0;
        };

        state.next_id = id + 1;
        state.entries.push(ConfigEntry {
            id,
            mod_id: mod_id.to_owned(),
            key: key.to_owned(),
            label: clean_label,
            description: description.to_owned(),
            user,
            kind: StoredKind::Button { on_press },
        });
        id
    }

    /// Removes all settings registered by `mod_id` (used when `pengvin_mod_entry` fails).
    pub(crate) fn rollback_mod(&self, mod_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed_ids = Vec::new();
        state.entries.retain(|entry| {
            if entry.mod_id == mod_id {
                removed_ids.push(entry.id);
                false
            } else {
                true
            }
        });
        state.loaded_files.remove(mod_id);
        if !removed_ids.is_empty() {
            state.pending.retain(|cb| !removed_ids.contains(&cb.id()));
        }
    }

    pub(crate) fn get_bool(&self, id: ConfigId) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match state.entries.iter().find(|e| e.id == id) {
            Some(ConfigEntry {
                kind: StoredKind::Bool { value, .. },
                ..
            }) => *value,
            _ => false,
        }
    }

    pub(crate) fn set_bool(&self, id: ConfigId, new_value: bool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        let StoredKind::Bool {
            value, on_change, ..
        } = &mut entry.kind
        else {
            return false;
        };
        if *value == new_value {
            return true;
        }
        *value = new_value;
        let mod_id = entry.mod_id.clone();
        let cb = on_change.map(|callback| PendingCallback::Bool {
            callback,
            user: entry.user,
            id,
            value: new_value,
        });
        if let Some(cb) = cb {
            state.pending.push(cb);
        }
        persist_mod_config(&state, &mod_id);
        true
    }

    pub(crate) fn get_int(&self, id: ConfigId) -> i64 {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match state.entries.iter().find(|e| e.id == id) {
            Some(ConfigEntry {
                kind: StoredKind::Int { value, .. },
                ..
            }) => *value,
            _ => 0,
        }
    }

    pub(crate) fn set_int(&self, id: ConfigId, raw_value: i64) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        let StoredKind::Int {
            value,
            min,
            max,
            on_change,
            ..
        } = &mut entry.kind
        else {
            return false;
        };
        let clamped = raw_value.clamp(*min, *max);
        if *value == clamped {
            return true;
        }
        *value = clamped;
        let mod_id = entry.mod_id.clone();
        let cb = on_change.map(|callback| PendingCallback::Int {
            callback,
            user: entry.user,
            id,
            value: clamped,
        });
        if let Some(cb) = cb {
            state.pending.push(cb);
        }
        persist_mod_config(&state, &mod_id);
        true
    }

    pub(crate) fn get_float(&self, id: ConfigId) -> f64 {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match state.entries.iter().find(|e| e.id == id) {
            Some(ConfigEntry {
                kind: StoredKind::Float { value, .. },
                ..
            }) => *value,
            _ => 0.0,
        }
    }

    pub(crate) fn set_float(&self, id: ConfigId, raw_value: f64) -> bool {
        if !raw_value.is_finite() {
            return false;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        let StoredKind::Float {
            value,
            min,
            max,
            on_change,
            ..
        } = &mut entry.kind
        else {
            return false;
        };
        let clamped = raw_value.clamp(*min, *max);
        if *value == clamped {
            return true;
        }
        *value = clamped;
        let mod_id = entry.mod_id.clone();
        let cb = on_change.map(|callback| PendingCallback::Float {
            callback,
            user: entry.user,
            id,
            value: clamped,
        });
        if let Some(cb) = cb {
            state.pending.push(cb);
        }
        persist_mod_config(&state, &mod_id);
        true
    }

    pub(crate) fn get_choice(&self, id: ConfigId) -> u32 {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match state.entries.iter().find(|e| e.id == id) {
            Some(ConfigEntry {
                kind: StoredKind::Choice { value, .. },
                ..
            }) => *value,
            _ => 0,
        }
    }

    pub(crate) fn set_choice(&self, id: ConfigId, index: u32) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        let StoredKind::Choice {
            value,
            options,
            on_change,
            ..
        } = &mut entry.kind
        else {
            return false;
        };
        if (index as usize) >= options.len() {
            return false;
        }
        if *value == index {
            return true;
        }
        *value = index;
        let mod_id = entry.mod_id.clone();
        let cb = on_change.map(|callback| PendingCallback::Choice {
            callback,
            user: entry.user,
            id,
            index,
        });
        if let Some(cb) = cb {
            state.pending.push(cb);
        }
        persist_mod_config(&state, &mod_id);
        true
    }

    pub(crate) fn trigger_button(&self, id: ConfigId) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.entries.iter().find(|e| e.id == id) else {
            return false;
        };
        let StoredKind::Button { on_press } = entry.kind else {
            return false;
        };
        let user = entry.user;
        if let Some(callback) = on_press {
            state
                .pending
                .push(PendingCallback::Button { callback, user, id });
        }
        true
    }

    /// Resets a single persisted setting to its default, queues `on_change` if its value changed,
    /// and persists `.pengvin/config/<mod-id>.toml` atomically. Returns `false` for unknown IDs
    /// or non-persisted button items.
    pub(crate) fn reset_item(&self, id: ConfigId) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        let (is_persisted, changed, cb) = reset_entry(entry);
        if !is_persisted {
            return false;
        }
        let mod_id = entry.mod_id.clone();
        if let Some(cb) = cb {
            state.pending.push(cb);
        }
        if changed {
            persist_mod_config(&state, &mod_id);
        }
        true
    }

    /// Resets all persisted settings of `mod_id` to their defaults, queues `on_change` for every
    /// setting whose value changed, and persists `.pengvin/config/<mod-id>.toml` atomically.
    #[allow(dead_code)]
    pub(crate) fn reset_mod(&self, mod_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut has_persisted = false;
        let mut queued = Vec::new();

        for entry in &mut state.entries {
            if entry.mod_id != mod_id {
                continue;
            }
            let (is_persisted, _, cb) = reset_entry(entry);
            has_persisted |= is_persisted;
            if let Some(cb) = cb {
                queued.push(cb);
            }
        }

        state.pending.extend(queued);
        if has_persisted {
            persist_mod_config(&state, mod_id);
        }
    }

    /// Resets all persisted settings across every mod to their defaults, queues `on_change` for
    /// every setting whose value changed, and persists each affected `.pengvin/config/<mod-id>.toml`.
    pub(crate) fn reset_all(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut persisted_mods: BTreeSet<String> = BTreeSet::new();
        let mut queued = Vec::new();

        for entry in &mut state.entries {
            let (is_persisted, _, cb) = reset_entry(entry);
            if is_persisted {
                persisted_mods.insert(entry.mod_id.clone());
            }
            if let Some(cb) = cb {
                queued.push(cb);
            }
        }

        state.pending.extend(queued);
        for mod_id in persisted_mods {
            persist_mod_config(&state, &mod_id);
        }
    }

    /// Returns sorted distinct `mod_id`s that have at least one registered config item.
    pub(crate) fn mods_with_configs(&self) -> Vec<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mods: BTreeSet<&str> = state.entries.iter().map(|e| e.mod_id.as_str()).collect();
        mods.into_iter().map(str::to_owned).collect()
    }

    /// Returns all config items registered by `mod_id` in registration order.
    pub(crate) fn items_for_mod(&self, mod_id: &str) -> Vec<ConfigItemView> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .entries
            .iter()
            .filter(|e| e.mod_id == mod_id)
            .map(ConfigEntry::to_view)
            .collect()
    }

    /// Invokes all queued change/button callbacks on the script tick thread with all locks dropped.
    pub(crate) fn drain_pending(&self) {
        let pending = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut state.pending)
        };
        for cb in pending {
            // SAFETY: callbacks and user pointers were registered by live mods and stay valid until shutdown.
            unsafe {
                match cb {
                    PendingCallback::Bool {
                        callback,
                        user,
                        id,
                        value,
                    } => callback(user, id, value),
                    PendingCallback::Int {
                        callback,
                        user,
                        id,
                        value,
                    } => callback(user, id, value),
                    PendingCallback::Float {
                        callback,
                        user,
                        id,
                        value,
                    } => callback(user, id, value),
                    PendingCallback::Choice {
                        callback,
                        user,
                        id,
                        index,
                    } => callback(user, id, index),
                    PendingCallback::Button { callback, user, id } => callback(user, id),
                }
            }
        }
    }
}

fn reset_entry(entry: &mut ConfigEntry) -> (bool, bool, Option<PendingCallback>) {
    match &mut entry.kind {
        StoredKind::Bool {
            value,
            default,
            on_change,
        } => {
            if *value != *default {
                *value = *default;
                let cb = on_change.map(|callback| PendingCallback::Bool {
                    callback,
                    user: entry.user,
                    id: entry.id,
                    value: *default,
                });
                (true, true, cb)
            } else {
                (true, false, None)
            }
        }
        StoredKind::Int {
            value,
            default,
            on_change,
            ..
        } => {
            if *value != *default {
                *value = *default;
                let cb = on_change.map(|callback| PendingCallback::Int {
                    callback,
                    user: entry.user,
                    id: entry.id,
                    value: *default,
                });
                (true, true, cb)
            } else {
                (true, false, None)
            }
        }
        StoredKind::Float {
            value,
            default,
            on_change,
            ..
        } => {
            if *value != *default {
                *value = *default;
                let cb = on_change.map(|callback| PendingCallback::Float {
                    callback,
                    user: entry.user,
                    id: entry.id,
                    value: *default,
                });
                (true, true, cb)
            } else {
                (true, false, None)
            }
        }
        StoredKind::Choice {
            value,
            default,
            on_change,
            ..
        } => {
            if *value != *default {
                *value = *default;
                let cb = on_change.map(|callback| PendingCallback::Choice {
                    callback,
                    user: entry.user,
                    id: entry.id,
                    index: *default,
                });
                (true, true, cb)
            } else {
                (true, false, None)
            }
        }
        StoredKind::Button { .. } => (false, false, None),
    }
}

fn prepare_registration(
    state: &ConfigState,
    mod_id: &str,
    key: &str,
    label: &str,
    description: &str,
) -> Option<(ConfigId, String)> {
    if state.sealed
        || !is_valid_mod_id(mod_id)
        || key.trim().is_empty()
        || key.len() > MAX_KEY_BYTES
        || label.len() > MAX_LABEL_BYTES
        || description.len() > MAX_DESC_BYTES
    {
        return None;
    }
    if state
        .entries
        .iter()
        .any(|e| e.mod_id == mod_id && e.key == key)
    {
        return None;
    }
    let id = state.next_id;
    id.checked_add(1)?;
    let clean_label = if label.trim().is_empty() {
        key.to_owned()
    } else {
        label.to_owned()
    };
    Some((id, clean_label))
}

fn mod_config_path(config_dir: &Path, mod_id: &str) -> PathBuf {
    config_dir.join(format!("{mod_id}.toml"))
}

fn load_mod_table<'a>(state: &'a mut ConfigState, mod_id: &str) -> &'a toml::Table {
    if !state.loaded_files.contains_key(mod_id) {
        let path = mod_config_path(&state.config_dir, mod_id);
        let table = match fs::read_to_string(&path) {
            Ok(raw) => match toml::from_str::<toml::Table>(&raw) {
                Ok(t) => t,
                Err(why) => {
                    tracing::warn!(
                        path = %path.display(),
                        mod_id,
                        %why,
                        "mods: malformed config TOML; using defaults"
                    );
                    toml::Table::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
            Err(why) => {
                tracing::warn!(
                    path = %path.display(),
                    mod_id,
                    %why,
                    "mods: could not read config TOML; using defaults"
                );
                toml::Table::new()
            }
        };
        state.loaded_files.insert(mod_id.to_owned(), table);
    }
    state
        .loaded_files
        .get(mod_id)
        .expect("mod config table just inserted")
}

fn persist_mod_config(state: &ConfigState, mod_id: &str) {
    let mut table = toml::Table::new();
    for entry in &state.entries {
        if entry.mod_id != mod_id {
            continue;
        }
        match &entry.kind {
            StoredKind::Bool { value, .. } => {
                table.insert(entry.key.clone(), toml::Value::Boolean(*value));
            }
            StoredKind::Int { value, .. } => {
                table.insert(entry.key.clone(), toml::Value::Integer(*value));
            }
            StoredKind::Float { value, .. } => {
                table.insert(entry.key.clone(), toml::Value::Float(*value));
            }
            StoredKind::Choice { value, .. } => {
                table.insert(entry.key.clone(), toml::Value::Integer(i64::from(*value)));
            }
            StoredKind::Button { .. } => {}
        }
    }

    let path = mod_config_path(&state.config_dir, mod_id);
    match toml::to_string_pretty(&table) {
        Ok(serialized) => {
            if let Err(why) = write_file_atomic(&path, serialized.as_bytes()) {
                tracing::warn!(path = %path.display(), mod_id, %why, "mods: failed writing config TOML");
            }
        }
        Err(why) => {
            tracing::warn!(mod_id, %why, "mods: failed serializing config TOML");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Event {
        Bool(ConfigId, bool),
        Int(ConfigId, i64),
        Float(ConfigId, f64),
        Choice(ConfigId, u32),
        Button(ConfigId),
    }

    unsafe extern "C" fn on_bool(user: usize, id: ConfigId, val: bool) {
        let log = unsafe { &*(user as *const Mutex<Vec<Event>>) };
        log.lock().unwrap().push(Event::Bool(id, val));
    }

    unsafe extern "C" fn on_int(user: usize, id: ConfigId, val: i64) {
        let log = unsafe { &*(user as *const Mutex<Vec<Event>>) };
        log.lock().unwrap().push(Event::Int(id, val));
    }

    unsafe extern "C" fn on_float(user: usize, id: ConfigId, val: f64) {
        let log = unsafe { &*(user as *const Mutex<Vec<Event>>) };
        log.lock().unwrap().push(Event::Float(id, val));
    }

    unsafe extern "C" fn on_choice(user: usize, id: ConfigId, idx: u32) {
        let log = unsafe { &*(user as *const Mutex<Vec<Event>>) };
        log.lock().unwrap().push(Event::Choice(id, idx));
    }

    unsafe extern "C" fn on_button(user: usize, id: ConfigId) {
        let log = unsafe { &*(user as *const Mutex<Vec<Event>>) };
        log.lock().unwrap().push(Event::Button(id));
    }

    unsafe extern "C" fn reentrant_bool(user: usize, id: ConfigId, _val: bool) {
        let (reg, observed) = unsafe { &*(user as *const (&ConfigRegistry, Mutex<Vec<bool>>)) };
        observed.lock().unwrap().push(reg.get_bool(id));
    }

    #[test]
    fn registration_covers_all_five_kinds_guards_seal_duplicates_and_rollback() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ConfigRegistry::new(tmp.path());

        let b = reg.register_bool("mod-a", "enabled", "Enabled", "", true, None, 0);
        let i = reg.register_int("mod-a", "count", "Count", "", 5, 0, 10, 1, None, 0);
        let f = reg.register_float("mod-a", "scale", "Scale", "", 1.5, 0.5, 3.0, 0.25, None, 0);
        let c = reg.register_choice(
            "mod-a",
            "mode",
            "Mode",
            "",
            vec!["Low".into(), "High".into()],
            1,
            None,
            0,
        );
        let btn = reg.register_button("mod-a", "run", "Run", "", None, 0);
        assert!(![b, i, f, c, btn].contains(&0));

        // Duplicate key on same mod rejected; same key on another mod succeeds.
        assert_eq!(
            reg.register_bool("mod-a", "enabled", "Dup", "", false, None, 0),
            0
        );
        let other_b = reg.register_bool("mod-b", "enabled", "Enabled", "", false, None, 0);
        assert_ne!(other_b, 0);

        // Invalid bounds/options rejected.
        assert_eq!(
            reg.register_int("mod-b", "bad_range", "Bad", "", 0, 10, 5, 1, None, 0),
            0
        );
        assert_eq!(
            reg.register_float(
                "mod-b",
                "bad_nan",
                "Bad",
                "",
                f64::NAN,
                0.0,
                1.0,
                0.1,
                None,
                0
            ),
            0
        );
        assert_eq!(
            reg.register_choice("mod-b", "empty_choice", "Bad", "", vec![], 0, None, 0),
            0
        );
        assert_eq!(
            reg.register_choice(
                "mod-b",
                "oob_default",
                "Bad",
                "",
                vec!["Only".into()],
                2,
                None,
                0
            ),
            0
        );

        assert_eq!(reg.mods_with_configs(), vec!["mod-a", "mod-b"]);
        assert_eq!(reg.items_for_mod("mod-a").len(), 5);

        // Rollback drops only mod-b.
        reg.rollback_mod("mod-b");
        assert_eq!(reg.mods_with_configs(), vec!["mod-a"]);
        assert!(reg.items_for_mod("mod-b").is_empty());

        // Seal blocks further registration.
        reg.seal_registration();
        assert_eq!(
            reg.register_bool("mod-a", "late", "Late", "", false, None, 0),
            0
        );
    }

    #[test]
    fn persisted_values_clamp_ranges_reset_oob_choice_and_handle_corrupt_toml() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join(".pengvin/config");
        fs::create_dir_all(&cfg_dir).unwrap();

        fs::write(
            cfg_dir.join("clamp-mod.toml"),
            r#"
flag = true
high_int = 999
low_int = -50
high_float = 42.5
low_float = -10.5
int_as_float = 2
oob_int_as_float = 999
oob_choice = 99
neg_choice = -1
valid_choice = 2
"#,
        )
        .unwrap();
        fs::write(cfg_dir.join("corrupt-mod.toml"), "[[[ broken toml").unwrap();

        let reg = ConfigRegistry::new(tmp.path());

        let flag = reg.register_bool("clamp-mod", "flag", "Flag", "", false, None, 0);
        let high_i = reg.register_int("clamp-mod", "high_int", "High", "", 5, 0, 10, 1, None, 0);
        let low_i = reg.register_int("clamp-mod", "low_int", "Low", "", 5, 0, 10, 1, None, 0);
        let high_f = reg.register_float(
            "clamp-mod",
            "high_float",
            "HighF",
            "",
            1.0,
            0.0,
            5.0,
            0.5,
            None,
            0,
        );
        let low_f = reg.register_float(
            "clamp-mod",
            "low_float",
            "LowF",
            "",
            1.0,
            0.0,
            5.0,
            0.5,
            None,
            0,
        );
        let int_f = reg.register_float(
            "clamp-mod",
            "int_as_float",
            "IntF",
            "",
            0.5,
            0.0,
            5.0,
            0.5,
            None,
            0,
        );
        let oob_int_f = reg.register_float(
            "clamp-mod",
            "oob_int_as_float",
            "OobIntF",
            "",
            0.5,
            0.0,
            5.0,
            0.5,
            None,
            0,
        );
        let opts = vec!["A".into(), "B".into(), "C".into()];
        let oob_c = reg.register_choice(
            "clamp-mod",
            "oob_choice",
            "OOB",
            "",
            opts.clone(),
            1,
            None,
            0,
        );
        let neg_c = reg.register_choice(
            "clamp-mod",
            "neg_choice",
            "Neg",
            "",
            opts.clone(),
            1,
            None,
            0,
        );
        let valid_c =
            reg.register_choice("clamp-mod", "valid_choice", "Valid", "", opts, 0, None, 0);
        let corrupt_b = reg.register_bool("corrupt-mod", "safe", "Safe", "", true, None, 0);

        assert!(reg.get_bool(flag));
        assert_eq!(reg.get_int(high_i), 10);
        assert_eq!(reg.get_int(low_i), 0);
        assert_eq!(reg.get_float(high_f), 5.0);
        assert_eq!(reg.get_float(low_f), 0.0);
        assert_eq!(reg.get_float(int_f), 2.0);
        assert_eq!(reg.get_float(oob_int_f), 5.0);
        assert_eq!(reg.get_choice(oob_c), 1);
        assert_eq!(reg.get_choice(neg_c), 1);
        assert_eq!(reg.get_choice(valid_c), 2);
        assert!(reg.get_bool(corrupt_b));
        // Corrupted file is left untouched until a setting is actually mutated.
        assert_eq!(
            fs::read_to_string(cfg_dir.join("corrupt-mod.toml")).unwrap(),
            "[[[ broken toml"
        );
    }

    #[test]
    fn mutations_persist_atomically_queue_callbacks_and_support_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let events: Mutex<Vec<Event>> = Mutex::new(Vec::new());
        let user = &raw const events as usize;

        let (b, i, f, c, btn);
        {
            let reg = ConfigRegistry::new(tmp.path());
            b = reg.register_bool("demo", "flag", "Flag", "", false, Some(on_bool), user);
            i = reg.register_int(
                "demo",
                "speed",
                "Speed",
                "",
                10,
                0,
                100,
                5,
                Some(on_int),
                user,
            );
            f = reg.register_float(
                "demo",
                "fov",
                "FOV",
                "",
                1.0,
                0.5,
                2.0,
                0.1,
                Some(on_float),
                user,
            );
            c = reg.register_choice(
                "demo",
                "preset",
                "Preset",
                "",
                vec!["Low".into(), "Med".into(), "High".into()],
                0,
                Some(on_choice),
                user,
            );
            btn = reg.register_button("demo", "apply", "Apply", "", Some(on_button), user);
            reg.seal_registration();

            assert!(reg.set_bool(b, true));
            assert!(reg.set_int(i, 250)); // clamped to 100
            assert!(reg.set_float(f, 1.75));
            assert!(!reg.set_float(f, f64::NAN));
            assert!(reg.set_choice(c, 2));
            assert!(!reg.set_choice(c, 9));
            assert!(reg.trigger_button(btn));
            assert!(!reg.trigger_button(b));

            // Callbacks are queued until drain_pending().
            assert!(events.lock().unwrap().is_empty());
            reg.drain_pending();
            assert_eq!(
                *events.lock().unwrap(),
                vec![
                    Event::Bool(b, true),
                    Event::Int(i, 100),
                    Event::Float(f, 1.75),
                    Event::Choice(c, 2),
                    Event::Button(btn),
                ]
            );
            events.lock().unwrap().clear();
        }

        // Reload in a fresh registry and confirm persisted values.
        let reloaded = ConfigRegistry::new(tmp.path());
        let b2 = reloaded.register_bool("demo", "flag", "Flag", "", false, Some(on_bool), user);
        let i2 = reloaded.register_int(
            "demo",
            "speed",
            "Speed",
            "",
            10,
            0,
            100,
            5,
            Some(on_int),
            user,
        );
        let f2 = reloaded.register_float(
            "demo",
            "fov",
            "FOV",
            "",
            1.0,
            0.5,
            2.0,
            0.1,
            Some(on_float),
            user,
        );
        let c2 = reloaded.register_choice(
            "demo",
            "preset",
            "Preset",
            "",
            vec!["Low".into(), "Med".into(), "High".into()],
            0,
            Some(on_choice),
            user,
        );
        assert!(reloaded.get_bool(b2));
        assert_eq!(reloaded.get_int(i2), 100);
        assert_eq!(reloaded.get_float(f2), 1.75);
        assert_eq!(reloaded.get_choice(c2), 2);

        // Reset restores defaults, queues change callbacks, and persists defaults to disk.
        reloaded.reset_mod("demo");
        reloaded.drain_pending();
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                Event::Bool(b2, false),
                Event::Int(i2, 10),
                Event::Float(f2, 1.0),
                Event::Choice(c2, 0),
            ]
        );

        let after_reset = ConfigRegistry::new(tmp.path());
        let i3 = after_reset.register_int("demo", "speed", "Speed", "", 10, 0, 100, 5, None, 0);
        assert_eq!(after_reset.get_int(i3), 10);
    }

    #[test]
    fn reset_item_and_reset_all_restore_defaults_across_mods() {
        let tmp = tempfile::tempdir().unwrap();
        let events: Mutex<Vec<Event>> = Mutex::new(Vec::new());
        let user = &raw const events as usize;

        let reg = ConfigRegistry::new(tmp.path());
        let a_flag = reg.register_bool("mod-a", "flag", "Flag", "", false, Some(on_bool), user);
        let a_int = reg.register_int("mod-a", "speed", "Speed", "", 10, 0, 100, 1, Some(on_int), user);
        let a_btn = reg.register_button("mod-a", "run", "Run", "", Some(on_button), user);
        let b_float =
            reg.register_float("mod-b", "scale", "Scale", "", 1.0, 0.5, 2.0, 0.1, Some(on_float), user);
        reg.seal_registration();

        assert!(reg.set_bool(a_flag, true));
        assert!(reg.set_int(a_int, 50));
        assert!(reg.set_float(b_float, 1.5));
        reg.drain_pending();
        events.lock().unwrap().clear();

        // Single-item reset restores only that item and rejects buttons / unknown IDs.
        assert!(!reg.reset_item(a_btn));
        assert!(!reg.reset_item(9999));
        assert!(reg.reset_item(a_flag));
        assert!(!reg.get_bool(a_flag));
        assert_eq!(reg.get_int(a_int), 50);
        assert_eq!(reg.get_float(b_float), 1.5);
        reg.drain_pending();
        assert_eq!(*events.lock().unwrap(), vec![Event::Bool(a_flag, false)]);
        events.lock().unwrap().clear();

        // Resetting an already-default item succeeds without queuing a redundant callback.
        assert!(reg.reset_item(a_flag));
        reg.drain_pending();
        assert!(events.lock().unwrap().is_empty());

        // `reset_all` resets remaining non-default items across all mods and persists to disk.
        reg.reset_all();
        assert_eq!(reg.get_int(a_int), 10);
        assert_eq!(reg.get_float(b_float), 1.0);
        reg.drain_pending();
        assert_eq!(
            *events.lock().unwrap(),
            vec![Event::Int(a_int, 10), Event::Float(b_float, 1.0)]
        );

        let reloaded = ConfigRegistry::new(tmp.path());
        let a_int_r = reloaded.register_int("mod-a", "speed", "Speed", "", 10, 0, 100, 1, None, 0);
        let b_float_r =
            reloaded.register_float("mod-b", "scale", "Scale", "", 1.0, 0.5, 2.0, 0.1, None, 0);
        assert_eq!(reloaded.get_int(a_int_r), 10);
        assert_eq!(reloaded.get_float(b_float_r), 1.0);
    }

    #[test]
    fn drain_pending_releases_internal_lock_before_invoking_callbacks() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ConfigRegistry::new(tmp.path());
        let ctx = (&reg, Mutex::new(Vec::<bool>::new()));
        let id = reg.register_bool(
            "demo",
            "reentrant",
            "Reentrant",
            "",
            false,
            Some(reentrant_bool),
            &raw const ctx as usize,
        );
        reg.seal_registration();

        assert!(reg.set_bool(id, true));
        reg.drain_pending();
        assert_eq!(*ctx.1.lock().unwrap(), vec![true]);
    }
}
