//! Read-only preflight of the graphics pipelines actually used by the title.
//! Reuse the reference cache reader, including its input-layout and key logic.
use super::{blobs, created, make};
use morfin_vk::vk::{VkContext, world::InputElement};
use std::{
    collections::{BTreeMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use morfin_vk::fixed::*;
use morfin_vk::vk::{ffi::VkPipelineColorBlendAttachmentState, world_pipeline::FixedState};

pub(crate) fn with_key(this: super::This, visit: impl FnOnce(&str)) {
    if !this.is_null() {
        let p = super::pipeline(this);
        if p.host.graphics.is_some() {
            visit(p.host.key());
        }
    }
}

/// Identification only. Do not copy containers or translate a program when
/// enumerating mesh pipeline variants in an opt-in test.
pub(crate) fn stage_hashes(this: super::This) -> Option<(String, String)> {
    if this.is_null() {
        return None;
    }
    let p = super::pipeline(this);
    let hash = |stage| {
        p.shaders
            .iter()
            .find(|s| s.stage == stage)
            .map(|s| s.hash.clone())
    };
    Some((hash("mesh")?, hash("pixel")?))
}

pub(crate) fn describe(this: super::This) -> Option<String> {
    if this.is_null() {
        return None;
    }
    let p = super::pipeline(this);
    let g = p.host.graphics.as_ref()?;
    let mut info = format!(
        "inputs={} colors={:?} depth={} samples={}",
        g.inputs.len(),
        g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize]
            .iter()
            .map(|f| f.0)
            .collect::<Vec<_>>(),
        g.depth_format.0,
        g.samples.Count
    );
    for shader in &p.shaders {
        let req = morfin_vk::vk::world::requirements(&shader.container, shader.stage).ok()?;
        info.push_str(&format!(" {}={}", shader.hash, req));
    }
    Some(info)
}

fn fixed_state(g: &super::host::GraphicsState) -> Result<FixedState, String> {
    use windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCILOP_DESC;
    let r = &g.rasterizer;
    if r.ForcedSampleCount != 0 {
        return Err(format!(
            "unsupported forced sample count {}",
            r.ForcedSampleCount
        ));
    }
    let d = &g.depth;
    let face = |f: &D3D12_DEPTH_STENCILOP_DESC| {
        [
            d3d_stencil_op_to_vk(f.StencilFailOp.0 as u32),
            d3d_stencil_op_to_vk(f.StencilPassOp.0 as u32),
            d3d_stencil_op_to_vk(f.StencilDepthFailOp.0 as u32),
            d3d_compare_to_vk(f.StencilFunc.0 as u32),
            u32::from(d.StencilReadMask),
            u32::from(d.StencilWriteMask),
            0,
        ]
    };
    let mut attachments = Vec::new();
    let independent = g.blend.IndependentBlendEnable.as_bool();
    for i in 0..g.targets.NumRenderTargets as usize {
        let t = g
            .blend
            .RenderTarget
            .get(if independent { i } else { 0 })
            .ok_or("invalid blend slot")?;
        if t.LogicOpEnable.as_bool() {
            return Err("unsupported color logic operation".into());
        }
        attachments.push(VkPipelineColorBlendAttachmentState {
            blendEnable: u32::from(t.BlendEnable.as_bool()),
            srcColorBlendFactor: d3d_blend_to_vk(t.SrcBlend.0 as u32),
            dstColorBlendFactor: d3d_blend_to_vk(t.DestBlend.0 as u32),
            colorBlendOp: d3d_blend_op_to_vk(t.BlendOp.0 as u32),
            srcAlphaBlendFactor: d3d_blend_to_vk(t.SrcBlendAlpha.0 as u32),
            dstAlphaBlendFactor: d3d_blend_to_vk(t.DestBlendAlpha.0 as u32),
            alphaBlendOp: d3d_blend_op_to_vk(t.BlendOpAlpha.0 as u32),
            colorWriteMask: u32::from(t.RenderTargetWriteMask & 15),
        });
    }
    Ok(FixedState {
        wireframe: r.FillMode.0 == 2,
        conservative: r.ConservativeRaster.0 != 0,
        cull: vk_cull_mode(r.CullMode.0 as u32),
        front: vk_front_face(r.FrontCounterClockwise.as_bool()),
        clamp: !r.DepthClipEnable.as_bool(),
        bias: [r.DepthBias as f32, r.DepthBiasClamp, r.SlopeScaledDepthBias],
        sample_mask: g.sample_mask,
        alpha_coverage: g.blend.AlphaToCoverageEnable.as_bool(),
        depth_test: d.DepthEnable.as_bool(),
        depth_write: d.DepthWriteMask.0 != 0,
        compare: d3d_compare_to_vk(d.DepthFunc.0 as u32),
        bounds: g.depth_bounds,
        stencil: d.StencilEnable.as_bool(),
        faces: [face(&d.FrontFace), face(&d.BackFace)],
        attachments,
    })
}

fn validate(tool: &Path, words: &[u32]) -> Result<(), String> {
    let mut p = Command::new(tool)
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = words.iter().flat_map(|v| v.to_le_bytes()).collect();
    let sent = p.stdin.take().unwrap().write_all(&bytes);
    let output = p.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .lines()
            .next()
            .unwrap_or("spirv-val rejected module")
            .to_owned());
    }
    sent.map_err(|e| e.to_string())
}

