//! The files the host loads before the game. A mod that is off waits in a subfolder it does not read.
use anyhow::{Context, Result, ensure};
use morfin_gui::ModEntry;
use std::{
    fs,
    path::{Path, PathBuf},
};

const OFF: &str = "disabled";
const TINTS: usize = 6;

fn kind(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?;
    if ext.eq_ignore_ascii_case("dll") {
        Some("DLL")
    } else if ext.eq_ignore_ascii_case("asi") {
        Some("ASI")
    } else {
        None
    }
}

fn entry(path: &Path, size: u64, enabled: bool) -> Option<ModEntry> {
    let kind = kind(path)?;
    let file = path.file_name()?.to_str()?;
    let title = path.file_stem()?.to_str()?.replace(['_', '-'], " ");
    let size = match size {
        0..1_048_576 => format!("{} KB", size.div_ceil(1024)),
        _ => format!("{:.1} MB", size as f64 / 1_048_576.),
    };
    let first = title.chars().find(|c| c.is_alphanumeric()).unwrap_or('?');
    Some(ModEntry {
        file: file.into(),
        label: format!("{kind} mod").into(),
        enabled,
        caption: format!("{kind}, {size}").into(),
        initial: first.to_uppercase().to_string().into(),
        switchable: true,
        note: "Loaded before the game starts.".into(),
        tint: (file.bytes().map(usize::from).sum::<usize>() % TINTS) as i32,
        title: title.into(),
        ..Default::default()
    })
}

pub fn list(dir: &Path) -> Vec<ModEntry> {
    let mut mods = Vec::new();
    for (dir, enabled) in [(dir.to_path_buf(), true), (dir.join(OFF), false)] {
        for item in fs::read_dir(dir).into_iter().flatten().flatten() {
            if let Ok(info) = fs::metadata(item.path())
                && info.is_file()
            {
                mods.extend(entry(&item.path(), info.len(), enabled));
            }
        }
    }
    mods.sort_by_cached_key(|item| (item.title.to_lowercase(), item.file.clone()));
    mods
}

fn place(from: &Path, to: &Path, put: impl FnOnce() -> std::io::Result<()>) -> Result<()> {
    ensure!(
        !to.try_exists()?,
        "{} is already there",
        from.file_name().unwrap_or_default().display()
    );
    fs::create_dir_all(to.parent().context("Missing mods folder")?)?;
    Ok(put()?)
}

pub fn toggle(dir: &Path, file: &str, on: bool) -> Result<()> {
    let (active, off): (PathBuf, PathBuf) = (dir.join(file), dir.join(OFF).join(file));
    let (from, to) = if on { (off, active) } else { (active, off) };
    place(&from, &to, || fs::rename(&from, &to))
}

pub fn install(dir: &Path, source: &Path) -> Result<()> {
    ensure!(kind(source).is_some(), "Choose a .dll or .asi file");
    let name = source.file_name().context("Missing file name")?;
    ensure!(
        !dir.join(OFF).join(name).try_exists()?,
        "{} is installed but turned off",
        name.display()
    );
    let to = dir.join(name);
    place(source, &to, || fs::copy(source, &to).map(drop))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mod_moves_out_of_the_loaded_folder_and_back() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("mods");
        assert!(list(&dir).is_empty());
        let source = root.path().join("free_cam.ASI");
        fs::write(&source, vec![0; 3000])?;
        install(&dir, &source)?;
        assert!(install(&dir, &source).is_err());
        let found = list(&dir);
        assert_eq!((found.len(), found[0].title.as_str()), (1, "free cam"));
        assert_eq!(found[0].caption, "ASI, 3 KB");
        assert!(found[0].enabled);
        toggle(&dir, "free_cam.ASI", false)?;
        assert!(!dir.join("free_cam.ASI").exists() && !list(&dir)[0].enabled);
        assert!(install(&dir, &source).is_err());
        toggle(&dir, "free_cam.ASI", true)?;
        assert_eq!(fs::read(dir.join("free_cam.ASI"))?.len(), 3000);
        assert!(install(&dir, &root.path().join("readme.txt")).is_err());
        Ok(())
    }

    #[test]
    fn turning_a_mod_off_never_replaces_another_file() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        fs::create_dir(dir.join(OFF))?;
        fs::write(dir.join("a.dll"), "new")?;
        fs::write(dir.join(OFF).join("a.dll"), "old")?;
        assert!(toggle(dir, "a.dll", false).is_err());
        assert_eq!(fs::read_to_string(dir.join(OFF).join("a.dll"))?, "old");
        Ok(())
    }
}
