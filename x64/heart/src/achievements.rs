//! Per-profile achievements catalog, persistence, XSAPI v2 JSON responder, in-game toast queue,
//! and unlock audio hook.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const DEFAULT_TITLE_ID: u32 = 0x7952_987A;
pub const DEFAULT_SCID: &str = "00000000-0000-0000-0000-00007952987a";

const FILE_NAME: &str = "achievements.json";
const CATALOG_FILE_NAME: &str = "achievements_catalog.json";

/// Toast lifecycle timings: slide-in, hold (with shrinking bar), slide-out.
const TOAST_IN: Duration = Duration::from_millis(350);
const TOAST_HOLD: Duration = Duration::from_millis(5000);
const TOAST_OUT: Duration = Duration::from_millis(550);
const TOAST_TOTAL: Duration = Duration::from_millis(5900);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementDef {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub locked_description: String,
    #[serde(default = "default_gamerscore")]
    pub gamerscore: u32,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

fn default_gamerscore() -> u32 {
    15
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementProgress {
    #[serde(default)]
    pub unlocked: bool,
    /// Unix timestamp in seconds when unlocked (`0` when locked).
    #[serde(default)]
    pub unlocked_at: i64,
    /// Progress percentage (`0..=100`).
    #[serde(default)]
    pub progress: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ProfileFile {
    #[serde(default)]
    entries: BTreeMap<String, AchievementProgress>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    profiles: BTreeMap<String, ProfileFile>,
    #[serde(default)]
    discovered: BTreeMap<String, AchievementDef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AchievementView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub locked_description: String,
    pub gamerscore: u32,
    pub hidden: bool,
    pub icon: Option<String>,
    pub unlocked: bool,
    pub unlocked_at: i64,
    pub progress: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AchievementSummary {
    pub unlocked: usize,
    pub total: usize,
    pub gamerscore_unlocked: u32,
    pub gamerscore_total: u32,
}

impl AchievementSummary {
    pub fn percent(self) -> u32 {
        if self.total == 0 {
            0
        } else {
            ((self.unlocked * 100) / self.total) as u32
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToastView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub gamerscore: u32,
    pub icon: Option<String>,
    /// Visual opacity `0.0..=1.0`.
    pub alpha: f32,
    /// Vertical slide offset factor `0.0` (in place) .. `1.0` (off-screen).
    pub slide: f32,
    /// Remaining bar fraction `1.0` -> `0.0` shrinking toward the center during hold.
    pub progress: f32,
}

struct ToastEntry {
    id: String,
    name: String,
    description: String,
    gamerscore: u32,
    icon: Option<String>,
    shown_at: Option<Instant>,
}

static ACTIVE_PROFILE: LazyLock<Mutex<String>> = LazyLock::new(|| Mutex::new("default".into()));
static TOAST_QUEUE: LazyLock<Mutex<VecDeque<ToastEntry>>> = LazyLock::new(Mutex::default);
static ON_UNLOCK: OnceLock<fn()> = OnceLock::new();
static POPUPS: AtomicBool = AtomicBool::new(true);

pub fn on_unlock(hook: fn()) {
    let _ = ON_UNLOCK.set(hook);
}

/// Off, an unlock is saved without a toast, and so without its chime.
pub fn set_popups(on: bool) {
    POPUPS.store(on, Ordering::Relaxed);
}

pub fn set_active_profile(profile: Option<&str>) {
    let key = profile_key(profile).to_owned();
    *ACTIVE_PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = key;
}

pub fn active_profile() -> String {
    ACTIVE_PROFILE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn profile_key(profile: Option<&str>) -> &str {
    profile.filter(|p| !p.is_empty()).unwrap_or("default")
}

pub fn store_path() -> PathBuf {
    crate::paths::state_home().join(FILE_NAME)
}

pub fn catalog_path() -> PathBuf {
    crate::paths::state_home().join(CATALOG_FILE_NAME)
}

pub fn icons_dir() -> PathBuf {
    crate::paths::state_home().join("achievement_icons")
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Formats a Unix timestamp (UTC) as `"YYYY-MM-DD HH:MM"` (or empty when `<= 0`).
pub fn format_timestamp(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return String::new();
    }
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let (year, month, day) = civil_from_days(days);
    let month_name = match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    };
    format!("{month_name} {day}, {year} · {hour:02}:{minute:02} UTC")
}

/// Formats a Unix timestamp as ISO-8601 UTC (`"YYYY-MM-DDTHH:MM:SSZ"`) for XSAPI responses.
pub fn format_iso8601(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "0001-01-01T00:00:00Z".into();
    }
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Built-in default catalog so achievements work immediately even without an external catalog file.
/// Custom catalogs placed at `state_home()/achievements_catalog.json` override or extend entries by ID.
fn builtin_catalog() -> Vec<AchievementDef> {
    const SPECS: &[(&str, u32, bool)] = &[
        ("1", 5, true),
        ("2", 20, true),
        ("3", 20, true),
        ("4", 20, true),
        ("5", 20, true),
        ("6", 50, true),
        ("7", 10, true),
        ("8", 25, true),
        ("9", 15, true),
        ("10", 15, true),
        ("11", 25, true),
        ("12", 25, true),
        ("13", 100, false),
        ("14", 40, false),
        ("15", 20, false),
        ("16", 40, false),
        ("17", 15, false),
        ("18", 20, false),
        ("19", 10, false),
        ("20", 10, false),
        ("21", 15, true),
        ("22", 15, true),
        ("23", 15, true),
        ("24", 30, false),
        ("25", 20, true),
        ("26", 15, true),
        ("27", 10, false),
        ("28", 15, true),
        ("29", 30, false),
        ("30", 30, false),
        ("31", 5, false),
        ("32", 20, false),
        ("33", 20, false),
        ("34", 20, false),
        ("35", 10, false),
        ("36", 10, true),
        ("37", 10, true),
        ("38", 10, false),
        ("39", 40, false),
        ("40", 10, false),
        ("41", 20, false),
        ("42", 20, false),
        ("43", 5, true),
        ("44", 5, true),
        ("45", 5, true),
        ("46", 5, true),
        ("47", 5, true),
        ("48", 5, true),
        ("49", 5, true),
        ("50", 5, true),
        ("51", 20, false),
        ("52", 15, false),
        ("53", 15, false),
        ("54", 15, false),
        ("1000", 0, false),
    ];
    SPECS
        .iter()
        .map(|&(id, gs, hidden)| AchievementDef {
            id: id.into(),
            name: format!("Achievement #{id}"),
            description: "Unlocked in the title.".into(),
            locked_description: if hidden {
                "Keep playing to reveal this achievement.".into()
            } else {
                "Complete the requirement in the title.".into()
            },
            gamerscore: gs,
            hidden,
            icon: None,
        })
        .collect()
}

fn load_catalog_from(path: &Path) -> BTreeMap<String, AchievementDef> {
    let mut map = BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string(path)
        && let Ok(custom) = serde_json::from_str::<Vec<AchievementDef>>(&text)
        && custom
            .iter()
            .any(|d| !d.name.trim().is_empty() && d.name != format!("Achievement #{}", d.id))
    {
        for def in custom {
            map.insert(def.id.clone(), def);
        }
        return map;
    }
    for def in builtin_catalog() {
        map.insert(def.id.clone(), def);
    }
    map
}

/// Returns `true` when the local catalog file holds non-placeholder achievement names.
pub fn is_catalog_populated() -> bool {
    is_catalog_populated_in(&catalog_path())
}

pub fn is_catalog_populated_in(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(custom) = serde_json::from_str::<Vec<AchievementDef>>(&text) else {
        return false;
    };
    custom
        .iter()
        .any(|d| !d.name.trim().is_empty() && d.name != format!("Achievement #{}", d.id))
}

/// Atomically writes `defs` to the local catalog path in state storage.
pub fn save_catalog(defs: &[AchievementDef]) -> std::io::Result<()> {
    save_catalog_to(&catalog_path(), defs)
}

pub fn save_catalog_to(path: &Path, defs: &[AchievementDef]) -> std::io::Result<()> {
    let _lock = acquire_lock(path)?;
    write_json_atomic(path, defs)
}

/// Reads the hex `<TitleId>` element from a local title manifest (`MicrosoftGame.Config` or `microsoft_gameconfig.bin`).
pub fn detect_title_id(game_dir: &Path) -> Option<u32> {
    if let Ok(text) = std::fs::read_to_string(game_dir.join("MicrosoftGame.Config"))
        && let Some(id) = parse_title_id_xml(&text)
    {
        return Some(id);
    }
    if let Ok(bytes) = std::fs::read(game_dir.join("microsoft_gameconfig.bin")) {
        let utf8 = String::from_utf8_lossy(&bytes);
        if let Some(id) = parse_title_id_xml(&utf8) {
            return Some(id);
        }
        if bytes.len() >= 2 {
            let (pairs, _) = bytes.as_chunks::<2>();
            let units: Vec<u16> = pairs
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            let utf16 = String::from_utf16_lossy(&units);
            if let Some(id) = parse_title_id_xml(&utf16) {
                return Some(id);
            }
        }
    }
    None
}

fn parse_title_id_xml(text: &str) -> Option<u32> {
    let lower = text.to_ascii_lowercase();
    let start_tag = lower.find("<titleid>")?;
    let after_open = start_tag + "<titleid>".len();
    let end_rel = lower[after_open..].find("</titleid>")?;
    let raw = text[after_open..after_open + end_rel].trim();
    let hex = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")).unwrap_or(raw);
    u32::from_str_radix(hex, 16).ok()
}

fn acquire_lock(path: &Path) -> std::io::Result<std::fs::File> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut tmp, value).map_err(std::io::Error::other)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

fn read_store(path: &Path) -> std::io::Result<StoreFile> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(std::io::Error::other),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(StoreFile::default()),
        Err(err) => Err(err),
    }
}

fn edit_store(path: &Path, edit: impl FnOnce(&mut StoreFile) -> bool) -> std::io::Result<bool> {
    let _lock = acquire_lock(path)?;
    let mut store = read_store(path)?;
    if !edit(&mut store) {
        return Ok(false);
    }
    write_json_atomic(path, &store)?;
    Ok(true)
}

fn sort_key(id: &str) -> (u8, u64, &str) {
    match id.parse::<u64>() {
        Ok(n) => (0, n, id),
        Err(_) => (1, 0, id),
    }
}

pub fn list_for_profile(profile: Option<&str>) -> Vec<AchievementView> {
    list_from(&store_path(), &catalog_path(), profile)
}

pub fn list_from(store_file: &Path, catalog_file: &Path, profile: Option<&str>) -> Vec<AchievementView> {
    let store = read_store(store_file).unwrap_or_else(|error| {
        tracing::warn!(%error, "Could not read achievements");
        StoreFile::default()
    });
    let mut defs = load_catalog_from(catalog_file);
    for (id, def) in &store.discovered {
        defs.entry(id.clone()).or_insert_with(|| def.clone());
    }
    let key = profile_key(profile);
    let entries = store.profiles.get(key).map(|p| &p.entries);

    let mut out: Vec<AchievementView> = defs
        .into_values()
        .map(|def| {
            let prog = entries
                .and_then(|e| e.get(&def.id))
                .cloned()
                .unwrap_or_default();
            AchievementView {
                id: def.id,
                name: def.name,
                description: def.description,
                locked_description: def.locked_description,
                gamerscore: def.gamerscore,
                hidden: def.hidden,
                icon: def.icon,
                unlocked: prog.unlocked,
                unlocked_at: prog.unlocked_at,
                progress: if prog.unlocked { 100 } else { prog.progress.min(100) },
            }
        })
        .collect();
    out.sort_by(|a, b| {
        let bucket = |item: &AchievementView| match (item.unlocked, item.hidden) {
            (true, _) => 0u8,
            (false, false) => 1,
            (false, true) => 2,
        };
        (bucket(a), sort_key(&a.id)).cmp(&(bucket(b), sort_key(&b.id)))
    });
    out
}

pub fn summary_for_profile(profile: Option<&str>) -> AchievementSummary {
    summary_of(&list_for_profile(profile))
}

pub fn summary_of(items: &[AchievementView]) -> AchievementSummary {
    let mut s = AchievementSummary {
        total: items.len(),
        ..AchievementSummary::default()
    };
    for item in items {
        s.gamerscore_total += item.gamerscore;
        if item.unlocked {
            s.unlocked += 1;
            s.gamerscore_unlocked += item.gamerscore;
        }
    }
    s
}

fn apply_updates(
    store_file: &Path,
    catalog_file: &Path,
    profile: Option<&str>,
    updates: Vec<(String, u32)>,
    trigger_toast: bool,
) -> std::io::Result<bool> {
    let defs = load_catalog_from(catalog_file);
    let mut unlocked = Vec::new();
    let changed = edit_store(store_file, |store| {
        let entries = &mut store.profiles.entry(profile_key(profile).to_owned()).or_default().entries;
        let mut changed = false;
        for (id, pct) in updates {
            let def = defs.get(&id).unwrap_or_else(|| {
                store.discovered.entry(id.clone()).or_insert_with(|| AchievementDef {
                    id: id.clone(),
                    name: format!("Achievement #{id}"),
                    description: "Unlocked in the title.".into(),
                    locked_description: "Unlocked in the title.".into(),
                    gamerscore: 15,
                    hidden: false,
                    icon: None,
                })
            });
            let entry = entries.entry(id).or_default();
            if entry.unlocked || pct <= entry.progress {
                continue;
            }
            changed = true;
            entry.progress = pct.min(100);
            if entry.progress == 100 {
                entry.unlocked = true;
                entry.unlocked_at = unix_now();
                unlocked.push(def.clone());
            }
        }
        changed
    })?;
    for def in unlocked {
        tracing::info!(id = %def.id, name = %def.name, gamerscore = def.gamerscore, "achievements: unlocked");
        if trigger_toast && POPUPS.load(Ordering::Relaxed) {
            push_toast(&def);
        }
    }
    Ok(changed)
}

/// Manually sets an achievement unlocked or locked from the launcher UI.
pub fn set_unlocked_manual(profile: Option<&str>, id: &str, unlocked: bool) -> std::io::Result<()> {
    set_unlocked_manual_in(&store_path(), &catalog_path(), profile, id, unlocked)
}

pub fn set_unlocked_manual_in(
    store_file: &Path,
    catalog_file: &Path,
    profile: Option<&str>,
    id: &str,
    unlocked: bool,
) -> std::io::Result<()> {
    let defs = load_catalog_from(catalog_file);
    edit_store(store_file, |store| {
        if !defs.contains_key(id) && !store.discovered.contains_key(id) {
            store.discovered.insert(
                id.to_owned(),
                AchievementDef {
                    id: id.to_owned(),
                    name: format!("Achievement #{id}"),
                    description: "Unlocked manually.".into(),
                    locked_description: "Unlocked manually.".into(),
                    gamerscore: 15,
                    hidden: false,
                    icon: None,
                },
            );
        }
        let key = profile_key(profile).to_owned();
        let entry = store
            .profiles
            .entry(key)
            .or_default()
            .entries
            .entry(id.to_owned())
            .or_default();
        if unlocked {
            entry.unlocked = true;
            entry.progress = 100;
            if entry.unlocked_at <= 0 {
                entry.unlocked_at = unix_now();
            }
        } else {
            entry.unlocked = false;
            entry.progress = 0;
            entry.unlocked_at = 0;
        }
        true
    })?;
    Ok(())
}

pub fn reset_profile(profile: Option<&str>) -> std::io::Result<()> {
    edit_store(&store_path(), |store| store.profiles.remove(profile_key(profile)).is_some())?;
    Ok(())
}

fn push_toast(def: &AchievementDef) {
    let mut q = TOAST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() < 32 {
        q.push_back(ToastEntry {
            id: def.id.clone(),
            name: def.name.clone(),
            description: def.description.clone(),
            gamerscore: def.gamerscore,
            icon: def.icon.clone(),
            shown_at: None,
        });
    }
}

/// Returns the currently active in-game achievement unlock toast (if any) with animation factors.
pub fn shown_toast() -> Option<ToastView> {
    let (view, just_shown) = shown_toast_at(Instant::now());
    if just_shown && let Some(hook) = ON_UNLOCK.get() {
        hook();
    }
    view
}

fn shown_toast_at(now: Instant) -> (Option<ToastView>, bool) {
    let mut q = TOAST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let Some(front) = q.front_mut() else {
            return (None, false);
        };
        let just_shown = front.shown_at.is_none();
        let started = *front.shown_at.get_or_insert(now);
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= TOAST_TOTAL {
            q.pop_front();
            continue;
        }
        let (alpha, slide, progress) = if elapsed < TOAST_IN {
            let t = elapsed.as_secs_f32() / TOAST_IN.as_secs_f32();
            let ease = 1.0 - (1.0 - t).powi(3);
            (ease, 1.0 - ease, 1.0)
        } else if elapsed < TOAST_IN + TOAST_HOLD {
            let t = (elapsed - TOAST_IN).as_secs_f32() / TOAST_HOLD.as_secs_f32();
            (1.0, 0.0, (1.0 - t).clamp(0.0, 1.0))
        } else {
            let t = (elapsed - TOAST_IN - TOAST_HOLD).as_secs_f32() / TOAST_OUT.as_secs_f32();
            let ease = t.clamp(0.0, 1.0);
            (1.0 - ease, ease * 0.5, 0.0)
        };
        return (
            Some(ToastView {
                id: front.id.clone(),
                name: front.name.clone(),
                description: front.description.clone(),
                gamerscore: front.gamerscore,
                icon: front.icon.clone(),
                alpha,
                slide,
                progress,
            }),
            just_shown,
        );
    }
}

/// Builds an XSAPI v2 JSON list response for `GET /users/xuid(...)/achievements...`.
fn xsapi_list_json(items: Vec<AchievementView>, title_id: u32) -> String {
    let list: Vec<serde_json::Value> = items
        .iter()
        .map(|a| {
            let state = if a.unlocked {
                "Achieved"
            } else if a.progress > 0 {
                "InProgress"
            } else {
                "NotStarted"
            };
            serde_json::json!({
                "id": a.id,
                "serviceConfigId": DEFAULT_SCID,
                "name": a.name,
                "titleAssociations": [{
                    "name": "The Title",
                    "id": title_id,
                }],
                "progressState": state,
                "progression": {
                    "requirements": [{
                        "id": "00000000-0000-0000-0000-000000000000",
                        "current": a.progress.to_string(),
                        "target": "100",
                        "operationType": "MAXIMUM",
                        "valueType": "Integer",
                        "ruleParticipationType": "Individual"
                    }],
                    "timeUnlocked": format_iso8601(a.unlocked_at)
                },
                "mediaAssets": [],
                "platforms": ["XboxSeries", "Scarlett"],
                "isSecret": a.hidden,
                "description": a.description,
                "lockedDescription": a.locked_description,
                "productId": "",
                "achievementType": "Persistent",
                "participationType": "Individual",
                "timeWindow": null,
                "rewards": [{
                    "name": null,
                    "description": null,
                    "value": a.gamerscore.to_string(),
                    "type": "Gamerscore",
                    "mediaAsset": null,
                    "valueType": "Int"
                }],
                "estimatedTime": "00:00:00",
                "deeplink": null,
                "isRevoked": false
            })
        })
        .collect();
    serde_json::json!({
        "achievements": list,
        "pagingInfo": {
            "continuationToken": null,
            "totalRecords": items.len()
        }
    })
    .to_string()
}

pub fn xsapi_request(root: &Path, verb: &str, body: &[u8]) -> (u16, String) {
    let store = root.join(FILE_NAME);
    let catalog = root.join(CATALOG_FILE_NAME);
    let profile = active_profile();
    if matches!(verb, "POST" | "PUT") {
        handle_xsapi_update_for(&store, &catalog, Some(&profile), body, true)
    } else {
        let items = list_from(&store, &catalog, Some(&profile));
        (200, xsapi_list_json(items, DEFAULT_TITLE_ID))
    }
}

pub fn handle_xsapi_update_for(
    store_file: &Path,
    catalog_file: &Path,
    profile: Option<&str>,
    body: &[u8],
    trigger_toast: bool,
) -> (u16, String) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) else {
        tracing::warn!("achievements: unparseable XSAPI update body ({} bytes)", body.len());
        return (400, "{}".into());
    };
    let mut updates: Vec<(String, u32)> = Vec::new();
    if let Some(arr) = val.get("achievements").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some((id, pct)) = extract_update_entry(item) {
                updates.push((id, pct));
            }
        }
    } else if let Some((id, pct)) = extract_update_entry(&val) {
        updates.push((id, pct));
    }
    if updates.is_empty() {
        return (200, "{}".into());
    }
    match apply_updates(store_file, catalog_file, profile, updates, trigger_toast) {
        Ok(true) => (200, "{}".into()),
        Ok(false) => (304, String::new()),
        Err(error) => {
            tracing::warn!(%error, "Could not save achievements");
            (500, "{}".into())
        }
    }
}

