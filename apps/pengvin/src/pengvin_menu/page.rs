#![allow(unsafe_code, non_snake_case)]

use super::config::{self, draft, draft::ids::*};
use super::graphics::{self, FIRST_SID, MenuRow};
use super::gameplay_fov;
use super::gpu_caps::{self, UpscalerBackend};
use super::hook::{hook_inline_n, hook_vtable_slot, read32, read64, rva_if_image};
use super::shared;
use super::sys;
use pengvin_hle::{SettingsAcceptPress, SettingsAcceptTarget};
use pengvin_loader::mods::{ConfigKind, ModConfigRow, ModHotkeyRow, ModSettingsSection};
use pengvin_loader::script_hook::{BenchmarkAvailability, benchmark_availability};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;

use crate::tree_lod;
use crate::graphics_ui::{GROUPS, KEYS};
use crate::revision::{BRANCH as GIT_BRANCH, COUNT as GIT_COUNT, DATE as COMMIT_DATE, SHORT as GIT_HASH};

include!("page_common.rs");

fn rewrites_choice(kind: ItemKind, sid: u32) -> bool {
    kind == ItemKind::Int || sid == SID_FPS_CAP || PERCENT_ROWS.contains(&sid)
}
// Both the graphics groups and the listed settings use the same stepper callbacks
// and store their row index in the low byte of the description hash.
const STEPPER_ROWS: usize = KEYS.len() + graphics::LISTED.len();
const _: () = assert!(STEPPER_ROWS <= 0x100);
const GFX_MAX_CHOICES: u32 = 32;

// Dynamic strings, setting IDs, and actions for native mods in Settings -> PengVIn -> Mods.
const H_MOD_TEXT_BASE: u32 = 0x505c_0000;
const SID_MOD_CONFIG_BASE: u32 = 0x4000_0000;
const ACT_MOD_BUTTON_BASE: u32 = 0x505d_0000;
const ACT_MOD_HOTKEY_BASE: u32 = 0x505e_0000;
const ACT_MOD_NAV_BACK: u32 = 0x505f_0001;
const ACT_MOD_NAV_CONFLICTS: u32 = 0x505f_0002;
const ACT_MOD_NAV_OPEN_BASE: u32 = 0x505f_1000;
const H_MOD_HOTKEY_TITLE_BASE: u32 = 0x5060_0000;

const H_TAB_GENERAL: u32 = 0x5056_0002;
const H_TAB_DISPLAY: u32 = 0x5056_0001;
const H_TAB_INPUT: u32 = 0x5056_0004;
const H_TAB_GRAPHICS: u32 = 0x5056_0003;
const H_TAB_ADVANCED: u32 = 0x5056_0005;
const H_TAB_MODS: u32 = 0x5056_0007;
const H_TAB_OVERLAYS: u32 = 0x5056_0006;

const H_SEC_DISPLAY: u32 = 0x5056_0101;
const H_SEC_CAMERA_HUD: u32 = 0x5056_0102;
const H_SEC_UPSCALER: u32 = 0x5056_0103;
const H_SEC_FRAMEGEN: u32 = 0x5056_0105;
const H_SEC_POSTFX: u32 = 0x5056_0106;
const H_SEC_ABOUT: u32 = 0x5056_010a;
const H_SEC_RUNTIME: u32 = 0x5056_010b;
const H_SEC_BENCHMARK: u32 = 0x5056_010c;
const H_SEC_PERF_HUD: u32 = 0x5056_010e;
const H_SEC_CONTROLLER: u32 = 0x5056_010d;
const H_SEC_CONTROLLER_BUTTONS: u32 = 0x5056_0117;
const H_SEC_MODS_EMPTY: u32 = 0x5056_0116;
const H_SEC_GAME: u32 = 0x5056_0104;
const H_SEC_SHADERS: u32 = 0x5056_0107;
const H_SEC_PICTURE: u32 = 0x5056_0109;
const H_SEC_HDR: u32 = 0x5056_010f;
const H_SEC_RAY_TRACING: u32 = 0x5056_0110;
const H_SEC_DETAIL: u32 = 0x5056_0111;
const H_SEC_ADVANCED: u32 = 0x5056_0112;
const H_SEC_CONTROLS: u32 = 0x5056_0113;
const H_SEC_MOUSE: u32 = 0x5056_0114;
const H_SEC_MANGOHUD: u32 = 0x5056_0115;
const H_OPT_SHOW_ADVANCED: u32 = 0x5056_043e;
const H_DESC_SHOW_ADVANCED: u32 = 0x5056_043f;

const H_OPT_WIN_MODE: u32 = 0x5056_0201;
const H_DESC_WIN_MODE: u32 = 0x5056_0202;
const H_OPT_ASPECT: u32 = 0x5056_020f;
const H_DESC_ASPECT: u32 = 0x5056_0210;
const H_OPT_OUT_RES: u32 = 0x5056_0203;
const H_DESC_OUT_RES: u32 = 0x5056_0204;
const H_OPT_FPS_CAP: u32 = 0x5056_0205;
const H_DESC_FPS_CAP: u32 = 0x5056_0206;
const H_OPT_VSYNC: u32 = 0x5056_0207;
const H_DESC_VSYNC: u32 = 0x5056_0208;
const H_OPT_GAMMA: u32 = 0x5056_0209;
const H_DESC_GAMMA: u32 = 0x5056_020a;
const H_OPT_HUD: u32 = 0x5056_020d;
const H_DESC_HUD: u32 = 0x5056_020e;
const H_OPT_PERF_HUD: u32 = 0x5056_0211;
const H_DESC_PERF_HUD: u32 = 0x5056_0212;
const H_OPT_PERF_CORNER: u32 = 0x5056_0213;
const H_DESC_PERF_CORNER: u32 = 0x5056_0214;
const H_OPT_PERF_SCALE: u32 = 0x5056_0215;
const H_DESC_PERF_SCALE: u32 = 0x5056_0216;
const H_OPT_PERF_ALPHA: u32 = 0x5056_0217;
const H_DESC_PERF_ALPHA: u32 = 0x5056_0218;
const H_OPT_PERF_BACKGROUND: u32 = 0x5056_0219;
const H_DESC_PERF_BACKGROUND: u32 = 0x5056_021a;
const H_OPT_MINIMAP_ZOOM: u32 = 0x5056_021b;
const H_DESC_MINIMAP_ZOOM: u32 = 0x5056_021c;

const H_OPT_UPS_ACTIVE: u32 = 0x5056_0301;
const H_DESC_UPS_ACTIVE: u32 = 0x5056_0302;
const H_OPT_UPS_QUAL: u32 = 0x5056_0303;
const H_DESC_UPS_QUAL: u32 = 0x5056_0304;
const H_OPT_DLSS_PRESET: u32 = 0x5056_0305;
const H_DESC_DLSS_PRESET: u32 = 0x5056_0306;
const H_OPT_FSR4_MODEL: u32 = 0x5056_0309;
const H_DESC_FSR4_MODEL: u32 = 0x5056_030a;
const H_OPT_SHARPNESS: u32 = 0x5056_0307;
const H_DESC_SHARPNESS: u32 = 0x5056_0308;

const H_OPT_FG_MODE: u32 = 0x5056_0321;
const H_DESC_FG_MODE: u32 = 0x5056_0322;
const H_OPT_FG_BACKEND: u32 = 0x5056_0323;
const H_DESC_FG_BACKEND: u32 = 0x5056_0324;
const H_OPT_FRAME_GEN: u32 = 0x5056_0325;
const H_DESC_FRAME_GEN: u32 = 0x5056_0326;
const H_OPT_FRAME_START: u32 = 0x5056_0329;
const H_DESC_FRAME_START: u32 = 0x5056_032a;

const H_OPT_TAA: u32 = 0x5056_0401;
const H_DESC_TAA: u32 = 0x5056_0402;
const H_OPT_MBLUR: u32 = 0x5056_0403;
const H_DESC_MBLUR: u32 = 0x5056_0404;
const H_OPT_MBLUR_SCALE: u32 = 0x5056_0405;
const H_DESC_MBLUR_SCALE: u32 = 0x5056_0406;
const H_OPT_VIGNETTE: u32 = 0x5056_0415;
const H_DESC_VIGNETTE: u32 = 0x5056_0416;
const H_OPT_DOF: u32 = 0x5056_0417;
const H_DESC_DOF: u32 = 0x5056_0418;
const H_OPT_TEX_DETAIL: u32 = 0x5056_0407;
const H_DESC_TEX_DETAIL: u32 = 0x5056_0408;
const H_OPT_HDR_MODE: u32 = 0x5056_0409;
const H_DESC_HDR_MODE: u32 = 0x5056_040a;
const H_OPT_RAY_TRACING: u32 = 0x5056_0430;
const H_DESC_RAY_TRACING: u32 = 0x5056_0431;
const H_OPT_RT_REFLECTIONS: u32 = 0x5056_0432;
const H_DESC_RT_REFLECTIONS: u32 = 0x5056_0433;
const H_OPT_RT_LIGHTING: u32 = 0x5056_0434;
const H_DESC_RT_LIGHTING: u32 = 0x5056_0435;
const H_OPT_RT_SHADOWS: u32 = 0x5056_0436;
const H_DESC_RT_SHADOWS: u32 = 0x5056_0437;
const H_OPT_GRASS: u32 = 0x5056_043a;
const H_DESC_GRASS: u32 = 0x5056_043b;
const H_OPT_SMALL_OBJECTS: u32 = 0x5056_043c;
const H_DESC_SMALL_OBJECTS: u32 = 0x5056_043d;
const H_OPT_LOD: u32 = 0x5056_0419;
const H_DESC_LOD: u32 = 0x5056_041A;
const H_OPT_TREE_LOD: u32 = 0x5056_041D;
const H_DESC_TREE_LOD: u32 = 0x5056_041E;
const H_OPT_HEAT_HAZE: u32 = 0x5056_041B;
const H_DESC_HEAT_HAZE: u32 = 0x5056_041C;
const H_OPT_ADAPTIVE_TRIGGERS: u32 = 0x5056_0461;
const H_DESC_ADAPTIVE_TRIGGERS: u32 = 0x5056_0462;
const H_OPT_CONTROLLER_SPEAKER: u32 = 0x5056_0463;
const H_DESC_CONTROLLER_SPEAKER: u32 = 0x5056_0464;
const H_OPT_LIGHT_BAR_COLOR: u32 = 0x5056_0480;
const H_DESC_LIGHT_BAR_COLOR: u32 = 0x5056_0481;
const H_OPT_LIGHT_BAR_LEVEL: u32 = 0x5056_0482;
const H_DESC_LIGHT_BAR_LEVEL: u32 = 0x5056_0483;
const H_OPT_LIGHT_BAR: u32 = 0x5056_0465;
const H_DESC_LIGHT_BAR: u32 = 0x5056_0466;
const H_OPT_MOUSE_SENS: u32 = 0x5056_0467;
const H_DESC_MOUSE_SENS: u32 = 0x5056_0468;
const H_OPT_AIM_SENS: u32 = 0x5056_0469;
const H_DESC_AIM_SENS: u32 = 0x5056_046a;
const H_OPT_REFRESH_SLOTS: u32 = 0x5056_046b;
const H_DESC_REFRESH_SLOTS: u32 = 0x5056_046c;
const H_OPT_COLOUR_FILTER: u32 = 0x5056_046d;
const H_DESC_COLOUR_FILTER: u32 = 0x5056_046e;
const H_OPT_TRIGGER_STRENGTH: u32 = 0x5056_0471;
const H_DESC_TRIGGER_STRENGTH: u32 = 0x5056_0472;
const H_OPT_RUMBLE_STRENGTH: u32 = 0x5056_0473;
const H_DESC_RUMBLE_STRENGTH: u32 = 0x5056_0474;
const H_OPT_HAPTICS_STRENGTH: u32 = 0x5056_0475;
const H_DESC_HAPTICS_STRENGTH: u32 = 0x5056_0476;

const H_OPT_VERBOSE: u32 = 0x5056_050d;
const H_DESC_VERBOSE: u32 = 0x5056_050e;

const H_OPT_ABOUT_VER: u32 = 0x5056_0601;
const H_DESC_ABOUT_VER: u32 = 0x5056_0602;
const H_OPT_ABOUT_BUILD: u32 = 0x5056_0603;
const H_DESC_ABOUT_BUILD: u32 = 0x5056_0604;
const H_OPT_ABOUT_GPU: u32 = 0x5056_0605;
const H_DESC_ABOUT_GPU: u32 = 0x5056_0606;
const H_OPT_ABOUT_TITLE: u32 = 0x5056_0607;
const H_DESC_ABOUT_TITLE: u32 = 0x5056_0608;
const H_OPT_CAPTURE: u32 = 0x5056_060d;
const H_END_CAPTURE: u32 = 0x5056_060e;
const H_DESC_CAPTURE: u32 = 0x5056_060f;
const H_OPT_DIAG: u32 = 0x5056_0609;
const H_DESC_DIAG: u32 = 0x5056_060a;
const H_OPT_RUN_BENCHMARK: u32 = 0x5056_060b;
const H_DESC_RUN_BENCHMARK: u32 = 0x5056_060c;
const H_OPT_MODS_EMPTY: u32 = 0x5056_0610;
const H_DESC_MODS_EMPTY: u32 = 0x5056_0611;
const H_DIS_BENCHMARK: u32 = 0x5056_070e;
const H_DIS_FRAME_GEN: u32 = 0x5056_070f;
const H_DIS_RT_NOT_LOADED: u32 = 0x5056_0710;
const H_DIS_NEED_RT_CUSTOM: u32 = 0x5056_0711;

const H_DIS_NEED_DLSS_ACTIVE: u32 = 0x5056_0704;
const H_DIS_NEED_FSR: u32 = 0x5056_0705;
const H_DIS_NEED_MBLUR: u32 = 0x5056_0708;
const H_DIS_BUILTIN_FIXED: u32 = 0x5056_0709;
const H_DIS_FG_OFF: u32 = 0x5056_070a;
const H_DIS_FSR3_2X_ONLY: u32 = 0x5056_070b;
const H_DIS_UPS_OFF: u32 = 0x5056_070c;
const H_DIS_UPS_ACTIVE_AA: u32 = 0x5056_070d;
const H_DIS_PERF_HUD_OFF: u32 = 0x5056_0712;
const H_DIS_PERF_HUD_NO_PANEL: u32 = 0x5056_0713;
const H_DIS_PINNED: u32 = 0x5056_0716;
const H_DIS_NEED_FSR4: u32 = 0x5056_0718;

pub const ACT_LOG_DIAG: u32 = 0x5056_a003;
const ACT_CAPTURE: u32 = 0x5056_a006;
const ACT_RUN_BENCHMARK: u32 = 0x5056_a005;

const ABOUT: [(u32, u32); 4] = [
    (H_OPT_ABOUT_VER, H_DESC_ABOUT_VER),
    (H_OPT_ABOUT_BUILD, H_DESC_ABOUT_BUILD),
    (H_OPT_ABOUT_TITLE, H_DESC_ABOUT_TITLE),
    (H_OPT_ABOUT_GPU, H_DESC_ABOUT_GPU),
];
const H_BENCHMARK_REASON_BASE: u32 = 0x5057_0000;

const PENGVIN_HEADER_CSTR: &[u8] = b"MORFIN\0";

static PENGVIN_STRINGS: &[(u32, &[u8])] = &[
    (H_TAB_GENERAL, b"GENERAL\0"),
    (H_TAB_DISPLAY, b"DISPLAY\0"),
    (H_TAB_INPUT, b"INPUT\0"),
    (H_TAB_GRAPHICS, b"GRAPHICS\0"),
    (H_TAB_MODS, b"MODS\0"),
    (H_TAB_ADVANCED, b"DIAGNOSTICS\0"),
    (H_TAB_OVERLAYS, b"OVERLAYS\0"),

    (0x5056_0801, b"EXIT GAME\0"),
    (0x5056_0802, b"Are you sure you want to exit the game?\0"),
    (0x5056_0803, b"CONFIRM\0"),
    (0x5056_0804, b"CANCEL\0"),
    (0x5056_0805, b"RESOLUTION\0"),
    (0x5056_0806, b"Apply this resolution?\0"),
    (0x5056_0807, b"This resolution takes effect on the next launch. Save it?\0"),
    (0x5056_0808, b"APPLY PRESET\0"),
    (0x5056_0809, b"Replace all graphics settings? Distance and motion blur change when you close this menu. The rest apply on next launch.\0"),

    (H_SEC_DISPLAY, b"WINDOW\0"),
    (H_SEC_CAMERA_HUD, b"CAMERA AND HUD\0"),
    (H_SEC_UPSCALER, b"UPSCALING\0"),
    (H_SEC_FRAMEGEN, b"FRAME GENERATION\0"),
    (H_SEC_POSTFX, b"EFFECTS\0"),
    (H_SEC_ABOUT, PENGVIN_HEADER_CSTR),
    (H_SEC_RUNTIME, b"DIAGNOSTICS\0"),
    (H_SEC_BENCHMARK, b"BENCHMARK\0"),
    (H_SEC_PERF_HUD, b"PERFORMANCE OVERLAY\0"),
    (H_SEC_MANGOHUD, b"MANGOHUD\0"),
    (H_SEC_GAME, b"GAME\0"),
    (H_SEC_SHADERS, b"SHADERS\0"),
    (H_SEC_PICTURE, b"PICTURE\0"),
    (H_SEC_HDR, b"HDR\0"),
    (H_SEC_RAY_TRACING, b"RAY TRACING\0"),
    (H_SEC_DETAIL, b"DETAIL\0"),
    (H_SEC_ADVANCED, b"ADVANCED\0"),
    (H_SEC_CONTROLS, b"CONTROLS\0"),
    (H_SEC_MOUSE, b"MOUSE\0"),
    (H_OPT_SHOW_ADVANCED, b"Show Advanced\0"),
    (H_DESC_SHOW_ADVANCED, b"Shows all graphics settings, grouped by category.\0"),
    (H_OPT_PERF_HUD, b"Performance Overlay\0"),
    (H_DESC_PERF_HUD, b"More detail at each step. F3 cycles.\0"),
    (H_OPT_PERF_CORNER, b"Overlay Corner\0"),
    (H_DESC_PERF_CORNER, b"Where the overlay sits.\0"),
    (H_OPT_PERF_SCALE, b"Overlay Size\0"),
    (H_DESC_PERF_SCALE, b"Not applied with frame generation.\0"),
    (H_OPT_PERF_ALPHA, b"Overlay Opacity\0"),
    (H_DESC_PERF_ALPHA, b"Not applied with frame generation.\0"),
    (H_OPT_PERF_BACKGROUND, b"Overlay Background Opacity\0"),
    (H_DESC_PERF_BACKGROUND, b"The panel behind the figures. Not applied with frame generation.\0"),
    (H_DIS_PERF_HUD_OFF, b"Requires the performance overlay.\0"),
    (H_DIS_PERF_HUD_NO_PANEL, b"Mini has no background.\0"),
    (H_DIS_PINNED, b"Set by a launch option.\0"),
    (H_SEC_CONTROLLER, b"CONTROLLER\0"),
    (H_SEC_CONTROLLER_BUTTONS, b"CONTROLLER BUTTONS\0"),
    (H_SEC_MODS_EMPTY, b"MODS\0"),
    (H_OPT_MODS_EMPTY, b"No mod settings or hotkeys registered.\0"),
    (H_DESC_MODS_EMPTY, b"Mods can register settings and hotkeys when the title starts.\0"),
    (H_OPT_RUN_BENCHMARK, b"Run benchmark\0"),
    (H_DESC_RUN_BENCHMARK, b"Plays a fixed scene and records performance.\0"),
    (H_DIS_BENCHMARK, b"Benchmark unavailable.\0"),

    (H_OPT_WIN_MODE, b"Window Mode\0"),
    (H_DESC_WIN_MODE, b"Fullscreen or windowed.\0"),
    (H_OPT_ASPECT, b"Aspect Ratio\0"),
    (H_DESC_ASPECT, b"Which output resolutions are listed.\0"),
    (H_OPT_OUT_RES, b"Output Resolution\0"),
    (H_DESC_OUT_RES, b"Size of the final picture.\0"),
    (H_OPT_FPS_CAP, b"Frame Rate Limit\0"),
    (H_DESC_FPS_CAP, b"30 to 240 FPS. Move past 240 to turn the limit off.\0"),
    (H_OPT_VSYNC, b"VSync\0"),
    (H_DESC_VSYNC, b"Stops tearing. Adds some input lag.\0"),
    (H_OPT_GAMMA, b"Gamma\0"),
    (H_DESC_GAMMA, b"Midtone brightness. 15 is the middle.\0"),
    (H_OPT_HUD, b"HUD and Minimap Size\0"),
    (H_DESC_HUD, b"Resizes the HUD and minimap.\0"),
    (H_OPT_MINIMAP_ZOOM, b"Minimap Zoom\0"),
    (H_DESC_MINIMAP_ZOOM, b"Lower values show more of the map. The default is 5.\0"),

    (H_OPT_UPS_ACTIVE, b"Upscaler\0"),
    (H_DESC_UPS_ACTIVE, b"Renders lower, then upscales. FSR 4 needs RDNA 2+. DLSS and XeSS install in Setup.\0"),
    (H_OPT_UPS_QUAL, b"Upscaler Quality\0"),
    (H_DESC_UPS_QUAL, b"Lower is faster but blurrier.\0"),
    (H_OPT_FSR4_MODEL, b"FSR 4 Model\0"),
    (H_DESC_FSR4_MODEL, b"Auto runs AMD's choice for this card. INT8 and Lite cost less on cards without FP8.\0"),
    (H_OPT_DLSS_PRESET, b"DLSS Model Preset\0"),
    (H_DESC_DLSS_PRESET, b"M/L: sharpest, slowest. K: balanced. J: less ghosting, more flicker. E/F: fastest, softest.\0"),
    (H_OPT_SHARPNESS, b"FSR Sharpness\0"),
    (H_DESC_SHARPNESS, b"Higher is crisper. Too high adds halos.\0"),

    (H_OPT_FG_MODE, b"Multiplier\0"),
    (H_DESC_FG_MODE, b"Shown frames per rendered frame. FSR: 2x only.\0"),
    (H_OPT_FG_BACKEND, b"Frame Generation\0"),
    (H_DESC_FG_BACKEND, b"Smoother motion, slightly more latency. Lite is cheaper than Full. Needs an upscaler.\0"),
    (H_OPT_FRAME_GEN, b"Frame Generation\0"),
    (H_DESC_FRAME_GEN, b"Adds a generated frame between rendered frames. Disabled during benchmarks.\0"),
    (H_OPT_FRAME_START, b"Low Latency\0"),
    (H_DESC_FRAME_START, b"GPU Wait can reduce input lag at the cost of frame rate.\0"),

    (H_OPT_TAA, b"Anti-Aliasing\0"),
    (H_DESC_TAA, b"Reduces shimmering along edges.\0"),
    (H_OPT_MBLUR, b"Motion Blur\0"),
    (H_DESC_MBLUR, b"Blurs fast movement of the camera and of objects.\0"),
    (H_OPT_LOD, b"Level of Detail\0"),
    (H_DESC_LOD, b"How far buildings and objects keep their detailed models. Lower values improve performance and use less video memory.\0"),
    (H_OPT_MBLUR_SCALE, b"Motion Blur Strength\0"),
    (H_DESC_MBLUR_SCALE, b"How much fast movement blurs.\0"),
    (H_OPT_TREE_LOD, b"Tree Detail Distance\0"),
    (H_DESC_TREE_LOD, b"Higher values keep distant trees detailed for longer.\0"),
    (H_OPT_VIGNETTE, b"Vignette\0"),
    (H_DESC_VIGNETTE, b"Also controls the screen colour gradient.\0"),
    (H_OPT_REFRESH_SLOTS, b"Refresh-Slot Pacing\0"),
    (H_DESC_REFRESH_SLOTS, b"Spaces generated frames across display refreshes.\0"),
    (H_OPT_DOF, b"Depth of Field\0"),
    (H_DESC_DOF, b"Blurs objects outside the camera's focus.\0"),
    (H_OPT_HEAT_HAZE, b"Heat Haze\0"),
    (H_DESC_HEAT_HAZE, b"Controls the atmospheric distortion caused by hot air.\0"),
    (H_OPT_COLOUR_FILTER, b"Colour Filter\0"),
    (H_DESC_COLOUR_FILTER, b"Removes the warm yellow-green tint in SDR.\0"),
    (H_OPT_TEX_DETAIL, b"Texture Detail\0"),
    (H_DESC_TEX_DETAIL, b"Lower settings use less video memory.\0"),
    (H_OPT_RAY_TRACING, b"Ray Tracing\0"),
    (H_DESC_RAY_TRACING, b"Ray-traced lighting, shadows and reflections. Off frees video memory. Custom picks the parts below.\0"),
    (H_OPT_RT_REFLECTIONS, b"Ray-Traced Reflections\0"),
    (H_DESC_RT_REFLECTIONS, b"Reflections in glass, water and shiny surfaces.\0"),
    (H_OPT_RT_LIGHTING, b"Ray-Traced Lighting\0"),
    (H_DESC_RT_LIGHTING, b"Light bouncing off nearby surfaces.\0"),
    (H_OPT_RT_SHADOWS, b"Ray-Traced Shadows\0"),
    (H_DESC_RT_SHADOWS, b"Ray-traced shadows from the sun and lights.\0"),
    (H_OPT_GRASS, b"Grass Detail Distance\0"),
    (H_DESC_GRASS, b"How far away grass is drawn in detail.\0"),
    (H_OPT_SMALL_OBJECTS, b"Small Objects\0"),
    (H_DESC_SMALL_OBJECTS, b"Fewer and Fewest leave out more small objects.\0"),
    (H_OPT_HDR_MODE, b"HDR Output\0"),
    (H_DESC_HDR_MODE, b"HDR10 output. Applies on the next launch.\0"),
    (H_OPT_ADAPTIVE_TRIGGERS, b"Adaptive Triggers\0"),
    (H_DESC_ADAPTIVE_TRIGGERS, b"DualSense trigger resistance and vibration.\0"),
    (H_OPT_CONTROLLER_SPEAKER, b"DualSense Speaker\0"),
    (H_DESC_CONTROLLER_SPEAKER, b"Route controller audio to the DualSense speaker (wired only). Off sends it to the main audio output.\0"),
    (H_OPT_MOUSE_SENS, b"Mouse Sensitivity\0"),
    (H_DESC_MOUSE_SENS, b"Camera turn speed. Applies on the next launch.\0"),
    (H_OPT_AIM_SENS, b"Aim Sensitivity\0"),
    (H_DESC_AIM_SENS, b"Turn speed while aiming. Applies on the next launch.\0"),
    (H_OPT_LIGHT_BAR_COLOR, b"Light Bar Color\0"),
    (H_DESC_LIGHT_BAR_COLOR, b"Follow the title or choose a fixed light bar color.\0"),
    (H_OPT_LIGHT_BAR_LEVEL, b"Light Bar Level\0"),
    (H_DESC_LIGHT_BAR_LEVEL, b"Custom uses the Light Bar Brightness slider.\0"),
    (H_OPT_LIGHT_BAR, b"Light Bar Brightness\0"),
    (H_DESC_LIGHT_BAR, b"Dims or turns off the DualSense and DualShock 4 light bar and player LEDs.\0"),
    (H_OPT_TRIGGER_STRENGTH, b"Trigger Strength\0"),
    (H_DESC_TRIGGER_STRENGTH, b"Set to 0 to release the DualSense triggers.\0"),
    (H_OPT_RUMBLE_STRENGTH, b"Rumble Strength\0"),
    (H_DESC_RUMBLE_STRENGTH, b"Set to 0 to turn off rumble.\0"),
    (H_OPT_HAPTICS_STRENGTH, b"USB Haptics Strength\0"),
    (H_DESC_HAPTICS_STRENGTH, b"How strongly a wired DualSense's haptics play.\0"),

    (H_OPT_VERBOSE, b"Verbose Event Logging\0"),
    (H_DESC_VERBOSE, b"Records menu events in morfin-menu.log.\0"),

    (H_OPT_ABOUT_VER, b"Morfin Version\0"),
    (H_OPT_ABOUT_BUILD, b"Build\0"),
    (H_OPT_ABOUT_TITLE, b"Console\0"),
    (H_OPT_ABOUT_GPU, b"Graphics Device\0"),
    (H_OPT_CAPTURE, b"Capture Performance\0"),
    (H_END_CAPTURE, b"Finish Capture\0"),
    (H_DESC_CAPTURE, b"Records up to 30 seconds. Shift+F3 starts or stops a capture during play.\0"),
    (H_OPT_DIAG, b"Save Diagnostics\0"),
    (H_DESC_DIAG, b"Writes system and settings details to morfin-menu.log.\0"),

    (H_DIS_NEED_DLSS_ACTIVE, b"Requires NVIDIA DLSS.\0"),
    (H_DIS_NEED_FSR, b"Requires AMD FSR.\0"),
    (H_DIS_NEED_MBLUR, b"Requires Motion Blur.\0"),
    (H_DIS_BUILTIN_FIXED, b"Requires upscaling.\0"),
    (H_DIS_FG_OFF, b"Requires Frame Generation.\0"),
    (H_DIS_FSR3_2X_ONLY, b"This provider adds one frame per rendered frame.\0"),
    (H_DIS_UPS_OFF, b"Requires upscaling.\0"),
    (H_DIS_NEED_FSR4, b"Requires AMD FSR 4.\0"),
    (H_DIS_FRAME_GEN, b"Choose FSR, DLSS or XeSS upscaling.\0"),
    (H_DIS_UPS_ACTIVE_AA, b"Controlled by the upscaler.\0"),
    (H_DIS_RT_NOT_LOADED, b"Requires Load Ray Tracing in the Morfin launcher.\0"),
    (H_DIS_NEED_RT_CUSTOM, b"Requires Ray Tracing set to Custom.\0"),
];

