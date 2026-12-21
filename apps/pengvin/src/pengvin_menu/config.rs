#![allow(unsafe_code)]

use pengvin_hle::modules::fidelityfx::models::Fsr4Model;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use pengvin_loader::frame_rate::Interval;
use pengvin_loader::graphics_settings::Graphics;
use pengvin_loader::resolution::Output;
use pengvin_gpu::settings::FrameStart;
use pengvin_gpu::external::dlss::{Active, Preset, Reconstruction};
use pengvin_probe::Mutex;
use crate::settings::FrameGeneration;
use crate::tree_lod;
pub use crate::tree_lod::scale as tree_lod_distance;

use super::gameplay_fov::{self, Cam};
use super::shared::{self, Rows};

pub(super) mod draft;

// Every row the page shows is a config.toml key: see `shared` and `settings::layout`.
/// The minimap zoom the title's own is: `display.minimap_zoom`'s default.
pub const DEFAULT_MINIMAP_ZOOM: i32 = 5;
pub const DEFAULT_FG_MODE: i32 = 0;           // Multiplier: index + 2, up to 6x
pub const DEFAULT_FG_BACKEND: i32 = 0;

pub const DEFAULT_TEXTURE_DETAIL: i32 = 0;    // 0=Full, 1=1 Level Down, 2=2 Levels Down
pub const DEFAULT_HDR_MODE: i32 = 0;          // 0=Auto, 1=Off, 2=On

// The sidebar icon's look: no row changes it.
pub const DEFAULT_SOLID_UNFOCUSED: bool = false;
pub const DEFAULT_STROKE_WIDTH: f32 = 3.0;
pub const DEFAULT_ICON_COLOR: i32 = 0;        // 0=White, 1=Vice Pink, 2=Cyan, 3=Gold
pub const DEFAULT_ICON_SIZE_PRESET: i32 = 1;  // 0=Compact, 1=Standard, 2=Large
pub const DEFAULT_ICON_OPACITY: f32 = 1.0;

/// The ends of the Level of Detail and Grass Detail Distance rows, and their step.
pub const LOD_RANGE: (f32, f32) = (0.25, 3.0);
pub const GRASS_RANGE: (f32, f32) = (0.25, 2.0);
pub const DETAIL_STEP: f32 = 0.05;
/// The ends of the Motion Blur Strength row, and its step.
pub const BLUR_SCALE_RANGE: (f32, f32) = (0.0, 2.0);
pub const BLUR_SCALE_STEP: f32 = 0.25;

static CONFIG_DIRTY: AtomicBool = AtomicBool::new(false);

pub fn mark_dirty() {
    CONFIG_DIRTY.store(true, Ordering::Release);
}

pub fn save_if_dirty() -> bool {
    if CONFIG_DIRTY.swap(false, Ordering::AcqRel) {
        return save_or_retry();
    }
    flush_hud_press()
}

/// [`save`], marked dirty again when it fails: what failed stays queued, and the next save, or the one at exit,
/// tries it again.
pub fn save_or_retry() -> bool {
    let saved = save();
    if !saved {
        mark_dirty();
    }
    saved
}

// The shared settings, seeded from the resolved config by `seed`.
static WINDOW_MODE: AtomicI32 = AtomicI32::new(0);
static ASPECT_RATIO: AtomicI32 = AtomicI32::new(0);
enum OutputEdit {
    Unchanged,
    Pick(Option<Output>),
}

struct OutputChoice {
    confirmed: Option<Output>,
    edit: OutputEdit,
    prior_aspect: Option<i32>,
    reset_aspect: bool,
}

impl OutputChoice {
    fn selected(&self) -> Option<Output> {
        match self.edit {
            OutputEdit::Unchanged => self.confirmed,
            OutputEdit::Pick(value) => value.or(inherited_settings().display.output),
        }
    }

    fn needs_confirm(&self, live: (u32, u32)) -> bool {
        let selected = self.selected();
        selected != self.confirmed && live != (0, 0) && output_pixels(selected, live) != live
    }
}

static OUTPUT: Mutex<OutputChoice> = Mutex::new(OutputChoice { confirmed: None, edit: OutputEdit::Unchanged, prior_aspect: None, reset_aspect: false });
/// The frame rate cap the page holds: the slider's, or config.toml's until the slider is moved.
static FRAME_RATE: Mutex<Interval> = Mutex::new(Interval::Ms(10.0));
static VSYNC_ENABLED: AtomicBool = AtomicBool::new(false);
pub const GAMMA: u32 = 1;
pub const TAA: u32 = 2;
pub const BLUR: u32 = 4;
pub const BLUR_SCALE: u32 = 8;
/// The title's lodScale: the Level of Detail row, `graphics.lod_scale`.
pub const LOD: u32 = 16;
/// The title's small-object size: the Small Objects row.
pub const SMALL_OBJECTS: u32 = 32;
/// The title's global illumination, which follows ray-traced lighting.
pub const GI: u32 = 64;
/// The title's grassLod: the Grass Detail Distance row, `graphics.grass_lod`.
pub const GRASS: u32 = 128;
/// The fields the engine writes over what the title holds: what config.toml sets at launch, and each row changed.
static OVERRIDES: AtomicU32 = AtomicU32::new(0);
/// The fields changed on the page this run.
static PICKED: AtomicU32 = AtomicU32::new(0);

pub fn overrides() -> u32 {
    OVERRIDES.load(Ordering::Acquire)
}

fn change(field: u32) {
    PICKED.fetch_or(field, Ordering::Release);
    OVERRIDES.fetch_or(field, Ordering::Release);
    super::engine::mark_engine_dirty(field);
}

/// The title's gamma, 0 to 30: `display.gamma`'s, or the title's own once the engine has read it.
static GAMMA_BITS: AtomicU32 = AtomicU32::new(0x4170_0000);

/// The FOV rows (`gameplay_fov::Cam` order): horizontal degrees at 16:9, 0 = the title's own FOV.
static FOV_DEGREES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static HUD_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static MINIMAP_ZOOM: AtomicI32 = AtomicI32::new(DEFAULT_MINIMAP_ZOOM);
/// `input.mouse_sensitivity` and `input.mouse_aim_sensitivity`, in that order; 1.0 each by default.
static SENSITIVITY_BITS: [AtomicU32; 2] = [const { AtomicU32::new(0x3f80_0000) }; 2];
const SENSITIVITY_KEYS: [&str; 2] = ["input.mouse_sensitivity", "input.mouse_aim_sensitivity"];
/// The pause menu's sensitivity sliders: 5% to 300% in 1% steps.
pub const SENSITIVITY_RANGE: (f32, f32) = (0.05, 3.0);
pub const SENSITIVITY_STEP: f32 = 0.01;

static UPSCALER_BACKEND: AtomicI32 = AtomicI32::new(6);
static UPSCALER_QUALITY: AtomicI32 = AtomicI32::new(2);
static FSR4_MODEL: AtomicI32 = AtomicI32::new(0);
static DLSS_MODEL: OnceLock<Mutex<(Preset, Reconstruction)>> = OnceLock::new();
static FG_MODE: AtomicI32 = AtomicI32::new(DEFAULT_FG_MODE);
static FG_BACKEND: AtomicI32 = AtomicI32::new(DEFAULT_FG_BACKEND);
static FRAME_START: AtomicI32 = AtomicI32::new(1);
static DEPTH_OF_FIELD: AtomicBool = AtomicBool::new(true);
static ADVANCED_GRAPHICS: AtomicBool = AtomicBool::new(false);

/// The title's anti-aliasing, 0 Off, 1 TAA, 2 TAA 2: `display.anti_aliasing`'s, or the title's own once read.
static TAA_MODE: AtomicI32 = AtomicI32::new(2);
static MOTION_BLUR: AtomicBool = AtomicBool::new(true);
static MOTION_BLUR_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static LOD_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static GRASS_LOD_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static TEXTURE_DETAIL: AtomicI32 = AtomicI32::new(DEFAULT_TEXTURE_DETAIL);
/// `display.ray_tracing` as `RayTracing::ALL`'s index, and the Custom parts in `Part::ALL`'s order.
static RAY_TRACING: AtomicI32 = AtomicI32::new(0);
static RAY_TRACED: [AtomicBool; 3] = [AtomicBool::new(true), AtomicBool::new(true), AtomicBool::new(true)];
/// The Small Objects row: an index into `SmallObjects::ALL`.
static SMALL_OBJECTS_ROW: AtomicI32 = AtomicI32::new(0);
static HDR_MODE: AtomicI32 = AtomicI32::new(DEFAULT_HDR_MODE);

static VERBOSE_LOGGING: AtomicBool = AtomicBool::new(false);

/// The pause menu's own file from before every row was a config.toml key: a run moves what it holds into
/// config.toml (`ini_move`).
pub const INI: &str = "pengvin-menu.ini";

pub(super) fn entries(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|raw| {
        let line = raw
            .split('#').next().unwrap_or("")
            .split("//").next().unwrap_or("")
            .split(';').next().unwrap_or("")
            .trim();
        let (k, v) = line.split_once('=')?;
        Some((k.trim(), v.trim()))
    })
}

// Frame rate and VSync picked in the menu this run. Until one is, the title runs at the config's, as it booted.
static PICKED_FRAME_RATE: AtomicBool = AtomicBool::new(false);
static PICKED_VSYNC: AtomicBool = AtomicBool::new(false);

pub fn picked_frame_rate() -> bool { PICKED_FRAME_RATE.load(Ordering::Acquire) }
pub fn picked_vsync() -> bool { PICKED_VSYNC.load(Ordering::Acquire) }

#[derive(Debug, Clone, Copy, PartialEq)]
struct Applied {
    window: i32,
    interval: Interval,
    vsync: bool,
}

static BOOT_APPLIED: OnceLock<Applied> = OnceLock::new();

/// What runs once the page's picks are applied: a picked "title timing", an unpicked key or the boot cap's own row
/// (a written 16.667 is 1000/60) keeps the boot pacing.
fn applied(boot: Applied, window: i32, interval: Option<Interval>, vsync: Option<bool>) -> Applied {
    Applied {
        window,
        interval: match interval {
            Some(Interval::Ms(ms)) if !shared::same_interval(Interval::Ms(ms), boot.interval) => Interval::Ms(ms),
            _ => boot.interval,
        },
        vsync: vsync.unwrap_or(boot.vsync),
    }
}

fn different_upscaler(backend: i32, quality: i32, model: i32, preset: i32) -> bool {
    let display = &crate::settings::get().display;
    let initial = shared::backend_of(display.upscaler) as i32;
    let changed = |(b, q)| b != initial || (b != super::gpu_caps::UpscalerBackend::Native as i32 && q != shared::quality_index(display.upscaler_quality));
    let other_network = backend == super::gpu_caps::UpscalerBackend::Fsr4 as i32 && model != display.fsr4_model.row();
    let other_preset = backend == super::gpu_caps::UpscalerBackend::Dlss as i32 && preset != dlss_index(display);
    changed((backend, quality)) || other_network || other_preset || super::ultrawide::running_upscaler().is_some_and(changed)
}

fn different_pacing(window: i32, interval: Interval, vsync: bool, start: i32) -> bool {
    BOOT_APPLIED.get().is_some_and(|&boot| {
        let initial = available_frame_start(shared::frame_start_index(crate::settings::get().display.frame_start));
        start != initial || applied(boot, window, Some(interval), Some(vsync)) != boot
    })
}

fn graphics_changed(detail: i32, mode: i32, parts: [bool; 3], small: i32) -> bool {
    let display = &crate::settings::get().display;
    let mode = crate::settings::RayTracing::ALL[mode as usize];
    live_output() != super::engine::boot_output_size()
        || output_unconfirmed()
        || detail != i32::from(display.texture_detail.drop())
        || small != small_objects_row(display.small_objects)
        || (display.load_ray_tracing && (mode != display.ray_tracing
            || crate::settings::parts_off(mode, parts) != display.ray_tracing_parts_off()))
}

/// Changes to the shared settings not yet written to config.toml: a value, or None to remove the key.
struct Pending {
    changes: BTreeMap<&'static str, Option<toml::Value>>,
    hud_press: bool,
}

static PENDING: Mutex<Pending> = Mutex::new(Pending { changes: BTreeMap::new(), hud_press: false });

struct Labelled<T> {
    rows: Rows<T>,
    /// Each row's label as the stepper shows it, NUL-ended.
    labels: Vec<&'static [u8]>,
}

impl<T> Labelled<T> {
    fn new(rows: Rows<T>) -> Self {
        let labels = rows
            .labels
            .iter()
            .map(|label| &*Box::leak(format!("{label}\0").into_bytes().into_boxed_slice()))
            .collect();
        Self { rows, labels }
    }
}

/// The output rows of each Aspect Ratio row, made the first time that aspect is picked.
static OUTPUT_ROWS: [OnceLock<Labelled<Option<Output>>>; ASPECTS.len()] = [const { OnceLock::new() }; ASPECTS.len()];

/// The width over height the output rows are at: the Aspect Ratio row's, and the monitor's on Auto.
fn output_aspect(aspect_row: i32) -> f32 {
    aspect_ratio_value(aspect_row).unwrap_or_else(|| {
        let (w, h) = pengvin_win32::window::screen_size().unwrap_or((1920, 1080));
        w as f32 / h.max(1) as f32
    })
}

fn output_rows_at(aspect_row: i32) -> &'static Labelled<Option<Output>> {
    let configs = [crate::settings::get().display.output, inherited_settings().display.output];
    OUTPUT_ROWS[aspect_row.clamp(0, LAST_ASPECT) as usize].get_or_init(|| Labelled::new(shared::output_rows(output_aspect(aspect_row), &configs)))
}

fn output_rows() -> &'static Labelled<Option<Output>> {
    output_rows_at(aspect_ratio())
}

static SEEDED: std::sync::Once = std::sync::Once::new();

