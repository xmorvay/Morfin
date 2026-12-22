use anyhow::{Context, Result, ensure};
use std::fs;
use std::path::{Path, PathBuf};

const DATA: &[&str] = &[
    "LICENSE",
    "config/KEYBINDS.txt",
    "config/config.example.toml",
    "config/colour.example.toml",
    "config/dlss-quality.ini",
    "config/dlss-detail.ini",
    "config/key-binds.trq.txt",
    "config/bindings-trq.ini",
    "x64/game/text/tr/01_ui_prompts.tsv",
    "x64/game/text/tr/02_gameplay_messages.tsv",
    "x64/game/text/tr/03_world_articles.tsv",
    "x64/game/text/tr/04_missions_gameplay.tsv",
    "x64/game/text/tr/05_world_items_social.tsv",
    "x64/game/text/tr/06_story_subtitles.tsv",
    "x64/game/text/tr/07_ped_dialogue.tsv",
    "x64/game/text/tr/08_local_prompts.tsv",
    "x64/game/text/tr/tr_yama.ini",
    "x64/game/text/tr/LICENSE",
];
fn shader(name: &str) -> bool {
    let Some((key, suffix)) = name.split_once('.') else {
        return false;
    };
    if key.len() != 16 || !key.bytes().all(|v| v.is_ascii_hexdigit()) {
        return false;
    }
    let Some((stage, ext)) = suffix.split_once('.') else {
        return false;
    };
    !stage.is_empty()
        && stage.bytes().all(|v| v.is_ascii_lowercase())
        && matches!(
            ext,
            "dxil" | "cbvs" | "interface" | "srvs" | "tsrvs" | "tuavs" | "views"
        )
}
fn copy(source: &Path, path: &Path) -> Result<()> {
    ensure!(
        source.is_file() && !source.is_symlink(),
        "Missing or unsafe source {}",
        source.display()
    );
    fs::create_dir_all(path.parent().context("destination")?)?;
    fs::copy(source, path).with_context(|| source.display().to_string())?;
    Ok(())
}
pub fn stage(target: &Path, host: &Path, dest: &Path) -> Result<()> {
    let dir = PathBuf::from("x64/host/target/shader-replace");
    let dir = if dir.is_dir() {
        dir
    } else {
        host.join("release/shader-replace")
    };
    let mut files: Vec<(PathBuf, PathBuf)> = DATA
        .iter()
        .map(|p| {
            (
                PathBuf::from(p),
                PathBuf::from(p.replace("x64/game/text/tr/", "game/tr/")),
            )
        })
        .collect();
    files.extend([
        (target.join("release/morfin.exe"), "Morfin.exe".into()),
        (target.join("release/xtask.exe"), "MorfinSetup.exe".into()),
        (
            host.join("release/morfin_host.exe"),
            "MorfinHost.exe".into(),
        ),
        ("THIRD-PARTY.md".into(), "licenses/THIRD-PARTY.txt".into()),
        ("x64/host/LICENSE".into(), "licenses/Vodka-LICENSE".into()),
        (
            "ast/fonts/monasans/OFL.txt".into(),
            "licenses/MonaSans-OFL.txt".into(),
        ),
        (
            "ast/fonts/oswald/OFL.txt".into(),
            "licenses/Oswald-OFL.txt".into(),
        ),
        (
            "ast/fonts/inter/OFL.txt".into(),
            "licenses/Inter-OFL.txt".into(),
        ),
        (
            "ast/fonts/archivo-tr/OFL.txt".into(),
            "licenses/Archivo-OFL.txt".into(),
        ),
        (
            "ast/fonts/unispace/NOTICE.txt".into(),
            "licenses/Unispace-NOTICE.txt".into(),
        ),
    ]);
    let mut shaders = 0;
    for item in fs::read_dir(&dir).with_context(|| dir.display().to_string())? {
        let entry = item?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| shader(n)) else {
            continue;
        };
        files.push((entry.path(), Path::new("shader-replace").join(name)));
        if name.ends_with(".dxil") {
            shaders += 1;
            let special = dir.join("nvidia-od").join(name);
            if special.is_file() {
                files.push((special, Path::new("shader-replace/nvidia-od").join(name)));
            }
        }
    }
    ensure!(shaders > 0, "No compiled shaders");
    let parent = dest.parent().context("parent directory")?;
    fs::create_dir_all(parent)?;
    let tmp = tempfile::tempdir_in(parent)?;
    let folder = tmp.path().join("Morfin");
    for (src, path) in files {
        copy(&src, &folder.join(path))?;
    }
    ensure!(!dest.try_exists()?, "Destination exists");
    fs::rename(folder, dest)?;
    crate::log(
        "info",
        format!("{shaders} shaders, Turkish subtitles and TR-Q bindings"),
    );
    Ok(())
}
#[test]
fn shader_allowlist() {
    assert!(shader("0e64f14fae060d04.compute.dxil"));
    assert!(!shader("config.toml"));
    assert!(!shader("0e64f14fae060d04.compute.dxil.bak"));
    assert!(!shader("0e64f14fae060d04.compute.exe"));
}
