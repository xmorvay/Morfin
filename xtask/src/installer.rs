//! per-user installer built from the exact portable ZIP published with the release.
//! set MORFIN_BUNDLE_ZIP to the absolute path of Morfin-<version>-win-x64.zip,
//! then run cargo build --locked --release -p xtask --features installer --bin morfin-installer.
//! the ZIP must have a single Morfin/ root, with paths relative to the staged package.
mod runtimes;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use std::{
    env, fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(bundled)]
const PAYLOAD: &[u8] = include_bytes!(env!("MORFIN_ZIP"));
#[cfg(not(bundled))]
const PAYLOAD: &[u8] = &[];

#[derive(Parser)]
#[command(name = "Morfin Setup", version)]
struct Options {
    /// unpack the portable files to a new folder without downloading or launching anything.
    #[arg(long, value_name = "FOLDER")]
    extract: Option<PathBuf>,
}

fn log(level: &str, message: impl std::fmt::Display) {
    let tag = if level == "info" { " OK " } else { "ERROR" };
    eprintln!("[{tag}] {message}");
}

#[cfg(windows)]
fn dialog(text: &str, error: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let title = wide(&format!("Morfin {VERSION}"));
    let body = wide(text);
    let style = if error {
        MB_ICONERROR | MB_OK
    } else {
        MB_ICONINFORMATION | MB_OKCANCEL
    };
    // SAFETY: The two NUL-terminated strings outlive this synchronous call.
    unsafe { MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), style) == IDOK }
}

#[cfg(not(windows))]
fn dialog(text: &str, _: bool) -> bool {
    eprintln!("{text}");
    false
}

fn unpack(bytes: &[u8], dest: &Path, prepare: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    ensure!(
        !dest.try_exists()?,
        "Choose a new folder. {} already exists.",
        dest.display()
    );
    let parent = dest.parent().context("Missing installation directory")?;
    fs::create_dir_all(parent)?;
    let tmp = tempfile::tempdir_in(parent)?;
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let path = entry.enclosed_name().context("Unsafe archive path")?;
        ensure!(
            entry.is_file() && path.starts_with("Morfin"),
            "Unexpected archive entry"
        );
        ensure!(
            path.components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        );
        let file = tmp.path().join(path);
        fs::create_dir_all(file.parent().context("Missing parent")?)?;
        let mut out = fs::File::create_new(file)?;
        let written = std::io::copy(&mut entry, &mut out)?;
        ensure!(written == entry.size(), "Incomplete archive entry");
    }
    let root = tmp.path().join("Morfin");
    for file in ["Morfin.exe", "MorfinLauncher.exe", "MorfinSetup.exe"] {
        ensure!(root.join(file).is_file(), "Missing {file}");
    }
    prepare(&root)?;
    fs::rename(root, dest)?;
    Ok(())
}

fn run(options: Options) -> Result<()> {
    ensure!(
        !PAYLOAD.is_empty(),
        "Build with MORFIN_BUNDLE_ZIP set to the release ZIP."
    );
    if let Some(dest) = options.extract {
        return unpack(PAYLOAD, &std::path::absolute(dest)?, |_| Ok(()));
    }
    let dir = PathBuf::from(env::var_os("LOCALAPPDATA").context("Missing LocalAppData")?)
        .join("Programs/Morfin")
        .join(VERSION);
    if dir.try_exists()? {
        // only reuse a folder if it contains this installer’s own binaries.
        let mut zip = zip::ZipArchive::new(Cursor::new(PAYLOAD))?;
        for name in ["Morfin.exe", "MorfinLauncher.exe", "MorfinSetup.exe"] {
            let mut file = zip.by_name(&format!("Morfin/{name}"))?;
            let mut expected = Vec::new();
            file.read_to_end(&mut expected)?;
            let path = dir.join(name);
            ensure!(
                !path.is_symlink() && fs::read(path)? == expected,
                "Unexpected {name} in {}",
                dir.display()
            );
        }
        runtimes::install(&dir)?;
    } else {
        if !dialog(
            &format!(
                "Install Morfin {VERSION} for this Windows account?\n\n{}\n\nSetup will verify the required libraries and open the launcher",
                dir.display()
            ),
            false,
        ) {
            return Ok(());
        }
        log("info", format!("Installing Morfin {VERSION}"));
        unpack(PAYLOAD, &dir, runtimes::install)?;
    }
    Command::new(dir.join("MorfinLauncher.exe"))
        .current_dir(dir)
        .spawn()?;
    Ok(())
}

fn main() -> ExitCode {
    let options = Options::parse();
    let interactive = options.extract.is_none();
    match run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log("error", format!("{e:#}"));
            if interactive {
                dialog(&format!("{e:#}"), true);
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn archive(paths: &[&str]) -> Vec<u8> {
        let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for path in paths {
            out.start_file(*path, zip::write::SimpleFileOptions::default())
                .unwrap();
            out.write_all(b"test file").unwrap();
        }
        out.finish().unwrap().into_inner()
    }

    const FILES: [&str; 3] = [
        "Morfin/Morfin.exe",
        "Morfin/MorfinLauncher.exe",
        "Morfin/MorfinSetup.exe",
    ];

    #[test]
    fn publish_only_after_runtime_verification() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dest = root.path().join("new install");
        let data = archive(&FILES);
        assert!(unpack(&data, &dest, |_| anyhow::bail!("runtime unavailable")).is_err());
        assert_eq!(fs::read_dir(root.path())?.count(), 0);
        unpack(&data, &dest, |temp| {
            assert!(temp.join("Morfin.exe").is_file());
            assert!(!dest.exists());
            Ok(())
        })?;
        fs::write(dest.join("config.toml"), "custom")?;
        assert!(unpack(&data, &dest, |_| Ok(())).is_err());
        assert_eq!(fs::read_to_string(dest.join("config.toml"))?, "custom");
        Ok(())
    }

    #[test]
    fn reject_bad_paths_duplicates_and_missing_binaries() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dest = root.path().join("install");
        for wrong in ["Morfin/../../outside", "Other/file", "Morfin/./Morfin.exe"] {
            let mut files = FILES.to_vec();
            files.push(wrong);
            assert!(unpack(&archive(&files), &dest, |_| Ok(())).is_err());
        }
        assert!(unpack(&archive(&FILES[..2]), &dest, |_| Ok(())).is_err());
        assert_eq!(fs::read_dir(root.path())?.count(), 0);
        Ok(())
    }
}
