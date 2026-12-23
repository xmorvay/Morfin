use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[path = "gi_ultra.rs"]
mod gi_ultra;

#[cfg(feature = "pgo-flush")]
fn start_pgo_flusher() {
    unsafe extern "C" {
        fn __llvm_profile_write_file() -> i32;
    }
    let _ = std::thread::Builder::new().name("pgo-flush".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            // SAFETY: libclang_rt.profile is linked when built with -Cprofile-generate.
            let rc = unsafe { __llvm_profile_write_file() };
            tracing::info!(rc, "pgo: flushed llvm profile data");
        }
    });
}

pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_args: &[String],
) -> Result<()> {
    #[cfg(feature = "pgo-flush")]
    start_pgo_flusher();
    use std::sync::Arc;
    use morfin_host_hle::{HleResolver, HostPolicy};
    use morfin_host_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // A title that relaunched itself: the old process must be gone first.
    morfin_host_hle::modules::lifecycle::wait_for_previous();
    let cfg = morfin_host_core::Config::load()?;
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let mut prepared = morfin_host_loader::prepare_title(&original)?;
    let morfin_tree=morfin_game::hooks::for_build(prepared.original_hash.to_hex().as_str(),
        &morfin_game::hooks::FileImage::parse(&original)?)
        .map_err(|e|anyhow::anyhow!("title layout: {e:?}"))?.tree_lod;
    if std::env::var("MORFIN_VK_WORLD").as_deref()==Ok("frame") {
        println!("Morfin Vulkan geometry preview  ·  Frame {}  ·  D3D12 game and input resources",
            std::env::var("MORFIN_VK_FRAME").unwrap_or_default());
    } else {
        println!("Morfin / PengVIn Windows loader, D3D12 scene, PengVIn Vulkan composition requested={}",
            std::env::var("MORFIN_VK_COMPOSE").as_deref()==Ok("1"));
    }
    println!("Morfin diagnostics={} frame_log={}",cfg!(feature="diagnostics"),std::env::var("MORFIN_FRAME_TIMES").as_deref()==Ok("1"));
    let hash = prepared.original_hash.to_hex();
    match morfin_host_game::identify(&hash) {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    // Patch only the loader's private copy. The original hash selects the
    // supported image, and both ends of the table must be file-backed.
    if hash.as_str() == gi_ultra::BUILD {
        let start = prepared.info.rva_to_file_offset(gi_ultra::TABLE);
        let end = prepared.info.rva_to_file_offset(gi_ultra::TABLE + gi_ultra::SIZE as u32 - 1);
        let table = start.zip(end).and_then(|(lo, hi)| prepared.bytes.get_mut(lo as usize..=hi as usize));
        if table.is_some_and(gi_ultra::repair) {
            tracing::info!("reflections: restored finite Ultra GI ranges in the prepared image");
        } else {
            tracing::warn!("reflections: unrecognized GI table, leaving ranges unchanged");
        }
    }
    let images = cfg.cache_subdir("images")?;
    let shaders = cfg.cache_subdir("shaders")?;
    morfin_host_hle::modules::d3d12x::use_shader_cache(shaders.clone());
    crate::translate::install_startup_journal(shaders, crate::BUILD_ID);
    // Our replacement shaders, before the title starts.
    morfin_host_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    // DirectStorage's decoded results, beside the translations.
    morfin_host_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    let image = morfin_host_loader::load(&prepared, &images)?;
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`morfin_host_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) = morfin_host_loader::watchdog_heartbeat(image.base(), &prepared.original_hash) {
        morfin_host_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: one run's memory map).
    drop(prepared);
    drop(original);
    morfin_host_hle::runtime::set_main_image(image.base());
    morfin_host_hle::runtime::set_image_path(image.base(), exe);
    morfin_host_hle::modules::kernel::set_title_args(exe, title_args);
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
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = morfin_host_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    morfin_host_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    morfin_host_hle::modules::files::mount_at('T', &temp);
    morfin_host_hle::runtime::set_title(morfin_host_hle::runtime::Title { storage, ..title });
    morfin_host_hle::console::set(match console {
        Console::SeriesX => morfin_host_hle::console::Console::SeriesX,
        Console::SeriesS => morfin_host_hle::console::Console::SeriesS,
    });
    println!("console        {}", morfin_host_hle::console::current().name());
    morfin_host_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let dlls = morfin_host_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        morfin_host_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    morfin_host_gpu::dlss::nr::begin_run(temp.with_file_name("nr-session.lock"), crate::BUILD_ID);
    // Host device creation (including upscaler setup) can map driver caches
    // before the title has a chance to reserve its 32-bit graphics heap.
    morfin_host_hle::modules::xmem::reserve_low4g_cushion();
    // Issue #121 / #96: prevent Windows display sleep and screensavers while playing
    // (especially on gamepad / cutscenes where no mouse/keyboard events arrive).
    struct SleepInhibitGuard;
    impl Drop for SleepInhibitGuard {
        fn drop(&mut self) {
            unsafe extern "system" {
                fn SetThreadExecutionState(es_flags: u32) -> u32;
            }
            const ES_CONTINUOUS: u32 = 0x8000_0000;
            // SAFETY: resets this thread's execution-state request on exit.
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
    }
    let _sleep_guard = {
        unsafe extern "system" {
            fn SetThreadExecutionState(es_flags: u32) -> u32;
        }
        const ES_CONTINUOUS: u32 = 0x8000_0000;
        const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
        const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
        // SAFETY: Win32 kernel32 call with valid documented flags.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
        }
        SleepInhibitGuard
    };
    // On-screen button prompts (PC keyboard key caps, PlayStation, or stock Xbox):
    //   MORFIN_PROMPTS env var overrides; otherwise `Prompts` in `bindings.ini`
    //   (`auto` selects PC keyboard key caps whenever `bindings.ini` is active).
    {
        use morfin_host_game::prompts::Style;
        use morfin_host_hle::modules::gameinput::mnk::{self, PromptMode};
        enum SelectedPrompts {
            Auto,
            Fixed(Style),
            Off,
        }
        let selected = match PromptMode::from_env().unwrap_or_else(mnk::prompt_mode) {
            PromptMode::Auto => SelectedPrompts::Auto,
            PromptMode::Keys => SelectedPrompts::Fixed(Style::KeyCaps),
            PromptMode::PlayStation => SelectedPrompts::Fixed(Style::PlayStation),
            PromptMode::Xbox => SelectedPrompts::Off,
        };
        if mnk::enabled() {
            morfin_host_game::prompts::use_bound_keys(mnk::bound_keys());
        }
        if let Some(b) = morfin_host_game::identify(&hash) {
            match selected {
                SelectedPrompts::Auto => {
                    let at_start = if morfin_host_hle::modules::gameinput::playstation::connected() {
                        Some(Style::PlayStation)
                    } else if morfin_host_hle::modules::gameinput::xinput_connected() {
                        None
                    } else if mnk::enabled() {
                        Some(Style::KeyCaps)
                    } else {
                        None
                    };
                    let pick: morfin_host_game::prompts::hook::Pick = Box::new(move || {
                        use morfin_host_hle::modules::gameinput::LastInput;
                        match morfin_host_hle::modules::gameinput::last_input() {
                            None => at_start,
                            Some(LastInput::KeyboardMouse) => Some(Style::KeyCaps),
                            Some(LastInput::PlayStationPad) => Some(Style::PlayStation),
                            Some(LastInput::Pad) => None,
                        }
                    });
                    // SAFETY: image is mapped and no title threads run yet.
                    match unsafe {
                        morfin_host_game::prompts::hook::install(
                            &image,
                            b.key_prompts,
                            vec![Style::KeyCaps, Style::PlayStation],
                            pick,
                        )
                    } {
                        Ok(()) => println!("prompts        live auto (KBM / PlayStation / Xbox): hook placed"),
                        Err(refused) => println!("prompts        live auto: {refused}"),
                    }
                }
                SelectedPrompts::Fixed(style) => {
                    let label = match style {
                        Style::PlayStation => "PlayStation symbols",
                        Style::KeyCaps => "Keyboard key caps",
                    };
                    let pick: morfin_host_game::prompts::hook::Pick = Box::new(move || Some(style));
                    // SAFETY: image is mapped and no title threads run yet.
                    match unsafe {
                        morfin_host_game::prompts::hook::install(&image, b.key_prompts, vec![style], pick)
                    } {
                        Ok(()) => println!("prompts        {label}: hook placed"),
                        Err(refused) => println!("prompts        {label}: {refused}"),
                    }
                }
                SelectedPrompts::Off => {}
            }
        }
    }
    // DualSense adaptive triggers, R2 notch, PS5 rumble curve, light bar and
    // USB haptics (ported from larpcity/larp #1525/#1380/#1672): hooks into
    // the title before it runs, and their release when `run` returns.
    morfin_host_hle::modules::gameinput::install_dualsense_triggers();
    struct PadReleaseGuard;
    impl Drop for PadReleaseGuard {
        fn drop(&mut self) {
            morfin_host_hle::modules::gameinput::shutdown();
        }
    }
    let _pad_release = PadReleaseGuard;
    // Which processors title threads run on, before anything starts one.
    morfin_host_hle::modules::placement::start();
    // The settings file before the hooks that read it.
    let settings = morfin_host_hle::runtime::title().settings_file();
    let evidence = crate::evidence::begin(&settings, false)?;
    morfin_host_hle::settings::load(settings);
    morfin_host_loader::report_crashes();
    if std::env::var_os("MORFIN_PARACHUTE_GUARD").is_some_and(|value| value == "1") {
        if morfin_host_loader::enable_parachute_guard(&hash, image.base()) {
            tracing::info!("parachute mission guard enabled");
        } else {
            tracing::warn!("parachute mission guard unavailable for this title image");
        }
    }
    morfin_host_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    morfin_host_hle::modules::kernel::report_host_aborts();
    morfin_host_hle::modules::kernel::save_pipelines_on_console_close();
    morfin_host_hle::runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    morfin_host_hle::modules::d3d12x::stacks_at_stall(morfin_host_loader::dump_stacks);
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(&hash, image.base());
    bvh_builder(&image, &hash)?;
    crate::hooks::constant_uploads(&hash, image.base());
    crate::hooks::fence_wait(&hash, image.base());
    crate::hooks::spatial_audio_init(&hash, image.base());
    // SAFETY: the image matches the original hash and the title has not started.
    unsafe { crate::hooks::audio_mix_unlock(&hash, image.base()) };
    crate::hooks::capacities(&hash, image.base());
    // SAFETY: this is the mapped image for this hash, before the title runs.
    unsafe { crate::hooks::range_allocator(&hash, image.base()) };
    crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(|mb| mb << 20)).map_err(anyhow::Error::msg)?;
    crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::streamed_final(&hash, image.base());
    morfin_host_hle::mouselook::install_for(&hash, image.base());
    morfin_host_hle::vehicle::install_for(&hash, image.base());
    morfin_host_hle::native_actions::install_for(&hash, image.base());
    crate::hooks::render_phases(&hash, image.base());
    crate::hooks::render_phases_create(&hash, image.base());
    crate::hooks::reflex(&hash, image.base());
    crate::hooks::global_tables(&hash, image.base());
    crate::hooks::descriptor_tables(&hash, image.base());
    crate::hooks::wcheap_final(&hash, image.base());
    // The PengVIn hook table checked the original image before any title thread starts.
    if let Some(sites)=morfin_tree {
        let level = std::env::var("MORFIN_TREE_LOD").ok()
            .and_then(|v| crate::tree_lod::parse_distance(&v))
            .unwrap_or(crate::tree_lod::DEFAULT);
        crate::tree_lod::set(level);
        unsafe {crate::tree_lod::place(image.base(),sites)}?;
        println!("Morfin tree LOD multiplier {level}x");
    }
    unsafe {crate::subtitle_install::install_turkish_subtitles(&crate::subtitle_install::Mapped {
        base:image.base(),size:image.info().size_of_image as usize
    })}?;
    crate::morfin_pause::install(image.base());
    let rr_at_start = dlss(&hash, &image)?;
    // The upscaler is optional. The GPU is required for CPU-addressed
    // textures, including the first water readback. Stop before spawn_main
    // with the original initialization error instead of aborting there.
    morfin_host_gpu::require_gameplay_device().map_err(anyhow::Error::msg)?;
    if let Some(launch) = evidence {
        launch.device_ready()?;
    }
    crate::translate::activate_startup_journal(temp.with_file_name("crashes.log"))?;
    apply_denoiser_patches(&hash, image.base(), rr_at_start);
    crate::hooks::view_pool_free(&hash, image.base());
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::first_person(&hash, image.base());
    crate::hooks::turn_limit(&hash, image.base());
    crate::hooks::population(&hash, image.base());
    crate::hooks::aim_vignette(&hash, image.base());
    crate::hooks::rain_height_range(&hash, image.base());
    crate::hooks::install_instance_list_guard(&hash, image.base(), image.info().size_of_image as usize);
    crate::record_room::install(&hash, image.base());
    crate::weather::install(&hash, image.base());
    crate::rain::install(&hash, image.base(), image.info().size_of_image as usize, crate::weather::installed());
    crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    crate::hooks::video_planes(&hash, image.base());
    crate::heap_events::heap_events(&hash, image.base());
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    morfin_host_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls, morfin_host_hle::modules::placement::title_thread)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    // A direct entry-point return bypasses the CRT exit hook. Drain before
    // the loader's atexit handler ends the other threads.
    morfin_host_hle::modules::lifecycle::drain_saves();
    morfin_host_gpu::dlss::nr::clean_exit(code);
    if code == 0 {
        crate::evidence::end();
    }
    println!("title exited with {code}");
    Ok(())
}

/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `morfin_host_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
fn bvh_builder(image: &morfin_host_loader::LoadedImage, hash: &str) -> Result<()> {
    use morfin_host_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    if !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!("hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured");
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, entry) in imports {
        let original = image.hook_import(DLL, symbol, entry)?;
        if symbol == PREBUILD {
            console_prebuild = original.unwrap_or(0);
        }
        tracing::debug!("hook: {symbol} (host ray tracing)");
    }
    bvh::now_hooked(console_prebuild);
    Ok(())
}

/// Unless `MORFIN_UPSCALER=off`: the title's FidelityFX upscaler is answered
/// by DLSS or FSR (`morfin_host_gpu::dlss`, `morfin_host_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX and AMD's runtime on the host device); each of
/// the two missing is said, and with neither the title is left as it is.
fn dlss(hash: &str, image: &morfin_host_loader::LoadedImage) -> Result<bool> {
    use morfin_host_hle::dlss;
    let mode = morfin_host_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode);
    if !dlss::wanted() {
        if let Some(mode) = mode {
            crate::hooks::upscaler_fallback(image.base(), &mode);
        }
        return Ok(false);
    }
    let not_used = |why: &str| {
        println!("dlss           not used: {why}");
        dlss::not_used(why);
    };
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let Some(mode) = mode else {
        not_used("no hooks for this build (the upscaler's pick)");
        return Ok(false);
    };
    let imports = [
        ("ffxCreateContext", dlss::create_context as *const () as usize),
        ("ffxDestroyContext", dlss::destroy_context as *const () as usize),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| image.bound_import(DLL, symbol).is_none()) {
        not_used(&format!("no import {missing}"));
        return Ok(false);
    }
    // Each upscaler readied by itself: one missing leaves the other.
    let mut ready = false;
    for (upscaler, name, prepared) in [
        (dlss::DLSS, "DLSS", dlss::prepare()),
        (dlss::FSR, "FSR", morfin_host_hle::fsr::prepare()),
        (dlss::XESS, "XeSS", morfin_host_hle::xess::prepare()),
    ] {
        match prepared {
            Ok(line) => {
                println!("dlss           {name}: {line}");
                ready = true;
            }
            Err(why) => {
                println!("dlss           {name} not there: {why}");
                dlss::missing(upscaler, &why);
            }
        }
    }
    if !ready {
        crate::hooks::upscaler_fallback(image.base(), &mode);
        not_used("none of DLSS, FSR and XeSS is there");
        return Ok(false);
    }
    // The imports first: only the FidelityFX path calls them, and it is not
    // taken until the pick is detoured. The console's FidelityFX code is
    // never called.
    for (symbol, entry) in imports {
        image.hook_import(DLL, symbol, entry)?;
        tracing::debug!("hook: {symbol} (MORFIN_UPSCALER)");
    }
    let hooked = crate::hooks::upscaler_mode(image.base(), &mode);
    if hooked {
        // Frame generation goes by the upscaler dispatch's inputs.
        crate::hooks::camera_source(hash, image.base());
        // Each generator's answer: DLSS's where Streamline is set up,
        // AMD's where its runtime loads (`morfin_host_hle::ffx::prepare`).
        for line in morfin_host_hle::dlssfg::prepare() {
            println!("dlss           {line}");
        }
    }
    Ok(hooked && dlss::rr_at_start() && morfin_host_hle::rr::asked())
}

