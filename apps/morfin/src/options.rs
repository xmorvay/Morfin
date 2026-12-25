//! edit only the selected entry. the launcher and the game share a graphics
//! catalog, an INI reader and the same per-title settings file
use crate::profile::Profile;
use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

#[rustfmt::skip]
#[allow(dead_code)]
#[path = "../../../x64/host/crates/morfin-host-game/src/settings.rs"]
mod catalog;
#[rustfmt::skip]
#[allow(dead_code)]
#[path = "../../../x64/host/crates/morfin-host-hle/src/settings/file.rs"]
mod file;

/// The same detail settings used by the 1080p profile. Auto selects DLSS
/// when it is available and keeps the host's device checks in control
pub fn starter_ini() -> &'static str {
    static INI: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let mut doc = file::File::parse(include_str!("../../../config/dlss-detail.ini"));
        for (key, value) in [
            ("upscaler", "default"),
            ("frame_generator", "default"),
            ("frame_generation", "2x"),
        ] {
            doc.set(key, value, catalog::Page::Picture);
        }
        format!("{}\n{}", crate::first_run::HEADER, doc.text())
    });
    &INI
}

fn definitions() -> impl Iterator<Item = &'static catalog::Setting> {
    catalog::SETTINGS.iter()
}

pub(crate) fn output_sizes() -> impl Iterator<Item = &'static str> {
    definitions()
        .filter(|def| def.key == "resolution")
        .flat_map(|def| def.choices.iter().map(|choice| choice.text))
}

pub(crate) fn valid_output_size(size: &str) -> bool {
    output_sizes().any(|choice| choice == size)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    General,
    Graphics,
    Detail,
    Display,
    Controls,
}
pub const TABS: [Tab; 4] = [Tab::Graphics, Tab::Detail, Tab::Display, Tab::Controls];

