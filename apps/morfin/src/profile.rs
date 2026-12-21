//! Edit only the selected PengVIn keys, preserving comments and custom bindings.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use toml::Value;

#[derive(Clone, Copy)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub values: &'static [&'static str],
    pub labels: &'static [&'static str],
}

pub const ROWS: [Field; 6] = [
    Field {
        key: "display.tree_lod_distance",
        label: "Ağaç detay mesafesi",
        help: "Uzak ağaçlar daha uzun süre üç boyutlu kalır.",
        values: &["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"],
        labels: &["1×", "2×", "3×", "4×", "5×", "6×", "7×", "8×", "9×", "10×"],
    },
    Field {
        key: "display.texture_detail",
        label: "Doku çözünürlüğü",
        help: "Yarım ve çeyrek çözünürlük daha az video belleği kullanır.",
        values: &["full", "half", "quarter"],
        labels: &["Tam", "Yarım", "Çeyrek"],
    },
    Field {
        key: "display.small_objects",
        label: "Küçük nesneler",
        help: "Uzakta görünen küçük nesnelerin sayısını belirler.",
        values: &["default", "fewer", "fewest"],
        labels: &["Normal", "Az", "En az"],
    },
    Field {
        key: "display.load_ray_tracing",
        label: "Işın izleme",
        help: "Kapatırsan ışın izleme kaynakları yüklenmez.",
        values: &["true", "false"],
        labels: &["Açık", "Kapalı"],
    },
    Field {
        key: "title.turkish_subtitles",
        label: "Türkçe altyazı",
        help: "Diyaloglar ve arayüz, yerel Türkçe sözlüğü kullanır.",
        values: &["true", "false"],
        labels: &["Açık", "Kapalı"],
    },
    Field {
        key: "input.key_binds",
        label: "Klavye düzeni",
        help: "Türkçe Q profilinde tuş ipuçları eylemle eşleşir.",
        values: &["tr-q", "built-in"],
        labels: &["Türkçe Q", "RICO"],
    },
];

fn read(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

type Picks = [Option<usize>; ROWS.len()];
pub struct Profile {
    file: PathBuf,
    original: String,
    saved: Picks,
    picks: Picks,
    pub row: usize,
}

impl Profile {
    pub fn load(file: PathBuf) -> Result<Self> {
        let original = read(&file)?;
        let doc = original
            .parse::<toml_edit::DocumentMut>()
            .context("config.toml okunamadı")?;
        let picks = ROWS.map(|field| {
            let (section, key) = field.key.split_once('.').unwrap();
            let Some(item) = doc.get(section).and_then(|s| s.get(key)) else {
                return Some(0);
            };
            let text = item
                .as_str()
                .map(str::to_owned)
                .or_else(|| item.as_integer().map(|n| n.to_string()))
                .or_else(|| item.as_bool().map(|b| b.to_string()))?;
            field.values.iter().position(|&v| v == text)
        });
        Ok(Self {
            file,
            original,
            saved: picks,
            picks,
            row: 0,
        })
    }
    pub fn value(&self, key: &str) -> Option<&'static str> {
        let i = ROWS.iter().position(|r| r.key == key)?;
        self.picks[i].map(|n| ROWS[i].values[n])
    }
    pub fn changed(&self) -> bool {
        self.picks != self.saved
    }
    pub fn label(&self, i: usize) -> &'static str {
        self.picks[i].map_or("Özel", |n| ROWS[i].labels[n])
    }
    pub fn navigate(&mut self, delta: isize) {
        self.row = (self.row as isize + delta).rem_euclid(ROWS.len() as isize) as usize;
    }
    pub fn adjust(&mut self, delta: isize) {
        let i = self.row;
        // External profiles can be structured tables. Never flatten those into a built-in preset.
        if let Some(n) = self.picks[i] {
            self.picks[i] =
                Some((n as isize + delta).rem_euclid(ROWS[i].values.len() as isize) as usize);
        }
    }
    pub fn save(&mut self) -> Result<()> {
        if !self.changed() {
            return Ok(());
        }
        let folder = self.file.parent().unwrap_or(Path::new("."));
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.file.with_file_name("config.toml.lock"))?;
        lock.try_lock()?;
        ensure!(
            read(&self.file)? == self.original,
            "Ayar dosyası başka bir uygulamada değişti."
        );
        let mut doc = self.original.parse::<toml_edit::DocumentMut>()?;
        for (i, field) in ROWS.iter().enumerate() {
            if self.picks[i] == self.saved[i] {
                continue;
            }
            let raw = field.values[self.picks[i].unwrap()];
            let value = match raw {
                "true" => Value::Boolean(true),
                "false" => Value::Boolean(false),
                _ => raw
                    .parse::<i64>()
                    .map(Value::Integer)
                    .unwrap_or_else(|_| Value::String(raw.into())),
            };
            pengvin_core::config_file::set_in(&mut doc, None, field.key, Some(&value))
                .map_err(anyhow::Error::msg)?;
        }
        let text = doc.to_string();
        let mut tmp = tempfile::NamedTempFile::new_in(folder)?;
        tmp.write_all(text.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.file)?;
        self.original = text;
        self.saved = self.picks;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_profiles_and_custom_bindings() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("config.toml");
        let initial = "# User profile\n[input]\nkey_binds = 'my-keys.txt'\n[profile.a.display]\ntree_lod_distance = 7\n";
        fs::write(&path, initial)?;
        let mut editor = Profile::load(path.clone())?;
        editor.adjust(1);
        editor.navigate(-1);
        assert_eq!(editor.label(5), "Özel");
        editor.adjust(1);
        editor.save()?;
        let saved = read(&path)?;
        assert!(saved.contains(initial));
        assert!(saved.contains("tree_lod_distance = 2"));
        assert_eq!(Profile::load(path)?.label(0), "2×");
        Ok(())
    }

    #[test]
    fn every_choice_round_trips_and_opening_writes_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        let mut editor = Profile::load(path.clone())?;
        editor.save()?;
        assert!(!path.exists());
        for (i, field) in ROWS.iter().enumerate() {
            assert_eq!(field.labels.len(), field.values.len());
            editor.row = i;
            for _ in field.values {
                editor.adjust(1);
                editor.save()?;
                assert_eq!(editor.label(i), Profile::load(path.clone())?.label(i));
            }
        }
        Ok(())
    }

    #[test]
    fn inline_comments_survive_a_change() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("config.toml");
        fs::write(&file, "[display]\ntree_lod_distance = 3  # custom\n")?;
        let mut profile = Profile::load(file.clone())?;
        assert_eq!(profile.label(0), "3×");
        profile.adjust(1);
        profile.save()?;
        assert_eq!(read(&file)?, "[display]\ntree_lod_distance = 4  # custom\n");
        Ok(())
    }

    #[test]
    fn refuses_external_writes_and_malformed_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("config.toml");
        let mut p = Profile::load(file.clone())?;
        p.adjust(1);
        fs::write(&file, "[broken")?;
        assert!(p.save().is_err());
        assert_eq!(read(&file)?, "[broken");
        assert!(Profile::load(file).is_err());
        Ok(())
    }
}