pub fn check(dir: PathBuf) -> Result<(), String> {
    let validator = std::env::args_os().nth(3).map(PathBuf::from);
    if let Some(tool) = &validator
        && (!tool.is_absolute() || !tool.is_file())
    {
        return Err("expected absolute spirv-val path".into());
    }
    if !dir.join("created-shaders.bin").is_file() {
        return Err("missing shader history".into());
    }
    blobs::use_pipeline_cache(dir);
    let mut keys = created::drawn();
    // Restrict a material investigation to the exact draw keys in the log.
    // Do not mix this with sampling or silently drop an unknown key.
    let requested = std::env::var_os("MORFIN_CHECK_MATERIALS");
    let materials = requested.is_some();
    let all_created = requested.as_deref() == Some(std::ffi::OsStr::new("inventory-created"));
    let inventory = all_created || requested.as_deref() == Some(std::ffi::OsStr::new("inventory"));
    if inventory && validator.is_some() {
        return Err("inventory reads metadata only, omit the validator".into());
    }
    let all_materials = inventory || requested.as_deref() == Some(std::ffi::OsStr::new("all"));
    if all_materials {
        if std::env::var_os("MORFIN_CHECK_SAMPLE").is_some()
            || std::env::var_os("MORFIN_CHECK_PRIMITIVES").is_some()
        {
            return Err("full material audit cannot be sampled or filtered by topology".into());
        }
    } else if let Some(spec) = requested {
        if [
            "MORFIN_CHECK_SAMPLE",
            "MORFIN_CHECK_SHARD",
            "MORFIN_CHECK_PRIMITIVES",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
        {
            return Err("choose material keys or one of the other subsets".into());
        }
        let mut picked = HashSet::new();
        for key in spec
            .to_str()
            .ok_or("expected material keys")?
            .split(',')
            .map(str::trim)
        {
            if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("expected comma-separated draw keys".into());
            }
            let key = key.to_ascii_lowercase();
            if !keys.contains(&key) {
                return Err(format!("draw key not in history: {key}"));
            }
            picked.insert(key);
        }
        keys = picked;
        println!("Mesh material audit | static resource declarations only | no pixel comparison");
    }
    // D3D12 records a second pipeline key when a quad mask is active.
    // PengVIn's portable pixel stage reads that mask dynamically from the
    // draw constants, so compile its base stage pair once for both keys.
    let mut remaining = keys.clone();
    let mut variants = 0;
    let list: Vec<_> = created::list()
        .into_iter()
        .filter(|r| {
            let key = r.key();
            let base = remaining.remove(&key);
            let quad = remaining.remove(&make::quad_key(&key));
            variants += usize::from(quad);
            all_created || base || quad
        })
        .collect();
    if list.is_empty() {
        return Err("no previous graphics draws recorded".into());
    }
    // Recheck only console-specific topologies after a full link pass.
    let special = std::env::var("MORFIN_CHECK_PRIMITIVES").as_deref() == Ok("1");
    let mut list = list;
    if all_created {
        println!("Created pipelines, including unused programs. A match does not imply a draw.");
    }
    if all_materials {
        // Filter after matching the history (including mask variants), but
        // before sharding. Each base program belongs to exactly one shard.
        let total = list.len();
        list.retain(|r| {
            r.shaders.iter().any(|s| s.0 == "mesh") && r.shaders.iter().any(|s| s.0 == "pixel")
        });
        if list.is_empty() {
            return Err("no recorded mesh and pixel pairs".into());
        }
        println!(
            "Mesh material audit | {} of {total} recorded programs | static resource declarations only | no pixel comparison",
            list.len()
        );
    }
    if special {
        list.retain(|r| {
            r.graphics()
                .is_some_and(|g| matches!(g.topology.0, 19 | 32))
        });
        println!("Subset only: {} rectangle/quad programs", list.len());
        if list.is_empty() {
            return Err("no rectangle or quad records".into());
        }
    }
    // Optionally exercise a bounded, reproducible spread of recorded states.
    if let Ok(n) = std::env::var("MORFIN_CHECK_SAMPLE") {
        let n = n
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or("invalid sample size")?;
        list.sort_by_cached_key(|record| record.key());
        let total = list.len();
        if n < total {
            let mut index = 0;
            list.retain(|_| {
                let take = index * n / total != (index + 1) * n / total;
                index += 1;
                take
            });
        }
        println!("Sample only: {} of {total} programs", list.len());
    }
    // A stable partition of the matched population for independent validators.
    // Do not let the sampling option turn a shard into a second sample.
    if let Ok(part) = std::env::var("MORFIN_CHECK_SHARD") {
        if special || std::env::var_os("MORFIN_CHECK_SAMPLE").is_some() {
            return Err("choose either a shader subset or a shard".into());
        }
        let (index, count) = part
            .split_once('/')
            .and_then(|(i, n)| Some((i.parse::<usize>().ok()?, n.parse::<usize>().ok()?)))
            .filter(|&(i, n)| (1..=16).contains(&n) && i < n && n <= list.len())
            .ok_or("expected zero-based MORFIN_CHECK_SHARD=index/count")?;
        list.sort_by_cached_key(|record| record.key());
        let total = list.len();
        let start = total * index / count;
        let end = total * (index + 1) / count;
        list.truncate(end);
        list.drain(..start);
        println!("Matched programs {start}..{end} of {total}");
    }
    let names: HashSet<_> = list
        .iter()
        .flat_map(|r| r.shaders.iter().map(|s| s.1.as_str()))
        .collect();
    let mut store = created::selected_containers(&names);
    if inventory {
        // No Vulkan device, pipeline compilation or guest execution. This
        // prefilter makes it cheap to choose the next live comparisons.
        use morfin_vk::vk::world_pipeline::{InputKind, LIVE_SLOTS, mesh_material};
        use morfin_vk::vk::world::reference_pair;
        let mut counts = BTreeMap::new();
        let (mut inspected, mut failed, mut recognized) = (0usize, 0usize, 0usize);
        for item in &list {
            let mut inspect = || -> Result<(&'static str, usize, usize, usize), String> {
                if item.shaders.len() != 2 {
                    return Err("additional stages".into());
                }
                let mut get = |stage: &str| {
                    let (kind, key) = item
                        .shaders
                        .iter()
                        .find(|s| s.0 == stage)
                        .ok_or("missing stage")?;
                    store
                        .get_mut(key)
                        .map(|v| v.resolve(kind))
                        .ok_or("missing shader")
                };
                let mesh = get("mesh")?;
                let pixel = get("pixel")?;
                // Include excluded pairs. A known program can still need an
                // unsupported render target, resource type or device feature.
                if let Ok(labels) = reference_pair(&mesh.container, &pixel.container) {
                    inspected += 1;
                    recognized += usize::from(labels.iter().any(Option::is_some));
                    for (kind, name) in ["mesh", "pixel"].into_iter().zip(labels) {
                        if let Some(name) = name {
                            println!("Reference {} | {kind} | {name}", item.key());
                        }
                    }
                } else {
                    failed += 1;
                }
                let graphics = item.graphics().ok_or("missing graphics state")?;
                let layout = mesh_layout(&graphics, &fixed_state(&graphics)?, true)?;
                let (inputs, plan) = mesh_material(&mesh.container, &pixel.container)?;
                let textures = inputs
                    .iter()
                    .filter(|i| i.kind == InputKind::Texture)
                    .count();
                if inputs.len() > morfin_vk::vk::interop::MAX_MESH_INPUTS
                    || textures >= LIVE_SLOTS as usize
                {
                    return Err("descriptor capacity".into());
                }
                Ok((layout, inputs.len(), textures, plan.views.len()))
            };
            match inspect() {
                Ok((layout, inputs, textures, offsets)) => {
                    *counts
                        .entry(format!("candidate {layout}"))
                        .or_insert(0usize) += 1;
                    println!(
                        "Candidate {} | {layout} | roots {inputs} | textures {textures} | view offsets {offsets}",
                        item.key()
                    );
                }
                Err(reason) => {
                    *counts.entry(format!("excluded {reason}")).or_insert(0usize) += 1;
                    println!("Excluded {} | {reason}", item.key());
                }
            }
        }
        println!(
            "Reference scan | {inspected} linked pairs | {recognized} recognized | {failed} link failures"
        );
        println!(
            "Inventory only | {} pairs | {} unmatched history keys | no GPU execution",
            list.len(),
            remaining.len()
        );
        for (label, n) in counts {
            println!("{n} x {label}");
        }
        return Ok(());
    }
    let ctx = VkContext::headless().map_err(|e| e.to_string())?;
    println!(
        "PengVIn graphics translation | {} | {} drawn keys | {} matched ({variants} quad masks) | {} programs | {} containers",
        ctx.name,
        keys.len(),
        keys.len() - remaining.len(),
        list.len(),
        store.len()
    );
    if variants > 0 && !ctx.target.quad_mask_word {
        return Err("dynamic quad mask unsupported".into());
    }
    let linker = morfin_vk::vk::world_pipeline::Linker::new(&ctx).map_err(|e| e.to_string())?;
    let mut ok = [0usize; 2];
    let mut count = [0usize; 2];
    let mut errors = BTreeMap::new();
    let mut modules = HashSet::new();
    let mut skipped = 0;
    let mut blocked = 0usize;
    let mut states = [0usize; 5];
    for (n, item) in list.iter().enumerate() {
        if n > 0 && n % 256 == 0 {
            println!("Checked {n}/{} graphics programs", list.len());
        }
        let get = |kind: &str| item.shaders.iter().find(|s| s.0 == kind);
        let mesh = get("mesh").is_some();
        let Some(geometry) = get(if mesh { "mesh" } else { "vertex" }) else {
            skipped += 1;
            continue;
        };
        if item
            .shaders
            .iter()
            .any(|s| !matches!(s.0, "mesh" | "vertex" | "pixel"))
            || (mesh && get("vertex").is_some())
        {
            skipped += 1;
            continue;
        }
        let index = usize::from(mesh);
        count[index] += 1;
        let attempt = || -> Result<(), String> {
            let mut resolve = |s: &(&'static str, String)| {
                store
                    .get_mut(&s.1)
                    .map(|stored| stored.resolve(s.0))
                    .ok_or_else(|| "shader missing".to_string())
            };
            let vertex = resolve(geometry)?;
            let pixel = get("pixel").map(resolve).transpose()?;
            let graphics = item.graphics().ok_or("missing graphics state")?;
            if graphics.inputs.len() != graphics.names.len() {
                return Err("input layout mismatch".into());
            }
            let layout = input_layout(&graphics);
            let fixed = fixed_state(&graphics)?;
            let program = if materials {
                if !mesh || !layout.is_empty() || graphics.samples.Count != 1 || fixed.dual_source()
                {
                    return Err("not a supported single-sample mesh material".into());
                }
                let pixel = pixel.as_ref().ok_or("missing material pixel program")?;
                let (program, summary, incomplete) =
                    ctx.inspect_mesh_material(&vertex.container, &pixel.container)?;
                blocked += usize::from(incomplete);
                println!("Material {} | {summary}", item.key());
                program
            } else {
                ctx.translate_draw(
                    mesh,
                    &vertex.container,
                    pixel.as_ref().map(|p| p.container.as_slice()),
                    &layout,
                    graphics.topology.0 as u32,
                    fixed.dual_source(),
                )?
            };
            for (stage, words) in program.stages() {
                let mut hash = blake3::Hasher::new();
                for word in words {
                    hash.update(&word.to_le_bytes());
                }
                let key = hash.finalize();
                if modules.contains(&key) {
                    continue;
                }
                if let Some(tool) = &validator {
                    validate(tool, words).map_err(|e| format!("{stage:?} {e}"))?;
                }
                modules.insert(key);
            }
            let formats = graphics
                .targets
                .RTFormats
                .get(..graphics.targets.NumRenderTargets as usize)
                .ok_or("invalid target count")?
                .iter()
                .map(|v| v.0 as u32)
                .collect::<Vec<_>>();
            let counts = [
                fixed.depth_test && graphics.depth_format.0 != 0,
                fixed.stencil && graphics.depth_format.0 != 0,
                fixed.attachments.iter().any(|a| a.blendEnable != 0),
                fixed.cull != 0,
                fixed.conservative,
            ];
            linker
                .link(
                    &program,
                    &formats,
                    graphics.depth_format.0 as u32,
                    graphics.samples.Count,
                    graphics.topology.0 as u32,
                    fixed,
                )
                .map_err(|e| e.to_string())?;
            for (counter, active) in states.iter_mut().zip(counts) {
                *counter += usize::from(active);
            }
            Ok(())
        };
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(attempt))
            .unwrap_or_else(|_| Err("compiler panic".to_owned()))
        {
            Ok(()) => ok[index] += 1,
            Err(reason) => {
                if materials {
                    println!("Material {} | {reason}", item.key());
                }
                *errors.entry(reason).or_insert(0usize) += 1;
            }
        }
    }
    println!(
        "Linked vertex programs {}/{} | linked mesh programs {}/{} | unsupported combinations {skipped}",
        ok[0], count[0], ok[1], count[1]
    );
    println!(
        "Unique Vulkan modules {} | spirv-val {} | no draw submitted",
        modules.len(),
        validator.is_some()
    );
    println!(
        "Linked states (requested): depth {} | stencil {} | blend {} | culling {} | conservative {}",
        states[0], states[1], states[2], states[3], states[4]
    );
    let mut errors: Vec<_> = errors.into_iter().collect();
    errors.sort_by_key(|e| std::cmp::Reverse(e.1));
    for (msg, n) in errors.iter().take(8) {
        println!("{n} x {msg}")
    }
    if !remaining.is_empty() {
        println!(
            "No matching creation record for {} historical keys",
            remaining.len()
        );
    }
    if materials {
        println!(
            "Material programs with missing or default bindings: {blocked}. Live views and pixel output remain untested."
        );
    }
    if !errors.is_empty()
        || skipped != 0
        || (!special && std::env::var_os("MORFIN_CHECK_SAMPLE").is_none() && !remaining.is_empty())
    {
        return Err("incomplete graphics coverage".into());
    }
    if blocked != 0 {
        return Err("material bindings incomplete".into());
    }
    Ok(())
}

