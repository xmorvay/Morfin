use super::{Interval, shared};
use crate::pengvin_menu::{engine, gpu_caps, ultrawide};
use pengvin_core::hud::Level;
use pengvin_probe::Mutex;

#[derive(Clone, Copy, Default)]
enum Edit<T> {
    #[default]
    Keep,
    Set(T),
    Reset,
}

static DRAFT: Mutex<Option<Draft>> = Mutex::new(None);

fn read<T: Copy>(field: impl FnOnce(&Draft) -> Edit<T>) -> Edit<T> {
    DRAFT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(Edit::Keep, field)
}

fn edit(sid: u32, change: impl FnOnce(&mut Draft)) {
    {
        let mut draft = DRAFT.lock().unwrap_or_else(|e| e.into_inner());
        let Some(draft) = draft.as_mut() else { return };
        change(draft);
    }
    // The preview reads all three rows, so release the draft lock first.
    if matches!(sid, ids::SID_LIGHT_BAR_COLOR | ids::SID_LIGHT_BAR_LEVEL | ids::SID_LIGHT_BAR_BRIGHTNESS) {
        preview_light_bar();
    }
}

pub fn begin() {
    DRAFT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default();
}

fn display() -> &'static crate::settings::Display {
    &super::inherited_settings().display
}

macro_rules! rows {
    ($($id:ident = $number:literal: $field:ident, $set:ident, $ty:ty, $default:expr $(=> $reset:expr)?;)+) => {
        pub mod ids {
            pub const SID_ASPECT_RATIO: u32 = 8;
            pub const SID_OUT_RES: u32 = 2;
            pub const SID_RT_REFLECTIONS: u32 = 52;
            pub const SID_RT_SHADOWS: u32 = 54;
            $(pub const $id: u32 = $number;)+
        }

        #[derive(Default)]
        struct Draft {
            ray_traced: [Edit<bool>; 3],
            $($field: Edit<$ty>,)+
        }

        $(
            pub fn $field() -> $ty {
                match read(|draft| draft.$field) {
                    Edit::Keep => super::$field(),
                    Edit::Set(value) => value,
                    Edit::Reset => $default,
                }
            }

            pub fn $set(value: $ty) {
                edit(ids::$id, |draft| draft.$field = Edit::Set(value));
            }
        )+

        pub fn reset_single(sid: u32) {
            edit(sid, |draft| {
                match sid {
                    ids::SID_ASPECT_RATIO => super::reset_aspect_ratio(),
                    ids::SID_OUT_RES => super::reset_output_res(),
                    ids::SID_RT_REFLECTIONS..=ids::SID_RT_SHADOWS => draft.ray_traced[(sid - ids::SID_RT_REFLECTIONS) as usize] = Edit::Reset,
                    $(ids::$id => draft.$field = Edit::Reset,)+
                    _ => (),
                }
                if sid == ids::SID_FG_BACKEND {
                    draft.frame_gen_mode = Edit::Keep;
                }
            });
            // A graphics row applies from the next launch: its reset goes to config.toml now, not through the draft.
            crate::pengvin_menu::graphics::sync_slider(sid, true);
            if crate::pengvin_menu::graphics::reset(sid).is_some() {
                super::mark_dirty();
            }
        }

        impl Draft {
            fn apply(self) {
                for (i, part) in self.ray_traced.into_iter().enumerate() {
                    match part {
                        Edit::Keep => continue,
                        Edit::Set(value) => super::set_ray_traced(i, value),
                        Edit::Reset => super::reset_ray_traced(i),
                    }
                    super::mark_dirty();
                }
                $(match self.$field {
                    Edit::Keep => (),
                    Edit::Set(value) if value == super::$field() => (),
                    edit => {
                        if let Edit::Set(value) = edit {
                            super::$set(value);
                        } else {
                            rows!(@reset super::$set, $default $(, $reset)?);
                        }
                        super::mark_dirty();
                    }
                })+
            }
        }
    };
    (@reset $set:path, $default:expr, $reset:expr) => { $reset };
    (@reset $set:path, $default:expr) => { $set($default) };
}

