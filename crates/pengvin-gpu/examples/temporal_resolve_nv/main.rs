//! NVIDIA (Indexed + Rebased) replay of screen probe temporal resolve (S22).
//!
//! Uses the fixtures of `examples/temporal_resolve` with arena offsets as addresses
//! and indexed image handles in set 0, as the runtime binds them.
//! `temporal_resolve_nv STOCK.spv CANDIDATE.spv [--random N] [--edges] [--mip N]
//! [--mip-witness] [--time] [--candidate-first]`
//! STOCK is the translator's export of compute 523 and CANDIDATE the production
//! export; both keep their literal samplers at slots 2 (nearest clamp) and 3
//! (linear clamp). Keep exported modules private.
//!
//! Witnesses, set in the environment: `TR_SWAP_SAMPLERS` swaps the two literal
//! sampler slots, `TR_BORDER_SLOT=N` gives slot N clamp-to-border addressing,
//! `TR_CLASS_WITNESS` relabels the R8_UINT history handle as F32,
//! `TR_WRONG_VIEW=1|2` points the history or depth input at another view. `TR_HASH` prints
//! a digest of the stock outputs per case, to count the cases a witness changes;
//! `TR_DUMP` prints every output at the first mismatching pixel.

#[allow(dead_code)]
#[path = "../temporal_resolve/fixtures.rs"]
mod fixtures;
mod images;

use fixtures::{Case, PASS, SCENE};
use images::{Out, inputs, outputs};
use pengvin_gpu::vk::ffi::*;
use pengvin_gpu::vk::harness::Runner;
use pengvin_gpu::vk::{VkBufferAlloc, VkContext, VkError};
use pengvin_shader::indexed_abi::{
    BINDING_GLOBALS, BINDING_SAMPLED_BASE, BINDING_SAMPLERS, BINDING_STORAGE_BASE, NUM_F32,
    NUM_U32, RuntimeGlobals, SDIM_2D, TOTAL_BINDINGS, UDIM_2D, encode_image_handle,
    sampled_binding, storage_binding,
};
use sha2::{Digest, Sha256};
use std::ptr::null;
use std::time::{Duration, Instant};

/// Addresses in the fixtures are offsets in the rebased arena.
pub const BASE: u64 = 0;
const ARENA: usize = 65536;
const SLOTS: u32 = 64;
const SAMPLERS: [[u32; 4]; 2] = [[0x92, 0x00c0_0000, 0x1400_0000, 0], [0x92, 0x00c0_0000, 0x1450_0000, 0]];

fn num_class(dxgi: u32) -> u32 {
    match dxgi {
        3 | 12 | 22 | 30 | 42 | 57 | 62 => NUM_U32,
        _ => NUM_F32,
    }
}

/// Image slots for one dispatch: handles go into the tables, views into set 0.
pub struct Slots {
    next: Vec<u32>,
    views: Vec<(u32, u32, VkImageView)>,
}

impl Slots {
    fn new() -> Self {
        Self { next: vec![1; TOTAL_BINDINGS as usize], views: Vec::new() }
    }
    fn take(&mut self, binding: u32, view: VkImageView) -> u32 {
        let slot = self.next[binding as usize];
        assert!(slot < SLOTS);
        self.next[binding as usize] += 1;
        self.views.push((binding, slot, view));
        slot
    }
    pub fn sampled(&mut self, view: VkImageView, dxgi: u32) -> [u32; 8] {
        let class = num_class(dxgi);
        let slot = self.take(sampled_binding(class, SDIM_2D), view);
        encode_image_handle(SDIM_2D, class, false, false, slot, 0)
    }
    pub fn storage(&mut self, view: VkImageView, dxgi: u32) -> [u32; 8] {
        let class = num_class(dxgi);
        let slot = self.take(storage_binding(class, UDIM_2D), view);
        encode_image_handle(SDIM_2D, class, true, false, slot, 0)
    }
    fn write(&self, ctx: &VkContext, set: VkDescriptorSet) {
        for &(binding, slot, view) in &self.views {
            let storage = binding >= BINDING_STORAGE_BASE;
            let info = VkDescriptorImageInfo { sampler: VK_NULL_HANDLE, imageView: view, imageLayout: VK_IMAGE_LAYOUT_GENERAL };
            let w = VkWriteDescriptorSet {
                sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                pNext: null(),
                dstSet: set,
                dstBinding: binding,
                dstArrayElement: slot,
                descriptorCount: 1,
                descriptorType: if storage { VK_DESCRIPTOR_TYPE_STORAGE_IMAGE } else { VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE },
                pImageInfo: &info,
                pBufferInfo: null(),
                pTexelBufferView: null(),
            };
            unsafe { (ctx.dev.update_descriptor_sets)(ctx.device, 1, &w, 0, null()) };
        }
    }
}

