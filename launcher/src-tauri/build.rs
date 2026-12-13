use std::{env, fs, path::PathBuf};

include!("../../crates/morfin-gpu/src/retired_shaders.rs");

fn emit_shipped_shaders() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shaders_dir = manifest_dir.join("../../shaders/replace");
    println!("cargo:rerun-if-changed=../../crates/morfin-gpu/src/retired_shaders.rs");
    println!("cargo:rerun-if-changed={}", shaders_dir.display());

    let mut names: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&shaders_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            let shipped = match ext.to_ascii_lowercase().as_str() {
                "hlsl" => path.with_extension("dxil"),
                "views" | "interface" => path,
                _ => continue,
            };
            if let Some(name) = shipped.file_name().and_then(|n| n.to_str()) {
                names.push(name.to_ascii_lowercase());
            }
        }
    }
    names.sort();
    names.dedup();

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let mut code = String::from("pub(crate) const SHIPPED_SHADERS: &[&str] = &[\n");
    for name in &names {
        code.push_str(&format!("    {name:?},\n"));
    }
    code.push_str("];\n");
    code.push_str("pub(crate) const RELEASE_SHADERS: &[&str] = &[\n");
    for name in &names {
        if let Some((stem, _)) = name.rsplit_once('.') && !RETIRED.contains(&stem) {
            code.push_str(&format!("    {name:?},\n"));
        }
    }
    code.push_str("];\n");
    fs::write(out_dir.join("shipped_shaders.rs"), code).unwrap();
}

// Generate the launcher monogram locally so packaging needs no artwork files.
fn monogram() {
    let mut ico = vec![0u8,0,1,0,1,0,64,64,0,0,1,0,32,0];
    for word in [40u32 + 64*64*4 + 512,22,40,64,128,0x00200001,0,64*64*4,0,0,0,0] {
        ico.extend_from_slice(&word.to_le_bytes());
    }
    for y in (0i32..64).rev() {
        for x in 0i32..64 {
            let edge = x.min(63-x);
            let corner = (12-edge).max(0).pow(2)+(12-y.min(63-y)).max(0).pow(2);
            let ink = (14..50).contains(&y) && edge >= 12
                && (edge < 19 || (y-(edge-10)*5/4-14).abs() <= 5);
            ico.extend_from_slice(if corner > 144 { &[0,0,0,0] }
                else if ink { &[255,210,145,255] } else { &[31,20,15,255] });
        }
    }
    ico.extend_from_slice(&[0;512]);
    fs::create_dir_all("icons").unwrap();
    if fs::read("icons/icon.ico").ok().as_ref() != Some(&ico) {
        fs::write("icons/icon.ico", ico).unwrap();
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=MORFIN_LAUNCHER_ICON");
    if let Some(path) = env::var_os("MORFIN_LAUNCHER_ICON") {
        let path = PathBuf::from(path);
        println!("cargo:rerun-if-changed={}", path.display());
        fs::create_dir_all("icons").unwrap();
        fs::copy(path, "icons/icon.ico").expect("copy local launcher icon");
    } else {
        monogram();
    }
    println!("cargo:rerun-if-changed=icons/icon.ico");
    // Release identity checked by scripts/build-release.ps1 (see apps/morfin/build.rs).
    println!("cargo:rerun-if-env-changed=MORFIN_BUILD_ID");
    let id = env::var("MORFIN_BUILD_ID").ok().filter(|v| !v.is_empty());
    println!("cargo:rustc-env=MORFIN_BUILD_ID={}", id.as_deref().unwrap_or("dev"));
    emit_shipped_shaders();
    tauri_build::build();
}
