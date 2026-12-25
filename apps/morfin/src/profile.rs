//! Read existing portable overrides without changing the player's files.
#[path = "tree_distance.rs"]
mod tree_distance;
use anyhow::{Context, Result};
use std::{fs, path::PathBuf};
#[derive(Default)]
pub struct Profile(toml::Table);
impl Profile {
    pub fn load(path: PathBuf) -> Result<Self> {
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(Self(text.parse().context("Could not read config.toml")?))
    }
    pub fn value(&self, name: &str) -> Option<&str> {
        let (section, key) = name.split_once('.')?;
        let item = self.0.get(section)?.get(key)?;
        match item {
            toml::Value::Boolean(v) => Some(if *v { "true" } else { "false" }),
            toml::Value::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
    pub fn overlap_frames(&self) -> bool {
        self.0
            .get("display")
            .and_then(|section| section.get("frame_latency"))
            .and_then(toml::Value::as_integer)
            == Some(2)
    }

    pub fn tree_distance(&self) -> Option<f32> {
        let item = self.0.get("display")?.get("tree_lod_distance")?;
        let raw = match item {
            toml::Value::String(v) => v.clone(),
            toml::Value::Integer(v) => v.to_string(),
            toml::Value::Float(v) => v.to_string(),
            _ => return None,
        };
        tree_distance::parse(&raw)
    }

    pub fn tr_q(&self) -> bool {
        match self.0.get("input").and_then(|sec| sec.get("key_binds")) {
            None => true,
            Some(v) => v.as_str() == Some("tr-q"),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tree_distance_accepts_numbers_and_legacy_strings() {
        for (raw, expected) in [("2", 2.0), ("1.25", 1.25), ("'1.5'", 1.5)] {
            let doc = format!("[display]\ntree_lod_distance = {raw}");
            assert_eq!(
                Profile(doc.parse().unwrap()).tree_distance(),
                Some(expected)
            );
        }
    }

    #[test]
    fn opening_never_writes_or_resets_a_profile() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join("config.toml");
        assert!(Profile::load(path.clone())?.tr_q());
        assert!(!path.exists());
        fs::write(&path, include_str!("../../../config/config.example.toml"))?;
        let profile = Profile::load(path.clone())?;
        assert_eq!(profile.tree_distance(), Some(1.0));
        assert!(profile.tr_q());
        let custom = "[input]\nkey_binds = 'my-keys.txt'\n[display]\ntree_lod_distance = 17\nload_ray_tracing = false\n";
        fs::write(&path, custom)?;
        let p = Profile::load(path.clone())?;
        assert!(!p.tr_q());
        assert_eq!(p.tree_distance(), None);
        assert_eq!(p.value("display.load_ray_tracing"), Some("false"));
        assert_eq!(fs::read_to_string(&path)?, custom);
        fs::write(&path, "[broken")?;
        assert!(Profile::load(path).is_err());
        Ok(())
    }
}
