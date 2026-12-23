use std::sync::LazyLock;

use morfin_shader::{
    Addresses, CompiledShader, Descriptors, HostGfx, LiteralSamplerSlot, ShaderOptions,
    ShaderStage, Target, Wave64,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Architecture {
    Rdna2,
    Rdna3,
    Rdna4,
    Nvidia,
}

impl Architecture {
    fn of(target: &Target) -> Option<Self> {
        if !target.fast_shaders {
            return None;
        }
        match (target.nvidia_shapes, target.addresses, target.descriptors) {
            (true, Addresses::Rebased, Descriptors::Indexed) => Some(Self::Nvidia),
            (false, Addresses::Identity, Descriptors::Raw) => Some(match target.gfx {
                HostGfx::Gfx10_1 => return None,
                HostGfx::Gfx10_3 => Self::Rdna2,
                HostGfx::Gfx11 => Self::Rdna3,
                HostGfx::Gfx12 => Self::Rdna4,
            }),
            _ => None,
        }
    }
}

struct Shader {
    architectures: &'static [Architecture],
    name: &'static str,
    selector: &'static [u8],
    stage: ShaderStage,
    matches: fn(&[u8], &ShaderOptions) -> bool,
    lds_dwords: u32,
    uses_raw_desc: bool,
    uses_demote: bool,
    explicit: bool,
    variants: &'static [Variant],
}

struct Pair {
    architectures: &'static [Architecture],
    producer_stage: ShaderStage,
    producer_len: usize,
    producer: &'static str,
    pixel_len: usize,
    pixel: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PushLayout {
    Plain,
    MeshRows,
    QuadMask,
}

struct Variant {
    addresses: Addresses,
    wave64: Option<Wave64>,
    push: PushLayout,
    ftz: Option<bool>,
    bytes: &'static [u8],
    validation: &'static [u8],
    samplers: &'static [LiteralSamplerSlot],
    validation_samplers: &'static [LiteralSamplerSlot],
    hash: &'static LazyLock<blake3::Hash>,
}

#[derive(Clone, Copy)]
pub(crate) struct Module {
    shader: &'static Shader,
    variant: &'static Variant,
}

impl std::fmt::Debug for Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.shader.name)
    }
}

const fn sampler_slots<const N: usize>(
    bytes: &[u8],
    bindings: [(u32, [u32; 4], bool); N],
) -> [LiteralSamplerSlot; N] {
    const OP_DECORATE: u32 = 71;
    const SPEC_ID: u32 = 1;
    const OP_TYPE_INT: u32 = 21;
    const OP_SPEC_CONSTANT: u32 = 50;
    let (words, tail) = bytes.as_chunks::<4>();
    assert!(tail.is_empty());
    let mut ids = [0; N];
    let mut slots = [LiteralSamplerSlot {
        ssharp: [0; 4],
        compare: false,
        word_offset: 0,
    }; N];
    let mut uint = 0;
    let mut found = 0;
    let mut at = 5;
    while found < N && at < words.len() {
        let head = u32::from_le_bytes(words[at]);
        let size = (head >> 16) as usize;
        assert!(size != 0);
        if size == 4 {
            let a = u32::from_le_bytes(words[at + 1]);
            let b = u32::from_le_bytes(words[at + 2]);
            let c = u32::from_le_bytes(words[at + 3]);
            match head & 0xffff {
                OP_TYPE_INT if b == 32 && c == 0 => uint = a,
                OP_DECORATE if b == SPEC_ID => {
                    let mut i = 0;
                    while i < N {
                        if c == bindings[i].0 {
                            assert!(ids[i] == 0, "duplicate sampler SpecId");
                            ids[i] = a;
                        }
                        i += 1;
                    }
                }
                OP_SPEC_CONSTANT => {
                    let mut i = 0;
                    while i < N {
                        if b == ids[i] {
                            assert!(
                                a == uint && c == 0,
                                "sampler must be a uint defaulting to zero"
                            );
                            let (_, ssharp, compare) = bindings[i];
                            slots[i] = LiteralSamplerSlot {
                                ssharp,
                                compare,
                                word_offset: at + 3,
                            };
                            found += 1;
                        }
                        i += 1;
                    }
                }
                _ => {}
            }
        }
        at += size;
    }
    assert!(found == N, "missing sampler specialization constant");
    slots
}

