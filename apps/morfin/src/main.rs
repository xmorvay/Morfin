//! native host tests are intentionally separate from launching the title.
#[cfg(windows)]
mod bindings;
#[cfg(windows)]
mod console;
#[cfg(windows)]
mod first_run;
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod motion;
#[cfg(windows)]
mod options;
#[cfg(windows)]
mod pacing;
#[cfg(windows)]
mod profile;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod window;

#[cfg(not(windows))]
fn main() {
    eprintln!("Morfin requires Windows x64.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use morfin_vk::{
        brand,
        vk::{VkContext, policy::describe_target, win_surface::Presenter},
    };
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let Some((mode, folder)) = Renderer::parse(&args) {
        let (mode, selected) = match folder {
            Some(path) => (mode, path.to_path_buf()),
            None => match window::choose(mode)? {
                Some(path) => path,
                None => return Ok(()),
            },
        };
        let (compose, world) = mode.params();
        return launch::run(&selected, true, compose, world);
    }
    match args.as_slice() {
        [arg, number, folder] if arg == "--vk-frame" => {
            let frame = number.parse::<u64>()?;
            anyhow::ensure!(
                frame > 0
                    && frame <= u32::MAX as u64
                    && !folder.starts_with('-')
                    && !folder.is_empty(),
                "Expected --vk-frame <positive frame number> <game folder>"
            );
            return launch::preview_frame(std::path::Path::new(folder), frame);
        }
        [arg] if arg == "--version" => {
            println!("Morfin {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        [arg] if arg == "--check" => (),
        [arg] if arg == "--check-compose" => {
            let report = morfin_vk::vk::composition_test::verify().map_err(anyhow::Error::msg)?;
            println!("{report}");
            return Ok(());
        }
        [arg, folder]
            if matches!(
                arg.as_str(),
                "--play"
                    | "--play-compose"
                    | "--play-native"
                    | "--play-world"
                    | "--play-split"
                    | "--bind-game"
            ) =>
        {
            let world = match arg.as_str() {
                "--play-native" => Some("native"),
                "--play-world" => Some("mesh"),
                "--play-split" => Some("split"),
                _ => None,
            };
            return launch::run(
                std::path::Path::new(folder),
                arg != "--bind-game",
                arg == "--play-compose" || world.is_some(),
                world,
            );
        }
        [arg, folder] if arg == "--check-world" => {
            return launch::check_world(std::path::Path::new(folder));
        }
        [arg, folder] if arg == "--check-game" => {
            let path = std::path::Path::new(folder);
            let title = morfin_loader::windows::check_folder(path)?;
            println!("1.0.2.1 build and layout verified  {}", title.original_hash);
            println!(
                "PE32+  {} sections  {} imports  {} delayed libraries  TLS {}",
                title.info.sections.len(),
                title
                    .info
                    .imports
                    .iter()
                    .map(|m| m.entries.len())
                    .sum::<usize>(),
                title.info.delay_imports.len(),
                title.info.tls.is_some()
            );
            return Ok(());
        }
        [arg, path] if arg.starts_with("--snapshot") => {
            use options::Tab;
            let tab = match arg.as_str() {
                "--snapshot" => None,
                "--snapshot-settings" => Some(Tab::General),
                "--snapshot-graphics" => Some(Tab::Graphics),
                "--snapshot-display" => Some(Tab::Display),
                "--snapshot-controls" => Some(Tab::Controls),
                _ => anyhow::bail!("Unknown preview."),
            };
            return ui::snapshot(std::path::Path::new(path), tab);
        }
        [arg] if arg == "--help" => {
            println!(
                "Morfin [--vulkan | --dx12] [game folder]
  --dx12            Direct3D 12 (default).
  --vulkan          Experimental Vulkan composition with a D3D12 scene.
  --vk-frame N DIR  Preview Vulkan material colors for frame N. The game still runs on D3D12.
  --check           Check the GPU without starting the game.
  --check-compose   Verify texture sharing between D3D12 and Vulkan.
  --check-game DIR  Check the game folder.
  --version         Show the version.

Omit the folder to open the launcher. In game, press Esc and choose Morfin."
            );
            return Ok(());
        }
        _ => anyhow::bail!("Use --help to see Morfin options."),
    }
    let ctx = VkContext::open(false)?;
    {
        println!(
            "GPU  {}   vendor {:#06x}   mesh {}",
            ctx.name, ctx.vendor_id, ctx.mesh
        );
        println!("Shader  {}", describe_target(&ctx.target));
        println!(
            "FP32  {} of {} FTZ cases diverged, partial hardware flush {}",
            ctx.ftz_failures,
            morfin_shader::spirv::ftz_probe::FTZ_PROBE_OUTPUTS,
            ctx.target.partial_hw_f32_flush
        );
        for wave64 in [false, true] {
            let lanes = ctx.verify_translated_compute(wave64)?;
            println!("GFX10 -> SPIR-V  {lanes} lanes verified");
        }
        if let Some(mem) = ctx.vram() {
            let mib = |n: Option<u64>| {
                n.map(|b| format!("{} MiB", b >> 20))
                    .unwrap_or_else(|| "unknown".into())
            };
            println!(
                "VRAM  heap {} MiB   budget {}   used {}   reserve {} MiB   available {}",
                mem.heap >> 20,
                mib(mem.budget),
                mib(mem.used),
                mem.reserve >> 20,
                mib(mem.available())
            );
        }
        let (span, bytes) = ctx.verify_residency()?;
        println!(
            "Sparse memory  {} GiB virtual range   {} KiB round trip verified",
            span >> 30,
            bytes >> 10
        );
        if let Some((mip, bytes, extra, virtual_size)) = ctx.verify_sparse_texture()? {
            println!(
                "BC7 4096²  mip tail from level {mip}  {} KiB resident, +{} KiB streamed then released, all 3 readbacks verified  {} KiB virtual",
                bytes >> 10,
                extra >> 10,
                virtual_size >> 10
            );
        } else {
            println!("Sparse BC7 textures unavailable on this adapter");
        }
        let (textures, blocks, bytes) = ctx.verify_texture_reuse()?;
        println!(
            "Textures  {textures} BC1/3/7 images × 11 mips verified   {blocks} blocks ({} MiB) reused and released",
            bytes >> 20
        );
    }
    let mut display = Presenter::new(&ctx)?;
    let (w, h) = display.size();
    let mut events = Vec::new();
    let exe = std::env::current_exe()?;
    {
        let [r, g, b] = brand::BACKGROUND;
        let mut pixels = [b, g, r, 255].repeat(w as usize * h as usize);
        let height = (h * 3 / 4).min(w / 2);
        let (lw, lh, logo) = brand::rasterise(brand::LOGO, height).map_err(anyhow::Error::msg)?;
        for (row, src) in logo.chunks_exact(lw as usize * 4).enumerate() {
            let first = (((h - lh) / 2 + row as u32) * w + (w - lw) / 2) as usize * 4;
            for (dst, rgba) in pixels[first..]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                dst.copy_from_slice(&[rgba[2], rgba[1], rgba[0], 255]);
            }
        }
        if !ctx.pump(&mut events) {
            return Ok(());
        }
        for _ in 0..3 {
            display.show_bgra(&pixels)?;
        }
        println!("Win32  3 Vulkan frames presented at {w}x{h}");
        let override_dir = std::env::var_os("MORFIN_NATIVE_SUBTITLES");
        if let Some(path) = morfin_text::resolve_dir(Some(&exe), override_dir.as_deref())
            && let Some(dictionary) = morfin_text::Dictionary::load(&path)?
        {
            println!("Turkish dictionary  {} entries", dictionary.entries());
        }
    }
    Ok(())
}

// keep renderer selection consistent for the launcher and drag and drop.
#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Renderer {
    Vulkan,
    #[default]
    Dx12,
}
#[cfg(windows)]
impl Renderer {
    fn label(self) -> &'static str {
        match self {
            Self::Vulkan => "Vulkan",
            Self::Dx12 => "DirectX 12",
        }
    }

    fn parse(args: &[String]) -> Option<(Self, Option<&std::path::Path>)> {
        fn flag(s: &str) -> Option<Renderer> {
            match s {
                "--vulkan" => Some(Renderer::Vulkan),
                "--dx12" => Some(Renderer::Dx12),
                _ => None,
            }
        }
        fn path(s: &str) -> Option<&std::path::Path> {
            (!s.is_empty() && !s.starts_with('-')).then(|| std::path::Path::new(s))
        }
        match args {
            [] => Some((Self::default(), None)),
            [arg] if arg == "--preview" => Some((Self::default(), None)),
            [arg] if flag(arg).is_some() => Some((flag(arg)?, None)),
            [folder] => Some((Self::default(), Some(path(folder)?))),
            [opt, folder] if flag(opt).is_some() => Some((flag(opt)?, Some(path(folder)?))),
            [folder, opt] => Some((flag(opt)?, Some(path(folder)?))),
            _ => None,
        }
    }
    fn params(self) -> (bool, Option<&'static str>) {
        match self {
            Self::Vulkan => (true, Some("native")),
            Self::Dx12 => (false, None),
        }
    }
}
#[cfg(all(test, windows))]
mod tests {
    use super::Renderer::*;
    use std::path::Path;
    #[test]
    fn renderer_switches_are_unambiguous() {
        let game = Path::new("D:/Game folder");
        let path = game.display().to_string();
        assert_eq!(super::Renderer::parse(&[]), Some((Dx12, None)));
        assert_eq!(
            super::Renderer::parse(&["--preview".into()]),
            Some((Dx12, None))
        );
        assert_eq!(
            super::Renderer::parse(std::slice::from_ref(&path)),
            Some((Dx12, Some(game)))
        );
        for (flag, mode) in [("--dx12", Dx12), ("--vulkan", Vulkan)] {
            assert_eq!(super::Renderer::parse(&[flag.into()]), Some((mode, None)));
            for args in [[flag.into(), path.clone()], [path.clone(), flag.into()]] {
                assert_eq!(super::Renderer::parse(&args), Some((mode, Some(game))));
            }
        }
        assert_eq!(
            super::Renderer::parse(&["--dx12".into(), "--vulkan".into()]),
            None
        );
        assert_eq!(super::Renderer::parse(&["--help".into()]), None);
        assert_eq!(Vulkan.params(), (true, Some("native")));
        assert_eq!(Dx12.params(), (false, None));
    }
}
