use crate::translate;
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "morfin",
    version,
    about = "MORFIN — Run an Xbox Series title natively on Windows"
)]
pub(super) struct Cli {
    #[command(subcommand)]
    pub(super) command: Command,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Replay a private descriptor table trace on the CPU with the title closed.
    #[cfg(feature = "replay")]
    ReplayTables {
        /// Complete .vkt captured with MORFIN_TABLE_REPLAY_CAPTURE.
        capture: PathBuf,
        /// New directory for the verification report and timing samples.
        #[arg(long)]
        out: PathBuf,
        /// Even number of four-slot control blocks, from 2 through 64.
        #[arg(long, default_value_t = 12)]
        iterations: u32,
        /// Number of worker threads across independent recorded lanes.
        #[arg(long, default_value_t = 1)]
        workers: usize,
    },
    /// Replay one private HDR sharpening capture without starting the title.
    #[cfg(feature = "replay")]
    Replay {
        /// A complete .vkr captured with MORFIN_REPLAY_CAPTURE.
        capture: PathBuf,
        /// New directory for raw samples, metadata and HLSL.
        #[arg(long)]
        out: PathBuf,
        /// Trusted local compute DXIL. Defaults to the tiled version of the same shader.
        #[arg(long)]
        candidate: Option<PathBuf>,
        /// Even number of ABBA/BAAB blocks in each of A/A and A/B.
        #[arg(long, default_value_t = 24)]
        blocks: u32,
    },
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the game directory
    /// (`MORFIN_GAME_DIR`).
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`MORFIN_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core; with --pipelines
        /// 3/4 of them, 2 to 24, fewer on low commit headroom).
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// Pre-warm the gameplay disk shader cache (`MORFIN_CACHE_DIR/shaders`)
    /// using the exact same host device limits and cache key as `morfin run`.
    PrepareShaders {
        paths: Vec<PathBuf>,
        /// Also warm host D3D12 pipelines for each translated shader (alias for full).
        #[arg(long, conflicts_with = "prepare_mode")]
        pipelines: bool,
        /// Choose offline preparation. Without either flag, only translate shaders.
        #[arg(long, value_enum)]
        prepare_mode: Option<translate::PrepareMode>,
        /// Worker threads. Pipeline checks default to 3/4 of logical CPUs,
        /// capped at 24 (8 on AMD). Low memory can reduce concurrency.
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run(RunOptions),
    /// Show the paths the environment gives (`MORFIN_GAME_DIR`,
    /// `MORFIN_CACHE_DIR`, `MORFIN_DATA_DIR`) and check them.
    Config,
    /// Put NVIDIA's shader heap setting into this program's driver profile
    /// (`morfin-gpu` `nvprofile.rs`). Exit code 0 set, 1 failed, 2 needs
    /// administrator rights, 3 nothing to do here.
    // VILauncher reports the hyphenated spelling (#668).
    #[command(visible_alias = "nv-profile")]
    Nvprofile,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Console {
    SeriesX,
    SeriesS,
}

#[derive(clap::Args)]
pub(super) struct RunOptions {
    pub(super) exe: PathBuf,
    /// What unimplemented imports do when called.
    #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
    pub(super) unimplemented: Unimplemented,
    /// Disable host pass-through (everything must be implemented by us).
    #[arg(long)]
    pub(super) strict: bool,
    /// Actually start the title. Without it, stop after binding.
    #[arg(long)]
    pub(super) execute: bool,
    /// The console model the title sees (device type, memory).
    #[arg(long, value_enum, default_value_t = Console::SeriesX)]
    pub(super) console: Console,
    /// Target in MB for lowering texture and geometry category budgets,
    /// relative to the console's streaming pool. The native total pool
    /// stays available for required loads. The title drops levels to fit
    /// the category targets.
    #[arg(long, value_name = "MB")]
    pub(super) stream_budget: Option<u64>,
    /// The budget of the card's memory the layer goes by, in MB, in
    /// place of the system's where it is lower: for a card other
    /// programs share, or to run as a smaller card.
    #[arg(long, value_name = "MB")]
    pub(super) card_budget: Option<u64>,
    /// Arguments for the title, after `--` (it reads the whole command
    /// line; a title that relaunches itself passes some).
    #[arg(last = true)]
    pub(super) title_args: Vec<String>,
}
#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn nvprofile_answers_to_nv_profile_too() {
        for name in ["nvprofile", "nv-profile"] {
            let cli =
                Cli::try_parse_from(["morfin", name]).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(matches!(cli.command, Command::Nvprofile), "{name}");
            let help = Cli::try_parse_from(["morfin", name, "--help"])
                .err()
                .expect("subcommand help");
            assert_eq!(help.kind(), ErrorKind::DisplayHelp, "{name}");
        }
        assert!(Cli::try_parse_from(["morfin", "nv_profile"]).is_err());
    }

    #[test]
    fn nvprofile_alias_is_visible_in_help() {
        let help = Cli::try_parse_from(["morfin", "--help"])
            .err()
            .expect("top-level help");
        assert_eq!(help.kind(), ErrorKind::DisplayHelp);
        let text = help.to_string();
        assert!(
            text.split_whitespace().any(|word| word == "nvprofile"),
            "{text}"
        );
        assert!(text.contains("nv-profile"), "{text}");
    }

    #[test]
    fn run_keeps_launcher_options_separate_from_title_arguments() {
        let cli = Cli::try_parse_from([
            "morfin",
            "run",
            "my game.exe",
            "--console",
            "series-s",
            "--execute",
            "--",
            "--strict",
        ])
        .unwrap();
        let Command::Run(options) = cli.command else {
            panic!("expected run")
        };
        assert!(options.execute);
        assert!(!options.strict);
        assert!(matches!(options.console, Console::SeriesS));
        assert_eq!(options.title_args, ["--strict"]);
    }
}