fn module_hash(bytes: &[u8], samplers: &[LiteralSamplerSlot]) -> blake3::Hash {
    let mut h = blake3::Hasher::new();
    h.update(bytes);
    for sampler in samplers {
        h.update(&(sampler.word_offset as u64).to_le_bytes());
        for word in sampler.ssharp {
            h.update(&word.to_le_bytes());
        }
        h.update(&[u8::from(sampler.compare)]);
    }
    h.finalize()
}

#[allow(unused_macros)]
macro_rules! modules {
    ($name:ident, $bindings:expr; $( $address:ident($stem:literal, $args:expr, $wave64:expr, $push:ident) => [$(($suffix:literal, $ftz:expr $(, $strip:literal)?)),+], )+) => {
        &[$($({
            const BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/", stringify!($name), $stem, $suffix, ".spv"));
            const VALIDATION: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/", stringify!($name), $stem, $suffix, $($strip,)? ".spv"));
            const SAMPLERS: &[LiteralSamplerSlot] = &sampler_slots(BYTES, $bindings);
            static HASH: LazyLock<blake3::Hash> = LazyLock::new(|| module_hash(BYTES, SAMPLERS));
            Variant {
                addresses: Addresses::$address,
                wave64: $wave64,
                push: PushLayout::$push,
                ftz: $ftz,
                bytes: BYTES,
                validation: VALIDATION,
                samplers: SAMPLERS,
                validation_samplers: &sampler_slots(VALIDATION, $bindings),
                hash: &HASH,
            }
        },)+)+]
    };
}

macro_rules! shaders {
    ($($name:ident($($build:tt)*) {
        stage: $stage:ident $(($lanes:ident, $math:ident))?,
        $(literal_samplers: [$($sampler:expr),* $(,)?],)?
        matches: $selector:ident::$check:ident,
        architectures: $architectures:expr,
        lds_dwords: $lds_dwords:expr,
        uses_raw_desc: $uses_raw_desc:expr,
        $(uses_demote: $uses_demote:expr,)?
        $(explicit: $explicit:expr,)?
    })*) => {
        $(mod $selector;)*
        static SHADERS: &[Shader] = &[
            $(Shader {
                name: stringify!($name),
                selector: include_bytes!(concat!(stringify!($selector), ".rs")),
                stage: ShaderStage::$stage,
                matches: $selector::$check,
                variants: variants!($stage $(($lanes, $math))?, modules, $name, [$($($sampler),*)?]),
                architectures: $architectures,
                lds_dwords: $lds_dwords,
                uses_raw_desc: $uses_raw_desc,
                uses_demote: false $(|| $uses_demote)?,
                explicit: false $(|| $explicit)?,
            },)*
        ];
    };
}

mod stage_ids;
include!("registry.rs");

pub(super) use temporal_resolve::{fix_low_gi, needs_low_gi_fix};

static PAIRS: &[Pair] = &[
    Pair {
        architectures: &[Architecture::Rdna2],
        producer_stage: ShaderStage::Mesh,
        producer_len: 4376,
        producer: "deferred_textured_alpha_clip_mesh",
        pixel_len: 4760,
        pixel: "deferred_textured_alpha_clip_pixel",
    },
    Pair {
        architectures: &[Architecture::Rdna4],
        producer_stage: ShaderStage::Mesh,
        producer_len: 4376,
        producer: "deferred_textured_alpha_clip_mesh_gfx12",
        pixel_len: 4760,
        pixel: "deferred_textured_alpha_clip_pixel_gfx12",
    },
];

