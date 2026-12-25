//! Edit one key of the config.toml beside the launcher and keep the rest of the file.
use anyhow::{Context, Result, ensure};
use std::{fs, io::Write, path::Path};
use toml_edit::{DocumentMut, Item, Value};

fn typed(raw: &str) -> Value {
    if let Ok(flag) = raw.parse::<bool>() {
        return flag.into();
    }
    raw.parse::<f64>().map_or_else(|_| raw.into(), Value::from)
}

fn edit(text: &str, name: &str, raw: Option<&str>) -> Result<String> {
    let (section, key) = name.split_once('.').context("Missing section")?;
    let mut doc: DocumentMut = text.parse().context("Could not read config.toml")?;
    let table = doc
        .entry(section)
        .or_insert_with(toml_edit::table)
        .as_table_like_mut()
        .context("Invalid section in config.toml")?;
    let Some(raw) = raw else {
        table.remove(key);
        return Ok(doc.to_string());
    };
    let mut value = typed(raw);
    if let Some(old) = table.get(key).and_then(Item::as_value) {
        *value.decor_mut() = old.decor().clone();
    }
    table.insert(key, Item::Value(value));
    Ok(doc.to_string())
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn set(bin: &Path, settings: &Path, name: &str, raw: Option<&str>) -> Result<()> {
    let path = bin.join("config.toml");
    let original = read(&path)?;
    let text = match &original {
        Some(text) => text,
        None => crate::first_run::portable_text(bin, settings)?,
    };
    let next = edit(text, name, raw)?;
    let mut temp = tempfile::NamedTempFile::new_in(bin)?;
    temp.write_all(next.as_bytes())?;
    temp.as_file().sync_all()?;
    ensure!(read(&path)? == original, "File changed while editing");
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Profile;

    #[test]
    fn one_key_changes_and_the_rest_stays() -> Result<()> {
        let text =
            "# Mine\n[display]\nconsole_profile = 'series-s' # preset\ntree_lod_distance = 1.25\n";
        let next = edit(text, "display.console_profile", Some("series-x"))?;
        assert_eq!(next, text.replace("'series-s'", "\"series-x\""));
        let next = edit(&next, "title.turkish_subtitles", Some("false"))?;
        assert!(next.starts_with("# Mine\n[display]\n"));
        let profile = Profile::parse(&next)?;
        assert_eq!(profile.value("title.turkish_subtitles"), Some("false"));
        assert_eq!(profile.tree_distance(), Some(1.25));
        let next = edit(&next, "display.tree_lod_distance", Some("2"))?;
        assert_eq!(Profile::parse(&next)?.tree_distance(), Some(2.0));
        let cleared = edit(&next, "display.tree_lod_distance", None)?;
        assert_eq!(Profile::parse(&cleared)?.tree_distance(), None);
        assert!(cleared.contains("console_profile"));
        assert!(edit("[broken", "display.resolution", Some("1920x1080")).is_err());
        Ok(())
    }

    #[test]
    fn first_edit_keeps_the_starter_profile() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path();
        let ini = bin.join("data/7952987A/settings.ini");
        let before = crate::first_run::preview(bin, &ini)?;
        assert_eq!(before.value("display.console_profile"), Some("series-s"));
        assert!(!ini.exists() && !bin.join("colour.toml").exists());
        set(bin, &ini, "display.console_profile", Some("series-x"))?;
        let after = crate::first_run::profile(bin, &ini, true)?;
        assert_eq!(after.value("display.console_profile"), Some("series-x"));
        assert_eq!(after.value("display.colour_filter"), Some("true"));
        assert_eq!(after.tree_distance(), Some(1.25));
        assert_eq!(fs::read_to_string(&ini)?, crate::options::starter_ini());
        assert!(bin.join("colour.toml").exists());
        Ok(())
    }

    #[test]
    fn existing_settings_do_not_gain_the_starter_profile() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path();
        let ini = bin.join("7952987A/settings.ini");
        fs::create_dir_all(ini.parent().unwrap())?;
        fs::write(&ini, "[picture]\nupscaler = fsr\n")?;
        set(bin, &ini, "display.console_profile", Some("series-x"))?;
        let profile = Profile::load(bin.join("config.toml"))?;
        assert_eq!(profile.value("display.console_profile"), Some("series-x"));
        assert_eq!(profile.tree_distance(), None);
        assert_eq!(fs::read_to_string(&ini)?, "[picture]\nupscaler = fsr\n");
        Ok(())
    }
}
