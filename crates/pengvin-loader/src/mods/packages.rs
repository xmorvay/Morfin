//! Declarative native mod package discovery, manifest validation, enabled-state persistence,
//! and dependency-ordered load planning with per-mod fault isolation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

const STATE_DIR: &str = ".pengvin";
const STATE_FILE: &str = "state.toml";

static ATOMIC_TMP_NONCE: AtomicU64 = AtomicU64::new(0);

/// Structured record of a cross-mod address collision on a staged patch, hook, or runtime detour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookCollision {
    pub address: usize,
    pub owner: String,
    pub requester: String,
    pub kind: &'static str,
}

/// Lifecycle state of a discovered mod in the host catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModStatus {
    Active,
    Disabled,
    Failed(String),
}

/// Metadata and resolution state for one discovered package directory or loose `.so`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredMod {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub library: Option<PathBuf>,
    pub dir: PathBuf,
    pub requires: Vec<String>,
    /// Its programs may have the network: its `mod.toml` says `network = true`.
    pub network: bool,
    pub default_enabled: bool,
    pub enabled: bool,
    pub status: ModStatus,
}

/// Complete discovery catalog (`all`) and valid topological load order (`load_order` indices into `all`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagePlan {
    pub all: Vec<DiscoveredMod>,
    pub load_order: Vec<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    description: String,
    library: String,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    network: bool,
    #[serde(default)]
    enabled: bool,
    /// The mod interface the mod needs, as `"1.4"`: see [`abi_refusal`].
    #[serde(default)]
    abi: Option<String>,
}

/// Why this host cannot run a mod whose `mod.toml` says `abi = "<major>.<minor>"`, or `None` if it
/// can: the major must match and the minor be at most the host's.
pub fn abi_refusal(abi: &str) -> Option<String> {
    let (host_major, host_minor) = (pengvin_mod::ABI_VERSION, pengvin_mod::ABI_MINOR);
    let number = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    let Some((major, minor)) = abi
        .split_once('.')
        .and_then(|(major, minor)| Some((number(major)?, number(minor)?)))
    else {
        return Some(format!(
            "invalid mod.toml: abi must be a mod interface version such as \"{host_major}.{host_minor}\""
        ));
    };
    if (major, minor) > (host_major, host_minor) {
        Some(format!(
            "needs a newer PengVIn (mod interface {major}.{minor}; this one has {host_major}.{host_minor})"
        ))
    } else if major < host_major {
        Some(format!(
            "uses mod interface {major}.{minor}, which this PengVIn no longer runs"
        ))
    } else {
        None
    }
}

#[derive(Default, Serialize, Deserialize)]
struct StateFile {
    #[serde(default)]
    enabled: BTreeMap<String, bool>,
}

/// Returns whether `mod_id` is safe to use as a single path segment under `.pengvin/`.
pub(crate) fn is_valid_mod_id(mod_id: &str) -> bool {
    if mod_id.is_empty() || mod_id.starts_with('.') || mod_id == ".." {
        return false;
    }
    !mod_id.contains('/') && !mod_id.contains('\\') && !mod_id.contains('\0')
}

/// Writes `contents` to `path` atomically via a unique temporary file in the same directory and
/// `fs::rename`, creating parent directories as needed.
pub(crate) fn write_file_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("creating parent directory {}", parent.display()))?;

    let file_name = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("pengvin");
    let pid = std::process::id();

    let (mut file, tmp_path) = loop {
        let nonce = ATOMIC_TMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.tmp.{pid}.{nonce}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (f, candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("creating temp file {}", candidate.display()));
            }
        }
    };

    let write_res = file
        .write_all(contents)
        .and_then(|()| file.flush())
        .with_context(|| format!("writing temp file {}", tmp_path.display()));
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "renaming temp file {} to {}",
                tmp_path.display(),
                path.display()
            )
        });
    }

    Ok(())
}

/// Scans `<root>` (one level deep, skipping `.`-prefixed entries), applies `.pengvin/state.toml`
/// overrides, validates manifests/symlinks/duplicates, and resolves dependencies topologically
/// while isolating faults to affected mods.
pub fn discover(root: &Path) -> PackagePlan {
    let state = load_state(root);
    let mut entries = match fs::read_dir(root) {
        Ok(rd) => {
            let mut list = Vec::new();
            for entry in rd {
                match entry {
                    Ok(e) => list.push(e),
                    Err(why) => {
                        tracing::warn!(root = %root.display(), %why, "mods: failed reading directory entry");
                    }
                }
            }
            list
        }
        Err(why) => {
            if why.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(root = %root.display(), %why, "mods: failed reading mods root");
            }
            Vec::new()
        }
    };
    entries.sort_by_key(|e| e.file_name());

    let mut all = Vec::new();
    for entry in entries {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            tracing::warn!(path = %entry.path().display(), "mods: skipping non-UTF-8 entry");
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }

        let path = entry.path();
        let kind = match entry.file_type() {
            Ok(k) => k,
            Err(why) => {
                tracing::warn!(path = %path.display(), %why, "mods: could not inspect entry type");
                continue;
            }
        };

        if kind.is_symlink() {
            if let Some(failed) = reject_symlink(&path, name_str, &state) {
                all.push(failed);
            }
            continue;
        }

        if kind.is_file() {
            if path.extension() == Some(OsStr::new("so"))
                && let Some(discovered) = discover_loose_library(root, &path, &state)
            {
                all.push(discovered);
            }
            continue;
        }

        if kind.is_dir()
            && let Some(discovered) = discover_package_dir(&path, name_str, &state)
        {
            all.push(discovered);
        }
    }

    all.sort_by(|a, b| {
        a.id.cmp(&b.id)
            .then_with(|| a.dir.cmp(&b.dir))
            .then_with(|| a.library.cmp(&b.library))
    });

    mark_duplicate_ids(&mut all);
    let load_order = resolve_dependencies(&mut all);

    PackagePlan { all, load_order }
}

