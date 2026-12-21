use std::collections::HashMap;
use std::path::PathBuf;

use pengvin_shader::gfx10::exec::{Program, Wave};
use pengvin_shader::harness::asm::{Arg, Mods, assemble, program};
use pengvin_shader::harness::instructions::{End, Model, Outcome, Row, Runs, Start, Values, check, check_dot2_f32, check_half_to_int, check_mix_inline, check_modifiers, check_packed_inline, check_sdwa, rows};
use pengvin_shader::harness::{Layout, Mode, PUSH_BUDGET, PUSH_DWORDS, PUSH_HIGH, PUSH_IN, PUSH_LOW, PUSH_OUT, PUSH_TRASH, Record};
use pengvin_shader::spirv::Wave64;
use pengvin_shader::{ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv};

use super::context::{VkBufferAlloc, VkContext};
use super::ffi::{VkFlags, VkPipeline};
use super::harness::Runner;
use super::host::describe_target;

type SeamKey = (u8, u8, u8, u8);
type BuiltKey = (
    Option<&'static str>,
    Vec<u8>,
    u8,
    bool,
    bool,
    [u128; 2],
    bool,
    (Option<u64>, bool),
    ShaderStage,
    SeamKey,
    bool,
    bool,
);

struct Card {
    runner: Runner,
    target: Target,
    input: VkBufferAlloc,
    output: VkBufferAlloc,
    trash: VkBufferAlloc,
    address_window: Option<(u64, u64)>,
    native: Option<&'static str>,
    card_formats: [u128; 2],
    full_buffers: bool,
    card_check: (Option<u64>, bool),
    on_card: bool,
    stage: ShaderStage,
    flags: VkFlags,
    spirv: Option<PathBuf>,
    spirv_in: Option<Vec<u32>>,
    built: HashMap<BuiltKey, (VkPipeline, Layout, bool)>,
    pipelines: HashMap<(Option<&'static str>, Vec<u32>, u32), VkPipeline>,
}

impl Drop for Card {
    fn drop(&mut self) {
        for &pipeline in self.pipelines.values() {
            self.runner.destroy(pipeline);
        }
    }
}

#[expect(
    clippy::mut_from_ref,
    reason = "returns a slice over the GPU-mapped raw pointer inside VkBufferAlloc"
)]
fn words(buffer: &VkBufferAlloc, dwords: usize) -> &mut [u32] {
    unsafe { std::slice::from_raw_parts_mut(buffer.mapped.cast::<u32>(), dwords) }
}

impl Card {
    fn wave64(&self) -> bool {
        self.runner.context().host().target_caps.compute_wave64
    }

    fn can_run_wave64(&self) -> bool {
        self.target.wave64 == Wave64::Paired || self.wave64()
    }

    fn supported_targets(&self) -> Vec<Target> {
        let host = self.runner.context().host();
        let native_bvh64 = host.unified_memory() && test_space_runner(&self.runner);
        host.supported_targets(native_bvh64)
    }

    fn set_target(&mut self, target: Target) {
        self.target = target;
    }

    fn seam_key(&self) -> SeamKey {
        (
            self.target.descriptors as u8,
            self.target.addresses as u8,
            self.target.wave64 as u8,
            self.target.ray_nodes as u8,
        )
    }

    fn wave(&mut self, code: &[u8], start: &Start, wave64: bool) -> Result<End, String> {
        let stand_in = self.native.map(|_| program(&[assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap()]));
        let code = stand_in.as_deref().unwrap_or(code);
        let key = (
            self.native,
            code.to_vec(),
            start.float_mode,
            start.host_rounds_halves,
            wave64,
            self.card_formats,
            self.full_buffers,
            self.card_check,
            self.stage,
            self.seam_key(),
            self.target.turns,
            self.target.log2,
        );
        if !self.built.contains_key(&key) {
            let program = Program::new(code, wave64).map_err(|e| e.to_string())?.with_vgprs(16);
            let mut target = self.target;
            target.gfx11_native_buffers = crate::vk::host::gfx11_native();
            target.rounds_halves_toward_zero = start.host_rounds_halves && target.rounds_halves_toward_zero;
            let options = ShaderOptions {
                stage: self.stage,
                wave64,
                vgprs: 16,
                workgroup_size: [if wave64 { 64 } else { 32 }, 1, 1],
                target,
                float_mode: start.float_mode,
                harness: Some(Mode { trace: false, block: None, loads: None }),
                card_formats: self.card_formats,
                full_buffers: self.full_buffers,
                card_check: self.card_check.0,
                card_check_program: 0x5260,
                card_check_takes: self.card_check.1,
                ..ShaderOptions::default()
            };
            let compiled = translate_gfx10_to_spirv(code, &options)
                .map_err(|e| format!("[{}] not translated: {e}", describe_target(&target)))?;
            if let Some(dir) = &self.spirv {
                let bytes: Vec<u8> = compiled.words.iter().flat_map(|w| w.to_le_bytes()).collect();
                std::fs::write(dir.join(format!("{}.spv", self.built.len())), bytes).map_err(|e| format!("SPIR-V not written: {e}"))?;
            }
            let on_card = compiled.uses_raw_desc;
            let lanes = crate::vk::host::wave_lanes(wave64, target.wave64);
            let module = self.spirv_in.clone().unwrap_or(compiled.words);
            let module = match self.native {
                Some(name) => named(&module, name),
                None => module,
            };
            let pipe_key = (self.native, module, lanes);
            let pipeline = if let Some(&cached) = self.pipelines.get(&pipe_key) {
                cached
            } else {
                if let Some(name) = self.native {
                    unsafe { std::env::set_var("ACO_NATIVE_VALU", name.replace("_nc_", "_")) };
                }
                let built = self.runner.pipeline_with(&pipe_key.1, wave64, &target, self.flags);
                if self.native.is_some() {
                    unsafe { std::env::remove_var("ACO_NATIVE_VALU") };
                }
                let pipeline = built
                    .map_err(|e| format!("[{}] no pipeline: {e}", describe_target(&target)))?;
                self.pipelines.insert(pipe_key, pipeline);
                pipeline
            };
            self.built.insert(key.clone(), (pipeline, Layout::of(&program), on_card));
        }
        let (pipeline, layout, on_card) = &self.built[&key];
        self.on_card = *on_card;
        let mut wave = Wave::new(0);
        wave.s[126] = u32::MAX;
        wave.s[127] = if wave64 { u32::MAX } else { 0 };
        for &(reg, value) in &start.s {
            wave.s[usize::from(reg)] = value;
        }
        for (reg, lanes) in &start.v {
            wave.v[usize::from(*reg)] = *lanes;
        }
        let state = layout.input(&wave);
        words(&self.input, state.len()).copy_from_slice(&state);
        words(&self.output, layout.out_dwords()).fill(0);
        let mut push = [0u32; PUSH_DWORDS as usize];
        let trash = self.trash.device_address;
        let (lo, hi) = self.address_window.unwrap_or((trash, trash + 4096));
        for (at, value) in [(PUSH_IN, self.input.device_address), (PUSH_OUT, self.output.device_address), (PUSH_LOW, lo), (PUSH_HIGH, hi), (PUSH_TRASH, trash)] {
            push[at as usize] = value as u32;
            push[at as usize + 1] = (value >> 32) as u32;
        }
        push[PUSH_BUDGET as usize] = 4096;
        let sent = std::time::Instant::now();
        self.runner
            .dispatch(*pipeline, &push, 1)
            .map_err(|e| format!("[{}] not dispatched: {e}", describe_target(&self.target)))?;
        assert!(sent.elapsed().as_secs() < 2, "a dispatch took {:?}: the card's ring hung", sent.elapsed());
        let record = Record { layout, words: &words(&self.output, layout.out_dwords())[..] };
        let mut end = End { s: vec![[0; 128]; 64], scc: vec![false; 64], v: [[0; 64]; 8] };
        for lane in 0..if wave64 { 64 } else { 32 } {
            for &reg in &layout.sgprs {
                end.s[lane][usize::from(reg)] = record.scalar(lane, reg).unwrap_or(0);
            }
            end.scc[lane] = record.scc(lane);
            for &reg in layout.vgprs.iter().filter(|&&r| r < 8) {
                end.v[usize::from(reg)][lane] = record.vector(lane, reg).unwrap_or(0);
            }
        }
        Ok(end)
    }
}

