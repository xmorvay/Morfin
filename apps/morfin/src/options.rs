//! edit only the selected entry. the launcher and the game share a graphics
//! catalog, an INI reader and the same per-title settings file.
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
/// when it is available and keeps the host's device checks in control.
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

pub(crate) fn valid_output_size(size: &str) -> bool {
    definitions()
        .find(|def| def.key == "resolution")
        .is_some_and(|def| def.choices.iter().any(|choice| choice.text == size))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    General,
    Graphics,
    Display,
    Controls,
}
pub const TABS: [(Tab, &str); 4] = [
    (Tab::General, "General"),
    (Tab::Graphics, "Graphics"),
    (Tab::Display, "Display"),
    (Tab::Controls, "Controls"),
];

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
];
// same steps as the mouse and keyboard menu in the Windows host.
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
    key: &'static str,
    pub label: &'static str,
    choices: Vec<&'static str>,
    index: Option<usize>,
    pub locked: bool,
}
impl Row {
    pub fn value(&self) -> String {
        let Some(i) = self.index else {
            return "Custom".into();
        };
        let raw = self.choices[i];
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
            .join("Morfin/Windows");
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
                        let index = choices.iter().position(|&v| v.eq_ignore_ascii_case(raw)
                    || matches!((v.parse::<f32>(),raw.parse::<f32>()),(Ok(a),Ok(b)) if a==b));
                        Row {
                            key,
                            label,
                            choices: choices.to_vec(),
                            index,
                            locked: false,
                        }
                    })
                    .collect(),
                Tab::Graphics | Tab::Display => {
                    let doc = file::File::parse(text);
                    let list = if tab == Tab::Display {
                        DISPLAY
                    } else {
                        GRAPHICS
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

    pub fn adjust(&mut self, row: usize, delta: isize) -> Result<()> {
        let item = self.rows.get_mut(row).context("No such option")?;
        ensure!(!item.locked, "Controlled by environment");
        let path = self.path.as_deref().context("Preview only")?;
        let index = match item.index {
            Some(i) => (i as isize + delta).rem_euclid(item.choices.len() as isize) as usize,
            None => 0,
        };
        let value = item.choices[index];
        let next = if self.controls {
            edit_binding(self.original.as_deref().unwrap_or(STOCK), item.key, value)
        } else {
            let mut doc = file::File::parse(self.original.as_deref().unwrap_or(self.initial));
            doc.set(item.key, value, catalog::Page::Picture);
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
        for tab in [Tab::Graphics, Tab::Display] {
            let mut opts = Options::load(tab, Some(path.clone()))?;
            assert_eq!(opts.rows.len(), 6);
            for i in 0..opts.rows.len() {
                opts.rows[i].locked = false;
                let def = definitions().find(|d| d.key == opts.rows[i].key).unwrap();
                assert!(!def.at_launch() && def.page == catalog::Page::Picture);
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
