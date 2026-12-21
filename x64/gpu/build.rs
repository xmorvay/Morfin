use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

const UNDEF: u32 = 1;
const EXT_INST_IMPORT: u32 = 11;
const EXT_INST: u32 = 12;
const ENTRY_POINT: u32 = 15;
const EXECUTION_MODE: u32 = 16;
const CAPABILITY: u32 = 17;
const TYPE_VOID: u32 = 19;
const TYPE_INT: u32 = 21;
const TYPE_VECTOR: u32 = 23;
const TYPE_ARRAY: u32 = 28;
const TYPE_FORWARD_POINTER: u32 = 39;
const CONSTANT: u32 = 43;
const VECTOR_SHUFFLE: u32 = 79;
const DECORATE: u32 = 71;
const MEMBER_DECORATE: u32 = 72;
const ORIGIN_UPPER_LEFT: u32 = 7;
const LOCAL_SIZE: u32 = 17;
const OUTPUT_VERTICES: u32 = 26;
const NO_CONTRACTION: u32 = 42;
const FMA: u32 = 50;
const DENORM_FLUSH_TO_ZERO: u32 = 4460;
const SIGNED_ZERO_INF_NAN_PRESERVE: u32 = 4461;
const CAP_DENORM_FLUSH_TO_ZERO: u32 = 4465;
const CAP_SIGNED_ZERO_INF_NAN_PRESERVE: u32 = 4466;

struct FloatModes {
    anchor: u32,
    capabilities: &'static [u32],
    modes: &'static [(u32, u32)],
}

fn float_modes(stage: &str, ftz: Option<bool>) -> FloatModes {
    match (stage, ftz) {
        ("Mesh" | "Pixel", Some(true)) => FloatModes {
            anchor: if stage == "Mesh" { OUTPUT_VERTICES } else { ORIGIN_UPPER_LEFT },
            capabilities: &[CAP_DENORM_FLUSH_TO_ZERO, CAP_SIGNED_ZERO_INF_NAN_PRESERVE],
            modes: &[
                (DENORM_FLUSH_TO_ZERO, 32),
                (SIGNED_ZERO_INF_NAN_PRESERVE, 16),
                (SIGNED_ZERO_INF_NAN_PRESERVE, 32),
            ],
        },
        ("Compute", Some(true)) => FloatModes {
            anchor: LOCAL_SIZE,
            capabilities: &[CAP_SIGNED_ZERO_INF_NAN_PRESERVE, CAP_DENORM_FLUSH_TO_ZERO],
            modes: &[
                (SIGNED_ZERO_INF_NAN_PRESERVE, 32),
                (DENORM_FLUSH_TO_ZERO, 32),
            ],
        },
        ("Compute", Some(false)) => FloatModes {
            anchor: LOCAL_SIZE,
            capabilities: &[CAP_SIGNED_ZERO_INF_NAN_PRESERVE],
            modes: &[(SIGNED_ZERO_INF_NAN_PRESERVE, 32)],
        },
        ("Compute" | "Mesh", None) => FloatModes {
            anchor: if stage == "Mesh" { OUTPUT_VERTICES } else { LOCAL_SIZE },
            capabilities: &[],
            modes: &[],
        },
        _ => panic!("unsupported native float modes: {stage}, ftz={ftz:?}"),
    }
}