impl Runs for Card {
    fn run(&mut self, code: &[u8], start: &Start) -> Result<End, String> {
        if self.can_run_wave64() {
            return self.wave(code, start, true);
        }
        let mut halves = Vec::new();
        for half in 0..2 {
            let mut own = start.clone();
            for (_, lanes) in &mut own.v {
                *lanes = std::array::from_fn(|k| lanes[(k % 32) + 32 * half]);
            }
            if half == 1 {
                let high = own.s.iter().find(|s| s.0 == 107).map(|s| s.1);
                for s in own.s.iter_mut().filter(|s| s.0 == 106) {
                    s.1 = high.unwrap_or(s.1);
                }
            }
            own.s.retain(|s| s.0 != 107);
            halves.push(self.wave(code, &own, false)?);
        }
        let mut end = End { s: Vec::new(), scc: Vec::new(), v: [[0; 64]; 8] };
        for (half, one) in halves.iter().enumerate() {
            end.s.extend_from_slice(&one.s[..32]);
            end.scc.extend_from_slice(&one.scc[..32]);
            for (reg, lanes) in one.v.iter().enumerate() {
                end.v[reg][32 * half..][..32].copy_from_slice(&lanes[..32]);
            }
        }
        for mask in [106, 126] {
            for lane in 0..64 {
                end.s[lane][mask] = halves[0].s[lane % 32][mask];
                end.s[lane][mask + 1] = halves[1].s[lane % 32][mask];
            }
        }
        Ok(end)
    }
}

/// The module with an `OpModuleProcessed` naming the card's own instruction that stands in for its
/// `v_fma_f32`. Every row's stand-in translates to the same words, and the driver keys its caches on
/// them: without the name the first row's pipeline came back for every later row, and for a
/// translated `v_fma_f32` built after them, unless the cache was off before the device was made.
fn named(module: &[u32], name: &str) -> Vec<u32> {
    // Capability, Extension, ExtInstImport, MemoryModel, EntryPoint, ExecutionMode(Id) and the debug
    // instructions before it: OpModuleProcessed is the last of the debug section.
    const BEFORE: [u32; 14] = [17, 10, 11, 14, 15, 16, 331, 7, 4, 3, 2, 5, 6, 330];
    let mut at = 5;
    while at < module.len() && BEFORE.contains(&(module[at] & 0xffff)) {
        at += (module[at] >> 16).max(1) as usize;
    }
    let mut text = format!("ACO_NATIVE_VALU={name}").into_bytes();
    text.resize(text.len() / 4 * 4 + 4, 0);
    let mut words = module[..at].to_vec();
    words.push((1 + text.len() as u32 / 4) << 16 | 330);
    words.extend(text.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
    words.extend_from_slice(&module[at..]);
    words
}

fn card() -> Card {
    let ctx = VkContext::global().expect("Vulkan");
    let host_info = ctx.host();
    if host_info.unified_memory() {
        crate::vk::host::gfx11_native_on(host_info.gfx11_0());
    }
    let runner = Runner::new(ctx).expect("harness runner");
    let native_bvh64 = host_info.unified_memory() && test_space_runner(&runner);
    let targets = host_info.supported_targets(native_bvh64);
    let target = targets.first().copied().unwrap_or_else(|| host_info.base_target());
    Card {
        input: runner.buffer(4 * 64 * 300).expect("input"),
        output: runner.buffer(4 * 64 * 400).expect("output"),
        trash: runner.buffer(8192).expect("trash"),
        address_window: None,
        runner,
        target,
        native: None,
        card_formats: [0; 2],
        full_buffers: false,
        card_check: (None, false),
        on_card: false,
        stage: ShaderStage::Compute,
        flags: 0,
        spirv: None,
        spirv_in: None,
        built: HashMap::new(),
        pipelines: HashMap::new(),
    }
}

fn require_targets(card: &Card) -> Vec<Target> {
    let targets = card.supported_targets();
    assert!(
        !targets.is_empty(),
        "no supported Target on this Vulkan device ({:?})",
        card.runner.context().host().target_caps
    );
    targets
}

fn test_space_runner(runner: &Runner) -> bool {
    static DECLARED: std::sync::OnceLock<Result<bool, String>> = std::sync::OnceLock::new();
    DECLARED
        .get_or_init(|| {
            runner
                .declare_with_bvh64((4 << 20, 1 << 37))
                .map_err(|e| format!("{e:?}"))
        })
        .clone()
        .expect("test address space")
}

fn failed(outcomes: Vec<Outcome>) -> Vec<String> {
    outcomes
        .into_iter()
        .filter(|o| o.skipped.is_some() || !o.wrong.is_empty())
        .map(|o| format!("{}{}: {}{}", o.name, if o.toward_zero { " toward zero" } else { "" }, o.skipped.unwrap_or_default(), o.wrong.join("; ")))
        .collect()
}

#[test]
fn a_native_stand_in_is_a_valid_module_of_its_own_per_instruction() {
    let code = program(&[assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2), Arg::V(3)], Mods::default()).unwrap()]);
    let options = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: 16,
        workgroup_size: [64, 1, 1],
        harness: Some(Mode { trace: false, block: None, loads: None }),
        strip_custom_ext_for_validation: true,
        ..ShaderOptions::default()
    };
    let words = translate_gfx10_to_spirv(&code, &options).unwrap().words;
    let (not, and) = (named(&words, "v_not_b32"), named(&words, "v_and_b32"));
    assert!(not != and && not != words && and != words, "each instruction's module is its own");
    for module in [&not, &and] {
        let mut child = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn spirv-val (install spirv-tools)");
        let bytes: Vec<u8> = module.iter().flat_map(|w| w.to_le_bytes()).collect();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), &bytes).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "spirv-val: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
