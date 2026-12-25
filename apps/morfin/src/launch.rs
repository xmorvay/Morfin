//! start the Windows validation backend with separate, user-writable state
use crate::profile::Profile;
use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Renderer {
    Vulkan,
    #[default]
    Dx12,
}

impl Renderer {
    pub fn from_name(name: Option<&str>) -> Self {
        match name {
            Some("vulkan") => Self::Vulkan,
            _ => Self::Dx12,
        }
    }
}

fn default(cmd: &mut Command, name: &str, value: impl AsRef<OsStr>) {
    if env::var_os(name).is_none() {
        cmd.env(name, value);
    }
}

fn configure_pacing(cmd: &mut Command, profile: &Profile, d3d12: bool) {
    if !d3d12 {
        return;
    }
    // match the two-frame policy in x64/vk/src/pacing.rs. Streamline can
    // keep one image on screen while two copies are in flight. keep Reflex
    // and the frame cap independent of the queue depth
    if profile.overlap_frames() {
        default(cmd, "MORFIN_SL_BUFFERS", "3");
        default(cmd, "MORFIN_PRESENT_MAX_INFLIGHT", "2");
    }
    if profile.value("display.submit_ahead") == Some("true") {
        default(cmd, "MORFIN_SUBMIT_AHEAD", "1");
    }
    if profile.value("display.frame_pacing") == Some("game") {
        default(cmd, "MORFIN_SL_REFLEX_SLEEP", "game");
    }
    if profile.value("display.texture_residency") == Some("immediate") {
        default(cmd, "MORFIN_ASYNC_RESIDENT", "0");
    }
}

// The Series X preset also changes texture streaming, shadows, lighting
// and water simulation. Keep output size independent of that preset.
fn console_profile(requested: Option<&str>, d3d12: bool) -> &'static str {
    match (requested, d3d12) {
        (Some("series-x"), true) => "series-x",
        _ => "series-s",
    }
}

// output buffers are allocated before the in-game INI can resize them.
// keep explicit overrides scoped to the DirectX path
fn output_size<'a>(
    requested: Option<&'a str>,
    console: &str,
    d3d12: bool,
) -> Result<Option<&'a str>> {
    if !d3d12 {
        return Ok(None);
    }
    match requested {
        None | Some("default") => Ok((console == "series-x").then_some("1920x1080")),
        Some(size) if crate::options::valid_output_size(size) => Ok(Some(size)),
        Some(size) => anyhow::bail!("Unsupported display.resolution '{size}' in config.toml"),
    }
}

