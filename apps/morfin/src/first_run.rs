//! Seed the selected title once. Never merge a preset into a player's saved settings
use crate::{options::starter_ini, profile::Profile};
use anyhow::{Context, Result};
use morfin_heart::achievements::{DEFAULT_TITLE_ID, detect_title_id};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

const DISPLAY: &str = include_str!("../../../config/series-s.toml");
const COLOUR: &str = include_str!("../../../config/colour.example.toml");
pub const HEADER: &str = "; Morfin Series S";

pub fn settings_path(local: &Path, folder: Option<&Path>) -> PathBuf {
    let id = folder.and_then(detect_title_id).unwrap_or(DEFAULT_TITLE_ID);
    env::var_os("MORFIN_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| local.join("data"))
        .join(format!("{id:08X}/settings.ini"))
}

pub fn eligible(bin: &Path, settings: &Path, dx12: bool) -> Result<bool> {
    Ok(dx12
        && settings.parent().and_then(Path::file_name)
            == Some(format!("{DEFAULT_TITLE_ID:08X}").as_ref())
        && !bin.join("config.toml").try_exists()?)
}

// Persist in the same directory so an interrupted first launch cannot leave a
// partial INI. A concurrent settings edit always wins
fn seed(path: &Path, text: &str) -> Result<()> {
    if path.try_exists()? {
        return Ok(());
    }
    let parent = path.parent().context("Missing profile folder")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.error.into()),
    }
}

// Existing installations without a portable override keep their original
// display defaults. The INI editor preserves comments across edits.
fn uses_starter(bin: &Path, settings: &Path, dx12: bool) -> Result<bool> {
    if !eligible(bin, settings, dx12)? {
        return Ok(false);
    }
    match fs::read_to_string(settings) {
        Ok(saved) => Ok(saved.trim_start_matches('\u{feff}').lines().next() == Some(HEADER)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

/// The profile the next launch would use, without creating any files.
pub fn preview(bin: &Path, settings: &Path) -> Result<Profile> {
    if uses_starter(bin, settings, true)? {
        return Profile::parse(DISPLAY);
    }
    Profile::load(bin.join("config.toml"))
}

/// The text a new config.toml starts from. Creating that file ends the first
/// run, so the matching settings.ini has to exist before it does.
pub fn portable_text(bin: &Path, settings: &Path) -> Result<&'static str> {
    if !uses_starter(bin, settings, true)? {
        return Ok("");
    }
    profile(bin, settings, true)?;
    Ok(DISPLAY)
}

pub fn profile(bin: &Path, settings: &Path, dx12: bool) -> Result<Profile> {
    if !uses_starter(bin, settings, dx12)? {
        return Profile::load(bin.join("config.toml"));
    }
    seed(settings, starter_ini())?;
    if let Err(e) = seed(&bin.join("colour.toml"), COLOUR) {
        eprintln!("Using the built in SDR colours because colour.toml could not be created: {e}");
    }
    Profile::parse(DISPLAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_install_is_stable_across_restarts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path();
        let ini = bin.join("data/7952987A/settings.ini");
        for _ in 0..2 {
            let p = profile(bin, &ini, true)?;
            assert_eq!(p.value("display.console_profile"), Some("series-s"));
            assert_eq!(p.value("display.resolution"), Some("1920x1080"));
            assert_eq!(p.tree_distance(), Some(1.25));
            assert_eq!(p.value("display.texture_detail"), Some("full"));
            assert_eq!(p.value("display.texture_residency"), Some("immediate"));
            assert_eq!(p.value("display.colour_filter"), Some("true"));
            assert_eq!(p.value("display.frame_pacing"), Some("game"));
            assert!(p.tr_q());
            assert_eq!(fs::read_to_string(&ini)?, starter_ini());
            assert_eq!(fs::read_to_string(bin.join("colour.toml"))?, COLOUR);
        }
        fs::write(bin.join("colour.toml"), "saturation = 1.2")?;
        let edited = starter_ini().replace("tree_quality = medium", "tree_quality = low");
        fs::write(&ini, &edited)?;
        profile(bin, &ini, true)?;
        assert_eq!(fs::read_to_string(&ini)?, edited);
        assert_eq!(
            fs::read_to_string(bin.join("colour.toml"))?,
            "saturation = 1.2"
        );
        Ok(())
    }

    #[test]
    fn skip_existing_settings_custom_profiles_and_other_modes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path();
        let ini = bin.join("7952987A/settings.ini");
        for (path, dx12) in [(ini.clone(), false), (bin.join("other/settings.ini"), true)] {
            assert_eq!(profile(bin, &path, dx12)?.tree_distance(), None);
            assert!(!path.exists());
        }
        fs::write(
            bin.join("config.toml"),
            "[display]\nconsole_profile = 'series-x'\ntree_lod_distance = 2",
        )?;
        assert_eq!(profile(bin, &ini, true)?.tree_distance(), Some(2.0));
        assert!(!ini.exists());
        fs::remove_file(bin.join("config.toml"))?;
        fs::create_dir_all(ini.parent().unwrap())?;
        let custom = "[picture]\r\nframe_generation = off\r\n";
        fs::write(&ini, custom)?;
        assert_eq!(profile(bin, &ini, true)?.tree_distance(), None);
        assert_eq!(fs::read_to_string(&ini)?, custom);
        assert!(!bin.join("colour.toml").exists());
        Ok(())
    }
}
