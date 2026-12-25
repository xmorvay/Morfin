//! Every setting the launcher shows and the file each one is stored in.
use crate::{
    first_run,
    launch::Renderer,
    library,
    options::{self, Options, TABS, Tab},
    portable,
    profile::Profile,
    upcoming::{self, Control},
};
use anyhow::{Context, Result};
use morfin_gui::{
    Component, Place, SettingItem, SettingKind, StepItem, StepState, Theme,
    slint::{ModelRc, SharedString, VecModel},
};
use std::{
    env,
    path::{Path, PathBuf},
};

pub const CONSOLE: &str = "display.console_profile";
pub const RESOLUTION: &str = "display.resolution";
pub const THEME: &str = "launcher.theme";
pub const LANGUAGE: &str = "launcher.language";
pub const SNOW: &str = "launcher.snow";
pub const GAME: &str = "game";
const RENDERER: &str = "launcher.renderer";

enum Values {
    Switch,
    Choice(&'static [(&'static str, &'static str)]),
}

struct Portable {
    key: &'static str,
    group: &'static str,
    section: &'static str,
    title: &'static str,
    help: &'static str,
    values: Values,
    default: &'static str,
}

const PORTABLE: &[Portable] = &[
    Portable {
        key: RENDERER,
        group: "General",
        section: "Title",
        title: "Renderer",
        help: "Vulkan is experimental and always uses the Series S preset.",
        values: Values::Choice(&[("DirectX 12", "dx12"), ("Vulkan", "vulkan")]),
        default: "dx12",
    },
    Portable {
        key: CONSOLE,
        group: "General",
        section: "Title",
        title: "Console mode",
        help: "Series X raises detail, shadows and textures. It uses more video memory.",
        values: Values::Choice(&[("Series S", "series-s"), ("Series X", "series-x")]),
        default: "series-s",
    },
    Portable {
        key: "title.turkish_subtitles",
        group: "General",
        section: "Title",
        title: "Turkish subtitles",
        help: "",
        values: Values::Switch,
        default: "true",
    },
    Portable {
        key: "display.tree_lod_distance",
        group: "Graphics",
        section: "Detail",
        title: "Tree distance",
        help: "Keeps trees in 3D farther away.",
        values: Values::Choice(&[
            ("1x", "1"),
            ("1.25x", "1.25"),
            ("1.5x", "1.5"),
            ("2x", "2"),
            ("3x", "3"),
            ("4x", "4"),
        ]),
        default: "1",
    },
    Portable {
        key: "display.texture_detail",
        group: "Graphics",
        section: "Detail",
        title: "Texture detail",
        help: "Lower this first if video memory runs out.",
        values: Values::Choice(&[("Full", "full"), ("Half", "half"), ("Quarter", "quarter")]),
        default: "full",
    },
    Portable {
        key: "display.small_objects",
        group: "Graphics",
        section: "Detail",
        title: "Small distant objects",
        help: "",
        values: Values::Choice(&[
            ("Default", "default"),
            ("Fewer", "fewer"),
            ("Fewest", "fewest"),
        ]),
        default: "default",
    },
    Portable {
        key: "display.load_ray_tracing",
        group: "Graphics",
        section: "Ray tracing",
        title: "Ray tracing",
        help: "",
        values: Values::Switch,
        default: "true",
    },
    Portable {
        key: "display.colour_filter",
        group: "Display",
        section: "Picture",
        title: "Natural light",
        help: "Adjusts the SDR scene with the values in colour.toml.",
        values: Values::Switch,
        default: "false",
    },
    Portable {
        key: "display.frame_pacing",
        group: "Display",
        section: "Window",
        title: "Frame pacing",
        help: "Game skips the extra Reflex wait on native frames and can add input latency.",
        values: Values::Choice(&[("Auto", "auto"), ("Game", "game")]),
        default: "auto",
    },
    Portable {
        key: "display.texture_residency",
        group: "Display",
        section: "Window",
        title: "Texture residency",
        help: "Immediate can help when paging causes stutter.",
        values: Values::Choice(&[("Auto", "auto"), ("Immediate", "immediate")]),
        default: "auto",
    },
];

fn stored(profile: &Profile, name: &str) -> Option<String> {
    if name == "display.tree_lod_distance" {
        return profile.tree_distance().map(|v| v.to_string());
    }
    profile.value(name).map(str::to_owned)
}

pub fn strings(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from_iter(
        items.into_iter().map(SharedString::from),
    ))
}