const GRAPHICS: &[(&str, &str)] = &[
    ("upscaler", "Upscaler"),
    ("upscaler_mode", "Quality mode"),
    ("upscaler_sharpening", "Sharpness"),
    ("frame_generation", "Frame generation"),
    ("frame_generator", "Frame generator"),
    ("reflex", "NVIDIA Reflex"),
];
const DISPLAY: &[(&str, &str)] = &[
    ("display_mode", "Window mode"),
    ("frame_rate", "Frame rate limit"),
    ("sync_interval", "Sync interval"),
    ("hdr", "HDR10"),
    ("motion_blur", "Motion blur"),
    ("first_person", "First-person camera"),
    ("gamma", "Gamma"),
    ("frame_warp", "Frame Warp"),
    ("first_person_fov", "First-person field of view"),
    ("hdr_peak_brightness", "Peak brightness"),
    ("hdr_paper_white", "Menu and HUD brightness"),
    ("ray_reconstruction", "Ray Reconstruction"),
    ("neural_rendering", "Neural rendering"),
    ("taa", "Anti-aliasing"),
    ("motion_blur_scale", "Motion blur strength"),
    ("motion_blur_limit", "Motion blur limit"),
    ("vignette", "Vignette"),
    ("depth_of_field", "Depth of field"),
    ("heat_haze", "Heat haze"),
    ("panel_scale", "Performance overlay size"),
    ("frame_warp_reach", "Frame Warp reach"),
    ("hdr_black_level", "Black level"),
    ("hdr_brightness", "HDR brightness"),
    ("upscaler_sharpener", "Sharpening filter"),
    ("neural_rendering_scale", "Neural rendering resolution"),
    ("aim_vignette", "Aim and speed vignette"),
    ("dark_edges", "Dark screen edges"),
    ("draw_scale", "Draw distance"),
    ("crowd_density", "Crowd density"),
    ("traffic_density", "Traffic density"),
    ("rain_fix", "Rain fix"),
    ("perf_alerts", "Performance alerts"),
    ("left_stick_sensitivity", "Left stick sensitivity"),
    ("left_stick_curve", "Left stick curve"),
    ("right_stick_sensitivity", "Right stick sensitivity"),
    ("right_stick_curve", "Right stick curve"),
];
const DETAIL: &[(&str, &str)] = &[
    ("global_illumination_quality", "Global illumination"),
    ("reflection_quality", "Reflections"),
    ("directional_shadow_quality", "Sun shadows"),
    ("local_shadow_quality", "Local light shadows"),
    ("shadow_grass_shadows", "Grass shadows"),
    ("volumetrics_lighting_quality", "Volumetric lighting"),
    ("texture_streaming_quality", "Texture streaming"),
    ("vehicle_max_texture_quality", "Vehicle textures"),
    ("lod_scale", "Object detail distance"),
    ("grass_lod", "Grass detail distance"),
    ("tree_quality", "Trees"),
    ("terrain_quality", "Terrain"),
    ("tessellation", "Tessellation"),
    ("hair_simulation_quality", "Hair simulation"),
    ("water_simulation_quality", "Water simulation"),
    ("bvh_quality", "Ray tracing geometry"),
    ("lighting_quality", "Lighting quality"),
    ("mirror_quality", "Mirror quality"),
    ("subsurface_scatter_quality", "Skin quality"),
    ("alpha_transmission", "Alpha transmission quality"),
    (
        "volumetrics_raymarch_resolution_unclamped",
        "Full resolution volumetrics",
    ),
    ("timecycle_quality", "Time of day quality"),
    ("directional_screen_space_shadow_quality", "Contact shadows"),
    ("shadow_alpha_shadow_quality", "Transparency shadow quality"),
    ("shadow_alpha_tinted_shadows", "Tinted shadows"),
    ("shadow_long_shadows", "Long shadows"),
    ("shadow_particle_shadows", "Particle shadows"),
    ("shadow_soft_shadows", "Soft shadows"),
    ("world_height_shadow_quality", "World height shadows"),
    ("rt_directional_shadows", "Ray traced sun shadows"),
    ("rt_local_shadows", "Ray traced local shadows"),
    ("rt_lod_light_shadows", "Ray traced distant light shadows"),
    ("rt_dynamic_shadows", "Ray traced dynamic shadows"),
    ("texture_quality", "Texture quality"),
    ("max_tex_upgrades_per_frame", "Texture upgrades per frame"),
    ("manual_mip_bias", "Texture mip bias"),
    ("weapon_max_texture_quality", "Weapon texture quality"),
    ("pom_quality", "Parallax occlusion quality"),
    ("decal_quality", "Decal quality"),
    ("tree_tessellation_enabled", "Tree tessellation"),
    ("imposter_quality", "Imposter quality"),
    ("deepsurface_quality", "Deformable surface quality"),
    ("vehicle_lod_bias", "Vehicle detail distance"),
    ("vehicle_hd_count", "Detailed vehicles"),
    ("decoration_resolution_shift", "Decoration resolution shift"),
    ("hair_gpu_memory_budget", "Hair memory budget"),
    ("fur_display_quality", "Fur quality"),
    ("particle_quality", "Particle quality"),
    ("particle_lighting_quality", "Particle lighting quality"),
    ("damage_models_enabled", "Damage models"),
    ("water_lighting_quality", "Water lighting quality"),
    ("water_reflection_res_x", "Water reflection width"),
    ("water_reflection_res_y", "Water reflection height"),
    ("water_reflection_ssr", "Water screen space reflections"),
    ("water_surface_wave_sim_quality", "Water surface waves"),
    ("water_tessellation_quality", "Water tessellation"),
    ("ssro_sample_count", "Ssro samples"),
    ("vrs_enabled", "Variable rate shading"),
    ("transfer_queues_enabled", "Transfer queues"),
];
// same steps as the mouse and keyboard menu in the Windows host
const CONTROLS: &[(&str, &str, &[&str])] = &[
    (
        "AimSensitivity",
        "Aim sensitivity",
        &[
            "0.0004", "0.0006", "0.0008", "0.0010", "0.0012", "0.0015", "0.0018", "0.0022",
            "0.0026", "0.0030", "0.0040", "0.0050", "0.0060",
        ],
    ),
    (
        "Sensitivity",
        "Weapon wheel sensitivity",
        &[
            "0.045", "0.075", "0.100", "0.135", "0.175", "0.220", "0.280", "0.350",
        ],
    ),
    ("InvertY", "Invert Y axis", &["0", "1"]),
    (
        "SprintMode",
        "Sprint input",
        &["tap", "holda", "click", "hold"],
    ),
    ("KeyboardDriving", "Keyboard driving", &["0", "1"]),
    ("WheelWeaponSwitch", "Scroll to switch weapons", &["0", "1"]),
];
const STOCK: &str = include_str!("../../../config/bindings-trq.ini");

