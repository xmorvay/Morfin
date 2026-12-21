//! Native Linux mod loader, ABI v1 host runtime, and native Settings bridge.
//!
//! Libraries stay loaded for the lifetime of the process (`dlclose` is intentionally avoided
//! because mods may spawn threads, install hooks, or register callbacks).

pub mod audio;
mod actions;
mod compat;
mod config;
mod draw2d;
mod events;
mod fibers;
mod input_ext;
mod natives_ext;
mod texture_layers;
mod file_hooks;
mod guard;
mod input;
mod last_load;
mod menu;
pub(crate) mod natives;
pub mod packages;
mod patches;
mod programs;
mod screens;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};

pub use config::ConfigKind;
pub use input_ext::{PAD_MASK_LEFT_TRIGGER, PAD_MASK_RIGHT_TRIGGER};
pub use last_load::{LastLoad, last_loads};
pub use packages::{
    DiscoveredMod, HookCollision, Inventory, ModFile, ModStatus, PackagePlan, abi_refusal, data_dir,
    discover as discover_packages, has_legacy_enabled_entries, inventory, migrate_legacy_state,
    save_enabled_override, switched_on,
};
pub use pengvin_mod as api;
pub use pengvin_mod::input::{Pad, PadVendor};
pub use pengvin_mod::overlay::{MeshVertex, Overlay, Utf8};

const MAX_TEXT_SCALE: f32 = 16.0;
/// A mod's text size is the em of ViceHook's Segoe UI Semibold as a fraction of the picture's
/// height, and mods lay out their rows by that font's widths. In it, `TEXT_SAMPLE` is this many em wide.
const TEXT_SAMPLE: &str = "The quick brown fox jumps over the lazy dog";
const TEXT_SAMPLE_EM: f32 = 20.764;

/// The overlay's scale for text of a mod's `size`: the one that draws `TEXT_SAMPLE` as wide as
/// ViceHook does. The overlay changes fonts with the scale and the picture's height, so every step
/// measures at the scale it would draw.
pub fn text_scale(surface: &Overlay, size: f32) -> f32 {
    let want = TEXT_SAMPLE_EM * size * surface.height;
    let mut scale = (size * surface.height / 16.0).clamp(0.25, MAX_TEXT_SCALE);
    let mut best = (f32::INFINITY, scale);
    for _ in 0..4 {
        let mut width = 0.0;
        unsafe {
            (surface.measure)(
                surface.ctx,
                Utf8::new(TEXT_SAMPLE),
                scale,
                &mut width,
                std::ptr::null_mut(),
            );
        }
        if !width.is_finite() || width <= 0.0 {
            break;
        }
        let miss = (width - want).abs();
        if miss < best.0 {
            best = (miss, scale);
        }
        scale = (scale * want / width).clamp(0.25, MAX_TEXT_SCALE);
    }
    best.1
}
/// One mod config item projected for the native Settings → PengVIn → Mods tab.
#[derive(Clone, Debug)]
pub struct ModConfigRow {
    pub id: u32,
    pub key: String,
    pub label: String,
    pub description: String,
    pub kind: ConfigKind,
}

/// One mod hotkey binding projected for the native Settings → PengVIn → Mods tab.
#[derive(Clone, Debug)]
pub struct ModHotkeyRow {
    pub id: u32,
    pub action_id: String,
    pub label: String,
    pub description: String,
    pub key_display: String,
    pub pad_display: String,
    pub combined_display: String,
    pub conflicts: Vec<String>,
    pub capturing: bool,
}

/// Per-mod section of settings and hotkeys for the native Settings → PengVIn → Mods tab.
#[derive(Clone, Debug)]
pub struct ModSettingsSection {
    pub mod_id: String,
    pub mod_name: String,
    pub configs: Vec<ModConfigRow>,
    pub hotkeys: Vec<ModHotkeyRow>,
}

use api::actions::{ActionDesc, ActionId, ActionsApi, ActionsExtApi, KeyChord, PadChord};
use api::config::{
    ConfigApi, ConfigBoolFn, ConfigButtonFn, ConfigChoiceFn, ConfigFloatFn, ConfigId, ConfigIntFn,
};
use api::events::{FileWatcher, PreUpscaleHookFn, WorldApi};
use api::gpu::{
    CardGrabNotifyFn, CardGrabTakeFn, CustomBc7PatchFn, ExternalOverlayProviderFn, GpuExtApi,
};
use api::hooks::{
    GuardedFn, HookCallback, HooksApi, MemoryApi, MemoryExtApi, ScriptObserverFn,
};
use api::{ABI_VERSION, ENTRY_SYMBOL, EntryFn, HostApi, LogLevel, ModCallbacks};

const MAX_LOG_BYTES: usize = 8192;
const MAX_TOAST_BYTES: usize = 1024;
const MAX_KEY_BYTES: usize = 128;
const MAX_LABEL_BYTES: usize = 256;
const MAX_DESC_BYTES: usize = 1024;
const MAX_CHOICE_OPTIONS: usize = 256;
const MAX_CHOICE_OPT_BYTES: usize = 256;
const MAX_PATTERN_BYTES: usize = 2048;
const MAX_PATCH_BYTES: usize = 4096;
const MAX_DETOUR_EXPECTED: usize = 64;
const MAX_STUB_BYTES: usize = 4096;
const MAX_VFS_PATH_BYTES: usize = 4096;
const MAX_VFS_DATA_BYTES: usize = 64 << 20;

const KEY_REPEAT_DELAY: Duration = Duration::from_millis(400);
const KEY_REPEAT_INTERVAL: Duration = Duration::from_millis(60);

/// Host-supplied GPU overlay, card-grab, and texture-override callbacks for ABI v1.1 `GpuExtApi`.
#[derive(Clone, Copy)]
pub struct GpuServices {
    pub set_external_overlay: fn(Option<ExternalOverlayProviderFn>, usize),
    pub card_grab_set_notify: fn(Option<CardGrabNotifyFn>, usize),
    pub card_grab_last_extent: fn() -> Option<(u32, u32)>,
    pub card_grab_request_cropped: fn(u32, Option<[u32; 4]>),
    pub card_grab_has_ready: fn() -> bool,
    pub card_grab_take_cropped: fn() -> Option<(u32, u32, u32, Option<[u32; 4]>, Vec<u8>)>,
    pub tex_set_enabled: fn(bool),
    pub tex_enabled: fn() -> bool,
    pub tex_set_mask_colours_styled:
        fn(u64, [Option<[u8; 3]>; 3], Option<[u8; 3]>, u8) -> bool,
    pub tex_set_eye_scope: fn(u8) -> bool,
    pub tex_set_eye_colour: fn(u8, Option<[u8; 3]>) -> bool,
    pub tex_set_player_eye: fn(Option<[u8; 3]>) -> bool,
    pub tex_private_eye_texture: fn() -> u64,
    pub tex_register_custom_bc7: fn(u64, f32, f32, CustomBc7PatchFn, usize),
    pub tex_bump_custom_bc7: fn(u64) -> bool,
    /// `(owner, width, height, rgba, boxes)`: the owner's layer over RGBA8 textures of that size.
    pub layer_set: fn(usize, u32, u32, Vec<u8>, Vec<[u32; 4]>) -> bool,
    pub layer_clear: fn(usize, u32, u32) -> bool,
    pub layer_clear_owner: fn(usize),
    pub layer_laid: fn(usize, u32, u32) -> u64,
    /// Memory the card reads, for the pixels mods paint on screens.
    pub screen_memory: crate::screens::MakeMemory,
}

impl GpuServices {
    pub fn noop() -> Self {
        fn noop_ext(_: Option<ExternalOverlayProviderFn>, _: usize) {}
        fn noop_cg_notify(_: Option<CardGrabNotifyFn>, _: usize) {}
        fn noop_cg_extent() -> Option<(u32, u32)> {
            None
        }
        fn noop_cg_req(_: u32, _: Option<[u32; 4]>) {}
        fn noop_bool0() -> bool {
            false
        }
        fn noop_cg_take() -> Option<(u32, u32, u32, Option<[u32; 4]>, Vec<u8>)> {
            None
        }
        fn noop_set_bool(_: bool) {}
        fn noop_mask(_: u64, _: [Option<[u8; 3]>; 3], _: Option<[u8; 3]>, _: u8) -> bool {
            false
        }
        fn noop_u8_bool(_: u8) -> bool {
            false
        }
        fn noop_eye_colour(_: u8, _: Option<[u8; 3]>) -> bool {
            false
        }
        fn noop_player_eye(_: Option<[u8; 3]>) -> bool {
            false
        }
        fn noop_u64_0() -> u64 {
            0
        }
        fn noop_reg_bc7(_: u64, _: f32, _: f32, _: CustomBc7PatchFn, _: usize) {}
        fn noop_u64_bool(_: u64) -> bool {
            false
        }
        fn noop_layer_set(_: usize, _: u32, _: u32, _: Vec<u8>, _: Vec<[u32; 4]>) -> bool {
            false
        }
        fn noop_layer_clear(_: usize, _: u32, _: u32) -> bool {
            false
        }
        fn noop_layer_owner(_: usize) {}
        fn noop_layer_laid(_: usize, _: u32, _: u32) -> u64 {
            0
        }
        fn noop_memory(_: usize) -> Option<Box<dyn crate::screens::Memory>> {
            None
        }
        Self {
            set_external_overlay: noop_ext,
            card_grab_set_notify: noop_cg_notify,
            card_grab_last_extent: noop_cg_extent,
            card_grab_request_cropped: noop_cg_req,
            card_grab_has_ready: noop_bool0,
            card_grab_take_cropped: noop_cg_take,
            tex_set_enabled: noop_set_bool,
            tex_enabled: noop_bool0,
            tex_set_mask_colours_styled: noop_mask,
            tex_set_eye_scope: noop_u8_bool,
            tex_set_eye_colour: noop_eye_colour,
            tex_set_player_eye: noop_player_eye,
            tex_private_eye_texture: noop_u64_0,
            tex_register_custom_bc7: noop_reg_bc7,
            tex_bump_custom_bc7: noop_u64_bool,
            layer_set: noop_layer_set,
            layer_clear: noop_layer_clear,
            layer_clear_owner: noop_layer_owner,
            layer_laid: noop_layer_laid,
            screen_memory: noop_memory,
        }
    }
}

/// Host-supplied audio, VFS, VRAM, and GPU callbacks passed into [`load`].
#[derive(Clone, Copy)]
pub struct HostServices {
    pub play_clip: audio::Play,
    pub open_stream: audio::OpenStream,
    pub register_pcm_tap: audio::RegisterPcmTap,
    pub unregister_pcm_tap: audio::UnregisterPcmTap,
    pub clear_pcm_taps: fn(),
    pub register_vfs_override: fn(&str, u64, Vec<u8>) -> u64,
    pub unregister_vfs_override: fn(u64) -> bool,
    pub clear_vfs_overrides: fn(),
    pub register_pre_upscale: fn(PreUpscaleHookFn, usize) -> u64,
    pub unregister_pre_upscale: fn(u64) -> bool,
    pub clear_pre_upscale: fn(),
    pub notify_vram_write: fn(usize, usize) -> u64,
    pub gpu: GpuServices,
}

impl HostServices {
    pub fn noop() -> Self {
        fn noop_play(_: u32, _: u16, _: &[f32], _: f32) -> Option<Box<dyn audio::Clip>> {
            None
        }
        fn noop_open_stream(_: u32, _: u16, _: f32) -> Option<Box<dyn audio::StreamSink>> {
            None
        }
        fn noop_reg_tap(_: api::audio::PcmTapFn, _: usize) -> u64 {
            0
        }
        fn noop_unreg_u64(_: u64) -> bool {
            false
        }
        fn noop_clear() {}
        fn noop_reg_vfs(_: &str, _: u64, _: Vec<u8>) -> u64 {
            0
        }
        fn noop_reg_pre(_: PreUpscaleHookFn, _: usize) -> u64 {
            0
        }
        fn noop_vram_write(_: usize, _: usize) -> u64 {
            0
        }
        Self {
            play_clip: noop_play,
            open_stream: noop_open_stream,
            register_pcm_tap: noop_reg_tap,
            unregister_pcm_tap: noop_unreg_u64,
            clear_pcm_taps: noop_clear,
            register_vfs_override: noop_reg_vfs,
            unregister_vfs_override: noop_unreg_u64,
            clear_vfs_overrides: noop_clear,
            register_pre_upscale: noop_reg_pre,
            unregister_pre_upscale: noop_unreg_u64,
            clear_pre_upscale: noop_clear,
            notify_vram_write: noop_vram_write,
            gpu: GpuServices::noop(),
        }
    }

    fn audio_host(self) -> audio::AudioHost {
        audio::AudioHost {
            play_clip: self.play_clip,
            open_stream: self.open_stream,
            register_pcm_tap: self.register_pcm_tap,
            unregister_pcm_tap: self.unregister_pcm_tap,
        }
    }
}

struct ScriptObserverEntry {
    handle: u64,
    mod_id: String,
    cb: ScriptObserverFn,
    user: usize,
}

struct ScriptObservers {
    next_handle: AtomicU64,
    count: AtomicUsize,
    entries: Mutex<Vec<ScriptObserverEntry>>,
}

impl ScriptObservers {
    fn new() -> Self {
        Self {
            next_handle: AtomicU64::new(1),
            count: AtomicUsize::new(0),
            entries: Mutex::new(Vec::new()),
        }
    }

    fn register(&self, mod_id: &str, cb: ScriptObserverFn, user: usize) -> u64 {
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        if handle == 0 {
            return 0;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.push(ScriptObserverEntry {
            handle,
            mod_id: mod_id.to_owned(),
            cb,
            user,
        });
        self.count.store(entries.len(), Ordering::Release);
        handle
    }

    fn unregister(&self, mod_id: &str, handle: u64) -> bool {
        if handle == 0 {
            return false;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pos) = entries
            .iter()
            .position(|e| e.handle == handle && e.mod_id == mod_id)
        else {
            return false;
        };
        entries.swap_remove(pos);
        self.count.store(entries.len(), Ordering::Release);
        true
    }

    fn remove_mod(&self, mod_id: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|e| e.mod_id != mod_id);
        self.count.store(entries.len(), Ordering::Release);
    }

    fn has_any(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
    }

    fn notify(&self, thread: usize, frame: u32) -> bool {
        if !self.has_any() {
            return false;
        }
        let snapshot: Vec<(ScriptObserverFn, usize)> = {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            entries.iter().map(|e| (e.cb, e.user)).collect()
        };
        let mut wants_more = false;
        natives::during_tick(|| {
            for (cb, user) in snapshot {
                // SAFETY: callback and user pointer are registered by a live mod and cleaned up on shutdown.
                if unsafe { cb(user, thread, frame) } {
                    wants_more = true;
                }
            }
        });
        wants_more
    }
}

struct LogWorkerState {
    closed: bool,
    tx: Option<mpsc::Sender<(String, String)>>,
    thread: Option<JoinHandle<()>>,
}

/// Asynchronous per-mod log writer backed by `<root>/.pengvin/logs/<mod-id>.log`.
///
/// Spawns its background writer thread lazily on the first log line so silent sessions and
/// tests incur zero thread overhead.
struct LogWorker {
    root: PathBuf,
    state: Mutex<LogWorkerState>,
}

impl LogWorker {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            state: Mutex::new(LogWorkerState {
                closed: false,
                tx: None,
                thread: None,
            }),
        }
    }

    fn write_line(&self, mod_id: &str, level: LogLevel, msg: &str) {
        let tag = match level {
            LogLevel::Error => {
                tracing::error!(mod_id, "{msg}");
                "ERROR"
            }
            LogLevel::Warn => {
                tracing::warn!(mod_id, "{msg}");
                "WARN"
            }
            LogLevel::Info => "INFO",
            LogLevel::Debug => "DEBUG",
        };
        let line = format!("[{tag}] {msg}");
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        if state.tx.is_none() {
            let (tx, rx) = mpsc::channel::<(String, String)>();
            let root = self.root.clone();
            match std::thread::Builder::new()
                .name("mod-log".into())
                .spawn(move || {
                    let mut files: HashMap<String, std::fs::File> = HashMap::new();
                    for (id, text) in rx {
                        let file = match files.entry(id) {
                            std::collections::hash_map::Entry::Occupied(occ) => occ.into_mut(),
                            std::collections::hash_map::Entry::Vacant(vac) => {
                                let Ok(path) = packages::mod_log_path(&root, vac.key()) else {
                                    continue;
                                };
                                let Ok(opened) =
                                    OpenOptions::new().create(true).append(true).open(&path)
                                else {
                                    continue;
                                };
                                vac.insert(opened)
                            }
                        };
                        let _ = writeln!(file, "{text}");
                    }
                }) {
                Ok(handle) => {
                    state.tx = Some(tx);
                    state.thread = Some(handle);
                }
                Err(_) => return,
            }
        }
        if let Some(tx) = &state.tx {
            let _ = tx.send((mod_id.to_owned(), line));
        }
    }

    fn shutdown(&self) {
        let thread = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.tx.take();
            state.thread.take()
        };
        if let Some(handle) = thread {
            let _ = handle.join();
        }
    }
}

struct PinnedHostApi(Box<HostApi>);

// SAFETY: `HostApi` is immutable after construction and its embedded `Utf8` views point to
// pinned immutable strings inside the sibling `Box<ModContext>`.
unsafe impl Send for PinnedHostApi {}
unsafe impl Sync for PinnedHostApi {}

struct StagingSlot(Mutex<Option<patches::Changes>>);

// SAFETY: `patches::Changes` is accessed exclusively under its mutex during serial `load()`
// initialization and cleared (`None`) before `ModRuntime` is published; any `gate` pointers
// stored inside `Changes` point to process-live `AtomicU64` gates per the ABI v1 contract.
unsafe impl Send for StagingSlot {}
unsafe impl Sync for StagingSlot {}