/// The strings the title keeps a pointer to beyond the static table: one copy of each text, never moved or freed.
static TEXTS: Mutex<BTreeSet<&'static [u8]>> = Mutex::new(BTreeSet::new());

/// The sliders of a multiplier or a share, which show their value as a percent, as the launcher does.
const PERCENT_ROWS: [u32; 11] = [
    SID_MOUSE_SENSITIVITY,
    SID_AIM_SENSITIVITY,
    SID_LOD,
    SID_GRASS,
    SID_MBLUR_SCALE,
    SID_HUD,
    SID_PERF_SCALE,
    SID_PERF_ALPHA,
    SID_PERF_BACKGROUND,
    SID_SHARPNESS,
    SID_LIGHT_BAR_BRIGHTNESS,
];

/// A slider's value text as a percent: "1.25" is "125%".
fn percent_text(shown: &str) -> Option<String> {
    let value: f32 = shown.trim().parse().ok().filter(|v: &f32| v.is_finite())?;
    Some(format!("{}%", (value * 100.0).round()))
}

fn intern(text: &str) -> &'static [u8] {
    let mut texts = TEXTS.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = [text.as_bytes(), b"\0"].concat();
    if let Some(&kept) = texts.get(bytes.as_slice()) {
        return kept;
    }
    let kept: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    texts.insert(kept);
    kept
}

/// A graphics row's description hash: the row in the low byte, its value above, so a new value is a new hash.
fn graphics_desc(sid: u32, selected: usize) -> u32 {
    H_GFX_DESC | (selected as u32 & 0xff) << 8 | (sid - FIRST_SID)
}

/// The base of a graphics string hash and the group or row it names; none for a description of no list entry.
fn graphics_hash(hash: u32) -> Option<(u32, u32)> {
    let (base, low) = (hash & 0xffff_0000, hash & 0xffff);
    match base {
        H_GFX_DESC => (low >> 8 < GFX_MAX_CHOICES).then_some((base, low & 0xff)),
        _ => Some((base, low)),
    }
}

fn graphics_text(hash: u32) -> Option<&'static [u8]> {
    let (base, index) = graphics_hash(hash)?;
    let text = match base {
        H_GFX_GROUP => GROUPS.get(index as usize)?.title.to_uppercase(),
        H_GFX_TITLE => graphics::row(FIRST_SID + index)?.title,
        H_GFX_DESC => graphics::row(FIRST_SID + index)?.help,
        _ => return None,
    };
    Some(intern(&text))
}

/// Interned dynamic mod text hashes (`H_MOD_TEXT_BASE + index`), kept allocated for the process.
static MOD_TEXTS: Mutex<Vec<&'static [u8]>> = Mutex::new(Vec::new());
/// Active mod choice stepper option labels, keyed by `SID_MOD_CONFIG_BASE + config_id`.
static MOD_CHOICE_OPTIONS: Mutex<BTreeMap<u32, Vec<&'static [u8]>>> = Mutex::new(BTreeMap::new());

fn is_graphics_sid(sid: u32) -> bool {
    (FIRST_SID..FIRST_SID + STEPPER_ROWS as u32).contains(&sid)
}

fn is_mod_config_sid(sid: u32) -> bool {
    sid >= SID_MOD_CONFIG_BASE
}

fn mod_config_id(sid: u32) -> u32 {
    sid - SID_MOD_CONFIG_BASE
}

fn is_mod_choice_sid(sid: u32) -> bool {
    is_mod_config_sid(sid)
        && MOD_CHOICE_OPTIONS
            .lock()
            .ok()
            .is_some_and(|choices| choices.contains_key(&sid))
}

fn mod_button_action_hash(config_id: u32) -> u32 {
    ACT_MOD_BUTTON_BASE | (config_id & 0xffff)
}

fn mod_button_config_id(action_hash: u32) -> Option<u32> {
    ((action_hash & 0xffff_0000) == ACT_MOD_BUTTON_BASE).then_some(action_hash & 0xffff)
}

fn mod_hotkey_action_hash(action_id: u32) -> u32 {
    ACT_MOD_HOTKEY_BASE | (action_id & 0xffff)
}

fn mod_hotkey_action_id(action_hash: u32) -> Option<u32> {
    ((action_hash & 0xffff_0000) == ACT_MOD_HOTKEY_BASE).then_some(action_hash & 0xffff)
}

fn mod_hotkey_title_hash(action_id: u32) -> u32 {
    H_MOD_HOTKEY_TITLE_BASE | (action_id & 0xffff)
}

fn mod_hotkey_title_action_id(hash: u32) -> Option<u32> {
    ((hash & 0xffff_0000) == H_MOD_HOTKEY_TITLE_BASE).then_some(hash & 0xffff)
}

/// Allocates a distinct C-string per `(action_id, text)` pair so two hotkey rows sharing identical
/// formatted text still have distinct pointers and never leak across repeated menu opens.
fn mod_hotkey_cstr(action_id: u32, text: &str) -> &'static [u8] {
    let clean = if text.as_bytes().contains(&0) {
        text.replace('\0', "")
    } else {
        text.to_owned()
    };
    let mut cache = MOD_HOTKEY_CSTRS.lock().unwrap_or_else(|e| e.into_inner());
    *cache
        .entry((action_id, clean.clone()))
        .or_insert_with(|| leak_cstr(clean))
}

fn mod_hotkey_title_bytes(hash: u32) -> Option<&'static [u8]> {
    let action_id = mod_hotkey_title_action_id(hash)?;
    let titles = MOD_HOTKEY_TITLE_TEXTS.lock().unwrap_or_else(|e| e.into_inner());
    titles.get(&action_id).copied()
}

fn mod_nav_open_hash(idx: usize) -> u32 {
    ACT_MOD_NAV_OPEN_BASE | ((idx as u32) & 0x0fff)
}

fn mod_nav_open_index(action_hash: u32) -> Option<usize> {
    ((action_hash & 0xffff_f000) == ACT_MOD_NAV_OPEN_BASE).then_some((action_hash & 0x0fff) as usize)
}

fn current_mods_view() -> ModsView {
    MODS_VIEW
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default()
}

fn set_mods_view(view: ModsView) {
    if let Ok(mut guard) = MODS_VIEW.lock() {
        *guard = view;
    }
}

fn in_mods_subview() -> bool {
    ACTIVE_TAB_ID.load(Ordering::Acquire) == TAB_MODS_ID
        && !matches!(current_mods_view(), ModsView::Root)
}

fn clamp_i64_to_i32(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn mod_text_hash(text: &str) -> u32 {
    let bytes = if text.as_bytes().contains(&0) {
        intern(&text.replace('\0', ""))
    } else {
        intern(text)
    };
    let mut texts = MOD_TEXTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(index) = texts.iter().position(|&existing| existing == bytes) {
        return H_MOD_TEXT_BASE + index as u32;
    }
    let Ok(index) = u16::try_from(texts.len()) else {
        return H_DESC_MODS_EMPTY;
    };
    texts.push(bytes);
    H_MOD_TEXT_BASE + u32::from(index)
}

fn mod_text_bytes(hash: u32) -> Option<&'static [u8]> {
    if (hash & 0xffff_0000) != H_MOD_TEXT_BASE {
        return None;
    }
    let index = (hash & 0xffff) as usize;
    let texts = MOD_TEXTS.lock().unwrap_or_else(|e| e.into_inner());
    texts.get(index).copied()
}

fn lookup_mod_choice_label(sid: u32, idx: usize) -> Option<&'static [u8]> {
    let choices = MOD_CHOICE_OPTIONS.lock().ok()?;
    choices.get(&sid)?.get(idx).copied()
}

fn mod_config_kind(sid: u32) -> Option<ConfigKind> {
    let id = mod_config_id(sid);
    pengvin_loader::mods::settings_sections()
        .into_iter()
        .flat_map(|section| section.configs)
        .find(|cfg| cfg.id == id)
        .map(|cfg| cfg.kind)
}

fn format_mod_hotkey_title_with_prefix(mod_prefix: Option<&str>, hk: &ModHotkeyRow) -> String {
    let name = match mod_prefix {
        Some(prefix) => format!("{prefix}: {}", hk.label),
        None => hk.label.clone(),
    };
    if hk.capturing {
        format!("{name}  —  Press a key...")
    } else if !hk.conflicts.is_empty() {
        format!("{name}  —  {} [Conflict]", hk.combined_display)
    } else {
        format!("{name}  —  {}", hk.combined_display)
    }
}

