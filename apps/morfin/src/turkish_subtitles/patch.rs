//! Configuration (`tr_yama.ini`), static offline `.tsv` dictionary loader,
//! Jenkins one-at-a-time (`joaat`) label hashing, and EFIGS safe-font mapping.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Config {
    pub enabled: bool,
    pub safe_font: bool,
    pub dump_en: bool,
    pub dump_banks: bool,
    pub log_enabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            safe_font: true,
            dump_en: false,
            dump_banks: false,
            log_enabled: true,
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw in text.lines() {
            let line = raw.trim().trim_start_matches('\u{FEFF}');
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.split(['#', ';']).next().unwrap_or("").trim().to_ascii_lowercase();
            let b = matches!(val.as_str(), "1" | "true" | "yes" | "on" | "evet" | "acik");
            match key.as_str() {
                "enabled" | "aktif" => cfg.enabled = b,
                "safe_font" | "guvenli_font" => cfg.safe_font = b,
                "dump_en" => cfg.dump_en = b,
                "dump_banks" | "banka_dokumu" => cfg.dump_banks = b,
                "log" | "log_enabled" => cfg.log_enabled = b,
                _ => {}
            }
        }
        cfg
    }

    pub fn load_or_default(dir: &Path) -> Self {
        let path = dir.join("tr_yama.ini");
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }
}

/// RAGE Jenkins one-at-a-time hash (ASCII lowercased), matching GTA label hashing.
pub fn joaat(key: &str) -> u32 {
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
pub fn parse_hash_or_label(raw: &str) -> Option<u32> {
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
pub fn to_efigs_safe(s: &str) -> String {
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

pub fn escape_tsv(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\r', "")
        .replace('\n', "\\n")
}

pub fn unescape_tsv(s: &str) -> String {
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

/// Loads a single `.tsv` translation file into `out`.
///
/// Supported row formats:
/// - `HASH \t TURKISH` (2 columns)
/// - `HASH \t ENGLISH \t TURKISH` (3 columns; empty 3rd column is skipped)
pub fn load_tsv_str(text: &str, safe_font: bool, out: &mut HashMap<u32, CString>) -> usize {
    let mut count = 0usize;
    for raw in text.lines() {
        let line = raw.trim_start_matches('\u{FEFF}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        let (key_col, tr_col) = match cols.as_slice() {
            [k, tr] => (*k, *tr),
            [k, _en, tr, ..] => (*k, *tr),
            _ => continue,
        };
        let tr_trimmed = tr_col.trim_end_matches('\r');
        if tr_trimmed.is_empty() {
            continue;
        }
        let Some(hash) = parse_hash_or_label(key_col) else {
            continue;
        };
        let mut tr = unescape_tsv(tr_trimmed);
        if safe_font {
            tr = to_efigs_safe(&tr);
        }
        // Strip embedded NULs if any so CString creation never fails.
        if tr.contains('\0') {
            tr = tr.replace('\0', "");
        }
        if let Ok(cstr) = CString::new(tr) {
            out.insert(hash, cstr);
            count += 1;
        }
    }
    count
}

/// Loads every `.tsv` file inside `dir` (sorted deterministically by filename) into a single
/// contiguous null-terminated UTF-8 byte arena (`bytes`) plus a `hash -> byte_offset` map.
/// Avoids per-entry heap allocations when scaling to 500k+ game strings.
pub fn load_all_tsv_arena(dir: &Path, safe_font: bool) -> (Vec<u8>, HashMap<u32, u32>, usize) {
    let mut bytes: Vec<u8> = Vec::new();
    let mut offsets: HashMap<u32, u32> = HashMap::new();
    let mut files: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
                    && !p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("dump_en.tsv"))
            })
            .collect(),
        Err(_) => return (bytes, offsets, 0),
    };
    files.sort();
    let total_size: u64 = files.iter().filter_map(|p| fs::metadata(p).ok().map(|m| m.len())).sum();
    bytes.reserve((total_size as usize).min(64 * 1024 * 1024));
    offsets.reserve((total_size as usize / 48).min(700_000));

    let mut loaded_files = 0usize;
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut added = 0usize;
        for raw in text.lines() {
            let line = raw.trim_start_matches('\u{FEFF}');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut cols = line.split('\t');
            let Some(k) = cols.next() else { continue };
            let Some(c2) = cols.next() else { continue };
            let tr_col = match cols.next() {
                Some(c3) => c3,
                None => c2,
            };
            let tr_trimmed = tr_col.trim_end_matches('\r');
            if tr_trimmed.is_empty() {
                continue;
            }
            let Some(hash) = parse_hash_or_label(k) else {
                continue;
            };
            let mut tr = unescape_tsv(tr_trimmed);
            if safe_font {
                tr = to_efigs_safe(&tr);
            }
            if tr.contains('\0') {
                tr = tr.replace('\0', "");
            }
            let Ok(off) = u32::try_from(bytes.len()) else {
                break;
            };
            bytes.extend_from_slice(tr.as_bytes());
            bytes.push(0);
            offsets.insert(hash, off);
            added += 1;
        }
        if added > 0 {
            loaded_files += 1;
        }
    }
    bytes.shrink_to_fit();
    (bytes, offsets, loaded_files)
}