fn sampler(ctx: &VkContext, w: [u32; 4], border: bool) -> VkSampler {
    let field = |word: u32, at: u32, bits: u32| (word >> at) & ((1 << bits) - 1);
    assert_eq!(field(w[0], 0, 9), 0x92, "clamp to edge in U, V and W");
    let linear = field(w[2], 20, 2) == 1;
    assert_eq!(field(w[2], 22, 2), field(w[2], 20, 2));
    let filter = if linear { VK_FILTER_LINEAR } else { VK_FILTER_NEAREST };
    let address = if border { VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER } else { VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE };
    let ci = VkSamplerCreateInfo {
        sType: VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        pNext: null(),
        flags: 0,
        magFilter: filter,
        minFilter: filter,
        mipmapMode: VK_SAMPLER_MIPMAP_MODE_NEAREST,
        addressModeU: address,
        addressModeV: address,
        addressModeW: address,
        mipLodBias: 0.0,
        anisotropyEnable: 0,
        maxAnisotropy: 1.0,
        compareEnable: 0,
        compareOp: VK_COMPARE_OP_NEVER,
        minLod: field(w[1], 0, 12) as f32 / 256.0,
        maxLod: field(w[1], 12, 12) as f32 / 256.0,
        borderColor: VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK,
        unnormalizedCoordinates: 0,
    };
    let mut s = VK_NULL_HANDLE;
    VkError::check("vkCreateSampler", unsafe { (ctx.dev.create_sampler)(ctx.device, &ci, null(), &mut s) }).unwrap();
    s
}

/// Set 0 as the runtime lays it out: globals, samplers, sampled and storage arrays.
struct Set {
    layout: VkDescriptorSetLayout,
    /// Defined like the runner's layout, so it is compatible for binding and push constants.
    pipeline_layout: VkPipelineLayout,
    set: VkDescriptorSet,
    _globals: VkBufferAlloc,
}