fn input_layout(graphics: &super::host::GraphicsState) -> Vec<InputElement> {
    graphics
        .inputs
        .iter()
        .zip(&graphics.names)
        .map(|(v, name)| InputElement {
            name: name.as_bytes().to_vec(),
            index: v.SemanticIndex,
            format: v.Format.0 as u32,
            slot: v.InputSlot,
            offset: v.AlignedByteOffset,
            per_instance: v.InputSlotClass.0 == 1,
            step: v.InstanceDataStepRate,
        })
        .collect()
}

pub(crate) fn direct(this: super::This) -> Option<morfin_vk::vk::world_pipeline::DirectDraw> {
    packet(this, None)
}
pub(crate) fn mesh(
    this: super::This,
    groups: u32,
) -> Option<morfin_vk::vk::world_pipeline::DirectDraw> {
    packet(this, Some(groups))
}

/// Same static gate for the offline inventory and live mesh replays. A
/// matching layout alone says nothing about visibility or texture contents.
fn mesh_layout(
    g: &super::host::GraphicsState,
    state: &FixedState,
    paired: bool,
) -> Result<&'static str, &'static str> {
    if g.samples.Count != 1 || !g.inputs.is_empty() {
        return Err("sample count or input layout");
    }
    if state.bounds || !state.depth_test {
        return Err("depth state");
    }
    if !state.self_contained_blending() {
        return Err("blend factors");
    }
    let formats = g
        .targets
        .RTFormats
        .get(..g.targets.NumRenderTargets as usize)
        .ok_or("target count")?;
    let ids = formats.iter().map(|v| v.0).collect::<Vec<_>>();
    match (g.depth_format.0, ids.as_slice()) {
        (55, []) if !state.stencil && state.depth_write => Ok("depth"),
        (20, [87, 87]) if paired => Ok("pair"),
        (20, [29, 28, 28, 28, 28, 28]) if paired => Ok("gbuffer"),
        (20, [29, 28, 28, 28, 34, 28]) if paired => Ok("gbuffer-float"),
        _ => Err("target formats"),
    }
}

