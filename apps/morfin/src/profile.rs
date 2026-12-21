//! Read existing portable overrides without changing the player's files.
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
        Ok(Self(text.parse().context("Could not read config.toml")?))
    }
    pub fn value(&self, name: &str) -> Option<&str> {
        let (section, key) = name.split_once('.')?;
        let item = self.0.get(section)?.get(key)?;
        if name == "display.tree_lod_distance" {
            const RANGE: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"];
            let level = item.as_integer().or_else(|| item.as_str()?.parse().ok())?;
            return RANGE
                .get(usize::try_from(level).ok()?.checked_sub(1)?)
                .copied();
        }
        match item {
            toml::Value::Boolean(v) => Some(if *v { "true" } else { "false" }),
            toml::Value::String(s) => Some(s.as_str()),
            _ => None,
        }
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
    fn opening_never_writes_or_resets_a_profile() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join("config.toml");
        assert!(Profile::load(path.clone())?.tr_q());
        assert!(!path.exists());
        fs::write(&path, include_str!("../../../config/config.example.toml"))?;
        let profile = Profile::load(path.clone())?;
        assert_eq!(profile.value("display.tree_lod_distance"), Some("1"));
        assert!(profile.tr_q());
        let custom = "[input]\nkey_binds = 'my-keys.txt'\n[display]\ntree_lod_distance = 17\nload_ray_tracing = false\n";
        fs::write(&path, custom)?;
        let p = Profile::load(path.clone())?;
        assert!(!p.tr_q());
        assert_eq!(p.value("display.tree_lod_distance"), None);
        assert_eq!(p.value("display.load_ray_tracing"), Some("false"));
        assert_eq!(fs::read_to_string(&path)?, custom);
        fs::write(&path, "[broken")?;
        assert!(Profile::load(path).is_err());
        Ok(())
    }
}
