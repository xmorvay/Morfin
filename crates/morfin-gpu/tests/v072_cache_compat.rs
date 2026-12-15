//! Release/compat guards for the cache formats and pipeline keys introduced in
//! v0.7.2 and kept by later releases. Run after building the app; set
//! MORFIN_SHADER_REPLACE_DIR to check a staged shader-replace folder.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

include!("../src/retired_shaders.rs");
include!("../../morfin-shader/inputs.rs");

const SHADER: &str = include_str!("../src/shader_cache.rs");
const MANIFEST: &str = include_str!("../src/pipeline/manifest.rs");
const BLOBS: &str = include_str!("../src/pipeline/blobs.rs");
const CREATED: &str = include_str!("../src/pipeline/created.rs");
const SAMPLERS: &str = include_str!("../src/pipeline/samplers.rs");
const MAKE: &str = include_str!("../src/pipeline/make.rs");
const HOST: &str = include_str!("../src/pipeline/host.rs");

fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
}

#[test]
fn disk_formats() {
    for (source, declaration) in [
        (SHADER, r#"const MAGIC: &[u8; 4] = b"VSH5";"#),
        (SHADER, "CacheKey::for_version(id, 2, &input)"),
        (
            MANIFEST,
            r#"const FILE_PREFIX: &str = "warm-manifest-v2-";"#,
        ),
        (MANIFEST, r#"const MAGIC: &[u8; 8] = b"VICMAN02";"#),
        (MANIFEST, r#"const VERSION: &[u8] = b"warm-manifest-v2";"#),
        (MANIFEST, "const IDENTITY: usize = 32;"),
        (MANIFEST, "const HEADER: usize = MAGIC.len() + IDENTITY;"),
        (MANIFEST, "const RECORD: usize = 32;"),
        (BLOBS, r#"const TAG: &[u8; 8] = b"VICBLOB1";"#),
        (BLOBS, "const HEADER: usize = 8 + 8 + 16;"),
        (CREATED, r#"const TAG: &[u8; 8] = b"VICPSOS1";"#),
        (CREATED, r#"const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";"#),
        (
            CREATED,
            r#"const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];"#,
        ),
        (SAMPLERS, "const GENERATION: u32 = 1;"),
        (
            HOST,
            "Version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,",
        ),
    ] {
        let squash = |text: &str| {
            text.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("[ ", "[")
                .replace(", ]", "]")
                .replace(",]", "]")
        };
        assert!(
            squash(source).contains(&squash(declaration)),
            "changed v0.7.2 declaration: {declaration}"
        );
    }
    let key = morfin_pipeline::CacheKey::for_version("shader.dxil", 2, b"v072");
    assert_eq!(
        key.to_hex(),
        "0c0ea0fe3bb6cd93cb1ae92edfbc83b044a9e31106b0912894c3b327ae465a83"
    );
}

fn pin(label: &str, inputs: impl IntoIterator<Item = impl AsRef<str>>, expected: &str) {
    let mut hash = blake3::Hasher::new();
    for input in inputs {
        let text = input.as_ref().replace("\r\n", "\n");
        hash.update(&(text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
    }
    let actual = hash.finalize().to_hex();
    assert_eq!(actual.as_str(), expected, "{label} changed");
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            paths.extend(files(&entry.path()));
        } else {
            paths.push(entry.path());
        }
    }
    paths.sort();
    paths
}

#[test]
fn translation_inputs() {
    let src = repo().join("crates/morfin-shader/src");
    let sources = SOURCES
        .iter()
        .map(|name| fs::read_to_string(src.join(name)).unwrap_or_else(|e| panic!("{name}: {e}")));
    pin(
        "translator",
        sources.chain([SHADER.to_owned()]),
        "7b9c3883d1904c91afeafc7404342fb29b1fed630aa48d3849f4d4cb3bf4973f",
    );
    let src = repo().join("crates/morfin-shader/src/emit");
    let rules = files(&src.join("by_hash"))
        .into_iter()
        .filter(|path| {
            path.extension().is_some_and(|e| e == "rs")
                && !path.ends_with("reflection_tests.rs")
                && !path.ends_with("sun_tile_tests.rs")
        })
        .chain([src.join("sites/table.rs")])
        .map(|path| fs::read_to_string(path).unwrap());
    pin(
        "per-program rules",
        rules,
        "c76d794a4bcc5748c117984dbf001f5ad7837230416250dcdb652e3770c15502",
    );
}

fn section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let from = source
        .find(start)
        .unwrap_or_else(|| panic!("missing {start}"));
    source[from..]
        .split_once(end)
        .unwrap_or_else(|| panic!("missing {end} after {start}"))
        .0
        .trim_end_matches('\r')
}

#[test]
fn pipeline_keys() {
    pin(
        "warm identity",
        [
            section(MANIFEST, "impl Parts {", "fn exe_hash()"),
            section(
                include_str!("../src/shader_replace.rs"),
                "pub(crate) fn identity()",
                "fn folder()",
            ),
        ],
        "86db68596347460bbd67b0dd6198fe070841e839bfb642366f462995174b9f02",
    );
    pin(
        "pipeline keys",
        [
            section(MAKE, "pub(crate) fn key_of", "\n}"),
            section(MAKE, "fn quad_key(", "\n}"),
            section(BLOBS, "pub(crate) fn name(", "\n}"),
            section(BLOBS, "fn path_of(", "\n}"),
            section(CREATED, "const FILE:", "const STAGES:").trim(),
            section(HOST, "pub(crate) fn describe(", "#[cfg(test)]"),
        ],
        "f6568025bba9bd825d9fb91d04dea7c03cc2ed7cf836b56e6b8a6ea3fe571e90",
    );
    pin(
        "root signature and blob inputs",
        [
            section(HOST, "const RECTANGLES:", "pub(crate) struct Stage"),
            section(HOST, "pub(crate) fn table_srv_range_flags(", "\n}"),
            section(HOST, "fn build(", "let make = |desc:"),
            section(HOST, "fn code_bytes", "\n#[cfg(test)]"),
        ],
        "b7348de3ea4f6c62f4997987ed15b475ece948072b65614e55299c1c18fc149d",
    );
    pin(
        "static sampler encoding",
        [section(SAMPLERS, "type Words =", "\n#[cfg(test)]")],
        "b9254f81992f0d8236f89df005af1c9c2e1f0466df23f212e6facc11014c2d98",
    );
    pin(
        "pipeline blob directory and payload",
        [
            section(
                BLOBS,
                "pub fn use_pipeline_cache(",
                "pub(crate) fn save_created(",
            ),
            section(BLOBS, "const TAG:", "fn hex_pair("),
        ],
        "5fd62137430a8b0d9804e5d61106493350da9db0e39b9e329d18a59fd6d8c074",
    );
}

#[test]
fn replacement_inputs() {
    let dir = repo().join("shaders/replace");
    let sources = files(&dir)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|e| e != "md"))
        .flat_map(|path| {
            [
                path.strip_prefix(&dir)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/"),
                fs::read_to_string(path).unwrap(),
            ]
        });
    let build = include_str!("../../../apps/morfin/build.rs");
    pin(
        "replacement sources and compiler options",
        sources.chain([
            section(build, "const STAGES:", "fn modified(").to_owned(),
            section(build, "fn compile(", "fn stage_replacements(").to_owned(),
            section(build, "fn replacements()", "compile_pending(jobs,").to_owned(),
        ]),
        "cca57e72713f3b088920a1b43e8cc7f90baad40149da2b78bae7bfca7f92a2cc",
    );
}

#[test]
fn shipped_replacements() {
    let package = std::env::var_os("MORFIN_SHADER_REPLACE_DIR");
    let dir = package
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("target/shader-replace"));
    assert!(
        dir.is_dir(),
        "missing {}: build morfin first or set MORFIN_SHADER_REPLACE_DIR to a staged shader-replace folder",
        dir.display()
    );
    let allowed = [
        "dxil",
        "views",
        "interface",
        "cbvs",
        "srvs",
        "tsrvs",
        "tuavs",
    ];
    let mut names: BTreeMap<String, u64> = BTreeMap::new();
    for path in files(&dir) {
        let name = path
            .strip_prefix(&dir)
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let Some((stem, ext)) = name.rsplit_once('.') else {
            continue;
        };
        if !allowed.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        if package.is_none() && RETIRED.contains(&stem) {
            continue;
        }
        assert_eq!(
            name,
            name.to_ascii_lowercase(),
            "uppercase replacement: {name}"
        );
        let len = fs::metadata(&path).unwrap().len();
        assert!(len > 0, "empty replacement: {name}");
        names.insert(name, len);
    }
    assert!(
        names.len() > 100,
        "unexpectedly small shader pack: {}",
        names.len()
    );
    for name in names.keys() {
        let (stem, ext) = name.rsplit_once('.').unwrap();
        if ext != "dxil" {
            assert!(
                names.contains_key(&format!("{stem}.dxil")),
                "orphan sidecar: {name}"
            );
        }
    }
}