/// Loads every `.tsv` file inside `dir` (sorted deterministically by filename),
/// skipping `dump_en.tsv` so raw English dumps are never applied as translations.
#[allow(dead_code)]
pub fn load_all_tsv(dir: &Path, safe_font: bool) -> (HashMap<u32, CString>, usize) {
    let mut map = HashMap::new();
    let mut files: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
                    && !p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("dump_en.tsv"))
            })
            .collect(),
        Err(_) => return (map, 0),
    };
    files.sort();
    let mut loaded_files = 0usize;
    for path in files {
        if let Ok(text) = fs::read_to_string(&path) {
            let added = load_tsv_str(&text, safe_font, &mut map);
            if added > 0 {
                loaded_files += 1;
            }
        }
    }
    (map, loaded_files)
}

pub fn append_log(dir: &Path, enabled: bool, msg: &str) {
    if !enabled {
        return;
    }
    let _ = fs::create_dir_all(dir);
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("tr_yama.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ini_flags() {
        let cfg = Config::parse(
            "\u{FEFF}# comment\n[tr_yama]\nenabled = 1\nsafe_font = 0 ; full utf8\ndump_banks = true\n",
        );
        assert!(cfg.enabled);
        assert!(!cfg.safe_font);
        assert!(cfg.dump_banks);
        assert!(!cfg.dump_en);
    }

    #[test]
    fn loads_two_and_three_column_tsv_and_applies_efigs_safe() {
        let data = "\u{FEFF}# header\n\
            0x1234abcd\tYağmur şemsiye\\nSatır 2\n\
            deadbeef\tStart Game\tOyuna Başla\n\
            cafebabe\tUntranslated line\t\n\
            PAUSE_MENU\tDuraklatma Menüsü\n";
        let mut map = HashMap::new();
        let n = load_tsv_str(data, true, &mut map);
        assert_eq!(n, 3);
        assert_eq!(
            map.get(&0x1234_ABCD).unwrap().to_str().unwrap(),
            "Yagmur semsiye\nSatir 2"
        );
        assert_eq!(
            map.get(&0xDEAD_BEEF).unwrap().to_str().unwrap(),
            "Oyuna Basla"
        );
        assert!(!map.contains_key(&0xCAFE_BABE));
        assert_eq!(
            map.get(&joaat("PAUSE_MENU")).unwrap().to_str().unwrap(),
            "Duraklatma Menüsü"
        );
    }

    #[test]
    fn efigs_safe_keeps_c_o_u_and_maps_missing_turkish_letters() {
        assert_eq!(
            to_efigs_safe("Çöğüş ıİ ÖÜ"),
            "Çögüs iI ÖÜ"
        );
    }

    #[test]
    fn joaat_matches_standard_rage_hash() {
        // Known standard RAGE joaat test vector: joaat("adder") == 0xB779A091.
        assert_eq!(joaat("adder"), 0xB779_A091);
        assert_eq!(joaat("ADDER"), 0xB779_A091);
    }

    #[test]
    fn arena_loader_packs_nul_terminated_strings() {
        let dir = std::env::temp_dir().join("gta6_tr_yama_arena_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("01_test.tsv"),
            "\u{FEFF}01020304\tŞehirde yağmur\n05060708\tHello\tMerhaba dünya\n",
        )
        .unwrap();
        let (bytes, offsets, files) = load_all_tsv_arena(&dir, true);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(files, 1);
        assert_eq!(offsets.len(), 2);
        let read_cstr = |h: u32| -> String {
            let off = offsets[&h] as usize;
            let end = bytes[off..].iter().position(|&b| b == 0).unwrap();
            String::from_utf8(bytes[off..off + end].to_vec()).unwrap()
        };
        assert_eq!(read_cstr(0x0102_0304), "Sehirde yagmur");
        assert_eq!(read_cstr(0x0506_0708), "Merhaba dünya");
    }

    #[test]
    #[ignore = "requires the packaged subtitles/native directory outside the source checkout"]
    fn loads_packaged_turkish_tables() {
        let dir = std::env::var_os("MORFIN_NATIVE_SUBTITLES").map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../subtitles/native"));
        let (bytes, offsets, files) = load_all_tsv_arena(&dir, false);
        assert_eq!(files, 8);
        assert_eq!(offsets.len(), 572_462);
        for (hash, expected) in [
            (0xab31_96e0, "Göğüs presi"),
            (0xb9ee_bb5b, "~BLIP_STYLE_PSI_HEALTH~ Göğüs presi"),
            (0x8860_e613, "Harita"),
            (0xf359_266b, "~INPUT_AIM~ ile nişan al"),
            (0x267b_98c1, "~o~Lucia~s~'yı takip et"),
        ] {
            let start = offsets[&hash] as usize;
            let value = std::ffi::CStr::from_bytes_until_nul(&bytes[start..]).unwrap();
            assert_eq!(value.to_str().unwrap(), expected);
        }
    }
}