/// The page and section of a setting stored in settings.ini or the bindings file.
fn place(key: &str) -> (&'static str, &'static str) {
    match key {
        "gamma" => ("Display", "Picture"),
        "frame_warp" | "frame_warp_reach" | "display_mode" | "frame_rate" | "sync_interval" => {
            ("Display", "Window")
        }
        "first_person_fov" | "first_person" => ("Display", "Camera and HUD"),
        "hdr_peak_brightness"
        | "hdr_paper_white"
        | "hdr_black_level"
        | "hdr_brightness"
        | "hdr" => ("Display", "HDR"),
        "ray_reconstruction"
        | "taa"
        | "upscaler_sharpener"
        | "upscaler"
        | "upscaler_mode"
        | "upscaler_sharpening" => ("Graphics", "Upscaling"),
        "neural_rendering" | "neural_rendering_scale" => ("Graphics", "Neural rendering"),
        "motion_blur_scale" | "vignette" | "depth_of_field" | "heat_haze" | "aim_vignette"
        | "dark_edges" | "rain_fix" | "motion_blur" => ("Graphics", "Effects"),
        "motion_blur_limit" | "ssro_sample_count" | "vrs_enabled" | "transfer_queues_enabled" => {
            ("Graphics", "Image and performance")
        }
        "panel_scale" | "perf_alerts" => ("Overlays", "Performance overlay"),
        "lighting_quality"
        | "mirror_quality"
        | "subsurface_scatter_quality"
        | "alpha_transmission"
        | "volumetrics_raymarch_resolution_unclamped"
        | "timecycle_quality"
        | "global_illumination_quality"
        | "reflection_quality"
        | "volumetrics_lighting_quality" => ("Graphics", "Lighting"),
        "directional_screen_space_shadow_quality"
        | "shadow_alpha_shadow_quality"
        | "shadow_alpha_tinted_shadows"
        | "shadow_long_shadows"
        | "shadow_particle_shadows"
        | "shadow_soft_shadows"
        | "world_height_shadow_quality"
        | "directional_shadow_quality"
        | "local_shadow_quality"
        | "shadow_grass_shadows" => ("Graphics", "Shadows"),
        "rt_directional_shadows"
        | "rt_local_shadows"
        | "rt_lod_light_shadows"
        | "rt_dynamic_shadows"
        | "bvh_quality" => ("Graphics", "Ray tracing quality"),
        "texture_quality"
        | "max_tex_upgrades_per_frame"
        | "manual_mip_bias"
        | "weapon_max_texture_quality"
        | "pom_quality"
        | "decal_quality"
        | "texture_streaming_quality"
        | "vehicle_max_texture_quality"
        | "tessellation" => ("Graphics", "Textures"),
        "tree_tessellation_enabled"
        | "imposter_quality"
        | "deepsurface_quality"
        | "vehicle_lod_bias"
        | "vehicle_hd_count"
        | "decoration_resolution_shift"
        | "crowd_density"
        | "traffic_density"
        | "tree_quality"
        | "terrain_quality" => ("Graphics", "World"),
        "hair_gpu_memory_budget"
        | "fur_display_quality"
        | "particle_quality"
        | "particle_lighting_quality"
        | "damage_models_enabled"
        | "hair_simulation_quality" => ("Graphics", "Characters and effects"),
        "water_lighting_quality"
        | "water_reflection_res_x"
        | "water_reflection_res_y"
        | "water_reflection_ssr"
        | "water_surface_wave_sim_quality"
        | "water_tessellation_quality"
        | "water_simulation_quality" => ("Graphics", "Water"),
        "draw_scale" | "lod_scale" | "grass_lod" => ("Graphics", "Detail"),
        "left_stick_sensitivity"
        | "left_stick_curve"
        | "right_stick_sensitivity"
        | "right_stick_curve" => ("Input", "Controller"),
        "frame_generation" | "frame_generator" | "reflex" => ("Graphics", "Frame generation"),
        "AimSensitivity" | "Sensitivity" | "InvertY" => ("Input", "Mouse"),
        _ => ("Input", "Controls"),
    }
}

fn output_name(size: &str) -> String {
    size.replace('x', " x ")
}

pub struct Settings {
    pub bin: PathBuf,
    pub ini: PathBuf,
    pub folder: Option<PathBuf>,
    pub mode: Renderer,
    pub profile: Profile,
    rows: Vec<(Tab, Options)>,
    pub custom_input: bool,
    pub preview: bool,
}

impl Settings {
    pub fn open(preview: bool) -> Result<Self> {
        let bin = env::current_exe()?
            .parent()
            .context("Missing launcher folder")?
            .to_path_buf();
        let mut settings = Self {
            bin,
            ini: PathBuf::new(),
            folder: None,
            mode: Renderer::default(),
            profile: Profile::default(),
            rows: Vec::new(),
            custom_input: false,
            preview,
        };
        settings.reload()?;
        Ok(settings)
    }