fn format_mod_hotkey_desc(hk: &ModHotkeyRow) -> String {
    if hk.capturing {
        return "Press a key combo or gamepad buttons. Esc cancels, Backspace or Delete unbinds.".to_owned();
    }
    let mut parts = Vec::new();
    let desc = hk.description.trim();
    if !desc.is_empty() {
        parts.push(desc.to_owned());
    }
    parts.push(format!("Keyboard: {} | Gamepad: {}", hk.key_display, hk.pad_display));
    if !hk.conflicts.is_empty() {
        parts.push(format!("Conflicts with: {}", hk.conflicts.join(", ")));
    }
    parts.push("Select to rebind. While capturing, Backspace or Delete unbinds.".to_owned());
    parts.join("\n")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ModConfigKindShape {
    Bool,
    Int { min: i64, max: i64, step: i64 },
    Float { min_bits: u64, max_bits: u64, step_bits: u64 },
    Choice { options: Vec<String> },
    Button,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ModConfigShape {
    id: u32,
    label: String,
    description: String,
    kind: ModConfigKindShape,
}

impl ModConfigShape {
    fn from_row(cfg: &ModConfigRow) -> Self {
        let kind = match &cfg.kind {
            ConfigKind::Bool { .. } => ModConfigKindShape::Bool,
            ConfigKind::Int { min, max, step, .. } => ModConfigKindShape::Int {
                min: *min,
                max: *max,
                step: *step,
            },
            ConfigKind::Float { min, max, step, .. } => ModConfigKindShape::Float {
                min_bits: min.to_bits(),
                max_bits: max.to_bits(),
                step_bits: step.to_bits(),
            },
            ConfigKind::Choice { options, .. } => ModConfigKindShape::Choice {
                options: options.clone(),
            },
            ConfigKind::Button => ModConfigKindShape::Button,
        };
        Self {
            id: cfg.id,
            label: cfg.label.clone(),
            description: cfg.description.clone(),
            kind,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ModsSubviewSnapshot {
    #[default]
    Root,
    Conflicts {
        hotkey_ids: Vec<u32>,
    },
    Mod {
        mod_id: String,
        mod_name: String,
        hotkey_ids: Vec<u32>,
        configs: Vec<ModConfigShape>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModsDirtyAction {
    FullRefresh,
    SyncInPlace,
}

fn decide_mods_dirty_action(
    snapshot: &ModsSubviewSnapshot,
    sections: &[ModSettingsSection],
) -> ModsDirtyAction {
    match snapshot {
        ModsSubviewSnapshot::Root => ModsDirtyAction::FullRefresh,
        ModsSubviewSnapshot::Conflicts { hotkey_ids } => {
            if sections.is_empty() {
                return ModsDirtyAction::FullRefresh;
            }
            let mut existing_ids: BTreeSet<u32> = BTreeSet::new();
            let mut conflicting_ids: BTreeSet<u32> = BTreeSet::new();
            for section in sections {
                for hk in &section.hotkeys {
                    existing_ids.insert(hk.id);
                    if !hk.conflicts.is_empty() {
                        conflicting_ids.insert(hk.id);
                    }
                }
            }
            let displayed: BTreeSet<u32> = hotkey_ids.iter().copied().collect();
            if hotkey_ids.iter().any(|id| !existing_ids.contains(id))
                || conflicting_ids.iter().any(|id| !displayed.contains(id))
            {
                ModsDirtyAction::FullRefresh
            } else {
                ModsDirtyAction::SyncInPlace
            }
        }
        ModsSubviewSnapshot::Mod {
            mod_id,
            mod_name,
            hotkey_ids,
            configs,
        } => {
            let Some(section) = sections.iter().find(|s| s.mod_id == *mod_id) else {
                return ModsDirtyAction::FullRefresh;
            };
            if section.mod_name != *mod_name {
                return ModsDirtyAction::FullRefresh;
            }
            let current_hotkeys: Vec<u32> = section.hotkeys.iter().map(|hk| hk.id).collect();
            if current_hotkeys != *hotkey_ids {
                return ModsDirtyAction::FullRefresh;
            }
            let current_configs: Vec<ModConfigShape> =
                section.configs.iter().map(ModConfigShape::from_row).collect();
            if current_configs != *configs {
                return ModsDirtyAction::FullRefresh;
            }
            ModsDirtyAction::SyncInPlace
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HotkeyTitleNode {
    node: usize,
    row_container: Option<usize>,
    action_id: u32,
}

fn note_hotkey_node(
    nodes: &mut Vec<HotkeyTitleNode>,
    node: usize,
    row_container: Option<usize>,
    action_id: Option<u32>,
) {
    match (nodes.iter().position(|entry| entry.node == node), action_id) {
        (Some(at), Some(action_id)) => {
            nodes[at].action_id = action_id;
            if row_container.is_some() {
                nodes[at].row_container = row_container;
            }
        }
        (Some(at), None) => {
            nodes.remove(at);
        }
        (None, Some(action_id)) => {
            if nodes.len() >= 128 {
                nodes.drain(0..32);
            }
            nodes.push(HotkeyTitleNode {
                node,
                row_container,
                action_id,
            });
        }
        (None, None) => {}
    }
}

fn row_matches_text(row: &ModHotkeyRowState, text: &str) -> bool {
    row.known_cstrs
        .iter()
        .any(|c| c.strip_suffix(b"\0") == Some(text.as_bytes()))
}

fn resolve_mod_hotkey_node(
    rows: &[ModHotkeyRowState],
    nodes: &mut Vec<HotkeyTitleNode>,
    node: usize,
    row_container: Option<usize>,
    text_addr: usize,
    text: &str,
) -> Option<(u32, Option<&'static [u8]>)> {
    // 1. Exact pointer identity from per-action `mod_hotkey_cstr` (immune to duplicate labels).
    let ptr_match = rows.iter().find(|r| {
        r.known_cstrs
            .iter()
            .any(|c| c.as_ptr() as usize == text_addr)
    });

    let matched_row = if let Some(row) = ptr_match {
        Some(row)
    } else {
        // 2. Existing binding on this node (or another text node inside the same row container)
        //    as long as the incoming text still belongs to that row.
        let existing_action = nodes
            .iter()
            .find(|entry| {
                entry.node == node
                    || (row_container.is_some() && entry.row_container == row_container)
            })
            .map(|entry| entry.action_id);
        let kept = existing_action.and_then(|aid| {
            rows.iter()
                .find(|r| r.action_id == aid && row_matches_text(r, text))
        });
        if let Some(row) = kept {
            Some(row)
        } else {
            let matching: Vec<&ModHotkeyRowState> = rows
                .iter()
                .filter(|r| row_matches_text(r, text))
                .collect();
            if matching.is_empty() {
                // Node is showing a non-hotkey label (recycled widget): release any stale claim.
                note_hotkey_node(nodes, node, None, None);
                return None;
            }
            if matching.len() == 1 {
                Some(matching[0])
            } else {
                // Duplicate-label rows: claim the first matching row not already owned by another
                // node/row container. If every duplicate is already owned elsewhere, refuse to
                // guess so another row's capture text is never mirrored here.
                let is_claimed_elsewhere = |action_id: u32| {
                    nodes.iter().any(|entry| {
                        entry.action_id == action_id
                            && entry.node != node
                            && (row_container.is_none() || entry.row_container != row_container)
                    })
                };
                matching
                    .into_iter()
                    .find(|r| !is_claimed_elsewhere(r.action_id))
            }
        }
    }?;

    note_hotkey_node(nodes, node, row_container, Some(matched_row.action_id));
    let override_cstr = (matched_row.current_cstr.strip_suffix(b"\0") != Some(text.as_bytes()))
        .then_some(matched_row.current_cstr);
    Some((matched_row.action_id, override_cstr))
}

fn sync_mod_hotkeys_in_place() {
    if ACTIVE_TAB_ID.load(Ordering::Acquire) != TAB_MODS_ID {
        return;
    }
    let sections = pengvin_loader::mods::settings_sections();
    sync_mod_hotkeys_in_place_with_sections(&sections);
}

fn sync_mod_hotkeys_in_place_with_sections(sections: &[ModSettingsSection]) {
    if ACTIVE_TAB_ID.load(Ordering::Acquire) != TAB_MODS_ID {
        return;
    }
    let mut by_id: BTreeMap<u32, &ModHotkeyRow> = BTreeMap::new();
    for section in sections {
        for hk in &section.hotkeys {
            by_id.insert(hk.id, hk);
        }
    }

    let mut dirty_actions: BTreeSet<u32> = BTreeSet::new();
    let mut updated_titles: Vec<(u32, &'static [u8])> = Vec::new();
    if let Ok(mut rows) = ACTIVE_MOD_HOTKEY_ROWS.lock() {
        for row in rows.iter_mut() {
            if let Some(hk) = by_id.get(&row.action_id) {
                let new_title = format_mod_hotkey_title_with_prefix(row.mod_prefix.as_deref(), hk);
                let new_cstr = mod_hotkey_cstr(row.action_id, &new_title);
                updated_titles.push((row.action_id, new_cstr));
                if row.current_cstr != new_cstr {
                    row.current_cstr = new_cstr;
                    if !row.known_cstrs.contains(&new_cstr) {
                        row.known_cstrs.push(new_cstr);
                    }
                    dirty_actions.insert(row.action_id);
                }
            }
        }
    }
    if !updated_titles.is_empty()
        && let Ok(mut titles) = MOD_HOTKEY_TITLE_TEXTS.lock()
    {
        for (action_id, cstr) in updated_titles {
            titles.insert(action_id, cstr);
        }
    }

    if let Ok(items) = ACTIVE_TAB_ITEMS.lock() {
        for &(_, ptr, kind) in items.iter() {
            if kind != ItemKind::Action || ptr < 0x10000 {
                continue;
            }
            let Some(action_hash) = read32(ptr + std::mem::offset_of!(PengItemHeader, action_hash)) else {
                continue;
            };
            let Some(action_id) = mod_hotkey_action_id(action_hash) else {
                continue;
            };
            let Some(hk) = by_id.get(&action_id) else {
                continue;
            };
            let new_title_hash = mod_hotkey_title_hash(action_id);
            let new_desc_hash = mod_text_hash(&format_mod_hotkey_desc(hk));
            unsafe {
                let hdr = &mut *(ptr as *mut PengItemHeader);
                if hdr.title_hash != new_title_hash {
                    hdr.title_hash = new_title_hash;
                    dirty_actions.insert(action_id);
                }
                hdr.desc_hash = new_desc_hash;
            }
        }
    }

    if !dirty_actions.is_empty()
        && let Ok(nodes) = HOTKEY_TITLE_NODES.lock()
    {
        for entry in nodes.iter() {
            if !dirty_actions.contains(&entry.action_id) || entry.node < 0x10000 {
                continue;
            }
            if read64(entry.node).and_then(rva_if_image) != Some(VT_FWUI_TEXT_RVA) {
                continue;
            }
            if let Some(flags) = sys::peek(entry.node + 0x14d, 1) {
                // fwuiText::Draw (vtable[38], RVA +0x7bed20) checks `(+0x14d & 0x02)` to re-run
                // ApplyText in place and then clears bit 1.
                unsafe {
                    std::ptr::write_volatile((entry.node + 0x14d) as *mut u8, flags[0] | 0x02);
                }
            }
        }
    }

    PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
}

fn sync_mod_configs_in_place(configs: &[ModConfigRow]) {
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let by_id: BTreeMap<u32, &ModConfigRow> = configs.iter().map(|cfg| (cfg.id, cfg)).collect();
    for (sid, ptr, kind) in snapshot {
        if !is_mod_config_sid(sid) || ptr < 0x10000 {
            continue;
        }
        let Some(cfg) = by_id.get(&mod_config_id(sid)) else {
            continue;
        };
        let value_changed = unsafe {
            match (kind, &cfg.kind) {
                (ItemKind::Bool, ConfigKind::Bool { value, .. }) => {
                    ((*(ptr as *const PengBoolItem)).value != 0) != *value
                }
                (ItemKind::Int, ConfigKind::Int { value, .. }) => {
                    let it = &*(ptr as *const PengIntItem);
                    it.value != clamp_i64_to_i32(*value).clamp(it.min, it.max)
                }
                (ItemKind::Int, ConfigKind::Choice { value, .. }) => {
                    let it = &*(ptr as *const PengIntItem);
                    it.value != (*value as i32).clamp(it.min, it.max)
                }
                (ItemKind::Float, ConfigKind::Float { value, .. }) => {
                    let it = &*(ptr as *const PengFloatItem);
                    it.value.to_bits() != (*value as f32).clamp(it.min, it.max).to_bits()
                }
                _ => false,
            }
        };
        if value_changed {
            unsafe { push_item_in_place(ptr, kind) };
        }
    }
}

fn sync_or_refresh_mods_tab() {
    if ACTIVE_TAB_ID.load(Ordering::Acquire) != TAB_MODS_ID {
        return;
    }
    let sections = pengvin_loader::mods::settings_sections();
    let snapshot = MODS_SUBVIEW_SNAPSHOT
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default();
    match decide_mods_dirty_action(&snapshot, &sections) {
        ModsDirtyAction::FullRefresh => {
            PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
            PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
        }
        ModsDirtyAction::SyncInPlace => {
            sync_mod_hotkeys_in_place_with_sections(&sections);
            if let ModsSubviewSnapshot::Mod { mod_id, .. } = snapshot
                && let Some(section) = sections.iter().find(|s| s.mod_id == mod_id)
            {
                sync_mod_configs_in_place(&section.configs);
            }
        }
    }
}

/// The text of one of the page's own title or static description hashes.
fn own_text(hash: u32) -> Option<&'static [u8]> {
    if hash & 0xffff_0000 == H_MOD_HOTKEY_TITLE_BASE {
        return mod_hotkey_title_bytes(hash);
    }
    if hash & 0xffff_0000 == H_MOD_TEXT_BASE {
        return mod_text_bytes(hash);
    }
    if hash & 0xffff_0000 != 0x5056_0000 {
        return graphics_text(hash);
    }
    if let Some(text) = gameplay_fov::text(hash) {
        return Some(intern(&text));
    }
    PENGVIN_STRINGS.iter().find(|&&(k, _)| k == hash).map(|&(_, text)| text)
}

struct AboutStrings {
    ver_desc: &'static [u8],
    build_desc: &'static [u8],
    title_desc: &'static [u8],
    gpu_desc: &'static [u8],
}

static ABOUT_STRINGS: OnceLock<AboutStrings> = OnceLock::new();

fn leak_cstr(s: String) -> &'static [u8] {
    let mut b = s.into_bytes();
    b.push(0);
    Box::leak(b.into_boxed_slice())
}

fn about_strings() -> &'static AboutStrings {
    ABOUT_STRINGS.get_or_init(|| {
        let ver_desc = leak_cstr(format!("Morfin {}", env!("CARGO_PKG_VERSION")));
        let build_desc = leak_cstr(format!(
            "{GIT_HASH} ({COMMIT_DATE})\n{} {}",
            std::env::consts::OS,
            std::env::consts::ARCH,
        ));
        let title_desc = leak_cstr(pengvin_gpu::console::current().name().to_owned());
        let gpu_desc = leak_cstr(gpu_caps::get().adapter_name.clone());

        AboutStrings {
            ver_desc,
            build_desc,
            title_desc,
            gpu_desc,
        }
    })
}

static LBL_WIN_MODE: [&[u8]; 2] = [
    b"Fullscreen\0",
    b"Windowed\0",
];
static LBL_ASPECT_RATIO: [&[u8]; config::ASPECTS.len()] = [
    b"Match monitor\0",
    b"16:9\0",
    b"16:10\0",
    b"21:9\0",
    b"32:9\0",
    b"4:3\0",
    b"3:2\0",
];
fn quality_labels() -> &'static [&'static [u8]] {
    use pengvin_loader::resolution::{Fsr4Preset, Upscaler};

    static LABELS: OnceLock<[Vec<&'static [u8]>; 2]> = OnceLock::new();
    let labels = LABELS.get_or_init(|| {
        [Upscaler::Fsr4, Upscaler::Title].map(|upscaler| {
            Fsr4Preset::available(upscaler).iter()
                .map(|preset| leak_cstr(preset.label(upscaler).to_string()))
                .collect()
        })
    });
    &labels[usize::from(draft::upscaler_backend() == UpscalerBackend::BuiltIn as i32)]
}

static LBL_FSR4_MODEL: [&[u8]; 5] = [
    b"Auto\0",
    b"FP8\0",
    b"INT8\0",
    b"INT8 (RDNA 2)\0",
    b"Lite\0",
];
static LBL_FG_MODE: [&[u8]; 5] = [
    b"2x\0",
    b"3x\0",
    b"4x\0",
    b"5x\0",
    b"6x\0",
];
static LBL_FRAME_START: [&[u8]; 5] = [
    b"Off\0",
    b"Present-Timed\0",
    b"GPU-Timed\0",
    b"GPU Wait\0",
    b"AMD Anti-Lag 2\0",
];
static LBL_TAA: [&[u8]; 3] = [
    b"Off\0",
    b"TAA\0",
    b"TAA 2\0",
];
static LBL_TEX_DETAIL: [&[u8]; 3] = [
    b"100%\0",
    b"50%\0",
    b"25%\0",
];
static LBL_SMALL_OBJECTS: [&[u8]; 3] = [
    b"Default\0",
    b"Fewer\0",
    b"Fewest\0",
];
static LBL_RAY_TRACING: [&[u8]; 3] = [
    b"On\0",
    b"Off\0",
    b"Custom\0",
];
static LBL_HDR_MODE: [&[u8]; 3] = [
    b"Auto\0",
    b"Off\0",
    b"On\0",
];
static LBL_PERF_HUD: [&[u8]; 6] = [
    b"Off\0",
    b"Mini\0",
    b"FPS\0",
    b"Frame Timing\0",
    b"Full\0",
    b"Ultra\0",
];
static LBL_PERF_CORNER: [&[u8]; 4] = [
    b"Top Left\0",
    b"Top Right\0",
    b"Bottom Left\0",
    b"Bottom Right\0",
];

struct CompactChoices {
    upscalers: Vec<UpscalerBackend>,
    upscaler_labels: Vec<&'static [u8]>,
    fg_backends: Vec<i32>,
    fg_labels: Vec<&'static [u8]>,
}

static COMPACT_CHOICES: OnceLock<CompactChoices> = OnceLock::new();

fn compact_choices() -> &'static CompactChoices {
    COMPACT_CHOICES.get_or_init(|| {
        let upscalers = gpu_caps::supported_upscalers();
        let upscaler_labels = upscalers
            .iter()
            .map(|&b| leak_cstr(b.name().to_string()))
            .collect();

        let fg_backends = gpu_caps::supported_fg_backends();
        let fg_labels = fg_backends
            .iter()
            .map(|&id| leak_cstr(config::frame_gen_backend_name(id).to_string()))
            .collect();

        CompactChoices {
            upscalers,
            upscaler_labels,
            fg_backends,
            fg_labels,
        }
    })
}

fn upscaler_compact_idx(backend_id: i32) -> i32 {
    let want = UpscalerBackend::from_i32(backend_id);
    compact_choices()
        .upscalers
        .iter()
        .position(|&b| b == want)
        .unwrap_or(0) as i32
}

fn fg_backend_compact_idx(fg_id: i32) -> i32 {
    compact_choices()
        .fg_backends
        .iter()
        .position(|&id| id == fg_id)
        .unwrap_or(0) as i32
}

static NATIVE_ACTION: Mutex<Option<SettingsAcceptTarget>> = Mutex::new(None);
static BENCHMARK_ACCEPT_ROW_TRACED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ModsView {
    #[default]
    Root,
    Conflicts,
    Mod(String),
}

struct ModHotkeyRowState {
    action_id: u32,
    mod_prefix: Option<String>,
    current_cstr: &'static [u8],
    known_cstrs: Vec<&'static [u8]>,
}

static MODS_VIEW: Mutex<ModsView> = Mutex::new(ModsView::Root);
static MODS_SUBVIEW_SNAPSHOT: Mutex<ModsSubviewSnapshot> = Mutex::new(ModsSubviewSnapshot::Root);
static MODS_ROOT_ORDER: Mutex<Vec<String>> = Mutex::new(Vec::new());
static MOD_HOTKEY_CSTRS: Mutex<BTreeMap<(u32, String), &'static [u8]>> = Mutex::new(BTreeMap::new());
static MOD_HOTKEY_TITLE_TEXTS: Mutex<BTreeMap<u32, &'static [u8]>> = Mutex::new(BTreeMap::new());
static ACTIVE_MOD_HOTKEY_ROWS: Mutex<Vec<ModHotkeyRowState>> = Mutex::new(Vec::new());
static HOTKEY_TITLE_NODES: Mutex<Vec<HotkeyTitleNode>> = Mutex::new(Vec::new());

/// Back on the page asks before it leaves while a picked resolution waits for its confirm, and not while the
/// question is up (its own Back cancels it).
fn back_asks_first() -> bool {
    if !is_active()
        || pengvin_loader::mods::hotkey_capture_active()
        || pengvin_loader::mods::captures(0x1b)
    {
        return false;
    }
    in_mods_subview()
        || (config::output_unconfirmed() && !super::menu::resolution_confirm_open())
}

pub fn enter_pengvin_page() {
    SETTINGS_ACCEPT_APP.store(0, Ordering::Release);
    let opens = PAGE_OPEN_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    draft::begin();
    graphics::reload();
    PENGVIN_PAGE_ACTIVE.store(true, Ordering::SeqCst);
    pengvin_hle::capture_settings_accept(Some(capture_focused_action));
    pengvin_hle::capture_settings_back(Some(back_asks_first));
    super::theme::tint_background();
    super::log(&format!(
        "[Morfin] Entering Morfin page (open #{opens}; {})",
        config::summary()
    ));
}

/// The FOV row with setting id `sid`.
fn fov_cam(sid: u32) -> Option<gameplay_fov::Cam> {
    match sid {
        SID_FOV_THIRD_FOOT => Some(gameplay_fov::Cam::ThirdFoot),
        SID_FOV_THIRD_VEHICLE => Some(gameplay_fov::Cam::ThirdVehicle),
        SID_FOV_FIRST_FOOT => Some(gameplay_fov::Cam::FirstFoot),
        SID_FOV_FIRST_VEHICLE => Some(gameplay_fov::Cam::FirstVehicle),
        _ => None,
    }
}

/// A FOV row's setting id and the degrees the open page holds for it (0 = Game default).
fn fov_row(cam: gameplay_fov::Cam) -> (u32, u32) {
    let (sid, degrees) = match cam {
        gameplay_fov::Cam::ThirdFoot => (SID_FOV_THIRD_FOOT, draft::fov_third_foot()),
        gameplay_fov::Cam::ThirdVehicle => (SID_FOV_THIRD_VEHICLE, draft::fov_third_vehicle()),
        gameplay_fov::Cam::FirstFoot => (SID_FOV_FIRST_FOOT, draft::fov_first_foot()),
        gameplay_fov::Cam::FirstVehicle => (SID_FOV_FIRST_VEHICLE, draft::fov_first_vehicle()),
    };
    (sid, degrees.max(0) as u32)
}

fn light_bar_label(sid: u32, idx: usize) -> Option<&'static str> {
    use pengvin_loader::pad_effects::{LightBarColor, LightBarLevel};
    match sid {
        SID_LIGHT_BAR_COLOR => LightBarColor::ALL.get(idx).map(|v| v.label()),
        SID_LIGHT_BAR_LEVEL => LightBarLevel::ALL.get(idx).map(|v| v.label()),
        _ => None,
    }
}

fn lookup_stepper_label(sid: u32, num_1based: usize) -> Option<&'static [u8]> {
    let idx = num_1based.checked_sub(1)?;
    if is_mod_config_sid(sid) {
        return lookup_mod_choice_label(sid, idx);
    }
    if is_graphics_sid(sid) {
        return graphics::row(sid)?.labels.into_iter().nth(idx).map(|label| intern(&label));
    }
    if sid == SID_UPS_ACTIVE {
        return compact_choices().upscaler_labels.get(idx).copied();
    }
    if sid == SID_FG_BACKEND {
        return compact_choices().fg_labels.get(idx).copied();
    }
    if sid == SID_OUT_RES {
        return config::output_res_label(idx as i32);
    }
    if fov_cam(sid).is_some() {
        return gameplay_fov::stepper_label(idx);
    }
    let slice: &[&[u8]] = match sid {
        SID_LIGHT_BAR_COLOR | SID_LIGHT_BAR_LEVEL => return light_bar_label(sid, idx).map(intern),
        SID_WIN_MODE => &LBL_WIN_MODE,
        SID_ASPECT_RATIO => &LBL_ASPECT_RATIO,
        SID_UPS_QUAL => quality_labels(),
        SID_DLSS_PRESET => return config::dlss_label(idx as i32),
        SID_FSR4_MODEL => &LBL_FSR4_MODEL,
        SID_FG_MODE => &LBL_FG_MODE,
        SID_FRAME_START => &LBL_FRAME_START,
        SID_TAA => &LBL_TAA,
        SID_TEX_DETAIL => &LBL_TEX_DETAIL,
        SID_RAY_TRACING => &LBL_RAY_TRACING,
        SID_SMALL_OBJECTS => &LBL_SMALL_OBJECTS,
        SID_HDR_MODE => &LBL_HDR_MODE,
        SID_PERF_HUD => &LBL_PERF_HUD,
        SID_PERF_CORNER => &LBL_PERF_CORNER,
        _ => return None,
    };
    slice.get(idx).copied()
}

pub fn override_choice_text(node: usize, text_addr: usize) -> Option<&'static [u8]> {
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) || node < 0x10000 || text_addr < 0x10000 {
        return None;
    }
    let b = peek_cstr_bytes(text_addr, 256)?;
    let len = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = std::str::from_utf8(&b[..len]).ok()?.trim();
    if s.is_empty() {
        return None;
    }

    if ACTIVE_TAB_ID.load(Ordering::Acquire) == TAB_MODS_ID {
        let row_container = find_exact_row_node(node);
        let resolved = ACTIVE_MOD_HOTKEY_ROWS.lock().ok().and_then(|rows| {
            HOTKEY_TITLE_NODES
                .lock()
                .ok()
                .and_then(|mut hk_nodes| {
                    resolve_mod_hotkey_node(&rows, &mut hk_nodes, node, row_container, text_addr, s)
                })
        });
        if let Some((_, override_cstr)) = resolved {
            if let Ok(mut titles) = ROW_TITLE_NODES.lock() {
                note_row(&mut titles, node, None);
            }
            return override_cstr;
        }
    }

    if s == "Run benchmark"
        && tracing::enabled!(target: "pengvin_menu", tracing::Level::DEBUG)
        && !BENCHMARK_ACCEPT_ROW_TRACED.load(Ordering::Relaxed)
        && let Some(row) = find_exact_row_node(node)
        && !BENCHMARK_ACCEPT_ROW_TRACED.swap(true, Ordering::Relaxed)
    {
        super::menu::trace_row_accept_behavior(row);
    }

    let titled = TAB_TITLES.lock().ok().and_then(|rows| title_row(&rows, s));
    if let Some(sid) = titled {
        if let Ok(mut hk_nodes) = HOTKEY_TITLE_NODES.lock() {
            note_hotkey_node(&mut hk_nodes, node, None, None);
        }
        if let Ok(mut titles) = ROW_TITLE_NODES.lock() {
            note_row(&mut titles, node, sid);
        }
        if let Some(row) = find_exact_row_node(node)
            && let Ok(mut map) = ROW_SID_MAP.lock() {
                note_row(&mut map, row, sid);
            }
        return None;
    }

    // The Frame Rate Limit slider stands at an index into its caps: it shows the cap's FPS, and Off past the top. The
    // value column is about 3 digits wide, so the word is short.
    if let Ok(position) = s.parse::<f32>()
        && row_sid(node) == Some(SID_FPS_CAP)
    {
        return Some(shared::slider_label(position));
    }

    if let Some(percent) = percent_text(s)
        && row_sid(node).is_some_and(|sid| PERCENT_ROWS.contains(&sid))
    {
        return Some(intern(&percent));
    }

    let num: usize = s.parse().ok()?;
    if !(1..=256).contains(&num) || !is_stepper_numerator(node) {
        return None;
    }
    let label = lookup_stepper_label(row_sid(node)?, num)?;
    if let Ok(mut counters) = COUNTERS.lock() {
        note_counter(&mut counters, node);
    }
    Some(label)
}

fn handle_action_hash(h: u32) -> bool {
    match h {
        ACT_RUN_BENCHMARK => {
            let active = is_active();
            let pause_open = super::menu::pause_is_open();
            if active && pause_open && matches!(benchmark_availability(), BenchmarkAvailability::Available) {
                tracing::info!(target: "pengvin_menu", active, pause_open, "Pause menu: Run benchmark selected");
                pengvin_hle::dismiss_benchmark_pause(|| {
                    is_active() || super::menu::pause_is_open()
                });
            } else {
                tracing::warn!(target: "pengvin_menu", active, pause_open, "Pause menu: Run benchmark reached the handler but was ignored");
            }
            true
        }
        ACT_CAPTURE => {
            pengvin_gpu::light::toggle();
            true
        }
        ACT_LOG_DIAG => {
            let base = GAME_BASE.load(Ordering::Relaxed);
            let opens = PAGE_OPEN_COUNT.load(Ordering::Relaxed);
            let (unfoc, foc) = super::icon::icon_nodes();
            let caps = gpu_caps::get();
            let (bw, bh) = super::engine::boot_output_size();
            super::log(&format!(
                "[PengVIn] Diagnostics: v{} ({}@{} r{}) base={base:#x} opens={opens} boot_res={bw}x{bh} gpu={:?} (pci={:04x}:{:04x} tensor_cores={} rdna={:?} dlss_ver={}) icons=({unfoc:#x},{foc:#x}) config={} | {}",
                env!("CARGO_PKG_VERSION"),
                GIT_BRANCH,
                GIT_HASH,
                GIT_COUNT,
                caps.adapter_name,
                caps.card.vendor,
                caps.card.device,
                caps.tensor_cores,
                caps.amd_rdna,
                gpu_caps::dlss_version_str(),
                crate::settings::written().map_or_else(|| "none".to_owned(), |written| written.file.display().to_string()),
                config::summary()
            ));
            true
        }
        _ if mod_button_config_id(h).is_some() => {
            let id = mod_button_config_id(h).unwrap();
            pengvin_loader::mods::trigger_config_button(id);
            super::log(&format!("[PengVIn] Mod button triggered: id={id}"));
            true
        }
        ACT_MOD_NAV_BACK => {
            pengvin_loader::mods::cancel_hotkey_capture();
            set_mods_view(ModsView::Root);
            PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
            PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
            true
        }
        ACT_MOD_NAV_CONFLICTS => {
            pengvin_loader::mods::cancel_hotkey_capture();
            set_mods_view(ModsView::Conflicts);
            PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
            PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
            true
        }
        _ if mod_nav_open_index(h).is_some() => {
            let idx = mod_nav_open_index(h).unwrap();
            let target = MODS_ROOT_ORDER.lock().ok().and_then(|v| v.get(idx).cloned());
            if let Some(mod_id) = target {
                pengvin_loader::mods::cancel_hotkey_capture();
                set_mods_view(ModsView::Mod(mod_id));
                PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
                PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
            }
            true
        }
        _ if mod_hotkey_action_id(h).is_some() => {
            let action_id = mod_hotkey_action_id(h).unwrap();
            if pengvin_loader::mods::start_hotkey_capture(action_id) {
                sync_mod_hotkeys_in_place();
                super::log(&format!("[PengVIn] Started hotkey capture for mod action id={action_id}"));
            }
            true
        }
        _ => false,
    }
}

unsafe extern "win64" fn push_binding_bool(this: *mut PengBoolItem, path: usize) {
    unsafe {
        bind_row(this as usize, ItemKind::Bool, path);
        let item = &mut *this;
        let val = match item.setting_id {
            sid if is_mod_config_sid(sid) => match mod_config_kind(sid) {
                Some(ConfigKind::Bool { value, .. }) => u8::from(value),
                _ => item.value,
            },
            SID_VSYNC => u8::from(draft::vsync_enabled()),
            SID_MBLUR => u8::from(draft::motion_blur()),
            SID_VIGNETTE => u8::from(draft::vignette()),
            SID_REFRESH_SLOTS => u8::from(draft::refresh_slots()),
            SID_DOF => u8::from(draft::depth_of_field()),
            SID_HEAT_HAZE => u8::from(draft::heat_haze()),
            SID_COLOUR_FILTER => u8::from(draft::colour_filter()),
            SID_SHOW_ADVANCED => u8::from(draft::advanced_graphics()),
            SID_ADAPTIVE_TRIGGERS => u8::from(draft::adaptive_triggers()),
            SID_CONTROLLER_SPEAKER => u8::from(draft::controller_speaker()),
            SID_VERBOSE => u8::from(draft::verbose_logging()),
            SID_RT_REFLECTIONS..=SID_RT_SHADOWS => u8::from(rt_part_shown(sid_part(item.setting_id))),
            _ => item.value,
        };
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_bool(&mut item.value, val, path, PROP_VALUE);
        let vmin = u8::from(item.value != item.min);
        push_bool(&mut item.val_minus_min, vmin, path, PROP_VAL_MINUS_MIN);
        let mmax = u8::from(item.max.max(item.value) != item.min);
        push_bool(&mut item.max_minus_min, mmax, path, PROP_MAX_MINUS_MIN);
    }
}

unsafe extern "win64" fn push_binding_float(this: *mut PengFloatItem, path: usize) {
    unsafe {
        bind_row(this as usize, ItemKind::Float, path);
        let item = &mut *this;
        let val = match item.setting_id {
            sid if is_mod_config_sid(sid) => match mod_config_kind(sid) {
                Some(ConfigKind::Float { value, .. }) => value as f32,
                _ => item.value,
            },
            SID_GAMMA => draft::gamma(),
            SID_HUD => draft::hud_scale(),
            SID_SHARPNESS => draft::fsr_sharpness(),
            SID_MBLUR_SCALE => draft::motion_blur_scale(),
            SID_LOD => draft::lod_scale(),
            SID_GRASS => draft::grass_lod(),
            SID_TREE_LOD => draft::tree_lod_distance(),
            SID_FPS_CAP => draft::frame_rate_position(),
            SID_PERF_SCALE => draft::perf_hud_scale(),
            SID_PERF_ALPHA => draft::opacity(),
            SID_PERF_BACKGROUND => draft::perf_hud_background(),
            SID_LIGHT_BAR_BRIGHTNESS => draft::light_bar_brightness(),
            SID_TRIGGER_STRENGTH => draft::trigger_strength(),
            SID_RUMBLE_STRENGTH => draft::rumble_strength(),
            SID_HAPTICS_STRENGTH => draft::haptics_strength(),
            SID_MOUSE_SENSITIVITY => draft::mouse_sensitivity(),
            SID_AIM_SENSITIVITY => draft::aim_sensitivity(),
            _ => item.value,
        };
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_float(&mut item.value, val, path, PROP_VALUE);
        let vmin = item.value - item.min;
        push_float(&mut item.val_minus_min, vmin, path, PROP_VAL_MINUS_MIN);
        let mmax = item.max.max(item.value) - item.min;
        push_float(&mut item.max_minus_min, mmax, path, PROP_MAX_MINUS_MIN);
    }
}

unsafe extern "win64" fn push_binding_int(this: *mut PengIntItem, path: usize) {
    unsafe {
        bind_row(this as usize, ItemKind::Int, path);
        let item = &mut *this;
        let val = match item.setting_id {
            sid if is_mod_config_sid(sid) => match mod_config_kind(sid) {
                Some(ConfigKind::Int { value, .. }) => clamp_i64_to_i32(value),
                Some(ConfigKind::Choice { value, .. }) => value as i32,
                _ => item.value,
            },
            sid if is_graphics_sid(sid) => match graphics::row(sid) {
                Some(row) => {
                    item.max = row.labels.len() as i32 - 1;
                    row.selected as i32
                }
                None => item.value,
            },
            SID_LIGHT_BAR_COLOR => draft::light_bar_color(),
            SID_LIGHT_BAR_LEVEL => draft::light_bar_level(),
            SID_WIN_MODE => draft::window_mode(),
            SID_ASPECT_RATIO => config::aspect_ratio(),
            SID_MINIMAP_ZOOM => draft::minimap_zoom(),
            SID_OUT_RES => {
                item.max = config::output_res_last();
                config::output_res_preset()
            }
            SID_UPS_ACTIVE => upscaler_compact_idx(draft::upscaler_backend()),
            SID_UPS_QUAL => draft::quality(),
            SID_DLSS_PRESET => draft::dlss_preset(),
            SID_FSR4_MODEL => draft::fsr4_model(),
            SID_FG_MODE => draft::multiplier(),
            SID_FG_BACKEND => fg_backend_compact_idx(draft::generation()),
            SID_FRAME_START => draft::frame_start(),
            SID_TAA => config::title_taa(draft::taa_mode(), draft::upscaler_backend()),
            SID_TEX_DETAIL => draft::texture_detail(),
            SID_HDR_MODE => draft::hdr_mode(),
            SID_PERF_HUD => draft::perf_hud(),
            SID_PERF_CORNER => draft::perf_hud_corner(),
            SID_RAY_TRACING => ray_tracing_shown(),
            SID_SMALL_OBJECTS => draft::small_objects(),
            sid if fov_cam(sid).is_some() => fov_cam(sid).map_or(0, |cam| gameplay_fov::index_of_degrees(fov_row(cam).1)),
            _ => item.value,
        };
        let val = val.clamp(item.min, item.max);
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_int(&mut item.value, val, path, PROP_VALUE);
        let vmin = item.value.saturating_sub(item.min);
        push_int(&mut item.val_minus_min, vmin, path, PROP_VAL_MINUS_MIN);
        let mmax = item.max.max(item.value).saturating_sub(item.min);
        push_int(&mut item.max_minus_min, mmax, path, PROP_MAX_MINUS_MIN);
    }
}

unsafe extern "win64" fn push_binding_action(this: *mut PengActionItem, path: usize) {
    unsafe {
        let item = &mut *this;
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
    }
}

unsafe extern "win64" fn on_changed_bool(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengBoolItem) };
    if !is_active() || item.hdr.state == 1 {
        return;
    }
    let v = item.value != 0;
    if item.has_path != 0 {
        item.saved_path.ptr = item.saved_path.data.as_ptr();
        let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
        let vmin = u8::from(item.value != item.min);
        unsafe { push_bool(&mut item.val_minus_min, vmin, path_ptr, PROP_VAL_MINUS_MIN) };
    }
    let name = match item.setting_id {
        sid if is_mod_config_sid(sid) => {
            pengvin_loader::mods::set_config_bool(mod_config_id(sid), v);
            "Mod Toggle"
        }
        SID_VSYNC => { draft::set_vsync_enabled(v); "VSync" }
        SID_MBLUR => {
            draft::set_motion_blur(v);
            graphics::sync_slider(SID_MBLUR, false);
            sync_dependent_rows_in_place();
            "Motion Blur"
        }
        SID_VIGNETTE => { draft::set_vignette(v); "Vignette" }
        SID_REFRESH_SLOTS => { draft::set_refresh_slots(v); "Refresh-Slot Pacing" }
        SID_DOF => { draft::set_depth_of_field(v); "Depth of Field" }
        SID_HEAT_HAZE => { draft::set_heat_haze(v); "Heat Haze" }
        SID_COLOUR_FILTER => { draft::set_colour_filter(v); "Colour Filter" }
        SID_SHOW_ADVANCED => {
            draft::set_advanced_graphics(v);
            // The Graphics tab lists the advanced sections, or drops them, at once.
            PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
            "Show Advanced"
        }
        SID_ADAPTIVE_TRIGGERS => {
            draft::set_adaptive_triggers(v);
            sync_dependent_rows_in_place();
            "Adaptive Triggers"
        }
        SID_CONTROLLER_SPEAKER => { draft::set_controller_speaker(v); "DualSense Speaker" }
        SID_VERBOSE => { draft::set_verbose_logging(v); "Verbose Event Logging" }
        SID_RT_REFLECTIONS..=SID_RT_SHADOWS => {
            draft::set_ray_traced(sid_part(item.setting_id), v);
            ["Ray-Traced Reflections", "Ray-Traced Lighting", "Ray-Traced Shadows"][sid_part(item.setting_id)]
        }
        _ => "Toggle",
    };
    super::log(&format!("[PengVIn] Setting changed: {name} = {}", if v { "ON" } else { "OFF" }));
}

unsafe extern "win64" fn on_changed_float(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengFloatItem) };
    if !is_active() || item.hdr.state == 1 {
        return;
    }
    let v = item.value;
    if item.has_path != 0 {
        item.saved_path.ptr = item.saved_path.data.as_ptr();
        let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
        let vmin = v - item.min;
        unsafe { push_float(&mut item.val_minus_min, vmin, path_ptr, PROP_VAL_MINUS_MIN) };
    }
    let name = match item.setting_id {
        sid if is_mod_config_sid(sid) => {
            pengvin_loader::mods::set_config_float(mod_config_id(sid), f64::from(v));
            "Mod Slider"
        }
        SID_GAMMA => { draft::set_gamma(v); "Gamma" }
        SID_HUD => { draft::set_hud_scale(v); "HUD and Minimap Size" }
        SID_SHARPNESS => { draft::set_fsr_sharpness(v); "FSR Sharpness" }
        SID_MBLUR_SCALE => { draft::set_motion_blur_scale(v); graphics::sync_slider(SID_MBLUR_SCALE, false); "Motion Blur Strength" }
        SID_LOD => { draft::set_lod_scale(v); graphics::sync_slider(SID_LOD, false); "Level of Detail" }
        SID_GRASS => { draft::set_grass_lod(v); graphics::sync_slider(SID_GRASS, false); "Grass Detail Distance" }
        SID_TREE_LOD => { draft::set_tree_lod_distance(v); "Tree Detail Distance" }
        SID_FPS_CAP => {
            draft::set_frame_rate_position(v);
            super::log(&format!("[PengVIn] Setting changed: Frame Rate Limit = {}", shared::rate_name(draft::frame_rate_interval())));
            return;
        }
        SID_PERF_SCALE => { draft::set_perf_hud_scale(v); "Overlay Size" }
        SID_PERF_ALPHA => { draft::set_perf_hud_alpha(v); "Overlay Opacity" }
        SID_PERF_BACKGROUND => { draft::set_perf_hud_background(v); "Overlay Background Opacity" }
        SID_LIGHT_BAR_BRIGHTNESS => { draft::set_light_bar_brightness(v); "Light Bar Brightness" }
        SID_TRIGGER_STRENGTH => { draft::set_trigger_strength(v); "Trigger Strength" }
        SID_RUMBLE_STRENGTH => { draft::set_rumble_strength(v); "Rumble Strength" }
        SID_HAPTICS_STRENGTH => { draft::set_haptics_strength(v); "USB Haptics Strength" }
        SID_MOUSE_SENSITIVITY => { draft::set_mouse_sensitivity(v); "Mouse Sensitivity" }
        SID_AIM_SENSITIVITY => { draft::set_aim_sensitivity(v); "Aim Sensitivity" }
        _ => "Slider",
    };
    super::log(&format!("[PengVIn] Setting changed: {name} = {v:.2}"));
}