rows! {
    SID_WIN_MODE = 1: window_mode, set_window_mode, i32, i32::from(!display().fullscreen) => super::reset_window_mode();
    SID_FPS_CAP = 3: frame_rate_interval, set_frame_rate_interval, Interval, display().frame_interval => super::reset_frame_rate();
    SID_VSYNC = 4: vsync_enabled, set_vsync_enabled, bool, display().vsync => super::reset_vsync();
    SID_GAMMA = 5: gamma, set_gamma, f32, super::inherited_gamma() => super::reset_gamma();
    SID_FOV_THIRD_FOOT = 68: fov_third_foot, set_fov_third_foot, i32, super::inherited_fov(super::Cam::ThirdFoot) => super::reset_fov(super::Cam::ThirdFoot);
    SID_FOV_THIRD_VEHICLE = 69: fov_third_vehicle, set_fov_third_vehicle, i32, super::inherited_fov(super::Cam::ThirdVehicle) => super::reset_fov(super::Cam::ThirdVehicle);
    SID_FOV_FIRST_FOOT = 70: fov_first_foot, set_fov_first_foot, i32, super::inherited_fov(super::Cam::FirstFoot) => super::reset_fov(super::Cam::FirstFoot);
    SID_FOV_FIRST_VEHICLE = 71: fov_first_vehicle, set_fov_first_vehicle, i32, super::inherited_fov(super::Cam::FirstVehicle) => super::reset_fov(super::Cam::FirstVehicle);
    SID_HUD = 7: hud_scale, set_hud_scale, f32, super::inherited_settings().display.hud_scale.get() => super::reset_hud_scale();
    SID_MINIMAP_ZOOM = 9: minimap_zoom, set_minimap_zoom, i32, super::inherited_settings().display.minimap_zoom.get() => super::reset_minimap_zoom();
    SID_PERF_HUD = 59: perf_hud, set_perf_hud, i32, shared::perf_hud_index(display().perf_hud) => super::reset_perf_hud();
    SID_PERF_CORNER = 60: perf_hud_corner, set_perf_hud_corner, i32, shared::perf_hud_corner_index(display().perf_hud_corner) => super::reset_perf_hud_look(shared::PERF_HUD_CORNER);
    SID_PERF_SCALE = 61: perf_hud_scale, set_perf_hud_scale, f32, display().perf_hud_scale => super::reset_perf_hud_look(shared::PERF_HUD_SCALE);
    SID_PERF_ALPHA = 62: perf_hud_alpha, set_perf_hud_alpha, f32, alpha(display().perf_hud_alpha) => super::reset_perf_hud_look(shared::PERF_HUD_ALPHA);
    SID_PERF_BACKGROUND = 63: perf_hud_background, set_perf_hud_background, f32, display().perf_hud_background => super::reset_perf_hud_look(shared::PERF_HUD_BACKGROUND);
    SID_UPS_ACTIVE = 10: upscaler_backend, set_upscaler_backend, i32, super::on_this_gpu(shared::backend_of(display().upscaler) as i32) => super::reset_upscaler();
    SID_UPS_QUAL = 11: upscaler_quality, set_upscaler_quality, i32, shared::quality_index(display().upscaler_quality) => super::reset_upscaler_quality();
    SID_FSR4_MODEL = 65: fsr4_model, set_fsr4_model, i32, display().fsr4_model.row() => super::reset_fsr4_model();
    SID_DLSS_PRESET = 12: dlss_preset, set_dlss_preset, i32, super::dlss_index(display()) => super::reset_dlss_preset();
    SID_SHARPNESS = 13: fsr_sharpness, set_fsr_sharpness, f32, display().fsr_sharpness.get() => super::reset_fsr_sharpness();
    SID_FG_BACKEND = 20: frame_gen_backend, set_frame_gen_backend, i32, inherited_generation() => super::reset_frame_generation();
    SID_FG_MODE = 19: frame_gen_mode, set_frame_gen_mode, i32, super::DEFAULT_FG_MODE;
    SID_REFRESH_SLOTS = 73: refresh_slots, set_refresh_slots, bool, display().refresh_slots => super::reset_refresh_slots();
    SID_FRAME_START = 23: frame_start, set_frame_start, i32, super::available_frame_start(shared::frame_start_index(display().frame_start)) => super::reset_frame_start();
    SID_TAA = 30: taa_mode, set_taa_mode, i32, super::inherited_taa() => super::reset_taa_mode();
    SID_MBLUR = 31: motion_blur, set_motion_blur, bool, super::inherited_blur() => super::reset_motion_blur();
    SID_MBLUR_SCALE = 32: motion_blur_scale, set_motion_blur_scale, f32, super::inherited_blur_scale() => super::reset_motion_blur_scale();
    SID_LOD = 50: lod_scale, set_lod_scale, f32, super::inherited_lod() => super::reset_lod_scale();
    SID_GRASS = 56: grass_lod, set_grass_lod, f32, super::inherited_grass() => super::reset_grass_lod();
    SID_SMALL_OBJECTS = 57: small_objects, set_small_objects, i32, super::small_objects_row(display().small_objects) => super::reset_small_objects();
    SID_TEX_DETAIL = 33: texture_detail, set_texture_detail, i32, i32::from(display().texture_detail.drop()) => super::reset_texture_detail();
    SID_RAY_TRACING = 64: ray_tracing, set_ray_tracing, i32, super::ray_mode_row(display()) => super::reset_ray_tracing();
    SID_HDR_MODE = 34: hdr_mode, set_hdr_mode, i32, shared::hdr_mode_of(display().hdr) => super::reset_hdr();
    SID_ADAPTIVE_TRIGGERS = 58: adaptive_triggers, set_adaptive_triggers, bool, super::inherited_settings().input.adaptive_triggers => super::reset_adaptive_triggers();
    SID_TRIGGER_STRENGTH = 74: trigger_strength, set_trigger_strength, f32, super::inherited_settings().input.trigger_strength.get() => super::reset_trigger_strength();
    SID_RUMBLE_STRENGTH = 75: rumble_strength, set_rumble_strength, f32, super::inherited_settings().input.rumble_strength.get() => super::reset_rumble_strength();
    SID_HAPTICS_STRENGTH = 76: haptics_strength, set_haptics_strength, f32, super::inherited_settings().input.haptics_strength.get() => super::reset_haptics_strength();
    SID_MOUSE_SENSITIVITY = 78: mouse_sensitivity, set_mouse_sensitivity, f32, super::inherited_settings().input.mouse_sensitivity.get() => super::reset_sensitivity(0);
    SID_AIM_SENSITIVITY = 79: aim_sensitivity, set_aim_sensitivity, f32, super::inherited_settings().input.mouse_aim_sensitivity.get() => super::reset_sensitivity(1);
    SID_LIGHT_BAR_COLOR = 80: light_bar_color, set_light_bar_color, i32, super::inherited_settings().input.light_bar_color as i32 => super::reset_light_bar_color();
    SID_LIGHT_BAR_LEVEL = 81: light_bar_level, set_light_bar_level, i32, super::inherited_settings().input.light_bar_level as i32 => super::reset_light_bar_level();
    SID_LIGHT_BAR_BRIGHTNESS = 67: light_bar_brightness, set_light_bar_brightness, f32, super::inherited_settings().input.light_bar_brightness.get() => super::reset_light_bar_brightness();
    SID_CONTROLLER_SPEAKER = 66: controller_speaker, set_controller_speaker, bool, super::inherited_settings().audio.controller_speaker => super::reset_controller_speaker();
    SID_VERBOSE = 46: verbose_logging, set_verbose_logging, bool, super::inherited_settings().dev.menu_verbose => super::reset_verbose_logging();
    SID_VIGNETTE = 48: vignette, set_vignette, bool, display().vignette => super::reset_vignette();
    SID_DOF = 49: depth_of_field, set_depth_of_field, bool, display().depth_of_field => super::reset_depth_of_field();
    SID_HEAT_HAZE = 51: heat_haze, set_heat_haze, bool, display().heat_haze => super::reset_heat_haze();
    SID_COLOUR_FILTER = 82: colour_filter, set_colour_filter, bool, display().colour_filter => super::reset_colour_filter();
    SID_TREE_LOD = 72: tree_lod_distance, set_tree_lod_distance, f32, display().tree_lod_distance.get() as f32 => super::reset_tree_lod_distance();
    SID_SHOW_ADVANCED = 77: advanced_graphics, set_advanced_graphics, bool, display().advanced_graphics => super::reset_advanced_graphics();
}