struct ModContext {
    mod_id: String,
    data_dir: String,
    mod_dir: String,
    actions: Arc<actions::ActionRegistry>,
    config: Arc<config::ConfigRegistry>,
    toasts: Arc<menu::ToastQueue>,
    staging: Arc<StagingSlot>,
    script_observers: Arc<ScriptObservers>,
    fibers: Arc<fibers::Scheduler>,
    draw2d: draw2d::Client,
    input: input::Client,
    audio: audio::Client,
    events: events::Client,
    watchers: file_hooks::Watchers,
    screens: screens::Watchers,
    /// Its programs may have the network: see [`DiscoveredMod::network`].
    network: bool,
    services: HostServices,
    vfs_overrides: Mutex<Vec<u64>>,
    pre_upscale_hooks: Mutex<Vec<u64>>,
    owns_external_overlay: AtomicBool,
    owns_card_grab_notify: AtomicBool,
    closed: AtomicBool,
    log_worker: Arc<LogWorker>,
}

impl ModContext {
    /// # Safety
    /// `self` must be pinned on the heap and outlive all uses of the returned [`HostApi`].
    unsafe fn build_host_api(&self, base: usize, image_size: u32, timestamp: u32) -> HostApi {
        let ctx_ptr = std::ptr::from_ref(self) as usize;
        HostApi {
            abi_version: ABI_VERSION,
            size: size_of::<HostApi>() as u32,
            title_base: base,
            title_image_size: image_size,
            title_timestamp: timestamp,
            mod_id: Utf8::new(&self.mod_id),
            data_dir: Utf8::new(&self.data_dir),
            ctx: ctx_ptr,
            log: log_ffi,
            toast: toast_ffi,
            actions: ActionsApi {
                ctx: ctx_ptr,
                register: actions_register_ffi,
            },
            config: ConfigApi {
                ctx: ctx_ptr,
                register_bool: config_register_bool_ffi,
                register_int: config_register_int_ffi,
                register_float: config_register_float_ffi,
                register_choice: config_register_choice_ffi,
                register_button: config_register_button_ffi,
                get_bool: config_get_bool_ffi,
                set_bool: config_set_bool_ffi,
                get_int: config_get_int_ffi,
                set_int: config_set_int_ffi,
                get_float: config_get_float_ffi,
                set_float: config_set_float_ffi,
                get_choice: config_get_choice_ffi,
                set_choice: config_set_choice_ffi,
            },
            natives: natives::api(),
            memory: MemoryApi {
                read: memory_read_ffi,
                write: memory_write_ffi,
                is_readable: memory_is_readable_ffi,
                find_pattern: memory_find_pattern_ffi,
                call_win64: memory_call_win64_ffi,
                title_tls_block: memory_title_tls_block_ffi,
                win32_tid: memory_win32_tid_ffi,
            },
            hooks: HooksApi {
                ctx: ctx_ptr,
                stage_patch: hooks_stage_patch_ffi,
                stage_entry: hooks_stage_entry_ffi,
                stage_call: hooks_stage_call_ffi,
                install_detour: hooks_install_detour_ffi,
                remove_detour: hooks_remove_detour_ffi,
                trampoline_for: hooks_trampoline_for_ffi,
                alloc_near_stub: hooks_alloc_near_stub_ffi,
            },
            // SAFETY: `self` is pinned for the lifetime of `HostApi`.
            input: unsafe { self.input.api() },
            audio: unsafe { self.audio.api() },
            events: unsafe { self.events.api() },
            world: WorldApi {
                ctx: ctx_ptr,
                watch_files: world_watch_files_ffi,
                unwatch_files: world_unwatch_files_ffi,
                register_vfs_override: world_register_vfs_override_ffi,
                unregister_vfs_override: world_unregister_vfs_override_ffi,
                register_pre_upscale: world_register_pre_upscale_ffi,
                unregister_pre_upscale: world_unregister_pre_upscale_ffi,
            },
            mod_dir: Utf8::new(&self.mod_dir),
            actions_ext: ActionsExtApi {
                ctx: ctx_ptr,
                is_down: actions_ext_is_down_ffi,
                get_binding: actions_ext_get_binding_ffi,
                format_binding: actions_ext_format_binding_ffi,
            },
            memory_ext: MemoryExtApi {
                ctx: ctx_ptr,
                run_guarded: memory_ext_run_guarded_ffi,
                current_script_thread: memory_ext_current_script_thread_ffi,
                register_script_observer: memory_ext_register_script_observer_ffi,
                unregister_script_observer: memory_ext_unregister_script_observer_ffi,
                patch_live: memory_ext_patch_live_ffi,
                output_size: memory_ext_output_size_ffi,
            },
            gpu_ext: GpuExtApi {
                ctx: ctx_ptr,
                set_external_overlay: gpu_ext_set_external_overlay_ffi,
                card_grab_set_notify: gpu_ext_card_grab_set_notify_ffi,
                card_grab_last_extent: gpu_ext_card_grab_last_extent_ffi,
                card_grab_request_cropped: gpu_ext_card_grab_request_cropped_ffi,
                card_grab_has_ready: gpu_ext_card_grab_has_ready_ffi,
                card_grab_take_cropped: gpu_ext_card_grab_take_cropped_ffi,
                tex_set_enabled: gpu_ext_tex_set_enabled_ffi,
                tex_enabled: gpu_ext_tex_enabled_ffi,
                tex_set_mask_colours_styled: gpu_ext_tex_set_mask_colours_styled_ffi,
                tex_set_eye_scope: gpu_ext_tex_set_eye_scope_ffi,
                tex_set_eye_colour: gpu_ext_tex_set_eye_colour_ffi,
                tex_set_player_eye: gpu_ext_tex_set_player_eye_ffi,
                tex_private_eye_texture: gpu_ext_tex_private_eye_texture_ffi,
                tex_register_custom_bc7: gpu_ext_tex_register_custom_bc7_ffi,
                tex_bump_custom_bc7: gpu_ext_tex_bump_custom_bc7_ffi,
            },
            fibers: fibers::api(ctx_ptr),
            draw2d: draw2d::api(ctx_ptr),
            input_ext: input_ext::api(ctx_ptr),
            natives_ext: natives_ext::api(ctx_ptr),
            texture_layers: texture_layers::api(ctx_ptr),
            screens: self.screens.api(),
            programs: programs::api(self.network),
        }
    }

    fn close_resources(&self) {
        self.closed.store(true, Ordering::Release);
        self.script_observers.remove_mod(&self.mod_id);
        self.fibers.cancel_owner(std::ptr::from_ref(self) as usize);
        self.draw2d.close();
        (self.services.gpu.layer_clear_owner)(std::ptr::from_ref(self) as usize);
        if self.owns_external_overlay.swap(false, Ordering::AcqRel) {
            (self.services.gpu.set_external_overlay)(None, 0);
        }
        if self.owns_card_grab_notify.swap(false, Ordering::AcqRel) {
            (self.services.gpu.card_grab_set_notify)(None, 0);
        }
        self.input.close();
        self.events.close();
        self.audio.close();
        self.watchers.unwatch_all();
        self.screens.close();
        let vfs = std::mem::take(&mut *self.vfs_overrides.lock().unwrap_or_else(|e| e.into_inner()));
        for handle in vfs {
            (self.services.unregister_vfs_override)(handle);
        }
        let pre =
            std::mem::take(&mut *self.pre_upscale_hooks.lock().unwrap_or_else(|e| e.into_inner()));
        for handle in pre {
            (self.services.unregister_pre_upscale)(handle);
        }
    }
}

// --- Core & Toast FFI trampolines ---

// SAFETY: `ctx` is a live pinned `ModContext` pointer when non-zero.
unsafe fn mod_ctx<'a>(ctx: usize) -> Option<&'a ModContext> {
    (ctx != 0).then(|| unsafe { &*(ctx as *const ModContext) })
}

unsafe extern "C" fn log_ffi(ctx: usize, level: u8, msg: Utf8) {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return;
    };
    let Some(text) = (unsafe { msg.text(MAX_LOG_BYTES) }) else {
        return;
    };
    c.log_worker
        .write_line(&c.mod_id, LogLevel::from_u8(level), text);
}

unsafe extern "C" fn toast_ffi(ctx: usize, msg: Utf8, duration_ms: u32) {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return;
    };
    let Some(text) = (unsafe { msg.text(MAX_TOAST_BYTES) }) else {
        return;
    };
    c.toasts.push(text, duration_ms);
}

// --- Actions FFI trampoline ---

unsafe extern "C" fn actions_register_ffi(ctx: usize, desc: *const ActionDesc) -> ActionId {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    if desc.is_null() || !desc.is_aligned() {
        return 0;
    }
    // SAFETY: check the leading `size` field before reading the full `ActionDesc`.
    let size = unsafe { (&raw const (*desc).size).read() };
    if (size as usize) < size_of::<ActionDesc>() {
        return 0;
    }
    // SAFETY: `desc` is aligned, non-null, and covers at least `size_of::<ActionDesc>()`.
    let desc_ref = unsafe { &*desc };
    unsafe { c.actions.register(&c.mod_id, desc_ref) }
}

unsafe extern "C" fn actions_ext_is_down_ffi(ctx: usize, id: ActionId) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    c.actions.is_action_down(id, c.input.state())
}

unsafe extern "C" fn actions_ext_get_binding_ffi(
    ctx: usize,
    id: ActionId,
    out_key: *mut KeyChord,
    out_pad: *mut PadChord,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if (!out_key.is_null() && !out_key.is_aligned())
        || (!out_pad.is_null() && !out_pad.is_aligned())
    {
        return false;
    }
    let Some((key, pad)) = c.actions.get_binding(id) else {
        return false;
    };
    if !out_key.is_null() {
        // SAFETY: validated non-null and aligned writable slot lent by the caller.
        unsafe { out_key.write(key) };
    }
    if !out_pad.is_null() {
        // SAFETY: validated non-null and aligned writable slot lent by the caller.
        unsafe { out_pad.write(pad) };
    }
    true
}

unsafe extern "C" fn actions_ext_format_binding_ffi(
    ctx: usize,
    id: ActionId,
    buf: *mut u8,
    cap: usize,
) -> usize {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    let Some(formatted) = c.actions.format_binding(id) else {
        return 0;
    };
    let bytes = formatted.as_bytes();
    if !buf.is_null() && cap > 0 {
        let n = bytes.len().min(cap);
        // SAFETY: caller lends writable `buf[..cap]`.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n) };
    }
    bytes.len()
}

// --- Config FFI trampolines ---

unsafe extern "C" fn config_register_bool_ffi(
    ctx: usize,
    key: Utf8,
    label: Utf8,
    description: Utf8,
    default_val: bool,
    on_change: Option<ConfigBoolFn>,
    user: usize,
) -> ConfigId {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    let (Some(key), Some(label), Some(desc)) = (
        unsafe { key.text(MAX_KEY_BYTES) },
        unsafe { label.text(MAX_LABEL_BYTES) },
        unsafe { description.text(MAX_DESC_BYTES) },
    ) else {
        return 0;
    };
    c.config
        .register_bool(&c.mod_id, key, label, desc, default_val, on_change, user)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn config_register_int_ffi(
    ctx: usize,
    key: Utf8,
    label: Utf8,
    description: Utf8,
    default_val: i64,
    min: i64,
    max: i64,
    step: i64,
    on_change: Option<ConfigIntFn>,
    user: usize,
) -> ConfigId {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    let (Some(key), Some(label), Some(desc)) = (
        unsafe { key.text(MAX_KEY_BYTES) },
        unsafe { label.text(MAX_LABEL_BYTES) },
        unsafe { description.text(MAX_DESC_BYTES) },
    ) else {
        return 0;
    };
    c.config.register_int(
        &c.mod_id,
        key,
        label,
        desc,
        default_val,
        min,
        max,
        step,
        on_change,
        user,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn config_register_float_ffi(
    ctx: usize,
    key: Utf8,
    label: Utf8,
    description: Utf8,
    default_val: f64,
    min: f64,
    max: f64,
    step: f64,
    on_change: Option<ConfigFloatFn>,
    user: usize,
) -> ConfigId {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    let (Some(key), Some(label), Some(desc)) = (
        unsafe { key.text(MAX_KEY_BYTES) },
        unsafe { label.text(MAX_LABEL_BYTES) },
        unsafe { description.text(MAX_DESC_BYTES) },
    ) else {
        return 0;
    };
    c.config.register_float(
        &c.mod_id,
        key,
        label,
        desc,
        default_val,
        min,
        max,
        step,
        on_change,
        user,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn config_register_choice_ffi(
    ctx: usize,
    key: Utf8,
    label: Utf8,
    description: Utf8,
    options: *const Utf8,
    option_count: usize,
    default_index: u32,
    on_change: Option<ConfigChoiceFn>,
    user: usize,
) -> ConfigId {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    if option_count == 0
        || option_count > MAX_CHOICE_OPTIONS
        || options.is_null()
        || !options.is_aligned()
    {
        return 0;
    }
    let (Some(key), Some(label), Some(desc)) = (
        unsafe { key.text(MAX_KEY_BYTES) },
        unsafe { label.text(MAX_LABEL_BYTES) },
        unsafe { description.text(MAX_DESC_BYTES) },
    ) else {
        return 0;
    };
    // SAFETY: `options` is non-null, aligned, and points to `option_count` readable `Utf8` views.
    let views = unsafe { std::slice::from_raw_parts(options, option_count) };
    let mut parsed = Vec::with_capacity(option_count);
    for view in views {
        let Some(opt) = (unsafe { view.text(MAX_CHOICE_OPT_BYTES) }) else {
            return 0;
        };
        parsed.push(opt.to_owned());
    }
    c.config.register_choice(
        &c.mod_id,
        key,
        label,
        desc,
        parsed,
        default_index,
        on_change,
        user,
    )
}

unsafe extern "C" fn config_register_button_ffi(
    ctx: usize,
    key: Utf8,
    label: Utf8,
    description: Utf8,
    on_press: Option<ConfigButtonFn>,
    user: usize,
) -> ConfigId {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    let (Some(key), Some(label), Some(desc)) = (
        unsafe { key.text(MAX_KEY_BYTES) },
        unsafe { label.text(MAX_LABEL_BYTES) },
        unsafe { description.text(MAX_DESC_BYTES) },
    ) else {
        return 0;
    };
    c.config
        .register_button(&c.mod_id, key, label, desc, on_press, user)
}

extern "C" fn config_get_bool_ffi(ctx: usize, id: ConfigId) -> bool {
    unsafe { mod_ctx(ctx) }.is_some_and(|c| c.config.get_bool(id))
}

extern "C" fn config_set_bool_ffi(ctx: usize, id: ConfigId, value: bool) -> bool {
    unsafe { mod_ctx(ctx) }.is_some_and(|c| c.config.set_bool(id, value))
}

extern "C" fn config_get_int_ffi(ctx: usize, id: ConfigId) -> i64 {
    unsafe { mod_ctx(ctx) }.map_or(0, |c| c.config.get_int(id))
}

extern "C" fn config_set_int_ffi(ctx: usize, id: ConfigId, value: i64) -> bool {
    unsafe { mod_ctx(ctx) }.is_some_and(|c| c.config.set_int(id, value))
}

extern "C" fn config_get_float_ffi(ctx: usize, id: ConfigId) -> f64 {
    unsafe { mod_ctx(ctx) }.map_or(0.0, |c| c.config.get_float(id))
}

extern "C" fn config_set_float_ffi(ctx: usize, id: ConfigId, value: f64) -> bool {
    unsafe { mod_ctx(ctx) }.is_some_and(|c| c.config.set_float(id, value))
}

extern "C" fn config_get_choice_ffi(ctx: usize, id: ConfigId) -> u32 {
    unsafe { mod_ctx(ctx) }.map_or(0, |c| c.config.get_choice(id))
}

extern "C" fn config_set_choice_ffi(ctx: usize, id: ConfigId, index: u32) -> bool {
    unsafe { mod_ctx(ctx) }.is_some_and(|c| c.config.set_choice(id, index))
}

// --- Memory FFI trampolines ---

unsafe extern "C" fn memory_read_ffi(address: usize, out: *mut u8, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    if out.is_null()
        || len > isize::MAX as usize
        || (out as usize).checked_add(len).is_none()
        || address
            .checked_add(len)
            .and_then(|end| end.checked_add(15))
            .is_none()
    {
        return false;
    }
    // SAFETY: `out` is non-null, `len <= isize::MAX`, and `[out, out + len)` does not wrap.
    crate::title_read::read(address as u64, unsafe {
        std::slice::from_raw_parts_mut(out, len)
    })
}

static NOTIFY_VRAM_WRITE: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn memory_write_ffi(address: usize, data: *const u8, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    if data.is_null()
        || len > isize::MAX as usize
        || (data as usize).checked_add(len).is_none()
        || address.checked_add(len).is_none()
    {
        return false;
    }
    // SAFETY: `data` is non-null, `len <= isize::MAX`, and `[data, data + len)` does not wrap.
    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    let ok = crate::title_read::write(address, slice);
    if ok {
        let notify = NOTIFY_VRAM_WRITE.load(Ordering::Acquire);
        if notify != 0 {
            // SAFETY: `NOTIFY_VRAM_WRITE` is populated exclusively from `HostServices.notify_vram_write`.
            let f: fn(usize, usize) -> u64 = unsafe { std::mem::transmute(notify) };
            let _ = f(address, len);
        }
    }
    ok
}

extern "C" fn memory_is_readable_ffi(address: usize, len: usize) -> bool {
    crate::title_read::is_readable(address, len)
}

unsafe extern "C" fn memory_find_pattern_ffi(start: usize, len: usize, pattern: Utf8) -> usize {
    let Some(pat) = (unsafe { pattern.text(MAX_PATTERN_BYTES) }) else {
        return 0;
    };
    if pat.is_empty() {
        return 0;
    }
    crate::title_read::find_pattern(start, len, pat).unwrap_or(0)
}

unsafe extern "C" fn memory_call_win64_ffi(
    func: usize,
    args: *const u64,
    arg_count: usize,
    out_rax: *mut u64,
    out_signal: *mut u32,
) -> bool {
    if func == 0
        || arg_count > 8
        || (arg_count > 0 && (args.is_null() || !args.is_aligned()))
        || (!out_rax.is_null() && !out_rax.is_aligned())
        || (!out_signal.is_null() && !out_signal.is_aligned())
    {
        return false;
    }
    let mut padded = [0u64; 8];
    if arg_count > 0 {
        // SAFETY: `args` is non-null, aligned, and holds `arg_count <= 8` `u64` values.
        let src = unsafe { std::slice::from_raw_parts(args, arg_count) };
        padded[..arg_count].copy_from_slice(src);
    }
    match unsafe { crate::title_read::call_win64_guarded(func, &padded) } {
        Ok(rax) => {
            if !out_rax.is_null() {
                // SAFETY: non-null, aligned writable slot lent by the caller.
                unsafe { out_rax.write(rax) };
            }
            if !out_signal.is_null() {
                unsafe { out_signal.write(0) };
            }
            true
        }
        Err(sig) => {
            if !out_signal.is_null() {
                unsafe { out_signal.write(sig) };
            }
            false
        }
    }
}

extern "C" fn memory_title_tls_block_ffi() -> usize {
    crate::title_read::title_tls_block()
}

extern "C" fn memory_win32_tid_ffi() -> u32 {
    crate::title_read::win32_tid()
}

// --- MemoryExt FFI trampolines (ABI v1.1) ---

unsafe extern "C" fn memory_ext_run_guarded_ffi(
    ctx: usize,
    func: GuardedFn,
    arg: usize,
    out_signal: *mut u32,
    out_addr: *mut usize,
) -> bool {
    if unsafe { mod_ctx(ctx) }.is_none() {
        return false;
    }
    if (!out_signal.is_null() && !out_signal.is_aligned())
        || (!out_addr.is_null() && !out_addr.is_aligned())
    {
        return false;
    }
    // SAFETY: `func` is a caller-supplied non-unwinding C callback.
    match unsafe { guard::run_guarded(func, arg) } {
        Ok(()) => {
            if !out_signal.is_null() {
                unsafe { out_signal.write(0) };
            }
            if !out_addr.is_null() {
                unsafe { out_addr.write(0) };
            }
            true
        }
        Err((sig, rip)) => {
            if !out_signal.is_null() {
                unsafe { out_signal.write(sig) };
            }
            if !out_addr.is_null() {
                unsafe { out_addr.write(rip) };
            }
            false
        }
    }
}

unsafe extern "C" fn memory_ext_current_script_thread_ffi(ctx: usize) -> usize {
    if unsafe { mod_ctx(ctx) }.is_none() {
        return 0;
    }
    crate::script_hook::current_script_thread()
}

unsafe extern "C" fn memory_ext_register_script_observer_ffi(
    ctx: usize,
    cb: ScriptObserverFn,
    user: usize,
) -> u64 {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    if c.closed.load(Ordering::Acquire) {
        return 0;
    }
    c.script_observers.register(&c.mod_id, cb, user)
}

unsafe extern "C" fn memory_ext_unregister_script_observer_ffi(ctx: usize, handle: u64) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    c.script_observers.unregister(&c.mod_id, handle)
}

unsafe extern "C" fn memory_ext_patch_live_ffi(
    ctx: usize,
    addr: usize,
    expected: *const u8,
    new_bytes: *const u8,
    len: usize,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if c.closed.load(Ordering::Acquire)
        || addr < 0x1_0000
        || len == 0
        || len > MAX_PATCH_BYTES
        || new_bytes.is_null()
        || addr.checked_add(len).is_none()
        || (new_bytes as usize).checked_add(len).is_none()
        || (!expected.is_null() && (expected as usize).checked_add(len).is_none())
    {
        return false;
    }
    // SAFETY: validated non-null and non-wrapping slices lent synchronously by caller.
    let new = unsafe { std::slice::from_raw_parts(new_bytes, len) };
    let exp = (!expected.is_null()).then(|| unsafe { std::slice::from_raw_parts(expected, len) });
    if let Some(exp) = exp {
        let mut current = vec![0u8; len];
        if !crate::title_read::read(addr as u64, &mut current) || current != exp {
            return false;
        }
    } else if !crate::title_read::is_readable(addr, len) {
        return false;
    }
    let mut matched = true;
    // SAFETY: `addr..addr + len` is verified mapped and readable; `patch_reporting` temporarily
    // adds PROT_WRITE and restores original page protections.
    let res = unsafe {
        pengvin_linux::mem::patch_reporting(addr, len, |dst| {
            if let Some(exp) = exp
                && dst != exp
            {
                matched = false;
                return;
            }
            dst.copy_from_slice(new);
        })
    };
    match res {
        Ok(()) => matched,
        Err(why) => {
            tracing::warn!(
                mod_id = %c.mod_id,
                addr = format_args!("{addr:#x}"),
                len,
                %why,
                "mods: patch_live failed"
            );
            false
        }
    }
}

unsafe extern "C" fn memory_ext_output_size_ffi(ctx: usize, out_w: *mut u32, out_h: *mut u32) {
    if unsafe { mod_ctx(ctx) }.is_none() {
        return;
    }
    let (w, h) = crate::resolution::output();
    if !out_w.is_null() && out_w.is_aligned() {
        unsafe { out_w.write(w) };
    }
    if !out_h.is_null() && out_h.is_aligned() {
        unsafe { out_h.write(h) };
    }
}

// --- GpuExt FFI trampolines (ABI v1.1) ---

unsafe extern "C" fn gpu_ext_set_external_overlay_ffi(
    ctx: usize,
    provider: Option<ExternalOverlayProviderFn>,
    user: usize,
) {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return;
    };
    if c.closed.load(Ordering::Acquire) {
        return;
    }
    c.owns_external_overlay
        .store(provider.is_some(), Ordering::Release);
    (c.services.gpu.set_external_overlay)(provider, user);
}

unsafe extern "C" fn gpu_ext_card_grab_set_notify_ffi(
    ctx: usize,
    cb: Option<CardGrabNotifyFn>,
    user: usize,
) {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return;
    };
    if c.closed.load(Ordering::Acquire) {
        return;
    }
    c.owns_card_grab_notify
        .store(cb.is_some(), Ordering::Release);
    (c.services.gpu.card_grab_set_notify)(cb, user);
}

unsafe extern "C" fn gpu_ext_card_grab_last_extent_ffi(
    ctx: usize,
    out_w: *mut u32,
    out_h: *mut u32,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if out_w.is_null() || out_h.is_null() || !out_w.is_aligned() || !out_h.is_aligned() {
        return false;
    }
    let Some((w, h)) = (c.services.gpu.card_grab_last_extent)() else {
        return false;
    };
    unsafe {
        out_w.write(w);
        out_h.write(h);
    }
    true
}

unsafe extern "C" fn gpu_ext_card_grab_request_cropped_ffi(
    ctx: usize,
    seq: u32,
    has_rect: bool,
    rect: *const [u32; 4],
) {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return;
    };
    if c.closed.load(Ordering::Acquire) {
        return;
    }
    let crop = if has_rect && !rect.is_null() && rect.is_aligned() {
        Some(unsafe { rect.read() })
    } else {
        None
    };
    (c.services.gpu.card_grab_request_cropped)(seq, crop);
}

unsafe extern "C" fn gpu_ext_card_grab_has_ready_ffi(ctx: usize) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    (c.services.gpu.card_grab_has_ready)()
}

