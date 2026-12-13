use anyhow::Result;
/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `morfin_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
pub(super) fn bvh_builder(image: &morfin_loader::LoadedImage, hash: &str) -> Result<()> {
    use morfin_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        (
            "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@",
            bvh::build as *const () as usize,
        ),
        (
            "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@",
            bvh::rehydrate as *const () as usize,
        ),
        (
            "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@",
            bvh::copy as *const () as usize,
        ),
    ];
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| {
        image
            .bound_import(DLL, symbol)
            .is_some_and(|(_, at)| at != 0)
    };
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!(
            "hook: none for the ray-tracing structure builder: no bound import {missing}"
        );
        return Ok(());
    }
    if !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!(
            "hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured"
        );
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
/// by DLSS or FSR (`morfin_gpu::dlss`, `morfin_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX and AMD's runtime on the host device); each of
/// the two missing is said, and with neither the title is left as it is.
pub(super) fn dlss(hash: &str, image: &morfin_loader::LoadedImage) -> Result<bool> {
    use morfin_hle::dlss;
    let mode = morfin_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode);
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
        (
            "ffxCreateContext",
            dlss::create_context as *const () as usize,
        ),
        (
            "ffxDestroyContext",
            dlss::destroy_context as *const () as usize,
        ),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports
        .iter()
        .find(|(symbol, _)| image.bound_import(DLL, symbol).is_none())
    {
        not_used(&format!("no import {missing}"));
        return Ok(false);
    }
    // Each upscaler readied by itself: one missing leaves the other.
    let mut ready = false;
    for (upscaler, name, prepared) in [
        (dlss::DLSS, "DLSS", dlss::prepare()),
        (dlss::FSR, "FSR", morfin_hle::fsr::prepare()),
        (dlss::XESS, "XeSS", morfin_hle::xess::prepare()),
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
        // AMD's where its runtime loads (`morfin_hle::ffx::prepare`).
        for line in morfin_hle::dlssfg::prepare() {
            println!("dlss           {line}");
        }
    }
    Ok(hooked && dlss::rr_at_start() && morfin_hle::rr::asked())
}

pub(super) fn apply_denoiser_patches(hash: &str, base: usize, _rr_active: bool) {
    let Some(build) = morfin_game::identify(hash) else {
        return;
    };
    let setting = std::env::var("MORFIN_TITLE_DENOISERS").unwrap_or_default();
    let setting = setting.trim();
    // Keep the title's reflection & shadow denoisers intact by default even
    // when Ray Reconstruction is active: disabling the reflection spatial
    // filters causes car-window red/salmon reflection artifacts and up to
    // 16-34% reflective-scene GPU regressions (PR #930 A/B). Explicit opt-in
    // remains available via `MORFIN_TITLE_DENOISERS=0` or `=reflections`.
    let (why, lists): (&str, &[&[morfin_game::CodePatch]]) = if setting == "0" {
        (
            "MORFIN_TITLE_DENOISERS=0",
            &[build.denoiser_filters, build.denoiser_histories],
        )
    } else if setting.eq_ignore_ascii_case("reflections") {
        (
            "MORFIN_TITLE_DENOISERS=reflections",
            &[build.denoiser_filters],
        )
    } else {
        ("", &[])
    };
    let mut patched = 0usize;
    for list in lists {
        for p in *list {
            // SAFETY: checked `expect` bytes inside the mapped title image before title threads start.
            match unsafe { morfin_loader::patch(base + p.rva, p.expect, p.write) } {
                Ok(()) => patched += 1,
                Err(e) => tracing::warn!(
                    patch = p.name,
                    rva = format_args!("{:#x}", p.rva),
                    "{why}: denoiser patch skipped: {e}"
                ),
            }
        }
    }
    if patched > 0 {
        println!("dlss           {why}: patched {patched} title denoiser site(s)");
    }
}