fn extract_update_entry(v: &serde_json::Value) -> Option<(String, u32)> {
    let id_val = v.get("id").or_else(|| v.get("AchievementId")).or_else(|| v.get("achievementId"))?;
    let id = match id_val {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let pct_val = v
        .get("percentComplete")
        .or_else(|| v.get("PercentComplete"))
        .or_else(|| v.get("percent_complete"));
    let pct = match pct_val {
        Some(serde_json::Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f.round() as u64)).unwrap_or(100) as u32,
        Some(serde_json::Value::String(s)) => s.parse::<u32>().unwrap_or(100),
        _ => 100,
    };
    Some((id, pct.min(100)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by every test that reads or changes the process-wide toast queue or `POPUPS`.
    static TOASTS: Mutex<()> = Mutex::new(());

    fn toasts() -> std::sync::MutexGuard<'static, ()> {
        TOASTS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn temp_paths() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join(FILE_NAME);
        let catalog = dir.path().join(CATALOG_FILE_NAME);
        (dir, store, catalog)
    }

    #[test]
    fn unlock_persists_timestamp_and_manual_toggle_works() {
        let (_dir, store, cat) = temp_paths();
        let list = list_from(&store, &cat, Some("personal"));
        assert!(!list.is_empty());
        assert!(!list[0].unlocked);

        let newly = apply_updates(&store, &cat, Some("personal"), vec![("1".into(), 100)], false).unwrap();
        assert!(newly);
        // Second unlock is a no-op.
        assert!(!apply_updates(&store, &cat, Some("personal"), vec![("1".into(), 100)], false).unwrap());

        let after = list_from(&store, &cat, Some("personal"));
        let first = after.iter().find(|a| a.id == "1").unwrap();
        assert!(first.unlocked);
        assert!(first.unlocked_at > 0);
        assert_eq!(first.progress, 100);

        // Other profile stays locked.
        let other = list_from(&store, &cat, Some("default"));
        assert!(!other.iter().find(|a| a.id == "1").unwrap().unlocked);

        // Manual lock resets it.
        set_unlocked_manual_in(&store, &cat, Some("personal"), "1", false).unwrap();
        let relocked = list_from(&store, &cat, Some("personal"));
        assert!(!relocked.iter().find(|a| a.id == "1").unwrap().unlocked);
        assert_eq!(relocked.iter().find(|a| a.id == "1").unwrap().unlocked_at, 0);
    }

    #[test]
    fn xsapi_update_parses_payload_and_auto_discovers_unknown_ids() {
        let (_dir, store, cat) = temp_paths();
        let body = br#"{"action":"progressUpdate","serviceConfigId":"00000000-0000-0000-0000-00007952987a","titleId":2035456122,"achievements":[{"id":"999","percentComplete":100}]}"#;
        let (code, _) = handle_xsapi_update_for(&store, &cat, Some("personal"), body, false);
        assert_eq!(code, 200);
        let (code2, _) = handle_xsapi_update_for(&store, &cat, Some("personal"), body, false);
        assert_eq!(code2, 304);

        let list = list_from(&store, &cat, Some("personal"));
        let found = list.iter().find(|a| a.id == "999").expect("unknown ID auto-discovered");
        assert!(found.unlocked);
        assert_eq!(found.name, "Achievement #999");
    }

    #[test]
    fn builtin_catalog_has_55_entries_totaling_1000_gamerscore() {
        let cat = builtin_catalog();
        assert_eq!(cat.len(), 55);
        assert_eq!(cat.iter().map(|a| a.gamerscore).sum::<u32>(), 1_000);
        assert_eq!(cat.iter().filter(|a| a.hidden).count(), 28);
    }

    #[test]
    fn list_places_unlocked_first_and_locked_hidden_last_in_id_order() {
        let (_dir, store, cat) = temp_paths();
        // Unlock one originally-hidden (#1) and one visible (#19) achievement.
        assert!(apply_updates(&store, &cat, Some("personal"), vec![("19".into(), 100)], false).unwrap());
        assert!(apply_updates(&store, &cat, Some("personal"), vec![("1".into(), 100)], false).unwrap());

        let list = list_from(&store, &cat, Some("personal"));
        assert_eq!(list[0].id, "1");
        assert_eq!(list[1].id, "19");
        assert!(list[..2].iter().all(|a| a.unlocked));

        let locked = &list[2..];
        let first_hidden = locked.iter().position(|a| a.hidden).expect("has locked hidden entries");
        assert!(locked[..first_hidden].iter().all(|a| !a.unlocked && !a.hidden));
        assert!(locked[first_hidden..].iter().all(|a| !a.unlocked && a.hidden));
        assert_eq!(locked[0].id, "13");
        assert_eq!(locked[first_hidden].id, "2");
    }

    #[test]
    fn popups_off_saves_the_unlock_without_a_toast() {
        let _toasts = toasts();
        let (_dir, store, cat) = temp_paths();
        set_popups(false);
        let saved = apply_updates(&store, &cat, Some("personal"), vec![("7".into(), 100)], true);
        let queued = TOAST_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|t| t.id == "7");
        set_popups(true);

        assert!(saved.unwrap());
        assert!(!queued);
        assert!(list_from(&store, &cat, Some("personal")).iter().find(|a| a.id == "7").unwrap().unlocked);
    }

    #[test]
    fn formats_iso8601_and_display_timestamps() {
        assert_eq!(format_iso8601(0), "0001-01-01T00:00:00Z");
        assert_eq!(format_iso8601(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(format_timestamp(1_700_000_000), "Nov 14, 2023 · 22:13 UTC");
    }

    #[test]
    fn queued_toasts_trigger_sound_hook_only_when_each_toast_begins_showing() {
        let _toasts = toasts();
        {
            let mut q = TOAST_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            q.clear();
        }
        let cat = builtin_catalog();
        push_toast(&cat[0]);
        push_toast(&cat[1]);

        let t0 = Instant::now();
        let (v1, trigger1) = shown_toast_at(t0);
        assert!(trigger1);
        assert_eq!(v1.unwrap().id, cat[0].id);

        // Subsequent frames for the same toast do not re-trigger the sound.
        let (v1_mid, trigger1_mid) = shown_toast_at(t0 + Duration::from_secs(2));
        assert!(!trigger1_mid);
        assert_eq!(v1_mid.unwrap().id, cat[0].id);

        // Second toast triggers only once it advances into view after TOAST_TOTAL.
        let (v2, trigger2) = shown_toast_at(t0 + TOAST_TOTAL);
        assert!(trigger2);
        assert_eq!(v2.unwrap().id, cat[1].id);

        let (v2_mid, trigger2_mid) = shown_toast_at(t0 + TOAST_TOTAL + Duration::from_secs(1));
        assert!(!trigger2_mid);
        assert_eq!(v2_mid.unwrap().id, cat[1].id);

        let (done, trigger_done) = shown_toast_at(t0 + TOAST_TOTAL * 2);
        assert!(done.is_none());
        assert!(!trigger_done);
    }

    #[test]
    fn catalog_populated_and_save_roundtrip() {
        let (_dir, _store, cat) = temp_paths();
        assert!(!is_catalog_populated_in(&cat));

        let placeholder = vec![AchievementDef {
            id: "1".into(),
            name: "Achievement #1".into(),
            description: "Unlocked in the title.".into(),
            locked_description: "Keep playing.".into(),
            gamerscore: 5,
            hidden: true,
            icon: None,
        }];
        save_catalog_to(&cat, &placeholder).unwrap();
        assert!(!is_catalog_populated_in(&cat));

        let populated = vec![AchievementDef {
            id: "1".into(),
            name: "First Achievement".into(),
            description: "Complete tutorial.".into(),
            locked_description: "Keep playing.".into(),
            gamerscore: 10,
            hidden: false,
            icon: Some("/tmp/1.png".into()),
        }];
        save_catalog_to(&cat, &populated).unwrap();
        assert!(is_catalog_populated_in(&cat));

        let loaded = load_catalog_from(&cat);
        let one = loaded.get("1").unwrap();
        assert_eq!(one.name, "First Achievement");
        assert_eq!(one.icon.as_deref(), Some("/tmp/1.png"));
    }

    #[test]
    fn detect_title_id_reads_manifest_hex_and_handles_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(detect_title_id(dir.path()), None);

        std::fs::write(
            dir.path().join("MicrosoftGame.Config"),
            r#"<Game><TitleId>7952987A</TitleId></Game>"#,
        )
        .unwrap();
        assert_eq!(detect_title_id(dir.path()), Some(0x7952_987A));

        std::fs::write(
            dir.path().join("MicrosoftGame.Config"),
            r#"<game><titleid> 0x0012abef </titleid></game>"#,
        )
        .unwrap();
        assert_eq!(detect_title_id(dir.path()), Some(0x0012_ABEF));
    }
}