/// The shared settings as the run resolved them, once.
pub(super) fn seed() {
    SEEDED.call_once(|| {
        let settings = crate::settings::get();
        let display = &settings.display;
        seed_picture(settings);
        WINDOW_MODE.store(i32::from(!display.fullscreen), Ordering::SeqCst);
        OUTPUT.lock().unwrap_or_else(|e| e.into_inner()).confirmed = display.output;
        store_frame_rate(display.frame_interval);
        VSYNC_ENABLED.store(display.vsync, Ordering::SeqCst);
        UPSCALER_BACKEND.store(shared::backend_of(display.upscaler) as i32, Ordering::SeqCst);
        UPSCALER_QUALITY.store(shared::quality_index(display.upscaler_quality), Ordering::SeqCst);
        seed_generation(display);
        HDR_MODE.store(shared::hdr_mode_of(display.hdr), Ordering::SeqCst);
        FRAME_START.store(shared::frame_start_index(display.frame_start), Ordering::SeqCst);
        crate::vignette::set(display.vignette);
        apply_colour_filter(display.colour_filter);
        DEPTH_OF_FIELD.store(display.depth_of_field, Ordering::SeqCst);
        ADVANCED_GRAPHICS.store(display.advanced_graphics, Ordering::SeqCst);
        let boot = Applied {
            window: window_mode(),
            interval: display.frame_interval,
            vsync: display.vsync,
        };
        let _ = BOOT_APPLIED.set(boot);
        seed_graphics(display);
    });
}

pub(super) fn seed_graphics(display: &crate::settings::Display) {
    TEXTURE_DETAIL.store(i32::from(display.texture_detail.drop()), Ordering::SeqCst);
    FSR4_MODEL.store(display.fsr4_model.row(), Ordering::SeqCst);
    store_ray_tracing(display);
    SMALL_OBJECTS_ROW.store(small_objects_row(display.small_objects), Ordering::SeqCst);
}

/// The [graphics] values a run starts with: what config.toml sets, else what its preset gives.
fn graphics_of(settings: &crate::settings::Settings) -> Graphics {
    let preset = Graphics::preset_values(settings.graphics.preset);
    let own = &settings.graphics;
    Graphics {
        lod_scale: own.lod_scale.or(preset.lod_scale),
        grass_lod: own.grass_lod.or(preset.grass_lod),
        motion_blur: own.motion_blur.or(preset.motion_blur),
        motion_blur_scale: own.motion_blur_scale.or(preset.motion_blur_scale),
        ..Graphics::default()
    }
}

/// The rows past the shared ones, as config.toml gives them; a key it leaves unset keeps the title's own.
fn seed_picture(settings: &crate::settings::Settings) {
    let display = &settings.display;
    let mut fields = 0;
    if let Some(gamma) = display.gamma {
        GAMMA_BITS.store((gamma.title() as f32).to_bits(), Ordering::SeqCst);
        fields |= GAMMA;
    }
    if let Some(aa) = display.anti_aliasing {
        TAA_MODE.store(aa as i32, Ordering::SeqCst);
        fields |= TAA;
    }
    let graphics = graphics_of(settings);
    LOD_SCALE_BITS.store(graphics.lod_scale.unwrap_or(1.0).to_bits(), Ordering::SeqCst);
    GRASS_LOD_BITS.store(graphics.grass_lod.unwrap_or(1.0).to_bits(), Ordering::SeqCst);
    MOTION_BLUR.store(graphics.motion_blur.unwrap_or(true), Ordering::SeqCst);
    MOTION_BLUR_SCALE_BITS.store(graphics.motion_blur_scale.unwrap_or(1.0).to_bits(), Ordering::SeqCst);
    // The title's parser keeps lodScale and grassLod at 1.0 at most: the engine writes what config.toml asks.
    if settings.graphics.lod_scale.is_some() {
        fields |= LOD;
    }
    if settings.graphics.grass_lod.is_some() {
        fields |= GRASS;
    }
    for cam in Cam::ALL {
        FOV_DEGREES[cam as usize].store(fov_of(display, cam).map_or(0, crate::settings::Fov::get), Ordering::SeqCst);
    }
    HUD_SCALE_BITS.store(display.hud_scale.get().to_bits(), Ordering::SeqCst);
    for (bits, value) in SENSITIVITY_BITS.iter().zip([settings.input.mouse_sensitivity, settings.input.mouse_aim_sensitivity]) {
        bits.store(value.get().to_bits(), Ordering::SeqCst);
    }
    MINIMAP_ZOOM.store(display.minimap_zoom.get(), Ordering::SeqCst);
    tree_lod::set(display.tree_lod_distance.get() as f32);
    ASPECT_RATIO.store(display.aspect_ratio.row(), Ordering::SeqCst);
    VERBOSE_LOGGING.store(settings.dev.menu_verbose, Ordering::SeqCst);
    OVERRIDES.fetch_or(fields, Ordering::Release);
}

/// What the engine read the title holding at boot, for the rows config.toml leaves to the title.
pub(super) fn title_picture(gamma: u32, taa: u32) {
    if overrides() & GAMMA == 0 {
        GAMMA_BITS.store((gamma.min(30) as f32).to_bits(), Ordering::SeqCst);
    }
    if overrides() & TAA == 0 {
        TAA_MODE.store(taa.min(2) as i32, Ordering::SeqCst);
    }
}

// What a reset goes back to: the value the next launch gets once the page takes its key out.
pub(super) fn inherited_gamma() -> f32 {
    inherited_settings().display.gamma.map_or_else(super::engine::boot_gamma, |gamma| gamma.title() as f32)
}
pub(super) fn inherited_taa() -> i32 {
    inherited_settings().display.anti_aliasing.map_or_else(super::engine::boot_taa, |aa| aa as i32)
}
pub(super) fn inherited_lod() -> f32 { graphics_of(inherited_settings()).lod_scale.unwrap_or(1.0) }
pub(super) fn inherited_grass() -> f32 { graphics_of(inherited_settings()).grass_lod.unwrap_or(1.0) }
pub(super) fn inherited_blur() -> bool { graphics_of(inherited_settings()).motion_blur.unwrap_or(true) }
pub(super) fn inherited_blur_scale() -> f32 { graphics_of(inherited_settings()).motion_blur_scale.unwrap_or(1.0) }
pub(super) fn inherited_fov(cam: Cam) -> i32 {
    fov_of(&inherited_settings().display, cam).map_or(0, crate::settings::Fov::get) as i32
}

fn fov_of(display: &crate::settings::Display, cam: Cam) -> Option<crate::settings::Fov> {
    match cam {
        Cam::ThirdFoot => display.fov_third_person_foot,
        Cam::ThirdVehicle => display.fov_third_person_vehicle,
        Cam::FirstFoot => display.fov_first_person_foot,
        Cam::FirstVehicle => display.fov_first_person_vehicle,
    }
}

/// Whether a `--set` gave `key` for this run: it wins over config.toml on the next launch too.
pub fn pinned(key: &str) -> bool {
    crate::settings::written().is_some_and(|written| written.pinned.iter().any(|pinned| pinned == key))
}

/// Writes `value` (None removes the key) to config.toml when the menu next saves.
pub(super) fn queue<T: serde::Serialize>(key: &'static str, value: Option<T>) {
    queue_change(key, value, false);
}

fn queue_change<T: serde::Serialize>(key: &'static str, value: Option<T>, hud_press: bool) {
    let value = value.and_then(|value| pengvin_core::config::shown(&value));
    if pinned(key) {
        super::log(&format!("config: {key} is saved to config.toml, but this run's --set gives it and wins on the next launch too"));
    }
    if let Ok(mut pending) = PENDING.lock() {
        pending.changes.insert(key, value);
        if key == shared::PERF_HUD {
            pending.hud_press = hud_press;
        }
    }
}

/// The shared settings the next launch gets once the menu removes a key: the file's top part when the run reads a
/// profile (only the profile's part loses the key), the config's defaults otherwise.
/// Read once, when the rows are built: the rows and every reset then agree on it, even if the file changes
/// during the run.
fn inherited() -> crate::settings::Display {
    inherited_settings().display.clone()
}

pub(super) fn inherited_settings() -> &'static crate::settings::Settings {
    static INHERITED: OnceLock<crate::settings::Settings> = OnceLock::new();
    INHERITED.get_or_init(|| inherited_from(crate::settings::written()))
}

fn inherited_from(written: Option<&crate::settings::Written>) -> crate::settings::Settings {
    let top = written
        .filter(|written| written.profile.is_some())
        .and_then(|written| crate::settings::resolve(Some(&written.file), None, &[]).ok());
    let (mut settings, origins) = top.map(|r| (r.settings, r.origins)).unwrap_or_default();
    settings.apply_gpu_defaults(&origins, crate::settings::selected_gpu());
    settings
}

pub fn window_mode() -> i32 {
    pengvin_win32::window::fullscreen().map_or_else(|| WINDOW_MODE.load(Ordering::Relaxed).clamp(0, 1), |on| i32::from(!on))
}
pub fn set_window_mode(v: i32) {
    let c = v.clamp(0, 1);
    WINDOW_MODE.store(c, Ordering::SeqCst);
    queue(shared::FULLSCREEN, Some(c != super::display::MODE_WINDOWED));
    super::display::apply_live(c);
}

pub const ASPECTS: &[(&str, Option<f32>)] = &[
    ("Match monitor", None),
    ("16:9", Some(16.0 / 9.0)),
    ("16:10", Some(16.0 / 10.0)),
    ("21:9", Some(21.0 / 9.0)),
    ("32:9", Some(32.0 / 9.0)),
    ("4:3", Some(4.0 / 3.0)),
    ("3:2", Some(3.0 / 2.0)),
];
pub const LAST_ASPECT: i32 = ASPECTS.len() as i32 - 1;

pub fn aspect_ratio() -> i32 { ASPECT_RATIO.load(Ordering::Relaxed) }
pub fn set_aspect_ratio(v: i32) {
    edit_aspect_ratio(v, false);
}

fn edit_aspect_ratio(v: i32, reset: bool) {
    let aspect = v.clamp(0, LAST_ASPECT);
    let mut output = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    let old = ASPECT_RATIO.swap(aspect, Ordering::SeqCst);
    output.reset_aspect = reset;
    if old == aspect {
        return;
    }
    output.prior_aspect.get_or_insert(old);
    let target = output_aspect(aspect);
    if let Some(Output::Size(w, h)) = output.selected()
        && w as f32 / h as f32 != target
        && let Some(moved) = shared::nearest_size(h, target)
        && moved != Output::Size(w, h)
    {
        output.edit = OutputEdit::Pick(Some(moved));
    }
}
pub fn aspect_ratio_name(v: i32) -> &'static str {
    ASPECTS.get(v as usize).unwrap_or(&ASPECTS[0]).0
}
pub fn aspect_ratio_value(v: i32) -> Option<f32> {
    ASPECTS.get(v as usize)?.1
}

pub fn output_res_preset() -> i32 {
    let selected = OUTPUT.lock().unwrap_or_else(|e| e.into_inner()).selected();
    shared::output_index(&output_rows().rows, selected) as i32
}
pub fn output_res_last() -> i32 { output_rows().rows.last() }
pub fn output_res_name(v: i32) -> &'static str { output_rows().rows.labels.get(v as usize).map_or("", String::as_str) }
pub fn output_res_label(v: i32) -> Option<&'static [u8]> { output_rows().labels.get(usize::try_from(v).ok()?).copied() }
/// The output size of row `v`: None is the title's own choice.
pub fn output_res_value(v: i32) -> Option<Output> { output_rows().rows.value(v) }
pub fn set_output_res_preset(v: i32) {
    let value = output_res_value(v.clamp(0, output_res_last()));
    OUTPUT.lock().unwrap_or_else(|e| e.into_inner()).edit = OutputEdit::Pick(value);
}

static LIVE_OUTPUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn output_applied(w: u32, h: u32) {
    LIVE_OUTPUT.store(u64::from(w) << 32 | u64::from(h), Ordering::Release);
}

pub(super) fn live_output() -> (u32, u32) {
    match LIVE_OUTPUT.load(Ordering::Acquire) {
        0 => super::engine::boot_output_size(),
        packed => ((packed >> 32) as u32, packed as u32),
    }
}

fn output_pixels(value: Option<Output>, live: (u32, u32)) -> (u32, u32) {
    super::menu_output(value, aspect_ratio_value(aspect_ratio())).unwrap_or(live)
}

pub fn output_unconfirmed() -> bool {
    OUTPUT.lock().unwrap_or_else(|e| e.into_inner()).needs_confirm(live_output())
}

pub fn picked_output_changes_live() -> bool {
    let value = OUTPUT.lock().unwrap_or_else(|e| e.into_inner()).selected();
    let live = live_output();
    let (w, h) = output_pixels(value, live);
    (w, h) == live || super::output_changes_live(w, h)
}

pub fn finish_output(confirmed: bool) {
    let live = live_output();
    let mut output = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    let needs_confirm = output.needs_confirm(live);
    let selected = output.selected();
    let edit = std::mem::replace(&mut output.edit, OutputEdit::Unchanged);
    let reset = std::mem::take(&mut output.reset_aspect);
    let prior = output.prior_aspect.take();
    if needs_confirm && !confirmed {
        if let Some(old) = prior {
            ASPECT_RATIO.store(old, Ordering::SeqCst);
        }
        return;
    }
    if reset || prior.is_some_and(|old| old != aspect_ratio()) {
        queue(shared::ASPECT_RATIO, (!reset).then(|| crate::settings::AspectRatio::ALL[aspect_ratio() as usize]));
        mark_dirty();
    }
    let OutputEdit::Pick(value) = edit else { return };
    output.confirmed = selected;
    drop(output);
    queue(shared::OUTPUT, value);
    mark_dirty();
    let (w, h) = output_pixels(selected, live);
    if needs_confirm && super::output_changes_live(w, h) {
        super::engine::request_output(w, h);
        super::display::apply_live(window_mode());
    }
}

fn store_frame_rate(interval: Interval) {
    if let Ok(mut held) = FRAME_RATE.lock() {
        *held = interval;
    }
}

pub fn frame_rate_interval() -> Interval { FRAME_RATE.lock().map_or(Interval::Ms(0.0), |held| *held) }
pub fn frame_rate_name() -> String { shared::rate_name(frame_rate_interval()) }
fn set_frame_rate_interval(picked: Interval) {
    store_frame_rate(picked);
    PICKED_FRAME_RATE.store(true, Ordering::Release);
    let written = match picked {
        Interval::Ms(ms) => Interval::Ms(shared::written_ms(ms)),
        title => title,
    };
    queue(shared::FRAME_INTERVAL, Some(written));
}

