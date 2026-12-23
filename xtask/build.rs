use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(bundled)");
    if env::var_os("CARGO_FEATURE_INSTALLER").is_none() {
        return;
    }
    println!("cargo:rerun-if-env-changed=MORFIN_BUNDLE_ZIP");
    let Some(file) = env::var_os("MORFIN_BUNDLE_ZIP") else {
        // unit tests can use small in-memory archives on a clean checkout.
        return;
    };
    let zip = fs::canonicalize(file).expect("Windows release ZIP");
    let name = format!("Morfin-{}-win-x64.zip", env!("CARGO_PKG_VERSION"));
    assert_eq!(
        zip.file_name().unwrap(),
        name.as_str(),
        "unexpected release"
    );
    println!("cargo:rerun-if-changed={}", zip.display());
    println!("cargo:rustc-env=MORFIN_ZIP={}", zip.display());
    println!("cargo:rustc-cfg=bundled");

    if env::var("TARGET").as_deref() == Ok("x86_64-pc-windows-msvc") {
        println!("cargo:rerun-if-changed=../ast/morfin.ico");
        println!("cargo:rerun-if-env-changed=RC");
        let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        let (rc, res) = (dir.join("setup.rc"), dir.join("setup.res"));
        fs::write(&rc, "1 ICON \"../ast/morfin.ico\"\n").unwrap();
        let status = Command::new(env::var_os("RC").unwrap_or_else(|| "rc.exe".into()))
            .args(["/nologo", "/fo"])
            .arg(&res)
            .arg(&rc)
            .status()
            .expect("Windows SDK resource compiler");
        assert!(status.success());
        println!(
            "cargo:rustc-link-arg-bin=morfin-installer={}",
            res.display()
        );
    }
}