unsafe extern "win64" fn on_changed_int(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengIntItem) };
    if !is_active() || item.hdr.state == 1 {
        return;
    }
    let v = item.value.clamp(item.min, item.max);

    if item.has_path != 0 {
        item.saved_path.ptr = item.saved_path.data.as_ptr();
        let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
        let vmin = v.saturating_sub(item.min);
        unsafe {
            push_int(&mut item.val_minus_min, vmin, path_ptr, PROP_VAL_MINUS_MIN);
        }
    }

    match item.setting_id {
        sid if is_mod_config_sid(sid) => {
            let id = mod_config_id(sid);
            if is_mod_choice_sid(sid) {
                pengvin_loader::mods::set_config_choice(id, v.max(0) as u32);
            } else {
                pengvin_loader::mods::set_config_int(id, i64::from(v));
            }
            super::log(&format!("[PengVIn] Mod setting changed: id={id} = {v}"));
        }
        sid if is_graphics_sid(sid) => {
            edit_row(sid, || graphics::choose(sid, v as usize));
            if let Some(row) = graphics::row(sid) {
                let (at, last) = (row.selected as i32, row.labels.len() as i32 - 1);
                if (at, last) != (item.value, item.max) {
                    item.max = last;
                    if item.has_path != 0 {
                        let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
                        unsafe {
                            push_int(&mut item.value, at, path_ptr, PROP_VALUE);
                            push_int(&mut item.val_minus_min, at.saturating_sub(item.min), path_ptr, PROP_VAL_MINUS_MIN);
                            push_int(&mut item.max_minus_min, last.saturating_sub(item.min), path_ptr, PROP_MAX_MINUS_MIN);
                        }
                    } else {
                        item.value = at;
                    }
                }
                let label = row.labels.get(row.selected).map_or("", String::as_str);
                super::log(&format!("[PengVIn] Setting changed: {} = {label}", row.title));
            }
        }
        sid @ SID_LIGHT_BAR_COLOR => {
            draft::set_light_bar_color(v);
            if let Some(label) = light_bar_label(sid, v as usize) {
                super::log(&format!("[PengVIn] Setting changed: Light Bar Color = {label}"));
            }
        }
        sid @ SID_LIGHT_BAR_LEVEL => {
            draft::set_light_bar_level(v);
            sync_dependent_rows_in_place();
            if let Some(label) = light_bar_label(sid, v as usize) {
                super::log(&format!("[PengVIn] Setting changed: Light Bar Level = {label}"));
            }
        }
        SID_WIN_MODE => {
            draft::set_window_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Window Mode = {}", super::display::mode_name(v)));
        }
        SID_ASPECT_RATIO => {
            config::set_aspect_ratio(v);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Aspect Ratio = {}", config::aspect_ratio_name(v)));
        }
        SID_MINIMAP_ZOOM => {
            draft::set_minimap_zoom(v);
            super::log(&format!("[PengVIn] Setting changed: Minimap Zoom = {v}"));
        }
        SID_OUT_RES => {
            if config::output_res_value(v).is_some() {
                config::set_output_res_preset(v);
            } else {
                draft::reset_single(SID_OUT_RES);
            }
            super::log(&format!("[PengVIn] Setting changed: Output Resolution = {}", config::output_res_name(v)));
        }
        SID_UPS_ACTIVE => {
            let cc = compact_choices();
            let backend = cc.upscalers.get(v as usize).copied().unwrap_or(UpscalerBackend::Native);
            draft::set_upscaler_backend(backend as i32);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Upscaler = {}", backend.name()));
        }
        SID_UPS_QUAL => {
            draft::set_upscaler_quality(v);
            super::log(&format!("[PengVIn] Setting changed: Upscaler Quality = {}", config::quality_name(draft::upscaler_backend(), v)));
        }
        SID_FSR4_MODEL => {
            draft::set_fsr4_model(v);
            let model = usize::try_from(draft::fsr4_model()).ok().and_then(|row| pengvin_hle::modules::fidelityfx::models::Fsr4Model::ALL.get(row));
            super::log(&format!("[PengVIn] Setting changed: FSR 4 Model = {model:?}"));
        }
        SID_DLSS_PRESET => {
            draft::set_dlss_preset(v);
            super::log(&format!("[PengVIn] Setting changed: DLSS Model Preset = {}", config::dlss_preset_name(v)));
        }
        SID_FG_MODE => {
            draft::set_frame_gen_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Multiplier = {}", config::frame_gen_mode_name(v)));
        }
        SID_FG_BACKEND => {
            let cc = compact_choices();
            let fg_id = cc.fg_backends.get(v as usize).copied().unwrap_or(0);
            draft::set_frame_gen_backend(fg_id);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Frame Generation = {}", config::frame_gen_backend_name(fg_id)));
        }
        SID_FRAME_START => {
            draft::set_frame_start(v);
            super::log(&format!("[PengVIn] Setting changed: Low Latency = {}", config::frame_start_name(v)));
        }
        SID_TAA => {
            draft::set_taa_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Anti-Aliasing = {}", config::taa_mode_name(v)));
        }
        SID_TEX_DETAIL => {
            draft::set_texture_detail(v);
            super::log(&format!("[PengVIn] Setting changed: Texture Detail = {v}"));
        }
        SID_RAY_TRACING => {
            draft::set_ray_tracing(v);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Ray Tracing = {:?}", crate::settings::RayTracing::ALL[draft::ray_tracing() as usize]));
        }
        SID_SMALL_OBJECTS => {
            draft::set_small_objects(v);
            super::log(&format!("[PengVIn] Setting changed: Small Objects = {v}"));
        }
        SID_HDR_MODE => {
            draft::set_hdr_mode(v);
            super::log(&format!("[PengVIn] Setting changed: HDR Mode = {v}"));
        }
        SID_PERF_HUD => {
            draft::set_perf_hud(v);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Performance Overlay = {}", config::perf_hud_name(v)));
        }
        SID_PERF_CORNER => {
            draft::set_perf_hud_corner(v);
            super::log(&format!("[PengVIn] Setting changed: Overlay Corner = {}", config::perf_hud_corner_name(v)));
        }
        sid if fov_cam(sid).is_some() => {
            let Some(cam) = fov_cam(sid) else { return };
            let degrees = gameplay_fov::degrees_of_index(v);
            match cam {
                gameplay_fov::Cam::ThirdFoot => draft::set_fov_third_foot(degrees as i32),
                gameplay_fov::Cam::ThirdVehicle => draft::set_fov_third_vehicle(degrees as i32),
                gameplay_fov::Cam::FirstFoot => draft::set_fov_first_foot(degrees as i32),
                gameplay_fov::Cam::FirstVehicle => draft::set_fov_first_vehicle(degrees as i32),
            }
            let shown = if degrees == 0 { "Game default".to_owned() } else { format!("{degrees} deg") };
            super::log(&format!("[PengVIn] Setting changed: {} = {shown}", cam.title()));
        }
        _ => {}
    }
}

// `cached_*`, `value`, `val_minus_min` and `max_minus_min` start as sentinels so the first `push_binding_*` always diffs.

fn new_bool_item(
    title: u32,
    desc: u32,
    sid: u32,
    init: bool,
    disabled: bool,
    disabled_reason: u32,
) -> *mut u8 {
    let v = u8::from(init);
    let b = Box::new(PengBoolItem {
        hdr: make_header(
            (&raw const VT_BOOL_MAIN) as *const usize,
            title, desc, 0, disabled_reason, TPL_BOOL, FMT_BOOL_ON_OFF, disabled,
        ),
        vt60: (&raw const VT_BOOL_OBS) as *const usize,
        value: v, min: 0, max: 1, step: 1, val_minus_min: v, max_minus_min: 1,
        _pad6e: [0; 2], has_path: 0, _pad71: [0; 7], saved_path: FwuiPath::default(),
        setting_id: sid,
    });
    Box::into_raw(b) as *mut u8
}

#[allow(clippy::too_many_arguments)]
fn new_float_item(
    title: u32,
    desc: u32,
    sid: u32,
    val: f32,
    min: f32,
    max: f32,
    step: f32,
    disabled: bool,
    disabled_reason: u32,
) -> *mut u8 {
    let b = Box::new(PengFloatItem {
        hdr: make_header(
            (&raw const VT_FLOAT_MAIN) as *const usize,
            title, desc, 0, disabled_reason, TPL_FLOAT, FMT_FLOAT_STD, disabled,
        ),
        vt60: (&raw const VT_FLOAT_OBS) as *const usize,
        value: val, min, max, step,
        val_minus_min: val - min, max_minus_min: max - min,
        has_path: 0, _pad81: [0; 7], saved_path: FwuiPath::default(),
        setting_id: sid,
    });
    Box::into_raw(b) as *mut u8
}

fn new_action_item(
    title: u32,
    desc: u32,
    action_hash: u32,
    disabled_reason: Option<u32>,
) -> *mut u8 {
    let preview_hash = if action_hash == ACT_RUN_BENCHMARK {
        0
    } else {
        action_hash
    };
    let mut hdr = make_header(
        (&raw const VT_ACTION_MAIN) as *const usize,
        title,
        desc,
        preview_hash,
        disabled_reason.unwrap_or_default(),
        TPL_ACTION,
        0,
        disabled_reason.is_some(),
    );
    if disabled_reason.is_none() {
        hdr.action_hash = action_hash;
    }
    Box::into_raw(Box::new(PengActionItem { hdr })) as *mut u8
}

static BENCHMARK_REASONS: Mutex<Vec<CString>> = Mutex::new(Vec::new());

fn benchmark_reason_hash(why: String) -> u32 {
    let Ok(reason) = CString::new(why) else {
        return H_DIS_BENCHMARK;
    };
    // Keep strings allocated because the native view can retain the CText pointer.
    let mut reasons = BENCHMARK_REASONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(index) = reasons.iter().position(|existing| existing == &reason) {
        return H_BENCHMARK_REASON_BASE + index as u32;
    }
    let Ok(index) = u16::try_from(reasons.len()) else {
        return H_DIS_BENCHMARK;
    };
    reasons.push(reason);
    H_BENCHMARK_REASON_BASE + u32::from(index)
}

fn benchmark_reason_text(hash: u32) -> Option<*const u8> {
    let index = hash.checked_sub(H_BENCHMARK_REASON_BASE)?;
    let reasons = BENCHMARK_REASONS.lock().unwrap_or_else(|e| e.into_inner());
    reasons.get(index as usize).map(|reason| reason.as_ptr().cast())
}

fn new_benchmark_item(availability: BenchmarkAvailability) -> *mut u8 {
    let (disabled_reason, reason) = match availability {
        BenchmarkAvailability::Available => (None, None),
        BenchmarkAvailability::Unavailable(why) => (Some(benchmark_reason_hash(why.clone())), Some(why)),
    };
    let item = new_action_item(
        H_OPT_RUN_BENCHMARK,
        disabled_reason.unwrap_or(H_DESC_RUN_BENCHMARK),
        ACT_RUN_BENCHMARK,
        disabled_reason,
    );
    let hdr = unsafe { &(*item.cast::<PengActionItem>()).hdr };
    tracing::info!(
        target: "pengvin_menu",
        available = disabled_reason.is_none(),
        reason = reason.as_deref().unwrap_or(""),
        preview = format_args!("{:#x}", hdr.preview_hash),
        action = format_args!("{:#x}", hdr.action_hash),
        disabled = format_args!("{:#x}", hdr.disabled_hash),
        state = hdr.state,
        "Pause menu: Run benchmark row built"
    );
    item
}

/// The settings of group `group` of `GROUPS`.
fn group_sids(group: usize) -> std::ops::Range<u32> {
    let before: usize = GROUPS[..group].iter().map(|group| group.keys.len()).sum();
    let first = FIRST_SID + before as u32;
    first..first + GROUPS[group].keys.len() as u32
}

/// A graphics row is a stepper over its list; one a `--set` pins is greyed out, the footer naming why.
fn new_graphics_item(sid: u32, row: &MenuRow) -> *mut u8 {
    let index = sid - FIRST_SID;
    let last = row.labels.len() as i32 - 1;
    let desc = graphics_desc(sid, row.selected);
    new_int_item(H_GFX_TITLE + index, desc, sid, row.selected as i32, 0, last, 1, row.pinned, H_DIS_PINNED)
}

fn graphics_loaded() -> bool {
    graphics::row(FIRST_SID).is_some()
}

/// Whether `key` of graphics group `group` gets a row there: group 0 is the preset, on top of the tab; the
/// others list only what the layout leaves to Advanced, the rest having rows of their own elsewhere.
fn graphics_row_shown(group: usize, key: &str) -> bool {
    group == 0 || crate::settings::layout::advanced(key)
}

/// The rows of group `group` as one section of the tab.
unsafe fn push_graphics_group(base: usize, items: usize, group: usize, sort_order: u32) {
    if !graphics_loaded() {
        return;
    }
    unsafe {
        let get_sec: extern "win64" fn(usize, *const SectionKey) -> *mut SectionVec =
            std::mem::transmute(base + FN_GET_OR_CREATE_SEC_RVA);
        let section = get_sec(items, &SectionKey { hash: H_GFX_GROUP + group as u32, sort_order });
        for sid in group_sids(group) {
            if !graphics_row_shown(group, KEYS[(sid - FIRST_SID) as usize]) {
                continue;
            }
            if let Some(row) = graphics::row(sid) {
                push_item_to_section(base, section, new_graphics_item(sid, &row));
            }
        }
    }
}

unsafe extern "win64" fn hk_settings_on_exit(app: usize) {
    let was_pengvin = PENGVIN_PAGE_ACTIVE.swap(false, Ordering::SeqCst);
    if was_pengvin {
        pengvin_loader::mods::cancel_hotkey_capture();
        set_mods_view(ModsView::Root);
        if let Ok(mut snap) = MODS_SUBVIEW_SNAPSHOT.lock() {
            *snap = ModsSubviewSnapshot::Root;
        }
        if let Ok(mut order) = MODS_ROOT_ORDER.lock() {
            order.clear();
        }
        if let Ok(mut titles) = MOD_HOTKEY_TITLE_TEXTS.lock() {
            titles.clear();
        }
        if let Ok(mut hk_rows) = ACTIVE_MOD_HOTKEY_ROWS.lock() {
            hk_rows.clear();
        }
        if let Ok(mut hk_nodes) = HOTKEY_TITLE_NODES.lock() {
            hk_nodes.clear();
        }
        if let Ok(mut choices) = MOD_CHOICE_OPTIONS.lock() {
            choices.clear();
        }
        SETTINGS_ACCEPT_APP.store(0, Ordering::Release);
        pengvin_hle::capture_settings_accept(None);
        pengvin_hle::capture_settings_back(None);
        config::finish_output(false);
        if let Ok(mut pending) = NATIVE_ACTION.lock() {
            pending.take();
        }
        ACTIVE_TAB_ID.store(0, Ordering::Release);
        PENDING_UI_REFRESH.store(false, Ordering::Release);
        PENDING_INFO_REFRESH.store(false, Ordering::Release);
        REPOLL_IN.store(0, Ordering::Release);
        if let Ok(mut rows) = TAB_TITLES.lock() {
            rows.clear();
            rows.shrink_to_fit();
        }
        if let Ok(mut map) = ROW_SID_MAP.lock() {
            map.clear();
            map.shrink_to_fit();
        }
        if let Ok(mut titles) = ROW_TITLE_NODES.lock() {
            titles.clear();
            titles.shrink_to_fit();
        }
        if let Ok(mut items) = ACTIVE_TAB_ITEMS.lock() {
            items.clear();
            items.shrink_to_fit();
        }
        // The totals too while the nodes are still there: a pooled widget must not reach the stock menu without one.
        sync_totals(false);
        if let Ok(mut counters) = COUNTERS.lock() {
            counters.clear();
            counters.shrink_to_fit();
        }
        // Reset theme tracking before `orig(app)` frees the Settings page nodes, so freed `fwuiNode` pointers are never touched.
        super::theme::on_settings_exit();
    }

    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_ON_EXIT.load(Ordering::Acquire)) };
    orig(app);

    if was_pengvin {
        draft::finish();
        let saved = config::save_if_dirty();
        super::log(&format!(
            "[Morfin] Exited Morfin page (saved_on_exit={saved}) -> stock Settings & purple background restored"
        ));
    }
}

/// Runs `edit` on row `sid`; a graphics row's new value or help is read again, the tab staying as it is.
fn edit_row<T>(sid: u32, edit: impl FnOnce() -> T) -> T {
    let shown = || is_graphics_sid(sid).then(|| graphics::row(sid)).flatten();
    let before = shown();
    let out = edit();
    if let Some((before, row)) = before.zip(shown())
        && let Ok(items) = ACTIVE_TAB_ITEMS.lock()
        && let Some(&(_, ptr, _)) = items.iter().find(|item| item.0 == sid)
        && describe_value(unsafe { &mut *(ptr as *mut PengItemHeader) }, sid, &before.help, &row)
    {
        PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
    }
    out
}

/// Points a graphics row's description at what it shows now; true when the panel has to read it again.
fn describe_value(hdr: &mut PengItemHeader, sid: u32, help_before: &str, row: &MenuRow) -> bool {
    let mut desc = graphics_desc(sid, row.selected);
    // The panel skips a hash it holds: new help under the same value takes the last one, which no list reaches.
    if row.help != help_before && desc == hdr.desc_hash {
        desc = graphics_desc(sid, GFX_MAX_CHOICES as usize - 1);
    }
    std::mem::replace(&mut hdr.desc_hash, desc) != desc
}

fn sid_part(sid: u32) -> usize {
    (sid - SID_RT_REFLECTIONS) as usize
}

/// What the Ray Tracing row shows: Off for the whole run while the structures were not loaded.
fn ray_tracing_shown() -> i32 {
    if pengvin_gpu::host_rt::ray_tracing_loaded() { draft::ray_tracing() } else { 1 }
}

/// What a part's row shows: whether its rays are traced now, so On and Off show every part on and off.
fn rt_part_shown(part: usize) -> bool {
    match ray_tracing_shown() {
        0 => true,
        2 => draft::ray_traced(part),
        _ => false,
    }
}

/// A part's row is switchable only in Custom, and says why not otherwise.
fn rt_part_lock() -> (bool, u32) {
    if !pengvin_gpu::host_rt::ray_tracing_loaded() {
        (true, H_DIS_RT_NOT_LOADED)
    } else if draft::ray_tracing() != 2 {
        (true, H_DIS_NEED_RT_CUSTOM)
    } else {
        (false, 0)
    }
}

/// The FSR 4 Model row takes changes only while AMD FSR 4 upscales.
fn fsr4_model_open(backend: i32) -> bool {
    backend == UpscalerBackend::Fsr4 as i32
}

fn sharpness_open(backend: i32) -> bool {
    backend == UpscalerBackend::Fsr4 as i32 || backend == UpscalerBackend::Fsr3 as i32
}

fn light_bar_slider_disabled() -> bool {
    draft::light_bar_level() != pengvin_loader::pad_effects::LightBarLevel::Custom as i32
}