pub fn command(folder: &Path, mode: Renderer, mods: bool) -> Result<Command> {
    let folder = std::path::absolute(folder)?;
    morfin_loader::windows::check_folder(&folder)?;
    let exe = env::current_exe()?;
    let bin = exe.parent().context("Missing launcher folder")?;
    let host = bin.join("Morfin.exe");
    ensure!(
        host.is_file(),
        "Install the full package to restore Morfin.exe."
    );
    let local = crate::library::user_dir()?;
    let d3d12 = mode == Renderer::Dx12;
    let settings = crate::first_run::settings_path(&local, Some(&folder));
    let profile = crate::first_run::profile(bin, &settings, d3d12)?;
    let console = console_profile(profile.value("display.console_profile"), d3d12);
    let mut cmd = Command::new(host);
    if env::var_os("MORFIN_RESOLUTION").is_none()
        && let Some(size) = output_size(profile.value("display.resolution"), console, d3d12)?
    {
        cmd.env("MORFIN_RESOLUTION", size);
    }
    cmd.current_dir(bin)
        .arg("run")
        .arg(folder.join(morfin_loader::windows::EXECUTABLE))
        .args(["--console", console, "--execute"])
        .env("MORFIN_GAME_DIR", &folder);
    configure_renderer(&mut cmd, mode);
    if !mods {
        cmd.env("MORFIN_NO_MODS", "1");
    }
    for (name, sub) in [
        ("MORFIN_DATA_DIR", "data"),
        ("MORFIN_CACHE_DIR", "cache"),
        ("MORFIN_MODS_DIR", "mods"),
    ] {
        let dir = env::var_os(name)
            .map(PathBuf::from)
            .unwrap_or_else(|| local.join(sub));
        let dir = std::path::absolute(dir)?;
        fs::create_dir_all(&dir)?;
        cmd.env(name, dir);
    }
    for (key, dir) in [
        ("MORFIN_STREAMLINE_DIR", "streamline"),
        ("MORFIN_DLSS_PATH", "dlss"),
        ("MORFIN_SHADER_REPLACE", "shader-replace"),
    ] {
        if bin.join(dir).is_dir() {
            default(&mut cmd, key, bin.join(dir));
        }
    }
    default(&mut cmd, "MORFIN_LAZY_PIPELINES", "1");
    configure_pacing(&mut cmd, &profile, d3d12);
    if d3d12 && profile.value("display.colour_filter") == Some("true") {
        default(&mut cmd, "MORFIN_SDR_COLOUR", "1");
    }
    if let Some(level) = profile.tree_distance() {
        default(&mut cmd, "MORFIN_TREE_LOD", level.to_string());
    }
    match profile.value("display.texture_detail") {
        Some("half") => default(&mut cmd, "MORFIN_TEXTURE_DETAIL", "1 level down"),
        Some("quarter") => default(&mut cmd, "MORFIN_TEXTURE_DETAIL", "2 levels down"),
        _ => {}
    }
    if let Some(level @ ("fewer" | "fewest")) = profile.value("display.small_objects") {
        default(&mut cmd, "MORFIN_SMALL_OBJECTS", level);
    }
    if d3d12 && profile.value("display.load_ray_tracing") == Some("false") {
        default(&mut cmd, "MORFIN_RT", "off");
    }
    if profile.value("title.turkish_subtitles") == Some("false") {
        default(&mut cmd, "MORFIN_NATIVE_SUBTITLES", "0");
    }
    let tr_q = profile.tr_q();
    if tr_q {
        default(&mut cmd, "MORFIN_MNK", "1");
        default(&mut cmd, "MORFIN_PROMPTS", "keys");
    }
    if tr_q && env::var_os("MORFIN_MNK_BINDINGS").is_none() {
        let src = bin.join("config/bindings-trq.ini");
        let dst = local.join("bindings-trq.ini");
        if src.is_file() {
            fs::create_dir_all(&local)?;
            crate::bindings::sync(&src, &dst).context("Could not update the TR-Q key bindings")?;
            cmd.env("MORFIN_MNK_BINDINGS", dst);
        }
    }
    Ok(cmd)
}