fn create_set(ctx: &VkContext, arena: &VkBufferAlloc) -> Set {
    let partial = VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT | VK_DESCRIPTOR_BINDING_UPDATE_AFTER_BIND_BIT;
    let binding = |b: u32, t: i32, n: u32| VkDescriptorSetLayoutBinding {
        binding: b,
        descriptorType: t,
        descriptorCount: n,
        stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
        pImmutableSamplers: null(),
    };
    let mut bindings = vec![binding(BINDING_GLOBALS, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1), binding(BINDING_SAMPLERS, VK_DESCRIPTOR_TYPE_SAMPLER, SLOTS)];
    let mut flags = vec![0, partial];
    for b in BINDING_SAMPLED_BASE..TOTAL_BINDINGS {
        let t = if b < BINDING_STORAGE_BASE { VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE } else { VK_DESCRIPTOR_TYPE_STORAGE_IMAGE };
        bindings.push(binding(b, t, SLOTS));
        flags.push(partial);
    }
    let flags_info = VkDescriptorSetLayoutBindingFlagsCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO,
        pNext: null(),
        bindingCount: flags.len() as u32,
        pBindingFlags: flags.as_ptr(),
    };
    let info = VkDescriptorSetLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        pNext: (&raw const flags_info).cast(),
        flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_UPDATE_AFTER_BIND_POOL_BIT,
        bindingCount: bindings.len() as u32,
        pBindings: bindings.as_ptr(),
    };
    let mut layout = VK_NULL_HANDLE;
    VkError::check("vkCreateDescriptorSetLayout", unsafe { (ctx.dev.create_descriptor_set_layout)(ctx.device, &info, null(), &mut layout) }).unwrap();
    let sizes = [
        VkDescriptorPoolSize { r#type: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, descriptorCount: 1 },
        VkDescriptorPoolSize { r#type: VK_DESCRIPTOR_TYPE_SAMPLER, descriptorCount: SLOTS },
        VkDescriptorPoolSize { r#type: VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, descriptorCount: (BINDING_STORAGE_BASE - BINDING_SAMPLED_BASE) * SLOTS },
        VkDescriptorPoolSize { r#type: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, descriptorCount: (TOTAL_BINDINGS - BINDING_STORAGE_BASE) * SLOTS },
    ];
    let pool_info = VkDescriptorPoolCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        pNext: null(),
        flags: VK_DESCRIPTOR_POOL_CREATE_UPDATE_AFTER_BIND_BIT,
        maxSets: 1,
        poolSizeCount: sizes.len() as u32,
        pPoolSizes: sizes.as_ptr(),
    };
    let mut pool = VK_NULL_HANDLE;
    VkError::check("vkCreateDescriptorPool", unsafe { (ctx.dev.create_descriptor_pool)(ctx.device, &pool_info, null(), &mut pool) }).unwrap();
    let alloc = VkDescriptorSetAllocateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        pNext: null(),
        descriptorPool: pool,
        descriptorSetCount: 1,
        pSetLayouts: &layout,
    };
    let mut set = VK_NULL_HANDLE;
    VkError::check("vkAllocateDescriptorSets", unsafe { (ctx.dev.allocate_descriptor_sets)(ctx.device, &alloc, &mut set) }).unwrap();

    let coherent = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let globals = ctx.create_buffer(std::mem::size_of::<RuntimeGlobals>() as u64, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT, coherent, false).unwrap();
    let rg = RuntimeGlobals { arena_gpu_va: arena.device_address, space_size: ARENA as u64, flags: 0, _pad: 0, code_dir_va: 0, code_dir_mask: 0, _pad2: 0 };
    unsafe { std::ptr::write(globals.mapped.cast::<RuntimeGlobals>(), rg) };
    let buf = VkDescriptorBufferInfo { buffer: globals.buffer, offset: 0, range: std::mem::size_of::<RuntimeGlobals>() as u64 };
    let w = VkWriteDescriptorSet {
        sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        pNext: null(),
        dstSet: set,
        dstBinding: BINDING_GLOBALS,
        dstArrayElement: 0,
        descriptorCount: 1,
        descriptorType: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
        pImageInfo: null(),
        pBufferInfo: &buf,
        pTexelBufferView: null(),
    };
    unsafe { (ctx.dev.update_descriptor_sets)(ctx.device, 1, &w, 0, null()) };
    // TR_SWAP_SAMPLERS puts the linear clamp at slot 2 and the nearest clamp at slot 3.
    // TR_BORDER_SLOT=N gives slot N the same filter with clamp-to-border addressing.
    let border: Option<u32> = std::env::var("TR_BORDER_SLOT").ok().map(|v| v.parse().unwrap());
    for (k, s) in SAMPLERS.iter().enumerate() {
        let slot = if std::env::var_os("TR_SWAP_SAMPLERS").is_some() { 3 - k as u32 } else { k as u32 + 2 };
        let info = VkDescriptorImageInfo { sampler: sampler(ctx, *s, border == Some(slot)), imageView: VK_NULL_HANDLE, imageLayout: VK_IMAGE_LAYOUT_UNDEFINED };
        let w = VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: null(),
            dstSet: set,
            dstBinding: BINDING_SAMPLERS,
            dstArrayElement: slot,
            descriptorCount: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_SAMPLER,
            pImageInfo: &info,
            pBufferInfo: null(),
            pTexelBufferView: null(),
        };
        unsafe { (ctx.dev.update_descriptor_sets)(ctx.device, 1, &w, 0, null()) };
    }
    let range = VkPushConstantRange { stageFlags: VK_SHADER_STAGE_COMPUTE_BIT, offset: 0, size: 256 };
    let pli = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        pNext: null(),
        flags: 0,
        setLayoutCount: 1,
        pSetLayouts: &layout,
        pushConstantRangeCount: 1,
        pPushConstantRanges: &range,
    };
    let mut pipeline_layout = VK_NULL_HANDLE;
    VkError::check("vkCreatePipelineLayout", unsafe { (ctx.dev.create_pipeline_layout)(ctx.device, &pli, null(), &mut pipeline_layout) }).unwrap();
    Set { layout, pipeline_layout, set, _globals: globals }
}

