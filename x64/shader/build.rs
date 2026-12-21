use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn fnv(state: &mut [u64; 2], bytes: &[u8]) {
    for &b in bytes {
        for (i, s) in state.iter_mut().enumerate() {
            *s ^= u64::from(b) ^ (i as u64 * 0x9e);
            *s = s.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn code(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    let blank = |out: &mut Vec<u8>| {
        if out.last().is_some_and(|b| *b != b' ') {
            out.push(b' ');
        }
    };
    while i < text.len() {
        let b = text[i];
        let next = text.get(i + 1).copied();
        match b {
            b'/' if next == Some(b'/') => {
                while i < text.len() && text[i] != b'\n' {
                    i += 1;
                }
                blank(&mut out);
            }
            b'/' if next == Some(b'*') => {
                let mut depth = 1;
                i += 2;
                while i < text.len() && depth > 0 {
                    if text[i] == b'/' && text.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if text[i] == b'*' && text.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                blank(&mut out);
            }
            b'"' => {
                out.push(b);
                i += 1;
                while i < text.len() {
                    out.push(text[i]);
                    match text[i] {
                        b'\\' => {
                            if let Some(&escaped) = text.get(i + 1) {
                                out.push(escaped);
                            }
                            i += 2;
                        }
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'r' if matches!(next, Some(b'"') | Some(b'#'))
                && !out
                    .last()
                    .is_some_and(|p| p.is_ascii_alphanumeric() || *p == b'_') =>
            {
                let mut j = i + 1;
                while text.get(j) == Some(&b'#') {
                    j += 1;
                }
                if text.get(j) != Some(&b'"') {
                    out.push(b);
                    i += 1;
                    continue;
                }
                let hashes = j - (i + 1);
                let mut end = j + 1;
                loop {
                    match text.get(end) {
                        None => break,
                        Some(b'"')
                            if text[end + 1..]
                                .iter()
                                .take(hashes)
                                .filter(|c| **c == b'#')
                                .count()
                                == hashes =>
                        {
                            end += 1 + hashes;
                            break;
                        }
                        Some(_) => end += 1,
                    }
                }
                let end = end.min(text.len());
                out.extend_from_slice(&text[i..end]);
                i = end;
            }
            b'\'' => {
                let len = match (next, text.get(i + 2)) {
                    (Some(b'\\'), _) => text[i + 2..]
                        .iter()
                        .position(|c| *c == b'\'')
                        .map(|p| p + 3),
                    (Some(_), Some(b'\'')) => Some(3),
                    _ => None,
                };
                let len = len.unwrap_or(1).min(text.len() - i);
                out.extend_from_slice(&text[i..i + len]);
                i += len;
            }
            b if b.is_ascii_whitespace() => {
                blank(&mut out);
                i += 1;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

fn paths(tokens: proc_macro2::TokenStream, text: &str, ranges: &mut Vec<(std::ops::Range<usize>, usize)>) {
    for token in tokens {
        let proc_macro2::TokenTree::Group(group) = token else {
            continue;
        };
        if group.delimiter() == proc_macro2::Delimiter::Brace {
            let range = group.span().byte_range();
            let body = text[range.clone()].strip_prefix('{').unwrap().trim_start();
            if let Some(start) = body.strip_prefix("crate::dependencies::record(") {
                let (index, _) = start.split_once(");").unwrap();
                ranges.push((range, index.parse().unwrap()));
                continue;
            }
        }
        paths(group.stream(), text, ranges);
    }
}

fn feed(state: &mut [u64; 2], name: &str, bytes: &[u8]) {
    fnv(state, name.as_bytes());
    fnv(state, &(bytes.len() as u64).to_le_bytes());
    fnv(state, bytes);
}

fn main() {
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let src = root.join("src");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let mut list = Vec::new();
    files(&src, &mut list);
    list.retain(|p| {
        let rel = p.strip_prefix(&src).unwrap_or(p).to_string_lossy().replace('\\', "/");
        !rel.starts_with("harness/")
    });
    list.sort();
    let initial = [0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64];
    let mut state = initial;
    let mut common = initial;
    let mut parts = std::collections::BTreeMap::new();
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let runtime = manifest
        .split_once("\n[build-dependencies]")
        .map_or(&manifest[..], |p| p.0);
    fnv(&mut state, runtime.as_bytes());
    fnv(&mut common, manifest.as_bytes());
    for p in &list {
        let rel = p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        let mut text = std::fs::read_to_string(p).unwrap();
        if rel != "dependencies.rs" {
            let source: String = text
                .split_inclusive('\n')
                .filter(|line| {
                    line.trim() != "pub mod dependencies;"
                        && !line.trim_start().starts_with("crate::dependencies::record(")
                })
                .collect();
            feed(&mut state, &rel, &code(source.as_bytes()));
        }
        if text.contains("crate::dependencies::record(") {
            let mut ranges = Vec::new();
            paths(text.parse().unwrap(), &text, &mut ranges);
            assert_eq!(ranges.len(), text.matches("crate::dependencies::record(").count());
            for (range, index) in ranges.into_iter().rev() {
                let mut hash = initial;
                let body = &text[range.clone()];
                feed(&mut hash, &rel, &code(body.as_bytes()));
                assert!(index < 64 && parts.insert(index, hash).is_none());
                text.replace_range(range, &format!("{{record({index})}}"));
            }
        }
        feed(&mut common, &rel, &code(text.as_bytes()));
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("source_hash"), format!("{:016x}{:016x}", state[0], state[1])).unwrap();
    let parts: Vec<_> = (0..parts.len()).map(|i| parts[&i]).collect();
    std::fs::write(
        out.join("dependencies.rs"),
        format!("pub const COMMON: [u64; 2] = {common:?};\npub const PATHS: &[[u64; 2]] = &{parts:?};\n"),
    )
    .unwrap();
}
