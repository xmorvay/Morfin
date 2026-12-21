//! Backwards-compatibility shims for published legacy PengVIn native Linux mods:
//!
//! 1. `villain_wear_addon_v1` add-ons (e.g. `Villain-GH/NSFWear`): bridged automatically onto
//!    the ABI v1 cross-mod event bus (`"villain_wear:register_addon"` + `"villain_wear:ready"`).
//! 2. `pengvin_mod_v2` native mods (ABI 2.1–2.6, e.g. `mods/sdk` examples `hola`/`pulse`,
//!    `Kerosene`, `Villain-FPS`): shims the full 848-byte ABI 2.6 `Session`, `Install`, and
//!    `Listeners` tables onto the native ABI v1.2 `HostApi` and `ModCallbacks`.
//! 3. `pengvin_mod_v1` native mods: the same `Host`, `Install` and input `Callbacks`, with the
//!    host passed by value. Both legacy hosts draw the panel given to `Host::show`.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{CStr, CString, c_char, c_void};
use std::mem::offset_of;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use pengvin_mod::audio::PcmTapFn;
use pengvin_mod::events::{FileWatcher, PreUpscaleFrame, PreUpscaleHookFn, ReadInfo};
use pengvin_mod::hooks::Regs;
use pengvin_mod::input::{MOD_ALT, MOD_CTRL, MOD_SHIFT, Pad};
use pengvin_mod::overlay::{MeshVertex, Overlay, Utf8};
use pengvin_mod::{HostApi, LogLevel, ModCallbacks};

pub(super) const V2_SYMBOL: &[u8] = b"pengvin_mod_v2\0";
pub(super) const V1_SYMBOL: &[u8] = b"pengvin_mod_v1\0";
pub(super) const WEAR_ADDON_SYMBOL: &[u8] = b"villain_wear_addon_v1\0";

/// Legacy Villain Wear add-on initializer signature (`villain_wear_addon_v1`).
pub(super) type WearAddonInitFn =
    unsafe extern "C" fn(host: *const c_void, addon_dir: *const c_char) -> bool;

/// Legacy ABI 2.x entry point (`pengvin_mod_v2`).
pub(super) type V2Init =
    unsafe extern "C" fn(&V2Session, *const c_char, &mut V2Install, &mut V2Listeners) -> bool;

/// Legacy ABI 1.x entry point (`pengvin_mod_v1`). Its `Host` comes by value.
pub(super) type V1Init =
    unsafe extern "C" fn(V2Host, *const c_char, &mut V2Install, &mut V2Callbacks) -> bool;

#[derive(Clone, Copy)]
pub(super) enum LegacyInit {
    V2(V2Init),
    V1(V1Init),
}

impl LegacyInit {
    /// `pengvin_mod_v2` wins over `pengvin_mod_v1`, as on the ABI 2.x host.
    pub(super) fn find(library: &libloading::os::unix::Library) -> Option<Self> {
        // SAFETY: each versioned export fixes its signature.
        unsafe {
            library
                .get::<V2Init>(V2_SYMBOL)
                .map(|f| Self::V2(*f))
                .or_else(|_| library.get::<V1Init>(V1_SYMBOL).map(|f| Self::V1(*f)))
                .ok()
        }
    }

    pub(super) fn symbol(self) -> &'static str {
        match self {
            Self::V2(_) => "pengvin_mod_v2",
            Self::V1(_) => "pengvin_mod_v1",
        }
    }
}

/// Legacy ABI v1 Win64 register tail (`r11..ret`, starting at `Regs + 0x148`).
#[repr(C)]
struct V1Regs {
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rdx: u64,
    rcx: u64,
    rax: u64,
    flags: u64,
    ret: u64,
}

type V1Before = unsafe extern "win64" fn(*mut V1Regs);
type V2CallbackEx = unsafe extern "win64" fn(*mut Regs);

#[repr(C)]
#[derive(Clone, Copy)]
struct V1Hook {
    before: V1Before,
    gate: *const u64,
    call_target: usize,
    skippable: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V2HookEx {
    size: u32,
    before: Option<V2CallbackEx>,
    after: Option<V2CallbackEx>,
    gate: *const u64,
    call_target: usize,
    skippable: bool,
}

type V2Stage =
    unsafe extern "C" fn(*mut c_void, usize, *const u8, usize, *const u8, *const V1Hook) -> bool;
type V2StageEx =
    unsafe extern "C" fn(*mut c_void, usize, *const u8, usize, *const V2HookEx) -> bool;

#[repr(C)]
pub(super) struct V2Install {
    context: *mut c_void,
    stage: V2Stage,
    stage_ex: Option<V2StageEx>,
}

/// ABI 1.x `Host`, also the ABI 2.x `Session::host`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct V2Host {
    base: usize,
    image_size: u32,
    timestamp: u32,
    context: usize,
    read: unsafe extern "C" fn(usize, *mut u8, usize) -> bool,
    log: unsafe extern "C" fn(usize, *const u8, usize),
    show: unsafe extern "C" fn(usize, *const V1Panel),
}

/// ABI 2.2 single-slot audio table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2Audio {
    ctx: usize,
    play_file: unsafe extern "C" fn(usize, *const c_char, f32) -> bool,
    play_pcm: unsafe extern "C" fn(usize, u32, u16, *const f32, usize, f32) -> bool,
    volume: unsafe extern "C" fn(usize, f32),
    stop: unsafe extern "C" fn(usize),
}

type V2EventFn = unsafe extern "C" fn(usize, *const u8, usize, *const u8, usize);

/// ABI 2.3 event bus table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2Events {
    ctx: usize,
    subscribe: unsafe extern "C" fn(usize, *const u8, usize, V2EventFn, usize) -> u64,
    unsubscribe: unsafe extern "C" fn(usize, u64) -> bool,
    emit: unsafe extern "C" fn(usize, *const u8, usize, *const u8, usize, u32) -> bool,
}

/// ABI 2.3 multi-voice streaming PCM table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2Streams {
    ctx: usize,
    open: unsafe extern "C" fn(usize, u32, u16, f32) -> u32,
    write: unsafe extern "C" fn(usize, u32, *const f32, usize) -> usize,
    queued: unsafe extern "C" fn(usize, u32) -> usize,
    volume: unsafe extern "C" fn(usize, u32, f32),
    close: unsafe extern "C" fn(usize, u32),
}

/// ABI 2.3 APU PCM tap table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2ApuTap {
    ctx: usize,
    register: unsafe extern "C" fn(usize, PcmTapFn, usize) -> u64,
    unregister: unsafe extern "C" fn(usize, u64) -> bool,
}

/// ABI 2.4 extended natives table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2NativesExt {
    exists: unsafe extern "C" fn(u64) -> bool,
    invoke16: unsafe extern "C" fn(u64, *const u64, usize, *mut u64) -> bool,
    script_thread: extern "C" fn() -> usize,
}

type V2FiberFn = extern "C" fn(usize);

/// ABI 2.4 cooperative fibers table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2Fibers {
    ctx: usize,
    spawn: unsafe extern "C" fn(usize, V2FiberFn, usize) -> u64,
    cancel: unsafe extern "C" fn(usize, u64) -> bool,
    wait: extern "C" fn(f64) -> bool,
}

type V2KeyEdgeFn = extern "C" fn(usize, u32, bool, u32);

/// ABI 2.4 input extension table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2InputExt {
    ctx: usize,
    block_input: extern "C" fn(u32),
    pad_state: unsafe extern "C" fn(*mut Pad) -> bool,
    in_view: extern "C" fn() -> bool,
    subscribe_key_edges: unsafe extern "C" fn(usize, V2KeyEdgeFn, usize) -> u64,
    unsubscribe_key_edges: unsafe extern "C" fn(usize, u64) -> bool,
}

/// ABI 2.4 immediate-mode 2D drawing and toast notifications table (normalized `0..1` view coords).
#[repr(C)]
#[derive(Clone, Copy)]
struct V2Draw2d {
    ctx: usize,
    rect: unsafe extern "C" fn(usize, f32, f32, f32, f32, u32),
    text: unsafe extern "C" fn(usize, *const u8, usize, f32, f32, f32, u32, i32),
    create_texture: unsafe extern "C" fn(usize, *const u8, usize) -> i32,
    draw_image: unsafe extern "C" fn(usize, i32, f32, f32, f32, f32, f32),
    notify: unsafe extern "C" fn(usize, *const u8, usize),
}

/// ABI 2.5 host memory & Win64 helper table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2HostExt {
    write: unsafe extern "C" fn(usize, *const u8, usize) -> bool,
    is_readable: extern "C" fn(usize, usize) -> bool,
    call_win64: unsafe extern "C" fn(usize, *const u64, usize, *mut u64, *mut u32) -> bool,
    find_pattern: unsafe extern "C" fn(usize, usize, *const u8, usize) -> usize,
    title_tls_block: extern "C" fn() -> usize,
    win32_tid: extern "C" fn() -> u32,
}

/// ABI 2.5 hook trampolines, near stubs, and runtime detours table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2HooksExt {
    trampoline_for: extern "C" fn(usize) -> usize,
    alloc_near_stub: unsafe extern "C" fn(*const u8, usize) -> usize,
    runtime_hook: unsafe extern "C" fn(usize, usize, *const u8, usize) -> usize,
    runtime_unhook: extern "C" fn(usize) -> bool,
}

type V2KeyEdgeExFn = extern "C" fn(usize, u32, bool, bool, u32, u32);

/// ABI 2.5 input table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2InputV25 {
    ctx: usize,
    block_key: extern "C" fn(usize, u8),
    subscribe_key_edges_ex: unsafe extern "C" fn(usize, V2KeyEdgeExFn, usize) -> u64,
    set_want_text: extern "C" fn(usize, bool),
    drain_typed: unsafe extern "C" fn(*mut u32, usize) -> usize,
    pointer_abs: unsafe extern "C" fn(*mut f32, *mut f32, *mut f32, *mut f32),
    set_cursor_visible: extern "C" fn(usize, bool),
    inject_key: extern "C" fn(usize, u8, bool) -> bool,
    pad_vendor: extern "C" fn(u32) -> u8,
}

/// ABI 2.5 extended audio (stream pause/flush, 8-slot clips, 3D spatial audio) table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2AudioV25 {
    ctx: usize,
    stream_pause: unsafe extern "C" fn(usize, u32, bool) -> bool,
    stream_flush: unsafe extern "C" fn(usize, u32) -> bool,
    clip_play_file_slot: unsafe extern "C" fn(usize, u32, *const c_char, f32) -> bool,
    clip_play_pcm_slot:
        unsafe extern "C" fn(usize, u32, u32, u16, *const f32, usize, f32) -> bool,
    clip_volume_slot: unsafe extern "C" fn(usize, u32, f32),
    clip_stop_slot: unsafe extern "C" fn(usize, u32),
    clip_is_playing_slot: unsafe extern "C" fn(usize, u32) -> bool,
    spatial_set_listener: unsafe extern "C" fn(usize, f32, f32, f32, f32),
    spatial_play_at: unsafe extern "C" fn(
        usize,
        *const f32,
        usize,
        u32,
        u16,
        f32,
        f32,
        f32,
        f32,
        f32,
        f32,
    ) -> u32,
    spatial_move_voice: unsafe extern "C" fn(usize, u32, f32, f32, f32) -> bool,
    spatial_set_volume: unsafe extern "C" fn(usize, u32, f32) -> bool,
    spatial_set_filter: unsafe extern "C" fn(usize, u32, f32) -> bool,
    spatial_stop_voice: unsafe extern "C" fn(usize, u32) -> bool,
    spatial_is_playing: unsafe extern "C" fn(usize, u32) -> bool,
}

/// ABI 2.5 extended 2D drawing table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2Draw2dV25 {
    ctx: usize,
    notify_for: unsafe extern "C" fn(usize, *const u8, usize, u32),
    create_texture_memory: unsafe extern "C" fn(usize, *const u8, usize) -> i32,
    release_texture: unsafe extern "C" fn(usize, i32) -> bool,
    draw_image_add: unsafe extern "C" fn(usize, i32, f32, f32, f32, f32, u32),
    line: unsafe extern "C" fn(usize, f32, f32, f32, f32, f32, u32),
    circle: unsafe extern "C" fn(usize, f32, f32, f32, u32),
}

type V2ScriptStartFilterFn = extern "C" fn(usize, u32) -> bool;
type V2ReplyFn = unsafe extern "C" fn(usize, *const u8, usize);
type V2CommandFn = unsafe extern "C" fn(usize, *const u8, usize, V2ReplyFn, usize);
type V2FarewellFn = extern "C" fn(usize, u32);

/// ABI 2.5 world lifecycle, farewell, VFS override, and pre-upscaler hook table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2WorldExt {
    ctx: usize,
    register_script_start_filter: extern "C" fn(V2ScriptStartFilterFn, usize) -> u64,
    unregister_script_start_filter: extern "C" fn(u64) -> bool,
    set_bare_content: extern "C" fn(usize, bool),
    register_command: unsafe extern "C" fn(*const u8, usize, V2CommandFn, usize) -> u64,
    unregister_command: extern "C" fn(u64) -> bool,
    register_farewell: extern "C" fn(V2FarewellFn, usize) -> u64,
    unregister_farewell: extern "C" fn(u64) -> bool,
    world_get_all: unsafe extern "C" fn(u32, *mut [u64; 2], usize) -> usize,
    entity_ptr: extern "C" fn(u64, u64) -> usize,
    vfs_register_override: unsafe extern "C" fn(*const u8, usize, u64, *const u8, usize) -> u64,
    vfs_unregister_override: extern "C" fn(u64) -> bool,
    register_pre_upscale: extern "C" fn(PreUpscaleHookFn, usize) -> u64,
    unregister_pre_upscale: extern "C" fn(u64) -> bool,
}