fn module(path: &str) -> Vec<u32> {
    let bytes = std::fs::read(path).unwrap();
    let (words, extra) = bytes.as_chunks::<4>();
    assert!(extra.is_empty());
    let words: Vec<u32> = words.iter().copied().map(u32::from_le_bytes).collect();
    assert_eq!(words[0], 0x0723_0203);
    println!("{path}: {} words, SHA-256 {:x}", words.len(), Sha256::digest(&bytes));
    words
}

struct Replay<'a> {
    r: &'a Runner,
    arena: &'a VkBufferAlloc,
    set: &'a Set,
}

impl Replay<'_> {
    fn load(&self, d: &[u32]) {
        assert!(std::mem::size_of_val(d) <= ARENA);
        unsafe { std::ptr::copy_nonoverlapping(d.as_ptr(), self.arena.mapped.cast::<u32>(), d.len()) };
    }
    fn unchanged(&self, d: &[u32]) -> bool {
        let after = unsafe { std::slice::from_raw_parts(self.arena.mapped.cast::<u32>(), d.len()) };
        after == d
    }
    fn dispatch(&self, pipe: VkPipeline, groups: [u32; 3]) {
        let mut push = [0; 64];
        push[4] = BASE as u32 + SCENE as u32;
        push[5] = BASE as u32 + PASS as u32;
        self.r.dispatch_title_readback(pipe, &push, groups, self.set.set).unwrap();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert!(args.len() >= 2, "STOCK.spv CANDIDATE.spv [--random N] [--edges] [--mip N] [--mip-witness] [--time] [--candidate-first]");
    let (mut count, mut mip, mut timing, mut edges, mut witness, mut candidate_first) = (32, 0, false, false, false, false);
    let mut it = args[2..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--random" => count = it.next().unwrap().parse().unwrap(),
            "--mip" => mip = it.next().unwrap().parse().unwrap(),
            "--time" => timing = true,
            "--edges" => edges = true,
            "--mip-witness" => witness = true,
            "--candidate-first" => candidate_first = true,
            _ => panic!("unknown argument {a}"),
        }
    }
    assert!(mip <= 3 && count <= 65536);
    assert!(!timing || (mip == 0 && !edges), "timings use the fixed mip zero inputs");
    let shaders = [module(&args[0]), module(&args[1])];
    assert!(shaders[0] != shaders[1], "translator required for comparison");

    let ctx = VkContext::global().unwrap();
    let target = ctx.host().shader_target().unwrap();
    println!("{} {target:?}", ctx.device_name);
    let coherent = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let arena = ctx
        .create_buffer(ARENA as u64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, coherent, true)
        .unwrap();
    let set = create_set(ctx, &arena);
    let r = Runner::with_set_layouts(ctx, &[set.layout]).unwrap();
    let mut pipelines = [VK_NULL_HANDLE; 2];
    let order = if candidate_first { [1, 0] } else { [0, 1] };
    println!("pipeline creation order: {order:?}");
    for i in order {
        pipelines[i] = r.pipeline_for_target(&shaders[i], false, &target).unwrap();
    }
    let replay = Replay { r: &r, arena: &arena, set: &set };
    if witness {
        let stock = mip_witness(&replay, pipelines[0], "stock");
        let candidate = mip_witness(&replay, pipelines[1], "candidate");
        for ((off, a), (other, b)) in stock.iter().zip(&candidate) {
            assert_eq!(off, other);
            assert!(a == b, "mip witness mismatch at output {off:x}");
        }
        println!("PASS both mip states match across every output and guard");
        return;
    }
    let cases = if timing { fixtures::timed() } else { fixtures::cases(count, edges) };
    let mut compared = 0usize;
    for (i, &case) in cases.iter().enumerate() {
        compared += compare(&replay, pipelines, case, i, mip, timing);
    }
    for p in pipelines {
        r.destroy(p);
    }
    println!("{} cases matched, {compared} bytes, input mip {mip}", cases.len());
}

