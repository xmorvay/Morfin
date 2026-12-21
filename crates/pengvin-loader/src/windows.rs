//! Win64 title startup. The platform adapter owns native modules and thread
//! callbacks. The PengVIn loader owns build checks, image preparation, package
//! lookup, import classification and dependency ordering, including late loads.
use crate::{PreparedImage, prepare};
use anyhow::{Context, Result, ensure};
use pengvin_pe::ImageInfo;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub const EXECUTABLE: &str = "game_scarlett_master.exe";

pub fn prepare_title(original: &[u8]) -> Result<PreparedImage> {
    let hash = blake3::hash(original);
    ensure!(
        hash.to_hex().as_str() == pengvin_game::RETAIL_BLAKE3,
        "Unsupported title build {hash}. Expected the PengVIn 1.0.2.1 build."
    );
    let file = pengvin_game::hooks::FileImage::parse(original)?;
    pengvin_game::hooks::for_build(hash.to_hex().as_str(), &file)
        .map_err(|e| anyhow::anyhow!("title layout: {e:?}"))?;
    Ok(prepare(original)?)
}

pub fn check_folder(folder: &Path) -> Result<PreparedImage> {
    for file in [
        "MicrosoftGame.config",
        "shaders.rpf",
        "levels.rpf",
        "textures.rpf",
    ] {
        let path = folder.join(file);
        let md = fs::metadata(&path).with_context(|| format!("checking {}", path.display()))?;
        ensure!(md.is_file() && md.len() > 0, "Missing or empty {file}");
    }
    let exe = folder.join(EXECUTABLE);
    prepare_title(&fs::read(&exe).with_context(|| format!("reading {}", exe.display()))?)
}

// Only package-local DLL names may be mapped by the title backend. Host OS and
// HLE imports must never be shadowed by a similarly named file next to the game.
fn package_path(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && name.is_ascii()
            && !name.contains(['\\', '/', ':', '\0'])
            && name.to_ascii_lowercase().ends_with(".dll")
            && !name.starts_with('.'),
        "invalid title DLL name {name:?}"
    );
    let path = root.join(name);
    if path.try_exists()? {
        let real = path.canonicalize()?;
        ensure!(real.parent() == Some(root), "title DLL leaves the package");
        Ok(real)
    } else {
        Ok(path)
    }
}

fn names(info: &ImageInfo) -> impl Iterator<Item = &str> {
    info.imports
        .iter()
        .chain(&info.delay_imports)
        .map(|module| module.dll.as_str())
}

pub fn load_title_dlls<T>(
    main: &ImageInfo,
    folder: &Path,
    wanted: &dyn Fn(&str) -> bool,
    map: impl FnMut(&PreparedImage) -> Result<T>,
) -> Result<Vec<(String, T)>> {
    load_batch(names(main), folder, wanted, map)
}

pub fn load_late<T>(
    name: &str,
    folder: &Path,
    wanted: &dyn Fn(&str) -> bool,
    map: impl FnMut(&PreparedImage) -> Result<T>,
) -> Result<Vec<(String, T)>> {
    load_batch([name], folder, wanted, map)
}

fn load_batch<'a, T>(
    roots: impl IntoIterator<Item = &'a str>,
    folder: &Path,
    wanted: &dyn Fn(&str) -> bool,
    mut map: impl FnMut(&PreparedImage) -> Result<T>,
) -> Result<Vec<(String, T)>> {
    // Iterative depth first traversal. Delay imports and dependency cycles must
    // not initialise a library twice. Keep only the host handles after mapping.
    enum Step<T> {
        Open(String),
        Finish(String, T),
    }
    let root = folder.canonicalize()?;
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    let mut pending: Vec<_> = roots
        .into_iter()
        .map(|n| Step::Open(n.to_ascii_lowercase()))
        .collect();
    pending.reverse();
    while let Some(step) = pending.pop() {
        match step {
            Step::Finish(name, handle) => ordered.push((name, handle)),
            Step::Open(name) => {
                if !seen.insert(name.clone()) || !wanted(&name) {
                    continue;
                }
                let path = package_path(&root, &name)?;
                if !path.is_file() {
                    continue;
                }
                let prepared =
                    prepare(&fs::read(&path)?).with_context(|| format!("preparing {name}"))?;
                let handle = map(&prepared).with_context(|| format!("mapping {name}"))?;
                pending.push(Step::Finish(name, handle));
                let children = pending.len();
                pending.extend(names(&prepared.info).map(|n| Step::Open(n.to_ascii_lowercase())));
                pending[children..].reverse();
            }
        }
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_flat_dll_names() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for name in [
            "../bad.dll",
            "x:stream.dll",
            "",
            r"..\test.dll",
            "test.exe",
            "x.dll\0.dll",
        ] {
            assert!(package_path(&root, name).is_err());
        }
        assert!(package_path(&root, "foo.GDK.dll").is_ok());
    }
    #[test]
    fn unknown_image_is_refused() {
        assert!(prepare_title(b"unknown").is_err());
    }
    #[test]
    fn host_imports_never_reach_mapper() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("kernel32.dll"), b"not a title module")?;
        let modules: Vec<(String, ())> =
            load_late("kernel32.dll", dir.path(), &|_| false, |_| panic!())?;
        assert!(modules.is_empty());
        Ok(())
    }
}