/// ABI 2.6 file open/read hook table.
#[repr(C)]
#[derive(Clone, Copy)]
struct V2FileHooks {
    ctx: usize,
    watch: unsafe extern "C" fn(usize, *const FileWatcher, usize) -> u64,
    unwatch: extern "C" fn(usize, u64) -> bool,
}

/// Full ABI 2.6 `Session` (848 bytes), bridged onto the native ABI v1.2 host.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct V2Session {
    size: u32,
    major: u16,
    minor: u16,
    host: V2Host,
    resolve: unsafe extern "C" fn(*const u8, usize) -> u64,
    invoke: unsafe extern "C" fn(u64, *const u64, usize, *mut u64) -> bool,
    focus: extern "C" fn(usize, bool) -> bool,
    audio: V2Audio,
    data_dir: *const c_char,
    events: V2Events,
    streams: V2Streams,
    apu: V2ApuTap,
    natives_ext: V2NativesExt,
    fibers: V2Fibers,
    input_ext: V2InputExt,
    draw2d: V2Draw2d,
    host_ext: V2HostExt,
    hooks_ext: V2HooksExt,
    input_v25: V2InputV25,
    audio_v25: V2AudioV25,
    draw2d_v25: V2Draw2dV25,
    world_ext: V2WorldExt,
    file_hooks: V2FileHooks,
}

/// ABI 1.x `Callbacks`, also the ABI 2.x `Listeners::input`.
#[repr(C)]
#[derive(Default)]
pub(super) struct V2Callbacks {
    reload: Option<extern "C" fn()>,
    keys: Option<unsafe extern "C" fn(*const u8, usize)>,
    captures: Option<extern "C" fn(u8) -> bool>,
    pad: Option<extern "C" fn(u32, f32, f32) -> u32>,
    wheel: Option<extern "C" fn(i32) -> bool>,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct V2Listeners {
    size: u32,
    input: V2Callbacks,
    tick: Option<extern "C" fn(u32, f64, bool)>,
    shutdown: Option<extern "C" fn()>,
    gamepad: Option<extern "C" fn(u32, bool, Pad) -> u32>,
    mouse: Option<extern "C" fn(u8, i32, i32, i32) -> bool>,
    overlay: Option<extern "C" fn(&Overlay)>,
    gamepad_mut: Option<extern "C" fn(u32, bool, &mut Pad) -> u32>,
}

/// Legacy `hud::Colour`.
#[repr(C)]
#[derive(Clone, Copy)]
struct V1Colour(u8, u8, u8, u8);

/// Legacy `hud::Panel`: placed in 1080p pixels, opaque `ground`, painted by `draw`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct V1Panel {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    ground: V1Colour,
    draw: extern "C" fn(&mut V1Canvas),
}

/// Legacy `hud::Text`. `font` (Label, Value, Heading) and `align` (Left, Center, Right) are read
/// as bytes.
#[repr(C)]
struct V1Text {
    x: i32,
    baseline: i32,
    font: u8,
    align: u8,
    colour: V1Colour,
    /// Zero measures only; positive fits the line to this many pixels.
    width: i32,
}

/// Legacy `hud::Canvas`, in panel pixels.
#[repr(C)]
struct V1Canvas {
    scale: f32,
    caps: [i32; 3],
    context: *mut c_void,
    rect: unsafe extern "C" fn(*mut c_void, i32, i32, i32, i32, V1Colour),
    line: unsafe extern "C" fn(*mut c_void, i32, i32, i32, i32, i32, V1Colour),
    text: unsafe extern "C" fn(*mut c_void, *const u8, usize, V1Text) -> i32,
}

// Pinned against the published ABI 2.6 crate (`pengvin-mod` 0.2.3) that legacy mods were built with.
const _: () = {
    assert!(offset_of!(V2Session, size) == 0);
    assert!(offset_of!(V2Session, major) == 4);
    assert!(offset_of!(V2Session, minor) == 6);
    assert!(offset_of!(V2Session, host) == 8);
    assert!(offset_of!(V2Host, base) == 0);
    assert!(offset_of!(V2Host, image_size) == 8);
    assert!(offset_of!(V2Host, timestamp) == 12);
    assert!(offset_of!(V2Host, context) == 16);
    assert!(offset_of!(V2Host, read) == 24);
    assert!(offset_of!(V2Host, log) == 32);
    assert!(offset_of!(V2Host, show) == 40);
    assert!(size_of::<V2Host>() == 48);
    assert!(offset_of!(V2Session, resolve) == 56);
    assert!(offset_of!(V2Session, invoke) == 64);
    assert!(offset_of!(V2Session, focus) == 72);
    assert!(offset_of!(V2Session, audio) == 80);
    assert!(size_of::<V2Audio>() == 40);
    assert!(offset_of!(V2Session, data_dir) == 120);
    assert!(offset_of!(V2Session, events) == 128);
    assert!(size_of::<V2Events>() == 32);
    assert!(offset_of!(V2Session, streams) == 160);
    assert!(size_of::<V2Streams>() == 48);
    assert!(offset_of!(V2Session, apu) == 208);
    assert!(size_of::<V2ApuTap>() == 24);
    assert!(offset_of!(V2Session, natives_ext) == 232);
    assert!(size_of::<V2NativesExt>() == 24);
    assert!(offset_of!(V2Session, fibers) == 256);
    assert!(size_of::<V2Fibers>() == 32);
    assert!(offset_of!(V2Session, input_ext) == 288);
    assert!(size_of::<V2InputExt>() == 48);
    assert!(offset_of!(V2Session, draw2d) == 336);
    assert!(size_of::<V2Draw2d>() == 48);
    assert!(offset_of!(V2Session, host_ext) == 384);
    assert!(size_of::<V2HostExt>() == 48);
    assert!(offset_of!(V2Session, hooks_ext) == 432);
    assert!(size_of::<V2HooksExt>() == 32);
    assert!(offset_of!(V2Session, input_v25) == 464);
    assert!(size_of::<V2InputV25>() == 72);
    assert!(offset_of!(V2Session, audio_v25) == 536);
    assert!(size_of::<V2AudioV25>() == 120);
    assert!(offset_of!(V2Session, draw2d_v25) == 656);
    assert!(size_of::<V2Draw2dV25>() == 56);
    assert!(offset_of!(V2Session, world_ext) == 712);
    assert!(size_of::<V2WorldExt>() == 112);
    assert!(offset_of!(V2Session, file_hooks) == 824);
    assert!(size_of::<V2FileHooks>() == 24);
    assert!(size_of::<V2Session>() == 848);
    assert!(size_of::<PreUpscaleFrame>() == 80);
    assert!(size_of::<FileWatcher>() == 40);
    assert!(size_of::<ReadInfo>() == 64);
    assert!(offset_of!(V2Install, context) == 0);
    assert!(offset_of!(V2Install, stage) == 8);
    assert!(offset_of!(V2Install, stage_ex) == 16);
    assert!(size_of::<V2Install>() == 24);
    assert!(offset_of!(V1Hook, before) == 0);
    assert!(offset_of!(V1Hook, gate) == 8);
    assert!(offset_of!(V1Hook, call_target) == 16);
    assert!(offset_of!(V1Hook, skippable) == 24);
    assert!(size_of::<V1Hook>() == 32);
    assert!(offset_of!(V2HookEx, size) == 0);
    assert!(offset_of!(V2HookEx, before) == 0x08);
    assert!(offset_of!(V2HookEx, after) == 0x10);
    assert!(offset_of!(V2HookEx, gate) == 0x18);
    assert!(offset_of!(V2HookEx, call_target) == 0x20);
    assert!(offset_of!(V2HookEx, skippable) == 0x28);
    assert!(size_of::<V2HookEx>() == 0x30);
    assert!(offset_of!(V2Callbacks, reload) == 0);
    assert!(offset_of!(V2Callbacks, keys) == 8);
    assert!(offset_of!(V2Callbacks, captures) == 16);
    assert!(offset_of!(V2Callbacks, pad) == 24);
    assert!(offset_of!(V2Callbacks, wheel) == 32);
    assert!(size_of::<V2Callbacks>() == 40);
    assert!(offset_of!(V2Listeners, size) == 0);
    assert!(offset_of!(V2Listeners, input) == 8);
    assert!(offset_of!(V2Listeners, tick) == 48);
    assert!(offset_of!(V2Listeners, shutdown) == 56);
    assert!(offset_of!(V2Listeners, gamepad) == 64);
    assert!(offset_of!(V2Listeners, mouse) == 72);
    assert!(offset_of!(V2Listeners, overlay) == 80);
    assert!(offset_of!(V2Listeners, gamepad_mut) == 88);
    assert!(size_of::<V2Listeners>() == 96);
    // Pinned against the ABI 1.x `pengvin-mod` crate (`hud.rs`) that `pengvin_mod_v1` mods were built with.
    assert!(size_of::<V1Colour>() == 4 && align_of::<V1Colour>() == 1);
    assert!(offset_of!(V1Panel, x) == 0);
    assert!(offset_of!(V1Panel, y) == 4);
    assert!(offset_of!(V1Panel, width) == 8);
    assert!(offset_of!(V1Panel, height) == 12);
    assert!(offset_of!(V1Panel, ground) == 16);
    assert!(offset_of!(V1Panel, draw) == 24);
    assert!(size_of::<V1Panel>() == 32);
    assert!(offset_of!(V1Text, x) == 0);
    assert!(offset_of!(V1Text, baseline) == 4);
    assert!(offset_of!(V1Text, font) == 8);
    assert!(offset_of!(V1Text, align) == 9);
    assert!(offset_of!(V1Text, colour) == 10);
    assert!(offset_of!(V1Text, width) == 16);
    assert!(size_of::<V1Text>() == 20);
    assert!(offset_of!(V1Canvas, scale) == 0);
    assert!(offset_of!(V1Canvas, caps) == 4);
    assert!(offset_of!(V1Canvas, context) == 16);
    assert!(offset_of!(V1Canvas, rect) == 24);
    assert!(offset_of!(V1Canvas, line) == 32);
    assert!(offset_of!(V1Canvas, text) == 40);
    assert!(size_of::<V1Canvas>() == 48);
    assert!(size_of::<V1Regs>() == 0x48);
    assert!(offset_of!(Regs, xmm) == 0x000);
    assert!(offset_of!(Regs, rsp) == 0x100);
    assert!(offset_of!(Regs, r15) == 0x108);
    assert!(offset_of!(Regs, rbp) == 0x128);
    assert!(offset_of!(Regs, rdi) == 0x130);
    assert!(offset_of!(Regs, rsi) == 0x138);
    assert!(offset_of!(Regs, rbx) == 0x140);
    assert!(offset_of!(Regs, r11) == 0x148);
    assert!(offset_of!(Regs, rcx) == 0x148 + offset_of!(V1Regs, rcx));
    assert!(offset_of!(Regs, rax) == 0x148 + offset_of!(V1Regs, rax));
    assert!(offset_of!(Regs, ret) == 0x148 + offset_of!(V1Regs, ret));
    assert!(size_of::<Regs>() == 0x148 + size_of::<V1Regs>());
    assert!(offset_of!(Pad, buttons) == 0);
    assert!(offset_of!(Pad, left_trigger) == 4);
    assert!(offset_of!(Pad, right_trigger) == 8);
    assert!(offset_of!(Pad, left_x) == 12);
    assert!(offset_of!(Pad, right_y) == 24);
    assert!(size_of::<Pad>() == 28);
    // The legacy `hud::Overlay` is passed through unchanged, so the current one must keep its layout.
    assert!(offset_of!(Overlay, size) == 0);
    assert!(offset_of!(Overlay, ctx) == 8);
    assert!(offset_of!(Overlay, width) == 16);
    assert!(offset_of!(Overlay, height) == 20);
    assert!(offset_of!(Overlay, rect) == 24);
    assert!(offset_of!(Overlay, outline) == 32);
    assert!(offset_of!(Overlay, line) == 40);
    assert!(offset_of!(Overlay, text) == 48);
    assert!(offset_of!(Overlay, measure) == 56);
    assert!(offset_of!(Overlay, image) == 64);
    assert!(offset_of!(Overlay, push_clip) == 72);
    assert!(offset_of!(Overlay, pop_clip) == 80);
    assert!(offset_of!(Overlay, canvas_create) == 88);
    assert!(offset_of!(Overlay, canvas_update) == 96);
    assert!(offset_of!(Overlay, canvas_draw) == 104);
    assert!(offset_of!(Overlay, canvas_destroy) == 112);
    assert!(offset_of!(Overlay, image_add) == 120);
    assert!(offset_of!(Overlay, image_release) == 128);
    assert!(offset_of!(Overlay, image_load_memory) == 136);
    assert!(offset_of!(Overlay, image_draw_memory) == 144);
    assert!(offset_of!(Overlay, image_release_memory) == 152);
    assert!(offset_of!(Overlay, canvas_update_rect) == 160);
    assert!(offset_of!(Overlay, canvas_draw_add) == 168);
    assert!(offset_of!(Overlay, circle) == 176);
    assert!(offset_of!(Overlay, triangle) == 184);
    assert!(offset_of!(Overlay, rect_gradient) == 192);
    assert!(offset_of!(Overlay, draw_mesh) == 200);
    assert!(size_of::<Overlay>() == 208);
    assert!(size_of::<MeshVertex>() == 32);
    assert!(offset_of!(Utf8, data) == 0);
    assert!(offset_of!(Utf8, len) == 8);
    assert!(size_of::<Utf8>() == 16);
};