#[ignore = "hardware: AMD RDNA compute with 32- and 64-lane subgroups"]
fn the_translation_follows_the_models_on_the_card() {
    let only = std::env::var("INSTRUCTIONS").ok();
    let mut card = card();
    let denormals = card.runner.context().f32_denormals;
    eprintln!(
        "f32 denormals: shaderDenormFlushToZeroFloat32 {}, shaderDenormPreserveFloat32 {}, denormBehaviorIndependence {}; the translation {}",
        denormals.flush_to_zero,
        denormals.preserve,
        denormals.independence,
        if card.target.declares_f32_flush() {
            "declares DenormFlushToZero"
        } else if card.target.partial_hw_f32_flush {
            "uses probed partial hardware FTZ"
        } else {
            "flushes them itself"
        },
    );
    let targets = require_targets(&card);
    let mut all_failures = Vec::new();
    for target in targets {
        card.set_target(target);
        let wave64 = card.can_run_wave64();
        let failed = failed(check(&mut card, &|r| {
            only.as_deref().is_none_or(|o| r.name.contains(o)) && (wave64 || r.name != "s_wqm_b64")
        }));
        if !failed.is_empty() {
            all_failures.push(format!(
                "[{}] {} instructions leave their models:\n{}",
                describe_target(&target),
                failed.len(),
                failed.join("\n")
            ));
        }
    }
    assert!(all_failures.is_empty(), "{}", all_failures.join("\n\n"));
}

#[test]
#[ignore = "hardware: AMD RDNA compute with 32- and 64-lane subgroups"]
fn modifiers_follow_the_interpreter_on_the_card() {
    let only = std::env::var("INSTRUCTIONS").ok();
    let mut card = card();
    let targets = require_targets(&card);
    let which = |r: &Row| only.as_deref().is_none_or(|o| r.name.contains(o));
    let mut all_failures = Vec::new();
    for target in targets {
        card.set_target(target);
        let mut outcomes = check_modifiers(&mut card, &which);
        outcomes.extend(check_sdwa(&mut card, &which));
        let failed = failed(outcomes);
        if !failed.is_empty() {
            all_failures.push(format!(
                "[{}] {} forms leave the interpreter:\n{}",
                describe_target(&target),
                failed.len(),
                failed.join("\n")
            ));
        }
    }
    assert!(all_failures.is_empty(), "{}", all_failures.join("\n\n"));
}

#[test]
#[ignore = "hardware: Vulkan compute with supported wave targets"]
fn packed_16_bit_operands_follow_the_interpreter_on_the_card() {
    let only = std::env::var("INSTRUCTIONS").ok();
    let which = |name: &str| only.as_deref().is_none_or(|o| name.contains(o));
    let mut card = card();
    let mut all_failures = Vec::new();
    for target in require_targets(&card) {
        card.set_target(target);
        let mut outcomes = check_packed_inline(&mut card, &which, only.is_some());
        outcomes.extend(check_half_to_int(&mut card, &which, only.is_some()));
        outcomes.extend(check_dot2_f32(&mut card, &which));
        assert!(!outcomes.is_empty(), "no packed instruction matches {only:?}");
        let failed = failed(outcomes);
        if !failed.is_empty() {
            all_failures.push(format!("[{}] {} forms differ:\n{}", describe_target(&target), failed.len(), failed.join("\n")));
        }
    }
    assert!(all_failures.is_empty(), "{}", all_failures.join("\n\n"));
}

#[test]
#[ignore = "hardware: AMD RDNA compute with 32- and 64-lane subgroups"]
fn mixed_fma_inline_constants_follow_the_interpreter_on_the_card() {
    let only = std::env::var("INSTRUCTIONS").ok();
    let which = |name: &str| only.as_deref().is_none_or(|o| name.contains(o));
    let mut card = card();
    let mut all_failures = Vec::new();
    for target in require_targets(&card) {
        card.set_target(target);
        let failed = failed(check_mix_inline(&mut card, &which));
        if !failed.is_empty() {
            all_failures.push(format!("[{}] {} forms differ:\n{}", describe_target(&target), failed.len(), failed.join("\n")));
        }
    }
    assert!(all_failures.is_empty(), "{}", all_failures.join("\n\n"));
}

#[test]
#[ignore = "hardware: AMD card whose driver has ACO_NATIVE_VALU"]
fn the_models_follow_the_cards_own_instructions() {
    let only = std::env::var("INSTRUCTIONS").ok();
    let mut card = card();
    let mut all = Vec::new();
    for row in rows() {
        let gone = row.name == "v_mad_f32";
        if gone || row.toward_zero || !row.also.is_empty() || !matches!(row.model, Model::V1(_) | Model::V2(_) | Model::V3(_)) || row.values == Values::Halves || only.as_deref().is_some_and(|o| !row.name.contains(o)) {
            continue;
        }
        card.native = Some(row.name);
        all.extend(check(&mut card, &|r| r.name == row.name));
    }
    let failed = failed(all);
    assert!(failed.is_empty(), "{} models leave the card's instructions:\n{}", failed.len(), failed.join("\n"));
}