pub struct Row {
    pub key: &'static str,
    pub label: &'static str,
    choices: Vec<&'static str>,
    pub index: Option<usize>,
    pub default: Option<usize>,
    pub locked: bool,
}
impl Row {
    pub fn value(&self) -> String {
        self.index
            .map_or_else(|| "Custom".into(), |i| self.name(self.choices[i]))
    }

    pub fn labels(&self) -> impl Iterator<Item = String> {
        self.choices.iter().map(|raw| self.name(raw))
    }

    pub fn about(&self) -> &'static str {
        definitions()
            .find(|def| def.key == self.key)
            .map_or("", |def| def.about)
    }

    fn name(&self, raw: &str) -> String {
        match (self.key, raw) {
            ("upscaler", "off") => "TAAU".into(),
            (_, "dlss" | "fsr") => raw.to_ascii_uppercase(),
            (_, "xess") => "XeSS".into(),
            (_, "holda") => "Hold A".into(),
            ("InvertY" | "KeyboardDriving" | "WheelWeaponSwitch", "1") => "On".into(),
            ("InvertY" | "KeyboardDriving" | "WheelWeaponSwitch", "0") => "Off".into(),
            ("frame_rate", n) if n != "default" => format!("{n} FPS"),
            ("upscaler" | "upscaler_mode" | "frame_generator", "default") => "Auto".into(),
            (_, "default") => {
                let value = definitions()
                    .find(|def| def.key == self.key)
                    .and_then(|def| def.target.layer_default());
                value.map_or_else(|| "Game default".into(), |v| format!("Default ({v})"))
            }
            _ => raw
                .split_whitespace()
                .map(|s| {
                    let mut text = s.to_owned();
                    if let Some(first) = text.get_mut(..1) {
                        first.make_ascii_uppercase();
                    }
                    text
                })
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}
fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => {
            ensure!(!text.contains('\0'), "Invalid settings encoding");
            Ok(Some(text))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn binding<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().rev().find_map(|line| {
        let (name, value) = line.trim_start_matches('\u{feff}').split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case(key)
            .then(|| value.split(['#', ';']).next().unwrap_or("").trim())
    })
}

fn edit_binding(text: &str, key: &str, value: &str) -> String {
    let mut output = text.to_owned();
    if let Some(old) = binding(text, key) {
        let start = old.as_ptr() as usize - text.as_ptr() as usize;
        output.replace_range(start..start + old.len(), value);
    } else {
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        if !output.is_empty() && !output.ends_with('\n') {
            output.push_str(eol);
        }
        output.push_str(&format!("{key} = {value}{eol}"));
    }
    output
}

#[derive(Default)]
pub struct Options {
    path: Option<PathBuf>,
    original: Option<String>,
    initial: &'static str,
    controls: bool,
    pub rows: Vec<Row>,
}
impl Options {
    pub fn current(tab: Tab, folder: Option<&Path>, dx12: bool) -> Result<Self> {
        if tab == Tab::General {
            return Ok(Self::default());
        }
        let local = PathBuf::from(env::var_os("LOCALAPPDATA").context("Missing LOCALAPPDATA")?)
            .join("Morfin")
            .join("Windows");
        let exe = env::current_exe()?;
        let bin = exe.parent().context("Missing launcher folder")?;
        let path = if tab == Tab::Controls {
            let profile = Profile::load(bin.join("config.toml"))?;
            ensure!(
                profile.tr_q() && env::var_os("MORFIN_MNK_BINDINGS").is_none(),
                "Custom input profile"
            );
            local.join("bindings-trq.ini")
        } else {
            crate::first_run::settings_path(&local, folder)
        };
        if tab != Tab::Controls && crate::first_run::eligible(bin, &path, dx12)? {
            return Self::load_initial(tab, Some(path), starter_ini());
        }
        Self::load(tab, Some(path))
    }

    pub fn load(tab: Tab, path: Option<PathBuf>) -> Result<Self> {
        Self::load_initial(tab, path, "")
    }

    fn load_initial(tab: Tab, path: Option<PathBuf>, initial: &'static str) -> Result<Self> {
        let original = path.as_deref().map(read).transpose()?.flatten();
        let text = original.as_deref().unwrap_or(initial);
        let rows =
            match tab {
                Tab::General => Vec::new(),
                Tab::Controls => CONTROLS
                    .iter()
                    .map(|&(key, label, choices)| {
                        let raw = binding(text, key)
                            .or_else(|| binding(STOCK, key))
                            .unwrap_or("");
                        let find = |raw: &str| {
                            choices.iter().position(|&v| {
                                v.eq_ignore_ascii_case(raw)
                                    || matches!((v.parse::<f32>(), raw.parse::<f32>()), (Ok(a), Ok(b)) if a == b)
                            })
                        };
                        Row {
                            key,
                            label,
                            choices: choices.to_vec(),
                            index: find(raw),
                            default: binding(STOCK, key).and_then(find),
                            locked: false,
                        }
                    })
                    .collect(),
                Tab::Graphics | Tab::Detail | Tab::Display => {
                    let doc = file::File::parse(text);
                    let list = match tab {
                        Tab::Detail => DETAIL,
                        Tab::Display => DISPLAY,
                        _ => GRAPHICS,
                    };
                    list.iter()
                        .map(|&(key, label)| {
                            let def = definitions().find(|d| d.key == key).expect("host option");
                            let index = doc
                                .entries()
                                .filter(|e| e.key == key)
                                .filter_map(|entry| {
                                    let raw = entry.value;
                                    if def.is_default_value(raw) {
                                        return Some(0);
                                    }
                                    def.choices
                                        .iter()
                                        .position(|c| {
                                            c.text.eq_ignore_ascii_case(raw)
                                                || raw
                                                    .parse::<f64>()
                                                    .is_ok_and(|n| (n - c.value).abs() < 1e-4)
                                        })
                                        .map(|i| i + 1)
                                })
                                .last()
                                .unwrap_or(0);
                            let choices = std::iter::once("default")
                                .chain(def.choices.iter().map(|c| c.text))
                                .collect();
                            let locked =
                                path.is_some() && def.env.is_some_and(|v| env::var_os(v).is_some());
                            Row {
                                key,
                                label,
                                choices,
                                index: Some(index),
                                default: Some(0),
                                locked,
                            }
                        })
                        .collect()
                }
            };
        Ok(Self {
            path,
            original,
            initial,
            controls: tab == Tab::Controls,
            rows,
        })
    }

    pub fn set(&mut self, row: usize, index: usize) -> Result<()> {
        let item = self.rows.get_mut(row).context("No such option")?;
        ensure!(!item.locked, "Controlled by environment");
        let path = self.path.as_deref().context("Preview only")?;
        let value = *item.choices.get(index).context("No such choice")?;
        let next = if self.controls {
            edit_binding(self.original.as_deref().unwrap_or(STOCK), item.key, value)
        } else {
            let mut doc = file::File::parse(self.original.as_deref().unwrap_or(self.initial));
            let page = definitions()
                .find(|def| def.key == item.key)
                .map_or(catalog::Page::Picture, |def| def.page);
            doc.set(item.key, value, page);
            doc.text()
        };
        let parent = path.parent().context("Missing settings directory")?;
        fs::create_dir_all(parent)?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(parent.join("launcher.lock"))?;
        lock.try_lock()?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(next.as_bytes())?;
        temp.as_file().sync_all()?;
        ensure!(read(path)? == self.original, "File changed while editing");
        if self.original.is_some() {
            temp.persist(path)?;
        } else {
            temp.persist_noclobber(path)?;
        }
        self.original = Some(next);
        item.index = Some(index);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Options {
        fn adjust(&mut self, row: usize, delta: isize) -> Result<()> {
            let item = &self.rows[row];
            let index = item.index.map_or(0, |i| {
                (i as isize + delta).rem_euclid(item.choices.len() as isize) as usize
            });
            self.set(row, index)
        }
    }

    #[test]
    fn starter_values_match_the_detail_preset_and_allow_other_gpus() {
        check_profile(starter_ini());
        let doc = file::File::parse(starter_ini());
        let values = doc
            .entries()
            .map(|e| (e.key, e.value))
            .collect::<std::collections::HashMap<_, _>>();
        for (key, value) in [
            ("frame_rate", "120"),
            ("frame_generation", "2x"),
            ("frame_generator", "default"),
            ("upscaler", "default"),
            ("upscaler_mode", "fine detail"),
            ("tree_quality", "medium"),
            ("imposter_quality", "medium"),
            ("texture_quality", "high"),
            ("texture_streaming_quality", "medium"),
            ("tex_lod_scale_buildings", "1.5"),
            ("tex_lod_scale_lod", "3"),
            ("tex_lod_scale_slod1", "6"),
            ("global_illumination_quality", "high"),
            ("local_shadow_quality", "high"),
            ("shadow_grass_shadows", "medium"),
            ("volumetrics_lighting_quality", "medium"),
            ("water_simulation_quality", "high"),
            ("water_surface_wave_sim_quality", "high"),
        ] {
            assert_eq!(values.get(key), Some(&value), "{key}");
        }
    }

    #[test]
    fn editing_before_first_play_keeps_all_other_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("7952987A/settings.ini");
        let mut opts = Options::load_initial(Tab::Display, Some(path.clone()), starter_ini())?;
        let i = opts
            .rows
            .iter()
            .position(|r| r.key == "frame_rate")
            .unwrap();
        assert_eq!(opts.rows[i].value(), "120 FPS");
        assert!(!path.exists());
        opts.rows[i].locked = false;
        opts.adjust(i, 1)?;
        let edited = fs::read_to_string(&path)?;
        assert!(edited.contains("tree_quality = medium"));
        assert!(!edited.contains("frame_rate = 120"));
        assert_eq!(
            crate::first_run::profile(dir.path(), &path, true)?.tree_distance(),
            Some(1.25)
        );
        assert_eq!(fs::read_to_string(path)?, edited);
        Ok(())
    }

    #[test]
    fn bundled_quality_profile_uses_supported_ini_values() {
        check_profile(include_str!("../../../config/dlss-quality.ini"));
    }

    #[test]
    fn bundled_detail_profile_uses_supported_ini_values() {
        check_profile(include_str!("../../../config/dlss-detail.ini"));
    }

    #[test]
    fn city_profile_only_changes_bounced_light_quality() {
        let city = include_str!("../../../config/dlss-city.ini");
        let detail = include_str!("../../../config/dlss-detail.ini");
        check_profile(city);
        assert!(detail.contains("global_illumination_quality = high"));
        assert_eq!(
            city,
            detail.replace(
                "global_illumination_quality = high",
                "global_illumination_quality = medium",
            )
        );
    }

    #[test]
    fn bundled_distance_profile_uses_supported_ini_values() {
        check_profile(include_str!("../../../config/dlss-distance.ini"));
    }

    fn check_profile(text: &str) {
        let doc = file::File::parse(text);
        assert!(doc.strays().next().is_none());
        let mut keys = std::collections::HashSet::new();
        for entry in doc.entries() {
            let key = entry.key;
            assert!(keys.insert(key), "Duplicate setting {key}");
            let def = definitions()
                .find(|d| d.key == key)
                .unwrap_or_else(|| panic!("{key}"));
            assert!(!def.at_launch(), "{key} must be set by the launcher");
            assert!(
                def.is_default_value(entry.value)
                    || def.choices.iter().any(|c| c.text == entry.value),
                "{key} = {}",
                entry.value
            );
        }
        assert!(keys.contains("tex_lod_scale_buildings"));
        assert!(keys.contains("upscaler_mode"));
    }

    #[test]
    fn every_graphics_and_display_choice_round_trips() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.ini");
        for (tab, count, page) in [
            (Tab::Graphics, 6, catalog::Page::Picture),
            (Tab::Detail, DETAIL.len(), catalog::Page::Untested),
            (Tab::Display, DISPLAY.len(), catalog::Page::Picture),
        ] {
            let mut opts = Options::load(tab, Some(path.clone()))?;
            assert_eq!(opts.rows.len(), count);
            for i in 0..opts.rows.len() {
                opts.rows[i].locked = false;
                let def = definitions().find(|d| d.key == opts.rows[i].key).unwrap();
                assert!(!def.at_launch() && def.page == page);
                for _ in 0..opts.rows[i].choices.len() {
                    opts.adjust(i, 1)?;
                    let loaded = Options::load(tab, Some(path.clone()))?;
                    assert_eq!(loaded.rows[i].index, opts.rows[i].index);
                }
                assert_eq!(opts.rows[i].index, Some(0));
            }
        }
        Ok(())
    }

    #[test]
    fn settings_are_read_only_until_edited_and_reject_stale_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.ini");
        let _ = Options::load(Tab::Graphics, Some(path.clone()))?;
        assert!(!path.exists());
        fs::write(
            &path,
            "\u{feff}; Keep me\r\n[picture]\r\nupscaler = dlss\r\nother_key = 12\r\n",
        )?;
        let mut opts = Options::load(Tab::Graphics, Some(path.clone()))?;
        assert_eq!(opts.rows[0].value(), "DLSS");
        opts.rows[0].locked = false;
        opts.adjust(0, 1)?;
        let text = fs::read_to_string(&path)?;
        assert_eq!(
            text,
            "\u{feff}; Keep me\r\n[picture]\r\nupscaler = fsr\r\nother_key = 12\r\n"
        );
        fs::write(&path, "upscaler = xess\n")?;
        assert!(opts.adjust(0, -1).is_err());
        assert_eq!(fs::read_to_string(&path)?, "upscaler = xess\n");
        assert_eq!(opts.rows[0].value(), "FSR");
        Ok(())
    }
    #[test]
    fn controls_preserve_turkish_text_and_custom_keys() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("bindings-trq.ini");
        let input =
            "\u{feff}# Şehir\r\nSprint = İ\r\nInvertY = 0   # keep\r\nA = Shift\r\nA = Enter\r\n";
        fs::write(&path, input)?;
        let mut opts = Options::load(Tab::Controls, Some(path.clone()))?;
        opts.adjust(2, 1)?;
        assert_eq!(
            fs::read_to_string(&path)?,
            input.replace("InvertY = 0", "InvertY = 1")
        );
        assert_eq!(
            Options::load(Tab::Controls, Some(path))?.rows[2].value(),
            "On"
        );
        Ok(())
    }
    #[test]
    fn new_bindings_keep_full_layout_on_first_sync() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("bindings-trq.ini");
        let mut opts = Options::load(Tab::Controls, Some(path.clone()))?;
        assert!(!path.exists());
        for row in &opts.rows {
            assert!(row.index.is_some());
        }
        opts.adjust(0, 1)?;
        let src = dir.path().join("stock.ini");
        fs::write(&src, STOCK)?;
        crate::bindings::sync(&src, &path)?;
        let text = fs::read_to_string(&path)?;
        assert_eq!(binding(&text, "TurkishQ"), Some("1"));
        assert_eq!(binding(&text, "AimSensitivity"), Some("0.0018"));
        assert_eq!(binding(&text, "Sprint"), binding(STOCK, "Sprint"));
        Ok(())
    }
}