unsafe extern "C" fn gpu_ext_card_grab_take_cropped_ffi(
    ctx: usize,
    cb: CardGrabTakeFn,
    user: usize,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    let Some((seq, width, height, crop, rgba)) = (c.services.gpu.card_grab_take_cropped)() else {
        return false;
    };
    let (has_rect, rect_ptr) = match &crop {
        Some(r) => (true, std::ptr::from_ref(r)),
        None => (false, std::ptr::null()),
    };
    let (rgba_ptr, rgba_len) = if rgba.is_empty() {
        (std::ptr::null(), 0)
    } else {
        (rgba.as_ptr(), rgba.len())
    };
    // SAFETY: `crop` and `rgba` remain alive for the synchronous `cb` call.
    unsafe { cb(user, seq, width, height, has_rect, rect_ptr, rgba_ptr, rgba_len) };
    true
}

unsafe extern "C" fn gpu_ext_tex_set_enabled_ffi(ctx: usize, on: bool) {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return;
    };
    if !c.closed.load(Ordering::Acquire) {
        (c.services.gpu.tex_set_enabled)(on);
    }
}

unsafe extern "C" fn gpu_ext_tex_enabled_ffi(ctx: usize) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    (c.services.gpu.tex_enabled)()
}

unsafe extern "C" fn gpu_ext_tex_set_mask_colours_styled_ffi(
    ctx: usize,
    name_hash: u64,
    zones_present: u8,
    zones_rgb: *const [[u8; 3]; 3],
    has_eye: bool,
    eye_rgb: *const [u8; 3],
    eye_style: u8,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if c.closed.load(Ordering::Acquire) {
        return false;
    }
    let mut zones: [Option<[u8; 3]>; 3] = [None; 3];
    if (zones_present & 0b111) != 0 {
        if zones_rgb.is_null() {
            return false;
        }
        let arr = unsafe { zones_rgb.read() };
        for (i, slot) in zones.iter_mut().enumerate() {
            if (zones_present & (1u8 << i)) != 0 {
                *slot = Some(arr[i]);
            }
        }
    }
    let eye = if has_eye {
        if eye_rgb.is_null() {
            return false;
        }
        Some(unsafe { eye_rgb.read() })
    } else {
        None
    };
    (c.services.gpu.tex_set_mask_colours_styled)(name_hash, zones, eye, eye_style)
}

unsafe extern "C" fn gpu_ext_tex_set_eye_scope_ffi(ctx: usize, scope: u8) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if c.closed.load(Ordering::Acquire) {
        return false;
    }
    (c.services.gpu.tex_set_eye_scope)(scope)
}

unsafe extern "C" fn gpu_ext_tex_set_eye_colour_ffi(
    ctx: usize,
    lead: u8,
    has_rgb: bool,
    rgb: *const [u8; 3],
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if c.closed.load(Ordering::Acquire) {
        return false;
    }
    let colour = if has_rgb {
        if rgb.is_null() {
            return false;
        }
        Some(unsafe { rgb.read() })
    } else {
        None
    };
    (c.services.gpu.tex_set_eye_colour)(lead, colour)
}

unsafe extern "C" fn gpu_ext_tex_set_player_eye_ffi(
    ctx: usize,
    has_rgb: bool,
    rgb: *const [u8; 3],
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if c.closed.load(Ordering::Acquire) {
        return false;
    }
    let colour = if has_rgb {
        if rgb.is_null() {
            return false;
        }
        Some(unsafe { rgb.read() })
    } else {
        None
    };
    (c.services.gpu.tex_set_player_eye)(colour)
}

unsafe extern "C" fn gpu_ext_tex_private_eye_texture_ffi(ctx: usize) -> u64 {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    (c.services.gpu.tex_private_eye_texture)()
}

unsafe extern "C" fn gpu_ext_tex_register_custom_bc7_ffi(
    ctx: usize,
    name_hash: u64,
    v_min: f32,
    v_max: f32,
    patch: CustomBc7PatchFn,
    user_data: usize,
) {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return;
    };
    if c.closed.load(Ordering::Acquire) {
        return;
    }
    (c.services.gpu.tex_register_custom_bc7)(name_hash, v_min, v_max, patch, user_data);
}

unsafe extern "C" fn gpu_ext_tex_bump_custom_bc7_ffi(ctx: usize, name_hash: u64) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if c.closed.load(Ordering::Acquire) {
        return false;
    }
    (c.services.gpu.tex_bump_custom_bc7)(name_hash)
}

// --- Hooks FFI trampolines ---

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static TITLE_IMAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn hooks_stage_patch_ffi(
    ctx: usize,
    addr: usize,
    expected: *const u8,
    new_bytes: *const u8,
    len: usize,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if len == 0 || len > MAX_PATCH_BYTES || expected.is_null() || new_bytes.is_null() {
        return false;
    }
    let mut guard = c.staging.0.lock().unwrap_or_else(|e| e.into_inner());
    let Some(changes) = guard.as_mut() else {
        return false;
    };
    if !changes.is_current_mod(&c.mod_id) {
        return false;
    }
    // SAFETY: caller lends readable byte slices of length `len` for this synchronous call.
    let exp = unsafe { std::slice::from_raw_parts(expected, len) };
    let new = unsafe { std::slice::from_raw_parts(new_bytes, len) };
    changes.stage_patch(addr, exp, new)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn hooks_stage_entry_ffi(
    ctx: usize,
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    before: Option<HookCallback>,
    after: Option<HookCallback>,
    user: usize,
    gate: *const u64,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if expected_len == 0 || expected_len > MAX_DETOUR_EXPECTED || expected.is_null() {
        return false;
    }
    let mut guard = c.staging.0.lock().unwrap_or_else(|e| e.into_inner());
    let Some(changes) = guard.as_mut() else {
        return false;
    };
    if !changes.is_current_mod(&c.mod_id) {
        return false;
    }
    let exp = unsafe { std::slice::from_raw_parts(expected, expected_len) };
    changes.stage_entry(addr, exp, before, after, user, gate)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn hooks_stage_call_ffi(
    ctx: usize,
    site: usize,
    target: usize,
    before: Option<HookCallback>,
    after: Option<HookCallback>,
    user: usize,
    gate: *const u64,
    skippable: bool,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    let mut guard = c.staging.0.lock().unwrap_or_else(|e| e.into_inner());
    let Some(changes) = guard.as_mut() else {
        return false;
    };
    if !changes.is_current_mod(&c.mod_id) {
        return false;
    }
    changes.stage_call(site, target, before, after, user, gate, skippable)
}

unsafe extern "C" fn hooks_install_detour_ffi(
    ctx: usize,
    target: usize,
    expected: *const u8,
    expected_len: usize,
    detour: usize,
    out_trampoline: *mut usize,
) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    if target == 0
        || detour == 0
        || expected_len > MAX_DETOUR_EXPECTED
        || (expected_len > 0 && expected.is_null())
        || (!out_trampoline.is_null() && !out_trampoline.is_aligned())
    {
        return false;
    }
    let exp = (expected_len > 0 && !expected.is_null())
        .then(|| unsafe { std::slice::from_raw_parts(expected, expected_len) });
    // SAFETY: aligned writable slot lent by the caller, whose detour may read it as an atomic.
    let original = (!out_trampoline.is_null())
        .then(|| unsafe { std::sync::atomic::AtomicUsize::from_ptr(out_trampoline) });
    patches::install_runtime_detour(&c.mod_id, target, exp, detour, original).is_ok()
}

unsafe extern "C" fn hooks_remove_detour_ffi(ctx: usize, target: usize) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    patches::remove_runtime_detour(&c.mod_id, target)
}

extern "C" fn hooks_trampoline_for_ffi(addr: usize) -> usize {
    patches::trampoline_for(addr).unwrap_or(0)
}

unsafe extern "C" fn hooks_alloc_near_stub_ffi(code: *const u8, len: usize) -> usize {
    if code.is_null() || len == 0 || len > MAX_STUB_BYTES {
        return 0;
    }
    let base = TITLE_BASE.load(Ordering::Acquire);
    let size = TITLE_IMAGE_SIZE.load(Ordering::Acquire);
    if base == 0 || size == 0 {
        return 0;
    }
    // SAFETY: caller lends `len` readable machine-code bytes for this synchronous copy.
    let bytes = unsafe { std::slice::from_raw_parts(code, len) };
    patches::alloc_near_stub(base, size, bytes).unwrap_or(0)
}

// --- World FFI trampolines ---

unsafe extern "C" fn world_watch_files_ffi(
    ctx: usize,
    watcher: *const FileWatcher,
    user: usize,
) -> u64 {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    unsafe { c.watchers.watch(watcher, user) }
}

extern "C" fn world_unwatch_files_ffi(ctx: usize, handle: u64) -> bool {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    c.watchers.unwatch(handle)
}

unsafe extern "C" fn world_register_vfs_override_ffi(
    ctx: usize,
    path_suffix: Utf8,
    file_offset: u64,
    data: *const u8,
    len: usize,
) -> u64 {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    if len == 0
        || len > MAX_VFS_DATA_BYTES
        || data.is_null()
        || (data as usize).checked_add(len).is_none()
        || c.closed.load(Ordering::Acquire)
    {
        return 0;
    }
    let Some(suffix) = (unsafe { path_suffix.text(MAX_VFS_PATH_BYTES) }) else {
        return 0;
    };
    if suffix.is_empty() {
        return 0;
    }
    let mut handles = c.vfs_overrides.lock().unwrap_or_else(|e| e.into_inner());
    if c.closed.load(Ordering::Acquire) {
        return 0;
    }
    // SAFETY: caller lends `len` readable bytes for this synchronous copy.
    let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    let handle = (c.services.register_vfs_override)(suffix, file_offset, bytes);
    if handle != 0 {
        handles.push(handle);
    }
    handle
}

extern "C" fn world_unregister_vfs_override_ffi(ctx: usize, handle: u64) -> bool {
    if handle == 0 {
        return false;
    }
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    {
        let mut handles = c.vfs_overrides.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pos) = handles.iter().position(|&h| h == handle) else {
            return false;
        };
        handles.swap_remove(pos);
    }
    (c.services.unregister_vfs_override)(handle)
}

extern "C" fn world_register_pre_upscale_ffi(
    ctx: usize,
    callback: PreUpscaleHookFn,
    user: usize,
) -> u64 {
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return 0;
    };
    if c.closed.load(Ordering::Acquire) {
        return 0;
    }
    let mut handles = c
        .pre_upscale_hooks
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if c.closed.load(Ordering::Acquire) {
        return 0;
    }
    let handle = (c.services.register_pre_upscale)(callback, user);
    if handle != 0 {
        handles.push(handle);
    }
    handle
}