fn module(bytes: &[u8], modes: &FloatModes, strip_radv: bool) -> Vec<u8> {
    let (chunks, tail) = bytes.as_chunks::<4>();
    assert!(tail.is_empty());
    let words: Vec<_> = chunks.iter().copied().map(u32::from_le_bytes).collect();
    assert_eq!(words[0], 0x0723_0203);
    let mut module = words[..5].to_vec();
    let mut capabilities = BTreeSet::new();
    let mut declared = BTreeSet::new();
    let mut glsl = None;
    let mut radv = BTreeSet::new();
    let mut void = None;
    let mut uint = None;
    let mut wide = BTreeSet::new();
    let mut entry = None;
    let mut anchor = None;
    let mut annotations = None;
    let mut precise = BTreeSet::new();
    let mut fused = BTreeSet::new();
    let mut at = 5;
    while at < words.len() {
        let size = (words[at] >> 16) as usize;
        assert!(size != 0);
        let inst = &words[at..at + size];
        let args = &inst[1..];
        let op = inst[0] & 0xffff;
        at += size;
        match op {
            EXT_INST_IMPORT => {
                let import = &bytes[4 * (at - size + 2)..4 * at];
                let name = import.split(|&b| b == 0).next().unwrap();
                match name {
                    b"GLSL.std.450" => glsl = Some(args[0]),
                    b"RADV.raw_desc" | b"RADV.alu" if strip_radv => {
                        radv.insert(args[0]);
                        continue;
                    }
                    _ => {}
                }
            }
            EXT_INST if radv.contains(&args[2]) => {
                if Some(args[0]) != void {
                    module.extend([3 << 16 | UNDEF, args[0], args[1]]);
                }
                continue;
            }
            VECTOR_SHUFFLE if wide.contains(&args[0]) => {
                module.extend([3 << 16 | UNDEF, args[0], args[1]]);
                continue;
            }
            CAPABILITY => {
                capabilities.insert(args[0]);
            }
            ENTRY_POINT => assert!(entry.replace(args[1]).is_none()),
            EXECUTION_MODE if args[1] == modes.anchor => {
                assert!(anchor.replace(module.len()).is_none());
                assert_eq!(entry, Some(args[0]));
            }
            EXECUTION_MODE if args.len() == 3 => {
                declared.insert((args[1], args[2]));
            }
            TYPE_VECTOR if strip_radv && Some(args[1]) == uint && args[2] == 8 => {
                wide.insert(args[0]);
                let length = module[3];
                module[3] += 1;
                module.extend([4 << 16 | CONSTANT, args[1], length, 8]);
                module.extend([4 << 16 | TYPE_ARRAY, args[0], args[1], length]);
                continue;
            }
            DECORATE | MEMBER_DECORATE | TYPE_VOID..=TYPE_FORWARD_POINTER => {
                if op == TYPE_VOID {
                    void = Some(args[0]);
                } else if op == TYPE_INT && args[1..] == [32, 0] {
                    uint = Some(args[0]);
                }
                annotations.get_or_insert(module.len());
                if op == DECORATE && args[1] == NO_CONTRACTION {
                    precise.insert(args[0]);
                }
            }
            EXT_INST if Some(args[2]) == glsl && args[3] == FMA => {
                fused.insert(args[1]);
            }
            _ => {}
        }
        module.extend_from_slice(inst);
    }
    if !fused.is_empty() {
        let at = annotations.expect("FMA shader has no types");
        let decorations = fused
            .difference(&precise)
            .flat_map(|&id| [3 << 16 | DECORATE, id, NO_CONTRACTION]);
        module.splice(at..at, decorations);
    }
    let entry = entry.expect("missing entry point");
    let at = anchor.expect("missing stage execution mode");
    let missing = modes.modes.iter().filter(|mode| !declared.contains(*mode));
    let instructions =
        missing.flat_map(|&(mode, width)| [4 << 16 | EXECUTION_MODE, entry, mode, width]);
    module.splice(at..at, instructions);
    let missing = modes
        .capabilities
        .iter()
        .filter(|cap| !capabilities.contains(*cap));
    module.splice(5..5, missing.flat_map(|&cap| [2 << 16 | CAPABILITY, cap]));
    module.into_iter().flat_map(u32::to_le_bytes).collect()
}

fn compile(name: &str, source: &str, args: &[&str], defines: &[&str]) -> Vec<u8> {
    let dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let raw = dir.join(format!("{name}.raw.spv"));
    let status = Command::new("glslangValidator")
        .args(["-V", "--target-env", "vulkan1.3"])
        .args(args)
        .args(defines)
        .args([source, "-o"])
        .arg(&raw)
        .status()
        .expect("install glslangValidator (glslang-tools on Debian and Ubuntu, glslang on Arch and Fedora)");
    assert!(status.success(), "could not compile {source} ({name})");
    std::fs::read(raw).unwrap()
}

fn write(name: &str, bytes: &[u8], modes: &FloatModes, strip: bool) {
    let dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(dir.join(format!("{name}.spv")), module(bytes, modes, strip)).unwrap();
}

macro_rules! build {
    ($name:ident, $source:literal, $args:expr, $stage:ident;
        $($address:ident($stem:literal, $defines:expr, $wave64:expr, $push:ident) => [$(($suffix:literal, $ftz:expr $(, $strip:literal)?)),+],)+
    ) => {{
        let source = concat!("src/d3d12x/", $source);
        println!("cargo:rerun-if-changed={source}");
        $(
            let bytes = compile(concat!(stringify!($name), $stem), source, &$args, &$defines);
            $(
                let modes = float_modes(stringify!($stage), $ftz);
                write(concat!(stringify!($name), $stem, $suffix), &bytes, &modes, false);
                $(write(concat!(stringify!($name), $stem, $suffix, $strip), &bytes, &modes, true);)?
            )+
        )+
    }};
}

macro_rules! shaders {
    ($($name:ident($source:literal, $args:expr) {
        stage: $stage:ident $(($lanes:ident, $math:ident))?, $($fields:tt)*
    })*) => {
        fn main() {
            println!("cargo:rerun-if-changed=build.rs");
            println!("cargo:rerun-if-changed=src/external/e5b9.comp");
            compile("e5b9", "src/external/e5b9.comp", &[], &[]);
            println!("cargo:rerun-if-changed=src/d3d12x/radiance.comp");
            compile("radiance", "src/d3d12x/radiance.comp", &[], &[]);
            println!("cargo:rerun-if-changed=src/d3d12x/mesh_grid.comp");
            compile("mesh_grid", "src/d3d12x/mesh_grid.comp", &[], &[]);
            println!("cargo:rerun-if-changed=src/d3d12x/screen_look.comp");
            compile("screen_look", "src/d3d12x/screen_look.comp", &[], &[]);
            println!("cargo:rerun-if-changed=src/d3d12x/native/registry.rs");
            println!("cargo:rerun-if-changed=src/d3d12x/typed_buffer_gfx12.glsl");
            println!("cargo:rerun-if-changed=src/d3d12x/texture_gfx12.glsl");
            let mut modules = BTreeSet::new();
            $(
                assert!(modules.insert(stringify!($name)), "duplicate native shader: {}", stringify!($name));
                variants!($stage $(($lanes, $math))?, build, $name, $source, $args, $stage);
            )*
        }
    };
}

include!("src/d3d12x/native/registry.rs");