fn sync_dependent_rows_in_place() {
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let ups = draft::upscaler_backend();
    let fg_model = draft::generation();

    for (sid, ptr, kind) in snapshot {
        if ptr < 0x10000 {
            continue;
        }
        unsafe {
            match (sid, kind) {
                (SID_OUT_RES, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    item.max = config::output_res_last();
                    if item.has_path != 0 {
                        item.value = config::output_res_preset().wrapping_add(1);
                        item.val_minus_min = item.value;
                        push_item_in_place(ptr, kind);
                    }
                }
                (SID_UPS_QUAL, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = ups == UpscalerBackend::Native as i32;
                    item.max = draft::quality_last();
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_UPS_OFF } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_FSR4_MODEL, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = !fsr4_model_open(ups);
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_NEED_FSR4 } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_TAA, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = ups != UpscalerBackend::Native as i32;
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_UPS_ACTIVE_AA } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_DLSS_PRESET, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = ups != UpscalerBackend::Dlss as i32;
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_NEED_DLSS_ACTIVE } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_SHARPNESS, ItemKind::Float) => {
                    let item = &mut *(ptr as *mut PengFloatItem);
                    let disabled = !sharpness_open(ups);
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_NEED_FSR } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_TRIGGER_STRENGTH, ItemKind::Float) => {
                    let item = &mut *(ptr as *mut PengFloatItem);
                    item.hdr.state = u8::from(!draft::adaptive_triggers());
                    push_item_in_place(ptr, kind);
                }
                (SID_FG_BACKEND, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = matches!(UpscalerBackend::from_i32(ups), UpscalerBackend::Native | UpscalerBackend::BuiltIn);
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_FRAME_GEN } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_FG_MODE, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let top = draft::multiplier_top(fg_model);
                    let (disabled, reason, new_max) = match fg_model {
                        0 => (true, H_DIS_FG_OFF, 2),
                        _ if top == 0 => (true, H_DIS_FSR3_2X_ONLY, 0),
                        _ => (false, 0, top),
                    };
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = reason;
                    item.max = new_max;
                    let target_val = draft::multiplier().min(new_max);
                    // Force a diff on value & max_minus_min so the stepper denominator and label update in place.
                    item.value = target_val.wrapping_add(1);
                    item.val_minus_min = target_val.wrapping_add(1);
                    item.max_minus_min = new_max.wrapping_add(1);
                    push_item_in_place(ptr, kind);
                }
                (SID_RT_REFLECTIONS..=SID_RT_SHADOWS, ItemKind::Bool) => {
                    let item = &mut *(ptr as *mut PengBoolItem);
                    let (disabled, reason) = rt_part_lock();
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = reason;
                    push_item_in_place(ptr, kind);
                }
                (SID_LIGHT_BAR_BRIGHTNESS, ItemKind::Float) => {
                    let item = &mut *(ptr as *mut PengFloatItem);
                    item.hdr.state = u8::from(light_bar_slider_disabled());
                    push_item_in_place(ptr, kind);
                }
                (SID_MBLUR_SCALE, ItemKind::Float) => {
                    let item = &mut *(ptr as *mut PengFloatItem);
                    let reason = blur_scale_disabled(draft::motion_blur());
                    item.hdr.state = u8::from(reason != 0);
                    item.hdr.disabled_hash = reason;
                    push_item_in_place(ptr, kind);
                }
                (SID_PERF_CORNER, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = !draft::perf_hud_shown();
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_PERF_HUD_OFF } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_PERF_SCALE | SID_PERF_ALPHA | SID_PERF_BACKGROUND, ItemKind::Float) => {
                    let item = &mut *(ptr as *mut PengFloatItem);
                    let (disabled, why) = perf_hud_row_disabled(sid);
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { why } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                _ => {}
            }
        }
    }
}

/// Focus has no callback we hook, so this samples it four times a second while the page is open and logs only moves.
fn probe_focused_row(app: usize) {
    static LAST: Mutex<(u32, i32, Option<std::time::Instant>)> = Mutex::new((0, -1, None));
    let now = std::time::Instant::now();
    let Ok(mut last) = LAST.lock() else { return };
    if last.2.is_some_and(|at| now.duration_since(at) < std::time::Duration::from_millis(250)) {
        return;
    }
    let tab = ACTIVE_TAB_ID.load(Ordering::Relaxed);
    let Some(focus) = read32(app + SETTINGS_VM + SETTINGS_VM_FOCUSED_ROW).map(|v| v as i32) else { return };
    if last.0 == tab && last.1 == focus {
        return;
    }
    *last = (tab, focus, Some(now));
    drop(last);
    let entry = ACTIVE_TAB_ITEMS
        .lock()
        .ok()
        .and_then(|items| usize::try_from(focus).ok().and_then(|i| items.get(i).copied()));
    let (title, action) = entry.map_or((0, 0), |(_, ptr, _)| {
        (read32(ptr + 0x1c).unwrap_or(0), read32(ptr + 0x2c).unwrap_or(0))
    });
    tracing::debug!(
        target: "pengvin_menu",
        tab = format_args!("{tab:#x}"),
        focus,
        title = format_args!("{title:#x}"),
        action = format_args!("{action:#x}"),
        "Pause menu: focused row"
    );
}

static LIVE_STATE: AtomicU32 = AtomicU32::new(0);
static LIVE_TEXT: AtomicU32 = AtomicU32::new(0);

/// What the rows of the open tab are built from: a change rebuilds the tab, which puts the focus back on its first
/// row, so only what adds, removes or retitles a row is here. Run Benchmark checks again when pressed.
fn live_state() -> u32 {
    1 | ((draft::window_mode() as u32) << 1)
        | (u32::from(pengvin_gpu::light::capturing()) << 5)
        | (u32::from(pengvin_gpu::frame_generation_can_run()) << 2)
        | (u32::from(config::frame_generation()) << 3)
}

/// What the descriptions are built from (VSync's advice): a change re-reads them and keeps the focus.
fn live_text() -> u32 {
    let vsync = pengvin_gpu::vk::swapchain::vsync_advice_context();
    let fixed_hz = match vsync.refresh {
        pengvin_gpu::vk::swapchain::RefreshSupport::Fixed(Some(hz)) => hz.min(0xFFFF),
        pengvin_gpu::vk::swapchain::RefreshSupport::Fixed(None) => 0xFFFF,
        pengvin_gpu::vk::swapchain::RefreshSupport::Unknown
        | pengvin_gpu::vk::swapchain::RefreshSupport::Variable => 0,
    };
    1 | ((draft::window_mode() as u32) << 1)
        | (u32::from(pengvin_gpu::light::capturing()) << 5)
        | (u32::from(pengvin_gpu::frame_generation_can_run()) << 2)
        | (u32::from(config::frame_generation()) << 3)
        | (u32::from(draft::display_changed() || draft::picked_lod_scale()) << 4)
        | (u32::from(vsync.wayland_mailbox) << 6)
        | (fixed_hz << 7)
}

unsafe extern "win64" fn hk_settings_update(app: usize) {
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_UPDATE.load(Ordering::Acquire)) };
    orig(app);
    if SETTINGS_ACCEPT_APP.load(Ordering::Acquire) == app {
        let native = NATIVE_ACTION.lock().ok().and_then(|mut pending| pending.take());
        let native = native.and_then(|target| {
            native_action(app, target.action).filter(|(current, _)| *current == target)
        });
        dispatch_focused_action(
            native,
            pengvin_hle::pop_settings_accept_press,
            || focused_action(app),
            handle_action_hash,
        );
    }
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        if pengvin_hle::take_settings_back_press() {
            if in_mods_subview() {
                pengvin_loader::mods::cancel_hotkey_capture();
                set_mods_view(ModsView::Root);
                PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
                PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
            } else {
                super::menu::push_resolution_confirm_modal();
            }
        }
        if tracing::enabled!(target: "pengvin_menu", tracing::Level::DEBUG) {
            probe_focused_row(app);
        }
        let live = live_state();
        let previous = LIVE_STATE.swap(live, Ordering::Relaxed);
        if previous != 0 && previous != live {
            PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
        }
        let text = live_text();
        let previous = LIVE_TEXT.swap(text, Ordering::Relaxed);
        if previous != 0 && previous != text {
            PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
        }
        if ACTIVE_TAB_ID.load(Ordering::Acquire) == TAB_MODS_ID
            && pengvin_loader::mods::take_settings_dirty()
        {
            sync_or_refresh_mods_tab();
        }
        let reread = PENDING_INFO_REFRESH.swap(false, Ordering::SeqCst);
        if PENDING_UI_REFRESH.swap(false, Ordering::SeqCst) {
            let base = GAME_BASE.load(Ordering::Relaxed);
            let select_tab: extern "win64" fn(usize) =
                unsafe { std::mem::transmute(base + FN_SELECT_TAB_RVA) };
            select_tab(app + 0x80);
            super::log("[Morfin] Refreshed active Morfin tab");
        } else if let Ok(left) = REPOLL_IN.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            && (left - 1).is_multiple_of(REPOLL_PASS_UPDATES)
        {
            unsafe { repoll_active_tab_steppers() };
        }
        if reread {
            let base = GAME_BASE.load(Ordering::Relaxed);
            let refresh_info: extern "win64" fn(usize) =
                unsafe { std::mem::transmute(base + FN_REFRESH_INFO_RVA) };
            refresh_info(app + SETTINGS_VM);
        }
        sync_totals(true);
    }
}

fn capture_focused_action() -> Result<SettingsAcceptTarget, &'static str> {
    focused_action(SETTINGS_ACCEPT_APP.load(Ordering::Acquire)).map(|(target, _)| target)
}

fn check_action_page(app: usize) -> Result<(), &'static str> {
    if app == 0 || !is_active() || !super::menu::pause_is_open()
        || SETTINGS_ACCEPT_APP.load(Ordering::Acquire) != app
    {
        return Err("page_detached");
    }
    if pengvin_loader::mods::hotkey_capture_active() {
        return Err("capturing_hotkey");
    }
    if sys::peek(app + SETTINGS_APP_STATE, 1).as_deref() != Some(&[SETTINGS_APP_ACTIVE])
        || !pengvin_win32::window::focused()
        || pengvin_loader::mods::captures(0x0d)
    {
        return Err("page_inactive");
    }
    Ok(())
}

pub(super) fn queue_native_action(hash: u32) -> bool {
    let is_known = matches!(
        hash,
        ACT_RUN_BENCHMARK | ACT_LOG_DIAG | ACT_CAPTURE | ACT_MOD_NAV_BACK | ACT_MOD_NAV_CONFLICTS
    ) || mod_button_config_id(hash).is_some()
        || mod_hotkey_action_id(hash).is_some()
        || mod_nav_open_index(hash).is_some();
    if !is_known {
        return false;
    }
    let app = SETTINGS_ACCEPT_APP.load(Ordering::Acquire);
    let Some((target, _)) = native_action(app, hash) else {
        return false;
    };
    let Ok(mut pending) = NATIVE_ACTION.lock() else {
        return false;
    };
    pending.get_or_insert(target);
    true
}

fn native_action(app: usize, hash: u32) -> Option<(SettingsAcceptTarget, u32)> {
    check_action_page(app).ok()?;
    let items = ACTIVE_TAB_ITEMS.lock().ok()?;
    let tab = ACTIVE_TAB_ID.load(Ordering::Acquire);
    if tab == 0 {
        return None;
    }
    let page = PAGE_OPEN_COUNT.load(Ordering::Relaxed);
    bound_action(&items, page, tab, hash)
}

fn bound_action(
    items: &[(u32, usize, ItemKind)],
    page: u64,
    tab: u32,
    hash: u32,
) -> Option<(SettingsAcceptTarget, u32)> {
    items.iter().copied().enumerate().find_map(|(row, item)| {
        let (action, title) = read_action_row(Some(item)).ok()?;
        (action == hash).then_some((SettingsAcceptTarget { page, tab, row: row as u32, action }, title))
    })
}

fn focused_action(app: usize) -> Result<(SettingsAcceptTarget, u32), &'static str> {
    check_action_page(app)?;
    let items = ACTIVE_TAB_ITEMS.lock().map_err(|_poisoned| "rows_unreadable")?;
    let tab = ACTIVE_TAB_ID.load(Ordering::Acquire);
    if tab == 0 {
        return Err("tab_unavailable");
    }
    let row = read32(app + SETTINGS_VM + SETTINGS_VM_FOCUSED_ROW).ok_or("focus_unreadable")?;
    let (action, title) = read_action_row(items.get(row as usize).copied())?;
    let page = PAGE_OPEN_COUNT.load(Ordering::Relaxed);
    Ok((SettingsAcceptTarget { page, tab, row, action }, title))
}

fn read_action_row(item: Option<(u32, usize, ItemKind)>) -> Result<(u32, u32), &'static str> {
    let Some((_, item, ItemKind::Action)) = item else { return Err("no_action_focused") };
    let state = read32(item + std::mem::offset_of!(PengItemHeader, state)).ok_or("row_unreadable")?;
    let action = read32(item + std::mem::offset_of!(PengItemHeader, action_hash)).ok_or("row_unreadable")?;
    if state as u8 != 0 || action == 0 {
        return Err("action_unavailable");
    }
    let title = read32(item + std::mem::offset_of!(PengItemHeader, title_hash)).unwrap_or(0);
    Ok((action, title))
}

fn dispatch_focused_action(
    native: Option<(SettingsAcceptTarget, u32)>,
    mut next_press: impl FnMut() -> Option<SettingsAcceptPress>,
    mut focused_action: impl FnMut() -> Result<(SettingsAcceptTarget, u32), &'static str>,
    dispatch: impl FnOnce(u32) -> bool,
) {
    if let Some((target, title)) = native {
        let handled = dispatch(target.action);
        tracing::debug!(target: "pengvin_menu", ?target, title, handled, "Native settings action dispatched");
        return;
    }
    while let Some(SettingsAcceptPress { input, target }) = next_press() {
        let reason = match focused_action() {
            Ok((current, _)) if current.page != target.page => "page_changed",
            Ok((current, _)) if current != target => "focused_row_changed",
            Err(reason) => reason,
            Ok((_, title)) => {
                let action = target.action;
                let handled = dispatch(action);
                tracing::info!(
                    target: "pengvin_menu",
                    ?input,
                    title = format_args!("{title:#x}"),
                    action = format_args!("{action:#x}"),
                    handled,
                    "PengVIn settings action dispatched"
                );
                return;
            }
        };
        tracing::info!(target: "pengvin_menu", ?input, ?target, reason, "PengVIn settings accept dropped");
    }
}

unsafe fn push_item_in_place(ptr: usize, kind: ItemKind) {
    if ptr < 0x10000 {
        return;
    }
    unsafe {
        let Some((has_path, path)) = binding(ptr, kind) else { return };
        if *has_path == 0 {
            return;
        }
        path.ptr = path.data.as_ptr();
        let path_ptr = (path as *const FwuiPath) as usize;
        match kind {
            ItemKind::Bool => push_binding_bool(ptr as *mut PengBoolItem, path_ptr),
            ItemKind::Float => push_binding_float(ptr as *mut PengFloatItem, path_ptr),
            ItemKind::Int => push_binding_int(ptr as *mut PengIntItem, path_ptr),
            ItemKind::Action => {}
        }
    }
}

/// The Motion Blur Strength row's grey-out reason: it needs motion blur on.
fn blur_scale_disabled(blur: bool) -> u32 {
    if blur { 0 } else { H_DIS_NEED_MBLUR }
}

/// Whether a performance overlay look row is greyed out, and the reason it shows: every look row needs the
/// overlay on, the background row a level with a panel.
fn perf_hud_row_disabled(sid: u32) -> (bool, u32) {
    if !draft::perf_hud_shown() {
        (true, H_DIS_PERF_HUD_OFF)
    } else if sid == SID_PERF_BACKGROUND && !draft::perf_hud_has_background() {
        (true, H_DIS_PERF_HUD_NO_PANEL)
    } else {
        (false, 0)
    }
}

fn restore_focused_item(vm: usize, tag: &str) {
    if pengvin_loader::mods::hotkey_capture_active() {
        return;
    }
    let focused_idx = read32(vm + 0x1b70).unwrap_or(0) as usize;
    let entry = ACTIVE_TAB_ITEMS
        .lock()
        .ok()
        .and_then(|v| v.get(focused_idx).copied());
    if ACTIVE_TAB_ID.load(Ordering::Acquire) == TAB_MODS_ID {
        if let Some((sid, ptr, kind)) = entry {
            if is_mod_config_sid(sid) {
                let id = mod_config_id(sid);
                if pengvin_loader::mods::reset_config_item(id) {
                    unsafe { push_item_in_place(ptr, kind) };
                    PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
                    super::log(&format!("[PengVIn] {tag} -> reset focused mod setting id={id}"));
                }
                return;
            }
            if kind == ItemKind::Action
                && let Some(action_hash) = read32(ptr + std::mem::offset_of!(PengItemHeader, action_hash))
                && let Some(action_id) = mod_hotkey_action_id(action_hash)
            {
                if pengvin_loader::mods::reset_action_hotkey(action_id) {
                    sync_mod_hotkeys_in_place();
                    super::log(&format!("[PengVIn] {tag} -> reset focused mod hotkey id={action_id}"));
                }
                return;
            }
        }
        return;
    }
    if let Some((sid, ptr, kind)) = entry
        && sid != 0 {
            edit_row(sid, || draft::reset_single(sid));
            unsafe { push_item_in_place(ptr, kind) };
            sync_dependent_rows_in_place();
            super::log(&format!(
                "[PengVIn] {tag} -> reset focused row[{focused_idx}] sid={sid} in-place"
            ));
            return;
        }
    super::log(&format!(
        "[PengVIn] {tag} -> row[{focused_idx}] is not a resettable PengVIn setting"
    ));
}

/// Shows every row of the open tab as the settings hold it now, after a change made outside its own widget.
pub(super) fn show_tab_in_place() {
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS.lock().map(|v| v.clone()).unwrap_or_default();
    for (sid, ptr, kind) in snapshot {
        if sid == 0 {
            continue;
        }
        if is_graphics_sid(sid)
            && let Some(row) = graphics::row(sid)
        {
            unsafe { (*(ptr as *mut PengItemHeader)).desc_hash = graphics_desc(sid, row.selected) };
        }
        unsafe { push_item_in_place(ptr, kind) };
    }
    PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
}

fn restore_current_tab_items(tag: &str) {
    if pengvin_loader::mods::hotkey_capture_active() {
        return;
    }
    if ACTIVE_TAB_ID.load(Ordering::Acquire) == TAB_MODS_ID {
        pengvin_loader::mods::reset_all_settings();
        pengvin_loader::mods::reset_all_hotkeys();
        PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
        PENDING_INFO_REFRESH.store(true, Ordering::SeqCst);
        super::log(&format!("[PengVIn] {tag} -> reset all mod settings and hotkeys"));
        return;
    }
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let mut reset_cnt = 0usize;
    for (sid, ptr, kind) in snapshot {
        if sid != 0 {
            edit_row(sid, || draft::reset_single(sid));
            unsafe { push_item_in_place(ptr, kind) };
            reset_cnt += 1;
        }
    }
    sync_dependent_rows_in_place();
    super::log(&format!(
        "[PengVIn] {tag} -> reset {reset_cnt} setting(s) on active PengVIn tab in-place (other tabs & official GTA VI settings untouched)"
    ));
}

/// The note a row's description gets when the value chosen now waits for the next launch.
fn boot_note(hash: u32) -> Option<String> {
    let st = super::boot_state()?;
    let current = match hash {
        H_DESC_FG_BACKEND | H_DESC_FG_MODE => return config::generation_note(draft::generation(), draft::multiplier()),
        H_DESC_UPS_ACTIVE => {
            let cur = draft::upscaler_backend();
            if st.fsr_missing && matches!(UpscalerBackend::from_i32(cur), UpscalerBackend::Fsr3 | UpscalerBackend::Fsr4) {
                return Some("FSR files missing. Install them in Setup.".to_owned());
            }
            if super::ultrawide::picked_upscaler_swaps_live(cur, draft::quality()) {
                return None;
            }
            if pengvin_hle::modules::fidelityfx::switching() {
                use pengvin_gpu::upscaler::{self, Provider};
                let current = match upscaler::dispatch().provider() {
                    Provider::Dlss => UpscalerBackend::Dlss,
                    Provider::Fsr3 => UpscalerBackend::Fsr3,
                    Provider::Fsr4 => UpscalerBackend::Fsr4,
                    Provider::Xess => UpscalerBackend::XeSS,
                    Provider::Unknown => return None,
                };
                if !matches!(UpscalerBackend::from_i32(cur), UpscalerBackend::Native | UpscalerBackend::BuiltIn) {
                    return (cur != current as i32).then(|| format!("Current: {}.", current.name()));
                }
                return Some(format!("Restart required. Current: {}.", current.name()));
            }
            let booted = config::on_this_gpu(st.upscaler);
            (cur != booted).then(|| UpscalerBackend::from_i32(booted).name().to_owned())
        }
        H_DESC_UPS_QUAL => {
            if super::ultrawide::picked_upscaler_swaps_live(draft::upscaler_backend(), draft::quality())
            {
                return None;
            }
            if draft::upscaler_backend() == UpscalerBackend::BuiltIn as i32 && crate::settings::get().display.render_scale.is_some() {
                return Some("Overridden by Render Scale.".to_owned());
            }
            (st.upscaler != UpscalerBackend::Native as i32 && draft::quality() != st.quality)
                .then(|| config::quality_name(st.upscaler, st.quality).to_owned())
        }
        H_DESC_ASPECT => (config::aspect_ratio() != st.aspect).then(|| config::aspect_ratio_name(st.aspect).to_owned()),
        H_DESC_FPS_CAP => {
            let booted = crate::settings::get().display.frame_interval;
            let cur = draft::frame_rate_interval();
            if shared::rate_waits_for_restart(cur, booted) {
                Some(shared::rate_name(booted))
            } else if !shared::slider_holds(cur) {
                return Some(format!("Current: {}. Moving the slider replaces this setting.", shared::rate_name(cur)));
            } else {
                None
            }
        }
        H_DESC_HUD if st.use_vi_ultrawide => {
            if draft::hud_scale() == st.hud_scale {
                return Some("Changes apply on the next launch.".to_owned());
            }
            Some(format!("{:.0}%", st.hud_scale * 100.0))
        }
        H_DESC_DOF => {
            let active = crate::title::depth_of_field_active();
            (draft::depth_of_field() != active).then(|| if active { "On" } else { "Off" }.to_owned())
        }
        H_DESC_OUT_RES => (!config::picked_output_changes_live()).then(|| {
            let (w, h) = config::live_output();
            format!("{w}x{h}")
        }),
        _ => None,
    }?;
    Some(format!("Restart required. Current: {current}."))
}

/// The config.toml key of a row the menu shares with it.
fn shared_key(hash: u32) -> Option<&'static str> {
    match hash {
        H_DESC_WIN_MODE => Some(shared::FULLSCREEN),
        H_DESC_OUT_RES => Some(shared::OUTPUT),
        H_DESC_FPS_CAP => Some(shared::FRAME_INTERVAL),
        H_DESC_VSYNC => Some(shared::VSYNC),
        H_DESC_UPS_ACTIVE => Some(shared::UPSCALER),
        H_DESC_UPS_QUAL => Some(shared::UPSCALER_QUALITY),
        H_DESC_FSR4_MODEL => Some(shared::FSR4_MODEL),
        H_DESC_DLSS_PRESET => Some(shared::DLSS_PRESET),
        H_DESC_FRAME_GEN | H_DESC_FG_BACKEND => Some(shared::FRAME_GENERATION),
        H_DESC_FG_MODE => Some(shared::MULTIPLIER),
        H_DESC_FRAME_START => Some(shared::FRAME_START),
        H_DESC_VIGNETTE => Some(shared::VIGNETTE),
        H_DESC_REFRESH_SLOTS => Some(shared::REFRESH_SLOTS),
        H_DESC_DOF => Some(shared::DEPTH_OF_FIELD),
        H_DESC_HEAT_HAZE => Some(shared::HEAT_HAZE),
        H_DESC_COLOUR_FILTER => Some(shared::COLOUR_FILTER),
        H_DESC_TEX_DETAIL => Some(shared::TEXTURE_DETAIL),
        H_DESC_RAY_TRACING => Some(shared::RAY_TRACING),
        H_DESC_RT_REFLECTIONS => Some(shared::RAY_TRACED[0]),
        H_DESC_RT_LIGHTING => Some(shared::RAY_TRACED[1]),
        H_DESC_RT_SHADOWS => Some(shared::RAY_TRACED[2]),
        H_DESC_LOD => Some(shared::LOD_SCALE),
        H_DESC_TREE_LOD => Some(shared::TREE_LOD),
        H_DESC_GRASS => Some(shared::GRASS_LOD),
        H_DESC_SMALL_OBJECTS => Some(shared::SMALL_OBJECTS),
        H_DESC_MBLUR => Some(shared::MOTION_BLUR),
        H_DESC_MBLUR_SCALE => Some(shared::MOTION_BLUR_SCALE),
        _ => None,
    }
}

/// The note a shared row's description gets when this run's `--set` gives its key.
fn pinned_note(hash: u32) -> Option<&'static str> {
    let key = shared_key(hash)?;
    let pinned = config::pinned(key)
        || (hash == H_DESC_DLSS_PRESET && config::pinned(shared::RECONSTRUCTION));
    pinned.then_some("Launch options override saved settings.")
}

fn live_note(hash: u32) -> Option<String> {
    match hash {
        H_DESC_VSYNC => shared::VsyncAdvice::from_context(pengvin_gpu::vk::swapchain::vsync_advice_context())
            .map(shared::VsyncAdvice::description),
        _ => None,
    }
}