extern "C" fn world_unregister_pre_upscale_ffi(ctx: usize, handle: u64) -> bool {
    if handle == 0 {
        return false;
    }
    let Some(c) = (unsafe { mod_ctx(ctx) }) else {
        return false;
    };
    {
        let mut handles = c
            .pre_upscale_hooks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(pos) = handles.iter().position(|&h| h == handle) else {
            return false;
        };
        handles.swap_remove(pos);
    }
    (c.services.unregister_pre_upscale)(handle)
}

// --- Loaded mod & runtime state ---

/// Process-resident `dlopen` handle that intentionally never invokes `dlclose` on drop,
/// because native mods may spawn threads, install hooks, or register callbacks.
#[derive(Debug)]
struct ResidentLibrary(ManuallyDrop<Library>);

impl ResidentLibrary {
    fn new(lib: Library) -> Self {
        Self(ManuallyDrop::new(lib))
    }
}

struct Loaded {
    callbacks: ModCallbacks,
    // Dropped first: its reload worker calls into the mod, which logs through `_host_api`.
    _compat: Option<compat::CompatHandle>,
    _host_api: PinnedHostApi,
    ctx: Box<ModContext>,
    _library: Option<ResidentLibrary>,
}

struct KeyTracker {
    prev_down: [bool; 256],
    press_at: [Option<Instant>; 256],
    repeats: [u16; 256],
    consumed: [bool; 256],
}

impl Default for KeyTracker {
    fn default() -> Self {
        Self {
            prev_down: [false; 256],
            press_at: [None; 256],
            repeats: [0; 256],
            consumed: [false; 256],
        }
    }
}

struct ModRuntime {
    loaded: Vec<Loaded>,
    _retained_libraries: Vec<ResidentLibrary>,
    mod_names: HashMap<String, String>,
    has_discovered_mods: bool,
    actions: Arc<actions::ActionRegistry>,
    config: Arc<config::ConfigRegistry>,
    capture: menu::HotkeyCapture,
    toasts: Arc<menu::ToastQueue>,
    script_observers: Arc<ScriptObservers>,
    fibers: Arc<fibers::Scheduler>,
    events_bus: events::Bus,
    input_state: input::InputState,
    key_tracker: Mutex<KeyTracker>,
    mouse_consumed: AtomicBool,
    has_mod_overlays: bool,
    ticking: bool,
    services: HostServices,
    log_worker: Arc<LogWorker>,
    last: Mutex<Option<Instant>>,
    stopped: AtomicBool,
    dispatch: RwLock<()>,
}

struct InitEnv {
    root: PathBuf,
    base: usize,
    image_size: u32,
    timestamp: u32,
    services: HostServices,
    actions: Arc<actions::ActionRegistry>,
    config: Arc<config::ConfigRegistry>,
    toasts: Arc<menu::ToastQueue>,
    staging: Arc<StagingSlot>,
    script_observers: Arc<ScriptObservers>,
    fibers: Arc<fibers::Scheduler>,
    events_bus: events::Bus,
    input_state: input::InputState,
    log_worker: Arc<LogWorker>,
    next_owner_id: usize,
    /// The mods whose programs may have the network.
    network: BTreeSet<String>,
}

impl InitEnv {
    fn new(
        root: &Path,
        base: usize,
        image_size: u32,
        timestamp: u32,
        services: HostServices,
        input_state: input::InputState,
    ) -> Self {
        Self {
            root: root.to_path_buf(),
            base,
            image_size,
            timestamp,
            services,
            actions: Arc::new(actions::ActionRegistry::new(root)),
            config: Arc::new(config::ConfigRegistry::new(root)),
            toasts: Arc::new(menu::ToastQueue::new()),
            staging: Arc::new(StagingSlot(Mutex::new(Some(patches::Changes::new(base, image_size))))),
            script_observers: Arc::new(ScriptObservers::new()),
            fibers: Arc::default(),
            events_bus: events::Bus::default(),
            input_state,
            log_worker: Arc::new(LogWorker::new(root.to_path_buf())),
            next_owner_id: 1,
            network: BTreeSet::new(),
        }
    }

    fn init_with_entry(
        &mut self,
        mod_id: &str,
        mod_dir: &Path,
        entry: EntryFn,
        library: Option<ResidentLibrary>,
    ) -> std::result::Result<Loaded, (String, Option<ResidentLibrary>)> {
        self.init_with(mod_id, mod_dir, library, |host_api, callbacks| {
            // SAFETY: `host_api` and `callbacks` satisfy the ABI v1 entry contract.
            if unsafe { entry(host_api, callbacks) } {
                Ok(None)
            } else {
                Err("mod refused initialization".to_owned())
            }
        })
    }

    fn init_with_compat(
        &mut self,
        mod_id: &str,
        mod_dir: &Path,
        lib_path: &Path,
        legacy: Option<compat::LegacyInit>,
        wear_addon: Option<compat::WearAddonInitFn>,
        library: Option<ResidentLibrary>,
    ) -> std::result::Result<Loaded, (String, Option<ResidentLibrary>)> {
        self.init_with(mod_id, mod_dir, library, |host_api, callbacks| {
            // SAFETY: `host_api` stays valid for the mod's lifetime inside `Loaded`.
            unsafe {
                compat::init_compat(mod_id, mod_dir, lib_path, host_api, legacy, wear_addon, callbacks)
            }
            .map(Some)
        })
    }

    fn init_with(
        &mut self,
        mod_id: &str,
        mod_dir: &Path,
        library: Option<ResidentLibrary>,
        start: impl FnOnce(
            *const HostApi,
            &mut ModCallbacks,
        ) -> std::result::Result<Option<compat::CompatHandle>, String>,
    ) -> std::result::Result<Loaded, (String, Option<ResidentLibrary>)> {
        let data_dir_path = match packages::mod_data_dir(&self.root, mod_id) {
            Ok(p) => p,
            Err(why) => return Err((format!("data directory error: {why}"), library)),
        };
        let data_dir = data_dir_path.to_string_lossy().into_owned();
        let draw2d = draw2d::Client::new(mod_dir.to_path_buf(), data_dir_path);
        let mod_dir = mod_dir.to_string_lossy().into_owned();
        let owner_id = self.next_owner_id;
        self.next_owner_id = self.next_owner_id.saturating_add(1);

        let ctx = Box::new(ModContext {
            mod_id: mod_id.to_owned(),
            data_dir,
            mod_dir,
            actions: Arc::clone(&self.actions),
            config: Arc::clone(&self.config),
            toasts: Arc::clone(&self.toasts),
            staging: Arc::clone(&self.staging),
            script_observers: Arc::clone(&self.script_observers),
            fibers: Arc::clone(&self.fibers),
            draw2d,
            input: self.input_state.client(owner_id),
            audio: audio::Client::new(self.services.audio_host()),
            events: self.events_bus.client(),
            watchers: file_hooks::Watchers::new(),
            screens: screens::Watchers::new(),
            network: self.network.contains(mod_id),
            services: self.services,
            vfs_overrides: Mutex::new(Vec::new()),
            pre_upscale_hooks: Mutex::new(Vec::new()),
            owns_external_overlay: AtomicBool::new(false),
            owns_card_grab_notify: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            log_worker: Arc::clone(&self.log_worker),
        });

        // SAFETY: `ctx` is heap-pinned inside `Box<ModContext>`; its address stays valid for the
        // lifetime of `host_api` (until `shutdown` completes or failed-init cleanup drops both).
        let host_api = PinnedHostApi(Box::new(unsafe {
            ctx.build_host_api(self.base, self.image_size, self.timestamp)
        }));
        let host_api_ptr: *const HostApi = &*host_api.0;

        if let Some(changes) = self.staging.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            changes.begin_mod(mod_id);
        }

        let mut callbacks = ModCallbacks::default();
        let compat = match start(host_api_ptr, &mut callbacks) {
            Ok(compat) => compat,
            Err(reason) => {
                self.rollback_mod(mod_id, &ctx);
                return Err((reason, library));
            }
        };

        Ok(Loaded {
            callbacks,
            _compat: compat,
            _host_api: host_api,
            ctx,
            _library: library,
        })
    }

    fn rollback_mod(&self, mod_id: &str, ctx: &ModContext) {
        if let Some(changes) = self.staging.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            changes.rollback_mod(mod_id);
        }
        self.actions.rollback_mod(mod_id);
        self.config.rollback_mod(mod_id);
        let _ = patches::remove_all_for_mod(mod_id);
        ctx.close_resources();
    }

    fn abort_initialized(
        &self,
        loaded: &[Loaded],
    ) {
        for m in loaded.iter().rev() {
            // Its screens go first: their reads come on a thread of their own and would reach
            // the mod after it shut down.
            m.ctx.screens.close();
            if let Some(stop) = m.callbacks.shutdown {
                // SAFETY: `user` is mod-owned and valid until after `shutdown` returns.
                unsafe { stop(m.callbacks.user) };
            }
            m.ctx.close_resources();
            let _ = patches::remove_all_for_mod(&m.ctx.mod_id);
        }
        self.fibers.shutdown();
        self.input_state.clear();
        self.actions.clear_held();
        (self.services.clear_pcm_taps)();
        (self.services.clear_vfs_overrides)();
        (self.services.clear_pre_upscale)();
        self.log_worker.shutdown();
    }

    fn finish(
        self,
        catalog: Vec<packages::DiscoveredMod>,
        loaded: Vec<Loaded>,
        retained_libraries: Vec<ResidentLibrary>,
        apply_patches: bool,
        before_apply: impl FnOnce(bool) -> Result<()>,
    ) -> Result<ModRuntime> {
        self.actions.seal_registration();
        self.config.seal_registration();

        let ticking = !loaded.is_empty() || self.script_observers.has_any();
        if let Err(why) = before_apply(ticking) {
            self.abort_initialized(&loaded);
            return Err(why);
        }

        let changes = self
            .staging
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let mut collisions = changes
            .as_ref()
            .map_or_else(Vec::new, |c| c.collisions().to_vec());
        for c in patches::runtime_collisions() {
            if !collisions.contains(&c) {
                collisions.push(c);
            }
        }
        for c in &collisions {
            tracing::warn!(
                address = format_args!("{:#x}", c.address),
                owner = %c.owner,
                requester = %c.requester,
                kind = c.kind,
                "mods: hook collision detected"
            );
        }
        if apply_patches
            && let Some(changes) = changes
            && let Err(why) = unsafe { changes.apply() }
        {
            self.abort_initialized(&loaded);
            return Err(why);
        }

        // Complete init-time cross-mod event handshakes (e.g. add-on discovery) before the title boots.
        self.events_bus.drain_init();

        let has_discovered_mods = !catalog.is_empty();
        let mod_names: HashMap<String, String> = catalog
            .into_iter()
            .map(|entry| (entry.id, entry.name))
            .collect();

        let has_mod_overlays = loaded.iter().any(|m| m.callbacks.overlay.is_some());

        Ok(ModRuntime {
            loaded,
            _retained_libraries: retained_libraries,
            mod_names,
            has_discovered_mods,
            actions: self.actions,
            config: self.config,
            capture: menu::HotkeyCapture::new(),
            toasts: self.toasts,
            script_observers: self.script_observers,
            fibers: self.fibers,
            events_bus: self.events_bus,
            input_state: self.input_state,
            key_tracker: Mutex::new(KeyTracker::default()),
            mouse_consumed: AtomicBool::new(false),
            has_mod_overlays,
            ticking,
            services: self.services,
            log_worker: self.log_worker,
            last: Mutex::new(None),
            stopped: AtomicBool::new(false),
            dispatch: RwLock::new(()),
        })
    }
}

impl ModRuntime {
    fn owns_input(&self, m: &Loaded) -> bool {
        let owner = self.input_state.focus_owner();
        owner == 0 || owner == m.ctx.input.owner_id()
    }

    fn focus_owner_mod_id(&self) -> Option<&str> {
        let owner = self.input_state.focus_owner();
        if owner == 0 {
            return None;
        }
        self.loaded
            .iter()
            .find(|m| m.ctx.input.owner_id() == owner)
            .map(|m| m.ctx.mod_id.as_str())
            .or(Some(""))
    }

    fn notify_script_observers(&self, thread: usize, frame: u32) -> bool {
        let _guard = self.dispatch.read().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        self.script_observers.notify(thread, frame)
    }

    fn sync_capture_active(&self, active: bool, sync_global: bool) {
        if sync_global {
            CAPTURE_ACTIVE.store(active, Ordering::Release);
        }
    }

    fn hotkey_capture_active(&self) -> bool {
        !self.stopped.load(Ordering::Acquire) && self.capture.is_active()
    }

    fn settings_sections(&self) -> Vec<ModSettingsSection> {
        if self.stopped.load(Ordering::Acquire) {
            return Vec::new();
        }
        let actions_snapshot = self.actions.snapshot();
        let capturing_id = self.capture.target();

        let mut mod_ids: Vec<String> = self
            .loaded
            .iter()
            .map(|m| m.ctx.mod_id.clone())
            .collect();
        let mut seen: BTreeSet<String> = mod_ids.iter().cloned().collect();
        for id in self.config.mods_with_configs() {
            if seen.insert(id.clone()) {
                mod_ids.push(id);
            }
        }
        for act in &actions_snapshot {
            if seen.insert(act.mod_id.clone()) {
                mod_ids.push(act.mod_id.clone());
            }
        }

        let mut sections = Vec::new();
        for mod_id in mod_ids {
            let configs: Vec<ModConfigRow> = self
                .config
                .items_for_mod(&mod_id)
                .into_iter()
                .map(|item| ModConfigRow {
                    id: item.id,
                    key: item.key,
                    label: item.label,
                    description: item.description,
                    kind: item.kind,
                })
                .collect();

            let hotkeys: Vec<ModHotkeyRow> = actions_snapshot
                .iter()
                .filter(|a| a.mod_id == mod_id)
                .map(|a| {
                    let key_display = actions::ActionRegistry::format_key(a.key);
                    let pad_display = actions::ActionRegistry::format_pad(a.pad);
                    let combined_display = match (a.key.is_bound(), a.pad.is_bound()) {
                        (true, true) => format!("{key_display} / {pad_display}"),
                        (true, false) => key_display.clone(),
                        (false, true) => pad_display.clone(),
                        (false, false) => "Unbound".to_owned(),
                    };
                    let conflict_info = self.actions.conflicts_for(a.id);
                    let mut conflicts = conflict_info.key_clashes;
                    for clash in conflict_info.pad_clashes {
                        if !conflicts.contains(&clash) {
                            conflicts.push(clash);
                        }
                    }
                    ModHotkeyRow {
                        id: a.id,
                        action_id: a.action_id.clone(),
                        label: a.label.clone(),
                        description: a.description.clone(),
                        key_display,
                        pad_display,
                        combined_display,
                        conflicts,
                        capturing: capturing_id == Some(a.id),
                    }
                })
                .collect();

            if configs.is_empty() && hotkeys.is_empty() {
                continue;
            }

            let mod_name = self
                .mod_names
                .get(&mod_id)
                .cloned()
                .unwrap_or_else(|| mod_id.clone());
            sections.push(ModSettingsSection {
                mod_id,
                mod_name,
                configs,
                hotkeys,
            });
        }
        sections
    }

    fn start_hotkey_capture(&self, action_id: u32, sync_global: bool) -> bool {
        if self.stopped.load(Ordering::Acquire) || !self.actions.exists(action_id) {
            return false;
        }
        self.capture.start(action_id);
        self.sync_capture_active(true, sync_global);
        true
    }