/// One input image with five levels, read through views of base level 1 and 2.
fn mip_witness(rp: &Replay, pipe: VkPipeline, name: &str) -> Vec<(u32, Vec<u8>)> {
    let c = fixtures::mip_witness();
    let incident = images::incident_mips(rp.r);
    let mut views = Vec::new();
    for base in [1u32, 2] {
        let range = VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, baseMipLevel: base, levelCount: 5 - base, baseArrayLayer: 0, layerCount: 1 };
        views.push(incident.create_custom_view(VK_IMAGE_VIEW_TYPE_2D, incident.format_info.vk_format, VkComponentMapping::default(), range).unwrap());
    }
    let mut snapshots = Vec::new();
    let mut all = Vec::new();
    for (k, &view) in views.iter().enumerate() {
        let mut d = c.words();
        fixtures::unit_exposure(&mut d);
        let mut slots = Slots::new();
        let _inputs = inputs(rp.r, c, &mut d, 0, &mut slots);
        let loc = (PASS + 0x1e0) / 4;
        d[loc..loc + 8].copy_from_slice(&slots.sampled(view, 67));
        let out = outputs(rp.r, c, &mut d, true, &mut slots);
        slots.write(rp.r.context(), rp.set.set);
        rp.load(&d);
        rp.dispatch(pipe, [1, 1, 1]);
        assert!(rp.unchanged(&d), "descriptor or constant buffer modified");
        for image in &out {
            let bytes = rp.r.read_image(&image.img).unwrap();
            check_writes(c, image, &bytes, false);
            all.push((image.off, bytes.clone()));
            if image.off == 0x2c0 {
                println!("{name} base mip {}, output 0x2c0 first pixel {:02x?}", k + 1, &bytes[..4]);
                snapshots.push(bytes);
            }
        }
    }
    let changed = snapshots[0].as_chunks::<4>().0.iter().zip(snapshots[1].as_chunks::<4>().0).filter(|(a, b)| a != b).count();
    assert_eq!(changed, 32, "{name} must distinguish both base mips across the full group");
    println!("PASS {name} mip witness: {changed} output pixels changed between base mip 1 and 2; all borders intact");
    all
}