pub fn vsync_enabled() -> bool { VSYNC_ENABLED.load(Ordering::Relaxed) }
pub fn set_vsync_enabled(v: bool) {
    VSYNC_ENABLED.store(v, Ordering::SeqCst);
    PICKED_VSYNC.store(true, Ordering::Release);
    queue(shared::VSYNC, Some(v));
}

pub fn frame_generation() -> bool { pengvin_gpu::frame_generation_running() }

pub fn gamma() -> f32 { f32::from_bits(GAMMA_BITS.load(Ordering::Relaxed)).clamp(0.0, 30.0) }
pub fn set_gamma(v: f32) {
    let v = v.round().clamp(0.0, 30.0);
    GAMMA_BITS.store(v.to_bits(), Ordering::SeqCst);
    change(GAMMA);
    queue(shared::GAMMA, crate::settings::Gamma::new(v as u32).ok());
}
fn reset_gamma() {
    // Unset, the title's own: what it held at boot, which the engine writes back.
    GAMMA_BITS.store(inherited_gamma().to_bits(), Ordering::SeqCst);
    change(GAMMA);
    queue::<bool>(shared::GAMMA, None);
}

/// The FOV row of `cam`: horizontal degrees at 16:9, 0 = "Game default" (nothing written).
pub fn fov_degrees(cam: Cam) -> u32 { FOV_DEGREES[cam as usize].load(Ordering::Relaxed) }
fn set_fov_degrees(cam: Cam, deg: u32) {
    let deg = gameplay_fov::snap_degrees(deg);
    FOV_DEGREES[cam as usize].store(deg, Ordering::SeqCst);
    gameplay_fov::note_changed(cam, deg);
    queue(shared::FOV[cam as usize], crate::settings::Fov::new(deg).ok());
}
pub fn fov_third_foot() -> i32 { fov_degrees(Cam::ThirdFoot) as i32 }
pub fn set_fov_third_foot(v: i32) { set_fov_degrees(Cam::ThirdFoot, v.max(0) as u32) }
pub fn fov_third_vehicle() -> i32 { fov_degrees(Cam::ThirdVehicle) as i32 }
pub fn set_fov_third_vehicle(v: i32) { set_fov_degrees(Cam::ThirdVehicle, v.max(0) as u32) }
pub fn fov_first_foot() -> i32 { fov_degrees(Cam::FirstFoot) as i32 }
pub fn set_fov_first_foot(v: i32) { set_fov_degrees(Cam::FirstFoot, v.max(0) as u32) }
pub fn fov_first_vehicle() -> i32 { fov_degrees(Cam::FirstVehicle) as i32 }
pub fn set_fov_first_vehicle(v: i32) { set_fov_degrees(Cam::FirstVehicle, v.max(0) as u32) }

pub fn hud_scale() -> f32 { f32::from_bits(HUD_SCALE_BITS.load(Ordering::Relaxed)).clamp(0.8, 1.5) }
pub fn set_hud_scale(v: f32) {
    let snapped = ((v * 20.0).round() / 20.0).clamp(0.8, 1.5);
    HUD_SCALE_BITS.store(snapped.to_bits(), Ordering::SeqCst);
    if !super::boot_state().is_some_and(|st| st.use_vi_ultrawide) {
        super::ultrawide::apply_hud_scale(snapped);
    }
    queue(shared::HUD_SCALE, crate::settings::HudScale::new(snapped).ok());
}

pub fn minimap_zoom() -> i32 { MINIMAP_ZOOM.load(Ordering::Relaxed) }
pub fn set_minimap_zoom(level: i32) {
    let level = level.clamp(1, 10);
    MINIMAP_ZOOM.store(level, Ordering::Relaxed);
    queue(shared::MINIMAP_ZOOM, crate::settings::MinimapZoom::new(level).ok());
}

pub fn upscaler_backend() -> i32 { UPSCALER_BACKEND.load(Ordering::Relaxed).clamp(0, 6) }
pub fn set_upscaler_backend(v: i32) {
    let c = v.clamp(0, 6);
    let b = super::gpu_caps::UpscalerBackend::from_i32(c);
    if !super::gpu_caps::backend_verdict(b).supported {
        super::log(&format!(
            "config: ignoring unsupported upscaler backend {} ({})",
            b.name(),
            super::gpu_caps::backend_verdict(b).reason
        ));
        return;
    }
    UPSCALER_BACKEND.store(c, Ordering::SeqCst);
    queue(shared::UPSCALER, Some(shared::upscaler_of(b)));
    if !supports_generation(c) {
        set_frame_gen_backend(0);
    }
}

fn quality_limit(backend: i32) -> i32 {
    if backend == super::gpu_caps::UpscalerBackend::BuiltIn as i32 { 4 } else { 5 }
}

pub fn upscaler_quality() -> i32 { UPSCALER_QUALITY.load(Ordering::Relaxed).clamp(0, quality_limit(upscaler_backend())) }
pub fn set_upscaler_quality(v: i32) {
    let c = v.clamp(0, quality_limit(upscaler_backend()));
    UPSCALER_QUALITY.store(c, Ordering::SeqCst);
    queue(shared::UPSCALER_QUALITY, Some(shared::quality_of(c)));
}
/// Clamped `<= 1.0` so the game never renders above output resolution.
pub fn upscaler_quality_scale(v: i32) -> f32 {
    match v {
        0 => 1.0,
        1 => 1.0 / 1.3,
        2 => 2.0 / 3.0,
        3 => 1.0 / 1.7,
        4 => 0.5,
        _ => 1.0 / 3.0,
    }
}
pub fn upscaler_quality_name(v: i32) -> &'static str {
    quality_name(upscaler_backend(), v)
}

pub fn quality_name(backend: i32, v: i32) -> &'static str {
    let upscaler = shared::upscaler_of(super::gpu_caps::UpscalerBackend::from_i32(backend));
    shared::quality_of(v).label(upscaler)
}

fn dlss_rows() -> &'static Labelled<Active> {
    static ROWS: OnceLock<Labelled<Active>> = OnceLock::new();
    ROWS.get_or_init(|| {
        let settings = crate::settings::get();
        let mut values = crate::setup::dlss_models(settings);
        values.sort_by_key(|model| model.ray());
        if values.is_empty() {
            values.push(settings.display.dlss_preset.active());
        }
        let labels = values.iter().map(|p| p.name().trim_start_matches("DLSS ").to_owned()).collect();
        Labelled::new(Rows { values, labels })
    })
}

fn dlss_model() -> &'static Mutex<(Preset, Reconstruction)> {
    DLSS_MODEL.get_or_init(|| {
        let display = &crate::settings::get().display;
        Mutex::new((display.dlss_preset, display.ray_reconstruction))
    })
}

pub fn dlss_selection() -> (Preset, Reconstruction) {
    *dlss_model().lock().unwrap_or_else(|e| e.into_inner())
}

fn model_index(sr: Preset, rr: Reconstruction) -> i32 {
    let active = rr.active().unwrap_or_else(|| sr.active());
    dlss_rows().rows.index(active, |a, b| a == b) as i32
}

fn dlss_index(display: &crate::settings::Display) -> i32 {
    model_index(display.dlss_preset, display.ray_reconstruction)
}

pub fn dlss_preset() -> i32 {
    let (sr, rr) = dlss_selection();
    model_index(sr, rr)
}

pub fn dlss_last() -> i32 { dlss_rows().rows.last() }
pub fn dlss_label(v: i32) -> Option<&'static [u8]> { dlss_rows().labels.get(v as usize).copied() }
pub fn dlss_preset_name(v: i32) -> &'static str { dlss_rows().rows.value(v).name() }

pub fn set_dlss_preset(v: i32) {
    let selected = dlss_rows().rows.value(v);
    let (sr, rr) = selected.selection(dlss_selection().0);
    *dlss_model().lock().unwrap_or_else(|e| e.into_inner()) = (sr, rr);
    if !selected.ray() {
        queue(shared::DLSS_PRESET, Some(sr));
    }
    queue(shared::RECONSTRUCTION, Some(rr));
}

fn reset_dlss_preset() {
    let display = inherited();
    let sr = display.dlss_preset;
    let rr = display.ray_reconstruction;
    if dlss_rows().rows.values.contains(&sr.active()) && rr.active().is_none_or(|p| dlss_rows().rows.values.contains(&p)) {
        *dlss_model().lock().unwrap_or_else(|e| e.into_inner()) = (sr, rr);
    }
    queue::<bool>(shared::DLSS_PRESET, None);
    queue::<bool>(shared::RECONSTRUCTION, None);
}

pub fn fsr_sharpness() -> f32 { pengvin_hle::modules::fidelityfx::sharpness().get() }
pub fn set_fsr_sharpness(v: f32) {
    let strength = pengvin_hle::settings::FsrSharpness::new(((v * 20.0).round() / 20.0).clamp(0.0, 1.0)).unwrap_or_default();
    pengvin_hle::modules::fidelityfx::set_sharpness(strength);
    queue(shared::FSR_SHARPNESS, Some(to_step(strength.get())));
}

fn reset_fsr_sharpness() {
    pengvin_hle::modules::fidelityfx::set_sharpness(inherited_settings().display.fsr_sharpness);
    queue::<bool>(shared::FSR_SHARPNESS, None);
}

fn generation_backend(mode: pengvin_gpu::vk::dlssg::Mode, amd: bool) -> i32 {
    use pengvin_gpu::vk::dlssg::Mode;
    match mode {
        Mode::Off => shared::fg_backend_of(if amd { FrameGeneration::Fsr } else { FrameGeneration::Off }),
        Mode::Lite => 2,
        Mode::Full => 3,
        Mode::Xefg => 4,
        Mode::Apex => 5,
        Mode::Fsr => 1,
    }
}

fn configured_generation(display: &crate::settings::Display) -> i32 {
    shared::fg_backend_of(display.frame_generation)
}

fn seed_generation(display: &crate::settings::Display) {
    let backend = configured_generation(display);
    FG_BACKEND.store(backend, Ordering::SeqCst);
    FG_MODE.store(display.frame_generation_frames.get() as i32 - 2, Ordering::SeqCst);
}

pub fn generation_note(selected: i32, multiplier: i32) -> Option<String> {
    let (backend, shown) = match pengvin_gpu::vk::dlssg::current() {
        Some((mode, shown)) => (generation_backend(mode, false), shown),
        None if frame_generation() => (1, 2),
        None => (0, 0),
    };
    if backend == selected && (backend < 2 || shown == multiplier as usize + 2) {
        return None;
    }
    let name = frame_gen_backend_name(backend);
    let current = if backend == 0 { name.to_owned() } else { format!("{name} {shown}x") };
    Some(format!("Current: {current}."))
}

fn apply_generation() {
    use pengvin_gpu::vk::dlssg::{self, Mode, Shown};
    let backend = frame_gen_backend();
    let mode = match backend {
        2 => Mode::Lite,
        3 => Mode::Full,
        4 => Mode::Xefg,
        5 => Mode::Apex,
        _ => Mode::Off,
    };
    if let Ok(shown) = Shown::new(frame_gen_mode() as u32 + 2) {
        dlssg::switch(mode, shown, backend == 1);
    }
}

fn selected_multiplier() -> i32 { FG_MODE.load(Ordering::Relaxed).clamp(0, 4) }
pub fn frame_gen_mode() -> i32 {
    if !variable_multiplier(frame_gen_backend()) { 0 } else { selected_multiplier() }
}
pub fn set_frame_gen_mode(v: i32) {
    if !variable_multiplier(frame_gen_backend()) { return; }
    let index = v.clamp(0, 4);
    FG_MODE.store(index, Ordering::SeqCst);
    queue(shared::MULTIPLIER, Some(index + 2));
}
pub fn frame_gen_mode_name(v: i32) -> &'static str {
    match v { 1 => "3x", 2 => "4x", 3 => "5x", 4 => "6x", _ => "2x" }
}

/// The backend takes a multiplier: DLSS-G, XeFG, Apex, and AMD's with the FSR multi-frame generation shim.
pub fn variable_multiplier(backend: i32) -> bool { draft::multiplier_top(backend) != 0 }
pub fn frame_gen_backend() -> i32 { FG_BACKEND.load(Ordering::Relaxed).clamp(0, 5) }
fn supports_generation(backend: i32) -> bool {
    use super::gpu_caps::UpscalerBackend;
    !matches!(UpscalerBackend::from_i32(backend), UpscalerBackend::Native | UpscalerBackend::BuiltIn)
}

pub fn set_frame_gen_backend(v: i32) {
    let v = if supports_generation(upscaler_backend()) { v.clamp(0, 5) } else { 0 };
    FG_BACKEND.store(v, Ordering::SeqCst);
    queue(shared::FRAME_GENERATION, Some(shared::frame_generation_of(v)));
}
pub fn frame_gen_backend_name(v: i32) -> &'static str {
    match v { 1 => "FSR", 2 => "DLSS Lite", 3 => "DLSS Full", 4 => "XeFG", 5 => "Apex NR", _ => "Off" }
}

fn available_frame_start(row: i32) -> i32 {
    if row > frame_start_last() { shared::frame_start_index(FrameStart::PresentTimed) } else { row.max(0) }
}
pub fn frame_start() -> i32 { available_frame_start(FRAME_START.load(Ordering::Relaxed)) }
/// The row's last choice: AMD Anti-Lag 2 only on a card that offers it.
pub fn frame_start_last() -> i32 { shared::frame_start_last(pengvin_gpu::anti_lag_offered()) }
/// Saved to config.toml and applied from the title's next frame on.
pub fn set_frame_start(v: i32) {
    let c = available_frame_start(v);
    FRAME_START.store(c, Ordering::SeqCst);
    let start = shared::frame_start_of(c);
    queue(shared::FRAME_START, Some(start));
    pengvin_gpu::pacing::set_live_frame_start(start);
}
pub fn frame_start_name(v: i32) -> &'static str {
    match shared::frame_start_of(v) {
        FrameStart::Off => "Off",
        FrameStart::PresentTimed => "Present-Timed",
        FrameStart::GpuTimed => "GPU-Timed",
        FrameStart::GpuWait => "GPU Wait",
        FrameStart::AntiLag => "AMD Anti-Lag 2",
    }
}

