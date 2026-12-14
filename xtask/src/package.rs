use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};

const ASSETS: &[(&str, &str)] = &[
    ("launcher/native/f", "bin/skin"),
    ("music", "music"),
    ("subtitles", "subtitles"),
    ("keyboard/bindings-trq.ini", "config/bindings.ini"),
    (
        "launcher/native/j/Morvay.json",
        "config/profiles/Morvay.json",
    ),
    (
        "keyboard/settings-example.ini",
        "data/7952987A/settings.ini",
    ),
    ("scripts/get-runtimes.ps1", "bin/scripts/get-runtimes.ps1"),
];

const LICENSES: &[(&str, &str)] = &[
    ("LICENSE", "LICENSE"),
    ("docs/CREDITS.md", "CREDITS.md"),
    ("crates/morfin-ultrawide/CREDITS.txt", "ultrawide.txt"),
    ("crates/morfin-gpu/d3d12ma/LICENSE.txt", "LICENSE.txt"),
    ("crates/morfin-gpu/d3d12ma/NOTICES.txt", "NOTICES.txt"),
    (
        "launcher/native/licenses/imgui-LICENSE.txt",
        "imgui-LICENSE.txt",
    ),
    (
        "launcher/native/licenses/json-LICENSE.txt",
        "json-LICENSE.txt",
    ),
    ("third-party/opus-1.5.2/COPYING", "opus.txt"),
    ("third-party/libdeflate-1.27/COPYING", "libdeflate.txt"),
];

fn copy(source: &Path, dest: &Path) -> Result<()> {
    if source.is_dir() {
        fs::create_dir_all(dest)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy(&entry.path(), &dest.join(entry.file_name()))?;
        }
    } else {
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::copy(source, dest).with_context(|| format!("Could not copy {}", source.display()))?;
    }
    Ok(())
}

pub fn stage(target: &Path, dest: &Path) -> Result<()> {
    let runtime = target.join("release/morfin.exe");
    let launcher = target.join("desktop/Release/Morfin.exe");
    let shaders = target.join("release/shader-replace");
    for file in [&runtime, &launcher] {
        ensure!(file.is_file(), "Missing {}", file.display());
    }
    ensure!(shaders.is_dir(), "Missing {}", shaders.display());
    let parent = dest.parent().context("Missing output parent")?;
    fs::create_dir_all(parent)?;
    let parent = parent.canonicalize()?;
    for &(src, _) in ASSETS.iter().chain(LICENSES) {
        let path = Path::new(src);
        ensure!(path.try_exists()?, "Missing {src}");
        ensure!(
            !parent.starts_with(path.canonicalize()?),
            "Output inside {src}"
        );
    }
    ensure!(
        !parent.starts_with(shaders.canonicalize()?),
        "Output inside shader-replace"
    );
    fs::create_dir(dest).with_context(|| format!("Cannot create {}", dest.display()))?;
    fs::create_dir(dest.join("cache"))?;
    fs::create_dir(dest.join("radios"))?;
    copy(&launcher, &dest.join("Morfin.exe"))?;
    copy(&runtime, &dest.join("bin/morfin.exe"))?;
    copy(&shaders, &dest.join("bin/shader-replace"))?;
    for &(src, name) in ASSETS {
        copy(Path::new(src), &dest.join(name))?;
    }
    for &(src, name) in LICENSES {
        copy(Path::new(src), &dest.join("bin/licenses").join(name))?;
    }
    fs::write(
        dest.join("config/launcher-config.json"),
        r#"{"paths":{"gameDir":""},"profile":"Morvay"}"#,
    )?;
    Ok(())
}