/// Persists an enabled/disabled override for `mod_id` into `<root>/.pengvin/state.toml` atomically.
pub fn save_enabled_override(root: &Path, mod_id: &str, enabled: bool) -> Result<()> {
    ensure!(is_valid_mod_id(mod_id), "invalid mod id '{mod_id}'");
    let mut state = load_state(root);
    state.enabled.insert(mod_id.to_owned(), enabled);
    let serialized = toml::to_string_pretty(&state).context("serializing .pengvin/state.toml")?;
    let path = state_file_path(root);
    write_file_atomic(&path, serialized.as_bytes())
}

/// Whether `<root>/.pengvin/state.toml` switches `mod_id` on, whether or not the mod is in `<root>`.
pub fn switched_on(root: &Path, mod_id: &str) -> bool {
    load_state(root).enabled.get(mod_id).copied().unwrap_or(false)
}

/// Returns whether `<root>` contains any library or package that pre-native-loader `main` would
/// have loaded automatically (loose `.so`, `mod.toml` package not marked `enabled = false`, or
/// legacy drop-in subfolder with a `.so`).
pub fn has_legacy_enabled_entries(root: &Path) -> bool {
    !legacy_enabled_ids(root).is_empty()
}

/// One-time migration from pre-native-loader `main`: when `<root>/.pengvin/state.toml` does not
/// exist yet, seeds it with every library/package `main` would have loaded switched on, plus
/// explicit states for the mods in `seed`, which need not be in `<root>` yet. Returns `Ok(true)`
/// if the file was written.
pub fn migrate_legacy_state(root: &Path, seed: &[(&str, bool)]) -> Result<bool> {
    let path = state_file_path(root);
    if path.symlink_metadata().is_ok() {
        return Ok(false);
    }
    let mut state = StateFile::default();
    for id in legacy_enabled_ids(root) {
        state.enabled.insert(id, true);
    }
    for &(id, enabled) in seed {
        if is_valid_mod_id(id) {
            state.enabled.entry(id.to_owned()).or_insert(enabled);
        }
    }
    let serialized = toml::to_string_pretty(&state).context("serializing .pengvin/state.toml")?;
    write_file_atomic(&path, serialized.as_bytes())?;
    Ok(true)
}

fn legacy_enabled_ids(root: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_file() {
            if path.extension() == Some(OsStr::new("so"))
                && let Some(id) = path
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .filter(|s| is_valid_mod_id(s))
            {
                ids.push(id.to_owned());
            }
            continue;
        }
        if kind.is_dir() && is_valid_mod_id(name_str) {
            let manifest_path = path.join("mod.toml");
            match manifest_path.symlink_metadata() {
                Ok(meta) if meta.is_file() => {
                    let disabled = fs::read_to_string(&manifest_path)
                        .ok()
                        .and_then(|raw| toml::from_str::<toml::Table>(&raw).ok())
                        .and_then(|t| t.get("enabled").and_then(toml::Value::as_bool))
                        == Some(false);
                    if !disabled {
                        ids.push(name_str.to_owned());
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if let Ok(sub) = fs::read_dir(&path) {
                        let has_so = sub.flatten().any(|e| {
                            e.file_name()
                                .to_str()
                                .is_some_and(|n| !n.starts_with('.') && n.ends_with(".so"))
                                && e.file_type().is_ok_and(|t| t.is_file())
                        });
                        if has_so {
                            ids.push(name_str.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// One mod library discovered under a mods folder, for the launcher's Mods page.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ModFile {
    pub path: PathBuf,
    pub mod_id: Option<String>,
    pub enabled: bool,
    pub packaged: bool,
    pub manifest_name: String,
    pub manifest_author: String,
    pub manifest_version: String,
    pub manifest_description: String,
    pub problem: String,
    /// Its programs may use the network: its `mod.toml` asks, and it has a library to start them.
    pub network: bool,
    pub windows: bool,
}

/// All mod libraries found under a mods folder, plus any folder-level discovery notice.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Inventory {
    pub files: Vec<ModFile>,
    pub problem: Option<String>,
}

fn explicit_manifest_name(dir: &Path) -> Option<String> {
    let mut file = OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("mod.toml")).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw).ok()?;
    manifest_table_name(&toml::from_str::<toml::Table>(&raw).ok()?)
}

/// The non-blank `name` of a parsed `mod.toml`, whether or not the rest of it is valid.
fn manifest_table_name(table: &toml::Table) -> Option<String> {
    Some(table.get("name")?.as_str()?.to_owned()).filter(|name| !name.trim().is_empty())
}

/// Scans `root` for the launcher's Mods page: packaged native mods (`<id>/mod.toml`), loose `.so`
/// libraries (controlled via `.pengvin/state.toml`), disabled loose `.so.disabled` files, and mods
/// made for Windows (`.asi`/`.dll`, loose or in a folder), which never load. Never loads any library.
pub fn inventory(root: &Path) -> Result<Inventory> {
    let entries = match fs::read_dir(root) {
        Ok(rd) => {
            let mut list = Vec::new();
            for entry in rd {
                list.push(entry.with_context(|| format!("reading {}", root.display()))?);
            }
            list
        }
        Err(why) => {
            return Err(why).with_context(|| format!("reading {}", root.display()));
        }
    };
    let state = load_state(root);
    let plan = discover(root);
    let mut files = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let package_dirs: HashSet<&Path> = plan.all.iter().map(|d| d.dir.as_path()).collect();

    for discovered in &plan.all {
        let packaged = discovered.dir != root;
        let path = discovered
            .library
            .clone()
            .unwrap_or_else(|| discovered.dir.clone());
        seen_paths.insert(path.clone());
        let problem = match &discovered.status {
            ModStatus::Failed(reason) => reason.clone(),
            ModStatus::Active | ModStatus::Disabled => String::new(),
        };
        files.push(ModFile {
            path,
            mod_id: Some(discovered.id.clone()),
            enabled: discovered.enabled,
            packaged,
            // Discovery uses the folder ID when a name is absent. Only an explicit
            // manifest name may override the library's embedded display name.
            manifest_name: if packaged {
                explicit_manifest_name(&discovered.dir).unwrap_or_default()
            } else {
                String::new()
            },
            manifest_author: discovered.author.clone(),
            manifest_version: discovered.version.clone(),
            manifest_description: discovered.description.clone(),
            problem,
            network: discovered.network && discovered.library.is_some(),
            windows: false,
        });
    }

    // Include loose `.so.disabled` libraries (and any non-UTF-8 `.so`/`.so.disabled` files that
    // `discover` skipped so the Mods page can still display a clear row for them).
    for entry in entries {
        let file_name = entry.file_name();
        let path = entry.path();
        if seen_paths.contains(&path) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let bytes = std::os::unix::ffi::OsStrExt::as_bytes(file_name.as_os_str());
        if bytes.starts_with(b".") {
            continue;
        }
        let windows = if kind.is_dir() {
            !package_dirs.contains(path.as_path()) && holds_windows_library(&path, 1)
        } else {
            kind.is_file() && windows_library(&path)
        };
        if windows {
            files.push(ModFile { path, windows: true, ..ModFile::default() });
            continue;
        }
        if !kind.is_file() && !kind.is_symlink() {
            continue;
        }
        let is_disabled_so = bytes.ends_with(b".so.disabled");
        let is_so = bytes.ends_with(b".so");
        if !is_disabled_so && !is_so {
            continue;
        }
        let mod_id = file_name.to_str().and_then(|s| {
            let trimmed = s
                .strip_suffix(".so.disabled")
                .or_else(|| s.strip_suffix(".so"))?;
            is_valid_mod_id(trimmed).then(|| trimmed.to_owned())
        });
        let enabled = !is_disabled_so
            && mod_id
                .as_deref()
                .is_some_and(|id| state.enabled.get(id).copied().unwrap_or(false));
        files.push(ModFile {
            path,
            mod_id,
            enabled,
            packaged: false,
            manifest_name: String::new(),
            manifest_author: String::new(),
            manifest_version: String::new(),
            manifest_description: String::new(),
            problem: String::new(),
            network: false,
            windows: false,
        });
    }

    Ok(Inventory {
        files,
        problem: None,
    })
}

fn windows_library(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("asi") || ext.eq_ignore_ascii_case("dll"))
}

fn holds_windows_library(dir: &Path, depth: usize) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|entry| {
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            return false;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_file() => windows_library(&entry.path()),
            Ok(kind) if kind.is_dir() && depth > 0 => holds_windows_library(&entry.path(), depth - 1),
            _ => false,
        }
    })
}