fn compare(rp: &Replay, pipelines: [VkPipeline; 2], c: Case, i: usize, mip: u32, timing: bool) -> usize {
    let mut d = c.words();
    let mut slots = Slots::new();
    let _inputs = inputs(rp.r, c, &mut d, mip, &mut slots);
    if std::env::var_os("TR_CLASS_WITNESS").is_some() {
        // Relabel the R8_UINT history handle as F32: both modules must read the F32 binding at the same slot.
        let at = (PASS + 0x80) / 4;
        assert_eq!(d[at] >> 4 & 3, 1);
        d[at] &= !0x30;
    }
    if let Ok(v) = std::env::var("TR_WRONG_VIEW") {
        // Point one input at another bound view of the same class: 1 moves the R8_UINT
        // history (0x80) to 0xc0, 2 moves the depth history (0x20) to the normals (0x1c0).
        let (from, to) = match v.as_str() {
            "1" => (0xc0, 0x80),
            "2" => (0x1c0, 0x20),
            _ => panic!("TR_WRONG_VIEW is 1 or 2"),
        };
        let (from, to) = ((PASS + from) / 4, (PASS + to) / 4);
        assert_eq!(d[from] >> 4 & 3, d[to] >> 4 & 3, "same class");
        assert_ne!(d[from + 1], d[to + 1]);
        d[to + 1] = d[from + 1];
    }
    let extra = u32::from(!timing);
    let groups = [c.w.div_ceil(8) + extra, c.h.div_ceil(4) + extra, 1];
    let mut reference: Vec<Vec<u8>> = Vec::new();
    let mut kept = Vec::new();
    for (index, pipe) in pipelines.into_iter().enumerate() {
        let mut arm = Slots { next: slots.next.clone(), views: slots.views.clone() };
        let out = outputs(rp.r, c, &mut d, !timing, &mut arm);
        arm.write(rp.r.context(), rp.set.set);
        rp.load(&d);
        rp.dispatch(pipe, groups);
        assert!(rp.unchanged(&d), "case {i} modified a descriptor or constant buffer");
        let arm: Vec<Vec<u8>> = out.iter().map(|image| rp.r.read_image(&image.img).unwrap()).collect();
        for (j, image) in out.iter().enumerate() {
            let bytes = arm[j].clone();
            check_writes(c, image, &bytes, timing);
            if index == 0 {
                reference.push(bytes);
                continue;
            }
            let expected = &reference[j];
            if std::env::var_os("TR_DUMP").is_some()
                && let Some(k) = bytes.iter().zip(expected).position(|(a, b)| a != b)
            {
                let pixel = k / image.bytes;
                let (x, y) = (pixel as u32 % image.img.desc.width, pixel as u32 / image.img.desc.width);
                for (o, other) in out.iter().enumerate() {
                    let at = (y * other.img.desc.width + x) as usize * other.bytes;
                    if at + other.bytes <= arm[o].len() {
                        println!("DUMP {:x} ({x},{y}) stock {:02x?} candidate {:02x?}", other.off, &reference[o][at..][..other.bytes], &arm[o][at..][..other.bytes]);
                    }
                }
            }
            if let Some(k) = bytes.iter().zip(expected).position(|(a, b)| a != b) {
                let pixel = k / image.bytes;
                let stride = image.img.desc.width as usize;
                let at = pixel * image.bytes;
                let differing = bytes.chunks(image.bytes).zip(expected.chunks(image.bytes)).filter(|(a, b)| a != b).count();
                panic!(
                    "case {i} {} output {:x} ({},{}) expected {:02x?}, got {:02x?}; {differing} pixels differ",
                    c.name, image.off, pixel % stride, pixel / stride, &expected[at..][..image.bytes], &bytes[at..][..image.bytes]
                );
            }
        }
        kept.push(out);
    }
    if timing {
        time(rp, pipelines, groups, c.name);
    }
    if std::env::var_os("TR_HASH").is_some() {
        let mut h = Sha256::new();
        for r in &reference {
            h.update(r);
        }
        println!("HASH {i} {:x}", h.finalize());
    }
    reference.iter().map(Vec::len).sum()
}

fn witnessing() -> bool {
    ["TR_CLASS_WITNESS", "TR_BORDER_SLOT", "TR_SWAP_SAMPLERS", "TR_WRONG_VIEW"].iter().any(|v| std::env::var_os(v).is_some())
}

fn check_writes(c: Case, out: &Out, bytes: &[u8], timing: bool) {
    let (w, h) = c.dimensions(out.off);
    let mut writes = 0usize;
    for (idx, pixel) in bytes.chunks_exact(out.bytes).enumerate() {
        let x = idx as u32 % out.img.desc.width;
        let y = idx as u32 / out.img.desc.width;
        if pixel.iter().any(|b| *b != out.fill) {
            assert!(x < w && y < h, "{} wrote past output {:x} ({x},{y})", c.name, out.off);
            writes += 1;
        }
        if out.off == 0x220 && x < w && y < h && !timing && !witnessing() {
            let interior = x + 1 < w && y + 1 < h;
            let age = match c.name {
                "reject-depth" | "reject-empty" | "reject-normal" | "reject-material" | "reject-confidence" | "cut"
                | "outside" | "faded" | "weak-normal" => 1,
                "steady" | "no-confidence" | "aux-only" | "caustics-only" | "diffuse-only" | "limited" | "packed-off"
                | "all-black" | "history-black" => {
                    if interior { 6 } else { 1 }
                }
                "mixed-slow" | "mixed-fast" if c.w <= 64 => {
                    if interior && (x % 2 == 1) == (c.name == "mixed-slow") { 6 } else { 1 }
                }
                _ => continue,
            };
            assert_eq!(pixel[0] & 15, age, "{} age at ({x},{y})", c.name);
        }
    }
    if !c.filled() {
        let clear = match out.off {
            0x200 | 0x240 => true,
            0x280 | 0x2c0 if c.alias => true,
            0x280 | 0x2e0 => c.packed,
            0x2a0 | 0x2c0 => !c.packed,
            _ => false,
        };
        assert_eq!(writes, if clear { (w * h) as usize } else { 0 }, "{} clear mask {:x}", c.name, out.off);
    }
    if out.off == 0x200 {
        assert!(writes > 0, "{} never wrote depth", c.name);
    }
}