pub fn perf_hud() -> i32 { shared::perf_hud_index(pengvin_core::hud::level()) }
pub fn set_perf_hud(v: i32) {
    let level = shared::perf_hud_of(v);
    // A benchmark flight holds the HUD at Ultra and puts the player's level back after; a pick then isn't saved.
    if pengvin_core::hud::set(level) {
        queue(shared::PERF_HUD, Some(level));
    }
}
pub fn perf_hud_name(v: i32) -> String {
    use pengvin_core::config::Setting;
    let pengvin_core::config::Shape::Choice { options, .. } = pengvin_core::hud::Level::shape() else { return String::new() };
    options
        .get(usize::try_from(v).unwrap_or(0))
        .map_or_else(String::new, |choice| choice.label.to_string())
}
/// F3 stepped the HUD to `level`: saved to config.toml about a second after the last press, off the input thread.
pub fn perf_hud_pressed(level: pengvin_core::hud::Level) {
    queue_change(shared::PERF_HUD, Some(level), true);
    save_soon();
}

pub(crate) fn flush_hud_press() -> bool {
    let Ok(mut pending) = PENDING.lock() else { return false };
    if !pending.hud_press {
        return false;
    }
    let key = shared::PERF_HUD;
    let Some(level) = pending.changes.get(key) else { return false };
    let Some(run) = crate::settings::written() else { return false };
    if let Err(error) = crate::settings::try_write(&run.file, run.profile.as_deref(), key, level.as_ref()) {
        super::log(&format!("config: could not save {key}: {error}"));
        return false;
    }
    pending.changes.remove(key);
    pending.hud_press = false;
    true
}

fn save_soon() {
    static ASK: OnceLock<Option<std::sync::mpsc::Sender<()>>> = OnceLock::new();
    let ask = ASK.get_or_init(|| {
        let (ask, asked) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("pengvin-hud-save".into())
            .spawn(move || {
                while asked.recv().is_ok() {
                    while asked.recv_timeout(std::time::Duration::from_secs(1)).is_ok() {}
                    flush_hud_press();
                }
            })
            .inspect_err(|error| super::log(&format!("config: no thread to save the HUD level: {error}")))
            .ok()
            .map(|_| ask)
    });
    if let Some(ask) = ask {
        let _ = ask.send(());
    }
}

fn set_look(change: impl FnOnce(&mut pengvin_gpu::hud::Look)) -> pengvin_gpu::hud::Look {
    let mut look = pengvin_gpu::hud::look();
    change(&mut look);
    pengvin_gpu::hud::set_look(look);
    pengvin_gpu::hud::look()
}

pub fn perf_hud_corner() -> i32 { shared::perf_hud_corner_index(pengvin_gpu::hud::look().corner) }
pub fn set_perf_hud_corner(v: i32) {
    let corner = shared::perf_hud_corner_of(v);
    set_look(|look| look.corner = corner);
    queue(shared::PERF_HUD_CORNER, Some(corner));
}
pub fn perf_hud_corner_name(v: i32) -> String {
    use pengvin_core::config::Setting;
    let pengvin_core::config::Shape::Choice { options, .. } = pengvin_core::hud::Corner::shape() else { return String::new() };
    options
        .get(usize::try_from(v).unwrap_or(0))
        .map_or_else(String::new, |choice| choice.label.to_string())
}

pub fn perf_hud_scale() -> f32 { pengvin_gpu::hud::look().scale }
pub fn set_perf_hud_scale(v: f32) {
    let look = set_look(|look| look.scale = v);
    queue(shared::PERF_HUD_SCALE, Some(to_step(look.scale)));
}

/// What the overlay is drawn at: config.toml's opacity, or the level's own without one.
pub fn perf_hud_alpha() -> f32 {
    pengvin_gpu::hud::drawn_alpha(pengvin_gpu::hud::look().alpha, pengvin_core::hud::level())
}
pub fn set_perf_hud_alpha(v: f32) {
    let look = set_look(|look| look.alpha = Some(v));
    queue(shared::PERF_HUD_ALPHA, look.alpha.map(to_step));
}

pub fn perf_hud_background() -> f32 { pengvin_gpu::hud::look().background }
pub fn set_perf_hud_background(v: f32) {
    let look = set_look(|look| look.background = v);
    queue(shared::PERF_HUD_BACKGROUND, Some(to_step(look.background)));
}

/// A slider value as config.toml shows it: 0.6, not the f32's 0.6000000238418579. Every slider steps by 0.05 or 0.1.
fn to_step(v: f32) -> f64 { (f64::from(v) * 100.0).round() / 100.0 }

pub fn vignette() -> bool { crate::vignette::enabled() }
pub fn set_vignette(v: bool) {
    crate::vignette::set(v);
    queue(shared::VIGNETTE, Some(v));
}

/// The Colour Filter takes the title's warm yellow-green tint out of the scene (SDR output only).
pub fn colour_filter() -> bool { pengvin_gpu::vk::compose::grade::enabled() }
pub fn set_colour_filter(v: bool) {
    apply_colour_filter(v);
    queue(shared::COLOUR_FILTER, Some(v));
}

pub(crate) fn apply_colour_filter(on: bool) {
    pengvin_gpu::vk::compose::grade::set(on);
}

/// The Refresh-Slot Pacing row, `display.refresh_slots`: live, the pacer reads it at its next frame.
pub fn refresh_slots() -> bool { pengvin_gpu::vk::dlssg::refresh_slots() }
pub fn set_refresh_slots(v: bool) {
    pengvin_gpu::vk::dlssg::set_refresh_slots(v);
    queue(shared::REFRESH_SLOTS, Some(v));
}

pub fn heat_haze() -> bool { crate::heat_haze::enabled() }
pub fn set_heat_haze(v: bool) {
    crate::heat_haze::set(v);
    queue(shared::HEAT_HAZE, Some(v));
}

pub fn depth_of_field() -> bool { DEPTH_OF_FIELD.load(Ordering::Relaxed) }
pub fn set_depth_of_field(v: bool) {
    DEPTH_OF_FIELD.store(v, Ordering::SeqCst);
    queue(shared::DEPTH_OF_FIELD, Some(v));
}

pub fn adaptive_triggers() -> bool { pengvin_loader::pad_effects::adaptive_triggers() }
pub fn set_adaptive_triggers(v: bool) {
    pengvin_loader::pad_effects::set_adaptive_triggers(v);
    queue(shared::ADAPTIVE_TRIGGERS, Some(v));
}

pub fn trigger_strength() -> f32 { pengvin_loader::pad_effects::trigger_strength().get() }
pub fn set_trigger_strength(v: f32) {
    if let Ok(level) = pengvin_loader::pad_effects::TriggerStrength::new((v * 20.0).round() / 20.0) {
        pengvin_loader::pad_effects::set_trigger_strength(level);
        queue(shared::TRIGGER_STRENGTH, Some(level));
    }
}

pub fn rumble_strength() -> f32 { pengvin_hle::modules::rumble_strength().get() }
pub fn set_rumble_strength(v: f32) {
    if let Ok(level) = pengvin_hle::settings::RumbleStrength::new((v * 20.0).round() / 20.0) {
        pengvin_hle::modules::set_rumble_strength(level);
        queue(shared::RUMBLE_STRENGTH, Some(level));
    }
}

pub fn haptics_strength() -> f32 { pengvin_loader::haptics::haptics_strength().get() }
pub fn set_haptics_strength(v: f32) {
    if let Ok(level) = pengvin_loader::haptics::HapticsStrength::new((v * 20.0).round() / 20.0) {
        pengvin_loader::haptics::set_haptics_strength(level);
        queue(shared::HAPTICS_STRENGTH, Some(level));
    }
}

pub fn light_bar_color() -> i32 {
    pengvin_loader::pad_effects::light_bar_color() as i32
}

pub fn set_light_bar_color(row: i32) {
    if let Some(&value) = pengvin_loader::pad_effects::LightBarColor::ALL.get(row as usize) {
        pengvin_loader::pad_effects::set_light_bar_color(value);
        queue(shared::LIGHT_BAR_COLOR, Some(value));
    }
}

fn reset_light_bar_color() {
    pengvin_loader::pad_effects::set_light_bar_color(inherited_settings().input.light_bar_color);
    queue::<pengvin_loader::pad_effects::LightBarColor>(shared::LIGHT_BAR_COLOR, None);
}

pub fn light_bar_level() -> i32 {
    pengvin_loader::pad_effects::light_bar_level() as i32
}

pub fn set_light_bar_level(row: i32) {
    if let Some(&value) = pengvin_loader::pad_effects::LightBarLevel::ALL.get(row as usize) {
        pengvin_loader::pad_effects::set_light_bar_level(value);
        queue(shared::LIGHT_BAR_LEVEL, Some(value));
    }
}

fn reset_light_bar_level() {
    pengvin_loader::pad_effects::set_light_bar_level(inherited_settings().input.light_bar_level);
    queue::<pengvin_loader::pad_effects::LightBarLevel>(shared::LIGHT_BAR_LEVEL, None);
}

pub fn light_bar_brightness() -> f32 { pengvin_loader::pad_effects::light_bar_brightness().get() }
fn slider_brightness(v: f32) -> Result<pengvin_loader::pad_effects::LightBarBrightness, String> {
    pengvin_loader::pad_effects::LightBarBrightness::new((v * 20.0).round() / 20.0)
}

pub fn set_light_bar_brightness(v: f32) {
    if let Ok(level) = slider_brightness(v) {
        pengvin_loader::pad_effects::set_light_bar_brightness(level);
        queue(shared::LIGHT_BAR_BRIGHTNESS, Some(level));
    }
}

pub fn controller_speaker() -> bool { pengvin_loader::haptics::controller_speaker() }
pub fn set_controller_speaker(v: bool) {
    pengvin_loader::haptics::set_controller_speaker(v);
    queue(shared::CONTROLLER_SPEAKER, Some(v));
}

pub fn taa_mode() -> i32 { TAA_MODE.load(Ordering::Relaxed).clamp(0, 2) }

/// The mode the title is given. An upscaler replaces the title's TAA, but with TAA off the title freezes the noise
/// its cutouts (fences, leaves) are drawn with, and no upscaler can average still noise into an edge.
pub fn title_taa_mode() -> i32 {
    let running = super::ultrawide::running_upscaler().map_or_else(upscaler_backend, |(backend, _)| backend);
    title_taa(taa_mode(), running)
}

pub(super) fn title_taa(mode: i32, backend: i32) -> i32 {
    if mode == 0 && backend != super::gpu_caps::UpscalerBackend::Native as i32 { 1 } else { mode }
}
pub fn set_taa_mode(v: i32) {
    let v = v.clamp(0, 2);
    TAA_MODE.store(v, Ordering::SeqCst);
    change(TAA);
    queue(shared::ANTI_ALIASING, Some(crate::settings::AntiAliasing::ALL[v as usize]));
}
fn reset_taa_mode() {
    TAA_MODE.store(inherited_taa(), Ordering::SeqCst);
    change(TAA);
    queue::<bool>(shared::ANTI_ALIASING, None);
}
pub fn taa_mode_name(v: i32) -> &'static str {
    match v { 0 => "Off", 1 => "TAA", _ => "TAA 2" }
}

// Motion blur, its strength, Level of Detail and Grass Detail Distance: `graphics.*` keys the page changes live.
pub fn motion_blur() -> bool { MOTION_BLUR.load(Ordering::Relaxed) }
pub fn set_motion_blur(v: bool) {
    MOTION_BLUR.store(v, Ordering::SeqCst);
    change(BLUR);
    queue(shared::MOTION_BLUR, Some(v));
}
fn reset_motion_blur() {
    MOTION_BLUR.store(inherited_blur(), Ordering::SeqCst);
    change(BLUR);
    queue::<bool>(shared::MOTION_BLUR, None);
}

/// `v` on a row's steps, inside its ends.
pub fn snap(v: f32, (low, high): (f32, f32), step: f32) -> f32 {
    ((v.clamp(low, high) / step).round() * step * 1000.0).round() / 1000.0
}

/// The value `key` is written as: the f32 the row holds, as its shortest decimal.
fn written(v: f32) -> f64 {
    v.to_string().parse().unwrap_or(f64::from(v))
}

/// The title's `lodScale`: how far out objects keep their detailed models. The title's parser allows 1.0 at most;
/// PengVIn writes the launch value into its settings from the streaming tick (`mips::lod_scale`), and a change
/// through `SettingsManager::set`.
pub fn set_tree_lod_distance(value: f32) {
    tree_lod::set(value);
    queue(shared::TREE_LOD, Some(tree_lod::scale() as i32));
}

fn reset_tree_lod_distance() {
    tree_lod::set(inherited_settings().display.tree_lod_distance.get() as f32);
    queue::<i32>(shared::TREE_LOD, None);
}

pub fn lod_scale() -> f32 { f32::from_bits(LOD_SCALE_BITS.load(Ordering::Relaxed)) }
pub fn set_lod_scale(v: f32) {
    if !v.is_finite() { return; }
    let v = snap(v, LOD_RANGE, DETAIL_STEP);
    LOD_SCALE_BITS.store(v.to_bits(), Ordering::SeqCst);
    change(LOD);
    queue(shared::LOD_SCALE, Some(written(v)));
}
fn reset_lod_scale() {
    LOD_SCALE_BITS.store(inherited_lod().to_bits(), Ordering::SeqCst);
    change(LOD);
    queue::<bool>(shared::LOD_SCALE, None);
}

/// Whether Level of Detail was changed in the menu this run: from then on `SettingsManager::set` carries it, and
/// the streaming tick no longer writes the launch value.
pub fn picked_lod_scale() -> bool { PICKED.load(Ordering::Relaxed) & LOD != 0 }

