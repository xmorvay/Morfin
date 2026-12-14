use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};

use crate::log;

fn verify(bin: &Path, name: &str) -> Result<Vec<PathBuf>> {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "RemoteSigned",
            "-File",
            "scripts/get-runtimes.ps1",
        ])
        .arg("-Destination")
        .arg(bin)
        .args(["-Components", name, "-ListVerified"])
        .output()
        .context("Cannot start Windows PowerShell")?;
    ensure!(
        output.status.success(),
        "{name} verification failed. {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );

    // Only package files from the verified manifest, never arbitrary cached DLLs.
    let mut paths = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(value) = line.strip_prefix("verified:") {
            let path = PathBuf::from(value.trim_start_matches('/'));
            ensure!(
                path.components().all(|c| matches!(c, Component::Normal(_)))
                    && bin.join(&path).is_file(),
                "Invalid {name} file list"
            );
            paths.push(path);
        }
    }
    ensure!(!paths.is_empty(), "No verified files returned for {name}");
    Ok(paths)
}

pub fn install(bin: &Path) -> Result<Vec<PathBuf>> {
    log(
        "info",
        "Checking Direct3D 12 Agility SDK and downloading missing files",
    );
    let mut files =
        verify(bin, "D3D12").context("Direct3D 12 is required. Retry after fixing the error")?;
    ensure!(
        files.contains(&PathBuf::from("D3D12/D3D12Core.dll")),
        "Missing D3D12Core.dll"
    );
    for name in ["DLSS", "Streamline", "FSR", "XeSS", "SDL3"] {
        log(
            "info",
            format!("Checking {name} and downloading missing files"),
        );
        match verify(bin, name) {
            Ok(paths) => files.extend(paths),
            Err(error) => log(
                "warn",
                format!("{error:#}. Retry with cargo xtask runtimes"),
            ),
        }
    }
    log("info", format!("Verified {} runtime files", files.len()));
    Ok(files)
}
