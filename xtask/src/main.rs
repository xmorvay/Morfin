mod package;
mod runtimes;

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, ensure};
use clap::Parser;

#[derive(Parser)]
#[command(name = "cargo xtask", bin_name = "cargo xtask")]
enum Task {
    /// verify and repair graphics and controller libraries in an existing installation.
    Runtimes {
        #[arg(long)]
        destination: Option<PathBuf>,
    },
    /// build the Windows runtime and launcher, then package a fresh install.
    Build {
        /// new output folder (defaults to dist/Morfin).
        #[arg(long)]
        destination: Option<PathBuf>,
        /// package existing Release binaries without recompiling.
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
        "info" => (" OK ", "38;2;39;157;101"),
        "warn" => ("WARN", "93"),
        _ => ("ERROR", "91"),
    };
    anstream::eprintln!(
        "\x1b[97m[\x1b[0m{}:{}:{}\x1b[97m] \x1b[0m\x1b[{color}m[{marker}]\x1b[0m {message}",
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
    // source ZIPs have no Git metadata, even when unpacked inside another repository.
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

fn compile(target: &Path, host: &Path) -> Result<()> {
    let id = format!("{}-{}", revision()?, local_time());
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    run(
        Command::new(&cargo)
            .args([
                "build",
                "--locked",
                "--release",
                "-p",
                "morfin",
                "-p",
                "xtask",
                "--target-dir",
            ])
            .arg(target),
        &id,
    )?;
    log("info", "Built Morfin and the runtime installer");
    let mut command = Command::new(cargo);
    command
        .current_dir("x64/host")
        .args([
            "build",
            "--locked",
            "--release",
            "-p",
            "morfin-host",
            "--target-dir",
        ])
        .arg(host)
        .env(
            "VODKA_BUILD_ID",
            concat!("morfin-", env!("CARGO_PKG_VERSION")),
        );
    if let Some(programs) = env::var_os("ProgramFiles(x86)") {
        let sdk = PathBuf::from(programs).join("Windows Kits/10/bin");
        if let Ok(entries) = sdk.read_dir() {
            let mut tools: Vec<_> = entries
                .flatten()
                .map(|e| e.path().join("x64"))
                .filter(|p| p.join("dxc.exe").is_file())
                .collect();
            tools.sort();
            if let Some(bin) = tools.pop() {
                let path = env::var_os("PATH").unwrap_or_default();
                command.env(
                    "PATH",
                    env::join_paths(std::iter::once(bin).chain(env::split_paths(&path)))?,
                );
            }
        }
    }
    run(&mut command, &id)?;
    log("info", "Built the Windows host and replacement shaders");
    Ok(())
}

fn execute(task: Task) -> Result<()> {
    let cwd = env::current_dir()?;
    let root = cwd
        .ancestors()
        .find(|path| path.join(".morfin-root").is_file() && path.join("xtask/Cargo.toml").is_file())
        .context("Run cargo xtask from the Morfin workspace")?;
    let target = std::path::absolute(
        env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target")),
    )?;
    let host = std::path::absolute(
        env::var_os("MORFIN_HOST_TARGET")
            .map(PathBuf::from)
            .unwrap_or_else(|| target.join("windows-host")),
    )?;
    let default = root.join("dist/Morfin");
    match task {
        Task::Runtimes { destination } => runtimes::install(&destination.unwrap_or(default)),
        Task::Build {
            destination,
            stage_only,
        } => {
            let dest = std::path::absolute(destination.unwrap_or(default))?;
            ensure!(
                !dest.try_exists()?,
                "Choose a new destination. {} already exists",
                dest.display()
            );
            env::set_current_dir(root)?;
            if !stage_only {
                compile(&target, &host)?;
            }
            package::stage(&target, &host, &dest)?;
            log("info", format!("Packaged {}", dest.display()));
            Ok(())
        }
    }
}

fn installer() -> Result<()> {
    let exe = env::current_exe()?;
    let dest = exe.parent().context("install directory")?;
    ensure!(
        dest.join("Morfin.exe").is_file() && dest.join("MorfinLauncher.exe").is_file(),
        "Extract the entire Morfin directory first"
    );
    runtimes::install(dest)
}

fn main() -> ExitCode {
    let setup = env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_stem()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("MorfinSetup"))
        })
        .unwrap_or(false);
    let result = if setup {
        installer()
    } else {
        execute(Task::parse())
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log("error", format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}