    // The game writes settings.ini too, so every edit starts from the files on disk.
    pub fn reload(&mut self) -> Result<()> {
        self.rows.clear();
        if self.preview {
            self.profile = first_run::preview(
                Path::new(""),
                &first_run::settings_path(Path::new(""), None),
            )?;
            for tab in &TABS {
                self.rows.push((*tab, Options::load(*tab, None)?));
            }
            return Ok(());
        }
        self.folder = library::current();
        self.ini = first_run::settings_path(&library::user_dir()?, self.folder.as_deref());
        self.profile = first_run::preview(&self.bin, &self.ini)?;
        self.mode = Renderer::from_name(self.profile.value(RENDERER));
        self.custom_input = !self.profile.tr_q() || env::var_os("MORFIN_MNK_BINDINGS").is_some();
        for tab in &TABS {
            if *tab == Tab::Controls && self.custom_input {
                continue;
            }
            let rows = Options::current(*tab, self.folder.as_deref(), self.mode == Renderer::Dx12)?;
            self.rows.push((*tab, rows));
        }
        Ok(())
    }

    pub fn row(&self, key: &str) -> Option<&options::Row> {
        self.rows
            .iter()
            .flat_map(|(_, options)| &options.rows)
            .find(|row| row.key == key)
    }

    fn portable(&self, item: &Portable) -> String {
        stored(&self.profile, item.key).unwrap_or_else(|| item.default.into())
    }

    pub fn series_x(&self) -> bool {
        self.mode == Renderer::Dx12 && self.profile.value(CONSOLE) == Some("series-x")
    }

    pub fn choose(&mut self, key: &str, index: usize) -> Result<()> {
        if key == RESOLUTION {
            let size = options::output_sizes().nth(index).context("No such size")?;
            return self.write(RESOLUTION, size);
        }
        if let Some(item) = PORTABLE.iter().find(|item| item.key == key) {
            let raw = match item.values {
                Values::Choice(choices) => choices.get(index).context("No such choice")?.1,
                Values::Switch => ["false", "true"][index.min(1)],
            };
            return self.write(key, raw);
        }
        self.reload()?;
        for (_, options) in &mut self.rows {
            if let Some(row) = options.rows.iter().position(|row| row.key == key) {
                return options.set(row, index);
            }
        }
        anyhow::bail!("Unknown setting {key}")
    }

    pub fn clear(&mut self, key: &str) -> Result<()> {
        if matches!(key, RESOLUTION | LANGUAGE) || PORTABLE.iter().any(|item| item.key == key) {
            portable::set(&self.bin, &self.ini, key, None)?;
            return self.reload();
        }
        self.reload()?;
        let index = self
            .row(key)
            .and_then(|row| row.default)
            .context("No default value")?;
        self.choose(key, index)
    }

    pub fn write(&mut self, key: &str, raw: &str) -> Result<()> {
        portable::set(&self.bin, &self.ini, key, Some(raw))?;
        self.reload()
    }

