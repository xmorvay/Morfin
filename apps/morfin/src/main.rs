//! Native host tests are intentionally separate from launching the title.
#[cfg(windows)]
mod bindings;
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod profile;
#[cfg(windows)]
mod ui;

#[cfg(not(windows))]
fn main() {
    eprintln!("Use the pengvin package on Linux. This host requires Windows x64.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use pengvin_vk::{
        brand,
        vk::{VkContext, policy::describe_target, win_surface::Presenter},
    };
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut snapshot = None;
    let preview = match args.as_slice() {
        [arg] if arg == "--version" => {println!("Morfin {}", env!("CARGO_PKG_VERSION")); return Ok(());}
        [arg] if arg == "--preview" => true,
        [arg] if arg == "--check" => false,
        [arg] if arg == "--check-compose" => {
            let report = pengvin_vk::vk::composition_test::verify().map_err(anyhow::Error::msg)?;
            println!("{report}");
            return Ok(());
        }
        [arg, folder] if matches!(arg.as_str(), "--play" | "--play-compose" | "--play-native" | "--play-world" | "--play-split" | "--bind-game") => {
            let world = match arg.as_str() {
                "--play-native" => Some("native"),
                "--play-world" => Some("mesh"),
                "--play-split" => Some("split"),
                _ => None,
            };
            return launch::run(std::path::Path::new(folder), arg != "--bind-game", arg == "--play-compose" || world.is_some(), world);
        }
        [arg, folder] if arg == "--check-world" => {
            return launch::check_world(std::path::Path::new(folder));
        }
        [arg, folder] if arg == "--check-game" => {
            let path = std::path::Path::new(folder);
            let title = pengvin_loader::windows::check_folder(path)?;
            println!(
                "PengVIn 1.0.2.1 build and layout verified  {}",
                title.original_hash
            );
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
        [arg, path] if arg == "--snapshot" => {
            snapshot = Some(path);
            false
        }
        [folder] if std::path::Path::new(folder).is_dir() => {
            return launch::run(std::path::Path::new(folder), true, true, Some("native"));
        }
        [] => true,
        [arg] if arg == "--help" => {
            println!(
                "Morfin · Windows Vulkan\n--check     Test the GPU using a hidden window\n--check-compose     Verify D3D12/Vulkan SDR composition without a window\n--check-world <pipelines>   Link recorded graphics programs offline without starting the game\n--check-game <folder>   Validate the game folder, version and PE layout\n--preview   Edit the settings next to Morfin.exe (Esc to close)\n--snapshot <file.png>   Save a preview of the settings\n--bind-game <folder>   Load and bind without starting title threads\n--play <folder>   Start the Windows D3D12 reference.\n--play-compose <folder>   D3D12 scene with PengVIn Vulkan SDR composition.\n--play-native <folder>   Route selected procedural draws to PengVIn Vulkan and keep other draws on the host.\n--play-world <folder>   Experimental Vulkan rasterization from D3D12 RT geometry.\n--play-split <folder>   Compare Vulkan geometry (left) with the host (right)."
            );
            return Ok(());
        }
        _ => {
            anyhow::bail!("Use --help to see Morfin options.")
        }
    };
    println!("Morfin · Windows Vulkan / PengVIn · GPU test");
    let ctx = VkContext::open(preview)?;
    println!(
        "GPU  {}   vendor {:#06x}   mesh {}",
        ctx.name, ctx.vendor_id, ctx.mesh
    );
    println!("Shader  {}", describe_target(&ctx.target));
    println!(
        "FP32  {} of {} FTZ cases diverged, partial hardware flush {}",
        ctx.ftz_failures,
        pengvin_shader::spirv::ftz_probe::FTZ_PROBE_OUTPUTS,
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
            bytes >> 10, extra >> 10,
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
    let mut display = Presenter::new(&ctx)?;
    let (w, h) = display.size();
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
    let mut events = Vec::new();
    if !ctx.pump(&mut events) {
        return Ok(());
    }
    display.show_bgra(&pixels)?;
    let exe = std::env::current_exe()?;
    let override_dir = std::env::var_os("MORFIN_NATIVE_SUBTITLES");
    let mut entries = None;
    if let Some(path) = morfin_subtitles::resolve_dir(Some(&exe), override_dir.as_deref())
        && let Some(dictionary) = morfin_subtitles::Dictionary::load(&path)?
    {
        println!("Turkish dictionary  {} entries", dictionary.entries());
        entries = Some(dictionary.entries());
    }
    let mut profile = profile::Profile::load(exe.with_file_name("config.toml"))?;
    let mut view = ui::View::new((w, h), &ctx.name, ctx.vram().map(|m| m.heap), entries)?;
    let frame = view.render(&profile);
    for _ in 0..2 {
        if !ctx.pump(&mut events) {
            return Ok(());
        }
        display.show_bgra(frame)?;
    }
    println!("Win32  3 Vulkan frames presented at {w}x{h}");
    if let Some(path) = snapshot {
        let mut rgba = frame.to_vec();
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let file = std::fs::File::create_new(path)?;
        image::write_buffer_with_format(
            &mut std::io::BufWriter::new(file),
            &rgba,
            w,
            h,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )?;
    }
    while preview && ctx.pump(&mut events) {
        if !events.is_empty() {
            for event in events.drain(..) {
                if !view.input(&mut profile, event) {
                    return Ok(());
                }
            }
            display.show_bgra(view.render(&profile))?;
        }
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
    Ok(())
}
