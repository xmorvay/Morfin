use morfin_hle::{HleResolver, HostPolicy};
use morfin_loader::{UnimplementedPolicy, WithTitleDlls};
use std::sync::Arc;

use std::path::Path;

use anyhow::{Context, Result};

use crate::cli::{Console, RunOptions, Unimplemented};

#[path = "gi_ultra.rs"]
mod gi_ultra;
mod graphics;
mod libraries;
mod prompts;
mod session;

pub fn run(options: RunOptions) -> Result<()> {
    let RunOptions {
        exe,
        unimplemented,
        strict,
        execute,
        console,
        stream_budget,
        card_budget,
        title_args,
    } = options;
    let exe = exe.as_path();
    let title_args = title_args.as_slice();

    // Load user extensions only for a real launch, before mapping the executable.
    if execute {
        crate::mods::start_ultrawide(exe.parent());
        crate::mods::load_mods();
    }

    // A title that relaunched itself: the old process must be gone first.
    morfin_hle::modules::lifecycle::wait_for_previous();
    let cfg = morfin_core::Config::load()?;
    let (image, images, hash) = map_title(exe, &cfg)?;

    morfin_hle::runtime::set_main_image(image.base());
    morfin_hle::runtime::set_image_path(image.base(), exe);
    morfin_hle::modules::kernel::set_title_args(exe, title_args);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| libraries::title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    let temp = mount_title(&cfg, title_dir)?;
    morfin_hle::console::set(match console {
        Console::SeriesX => morfin_hle::console::Console::SeriesX,
        Console::SeriesS => morfin_hle::console::Console::SeriesS,
    });
    println!("console        {}", morfin_hle::console::current().name());
    morfin_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let dlls = morfin_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        morfin_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    for (name, dll) in &dlls {
        libraries::report(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    libraries::report(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    morfin_hle::modules::xmem::reserve_low4g_cushion();
    let _sleep_guard = session::KeepAwake::begin();
    prompts::install(&image, &hash);
    let _controllers = session::Controllers::connect();
    // Which processors title threads run on, before anything starts one.
    morfin_hle::modules::placement::start();
    // The settings file before the hooks that read it.
    morfin_hle::settings::load(morfin_hle::runtime::title().settings_file());
    configure_diagnostics(&hash, image.base(), &temp);
    install_title_hooks(&image, &hash, stream_budget)?;
    libraries::register(resolver.host.clone(), title_dir, images, policy, &dlls);
    // SAFETY: imports are bound; from here on we run title code.
    let main =
        unsafe { Arc::new(image).spawn_main(dlls, morfin_hle::modules::placement::title_thread)? };
    let _presence = crate::presence::start(std::time::SystemTime::now());
    let _music = crate::music::start();
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    // A direct entry-point return bypasses the CRT exit hook. Drain before
    // the loader's atexit handler ends the other threads.
    morfin_hle::modules::lifecycle::drain_saves();
    println!("title exited with {code}");
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    morfin_loader::dump_stacks_on_schedule();
    morfin_hle::modules::audio::timing_probe();
}

fn mount_title(cfg: &morfin_core::Config, title_dir: &Path) -> Result<std::path::PathBuf> {
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = morfin_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    morfin_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    morfin_hle::modules::files::mount_at('T', &temp);
    morfin_hle::runtime::set_title(morfin_hle::runtime::Title { storage, ..title });
    Ok(temp)
}

fn install_title_hooks(
    image: &morfin_loader::LoadedImage,
    hash: &str,
    stream_budget: Option<u64>,
) -> Result<()> {
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(hash, image.base());
    graphics::bvh_builder(image, hash)?;
    crate::hooks::constant_uploads(hash, image.base());
    crate::hooks::fence_wait(hash, image.base());
    crate::hooks::spatial_audio_init(hash, image.base());
    // SAFETY: the image matches the original hash and the title has not started.
    unsafe { crate::hooks::audio_mix_unlock(hash, image.base()) };
    crate::hooks::capacities(hash, image.base());
    // SAFETY: this is the mapped image for this hash, before the title runs.
    unsafe { crate::hooks::range_allocator(hash, image.base()) };
    crate::pieces::install(hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::stream_pager(hash, image.base(), stream_budget.map(|mb| mb << 20))
        .map_err(anyhow::Error::msg)?;
    crate::mips::install(hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::streamed_final(hash, image.base());
    morfin_hle::mouselook::install_for(hash, image.base());
    morfin_hle::vehicle::install_for(hash, image.base());
    morfin_hle::native_actions::install_for(hash, image.base());
    morfin_hle::spotify_radio::install(hash, image.base());
    crate::hooks::render_phases(hash, image.base());
    crate::hooks::render_phases_create(hash, image.base());
    crate::hooks::reflex(hash, image.base());
    crate::hooks::global_tables(hash, image.base());
    crate::hooks::descriptor_tables(hash, image.base());
    crate::hooks::wcheap_final(hash, image.base());
    let rr_at_start = graphics::dlss(hash, image)?;
    morfin_gpu::require_gameplay_device().map_err(anyhow::Error::msg)?;
    graphics::apply_denoiser_patches(hash, image.base(), rr_at_start);
    crate::hooks::view_pool_free(hash, image.base());
    crate::hooks::stream_band_choice(hash, image.base());
    crate::hooks::settings(hash, image.base());
    crate::hooks::first_person(hash, image.base());
    crate::hooks::turn_limit(hash, image.base());
    crate::hooks::population(hash, image.base());
    crate::hooks::aim_vignette(hash, image.base());
    crate::hooks::rain_height_range(hash, image.base());
    crate::weather::install(hash, image.base());
    crate::rain::install(
        hash,
        image.base(),
        image.info().size_of_image as usize,
        crate::weather::installed(),
    );
    crate::copyback::install(hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::mip_counts(hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(hash, image.base());
    crate::turkish_subtitles::install(hash, image.base());
    crate::hooks::video_planes(hash, image.base());
    crate::heap_events::heap_events(hash, image.base());
    Ok(())
}

fn map_title(
    exe: &Path,
    cfg: &morfin_core::Config,
) -> Result<(morfin_loader::LoadedImage, std::path::PathBuf, String)> {
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let mut prepared = morfin_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    match morfin_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    // Patch only the loader's private copy. The original hash selects the
    // supported image, and both ends of the table must be file-backed.
    if hash.as_str() == gi_ultra::BUILD {
        let start = prepared.info.rva_to_file_offset(gi_ultra::TABLE);
        let end = prepared
            .info
            .rva_to_file_offset(gi_ultra::TABLE + gi_ultra::SIZE as u32 - 1);
        let table = start
            .zip(end)
            .and_then(|(lo, hi)| prepared.bytes.get_mut(lo as usize..=hi as usize));
        if table.is_some_and(gi_ultra::repair) {
            tracing::info!("reflections: restored finite Ultra GI ranges in the prepared image");
        } else {
            tracing::warn!("reflections: unrecognized GI table, leaving ranges unchanged");
        }
    }
    let images = cfg.cache_subdir("images")?;
    morfin_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // Our replacement shaders, before the title starts.
    morfin_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    // DirectStorage's decoded results, beside the translations.
    morfin_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    let image = morfin_loader::load(&prepared, &images)?;
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`morfin_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) =
        morfin_loader::watchdog_heartbeat(image.base(), &prepared.original_hash)
    {
        morfin_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }
    // The input and prepared image buffers are released before binding imports.
    Ok((image, images, hash.to_string()))
}

fn configure_diagnostics(hash: &str, base: usize, temp: &Path) {
    morfin_loader::report_crashes();
    if std::env::var_os("MORFIN_PARACHUTE_GUARD").is_some_and(|value| value == "1") {
        if morfin_loader::enable_parachute_guard(hash, base) {
            tracing::info!("parachute mission guard enabled");
        } else {
            tracing::warn!("parachute mission guard unavailable for this title image");
        }
    }
    morfin_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    morfin_hle::modules::kernel::report_host_aborts();
    morfin_hle::modules::kernel::save_pipelines_on_console_close();
    morfin_hle::runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    morfin_hle::modules::d3d12x::stacks_at_stall(morfin_loader::dump_stacks);
    #[cfg(feature = "diagnostics")]
    diagnostics();
}