    pub fn items(&self) -> Vec<(&'static str, SettingItem)> {
        let base = |key: &str, section: &str, title: &str, help: &str, kind| SettingItem {
            key: key.into(),
            section: section.into(),
            title: title.into(),
            help: help.into(),
            kind,
            chosen: -1,
            ..Default::default()
        };
        let folder = self
            .folder
            .as_ref()
            .map_or_else(String::new, |p| p.display().to_string());
        let sizes: Vec<_> = options::output_sizes().collect();
        let size = self.profile.value(RESOLUTION);
        let mut items = vec![(
            "General",
            SettingItem {
                text: folder.into(),
                placeholder: "Not set".into(),
                ..base(GAME, "Title", "Title folder", "", SettingKind::Path)
            },
        )];
        for item in PORTABLE {
            let raw = self.portable(item);
            let mut entry = base(
                item.key,
                item.section,
                item.title,
                item.help,
                SettingKind::Toggle,
            );
            entry.on = raw == "true";
            if let Values::Choice(choices) = item.values {
                let chosen = choices.iter().position(|(_, value)| *value == raw);
                entry.kind = SettingKind::Choice;
                entry.chosen = chosen.map_or(-1, |i| i as i32);
                entry.shown = chosen.map_or("Custom", |i| choices[i].0).into();
                entry.choices = strings(choices.iter().map(|(label, _)| (*label).to_owned()));
            }
            entry.unavailable = item.key == CONSOLE && self.mode == Renderer::Vulkan;
            entry.resettable = raw != item.default;
            items.push((item.group, entry));
            if item.key == CONSOLE {
                items.push((
                    "General",
                    SettingItem {
                        chosen: size
                            .and_then(|size| sizes.iter().position(|s| *s == size))
                            .map_or(-1, |i| i as i32),
                        shown: self.output().into(),
                        resettable: size.is_some_and(|size| size != "default"),
                        choices: strings(sizes.iter().map(|s| output_name(s))),
                        unavailable: self.mode == Renderer::Vulkan,
                        ..base(
                            RESOLUTION,
                            "Title",
                            "Output resolution",
                            "",
                            SettingKind::Choice,
                        )
                    },
                ));
            }
        }
        for row in self.rows.iter().flat_map(|(_, options)| &options.rows) {
            let (group, section) = place(row.key);
            items.push((
                group,
                SettingItem {
                    choices: strings(row.labels()),
                    chosen: row.index.map_or(-1, |i| i as i32),
                    shown: row.value().into(),
                    unavailable: row.locked,
                    resettable: !row.locked && row.index != row.default,
                    ..base(
                        row.key,
                        section,
                        row.label,
                        row.about(),
                        SettingKind::Choice,
                    )
                },
            ));
        }
        for item in upcoming::SETTINGS {
            let mut entry = base(
                item.key,
                item.section,
                item.title,
                item.help,
                SettingKind::Toggle,
            );
            entry.unavailable = true;
            match item.control {
                Control::Switch(on) => entry.on = on,
                Control::Value(value) => {
                    entry.kind = SettingKind::Choice;
                    entry.chosen = 0;
                    entry.shown = value.into();
                    entry.choices = strings([value.to_owned()]);
                }
            }
            if !items.iter().any(|(group, own)| {
                *group == item.group && own.section == item.section && !own.unavailable
            }) {
                entry.section_note = "Not in Morfin yet.".into();
            }
            items.push((item.group, entry));
        }
        items.sort_by_key(|(group, item)| {
            upcoming::GROUPS
                .iter()
                .enumerate()
                .find(|(_, (name, _))| name == group)
                .map(|(at, (_, sections))| (at, sections.iter().position(|s| item.section == *s)))
        });
        items
    }

    fn output(&self) -> String {
        match self.profile.value(RESOLUTION) {
            Some(size) if self.mode == Renderer::Dx12 && size != "default" => output_name(size),
            _ if self.series_x() => output_name("1920x1080"),
            _ => "Saved in game".into(),
        }
    }

    pub fn theme(&self) -> Theme {
        match self.profile.value(THEME) {
            Some("light") => Theme::Light,
            Some("dark") => Theme::Dark,
            Some("original") => Theme::Original,
            _ => Theme::Christmas,
        }
    }

    pub fn steps(&self) -> Vec<StepItem> {
        [
            (Component::Dlss, "DLSS", "dlss"),
            (Component::Dlssg, "DLSS Frame Generation", "streamline"),
        ]
        .into_iter()
        .map(|(component, title, dir)| StepItem {
            component,
            title: title.into(),
            state: if self.bin.join(dir).is_dir() {
                StepState::Done
            } else {
                StepState::Optional
            },
            ..Default::default()
        })
        .collect()
    }

    pub fn places(&self) -> Vec<Place> {
        let user = library::user_dir().unwrap_or_default();
        let game = self.folder.clone().unwrap_or_default();
        [
            ("Title", "folder", game),
            ("Saves and data", "folder", library::data_dir(&user)),
            ("Mods", "folder", library::mods_dir(&user)),
            ("Launcher settings", "list", self.bin.join("config.toml")),
            ("Game settings", "list", self.ini.clone()),
        ]
        .into_iter()
        .map(|(label, icon, path)| Place {
            label: label.into(),
            icon: icon.into(),
            shown: path.display().to_string().into(),
            path: if path.exists() {
                path.display().to_string().into()
            } else {
                SharedString::new()
            },
        })
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_has_a_group_and_a_valid_default() -> Result<()> {
        let settings = Settings::open(true)?;
        let items = settings.items();
        let mut keys = std::collections::HashSet::new();
        for (group, item) in &items {
            assert!(keys.insert(item.key.clone()), "duplicate {}", item.key);
            assert!(
                upcoming::GROUPS
                    .iter()
                    .any(|(name, sections)| name == group
                        && sections.iter().any(|s| item.section == *s)),
                "{}",
                item.key
            );
            if item.kind == SettingKind::Choice {
                assert!(item.chosen >= 0, "{}", item.key);
            }
        }
        for item in PORTABLE {
            if let Values::Choice(choices) = item.values {
                assert!(choices.iter().any(|(_, raw)| *raw == item.default));
            }
        }
        assert!(!settings.series_x());
        Ok(())
    }
}