/// Returns the non-creating data directory path `<root>/.pengvin/data/<mod-id>` for `library`
/// inside `root` (handling both `<id>/<lib.so>` packages and loose `<name>.so[.disabled]` files).
pub fn data_dir(root: &Path, library: &Path) -> Option<PathBuf> {
    let rel = library.strip_prefix(root).ok()?;
    let mut comps = rel.components();
    let first = match comps.next()? {
        Component::Normal(s) => s.to_str()?,
        _ => return None,
    };
    let mod_id = if comps.next().is_some() {
        first
    } else {
        first
            .strip_suffix(".so.disabled")
            .or_else(|| first.strip_suffix(".so"))
            .unwrap_or(first)
    };
    is_valid_mod_id(mod_id).then(|| root.join(STATE_DIR).join("data").join(mod_id))
}

/// Returns `<root>/.pengvin/data/<mod-id>/`, creating the directory if needed.
pub(crate) fn mod_data_dir(root: &Path, mod_id: &str) -> Result<PathBuf> {
    ensure!(is_valid_mod_id(mod_id), "invalid mod id '{mod_id}'");
    let dir = root.join(STATE_DIR).join("data").join(mod_id);
    fs::create_dir_all(&dir)
        .with_context(|| format!("creating mod data directory {}", dir.display()))?;
    Ok(dir)
}

/// Returns `<root>/.pengvin/logs/<mod-id>.log`, creating the logs parent directory if needed.
pub(crate) fn mod_log_path(root: &Path, mod_id: &str) -> Result<PathBuf> {
    ensure!(is_valid_mod_id(mod_id), "invalid mod id '{mod_id}'");
    let logs_dir = root.join(STATE_DIR).join("logs");
    fs::create_dir_all(&logs_dir)
        .with_context(|| format!("creating mod logs directory {}", logs_dir.display()))?;
    Ok(logs_dir.join(format!("{mod_id}.log")))
}

fn state_file_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(STATE_FILE)
}

fn load_state(root: &Path) -> StateFile {
    let path = state_file_path(root);
    let raw = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return StateFile::default(),
        Err(why) => {
            tracing::warn!(path = %path.display(), %why, "mods: could not read state.toml; using defaults");
            return StateFile::default();
        }
    };
    match toml::from_str::<StateFile>(&raw) {
        Ok(state) => state,
        Err(why) => {
            tracing::warn!(path = %path.display(), %why, "mods: malformed state.toml; using defaults");
            StateFile::default()
        }
    }
}

fn reject_symlink(path: &Path, name: &str, state: &StateFile) -> Option<DiscoveredMod> {
    let is_so = path.extension() == Some(OsStr::new("so"));
    let points_to_dir = fs::metadata(path).is_ok_and(|meta| meta.is_dir());
    if !is_so && !points_to_dir {
        return None;
    }

    let id = if is_so {
        path.file_stem()
            .and_then(OsStr::to_str)
            .filter(|s| !s.is_empty())?
            .to_owned()
    } else {
        name.to_owned()
    };
    let enabled = state.enabled.get(&id).copied().unwrap_or(false);
    let reason = if points_to_dir {
        "symlinked package directory is not allowed"
    } else {
        "symlinked library is not allowed"
    };
    tracing::warn!(path = %path.display(), id = %id, reason, "mods: rejecting symlinked entry");
    Some(DiscoveredMod {
        name: id.clone(),
        id,
        version: String::new(),
        author: String::new(),
        description: String::new(),
        library: None,
        dir: path.to_path_buf(),
        requires: Vec::new(),
        network: false,
        default_enabled: false,
        enabled,
        status: ModStatus::Failed(reason.to_owned()),
    })
}

