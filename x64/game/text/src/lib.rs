//! Configuration (`tr_yama.ini`), static offline `.tsv` dictionary loader,
//! Jenkins one-at-a-time (`joaat`) label hashing, and EFIGS safe-font mapping.

//! Adapted from Morfin c1027cc and gta6-tr-yama (MIT, see LICENSE).
//! RICO renders action tokens in the translated strings using its active bindings.

#[cfg(target_arch = "x86_64")]
pub mod guest;

use std::collections::HashMap;
use std::ffi::{CStr, OsStr};
use std::path::{Path, PathBuf};
use std::{fs, io};

#[derive(Debug, Clone)]
struct Config {
    enabled: bool,
    safe_font: bool,
    log_enabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            safe_font: true,
            log_enabled: true,
        }
    }
}

impl Config {
    fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw in text.lines() {
            let line = raw.trim().trim_start_matches('\u{FEFF}');
            if line.is_empty()
                || line.starts_with('#')
                || line.starts_with(';')
                || line.starts_with('[')
            {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v
                .split(['#', ';'])
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let b = matches!(val.as_str(), "1" | "true" | "yes" | "on" | "evet" | "acik");
            match key.as_str() {
                "enabled" | "aktif" => cfg.enabled = b,
                "safe_font" | "guvenli_font" => cfg.safe_font = b,
                "log" | "log_enabled" => cfg.log_enabled = b,
                _ => {}
            }
        }
        cfg
    }

    fn load(dir: &Path) -> io::Result<Self> {
        let path = dir.join("tr_yama.ini");
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Self::parse(&text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }
}

/// RAGE Jenkins one-at-a-time hash (ASCII lowercased), matching the title’s labels.
fn joaat(key: &str) -> u32 {
    let mut hash: u32 = 0;
    for b in key.bytes() {
        let b = b.to_ascii_lowercase();
        hash = hash.wrapping_add(u32::from(b));
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    hash
}

/// Parses a hex hash (`1a2b3c4d` or `0x1a2b3c4d`), or hashes a text label via `joaat`.
fn parse_hash_or_label(raw: &str) -> Option<u32> {
    let s = raw.trim().trim_start_matches('\u{FEFF}');
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u32::from_str_radix(hex, 16).ok();
    }
    if s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return u32::from_str_radix(s, 16).ok();
    }
    Some(joaat(s))
}