fn apply_denoiser_patches(hash: &str, base: usize, _rr_active: bool) {
    let Some(build) = morfin_host_game::identify(hash) else {
        return;
    };
    let setting = std::env::var("MORFIN_TITLE_DENOISERS").unwrap_or_default();
    let setting = setting.trim();
    // Keep the title's reflection & shadow denoisers intact by default even
    // when Ray Reconstruction is active: disabling the reflection spatial
    // filters causes car-window red/salmon reflection artifacts and up to
    // 16-34% reflective-scene GPU regressions (PR #930 A/B). Explicit opt-in
    // remains available via `MORFIN_TITLE_DENOISERS=0` or `=reflections`.
    let (why, lists): (&str, &[&[morfin_host_game::CodePatch]]) = if setting == "0" {
        ("MORFIN_TITLE_DENOISERS=0", &[build.denoiser_filters, build.denoiser_histories])
    } else if setting.eq_ignore_ascii_case("reflections") {
        ("MORFIN_TITLE_DENOISERS=reflections", &[build.denoiser_filters])
    } else {
        ("", &[])
    };
    let mut patched = 0usize;
    for list in lists {
        for p in *list {
            // SAFETY: checked `expect` bytes inside the mapped title image before title threads start.
            match unsafe { morfin_host_loader::patch(base + p.rva, p.expect, p.write) } {
                Ok(()) => patched += 1,
                Err(e) => tracing::warn!(patch = p.name, rva = format_args!("{:#x}", p.rva), "{why}: denoiser patch skipped: {e}"),
            }
        }
    }
    if patched > 0 {
        println!("dlss           {why}: patched {patched} title denoiser site(s)");
    }
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    morfin_host_loader::dump_stacks_on_schedule();
    morfin_host_hle::modules::audio::timing_probe();
}

/// DLLs the host or our runtime provide are never taken from the title.
fn title_dll(host: &morfin_host_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !morfin_host_hle::registry().iter().any(|m| m.serves(dll))
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
struct LateDlls {
    host: morfin_host_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: morfin_host_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, morfin_host_loader::LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, morfin_host_loader::BindReport),
    ) -> Result<Option<usize>> {
        use morfin_host_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = morfin_host_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = morfin_host_hle::HleResolver::new(self.host.clone());
                let old = morfin_host_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = morfin_host_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}