fn select_shader(
    shader: &'static Shader,
    architecture: Architecture,
    code: &[u8],
    opts: &ShaderOptions,
) -> Option<Module> {
    if code.is_empty()
        || opts.entry_point != "main"
        || opts.dispatch_threads
        || opts.mesh_draws
        || opts.variants.is_some()
        || opts.harness.is_some()
        || opts.probe.is_some()
        || opts.full_buffers
        || opts.card_range.is_some()
        || opts.card_check.is_some()
    {
        return None;
    }
    let push = match (opts.stage, opts.mesh_rows, opts.target.quad_mask_word) {
        (ShaderStage::Mesh, true, _) => PushLayout::MeshRows,
        (_, true, _) => return None,
        (ShaderStage::Pixel, false, true) => PushLayout::QuadMask,
        _ => PushLayout::Plain,
    };
    if shader.stage != opts.stage
        || !shader.architectures.contains(&architecture)
        || !(shader.matches)(code, opts)
    {
        return None;
    }
    let variant = shader.variants.iter().find(|v| {
        v.addresses == opts.target.addresses
            && v.push == push
            && v.wave64
                .is_none_or(|wave| opts.wave64 && wave == opts.target.wave64)
            && v.ftz
                .is_none_or(|ftz| ftz == opts.target.declares_f32_flush())
    })?;
    Some(Module { shader, variant })
}

fn select_in(shaders: &'static [Shader], code: &[u8], opts: &ShaderOptions) -> Option<Module> {
    let architecture = Architecture::of(&opts.target)?;
    shaders
        .iter()
        .filter(|shader| !shader.explicit)
        .find_map(|shader| select_shader(shader, architecture, code, opts))
}

pub(super) fn select(code: &[u8], opts: &ShaderOptions) -> Option<Module> {
    select_in(SHADERS, code, opts)
}

pub(super) fn lighting_outputs(code: &[u8], opts: &ShaderOptions) -> Option<Module> {
    let architecture = Architecture::of(&opts.target)?;
    SHADERS.iter().filter(|shader| shader.explicit && shader.stage == ShaderStage::Compute)
        .find_map(|shader| select_shader(shader, architecture, code, opts))
}

pub(super) fn could_match_pair(
    target: &Target,
    producer_stage: ShaderStage,
    producer_len: usize,
    pixel_len: usize,
) -> bool {
    let Some(architecture) = Architecture::of(target) else {
        return false;
    };
    PAIRS.iter().any(|pair| {
        pair.architectures.contains(&architecture)
            && pair.producer_stage == producer_stage
            && pair.producer_len == producer_len
            && pair.pixel_len == pixel_len
    })
}

fn select_pair_in(
    shaders: &'static [Shader],
    pairs: &[Pair],
    producer_code: &[u8],
    producer_opts: &ShaderOptions,
    pixel_code: &[u8],
    pixel_opts: &ShaderOptions,
) -> Option<(Module, Module)> {
    let architecture = Architecture::of(&producer_opts.target)?;
    if Architecture::of(&pixel_opts.target) != Some(architecture) {
        return None;
    }
    pairs.iter().find_map(|pair| {
        if !pair.architectures.contains(&architecture)
            || pair.producer_stage != producer_opts.stage
            || pixel_opts.stage != ShaderStage::Pixel
            || pair.producer_len != producer_code.len()
            || pair.pixel_len != pixel_code.len()
        {
            return None;
        }
        let producer = shaders.iter().find(|s| s.name == pair.producer)?;
        let pixel = shaders.iter().find(|s| s.name == pair.pixel)?;
        let prod_mod = select_shader(producer, architecture, producer_code, producer_opts)?;
        let px_mod = select_shader(pixel, architecture, pixel_code, pixel_opts)?;
        Some((prod_mod, px_mod))
    })
}

pub(super) fn select_pair(
    producer_code: &[u8],
    producer_opts: &ShaderOptions,
    pixel_code: &[u8],
    pixel_opts: &ShaderOptions,
) -> Option<(Module, Module)> {
    select_pair_in(
        SHADERS,
        PAIRS,
        producer_code,
        producer_opts,
        pixel_code,
        pixel_opts,
    )
}

pub(super) fn hash() -> Option<blake3::Hash> {
    if SHADERS.is_empty() {
        return None;
    }
    let mut h = blake3::Hasher::new();
    h.update(include_bytes!("mod.rs"));
    h.update(include_bytes!("registry.rs"));
    h.update(include_bytes!("stage_ids.rs"));
    for shader in SHADERS {
        h.update(shader.name.as_bytes());
        h.update(&[0]);
        h.update(blake3::hash(shader.selector).as_bytes());
        for variant in shader.variants {
            h.update(variant.hash.as_bytes());
        }
    }
    Some(h.finalize())
}

