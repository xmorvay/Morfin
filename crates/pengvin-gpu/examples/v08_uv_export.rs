//! Export the shipped V08-UV translation for an offline raw-descriptor replay.
#[allow(dead_code)]
#[path = "../src/d3d12x/shipped.rs"]
mod shipped;

use pengvin_shader::{ShaderOptions, fspx_compute_slices, translate_gfx10_to_spirv};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        return Err("usage: v08_uv_export TITLE_DIR NATIVE_ROOTS OUT_DIR".into());
    }
    let db = shipped::Shipped::open(Path::new(&args[0]))?;
    let e = db.compute(2082)?;
    let digest: String = Sha256::digest(e.code)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if e.code.len() != 53_184
        || digest != "b03241d4e967b890ad759cde213e043a79563fe66b4be2b4c51a8b4b8095120f"
    {
        return Err("compute 2082 is not the expected V08-UV program".into());
    }
    let roots = fs::read(&args[1])?;
    let rows = roots
        .strip_prefix(b"PVROOT01")
        .ok_or("native-roots magic")?;
    let source = e.source();
    let root = rows
        .chunks_exact(37)
        .find(|r| r[..32] == source)
        .ok_or("V08-UV root flags missing")?;
    let flags = (root[32] != 0).then(|| u32::from_le_bytes(root[33..37].try_into().unwrap()));
    let prog = fspx_compute_slices(e.packet, e.hash, e.code, e.meta, flags)?;
    let ctx = pengvin_gpu::vk::VkContext::global()?;
    if !pengvin_gpu::host_rt::probe() {
        return Err("host structural ray tracing is unavailable".into());
    }
    let target = pengvin_gpu::d3d12x::precompile::translation_target();
    if target.gfx != pengvin_shader::HostGfx::Gfx11
        || !target.gfx11_native_buffers
        || target.ray_nodes != pengvin_shader::RayNodes::Structures
    {
        return Err(format!("unexpected production target: {target:?}").into());
    }
    let opts = ShaderOptions {
        target,
        // Match backend::shader_options for this reflection program.
        rq_null_tlas_counter: Some((1 << 37) - (20 << 20)),
        rq_part_off: Some(((1 << 37) - (20 << 20) + 64, 1)),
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
    let mut disassembly = String::new();
    for inst in pengvin_shader::gfx10::decode(&prog.code)? {
        disassembly.push_str(&format!("{:05x} {} {:?}\n", inst.offset,
            inst.name().unwrap_or("unknown"), inst.fields(prog.wave64)));
    }
    fs::write(Path::new(&args[2]).join("program-isa.txt"), disassembly)?;

    // Use the same preparation, patched program, compute options and registry
    // selection as production. The direct translation above is only a cross-check.
    let mut production = Vec::new();
    let skipped = pengvin_gpu::d3d12x::precompile::translation_requests_asked(
        Path::new(&args[0]),
        &[],
        &[2082],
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
    // Diagnostic only: observe the stock program's first scaled SNORM UV pair.
    // The connected replay reserves this unused arena region for the probe ring.
    use pengvin_shader::spirv::{ComputeProbe, Probe, ProbeGroup, ProbeReg};
    let probe_opts = ShaderOptions {
        probe: Some(Probe::Compute(ComputeProbe {
            ring: 0x40600000,
            after: 0x14a8,
            group: ProbeGroup::X(4),
            regs: [
                Some(ProbeReg::Scalar(68)), Some(ProbeReg::Scalar(69)),
                Some(ProbeReg::Scalar(70)), Some(ProbeReg::Scalar(71)),
                Some(ProbeReg::Vector(60)), Some(ProbeReg::Vector(61)),
                Some(ProbeReg::Vector(55)), Some(ProbeReg::Scalar(126)),
                None, None, None, None,
            ],
        })),
        ..opts.clone()
    };
    let mut diagnostics = vec![("stock-uv-probe.spv", probe_opts)];
    for (name, after, regs) in [
        ("stock-near-uv-probe.spv", 0x7744, [
            Some(ProbeReg::Scalar(76)), Some(ProbeReg::Scalar(77)),
            Some(ProbeReg::Scalar(78)), Some(ProbeReg::Scalar(79)),
            Some(ProbeReg::Vector(62)), Some(ProbeReg::Vector(63)),
            Some(ProbeReg::Vector(43)), Some(ProbeReg::Scalar(126)),
            None, None, None, None,
        ]),
        ("stock-near-alpha-probe.spv", 0x7960, [
            Some(ProbeReg::Vector(65)), Some(ProbeReg::Scalar(106)),
            Some(ProbeReg::Scalar(126)), Some(ProbeReg::Vector(43)),
            Some(ProbeReg::Vector(52)), None, None, None, None, None, None, None,
        ]),
        ("stock-coord-probe.spv", 0x1598, [
            Some(ProbeReg::Vector(60)), Some(ProbeReg::Vector(61)),
            Some(ProbeReg::Scalar(126)), None, None, None, None, None, None, None, None, None,
        ]),
        ("stock-alpha-probe.spv", 0x16c0, [
            Some(ProbeReg::Vector(60)), Some(ProbeReg::Scalar(52)),
            Some(ProbeReg::Scalar(126)), Some(ProbeReg::Vector(53)),
            None, None, None, None, None, None, None, None,
        ]),
    ] {
        diagnostics.push((name, ShaderOptions {
            probe: Some(Probe::Compute(ComputeProbe {
                ring: 0x40600000, after, group: ProbeGroup::X(4), regs,
            })),
            ..opts.clone()
        }));
    }
    for (name, diagnostic) in diagnostics {
        let probed = translate_gfx10_to_spirv(&prog.code, &diagnostic)?;
        fs::write(Path::new(&args[2]).join(name),
            probed.words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>())?;
    }
    Ok(())
}
