//! update untouched TR-Q defaults when the installed package changes.
use anyhow::Result;
use std::{collections::HashMap, fs, io::Write, path::Path};

fn entry(line: &str) -> Option<(String, &str)> {
    let content = line.trim_start_matches('\u{feff}').split('#').next()?;
    let (name, value) = content.split_once('=')?;
    let name = name.trim();
    (!name.is_empty()).then(|| (name.to_ascii_lowercase(), value.trim()))
}

fn updated(current: &str, previous: &str, package: &str) -> String {
    // the host accepts duplicate controls. never collapse a user-defined
    // multi-line mapping into a single stock action.
    let mut counts = HashMap::new();
    for (name, _) in current.lines().filter_map(entry) {
        *counts.entry(name).or_insert(0usize) += 1;
    }
    let old: HashMap<_, _> = previous.lines().filter_map(entry).collect();
    let new: HashMap<_, _> = package.lines().filter_map(entry).collect();
    let mut result = String::new();
    for line in current.split_inclusive('\n') {
        if let Some((name, value)) = entry(line)
            && counts[&name] == 1
            && old.get(&name) == Some(&value)
            && let Some(&next) = new.get(&name)
            && next != value
            && !value.is_empty()
        {
            let (key, rest) = line.split_once('=').expect("parsed binding");
            let from = key.len() + 1 + rest.len() - rest.trim_start().len();
            result.push_str(&line[..from]);
            result.push_str(next);
            result.push_str(&line[from + value.len()..]);
        } else {
            result.push_str(line);
        }
    }
    let eol = if current.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    for line in package.lines() {
        if let Some((name, _)) = entry(line)
            && !counts.contains_key(&name)
            && !old.contains_key(&name)
        {
            if !result.is_empty() && !result.ends_with('\n') {
                result.push_str(eol);
            }
            result.push_str(line);
            result.push_str(eol);
        }
    }
    result
}

fn replace(path: &Path, text: &str) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(text.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

pub fn sync(source: &Path, file: &Path) -> Result<()> {
    let package = fs::read_to_string(source)?;
    let baseline = file.with_extension("defaults.ini");
    let current = file
        .try_exists()?
        .then(|| fs::read_to_string(file))
        .transpose()?;
    let old = baseline
        .try_exists()?
        .then(|| fs::read_to_string(&baseline))
        .transpose()?;
    if current.is_some() && old.as_ref() == Some(&package) {
        return Ok(());
    }
    let next = match &current {
        Some(c) => updated(c, old.as_deref().unwrap_or_default(), &package),
        None => package.clone(),
    };
    if current.as_ref() != Some(&next) {
        replace(file, &next)?;
    }
    if old.as_ref() != Some(&package) {
        replace(&baseline, &package)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_custom_keys_and_comments_and_appends_only_new_defaults() {
        let current = "\u{feff}A = Space # jump\r\nB=Z\r\nX=R\r\nX=T";
        let old = "A=Space\nB=Ctrl\nX=R\nRemoved=F\n";
        let new = "A=Enter\nB=Backspace\nX=U\nRemoved=F\nY=G\n";
        assert_eq!(
            updated(current, old, new),
            "\u{feff}A = Enter # jump\r\nB=Z\r\nX=R\r\nX=T\r\nY=G\r\n"
        );
    }
    #[test]
    fn preserves_unknown_profile_and_refreshes_each_package() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("bindings.ini");
        let package = dir.path().join("package.ini");
        fs::write(&path, "a=Y\n")?;
        fs::write(&package, "A=Space\nB=Ctrl\n")?;
        sync(&package, &path)?;
        assert_eq!(fs::read_to_string(&path)?, "a=Y\nB=Ctrl\n");
        fs::write(&package, "A=Enter\nB=Esc\n")?;
        sync(&package, &path)?;
        sync(&package, &path)?;
        assert_eq!(fs::read_to_string(&path)?, "a=Y\nB=Esc\n");
        Ok(())
    }
}