const V2_TOAST_DEFAULT_MS: u32 = 5_000;
const V2_MOD_SHIFT: u32 = 1 << 0;
const V2_MOD_CTRL: u32 = 1 << 1;
const V2_MOD_ALT: u32 = 1 << 2;

fn v1_mods_to_v2(modifiers: u8) -> u32 {
    let mut out = 0u32;
    if modifiers & MOD_SHIFT != 0 {
        out |= V2_MOD_SHIFT;
    }
    if modifiers & MOD_CTRL != 0 {
        out |= V2_MOD_CTRL;
    }
    if modifiers & MOD_ALT != 0 {
        out |= V2_MOD_ALT;
    }
    out
}

struct EventBridge {
    cb: V2EventFn,
    user: usize,
}

#[derive(Clone, Copy)]
enum KeyEdgeKind {
    Basic(V2KeyEdgeFn),
    Extended(V2KeyEdgeExFn),
}

#[derive(Clone, Copy)]
struct KeyEdgeSub {
    handle: u64,
    kind: KeyEdgeKind,
    user: usize,
}

struct FarewellObserver {
    handle: u64,
    cb: V2FarewellFn,
    user: usize,
}

static NEXT_FAREWELL_HANDLE: AtomicU64 = AtomicU64::new(1);
static FAREWELLS: LazyLock<Mutex<Vec<FarewellObserver>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn fire_farewells(reason: u32) {
    let snapshot: Vec<(V2FarewellFn, usize)> = {
        let mut list = FAREWELLS.lock().unwrap_or_else(|e| e.into_inner());
        list.drain(..).map(|o| (o.cb, o.user)).collect()
    };
    for (cb, user) in snapshot {
        cb(user, reason);
    }
}

enum HookBridge {
    V1Before(V1Before),
    V2Ex {
        before: Option<V2CallbackEx>,
        after: Option<V2CallbackEx>,
    },
}

struct CompatState {
    host_api: *const HostApi,
    data_dir_cstr: CString,
    listeners: V2Listeners,
    // Boxed: each bridge's address is the hook's `user` word.
    #[allow(clippy::vec_box)]
    hooks: Vec<Box<HookBridge>>,
    // Boxed: each bridge's address is the ABI v1 event subscription's `user` word.
    #[allow(clippy::vec_box)]
    event_subs: Mutex<HashMap<u64, Box<EventBridge>>>,
    key_edge_subs: Mutex<Vec<KeyEdgeSub>>,
    next_key_edge_handle: AtomicU64,
    held_keys: std::sync::Mutex<[bool; 256]>,
    reload_stop: Arc<AtomicBool>,
    reload_thread: std::sync::Mutex<Option<JoinHandle<()>>>,
    wear_addon_payload: Option<String>,
    wear_ready_handle: u64,
    /// The last panel given to `Host::show`.
    panel: Mutex<Option<V1Panel>>,
    /// Load order: the first mod showing a panel is drawn.
    order: u64,
    closed: AtomicBool,
}

/// Orders of the mods with a panel shown.
static SHOWN: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
static NEXT_ORDER: AtomicU64 = AtomicU64::new(0);

// SAFETY: `CompatState` is heap-pinned for the lifetime of `Loaded`; `host_api` points into
// `Loaded._host_api` which stays alive and valid for all callbacks until after shutdown.
unsafe impl Send for CompatState {}
unsafe impl Sync for CompatState {}

/// Owned handle stored inside `Loaded` to keep `CompatState` pinned for the mod's lifetime.
pub(super) struct CompatHandle {
    state: Box<CompatState>,
}

// SAFETY: `CompatState` is `Send + Sync` and pinned by its `Box`.
unsafe impl Send for CompatHandle {}
unsafe impl Sync for CompatHandle {}

impl Drop for CompatHandle {
    fn drop(&mut self) {
        self.state.stop_reload_worker();
        self.state.close();
    }
}

impl CompatState {
    fn set_panel(&self, panel: Option<V1Panel>) {
        let mut slot = self.panel.lock().unwrap_or_else(|e| e.into_inner());
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let panel = panel.filter(|_| !self.closed.load(Ordering::Acquire));
        if panel.is_some() {
            shown.insert(self.order);
        } else {
            shown.remove(&self.order);
        }
        *slot = panel;
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.set_panel(None);
    }

    fn stop_reload_worker(&self) {
        self.reload_stop.store(true, Ordering::Release);
        if let Some(handle) = self
            .reload_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }

    fn emit_wear_addon(&self) {
        let Some(payload) = self.wear_addon_payload.as_deref() else {
            return;
        };
        // SAFETY: `host_api` outlives `CompatState` and is thread-safe.
        unsafe {
            let api = &*self.host_api;
            (api.events.emit)(
                api.events.ctx,
                Utf8::new("villain_wear:register_addon"),
                Utf8::new(payload),
                0,
            );
        }
    }
}

struct InstallCtx {
    host_api: *const HostApi,
    #[allow(clippy::vec_box)]
    hooks: Vec<Box<HookBridge>>,
}

unsafe extern "C" fn bridge_before(user: usize, regs: *mut Regs) {
    let bridge = unsafe { &*(user as *const HookBridge) };
    match *bridge {
        HookBridge::V1Before(cb) => {
            // SAFETY: `V1Regs` matches the `r11..ret` tail of `Regs` starting at offset `0x148`.
            let v1 = unsafe { (regs as *mut u8).add(offset_of!(Regs, r11)).cast::<V1Regs>() };
            unsafe { cb(v1) };
        }
        HookBridge::V2Ex { before: Some(cb), .. } => unsafe { cb(regs) },
        HookBridge::V2Ex { before: None, .. } => {}
    }
}

unsafe extern "C" fn bridge_after(user: usize, regs: *mut Regs) {
    let bridge = unsafe { &*(user as *const HookBridge) };
    if let HookBridge::V2Ex { after: Some(cb), .. } = *bridge {
        unsafe { cb(regs) };
    }
}

unsafe extern "C" fn compat_stage(
    ctx: *mut c_void,
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    replacement: *const u8,
    hook: *const V1Hook,
) -> bool {
    if ctx.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *(ctx as *mut InstallCtx) };
    let api = unsafe { &*ctx.host_api };

    if hook.is_null() {
        if replacement.is_null() {
            return false;
        }
        return unsafe { (api.hooks.stage_patch)(api.hooks.ctx, addr, expected, replacement, expected_len) };
    }

    let hook = unsafe { *hook };
    let boxed = Box::new(HookBridge::V1Before(hook.before));
    let user = std::ptr::from_ref(&*boxed) as usize;
    let ok = if hook.call_target == 0 {
        unsafe {
            (api.hooks.stage_entry)(
                api.hooks.ctx,
                addr,
                expected,
                expected_len,
                Some(bridge_before),
                None,
                user,
                hook.gate,
            )
        }
    } else {
        unsafe {
            (api.hooks.stage_call)(
                api.hooks.ctx,
                addr,
                hook.call_target,
                Some(bridge_before),
                None,
                user,
                hook.gate,
                hook.skippable,
            )
        }
    };
    if ok {
        ctx.hooks.push(boxed);
    }
    ok
}

unsafe extern "C" fn compat_stage_ex(
    ctx: *mut c_void,
    addr: usize,
    expected: *const u8,
    expected_len: usize,
    hook: *const V2HookEx,
) -> bool {
    if ctx.is_null() || hook.is_null() {
        return false;
    }
    // SAFETY: read the leading `size` word before the full descriptor, as the ABI 2.x host did.
    if (unsafe { (&raw const (*hook).size).read() } as usize) < size_of::<V2HookEx>() {
        return false;
    }
    let ctx = unsafe { &mut *(ctx as *mut InstallCtx) };
    let api = unsafe { &*ctx.host_api };
    let hook = unsafe { *hook };
    if hook.before.is_none() && hook.after.is_none() {
        return false;
    }

    let boxed = Box::new(HookBridge::V2Ex {
        before: hook.before,
        after: hook.after,
    });
    let user = std::ptr::from_ref(&*boxed) as usize;
    let before_cb: Option<pengvin_mod::hooks::HookCallback> =
        hook.before.map(|_| bridge_before as pengvin_mod::hooks::HookCallback);
    let after_cb: Option<pengvin_mod::hooks::HookCallback> =
        hook.after.map(|_| bridge_after as pengvin_mod::hooks::HookCallback);

    let ok = if hook.call_target == 0 {
        unsafe {
            (api.hooks.stage_entry)(
                api.hooks.ctx,
                addr,
                expected,
                expected_len,
                before_cb,
                after_cb,
                user,
                hook.gate,
            )
        }
    } else {
        unsafe {
            (api.hooks.stage_call)(
                api.hooks.ctx,
                addr,
                hook.call_target,
                before_cb,
                after_cb,
                user,
                hook.gate,
                hook.skippable,
            )
        }
    };
    if ok {
        ctx.hooks.push(boxed);
    }
    ok
}

unsafe extern "C" fn compat_host_read(addr: usize, out: *mut u8, len: usize) -> bool {
    // SAFETY: delegates directly to the loader's guarded memory reader.
    unsafe { super::memory_read_ffi(addr, out, len) }
}

unsafe extern "C" fn compat_host_log(ctx: usize, data: *const u8, len: usize) {
    if ctx == 0 {
        return;
    }
    let state = unsafe { &*(ctx as *const CompatState) };
    let api = unsafe { &*state.host_api };
    unsafe { (api.log)(api.ctx, LogLevel::Info as u8, Utf8 { data, len }) };
}

unsafe extern "C" fn compat_host_show(ctx: usize, panel: *const V1Panel) {
    if ctx == 0 {
        return;
    }
    // SAFETY: `ctx` is the pinned `CompatState`; the panel is borrowed for this call only.
    let state = unsafe { &*(ctx as *const CompatState) };
    state.set_panel(unsafe { panel.as_ref() }.copied());
}

/// Overlay text scales of the legacy Label, Value and Heading fonts. Label is the largest scale
/// the overlay still sets in its label face.
const FONT_SCALES: [f32; 3] = [0.94, 1.0, 2.0];
/// Shares of the overlay's line height above the baseline, and of its capital letters.
const ASCENT_SHARE: f32 = 0.78;
const CAP_SHARE: f32 = 0.7;

struct Painter<'a> {
    surface: &'a Overlay,
    x: f32,
    y: f32,
    ascents: [f32; 3],
}

fn rgba(c: V1Colour) -> [f32; 4] {
    [c.0, c.1, c.2, c.3].map(|v| f32::from(v) / 255.0)
}

unsafe extern "C" fn painter_rect(ctx: *mut c_void, x: i32, y: i32, w: i32, h: i32, c: V1Colour) {
    // SAFETY: `ctx` is the `Painter` lent for the paint callback.
    let p = unsafe { &*ctx.cast::<Painter>() };
    p.surface.rect(
        p.x + x as f32,
        p.y + y as f32,
        w as f32,
        h as f32,
        rgba(c),
        0.0,
    );
}

unsafe extern "C" fn painter_line(
    ctx: *mut c_void,
    x: i32,
    y: i32,
    end_x: i32,
    end_y: i32,
    thickness: i32,
    c: V1Colour,
) {
    // SAFETY: as in `painter_rect`.
    let p = unsafe { &*ctx.cast::<Painter>() };
    p.surface.line(
        p.x + x as f32,
        p.y + y as f32,
        p.x + end_x as f32,
        p.y + end_y as f32,
        rgba(c),
        thickness as f32,
    );
}

/// The longest prefix of `s` that fits `width` with an ellipsis, as the ABI 1.x host cut lines.
fn fit_text<'s>(surface: &Overlay, s: &'s str, scale: f32, width: f32) -> Cow<'s, str> {
    if surface.measure(s, scale).0 <= width {
        return Cow::Borrowed(s);
    }
    // `ends[k]` ends the prefix of `k` characters; the whole line does not fit.
    let ends: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
    let (mut lo, mut hi) = (0, ends.len() - 1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if surface.measure(&format!("{}...", &s[..ends[mid]]), scale).0 <= width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Cow::Owned(format!("{}...", &s[..ends[lo]]))
}

unsafe extern "C" fn painter_text(
    ctx: *mut c_void,
    bytes: *const u8,
    len: usize,
    style: V1Text,
) -> i32 {
    // SAFETY: as in `painter_rect`; the mod lends the bytes for this call.
    let p = unsafe { &*ctx.cast::<Painter>() };
    let view = Utf8 { data: bytes, len };
    let Some(s) = (unsafe { view.text(usize::MAX) }) else {
        return 0;
    };
    let font = usize::from(style.font).min(2);
    let scale = FONT_SCALES[font];
    if style.width == 0 {
        return p.surface.measure(s, scale).0.round() as i32;
    }
    let s = if style.width > 0 {
        fit_text(p.surface, s, scale, style.width as f32)
    } else {
        Cow::Borrowed(s)
    };
    let align = i32::from(style.align.min(2));
    p.surface.text(
        p.x + style.x as f32,
        p.y + style.baseline as f32 - p.ascents[font],
        &s,
        scale,
        rgba(style.colour),
        align,
    );
    p.surface.measure(&s, scale).0.round() as i32
}

