use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    if env::var("TARGET").as_deref() != Ok("x86_64-pc-windows-msvc") {
        return;
    }
    // The generated window constructor needs more than the default 1 MB stack.
    println!("cargo:rustc-link-arg-bin=morfin_launcher=/STACK:33554432");
    println!("cargo:rerun-if-changed=../../ast/morfin.ico");
    println!("cargo:rerun-if-env-changed=WindowsSdkDir");
    println!("cargo:rerun-if-env-changed=RC");
    let sdk = env::var_os("WindowsSdkDir").map(PathBuf::from).or_else(|| {
        env::var_os("ProgramFiles(x86)").map(|root| PathBuf::from(root).join("Windows Kits/10"))
    });
    let compiler = env::var_os("RC")
        .map(PathBuf::from)
        .or_else(|| {
            fs::read_dir(sdk?.join("bin"))
                .ok()?
                .filter_map(Result::ok)
                .map(|v| v.path().join("x64/rc.exe"))
                .filter(|p| p.is_file())
                .max()
        })
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let resource = out.join("morfin.res");
    let script = out.join("morfin.rc");
    fs::write(&script, "1 ICON \"../../ast/morfin.ico\"\n").expect("write icon resource");
    match Command::new(compiler)
        .arg("/nologo")
        .arg("/fo")
        .arg(&resource)
        .arg(script)
        .status()
    {
        Ok(status) if status.success() => {
            println!(
                "cargo:rustc-link-arg-bin=morfin_launcher={}",
                resource.display()
            )
        }
        other => println!("cargo:warning=Cannot embed the Windows icon ({other:?})"),
    }
}