#[test]
#[ignore = "hardware: AMD RDNA compute on the patched Mesa (VK_DRIVER_FILES)"]
fn raw_image_store_preserves_float_bits_in_an_integer_view() {
    use pengvin_shader::spirv::Descriptors;

    let card = card();
    assert_eq!(card.target.descriptors, Descriptors::Raw);
    // A 32x1 R32_UINT storage image (DXGI 42), addressed through its own T# as the title's would be.
    let image = card.runner.written(super::NativeImageDesc::tex2d(42, 32, 1, 1), &[0; 4 * 32]).expect("image");
    let view = image.storage_view(0, 0).expect("storage view");
    let tsharp = card.runner.context().descriptors().storage_image_tsharp(view, super::ffi::VK_IMAGE_LAYOUT_GENERAL);
    let mut push = [0; 64];
    push[..8].copy_from_slice(&card.target.gfx.title_tsharp(tsharp));
    let options = ShaderOptions {
        stage: ShaderStage::Compute,
        target: card.target,
        wave64: false,
        workgroup_size: [32, 1, 1],
        user_sgpr_count: 8,
        ..ShaderOptions::default()
    };
    // The title initializes the water bounds to 1.0 before image_atomic_umin (#2244); a store
    // narrowed to half precision leaves 0x3c00 in the integer texel.
    let code = program(&[
        vec![0x7e02_0280],              // v_mov_b32 v1, 0
        vec![0x7e08_02f2],              // v_mov_b32 v4, 1.0
        vec![0xf020_1108, 0x0000_0400], // image_store v4, v[0:1], s[0:7] dmask:1
    ]);
    let shader = translate_gfx10_to_spirv(&code, &options).unwrap();
    let pipeline = card.runner.pipeline_for_target(&shader.words, false, &card.target).unwrap();
    card.runner.dispatch_title(pipeline, &push, [1, 1, 1]).unwrap();
    card.runner.destroy(pipeline);

    let texels: Vec<u32> = card.runner.read_image(&image).expect("read back").as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    assert_eq!(texels, [1.0f32.to_bits(); 32]);
}