/// Places the panel as the ABI 1.x host did: 1080p units scaled to the output, kept on screen.
fn draw_panel(panel: &V1Panel, surface: &Overlay) {
    let (out_w, out_h) = (surface.width.max(1.0), surface.height.max(1.0));
    let scale = out_h / 1080.0;
    let size = |n: u32, limit: f32| (n as f32 * scale).round().clamp(1.0, limit);
    let (w, h) = (size(panel.width, out_w), size(panel.height, out_h));
    let place = |n: u32, room: f32| (n as f32 * scale).round().min(room).max(0.0);
    let (x, y) = (place(panel.x, out_w - w), place(panel.y, out_h - h));
    surface.rect(x, y, w, h, rgba(panel.ground), 0.0);
    surface.push_clip(x, y, w, h);
    let heights = FONT_SCALES.map(|s| surface.measure("H", s).1);
    let mut painter = Painter {
        surface,
        x,
        y,
        ascents: heights.map(|h| (h * ASCENT_SHARE).round()),
    };
    let mut canvas = V1Canvas {
        scale,
        caps: heights.map(|h| (h * CAP_SHARE).round() as i32),
        context: std::ptr::from_mut(&mut painter).cast(),
        rect: painter_rect,
        line: painter_line,
        text: painter_text,
    };
    (panel.draw)(&mut canvas);
    surface.pop_clip();
}

unsafe extern "C" fn compat_resolve(name: *const u8, len: usize) -> u64 {
    if name.is_null() || len == 0 {
        return 0;
    }
    unsafe { super::natives::resolve_ffi(Utf8 { data: name, len }) }
}

unsafe extern "C" fn compat_invoke(
    hash: u64,
    args: *const u64,
    argc: usize,
    out: *mut u64,
) -> bool {
    if argc > 32 || (argc > 0 && args.is_null()) || out.is_null() {
        return false;
    }
    unsafe { super::natives::invoke(hash, args, argc, out, 4) }
}

extern "C" fn compat_focus(ctx: usize, active: bool) -> bool {
    if ctx == 0 {
        return false;
    }
    let state = unsafe { &*(ctx as *const CompatState) };
    let api = unsafe { &*state.host_api };
    (api.input.focus)(api.input.ctx, active)
}

unsafe fn compat_state<'a>(ctx: usize) -> Option<&'a CompatState> {
    (ctx != 0).then(|| unsafe { &*(ctx as *const CompatState) })
}

// --- ABI 2.2 audio (slot 0) ---

unsafe extern "C" fn compat_audio_play_file(ctx: usize, path: *const c_char, gain: f32) -> bool {
    unsafe { compat_audio_v25_clip_play_file_slot(ctx, 0, path, gain) }
}

unsafe extern "C" fn compat_audio_play_pcm(
    ctx: usize,
    rate: u32,
    channels: u16,
    samples: *const f32,
    len: usize,
    gain: f32,
) -> bool {
    unsafe { compat_audio_v25_clip_play_pcm_slot(ctx, 0, rate, channels, samples, len, gain) }
}

unsafe extern "C" fn compat_audio_volume(ctx: usize, gain: f32) {
    unsafe { compat_audio_v25_clip_volume_slot(ctx, 0, gain) };
}

unsafe extern "C" fn compat_audio_stop(ctx: usize) {
    unsafe { compat_audio_v25_clip_stop_slot(ctx, 0) };
}

// --- ABI 2.3 events, streams, APU tap ---

unsafe extern "C" fn compat_event_trampoline(user: usize, name: Utf8, payload: Utf8) {
    if user == 0 {
        return;
    }
    let bridge = unsafe { &*(user as *const EventBridge) };
    unsafe { (bridge.cb)(bridge.user, name.data, name.len, payload.data, payload.len) };
}

unsafe extern "C" fn compat_events_subscribe(
    ctx: usize,
    name: *const u8,
    name_len: usize,
    cb: V2EventFn,
    user: usize,
) -> u64 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    if state.closed.load(Ordering::Acquire) || name.is_null() || name_len == 0 {
        return 0;
    }
    let api = unsafe { &*state.host_api };
    let bridge = Box::new(EventBridge { cb, user });
    let bridge_ptr = std::ptr::from_ref(&*bridge) as usize;
    let handle = unsafe {
        (api.events.subscribe)(
            api.events.ctx,
            Utf8 {
                data: name,
                len: name_len,
            },
            compat_event_trampoline,
            bridge_ptr,
        )
    };
    if handle != 0 {
        state
            .event_subs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(handle, bridge);
    }
    handle
}

unsafe extern "C" fn compat_events_unsubscribe(ctx: usize, handle: u64) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    let removed = unsafe { (api.events.unsubscribe)(api.events.ctx, handle) };
    state
        .event_subs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&handle);
    removed
}

unsafe extern "C" fn compat_events_emit(
    ctx: usize,
    name: *const u8,
    name_len: usize,
    payload: *const u8,
    payload_len: usize,
    flags: u32,
) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    if name.is_null() || name_len == 0 || (payload_len > 0 && payload.is_null()) {
        return false;
    }
    let api = unsafe { &*state.host_api };
    unsafe {
        (api.events.emit)(
            api.events.ctx,
            Utf8 {
                data: name,
                len: name_len,
            },
            Utf8 {
                data: payload,
                len: payload_len,
            },
            flags,
        )
    }
}

unsafe extern "C" fn compat_streams_open(ctx: usize, rate: u32, channels: u16, gain: f32) -> u32 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.stream_open)(api.audio.ctx, rate, channels, gain) }
}

unsafe extern "C" fn compat_streams_write(
    ctx: usize,
    handle: u32,
    samples: *const f32,
    len: usize,
) -> usize {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.stream_write)(api.audio.ctx, handle, samples, len) }
}

unsafe extern "C" fn compat_streams_queued(ctx: usize, handle: u32) -> usize {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.stream_queued)(api.audio.ctx, handle) }
}

unsafe extern "C" fn compat_streams_volume(ctx: usize, handle: u32, gain: f32) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.stream_set_volume)(api.audio.ctx, handle, gain) };
}

unsafe extern "C" fn compat_streams_close(ctx: usize, handle: u32) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.stream_close)(api.audio.ctx, handle) };
}

unsafe extern "C" fn compat_apu_register(ctx: usize, cb: PcmTapFn, user: usize) -> u64 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.register_apu_tap)(api.audio.ctx, cb, user) }
}

unsafe extern "C" fn compat_apu_unregister(ctx: usize, handle: u64) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.unregister_apu_tap)(api.audio.ctx, handle) }
}

// --- ABI 2.4 natives_ext, fibers, input_ext, draw2d ---

unsafe extern "C" fn compat_natives_exists(hash: u64) -> bool {
    super::natives::exists_ffi(hash)
}

unsafe extern "C" fn compat_natives_invoke16(
    hash: u64,
    args: *const u64,
    argc: usize,
    out: *mut u64,
) -> bool {
    if argc > 32 || (argc > 0 && args.is_null()) || out.is_null() {
        return false;
    }
    unsafe { super::natives::invoke(hash, args, argc, out, 16) }
}

extern "C" fn compat_natives_script_thread() -> usize {
    super::natives::script_thread_ffi()
}

unsafe extern "C" fn compat_fibers_spawn(ctx: usize, entry: V2FiberFn, user: usize) -> u64 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.fibers.spawn)(api.fibers.ctx, entry as pengvin_mod::ext::FiberFn, user) }
}

unsafe extern "C" fn compat_fibers_cancel(ctx: usize, handle: u64) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.fibers.cancel)(api.fibers.ctx, handle) }
}

extern "C" fn compat_fibers_wait(ms: f64) -> bool {
    super::fibers::wait_current(ms)
}

extern "C" fn compat_input_ext_block_input(mask: u32) {
    super::input::state().block_title(0, mask);
}

unsafe extern "C" fn compat_input_ext_pad_state(out: *mut Pad) -> bool {
    if out.is_null() || !out.is_aligned() {
        return false;
    }
    match super::input::state().pad_state(0) {
        Some(pad) => {
            unsafe { out.write(pad) };
            true
        }
        None => false,
    }
}

extern "C" fn compat_input_ext_in_view() -> bool {
    super::input::state().window_focused()
}

fn compat_subscribe_key_edge(state: &CompatState, kind: KeyEdgeKind, user: usize) -> u64 {
    if state.closed.load(Ordering::Acquire) {
        return 0;
    }
    let handle = state.next_key_edge_handle.fetch_add(1, Ordering::Relaxed);
    {
        let mut subs = state
            .key_edge_subs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        subs.push(KeyEdgeSub { handle, kind, user });
    }
    let api = unsafe { &*state.host_api };
    unsafe { (api.input_ext.set_pad_keys)(api.input_ext.ctx, true) };
    handle
}

unsafe extern "C" fn compat_input_ext_subscribe_key_edges(
    ctx: usize,
    cb: V2KeyEdgeFn,
    user: usize,
) -> u64 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    compat_subscribe_key_edge(state, KeyEdgeKind::Basic(cb), user)
}

unsafe extern "C" fn compat_input_ext_unsubscribe_key_edges(ctx: usize, handle: u64) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    if handle == 0 {
        return false;
    }
    let (removed, empty) = {
        let mut subs = state
            .key_edge_subs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let before = subs.len();
        subs.retain(|s| s.handle != handle);
        (subs.len() != before, subs.is_empty())
    };
    if removed && empty {
        let api = unsafe { &*state.host_api };
        unsafe { (api.input_ext.set_pad_keys)(api.input_ext.ctx, false) };
    }
    removed
}

unsafe extern "C" fn compat_draw2d_rect(
    ctx: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rgba: u32,
) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.draw2d.rect)(api.draw2d.ctx, x, y, w, h, rgba) };
}

unsafe extern "C" fn compat_draw2d_text(
    ctx: usize,
    ptr: *const u8,
    len: usize,
    x: f32,
    y: f32,
    size: f32,
    rgba: u32,
    align: i32,
) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    if ptr.is_null() || len == 0 {
        return;
    }
    let api = unsafe { &*state.host_api };
    unsafe {
        (api.draw2d.text)(
            api.draw2d.ctx,
            Utf8 { data: ptr, len },
            x,
            y,
            size,
            rgba,
            align,
        )
    };
}

unsafe extern "C" fn compat_draw2d_create_texture(
    ctx: usize,
    ptr: *const u8,
    len: usize,
) -> i32 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return -1;
    };
    if ptr.is_null() || len == 0 {
        return -1;
    }
    let api = unsafe { &*state.host_api };
    // ABI 2.4 `create_texture` accepts either encoded image bytes or a relative/jailed file path.
    let mem_id = unsafe { (api.draw2d.create_texture_memory)(api.draw2d.ctx, ptr, len) };
    if mem_id >= 0 {
        return mem_id;
    }
    unsafe { (api.draw2d.create_texture)(api.draw2d.ctx, Utf8 { data: ptr, len }) }
}

unsafe extern "C" fn compat_draw2d_draw_image(
    ctx: usize,
    id: i32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    alpha: f32,
) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.draw2d.draw_image)(api.draw2d.ctx, id, x, y, w, h, alpha) };
}

unsafe extern "C" fn compat_draw2d_notify(ctx: usize, ptr: *const u8, len: usize) {
    unsafe { compat_draw2d_v25_notify_for(ctx, ptr, len, V2_TOAST_DEFAULT_MS) };
}

// --- ABI 2.5 host_ext, hooks_ext, input_v25, audio_v25, draw2d_v25, world_ext ---

unsafe extern "C" fn compat_host_ext_write(addr: usize, data: *const u8, len: usize) -> bool {
    unsafe { super::memory_write_ffi(addr, data, len) }
}

extern "C" fn compat_host_ext_is_readable(addr: usize, len: usize) -> bool {
    super::memory_is_readable_ffi(addr, len)
}

unsafe extern "C" fn compat_host_ext_call_win64(
    target: usize,
    args: *const u64,
    arg_count: usize,
    out_rax: *mut u64,
    out_signal: *mut u32,
) -> bool {
    unsafe { super::memory_call_win64_ffi(target, args, arg_count, out_rax, out_signal) }
}

unsafe extern "C" fn compat_host_ext_find_pattern(
    start: usize,
    len: usize,
    pat: *const u8,
    pat_len: usize,
) -> usize {
    if pat.is_null() || pat_len == 0 {
        return 0;
    }
    unsafe {
        super::memory_find_pattern_ffi(
            start,
            len,
            Utf8 {
                data: pat,
                len: pat_len,
            },
        )
    }
}

extern "C" fn compat_host_ext_title_tls_block() -> usize {
    crate::title_read::title_tls_block()
}

extern "C" fn compat_host_ext_win32_tid() -> u32 {
    crate::title_read::win32_tid()
}

extern "C" fn compat_hooks_ext_trampoline_for(addr: usize) -> usize {
    super::patches::trampoline_for(addr).unwrap_or(0)
}

unsafe extern "C" fn compat_hooks_ext_alloc_near_stub(code: *const u8, len: usize) -> usize {
    unsafe { super::hooks_alloc_near_stub_ffi(code, len) }
}

