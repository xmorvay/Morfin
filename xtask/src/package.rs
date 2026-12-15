use std::fs;
use std::path::Path;

use crate::log;
use anyhow::{Context, Result, ensure};

fn shader_files(shaders: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut files = Vec::new();
    for source in fs::read_dir("shaders/replace")? {
        let mut file = std::path::PathBuf::from(source?.file_name());
        match file.extension().and_then(|ext| ext.to_str()) {
            Some("hlsl") => {
                file.set_extension("dxil");
            }
            Some("interface" | "views" | "cbvs" | "srvs" | "tsrvs" | "tuavs") => {}
            _ => continue,
        }
        files.push(file);
    }
    files.push("7c649c422f6208e4.pixel.clear".into());
    files.push("nvidia-od/191ecaed66eea3b1.compute.dxil".into());
    for file in &files {
        let path = shaders.join(file);
        ensure!(
            path.is_file() && path.metadata()?.len() > 0,
            "Missing or empty {}",
            path.display()
        );
    }
    Ok(files)
}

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
        "launcher/native/j/Morvay AMD.json",
        "config/profiles/Morvay AMD.json",
    ),
    (
        "launcher/native/j/Morvay Ultra.json",
        "config/profiles/Morvay Ultra.json",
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
    (
        "third-party/fast-bcpack-0.2.0/LICENSE-MIT",
        "fast-bcpack-LICENSE-MIT.txt",
    ),
    (
        "third-party/fast-bcpack-0.2.0/LICENSE-APACHE",
        "fast-bcpack-LICENSE-APACHE.txt",
    ),
    (
        "third-party/fast-bcpack-0.2.0/THIRD_PARTY_NOTICES.md",
        "fast-bcpack-NOTICES.txt",
    ),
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
    log("info", "Checking shader files");
    let files = shader_files(&shaders)?;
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
    for &(src, name) in ASSETS {
        if name.starts_with("config/profiles/") {
            let profile: serde_json::Value = serde_json::from_slice(&fs::read(src)?)
                .with_context(|| format!("Invalid profile {src}"))?;
            for key in ["console", "resolution", "upscaler", "frame_generator"] {
                ensure!(
                    profile[key].as_str().is_some_and(|v| !v.trim().is_empty()),
                    "Missing {key} in {src}"
                );
            }
        }
    }
    // Verify downloads before creating the install. A failed download can be retried
    // with the same command without leaving a half-installed MorfinVI behind.
    let libraries = target.join("morfin-runtimes");
    let verified = crate::runtimes::install(&libraries)?;
    fs::create_dir(dest).with_context(|| format!("Cannot create {}", dest.display()))?;
    for relative in verified {
        copy(
            &libraries.join(&relative),
            &dest.join("bin").join(&relative),
        )?;
    }
    fs::create_dir(dest.join("cache"))?;
    fs::create_dir(dest.join("radios"))?;
    log("info", "Installing launcher and runtime");
    copy(&launcher, &dest.join("Morfin.exe"))?;
    copy(&runtime, &dest.join("bin/morfin.exe"))?;
    let count = files
        .iter()
        .filter(|p| {
            p.extension()
                .is_some_and(|ext| ext == "dxil" || ext == "clear")
        })
        .count();
    log("info", format!("Copying {count} bundled DirectX shaders"));
    for file in files {
        copy(
            &shaders.join(&file),
            &dest.join("bin/shader-replace").join(file),
        )?;
    }
    log("info", "Installing fonts, music and subtitles");
    for &(src, name) in ASSETS {
        if name == "config/bindings.ini" {
            log("info", "Setting up keyboard controls and profiles");
        }
        copy(Path::new(src), &dest.join(name))?;
    }
    log("info", "Copying licenses");
    for &(src, name) in LICENSES {
        copy(Path::new(src), &dest.join("bin/licenses").join(name))?;
    }
    log("info", "Writing launcher configuration");
    fs::write(
        dest.join("config/launcher-config.json"),
        r#"{"paths":{"gameDir":""},"profile":"Morvay"}"#,
    )?;
    Ok(())
}
