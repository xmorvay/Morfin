#[path = "build/catalogs.rs"]
mod catalogs;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/catalogs.rs");
    let var = |name| std::path::PathBuf::from(std::env::var_os(name).unwrap());
    catalogs::write(&var("CARGO_MANIFEST_DIR").join("translations"), &var("OUT_DIR"));
    slint_build::compile_with_config(
        "ui/app.slint",
        slint_build::CompilerConfiguration::new()
            .with_style("fluent-dark".into())
            .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles),
    )
    .expect("compile the interface");
}