pub fn ray_traced(part: usize) -> bool {
    match read(|d| d.ray_traced[part]) {
        Edit::Keep => super::ray_traced(part),
        Edit::Set(value) => value,
        Edit::Reset => [display().ray_traced_reflections, display().ray_traced_lighting, display().ray_traced_shadows][part],
    }
}

pub fn set_ray_traced(part: usize, value: bool) {
    edit(ids::SID_RT_REFLECTIONS + part as u32, |d| d.ray_traced[part] = Edit::Set(value));
}

fn inherited_generation() -> i32 {
    let backend = super::configured_generation(display());
    if gpu_caps::supported_fg_backends().contains(&backend) {
        backend
    } else {
        0
    }
}

pub fn generation() -> i32 {
    if super::supports_generation(upscaler_backend()) {
        frame_gen_backend()
    } else {
        0
    }
}

/// The highest multiplier index (frames shown a title frame, less 2) backend `fg` takes; 0: none but 2x.
pub fn multiplier_top(fg: i32) -> i32 {
    match fg {
        2..=5 => 4,
        // AMD's with the FSR multi-frame generation shim: up to its frames a dispatch, plus the real one.
        1 => pengvin_gpu::vk::framegen::mfg::max().map_or(0, |max| max as i32 - 1),
        _ => 0,
    }
}