fn dynamic_desc(hash: u32) -> Option<*const u8> {
    let notes: Vec<String> = boot_note(hash).into_iter().chain(live_note(hash)).chain(pinned_note(hash).map(str::to_owned)).collect();
    let help = own_text(hash).and_then(|text| std::str::from_utf8(text.strip_suffix(b"\0").unwrap_or(text)).ok()).unwrap_or("");
    help_with_notes(help, &notes).map(|text| intern(&text).as_ptr())
}

/// A row's help, then its notes, one per line; `None` without notes, so the help shows as it is.
fn help_with_notes(help: &str, notes: &[String]) -> Option<String> {
    if notes.is_empty() {
        return None;
    }
    Some(std::iter::once(help).filter(|help| !help.is_empty()).chain(notes.iter().map(String::as_str)).collect::<Vec<_>>().join("\n"))
}

unsafe extern "win64" fn hk_ctext_get(ctx: usize, hash: u32, flag: u32) -> *const u8 {
    if hash & 0xffff_0000 == H_BENCHMARK_REASON_BASE
        && let Some(reason) = benchmark_reason_text(hash)
    {
        return reason;
    }
    if (hash & 0xffff_0000) == 0x5056_0000 {
        match hash {
            H_DESC_ABOUT_VER => return about_strings().ver_desc.as_ptr(),
            H_DESC_ABOUT_BUILD => return about_strings().build_desc.as_ptr(),
            H_DESC_ABOUT_TITLE => return about_strings().title_desc.as_ptr(),
            H_DESC_ABOUT_GPU => return about_strings().gpu_desc.as_ptr(),
            _ if matches!(hash, H_DESC_ASPECT | H_DESC_HUD) || shared_key(hash).is_some() => {
                if let Some(p) = dynamic_desc(hash) {
                    return p;
                }
            }
            _ => {}
        }
    }
    if let Some(text) = own_text(hash) {
        return text.as_ptr();
    }
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) && hash == SETTINGS_PAGE_HEADER_HASH {
        return PENGVIN_HEADER_CSTR.as_ptr();
    }
    let orig: extern "win64" fn(usize, u32, u32) -> *const u8 =
        unsafe { std::mem::transmute(ORIG_CTEXT_GET.load(Ordering::Acquire)) };
    orig(ctx, hash, flag)
}

unsafe extern "win64" fn hk_uiflow_trigger_event(flow: usize, event_hash: u32) -> u8 {
    let active = is_active();
    if active && queue_native_action(event_hash) {
        return 1;
    }
    let orig: extern "win64" fn(usize, u32) -> u8 =
        unsafe { std::mem::transmute(ORIG_UIFLOW_TRIGGER.load(Ordering::Acquire)) };
    let result = orig(flow, event_hash);
    if active || super::menu::pause_is_open() {
        tracing::debug!(
            target: "pengvin_menu",
            flow = format_args!("{flow:#x}"),
            event = format_args!("{event_hash:#x}"),
            pengvin_page = active,
            handled = result != 0,
            "Pause menu: UIFlow::TriggerEvent"
        );
    }
    if active && config::verbose_logging() {
        super::log(&format!("[PengVIn] UIFlow::TriggerEvent(flow={flow:#x}, hash={event_hash:#x})"));
    }
    result
}

/// Each tab's id and title: the launcher's groups that have rows here, then Diagnostics when asked for.
fn menu_tabs(diagnostics: bool, mods: bool) -> impl Iterator<Item = (u32, u32)> {
    [
        (TAB_GENERAL_ID, H_TAB_GENERAL),
        (TAB_DISPLAY_ID, H_TAB_DISPLAY),
        (TAB_GRAPHICS_ID, H_TAB_GRAPHICS),
        (TAB_INPUT_ID, H_TAB_INPUT),
        (TAB_OVERLAYS_ID, H_TAB_OVERLAYS),
    ]
        .into_iter()
        .chain(mods.then_some((TAB_MODS_ID, H_TAB_MODS)))
        .chain(diagnostics.then_some((TAB_ADVANCED_ID, H_TAB_ADVANCED)))
}

/// The row of a setting the pause menu lists by its config key, pushed to `section` when it loaded.
unsafe fn push_listed(base: usize, section: *mut SectionVec, key: &str) {
    if let Some(sid) = graphics::listed_sid(key)
        && let Some(row) = graphics::row(sid)
    {
        unsafe { push_item_to_section(base, section, new_graphics_item(sid, &row)) };
    }
}

unsafe extern "win64" fn hk_populate_tabs(vm: usize) {
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        let orig: extern "win64" fn(usize) =
            unsafe { std::mem::transmute(ORIG_POPULATE_TABS.load(Ordering::Acquire)) };
        orig(vm);
        return;
    }
    config::reconcile_with_gpu_caps();

    let base = GAME_BASE.load(Ordering::Relaxed);
    unsafe {
        let clear_tabs: extern "win64" fn(usize) =
            std::mem::transmute(base + FN_CLEAR_TABS_RVA);
        clear_tabs(vm + 0xed8);

        let get_db_mgr: extern "win64" fn() -> usize =
            std::mem::transmute(base + FN_GET_DB_MGR_RVA);
        let db_mgr = get_db_mgr();
        let prop_hash = TAB_RESET_PROP_HASH;
        let reset_idx: extern "win64" fn(usize, i32, usize, usize, *const u32) =
            std::mem::transmute(base + FN_RESET_TAB_IDX_RVA);
        reset_idx(vm + 0x1b6c, -1, db_mgr, vm + 0xe00, &prop_hash);

        let add_tab: extern "win64" fn(usize, *const u32, u32, u32, u32) =
            std::mem::transmute(base + FN_ADD_TAB_RVA);
        for (tab_id, title_hash) in menu_tabs(
            crate::settings::get().dev.menu_diagnostics,
            pengvin_loader::mods::has_settings_tab(),
        ) {
            add_tab(vm, &tab_id, title_hash, title_hash, TAB_LAYOUT_LIST);
        }
    }
    super::theme::tint_background();
    if config::verbose_logging() {
        super::log("[PengVIn] Settings tabs ready");
    }
    SETTINGS_ACCEPT_APP.store(vm - SETTINGS_VM, Ordering::Release);
}