impl Module {
    pub(super) fn hash(&self) -> blake3::Hash {
        **self.variant.hash
    }

    pub(super) fn compile(&self, opts: &ShaderOptions) -> CompiledShader {
        let strip = opts.strip_custom_ext_for_validation;
        let (bytes, samplers) = if strip {
            (self.variant.validation, self.variant.validation_samplers)
        } else {
            (self.variant.bytes, self.variant.samplers)
        };
        CompiledShader {
            stage: self.shader.stage,
            words: bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect(),
            entry_point: opts.entry_point.clone(),
            workgroup_size: opts.workgroup_size,
            lds_dwords: self.shader.lds_dwords,
            uses_raw_desc: self.shader.uses_raw_desc
                && self.variant.addresses == Addresses::Identity
                && !strip,
            uses_bvh64: false,
            uses_demote: self.shader.uses_demote || self.variant.push == PushLayout::QuadMask,
            wave64: opts.wave64,
            harness_points: Vec::new(),
            literal_samplers: samplers.to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use morfin_shader::spirv::{HashedPixelReads, MeshTopology};

    use super::*;

    fn rdna2_target() -> Target {
        Target {
            gfx: HostGfx::Gfx10_3,
            descriptors: Descriptors::Raw,
            addresses: Addresses::Identity,
            wave64: Wave64::Native,
            native_mix_f16: true,
            turns: true,
            f2i_sat: true,
            ..Target::default()
        }
    }

    fn s19_ms_opts(target: Target) -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Mesh,
            target,
            wave64: true,
            vgprs: 56,
            float_mode: 0xc0,
            user_sgpr_count: 17,
            user_sgpr_base: 0,
            lds_bytes: 512,
            workgroup_size: [128, 1, 1],
            ngg_es_verts: 128,
            mesh_max_vertices: 128,
            mesh_max_primitives: 128,
            mesh_topology: MeshTopology::Triangles,
            vs_pos_format: 4,
            vs_clip_cntl: 0,
            vs_out_config: 8,
            ps_in_control: 5,
            ps_input_cntl: vec![0, 1, 2, 3, 0x0308_0004],
            pixel_reads: HashedPixelReads(Some([0x6f, 0x6f, 0x6f, 0x27])),
            ..ShaderOptions::default()
        }
    }

    fn s19_ps_opts(target: Target) -> ShaderOptions {
        ShaderOptions {
            stage: ShaderStage::Pixel,
            target,
            wave64: true,
            vgprs: 56,
            float_mode: 0xc0,
            user_sgpr_count: 17,
            user_sgpr_base: 0,
            ps_input_addr: 0x0000_8802,
            ps_in_control: 5,
            ps_input_cntl: vec![0, 1, 2, 3, 0x0308_0004],
            ps_col_format: 0x0004_4444,
            ps_shader_mask: 0x000f_ffff,
            ps_z_format: 0,
            db_shader_control: 0x50,
            ps_baryc_cntl: 0,
            ps_output_kinds: [0; 8],
            ..ShaderOptions::default()
        }
    }

    #[test]
    fn pair_prefilter_rejects_unrelated_lengths_stages_and_architectures() {
        let rdna2 = rdna2_target();
        assert!(could_match_pair(&rdna2, ShaderStage::Mesh, 4376, 4760));
        // opaque sibling 42dc (8b014792 + 7982bf49: 4376 B + 4376 B) ruled out before shader_options.
        assert!(!could_match_pair(&rdna2, ShaderStage::Mesh, 4376, 4376));
        assert!(!could_match_pair(&rdna2, ShaderStage::Vertex, 4376, 4760));
        assert!(!could_match_pair(&rdna2, ShaderStage::Mesh, 4380, 4760));

        let rdna3 = Target {
            gfx: HostGfx::Gfx11,
            ..rdna2
        };
        assert!(!could_match_pair(&rdna3, ShaderStage::Mesh, 4376, 4760));

        let rdna4 = Target {
            gfx: HostGfx::Gfx12,
            ..rdna2
        };
        assert!(could_match_pair(&rdna4, ShaderStage::Mesh, 4376, 4760));
        assert!(!could_match_pair(&rdna4, ShaderStage::Mesh, 4376, 4376));

        let nvidia = Target {
            nvidia_shapes: true,
            addresses: Addresses::Rebased,
            descriptors: Descriptors::Indexed,
            ..rdna2
        };
        assert!(!could_match_pair(&nvidia, ShaderStage::Mesh, 4376, 4760));
    }