#[test]
#[ignore = "hardware: AMD RDNA compute on the patched Mesa (VK_DRIVER_FILES)"]
fn scalar_buffer_loads_end_where_the_console_bounds_them() {
    let mut card = card();
    let base = card.trash.device_address;
    let pattern = |dword: u64| 0xA500_0000 | dword as u32;
    for (i, w) in words(&card.trash, 1024).iter_mut().enumerate() {
        *w = pattern(i as u64);
    }
    // The console reads each dword at `(soffset & !3) + (offset & !3) + 4k` when it ends within
    // NUM_RECORDS bytes (stride 0) or NUM_RECORDS * STRIDE bytes, and reads 0 past it; the base
    // drops the low two bits of word 0.
    // (dwords, stride, records, soffset (`None`: SGPR_NULL), offset, low bits of word 0)
    let cases: [(u8, u32, u32, Option<u32>, u32, u32); 16] = [
        (4, 0, 64, None, 0, 0),
        (4, 0, 10, None, 0, 0),
        (4, 0, 10, None, 2, 0),
        (8, 16, 3, None, 16, 0),
        (4, 12, 2, Some(16), 0, 0),
        (2, 12, 2, Some(22), 0, 0),
        (16, 16, u32::MAX, Some(64), 0, 0),
        (1, 0, 8, Some(8), 0, 0),
        (4, 16, 4, Some(32), 16, 0),
        (4, 0, 4096, Some(4000), 80, 0),
        (4, 4, 5, Some(12), 0, 0),
        (16, 4, 9, None, 0, 0),
        (8, 0x3FFF, 1, None, 32, 0),
        (4, 2, 7, Some(4), 4, 0),
        (4, 0, 64, None, 8, 3),
        (2, 12, 2, Some(16), 0, 1),
    ];
    let mut wrong = Vec::new();
    for (case, &(dwords, stride, records, soff, imm, low)) in cases.iter().enumerate() {
        let op = match dwords {
            1 => 8,
            2 => 9,
            4 => 10,
            8 => 11,
            _ => 12,
        };
        let null = if soff.is_some() { 4 } else { 125 };
        let code = program(&[vec![0xF400_0000 | op << 18 | 8 << 6, imm & 0x1F_FFFF | null << 25]]);
        let start = Start {
            s: vec![(0, base as u32 | low), (1, (base >> 32) as u32 & 0xFFFF | stride << 16), (2, records), (3, 0x3101_6FAC), (4, soff.unwrap_or(0))],
            ..Start::default()
        };
        let end = card.wave(&code, &start, false).expect("runs");
        assert!(card.on_card, "case {case} leaves the card's descriptors (run on the patched Mesa)");
        let limit = if stride == 0 { u64::from(records) } else { u64::from(records) * u64::from(stride) };
        let at = u64::from(soff.unwrap_or(0) & !3) + u64::from(imm & !3);
        for k in 0..dwords {
            let o = at + 4 * u64::from(k);
            let want = if o + 4 <= limit { pattern(o / 4) } else { 0 };
            let got = end.s[0][8 + usize::from(k)];
            if got != want {
                wrong.push(format!("case {case} dword {k} (byte {o}, limit {limit}): {got:#010x}, the console's {want:#010x}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} dwords leave the console's bounds:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
#[ignore = "hardware: Vulkan compute with supported wave targets"]
fn literal_identity_f32_ops_flush_denormals_on_the_card() {
    let mut card = card();
    let targets = require_targets(&card);
    let ctx = card.runner.context();
    if ctx.driver_id == crate::vk::ffi::VK_DRIVER_ID_NVIDIA_PROPRIETARY
        && !ctx.f32_denormals.flush_to_zero
        && !ctx.f32_denormals.preserve
    {
        assert!(
            targets.iter().all(|t| t.partial_hw_f32_flush),
            "expected partial_hw_f32_flush to be enabled on NVIDIA host targets"
        );
    }

    let mut lanes = [0u32; 64];
    lanes[0] = 0x0000_0001; // +denorm
    lanes[1] = 0x8000_0001; // -denorm
    lanes[2] = 0x007f_ffff; // +max_denorm
    lanes[3] = 0x807f_ffff; // -max_denorm
    lanes[4] = 0x0080_0000; // +min_norm
    lanes[5] = 0x8080_0000; // -min_norm
    lanes[6] = 0x0000_0000; // +0.0
    lanes[7] = 0x8000_0000; // -0.0
    let mut dyn_v3 = [0u32; 64];
    for (i, slot) in dyn_v3.iter_mut().enumerate() {
        *slot = 0x3f80_0000u32.wrapping_add((i as u32) * 0x0010_0001);
    }
    let start = Start {
        s: vec![(2, 0), (106, u32::MAX)],
        v: vec![(1, lanes), (3, dyn_v3)],
        ..Start::default()
    };

    let cases: Vec<(&str, Vec<Vec<u32>>)> = vec![
        // Inline and literal +1.0 / -1.0 on mul and mul_legacy
        ("v_mul_f32(v1, inline +1.0)", vec![assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(242)], Mods::default()).unwrap()]),
        ("v_mul_f32(inline +1.0, v1)", vec![assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::Code(242), Arg::V(1)], Mods::default()).unwrap()]),
        ("v_mul_f32(v1, inline -1.0)", vec![assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(243)], Mods::default()).unwrap()]),
        ("v_mul_f32(v1, lit +1.0)", vec![assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Lit(0x3f80_0000)], Mods::default()).unwrap()]),
        ("v_mul_f32(v1, mov +1.0)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(242)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        ("v_mul_legacy_f32(v1, inline +1.0)", vec![assemble("v_mul_legacy_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(242)], Mods::default()).unwrap()]),
        // Inline, literal, and reg-mov +0.0 / -0.0 on add / sub / subrev
        ("v_add_f32(v1, inline +0.0)", vec![assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(128)], Mods::default()).unwrap()]),
        ("v_add_f32(v1, lit -0.0)", vec![assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Lit(0x8000_0000)], Mods::default()).unwrap()]),
        ("v_sub_f32(v1, inline +0.0)", vec![assemble("v_sub_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(128)], Mods::default()).unwrap()]),
        ("v_sub_f32(v1, lit +0.0)", vec![assemble("v_sub_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Lit(0x0000_0000)], Mods::default()).unwrap()]),
        ("v_sub_f32(v1, mov +0.0)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)], Mods::default()).unwrap(),
            assemble("v_sub_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        ("v_subrev_f32(inline +0.0, v1)", vec![assemble("v_subrev_f32", Some(Arg::V(0)), &[Arg::Code(128), Arg::V(1)], Mods::default()).unwrap()]),
        // FMA and MAD identity forms
        ("v_fma_f32(v1, +1.0, +0.0)", vec![assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(242), Arg::Code(128)], Mods::default()).unwrap()]),
        ("v_fma_f32(v1, +0.0, v1)", vec![assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(128), Arg::V(1)], Mods::default()).unwrap()]),
        ("v_mad_f32(v1, +1.0, +0.0)", vec![assemble("v_mad_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(242), Arg::Code(128)], Mods::default()).unwrap()]),
        ("v_mad_f32(v1, +0.0, v1)", vec![assemble("v_mad_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::Code(128), Arg::V(1)], Mods::default()).unwrap()]),
        // Uniform OpSelect constants feeding mul / add / sub / fma (driver unswitch trap)
        ("v_mul_f32(v1, s_cselect(u, +1.0, +2.0))", vec![
            assemble("s_cmp_eq_u32", None, &[Arg::S(2), Arg::Code(128)], Mods::default()).unwrap(),
            assemble("s_cselect_b32", Some(Arg::S(3)), &[Arg::Code(242), Arg::Code(244)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::S(3)], Mods::default()).unwrap(),
        ]),
        ("v_add_f32(v1, s_cselect(u, +0.0, +2.0))", vec![
            assemble("s_cmp_eq_u32", None, &[Arg::S(2), Arg::Code(128)], Mods::default()).unwrap(),
            assemble("s_cselect_b32", Some(Arg::S(3)), &[Arg::Code(128), Arg::Code(244)], Mods::default()).unwrap(),
            assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::S(3)], Mods::default()).unwrap(),
        ]),
        ("v_sub_f32(v1, s_cselect(u, +0.0, +2.0))", vec![
            assemble("s_cmp_eq_u32", None, &[Arg::S(2), Arg::Code(128)], Mods::default()).unwrap(),
            assemble("s_cselect_b32", Some(Arg::S(3)), &[Arg::Code(128), Arg::Code(244)], Mods::default()).unwrap(),
            assemble("v_sub_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::S(3)], Mods::default()).unwrap(),
        ]),
        ("v_fma_f32(v1, s_cselect(u, +1.0, +2.0), s_cselect(u, +0.0, +2.0))", vec![
            assemble("s_cmp_eq_u32", None, &[Arg::S(2), Arg::Code(128)], Mods::default()).unwrap(),
            assemble("s_cselect_b32", Some(Arg::S(3)), &[Arg::Code(242), Arg::Code(244)], Mods::default()).unwrap(),
            assemble("s_cselect_b32", Some(Arg::S(4)), &[Arg::Code(128), Arg::Code(244)], Mods::default()).unwrap(),
            assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::S(3), Arg::S(4)], Mods::default()).unwrap(),
        ]),
        ("v_mul_f32(v1, v_cndmask(vcc, +2.0, +1.0))", vec![
            assemble("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(244), Arg::Code(242)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        ("v_add_f32(v1, v_cndmask(vcc, +2.0, +0.0))", vec![
            assemble("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(244), Arg::Code(128)], Mods::default()).unwrap(),
            assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        // Multi-instruction expressions that fold to 1.0 or 0.0 only inside the driver
        ("v_mul_f32(v1, 0.5 + 0.5)", vec![
            assemble("v_add_f32", Some(Arg::V(2)), &[Arg::Code(240), Arg::Code(240)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        ("v_mul_f32(v1, 2.0 - 1.0)", vec![
            assemble("v_sub_f32", Some(Arg::V(2)), &[Arg::Code(244), Arg::Code(242)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        ("v_mul_f32(v1, s_add_u32 -> 1.0f)", vec![
            assemble("s_mov_b32", Some(Arg::S(3)), &[Arg::Lit(0x3f00_0000)], Mods::default()).unwrap(),
            assemble("s_add_u32", Some(Arg::S(4)), &[Arg::S(3), Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::S(4)], Mods::default()).unwrap(),
        ]),
        ("v_add_f32(v1, 1.0 - 1.0)", vec![
            assemble("v_sub_f32", Some(Arg::V(2)), &[Arg::Code(242), Arg::Code(242)], Mods::default()).unwrap(),
            assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        ("v_sub_f32(v1, 1.0 - 1.0)", vec![
            assemble("v_sub_f32", Some(Arg::V(2)), &[Arg::Code(242), Arg::Code(242)], Mods::default()).unwrap(),
            assemble("v_sub_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        ("v_add_f32(v1, v3 ^ v3)", vec![
            assemble("v_xor_b32", Some(Arg::V(2)), &[Arg::V(3), Arg::V(3)], Mods::default()).unwrap(),
            assemble("v_add_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        ("v_fma_f32(v1, 0.5 + 0.5, 1.0 - 1.0)", vec![
            assemble("v_add_f32", Some(Arg::V(2)), &[Arg::Code(240), Arg::Code(240)], Mods::default()).unwrap(),
            assemble("v_sub_f32", Some(Arg::V(4)), &[Arg::Code(242), Arg::Code(242)], Mods::default()).unwrap(),
            assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2), Arg::V(4)], Mods::default()).unwrap(),
        ]),
        ("v_mul_f32(v_mul_f32(v1, 2.0), 0.5)", vec![
            assemble("v_mul_f32", Some(Arg::V(2)), &[Arg::V(1), Arg::Code(244)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::Code(240)], Mods::default()).unwrap(),
        ]),
        ("v_sub_f32(v_add_f32(v1, 1.0), 1.0)", vec![
            assemble("v_add_f32", Some(Arg::V(2)), &[Arg::V(1), Arg::Code(242)], Mods::default()).unwrap(),
            assemble("v_sub_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::Code(242)], Mods::default()).unwrap(),
        ]),
        // Compile-time constant underflow (checks whether driver constant-folding flushes subnormals)
        ("v_mul_f32(lit min_norm, lit 0.5)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::Code(240)], Mods::default()).unwrap(),
        ]),
        ("v_sub_f32(lit min_norm+1ulp, lit min_norm)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x0080_0001)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_sub_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::V(4)], Mods::default()).unwrap(),
        ]),
        ("v_mul_f32(v_add_f32(lit min_norm, 0.0), 0.5)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_add_f32", Some(Arg::V(4)), &[Arg::V(2), Arg::Code(128)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(4), Arg::Code(240)], Mods::default()).unwrap(),
        ]),
        ("v_fma_f32(lit min_norm, lit 0.5, lit 0.0)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::Code(240), Arg::Code(128)], Mods::default()).unwrap(),
        ]),
        // Pre-rounding FTZ boundary (exact = 2^-126 - 2^-150, rounds to FLT_MIN) and legacy zero
        ("v_mul_f32(lit 0x3f7fffff, lit min_norm)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x3f7f_ffff)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::V(4)], Mods::default()).unwrap(),
        ]),
        ("v_mul_f32(lit -0x3f7fffff, lit min_norm)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0xbf7f_ffff)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::V(4)], Mods::default()).unwrap(),
        ]),
        ("v_fma_f32(lit 0x3f7fffff, lit min_norm, +0.0)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x3f7f_ffff)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_fma_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::V(4), Arg::Code(128)], Mods::default()).unwrap(),
        ]),
        ("v_mad_f32(lit 0x3f7fffff, lit min_norm, lit min_norm)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x3f7f_ffff)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0x0080_0000)], Mods::default()).unwrap(),
            assemble("v_mad_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::V(4), Arg::V(4)], Mods::default()).unwrap(),
        ]),
        ("v_mad_legacy_f32(+0.0, -1.0, -0.0)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x0000_0000)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(4)), &[Arg::Lit(0xbf80_0000)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(Arg::V(5)), &[Arg::Lit(0x8000_0000)], Mods::default()).unwrap(),
            assemble("v_mad_legacy_f32", Some(Arg::V(0)), &[Arg::V(2), Arg::V(4), Arg::V(5)], Mods::default()).unwrap(),
        ]),
        ("v_mul_f32(v1_min_norm, dyn 0x3f7fffff)", vec![
            assemble("v_mov_b32", Some(Arg::V(2)), &[Arg::Lit(0x3f7f_ffff)], Mods::default()).unwrap(),
            assemble("v_mul_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(2)], Mods::default()).unwrap(),
        ]),
        // Preserving ops
        ("v_min_f32(v1, v1)", vec![assemble("v_min_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(1)], Mods::default()).unwrap()]),
        ("v_max_f32(v1, v1)", vec![assemble("v_max_f32", Some(Arg::V(0)), &[Arg::V(1), Arg::V(1)], Mods::default()).unwrap()]),
        ("v_floor_f32(v1)", vec![assemble("v_floor_f32", Some(Arg::V(0)), &[Arg::V(1)], Mods::default()).unwrap()]),
        ("v_ceil_f32(v1)", vec![assemble("v_ceil_f32", Some(Arg::V(0)), &[Arg::V(1)], Mods::default()).unwrap()]),
        ("v_fract_f32(v1)", vec![assemble("v_fract_f32", Some(Arg::V(0)), &[Arg::V(1)], Mods::default()).unwrap()]),
    ];

    struct Nothing;
    impl pengvin_shader::gfx10::exec::Host for Nothing {
        fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
            false
        }
    }
    let mut wrong = Vec::new();
    for target in targets {
        card.set_target(target);
        for (label, insns) in &cases {
            let code = program(insns);
            let prog = Program::new(&code, false).unwrap().with_vgprs(16);
            let mut wave = Wave::new(0);
            wave.float_mode = start.float_mode;
            wave.s[usize::from(pengvin_shader::gfx10::exec::EXEC)] = u32::MAX;
            for &(reg, val) in &start.s {
                wave.s[usize::from(reg)] = val;
            }
            wave.v[1][..32].copy_from_slice(&lanes[..32]);
            wave.v[3][..32].copy_from_slice(&dyn_v3[..32]);
            let mut host = Nothing;
            let mut machine = pengvin_shader::gfx10::exec::Machine::new(&prog, wave, &mut host);
            machine.run().expect("interpreter runs");
            let end = card.wave(&code, &start, false).expect("card runs");
            for lane in 0..8 {
                let want = machine.wave.v[0][lane];
                let got = end.v[0][lane];
                if got != want {
                    wrong.push(format!(
                        "[{}] {label} lane {lane} (in={:#010x}): got {got:#010x}, want {want:#010x}",
                        describe_target(&target),
                        lanes[lane]
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "literal-identity FTZ mismatches:\n{}", wrong.join("\n"));
}

#[test]
#[ignore = "hardware: Vulkan compute with supported wave targets"]
fn a_load_of_the_code_by_an_index_nothing_bounds_reads_the_program_and_0_beside_it() {
    use Arg::{Code, S, V};
    let op = |name: &str, dst, src: &[Arg]| assemble(name, Some(dst), src, Mods::default()).unwrap();
    let code = program(&[
        vec![0xBE80_1F00], // s_getpc_b64 s[0:1]
        op("v_ashrrev_i32", V(3), &[Code(159), V(2)]),
        op("v_lshlrev_b64", V(4), &[Code(130), V(2)]),
        vec![0xD70F_6A04, 0x0002_0800], // v_add_co_u32 v4, vcc_lo, s0, v4
        op("v_add_co_ci_u32", V(5), &[S(1), V(5)]),
        vec![0xDC30_8000, 0x067D_0004], // global_load_dword v6, v[4:5], off
        vec![0xDC20_8001, 0x077D_0004], // global_load_ubyte v7, v[4:5], off offset:1
        vec![0xBF80_0000; 20],
    ]);
    let end = code.len() as i64 / 4;
    let indices: Vec<i32> = (-4..end as i32 + 4).chain([1 << 30, -(1 << 30), i32::MAX, i32::MIN, (1 << 30) + 3]).collect();
    let at = |i: i32| 1 + i64::from(i); // the pc is the second dword
    let want = |i: i32| match at(i) {
        d if (0..end).contains(&d) => u32::from_le_bytes(std::array::from_fn(|k| code[4 * d as usize + k])),
        _ => 0,
    };
    assert!(indices.iter().filter(|&&i| want(i) != 0).count() > 20);
    let mut card = card();
    let mut wrong = Vec::new();
    for target in require_targets(&card) {
        card.set_target(target);
        for some in indices.chunks(32) {
            let lanes = std::array::from_fn(|k| some[k % 32 % some.len()] as u32);
            let got = card.wave(&code, &Start { v: vec![(2, lanes)], ..Start::default() }, false).expect("runs");
            for (lane, &i) in some.iter().enumerate() {
                let (dword, byte) = (got.v[6][lane], got.v[7][lane]);
                if (dword, byte) != (want(i), want(i) >> 8 & 0xFF) {
                    wrong.push(format!("[{}] dword {}: {dword:#x}, byte 1 {byte:#x}, the program's {:#x}", describe_target(&target), at(i), want(i)));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
#[ignore = "hardware: Vulkan compute on a Wave64::Paired host"]
fn planned_wave64_compute_programs_match_the_console_on_the_card() {
    use pengvin_shader::gfx10::exec::{EXEC, Host, Machine};
    use pengvin_shader::spirv::Addresses;

    enum Item {
        I(Vec<u32>),
        Br(u32, &'static str),
        L(&'static str),
    }
    use Item::{Br, I, L};

    let op = |name: &str, dst: Option<Arg>, src: &[Arg]| {
        I(assemble(name, dst, src, Mods::default()).unwrap_or_else(|| panic!("assemble {name}")))
    };
    let sopp = |opcode: u32, imm: i16| vec![0xBF80_0000 | (opcode << 16) | u32::from(imm as u16)];
    let store = || {
        [
            op("v_lshlrev_b32", Some(Arg::V(4)), &[Arg::Code(130), Arg::V(0)]),
            op("v_add_nc_u32", Some(Arg::V(4)), &[Arg::S(0), Arg::V(4)]),
            op("v_mov_b32", Some(Arg::V(5)), &[Arg::S(1)]),
            // global_store_dword v[4:5], v2, off
            I(vec![0xDC70_8000, 0x007D_0000 | (2 << 8) | 4]),
        ]
    };
    let build = |mut items: Vec<Item>| -> Vec<u8> {
        items.extend(store());
        let mut at = HashMap::new();
        let mut pc = 0usize;
        for item in &items {
            match item {
                I(w) => pc += w.len(),
                Br(..) => pc += 1,
                L(name) => {
                    at.insert(*name, pc);
                }
            }
        }
        let mut out = Vec::new();
        for item in &items {
            match item {
                I(w) => out.extend_from_slice(w),
                Br(opcode, to) => {
                    let rel = at[to] as i64 - (out.len() as i64 + 1);
                    out.extend(sopp(*opcode, rel as i16));
                }
                L(_) => {}
            }
        }
        out.push(0xBF81_0000); // s_endpgm
        out.into_iter().flat_map(u32::to_le_bytes).collect()
    };
    let exec_diamond = |edge: u32| {
        build(vec![
            op("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
            op("v_cmp_lt_u32", None, &[Arg::Lit(edge), Arg::V(0)]),
            Br(0x08, "skip"), // s_cbranch_execz
            op("v_add_nc_u32", Some(Arg::V(2)), &[Arg::Code(135), Arg::V(0)]),
            op("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(128), Arg::V(2)]),
            L("skip"),
        ])
    };
    let saveexec_narrow = |edge: u32| {
        build(vec![
            op("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
            op("v_cmp_lt_u32", None, &[Arg::Lit(edge), Arg::V(0)]),
            op("s_and_saveexec_b64", Some(Arg::S(8)), &[Arg::S(106)]),
            op("v_add_nc_u32", Some(Arg::V(2)), &[Arg::Code(135), Arg::V(0)]),
            op("s_mov_b64", Some(Arg::S(126)), &[Arg::S(8)]),
        ])
    };
    let vcc_diamond = |edge: u32| {
        build(vec![
            op("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
            op("v_cmp_lt_u32", None, &[Arg::Lit(edge), Arg::V(0)]),
            Br(0x06, "skip"), // s_cbranch_vccz
            op("v_add_nc_u32", Some(Arg::V(2)), &[Arg::Code(135), Arg::V(0)]),
            L("skip"),
        ])
    };
    let has_paired_spirv = |spirv: &[u32]| -> (bool, bool, bool) {
        const OP_CAPABILITY: u32 = 17;
        const CAP_VULKAN_MEMORY_MODEL: u32 = 5345;
        const OP_CONSTANT: u32 = 43;
        const OP_VARIABLE: u32 = 59;
        const STORAGE_CLASS_WORKGROUP: u32 = 4;
        const OP_CONTROL_BARRIER: u32 = 224;
        const SCOPE_WORKGROUP: u32 = 2;
        let (mut vmm, mut wg_var, mut wg_barrier) = (false, false, false);
        let mut const_u32 = HashMap::new();
        let mut at = 5;
        while at < spirv.len() {
            let (opcode, len) = (spirv[at] & 0xffff, (spirv[at] >> 16) as usize);
            if len == 0 || at + len > spirv.len() {
                break;
            }
            match opcode {
                OP_CAPABILITY if len >= 2 && spirv[at + 1] == CAP_VULKAN_MEMORY_MODEL => vmm = true,
                OP_CONSTANT if len == 4 => {
                    const_u32.insert(spirv[at + 2], spirv[at + 3]);
                }
                OP_VARIABLE if len >= 4 && spirv[at + 3] == STORAGE_CLASS_WORKGROUP => wg_var = true,
                OP_CONTROL_BARRIER if len >= 2 && const_u32.get(&spirv[at + 1]) == Some(&SCOPE_WORKGROUP) => {
                    wg_barrier = true;
                }
                _ => {}
            }
            at += len;
        }
        (vmm, wg_var, wg_barrier)
    };

    let card = card();
    let paired_target = card
        .supported_targets()
        .into_iter()
        .find(|t| t.wave64 == Wave64::Paired)
        .expect("host must support a Wave64::Paired target");
    let target = Target {
        addresses: Addresses::Identity,
        ..paired_target
    };

    let mut wrexec_items = vec![
        op("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(128)]),
        op("v_cmp_gt_u32", None, &[Arg::Code(148), Arg::V(0)]),
        op("s_andn1_wrexec_b64", Some(Arg::S(8)), &[Arg::S(106)]),
        op("v_mov_b32", Some(Arg::V(2)), &[Arg::Code(133)]),
    ];
    wrexec_items.extend(store());
    wrexec_items.push(op("s_andn2_wrexec_b64", Some(Arg::S(10)), &[Arg::S(106)]));

    let cases: [(&str, Vec<u8>, u32, bool); 11] = [
        ("execz diamond, lanes > 20", exec_diamond(20), 128, true),
        ("execz diamond, lanes > 70", exec_diamond(70), 128, true),
        ("execz diamond, part wave 100", exec_diamond(50), 100, true),
        ("saveexec narrow, lanes > 20", saveexec_narrow(20), 128, true),
        ("saveexec narrow, high half only (> 40)", saveexec_narrow(40), 64, true),
        (
            "carry-in from compare",
            build(vec![
                op("v_cmp_gt_u32", None, &[Arg::Lit(40), Arg::V(0)]),
                op("v_add_co_ci_u32", Some(Arg::V(2)), &[Arg::Code(128), Arg::V(0)]),
            ]),
            64,
            true,
        ),
        (
            "uniform select into vcc (SCC 1)",
            build(vec![
                op("s_cmp_eq_u32", None, &[Arg::Code(128), Arg::Code(128)]),
                op("s_cselect_b64", Some(Arg::S(106)), &[Arg::Code(193), Arg::Code(128)]),
                op("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(128), Arg::V(0)]),
            ]),
            64,
            true,
        ),
        (
            "uniform select into vcc (SCC 0)",
            build(vec![
                op("s_cmp_lg_u32", None, &[Arg::Code(128), Arg::Code(128)]),
                op("s_cselect_b64", Some(Arg::S(106)), &[Arg::Code(193), Arg::Code(128)]),
                op("v_cndmask_b32", Some(Arg::V(2)), &[Arg::Code(128), Arg::V(0)]),
            ]),
            64,
            true,
        ),
        (
            "uniform readfirstlane with empty half",
            build(vec![
                op("v_mov_b32", Some(Arg::V(3)), &[Arg::Code(133)]),
                op("v_cmp_le_u32", None, &[Arg::Code(160), Arg::V(0)]),
                op("s_and_saveexec_b64", Some(Arg::S(8)), &[Arg::S(106)]),
                op("v_readfirstlane_b32", Some(Arg::S(10)), &[Arg::V(3)]),
                op("s_mov_b64", Some(Arg::S(126)), &[Arg::S(8)]),
                op("v_mov_b32", Some(Arg::V(2)), &[Arg::S(10)]),
            ]),
            64,
            true,
        ),
        ("wrexec-only exec writes", build(wrexec_items), 64, true),
        ("vccz diamond control (refused -> Paired)", vcc_diamond(20), 128, false),
    ];

    const SENTINEL: u32 = 0xDEAD_BEEF;
    let out_buf = card.runner.buffer(256 * 4).expect("output buffer");
    assert!(
        (out_buf.device_address as u32) <= u32::MAX - 1024,
        "output buffer low 32 bits must not wrap within 256 dwords"
    );
    let mut push = [0u32; 64];
    push[0] = out_buf.device_address as u32;
    push[1] = (out_buf.device_address >> 32) as u32;

    struct Zeros;
    impl Host for Zeros {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0);
            true
        }
    }

    for (name, code, threads, expect_planned) in cases {
        let options = ShaderOptions {
            stage: ShaderStage::Compute,
            target,
            wave64: true,
            vgprs: 16,
            workgroup_size: [threads, 1, 1],
            user_sgpr_count: 2,
            ..ShaderOptions::default()
        };
        let compiled = translate_gfx10_to_spirv(&code, &options)
            .unwrap_or_else(|e| panic!("{name}: translation failed: {e}"));
        let (vmm, wg_var, wg_barrier) = has_paired_spirv(&compiled.words);
        if expect_planned {
            assert!(
                !vmm && !wg_var && !wg_barrier,
                "{name}: expected wave plan (no VulkanMemoryModel/Workgroup var/Workgroup barrier), got vmm={vmm} wg_var={wg_var} wg_barrier={wg_barrier}"
            );
        } else {
            assert!(vmm, "{name}: expected refusal to stay Paired (VulkanMemoryModel)");
        }

        let pipeline = card
            .runner
            .pipeline_for_target(&compiled.words, true, &target)
            .unwrap_or_else(|e| panic!("{name}: pipeline creation failed: {e}"));
        let out_words = words(&out_buf, 256);
        out_words.fill(SENTINEL);
        card.runner
            .dispatch_title(pipeline, &push, [1, 1, 1])
            .unwrap_or_else(|e| panic!("{name}: dispatch failed: {e}"));
        card.runner.destroy(pipeline);

        let prog = Program::new(&code, true).expect("decode").with_vgprs(16);
        let mut expected = Vec::new();
        for wave_idx in 0..(threads as usize).div_ceil(64) {
            let mut start = Wave::new(0);
            start.s[usize::from(EXEC)] = u32::MAX;
            start.s[usize::from(EXEC) + 1] = u32::MAX;
            start.s[0] = 0x2000_0000;
            start.s[1] = 0;
            for (lane, dst) in start.v[0].iter_mut().enumerate().take(64) {
                *dst = (wave_idx * 64 + lane) as u32;
            }
            let mut host = Zeros;
            let mut machine = Machine::new(&prog, start, &mut host);
            machine.run().expect("console interpreter");
            expected.extend_from_slice(&machine.wave.v[2]);
        }
        expected.truncate(threads as usize);

        let got = &words(&out_buf, 256)[..threads as usize];
        assert_eq!(got, expected.as_slice(), "{name}: GPU output differs from console");
        let pad = &words(&out_buf, 256)[threads as usize..threads.next_multiple_of(64) as usize];
        assert!(
            pad.iter().all(|&w| w == SENTINEL),
            "{name}: padding lanes wrote past workgroup size ({pad:?})"
        );
    }

    card.runner.context().destroy_buffer_alloc(out_buf);
}