/// The title's `grassLod`: how far grass keeps its detail.
pub fn grass_lod() -> f32 { f32::from_bits(GRASS_LOD_BITS.load(Ordering::Relaxed)) }
pub fn set_grass_lod(v: f32) {
    if !v.is_finite() { return; }
    let v = snap(v, GRASS_RANGE, DETAIL_STEP);
    GRASS_LOD_BITS.store(v.to_bits(), Ordering::SeqCst);
    change(GRASS);
    queue(shared::GRASS_LOD, Some(written(v)));
}
fn reset_grass_lod() {
    GRASS_LOD_BITS.store(inherited_grass().to_bits(), Ordering::SeqCst);
    change(GRASS);
    queue::<bool>(shared::GRASS_LOD, None);
}

pub fn motion_blur_scale() -> f32 { f32::from_bits(MOTION_BLUR_SCALE_BITS.load(Ordering::Relaxed)) }
pub fn set_motion_blur_scale(v: f32) {
    if !v.is_finite() { return; }
    let v = snap(v, BLUR_SCALE_RANGE, BLUR_SCALE_STEP);
    MOTION_BLUR_SCALE_BITS.store(v.to_bits(), Ordering::SeqCst);
    change(BLUR_SCALE);
    queue(shared::MOTION_BLUR_SCALE, Some(written(v)));
}
fn reset_motion_blur_scale() {
    MOTION_BLUR_SCALE_BITS.store(inherited_blur_scale().to_bits(), Ordering::SeqCst);
    change(BLUR_SCALE);
    queue::<bool>(shared::MOTION_BLUR_SCALE, None);
}

fn reset_fov(cam: Cam) {
    let deg = inherited_fov(cam) as u32;
    FOV_DEGREES[cam as usize].store(deg, Ordering::SeqCst);
    gameplay_fov::note_changed(cam, deg);
    queue::<bool>(shared::FOV[cam as usize], None);
}

/// Sensitivity `which` (0 the camera's, 1 aiming's) as its slider holds it.
pub fn sensitivity(which: usize) -> f32 {
    f32::from_bits(SENSITIVITY_BITS[which].load(Ordering::Relaxed))
}
/// On the slider's 1% grid; written to config.toml for the next launch.
pub fn set_sensitivity(which: usize, v: f32) {
    let snapped = sensitivity_step(v);
    SENSITIVITY_BITS[which].store(snapped.to_bits(), Ordering::SeqCst);
    queue(SENSITIVITY_KEYS[which], pengvin_hle::settings::Sensitivity::new(snapped).ok());
}
/// `v` on the sliders' 1% grid, inside their range.
fn sensitivity_step(v: f32) -> f32 {
    let (low, high) = SENSITIVITY_RANGE;
    ((v * 100.0).round() / 100.0).clamp(low, high)
}
pub fn mouse_sensitivity() -> f32 { sensitivity(0) }
pub fn set_mouse_sensitivity(v: f32) { set_sensitivity(0, v) }
pub fn aim_sensitivity() -> f32 { sensitivity(1) }
pub fn set_aim_sensitivity(v: f32) { set_sensitivity(1, v) }
fn reset_sensitivity(which: usize) {
    let input = &inherited_settings().input;
    let value = [input.mouse_sensitivity, input.mouse_aim_sensitivity][which];
    SENSITIVITY_BITS[which].store(value.get().to_bits(), Ordering::SeqCst);
    queue::<bool>(SENSITIVITY_KEYS[which], None);
}

fn reset_hud_scale() {
    set_hud_scale(inherited_settings().display.hud_scale.get());
    queue::<bool>(shared::HUD_SCALE, None);
}

fn reset_minimap_zoom() {
    set_minimap_zoom(inherited_settings().display.minimap_zoom.get());
    queue::<bool>(shared::MINIMAP_ZOOM, None);
}

fn reset_aspect_ratio() {
    edit_aspect_ratio(inherited_settings().display.aspect_ratio.row(), true);
}

/// The FSR 4 Model row (`Fsr4Model::ALL`).
pub fn fsr4_model() -> i32 { FSR4_MODEL.load(Ordering::Relaxed).clamp(0, Fsr4Model::ALL.len() as i32 - 1) }
/// Applies live: FSR 4 is made again with the chosen network at its next upscaling.
pub fn set_fsr4_model(v: i32) {
    let model = Fsr4Model::ALL[v.clamp(0, Fsr4Model::ALL.len() as i32 - 1) as usize];
    FSR4_MODEL.store(model.row(), Ordering::SeqCst);
    pengvin_hle::modules::fidelityfx::models::choose(model);
    queue(shared::FSR4_MODEL, Some(model));
}

pub fn texture_detail() -> i32 { TEXTURE_DETAIL.load(Ordering::Relaxed).clamp(0, 2) }
/// Applies live: the title's next texture requests ask for that many fewer top levels.
pub fn set_texture_detail(v: i32) {
    let v = v.clamp(0, 2);
    TEXTURE_DETAIL.store(v, Ordering::SeqCst);
    let detail = crate::settings::TextureDetail::ALL[v as usize];
    crate::mips::set_texture_detail(detail.drop());
    queue(shared::TEXTURE_DETAIL, Some(detail));
}

/// The Ray Tracing row: 0 On, 1 Off, 2 Custom (`RayTracing::ALL`).
pub fn ray_tracing() -> i32 { RAY_TRACING.load(Ordering::Relaxed).clamp(0, 2) }
pub fn ray_tracing_mode() -> crate::settings::RayTracing { crate::settings::RayTracing::ALL[ray_tracing() as usize] }
/// Applies live: Off empties the next TLAS; a part off in Custom misses from the next dispatch.
pub fn set_ray_tracing(v: i32) {
    RAY_TRACING.store(v.clamp(0, 2), Ordering::SeqCst);
    queue(shared::RAY_TRACING, Some(ray_tracing_mode()));
}

/// A Custom part's row, in `Part::ALL`'s order.
pub fn ray_traced(part: usize) -> bool { RAY_TRACED[part].load(Ordering::Relaxed) }
pub fn set_ray_traced(part: usize, on: bool) {
    RAY_TRACED[part].store(on, Ordering::SeqCst);
    queue(shared::RAY_TRACED[part], Some(on));
}

fn ray_mode_row(display: &crate::settings::Display) -> i32 {
    crate::settings::RayTracing::ALL.iter().position(|m| *m == display.ray_tracing).unwrap_or(0) as i32
}

fn store_ray_tracing(display: &crate::settings::Display) {
    RAY_TRACING.store(ray_mode_row(display), Ordering::SeqCst);
    let on = [display.ray_traced_reflections, display.ray_traced_lighting, display.ray_traced_shadows];
    for (part, on) in RAY_TRACED.iter().zip(on) {
        part.store(on, Ordering::SeqCst);
    }
}

/// The Small Objects row: an index into `SmallObjects::ALL`.
pub fn small_objects() -> i32 { SMALL_OBJECTS_ROW.load(Ordering::Relaxed).clamp(0, small_objects_last()) }
pub fn small_objects_last() -> i32 { crate::settings::SmallObjects::ALL.len() as i32 - 1 }
/// Applies live: the title's settings get the multiplied value at the next flush.
pub fn set_small_objects(v: i32) {
    SMALL_OBJECTS_ROW.store(v.clamp(0, small_objects_last()), Ordering::SeqCst);
    super::engine::mark_engine_dirty(SMALL_OBJECTS);
    queue(shared::SMALL_OBJECTS, Some(crate::settings::SmallObjects::ALL[small_objects() as usize]));
}
/// What the title's own small-object size is multiplied by.
pub fn small_objects_scale() -> f32 {
    crate::settings::SmallObjects::ALL[small_objects() as usize].scale()
}

fn small_objects_row(small: crate::settings::SmallObjects) -> i32 {
    crate::settings::SmallObjects::ALL.iter().position(|x| *x == small).unwrap_or(0) as i32
}

fn reset_small_objects() {
    SMALL_OBJECTS_ROW.store(small_objects_row(inherited_settings().display.small_objects), Ordering::SeqCst);
    super::engine::mark_engine_dirty(SMALL_OBJECTS);
    queue::<bool>(shared::SMALL_OBJECTS, None);
}

fn apply_ray_tracing() {
    let mode = ray_tracing_mode();
    pengvin_gpu::host_rt::set_ray_tracing(mode != crate::settings::RayTracing::Off);
    pengvin_gpu::hud::set_ray_tracing(mode.shown([0, 1, 2].map(ray_traced)));
    pengvin_gpu::host_rt::parts::set_parts_off(crate::settings::parts_off(mode, [0, 1, 2].map(ray_traced)));
    super::engine::mark_engine_dirty(GI);
}

/// Whether the title's own global illumination goes off: with ray tracing Off, or Custom with Lighting off. Its
/// rays missing alone is not enough: a miss reads the sky, which lights the scene all the same.
pub fn title_gi_off() -> bool {
    !pengvin_gpu::host_rt::ray_tracing_loaded() || gi_off(ray_tracing_mode(), ray_traced(1))
}

fn gi_off(mode: crate::settings::RayTracing, lighting: bool) -> bool {
    use crate::settings::RayTracing;
    match mode {
        RayTracing::Off => true,
        RayTracing::Custom => !lighting,
        RayTracing::On => false,
    }
}

pub fn hdr_mode() -> i32 { HDR_MODE.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_hdr_mode(v: i32) {
    let v = v.clamp(0, 2);
    HDR_MODE.store(v, Ordering::SeqCst);
    queue(shared::HDR, shared::hdr_of(v));
}

pub fn verbose_logging() -> bool { VERBOSE_LOGGING.load(Ordering::Relaxed) }
pub fn set_verbose_logging(v: bool) {
    VERBOSE_LOGGING.store(v, Ordering::SeqCst);
    queue(shared::MENU_VERBOSE, Some(v));
}
fn reset_verbose_logging() {
    VERBOSE_LOGGING.store(inherited_settings().dev.menu_verbose, Ordering::SeqCst);
    queue::<bool>(shared::MENU_VERBOSE, None);
}

pub fn solid_unfocused_icon() -> bool { DEFAULT_SOLID_UNFOCUSED }
pub fn icon_stroke_width() -> f32 { DEFAULT_STROKE_WIDTH }
pub fn icon_color() -> i32 { DEFAULT_ICON_COLOR }
pub fn icon_color_rgb(idx: i32) -> u32 {
    match idx { 1 => 0x00FF_5CA8, 2 => 0x0038_E8FF, 3 => 0x00FF_D15C, _ => 0x00FF_FFFF }
}
pub fn icon_size_preset() -> i32 { DEFAULT_ICON_SIZE_PRESET }
pub fn icon_size_scale(idx: i32) -> f32 {
    match idx { 0 => 0.80, 2 => 1.20, _ => 1.00 }
}
pub fn icon_opacity() -> f32 { DEFAULT_ICON_OPACITY }


pub(super) fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// The upscaler `backend` runs as on this GPU: itself when the GPU can run it, FSR 3.1 for FSR 4 where only
/// that runs (FidelityFX falls back the same way), and Off otherwise.
pub fn on_this_gpu(backend: i32) -> i32 {
    fallback(backend, &super::gpu_caps::supported_upscalers())
}

fn fallback(backend: i32, supported: &[super::gpu_caps::UpscalerBackend]) -> i32 {
    use super::gpu_caps::UpscalerBackend;
    let wanted = UpscalerBackend::from_i32(backend);
    if supported.contains(&wanted) {
        backend
    } else if wanted == UpscalerBackend::Fsr4 && supported.contains(&UpscalerBackend::Fsr3) {
        UpscalerBackend::Fsr3 as i32
    } else {
        UpscalerBackend::Native as i32
    }
}

pub fn reconcile_with_gpu_caps() {
    UPSCALER_BACKEND.store(on_this_gpu(upscaler_backend()), Ordering::SeqCst);
    if !super::gpu_caps::supported_fg_backends().contains(&frame_gen_backend()) {
        FG_BACKEND.store(0, Ordering::SeqCst);
    }
}

/// The page's values as the run's config.toml gives them.
pub fn load() {
    seed();
    super::log(&format!("config: read config.toml -> {}", summary()));
}

pub fn save() -> bool {
    write_back()
}

/// What [`apply_ini_move`] does to a pause-menu ini from before, worked out without writing anything.
pub struct IniMove {
    pub ini: PathBuf,
    text: String,
    /// The profile whose part the keys go to; None for the file's top.
    pub profile: Option<String>,
    /// The keys config.toml gets, with their values.
    pub moved: Vec<(&'static str, toml::Value)>,
    /// The ini's keys left out because config.toml already sets them, with the ini's values.
    pub kept: Vec<(&'static str, toml::Value)>,
}

impl IniMove {
    /// The move in one line, as `pengvin run --dry-run` and the run note it.
    pub fn note(&self) -> String {
        let part = self.profile.as_deref().map_or_else(String::new, |profile| format!(" [profile.{profile}]"));
        let listed = |keys: &[(&str, toml::Value)]| keys.iter().map(|(key, value)| format!("{key} = {value}")).collect::<Vec<_>>().join(", ");
        let mut note = format!("{}: ", self.ini.display());
        if !self.moved.is_empty() {
            note.push_str(&format!("moves {} into config.toml{part}", listed(&self.moved)));
        }
        if !self.kept.is_empty() {
            if !self.moved.is_empty() {
                note.push_str("; ");
            }
            let kept: Vec<&str> = self.kept.iter().map(|(key, _)| *key).collect();
            note.push_str(&format!(
                "leaves out its {} (config.toml{part} already sets {}; the old ini is kept as {})",
                listed(&self.kept),
                kept.join(", "),
                INI_BEFORE
            ));
        }
        if self.moved.is_empty() && self.kept.is_empty() {
            note.push_str("takes out its old display settings");
        }
        note
    }
}

/// The name of the old ini's copy beside it.
const INI_BEFORE: &str = "pengvin-menu.ini.before-config";

/// Moves the shared settings a pause-menu ini from before kept into config.toml, once. The ini belongs to the
/// saves folder it sits in: one a profile's paths.saves names was that profile's, and its keys go to that
/// profile's part; any other was every profile's, and its keys go to the file's top. A key that part already sets
/// stays as the file has it. The ini keeps its other keys, and its old text is kept beside it. A run does this in
/// two steps, [`ini_move`] then [`apply_ini_move`], to tell an ini it cannot read from a file it cannot write.
#[cfg(test)]
fn move_shared_from_ini(resolved: &crate::settings::Resolved) -> Result<Option<IniMove>, crate::run::failure::Failure> {
    match ini_move(resolved)? {
        Some(planned) => apply_ini_move(&resolved.file, planned).map(Some),
        None => Ok(None),
    }
}

/// Makes the move [`ini_move`] worked out, and gives it back as made. Whether a key is set is asked again under
/// config.toml's lock, so a launcher save since then stays.
pub fn apply_ini_move(file: &std::path::Path, planned: IniMove) -> Result<IniMove, crate::run::failure::Failure> {
    use crate::run::failure::At;
    let IniMove { ini, text, profile, moved, mut kept } = planned;
    let wrote = if moved.is_empty() {
        Vec::new()
    } else {
        let changes: Vec<(&str, &toml::Value)> = moved.iter().map(|(key, value)| (*key, value)).collect();
        crate::settings::write_missing(file, profile.as_deref(), &changes)?
    };
    let (moved, set_since): (Vec<_>, Vec<_>) = moved.into_iter().partition(|(key, _)| wrote.iter().any(|wrote| wrote == key));
    kept.extend(set_since);
    // The first move's copy is the ini as it was before any: a later move keeps it.
    let before = ini.with_file_name(INI_BEFORE);
    if !before.exists() {
        replace(&before, &text).at(before.display())?;
    }
    let rest: String = text.lines().filter(|line| !shared::is_old_ini_line(line)).flat_map(|line| [line, "\n"]).collect();
    replace(&ini, &rest).at(ini.display())?;
    Ok(IniMove { ini, text, profile, moved, kept })
}

/// The move [`apply_ini_move`] would make, or None when there is no ini from before to move.
pub fn ini_move(resolved: &crate::settings::Resolved) -> Result<Option<IniMove>, crate::run::failure::Failure> {
    use crate::run::failure::At;
    use pengvin_core::config::Source;
    if !resolved.settings.title.menu {
        return Ok(None);
    }
    let ini = resolved.settings.paths.saves.join(INI);
    let text = match std::fs::read_to_string(&ini) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).at(ini.display()),
    };
    if !text.lines().any(shared::is_old_ini_line) {
        return Ok(None);
    }
    let profile = match resolved.origins.of("paths.saves") {
        Source::Profile(name) => Some(name.clone()),
        _ => None,
    };
    let part = if resolved.found {
        Some(crate::settings::resolve(Some(&resolved.file), profile.as_deref(), &[])?)
    } else {
        None
    };
    // Unset in the part the keys go to: a profile's part does not hold a key that only the file's top sets.
    let unset = |key: &str| {
        part.as_ref()
            .is_none_or(|part| matches!((part.origins.of(key), &profile), (Source::Default, _) | (Source::File, Some(_))))
    };
    let old = shared::from_old_ini(&text);
    // The ini's quality was its upscaler's. When the part keeps another upscaler, the quality would set that
    // one's scale, so it stays out too; with the same upscaler on both sides, it moves.
    let part_upscaler = part.as_ref().map(|part| pengvin_core::config::name(&part.settings.display.upscaler));
    let other_upscaler = old.iter().any(|(key, value)| {
        *key == shared::UPSCALER && !unset(key) && part_upscaler.as_deref() != value.as_str()
    });
    let (moved, kept) = old
        .into_iter()
        .partition(|(key, _)| unset(key) && !(*key == shared::UPSCALER_QUALITY && other_upscaler));
    Ok(Some(IniMove { ini, text, profile, moved, kept }))
}

/// Writes `text` to `file` through a file beside it, so that a write cut short leaves the old file whole.
fn replace(file: &std::path::Path, text: &str) -> std::io::Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(file.parent().unwrap_or(std::path::Path::new(".")))?;
    std::io::Write::write_all(&mut temporary, text.as_bytes())?;
    temporary.persist(file).map_err(|error| error.error)?;
    Ok(())
}