fn discover_loose_library(root: &Path, path: &Path, state: &StateFile) -> Option<DiscoveredMod> {
    let id = path
        .file_stem()
        .and_then(OsStr::to_str)
        .filter(|s| is_valid_mod_id(s))?
        .to_owned();
    let enabled = state.enabled.get(&id).copied().unwrap_or(false);
    let status = if enabled {
        ModStatus::Active
    } else {
        ModStatus::Disabled
    };
    Some(DiscoveredMod {
        name: id.clone(),
        id,
        version: String::new(),
        author: String::new(),
        description: String::new(),
        library: Some(path.to_path_buf()),
        dir: root.to_path_buf(),
        requires: Vec::new(),
        network: false,
        default_enabled: false,
        enabled,
        status,
    })
}

fn discover_legacy_package_dir(dir: &Path, id: &str, state: &StateFile) -> Option<DiscoveredMod> {
    if !is_valid_mod_id(id) {
        return None;
    }
    let rd = fs::read_dir(dir).ok()?;
    let mut candidates: Vec<PathBuf> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') || !name_str.ends_with(".so") {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() {
            candidates.push(entry.path());
        }
    }
    candidates.sort();
    let lib_path = candidates.into_iter().next()?;
    let enabled = state.enabled.get(id).copied().unwrap_or(false);
    let status = if enabled {
        ModStatus::Active
    } else {
        ModStatus::Disabled
    };
    Some(DiscoveredMod {
        id: id.to_owned(),
        name: id.to_owned(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        library: Some(lib_path),
        dir: dir.to_path_buf(),
        requires: Vec::new(),
        network: false,
        default_enabled: false,
        enabled,
        status,
    })
}

fn discover_package_dir(dir: &Path, id: &str, state: &StateFile) -> Option<DiscoveredMod> {
    let manifest_path = dir.join("mod.toml");
    let manifest_meta = match manifest_path.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return discover_legacy_package_dir(dir, id, state);
        }
        Err(why) => {
            return Some(failed_package(
                id,
                dir,
                state,
                format!("could not inspect mod.toml: {why}"),
            ));
        }
    };

    if !manifest_meta.is_file() {
        return Some(failed_package(
            id,
            dir,
            state,
            "mod.toml must be a regular file".to_owned(),
        ));
    }

    if !is_valid_mod_id(id) {
        tracing::warn!(path = %dir.display(), id, "mods: invalid package directory name");
        return Some(failed_package(
            id,
            dir,
            state,
            format!("invalid mod id '{id}'"),
        ));
    }

    let raw = match fs::read_to_string(&manifest_path) {
        Ok(text) => text,
        Err(why) => {
            return Some(failed_package(
                id,
                dir,
                state,
                format!("could not read mod.toml: {why}"),
            ));
        }
    };

    let manifest: Manifest = match toml::from_str(&raw) {
        Ok(m) => m,
        Err(why) => {
            // A mod.toml written for a newer PengVIn may have fields this one does not know: when
            // its `abi` says so, it needs a newer PengVIn rather than being invalid.
            let table = toml::from_str::<toml::Table>(&raw).ok();
            let reason = table
                .as_ref()
                .and_then(|table| table.get("abi")?.as_str())
                .and_then(abi_refusal)
                .unwrap_or_else(|| format!("invalid mod.toml: {why}"));
            tracing::warn!(path = %manifest_path.display(), %reason, "mods: invalid mod.toml");
            let mut failed = failed_package(id, dir, state, reason);
            if let Some(name) = table.as_ref().and_then(manifest_table_name) {
                failed.name = name;
            }
            return Some(failed);
        }
    };

    let name = manifest
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| id.to_owned());
    let default_enabled = manifest.enabled;
    let enabled = state.enabled.get(id).copied().unwrap_or(default_enabled);

    let checked = match manifest.abi.as_deref().and_then(abi_refusal) {
        Some(refusal) => Err(refusal),
        None => validate_package_library(dir, &manifest.library),
    };
    match checked {
        Ok(library_path) => {
            let status = if enabled {
                ModStatus::Active
            } else {
                ModStatus::Disabled
            };
            Some(DiscoveredMod {
                id: id.to_owned(),
                name,
                version: manifest.version,
                author: manifest.author,
                description: manifest.description,
                library: Some(library_path),
                dir: dir.to_path_buf(),
                requires: manifest.requires,
                network: manifest.network,
                default_enabled,
                enabled,
                status,
            })
        }
        Err(reason) => {
            tracing::warn!(
                path = %manifest_path.display(),
                library = %manifest.library,
                %reason,
                "mods: package cannot load"
            );
            Some(DiscoveredMod {
                id: id.to_owned(),
                name,
                version: manifest.version,
                author: manifest.author,
                description: manifest.description,
                library: None,
                dir: dir.to_path_buf(),
                requires: manifest.requires,
                network: manifest.network,
                default_enabled,
                enabled,
                status: ModStatus::Failed(reason),
            })
        }
    }
}

fn failed_package(id: &str, dir: &Path, state: &StateFile, reason: String) -> DiscoveredMod {
    let enabled = state.enabled.get(id).copied().unwrap_or(false);
    DiscoveredMod {
        id: id.to_owned(),
        name: id.to_owned(),
        version: String::new(),
        author: String::new(),
        description: String::new(),
        library: None,
        dir: dir.to_path_buf(),
        requires: Vec::new(),
        network: false,
        default_enabled: false,
        enabled,
        status: ModStatus::Failed(reason),
    }
}