unsafe extern "C" fn compat_hooks_ext_runtime_hook(
    target: usize,
    detour: usize,
    expected: *const u8,
    expected_len: usize,
) -> usize {
    if target == 0 || detour == 0 || (expected_len > 0 && expected.is_null()) || expected_len > 64 {
        return 0;
    }
    let exp = (expected_len > 0)
        .then(|| unsafe { std::slice::from_raw_parts(expected, expected_len) });
    super::patches::install_runtime_detour("compat", target, exp, detour, None).unwrap_or(0)
}

extern "C" fn compat_hooks_ext_runtime_unhook(target: usize) -> bool {
    super::patches::remove_runtime_detour("compat", target)
}

extern "C" fn compat_input_v25_block_key(ctx: usize, vk: u8) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.input_ext.block_key)(api.input_ext.ctx, vk) };
}

unsafe extern "C" fn compat_input_v25_subscribe_key_edges_ex(
    ctx: usize,
    cb: V2KeyEdgeExFn,
    user: usize,
) -> u64 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    compat_subscribe_key_edge(state, KeyEdgeKind::Extended(cb), user)
}

extern "C" fn compat_input_v25_set_want_text(ctx: usize, want: bool) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.input_ext.set_want_text)(api.input_ext.ctx, want) };
}

unsafe extern "C" fn compat_input_v25_drain_typed(out: *mut u32, max_len: usize) -> usize {
    if out.is_null() || !out.is_aligned() || max_len == 0 {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(out, max_len.min(1024)) };
    super::input::state().drain_typed_any(slice)
}

unsafe extern "C" fn compat_input_v25_pointer_abs(
    out_x: *mut f32,
    out_y: *mut f32,
    out_w: *mut f32,
    out_h: *mut f32,
) {
    let (x, y) = super::input::state().pointer_pos().unwrap_or((0.0, 0.0));
    let (w, h) = crate::resolution::output();
    if !out_x.is_null() {
        unsafe { out_x.write(x) };
    }
    if !out_y.is_null() {
        unsafe { out_y.write(y) };
    }
    if !out_w.is_null() {
        unsafe { out_w.write(w as f32) };
    }
    if !out_h.is_null() {
        unsafe { out_h.write(h as f32) };
    }
}

extern "C" fn compat_input_v25_set_cursor_visible(ctx: usize, visible: bool) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    (api.input.set_cursor_visible)(api.input.ctx, visible);
}

extern "C" fn compat_input_v25_inject_key(ctx: usize, vk: u8, down: bool) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.input_ext.inject_key)(api.input_ext.ctx, vk, down) }
}

extern "C" fn compat_input_v25_pad_vendor(slot: u32) -> u8 {
    super::input::state().pad_vendor(slot as usize) as u8
}

unsafe extern "C" fn compat_audio_v25_stream_pause(
    ctx: usize,
    handle: u32,
    paused: bool,
) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.stream_set_paused)(api.audio.ctx, handle, paused) }
}

unsafe extern "C" fn compat_audio_v25_stream_flush(ctx: usize, handle: u32) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.stream_flush)(api.audio.ctx, handle) }
}

unsafe extern "C" fn compat_audio_v25_clip_play_file_slot(
    ctx: usize,
    slot: u32,
    path: *const c_char,
    gain: f32,
) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    if path.is_null() {
        return false;
    }
    let Ok(text) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.clip_play_file)(api.audio.ctx, slot, Utf8::new(text), gain) }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn compat_audio_v25_clip_play_pcm_slot(
    ctx: usize,
    slot: u32,
    rate: u32,
    channels: u16,
    samples: *const f32,
    len: usize,
    gain: f32,
) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.clip_play_pcm)(api.audio.ctx, slot, rate, channels, samples, len, gain) }
}

unsafe extern "C" fn compat_audio_v25_clip_volume_slot(ctx: usize, slot: u32, gain: f32) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.clip_set_volume)(api.audio.ctx, slot, gain) };
}

unsafe extern "C" fn compat_audio_v25_clip_stop_slot(ctx: usize, slot: u32) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.clip_stop)(api.audio.ctx, slot) };
}

unsafe extern "C" fn compat_audio_v25_clip_is_playing_slot(ctx: usize, slot: u32) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.clip_is_playing)(api.audio.ctx, slot) }
}

unsafe extern "C" fn compat_audio_v25_spatial_set_listener(
    ctx: usize,
    x: f32,
    y: f32,
    z: f32,
    yaw_rad: f32,
) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.spatial_set_listener)(api.audio.ctx, x, y, z, yaw_rad) };
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn compat_audio_v25_spatial_play_at(
    ctx: usize,
    pcm: *const f32,
    len: usize,
    rate: u32,
    channels: u16,
    x: f32,
    y: f32,
    z: f32,
    near: f32,
    far: f32,
    volume: f32,
) -> u32 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    let api = unsafe { &*state.host_api };
    unsafe {
        (api.audio.spatial_play_at)(
            api.audio.ctx,
            pcm,
            len,
            rate,
            channels,
            x,
            y,
            z,
            near,
            far,
            volume,
        )
    }
}

unsafe extern "C" fn compat_audio_v25_spatial_move_voice(
    ctx: usize,
    id: u32,
    x: f32,
    y: f32,
    z: f32,
) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.spatial_move_voice)(api.audio.ctx, id, x, y, z) }
}

unsafe extern "C" fn compat_audio_v25_spatial_set_volume(
    ctx: usize,
    id: u32,
    vol: f32,
) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.spatial_set_volume)(api.audio.ctx, id, vol) }
}

unsafe extern "C" fn compat_audio_v25_spatial_set_filter(
    ctx: usize,
    id: u32,
    cutoff_hz: f32,
) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.spatial_set_filter)(api.audio.ctx, id, cutoff_hz) }
}

unsafe extern "C" fn compat_audio_v25_spatial_stop_voice(ctx: usize, id: u32) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.spatial_stop_voice)(api.audio.ctx, id) }
}

unsafe extern "C" fn compat_audio_v25_spatial_is_playing(ctx: usize, id: u32) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.audio.spatial_is_playing)(api.audio.ctx, id) }
}

unsafe extern "C" fn compat_draw2d_v25_notify_for(
    ctx: usize,
    ptr: *const u8,
    len: usize,
    duration_ms: u32,
) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    if ptr.is_null() || len == 0 {
        return;
    }
    let api = unsafe { &*state.host_api };
    unsafe { (api.toast)(api.ctx, Utf8 { data: ptr, len }, duration_ms) };
}

unsafe extern "C" fn compat_draw2d_v25_create_texture_memory(
    ctx: usize,
    ptr: *const u8,
    len: usize,
) -> i32 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return -1;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.draw2d.create_texture_memory)(api.draw2d.ctx, ptr, len) }
}

unsafe extern "C" fn compat_draw2d_v25_release_texture(ctx: usize, id: i32) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.draw2d.release_texture)(api.draw2d.ctx, id) }
}

unsafe extern "C" fn compat_draw2d_v25_draw_image_add(
    ctx: usize,
    id: i32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rgba_overdrive: u32,
) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.draw2d.draw_image_add)(api.draw2d.ctx, id, x, y, w, h, rgba_overdrive) };
}

unsafe extern "C" fn compat_draw2d_v25_line(
    ctx: usize,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    thickness: f32,
    rgba: u32,
) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.draw2d.line)(api.draw2d.ctx, x1, y1, x2, y2, thickness, rgba) };
}

unsafe extern "C" fn compat_draw2d_v25_circle(
    ctx: usize,
    cx: f32,
    cy: f32,
    r: f32,
    rgba: u32,
) {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.draw2d.circle)(api.draw2d.ctx, cx, cy, r, rgba) };
}

extern "C" fn compat_world_register_script_start(_: V2ScriptStartFilterFn, _: usize) -> u64 {
    0
}

extern "C" fn compat_world_unregister_script_start(_: u64) -> bool {
    false
}

extern "C" fn compat_world_set_bare_content(_: usize, _: bool) {}

unsafe extern "C" fn compat_world_register_command(
    _: *const u8,
    _: usize,
    _: V2CommandFn,
    _: usize,
) -> u64 {
    0
}

extern "C" fn compat_world_unregister_command(_: u64) -> bool {
    false
}

extern "C" fn compat_world_register_farewell(cb: V2FarewellFn, user: usize) -> u64 {
    let handle = NEXT_FAREWELL_HANDLE.fetch_add(1, Ordering::Relaxed);
    FAREWELLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(FarewellObserver { handle, cb, user });
    handle
}

extern "C" fn compat_world_unregister_farewell(handle: u64) -> bool {
    if handle == 0 {
        return false;
    }
    let mut list = FAREWELLS.lock().unwrap_or_else(|e| e.into_inner());
    let before = list.len();
    list.retain(|o| o.handle != handle);
    list.len() != before
}

unsafe extern "C" fn compat_world_get_all(_: u32, _: *mut [u64; 2], _: usize) -> usize {
    0
}

extern "C" fn compat_world_entity_ptr(_: u64, _: u64) -> usize {
    0
}

unsafe extern "C" fn compat_world_vfs_register_override(
    path_suffix: *const u8,
    path_len: usize,
    file_offset: u64,
    data: *const u8,
    data_len: usize,
) -> u64 {
    if path_suffix.is_null()
        || path_len == 0
        || path_len > 1024
        || data.is_null()
        || data_len == 0
        || data_len > (64 << 20)
    {
        return 0;
    }
    let Some(mods) = super::MODS.get() else {
        return 0;
    };
    let Ok(suffix) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(path_suffix, path_len) })
    else {
        return 0;
    };
    let payload = unsafe { std::slice::from_raw_parts(data, data_len) }.to_vec();
    (mods.services.register_vfs_override)(suffix, file_offset, payload)
}

extern "C" fn compat_world_vfs_unregister_override(handle: u64) -> bool {
    super::MODS
        .get()
        .is_some_and(|mods| (mods.services.unregister_vfs_override)(handle))
}

extern "C" fn compat_world_register_pre_upscale(cb: PreUpscaleHookFn, user: usize) -> u64 {
    super::MODS
        .get()
        .map_or(0, |mods| (mods.services.register_pre_upscale)(cb, user))
}

extern "C" fn compat_world_unregister_pre_upscale(handle: u64) -> bool {
    super::MODS
        .get()
        .is_some_and(|mods| (mods.services.unregister_pre_upscale)(handle))
}

// --- ABI 2.6 file_hooks ---

unsafe extern "C" fn compat_file_hooks_watch(
    ctx: usize,
    watcher: *const FileWatcher,
    user: usize,
) -> u64 {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return 0;
    };
    let api = unsafe { &*state.host_api };
    unsafe { (api.world.watch_files)(api.world.ctx, watcher, user) }
}

extern "C" fn compat_file_hooks_unwatch(ctx: usize, handle: u64) -> bool {
    let Some(state) = (unsafe { compat_state(ctx) }) else {
        return false;
    };
    let api = unsafe { &*state.host_api };
    (api.world.unwatch_files)(api.world.ctx, handle)
}

unsafe extern "C" fn on_villain_wear_ready(user: usize, _name: Utf8, _payload: Utf8) {
    if user == 0 {
        return;
    }
    let state = unsafe { &*(user as *const CompatState) };
    state.emit_wear_addon();
}

unsafe extern "C" fn compat_tick(user: usize, frame: u32, dt: f64, player_ready: bool) {
    let state = unsafe { &*(user as *const CompatState) };
    if let Some(tick) = state.listeners.tick {
        tick(frame, dt, player_ready);
    }
}

unsafe extern "C" fn compat_on_key(
    user: usize,
    vk: u8,
    down: bool,
    repeats: u16,
    modifiers: u8,
) -> bool {
    let state = unsafe { &*(user as *const CompatState) };
    let is_pad_vk = (0xC3..=0xD2).contains(&vk);
    if !is_pad_vk && let Some(keys_cb) = state.listeners.input.keys {
        let mut held = state.held_keys.lock().unwrap_or_else(|e| e.into_inner());
        held[vk as usize] = down;
        let mut down_list = [0u8; 256];
        let mut count = 0usize;
        for (k, &is_down) in held.iter().enumerate() {
            if is_down {
                down_list[count] = k as u8;
                count += 1;
            }
        }
        drop(held);
        unsafe { keys_cb(down_list.as_ptr(), count) };
    }
    let subs: Vec<KeyEdgeSub> = state
        .key_edge_subs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if !subs.is_empty() {
        let v2_mods = v1_mods_to_v2(modifiers);
        for sub in subs {
            match sub.kind {
                KeyEdgeKind::Basic(cb) => {
                    if !down || repeats == 0 {
                        cb(sub.user, u32::from(vk), down, v2_mods);
                    }
                }
                KeyEdgeKind::Extended(cb) => {
                    let was_down = !down || repeats > 0;
                    cb(sub.user, u32::from(vk), down, was_down, u32::from(repeats), v2_mods);
                }
            }
        }
    }
    !is_pad_vk
        && state
            .listeners
            .input
            .captures
            .is_some_and(|captures| captures(vk))
}

unsafe extern "C" fn compat_on_mouse(
    user: usize,
    buttons: u8,
    dx: i32,
    dy: i32,
    wheel: i32,
) -> bool {
    let state = unsafe { &*(user as *const CompatState) };
    let mut consumed = false;
    if let Some(mouse_cb) = state.listeners.mouse {
        consumed |= mouse_cb(buttons, dx, dy, wheel);
    }
    if wheel != 0
        && let Some(wheel_cb) = state.listeners.input.wheel
    {
        consumed |= wheel_cb(wheel);
    }
    consumed
}