/// Maps Turkish characters absent from standard EFIGS (`font_lib_efigs.swf`) fonts
/// to safe ASCII equivalents while keeping `ç, Ç, ö, Ö, ü, Ü` (present in EFIGS).
fn to_efigs_safe(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            'ğ' => out.push('g'),
            'Ğ' => out.push('G'),
            'ş' => out.push('s'),
            'Ş' => out.push('S'),
            'ı' => out.push('i'),
            'İ' => out.push('I'),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Only ship these versioned files, never dumps or additional user tables.
const BUNDLE: &[&str] = &[
    "LICENSE",
    "01_ui_prompts.tsv",
    "02_gameplay_messages.tsv",
    "03_world_articles.tsv",
    "04_missions_gameplay.tsv",
    "05_world_items_social.tsv",
    "06_story_subtitles.tsv",
    "07_ped_dialogue.tsv",
    "08_local_prompts.tsv",
    "tr_yama.ini",
];

/// Bundle beside the runtime, falling back to the checkout for a development build.
/// Never look relative to the game's working directory.
pub fn bundled_dir(exe: &Path) -> Option<PathBuf> {
    let bin = exe.parent()?;
    let bundled = bin.join("game/tr");
    if bundled.is_dir() {
        return Some(bundled);
    }
    // Keep the data folder from 0.9.0 usable when only the executable is updated.
    let legacy = bin.join("subtitles/native");
    if legacy.is_dir() {
        return Some(legacy);
    }
    let checkout = bin
        .ancestors()
        .find(|d| d.join("x64/game/text/Cargo.toml").is_file())?;
    let source = checkout.join("x64/game/text/tr");
    source.is_dir().then_some(source)
}

/// MORFIN_NATIVE_SUBTITLES retains its local Morfin meaning as the dictionary
/// folder. "0" and "off" opt out, including when the runtime ships a bundle.
pub fn resolve_dir(exe: Option<&Path>, override_dir: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(path) = override_dir.filter(|p| !p.is_empty()) {
        return (path != "0" && !path.eq_ignore_ascii_case("off")).then(|| PathBuf::from(path));
    }
    bundled_dir(exe?)
}

/// Copy only the declared table set into a new version. Preserve a user's
/// existing settings when installing the same version a second time.
pub fn install_bundle(source: &Path, version: &Path) -> io::Result<()> {
    let dest = version.join("subtitles/native");
    fs::create_dir_all(&dest)?;
    if source.canonicalize()? == dest.canonicalize()? {
        return Ok(());
    }
    for name in BUNDLE {
        let to = dest.join(name);
        if !to.exists() {
            let temp = to.with_extension("partial");
            fs::copy(source.join(name), &temp)?;
            fs::rename(temp, to)?;
        }
    }
    Ok(())
}

/// The offset index and a stable NUL-terminated arena. A successful lookup
/// never allocates, and no pointer can be invalidated by another lookup.
#[derive(Default)]
pub struct Dictionary {
    arena: Vec<u8>,
    offsets: HashMap<u32, u32>,
    pub files: usize,
    pub log_enabled: bool,
}

impl Dictionary {
    /// Read every TSV in deterministic order, excluding old English dumps.
    /// A late local correction overrides an earlier translation of the same key.
    pub fn load(dir: &Path) -> io::Result<Option<Self>> {
        let cfg = Config::load(dir)?;
        if !cfg.enabled {
            return Ok(None);
        }
        let mut files = Vec::new();
        let mut estimated = 0u64;
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
                && !path
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("dump_en.tsv"))
                && path.is_file()
            {
                estimated = estimated.saturating_add(path.metadata()?.len());
                files.push(path);
            }
        }
        files.sort();
        let mut dictionary = Self {
            arena: Vec::with_capacity(estimated.min(64 * 1024 * 1024) as usize),
            offsets: HashMap::with_capacity((estimated / 48).min(700_000) as usize),
            log_enabled: cfg.log_enabled,
            files: 0,
        };
        for file in files {
            dictionary.append(&fs::read_to_string(file)?, cfg.safe_font)?;
        }
        if dictionary.offsets.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "no Turkish translations found",
            ));
        }
        dictionary.arena.shrink_to_fit();
        Ok(Some(dictionary))
    }

    /// HASH + TURKISH or HASH + ENGLISH + TURKISH. Preserve unmodified
    /// controller/input markup so RICO can change legends when the device changes.
    fn append(&mut self, text: &str, safe_font: bool) -> io::Result<()> {
        let before = self.arena.len();
        for raw in text.lines() {
            let line = raw.trim_start_matches('\u{FEFF}');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut columns = line.split('\t');
            let Some(hash) = columns.next().and_then(parse_hash_or_label) else {
                continue;
            };
            let Some(second) = columns.next() else {
                continue;
            };
            let value = columns.next().unwrap_or(second);
            if value.is_empty() || value.contains('\0') {
                continue;
            }
            let decoded;
            let mut value = value;
            if value.contains('\\') {
                decoded = unescape_tsv(value);
                value = &decoded;
            }
            let mapped;
            if safe_font {
                mapped = to_efigs_safe(value);
                value = &mapped;
            }
            let offset = u32::try_from(self.arena.len()).map_err(|_overflow| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "subtitle dictionary exceeds 4 GiB",
                )
            })?;
            self.arena.extend_from_slice(value.as_bytes());
            self.arena.push(0);
            self.offsets.insert(hash, offset);
        }
        self.files += usize::from(before != self.arena.len());
        Ok(())
    }

    pub fn entries(&self) -> usize {
        self.offsets.len()
    }

    pub fn lookup(&self, hash: u32) -> Option<&CStr> {
        let pos = *self.offsets.get(&hash)? as usize;
        CStr::from_bytes_until_nul(&self.arena[pos..]).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("morfin-text-{}-{name}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn paths_respect_custom_pack_and_opt_out() {
        let root = Fixture::new("paths");
        let bin = root.0.join("target/release");
        let exe = bin.join("runtime");
        let bundled = bin.join("game/tr");
        let source = root.0.join("x64/game/text/tr");
        let marker = root.0.join("x64/game/text");
        let local = root.0.join("custom");
        let resolve = |native: Option<&OsStr>| resolve_dir(Some(&exe), native);
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&bin).unwrap();
        assert_eq!(resolve(None), None);
        fs::create_dir_all(&marker).unwrap();
        fs::write(marker.join("Cargo.toml"), "").unwrap();
        assert_eq!(resolve(None), Some(source));
        fs::create_dir_all(&bundled).unwrap();
        assert_eq!(resolve(None), Some(bundled));
        assert_eq!(resolve(Some(OsStr::new("0"))), None);
        assert_eq!(resolve(Some(OsStr::new("OFF"))), None);
        assert_eq!(resolve(Some(local.as_os_str())), Some(local));
    }

    #[test]
    fn installation_copies_named_tables_only_and_preserves_user_flags() {
        let root = Fixture::new("install");
        let version = root.0.join("version");
        for name in BUNDLE {
            fs::write(root.0.join(name), "default").unwrap();
        }
        fs::write(root.0.join("dump_en.tsv"), "excluded").unwrap();
        install_bundle(&root.0, &version).unwrap();
        let dir = version.join("subtitles/native");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 10);
        assert!(dir.join("LICENSE").is_file());
        assert!(!dir.join("dump_en.tsv").exists());
        fs::write(dir.join("tr_yama.ini"), "enabled=0").unwrap();
        install_bundle(&root.0, &version).unwrap();
        assert!(Dictionary::load(&dir).unwrap().is_none());
    }

    #[test]
    fn ini_disable_and_efigs_fallback() {
        let cfg = Config::parse(
            "\u{FEFF}# comment\n[tr_yama]\nenabled = 0\nsafe_font = 0 ; full utf8\nlog = 0\n",
        );
        assert!(!cfg.enabled);
        assert!(!cfg.safe_font);
        assert!(!cfg.log_enabled);
        assert!(Config::parse("aktif=evet").enabled);
        assert_eq!(to_efigs_safe("Çöğüş ıİ ÖÜ"), "Çögüs iI ÖÜ");
        assert_eq!(joaat("adder"), 0xB779_A091);
        assert_eq!(joaat("ADDER"), 0xB779_A091);
    }

    #[test]
    fn later_corrections_win_and_english_dumps_are_ignored() {
        let dir = Fixture::new("tables");
        assert!(Dictionary::load(&dir.0).is_err());
        fs::write(dir.0.join("01_test.tsv"),
            "\u{FEFF}# header\n0x1234abcd\tYağmur şemsiye\\nSatır 2\ndeadbeef\tStart Game\tOyuna Başla\ncafebabe\tOther\t\nPAUSE_MENU\tDuraklatma Menüsü\n").unwrap();
        fs::write(
            dir.0.join("08_local.tsv"),
            "deadbeef\tYeni\\tOyun\nPAUSE_MENU\t\0\n",
        )
        .unwrap();
        fs::write(dir.0.join("DUMP_EN.tsv"), "deadbeef\tSkip\n").unwrap();
        let dictionary = Dictionary::load(&dir.0).unwrap().unwrap();
        assert_eq!(dictionary.files, 2);
        assert_eq!(dictionary.entries(), 3);
        let read = |hash| dictionary.lookup(hash).unwrap().to_str().unwrap();
        assert_eq!(read(0x1234_ABCD), "Yagmur semsiye\nSatir 2");
        assert_eq!(read(0xDEAD_BEEF), "Yeni\tOyun");
        assert_eq!(read(joaat("PAUSE_MENU")), "Duraklatma Menüsü");
        assert!(dictionary.lookup(0xCAFE_BABE).is_none());
    }

    #[test]
    fn packaged_turkish_tables_preserve_diacritics_and_rico_markup() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tr");
        let dict = Dictionary::load(&dir).unwrap().unwrap();
        assert_eq!(dict.files, 8);
        assert_eq!(dict.entries(), 572_462);
        for (hash, expected) in [
            (0xab31_96e0, "Göğüs presi"),
            (0xb9ee_bb5b, "~BLIP_STYLE_PSI_HEALTH~ Göğüs presi"),
            (0x8860_e613, "Harita"),
            (0xf359_266b, "~INPUT_AIM~ ile nişan al"),
        ] {
            assert_eq!(dict.lookup(hash).unwrap().to_str().unwrap(), expected);
        }
    }
}