fn validate_package_library(dir: &Path, library: &str) -> std::result::Result<PathBuf, String> {
    if library.is_empty() {
        return Err("library field in mod.toml must not be empty".to_owned());
    }
    let rel = Path::new(library);
    let mut components = rel.components();
    let is_single_plain_name = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(name)), None) if name == OsStr::new(library)
    );
    if !is_single_plain_name || library.contains('\\') {
        return Err(format!(
            "library '{library}' must be a plain filename inside the package directory"
        ));
    }
    if rel.extension() != Some(OsStr::new("so")) {
        return Err(format!("library '{library}' must end with .so"));
    }

    let full = dir.join(rel);
    match full.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(full),
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("library '{library}' must not be a symlink"))
        }
        Ok(_) => Err(format!("library '{library}' is not a regular file")),
        Err(why) => Err(format!("library '{library}' not found: {why}")),
    }
}

fn mark_duplicate_ids(all: &mut [DiscoveredMod]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for item in all.iter() {
        *counts.entry(item.id.clone()).or_default() += 1;
    }
    for item in all.iter_mut() {
        if counts.get(&item.id).copied().unwrap_or(0) > 1 {
            item.status = ModStatus::Failed(format!("duplicate mod id '{}'", item.id));
            item.library = None;
        }
    }
}