pub fn multiplier() -> i32 {
    let top = multiplier_top(generation());
    if top == 0 {
        return 0;
    }
    let value = if !matches!(read(|d| d.frame_gen_mode), Edit::Keep) {
        frame_gen_mode()
    } else if matches!(read(|d| d.frame_gen_backend), Edit::Reset) {
        display().frame_generation_frames.get() as i32 - 2
    } else {
        super::selected_multiplier()
    };
    value.clamp(0, top)
}

pub fn quality_last() -> i32 {
    super::quality_limit(upscaler_backend())
}

pub fn quality() -> i32 {
    upscaler_quality().min(quality_last())
}

pub fn frame_rate_position() -> f32 {
    shared::slider_position(frame_rate_interval())
}

pub fn set_frame_rate_position(position: f32) {
    let picked = shared::slider_interval(position);
    let current = frame_rate_position();
    if position != current && shared::slider_position(picked) != current {
        set_frame_rate_interval(picked);
    }
}

fn level() -> Level {
    shared::perf_hud_of(perf_hud())
}

fn alpha(value: Option<f32>) -> f32 {
    pengvin_gpu::hud::drawn_alpha(value, level())
}

pub fn opacity() -> f32 {
    if matches!(read(|d| d.perf_hud_alpha), Edit::Keep) {
        alpha(pengvin_gpu::hud::look().alpha)
    } else {
        perf_hud_alpha()
    }
}

pub fn perf_hud_shown() -> bool {
    level() != Level::Off
}

pub fn perf_hud_has_background() -> bool {
    !matches!(level(), Level::Off | Level::Mini)
}

pub fn picked_lod_scale() -> bool {
    super::picked_lod_scale() || lod_scale() != super::lod_scale()
}

pub fn upscaling_changed() -> bool {
    super::different_upscaler(upscaler_backend(), quality(), fsr4_model(), dlss_preset())
}

pub fn graphics_changed() -> bool {
    super::graphics_changed(texture_detail(), ray_tracing(), [0, 1, 2].map(ray_traced), small_objects())
}