/// GPU microseconds per dispatch over `n` dispatches in one submission.
fn time_us(rp: &Replay, qpool: VkQueryPool, pipe: VkPipeline, groups: [u32; 3], n: u32) -> f64 {
    let ctx = rp.r.context();
    let mut push = [0u32; 64];
    push[4] = BASE as u32 + SCENE as u32;
    push[5] = BASE as u32 + PASS as u32;
    let layout = rp.set.pipeline_layout;
    ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
        unsafe {
            (ctx.dev.cmd_reset_query_pool)(cmd, qpool, 0, 2);
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
            (ctx.dev.cmd_bind_descriptor_sets)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &rp.set.set, 0, null());
            (ctx.dev.cmd_push_constants)(cmd, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 256, push.as_ptr().cast());
            (ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT, qpool, 0);
            for _ in 0..n {
                (ctx.dev.cmd_dispatch)(cmd, groups[0], groups[1], groups[2]);
                let mb = VkMemoryBarrier2 {
                    sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                    pNext: null(),
                    srcStageMask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                    srcAccessMask: VK_ACCESS_2_SHADER_WRITE_BIT,
                    dstStageMask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                    dstAccessMask: VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_SHADER_WRITE_BIT,
                };
                let dep = VkDependencyInfo {
                    sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                    pNext: null(),
                    dependencyFlags: 0,
                    memoryBarrierCount: 1,
                    pMemoryBarriers: &mb,
                    bufferMemoryBarrierCount: 0,
                    pBufferMemoryBarriers: null(),
                    imageMemoryBarrierCount: 0,
                    pImageMemoryBarriers: null(),
                };
                (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
            }
            (ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT, qpool, 1);
        }
        Ok(())
    })
    .unwrap();
    let mut ts = [0u64; 2];
    VkError::check("vkGetQueryPoolResults", unsafe {
        (ctx.dev.get_query_pool_results)(ctx.device, qpool, 0, 2, 16, ts.as_mut_ptr().cast(), 8, VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT)
    })
    .unwrap();
    ts[1].wrapping_sub(ts[0]) as f64 * f64::from(ctx.timestamp_period_ns) / 1000.0 / f64::from(n)
}

// A0 and A1 are separate submissions of the stock pipeline, bracketing B in both orders.
fn time(rp: &Replay, pipes: [VkPipeline; 2], groups: [u32; 3], name: &str) {
    let ctx = rp.r.context();
    let qpi = VkQueryPoolCreateInfo {
        sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
        pNext: null(),
        flags: 0,
        queryType: VK_QUERY_TYPE_TIMESTAMP,
        queryCount: 2,
        pipelineStatistics: 0,
    };
    let mut qpool = VK_NULL_HANDLE;
    VkError::check("vkCreateQueryPool", unsafe { (ctx.dev.create_query_pool)(ctx.device, &qpi, null(), &mut qpool) }).unwrap();
    let n = if name == "clear" { 64 } else { 16 };
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        for p in pipes {
            time_us(rp, qpool, p, groups, n);
        }
    }
    for round in 0..48 {
        let order = if round % 2 == 0 { [0, 1, 2, 2, 1, 0] } else { [2, 1, 0, 0, 1, 2] };
        let mut us = [0.0; 3];
        for arm in order {
            us[arm] += time_us(rp, qpool, pipes[usize::from(arm == 2)], groups, n) / 2.0;
        }
        println!("TRIPLE {name} {round} A0 {:.3} A1 {:.3} B {:.3}", us[0], us[1], us[2]);
    }
    unsafe { (ctx.dev.destroy_query_pool)(ctx.device, qpool, null()) };
}
