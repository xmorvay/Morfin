mod package;
mod runtimes;

use std::env;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, ensure};
use clap::Parser;

#[derive(Parser)]
#[command(name = "cargo xtask", bin_name = "cargo xtask")]
enum Task {
    /// Verify and repair graphics and controller libraries in an existing installation.
    Runtimes {
        #[arg(long)]
        destination: Option<PathBuf>,
    },
    /// Build the Windows runtime and launcher, then package a fresh install.
    Build {
        /// New output folder (defaults to MorfinVI beside the repository).
        #[arg(long)]
        destination: Option<PathBuf>,
        /// Package existing Release binaries without recompiling.
        #[arg(long)]
        stage_only: bool,
    },
}

#[cfg(windows)]
fn local_time() -> String {
    let mut time = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: GetLocalTime writes one SYSTEMTIME to this valid mutable pointer.
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut time) };
    format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    )
}

#[cfg(not(windows))]
fn local_time() -> String {
    Command::new("date")
        .arg("+%Y%m%d%H%M%S")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|s| s.len() == 14 && s.is_ascii())
        .unwrap_or_else(|| "00000000000000".into())
}

fn log(level: &str, message: impl std::fmt::Display) {
    let now = local_time();
    let (marker, color) = match level {
        "info" => ("+", 92),
        "warn" => ("warn", 95),
        _ => ("error", 91),
    };
    anstream::eprintln!(
        "\x1b[97m[\x1b[0m{}:{}:{}\x1b[97m] [\x1b[{color}m{marker}\x1b[97m]\x1b[0m {message}",
        &now[8..10],
        &now[10..12],
        &now[12..]
    );
}

fn run(command: &mut Command, id: &str) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .env("MORFIN_BUILD_ID", id)
        .output()
        .with_context(|| format!("Could not start {program}"))?;
    for stream in [&output.stdout, &output.stderr] {
        for line in String::from_utf8_lossy(stream).lines() {
            if !output.status.success() {
                anstream::eprintln!("{line}");
            } else if let Some(message) = line.trim().strip_prefix("warning: ") {
                // MSVC reports successful import-library creation on stdout.
                let library = message.starts_with("linker stdout:")
                    && message.contains(".lib")
                    && message.contains(".exp");
                let summary = message.starts_with('`') && message.contains(" generated ");
                if !library && !summary {
                    log("warn", message);
                }
            } else if line.contains(": warning ") || line.starts_with("CMake Warning") {
                log("warn", line.trim());
            }
        }
    }
    ensure!(
        output.status.success(),
        "{program} exited with {}",
        output.status
    );
    Ok(())
}

fn revision() -> Result<String> {
    // Source ZIPs have no Git metadata, even when unpacked inside another repository.
    if !Path::new(".git").try_exists()? {
        return Ok("source".into());
    }
    let revision = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .context("Could not run git")?;
    ensure!(revision.status.success(), "Could not read Git revision");
    Ok(String::from_utf8(revision.stdout)?.trim().to_owned())
}

fn compile(target: &Path) -> Result<()> {
    let id = format!("{}-{}", revision()?, local_time());
    log("info", format!("Building Morfin for Windows x64 ({id})"));

    log(
        "info",
        "Building runtime and compiling bundled DirectX shaders",
    );
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    run(
        Command::new(cargo)
            .args([
                "build",
                "--locked",
                "--release",
                "-p",
                "morfin",
                "--bin",
                "morfin",
            ])
            .arg("--target-dir")
            .arg(target),
        &id,
    )?;

    let desktop = target.join("desktop");
    if !desktop.join("_deps/imgui-src/imgui.cpp").is_file() || !desktop.join("json.hpp").is_file() {
        log("info", "Downloading missing launcher dependencies");
    }
    log("info", "Configuring launcher with CMake");
    let mut icon = std::ffi::OsString::from("-DMORFIN_ICON=");
    icon.push(env::var_os("MORFIN_LAUNCHER_ICON").unwrap_or_default());
    run(
        Command::new("cmake")
            .args(["-S", "launcher/native", "-B"])
            .arg(&desktop)
            .args(["-A", "x64"])
            .arg(icon),
        &id,
    )?;
    log("info", "Building launcher");
    run(
        Command::new("cmake").arg("--build").arg(desktop).args([
            "--config",
            "Release",
            "--parallel",
        ]),
        &id,
    )
}

fn execute(task: Task) -> Result<()> {
    ensure!(cfg!(windows), "Morfin packaging requires Windows x64");
    let (destination, stage_only) = match task {
        Task::Runtimes { destination } => (destination, None),
        Task::Build {
            destination,
            stage_only,
        } => (destination, Some(stage_only)),
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let target = env::current_exe()?
        .parent()
        .and_then(Path::parent)
        .context("Missing Cargo target directory")?
        .to_owned();
    let explicit = destination.is_some();
    let dest = std::path::absolute(destination.unwrap_or_else(|| root.with_file_name("MorfinVI")))?;
    env::set_current_dir(root)?;
    let Some(stage_only) = stage_only else {
        ensure!(
            dest.join("bin/morfin.exe").is_file(),
            "No Morfin runtime in {}",
            dest.display()
        );
        runtimes::install(&dest.join("bin"))?;
        return Ok(());
    };
    let existing = dest.try_exists()?;
    ensure!(
        !existing || (!explicit && !stage_only),
        "Choose a new output folder. Found {}",
        dest.display()
    );

    if std::io::stdout().is_terminal() && std::io::stderr().is_terminal() {
        // Clear the current console without changing the parent shell's echo mode.
        let _ = Command::new("cmd.exe")
            .args(["/d", "/q", "/c", "cls"])
            .status();
    }
    if !stage_only {
        compile(&target)?;
    }
    if existing {
        log(
            "warn",
            format!(
                "Kept {} untouched. Use --destination for a new package or cargo xtask runtimes to repair dependencies",
                dest.display()
            ),
        );
        log("info", format!("Build output in {}", target.display()));
    } else {
        log("info", "Packing Morfin");
        package::stage(&target, &dest)?;
        log(
            "info",
            format!("Created {}", dest.join("Morfin.exe").display()),
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    match execute(Task::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log("error", format!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}
