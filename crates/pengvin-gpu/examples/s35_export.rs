//! Export the shipped S35 translation for an offline raw-descriptor replay.
#[allow(dead_code)]
#[path = "../src/d3d12x/shipped.rs"]
mod shipped;

use pengvin_shader::{ShaderOptions, fspx_compute_slices, translate_gfx10_to_spirv};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        return Err("usage: s35_export TITLE_DIR NATIVE_ROOTS OUT_DIR".into());
    }
    let db = shipped::Shipped::open(Path::new(&args[0]))?;
    let e = db.compute(470)?;
    let digest: String = Sha256::digest(e.code)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if e.code.len() != 18_240
        || digest != "def348b3b52b37542342643e637d3b29325a2053097cd3965ea92bf014e9b195"
    {
        return Err("compute 470 is not the expected S35 program".into());
    }
    let roots = fs::read(&args[1])?;
    let rows = roots
        .strip_prefix(b"PVROOT01")
        .ok_or("native-roots magic")?;
    let source = e.source();
    let root = rows
        .chunks_exact(37)
        .find(|r| r[..32] == source)
        .ok_or("S35 root flags missing")?;
    let flags = (root[32] != 0).then(|| u32::from_le_bytes(root[33..37].try_into().unwrap()));
    let prog = fspx_compute_slices(e.packet, e.hash, e.code, e.meta, flags)?;
    let ctx = pengvin_gpu::vk::VkContext::global()?;
    let target = ctx
        .host()
        .shader_target()
        .ok_or("host shader target unavailable")?;
    let opts = ShaderOptions {
        target,
        table_cbvs: pengvin_shader::spirv::table_cbv_resources(&prog.used).into(),
        ..ShaderOptions::from_native(&prog)
    };
    println!(
        "Device: {}\nProgram SHA256: {digest}\nRoot flags: {flags:?}\nOptions: {opts:?}",
        ctx.device_name
    );
    let compiled = translate_gfx10_to_spirv(&prog.code, &opts)?;
    if !compiled.literal_samplers.is_empty() {
        return Err("raw replay requires literal sampler specialization".into());
    }
    fs::create_dir_all(&args[2])?;
    fs::write(
        Path::new(&args[2]).join("stock.spv"),
        compiled
            .words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<_>>(),
    )?;
    fs::write(Path::new(&args[2]).join("program.bin"), &prog.code)?;
    // Use the same preparation, patched program, compute options and registry
    // selection as production. The direct translation above is only a cross-check.
    let precompile = &pengvin_gpu::d3d12x::precompile::translate_for;
    precompile(opts.target.clone());
    let mut production = Vec::new();
    let skipped = pengvin_gpu::d3d12x::precompile::translation_requests_asked(
        Path::new(&args[0]),
        &[],
        &[470],
        |named, _, translate| {
            println!("Production request: {}", named.what);
            production = translate().1;
        },
    )?;
    if !skipped.is_empty() || production.is_empty() {
        return Err(format!("production export failed: {skipped:?}").into());
    }
    let bytes: Vec<u8> = production.iter().flat_map(|w| w.to_le_bytes()).collect();
    println!(
        "Production SHA256: {:x}; equals direct stock: {}",
        Sha256::digest(&bytes),
        production == compiled.words
    );
    fs::write(Path::new(&args[2]).join("production.spv"), bytes)?;
    Ok(())
}
