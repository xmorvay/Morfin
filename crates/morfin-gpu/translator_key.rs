//! Build the static part of the shader cache key without shipping source text.
use std::path::Path;

#[path = "../morfin-shader/inputs.rs"]
mod inputs;

pub fn write(out: &Path) {
    let mut hash = blake3::Hasher::new();
    println!("cargo:rerun-if-changed=../morfin-shader/inputs.rs");
    println!("cargo:rerun-if-changed=translator_key.rs");
    let root = Path::new("../morfin-shader/src");
    for path in inputs::SOURCES
        .iter()
        .map(|name| root.join(name))
        .chain([Path::new("src/shader_cache.rs").to_owned()])
    {
        println!("cargo:rerun-if-changed={}", path.display());
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        hash_source_normalized(&mut hash, &source);
    }
    std::fs::write(out.join("translator.blake3"), hash.finalize().as_bytes())
        .expect("write shader translator digest");
}

/// Feeds a Rust source file into `hash` with comments (`//...`, `/*...*/`) and
/// inconsequential whitespace stripped so comment-only edits never invalidate
/// the translated shader cache.
fn hash_source_normalized(hash: &mut blake3::Hasher, source: &str) {
    let bytes = source.as_bytes();
    let mut norm = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_str = false;
    let mut in_char = false;
    let mut block_depth = 0usize;
    let mut last_ws = true;
    while i < bytes.len() {
        let b = bytes[i];
        if block_depth > 0 {
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
                if block_depth == 0 && !last_ws {
                    norm.push(b' ');
                    last_ws = true;
                }
            } else {
                i += 1;
            }
            continue;
        }
        if in_str {
            norm.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                norm.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            last_ws = false;
            i += 1;
            continue;
        }
        if in_char {
            norm.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                norm.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == b'\'' {
                in_char = false;
            }
            last_ws = false;
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        if b.is_ascii_whitespace() {
            if !last_ws {
                norm.push(b' ');
                last_ws = true;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == b'\''
            && i + 2 < bytes.len()
            && (bytes[i + 1] == b'\\' || bytes[i + 2] == b'\'')
        {
            in_char = true;
        }
        norm.push(b);
        last_ws = false;
        i += 1;
    }
    while norm.last() == Some(&b' ') {
        norm.pop();
    }
    hash.update(&(norm.len() as u64).to_le_bytes());
    hash.update(&norm);
}
