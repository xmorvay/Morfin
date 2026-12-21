//! Start the Windows validation backend with separate, user-writable state.
use crate::profile::Profile;
use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn default(cmd: &mut Command, name: &str, value: impl AsRef<OsStr>) {
    if env::var_os(name).is_none() {
        cmd.env(name, value);
    }
}

pub fn check_world(pipelines: &Path) -> Result<()> {
    let host = env::current_exe()?.with_file_name("MorfinHost.exe");
    let status = Command::new(host)
        .arg("--check-world")
        .arg(std::path::absolute(pipelines)?)
        .status()
        .context("MorfinHost.exe başlatılamadı")?;
    ensure!(
        status.success(),
        "Vulkan grafik hattı kontrolü tamamlanamadı ({status})"
    );
    Ok(())
}

pub fn run(folder: &Path, play: bool, compose: bool, world: Option<&str>) -> Result<()> {
    let folder = std::path::absolute(folder)?;
    morfin_loader::windows::check_folder(&folder)?;
    let exe = env::current_exe()?;
    let bin = exe.parent().context("Morfin.exe dizini")?;
    let host = bin.join("MorfinHost.exe");
    ensure!(
        host.is_file(),
        "MorfinHost.exe eksik. Windows paketini cargo xtask build ile derleyin."
    );
    let profile = Profile::load(bin.join("config.toml"))?;
    let local = PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA")?)
        .join("Morfin")
        .join("Windows");
    let mut cmd = Command::new(host);
    cmd.current_dir(bin)
        .arg("run")
        .arg(folder.join(morfin_loader::windows::EXECUTABLE))
        .args(["--console", "series-s"])
        .env("LARP_GAME_DIR", &folder);
    configure_renderer(&mut cmd, compose, world);
    if play {
        cmd.arg("--execute");
    }
    for (name, sub) in [
        ("LARP_DATA_DIR", "data"),
        ("LARP_CACHE_DIR", "cache"),
        ("LARP_MODS_DIR", "mods"),
    ] {
        let dir = env::var_os(name)
            .map(PathBuf::from)
            .unwrap_or_else(|| local.join(sub));
        let dir = std::path::absolute(dir)?;
        fs::create_dir_all(&dir)?;
        cmd.env(name, dir);
    }
    for (key, dir) in [
        ("LARP_STREAMLINE_DIR", "streamline"),
        ("LARP_DLSS_PATH", "dlss"),
        ("LARP_SHADER_REPLACE", "shader-replace"),
    ] {
        if bin.join(dir).is_dir() {
            default(&mut cmd, key, bin.join(dir));
        }
    }
    default(&mut cmd, "LARP_LAZY_PIPELINES", "1");
    if let Some(level) = profile.value("display.tree_lod_distance") {
        default(&mut cmd, "MORFIN_TREE_LOD", level);
    }
    match profile.value("display.texture_detail") {
        Some("half") => default(&mut cmd, "LARP_TEXTURE_DETAIL", "1 level down"),
        Some("quarter") => default(&mut cmd, "LARP_TEXTURE_DETAIL", "2 levels down"),
        _ => {}
    }
    if let Some(level @ ("fewer" | "fewest")) = profile.value("display.small_objects") {
        default(&mut cmd, "MORFIN_SMALL_OBJECTS", level);
    }
    if world.is_none() && profile.value("display.load_ray_tracing") == Some("false") {
        default(&mut cmd, "LARP_RT", "off");
    }
    if profile.value("title.turkish_subtitles") == Some("false") {
        default(&mut cmd, "MORFIN_NATIVE_SUBTITLES", "0");
    }
    let tr_q = profile.tr_q();
    if tr_q {
        default(&mut cmd, "LARP_MNK", "1");
        default(&mut cmd, "LARP_PROMPTS", "keys");
    }
    if tr_q && env::var_os("LARP_MNK_BINDINGS").is_none() {
        let src = bin.join("config/bindings-trq.ini");
        let dst = local.join("bindings-trq.ini");
        if src.is_file() {
            fs::create_dir_all(&local)?;
            crate::bindings::sync(&src, &dst).context("TR-Q tuşları güncellenemedi")?;
            cmd.env("LARP_MNK_BINDINGS", dst);
        }
    }
    let status = crate::console::run(&mut cmd).context("MorfinHost.exe başlatılamadı")?;
    ensure!(status.success(), "Windows D3D12 oturumu {status}");
    Ok(())
}

fn configure_renderer(cmd: &mut Command, compose: bool, world: Option<&str>) {
    cmd.env("MORFIN_VK_COMPOSE", if compose { "1" } else { "0" });
    // Do not let an inherited world mode override an explicit renderer switch.
    cmd.env_remove("MORFIN_VK_WORLD");
    if let Some(mode) = world.filter(|_| compose) {
        cmd.env("MORFIN_VK_WORLD", mode).env("LARP_RT", "hardware");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_switches_clear_inherited_modes() {
        for (mode, compose, world) in [
            (crate::Renderer::Vulkan, "1", Some("native")),
            (crate::Renderer::Dx12, "0", None),
        ] {
            let mut cmd = Command::new("MorfinHost.exe");
            cmd.env("MORFIN_VK_WORLD", "split");
            let (enabled, wanted) = mode.params();
            configure_renderer(&mut cmd, enabled, wanted);
            let var = |key: &str| {
                cmd.get_envs()
                    .find(|(name, _)| *name == key)
                    .map(|(_, v)| v.and_then(OsStr::to_str))
            };
            assert_eq!(var("MORFIN_VK_COMPOSE"), Some(Some(compose)));
            assert_eq!(var("MORFIN_VK_WORLD"), Some(world));
        }
    }
}