    fn cancel_hotkey_capture(&self, sync_global: bool) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        self.capture.cancel();
        self.sync_capture_active(false, sync_global);
    }

    fn has_overlay(&self) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        self.toasts.has_active()
            || self.has_mod_overlays
            || self.loaded.iter().any(|m| m.ctx.draw2d.has_content())
    }

    fn render_overlay(&self, surface: &Overlay) {
        let _guard = self.dispatch.read().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        for m in &self.loaded {
            m.ctx.draw2d.render(surface);
            if let Some(draw) = m.callbacks.overlay {
                // SAFETY: `surface` is valid for this synchronous call; `user` is mod-owned.
                unsafe { draw(m.callbacks.user, surface) };
            }
        }
        self.toasts.render(surface);
    }

    fn run_tick(&self, frame: u32, player: bool) {
        if !self.ticking {
            return;
        }
        let _guard = self.dispatch.read().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        let last = self
            .last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(now);
        let dt = last.map_or(0.0, |at| now.duration_since(at).as_secs_f64());
        for m in &self.loaded {
            m.ctx.draw2d.begin_tick();
        }
        natives::during_tick(|| {
            self.actions.drain_pending();
            self.config.drain_pending();
            self.events_bus.drain();
            for m in &self.loaded {
                if let Some(tick_fn) = m.callbacks.tick {
                    // SAFETY: `user` is mod-owned and valid until `shutdown`.
                    unsafe { tick_fn(m.callbacks.user, frame, dt, player) };
                }
            }
            self.fibers.tick(dt);
        });
        for m in &self.loaded {
            m.ctx.draw2d.commit_tick();
        }
        self.input_state.end_tick();
    }

    fn process_keys(&self, down: &[u8], now: Instant, sync_global: bool) {
        let _guard = self.dispatch.read().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        self.input_state.update_held_keys(down);
        let modifiers = input::modifiers_from_held(down);

        let mut now_down = [false; 256];
        for &vk in down {
            now_down[vk as usize] = true;
        }

        let mut edges: Vec<(u8, bool, u16)> = Vec::new();
        {
            let mut tracker = self.key_tracker.lock().unwrap_or_else(|e| e.into_inner());
            for vk in 0..=255u8 {
                let idx = vk as usize;
                let was = tracker.prev_down[idx];
                let is = now_down[idx];
                if was && !is {
                    tracker.press_at[idx] = None;
                    tracker.repeats[idx] = 0;
                    edges.push((vk, false, 0));
                }
            }
            for vk in 0..=255u8 {
                let idx = vk as usize;
                let was = tracker.prev_down[idx];
                let is = now_down[idx];
                if !was && is {
                    tracker.press_at[idx] = Some(now);
                    tracker.repeats[idx] = 0;
                    edges.push((vk, true, 0));
                } else if was
                    && is
                    && let Some(last_at) = tracker.press_at[idx]
                {
                    let threshold = if tracker.repeats[idx] == 0 {
                        KEY_REPEAT_DELAY
                    } else {
                        KEY_REPEAT_INTERVAL
                    };
                    if now.duration_since(last_at) >= threshold {
                        tracker.repeats[idx] = tracker.repeats[idx].saturating_add(1);
                        tracker.press_at[idx] = Some(now);
                        edges.push((vk, true, tracker.repeats[idx]));
                    }
                }
            }
            tracker.prev_down = now_down;
        }

        for (vk, is_down, repeats) in edges {
            if is_down {
                self.type_key(vk, modifiers);
            }
            self.dispatch_key_edge(vk, is_down, repeats, modifiers, sync_global);
        }
    }

    fn dispatch_key_edge(
        &self,
        vk: u8,
        is_down: bool,
        repeats: u16,
        modifiers: u8,
        sync_global: bool,
    ) {
        let (capture_consumed, now_capturing) =
            self.capture.handle_key(vk, is_down, modifiers, &self.actions);
        self.sync_capture_active(now_capturing, sync_global);
        if capture_consumed {
            self.actions.sync_key_held(vk, is_down);
            self.set_key_consumed(vk, is_down);
            return;
        }

        let focus_owner = self.focus_owner_mod_id();
        let action_consumed = self
            .actions
            .on_key_edge(vk, is_down, modifiers, false, focus_owner);

        if action_consumed {
            self.set_key_consumed(vk, is_down);
            return;
        }

        let mut mod_consumed = false;
        for m in self.loaded.iter().filter(|m| self.owns_input(m)) {
            if let Some(on_key) = m.callbacks.on_key
                && unsafe { on_key(m.callbacks.user, vk, is_down, repeats, modifiers) }
            {
                mod_consumed = true;
            }
        }
        if mod_consumed {
            self.set_key_consumed(vk, is_down);
        } else if !is_down {
            self.set_key_consumed(vk, false);
        }
    }

    fn set_key_consumed(&self, vk: u8, consumed: bool) {
        self.key_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .consumed[vk as usize] = consumed;
    }

    fn captures(&self, vk: u8) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        self.capture.captures_key(vk)
            || self.input_state.blocks_key(vk)
            || self
                .key_tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .consumed[vk as usize]
    }

    fn process_mouse(&self, buttons: u8, raw: (i32, i32), wheel: i32) -> bool {
        let _guard = self.dispatch.read().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }

        let blocked = self.input_state.blocks_mouse();
        let mut consumed = false;
        for m in self.loaded.iter().filter(|m| self.owns_input(m)) {
            if let Some(on_mouse) = m.callbacks.on_mouse
                && unsafe { on_mouse(m.callbacks.user, buttons, raw.0, raw.1, wheel) }
            {
                consumed = true;
            }
        }
        self.mouse_consumed.store(consumed, Ordering::Release);
        consumed || blocked
    }

    fn mouse_suppressed(&self) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        self.input_state.blocks_mouse() || self.mouse_consumed.load(Ordering::Acquire)
    }

    fn cursor_visible(&self) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        self.input_state.cursor_forced_visible()
    }

    fn process_gamepad_mut(&self, slot: usize, pad: &mut Option<Pad>) -> u32 {
        let _guard = self.dispatch.read().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Ordering::Acquire) {
            return 0;
        }
        self.input_state.update_pad(slot, *pad);
        if self.capture.is_active() {
            return u32::MAX;
        }
        let mut mask = 0u32;
        for m in self.loaded.iter().filter(|m| self.owns_input(m)) {
            if let Some(on_gamepad) = m.callbacks.on_gamepad {
                let mut state = pad.unwrap_or_default();
                // SAFETY: `state` is an exclusively borrowed local `Pad` for this synchronous call.
                mask |= unsafe {
                    on_gamepad(m.callbacks.user, slot as u32, pad.is_some(), &raw mut state)
                };
                if let Some(dst) = pad.as_mut() {
                    *dst = state;
                }
            }
        }
        mask
    }

    fn process_pad(&self, buttons: u32, triggers: (f32, f32), sync_global: bool) -> u32 {
        let _guard = self.dispatch.read().unwrap_or_else(|e| e.into_inner());
        if self.stopped.load(Ordering::Acquire) {
            return 0;
        }

        let (capture_mask, handled_during_capture, now_capturing) =
            self.capture.handle_pad(buttons, &self.actions);
        self.sync_capture_active(now_capturing, sync_global);
        if handled_during_capture {
            self.actions.sync_pad_held(buttons);
            return u32::MAX;
        }

        let focus_owner = self.focus_owner_mod_id();
        let action_mask =
            self.actions
                .on_pad_state(buttons & !capture_mask, false, focus_owner);

        let pad_keys_mask = self.dispatch_pad_keys(
            buttons & !(capture_mask | action_mask),
            triggers.0,
            triggers.1,
            Instant::now(),
        );
        capture_mask | action_mask | pad_keys_mask | self.input_state.blocked_pad_mask()
    }

    fn shutdown(&self, sync_global: bool) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            self.mouse_consumed.store(false, Ordering::Release);
            self.capture.reset();
            if sync_global {
                ACTIVE_MODS.store(false, Ordering::Release);
                CAPTURE_ACTIVE.store(false, Ordering::Release);
                NOTIFY_VRAM_WRITE.store(0, Ordering::Release);
                crate::script_hook::clear_mod_vehicle_spawn();
            }
            let _guard = self.dispatch.write().unwrap_or_else(|e| e.into_inner());
            for m in self.loaded.iter().rev() {
                // As in `abort_initialized`: no read reaches a mod once it shut down.
                m.ctx.screens.close();
                if let Some(stop) = m.callbacks.shutdown {
                    // SAFETY: `user` is mod-owned and valid until after `shutdown` returns.
                    unsafe { stop(m.callbacks.user) };
                }
                m.ctx.close_resources();
                let _ = patches::remove_all_for_mod(&m.ctx.mod_id);
            }
            self.fibers.shutdown();
            self.input_state.clear();
            self.actions.clear_held();
            (self.services.clear_pcm_taps)();
            (self.services.clear_vfs_overrides)();
            (self.services.clear_pre_upscale)();
            self.log_worker.shutdown();
        }
    }
}

static MODS: OnceLock<ModRuntime> = OnceLock::new();
static ACTIVE_MODS: AtomicBool = AtomicBool::new(false);
static CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(false);

#[allow(clippy::too_many_arguments)]
fn load_from_folder(
    folder: &Path,
    base: usize,
    image_size: u32,
    timestamp: u32,
    services: HostServices,
    input_state: input::InputState,
    apply_patches: bool,
    before_apply: impl FnOnce(bool) -> Result<()>,
) -> Result<ModRuntime> {
    let mut plan = packages::discover(folder);
    let mut env = InitEnv::new(folder, base, image_size, timestamp, services, input_state);
    let loading = plan.load_order.iter().map(|&i| &plan.all[i]);
    env.network = loading.filter(|m| m.network).map(|m| m.id.clone()).collect();

    let mut loaded = Vec::new();
    let mut retained_libraries = Vec::new();
    let mut failed_ids: HashSet<String> = HashSet::new();
    let mut record = last_load::Record::new(folder);

    for idx in plan.load_order {
        let mod_id = plan.all[idx].id.clone();
        if let Some(dep) = plan.all[idx]
            .requires
            .iter()
            .find(|dep| failed_ids.contains(dep.as_str()))
            .cloned()
        {
            let reason = format!("dependency '{dep}' failed to load");
            tracing::warn!(mod_id, dep, "mods: skipping mod due to failed dependency");
            if let Some(lib_path) = plan.all[idx].library.as_deref() {
                record.failed_msg(lib_path, &reason);
            }
            plan.all[idx].status = packages::ModStatus::Failed(reason);
            failed_ids.insert(mod_id);
            continue;
        }

        let Some(lib_path) = plan.all[idx].library.clone() else {
            plan.all[idx].status = packages::ModStatus::Failed("missing library path".to_owned());
            failed_ids.insert(mod_id);
            continue;
        };

        // SAFETY: native Linux mod library compiled for ABI v1; loaded with RTLD_NOW | RTLD_LOCAL.
        let library = match unsafe { Library::open(Some(&lib_path), RTLD_NOW | RTLD_LOCAL) } {
            Ok(lib) => ResidentLibrary::new(lib),
            Err(why) => {
                let reason = format!("failed to open {}: {why}", lib_path.display());
                tracing::error!(mod_id, path = %lib_path.display(), %why, "mods: dlopen failed");
                record.failed_msg(&lib_path, &reason);
                plan.all[idx].status = packages::ModStatus::Failed(reason);
                failed_ids.insert(mod_id);
                continue;
            }
        };

        let mod_dir = plan.all[idx].dir.clone();
        let init_result = if let Ok(sym) = unsafe { library.0.get::<EntryFn>(ENTRY_SYMBOL) } {
            let entry = *sym;
            env.init_with_entry(&mod_id, &mod_dir, entry, Some(library))
        } else {
            let legacy = compat::LegacyInit::find(&library.0);
            let wear_addon = unsafe {
                library
                    .0
                    .get::<compat::WearAddonInitFn>(compat::WEAR_ADDON_SYMBOL)
            }
            .ok()
            .map(|sym| *sym);

            if legacy.is_some() || wear_addon.is_some() {
                tracing::info!(
                    mod_id,
                    path = %lib_path.display(),
                    legacy = legacy.map(compat::LegacyInit::symbol),
                    wear_addon = wear_addon.is_some(),
                    "mods: loading library via backwards-compatibility shim"
                );
                env.init_with_compat(
                    &mod_id,
                    &mod_dir,
                    &lib_path,
                    legacy,
                    wear_addon,
                    Some(library),
                )
            } else {
                let reason = "missing symbol pengvin_mod_entry (and no supported legacy entrypoint)".to_owned();
                tracing::error!(mod_id, path = %lib_path.display(), "mods: missing ABI v1 entry point");
                Err((reason, Some(library)))
            }
        };

        match init_result {
            Ok(mod_loaded) => {
                tracing::info!(mod_id, path = %lib_path.display(), "mods: loaded native mod");
                record.loaded(&lib_path);
                plan.all[idx].status = packages::ModStatus::Active;
                loaded.push(mod_loaded);
            }
            Err((reason, lib)) => {
                tracing::error!(mod_id, path = %lib_path.display(), %reason, "mods: mod initialization failed");
                record.failed_msg(&lib_path, &reason);
                plan.all[idx].status = packages::ModStatus::Failed(reason);
                if let Some(lib) = lib {
                    retained_libraries.push(lib);
                }
                failed_ids.insert(mod_id);
            }
        }
    }

    if apply_patches {
        record.write();
    }

    env.finish(plan.all, loaded, retained_libraries, apply_patches, before_apply)
}

/// Starts the helper that starts programs for mods, if `folder` holds any to load. Called before
/// the title cuts its network, so programs of a mod that asks for it in its package can have it;
/// [`load`] calls it otherwise. Once.
pub fn start_programs(folder: &Path) {
    let plan = packages::discover(folder);
    let loaded = || plan.load_order.iter().map(|&i| &plan.all[i]);
    if loaded().any(|m| m.library.is_some()) {
        programs::start(loaded().any(|m| m.library.is_some() && m.network));
    }
}

/// Discovers native Linux mods in `folder`, loads valid mods in dependency order with per-mod
/// fault isolation, seals registration, and applies staged title patches.
///
/// # Safety
/// The main image is mapped at `base`, all built-in hooks are installed, and no title thread
/// can run until this returns. Called once, serially, before the title starts.
pub unsafe fn load(
    folder: &Path,
    base: usize,
    info: &pengvin_pe::ImageInfo,
    services: HostServices,
) -> Result<()> {
    ensure!(MODS.get().is_none(), "native mods already loaded");
    crate::screens::set_memory(services.gpu.screen_memory);
    // Before any mod starts, and so before the card opens: see `programs`.
    start_programs(folder);
    TITLE_BASE.store(base, Ordering::Release);
    TITLE_IMAGE_SIZE.store(info.size_of_image as usize, Ordering::Release);
    NOTIFY_VRAM_WRITE.store(services.notify_vram_write as usize, Ordering::Release);

    // Prepare verified title script natives before calling mod entry points so mods can resolve
    // native hashes during initialization. Failures are non-fatal for mods not using natives.
    if let Err(why) = unsafe { natives::prepare(folder, base, info) } {
        tracing::warn!(%why, "mods: script native discovery unavailable for this build");
    }

    let runtime = load_from_folder(
        folder,
        base,
        info.size_of_image,
        info.timestamp,
        services,
        input::state().clone(),
        true,
        |ticking| {
            if ticking {
                // SAFETY: title image is mapped and no title thread has started yet; runs BEFORE
                // `changes.apply()` so a failed script hook leaves title bytes untouched.
                unsafe { crate::script_hook::ensure_mod_tick(base, info) }?;
            }
            Ok(())
        },
    )?;
    let active = !runtime.loaded.is_empty() || runtime.has_discovered_mods;
    let _ = MODS.set(runtime);
    ACTIVE_MODS.store(active, Ordering::Release);
    Ok(())
}

/// Isolated offline mod runtime for end-to-end `.so` integration tests without a live title image.
#[doc(hidden)]
pub struct OfflineRuntime(ModRuntime);

/// Loads native mods from `folder` into an isolated runtime without patching a live title image.
///
/// # Safety
/// Any `.so` libraries discovered under `folder` are opened with `dlopen` and their
/// `pengvin_mod_entry` entry points are executed as trusted ABI v1 native mods.
#[doc(hidden)]
pub unsafe fn load_offline(folder: &Path, services: HostServices) -> Result<OfflineRuntime> {
    let runtime = load_from_folder(
        folder,
        0,
        0,
        0,
        services,
        input::InputState::new(),
        false,
        |_| Ok(()),
    )?;
    Ok(OfflineRuntime(runtime))
}

impl OfflineRuntime {
    pub fn active_mod_ids(&self) -> Vec<String> {
        self.0
            .loaded
            .iter()
            .map(|m| m.ctx.mod_id.clone())
            .collect()
    }

    pub fn tick(&self, frame: u32, player_ready: bool) {
        self.0.run_tick(frame, player_ready);
    }

    pub fn keys(&self, down: &[u8]) {
        self.0.process_keys(down, Instant::now(), false);
    }

    pub fn pad(&self, buttons: u32) -> u32 {
        self.0.process_pad(buttons, (0.0, 0.0), false)
    }

    pub fn captures(&self, vk: u8) -> bool {
        self.0.captures(vk)
    }

    pub fn has_overlay(&self) -> bool {
        self.0.has_overlay()
    }

    pub fn overlay(&self, surface: &Overlay) {
        self.0.render_overlay(surface);
    }

    pub fn has_active_toasts(&self) -> bool {
        self.0.toasts.has_active()
    }

    pub fn settings_sections(&self) -> Vec<ModSettingsSection> {
        self.0.settings_sections()
    }

    pub fn set_config_bool(&self, id: u32, value: bool) -> bool {
        self.0.config.set_bool(id, value)
    }

    pub fn set_config_int(&self, id: u32, value: i64) -> bool {
        self.0.config.set_int(id, value)
    }

    pub fn set_config_float(&self, id: u32, value: f64) -> bool {
        self.0.config.set_float(id, value)
    }

    pub fn set_config_choice(&self, id: u32, value: u32) -> bool {
        self.0.config.set_choice(id, value)
    }

    pub fn trigger_config_button(&self, id: u32) -> bool {
        self.0.config.trigger_button(id)
    }

    pub fn reset_config_item(&self, id: u32) -> bool {
        self.0.config.reset_item(id)
    }

    pub fn reset_all_settings(&self) {
        self.0.config.reset_all();
    }

    pub fn start_hotkey_capture(&self, action_id: u32) -> bool {
        self.0.start_hotkey_capture(action_id, false)
    }

    pub fn cancel_hotkey_capture(&self) {
        self.0.cancel_hotkey_capture(false);
    }

    pub fn capturing_hotkey(&self) -> Option<u32> {
        self.0.capture.target()
    }

    pub fn hotkey_capture_active(&self) -> bool {
        self.0.hotkey_capture_active()
    }

    pub fn take_settings_dirty(&self) -> bool {
        self.0.capture.take_dirty()
    }

    pub fn reset_action_hotkey(&self, action_id: u32) -> bool {
        self.0.actions.reset_action(action_id)
    }

    pub fn reset_all_hotkeys(&self) {
        self.0.actions.reset_defaults();
    }

    pub fn shutdown(&self) {
        self.0.shutdown(false);
    }

    pub fn emit_host_event(&self, topic: &str, payload: &[u8]) {
        if !self.0.stopped.load(Ordering::Acquire)
            && let Ok(text) = std::str::from_utf8(payload)
        {
            self.0.events_bus.emit_host(topic, text);
        }
    }
}

/// Publishes a host-originated event to all subscribed mods (no-op when mods are inactive).
pub fn emit_host_event(topic: &str, payload: &[u8]) {
    if !is_active() {
        return;
    }
    let Some(mods) = MODS.get() else {
        return;
    };
    if mods.stopped.load(Ordering::Acquire) {
        return;
    }
    if let Ok(text) = std::str::from_utf8(payload) {
        mods.events_bus.emit_host(topic, text);
    }
}

fn parse_spawn_vehicle(payload: &str) -> Option<(u64, [f32; 3], f32)> {
    let text = payload.trim().trim_matches('"');
    let mut parts = text.split_whitespace();
    let key_tok = parts.next()?;
    let model_key = if let Some(hex) = key_tok
        .strip_prefix("0x")
        .or_else(|| key_tok.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()?
    } else {
        key_tok.parse::<u64>().ok()?
    };
    let x: f32 = parts.next()?.parse().ok()?;
    let y: f32 = parts.next()?.parse().ok()?;
    let z: f32 = parts.next()?.parse().ok()?;
    let heading: f32 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || !x.is_finite()
        || !y.is_finite()
        || !z.is_finite()
        || !heading.is_finite()
    {
        return None;
    }
    Some((model_key, [x, y, z], heading))
}