fn packet(
    this: super::This,
    groups: Option<u32>,
) -> Option<morfin_vk::vk::world_pipeline::DirectDraw> {
    use morfin_vk::vk::world_pipeline::{DirectDraw, DrawViewport, MeshDepth};
    if this.is_null() {
        return None;
    }
    let p = super::pipeline(this);
    let g = p.host.graphics.as_deref()?;
    let mesh = groups.is_some();
    if mesh {
        if !(1..=2).contains(&p.shaders.len())
            || (p.shaders.len() == 2 && !p.shaders.iter().any(|x| x.stage == "pixel"))
        {
            return None;
        }
    } else if g.targets.NumRenderTargets != 1
        || g.samples.Count != 1
        || g.depth_format.0 != 0
        || g.topology.0 != 3
        || g.names.len() != g.inputs.len()
        || p.shaders.len() != 2
    {
        return None;
    }
    let state = fixed_state(g).ok()?;
    if mesh {
        mesh_layout(g, &state, p.shaders.len() == 2).ok()?;
    } else if state.stencil
        || state.depth_test
        || state.attachments[0].blendEnable != 0
        || state.attachments[0].colorWriteMask == 0
    {
        return None;
    }
    let bytes = |kind: &str| {
        p.shaders
            .iter()
            .find(|s| s.stage == kind)
            .map(|s| s.container.clone())
    };
    Some(DirectDraw {
        quad_mask: None,
        mesh_depth: groups.map(|groups| MeshDepth {
            colors: g.targets.RTFormats[..g.targets.NumRenderTargets as usize]
                .iter()
                .map(|v| v.0 as u32)
                .collect(),
            resident: None,
            planes: None,
            following: Vec::new(),
            groups,
            previous: Vec::new(),
        }),
        vertex: bytes(if mesh { "mesh" } else { "vertex" })?,
        pixel: if mesh && p.shaders.len() == 1 {
            Vec::new()
        } else {
            bytes("pixel")?
        },
        layout: input_layout(g),
        state,
        format: if mesh {
            g.depth_format.0 as u32
        } else {
            g.targets.RTFormats[0].0 as u32
        },
        size: [0; 2],
        viewport: DrawViewport {
            x: 0.,
            y: 0.,
            width: 0.,
            height: 0.,
            near: 0.,
            far: 1.,
            clip: [0; 4],
        },
        vertices: 0,
        instances: 0,
        first: 0,
        first_instance: 0,
        inputs: Vec::new(),
        vertex_buffers: Vec::new(),
        textures: Vec::new(),
        heaps: Default::default(),
        render_scale: crate::mip_bias::render_ratio(),
        initial: None,
    })
}