pub fn display_changed() -> bool {
    graphics_changed()
        || upscaling_changed()
        || super::different_pacing(
            window_mode(),
            frame_rate_interval(),
            vsync_enabled(),
            frame_start(),
        )
}

fn preview_light_bar() {
    use pengvin_loader::pad_effects::{self, LightBarBrightness, LightBarColor, LightBarLevel, LightBarPreview};

    let brightness = match read(|d| d.light_bar_brightness) {
        Edit::Set(value) => super::slider_brightness(value),
        _ => LightBarBrightness::new(light_bar_brightness()),
    };
    if let (Some(&color), Some(&level), Ok(brightness)) = (
        LightBarColor::ALL.get(light_bar_color() as usize),
        LightBarLevel::ALL.get(light_bar_level() as usize),
        brightness,
    ) {
        pad_effects::preview_light_bar(Some(LightBarPreview { color, level, brightness }));
    }
}

pub fn finish() {
    let Some(draft) = DRAFT.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let upscaler = (super::upscaler_backend(), super::upscaler_quality(), super::dlss_selection());
    let generation = (super::frame_gen_backend(), super::frame_gen_mode());
    let pacing = (super::frame_rate_interval(), super::vsync_enabled());
    let rays = (super::ray_tracing(), [0, 1, 2].map(super::ray_traced));
    draft.apply();
    pengvin_loader::pad_effects::preview_light_bar(None);
    if rays != (super::ray_tracing(), [0, 1, 2].map(super::ray_traced)) {
        super::apply_ray_tracing();
    }
    if upscaler != (super::upscaler_backend(), super::upscaler_quality(), super::dlss_selection()) {
        ultrawide::ask_upscaler();
    }
    if generation != (super::frame_gen_backend(), super::frame_gen_mode()) {
        super::apply_generation();
    }
    if pacing != (super::frame_rate_interval(), super::vsync_enabled()) {
        engine::sync_gpu_pacing();
    }
}

#[test]
fn tree_lod_applies_on_exit_and_round_trips_independently_of_view_distance() {
    use crate::pengvin_menu::config;
    use std::sync::atomic::Ordering;

    let world = config::lod_scale();
    let original = config::tree_lod_distance();
    let picked = config::picked_lod_scale();
    let old = config::PENDING.lock().unwrap().changes.remove(shared::TREE_LOD);
    let was_dirty = config::CONFIG_DIRTY.load(Ordering::Acquire);
    // Apply just the draft. The display callbacks in finish need a running title.
    let apply = || {
        let pending = DRAFT.lock().unwrap().take().unwrap();
        pending.apply();
    };
    for (asked, expected) in [
        (0.25, 1.0),
        (1.25, 1.0),
        (1.5, 2.0),
        (9.75, 10.0),
        (20.0, 10.0),
    ] {
        config::set_tree_lod_distance(asked);
        assert_eq!(config::tree_lod_distance(), expected);
    }
    for multiplier in 1..=10 {
        let previous = config::tree_lod_distance();
        let scale = multiplier as f32;
        begin();
        set_tree_lod_distance(scale);
        assert_eq!(tree_lod_distance(), scale);
        assert_eq!(config::tree_lod_distance(), previous);
        apply();
        assert_eq!(config::tree_lod_distance(), scale);
        assert_eq!(config::PENDING.lock().unwrap().changes[shared::TREE_LOD], Some(toml::Value::Integer(multiplier as i64)));
    }
    begin();
    reset_single(ids::SID_TREE_LOD);
    apply();
    assert_eq!(config::tree_lod_distance(), 1.0);
    let mut pending = config::PENDING.lock().unwrap();
    assert_eq!(pending.changes.remove(shared::TREE_LOD), Some(None));
    if let Some(value) = old {
        pending.changes.insert(shared::TREE_LOD, value);
    }
    crate::tree_lod::set(original);
    assert_eq!(config::lod_scale(), world);
    assert_eq!(config::picked_lod_scale(), picked);
    config::CONFIG_DIRTY.store(was_dirty, Ordering::Release);
}