/// Keep unknown actions, script metadata and surrounding game markup intact.
pub fn action_legend(text: &str, mut lookup: impl FnMut(&str) -> Option<String>) -> Option<CString> {
    let mut out = String::new();
    let mut rest = text;
    let mut changed = false;
    while let Some(start) = rest.find("~INPUT") {
        let Some(end) = rest[start + 1..].find('~').map(|n| start + 1 + n) else { break };
        let raw = &rest[start + 1..end];
        let token = raw.strip_suffix("|UrgentPulse").unwrap_or(raw);
        if !token.contains(['|', ',']) && let Some(key) = lookup(token) {
            out.push_str(&rest[..start]);
            out.push('[');
            out.push_str(&key);
            out.push(']');
            changed = true;
        } else {
            out.push_str(&rest[..=end]);
        }
        rest = &rest[end + 1..];
    }
    if !changed { return None; }
    out.push_str(rest);
    CString::new(out).ok()
}

#[test]
fn action_markup_preserves_unresolved_and_script_tokens() {
    let source = "~b~İn ~INPUT_ENTER~~b~ ~INPUT_UNKNOWN~ ~INPUT_SPECIAL_ABILITY|UrgentPulse~ ~INPUT_ENTER|PromptId=2~ ~INPUT";
    let result = action_legend(source, |name| match name {
        "INPUT_ENTER" => Some("F".into()),
        "INPUT_SPECIAL_ABILITY" => Some("Caps Lock".into()),
        _ => None,
    }).unwrap();
    assert_eq!(result.to_str().unwrap(), "~b~İn [F]~b~ ~INPUT_UNKNOWN~ [Caps Lock] ~INPUT_ENTER|PromptId=2~ ~INPUT");
    assert!(action_legend(source, |_| None).is_none());
    assert!(action_legend("Diyalog", |_| unreachable!()).is_none());
}