/// Writes the shared settings changed in the menu to the config.toml and profile the run read. What fails to
/// write stays queued for the next save.
pub(super) fn write_back() -> bool {
    let Ok(mut pending) = PENDING.lock() else {
        return false;
    };
    let saved = write_pending(crate::settings::written(), &mut pending.changes);
    if saved {
        pending.hud_press = false;
    }
    saved
}

/// Writes `pending` to `written`'s file and profile, and empties it once written.
pub(super) fn write_pending(
    written: Option<&crate::settings::Written>,
    pending: &mut BTreeMap<&'static str, Option<toml::Value>>,
) -> bool {
    if pending.is_empty() {
        return true;
    }
    let keys: Vec<&str> = pending.keys().copied().collect();
    let Some(written) = written else {
        super::log(&format!("config: no run's config.toml to write {} to", keys.join(", ")));
        return false;
    };
    let changes: Vec<(&str, Option<&toml::Value>)> = pending.iter().map(|(key, value)| (*key, value.as_ref())).collect();
    match crate::settings::write_all(&written.file, written.profile.as_deref(), &changes) {
        Ok(()) => {
            let at = written.profile.as_deref().map_or_else(String::new, |profile| format!(" [profile.{profile}]"));
            super::log(&format!("config: wrote {} to {}{at}", keys.join(", "), written.file.display()));
            pending.clear();
            true
        }
        Err(failure) => {
            super::log(&format!("config: FAILED to write {} to {}: {failure}", keys.join(", "), written.file.display()));
            false
        }
    }
}

fn reset_window_mode() {
    let c = i32::from(!inherited().fullscreen);
    WINDOW_MODE.store(c, Ordering::SeqCst);
    queue::<bool>(shared::FULLSCREEN, None);
    super::display::apply_live(c);
}

fn reset_output_res() {
    OUTPUT.lock().unwrap_or_else(|e| e.into_inner()).edit = OutputEdit::Pick(None);
}

fn reset_frame_rate() {
    store_frame_rate(inherited().frame_interval);
    PICKED_FRAME_RATE.store(true, Ordering::Release);
    queue::<Interval>(shared::FRAME_INTERVAL, None);
}

fn reset_vsync() {
    VSYNC_ENABLED.store(inherited().vsync, Ordering::SeqCst);
    PICKED_VSYNC.store(true, Ordering::Release);
    queue::<bool>(shared::VSYNC, None);
}

fn reset_upscaler() {
    let display = inherited();
    UPSCALER_BACKEND.store(shared::backend_of(display.upscaler) as i32, Ordering::SeqCst);
    queue::<bool>(shared::UPSCALER, None);
    reconcile_with_gpu_caps();
    if !supports_generation(upscaler_backend()) {
        set_frame_gen_backend(0);
    }
}

fn reset_upscaler_quality() {
    UPSCALER_QUALITY.store(shared::quality_index(inherited().upscaler_quality), Ordering::SeqCst);
    queue::<bool>(shared::UPSCALER_QUALITY, None);
}

fn reset_frame_generation() {
    let display = inherited();
    seed_generation(&display);
    if !supports_generation(upscaler_backend()) {
        FG_BACKEND.store(0, Ordering::SeqCst);
    }
    queue::<u32>(shared::MULTIPLIER, None);
    queue::<bool>(shared::FRAME_GENERATION, None);
    reconcile_with_gpu_caps();
}

fn reset_hdr() {
    HDR_MODE.store(shared::hdr_mode_of(inherited().hdr), Ordering::SeqCst);
    queue::<bool>(shared::HDR, None);
}

fn reset_fsr4_model() {
    let model = inherited_settings().display.fsr4_model;
    FSR4_MODEL.store(model.row(), Ordering::SeqCst);
    pengvin_hle::modules::fidelityfx::models::choose(model);
    queue::<bool>(shared::FSR4_MODEL, None);
}

fn reset_texture_detail() {
    let v = inherited_settings().display.texture_detail.drop();
    TEXTURE_DETAIL.store(i32::from(v), Ordering::SeqCst);
    crate::mips::set_texture_detail(v);
    queue::<bool>(shared::TEXTURE_DETAIL, None);
}

fn reset_ray_tracing() {
    RAY_TRACING.store(ray_mode_row(&inherited_settings().display), Ordering::SeqCst);
    queue::<bool>(shared::RAY_TRACING, None);
}

fn reset_ray_traced(part: usize) {
    let d = &inherited_settings().display;
    RAY_TRACED[part].store([d.ray_traced_reflections, d.ray_traced_lighting, d.ray_traced_shadows][part], Ordering::SeqCst);
    queue::<bool>(shared::RAY_TRACED[part], None);
}

fn reset_frame_start() {
    let inherited = inherited().frame_start;
    FRAME_START.store(shared::frame_start_index(inherited), Ordering::SeqCst);
    queue::<FrameStart>(shared::FRAME_START, None);
    pengvin_gpu::pacing::set_live_frame_start(inherited);
}

fn reset_perf_hud() {
    if pengvin_core::hud::set(inherited().perf_hud) {
        queue::<bool>(shared::PERF_HUD, None);
    }
}

fn reset_perf_hud_look(key: &'static str) {
    let inherited = inherited().perf_hud_look();
    set_look(|look| match key {
        shared::PERF_HUD_CORNER => look.corner = inherited.corner,
        shared::PERF_HUD_SCALE => look.scale = inherited.scale,
        shared::PERF_HUD_ALPHA => look.alpha = inherited.alpha,
        _ => look.background = inherited.background,
    });
    queue::<bool>(key, None);
}

fn reset_refresh_slots() {
    pengvin_gpu::vk::dlssg::set_refresh_slots(inherited_settings().display.refresh_slots);
    queue::<bool>(shared::REFRESH_SLOTS, None);
}

fn reset_vignette() {
    crate::vignette::set(inherited_settings().display.vignette);
    queue::<bool>(shared::VIGNETTE, None);
}

/// "Show advanced": the Graphics tab lists the title's own graphics settings too.
pub fn advanced_graphics() -> bool { ADVANCED_GRAPHICS.load(Ordering::Relaxed) }
pub fn set_advanced_graphics(v: bool) {
    ADVANCED_GRAPHICS.store(v, Ordering::SeqCst);
    queue(shared::ADVANCED_GRAPHICS, Some(v));
}

fn reset_advanced_graphics() {
    ADVANCED_GRAPHICS.store(inherited_settings().display.advanced_graphics, Ordering::SeqCst);
    queue::<bool>(shared::ADVANCED_GRAPHICS, None);
}

fn reset_depth_of_field() {
    DEPTH_OF_FIELD.store(inherited_settings().display.depth_of_field, Ordering::SeqCst);
    queue::<bool>(shared::DEPTH_OF_FIELD, None);
}

fn reset_colour_filter() {
    apply_colour_filter(inherited_settings().display.colour_filter);
    queue::<bool>(shared::COLOUR_FILTER, None);
}

fn reset_heat_haze() {
    if crate::heat_haze::available() {
        crate::heat_haze::set(inherited_settings().display.heat_haze);
        queue::<bool>(shared::HEAT_HAZE, None);
    }
}

fn reset_adaptive_triggers() {
    pengvin_loader::pad_effects::set_adaptive_triggers(inherited_settings().input.adaptive_triggers);
    queue::<bool>(shared::ADAPTIVE_TRIGGERS, None);
}

fn reset_trigger_strength() {
    pengvin_loader::pad_effects::set_trigger_strength(inherited_settings().input.trigger_strength);
    queue::<pengvin_loader::pad_effects::TriggerStrength>(shared::TRIGGER_STRENGTH, None);
}

fn reset_rumble_strength() {
    pengvin_hle::modules::set_rumble_strength(inherited_settings().input.rumble_strength);
    queue::<pengvin_hle::settings::RumbleStrength>(shared::RUMBLE_STRENGTH, None);
}

fn reset_haptics_strength() {
    pengvin_loader::haptics::set_haptics_strength(inherited_settings().input.haptics_strength);
    queue::<pengvin_loader::haptics::HapticsStrength>(shared::HAPTICS_STRENGTH, None);
}

fn reset_light_bar_brightness() {
    pengvin_loader::pad_effects::set_light_bar_brightness(inherited_settings().input.light_bar_brightness);
    queue::<pengvin_loader::pad_effects::LightBarBrightness>(shared::LIGHT_BAR_BRIGHTNESS, None);
}

fn reset_controller_speaker() {
    pengvin_loader::haptics::set_controller_speaker(inherited_settings().audio.controller_speaker);
    queue::<bool>(shared::CONTROLLER_SPEAKER, None);
}

