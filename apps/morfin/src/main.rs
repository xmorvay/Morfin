//! `morfin`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

mod agility;
mod allocator;
mod census;
mod cli;
mod copyback;
mod first_person_fov;
mod heap_events;
mod hooks;
mod inspect;
mod mips;
mod mods;
mod music;
mod pieces;
mod presence;
mod rain;
mod run;
mod shader;
mod subrender;
mod translate;
mod turkish_subtitles;
mod weather;

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Command};

/// The build's identity (`build.rs` `build_id`), kept in the executable as
/// `MORFIN-BUILD-ID:<id>;` for the release script to check and logged at start.
#[used]
static BUILD_ID: &str = concat!("MORFIN-BUILD-ID:", env!("MORFIN_BUILD_ID"), ";");

fn main() -> Result<()> {
    #[cfg(windows)]
    allocator::tune();
    morfin_core::logging::init();
    // The baseline launcher inspects this marker before starting a v3 binary
    // on older CPUs. Leave custom builds targeting a lower baseline alone.
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx2",
        target_feature = "bmi1",
        target_feature = "bmi2",
        target_feature = "f16c",
        target_feature = "fma",
        target_feature = "lzcnt",
        target_feature = "movbe",
        target_feature = "popcnt",
        target_feature = "sse4.2",
        target_feature = "cmpxchg16b",
    ))]
    std::hint::black_box("MORFIN-CPU:x86-64-v3;");
    // Logs the whole marker so link-time optimisation cannot drop its text.
    tracing::info!(build = std::hint::black_box(BUILD_ID), "morfin build");
    morfin_tracy::thread_name("morfin-main");
    morfin_tracy::wait_for_profiler();
    let cli = Cli::parse();
    match cli.command {
        #[cfg(feature = "replay")]
        Command::ReplayTables {
            capture,
            out,
            iterations,
            workers,
        } => morfin_gpu::tablefill::replay::run(&capture, &out, iterations, workers)
            .map_err(anyhow::Error::msg),
        #[cfg(feature = "replay")]
        Command::Replay {
            capture,
            out,
            candidate,
            blocks,
        } => morfin_gpu::sharpen::replay::run(&capture, &out, candidate.as_deref(), blocks)
            .map_err(anyhow::Error::msg),
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
        } => {
            // `MORFIN_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            // there, with the end of the title's slots that follows from it.
            if let Some(n) = std::env::var("MORFIN_VIEW_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
            {
                morfin_hle::translate_as_host(n);
            }
            if pipelines {
                morfin_loader::report_unhandled_crashes();
            }
            translate::run(paths, validate, pipelines, list, jobs)
        }
        Command::PrepareShaders {
            paths,
            pipelines,
            prepare_mode,
            jobs,
        } => {
            use translate::PrepareMode;
            // Include the faulting module in the launcher's current-run diagnostics.
            morfin_loader::report_unhandled_crashes();
            let mode = prepare_mode.unwrap_or(if pipelines {
                PrepareMode::Full
            } else {
                PrepareMode::Fast
            });
            translate::prepare_shaders(paths, mode, jobs)
        }
        Command::Run(options) => run::run(options),
        Command::Config => show_config(),
        Command::Nvprofile => std::process::exit(morfin_hle::nvprofile::command()),
    }
}

fn show_config() -> Result<()> {
    let cfg = morfin_core::Config::load()?;
    let game = match &cfg.game_dir {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    println!("game_dir    : {game}");
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for p in cfg.game_dir.iter().chain([&cfg.cache_dir, &cfg.data_dir]) {
        if let Err(e) = morfin_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

/// Paths given on the command line, or the game directory (`MORFIN_GAME_DIR`).
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let game = morfin_core::Config::load()?.game_dir;
    anyhow::ensure!(
        game.is_some(),
        "no paths given and MORFIN_GAME_DIR is not set"
    );
    Ok(game.into_iter().collect())
}
