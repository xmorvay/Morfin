//! Install only the pinned files named in the Morfin runtime manifest.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    process::Command,
};
use tempfile::NamedTempFile;

const MANIFEST: &str = include_str!("runtimes.tsv");
fn digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn download(url: &str, expected: &str, dest: &Path) -> Result<()> {
    let curl = std::env::var_os("SystemRoot").context("Windows system directory")?;
    let status = Command::new(Path::new(&curl).join("System32/curl.exe"))
        .args([
            "--disable",
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "20",
            "--max-time",
            "600",
            "--retry",
            "2",
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .status()
        .context("start curl.exe")?;
    ensure!(status.success(), "download failed for {url}");
    ensure!(digest(dest)? == expected, "SHA-256 mismatch for {url}");
    Ok(())
}
fn unpack(zip: &Path, src: &str, out: &mut File) -> Result<()> {
    let mut z = zip::ZipArchive::new(File::open(zip)?)?;
    let names: Vec<_> = z
        .file_names()
        .filter(|v| {
            v.eq_ignore_ascii_case(src)
                || v.to_ascii_lowercase()
                    .ends_with(&format!("/{}", src.to_ascii_lowercase()))
        })
        .map(str::to_owned)
        .collect();
    let name = names
        .iter()
        .find(|v| v.eq_ignore_ascii_case(src))
        .or_else(|| (names.len() == 1).then(|| &names[0]))
        .with_context(|| format!("ambiguous or missing {src}"))?;
    let file = z.by_name(name)?;
    ensure!(
        file.is_file() && file.size() < 512 * 1024 * 1024,
        "bad archive member"
    );
    io::copy(&mut file.take(512 * 1024 * 1024), out)?;
    Ok(())
}
pub fn install(bin: &Path) -> Result<()> {
    ensure!(bin.is_dir(), "Missing installation {}", bin.display());
    let cache = tempfile::tempdir()?;
    for row in MANIFEST.lines() {
        let entries: Vec<_> = row.split('\t').collect();
        let [component, url, archive, src, target, sha]: [&str; 6] = entries
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid manifest"))?;
        let path = bin.join(target);
        let parent = path.parent().context("parent")?;
        ensure!(
            !parent.is_symlink() && !path.is_symlink(),
            "unexpected link {target}"
        );
        if path.try_exists()? {
            ensure!(
                digest(&path)? == sha,
                "Different file already exists at {target}. Use a fresh Morfin folder"
            );
            continue;
        }
        fs::create_dir_all(parent)?;
        let mut temp = NamedTempFile::new_in(parent)?;
        if archive.is_empty() {
            download(url, sha, temp.path())?;
        } else {
            let file = cache.path().join(archive);
            if !file.is_file() {
                download(url, archive, &file)?;
                crate::log("info", format!("{component} archive verified"));
            }
            unpack(&file, src, temp.as_file_mut())?;
        }
        ensure!(digest(temp.path())? == sha, "Unexpected file {target}");
        temp.persist_noclobber(&path)?;
        crate::log("info", format!("Installed {target}"));
    }
    crate::log("info", "Runtime verification complete");
    Ok(())
}
#[test]
fn pinned_runtime_paths_are_unique() {
    let mut paths = std::collections::HashSet::new();
    for row in MANIFEST.lines() {
        let values: Vec<_> = row.split('\t').collect();
        assert_eq!(values.len(), 6);
        assert!(values[1].starts_with("https://"));
        assert!(paths.insert(values[4].to_lowercase()));
        assert!(
            Path::new(values[4])
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        );
        assert_eq!(values[5].len(), 64);
    }
}