pub fn summary() -> String {
    format!(
        "win={} res={} fps={} vsync={} fov={}/{}/{}/{} hud={:.2} ups={} q={} dlss_p={} fg={} fg_backend={} hdr={} frame_start={} lod={} grass={} trees={} blur={}/{}",
        super::display::mode_name(window_mode()),
        output_res_name(output_res_preset()),
        frame_rate_name(),
        u8::from(vsync_enabled()),
        fov_degrees(Cam::ThirdFoot),
        fov_degrees(Cam::ThirdVehicle),
        fov_degrees(Cam::FirstFoot),
        fov_degrees(Cam::FirstVehicle),
        hud_scale(),
        super::gpu_caps::UpscalerBackend::from_i32(upscaler_backend()).name(),
        upscaler_quality_name(upscaler_quality()),
        dlss_preset_name(dlss_preset()),
        frame_gen_mode_name(frame_gen_mode()),
        frame_gen_backend_name(frame_gen_backend()),
        hdr_mode(),
        frame_start_name(frame_start()),
        lod_scale(),
        grass_lod(),
        tree_lod_distance(),
        u8::from(motion_blur()),
        motion_blur_scale(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::TextureDetail;

    #[test]
    fn an_upscaler_keeps_the_titles_taa_on() {
        use super::super::gpu_caps::UpscalerBackend::{Fsr4, Native, XeSS};
        use super::super::gpu_caps::UpscalerBackend::BuiltIn;
        let cases = [(0, Native, 0), (0, Fsr4, 1), (0, XeSS, 1), (0, BuiltIn, 1), (1, Native, 1), (2, Fsr4, 2), (2, Native, 2)];
        for (mode, backend, want) in cases {
            assert_eq!(title_taa(mode, backend as i32), want, "mode {mode} with {backend:?}");
        }
    }

    #[test]
    fn tree_lod_ini_defaults_to_stock_for_missing_or_invalid_values() {
        for value in ["NaN", "inf", "-inf", "", "invalid"] {
            assert!(shared::from_old_ini(&format!("tree_lod_distance = {value}")).is_empty());
        }
        assert!(shared::from_old_ini("view_distance = 2.5").iter().all(|(key, _)| *key != shared::TREE_LOD));
        assert_eq!(shared::from_old_ini("tree_lod_distance = 1.75 # test"), [(shared::TREE_LOD, toml::Value::Integer(2))]);
    }

    const BOOT: Applied = Applied { window: 0, interval: Interval::Ms(16.0), vsync: false };

    #[test]
    fn a_detail_slider_value_lands_on_a_step_inside_its_ends_and_is_written_as_shown() {
        // (case, asked, ends, step, kept, written)
        let cases = [
            ("on a step", 1.5, LOD_RANGE, DETAIL_STEP, 1.5, 1.5),
            ("between steps", 1.12, LOD_RANGE, DETAIL_STEP, 1.1, 1.1),
            ("below the slider", 0.1, LOD_RANGE, DETAIL_STEP, 0.25, 0.25),
            ("above the slider", 9.0, LOD_RANGE, DETAIL_STEP, 3.0, 3.0),
            ("grass above its own end", 2.4, GRASS_RANGE, DETAIL_STEP, 2.0, 2.0),
            ("blur strength between quarters", 0.6, BLUR_SCALE_RANGE, BLUR_SCALE_STEP, 0.5, 0.5),
            ("an odd hundredth", 0.35, GRASS_RANGE, DETAIL_STEP, 0.35, 0.35),
        ];
        for (name, asked, range, step, kept, shown) in cases {
            let got = snap(asked, range, step);
            assert_eq!(got, kept, "case {name}");
            assert_eq!(written(got), shown, "case {name}: written");
        }
    }

    #[test]
    fn the_boot_values_and_picks_back_to_them_are_no_display_change() {
        // Arrange: nothing picked, then a VSync reset and a frame rate pick that land on the boot values.
        let untouched = applied(BOOT, 0, None, None);
        let reset_vsync = applied(BOOT, 0, None, Some(false));
        let same_rate = applied(BOOT, 0, Some(Interval::Ms(16.0)), None);

        // Act + Assert: each still runs as it booted.
        assert_eq!(untouched, BOOT);
        assert_eq!(reset_vsync, BOOT, "resetting VSync to its boot value is no change");
        assert_eq!(same_rate, BOOT);
    }

    #[test]
    fn a_saved_cap_picked_again_after_another_is_no_display_change() {
        for fps in [60.0, 120.0, 144.0] {
            // Arrange: the cap booted as config.toml saved it, rounded; its row holds the exact value.
            let row = 1000.0 / fps;
            let boot = Applied { interval: Interval::Ms(shared::written_ms(row)), ..BOOT };

            // Act: another cap, then that row again.
            let other = applied(boot, 0, Some(Interval::Ms(1000.0 / 30.0)), None);
            let back = applied(boot, 0, Some(Interval::Ms(row)), None);

            // Assert
            assert_ne!(other, boot, "{fps}: another cap is a change");
            assert_eq!(back, boot, "{fps}: back to the boot cap is no change");
        }
    }

    #[test]
    fn title_timing_keeps_the_boot_pacing() {
        // Arrange + Act: "title timing" picked on a run that booted with a cap.
        let title = applied(BOOT, 0, Some(Interval::Title), None);

        // Assert: the frame clock falls back to the boot cap, so the pacing did not change.
        assert_eq!(title, BOOT);
    }

    #[test]
    fn a_live_display_or_pacing_change_differs_from_boot() {
        // Arrange + Act + Assert: each live key on its own; output size has no live path, so it is not one.
        assert_ne!(applied(BOOT, 1, None, None), BOOT, "window mode");
        assert_ne!(applied(BOOT, 0, Some(Interval::Ms(8.0)), None), BOOT, "frame rate");
        assert_ne!(applied(BOOT, 0, None, Some(true)), BOOT, "VSync");
    }

    struct Tree {
        _dir: tempfile::TempDir,
        file: PathBuf,
        ini: PathBuf,
    }

    fn tree(display: &str, menu: bool, ini: &str) -> Tree {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let saves = dir.path().join("saves");
        std::fs::create_dir_all(&saves).expect("saves");
        let ini_path = saves.join(INI);
        std::fs::write(&ini_path, ini).expect("ini");
        let file = dir.path().join("config.toml");
        let text = format!(
            "[paths]\nsaves = {:?}\n\n[title]\nmenu = {menu}\n\n[display]\n{display}",
            saves.display().to_string()
        );
        std::fs::write(&file, text).expect("config.toml");
        Tree { _dir: dir, file, ini: ini_path }
    }

    fn moved(tree: &Tree) -> bool {
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        move_shared_from_ini(&resolved).expect("moves").is_some_and(|made| !made.moved.is_empty())
    }

    #[test]
    fn an_old_ini_gives_config_toml_the_keys_it_lacks_and_keeps_the_rest_itself() {
        let tree = tree(
            "fullscreen = true\n",
            true,
            "window_mode = 1\noutput_res_preset = 4\nframe_rate_preset = 6\ngamma = 12\n",
        );
        assert!(moved(&tree), "config.toml changed");
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert!(display.fullscreen, "a key config.toml sets stays as it has it");
        assert_eq!(display.output, Some(Output::Size(2560, 1440)));
        assert_eq!(display.frame_interval, Interval::Ms(16.667));
        assert_eq!(display.gamma.map(|g| g.get()), Some(12), "the ini's 0-30 gamma is config.toml's, as the title has it");
        let ini = std::fs::read_to_string(&tree.ini).expect("ini");
        assert_eq!(ini, "", "every key the ini held moved");
        let before = std::fs::read_to_string(tree.ini.with_extension("ini.before-config")).expect("the old ini is kept beside it");
        assert_eq!(before, "window_mode = 1\noutput_res_preset = 4\nframe_rate_preset = 6\ngamma = 12\n");
        assert!(!moved(&tree), "a second run moves nothing");
    }

    #[test]
    fn sensitivity_keeps_any_whole_percent_and_stays_in_range() {
        assert_eq!(sensitivity_step(0.32), 0.32);
        assert_eq!(sensitivity_step(0.324), 0.32);
        assert_eq!(sensitivity_step(1.237), 1.24);
        assert_eq!(sensitivity_step(0.01), SENSITIVITY_RANGE.0);
        assert_eq!(sensitivity_step(9.0), SENSITIVITY_RANGE.1);
    }

    #[test]
    fn an_ini_moved_before_gives_up_its_menu_keys_and_keeps_its_first_copy() {
        // An ini #2169's move already went through: its copy holds the six old keys; the three it left are inert,
        // and the menu's own gamma moves now.
        let tree = tree("hdr = true\n", true, "gamma = 12\nframe_gen_backend = 0\nhdr_mode = 0\namd_antilag = 0\n");
        let first = "window_mode = 1\ngamma = 12\n";
        std::fs::write(tree.ini.with_extension("ini.before-config"), first).expect("the first copy");
        assert!(moved(&tree), "gamma goes to config.toml");
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert!(display.hdr, "config.toml's HDR stays");
        assert_eq!(display.gamma.map(|g| g.get()), Some(12));
        assert_eq!(std::fs::read_to_string(&tree.ini).expect("ini"), "", "the inert lines are out");
        let copy = std::fs::read_to_string(tree.ini.with_extension("ini.before-config")).expect("copy");
        assert_eq!(copy, first, "the first move's copy stays");
    }

    #[test]
    fn working_out_the_move_for_a_dry_run_writes_nothing_and_names_what_moves() {
        let ini = "window_mode = 1\noutput_res_preset = 4\ngamma = 12\n";
        let tree = tree("fullscreen = true\n", true, ini);
        let config_before = std::fs::read_to_string(&tree.file).expect("config.toml");
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        let planned = ini_move(&resolved).expect("worked out").expect("an old ini to move");
        assert_eq!(planned.profile, None);
        assert_eq!(
            planned.moved,
            [(shared::OUTPUT, toml::Value::String("2560x1440".into())), (shared::GAMMA, toml::Value::Integer(12))],
            "fullscreen stays the file's"
        );
        assert_eq!(planned.kept, [(shared::FULLSCREEN, toml::Value::Boolean(false))], "the ini's windowed is left out");
        assert_eq!(std::fs::read_to_string(&tree.file).expect("config.toml"), config_before);
        assert_eq!(std::fs::read_to_string(&tree.ini).expect("ini"), ini);
        assert!(!tree.ini.with_extension("ini.before-config").exists());
    }

    #[test]
    fn the_inis_quality_stays_out_when_its_upscaler_does() {
        // config.toml has the launcher's old "off"; the ini ran FSR 4 at Performance.
        let fsr = tree("fsr4 = \"off\"\n", true, "upscaler_backend = 3\nupscaler_quality = 4\n");
        let resolved = crate::settings::resolve(Some(&fsr.file), None, &[]).expect("resolves");
        let planned = ini_move(&resolved).expect("worked out").expect("an old ini");
        assert!(planned.moved.is_empty(), "{:?}", planned.moved);
        let kept: Vec<&str> = planned.kept.iter().map(|(key, _)| *key).collect();
        assert_eq!(kept, [shared::UPSCALER, shared::UPSCALER_QUALITY]);
        let cases = [
            ("config.toml sets neither", "", vec![shared::UPSCALER, shared::UPSCALER_QUALITY]),
            // The ini's title upscaler at Performance, against config.toml's title upscaler: the quality is its.
            ("the same upscaler on both sides", "fsr4 = \"off\"\n", vec![shared::UPSCALER_QUALITY]),
        ];
        for (name, display, want) in cases {
            let tree = tree(display, true, "upscaler_backend = 6\nupscaler_quality = 4\n");
            let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
            let planned = ini_move(&resolved).expect("worked out").expect("an old ini");
            let moved: Vec<&str> = planned.moved.iter().map(|(key, _)| *key).collect();
            assert_eq!(moved, want, "case {name}");
        }
    }

    #[test]
    fn the_note_names_an_ini_value_the_move_leaves_out() {
        // The ini ran at 60 FPS; config.toml says uncapped, and keeps it.
        let tree = tree("frame_interval = 0\n", true, "output_res_preset = 4\nframe_rate_preset = 6\ngamma = 12\n");
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        let made = move_shared_from_ini(&resolved).expect("moves").expect("an old ini");
        assert_eq!(made.kept, [(shared::FRAME_INTERVAL, toml::Value::Float(16.667))]);
        let note = made.note();
        for named in ["display.frame_interval = 16.667", "already sets display.frame_interval", INI_BEFORE, "display.output = \"2560x1440\""] {
            assert!(note.contains(named), "the note names {named}: {note}");
        }
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert_eq!(display.frame_interval, Interval::Ms(0.0), "config.toml's value stays");
    }

    #[test]
    fn a_key_set_after_the_move_was_worked_out_keeps_the_files_value() {
        let tree = tree("", true, "output_res_preset = 4\nvsync_enabled = 1\n");
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        let planned = ini_move(&resolved).expect("worked out").expect("an old ini");
        assert_eq!(planned.moved.len(), 2, "both keys are unset when worked out");
        // The launcher saves an output size in between.
        crate::settings::write(&tree.file, None, shared::OUTPUT, Some(&toml::Value::String("1920x1080".into()))).expect("a save");
        let made = apply_ini_move(&tree.file, planned).expect("moves");
        assert_eq!(made.moved, [(shared::VSYNC, toml::Value::Boolean(true))]);
        assert_eq!(made.kept, [(shared::OUTPUT, toml::Value::String("2560x1440".into()))]);
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert_eq!(display.output, Some(Output::Size(1920, 1080)), "the launcher's save stays");
        assert!(display.vsync);
    }

    #[test]
    fn texture_detail_and_ray_tracing_picked_in_the_menu_are_what_the_next_launch_reads() {
        use crate::settings::RayTracing;
        // (case, texture detail row or None to reset, ray tracing row or None to reset, shadows part or None to reset,
        // next launch: detail, ray tracing, shadows)
        let cases = [
            ("quarter, rays off", Some("quarter"), Some("off"), Some(true), (TextureDetail::Quarter, RayTracing::Off, true)),
            ("full, rays on over a file that had them off", Some("full"), Some("on"), Some(true), (TextureDetail::Full, RayTracing::On, true)),
            ("custom without shadows", Some("full"), Some("custom"), Some(false), (TextureDetail::Full, RayTracing::Custom, false)),
            ("half, ray tracing reset", Some("half"), None, Some(false), (TextureDetail::Half, RayTracing::On, false)),
            ("resets take the keys out: the defaults", None, None, None, (TextureDetail::Full, RayTracing::On, true)),
        ];
        for (name, detail, rays, shadows, want) in cases {
            let dir = tempfile::tempdir().expect("a temporary folder");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, "[display]\ntexture_detail = \"half\"\nray_tracing = \"off\"\nray_traced_shadows = false\n").expect("config");
            let written = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
            let mut pending = BTreeMap::new();
            if let Some(d) = detail {
                pending.insert(shared::TEXTURE_DETAIL, Some(toml::Value::String(d.into())));
            }
            pending.insert(shared::RAY_TRACING, rays.map(|r| toml::Value::String(r.into())));
            pending.insert(shared::RAY_TRACED[2], shadows.map(toml::Value::Boolean));
            if detail.is_none() && rays.is_none() {
                pending.insert(shared::TEXTURE_DETAIL, None);
            }
            assert!(write_pending(Some(&written), &mut pending), "case {name}: written");
            let next = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings;
            assert_eq!((next.display.texture_detail, next.display.ray_tracing, next.display.ray_traced_shadows), want, "case {name}");
        }
    }

    #[test]
    fn the_fsr4_model_picked_in_the_menu_is_what_the_next_launch_reads() {
        use pengvin_hle::modules::fidelityfx::models::Fsr4Model;
        // (case, the row's written value or None to reset, next launch's model) over a file that asks for INT8
        let cases = [
            ("lite", Some(Fsr4Model::Lite), Fsr4Model::Lite),
            ("int8 for rdna 2", Some(Fsr4Model::Int8Rdna2), Fsr4Model::Int8Rdna2),
            ("reset takes the key out: auto", None, Fsr4Model::Auto),
        ];
        for (name, model, want) in cases {
            let dir = tempfile::tempdir().expect("a temporary folder");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, "[display]\nfsr4_model = \"int8\"\n").expect("config");
            let written = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
            let mut pending = BTreeMap::new();
            pending.insert(shared::FSR4_MODEL, model.and_then(|m| pengvin_core::config::shown(&m)));
            assert!(write_pending(Some(&written), &mut pending), "case {name}: written");
            let next = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings;
            assert_eq!(next.display.fsr4_model, want, "case {name}");
        }
    }

    #[test]
    fn detail_rows_picked_in_the_menu_are_what_the_next_launch_reads() {
        use crate::settings::SmallObjects;
        // (case, level of detail, grass, small objects row; None resets each) over a file that sets all three,
        // and the next launch's (lod_scale, grass_lod, small objects)
        let cases = [
            ("each moved", Some(1.5), Some(0.35), Some(0), (Some(1.5), Some(0.35), SmallObjects::ALL[0])),
            ("each reset: the preset's again", None, None, None, (None, None, SmallObjects::Default)),
        ];
        for (name, lod, grass, small, want) in cases {
            let dir = tempfile::tempdir().expect("a temporary folder");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, "[graphics]\nlod_scale = 0.5\ngrass_lod = 2.0\n\n[display]\nsmall_objects = \"fewest\"\n").expect("config");
            let written_to = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
            let mut pending = BTreeMap::from([
                (shared::LOD_SCALE, lod.map(|v: f32| toml::Value::Float(written(snap(v, LOD_RANGE, DETAIL_STEP))))),
                (shared::GRASS_LOD, grass.map(|v: f32| toml::Value::Float(written(snap(v, GRASS_RANGE, DETAIL_STEP))))),
                (shared::SMALL_OBJECTS, small.and_then(|row: usize| pengvin_core::config::shown(&SmallObjects::ALL[row]))),
            ]);
            assert!(write_pending(Some(&written_to), &mut pending), "case {name}: written");
            let next = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings;
            assert_eq!((next.graphics.lod_scale, next.graphics.grass_lod, next.display.small_objects), want, "case {name}");
        }
    }

    #[test]
    fn the_titles_own_lighting_goes_off_with_ray_tracing_off_or_custom_lighting_off() {
        use crate::settings::RayTracing;
        let cases = [
            ("on", RayTracing::On, true, false),
            ("on, a lighting row left off from Custom", RayTracing::On, false, false),
            ("off", RayTracing::Off, true, true),
            ("custom with lighting", RayTracing::Custom, true, false),
            ("custom without lighting", RayTracing::Custom, false, true),
        ];
        for (name, mode, lighting, off) in cases {
            assert_eq!(gi_off(mode, lighting), off, "case {name}");
        }
    }

    #[test]
    fn off_leaves_out_shadows_and_custom_the_parts_switched_off() {
        use crate::settings::{RayTracing, parts_off};
        use pengvin_gpu::host_rt::parts::Part;
        // (mode, reflections, lighting, shadows, parts off)
        let cases = [
            (RayTracing::On, [false, false, false], 0),
            (RayTracing::Off, [false, true, false], Part::Shadows.bit()),
            (RayTracing::Custom, [true, true, true], 0),
            (RayTracing::Custom, [false, true, true], Part::Reflections.bit()),
            (RayTracing::Custom, [true, false, false], Part::Lighting.bit() | Part::Shadows.bit()),
            (RayTracing::Custom, [false, false, false], Part::Reflections.bit() | Part::Lighting.bit() | Part::Shadows.bit()),
        ];
        for (mode, on, want) in cases {
            assert_eq!(parts_off(mode, on), want, "{mode:?} {on:?}");
        }
    }

    #[test]
    fn ray_tracing_reads_the_modes_and_the_earlier_switch() {
        use crate::settings::RayTracing;
        let cases = [
            ("ray_tracing = \"on\"", RayTracing::On),
            ("ray_tracing = \"off\"", RayTracing::Off),
            ("ray_tracing = \"custom\"", RayTracing::Custom),
            ("ray_tracing = true", RayTracing::On),
            ("ray_tracing = false", RayTracing::Off),
        ];
        for (line, want) in cases {
            let dir = tempfile::tempdir().expect("a temporary folder");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, format!("[display]\n{line}\n")).expect("config");
            let got = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings.display.ray_tracing;
            assert_eq!(got, want, "{line}");
        }
    }

    #[test]
    fn the_menus_changes_go_to_the_file_and_profile_the_run_read_and_wait_when_they_cannot() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("own.toml");
        std::fs::write(&file, "[display]\nvsync = true\n\n[profile.p.display]\nvsync = true\n").expect("config");
        let written = crate::settings::Written { file: file.clone(), profile: Some("p".into()), pinned: Vec::new() };
        let mut pending = BTreeMap::from([
            (shared::VSYNC, None),
            (shared::OUTPUT, Some(toml::Value::String("1920x1080".into()))),
        ]);
        assert!(!write_pending(None, &mut pending), "no run's file: nothing written");
        assert_eq!(pending.len(), 2, "and the changes wait");
        assert!(write_pending(Some(&written), &mut pending));
        assert!(pending.is_empty(), "written changes leave the queue");
        let p = crate::settings::resolve(Some(&file), Some("p"), &[]).expect("resolves").settings.display;
        assert_eq!(p.output, Some(Output::Size(1920, 1080)));
        let top = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings.display;
        assert_eq!(top.output, None, "the top part is left alone");
        assert!(top.vsync, "the removal was the profile's key only");
        assert!(!std::fs::read_to_string(&file).expect("config").contains("[profile.p.display]\nvsync"), "the profile's vsync went");
    }

    #[test]
    fn shared_menu_choices_reach_the_next_launch() {
        let cases = [
            ("all on, Anti-Lag 2", 1, 2, 4, Some(true), (FrameGeneration::Fsr, true, FrameStart::AntiLag, true)),
            ("all off over a file that had them on", 0, 1, 0, Some(false), (FrameGeneration::Off, false, FrameStart::Off, false)),
            ("HDR Auto takes the key out, the default; present-timed", 1, 0, 1, None, (FrameGeneration::Fsr, false, FrameStart::PresentTimed, true)),
            ("DLSS-G without an upscaler to give it its inputs goes off", 3, 2, 0, Some(false), (FrameGeneration::Off, true, FrameStart::Off, false)),
        ];
        for (name, backend, hdr, frame_start, triggers, want) in cases {
            let dir = tempfile::tempdir().expect("a temporary folder");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, "[display]\nframe_generation = true\nhdr = true\nframe_start = \"anti_lag\"\n[input]\nadaptive_triggers = false\n[audio]\ncontroller_speaker = false\n").expect("config");
            let written = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
            let mut pending = BTreeMap::new();
            pending.insert(shared::FRAME_GENERATION, pengvin_core::config::shown(&shared::frame_generation_of(backend)));
            pending.insert(shared::HDR, shared::hdr_of(hdr).map(toml::Value::Boolean));
            pending.insert(shared::ADAPTIVE_TRIGGERS, triggers.map(toml::Value::Boolean));
            pending.insert(shared::CONTROLLER_SPEAKER, triggers.map(toml::Value::Boolean));
            pending.insert(shared::FRAME_START, pengvin_core::config::shown(&shared::frame_start_of(frame_start)));
            assert!(write_pending(Some(&written), &mut pending), "case {name}: written");
            let next = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings;
            assert_eq!((next.display.frame_generation, next.display.hdr, next.display.frame_start, next.input.adaptive_triggers, next.audio.controller_speaker), (want.0, want.1, want.2, want.3, want.3), "case {name}");
        }
    }

    #[test]
    fn a_slider_value_is_written_as_the_step_it_shows() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[display]\n").expect("config");
        let written = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
        let mut pending = BTreeMap::from([
            (shared::PERF_HUD_ALPHA, pengvin_core::config::shown(&to_step(0.6_f32))),
            (shared::PERF_HUD_SCALE, pengvin_core::config::shown(&to_step(1.1_f32))),
        ]);
        assert!(write_pending(Some(&written), &mut pending), "written");
        let text = std::fs::read_to_string(&file).expect("read back");
        assert!(text.contains("perf_hud_alpha = 0.6\n"), "{text}");
        assert!(text.contains("perf_hud_scale = 1.1\n"), "{text}");
    }

    #[test]
    fn the_performance_overlay_picked_in_the_menu_is_what_the_next_launch_reads() {
        use pengvin_core::hud::{Corner, Level};
        use pengvin_gpu::hud::Look;
        let file_had = "[display]\nperf_hud = \"ultra\"\nperf_hud_corner = \"bottom_left\"\nperf_hud_scale = 0.75\n\
                        perf_hud_alpha = 0.5\nperf_hud_background = 0.2\n";
        let defaults = (Level::Off, Look::default());
        // (case, level row, corner row, size, opacity, background; None is the row's reset: the key goes)
        type Rows = (Option<i32>, Option<i32>, Option<f32>, Option<f32>, Option<f32>);
        let cases: [(&str, Rows, (Level, Look)); 2] = [
            (
                "each row moved",
                (Some(1), Some(1), Some(1.5), Some(0.6), Some(0.3)),
                (Level::Mini, Look { alpha: Some(0.6), background: 0.3, scale: 1.5, corner: Corner::TopRight }),
            ),
            ("each row reset over a file that had them", (None, None, None, None, None), defaults),
        ];
        for (name, (level, corner, scale, alpha, background), want) in cases {
            let dir = tempfile::tempdir().expect("a temporary folder");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, file_had).expect("config");
            let written = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
            let number = |value: Option<f32>| value.and_then(|value| pengvin_core::config::shown(&value));
            let mut pending = BTreeMap::from([
                (shared::PERF_HUD, level.and_then(|row| pengvin_core::config::shown(&shared::perf_hud_of(row)))),
                (shared::PERF_HUD_CORNER, corner.and_then(|row| pengvin_core::config::shown(&shared::perf_hud_corner_of(row)))),
                (shared::PERF_HUD_SCALE, number(scale)),
                (shared::PERF_HUD_ALPHA, number(alpha)),
                (shared::PERF_HUD_BACKGROUND, number(background)),
            ]);
            assert!(write_pending(Some(&written), &mut pending), "case {name}: written");
            let next = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings.display;
            assert_eq!((next.perf_hud, next.perf_hud_look()), want, "case {name}");
        }
    }

    #[test]
    fn a_profiles_own_saves_folder_moves_its_ini_into_that_profiles_part() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let saves = dir.path().join("saves-a");
        std::fs::create_dir_all(&saves).expect("saves");
        std::fs::write(saves.join(INI), "output_res_preset = 6\n").expect("ini");
        let file = dir.path().join("config.toml");
        let text = format!(
            "[display]\noutput = \"2560x1440\"\n\n[profile.a.paths]\nsaves = {:?}\n",
            saves.display().to_string()
        );
        std::fs::write(&file, text).expect("config.toml");
        let resolved = crate::settings::resolve(Some(&file), Some("a"), &[]).expect("resolves");
        let made = move_shared_from_ini(&resolved).expect("moves").expect("an old ini");
        assert_eq!(made.moved.len(), 1, "config.toml changed");
        let top = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings.display;
        assert_eq!(top.output, Some(Output::Size(2560, 1440)), "the top part keeps its own value");
        let a = crate::settings::resolve(Some(&file), Some("a"), &[]).expect("resolves").settings.display;
        assert_eq!(a.output, Some(Output::Size(1920, 1080)), "profile a gets its own ini's value");
    }

    #[test]
    fn an_ini_that_cannot_be_read_stops_the_move_instead_of_counting_as_none() {
        let tree = tree("", true, "");
        std::fs::remove_file(&tree.ini).expect("ini removed");
        assert!(!moved(&tree), "no ini at all is nothing to move");
        std::fs::create_dir(&tree.ini).expect("a folder where the ini goes");
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        assert!(move_shared_from_ini(&resolved).is_err());
    }

    #[test]
    fn a_reset_shows_what_the_next_launch_gets() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[display]\nvsync = true\n\n[profile.p.display]\nvsync = false\n").expect("config.toml");
        let cases = [
            ("no profile: the key goes, so the default", None, false),
            ("a profile: its key goes, so the top part's", Some("p"), true),
        ];
        for (name, profile, vsync) in cases {
            let written = crate::settings::Written { file: file.clone(), profile: profile.map(str::to_owned), pinned: Vec::new() };
            assert_eq!(inherited_from(Some(&written)).display.vsync, vsync, "case {name}");
        }
    }

    #[test]
    fn a_backend_this_gpu_cannot_run_reads_as_the_one_that_runs() {
        use super::super::gpu_caps::UpscalerBackend::{BuiltIn, Fsr3, Fsr4, Native};
        let cases = [
            ("supported stays", Fsr4, vec![Native, Fsr4, Fsr3], Fsr4),
            ("FSR 4 falls back to FSR 3.1", Fsr4, vec![Native, Fsr3], Fsr3),
            ("FSR 4 with no FSR at all is off", Fsr4, vec![Native], Native),
            ("anything else is off", BuiltIn, vec![Native, Fsr3], Native),
        ];
        for (name, backend, supported, want) in cases {
            assert_eq!(fallback(backend as i32, &supported), want as i32, "case {name}");
        }
    }

    #[test]
    fn with_the_menu_off_the_ini_is_left_as_it_is() {
        let text = "output_res_preset = 4\n";
        let tree = tree("", false, text);
        assert!(!moved(&tree));
        assert_eq!(std::fs::read_to_string(&tree.ini).expect("ini"), text);
    }
}