fn resolve_dependencies(all: &mut [DiscoveredMod]) -> Vec<usize> {
    // First pass: iteratively isolate mods whose dependencies are missing, disabled, failed, or self-referential.
    loop {
        let mut statuses: HashMap<String, ModStatus> = HashMap::new();
        for item in all.iter() {
            statuses
                .entry(item.id.clone())
                .and_modify(|existing| {
                    if !matches!(existing, ModStatus::Failed(_)) {
                        *existing = item.status.clone();
                    }
                })
                .or_insert_with(|| item.status.clone());
        }

        let mut changed = false;
        for item in all.iter_mut() {
            if item.status != ModStatus::Active {
                continue;
            }
            for req in &item.requires {
                if req == &item.id {
                    item.status = ModStatus::Failed(format!("mod '{}' depends on itself", item.id));
                    changed = true;
                    break;
                }
                match statuses.get(req) {
                    Some(ModStatus::Active) => {}
                    Some(ModStatus::Disabled) => {
                        item.status =
                            ModStatus::Failed(format!("required dependency '{req}' is disabled"));
                        changed = true;
                        break;
                    }
                    Some(ModStatus::Failed(_)) => {
                        item.status =
                            ModStatus::Failed(format!("required dependency '{req}' failed"));
                        changed = true;
                        break;
                    }
                    None => {
                        item.status =
                            ModStatus::Failed(format!("missing required dependency '{req}'"));
                        changed = true;
                        break;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Second pass: deterministic lexicographical topological sort over the remaining active mods.
    let mut remaining: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, item) in all.iter().enumerate() {
        if item.status == ModStatus::Active {
            remaining.insert(item.id.clone(), idx);
        }
    }

    let mut scheduled: BTreeSet<String> = BTreeSet::new();
    let mut load_order = Vec::with_capacity(remaining.len());

    while !remaining.is_empty() {
        let next = remaining
            .iter()
            .find(|(_, idx)| {
                all[**idx]
                    .requires
                    .iter()
                    .all(|req| scheduled.contains(req))
            })
            .map(|(id, idx)| (id.clone(), *idx));

        let Some((id, idx)) = next else {
            break;
        };
        remaining.remove(&id);
        scheduled.insert(id);
        load_order.push(idx);
    }

    if !remaining.is_empty() {
        let participants: Vec<String> = remaining.keys().cloned().collect();
        let cycle_list = participants.join(", ");
        for idx in remaining.into_values() {
            all[idx].status = ModStatus::Failed(format!("dependency cycle involving {cycle_list}"));
        }
    }

    load_order
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn write_package(root: &Path, id: &str, manifest: &str, lib_name: Option<&str>) -> PathBuf {
        let dir = root.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("mod.toml"), manifest).unwrap();
        if let Some(lib) = lib_name {
            fs::write(dir.join(lib), b"").unwrap();
        }
        dir
    }

    fn find_mod<'a>(plan: &'a PackagePlan, id: &str) -> &'a DiscoveredMod {
        plan.all
            .iter()
            .find(|m| m.id == id)
            .unwrap_or_else(|| panic!("expected mod '{id}' in plan"))
    }

    fn load_ids(plan: &PackagePlan) -> Vec<&str> {
        plan.load_order
            .iter()
            .map(|&idx| plan.all[idx].id.as_str())
            .collect()
    }

    #[test]
    fn manifest_validation_table_enforces_schema_and_path_safety() {
        enum Kind {
            Package {
                manifest: &'static str,
                lib: Option<&'static str>,
            },
            SymlinkedDir,
            SymlinkedLib,
        }

        enum Expect {
            Active(&'static str),
            Disabled(&'static str),
            Failed,
        }

        let cases = [
            (
                "valid_full_manifest",
                Kind::Package {
                    manifest: r#"
                        name = "Full Mod"
                        version = "1.2.3"
                        author = "Dev"
                        description = "Does things."
                        library = "libfull.so"
                        requires = []
                        enabled = true
                    "#,
                    lib: Some("libfull.so"),
                },
                Expect::Active("Full Mod"),
            ),
            (
                "minimal_manifest_defaults_disabled_and_folder_id",
                Kind::Package {
                    manifest: "library = 'libmin.so'\n",
                    lib: Some("libmin.so"),
                },
                Expect::Disabled("minimal_manifest_defaults_disabled_and_folder_id"),
            ),
            (
                "unknown_field_rejected",
                Kind::Package {
                    manifest: "library = 'libx.so'\nrogue_field = 42\n",
                    lib: Some("libx.so"),
                },
                Expect::Failed,
            ),
            (
                "path_traversal_rejected",
                Kind::Package {
                    manifest: "library = '../outside.so'\n",
                    lib: None,
                },
                Expect::Failed,
            ),
            (
                "non_so_library_rejected",
                Kind::Package {
                    manifest: "library = 'plugin.dll'\n",
                    lib: Some("plugin.dll"),
                },
                Expect::Failed,
            ),
            (
                "missing_library_rejected",
                Kind::Package {
                    manifest: "library = 'missing.so'\n",
                    lib: None,
                },
                Expect::Failed,
            ),
            (
                "symlinked_package_dir_rejected",
                Kind::SymlinkedDir,
                Expect::Failed,
            ),
            (
                "symlinked_library_rejected",
                Kind::SymlinkedLib,
                Expect::Failed,
            ),
            (
                "bad\\backslash_id",
                Kind::Package {
                    manifest: "library = 'libbad.so'\n",
                    lib: Some("libbad.so"),
                },
                Expect::Failed,
            ),
        ];

        for (case_name, kind, expect) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let mods_root = tmp.path().join("mods");
            fs::create_dir_all(&mods_root).unwrap();
            let outside_so = tmp.path().join("outside.so");
            fs::write(&outside_so, b"").unwrap();

            match kind {
                Kind::Package { manifest, lib } => {
                    write_package(&mods_root, case_name, manifest, lib);
                }
                Kind::SymlinkedDir => {
                    let external_pkg = tmp.path().join("external_pkg");
                    fs::create_dir_all(&external_pkg).unwrap();
                    fs::write(external_pkg.join("mod.toml"), "library = 'libext.so'\n").unwrap();
                    fs::write(external_pkg.join("libext.so"), b"").unwrap();
                    symlink(&external_pkg, mods_root.join(case_name)).unwrap();
                }
                Kind::SymlinkedLib => {
                    let dir = mods_root.join(case_name);
                    fs::create_dir_all(&dir).unwrap();
                    fs::write(dir.join("mod.toml"), "library = 'link.so'\n").unwrap();
                    symlink(&outside_so, dir.join("link.so")).unwrap();
                }
            }

            let plan = discover(&mods_root);
            let entry = find_mod(&plan, case_name);
            match expect {
                Expect::Active(want_name) => {
                    assert_eq!(entry.status, ModStatus::Active, "case {case_name}");
                    assert_eq!(load_ids(&plan), vec![case_name], "case {case_name}");
                    assert!(entry.library.is_some(), "case {case_name}");
                    assert_eq!(entry.name, want_name, "case {case_name}");
                }
                Expect::Disabled(want_name) => {
                    assert_eq!(entry.status, ModStatus::Disabled, "case {case_name}");
                    assert!(!entry.enabled, "case {case_name}");
                    assert!(!entry.default_enabled, "case {case_name}");
                    assert!(plan.load_order.is_empty(), "case {case_name}");
                    assert!(entry.library.is_some(), "case {case_name}");
                    assert_eq!(entry.name, want_name, "case {case_name}");
                }
                Expect::Failed => {
                    assert!(
                        matches!(entry.status, ModStatus::Failed(_)),
                        "case {case_name}: expected Failed, got {:?}",
                        entry.status
                    );
                    assert!(plan.load_order.is_empty(), "case {case_name}");
                    assert!(entry.library.is_none(), "case {case_name}");
                }
            }
        }
    }

    #[test]
    fn a_mod_needing_a_newer_mod_interface_is_refused_with_its_name_kept() {
        let (major, minor) = (pengvin_mod::ABI_VERSION, pengvin_mod::ABI_MINOR);
        let cases = [
            ("unstated", String::new(), true),
            ("first_minor", format!("abi = '{major}.0'\n"), true),
            ("this_host", format!("abi = '{major}.{minor}'\n"), true),
            (
                "next_minor",
                format!("abi = '{major}.{}'\n", minor + 1),
                false,
            ),
            ("next_major", format!("abi = '{}.0'\n", major + 1), false),
            (
                "older_major",
                format!("abi = '{}.{minor}'\n", major - 1),
                false,
            ),
            ("no_minor", format!("abi = '{major}'\n"), false),
            ("three_parts", format!("abi = '{major}.{minor}.0'\n"), false),
            ("signed", format!("abi = '+{major}.{minor}'\n"), false),
            (
                "newer_with_its_own_fields",
                format!("abi = '{major}.{}'\nfuture_field = 1\n", minor + 1),
                false,
            ),
        ];
        let mut statuses = Vec::new();
        for (id, line, runs) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let manifest = format!("name = 'Abi Mod'\nlibrary = 'lib.so'\nenabled = true\n{line}");
            write_package(tmp.path(), id, &manifest, Some("lib.so"));
            let plan = discover(tmp.path());
            let entry = find_mod(&plan, id);
            assert_eq!(entry.name, "Abi Mod", "{id}");
            if runs {
                assert_eq!(entry.status, ModStatus::Active, "{id}");
                assert_eq!(load_ids(&plan), vec![id], "{id}");
            } else {
                assert!(
                    matches!(entry.status, ModStatus::Failed(_)),
                    "{id}: {:?}",
                    entry.status
                );
                assert!(plan.load_order.is_empty(), "{id}");
                assert!(entry.library.is_none(), "{id}");
            }
            statuses.push((id, entry.status.clone()));
        }
        let status = |id: &str| statuses.iter().find(|(case, _)| *case == id).map(|(_, s)| s);
        assert_eq!(
            status("newer_with_its_own_fields"),
            status("next_minor"),
            "fields only a newer PengVIn knows must not hide that the mod needs one"
        );
    }

    #[test]
    fn a_package_s_programs_have_the_network_only_when_its_manifest_asks() {
        let cases = [
            ("asks", "network = true\n", true),
            ("declines", "network = false\n", false),
            ("says_nothing", "", false),
        ];
        for (id, line, want) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let manifest = format!("library = 'lib.so'\nenabled = true\n{line}");
            write_package(tmp.path(), id, &manifest, Some("lib.so"));
            let plan = discover(tmp.path());
            assert_eq!(find_mod(&plan, id).network, want, "{id}");
        }
    }

    #[test]
    fn state_toml_overrides_manifest_enabled_and_recovers_from_corruption() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        write_package(
            root,
            "default-on",
            "library = 'a.so'\nenabled = true\n",
            Some("a.so"),
        );
        write_package(
            root,
            "default-off",
            "library = 'b.so'\nenabled = false\n",
            Some("b.so"),
        );

        let initial = discover(root);
        assert_eq!(load_ids(&initial), vec!["default-on"]);
        assert_eq!(
            find_mod(&initial, "default-off").status,
            ModStatus::Disabled
        );

        save_enabled_override(root, "default-on", false).unwrap();
        save_enabled_override(root, "default-off", true).unwrap();

        let overridden = discover(root);
        assert_eq!(load_ids(&overridden), vec!["default-off"]);
        assert_eq!(
            find_mod(&overridden, "default-on").status,
            ModStatus::Disabled
        );
        assert!(!find_mod(&overridden, "default-on").enabled);
        assert!(find_mod(&overridden, "default-on").default_enabled);
        assert!(find_mod(&overridden, "default-off").enabled);
        assert!(!find_mod(&overridden, "default-off").default_enabled);

        // Corrupted state.toml falls back to manifest defaults without crashing or overwriting.
        let state_path = root.join(".pengvin").join("state.toml");
        let corrupt = "[[[ not valid toml";
        fs::write(&state_path, corrupt).unwrap();

        let recovered = discover(root);
        assert_eq!(load_ids(&recovered), vec!["default-on"]);
        assert_eq!(fs::read_to_string(&state_path).unwrap(), corrupt);
    }

    #[test]
    fn dependency_ordering_and_fault_isolation_keep_independent_mods_active() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // Valid dependency chain: consumer -> base, plus independent loose .so and package.
        write_package(
            root,
            "consumer",
            "library = 'c.so'\nrequires = ['base']\nenabled = true\n",
            Some("c.so"),
        );
        write_package(root, "base", "library = 'b.so'\nenabled = true\n", Some("b.so"));
        fs::write(root.join("alpha-loose.so"), b"").unwrap();
        // Loose .so defaults to disabled until explicitly enabled in state.toml.
        assert_eq!(
            find_mod(&discover(root), "alpha-loose").status,
            ModStatus::Disabled
        );
        save_enabled_override(root, "alpha-loose", true).unwrap();

        // Faulty mods that must NOT prevent independent mods from loading:
        write_package(root, "broken-toml", "not valid toml ===\n", None);
        write_package(
            root,
            "missing-dep",
            "library = 'm.so'\nrequires = ['nonexistent']\nenabled = true\n",
            Some("m.so"),
        );
        write_package(
            root,
            "disabled-dep",
            "library = 'd.so'\nenabled = false\n",
            Some("d.so"),
        );
        write_package(
            root,
            "needs-disabled",
            "library = 'nd.so'\nrequires = ['disabled-dep']\nenabled = true\n",
            Some("nd.so"),
        );
        write_package(
            root,
            "cycle-a",
            "library = 'ca.so'\nrequires = ['cycle-b']\nenabled = true\n",
            Some("ca.so"),
        );
        write_package(
            root,
            "cycle-b",
            "library = 'cb.so'\nrequires = ['cycle-a']\nenabled = true\n",
            Some("cb.so"),
        );
        write_package(
            root,
            "depends-on-cycle",
            "library = 'dc.so'\nrequires = ['cycle-a']\nenabled = true\n",
            Some("dc.so"),
        );
        // Duplicate ID: both package dir and loose .so share id "dup".
        write_package(root, "dup", "library = 'dup.so'\nenabled = true\n", Some("dup.so"));
        fs::write(root.join("dup.so"), b"").unwrap();

        let plan = discover(root);

        // Deterministic lexicographical topological order: alpha-loose, base, then consumer.
        assert_eq!(load_ids(&plan), vec!["alpha-loose", "base", "consumer"]);

        assert_eq!(find_mod(&plan, "disabled-dep").status, ModStatus::Disabled);
        for failed_id in [
            "broken-toml",
            "missing-dep",
            "needs-disabled",
            "cycle-a",
            "cycle-b",
            "depends-on-cycle",
        ] {
            assert!(
                matches!(find_mod(&plan, failed_id).status, ModStatus::Failed(_)),
                "expected {failed_id} to be Failed, got {:?}",
                find_mod(&plan, failed_id).status
            );
        }

        let dup_entries: Vec<&DiscoveredMod> = plan.all.iter().filter(|m| m.id == "dup").collect();
        assert_eq!(dup_entries.len(), 2);
        assert!(
            dup_entries
                .iter()
                .all(|m| matches!(m.status, ModStatus::Failed(_)))
        );
    }

    #[test]
    fn data_dir_and_log_path_create_host_paths_and_reject_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let data = mod_data_dir(root, "example-mod").unwrap();
        assert_eq!(data, root.join(".pengvin/data/example-mod"));
        assert!(data.is_dir());

        let log = mod_log_path(root, "example-mod").unwrap();
        assert_eq!(log, root.join(".pengvin/logs/example-mod.log"));
        assert!(log.parent().unwrap().is_dir());

        for bad_id in ["", ".", "..", ".hidden", "../escape", "a/b", "a\\b", "a\0b"] {
            assert!(
                mod_data_dir(root, bad_id).is_err(),
                "data_dir bad_id {bad_id:?}"
            );
            assert!(
                mod_log_path(root, bad_id).is_err(),
                "log_path bad_id {bad_id:?}"
            );
            assert!(
                save_enabled_override(root, bad_id, true).is_err(),
                "save_enabled bad_id {bad_id:?}"
            );
        }
    }

    #[test]
    fn a_switch_saved_before_its_package_arrives_applies_to_the_package_named_by_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("does-not-exist-yet");

        // Switched on while no such mod is in the folder: nothing loads.
        save_enabled_override(&root, "cheat-menu", true).unwrap();
        assert!(switched_on(&root, "cheat-menu"));
        assert!(!switched_on(&root, "villain-wear"));
        assert!(discover(&root).all.is_empty());

        // A package built into `<root>/cheat-menu/` later takes that switch, whatever its manifest
        // says, and its data folder is the one the id names.
        let dir = write_package(
            &root,
            "cheat-menu",
            "name = 'Cheat Menu'\nlibrary = 'libcheat_menu.so'\nenabled = false\n",
            Some("libcheat_menu.so"),
        );
        let plan = discover(&root);
        assert_eq!(load_ids(&plan), vec!["cheat-menu"]);
        let found = find_mod(&plan, "cheat-menu");
        assert_eq!(found.status, ModStatus::Active);
        assert_eq!(found.library, Some(dir.join("libcheat_menu.so")));
        assert_eq!(
            data_dir(&root, &dir.join("libcheat_menu.so")),
            Some(root.join(".pengvin/data/cheat-menu"))
        );

        save_enabled_override(&root, "cheat-menu", false).unwrap();
        assert!(!switched_on(&root, "cheat-menu"));
        assert!(discover(&root).load_order.is_empty());
    }

    #[test]
    fn discover_and_inventory_ignore_loose_asset_folders_and_data_files() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("villain-wear-meshpatch")).unwrap();
        fs::write(tmp.path().join("villain-wear-meshpatch/index.tsv"), "id\n").unwrap();
        fs::create_dir_all(tmp.path().join("villain-wear-assets/villain-wear-meshpatch")).unwrap();
        fs::write(tmp.path().join("villain-wear-styles.tsv"), "# styles\n").unwrap();

        let plan = discover(tmp.path());
        assert!(plan.all.is_empty(), "asset folders/files must not appear as failed mods: {:?}", plan.all);
        assert!(plan.load_order.is_empty());

        let inv = inventory(tmp.path()).unwrap();
        assert!(inv.files.is_empty(), "asset folders/files must not appear in Launcher inventory: {:?}", inv.files);
        assert!(inv.problem.is_none());
    }

    #[test]
    fn discover_and_inventory_find_legacy_subfolder_with_so_without_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy_dir = tmp.path().join("NSFWear");
        fs::create_dir_all(&legacy_dir).unwrap();
        let so_path = legacy_dir.join("libnsfwear.so");
        fs::write(&so_path, b"elf").unwrap();

        let plan = discover(tmp.path());
        assert_eq!(plan.all.len(), 1);
        let found = find_mod(&plan, "NSFWear");
        assert_eq!(found.library.as_deref(), Some(so_path.as_path()));
        assert_eq!(found.dir, legacy_dir);
        assert!(!found.enabled);
        assert_eq!(found.status, ModStatus::Disabled);

        save_enabled_override(tmp.path(), "NSFWear", true).unwrap();
        let enabled = discover(tmp.path());
        assert_eq!(load_ids(&enabled), vec!["NSFWear"]);
        assert_eq!(find_mod(&enabled, "NSFWear").status, ModStatus::Active);

        let inv = inventory(tmp.path()).unwrap();
        assert_eq!(inv.files.len(), 1);
        assert_eq!(inv.files[0].path, so_path);
        assert!(inv.files[0].packaged);
        assert!(inv.files[0].enabled);
    }

    #[test]
    fn migrate_legacy_state_seeds_main_active_mods_once_and_leaves_later_additions_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        // Loose active .so and disabled .so.disabled
        fs::write(tmp.path().join("Kerosene.so"), b"elf").unwrap();
        fs::write(tmp.path().join("villain_fps.so"), b"elf").unwrap();
        fs::write(tmp.path().join("Disabled.so.disabled"), b"elf").unwrap();
        // Legacy subfolder without mod.toml
        fs::create_dir_all(tmp.path().join("NSFWear")).unwrap();
        fs::write(tmp.path().join("NSFWear/libnsfwear.so"), b"elf").unwrap();
        // Packaged mod without enabled field (default true on main) and with enabled = false
        fs::create_dir_all(tmp.path().join("pkg_on")).unwrap();
        fs::write(tmp.path().join("pkg_on/mod.toml"), "library = \"libon.so\"\n").unwrap();
        fs::write(tmp.path().join("pkg_on/libon.so"), b"elf").unwrap();
        fs::create_dir_all(tmp.path().join("pkg_off")).unwrap();
        fs::write(
            tmp.path().join("pkg_off/mod.toml"),
            "library = \"liboff.so\"\nenabled = false\n",
        )
        .unwrap();
        fs::write(tmp.path().join("pkg_off/liboff.so"), b"elf").unwrap();

        assert!(has_legacy_enabled_entries(tmp.path()));
        let wrote = migrate_legacy_state(
            tmp.path(),
            &[("villain-wear", true), ("cheat-menu", false)],
        )
        .unwrap();
        assert!(wrote);

        let plan = discover(tmp.path());
        assert_eq!(
            load_ids(&plan),
            vec!["Kerosene", "NSFWear", "pkg_on", "villain_fps"]
        );
        assert!(!find_mod(&plan, "pkg_off").enabled);
        // The seeded mods are switched even though they are not in the folder yet.
        assert!(switched_on(tmp.path(), "villain-wear"));
        assert!(!switched_on(tmp.path(), "cheat-menu"));

        // Dropping a new .so after migration stays disabled and re-running migration is a no-op.
        fs::write(tmp.path().join("BrandNew.so"), b"elf").unwrap();
        assert!(!migrate_legacy_state(tmp.path(), &[("cheat-menu", true)]).unwrap());
        let after = discover(tmp.path());
        assert!(!find_mod(&after, "BrandNew").enabled);
        assert!(!switched_on(tmp.path(), "cheat-menu"));
    }
}