/// Intercepts host bridge topics emitted by mods via `events.emit(topic, payload)`.
/// Returns `None` for normal mod-to-mod topics, `Some(true)` if handled, `Some(false)` on bad payload.
fn try_handle_host_event(bus: &events::Bus, topic: &str, payload: &str) -> Option<bool> {
    match topic {
        "pengvin:hud.step" => {
            let trimmed = payload.trim().trim_matches('"');
            let Ok(delta) = trimmed.parse::<i32>() else {
                return Some(false);
            };
            let level = pengvin_core::hud::step(delta);
            bus.emit_host("pengvin:hud.level", level.label());
            Some(true)
        }
        "pengvin:hud.query" => {
            let level = pengvin_core::hud::level();
            bus.emit_host("pengvin:hud.level", level.label());
            Some(true)
        }
        "pengvin:spawn_vehicle" => {
            let Some((model_key, at, heading)) = parse_spawn_vehicle(payload) else {
                bus.emit_host(
                    "pengvin:spawn_vehicle_result",
                    "err:invalid spawn_vehicle payload",
                );
                return Some(false);
            };
            crate::script_hook::queue_mod_vehicle_spawn(model_key, at, heading);
            Some(true)
        }
        _ => None,
    }
}

/// Shuts down all loaded mods in reverse load order and cleans up host resources.
pub fn shutdown() {
    if let Some(mods) = MODS.get() {
        mods.shutdown(true);
    }
}

/// Fast lock-free check used by input, DirectStorage, and HUD hot paths to skip mod work
/// when `title.mods` is not configured or empty.
pub fn is_active() -> bool {
    ACTIVE_MODS.load(Ordering::Relaxed)
}

/// Returns whether at least one native mod is actively loaded and running.
pub fn has_loaded_mods() -> bool {
    is_active()
        && MODS
            .get()
            .is_some_and(|m| !m.stopped.load(Ordering::Acquire) && !m.loaded.is_empty())
}

/// Returns whether the native Settings → PengVIn → Mods tab should be shown (`title.mods`
/// configured and at least one mod active or discovered).
pub fn has_settings_tab() -> bool {
    is_active()
        && MODS.get().is_some_and(|m| {
            !m.stopped.load(Ordering::Acquire) && (!m.loaded.is_empty() || m.has_discovered_mods)
        })
}

// --- Native Settings → PengVIn → Mods bridge ---

pub fn settings_sections() -> Vec<ModSettingsSection> {
    MODS.get()
        .map_or_else(Vec::new, ModRuntime::settings_sections)
}

pub fn set_config_bool(id: u32, value: bool) -> bool {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .is_some_and(|m| m.config.set_bool(id, value))
}

pub fn set_config_int(id: u32, value: i64) -> bool {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .is_some_and(|m| m.config.set_int(id, value))
}

pub fn set_config_float(id: u32, value: f64) -> bool {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .is_some_and(|m| m.config.set_float(id, value))
}

pub fn set_config_choice(id: u32, value: u32) -> bool {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .is_some_and(|m| m.config.set_choice(id, value))
}

pub fn trigger_config_button(id: u32) -> bool {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .is_some_and(|m| m.config.trigger_button(id))
}

pub fn reset_config_item(id: u32) -> bool {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .is_some_and(|m| m.config.reset_item(id))
}

pub fn reset_all_settings() {
    if let Some(mods) = MODS.get().filter(|m| !m.stopped.load(Ordering::Acquire)) {
        mods.config.reset_all();
    }
}

pub fn start_hotkey_capture(action_id: u32) -> bool {
    MODS.get()
        .is_some_and(|m| m.start_hotkey_capture(action_id, true))
}

pub fn cancel_hotkey_capture() {
    if let Some(mods) = MODS.get() {
        mods.cancel_hotkey_capture(true);
    }
}

pub fn capturing_hotkey() -> Option<u32> {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .and_then(|m| m.capture.target())
}

/// Returns whether a live hotkey rebind capture is currently active in Settings → PengVIn → Mods.
pub fn hotkey_capture_active() -> bool {
    CAPTURE_ACTIVE.load(Ordering::Acquire)
}

/// Alias for [`hotkey_capture_active`].
pub fn menu_open() -> bool {
    hotkey_capture_active()
}

pub fn take_settings_dirty() -> bool {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .is_some_and(|m| m.capture.take_dirty())
}

pub fn reset_action_hotkey(action_id: u32) -> bool {
    MODS.get()
        .filter(|m| !m.stopped.load(Ordering::Acquire))
        .is_some_and(|m| m.actions.reset_action(action_id))
}

pub fn reset_all_hotkeys() {
    if let Some(mods) = MODS.get().filter(|m| !m.stopped.load(Ordering::Acquire)) {
        mods.actions.reset_defaults();
    }
}

/// Fast lock-free check returning `true` iff any mod overlay or active toast needs to be rendered
/// on this frame.
pub fn has_overlay() -> bool {
    if !is_active() {
        return false;
    }
    MODS.get().is_some_and(ModRuntime::has_overlay)
}

/// Renders active mod overlays in load order, followed by corner toasts.
pub fn overlay(surface: &Overlay) {
    if let Some(mods) = MODS.get() {
        mods.render_overlay(surface);
    }
}

pub(crate) fn ticking() -> bool {
    MODS.get().is_some_and(|m| {
        !m.stopped.load(Ordering::Acquire) && (m.ticking || m.script_observers.has_any())
    })
}

pub(crate) fn notify_script_observers(thread: usize, frame: u32) -> bool {
    MODS.get()
        .is_some_and(|m| m.notify_script_observers(thread, frame))
}

pub(crate) fn tick(frame: u32, player: bool) {
    if let Some(mods) = MODS.get() {
        mods.run_tick(frame, player);
    }
}

// --- Input entry points for `pengvin-hle` ---

pub fn set_window_focused(focused: bool) {
    input::state().set_window_focused(focused);
}

pub fn set_pad_vendor(slot: usize, vendor: PadVendor) {
    input::state().set_pad_vendor(slot, vendor);
}

pub fn set_pointer_abs(x: f32, y: f32, w: f32, h: f32) {
    let (out_w, out_h) = crate::resolution::output();
    if let Some((px, py)) =
        input::unmap_letterbox_pointer(x, y, w, h, out_w as f32, out_h as f32)
    {
        input::state().set_pointer_abs(px, py, true);
    } else {
        input::state().set_pointer_abs(0.0, 0.0, false);
    }
}

pub fn cursor_visible() -> bool {
    if !is_active() {
        return false;
    }
    MODS.get().is_some_and(ModRuntime::cursor_visible)
}

pub fn keys(down: &[u8]) {
    if let Some(mods) = MODS.get() {
        mods.process_keys(down, Instant::now(), true);
    }
}

pub fn captures(vk: u8) -> bool {
    if !is_active() {
        return false;
    }
    if CAPTURE_ACTIVE.load(Ordering::Acquire) || input::state().blocks_keyboard() {
        return true;
    }
    MODS.get().is_some_and(|mods| mods.captures(vk))
}

pub fn mouse(buttons: u8, raw: (i32, i32), wheel: i32) -> bool {
    MODS.get()
        .is_some_and(|mods| mods.process_mouse(buttons, raw, wheel))
}

pub fn wheel(notches: i32) -> bool {
    notches != 0 && input::state().blocks_mouse()
}

pub fn mouse_suppressed() -> bool {
    if !is_active() {
        return false;
    }
    MODS.get().is_some_and(ModRuntime::mouse_suppressed)
}

pub fn gamepad_mut(slot: usize, pad: &mut Option<Pad>) -> u32 {
    MODS.get()
        .map_or(0, |mods| mods.process_gamepad_mut(slot, pad))
}

pub fn pad_snapshot(pad: Option<Pad>) {
    if pad.is_none() {
        for slot in 0..input::MAX_PAD_SLOTS {
            input::state().update_pad(slot, None);
        }
    }
}

pub fn pad(buttons: u32, left: f32, right: f32) -> u32 {
    MODS.get()
        .map_or(0, |mods| mods.process_pad(buttons, (left, right), true))
}