unsafe extern "C" fn compat_on_gamepad(
    user: usize,
    slot: u32,
    connected: bool,
    pad: *mut Pad,
) -> u32 {
    if pad.is_null() {
        return 0;
    }
    let state = unsafe { &*(user as *const CompatState) };
    let pad_ref = unsafe { &mut *pad };
    let mut mask = 0u32;
    if let Some(cb) = state.listeners.gamepad_mut {
        mask |= cb(slot, connected, pad_ref);
    }
    if let Some(cb) = state.listeners.gamepad {
        mask |= cb(slot, connected, *pad_ref);
    }
    if connected
        && slot == 0
        && let Some(cb) = state.listeners.input.pad
    {
        mask |= cb(pad_ref.buttons, pad_ref.left_trigger, pad_ref.right_trigger);
    }
    mask
}

unsafe extern "C" fn compat_overlay(user: usize, surface: *const Overlay) {
    if surface.is_null() {
        return;
    }
    let state = unsafe { &*(user as *const CompatState) };
    let surface = unsafe { &*surface };
    if let Some(cb) = state.listeners.overlay {
        cb(surface);
    }
    // Copied out: `draw` may show a new panel.
    let panel = *state.panel.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(panel) = panel
        && SHOWN.lock().unwrap_or_else(|e| e.into_inner()).first() == Some(&state.order)
    {
        draw_panel(&panel, surface);
    }
}

