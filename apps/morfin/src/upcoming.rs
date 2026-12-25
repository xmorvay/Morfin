//! PengVIn's settings that have nothing behind them in Morfin yet. The launcher lists them, but none can be changed.

pub enum Control {
    Switch(bool),
    Value(&'static str),
}
use Control::{Switch, Value};

pub struct Setting {
    pub group: &'static str,
    pub section: &'static str,
    pub key: &'static str,
    pub title: &'static str,
    pub help: &'static str,
    pub control: Control,
}

/// Every settings page with its sections, in the order they show.
#[rustfmt::skip]
pub const GROUPS: &[(&str, &[&str])] = &[
    ("General", &["Title", "Shaders"]),
    ("Display", &["Window", "Picture", "Camera and HUD", "HDR"]),
    ("Graphics", &["Preset", "Upscaling", "Neural rendering", "Frame generation", "Ray tracing", "Detail", "Effects", "Lighting", "Shadows", "Ray tracing quality", "Textures", "World", "Characters and effects", "Water", "Image and performance"]),
    ("Input", &["Controls", "Mouse", "Controller", "Controller buttons"]),
    ("Overlays", &["Performance overlay", "Achievements"]),
    ("System", &["Hardware", "Memory", "Captures"]),
    ("Discord", &["Discord"]),
    ("Paths", &["Paths"]),
];

macro_rules! settings {
    ($($group:literal / $section:literal { $($key:literal, $title:literal, $help:literal, $control:expr;)+ })+) => {
        pub const SETTINGS: &[Setting] = &[$($(Setting {
            group: $group, section: $section, key: $key, title: $title, help: $help, control: $control,
        }),+),+];
    };
}

settings! {
    "General" / "Title" {
        "audio.mute", "Mute", "", Switch(false);
        "audio.speakers", "Speakers", "Auto uses the default output’s speaker layout and falls back to stereo.", Value("Auto");
        "title.skip_bink", "Skip videos", "Skipping more than the intro can leave TVs blank.", Value("Intro");
        "title.skip_press_play", "Skip Press Play", "Starts the title automatically when the window has focus.", Switch(false);
        "title.add_ons", "All add-ons", "Every add-on reads as owned. Off, none does.", Switch(true);
        "title.fast_simulation", "Fast simulation", "Higher frame rate in crowded streets. Distant and hidden people, traffic and sound update less often.", Switch(false);
        "title.fast_lighting", "Fast lighting", "Higher frame rate. Indirect light, distant shadows and transparent effects are less precise.", Switch(false);
        "title.splash", "Splash screen", "Morfin's startup screen.", Switch(true);
        "title.menu", "Morfin page in pause menu", "Adds a Morfin page to the pause menu, to change display settings while you play.", Switch(true);
    }
    "General" / "Shaders" {
        "run.precompile", "Precompile shaders", "Builds shaders before play, so the title stutters less.", Value("All shaders");
        "run.shader_cache", "Shader cache size", "Active shaders stay on disk even above this limit.", Value("16 GB");
        "run.warm_objects", "Load cached shader objects at startup", "Prepare previously used shader objects from stored binaries while the title starts.", Switch(true);
        "display.fast_shaders", "Fast shaders", "Auto replaces selected shaders; On uses all compatible replacements.", Value("Auto");
    }
    "Display" / "Window" {
        "display.aspect_ratio", "Aspect ratio", "Which output resolutions are listed.", Value("Match monitor");
        "display.monitor", "Monitor", "Display name, e.g. DISPLAY1.", Value("Unset");
        "display.frame_start", "Low latency", "GPU Wait can reduce input lag at the cost of frame rate.", Value("Off");
        "display.frame_latency", "Frame latency", "2 can raise the frame rate at one frame more input latency.", Value("1");
    }
    "Display" / "Camera and HUD" {
        "display.fov_third_person_foot", "Field of view, third person on foot", "Horizontal degrees at 16:9.", Value("Unset");
        "display.fov_third_person_vehicle", "Field of view, third person in vehicles", "Horizontal degrees at 16:9.", Value("Unset");
        "display.fov_first_person_vehicle", "Field of view, first person in vehicles", "Horizontal degrees at 16:9.", Value("Unset");
        "display.hud_scale", "HUD and minimap size", "Resizes the HUD and minimap.", Value("1.0");
        "display.hud_placement", "HUD placement", "Centered keeps the HUD in a 16:9 area on ultrawide screens.", Value("Screen edges");
        "display.minimap_zoom", "Minimap zoom", "Lower values show more of the map. The default is 5.", Value("5");
    }
    "Graphics" / "Preset" {
        "graphics.preset", "Graphics preset", "The console preset the title's graphics start from.", Value("Xbox Series X");
    }
    "Graphics" / "Upscaling" {
        "display.render_scale", "Render scale", "Overrides quality for built-in TAAU (0.5 to 1.0).", Value("Unset");
        "display.fsr4_model", "FSR 4 model", "Auto runs AMD's choice for the card. INT8 and Lite cost less on cards without FP8.", Value("Auto");
        "display.dlss_preset", "DLSS preset", "M/L: sharpest, slowest. K: balanced. J: less ghosting, more flicker. E/F: fastest, softest.", Value("M");
        "display.ray_regeneration", "AMD Ray Regeneration", "Reduces noise in reflections, indirect light and distant shadows on Radeon RX 6000 cards and newer.", Switch(false);
        "display.full_regeneration", "Full-resolution Ray Regeneration", "Slightly finer full-resolution reflections, at a lower frame rate.", Switch(false);
    }
    "Graphics" / "Neural rendering" {
        "display.neural_model", "Model", "Changes the neural rendering model on the next launch.", Value("Small FP8");
        "display.neural_style", "Style", "Changes the colour and contrast of the picture.", Value("Standard");
        "display.neural_style_grade", "Style grading", "Applies the selected style's colour grade.", Switch(true);
        "display.neural_grade_acceleration", "Accelerated grading", "Reduces the cost of colour grading.", Switch(true);
        "display.neural_intensity", "Intensity", "Higher values make the effect stronger.", Value("1.0");
        "display.neural_local_tone", "Local tone", "Adjusts the contrast between nearby light and dark areas.", Value("1.0");
        "display.neural_local_structure", "Local detail", "Adjusts the definition of fine textures.", Value("1.0");
        "display.neural_automatic_mask", "Detect skin", "Lets you adjust skin detail separately.", Switch(true);
        "display.neural_skin_linked", "Match local detail", "Keeps skin detail at the same strength as other textures.", Switch(true);
        "display.neural_skin_structure", "Skin detail", "Lower values soften skin textures.", Value("1.0");
        "display.neural_seed_fixed", "Fixed noise pattern", "Keeps the grain pattern steady across frames.", Switch(false);
        "display.neural_pre_history", "Input history", "Uses previous frames to stabilise detail.", Switch(true);
        "display.neural_history_f16", "16-bit history", "Uses less video memory for previous frames.", Switch(true);
        "display.neural_history_strength", "Frame blending", "Higher values reduce flicker but can leave trails in motion.", Value("1.0");
    }
    "Graphics" / "Frame generation" {
        "display.frame_generation_guard", "Pause below 30 base FPS", "Resumes above 40 base FPS.", Switch(false);
        "display.xefg_async", "XeFG async compute", "Can raise the frame rate when the graphics card is the limit.", Switch(true);
        "display.frame_catch_up", "Late-frame catch-up", "Shows late generated frames sooner, which can make motion less even.", Switch(true);
        "display.fsr_paced", "Paced FSR 2×", "Smoother frame timing at 2×.", Switch(false);
        "display.fsr_motion", "FSR motion artifact reduction", "Reduces trails around lights and fast-moving edges in SDR FSR 2×.", Value("Off");
        "display.fsr_graphics_present", "Paced FSR compatibility mode", "Avoids stalls and timeouts, though motion may feel less smooth.", Switch(false);
        "display.mfg_lean", "Generated frame lean", "FSR 3x and up: higher shows less ghosting but looks a little less smooth.", Value("2");
        "display.mfg_decisive", "Generated frame decisiveness", "FSR 3x and up: higher shows fewer doubled edges on moving objects.", Value("1 (as AMD's)");
        "display.refresh_slots", "Refresh-slot pacing", "Spaces generated frames across display refreshes.", Switch(false);
    }
    "Graphics" / "Ray tracing" {
        "display.ray_tracing", "Ray tracing", "Minimal turns off most ray-traced effects and can make rooms very dark.", Value("On");
        "display.ray_traced_reflections", "Ray-traced reflections", "With Ray tracing on Custom: reflections in glass, water and shiny surfaces.", Switch(true);
        "display.ray_traced_lighting", "Ray-traced lighting", "With Ray tracing on Custom: global illumination, light bouncing off nearby surfaces.", Switch(true);
        "display.ray_traced_shadows", "Ray-traced shadows", "With Ray tracing on Custom: the sun's and lights' ray-traced shadows, where the title casts them.", Switch(true);
        "display.sharp_sun_shadows", "Sharp sun shadows", "Shows fine detail such as single leaves in sun shadows, at a lower frame rate.", Switch(false);
        "display.full_reflections", "Full-resolution reflections", "Sharper reflections, at a lower frame rate.", Switch(false);
        "display.radiance_cache", "Radiance cache", "Reuses ray-traced light from earlier frames, in lighting and rough reflections.", Switch(false);
    }
    "Graphics" / "Lighting" {
        "graphics.ambient_lighting_quality", "Ambient Lighting Quality", "The quality of ambient lighting and ambient occlusion.\n* From the Xbox Series X preset.", Value("Medium *");
        "graphics.scattering_volume_quality", "Sky Scattering Quality", "The detail of the volume the sky's light scattering is worked out in.\n* From the Xbox Series X preset.", Value("Medium *");
        "graphics.volumetrics_raymarch_quality", "Volumetric Detail", "The detail of fog, haze and clouds.\n* From the Xbox Series X preset.", Value("Medium *");
    }
    "Graphics" / "Shadows" {
        "graphics.terrain_shadow_quality", "Terrain Shadow Quality", "The quality of shadows cast by the ground itself.\n* From the Xbox Series X preset.", Value("Medium *");
    }
    "Graphics" / "Characters and effects" {
        "graphics.hair_quality", "Hair Quality", "The detail of hair rendering on characters.\n* From the Xbox Series X preset.", Value("High *");
    }
    "Graphics" / "Image and performance" {
        "graphics.sharpen_enabled", "Built-in Sharpening", "Sharpens fine edges independently of upscaler sharpening.\n* From the Xbox Series X preset.", Value("Off *");
    }
    "Input" / "Controls" {
        "input.keyboard_mouse", "Keyboard and mouse", "Off leaves controllers only.", Switch(true);
        "input.key_binds", "Key bindings", "", Value("Built-in");
        "input.phone_walk", "Walk and drive in phone apps", "Off uses WASD and the left stick in mods' apps.", Switch(true);
        "input.mark_key", "Mark moment key", "A key like Shift+F4 marks a moment for a problem report while you play; off for no key.", Value("Unset");
    }
    "Input" / "Mouse" {
        "input.mouse_sensitivity", "Mouse sensitivity", "Camera turn speed.", Value("1.0");
        "input.mouse_aim_sensitivity", "Aim sensitivity", "Turn speed while aiming.", Value("1.0");
        "input.mouse_tune", "Mouse tuning file", "Custom curve and dead zone. Unset uses the built-in one.", Value("Unset");
    }
    "Input" / "Controller" {
        "input.adaptive_triggers", "Adaptive triggers", "A DualSense's triggers resist and vibrate as the title asks: off, they stay free.", Switch(true);
        "input.trigger_strength", "Trigger strength", "Set to 0 to release the DualSense triggers.", Value("1.0");
        "input.rumble_strength", "Rumble strength", "Set to 0 to turn off rumble.", Value("1.0");
        "input.haptics_strength", "USB haptics strength", "How strongly a wired DualSense's haptics play.", Value("1.0");
        "audio.controller_speaker", "DualSense speaker", "Wired controllers only. When off, sounds play through the main audio output.", Switch(true);
        "input.light_bar_color", "Light bar color", "Follow the title or choose a fixed light bar color.", Value("Default");
        "input.light_bar_level", "Light bar level", "Custom uses the Light Bar Brightness slider.", Value("Default");
        "input.light_bar_brightness", "Light bar brightness", "Dims or turns off the DualSense and DualShock 4 light bar and player LEDs.", Value("1.0");
        "input.controller_icons", "Button icons", "Auto shows the buttons of the controller in use.", Value("Auto");
        "input.background_gamepad", "Background controller input", "Keep the controller active when you switch to another window.", Switch(false,);
    }
    "Input" / "Controller buttons" {
        "input.buttons.a", "A", "", Value("A");
        "input.buttons.b", "B", "", Value("B");
        "input.buttons.x", "X", "", Value("X");
        "input.buttons.y", "Y", "", Value("Y");
        "input.buttons.lb", "LB", "", Value("LB");
        "input.buttons.rb", "RB", "", Value("RB");
        "input.buttons.lt", "LT", "", Value("LT");
        "input.buttons.rt", "RT", "", Value("RT");
        "input.buttons.ls", "LS", "", Value("LS");
        "input.buttons.rs", "RS", "", Value("RS");
        "input.buttons.view", "View", "", Value("View");
        "input.buttons.menu", "Menu", "", Value("Menu");
        "input.buttons.up", "D-pad up", "", Value("D-pad up");
        "input.buttons.down", "D-pad down", "", Value("D-pad down");
        "input.buttons.left", "D-pad left", "", Value("D-pad left");
        "input.buttons.right", "D-pad right", "", Value("D-pad right");
    }
    "Overlays" / "Performance overlay" {
        "display.perf_hud", "Performance overlay", "More detail at each step. F3 cycles.", Value("Off");
        "display.perf_hud_corner", "Performance overlay corner", "Where the overlay sits.", Value("Top left");
        "display.perf_hud_alpha", "Performance overlay opacity", "", Value("Unset");
        "display.perf_hud_background", "Performance overlay background opacity", "0 to 1. The figures stay as opaque as the overlay.", Value("1.0");
    }
    "Overlays" / "Achievements" {
        "title.achievement_popups", "Achievement pop-ups", "A pop-up and chime on each unlock, which is saved either way.", Switch(true);
    }
    "System" / "Hardware" {
        "title.affinity", "CPU affinity", "Split keeps title threads on separate cores. All cores lets the system decide.", Value("Split");
    }
    "System" / "Memory" {
        "run.keep_free", "Reserved RAM", "Memory reserved for other applications, e.g. 8G.", Value("8 GB");
        "run.compile_keep_free", "Reserved RAM while compiling", "Memory reserved for other applications while `Morfin shaders compile` runs without the title, e.g. 2G.", Value("2 GB");
        "run.swap_max", "Swap limit", "Maximum swap usage, e.g. 2G.", Value("2 GB");
    }
    "System" / "Captures" {
        "run.performance_history", "Keep performance history", "Save the last 60 seconds on exit. Shift+F3 captures another 30 seconds during play.", Switch(false);
    }
    "Discord" / "Discord" {
        "discord.status", "Show in Discord", "Shows the title on your Discord profile while you play. Needs only the Discord app running.", Switch(false);
        "discord.mission", "Show missions", "The story mission you are in, by name.", Switch(true);
        "discord.location", "Show location", "Where you are and how you move, e.g. Driving in Key Lento.", Switch(true);
        "discord.elapsed", "Show time played", "How long this session has run.", Switch(true);
        "discord.icon", "Icon", "Image shown on your Discord profile.", Value("Morfin");
        "discord.custom_icon", "Custom icon link", "Direct link to the main image (https://...).", Value("Unset");
        "discord.custom_small_icon", "Custom small icon link", "Optional direct link to the small corner badge (https://...).", Value("None,");
    }
    "Paths" / "Paths" {
        "paths.saves", "Saves", "Includes in-game menu settings.", Value("Default");
        "paths.cache", "Shader cache", "Compiled shaders. Rebuilt if deleted.", Value("Default");
        "paths.logs", "Run logs", "One log per launch.", Value("Default");
        "paths.deps", "Components", "Patched RADV and AMD FSR files.", Value("Default");
    }
}