unsafe extern "win64" fn hk_populate_for_tab(items: usize, tab_id_ptr: *const u32) {
    let orig: extern "win64" fn(usize, *const u32) =
        unsafe { std::mem::transmute(ORIG_POPULATE_FOR_TAB.load(Ordering::Acquire)) };
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        orig(items, tab_id_ptr);
        return;
    }
    let tab_id = if tab_id_ptr.is_null() { 0 } else { unsafe { *tab_id_ptr } };

    // Hide the tab from the input poll before native code frees its rows.
    let prev_tab = ACTIVE_TAB_ID.swap(0, Ordering::AcqRel);
    if let Ok(mut items_vec) = ACTIVE_TAB_ITEMS.lock() {
        items_vec.clear();
    }
    if let Ok(mut rows) = TAB_TITLES.lock() {
        rows.clear();
    }
    // Before the next tab's rows take these widgets; the ones that stay PengVIn rows are hidden again.
    sync_totals(false);
    let zero: u32 = 0;
    orig(items, &zero);
    if tab_id == 0 {
        return;
    }

    BENCHMARK_ACCEPT_ROW_TRACED.store(false, Ordering::Relaxed);
    if prev_tab == TAB_MODS_ID && tab_id != TAB_MODS_ID {
        pengvin_loader::mods::cancel_hotkey_capture();
        set_mods_view(ModsView::Root);
        if let Ok(mut snap) = MODS_SUBVIEW_SNAPSHOT.lock() {
            *snap = ModsSubviewSnapshot::Root;
        }
    }
    if let Ok(mut titles) = MOD_HOTKEY_TITLE_TEXTS.lock() {
        titles.clear();
    }
    if let Ok(mut hk_rows) = ACTIVE_MOD_HOTKEY_ROWS.lock() {
        hk_rows.clear();
    }
    if let Ok(mut hk_nodes) = HOTKEY_TITLE_NODES.lock() {
        hk_nodes.clear();
    }
    if prev_tab != tab_id {
        if let Ok(mut map) = ROW_SID_MAP.lock() {
            map.clear();
        }
        if let Ok(mut titles) = ROW_TITLE_NODES.lock() {
            titles.clear();
        }
    }

    let base = GAME_BASE.load(Ordering::Relaxed);
    let cc = compact_choices();

    unsafe {
        std::ptr::write_volatile((items + 0x22c) as *mut u32, tab_id);
        let get_sec: extern "win64" fn(usize, *const SectionKey) -> *mut SectionVec =
            std::mem::transmute(base + FN_GET_OR_CREATE_SEC_RVA);

        LIVE_STATE.store(live_state(), Ordering::Relaxed);
        match tab_id {
            TAB_GENERAL_ID => {
                let benchmark = get_sec(items, &SectionKey { hash: H_SEC_BENCHMARK, sort_order: 110 });
                push_item_to_section(base, benchmark, new_benchmark_item(benchmark_availability()));
                let game = get_sec(items, &SectionKey { hash: H_SEC_GAME, sort_order: 100 });
                for key in ["audio.mute", "audio.speakers", "title.skip_bink", "title.turkish_subtitles", "title.add_ons", "title.first_person", "title.splash"] {
                    push_listed(base, game, key);
                }
                let shaders = get_sec(items, &SectionKey { hash: H_SEC_SHADERS, sort_order: 90 });
                push_listed(base, shaders, "run.warm_objects");
                push_listed(base, shaders, "display.fast_shaders");
            }
            TAB_DISPLAY_ID => {
                let win_val = draft::window_mode().min(1);
                let s1 = get_sec(items, &SectionKey { hash: H_SEC_DISPLAY, sort_order: 100 });
                push_item_to_section(base, s1, new_int_item(H_OPT_WIN_MODE, H_DESC_WIN_MODE, SID_WIN_MODE, win_val, 0, 1, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(H_OPT_ASPECT, H_DESC_ASPECT, SID_ASPECT_RATIO, config::aspect_ratio(), 0, config::LAST_ASPECT, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(H_OPT_OUT_RES, H_DESC_OUT_RES, SID_OUT_RES, config::output_res_preset(), 0, config::output_res_last(), 1, false, 0));
                push_listed(base, s1, "display.window_system");
                push_item_to_section(base, s1, new_float_item(H_OPT_FPS_CAP, H_DESC_FPS_CAP, SID_FPS_CAP, draft::frame_rate_position(), 0.0, shared::slider_top(), 1.0, false, 0));
                push_item_to_section(base, s1, new_bool_item(H_OPT_VSYNC, H_DESC_VSYNC, SID_VSYNC, draft::vsync_enabled(), false, 0));
                push_item_to_section(base, s1, new_int_item(H_OPT_FRAME_START, H_DESC_FRAME_START, SID_FRAME_START, draft::frame_start(), 0, config::frame_start_last(), 1, false, 0));
                push_listed(base, s1, "display.frame_latency");

                let picture = get_sec(items, &SectionKey { hash: H_SEC_PICTURE, sort_order: 95 });
                push_item_to_section(base, picture, new_float_item(H_OPT_GAMMA, H_DESC_GAMMA, SID_GAMMA, draft::gamma(), 0.0, 30.0, 1.0, false, 0));

                let s2 = get_sec(items, &SectionKey { hash: H_SEC_CAMERA_HUD, sort_order: 90 });
                for cam in gameplay_fov::Cam::ALL {
                    let (sid, degrees) = fov_row(cam);
                    push_item_to_section(base, s2, new_int_item(gameplay_fov::title_hash(cam), gameplay_fov::desc_hash(cam), sid, gameplay_fov::index_of_degrees(degrees), 0, gameplay_fov::OPTIONS as i32 - 1, 1, false, 0));
                }
                push_item_to_section(base, s2, new_float_item(H_OPT_HUD, H_DESC_HUD, SID_HUD, draft::hud_scale(), 0.8, 1.5, 0.05, false, 0));
                if super::hook::minimap_zoom_available() {
                    push_item_to_section(base, s2, new_int_item(H_OPT_MINIMAP_ZOOM, H_DESC_MINIMAP_ZOOM, SID_MINIMAP_ZOOM, draft::minimap_zoom(), 1, 10, 1, false, 0));
                }

                let hdr = get_sec(items, &SectionKey { hash: H_SEC_HDR, sort_order: 80 });
                push_item_to_section(base, hdr, new_int_item(H_OPT_HDR_MODE, H_DESC_HDR_MODE, SID_HDR_MODE, draft::hdr_mode(), 0, LBL_HDR_MODE.len() as i32 - 1, 1, false, 0));
                push_listed(base, hdr, "display.hdr_peak");
                push_listed(base, hdr, "display.hdr_ui_white");
            }
            TAB_GRAPHICS_ID => {
                push_graphics_group(base, items, 0, 110);

                let active_ups = draft::upscaler_backend();
                let ups_is_off = active_ups == UpscalerBackend::Native as i32;
                let ups_max = (cc.upscalers.len().saturating_sub(1)) as i32;

                let s1 = get_sec(items, &SectionKey { hash: H_SEC_UPSCALER, sort_order: 100 });
                push_item_to_section(base, s1, new_int_item(H_OPT_UPS_ACTIVE, H_DESC_UPS_ACTIVE, SID_UPS_ACTIVE, upscaler_compact_idx(active_ups), 0, ups_max, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(H_OPT_UPS_QUAL, H_DESC_UPS_QUAL, SID_UPS_QUAL, draft::quality(), 0, draft::quality_last(), 1, ups_is_off, H_DIS_UPS_OFF));
                push_listed(base, s1, "display.render_scale");
                // With the upscaler off at launch AMD's DLL loads at its first use, so the row stands on FidelityFX serving.
                if pengvin_hle::modules::fidelityfx::models::hooked() || pengvin_hle::modules::fidelityfx::serving() {
                    push_item_to_section(base, s1, new_int_item(H_OPT_FSR4_MODEL, H_DESC_FSR4_MODEL, SID_FSR4_MODEL, draft::fsr4_model(),
                        0, LBL_FSR4_MODEL.len() as i32 - 1, 1, !fsr4_model_open(active_ups), H_DIS_NEED_FSR4));
                }
                push_item_to_section(base, s1, new_float_item(H_OPT_SHARPNESS, H_DESC_SHARPNESS, SID_SHARPNESS, draft::fsr_sharpness(),
                    0.0, 1.0, 0.05, !sharpness_open(active_ups), H_DIS_NEED_FSR));
                if cc.upscalers.contains(&UpscalerBackend::Dlss) && config::dlss_last() > 0 {
                    push_item_to_section(base, s1, new_int_item(H_OPT_DLSS_PRESET, H_DESC_DLSS_PRESET, SID_DLSS_PRESET,
                        draft::dlss_preset(), 0, config::dlss_last(), 1, active_ups != UpscalerBackend::Dlss as i32, H_DIS_NEED_DLSS_ACTIVE));
                }
                push_item_to_section(base, s1, new_int_item(H_OPT_TAA, H_DESC_TAA, SID_TAA, config::title_taa(draft::taa_mode(), active_ups), 0, 2, 1, !ups_is_off, H_DIS_UPS_ACTIVE_AA));

                let frame_generation = get_sec(items, &SectionKey { hash: H_SEC_FRAMEGEN, sort_order: 95 });
                let fg = draft::generation();
                let disabled = ups_is_off || active_ups == UpscalerBackend::BuiltIn as i32;
                push_item_to_section(base, frame_generation, new_int_item(H_OPT_FG_BACKEND, H_DESC_FG_BACKEND, SID_FG_BACKEND,
                    fg_backend_compact_idx(fg), 0, cc.fg_backends.len() as i32 - 1, 1, disabled, H_DIS_FRAME_GEN));
                push_item_to_section(base, frame_generation, new_int_item(H_OPT_FG_MODE, H_DESC_FG_MODE, SID_FG_MODE,
                    draft::multiplier(), 0, draft::multiplier_top(fg), 1, !config::variable_multiplier(fg),
                    if fg == 1 { H_DIS_FSR3_2X_ONLY } else { H_DIS_FG_OFF }));
                push_item_to_section(base, frame_generation, new_bool_item(H_OPT_REFRESH_SLOTS, H_DESC_REFRESH_SLOTS, SID_REFRESH_SLOTS, draft::refresh_slots(), false, 0));

                let rays = get_sec(items, &SectionKey { hash: H_SEC_RAY_TRACING, sort_order: 90 });
                push_listed(base, rays, "display.load_ray_tracing");
                let loaded = pengvin_gpu::host_rt::ray_tracing_loaded();
                push_item_to_section(base, rays, new_int_item(H_OPT_RAY_TRACING, H_DESC_RAY_TRACING, SID_RAY_TRACING, ray_tracing_shown(), 0, 2, 1, !loaded, H_DIS_RT_NOT_LOADED));
                let (part_locked, part_reason) = rt_part_lock();
                for (k, (title, desc)) in [(H_OPT_RT_REFLECTIONS, H_DESC_RT_REFLECTIONS), (H_OPT_RT_LIGHTING, H_DESC_RT_LIGHTING), (H_OPT_RT_SHADOWS, H_DESC_RT_SHADOWS)].into_iter().enumerate() {
                    push_item_to_section(base, rays, new_bool_item(title, desc, SID_RT_REFLECTIONS + k as u32, rt_part_shown(k), part_locked, part_reason));
                }

                let detail = get_sec(items, &SectionKey { hash: H_SEC_DETAIL, sort_order: 85 });
                push_item_to_section(base, detail, new_int_item(H_OPT_TEX_DETAIL, H_DESC_TEX_DETAIL, SID_TEX_DETAIL, draft::texture_detail(), 0, 2, 1, false, 0));
                let (lod, grass) = (config::LOD_RANGE, config::GRASS_RANGE);
                push_item_to_section(base, detail, new_float_item(H_OPT_LOD, H_DESC_LOD, SID_LOD, draft::lod_scale(), lod.0, lod.1, config::DETAIL_STEP, false, 0));
                push_item_to_section(base, detail, new_float_item(H_OPT_GRASS, H_DESC_GRASS, SID_GRASS, draft::grass_lod(), grass.0, grass.1, config::DETAIL_STEP, false, 0));
                if tree_lod::available() {
                    push_item_to_section(base, detail, new_float_item(H_OPT_TREE_LOD, H_DESC_TREE_LOD, SID_TREE_LOD, draft::tree_lod_distance(), tree_lod::MIN, tree_lod::MAX, tree_lod::STEP, false, 0));
                }
                push_item_to_section(base, detail, new_int_item(H_OPT_SMALL_OBJECTS, H_DESC_SMALL_OBJECTS, SID_SMALL_OBJECTS, draft::small_objects(), 0, config::small_objects_last(), 1, false, 0));

                let effects = get_sec(items, &SectionKey { hash: H_SEC_POSTFX, sort_order: 80 });
                push_item_to_section(base, effects, new_bool_item(H_OPT_MBLUR, H_DESC_MBLUR, SID_MBLUR, draft::motion_blur(), false, 0));
                let reason = blur_scale_disabled(draft::motion_blur());
                let blur = config::BLUR_SCALE_RANGE;
                push_item_to_section(base, effects, new_float_item(H_OPT_MBLUR_SCALE, H_DESC_MBLUR_SCALE, SID_MBLUR_SCALE, draft::motion_blur_scale(), blur.0, blur.1, config::BLUR_SCALE_STEP, reason != 0, reason));
                push_item_to_section(base, effects, new_bool_item(H_OPT_VIGNETTE, H_DESC_VIGNETTE, SID_VIGNETTE, draft::vignette(), false, 0));
                push_item_to_section(base, effects, new_bool_item(H_OPT_DOF, H_DESC_DOF, SID_DOF, draft::depth_of_field(), false, 0));
                if crate::heat_haze::available() {
                    push_item_to_section(base, effects, new_bool_item(H_OPT_HEAT_HAZE, H_DESC_HEAT_HAZE, SID_HEAT_HAZE, draft::heat_haze(), false, 0));
                }
                push_item_to_section(base, effects, new_bool_item(H_OPT_COLOUR_FILTER, H_DESC_COLOUR_FILTER, SID_COLOUR_FILTER, draft::colour_filter(), false, 0));

                let advanced = get_sec(items, &SectionKey { hash: H_SEC_ADVANCED, sort_order: 75 });
                push_item_to_section(base, advanced, new_bool_item(H_OPT_SHOW_ADVANCED, H_DESC_SHOW_ADVANCED, SID_SHOW_ADVANCED, draft::advanced_graphics(), false, 0));
                if draft::advanced_graphics() {
                    for group in 1..GROUPS.len() {
                        push_graphics_group(base, items, group, 70 - group as u32);
                    }
                }
            }
            TAB_OVERLAYS_ID => {
                let perf = get_sec(items, &SectionKey { hash: H_SEC_PERF_HUD, sort_order: 100 });
                let off = !draft::perf_hud_shown();
                let off_why = if off { H_DIS_PERF_HUD_OFF } else { 0 };
                push_item_to_section(base, perf, new_int_item(H_OPT_PERF_HUD, H_DESC_PERF_HUD, SID_PERF_HUD, draft::perf_hud(), 0, LBL_PERF_HUD.len() as i32 - 1, 1, false, 0));
                push_item_to_section(base, perf, new_int_item(H_OPT_PERF_CORNER, H_DESC_PERF_CORNER, SID_PERF_CORNER, draft::perf_hud_corner(), 0, LBL_PERF_CORNER.len() as i32 - 1, 1, off, off_why));
                push_item_to_section(base, perf, new_float_item(H_OPT_PERF_SCALE, H_DESC_PERF_SCALE, SID_PERF_SCALE, draft::perf_hud_scale(), 0.5, 2.0, 0.1, off, off_why));
                push_item_to_section(base, perf, new_float_item(H_OPT_PERF_ALPHA, H_DESC_PERF_ALPHA, SID_PERF_ALPHA, draft::opacity(), 0.1, 1.0, 0.05, off, off_why));
                let (no_background, why) = perf_hud_row_disabled(SID_PERF_BACKGROUND);
                push_item_to_section(base, perf, new_float_item(H_OPT_PERF_BACKGROUND, H_DESC_PERF_BACKGROUND, SID_PERF_BACKGROUND, draft::perf_hud_background(), 0.0, 1.0, 0.05, no_background, why));
                let mangohud = get_sec(items, &SectionKey { hash: H_SEC_MANGOHUD, sort_order: 90 });
                push_listed(base, mangohud, "display.hud");
            }
            TAB_INPUT_ID => {
                let controls = get_sec(items, &SectionKey { hash: H_SEC_CONTROLS, sort_order: 100 });
                push_listed(base, controls, "input.keyboard_mouse");
                let mouse = get_sec(items, &SectionKey { hash: H_SEC_MOUSE, sort_order: 90 });
                let (low, high) = config::SENSITIVITY_RANGE;
                push_item_to_section(base, mouse, new_float_item(H_OPT_MOUSE_SENS, H_DESC_MOUSE_SENS, SID_MOUSE_SENSITIVITY, draft::mouse_sensitivity(), low, high, config::SENSITIVITY_STEP, false, 0));
                push_item_to_section(base, mouse, new_float_item(H_OPT_AIM_SENS, H_DESC_AIM_SENS, SID_AIM_SENSITIVITY, draft::aim_sensitivity(), low, high, config::SENSITIVITY_STEP, false, 0));
                let controller = get_sec(items, &SectionKey { hash: H_SEC_CONTROLLER, sort_order: 80 });
                push_item_to_section(base, controller, new_bool_item(H_OPT_ADAPTIVE_TRIGGERS, H_DESC_ADAPTIVE_TRIGGERS, SID_ADAPTIVE_TRIGGERS, draft::adaptive_triggers(), false, 0));
                push_item_to_section(base, controller, new_float_item(H_OPT_TRIGGER_STRENGTH, H_DESC_TRIGGER_STRENGTH, SID_TRIGGER_STRENGTH, draft::trigger_strength(), 0.0, 1.0, 0.05, !draft::adaptive_triggers(), 0));
                push_item_to_section(base, controller, new_float_item(H_OPT_RUMBLE_STRENGTH, H_DESC_RUMBLE_STRENGTH, SID_RUMBLE_STRENGTH, draft::rumble_strength(), 0.0, 1.0, 0.05, false, 0));
                push_item_to_section(base, controller, new_float_item(H_OPT_HAPTICS_STRENGTH, H_DESC_HAPTICS_STRENGTH, SID_HAPTICS_STRENGTH, draft::haptics_strength(), 0.0, 1.5, 0.05, false, 0));
                push_item_to_section(base, controller, new_bool_item(H_OPT_CONTROLLER_SPEAKER, H_DESC_CONTROLLER_SPEAKER, SID_CONTROLLER_SPEAKER, draft::controller_speaker(), false, 0));
                push_item_to_section(base, controller, new_int_item(H_OPT_LIGHT_BAR_COLOR, H_DESC_LIGHT_BAR_COLOR, SID_LIGHT_BAR_COLOR, draft::light_bar_color(), 0, pengvin_loader::pad_effects::LightBarColor::ALL.len() as i32 - 1, 1, false, 0));
                push_item_to_section(base, controller, new_int_item(H_OPT_LIGHT_BAR_LEVEL, H_DESC_LIGHT_BAR_LEVEL, SID_LIGHT_BAR_LEVEL, draft::light_bar_level(), 0, pengvin_loader::pad_effects::LightBarLevel::ALL.len() as i32 - 1, 1, false, 0));
                push_item_to_section(base, controller, new_float_item(H_OPT_LIGHT_BAR, H_DESC_LIGHT_BAR, SID_LIGHT_BAR_BRIGHTNESS, draft::light_bar_brightness(), 0.0, 1.0, 0.05, light_bar_slider_disabled(), 0));
                push_listed(base, controller, "input.background_gamepad");
                let buttons = get_sec(items, &SectionKey { hash: H_SEC_CONTROLLER_BUTTONS, sort_order: 70 });
                for key in graphics::LISTED.iter().filter(|key| key.starts_with("input.buttons.")) {
                    push_listed(base, buttons, key);
                }
            }
            TAB_MODS_ID => {
                if let Ok(mut choices) = MOD_CHOICE_OPTIONS.lock() {
                    choices.clear();
                }
                let sections = pengvin_loader::mods::settings_sections();
                if sections.is_empty() {
                    set_mods_view(ModsView::Root);
                    if let Ok(mut snap) = MODS_SUBVIEW_SNAPSHOT.lock() {
                        *snap = ModsSubviewSnapshot::Root;
                    }
                    let sec = get_sec(items, &SectionKey { hash: H_SEC_MODS_EMPTY, sort_order: 100 });
                    push_item_to_section(
                        base,
                        sec,
                        new_action_item(H_OPT_MODS_EMPTY, H_DESC_MODS_EMPTY, 0, Some(H_DESC_MODS_EMPTY)),
                    );
                } else {
                    let push_hotkey_row = |sec: *mut SectionVec, mod_prefix: Option<&str>, hk: &ModHotkeyRow| {
                        let title_str = format_mod_hotkey_title_with_prefix(mod_prefix, hk);
                        let cstr = mod_hotkey_cstr(hk.id, &title_str);
                        let title = mod_hotkey_title_hash(hk.id);
                        let desc = mod_text_hash(&format_mod_hotkey_desc(hk));
                        if let Ok(mut titles) = MOD_HOTKEY_TITLE_TEXTS.lock() {
                            titles.insert(hk.id, cstr);
                        }
                        if let Ok(mut tracked) = ACTIVE_MOD_HOTKEY_ROWS.lock() {
                            tracked.push(ModHotkeyRowState {
                                action_id: hk.id,
                                mod_prefix: mod_prefix.map(str::to_owned),
                                current_cstr: cstr,
                                known_cstrs: vec![cstr],
                            });
                        }
                        push_item_to_section(
                            base,
                            sec,
                            new_action_item(title, desc, mod_hotkey_action_hash(hk.id), None),
                        );
                    };

                    let mut view = current_mods_view();
                    if let ModsView::Mod(ref target_id) = view
                        && !sections.iter().any(|s| s.mod_id == *target_id)
                    {
                        view = ModsView::Root;
                        set_mods_view(ModsView::Root);
                    }

                    match view {
                        ModsView::Root => {
                            if let Ok(mut snap) = MODS_SUBVIEW_SNAPSHOT.lock() {
                                *snap = ModsSubviewSnapshot::Root;
                            }
                            let conflict_count: usize = sections
                                .iter()
                                .flat_map(|s| s.hotkeys.iter())
                                .filter(|hk| !hk.conflicts.is_empty())
                                .count();
                            let sec_conflicts = get_sec(
                                items,
                                &SectionKey {
                                    hash: mod_text_hash("Conflicts"),
                                    sort_order: 1000,
                                },
                            );
                            if conflict_count > 0 {
                                let title = mod_text_hash(&format!("Conflicts ({conflict_count})"));
                                let desc = mod_text_hash(&format!(
                                    "{conflict_count} conflicting hotkey(s) detected.\nSelect to view and fix only conflicting hotkeys."
                                ));
                                push_item_to_section(
                                    base,
                                    sec_conflicts,
                                    new_action_item(title, desc, ACT_MOD_NAV_CONFLICTS, None),
                                );
                            } else {
                                let title = mod_text_hash("Conflicts  —  None");
                                let desc = mod_text_hash("No hotkey conflicts detected.");
                                push_item_to_section(
                                    base,
                                    sec_conflicts,
                                    new_action_item(title, desc, 0, Some(desc)),
                                );
                            }

                            let sec_mods = get_sec(
                                items,
                                &SectionKey {
                                    hash: mod_text_hash("Mods"),
                                    sort_order: 900,
                                },
                            );
                            if let Ok(mut order) = MODS_ROOT_ORDER.lock() {
                                order.clear();
                                for section in &sections {
                                    order.push(section.mod_id.clone());
                                }
                            }
                            for (idx, section) in sections.iter().enumerate() {
                                let title = mod_text_hash(&section.mod_name);
                                let mod_conflicts = section
                                    .hotkeys
                                    .iter()
                                    .filter(|hk| !hk.conflicts.is_empty())
                                    .count();
                                let mut desc_parts = Vec::new();
                                desc_parts.push(format!(
                                    "{} hotkey(s), {} setting(s).",
                                    section.hotkeys.len(),
                                    section.configs.len()
                                ));
                                if mod_conflicts > 0 {
                                    desc_parts.push(format!("{mod_conflicts} hotkey conflict(s)."));
                                }
                                desc_parts.push("Select to configure this mod.".to_owned());
                                let desc = mod_text_hash(&desc_parts.join("\n"));
                                push_item_to_section(
                                    base,
                                    sec_mods,
                                    new_action_item(title, desc, mod_nav_open_hash(idx), None),
                                );
                            }
                        }
                        ModsView::Conflicts => {
                            let sec = get_sec(
                                items,
                                &SectionKey {
                                    hash: mod_text_hash("Hotkey Conflicts"),
                                    sort_order: 1000,
                                },
                            );
                            let back_title = mod_text_hash("Back to Mods");
                            let back_desc = mod_text_hash("Return to the Mods list (or press Esc / B).");
                            push_item_to_section(
                                base,
                                sec,
                                new_action_item(back_title, back_desc, ACT_MOD_NAV_BACK, None),
                            );

                            let mut conflicting: Vec<(String, &ModHotkeyRow)> = sections
                                .iter()
                                .flat_map(|s| {
                                    s.hotkeys
                                        .iter()
                                        .filter(|hk| !hk.conflicts.is_empty())
                                        .map(|hk| (s.mod_name.clone(), hk))
                                })
                                .collect();
                            conflicting.sort_by(|(mod_a, a), (mod_b, b)| {
                                a.combined_display
                                    .cmp(&b.combined_display)
                                    .then_with(|| mod_a.cmp(mod_b))
                                    .then_with(|| a.label.cmp(&b.label))
                            });
                            if let Ok(mut snap) = MODS_SUBVIEW_SNAPSHOT.lock() {
                                *snap = ModsSubviewSnapshot::Conflicts {
                                    hotkey_ids: conflicting.iter().map(|(_, hk)| hk.id).collect(),
                                };
                            }
                            if conflicting.is_empty() {
                                let empty_title = mod_text_hash("No hotkey conflicts");
                                let empty_desc = mod_text_hash("All mod hotkeys are conflict-free.");
                                push_item_to_section(
                                    base,
                                    sec,
                                    new_action_item(empty_title, empty_desc, 0, Some(empty_desc)),
                                );
                            } else {
                                for (mod_name, hk) in conflicting {
                                    push_hotkey_row(sec, Some(&mod_name), hk);
                                }
                            }
                        }
                        ModsView::Mod(target_id) => {
                            if let Some(section) = sections.into_iter().find(|s| s.mod_id == target_id) {
                                if let Ok(mut snap) = MODS_SUBVIEW_SNAPSHOT.lock() {
                                    *snap = ModsSubviewSnapshot::Mod {
                                        mod_id: section.mod_id.clone(),
                                        mod_name: section.mod_name.clone(),
                                        hotkey_ids: section.hotkeys.iter().map(|hk| hk.id).collect(),
                                        configs: section
                                            .configs
                                            .iter()
                                            .map(ModConfigShape::from_row)
                                            .collect(),
                                    };
                                }
                                let sec_head = get_sec(
                                    items,
                                    &SectionKey {
                                        hash: mod_text_hash(&section.mod_name),
                                        sort_order: 1000,
                                    },
                                );
                                let back_title = mod_text_hash("Back to Mods");
                                let back_desc = mod_text_hash("Return to the Mods list (or press Esc / B).");
                                push_item_to_section(
                                    base,
                                    sec_head,
                                    new_action_item(back_title, back_desc, ACT_MOD_NAV_BACK, None),
                                );

                                if !section.hotkeys.is_empty() {
                                    let sec_hk = get_sec(
                                        items,
                                        &SectionKey {
                                            hash: mod_text_hash("Hotkeys"),
                                            sort_order: 950,
                                        },
                                    );
                                    for hk in &section.hotkeys {
                                        push_hotkey_row(sec_hk, None, hk);
                                    }
                                }

                                if !section.configs.is_empty() {
                                    let sec_cfg = get_sec(
                                        items,
                                        &SectionKey {
                                            hash: mod_text_hash("Settings"),
                                            sort_order: 900,
                                        },
                                    );
                                    for cfg in section.configs {
                                        let title = mod_text_hash(&cfg.label);
                                        let desc = mod_text_hash(&cfg.description);
                                        let sid = SID_MOD_CONFIG_BASE + cfg.id;
                                        let item = match cfg.kind {
                                            ConfigKind::Bool { value, .. } => {
                                                new_bool_item(title, desc, sid, value, false, 0)
                                            }
                                            ConfigKind::Int { value, min, max, step, .. } => {
                                                let min = clamp_i64_to_i32(min);
                                                let max = clamp_i64_to_i32(max).max(min);
                                                let val = clamp_i64_to_i32(value).clamp(min, max);
                                                let step = clamp_i64_to_i32(step).max(1);
                                                new_int_item(title, desc, sid, val, min, max, step, false, 0)
                                            }
                                            ConfigKind::Float { value, min, max, step, .. } => {
                                                let min = min as f32;
                                                let max = (max as f32).max(min);
                                                let val = (value as f32).clamp(min, max);
                                                let step = (step as f32).max(1e-4);
                                                new_float_item(title, desc, sid, val, min, max, step, false, 0)
                                            }
                                            ConfigKind::Choice { value, options, .. } => {
                                                let last = options.len().saturating_sub(1) as i32;
                                                let val = (value as i32).clamp(0, last);
                                                if let Ok(mut choices) = MOD_CHOICE_OPTIONS.lock() {
                                                    choices.insert(
                                                        sid,
                                                        options.iter().map(|opt| intern(opt)).collect(),
                                                    );
                                                }
                                                new_int_item(title, desc, sid, val, 0, last, 1, false, 0)
                                            }
                                            ConfigKind::Button => {
                                                new_action_item(title, desc, mod_button_action_hash(cfg.id), None)
                                            }
                                        };
                                        push_item_to_section(base, sec_cfg, item);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            TAB_ADVANCED_ID => {
                let diagnostics = get_sec(items, &SectionKey { hash: H_SEC_RUNTIME, sort_order: 100 });
                push_item_to_section(base, diagnostics, new_bool_item(H_OPT_VERBOSE, H_DESC_VERBOSE, SID_VERBOSE, draft::verbose_logging(), false, 0));
                push_item_to_section(base, diagnostics, new_action_item(H_OPT_DIAG, H_DESC_DIAG, ACT_LOG_DIAG, None));
                if pengvin_gpu::light::available() {
                    let title = if pengvin_gpu::light::capturing() { H_END_CAPTURE } else { H_OPT_CAPTURE };
                    push_item_to_section(base, diagnostics, new_action_item(title, H_DESC_CAPTURE, ACT_CAPTURE, None));
                }
                let about = get_sec(items, &SectionKey { hash: H_SEC_ABOUT, sort_order: 90 });
                for (title, desc) in ABOUT {
                    push_item_to_section(base, about, new_action_item(title, desc, 0, Some(desc)));
                }
            }
            _ => {}
        }

        let finalize: extern "win64" fn(usize, *mut u32) -> u32 =
            std::mem::transmute(base + FN_FINALIZE_SECTIONS_RVA);
        let mut vis_items: u32 = 0;
        let mut total_rows = finalize(items, &mut vis_items);
        if total_rows >= 2 {
            total_rows -= 1;
        }
        let set_rows: extern "win64" fn(usize, u32) =
            std::mem::transmute(base + FN_SET_TOTAL_ROWS_RVA);
        set_rows(items, total_rows);

        let notify_cnt: extern "win64" fn(usize, u32, u32) =
            std::mem::transmute(base + FN_NOTIFY_COUNT_RVA);
        notify_cnt(items + 0x228, vis_items, 0);
    }
    ACTIVE_TAB_ID.store(tab_id, Ordering::Release);
}

pub fn install(base: usize, cave_cursor: &mut usize) {
    GAME_BASE.store(base, Ordering::SeqCst);

    unsafe {
        VT_BASE_08 = [
            noop_dtor as *const () as usize,
            base + FN_VT08_S1_RVA,
            base + FN_VT08_S2_RVA,
            base + FN_VT08_S3_RVA,
            base + FN_VT08_S4_RVA,
        ];
        VT_BASE_10 = [
            noop_dtor as *const () as usize,
            base + FN_VT10_S1_RVA,
            base + FN_VT10_S2_RVA,
            base + FN_VT10_S3_RVA,
            base + FN_VT10_S4_RVA,
            base + FN_VT10_S5_RVA,
            base + FN_VT10_S6_RVA,
            base + FN_VT10_S7_RVA,
        ];

        VT_BOOL_MAIN = [
            dtor_bool as *const () as usize,
            base + FN_REG_QI_RVA,
            base + FN_PAR_BOOL_RVA,
            base + FN_REG_IS_TYPE_RVA,
            base + FN_REG_GET_TYPE_RVA,
            base + FN_REG_S05_RVA,
            base + FN_REG_S06_RVA,
            noop_sync as *const () as usize,
            eval_visibility as *const () as usize,
            push_binding_bool as *const () as usize,
        ];
        VT_BOOL_OBS = [noop_dtor as *const () as usize, on_changed_bool as *const () as usize];

        VT_FLOAT_MAIN = [
            dtor_float as *const () as usize,
            base + FN_REG_QI_RVA,
            base + FN_PAR_FLOAT_RVA,
            base + FN_REG_IS_TYPE_RVA,
            base + FN_REG_GET_TYPE_RVA,
            base + FN_REG_S05_RVA,
            base + FN_REG_S06_RVA,
            noop_sync as *const () as usize,
            eval_visibility as *const () as usize,
            push_binding_float as *const () as usize,
        ];
        VT_FLOAT_OBS = [noop_dtor as *const () as usize, on_changed_float as *const () as usize];

        VT_INT_MAIN = [
            dtor_int as *const () as usize,
            base + FN_REG_QI_RVA,
            base + FN_PAR_INT32_RVA,
            base + FN_REG_IS_TYPE_RVA,
            base + FN_REG_GET_TYPE_RVA,
            base + FN_REG_S05_RVA,
            base + FN_REG_S06_RVA,
            noop_sync as *const () as usize,
            eval_visibility as *const () as usize,
            push_binding_int as *const () as usize,
        ];
        VT_INT_OBS = [noop_dtor as *const () as usize, on_changed_int as *const () as usize];

        VT_ACTION_MAIN = [
            dtor_action as *const () as usize,
            base + FN_BASE_QI_RVA,
            base + FN_PAR_ACTION_RVA,
            base + FN_BASE_IS_TYPE_RVA,
            base + FN_BASE_GET_TYPE_RVA,
            base + FN_BASE_S05_RVA,
            base + FN_BASE_S06_RVA,
            base + FN_RET_VOID_RVA,
            eval_visibility as *const () as usize,
            push_binding_action as *const () as usize,
        ];
    }

    hook_vtable_slot("SettingsApp::OnExit", base + VT_SETTINGS_APP_RVA, SLOT_SETTINGS_ON_EXIT, base + FN_SETTINGS_ON_EXIT_RVA, hk_settings_on_exit as *const () as usize, &ORIG_ON_EXIT);
    hook_vtable_slot("SettingsApp::Update", base + VT_SETTINGS_APP_RVA, SLOT_SETTINGS_UPDATE, base + FN_SETTINGS_UPDATE_RVA, hk_settings_update as *const () as usize, &ORIG_UPDATE);

    hook_inline_n("CText::Get", base + FN_CTEXT_GET_RVA, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40], hk_ctext_get as *const () as usize, &ORIG_CTEXT_GET, cave_cursor);
    hook_inline_n("UIFlow::TriggerEvent", base + FN_UIFLOW_TRIGGER_EVENT_RVA, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28], hk_uiflow_trigger_event as *const () as usize, &ORIG_UIFLOW_TRIGGER, cave_cursor);
    hook_inline_n("SettingsVM::PopulateTabs", base + FN_POPULATE_TABS_RVA, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x58], hk_populate_tabs as *const () as usize, &ORIG_POPULATE_TABS, cave_cursor);
    hook_inline_n("SettingsItems::PopulateForTab", base + FN_POPULATE_FOR_TAB_RVA, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], hk_populate_for_tab as *const () as usize, &ORIG_POPULATE_FOR_TAB, cave_cursor);

    // Intercepts every Restore dispatcher so PengVIn never resets the title's own settings.
    hook_inline_n("SettingsVM::RestoreFocused", base + FN_RESTORE_FOCUSED_RVA, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x58], hk_restore_focused as *const () as usize, &ORIG_RESTORE_FOCUSED, cave_cursor);
    hook_inline_n("SettingsVM::RestoreAllUI", base + FN_RESTORE_ALL_UI_RVA, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30], hk_restore_all_ui as *const () as usize, &ORIG_RESTORE_ALL_UI, cave_cursor);
    hook_inline_n("SettingsVM::RestoreTabUI", base + FN_RESTORE_TAB_UI_RVA, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28], hk_restore_tab_ui as *const () as usize, &ORIG_RESTORE_TAB_UI, cave_cursor);
    hook_inline_n("SettingsVM::RestoreAllConfirm", base + FN_RESTORE_ALL_CONFIRM_RVA, &[0x56, 0x48, 0x83, 0xec, 0x50, 0x48, 0x89, 0xce], hk_restore_all_confirm as *const () as usize, &ORIG_RESTORE_ALL_CONFIRM, cave_cursor);
    hook_inline_n("SettingsVM::RestoreAllDefaults", base + FN_RESTORE_ALL_RVA, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53], hk_restore_all as *const () as usize, &ORIG_RESTORE_ALL, cave_cursor);
    hook_inline_n("SettingsVM::RestoreSingleDefault", base + FN_RESTORE_SINGLE_RVA, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53], hk_restore_single as *const () as usize, &ORIG_RESTORE_SINGLE, cave_cursor);
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_hle::SettingsAcceptInput;
    use std::cell::Cell;
    use std::ffi::CStr;

    const FIRST: SettingsAcceptTarget =
        SettingsAcceptTarget { page: 1, tab: TAB_ADVANCED_ID, row: 0, action: ACT_LOG_DIAG };

    #[test]
    fn morfin_pause_labels_are_nul_terminated_and_distinct_from_exit() {
        assert_eq!(CStr::from_bytes_with_nul(super::super::menu::PENGVIN_LABEL_CSTR).unwrap(), c"Morfin");
        assert_eq!(CStr::from_bytes_with_nul(super::super::menu::EXIT_LABEL_CSTR).unwrap(), c"Exit Game");
        assert_eq!(CStr::from_bytes_with_nul(PENGVIN_HEADER_CSTR).unwrap(), c"MORFIN");
        assert_eq!(own_text(H_SEC_ABOUT), Some(PENGVIN_HEADER_CSTR));
        assert_eq!(own_text(H_OPT_ABOUT_VER), Some(c"Morfin Version".to_bytes_with_nul()));
    }

    #[test]
    fn light_bar_selections_use_the_label_of_their_own_row() {
        for (sid, index, expected) in [
            (SID_LIGHT_BAR_COLOR, 0, Some("Title")),
            (SID_LIGHT_BAR_LEVEL, 0, Some("Custom")),
            (SID_LIGHT_BAR_COLOR, 8, Some("Purple")),
            (SID_LIGHT_BAR_LEVEL, 4, Some("75%")),
            (SID_LIGHT_BAR_LEVEL, 6, None),
            (SID_LIGHT_BAR_COLOR, 10, None),
        ] {
            assert_eq!(light_bar_label(sid, index), expected, "row {sid}, index {index}");
        }
    }

    #[test]
    fn the_graphics_tab_lists_the_preset_and_leaves_placed_rows_to_their_sections() {
        // Group by group, the keys the tab lists through its graphics groups.
        let shown: Vec<&str> = GROUPS
            .iter()
            .enumerate()
            .flat_map(|(group, g)| g.keys.iter().filter(move |key| graphics_row_shown(group, key)).copied())
            .collect();
        assert!(shown.contains(&"graphics.preset"), "the preset row is missing from the Graphics tab");
        // Level of Detail has its own row under Detail, so the advanced Lighting/World lists leave it out.
        assert!(!shown.contains(&"graphics.lod_scale"));
        assert!(shown.contains(&"graphics.ambient_lighting_quality"));
    }

    #[test]
    fn rows_sort_in_the_order_they_are_pushed() {
        let mut slots = [std::ptr::null_mut(); 2];
        let mut section = SectionVec {
            cap: 2,
            count: 0,
            items: slots.as_mut_ptr(),
            title_hash: 0,
            sort_order: 0,
            has_visible: 0,
            _pad: [0; 7],
        };
        for item in [
            new_bool_item(H_OPT_MBLUR, H_DESC_MBLUR, SID_MBLUR, false, false, 0),
            new_bool_item(H_OPT_DOF, H_DESC_DOF, SID_DOF, false, false, 0),
        ] {
            unsafe { push_item_to_section(0, &raw mut section, item) };
        }

        let priorities = slots.map(|item| unsafe { Box::from_raw(item.cast::<PengBoolItem>()) }.hdr.priority);
        assert!(priorities[0] > priorities[1], "the title sorts by priority, descending: {priorities:?}");
    }

    #[test]
    fn no_graphics_row_shares_its_title_with_a_menu_row() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "").expect("config");
        let resolved = crate::settings::resolve(Some(&file), None, &[]).expect("resolves");
        for row in crate::graphics_ui::rows(&resolved).expect("rows") {
            if !crate::settings::layout::advanced(&row.entry.key) {
                continue;
            }
            let shared = PENGVIN_STRINGS
                .iter()
                .find(|(_, text)| text.strip_suffix(b"\0") == Some(row.entry.title.as_bytes()));
            assert!(shared.is_none(), "{} is also the title of another menu row", row.entry.title);
        }
    }

    #[test]
    fn every_graphics_list_leaves_the_last_description_hash_free() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "").expect("config");
        let resolved = crate::settings::resolve(Some(&file), None, &[]).expect("resolves");
        for row in crate::graphics_ui::rows(&resolved).expect("rows") {
            let listed = row.options().0.len() as u32;
            // Room for the two values a config can add to a list: its own and the base's.
            assert!(listed + 2 < GFX_MAX_CHOICES, "{} lists {listed}", row.entry.key);
        }
    }

    #[test]
    fn a_total_is_hidden_only_while_its_widget_shows_a_graphics_row() {
        let mut counters = Vec::new();
        note_counter(&mut counters, 0x1000);
        note_counter(&mut counters, 0x1000);
        let total = [0x2000, 0x3000];
        // On a graphics row, still there, recycled onto another row, still there, back again, then lost to the lookup.
        let steps = [
            (Some(true), Some(false)),
            (Some(true), Some(false)),
            (Some(false), Some(true)),
            (Some(false), None),
            (Some(true), Some(false)),
            (None, Some(true)),
        ];
        for (step, (on_graphics_row, want)) in steps.into_iter().enumerate() {
            let mut set = Vec::new();
            let look_up = |_| on_graphics_row.map(|graphics| (graphics, total));
            update_counters(&mut counters, look_up, |node, visible| set.push((node, visible)));
            let want = want.map_or_else(Vec::new, |visible| total.map(|node| (node, visible)).to_vec());
            assert_eq!(set, want, "step {step}: visibility set on the total");
        }
        assert!(counters.is_empty(), "a node that is no numerator any more is forgotten");
    }

    #[test]
    fn a_recycled_widget_takes_the_setting_of_the_row_it_shows_now() {
        let rows: [(&[u8], Option<u32>); 2] = [(b"Lighting Quality\0", Some(100)), (b"VSync\0", None)];
        assert_eq!(title_row(&rows, "Lighting"), None, "not a row title");
        let mut map = Vec::new();
        note_row(&mut map, 0x1000, title_row(&rows, "Lighting Quality").unwrap());
        assert_eq!(map, [(0x1000, 100)]);
        note_row(&mut map, 0x1000, title_row(&rows, "VSync").unwrap());
        assert_eq!(map, [], "a row without a stepper labels nothing");
    }

    #[test]
    fn a_binding_takes_the_widget_from_the_row_that_had_it() {
        let int = |sid| new_int_item(H_OPT_TAA, H_DESC_TAA, sid, 0, 0, 1, 1, false, 0) as usize;
        let items = [(1, int(1), ItemKind::Int), (2, int(2), ItemKind::Int)];
        let path = |row: u32| {
            let mut path = FwuiPath { len: 2, ..FwuiPath::default() };
            path.data[..2].copy_from_slice(&[7, row]);
            path.ptr = path.data.as_ptr();
            path
        };
        let claim = |owner: usize, path: &FwuiPath| unsafe {
            claim_path(&items, items[owner].1, ItemKind::Int, (path as *const FwuiPath) as usize)
        };
        let bound = |owner: usize| unsafe { (*(items[owner].1 as *const PengIntItem)).has_path != 0 };

        assert!(claim(0, &path(3)), "a first binding is new");
        assert!(!claim(0, &path(3)), "the same widget again is not");
        assert!(claim(1, &path(3)), "a recycled widget");
        assert_eq!((bound(0), bound(1)), (false, true), "nothing pushes into it for the row scrolled out");
        assert!(claim(0, &path(4)), "scrolled back in on another widget");
        assert_eq!((bound(0), bound(1)), (true, true));
        for (_, item, _) in items {
            drop(unsafe { Box::from_raw(item as *mut PengIntItem) });
        }
    }

    #[test]
    fn a_text_the_title_points_at_stays_where_it_is() {
        let first = intern("Preset default");
        for i in 0..64 {
            intern(&format!("Preset default   {i}"));
        }
        assert_eq!(intern("Preset default").as_ptr(), first.as_ptr());
        assert_eq!(first, b"Preset default\0");
    }

    #[test]
    fn every_graphics_setting_has_one_row_on_a_menu_tab() {
        let sids: Vec<u32> = (0..GROUPS.len()).flat_map(group_sids).collect();
        let keys = crate::graphics_ui::KEYS.len() as u32;
        assert_eq!(sids, (FIRST_SID..FIRST_SID + keys).collect::<Vec<_>>());
    }

    #[test]
    fn a_multiplier_slider_shows_its_value_as_a_percent() {
        let cases = [("1.25", Some("125%")), ("0.25", Some("25%")), ("3.00", Some("300%")), ("0.05", Some("5%")), ("Off", None), ("", None)];
        for (shown, want) in cases {
            assert_eq!(percent_text(shown).as_deref(), want, "{shown:?}");
        }
    }

    #[test]
    fn a_rows_notes_follow_its_help_instead_of_replacing_it() {
        let notes = ["Restart required. Current: DLSS.".to_owned()];
        assert_eq!(help_with_notes("Renders lower, then upscales.", &notes).as_deref(), Some("Renders lower, then upscales.\nRestart required. Current: DLSS."));
        assert_eq!(help_with_notes("", &notes).as_deref(), Some("Restart required. Current: DLSS."));
        assert_eq!(help_with_notes("Renders lower, then upscales.", &[]), None);
    }

    #[test]
    fn the_tabs_are_the_launchers_groups_and_diagnostics_only_when_asked_for() {
        let ids = |diagnostics, mods| menu_tabs(diagnostics, mods).map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(ids(false, false), [TAB_GENERAL_ID, TAB_DISPLAY_ID, TAB_GRAPHICS_ID, TAB_INPUT_ID, TAB_OVERLAYS_ID]);
        assert_eq!(ids(true, true), [TAB_GENERAL_ID, TAB_DISPLAY_ID, TAB_GRAPHICS_ID, TAB_INPUT_ID, TAB_OVERLAYS_ID, TAB_MODS_ID, TAB_ADVANCED_ID]);
    }

    #[test]
    fn every_listed_row_is_a_setting_the_launcher_shows_and_no_hand_made_row_has() {
        let entries = crate::settings::Settings::default();
        let mut all = Vec::new();
        pengvin_core::config::Section::entries(&entries, "", &pengvin_core::config::Origins::default(), &mut all);
        let first = FIRST_SID + KEYS.len() as u32;
        for (offset, key) in graphics::LISTED.iter().enumerate() {
            let sid = first + offset as u32;
            assert!(is_graphics_sid(sid), "{key} must reach the stepper label and change handlers");
            assert!(all.iter().any(|entry| entry.key == *key), "{key} is a setting");
            assert!(!shared::KEYS.contains(key), "{key} already has its own row");
            let (row, _) = crate::settings::layout::find(key).expect("placed");
            assert_eq!(row.ui, crate::settings::layout::Ui::Both, "{key}");
        }
    }

    #[test]
    fn mod_text_hashes_deduplicate_and_resolve_via_own_text() {
        let h1 = mod_text_hash("Example Native Mod");
        let h2 = mod_text_hash("Example Native Mod");
        let h3 = mod_text_hash("Other Mod");
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
        assert_eq!(h1 & 0xffff_0000, H_MOD_TEXT_BASE);
        assert_eq!(own_text(h1), Some(b"Example Native Mod\0".as_slice()));
        assert_eq!(own_text(h3), Some(b"Other Mod\0".as_slice()));

        // Embedded NUL bytes are stripped rather than failing to allocate a C string.
        let nul_hash = mod_text_hash("bad\0text");
        assert_eq!(own_text(nul_hash), Some(b"badtext\0".as_slice()));
    }

    #[test]
    fn mod_sids_and_action_hashes_do_not_overlap_stock_or_graphics_ranges() {
        assert!(!is_mod_config_sid(FIRST_SID));
        let end = FIRST_SID + (KEYS.len() + graphics::LISTED.len()) as u32;
        assert!(!is_mod_config_sid(end - 1));
        assert!(!is_graphics_sid(end));
        assert!(is_graphics_sid(FIRST_SID));
        assert!(!is_graphics_sid(SID_MOD_CONFIG_BASE));
        assert!(!is_graphics_sid(SID_MOD_CONFIG_BASE + 1));
        assert!(is_mod_config_sid(SID_MOD_CONFIG_BASE + 1));
        assert_eq!(mod_config_id(SID_MOD_CONFIG_BASE + 42), 42);

        let btn = mod_button_action_hash(7);
        let hk = mod_hotkey_action_hash(7);
        assert_eq!(mod_button_config_id(btn), Some(7));
        assert_eq!(mod_hotkey_action_id(btn), None);
        assert_eq!(mod_hotkey_action_id(hk), Some(7));
        assert_eq!(mod_button_config_id(hk), None);
        assert_eq!(mod_button_config_id(ACT_RUN_BENCHMARK), None);
        assert_eq!(mod_hotkey_action_id(ACT_RUN_BENCHMARK), None);
    }

    #[test]
    fn mod_hotkey_rows_format_normal_unbound_conflict_and_capturing_states() {
        let base = ModHotkeyRow {
            id: 1,
            action_id: "toggle_badge".into(),
            label: "Toggle HUD badge".into(),
            description: "Show or hide the example HUD badge.".into(),
            key_display: "Ctrl+F7".into(),
            pad_display: "Unbound".into(),
            combined_display: "Ctrl+F7".into(),
            conflicts: Vec::new(),
            capturing: false,
        };

        let cases = [
            (
                "normal",
                base.clone(),
                "Toggle HUD badge  —  Ctrl+F7",
                "Show or hide the example HUD badge.\nKeyboard: Ctrl+F7 | Gamepad: Unbound\nSelect to rebind. While capturing, Backspace or Delete unbinds.",
            ),
            (
                "unbound",
                ModHotkeyRow {
                    description: String::new(),
                    key_display: "Unbound".into(),
                    pad_display: "Unbound".into(),
                    combined_display: "Unbound".into(),
                    ..base.clone()
                },
                "Toggle HUD badge  —  Unbound",
                "Keyboard: Unbound | Gamepad: Unbound\nSelect to rebind. While capturing, Backspace or Delete unbinds.",
            ),
            (
                "conflict",
                ModHotkeyRow {
                    conflicts: vec!["other-mod: Other action".into()],
                    ..base.clone()
                },
                "Toggle HUD badge  —  Ctrl+F7 [Conflict]",
                "Show or hide the example HUD badge.\nKeyboard: Ctrl+F7 | Gamepad: Unbound\nConflicts with: other-mod: Other action\nSelect to rebind. While capturing, Backspace or Delete unbinds.",
            ),
            (
                "capturing",
                ModHotkeyRow {
                    capturing: true,
                    ..base.clone()
                },
                "Toggle HUD badge  —  Press a key...",
                "Press a key combo or gamepad buttons. Esc cancels, Backspace or Delete unbinds.",
            ),
        ];

        for (name, row, want_title, want_desc) in cases {
            assert_eq!(format_mod_hotkey_title_with_prefix(None, &row), want_title, "{name} title");
            assert_eq!(format_mod_hotkey_desc(&row), want_desc, "{name} desc");
        }
        assert_eq!(
            format_mod_hotkey_title_with_prefix(Some("Example"), &base),
            "Example: Toggle HUD badge  —  Ctrl+F7"
        );
    }

    #[test]
    fn duplicate_label_hotkey_rows_disambiguate_nodes_and_do_not_mirror_capture() {
        let title_a = mod_hotkey_cstr(101, "Toggle  —  Unbound");
        let title_b = mod_hotkey_cstr(102, "Toggle  —  Unbound");
        let capturing_a = mod_hotkey_cstr(101, "Toggle  —  Press a key...");
        let capturing_b = mod_hotkey_cstr(102, "Toggle  —  Press a key...");
        assert_ne!(
            title_a.as_ptr(),
            title_b.as_ptr(),
            "distinct actions with identical labels must have distinct C-string addresses"
        );

        let mut rows = vec![
            ModHotkeyRowState {
                action_id: 101,
                mod_prefix: None,
                current_cstr: title_a,
                known_cstrs: vec![title_a],
            },
            ModHotkeyRowState {
                action_id: 102,
                mod_prefix: None,
                current_cstr: title_b,
                known_cstrs: vec![title_b],
            },
        ];
        let mut nodes = Vec::new();

        // Copied text buffers (unknown text_addr) claim unclaimed duplicate rows in order.
        assert_eq!(
            resolve_mod_hotkey_node(&rows, &mut nodes, 0x1000, Some(0x2000), 0xdead, "Toggle  —  Unbound"),
            Some((101, None))
        );
        assert_eq!(
            resolve_mod_hotkey_node(&rows, &mut nodes, 0x1001, Some(0x2001), 0xdead, "Toggle  —  Unbound"),
            Some((102, None))
        );

        // Starting capture on action 101 must override only node 0x1000, never node 0x1001.
        rows[0].current_cstr = capturing_a;
        rows[0].known_cstrs.push(capturing_a);
        assert_eq!(
            resolve_mod_hotkey_node(&rows, &mut nodes, 0x1000, Some(0x2000), 0xdead, "Toggle  —  Unbound"),
            Some((101, Some(capturing_a)))
        );
        assert_eq!(
            resolve_mod_hotkey_node(&rows, &mut nodes, 0x1001, Some(0x2001), 0xdead, "Toggle  —  Unbound"),
            Some((102, None))
        );

        // An unrelated third node with copied duplicate text must not mirror action 101's capture.
        assert_eq!(
            resolve_mod_hotkey_node(&rows, &mut nodes, 0x1009, Some(0x2009), 0xdead, "Toggle  —  Unbound"),
            None
        );

        // A second fwuiText inside the same row container as 0x1001 stays bound to action 102.
        rows[1].current_cstr = capturing_b;
        rows[1].known_cstrs.push(capturing_b);
        assert_eq!(
            resolve_mod_hotkey_node(&rows, &mut nodes, 0x1002, Some(0x2001), 0xdead, "Toggle  —  Unbound"),
            Some((102, Some(capturing_b)))
        );

        // Exact pointer identity from `mod_hotkey_cstr` resolves action 102 even on an unseen node.
        assert_eq!(
            resolve_mod_hotkey_node(
                &rows,
                &mut nodes,
                0x1003,
                None,
                title_b.as_ptr() as usize,
                "Toggle  —  Unbound",
            ),
            Some((102, Some(capturing_b)))
        );

        // Recycling node 0x1000 onto a non-hotkey label releases its claim on action 101.
        assert_eq!(
            resolve_mod_hotkey_node(&rows, &mut nodes, 0x1000, Some(0x2000), 0xdead, "Back to Mods"),
            None
        );
        assert_eq!(
            resolve_mod_hotkey_node(&rows, &mut nodes, 0x100a, Some(0x200a), 0xdead, "Toggle  —  Unbound"),
            Some((101, Some(capturing_a)))
        );
    }

    #[test]
    fn mods_dirty_action_refreshes_on_structural_changes_and_syncs_in_place_for_hotkey_edits() {
        let mk_hk = |id: u32, key: &str, conflicts: Vec<&str>| ModHotkeyRow {
            id,
            action_id: format!("act_{id}"),
            label: format!("Action {id}"),
            description: String::new(),
            key_display: key.into(),
            pad_display: "Unbound".into(),
            combined_display: key.into(),
            conflicts: conflicts.into_iter().map(str::to_owned).collect(),
            capturing: false,
        };
        let mk_bool = |id: u32, label: &str, value: bool| ModConfigRow {
            id,
            key: format!("cfg_{id}"),
            label: label.into(),
            description: "Desc".into(),
            kind: ConfigKind::Bool { value, default: false },
        };
        let base_section = ModSettingsSection {
            mod_id: "alpha".into(),
            mod_name: "Alpha".into(),
            configs: vec![mk_bool(1, "Enabled", false)],
            hotkeys: vec![mk_hk(10, "F7", vec!["beta: Clash"]), mk_hk(11, "F8", vec![])],
        };
        let mod_snap = ModsSubviewSnapshot::Mod {
            mod_id: "alpha".into(),
            mod_name: "Alpha".into(),
            hotkey_ids: vec![10, 11],
            configs: base_section.configs.iter().map(ModConfigShape::from_row).collect(),
        };
        let conflicts_snap = ModsSubviewSnapshot::Conflicts {
            hotkey_ids: vec![10],
        };

        let cases: [(&str, ModsSubviewSnapshot, Vec<ModSettingsSection>, ModsDirtyAction); 8] = [
            ("root always refreshes", ModsSubviewSnapshot::Root, vec![base_section.clone()], ModsDirtyAction::FullRefresh),
            (
                "mod subview hotkey rebind syncs in place",
                mod_snap.clone(),
                vec![ModSettingsSection {
                    hotkeys: vec![mk_hk(10, "F9", vec![]), mk_hk(11, "F8", vec![])],
                    ..base_section.clone()
                }],
                ModsDirtyAction::SyncInPlace,
            ),
            (
                "mod subview config value change keeps shape and syncs in place",
                mod_snap.clone(),
                vec![ModSettingsSection {
                    configs: vec![mk_bool(1, "Enabled", true)],
                    ..base_section.clone()
                }],
                ModsDirtyAction::SyncInPlace,
            ),
            (
                "mod subview added config forces full refresh",
                mod_snap.clone(),
                vec![ModSettingsSection {
                    configs: vec![mk_bool(1, "Enabled", false), mk_bool(2, "Extra", true)],
                    ..base_section.clone()
                }],
                ModsDirtyAction::FullRefresh,
            ),
            (
                "mod subview renamed config forces full refresh",
                mod_snap.clone(),
                vec![ModSettingsSection {
                    configs: vec![mk_bool(1, "Renamed", false)],
                    ..base_section.clone()
                }],
                ModsDirtyAction::FullRefresh,
            ),
            (
                "mod subview removed mod forces full refresh",
                mod_snap,
                vec![],
                ModsDirtyAction::FullRefresh,
            ),
            (
                "conflicts view resolved conflict syncs in place",
                conflicts_snap.clone(),
                vec![ModSettingsSection {
                    hotkeys: vec![mk_hk(10, "F9", vec![]), mk_hk(11, "F8", vec![])],
                    ..base_section.clone()
                }],
                ModsDirtyAction::SyncInPlace,
            ),
            (
                "conflicts view newly introduced conflict forces full refresh",
                conflicts_snap,
                vec![ModSettingsSection {
                    hotkeys: vec![mk_hk(10, "F7", vec!["beta: Clash"]), mk_hk(11, "F8", vec!["gamma: Clash"])],
                    ..base_section
                }],
                ModsDirtyAction::FullRefresh,
            ),
        ];

        for (name, snap, sections, want) in cases {
            assert_eq!(decide_mods_dirty_action(&snap, &sections), want, "{name}");
        }
    }

    #[test]
    fn a_graphics_row_gets_a_new_description_hash_for_a_new_value_or_new_help() {
        let row = |selected, help: &str| MenuRow {
            title: "Preset".into(),
            help: help.into(),
            labels: ["Console", "PS5 Pro", "Series X"].map(String::from).to_vec(),
            selected,
            pinned: false,
        };
        let sid = FIRST_SID + 3;
        let (set, inherited) = ("Set here.", "From the base config.");
        let built = new_graphics_item(sid, &row(1, set));
        let mut item = unsafe { Box::from_raw(built.cast::<PengIntItem>()) };
        // Restoring to a base of the same value rewords the help without moving the row, as does setting it again.
        let steps = [
            ("nothing changed", set, row(1, set), false),
            ("restored to the same value", set, row(1, inherited), true),
            ("set again", inherited, row(1, set), true),
            ("another value", set, row(2, set), true),
        ];
        for (step, help_before, now, read_again) in steps {
            let held = item.hdr.desc_hash;
            assert_eq!(describe_value(&mut item.hdr, sid, help_before, &now), read_again, "{step}");
            assert_eq!(item.hdr.desc_hash != held, read_again, "{step}: a hash the panel does not hold");
            assert_eq!(graphics_hash(item.hdr.desc_hash), Some((H_GFX_DESC, 3)), "{step}");
        }
        let last = GFX_MAX_CHOICES as usize - 1;
        assert_eq!(graphics_hash(graphics_desc(sid, last)), Some((H_GFX_DESC, 3)));
        assert_eq!(graphics_hash(graphics_desc(sid, last + 1)), None);
        assert_eq!(graphics_hash(H_GFX_DESC | 0xff03), None);
    }

    #[test]
    fn a_graphics_row_steps_its_list_and_a_pinned_one_is_greyed_out() {
        for pinned in [false, true] {
            let row = MenuRow {
                title: "Lighting Quality".into(),
                help: String::new(),
                labels: ["Preset default", "Low", "High"].map(String::from).to_vec(),
                selected: 2,
                pinned,
            };
            let item = unsafe { Box::from_raw(new_graphics_item(FIRST_SID, &row).cast::<PengIntItem>()) };
            assert_eq!((item.value, item.min, item.max), (2, 0, 2));
            assert_eq!(item.hdr.state == 1, pinned);
            // The footer has room for one line; the description, with the whole help, stays in its own panel.
            let footer = own_text(item.hdr.disabled_hash).map(|text| String::from_utf8_lossy(text).into_owned());
            assert_eq!(footer.as_deref(), pinned.then_some("Set by a launch option.\0"));
            assert_ne!(item.hdr.disabled_hash, item.hdr.desc_hash);
        }
    }

    #[test]
    fn focused_action_rows_dispatch_a_matching_accept() {
        let benchmark = new_benchmark_item(BenchmarkAvailability::Available);
        let rows = [
            (benchmark, ACT_RUN_BENCHMARK),
            (new_action_item(H_OPT_DIAG, H_DESC_DIAG, ACT_LOG_DIAG, None), ACT_LOG_DIAG),
        ];

        for (row, expected) in rows {
            let row = unsafe { Box::from_raw(row.cast::<PengActionItem>()) };
            for input in [SettingsAcceptInput::Enter, SettingsAcceptInput::PadA] {
                let mut dispatched = Vec::new();
                let target = SettingsAcceptTarget { action: expected, ..FIRST };
                let mut presses = [SettingsAcceptPress { input, target }].into_iter();
                dispatch_focused_action(
                    None,
                    || presses.next(),
                    || {
                        let (action, title) =
                            read_action_row(Some((0, (&raw const *row) as usize, ItemKind::Action)))?;
                        Ok((SettingsAcceptTarget { action, ..FIRST }, title))
                    },
                    |hash| {
                        dispatched.push(hash);
                        true
                    },
                );
                assert_eq!(dispatched, [expected], "row {:#x} via {input:?}", row.hdr.title_hash);
            }
        }
    }

    #[test]
    fn native_action_events_identify_the_requested_row() {
        let actions = [
            (H_OPT_DIAG, H_DESC_DIAG, ACT_LOG_DIAG),
            (H_OPT_RUN_BENCHMARK, H_DESC_RUN_BENCHMARK, ACT_RUN_BENCHMARK),
        ];
        let rows: Vec<_> = actions
            .iter()
            .map(|&(title, desc, action)| {
                let item = new_action_item(title, desc, action, None);
                unsafe { Box::from_raw(item.cast::<PengActionItem>()) }
            })
            .collect();
        let items: Vec<_> = rows
            .iter()
            .map(|row| (0, (&raw const **row) as usize, ItemKind::Action))
            .collect();

        for (index, row) in rows.iter().enumerate() {
            let (target, title) = bound_action(&items, 1, TAB_ADVANCED_ID, row.hdr.action_hash).unwrap();
            assert_eq!(target.row as usize, index);
            assert_eq!(title, actions[index].0);
        }
    }

    #[test]
    fn accept_drops_when_the_page_or_focused_row_no_longer_matches() {
        let disabled = new_benchmark_item(BenchmarkAvailability::Unavailable("unavailable".into()));
        let toggle = new_bool_item(H_OPT_VSYNC, H_DESC_VSYNC, SID_VSYNC, false, false, 0);
        let disabled = unsafe { Box::from_raw(disabled.cast::<PengActionItem>()) };
        let toggle = unsafe { Box::from_raw(toggle.cast::<PengBoolItem>()) };

        for current in [
            Ok((SettingsAcceptTarget { page: 2, ..FIRST }, 0)),
            Ok((SettingsAcceptTarget { row: 1, ..FIRST }, 0)),
            Ok((SettingsAcceptTarget { tab: TAB_DISPLAY_ID, ..FIRST }, 0)),
            Ok((SettingsAcceptTarget { action: ACT_CAPTURE, ..FIRST }, 0)),
            Err("page_inactive"),
            read_action_row(Some((0, (&raw const *disabled) as usize, ItemKind::Action)))
                .map(|(action, title)| (SettingsAcceptTarget { action, ..FIRST }, title)),
            read_action_row(Some((SID_VSYNC, (&raw const *toggle) as usize, ItemKind::Bool)))
                .map(|(action, title)| (SettingsAcceptTarget { action, ..FIRST }, title)),
        ] {
            let mut presses = [SettingsAcceptInput::Enter, SettingsAcceptInput::PadA]
                .map(|input| SettingsAcceptPress { input, target: FIRST })
                .into_iter();
            dispatch_focused_action(
                None,
                || presses.next(),
                || current,
                |hash| panic!("unexpected dispatch {hash:#x} with focus {current:?}"),
            );
            assert_eq!(presses.len(), 0);
        }
    }

    #[test]
    fn queued_accepts_recheck_focus_on_the_next_update_after_an_action() {
        let next = SettingsAcceptTarget { row: 1, action: ACT_CAPTURE, ..FIRST };
        let mut presses = [
            SettingsAcceptPress { input: SettingsAcceptInput::Enter, target: FIRST },
            SettingsAcceptPress { input: SettingsAcceptInput::PadA, target: FIRST },
            SettingsAcceptPress { input: SettingsAcceptInput::Enter, target: next },
        ].into_iter();
        let focus = Cell::new(FIRST);
        let mut dispatched = Vec::new();

        dispatch_focused_action(
            None,
            || presses.next(),
            || Ok((focus.get(), 0)),
            |action| {
                dispatched.push(action);
                focus.set(next);
                true
            },
        );
        assert_eq!(dispatched, [ACT_LOG_DIAG]);
        assert_eq!(presses.len(), 2);

        dispatch_focused_action(
            None,
            || presses.next(),
            || Ok((focus.get(), 0)),
            |action| {
                dispatched.push(action);
                true
            },
        );
        assert_eq!(dispatched, [ACT_LOG_DIAG, ACT_CAPTURE]);
        assert_eq!(presses.len(), 0);
    }

    #[test]
    fn the_benchmark_action_remains_visible_and_explains_why_it_is_disabled() {
        let unavailable = "benchmark route cannot be opened";
        let disabled = new_benchmark_item(BenchmarkAvailability::Unavailable(unavailable.into()));
        let enabled = new_benchmark_item(BenchmarkAvailability::Available);

        let mut disabled = unsafe { Box::from_raw(disabled.cast::<PengActionItem>()) };
        let enabled = unsafe { Box::from_raw(enabled.cast::<PengActionItem>()) };
        let text = benchmark_reason_text(disabled.hdr.disabled_hash).expect("native reason string");
        let reason = unsafe { CStr::from_ptr(text.cast()) };

        assert_eq!(unsafe { eval_visibility(&mut disabled.hdr) }, 1);
        assert_eq!(disabled.hdr.state, 1);
        assert_eq!(disabled.hdr.desc_hash, disabled.hdr.disabled_hash);
        assert_eq!(disabled.hdr.action_hash, 0);
        assert_eq!(reason.to_str().unwrap(), unavailable);
        assert_eq!(enabled.hdr.state, 0);
        assert_eq!(enabled.hdr.disabled_hash, 0);
        assert_eq!(enabled.hdr.preview_hash, 0);
        assert_eq!(enabled.hdr.action_hash, ACT_RUN_BENCHMARK);
    }
}