fn configure_renderer(cmd: &mut Command, mode: Renderer) {
    // Do not let an inherited world mode override the selected renderer.
    match mode {
        Renderer::Dx12 => cmd
            .env("MORFIN_VK_COMPOSE", "0")
            .env_remove("MORFIN_VK_WORLD"),
        Renderer::Vulkan => cmd
            .env("MORFIN_VK_COMPOSE", "1")
            .env("MORFIN_VK_WORLD", "native")
            .env("MORFIN_RT", "hardware"),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_two_frame_profile_changes_the_d3d12_queue() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join("config.toml");
        for value in ["1", "2", "0", "3", "'2'", "true"] {
            fs::write(&path, format!("[display]\nframe_latency = {value}"))?;
            let profile = Profile::load(path.clone())?;
            for dx in [false, true] {
                let mut cmd = Command::new("Morfin.exe");
                configure_pacing(&mut cmd, &profile, dx);
                for (key, expected) in [
                    ("MORFIN_SL_BUFFERS", "3"),
                    ("MORFIN_PRESENT_MAX_INFLIGHT", "2"),
                ] {
                    let set = dx && value == "2" && env::var_os(key).is_none();
                    assert_eq!(
                        cmd.get_envs().find(|(k, _)| *k == key),
                        set.then_some((OsStr::new(key), Some(OsStr::new(expected))))
                    );
                }
                assert!(
                    !cmd.get_envs()
                        .any(|(key, _)| key == "MORFIN_SL_REFLEX_SLEEP")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn submit_ahead_respects_renderer_and_environment() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join("config.toml");
        for value in ["", "submit_ahead = true", "submit_ahead = false"] {
            fs::write(&path, format!("[display]\n{value}"))?;
            let profile = Profile::load(path.clone())?;
            for dx in [false, true] {
                let mut cmd = Command::new("Morfin.exe");
                configure_pacing(&mut cmd, &profile, dx);
                let key = "MORFIN_SUBMIT_AHEAD";
                let set = dx && value.ends_with("true") && env::var_os(key).is_none();
                assert_eq!(
                    cmd.get_envs().find(|(k, _)| *k == key),
                    set.then_some((OsStr::new(key), Some(OsStr::new("1"))))
                );
            }
        }
        Ok(())
    }

    #[test]
    fn pacing_and_residency_are_independent_d3d12_overrides() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join("config.toml");
        for (text, game, immediate) in [
            ("", false, false),
            ("frame_pacing = 'game'", true, false),
            ("texture_residency = 'immediate'", false, true),
            (
                "frame_pacing = 'game'\ntexture_residency = 'immediate'",
                true,
                true,
            ),
        ] {
            fs::write(&path, format!("[display]\n{text}"))?;
            let profile = Profile::load(path.clone())?;
            for d3d12 in [true, false] {
                let mut cmd = Command::new("Morfin.exe");
                configure_pacing(&mut cmd, &profile, d3d12);
                for (opt, key, value) in [
                    (game, "MORFIN_SL_REFLEX_SLEEP", "game"),
                    (immediate, "MORFIN_ASYNC_RESIDENT", "0"),
                ] {
                    let override_set = d3d12 && opt && env::var_os(key).is_none();
                    let actual = cmd.get_envs().find(|(k, _)| *k == key);
                    assert_eq!(
                        actual,
                        override_set.then_some((OsStr::new(key), Some(OsStr::new(value))))
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn series_x_is_an_explicit_d3d12_option() {
        assert_eq!(console_profile(Some("series-x"), true), "series-x");
        assert_eq!(console_profile(Some("series-x"), false), "series-s");
        for raw in [None, Some("series-s"), Some("invalid")] {
            assert_eq!(console_profile(raw, true), "series-s");
        }
    }

    #[test]
    fn output_is_independent_of_the_console_preset() -> Result<()> {
        for console in ["series-s", "series-x"] {
            for size in ["1920x1080", "2560x1440", "3840x2160"] {
                assert_eq!(output_size(Some(size), console, true)?, Some(size));
                assert_eq!(output_size(Some(size), console, false)?, None);
            }
            assert!(output_size(Some("2560x0"), console, true).is_err());
        }
        assert_eq!(output_size(None, "series-s", true)?, None);
        assert_eq!(
            output_size(Some("default"), "series-x", true)?,
            Some("1920x1080")
        );
        Ok(())
    }

    #[test]
    fn renderer_choice_clears_inherited_modes() {
        for (mode, compose, world) in [
            (Renderer::Vulkan, "1", Some("native")),
            (Renderer::Dx12, "0", None),
        ] {
            let mut cmd = Command::new("Morfin.exe");
            cmd.env("MORFIN_VK_WORLD", "split");
            configure_renderer(&mut cmd, mode);
            let var = |key: &str| {
                cmd.get_envs()
                    .find(|(name, _)| *name == key)
                    .map(|(_, v)| v.and_then(OsStr::to_str))
            };
            assert_eq!(var("MORFIN_VK_COMPOSE"), Some(Some(compose)));
            assert_eq!(var("MORFIN_VK_WORLD"), Some(world));
        }
    }

    #[test]
    fn unknown_renderer_names_use_direct3d() {
        assert_eq!(Renderer::from_name(Some("vulkan")), Renderer::Vulkan);
        for name in [None, Some("dx12"), Some("metal")] {
            assert_eq!(Renderer::from_name(name), Renderer::Dx12);
        }
    }
}