unsafe extern "C" fn compat_shutdown(user: usize) {
    let state = unsafe { &*(user as *const CompatState) };
    state.stop_reload_worker();
    state.close();
    let api = unsafe { &*state.host_api };
    if state.wear_ready_handle != 0 {
        let _ = unsafe { (api.events.unsubscribe)(api.events.ctx, state.wear_ready_handle) };
    }
    let event_handles: Vec<u64> = state
        .event_subs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .copied()
        .collect();
    for handle in event_handles {
        let _ = unsafe { (api.events.unsubscribe)(api.events.ctx, handle) };
    }
    state
        .event_subs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    state
        .key_edge_subs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    unsafe { (api.input_ext.set_pad_keys)(api.input_ext.ctx, false) };
    fire_farewells(0);
    if let Some(stop) = state.listeners.shutdown {
        stop();
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

fn ini_path_for(lib_path: &Path) -> CString {
    let dir = lib_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = lib_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mod");
    let path = dir.join(format!("{stem}.ini"));
    let s = path.to_string_lossy();
    CString::new(s.as_bytes()).unwrap_or_else(|_| CString::new("mod.ini").unwrap())
}

/// Initializes a legacy `pengvin_mod_v2` or `pengvin_mod_v1` mod and/or a `villain_wear_addon_v1`
/// add-on on top of the ABI v1 `HostApi`, populating `callbacks` and returning a pinned
/// [`CompatHandle`].
pub(super) unsafe fn init_compat(
    mod_id: &str,
    mod_dir: &Path,
    lib_path: &Path,
    host_api: *const HostApi,
    legacy: Option<LegacyInit>,
    wear_addon: Option<WearAddonInitFn>,
    callbacks: &mut ModCallbacks,
) -> Result<CompatHandle, String> {
    let api = unsafe { &*host_api };
    let wear_addon_payload = wear_addon.map(|init_fn| {
        let addr = init_fn as *const () as usize;
        format!(
            "{{\"init\":\"{addr:#x}\",\"dir\":\"{}\"}}",
            json_escape(&mod_dir.to_string_lossy())
        )
    });

    let data_dir_str = unsafe { api.data_dir.text(65_536) }.unwrap_or("");
    let data_dir_cstr =
        CString::new(data_dir_str).unwrap_or_else(|_| CString::new("").unwrap());

    let mut state = Box::new(CompatState {
        host_api,
        data_dir_cstr,
        listeners: V2Listeners::default(),
        hooks: Vec::new(),
        event_subs: Mutex::new(HashMap::new()),
        key_edge_subs: Mutex::new(Vec::new()),
        next_key_edge_handle: AtomicU64::new(1),
        held_keys: std::sync::Mutex::new([false; 256]),
        reload_stop: Arc::new(AtomicBool::new(false)),
        reload_thread: std::sync::Mutex::new(None),
        wear_addon_payload,
        wear_ready_handle: 0,
        panel: Mutex::new(None),
        order: NEXT_ORDER.fetch_add(1, Ordering::Relaxed),
        closed: AtomicBool::new(false),
    });
    let state_ptr = std::ptr::from_ref(&*state) as usize;
    let data_dir_ptr = state.data_dir_cstr.as_ptr();

    if let Some(entry) = legacy {
        let host = V2Host {
            base: api.title_base,
            image_size: api.title_image_size,
            timestamp: api.title_timestamp,
            context: state_ptr,
            read: compat_host_read,
            log: compat_host_log,
            show: compat_host_show,
        };
        let ini_cstr = ini_path_for(lib_path);
        let mut install_ctx = InstallCtx {
            host_api,
            hooks: Vec::new(),
        };
        let mut install = V2Install {
            context: std::ptr::from_mut(&mut install_ctx).cast(),
            stage: compat_stage,
            stage_ex: Some(compat_stage_ex),
        };
        let mut listeners = V2Listeners {
            size: size_of::<V2Listeners>() as u32,
            ..V2Listeners::default()
        };

        let accepted = match entry {
            LegacyInit::V2(init_fn) => {
                // ABI 2.4+ draw2d uses normalized `0..1` view coordinates rather than pixels.
                if let Some(mod_ctx) = unsafe { super::mod_ctx(api.ctx) } {
                    mod_ctx.draw2d.set_normalized(true);
                }
                let session = V2Session {
                    size: size_of::<V2Session>() as u32,
                    major: 2,
                    minor: 6,
                    host,
                    resolve: compat_resolve,
                    invoke: compat_invoke,
                    focus: compat_focus,
                    audio: V2Audio {
                        ctx: state_ptr,
                        play_file: compat_audio_play_file,
                        play_pcm: compat_audio_play_pcm,
                        volume: compat_audio_volume,
                        stop: compat_audio_stop,
                    },
                    data_dir: data_dir_ptr,
                    events: V2Events {
                        ctx: state_ptr,
                        subscribe: compat_events_subscribe,
                        unsubscribe: compat_events_unsubscribe,
                        emit: compat_events_emit,
                    },
                    streams: V2Streams {
                        ctx: state_ptr,
                        open: compat_streams_open,
                        write: compat_streams_write,
                        queued: compat_streams_queued,
                        volume: compat_streams_volume,
                        close: compat_streams_close,
                    },
                    apu: V2ApuTap {
                        ctx: state_ptr,
                        register: compat_apu_register,
                        unregister: compat_apu_unregister,
                    },
                    natives_ext: V2NativesExt {
                        exists: compat_natives_exists,
                        invoke16: compat_natives_invoke16,
                        script_thread: compat_natives_script_thread,
                    },
                    fibers: V2Fibers {
                        ctx: state_ptr,
                        spawn: compat_fibers_spawn,
                        cancel: compat_fibers_cancel,
                        wait: compat_fibers_wait,
                    },
                    input_ext: V2InputExt {
                        ctx: state_ptr,
                        block_input: compat_input_ext_block_input,
                        pad_state: compat_input_ext_pad_state,
                        in_view: compat_input_ext_in_view,
                        subscribe_key_edges: compat_input_ext_subscribe_key_edges,
                        unsubscribe_key_edges: compat_input_ext_unsubscribe_key_edges,
                    },
                    draw2d: V2Draw2d {
                        ctx: state_ptr,
                        rect: compat_draw2d_rect,
                        text: compat_draw2d_text,
                        create_texture: compat_draw2d_create_texture,
                        draw_image: compat_draw2d_draw_image,
                        notify: compat_draw2d_notify,
                    },
                    host_ext: V2HostExt {
                        write: compat_host_ext_write,
                        is_readable: compat_host_ext_is_readable,
                        call_win64: compat_host_ext_call_win64,
                        find_pattern: compat_host_ext_find_pattern,
                        title_tls_block: compat_host_ext_title_tls_block,
                        win32_tid: compat_host_ext_win32_tid,
                    },
                    hooks_ext: V2HooksExt {
                        trampoline_for: compat_hooks_ext_trampoline_for,
                        alloc_near_stub: compat_hooks_ext_alloc_near_stub,
                        runtime_hook: compat_hooks_ext_runtime_hook,
                        runtime_unhook: compat_hooks_ext_runtime_unhook,
                    },
                    input_v25: V2InputV25 {
                        ctx: state_ptr,
                        block_key: compat_input_v25_block_key,
                        subscribe_key_edges_ex: compat_input_v25_subscribe_key_edges_ex,
                        set_want_text: compat_input_v25_set_want_text,
                        drain_typed: compat_input_v25_drain_typed,
                        pointer_abs: compat_input_v25_pointer_abs,
                        set_cursor_visible: compat_input_v25_set_cursor_visible,
                        inject_key: compat_input_v25_inject_key,
                        pad_vendor: compat_input_v25_pad_vendor,
                    },
                    audio_v25: V2AudioV25 {
                        ctx: state_ptr,
                        stream_pause: compat_audio_v25_stream_pause,
                        stream_flush: compat_audio_v25_stream_flush,
                        clip_play_file_slot: compat_audio_v25_clip_play_file_slot,
                        clip_play_pcm_slot: compat_audio_v25_clip_play_pcm_slot,
                        clip_volume_slot: compat_audio_v25_clip_volume_slot,
                        clip_stop_slot: compat_audio_v25_clip_stop_slot,
                        clip_is_playing_slot: compat_audio_v25_clip_is_playing_slot,
                        spatial_set_listener: compat_audio_v25_spatial_set_listener,
                        spatial_play_at: compat_audio_v25_spatial_play_at,
                        spatial_move_voice: compat_audio_v25_spatial_move_voice,
                        spatial_set_volume: compat_audio_v25_spatial_set_volume,
                        spatial_set_filter: compat_audio_v25_spatial_set_filter,
                        spatial_stop_voice: compat_audio_v25_spatial_stop_voice,
                        spatial_is_playing: compat_audio_v25_spatial_is_playing,
                    },
                    draw2d_v25: V2Draw2dV25 {
                        ctx: state_ptr,
                        notify_for: compat_draw2d_v25_notify_for,
                        create_texture_memory: compat_draw2d_v25_create_texture_memory,
                        release_texture: compat_draw2d_v25_release_texture,
                        draw_image_add: compat_draw2d_v25_draw_image_add,
                        line: compat_draw2d_v25_line,
                        circle: compat_draw2d_v25_circle,
                    },
                    world_ext: V2WorldExt {
                        ctx: state_ptr,
                        register_script_start_filter: compat_world_register_script_start,
                        unregister_script_start_filter: compat_world_unregister_script_start,
                        set_bare_content: compat_world_set_bare_content,
                        register_command: compat_world_register_command,
                        unregister_command: compat_world_unregister_command,
                        register_farewell: compat_world_register_farewell,
                        unregister_farewell: compat_world_unregister_farewell,
                        world_get_all: compat_world_get_all,
                        entity_ptr: compat_world_entity_ptr,
                        vfs_register_override: compat_world_vfs_register_override,
                        vfs_unregister_override: compat_world_vfs_unregister_override,
                        register_pre_upscale: compat_world_register_pre_upscale,
                        unregister_pre_upscale: compat_world_unregister_pre_upscale,
                    },
                    file_hooks: V2FileHooks {
                        ctx: state_ptr,
                        watch: compat_file_hooks_watch,
                        unwatch: compat_file_hooks_unwatch,
                    },
                };
                unsafe { init_fn(&session, ini_cstr.as_ptr(), &mut install, &mut listeners) }
            }
            LegacyInit::V1(init_fn) => unsafe {
                init_fn(host, ini_cstr.as_ptr(), &mut install, &mut listeners.input)
            },
        };
        state.hooks = install_ctx.hooks;
        if !accepted {
            // The mod may keep its `Host` (whose context is `state`) on threads it started.
            state.close();
            Box::leak(state);
            let symbol = entry.symbol();
            return Err(format!("legacy {symbol} mod refused initialization"));
        }
        state.listeners = listeners;
    }

    if state.wear_addon_payload.is_some() {
        let ready_handle = unsafe {
            (api.events.subscribe)(
                api.events.ctx,
                Utf8::new("villain_wear:ready"),
                on_villain_wear_ready,
                state_ptr,
            )
        };
        state.wear_ready_handle = ready_handle;
        state.emit_wear_addon();
    }

    if let Some(reload_cb) = state.listeners.input.reload {
        let stop = Arc::clone(&state.reload_stop);
        let name = format!("mod-reload-{mod_id}");
        let thread_name: String = name.chars().take(15).collect();
        if let Ok(handle) = std::thread::Builder::new().name(thread_name).spawn(move || {
            while !stop.load(Ordering::Acquire) {
                for _ in 0..10 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                if !stop.load(Ordering::Acquire) {
                    reload_cb();
                }
            }
        }) {
            *state.reload_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        }
    }

    callbacks.user = state_ptr;
    callbacks.shutdown = Some(compat_shutdown);
    if state.listeners.tick.is_some() {
        callbacks.tick = Some(compat_tick);
    }
    if matches!(legacy, Some(LegacyInit::V2(_)))
        || state.listeners.input.keys.is_some()
        || state.listeners.input.captures.is_some()
    {
        callbacks.on_key = Some(compat_on_key);
    }
    if state.listeners.mouse.is_some() || state.listeners.input.wheel.is_some() {
        callbacks.on_mouse = Some(compat_on_mouse);
    }
    if state.listeners.gamepad_mut.is_some()
        || state.listeners.gamepad.is_some()
        || state.listeners.input.pad.is_some()
    {
        callbacks.on_gamepad = Some(compat_on_gamepad);
    }
    // `Host::show` may be called at any time.
    if legacy.is_some() || state.listeners.overlay.is_some() {
        callbacks.overlay = Some(compat_overlay);
    }

    Ok(CompatHandle { state })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    // SAFETY: `V2Session` holds function pointers and host-pinned `ctx` pointers only; used in
    // tests to pass a session snapshot to a fiber callback on the same test thread.
    unsafe impl Send for V2Session {}

    static RELOAD_COUNT: AtomicUsize = AtomicUsize::new(0);
    static PAD_SEEN: AtomicUsize = AtomicUsize::new(0);
    static OVERLAY_SEEN: AtomicUsize = AtomicUsize::new(0);
    static SHUTDOWN_SEEN: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn test_reload() {
        RELOAD_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    extern "C" fn test_gamepad_mut(_slot: u32, connected: bool, pad: &mut Pad) -> u32 {
        if connected {
            PAD_SEEN.fetch_add(1, Ordering::Relaxed);
            pad.buttons ^= 0x10;
        }
        0x20
    }

    extern "C" fn test_overlay(_ov: &Overlay) {
        OVERLAY_SEEN.fetch_add(1, Ordering::Relaxed);
    }

    extern "C" fn test_shutdown() {
        SHUTDOWN_SEEN.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn dummy_wear_addon(_host: *const c_void, _dir: *const c_char) -> bool {
        true
    }

    unsafe extern "C" fn test_v2_entry(
        session: &V2Session,
        ini_path: *const c_char,
        _install: &mut V2Install,
        listeners: &mut V2Listeners,
    ) -> bool {
        assert_eq!(session.major, 2);
        assert!(!ini_path.is_null());
        let ini = unsafe { std::ffi::CStr::from_ptr(ini_path) }.to_str().unwrap();
        assert!(ini.ends_with("villain_fps.ini"), "unexpected ini path: {ini}");
        let msg = "compat v2 test init";
        unsafe { (session.host.log)(session.host.context, msg.as_ptr(), msg.len()) };
        listeners.input.reload = Some(test_reload);
        listeners.gamepad_mut = Some(test_gamepad_mut);
        listeners.overlay = Some(test_overlay);
        listeners.shutdown = Some(test_shutdown);
        true
    }

    #[test]
    fn legacy_win64_hooks_see_their_registers() {
        unsafe extern "win64" fn v1(regs: *mut V1Regs) {
            let regs = unsafe { &mut *regs };
            regs.rax = regs.rcx + 1;
        }
        unsafe extern "win64" fn ex_before(regs: *mut Regs) {
            let regs = unsafe { &mut *regs };
            regs.rax = regs.rsi + regs.rsp + regs.xmm_f32(1) as u64;
        }
        unsafe extern "win64" fn ex_after(regs: *mut Regs) {
            let regs = unsafe { &mut *regs };
            regs.r11 = regs.ret;
        }

        let mut regs = Regs {
            rcx: 41,
            rsi: 100,
            rsp: 20,
            ret: 0xdead,
            ..Regs::default()
        };
        regs.set_xmm_f32(1, 3.0);
        let bridge = HookBridge::V1Before(v1);
        unsafe { bridge_before(std::ptr::from_ref(&bridge) as usize, &raw mut regs) };
        assert_eq!(regs.rax, 42);

        let bridge = HookBridge::V2Ex {
            before: Some(ex_before),
            after: Some(ex_after),
        };
        let user = std::ptr::from_ref(&bridge) as usize;
        unsafe { bridge_before(user, &raw mut regs) };
        unsafe { bridge_after(user, &raw mut regs) };
        assert_eq!((regs.rax, regs.r11), (123, 0xdead));
    }

    #[test]
    fn compat_v2_and_wear_addon_bridge_into_native_runtime() {
        use std::sync::Mutex;

        static CAPTURED_ADDONS: Mutex<Vec<String>> = Mutex::new(Vec::new());

        unsafe extern "C" fn on_register_addon(_user: usize, _name: Utf8, payload: Utf8) {
            if let Some(s) = unsafe { payload.text(4096) } {
                CAPTURED_ADDONS.lock().unwrap().push(s.to_owned());
            }
        }

        unsafe extern "C" fn fake_vw_entry(
            host: *const HostApi,
            _callbacks: *mut ModCallbacks,
        ) -> bool {
            let api = unsafe { &*host };
            let _ = unsafe {
                (api.events.subscribe)(
                    api.events.ctx,
                    Utf8::new("villain_wear:register_addon"),
                    on_register_addon,
                    0,
                )
            };
            let _ = unsafe {
                (api.events.emit)(api.events.ctx, Utf8::new("villain_wear:ready"), Utf8::new(""), 0)
            };
            true
        }

        CAPTURED_ADDONS.lock().unwrap().clear();
        PAD_SEEN.store(0, Ordering::Relaxed);
        OVERLAY_SEEN.store(0, Ordering::Relaxed);
        SHUTDOWN_SEEN.store(0, Ordering::Relaxed);

        let tmp = tempfile::tempdir().unwrap();
        let mut env = super::super::InitEnv::new(
            tmp.path(),
            0x1_4000_0000,
            0x100_0000,
            0,
            super::super::HostServices::noop(),
            super::super::input::InputState::new(),
        );

        let addon_dir = tmp.path().join("NSFWear");
        std::fs::create_dir_all(&addon_dir).unwrap();
        let fps_lib = tmp.path().join("villain_fps.so");

        // Load compat mod BEFORE villain-wear so the ready-event re-emit path is exercised too.
        let m1 = env
            .init_with_compat(
                "villain_fps",
                tmp.path(),
                &fps_lib,
                Some(LegacyInit::V2(test_v2_entry)),
                Some(dummy_wear_addon),
                None,
            )
            .unwrap();
        let m2 = env
            .init_with_entry("villain-wear", &addon_dir, fake_vw_entry, None)
            .unwrap();

        let runtime = env
            .finish(Vec::new(), vec![m1, m2], Vec::new(), false, |_| Ok(()))
            .unwrap();

        let captured = CAPTURED_ADDONS.lock().unwrap().clone();
        assert!(
            !captured.is_empty(),
            "expected villain_wear:register_addon to be delivered during drain_init"
        );
        let parsed: serde_json::Value = serde_json::from_str(&captured[0]).unwrap();
        assert_eq!(
            parsed["init"].as_str(),
            Some(format!("{:#x}", dummy_wear_addon as *const () as usize).as_str())
        );

        let mut pad = Some(Pad {
            buttons: 0x01,
            ..Pad::default()
        });
        let consumed = runtime.process_gamepad_mut(0, &mut pad);
        assert_eq!(consumed, 0x20);
        assert_eq!(pad.unwrap().buttons, 0x11);
        assert_eq!(PAD_SEEN.load(Ordering::Relaxed), 1);
        assert!(runtime.has_overlay());

        runtime.shutdown(false);
        assert_eq!(SHUTDOWN_SEEN.load(Ordering::Relaxed), 1);
    }

    #[derive(Debug, PartialEq)]
    enum Op {
        Rect([f32; 4], [f32; 4]),
        Line([f32; 4]),
        Text(String, [f32; 2], f32),
        Clip([f32; 4]),
        Pop,
    }

    struct Recorder(std::sync::Mutex<Vec<Op>>);

    fn rec(ctx: usize) -> std::sync::MutexGuard<'static, Vec<Op>> {
        unsafe { &*(ctx as *const Recorder) }.0.lock().unwrap()
    }

    /// Records shapes and text; measures 10 pixels a character and 20 a line at scale 1.
    #[allow(clippy::too_many_arguments)]
    fn recording_overlay(recorder: &Recorder) -> Overlay {
        unsafe extern "C" fn rect(ctx: usize, x: f32, y: f32, w: f32, h: f32, r: f32, g: f32, b: f32, a: f32, _: f32) {
            rec(ctx).push(Op::Rect([x, y, w, h], [r, g, b, a]));
        }
        unsafe extern "C" fn line(ctx: usize, x: f32, y: f32, x2: f32, y2: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
            rec(ctx).push(Op::Line([x, y, x2, y2]));
        }
        unsafe extern "C" fn text(ctx: usize, x: f32, y: f32, s: Utf8, scale: f32, _: f32, _: f32, _: f32, _: f32, _: i32) {
            let s = unsafe { s.text(4096) }.unwrap().to_owned();
            rec(ctx).push(Op::Text(s, [x, y], scale));
        }
        unsafe extern "C" fn measure(_: usize, s: Utf8, scale: f32, w: *mut f32, h: *mut f32) {
            let chars = unsafe { s.text(4096) }.unwrap().chars().count() as f32;
            unsafe {
                if !w.is_null() {
                    *w = chars * 10.0 * scale;
                }
                if !h.is_null() {
                    *h = 20.0 * scale;
                }
            }
        }
        unsafe extern "C" fn clip(ctx: usize, x: f32, y: f32, w: f32, h: f32) {
            rec(ctx).push(Op::Clip([x, y, w, h]));
        }
        unsafe extern "C" fn pop(ctx: usize) {
            rec(ctx).push(Op::Pop);
        }
        unsafe extern "C" fn outline(_: usize, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
        unsafe extern "C" fn image(_: usize, _: Utf8, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) -> i32 {
            0
        }
        unsafe extern "C" fn canvas_create(_: usize, _: u32, _: u32) -> u32 {
            0
        }
        unsafe extern "C" fn canvas_update(_: usize, _: u32, _: *const u8, _: usize, _: u32) -> i32 {
            0
        }
        unsafe extern "C" fn canvas_draw(_: usize, _: u32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) -> i32 {
            0
        }
        unsafe extern "C" fn canvas_destroy(_: usize, _: u32) {}
        unsafe extern "C" fn image_release(_: usize, _: Utf8) -> i32 {
            0
        }
        unsafe extern "C" fn image_load_memory(_: usize, _: u64, _: *const u8, _: usize, _: *mut u32, _: *mut u32) -> i32 {
            0
        }
        unsafe extern "C" fn image_draw_memory(_: usize, _: u64, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: i32) -> i32 {
            0
        }
        unsafe extern "C" fn image_release_memory(_: usize, _: u64) -> i32 {
            0
        }
        unsafe extern "C" fn canvas_update_rect(_: usize, _: u32, _: u32, _: u32, _: u32, _: u32, _: *const u8, _: usize, _: u32) -> i32 {
            0
        }
        unsafe extern "C" fn circle(_: usize, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
        unsafe extern "C" fn triangle(_: usize, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
        unsafe extern "C" fn rect_gradient(_: usize, _: f32, _: f32, _: f32, _: f32, _: *const [f32; 4]) {}
        unsafe extern "C" fn draw_mesh(_: usize, _: u32, _: *const MeshVertex, _: usize, _: *const u32, _: usize) {}
        Overlay {
            size: size_of::<Overlay>() as u32,
            ctx: std::ptr::from_ref(recorder) as usize,
            width: 1920.0,
            height: 1080.0,
            rect,
            outline,
            line,
            text,
            measure,
            image,
            push_clip: clip,
            pop_clip: pop,
            canvas_create,
            canvas_update,
            canvas_draw,
            canvas_destroy,
            image_add: image,
            image_release,
            image_load_memory,
            image_draw_memory,
            image_release_memory,
            canvas_update_rect,
            canvas_draw_add: canvas_draw,
            circle,
            triangle,
            rect_gradient,
            draw_mesh,
        }
    }

    #[test]
    fn compat_v1_bridges_host_input_reload_and_panel() {
        use std::sync::Mutex;
        use std::time::Instant;

        static HOST: Mutex<Option<V2Host>> = Mutex::new(None);
        static KEYS: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
        static PADS: Mutex<Vec<(u32, f32)>> = Mutex::new(Vec::new());
        static WHEEL: AtomicUsize = AtomicUsize::new(0);
        static MEASURED: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn keys(down: *const u8, len: usize) {
            let down = unsafe { std::slice::from_raw_parts(down, len) };
            KEYS.lock().unwrap().push(down.to_vec());
        }
        extern "C" fn captures(vk: u8) -> bool {
            vk == 0x41
        }
        extern "C" fn pad(buttons: u32, left: f32, _right: f32) -> u32 {
            PADS.lock().unwrap().push((buttons, left));
            0x4
        }
        extern "C" fn wheel(notches: i32) -> bool {
            WHEEL.fetch_add(notches as usize, Ordering::Relaxed);
            true
        }
        extern "C" fn reload() {}
        fn say(c: &mut V1Canvas, s: &str, font: u8, width: i32, baseline: i32) -> i32 {
            let style = V1Text {
                x: 4,
                baseline,
                font,
                align: 0,
                colour: V1Colour(255, 255, 255, 255),
                width,
            };
            unsafe { (c.text)(c.context, s.as_ptr(), s.len(), style) }
        }
        extern "C" fn draw(c: &mut V1Canvas) {
            let measured = say(c, "Speed", 1, 0, 0);
            MEASURED.store(measured as usize, Ordering::Relaxed);
            unsafe { (c.rect)(c.context, 0, 0, measured, 2, V1Colour(255, 0, 0, 255)) };
            unsafe { (c.line)(c.context, 0, 10, 20, 10, 1, V1Colour(0, 255, 0, 255)) };
            let baseline = c.caps[2];
            say(c, "Heading", 2, -1, baseline);
            say(c, "A rather long label", 0, 60, 40);
        }
        unsafe extern "C" fn v1_entry(
            host: V2Host,
            ini: *const c_char,
            install: &mut V2Install,
            callbacks: &mut V2Callbacks,
        ) -> bool {
            assert_eq!((host.base, host.image_size), (0x1_4000_0000, 0x100_0000));
            let ini = unsafe { std::ffi::CStr::from_ptr(ini) }.to_str().unwrap();
            assert!(ini.ends_with("speedo.ini"), "unexpected ini path: {ini}");
            assert!(install.stage_ex.is_some());
            *HOST.lock().unwrap() = Some(host);
            callbacks.reload = Some(reload);
            callbacks.keys = Some(keys);
            callbacks.captures = Some(captures);
            callbacks.pad = Some(pad);
            callbacks.wheel = Some(wheel);
            true
        }

        let tmp = tempfile::tempdir().unwrap();
        let mut env = super::super::InitEnv::new(
            tmp.path(),
            0x1_4000_0000,
            0x100_0000,
            0,
            super::super::HostServices::noop(),
            super::super::input::InputState::new(),
        );
        let lib = tmp.path().join("speedo.so");
        let loaded = env
            .init_with_compat(
                "speedo",
                tmp.path(),
                &lib,
                Some(LegacyInit::V1(v1_entry)),
                None,
                None,
            )
            .unwrap();
        let compat = loaded._compat.as_ref().unwrap();
        let reloading = compat.state.reload_thread.lock().unwrap().is_some();
        assert!(reloading, "reload runs on its own thread");
        let runtime = env
            .finish(Vec::new(), vec![loaded], Vec::new(), false, |_| Ok(()))
            .unwrap();
        assert!(runtime.has_overlay());

        let now = Instant::now();
        runtime.process_keys(&[0x41], now, false);
        runtime.process_keys(&[0x41, 0x10], now, false);
        assert!(runtime.captures(0x41) && !runtime.captures(0x10));
        runtime.process_keys(&[], now, false);
        let held = [vec![0x41], vec![0x10, 0x41], vec![0x41], vec![]];
        assert_eq!(*KEYS.lock().unwrap(), held);

        let mut state = Some(Pad {
            buttons: 0x5,
            left_trigger: 0.5,
            ..Pad::default()
        });
        assert_eq!(runtime.process_gamepad_mut(0, &mut state), 0x4);
        assert_eq!(*PADS.lock().unwrap(), [(0x5, 0.5)]);
        assert!(runtime.process_mouse(0, (0, 0), 3));
        assert_eq!(WHEEL.load(Ordering::Relaxed), 3);

        let recorder = Recorder(Mutex::new(Vec::new()));
        let surface = recording_overlay(&recorder);
        runtime.render_overlay(&surface);
        assert!(recorder.0.lock().unwrap().is_empty(), "no panel yet");

        let host = HOST.lock().unwrap().unwrap();
        let panel = V1Panel {
            x: 1900,
            y: 10,
            width: 120,
            height: 50,
            ground: V1Colour(0, 0, 0, 255),
            draw,
        };
        unsafe { (host.show)(host.context, &panel) };
        runtime.render_overlay(&surface);
        // Kept on screen at 1920 - 120. Text tops are baselines less the ascent (0.78 of a line).
        assert_eq!(
            *recorder.0.lock().unwrap(),
            [
                Op::Rect([1800.0, 10.0, 120.0, 50.0], [0.0, 0.0, 0.0, 1.0]),
                Op::Clip([1800.0, 10.0, 120.0, 50.0]),
                Op::Rect([1800.0, 10.0, 50.0, 2.0], [1.0, 0.0, 0.0, 1.0]),
                Op::Line([1800.0, 20.0, 1820.0, 20.0]),
                Op::Text("Heading".into(), [1804.0, 10.0 + 28.0 - 31.0], 2.0),
                Op::Text("A r...".into(), [1804.0, 10.0 + 40.0 - 15.0], 0.94),
                Op::Pop,
            ]
        );
        assert_eq!(MEASURED.load(Ordering::Relaxed), 50);

        unsafe { (host.show)(host.context, std::ptr::null()) };
        recorder.0.lock().unwrap().clear();
        runtime.render_overlay(&surface);
        assert!(recorder.0.lock().unwrap().is_empty(), "None hides it");
        runtime.shutdown(false);
    }

    #[test]
    fn compat_v2_bridges_full_abi_2_6_session_fibers_draw2d_events_input_and_file_hooks() {
        use std::sync::atomic::AtomicU32;
        use std::time::Instant;

        static SAVED_SESSION: Mutex<Option<V2Session>> = Mutex::new(None);
        static FIBER_STEPS: AtomicU32 = AtomicU32::new(0);
        static EVENTS_SEEN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
        static BASIC_EDGES: Mutex<Vec<(u32, bool, u32)>> = Mutex::new(Vec::new());
        static EX_EDGES: Mutex<Vec<(u32, bool, bool, u32, u32)>> = Mutex::new(Vec::new());
        static FAREWELL_SEEN: AtomicU32 = AtomicU32::new(0);

        extern "C" fn v2_fiber(_user: usize) {
            let s = SAVED_SESSION.lock().unwrap().unwrap();
            let toast = "Hello from ABI 2.6 fiber";
            unsafe { (s.draw2d.notify)(s.draw2d.ctx, toast.as_ptr(), toast.len()) };
            unsafe { (s.draw2d.rect)(s.draw2d.ctx, 0.5, 0.25, 0.25, 0.5, 0xFF00_00FF) };
            let label = "Banner";
            unsafe {
                (s.draw2d.text)(
                    s.draw2d.ctx,
                    label.as_ptr(),
                    label.len(),
                    0.5,
                    0.5,
                    0.02,
                    0xFFFF_FFFF,
                    1,
                )
            };
            FIBER_STEPS.fetch_add(1, Ordering::Relaxed);
            assert!((s.fibers.wait)(0.0));
            unsafe { (s.draw2d_v25.line)(s.draw2d_v25.ctx, 0.0, 0.5, 1.0, 0.5, 0.01, 0x00FF_00FF) };
            FIBER_STEPS.fetch_add(1, Ordering::Relaxed);
        }

        unsafe extern "C" fn on_v2_event(
            _user: usize,
            name: *const u8,
            name_len: usize,
            payload: *const u8,
            payload_len: usize,
        ) {
            let n = std::str::from_utf8(unsafe { std::slice::from_raw_parts(name, name_len) })
                .unwrap()
                .to_owned();
            let p =
                std::str::from_utf8(unsafe { std::slice::from_raw_parts(payload, payload_len) })
                    .unwrap()
                    .to_owned();
            EVENTS_SEEN.lock().unwrap().push((n, p));
        }

        extern "C" fn on_basic_edge(_user: usize, vk: u32, down: bool, mods: u32) {
            BASIC_EDGES.lock().unwrap().push((vk, down, mods));
        }

        extern "C" fn on_ex_edge(
            _user: usize,
            vk: u32,
            down: bool,
            was_down: bool,
            repeats: u32,
            mods: u32,
        ) {
            EX_EDGES
                .lock()
                .unwrap()
                .push((vk, down, was_down, repeats, mods));
        }

        extern "C" fn on_farewell(_user: usize, _reason: u32) {
            FAREWELL_SEEN.fetch_add(1, Ordering::Relaxed);
        }

        unsafe extern "C" fn v26_entry(
            session: &V2Session,
            _ini: *const c_char,
            _install: &mut V2Install,
            _listeners: &mut V2Listeners,
        ) -> bool {
            assert_eq!(session.size, 848);
            assert_eq!((session.major, session.minor), (2, 6));
            assert!(!session.data_dir.is_null());
            let dir = unsafe { CStr::from_ptr(session.data_dir) }.to_str().unwrap();
            assert!(!dir.is_empty());

            *SAVED_SESSION.lock().unwrap() = Some(*session);

            let ev = "compat:ping";
            let h_ev = unsafe {
                (session.events.subscribe)(session.events.ctx, ev.as_ptr(), ev.len(), on_v2_event, 0)
            };
            assert_ne!(h_ev, 0);
            let body = "\"pong\"";
            assert!(unsafe {
                (session.events.emit)(
                    session.events.ctx,
                    ev.as_ptr(),
                    ev.len(),
                    body.as_ptr(),
                    body.len(),
                    0,
                )
            });

            let h_basic = unsafe {
                (session.input_ext.subscribe_key_edges)(session.input_ext.ctx, on_basic_edge, 0)
            };
            let h_ex = unsafe {
                (session.input_v25.subscribe_key_edges_ex)(session.input_v25.ctx, on_ex_edge, 0)
            };
            assert_ne!(h_basic, 0);
            assert_ne!(h_ex, 0);

            let watcher = FileWatcher::default();
            let h_watch = unsafe { (session.file_hooks.watch)(session.file_hooks.ctx, &watcher, 0) };
            assert_ne!(h_watch, 0);
            assert!((session.file_hooks.unwatch)(session.file_hooks.ctx, h_watch));

            let hay = [0x48u8, 0x8B, 0x05, 0xAA, 0xBB, 0xC3];
            let pat = "48 8B ? AA BB C3";
            let found = unsafe {
                (session.host_ext.find_pattern)(
                    hay.as_ptr() as usize,
                    hay.len(),
                    pat.as_ptr(),
                    pat.len(),
                )
            };
            assert_eq!(found, hay.as_ptr() as usize);
            assert!((session.host_ext.is_readable)(hay.as_ptr() as usize, hay.len()));

            let h_bye = (session.world_ext.register_farewell)(on_farewell, 0);
            assert_ne!(h_bye, 0);

            let fiber = unsafe { (session.fibers.spawn)(session.fibers.ctx, v2_fiber, 0) };
            fiber != 0
        }

        FIBER_STEPS.store(0, Ordering::Relaxed);
        EVENTS_SEEN.lock().unwrap().clear();
        BASIC_EDGES.lock().unwrap().clear();
        EX_EDGES.lock().unwrap().clear();
        FAREWELL_SEEN.store(0, Ordering::Relaxed);

        let tmp = tempfile::tempdir().unwrap();
        let mut env = super::super::InitEnv::new(
            tmp.path(),
            0x1_4000_0000,
            0x100_0000,
            0,
            super::super::HostServices::noop(),
            super::super::input::InputState::new(),
        );
        let lib = tmp.path().join("sdk_v26.so");
        let loaded = env
            .init_with_compat("sdk_v26", tmp.path(), &lib, Some(LegacyInit::V2(v26_entry)), None, None)
            .unwrap();
        let runtime = env
            .finish(Vec::new(), vec![loaded], Vec::new(), false, |_| Ok(()))
            .unwrap();

        assert_eq!(*EVENTS_SEEN.lock().unwrap(), [("compat:ping".into(), "\"pong\"".into())]);

        // Tick 1: fiber draws normalized rect + text, posts toast, yields via wait(0).
        runtime.run_tick(1, true);
        assert_eq!(FIBER_STEPS.load(Ordering::Relaxed), 1);
        assert!(runtime.toasts.has_active());

        let recorder = Recorder(Mutex::new(Vec::new()));
        let surface = recording_overlay(&recorder);
        runtime.render_overlay(&surface);
        let ops = recorder.0.lock().unwrap();
        assert!(
            ops.iter().any(|op| *op == Op::Rect([960.0, 270.0, 480.0, 540.0], [1.0, 0.0, 0.0, 1.0])),
            "normalized rect should scale onto 1920x1080 overlay: {ops:?}"
        );
        assert!(
            ops.iter().any(|op| matches!(op, Op::Text(t, pos, _) if t == "Banner" && *pos == [960.0, 540.0])),
            "normalized text should scale onto 1920x1080 overlay: {ops:?}"
        );
        drop(ops);

        // Tick 2: fiber resumes, draws normalized line, completes.
        runtime.run_tick(2, true);
        assert_eq!(FIBER_STEPS.load(Ordering::Relaxed), 2);
        recorder.0.lock().unwrap().clear();
        runtime.render_overlay(&surface);
        let ops = recorder.0.lock().unwrap();
        assert!(
            ops.iter().any(|op| *op == Op::Line([0.0, 540.0, 1920.0, 540.0])),
            "normalized v2.5 line should scale onto 1920x1080 overlay: {ops:?}"
        );
        drop(ops);

        // Tick 3: fiber finished, draw2d clears.
        runtime.run_tick(3, true);
        assert!(!runtime.loaded[0].ctx.draw2d.has_content());

        // Key edges: Shift+A maps to V2_MOD_SHIFT (bit 0), not V1 MOD_SHIFT (bit 1).
        let t0 = Instant::now();
        runtime.process_keys(&[0xA0, 0x41], t0, false);
        assert!(
            BASIC_EDGES.lock().unwrap().contains(&(0x41, true, V2_MOD_SHIFT)),
            "basic key edge should report V2_MOD_SHIFT: {:?}",
            *BASIC_EDGES.lock().unwrap()
        );
        assert!(
            EX_EDGES.lock().unwrap().contains(&(0x41, true, false, 0, V2_MOD_SHIFT)),
            "extended key edge should report initial press: {:?}",
            *EX_EDGES.lock().unwrap()
        );

        runtime.shutdown(false);
        assert_eq!(FAREWELL_SEEN.load(Ordering::Relaxed), 1);
    }
}