    #[test]
    fn pair_gating_requires_both_validated_stages_and_rejects_unmatched_partners() {
        // substitute only the program digests. keep the real pair table, compiled
        // variants, ABI checks and architecture gates for these synthetic inputs.
        fn match_synthetic_ms(code: &[u8], opts: &ShaderOptions) -> bool {
            code.len() == 4376
                && code[0] == 0x8b
                && deferred_textured_alpha_clip_mesh::supported(opts)
        }
        fn match_synthetic_ps(code: &[u8], opts: &ShaderOptions) -> bool {
            code.len() == 4760
                && code[0] == 0x65
                && deferred_textured_alpha_clip_pixel::supported(opts)
        }
        static FIXTURE: LazyLock<Vec<Shader>> = LazyLock::new(|| {
            SHADERS
                .iter()
                .map(|shader| Shader {
                    matches: match shader.name {
                        "deferred_textured_alpha_clip_mesh"
                        | "deferred_textured_alpha_clip_mesh_gfx12" => match_synthetic_ms,
                        "deferred_textured_alpha_clip_pixel"
                        | "deferred_textured_alpha_clip_pixel_gfx12" => match_synthetic_ps,
                        _ => shader.matches,
                    },
                    ..*shader
                })
                .collect()
        });
        let rdna2 = rdna2_target();
        let mut mesh = vec![0u8; 4376];
        mesh[0] = 0x8b;
        let mut pixel = vec![0u8; 4760];
        pixel[0] = 0x65;
        let select = |ms: &[u8], ms_opts: &ShaderOptions, ps: &[u8], ps_opts: &ShaderOptions| {
            select_pair_in(&FIXTURE, PAIRS, ms, ms_opts, ps, ps_opts)
        };

        for (gfx, suffix) in [(HostGfx::Gfx10_3, ""), (HostGfx::Gfx12, "_gfx12")] {
            let target = Target { gfx, ..rdna2 };
            let ms = s19_ms_opts(target);
            let ps = s19_ps_opts(target);
            let (producer, fragment) =
                select(&mesh, &ms, &pixel, &ps).expect("S19 pair with the hardware quad mask");
            assert_eq!(
                producer.shader.name,
                format!("deferred_textured_alpha_clip_mesh{suffix}")
            );
            assert_eq!(
                fragment.shader.name,
                format!("deferred_textured_alpha_clip_pixel{suffix}")
            );
            assert!(!producer.compile(&ms).uses_demote);
            assert!(fragment.compile(&ps).uses_demote);
            assert!(select_in(&FIXTURE, &mesh, &ms).is_none());
            assert!(select_in(&FIXTURE, &pixel, &ps).is_none());

            // a different producer or the opaque 42dc sibling must disable both stages.
            let mut other_mesh = mesh.clone();
            other_mesh[0] = 0x11;
            assert!(select(&other_mesh, &ms, &pixel, &ps).is_none());
            assert!(select(&[0x8b; 4380], &ms, &pixel, &ps).is_none());
            assert!(select(&mesh, &ms, &[0x79; 4376], &ps).is_none());
            assert!(select(&mesh, &ms, &[0x79; 4760], &ps).is_none());
            let mut opaque = ps.clone();
            opaque.db_shader_control = 0x10;
            assert!(select(&mesh, &ms, &pixel, &opaque).is_none());

            // neither pixel module implements masking via push word 63.
            let word = Target {
                quad_mask_word: true,
                ..target
            };
            assert!(select(&mesh, &s19_ms_opts(word), &pixel, &s19_ps_opts(word)).is_none());
        }

        for target in [
            Target {
                gfx: HostGfx::Gfx11,
                ..rdna2
            },
            Target {
                nvidia_shapes: true,
                addresses: Addresses::Rebased,
                descriptors: Descriptors::Indexed,
                ..rdna2
            },
        ] {
            assert!(select(&mesh, &s19_ms_opts(target), &pixel, &s19_ps_opts(target)).is_none());
        }
    }
}
