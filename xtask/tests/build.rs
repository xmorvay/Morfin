#![cfg(windows)]

use std::process::Command;

#[test]
fn repair_rejects_unrelated_directories() {
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["runtimes", "--destination", env!("CARGO_MANIFEST_DIR")])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("No Morfin runtime"));
}

#[test]
fn existing_destination_is_rejected_before_compiling() {
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .env("NO_COLOR", "1")
        .args(["build", "--destination", "."])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("] [error] Choose a new output folder"));
    assert!(!log.contains("Building runtime"));
    assert!(!log.contains('\x1b'));
}

#[test]
fn stage_only_requires_built_artifacts() {
    let dest = std::env::temp_dir().join(format!("morfin-missing-{}", std::process::id()));
    let exe = dest.join("debug/xtask.exe");
    std::fs::create_dir(&dest).unwrap();
    std::fs::create_dir(dest.join("debug")).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_xtask"), &exe).unwrap();
    let output = Command::new(&exe)
        .env("NO_COLOR", "1")
        .args(["build", "--stage-only", "--destination"])
        .arg(dest.join("package"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("] [+] Packing Morfin"));
    assert!(!log.contains("[warn]"));
    assert!(log.contains("[error] Missing"));
    assert!(!dest.join("package").exists());
    std::fs::remove_file(exe).unwrap();
    std::fs::remove_dir(dest.join("debug")).unwrap();
    std::fs::remove_dir(dest).unwrap();
}