/// Key edges mods asked to send to the title since the last call.
pub fn drain_injected_keys() -> Vec<(u8, bool)> {
    input::state().drain_injected_keys()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use pengvin_mod::actions::{ActionDesc, KeyChord, PadChord};
    use pengvin_mod::input::{
        PAD_A, PAD_LEFT_SHOULDER, PAD_RIGHT_SHOULDER, PAD_VIEW, VK_A, VK_ESCAPE, VK_F5, VK_F8,
        VK_G, VK_RETURN,
    };

    use super::*;
    use crate::mods::packages::{DiscoveredMod, ModStatus};

    fn dummy_services() -> HostServices {
        HostServices::noop()
    }

    fn discovered(id: &str, root: &Path) -> DiscoveredMod {
        DiscoveredMod {
            id: id.to_owned(),
            name: id.to_owned(),
            version: "1.0.0".to_owned(),
            author: String::new(),
            description: String::new(),
            library: None,
            dir: root.join(id),
            requires: Vec::new(),
            network: false,
            default_enabled: true,
            enabled: true,
            status: ModStatus::Active,
        }
    }

    #[test]
    fn failed_mod_entry_rolls_back_staged_actions_configs_and_patches() {
        let dir = tempfile::tempdir().unwrap();
        // Heap-backed fake "title image" so `stage_patch` reads real mapped memory.
        let image = vec![0x90u8; 256];
        let base = image.as_ptr() as usize;
        let image_size = image.len() as u32;

        unsafe extern "C" fn good_mod_entry(
            host: *const HostApi,
            _callbacks: *mut ModCallbacks,
        ) -> bool {
            let api = unsafe { &*host };
            let desc = ActionDesc {
                id: Utf8::new("good_action"),
                label: Utf8::new("Good Action"),
                default_key: KeyChord::key(VK_G),
                ..ActionDesc::default()
            };
            assert_ne!(unsafe { (api.actions.register)(api.actions.ctx, &desc) }, 0);
            assert_ne!(
                unsafe {
                    (api.config.register_bool)(
                        api.config.ctx,
                        Utf8::new("enabled"),
                        Utf8::new("Enabled"),
                        Utf8::empty(),
                        true,
                        None,
                        0,
                    )
                },
                0
            );
            let exp = [0x90u8; 4];
            let new = [0xCCu8; 4];
            assert!(unsafe {
                (api.hooks.stage_patch)(api.hooks.ctx, api.title_base + 16, exp.as_ptr(), new.as_ptr(), 4)
            });
            true
        }

        unsafe extern "C" fn failing_mod_entry(
            host: *const HostApi,
            _callbacks: *mut ModCallbacks,
        ) -> bool {
            let api = unsafe { &*host };
            let desc = ActionDesc {
                id: Utf8::new("bad_action"),
                label: Utf8::new("Bad Action"),
                default_key: KeyChord::key(VK_F5),
                ..ActionDesc::default()
            };
            assert_ne!(unsafe { (api.actions.register)(api.actions.ctx, &desc) }, 0);
            assert_ne!(
                unsafe {
                    (api.config.register_int)(
                        api.config.ctx,
                        Utf8::new("speed"),
                        Utf8::new("Speed"),
                        Utf8::empty(),
                        10,
                        0,
                        100,
                        1,
                        None,
                        0,
                    )
                },
                0
            );
            // Stage a valid patch at offset 32 (no collision) and a colliding patch at offset 16.
            let exp = [0x90u8; 4];
            let new = [0x90u8, 0x90, 0x90, 0xCC];
            assert!(unsafe {
                (api.hooks.stage_patch)(api.hooks.ctx, api.title_base + 32, exp.as_ptr(), new.as_ptr(), 4)
            });
            assert!(!unsafe {
                (api.hooks.stage_patch)(api.hooks.ctx, api.title_base + 16, exp.as_ptr(), new.as_ptr(), 4)
            });
            // Acquire focus before refusing initialization; rollback must release it.
            assert!((api.input.focus)(api.input.ctx, true));
            false
        }

        unsafe extern "C" fn third_mod_entry(
            host: *const HostApi,
            _callbacks: *mut ModCallbacks,
        ) -> bool {
            let api = unsafe { &*host };
            // Offset 32 must be free again because `failing_mod` was rolled back.
            let exp = [0x90u8; 4];
            let new = [0xC3u8; 4];
            assert!(unsafe {
                (api.hooks.stage_patch)(api.hooks.ctx, api.title_base + 32, exp.as_ptr(), new.as_ptr(), 4)
            });
            // Offset 16 must still belong to `good_mod` and collide.
            assert!(!unsafe {
                (api.hooks.stage_patch)(api.hooks.ctx, api.title_base + 16, exp.as_ptr(), new.as_ptr(), 4)
            });
            true
        }

        let mut env = InitEnv::new(
            dir.path(),
            base,
            image_size,
            0,
            dummy_services(),
            input::InputState::new(),
        );

        let mut loaded = Vec::new();
        let good = env
            .init_with_entry("good-mod", &dir.path().join("good-mod"), good_mod_entry, None)
            .unwrap();
        loaded.push(good);

        let failed = env.init_with_entry(
            "bad-mod",
            &dir.path().join("bad-mod"),
            failing_mod_entry,
            None,
        );
        assert!(failed.is_err(), "failing mod entry must return Err");
        assert_eq!(
            env.input_state.focus_owner(),
            0,
            "failed mod rollback must release focus"
        );

        let third = env
            .init_with_entry(
                "third-mod",
                &dir.path().join("third-mod"),
                third_mod_entry,
                None,
            )
            .unwrap();
        // While `third-mod` is the current mod in staging, `good-mod`'s context cannot stage.
        let exp = [0x90u8; 4];
        let new = [0xCCu8; 4];
        assert!(
            !unsafe {
                hooks_stage_patch_ffi(
                    std::ptr::from_ref(&*loaded[0].ctx) as usize,
                    base + 64,
                    exp.as_ptr(),
                    new.as_ptr(),
                    4,
                )
            },
            "non-current mod context must not stage patches on behalf of another mod"
        );
        loaded.push(third);

        // Only `good-mod`'s actions and configs remain; `bad-mod`'s were completely rolled back.
        let actions = env.actions.snapshot();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].mod_id, "good-mod");
        assert_eq!(actions[0].action_id, "good_action");

        assert_eq!(env.config.mods_with_configs(), vec!["good-mod".to_owned()]);
        assert!(env.config.items_for_mod("bad-mod").is_empty());

        let collisions = env
            .staging
            .0
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .collisions()
            .to_vec();
        assert_eq!(collisions.len(), 1);
        assert_eq!(collisions[0].owner, "good-mod");
        assert_eq!(collisions[0].requester, "third-mod");

        let runtime = env
            .finish(
                vec![
                    discovered("good-mod", dir.path()),
                    discovered("bad-mod", dir.path()),
                    discovered("third-mod", dir.path()),
                ],
                loaded,
                Vec::new(),
                false,
                |_| Ok(()),
            )
            .unwrap();
        runtime.shutdown(false);
    }

    #[test]
    fn a_mod_s_screens_are_gone_before_it_shuts_down() {
        static WATCHER: AtomicU64 = AtomicU64::new(0);
        static WATCHED_AT_SHUTDOWN: Mutex<Vec<bool>> = Mutex::new(Vec::new());

        unsafe extern "C" fn on_read(_: usize, _: u64, _: *const u8, _: usize) {}

        unsafe extern "C" fn on_shutdown(_: usize) {
            let whole = crate::screens::Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            };
            let style = crate::screens::Style::default();
            let watched = crate::screens::may_paint(WATCHER.load(Ordering::Acquire), whole, &style);
            WATCHED_AT_SHUTDOWN
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(watched);
        }

        unsafe extern "C" fn entry(host: *const HostApi, callbacks: *mut ModCallbacks) -> bool {
            let api = unsafe { &*host };
            let cb = unsafe { &mut *callbacks };
            // A size no other test uses: the registry is process-wide.
            let watcher = pengvin_mod::screens::ScreenWatcher {
                size: pengvin_mod::screens::ScreenWatcher::SIZE_V1_4,
                width: 207,
                height: 11,
                read_x: 0,
                read_y: 0,
                read_width: 1,
                read_height: 1,
                read_every_ms: 0,
                on_read: Some(on_read),
            };
            let handle = unsafe { (api.screens.watch)(api.screens.ctx, &watcher, 0) };
            WATCHER.store(handle, Ordering::Release);
            cb.shutdown = Some(on_shutdown);
            handle != 0
        }

        // The title stops; or loading fails after the mod started.
        for fails in [false, true] {
            WATCHED_AT_SHUTDOWN.lock().unwrap().clear();
            let dir = tempfile::tempdir().unwrap();
            let image = [0x90u8; 64];
            let base = image.as_ptr() as usize;
            let mut env = InitEnv::new(
                dir.path(),
                base,
                image.len() as u32,
                0,
                dummy_services(),
                input::InputState::new(),
            );
            let id = "screens-at-shutdown";
            let loaded = env
                .init_with_entry(id, &dir.path().join(id), entry, None)
                .unwrap();
            let finished = env.finish(
                vec![discovered(id, dir.path())],
                vec![loaded],
                Vec::new(),
                fails,
                |_| {
                    if fails {
                        Err(anyhow::anyhow!("stop"))
                    } else {
                        Ok(())
                    }
                },
            );
            if let Ok(runtime) = finished {
                runtime.shutdown(false);
            }
            let seen = WATCHED_AT_SHUTDOWN.lock().unwrap().clone();
            assert_eq!(seen, vec![false], "loading fails: {fails}");
        }
    }

    #[test]
    fn a_mod_s_programs_have_the_network_only_when_its_package_asked() {
        static ANSWER: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

        unsafe extern "C" fn entry(host: *const HostApi, _: *mut ModCallbacks) -> bool {
            let api = unsafe { &*host };
            use pengvin_mod::programs::{ProgramRun, ProgramStarted};
            let program = c"true".as_ptr();
            let run = ProgramRun {
                size: ProgramRun::SIZE_V1_4,
                argc: 1,
                argv: &program,
                input: -1,
                extra: 0,
                flags: ProgramRun::NETWORK,
            };
            // SAFETY: zeroes are a valid answer to fill.
            let mut started: ProgramStarted = unsafe { std::mem::zeroed() };
            started.size = ProgramStarted::SIZE_V1_4;
            // SAFETY: a live request and answer, for the call.
            let answer = unsafe { (api.programs.run)(api.programs.ctx, &run, &mut started) };
            ANSWER.store(answer, Ordering::Release);
            true
        }

        let dir = tempfile::tempdir().unwrap();
        let image = [0x90u8; 64];
        let mut env = InitEnv::new(
            dir.path(),
            image.as_ptr() as usize,
            image.len() as u32,
            0,
            dummy_services(),
            input::InputState::new(),
        );
        env.network.insert("asked".to_owned());
        // No helper runs in these tests: a request it would see is answered `ENOSYS`.
        let cases = [("asked", libc::ENOSYS), ("did-not-ask", libc::EACCES)];
        let mut loaded = Vec::new();
        for (id, want) in cases {
            ANSWER.store(0, Ordering::Release);
            loaded.push(env.init_with_entry(id, &dir.path().join(id), entry, None).unwrap());
            assert_eq!(ANSWER.load(Ordering::Acquire), want, "{id}");
        }
    }

    #[test]
    fn failed_finish_before_apply_shuts_down_initialized_mods_in_reverse_order() {
        static SHUTDOWN_ORDER: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        static CLEAR_CALLS: AtomicU32 = AtomicU32::new(0);

        fn record_clear() {
            CLEAR_CALLS.fetch_add(1, Ordering::Relaxed);
        }

        unsafe extern "C" fn on_shutdown(user: usize) {
            SHUTDOWN_ORDER
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(user as u32);
        }

        unsafe extern "C" fn entry_a(host: *const HostApi, callbacks: *mut ModCallbacks) -> bool {
            let api = unsafe { &*host };
            let cb = unsafe { &mut *callbacks };
            let exp = [0x90u8; 4];
            let new = [0xCCu8; 4];
            assert!(unsafe {
                (api.hooks.stage_patch)(api.hooks.ctx, api.title_base, exp.as_ptr(), new.as_ptr(), 4)
            });
            assert!((api.input.focus)(api.input.ctx, true));
            cb.user = 1;
            cb.shutdown = Some(on_shutdown);
            true
        }

        unsafe extern "C" fn entry_b(_host: *const HostApi, callbacks: *mut ModCallbacks) -> bool {
            let cb = unsafe { &mut *callbacks };
            cb.user = 2;
            cb.shutdown = Some(on_shutdown);
            true
        }

        SHUTDOWN_ORDER.lock().unwrap().clear();
        CLEAR_CALLS.store(0, Ordering::Relaxed);

        let dir = tempfile::tempdir().unwrap();
        let image = [0x90u8; 64];
        let base = image.as_ptr() as usize;
        let input_state = input::InputState::new();
        let mut services = dummy_services();
        services.clear_pcm_taps = record_clear;
        services.clear_vfs_overrides = record_clear;
        services.clear_pre_upscale = record_clear;

        let mut env = InitEnv::new(
            dir.path(),
            base,
            image.len() as u32,
            0,
            services,
            input_state.clone(),
        );
        let mod_a = env
            .init_with_entry(
                "abort-mod-a",
                &dir.path().join("abort-mod-a"),
                entry_a,
                None,
            )
            .unwrap();
        let mod_b = env
            .init_with_entry(
                "abort-mod-b",
                &dir.path().join("abort-mod-b"),
                entry_b,
                None,
            )
            .unwrap();
        assert_ne!(input_state.focus_owner(), 0);

        let err = env.finish(
            vec![
                discovered("abort-mod-a", dir.path()),
                discovered("abort-mod-b", dir.path()),
            ],
            vec![mod_a, mod_b],
            Vec::new(),
            true,
            |ticking| {
                assert!(ticking);
                anyhow::bail!("simulated ensure_mod_tick failure")
            },
        );
        assert!(err.is_err());
        assert_eq!(
            *SHUTDOWN_ORDER.lock().unwrap(),
            vec![2, 1],
            "initialized mods must shut down in reverse load order on finish failure"
        );
        assert_eq!(
            input_state.focus_owner(),
            0,
            "abort cleanup must release mod focus"
        );
        assert_eq!(
            CLEAR_CALLS.load(Ordering::Relaxed),
            3,
            "abort cleanup must invoke all global clear_* hooks"
        );
        assert_eq!(
            &image[..4],
            &[0x90u8; 4],
            "staged patches must not be applied when pre-apply hook fails"
        );
    }

    #[test]
    fn memory_read_and_write_reject_oversized_and_wrapping_buffers() {
        let mut buf = [0u8; 8];
        let src = [1u8; 8];
        let over_isize = (isize::MAX as usize) + 1;
        let wrap_mut = (usize::MAX - 3) as *mut u8;
        let wrap_const = (usize::MAX - 3) as *const u8;

        let read_cases = [
            ("null_out", buf.as_ptr() as usize, std::ptr::null_mut(), 4),
            ("len_over_isize_max", buf.as_ptr() as usize, buf.as_mut_ptr(), over_isize),
            ("len_usize_max", buf.as_ptr() as usize, buf.as_mut_ptr(), usize::MAX),
            ("wrapping_out_ptr", src.as_ptr() as usize, wrap_mut, 8),
            ("wrapping_addr", usize::MAX - 4, buf.as_mut_ptr(), 8),
        ];
        for (name, addr, out, len) in read_cases {
            assert!(
                !unsafe { memory_read_ffi(addr, out, len) },
                "memory_read_ffi must reject {name}"
            );
        }

        let write_cases = [
            ("null_data", buf.as_mut_ptr() as usize, std::ptr::null(), 4),
            ("len_over_isize_max", buf.as_mut_ptr() as usize, src.as_ptr(), over_isize),
            ("len_usize_max", buf.as_mut_ptr() as usize, src.as_ptr(), usize::MAX),
            ("wrapping_data_ptr", buf.as_mut_ptr() as usize, wrap_const, 8),
            ("wrapping_addr", usize::MAX - 4, src.as_ptr(), 8),
        ];
        for (name, addr, data, len) in write_cases {
            assert!(
                !unsafe { memory_write_ffi(addr, data, len) },
                "memory_write_ffi must reject {name}"
            );
        }
    }

    #[test]
    fn hotkey_capture_overrides_mod_focus_suppresses_keys_and_syncs_held_state() {
        struct Counters {
            key_hits: AtomicU32,
            pad_hits: AtomicU32,
            action_hits: AtomicU32,
        }

        let counters = Box::leak(Box::new(Counters {
            key_hits: AtomicU32::new(0),
            pad_hits: AtomicU32::new(0),
            action_hits: AtomicU32::new(0),
        }));
        let counters_ptr = std::ptr::from_ref(counters) as usize;

        unsafe extern "C" fn on_action(user: usize, _id: ActionId) {
            let c = unsafe { &*(user as *const Counters) };
            c.action_hits.fetch_add(1, Ordering::Relaxed);
        }

        unsafe extern "C" fn on_key(user: usize, _vk: u8, down: bool, _rep: u16, _mods: u8) -> bool {
            if down {
                let c = unsafe { &*(user as *const Counters) };
                c.key_hits.fetch_add(1, Ordering::Relaxed);
            }
            false
        }
        unsafe extern "C" fn on_gamepad(
            user: usize,
            _slot: u32,
            _conn: bool,
            _pad: *mut Pad,
        ) -> u32 {
            let c = unsafe { &*(user as *const Counters) };
            c.pad_hits.fetch_add(1, Ordering::Relaxed);
            0
        }

        static TEST_USER: AtomicUsize = AtomicUsize::new(0);
        TEST_USER.store(counters_ptr, Ordering::Release);

        unsafe extern "C" fn focused_mod_entry(
            host: *const HostApi,
            callbacks: *mut ModCallbacks,
        ) -> bool {
            let api = unsafe { &*host };
            let cb = unsafe { &mut *callbacks };
            assert!((api.input.focus)(api.input.ctx, true));
            let user = TEST_USER.load(Ordering::Acquire);
            let desc = ActionDesc {
                id: Utf8::new("act"),
                label: Utf8::new("Act"),
                default_key: KeyChord::key(VK_G),
                default_pad: PadChord::new(PAD_A),
                callback: Some(on_action),
                user,
                ..ActionDesc::default()
            };
            assert_ne!(unsafe { (api.actions.register)(api.actions.ctx, &desc) }, 0);
            cb.user = user;
            cb.on_key = Some(on_key);
            cb.on_gamepad = Some(on_gamepad);
            true
        }

        let dir = tempfile::tempdir().unwrap();
        let mut env = InitEnv::new(
            dir.path(),
            0x10000,
            0x1000,
            0,
            dummy_services(),
            input::InputState::new(),
        );
        let mod_a = env
            .init_with_entry(
                "focused-mod",
                &dir.path().join("focused-mod"),
                focused_mod_entry,
                None,
            )
            .unwrap();
        let runtime = env
            .finish(
                vec![discovered("focused-mod", dir.path())],
                vec![mod_a],
                Vec::new(),
                false,
                |_| Ok(()),
            )
            .unwrap();

        let t0 = Instant::now();
        assert!(!runtime.hotkey_capture_active());
        assert!(!runtime.has_overlay());
        let sections = runtime.settings_sections();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].hotkeys.len(), 1);
        let action_id = sections[0].hotkeys[0].id;
        assert_eq!(sections[0].hotkeys[0].combined_display, "G / A");

        // While not capturing, focused mod receives keys and gamepad normally.
        runtime.process_keys(&[VK_A], t0, false);
        runtime.process_keys(&[], t0, false);
        assert_eq!(counters.key_hits.load(Ordering::Relaxed), 1);
        let mut p = Some(Pad::default());
        assert_eq!(runtime.process_gamepad_mut(0, &mut p), 0);
        assert_eq!(counters.pad_hits.load(Ordering::Relaxed), 1);

        // Start hotkey capture even though `focused-mod` owns exclusive focus.
        assert!(!runtime.start_hotkey_capture(9999, false));
        assert!(runtime.start_hotkey_capture(action_id, false));
        assert!(runtime.hotkey_capture_active());
        assert_eq!(runtime.capture.target(), Some(action_id));
        assert!(runtime.settings_sections()[0].hotkeys[0].capturing);
        assert!(runtime.captures(VK_A), "active capture must suppress all keys");

        // While capturing, focused mod callbacks are completely suppressed.
        let before_k = counters.key_hits.load(Ordering::Relaxed);
        let before_p = counters.pad_hits.load(Ordering::Relaxed);
        assert_eq!(runtime.process_gamepad_mut(0, &mut p), u32::MAX);
        assert_eq!(counters.pad_hits.load(Ordering::Relaxed), before_p);

        // Binding F8 finishes capture, keeps F8 suppressed until release, and sets dirty.
        runtime.process_keys(&[VK_F8], t0, false);
        assert!(!runtime.hotkey_capture_active());
        assert!(runtime.capture.take_dirty());
        assert!(!runtime.capture.take_dirty());
        assert!(
            runtime.captures(VK_F8),
            "bound key must remain suppressed until release"
        );
        runtime.process_keys(&[], t0, false);
        assert!(!runtime.captures(VK_F8));
        assert_eq!(counters.key_hits.load(Ordering::Relaxed), before_k);
        assert_eq!(runtime.actions.snapshot()[0].key, KeyChord::key(VK_F8));
        assert_eq!(
            runtime.settings_sections()[0].hotkeys[0].combined_display,
            "F8 / A"
        );

        // Gamepad chord capture (LB+RB+View) commits on release while preserving key chord.
        assert!(runtime.start_hotkey_capture(action_id, false));
        let pad_chord = PAD_LEFT_SHOULDER | PAD_RIGHT_SHOULDER | PAD_VIEW;
        assert_eq!(runtime.process_pad(pad_chord, (0.0, 0.0), false), u32::MAX);
        assert_eq!(runtime.process_pad(0, (0.0, 0.0), false), u32::MAX);
        assert!(!runtime.hotkey_capture_active());
        assert!(runtime.capture.take_dirty());
        assert_eq!(runtime.actions.snapshot()[0].pad, PadChord::new(pad_chord));
        assert_eq!(runtime.actions.snapshot()[0].key, KeyChord::key(VK_F8));

        // Cancelling via Esc suppresses Esc until release so Pause Settings never closes.
        assert!(runtime.start_hotkey_capture(action_id, false));
        runtime.process_keys(&[VK_ESCAPE], t0, false);
        assert!(!runtime.hotkey_capture_active());
        assert!(runtime.capture.take_dirty());
        assert!(
            runtime.captures(VK_ESCAPE),
            "cancelling Esc must stay captured until release"
        );
        runtime.process_keys(&[], t0, false);
        assert!(!runtime.captures(VK_ESCAPE));

        // Focused mod receives keys again once capture has ended.
        runtime.process_keys(&[VK_A], t0, false);
        runtime.process_keys(&[], t0, false);
        assert_eq!(counters.key_hits.load(Ordering::Relaxed), before_k + 1);

        // Regression check for `sync_key_held` during rebind capture:
        // Bind action to VK_RETURN, then press VK_RETURN, start capture while VK_RETURN is held,
        // release VK_RETURN while capturing, and cancel via VK_ESCAPE so only `sync_key_held`
        // clears `ActionRegistry::held_keys[VK_RETURN]`.
        assert!(runtime.start_hotkey_capture(action_id, false));
        runtime.process_keys(&[VK_RETURN], t0, false);
        runtime.process_keys(&[], t0, false);
        assert_eq!(runtime.actions.snapshot()[0].key, KeyChord::key(VK_RETURN));

        runtime.process_keys(&[VK_RETURN], t0, false);
        // Self-focus allows `focused-mod`'s own hotkey to fire once here; drain so the
        // `sync_key_held` check below measures only the post-capture press.
        runtime.actions.drain_pending();
        let hits_before_capture_release = counters.action_hits.load(Ordering::Relaxed);
        assert_eq!(hits_before_capture_release, 1);
        assert!(runtime.start_hotkey_capture(action_id, false));
        runtime.process_keys(&[], t0, false);
        assert!(
            runtime.hotkey_capture_active(),
            "releasing activating Enter must not self-bind"
        );
        runtime.process_keys(&[VK_ESCAPE], t0, false);
        runtime.process_keys(&[], t0, false);
        assert!(!runtime.hotkey_capture_active());

        // Release exclusive mod focus, then press Enter once.
        runtime.loaded[0].ctx.input.focus(false);
        runtime.process_keys(&[VK_RETURN], t0, false);
        runtime.process_keys(&[], t0, false);
        runtime.actions.drain_pending();
        assert_eq!(
            counters.action_hits.load(Ordering::Relaxed),
            hits_before_capture_release + 1,
            "VK_RETURN released during capture must not stay stuck in ActionRegistry::held_keys"
        );

        // Regression check: holding a consumed hotkey past repeat delay must NOT leak repeat edges
        // (`repeats >= 1`) to `ModCallbacks::on_key` and must not re-fire the action.
        let key_hits_before_repeat = counters.key_hits.load(Ordering::Relaxed);
        let t_press = t0 + Duration::from_secs(1);
        runtime.process_keys(&[VK_RETURN], t_press, false);
        runtime.process_keys(
            &[VK_RETURN],
            t_press + KEY_REPEAT_DELAY + Duration::from_millis(10),
            false,
        );
        runtime.process_keys(
            &[VK_RETURN],
            t_press + KEY_REPEAT_DELAY + KEY_REPEAT_INTERVAL + Duration::from_millis(20),
            false,
        );
        runtime.process_keys(
            &[],
            t_press + KEY_REPEAT_DELAY + KEY_REPEAT_INTERVAL + Duration::from_millis(30),
            false,
        );
        runtime.actions.drain_pending();
        assert_eq!(
            counters.action_hits.load(Ordering::Relaxed),
            hits_before_capture_release + 2,
            "holding a consumed hotkey past repeat delay must fire the action only once"
        );
        assert_eq!(
            counters.key_hits.load(Ordering::Relaxed),
            key_hits_before_repeat,
            "consumed hotkey repeats must not leak to ModCallbacks::on_key"
        );

        runtime.shutdown(false);
    }

    #[test]
    fn declare_mod_full_lifecycle_configs_hotkey_overlay_and_shutdown() {
        use std::sync::atomic::AtomicU64;

        use pengvin_mod::input::{MOD_CTRL, VK_CONTROL, VK_F7};
        use pengvin_mod::{Host, LogLevel, NativeMod};

        #[derive(Default)]
        struct Counters {
            ticks: AtomicU32,
            ready_ticks: AtomicU32,
            pings: AtomicU32,
            shutdowns: AtomicU32,
        }

        static COUNTERS: OnceLock<Counters> = OnceLock::new();
        let counters = COUNTERS.get_or_init(Counters::default);
        counters.ticks.store(0, Ordering::Relaxed);
        counters.ready_ticks.store(0, Ordering::Relaxed);
        counters.pings.store(0, Ordering::Relaxed);
        counters.shutdowns.store(0, Ordering::Relaxed);

        struct SdkMod {
            host: Host,
            enabled_cfg: AtomicU32,
            enabled: AtomicBool,
            scale_bits: AtomicU64,
            corner: AtomicU32,
        }

        impl NativeMod for SdkMod {
            const HAS_OVERLAY: bool = true;

            fn init(host: Host) -> Result<Self, String> {
                host.log(LogLevel::Info, "sdk-mod init");
                Ok(Self {
                    host,
                    enabled_cfg: AtomicU32::new(0),
                    enabled: AtomicBool::new(true),
                    scale_bits: AtomicU64::new(1.0_f64.to_bits()),
                    corner: AtomicU32::new(0),
                })
            }

            fn register(&self, host: Host) -> Result<(), String> {
                let user = std::ptr::from_ref(self) as usize;
                let cfg = host.config();
                let enabled_id = cfg
                    .register_bool("enabled", "Show badge", "", true, Some(on_enabled), user)
                    .ok_or("enabled")?;
                self.enabled_cfg.store(enabled_id, Ordering::Release);
                self.enabled.store(cfg.get_bool(enabled_id), Ordering::Release);
                let scale_id = cfg
                    .register_float(
                        "scale",
                        "Scale",
                        "",
                        1.0,
                        0.75,
                        2.0,
                        0.25,
                        Some(on_scale),
                        user,
                    )
                    .ok_or("scale")?;
                self.scale_bits
                    .store(cfg.get_float(scale_id).to_bits(), Ordering::Release);
                let corner_id = cfg
                    .register_choice(
                        "corner",
                        "Corner",
                        "",
                        &["Top Left", "Top Right"],
                        0,
                        Some(on_corner),
                        user,
                    )
                    .ok_or("corner")?;
                self.corner.store(cfg.get_choice(corner_id), Ordering::Release);
                cfg.register_button("ping", "Ping", "", on_ping, user)
                    .ok_or("ping")?;
                host.actions()
                    .action("toggle_hud", "Toggle badge")
                    .default_key(KeyChord::new(VK_F7, MOD_CTRL))
                    .on_trigger(on_toggle, user)
                    .ok_or("toggle_hud")?;
                Ok(())
            }

            fn tick(&self, _frame: u32, _dt: f64, player_ready: bool) {
                let c = COUNTERS.get().unwrap();
                c.ticks.fetch_add(1, Ordering::Relaxed);
                if player_ready {
                    c.ready_ticks.fetch_add(1, Ordering::Relaxed);
                }
            }

            fn overlay(&self, surface: &Overlay) {
                if self.enabled.load(Ordering::Acquire) {
                    surface.rect(10.0, 10.0, 100.0, 30.0, [1.0, 1.0, 1.0, 1.0], 4.0);
                }
            }

            fn shutdown(&self) {
                COUNTERS.get().unwrap().shutdowns.fetch_add(1, Ordering::Relaxed);
                self.host.log(LogLevel::Info, "sdk-mod shutdown");
            }
        }

        unsafe extern "C" fn on_toggle(user: usize, _id: ActionId) {
            let m = unsafe { &*(user as *const SdkMod) };
            let next = !m.enabled.load(Ordering::Acquire);
            m.enabled.store(next, Ordering::Release);
            let _ = m
                .host
                .config()
                .set_bool(m.enabled_cfg.load(Ordering::Acquire), next);
            m.host.toast("toggled", 2_000);
        }
        unsafe extern "C" fn on_enabled(user: usize, _id: ConfigId, value: bool) {
            unsafe { &*(user as *const SdkMod) }
                .enabled
                .store(value, Ordering::Release);
        }
        unsafe extern "C" fn on_scale(user: usize, _id: ConfigId, value: f64) {
            unsafe { &*(user as *const SdkMod) }
                .scale_bits
                .store(value.to_bits(), Ordering::Release);
        }
        unsafe extern "C" fn on_corner(user: usize, _id: ConfigId, index: u32) {
            unsafe { &*(user as *const SdkMod) }
                .corner
                .store(index, Ordering::Release);
        }
        unsafe extern "C" fn on_ping(_user: usize, _id: ConfigId) {
            COUNTERS.get().unwrap().pings.fetch_add(1, Ordering::Relaxed);
        }

        unsafe extern "C" fn sdk_mod_entry(
            host: *const HostApi,
            callbacks: *mut ModCallbacks,
        ) -> bool {
            unsafe { pengvin_mod::run_entry::<SdkMod>(host, callbacks) }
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
            if ctx != 0 {
                unsafe { &*(ctx as *const AtomicU32) }.fetch_add(1, Ordering::Relaxed);
            }
        }
        unsafe extern "C" fn noop_outline(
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
        unsafe extern "C" fn noop_text(
            _: usize,
            _: f32,
            _: f32,
            _: Utf8,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
            _: i32,
        ) {
        }
        unsafe extern "C" fn noop_measure(
            _: usize,
            text: Utf8,
            scale: f32,
            out_w: *mut f32,
            out_h: *mut f32,
        ) {
            unsafe {
                *out_w = (text.len as f32) * 8.0 * scale;
                *out_h = 14.0 * scale;
            }
        }
        unsafe extern "C" fn noop_img(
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
        unsafe extern "C" fn noop_clip(_: usize, _: f32, _: f32, _: f32, _: f32) {}
        unsafe extern "C" fn noop_pop(_: usize) {}
        unsafe extern "C" fn noop_cc(_: usize, _: u32, _: u32) -> u32 {
            0
        }
        unsafe extern "C" fn noop_cu(_: usize, _: u32, _: *const u8, _: usize, _: u32) -> i32 {
            0
        }
        unsafe extern "C" fn noop_cd(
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
        unsafe extern "C" fn noop_cdestroy(_: usize, _: u32) {}
        unsafe extern "C" fn noop_irel(_: usize, _: Utf8) -> i32 {
            0
        }
        unsafe extern "C" fn noop_ilm(
            _: usize,
            _: u64,
            _: *const u8,
            _: usize,
            _: *mut u32,
            _: *mut u32,
        ) -> i32 {
            0
        }
        unsafe extern "C" fn noop_idm(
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
        unsafe extern "C" fn noop_irm(_: usize, _: u64) -> i32 {
            0
        }
        unsafe extern "C" fn noop_cur(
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
        unsafe extern "C" fn noop_tri(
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
        unsafe extern "C" fn noop_grad(_: usize, _: f32, _: f32, _: f32, _: f32, _: *const [f32; 4]) {
        }
        unsafe extern "C" fn noop_mesh(
            _: usize,
            _: u32,
            _: *const MeshVertex,
            _: usize,
            _: *const u32,
            _: usize,
        ) {
        }

        let dir = tempfile::tempdir().unwrap();
        let mut env = InitEnv::new(
            dir.path(),
            0x10000,
            0x1000,
            0,
            dummy_services(),
            input::InputState::new(),
        );
        let loaded = env
            .init_with_entry("sdk-mod", &dir.path().join("sdk-mod"), sdk_mod_entry, None)
            .unwrap();
        let runtime = env
            .finish(
                vec![discovered("sdk-mod", dir.path())],
                vec![loaded],
                Vec::new(),
                false,
                |_| Ok(()),
            )
            .unwrap();

        let rect_hits = AtomicU32::new(0);
        let surface = Overlay {
            size: size_of::<Overlay>() as u32,
            ctx: std::ptr::from_ref(&rect_hits) as usize,
            width: 1920.0,
            height: 1080.0,
            rect: rec_rect,
            outline: noop_outline,
            line: noop_shape,
            text: noop_text,
            measure: noop_measure,
            image: noop_img,
            push_clip: noop_clip,
            pop_clip: noop_pop,
            canvas_create: noop_cc,
            canvas_update: noop_cu,
            canvas_draw: noop_cd,
            canvas_destroy: noop_cdestroy,
            image_add: noop_img,
            image_release: noop_irel,
            image_load_memory: noop_ilm,
            image_draw_memory: noop_idm,
            image_release_memory: noop_irm,
            canvas_update_rect: noop_cur,
            canvas_draw_add: noop_cd,
            circle: noop_circle,
            triangle: noop_tri,
            rect_gradient: noop_grad,
            draw_mesh: noop_mesh,
        };

        assert!(runtime.has_overlay());
        runtime.run_tick(1, false);
        runtime.run_tick(2, true);
        assert_eq!(counters.ticks.load(Ordering::Relaxed), 2);
        assert_eq!(counters.ready_ticks.load(Ordering::Relaxed), 1);

        runtime.render_overlay(&surface);
        assert_eq!(rect_hits.load(Ordering::Relaxed), 1);

        // Fire Ctrl+F7 hotkey -> hides overlay, pushes toast, persists config.
        let t0 = Instant::now();
        runtime.process_keys(&[VK_CONTROL, VK_F7], t0, false);
        runtime.process_keys(&[], t0, false);
        runtime.run_tick(3, true);
        assert!(runtime.toasts.has_active());
        let saved = std::fs::read_to_string(dir.path().join(".pengvin/config/sdk-mod.toml")).unwrap();
        assert!(saved.contains("enabled = false"), "got:\n{saved}");

        // Exercise the native Settings bridge: read sections, mutate configs, trigger Ping, reset.
        let sections = runtime.settings_sections();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].mod_id, "sdk-mod");
        assert_eq!(sections[0].configs.len(), 4);
        assert_eq!(sections[0].hotkeys.len(), 1);
        let enabled_id = sections[0].configs[0].id;
        let scale_id = sections[0].configs[1].id;
        let corner_id = sections[0].configs[2].id;
        let ping_id = sections[0].configs[3].id;

        assert!(runtime.config.set_bool(enabled_id, true));
        assert!(runtime.config.set_float(scale_id, 1.5));
        assert!(runtime.config.set_choice(corner_id, 1));
        assert!(runtime.config.trigger_button(ping_id));
        runtime.run_tick(4, true);
        assert_eq!(counters.pings.load(Ordering::Relaxed), 1);

        // Reset scale item and verify only scale returned to default.
        assert!(runtime.config.reset_item(scale_id));
        assert_eq!(runtime.config.get_float(scale_id), 1.0);
        assert_eq!(runtime.config.get_choice(corner_id), 1);

        // Reset all settings restores corner as well.
        runtime.config.reset_all();
        assert_eq!(runtime.config.get_choice(corner_id), 0);

        runtime.shutdown(false);
        assert_eq!(counters.shutdowns.load(Ordering::Relaxed), 1);
        let log_text = std::fs::read_to_string(dir.path().join(".pengvin/logs/sdk-mod.log")).unwrap();
        assert!(log_text.contains("sdk-mod init"));
        assert!(log_text.contains("sdk-mod shutdown"));
    }

    #[test]
    fn abi_v1_1_extensions_mod_dir_memory_ext_gpu_ext_and_host_events() {
        use pengvin_mod::{Host, NativeMod};

        static EXT_OVERLAY_CLEARS: AtomicU32 = AtomicU32::new(0);
        static CG_NOTIFY_CLEARS: AtomicU32 = AtomicU32::new(0);
        static OBSERVED_FRAMES: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
        static HUD_EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static MOD_DIR_SEEN: Mutex<String> = Mutex::new(String::new());

        fn mock_set_ext(cb: Option<ExternalOverlayProviderFn>, _user: usize) {
            if cb.is_none() {
                EXT_OVERLAY_CLEARS.fetch_add(1, Ordering::Relaxed);
            }
        }
        fn mock_set_cg(cb: Option<CardGrabNotifyFn>, _user: usize) {
            if cb.is_none() {
                CG_NOTIFY_CLEARS.fetch_add(1, Ordering::Relaxed);
            }
        }
        fn mock_cg_extent() -> Option<(u32, u32)> {
            Some((1920, 1080))
        }
        fn mock_cg_take() -> Option<(u32, u32, u32, Option<[u32; 4]>, Vec<u8>)> {
            Some((7, 2, 1, Some([10, 20, 2, 1]), vec![1, 2, 3, 4, 5, 6, 7, 8]))
        }
        unsafe extern "C" fn dummy_provider(
            _: usize,
            _: u32,
            _: u32,
            _: *mut api::gpu::ExternalOverlayFrame,
        ) -> bool {
            false
        }
        unsafe extern "C" fn dummy_notify(_: usize) {}
        unsafe extern "C" fn on_observer(_user: usize, thread: usize, frame: u32) -> bool {
            OBSERVED_FRAMES.lock().unwrap().push((thread, frame));
            frame == 1
        }
        unsafe extern "C" fn on_hud_event(_user: usize, _topic: Utf8, payload: Utf8) {
            if let Some(s) = unsafe { payload.text(256) } {
                HUD_EVENTS.lock().unwrap().push(s.to_owned());
            }
        }

        EXT_OVERLAY_CLEARS.store(0, Ordering::Relaxed);
        CG_NOTIFY_CLEARS.store(0, Ordering::Relaxed);
        OBSERVED_FRAMES.lock().unwrap().clear();
        HUD_EVENTS.lock().unwrap().clear();
        MOD_DIR_SEEN.lock().unwrap().clear();

        struct V11Mod {
            host: Host,
        }
        impl NativeMod for V11Mod {
            fn init(host: Host) -> Result<Self, String> {
                *MOD_DIR_SEEN.lock().unwrap() = host.mod_dir().to_owned();
                Ok(Self { host })
            }
            fn register(&self, host: Host) -> Result<(), String> {
                let mem = host.memory_ext();
                let res = mem.run_guarded(|| 42u32);
                assert_eq!(res, Ok(42));
                let fault = mem.run_guarded(|| unsafe {
                    std::ptr::read_volatile(std::ptr::null::<u8>())
                });
                assert!(matches!(fault, Err((sig, rip)) if sig == libc::SIGSEGV as u32 && rip != 0));
                let (w, h) = mem.output_size();
                assert!(w > 0 && h > 0);
                assert!(unsafe { mem.register_script_observer(on_observer, 0) }.is_some());

                let gpu = host.gpu_ext();
                unsafe {
                    gpu.set_external_overlay(Some(dummy_provider), 0);
                    gpu.card_grab_set_notify(Some(dummy_notify), 0);
                }
                assert_eq!(gpu.card_grab_last_extent(), Some((1920, 1080)));
                let grabbed = gpu.card_grab_take_cropped().unwrap();
                assert_eq!(grabbed.0, 7);
                assert_eq!(grabbed.3, Some([10, 20, 2, 1]));
                assert_eq!(grabbed.4, vec![1, 2, 3, 4, 5, 6, 7, 8]);

                let ev = host.events();
                assert!(ev.subscribe("pengvin:hud.level", on_hud_event, 0).is_some());
                assert!(ev.emit("pengvin:hud.query", "", 0));
                assert!(ev.emit("pengvin:hud.step", "+1", 0));
                assert!(ev.emit("pengvin:hud.step", "-1", 0));
                assert!(!ev.emit("pengvin:hud.step", "not-an-int", 0));
                Ok(())
            }
            fn tick(&self, _frame: u32, _dt: f64, _player_ready: bool) {
                let _ = self.host.memory_ext().current_script_thread();
            }
        }
        unsafe extern "C" fn v11_entry(
            host: *const HostApi,
            callbacks: *mut ModCallbacks,
        ) -> bool {
            unsafe { pengvin_mod::run_entry::<V11Mod>(host, callbacks) }
        }

        // Verify `patch_live` on an RX mapping.
        let page = pengvin_linux::mem::page_size();
        let mut mapping = pengvin_linux::mem::Mapping::anonymous(page, pengvin_linux::mem::Access::ReadWrite).unwrap();
        let rx_addr = mapping.addr();
        unsafe { std::slice::from_raw_parts_mut(rx_addr as *mut u8, 4) }.copy_from_slice(&[0x90, 0x90, 0x90, 0xC3]);
        mapping.protect(0..page, pengvin_linux::mem::Access::ReadExecute).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let pkg_dir = dir.path().join("v11-mod");
        let mut services = HostServices::noop();
        services.gpu.set_external_overlay = mock_set_ext;
        services.gpu.card_grab_set_notify = mock_set_cg;
        services.gpu.card_grab_last_extent = mock_cg_extent;
        services.gpu.card_grab_take_cropped = mock_cg_take;

        let mut env = InitEnv::new(
            dir.path(),
            0x10000,
            0x1000,
            0,
            services,
            input::InputState::new(),
        );
        let loaded = env
            .init_with_entry("v11-mod", &pkg_dir, v11_entry, None)
            .unwrap();
        let mem_ext = loaded._host_api.0.memory_ext;
        let mem = pengvin_mod::hooks::MemoryExt::new(mem_ext);
        assert!(!unsafe { mem.patch_live(rx_addr, Some(&[0xCC, 0x90, 0x90, 0xC3]), &[0xC3; 4]) });
        assert!(unsafe { mem.patch_live(rx_addr, Some(&[0x90, 0x90, 0x90, 0xC3]), &[0xCC, 0x90, 0x90, 0xC3]) });
        let mut after = [0u8; 4];
        assert!(crate::title_read::read(rx_addr as u64, &mut after));
        assert_eq!(after, [0xCC, 0x90, 0x90, 0xC3]);

        let runtime = env
            .finish(
                vec![discovered("v11-mod", dir.path())],
                vec![loaded],
                Vec::new(),
                false,
                |_| Ok(()),
            )
            .unwrap();

        assert_eq!(*MOD_DIR_SEEN.lock().unwrap(), pkg_dir.to_string_lossy());
        assert!(runtime.notify_script_observers(0xDEAD_BEEF, 1));
        assert!(!runtime.notify_script_observers(0xDEAD_BEEF, 2));
        assert_eq!(
            *OBSERVED_FRAMES.lock().unwrap(),
            vec![(0xDEAD_BEEF, 1), (0xDEAD_BEEF, 2)]
        );

        runtime.run_tick(1, true);
        let hud = HUD_EVENTS.lock().unwrap().clone();
        assert_eq!(hud.len(), 3, "expected query + step(+1) + step(-1): {hud:?}");
        assert_eq!(hud[0], hud[2]);

        // Shutdown automatically clears observers, external overlay, and card-grab notify.
        runtime.shutdown(false);
        assert!(!runtime.script_observers.has_any());
        assert_eq!(EXT_OVERLAY_CLEARS.load(Ordering::Relaxed), 1);
        assert_eq!(CG_NOTIFY_CLEARS.load(Ordering::Relaxed), 1);

        // `parse_spawn_vehicle` accepts decimal u32, hex u64, and rejects malformed inputs.
        assert_eq!(
            parse_spawn_vehicle("12345 1.5 -2.5 3.0 90.0"),
            Some((12345, [1.5, -2.5, 3.0], 90.0))
        );
        assert_eq!(
            parse_spawn_vehicle("0xE2DB600C92AC9F01 0 0 10 180"),
            Some((0xE2DB_600C_92AC_9F01, [0.0, 0.0, 10.0], 180.0))
        );
        assert_eq!(parse_spawn_vehicle("12345 1 2 3"), None);
        assert_eq!(parse_spawn_vehicle("12345 nan 0 0 0"), None);
    }
}
