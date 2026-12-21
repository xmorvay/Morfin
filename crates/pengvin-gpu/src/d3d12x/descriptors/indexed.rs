//! Set 0 ([`pengvin_shader::indexed_abi`]): binding 0 globals, 1 samplers (slots 0-1 defaults, `2..LITERAL_SAMPLERS` the programs' own `S#`), 2..=28 sampled image arrays, 29..=63 storage image arrays.
//! Slot 0 of every image array is a 1x1 zeroed image: a released slot points back at it and is reused only once every list recording then is reset and the card passed those submissions ([`give_back`]).
//! Rewriting an entry a pending command buffer uses is outside the Vulkan spec (`UPDATE_UNUSED_WHILE_PENDING` covers only unused entries); the README's debt says what it costs.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use pengvin_probe::{Condvar, Mutex, MutexGuard};

use super::{ImageSlotWords, to_vk_sampler_desc};
use crate::d3d12x::backend::{NativeImageHandle, SamplerDesc, VkCommandBuffer, VkPipelineLayout};
use crate::d3d12x::textures::{self, ImageViewKey};
use crate::vk::context::DescriptorIndexing;
use crate::vk::descriptors::canonical_f32_bits;
use crate::vk::ffi::{
    VK_ACCESS_2_SHADER_READ_BIT, VK_ACCESS_2_SHADER_WRITE_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT,
    VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,
    VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
    VK_DESCRIPTOR_TYPE_SAMPLER, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
    VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, VK_FILTER_NEAREST, VK_FORMAT_D16_UNORM_S8_UINT,
    VK_FORMAT_D24_UNORM_S8_UINT, VK_FORMAT_D32_SFLOAT_S8_UINT, VK_FORMAT_R8_UINT, VK_FORMAT_R16_UINT,
    VK_FORMAT_R32_SINT, VK_FORMAT_R32_UINT, VK_FORMAT_R32G32B32A32_SFLOAT,
    VK_FORMAT_R32G32B32A32_SINT, VK_FORMAT_R32G32B32A32_UINT, VK_IMAGE_ASPECT_COLOR_BIT,
    VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT, VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT,
    VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_TILING_OPTIMAL, VK_IMAGE_TYPE_1D,
    VK_IMAGE_TYPE_2D, VK_IMAGE_TYPE_3D, VK_IMAGE_USAGE_SAMPLED_BIT, VK_IMAGE_USAGE_STORAGE_BIT,
    VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_VIEW_TYPE_1D, VK_IMAGE_VIEW_TYPE_1D_ARRAY,
    VK_IMAGE_VIEW_TYPE_2D, VK_IMAGE_VIEW_TYPE_2D_ARRAY, VK_IMAGE_VIEW_TYPE_3D,
    VK_IMAGE_VIEW_TYPE_CUBE, VK_IMAGE_VIEW_TYPE_CUBE_ARRAY, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
    VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_NULL_HANDLE,
    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_2_CLEAR_BIT,
    VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT, VK_QUEUE_FAMILY_IGNORED, VK_REMAINING_ARRAY_LAYERS,
    VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_MIPMAP_MODE_NEAREST,
    VK_SHARING_MODE_CONCURRENT,
    VK_SHARING_MODE_EXCLUSIVE, VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
    VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
    VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2, VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
    VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
    VkComponentMapping, VkDependencyInfo,
    VkDescriptorBufferInfo, VkDescriptorImageInfo, VkDescriptorPool,
    VkDescriptorSet, VkDescriptorSetLayout,
    VkDeviceMemory, VkExtent3D, VkFlags,
    VkFormat, VkImage, VkImageCreateInfo, VkImageMemoryBarrier2, VkImageSubresourceRange,
    VkImageView, VkImageViewCreateInfo, VkMemoryAllocateInfo, VkMemoryBarrier2,
    VkMemoryRequirements, VkSampler, VkWriteDescriptorSet,
};
use crate::vk::host::TitleMemory;
use crate::vk::{VkBufferAlloc, VkContext, VkError};
use pengvin_shader::indexed_abi::{
    BINDING_GLOBALS, BINDING_SAMPLED_BASE, BINDING_SAMPLERS, BINDING_STORAGE_BASE,
    IMG_FLAG_IS_CUBE_ARRAY, IMG_FLAG_IS_R32_ATOMIC, IMG_FLAG_IS_UAV, IMG_MAGIC_HI, IMG_MIN_LOD_WORD,
    IMG_SLOT_MASK, MAX_SAMPLED_IMAGES, MAX_STORAGE_IMAGES, NUM_COUNT, NUM_I32,
    NUM_U32, RuntimeGlobals, SDIM_1D, SDIM_1D_ARRAY, SDIM_2D_ARRAY, SDIM_2DMS, SDIM_2DMS_ARRAY,
    SDIM_3D, SDIM_COUNT, SDIM_CUBE, SDIM_CUBE_ARRAY, TOTAL_BINDINGS, UAV_B5G5R5A1, UDIM_1D,
    UDIM_1D_ARRAY, UDIM_2D_ARRAY, UDIM_2DMS, UDIM_2DMS_ARRAY, UDIM_3D, UDIM_COUNT, UFAM_I32_UNKNOWN,
    UFAM_R32I, UFAM_R32UI, UFAM_U32_UNKNOWN, dxgi_numeric_class, encode_image_handle, encode_sampler_handle,
    encode_sampler_handle_lod, sampled_binding, sampler_lod_words,
    sdim_to_udim, storage_binding, view_type_to_sdim,
};
const DEFAULT_LITERAL_SLOT: u32 = 0;
const DEFAULT_COMPARE_LITERAL_SLOT: u32 = 1;
const FIRST_LITERAL_SLOT: u32 = 2;
mod table;
pub(crate) use table::layout_description;
use table::{LITERAL_SAMPLERS,capacity,image_slots,sampler_slots,kind,set_layout,pool,allocate_set,descriptor,write,write_image};

/// Where the programs' own `S#` are kept, in [`object_store::shaders_dir`]: [`LITERALS_MAGIC`], then each `S#`
/// as four little-endian words followed by a comparison byte, in slot order starting at 2.
const LITERALS_FILE: &str = "literal-samplers.bin";
const LITERALS_MAGIC: &[u8; 8] = b"VLITSMP3";
const LITERAL_RECORD_SIZE: usize = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LiteralKey {
    ssharp: [u32; 4],
    compare: bool,
}

impl LiteralKey {
    fn default_slot(self) -> u32 {
        if self.compare {
            DEFAULT_COMPARE_LITERAL_SLOT
        } else {
            DEFAULT_LITERAL_SLOT
        }
    }

    fn sampler_or_default(self, sampler: Option<VkSampler>, defaults: [VkSampler; 2]) -> VkSampler {
        sampler.unwrap_or_else(|| defaults[self.default_slot() as usize])
    }
}

fn globals(memory: TitleMemory) -> RuntimeGlobals {
    let (arena_gpu_va, space_size) = match memory {
        TitleMemory::Identity => (0, 1 << 37),
        TitleMemory::Rebased { base, size } => (base, size),
    };
    RuntimeGlobals {
        arena_gpu_va,
        space_size,
        flags: 0,
        _pad: 0,
        code_dir_va: 0,
        code_dir_mask: 0,
        _pad2: 0,
    }
}

fn unsupported(indexing: &DescriptorIndexing, most: u32) -> Option<String> {
    let mut missing: Vec<String> = [
        (
            indexing.sampled_image_update_after_bind,
            "descriptorBindingSampledImageUpdateAfterBind",
        ),
        (
            indexing.storage_image_update_after_bind,
            "descriptorBindingStorageImageUpdateAfterBind",
        ),
        (
            indexing.update_unused_while_pending,
            "descriptorBindingUpdateUnusedWhilePending",
        ),
        (indexing.partially_bound, "descriptorBindingPartiallyBound"),
        (
            indexing.storage_image_multisample,
            "shaderStorageImageMultisample",
        ),
        (indexing.image_cube_array, "imageCubeArray"),
        (indexing.runtime_descriptor_array, "runtimeDescriptorArray"),
        (
            indexing.sampled_image_dynamic_indexing,
            "shaderSampledImageArrayDynamicIndexing",
        ),
        (
            indexing.storage_image_dynamic_indexing,
            "shaderStorageImageArrayDynamicIndexing",
        ),
        (
            indexing.sampled_image_non_uniform_indexing,
            "shaderSampledImageArrayNonUniformIndexing",
        ),
        (
            indexing.storage_image_non_uniform_indexing,
            "shaderStorageImageArrayNonUniformIndexing",
        ),
        (indexing.image_gather_extended, "shaderImageGatherExtended"),
        (indexing.resource_min_lod, "shaderResourceMinLod"),
    ]
    .into_iter()
    .filter(|&(on, _)| !on)
    .map(|(_, feature)| feature.to_owned())
    .collect();
    let l = &indexing.limits;
    let samplers = sampler_slots(most);
    let sampled = image_slots(VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, most);
    let storage = image_slots(VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, most);
    // a sampler is a descriptor but not a resource
    let resources = 1 + sampled + storage;
    let all = resources + samplers;
    missing.extend(
        [
            (
                "maxPerStageDescriptorUpdateAfterBindUniformBuffers",
                l.maxPerStageDescriptorUpdateAfterBindUniformBuffers,
                1,
            ),
            (
                "maxDescriptorSetUpdateAfterBindUniformBuffers",
                l.maxDescriptorSetUpdateAfterBindUniformBuffers,
                1,
            ),
            (
                "maxPerStageDescriptorUpdateAfterBindSamplers",
                l.maxPerStageDescriptorUpdateAfterBindSamplers,
                samplers,
            ),
            (
                "maxDescriptorSetUpdateAfterBindSamplers",
                l.maxDescriptorSetUpdateAfterBindSamplers,
                samplers,
            ),
            (
                "maxPerStageDescriptorUpdateAfterBindSampledImages",
                l.maxPerStageDescriptorUpdateAfterBindSampledImages,
                sampled,
            ),
            (
                "maxDescriptorSetUpdateAfterBindSampledImages",
                l.maxDescriptorSetUpdateAfterBindSampledImages,
                sampled,
            ),
            (
                "maxPerStageDescriptorUpdateAfterBindStorageImages",
                l.maxPerStageDescriptorUpdateAfterBindStorageImages,
                storage,
            ),
            (
                "maxDescriptorSetUpdateAfterBindStorageImages",
                l.maxDescriptorSetUpdateAfterBindStorageImages,
                storage,
            ),
            (
                "maxPerStageUpdateAfterBindResources",
                l.maxPerStageUpdateAfterBindResources,
                resources,
            ),
            (
                "maxUpdateAfterBindDescriptorsInAllPools",
                l.maxUpdateAfterBindDescriptorsInAllPools,
                all,
            ),
        ]
        .into_iter()
        .filter(|&(_, limit, need)| limit < need)
        .map(|(name, limit, need)| format!("{name} of {need}, not {limit}")),
    );
    (!missing.is_empty()).then(|| format!("indexed descriptors need {}", missing.join(", ")))
}

/// The DXGI format a handle is classed by: a stencil plane is `R8_UINT` (62).
fn handle_format(key: ImageViewKey, vk_format: crate::d3d12x::backend::VkFormat) -> u32 {
    let vk_format = vk_format as VkFormat;
    let stencil = key.is_stencil()
        || vk_format == VK_FORMAT_R8_UINT
        || matches!(
            vk_format,
            VK_FORMAT_D16_UNORM_S8_UINT
                | VK_FORMAT_D24_UNORM_S8_UINT
                | VK_FORMAT_D32_SFLOAT_S8_UINT
        ) && matches!(key.dxgi_format, 60..=62);
    if stencil { 62 } else { key.dxgi_format }
}

fn storage_class(key: ImageViewKey, vk_format: crate::d3d12x::backend::VkFormat) -> (u32, u32) {
    if key.dxgi_format == 86 && vk_format == VK_FORMAT_R16_UINT as u32 {
        return (UAV_B5G5R5A1, UFAM_U32_UNKNOWN);
    }
    let class = dxgi_numeric_class(handle_format(key, vk_format));
    (class, class)
}

use table::set_extent;

fn storage_handle(
    dim: u32,
    class: u32,
    slot: u32,
    atomic: u32,
    extent: [u32; 2],
    base_mip: u32,
) -> [u32; 8] {
    let mut words = encode_image_handle(dim, class, true, false, slot, atomic);
    set_extent(&mut words, extent, base_mip);
    words
}

fn sampled_handle(dim: u32, class: u32, slot: u32, extent: [u32; 2], key: ImageViewKey) -> [u32; 8] {
    let mut words = encode_image_handle(dim, class, false, dim == SDIM_CUBE_ARRAY, slot, 0);
    set_extent(&mut words, extent, key.base_mip);
    let min_lod = (f32::from_bits(key.min_lod) - key.base_mip as f32).max(0.0);
    words[IMG_MIN_LOD_WORD] = (min_lod.clamp(0.0, 4095.0 / 256.0) * 256.0).round() as u32;
    words
}

pub(crate) fn is_image_handle(words: &[u32; 8]) -> bool {
    let w0 = words[0];
    if w0 >> 16 != IMG_MAGIC_HI
        || w0 & 0xFE00 != 0
        || w0 & 0xF >= SDIM_COUNT
        || words[5..] != [0; 3]
    {
        return false;
    }
    let [_, slots, dimensions, mip, min_lod, ..] = *words;
    let class = (w0 >> 4) & 3;
    let dim = w0 & 0xF;
    let storage = w0 & IMG_FLAG_IS_UAV != 0;
    let mask = match dim {
        SDIM_1D | SDIM_1D_ARRAY => 0xFFF,
        _ => 0x0FFF_CFFF,
    };
    if dimensions & !mask != 0 || mip & !0xF000 != 0 {
        return false;
    }
    let slot = slots & IMG_SLOT_MASK;
    if storage {
        let atomic = slot >> 16;
        w0 & IMG_FLAG_IS_CUBE_ARRAY == 0
            && (1..MAX_STORAGE_IMAGES).contains(&(slot & 0xFFFF))
            && (class != UAV_B5G5R5A1 || atomic == 0)
            && (w0 & IMG_FLAG_IS_R32_ATOMIC != 0) == (atomic != 0)
            && min_lod == 0
    } else {
        class < NUM_COUNT
            && w0 & IMG_FLAG_IS_R32_ATOMIC == 0
            && (1..MAX_SAMPLED_IMAGES).contains(&slot)
            && min_lod < 4096
    }
}

/// Whether a storage handle's word 0 is of a stencil plane, which reads as `NUM_U32`.
fn stencil_handle(w0: u32) -> bool {
    w0 >> 16 == IMG_MAGIC_HI && w0 & IMG_FLAG_IS_UAV != 0 && (w0 >> 4) & 3 == NUM_U32
}

/// [`sampler_lod_words`] of `desc`: its LOD range as u4.8 and its bias as s6.8.
fn lod_words(desc: &crate::vk::SamplerDesc) -> [u32; 2] {
    let u48 = |bits: u32| (f32::from_bits(bits).clamp(0.0, 4095.0 / 256.0) * 256.0).round() as u32;
    let bias = (f32::from_bits(desc.mip_lod_bias_bits).clamp(-32.0, 8191.0 / 256.0) * 256.0).round()
        as i32 as u32;
    sampler_lod_words(
        u48(desc.min_lod_bits),
        u48(desc.max_lod_bits),
        bias,
        desc.unnormalized_coordinates,
    )
}

fn dummy_view(binding: u32) -> (usize, u32, VkFormat, u32) {
    if binding < BINDING_STORAGE_BASE {
        let array = binding - BINDING_SAMPLED_BASE;
        let format = match array / SDIM_COUNT {
            NUM_U32 => VK_FORMAT_R32G32B32A32_UINT,
            NUM_I32 => VK_FORMAT_R32G32B32A32_SINT,
            _ => VK_FORMAT_R32G32B32A32_SFLOAT,
        };
        let (image, view_type, layers) = match array % SDIM_COUNT {
            SDIM_1D => (0, VK_IMAGE_VIEW_TYPE_1D, 1),
            SDIM_3D => (2, VK_IMAGE_VIEW_TYPE_3D, 1),
            SDIM_CUBE => (1, VK_IMAGE_VIEW_TYPE_CUBE, 6),
            SDIM_1D_ARRAY => (0, VK_IMAGE_VIEW_TYPE_1D_ARRAY, 1),
            SDIM_2D_ARRAY => (1, VK_IMAGE_VIEW_TYPE_2D_ARRAY, 1),
            SDIM_CUBE_ARRAY => (1, VK_IMAGE_VIEW_TYPE_CUBE_ARRAY, 6),
            SDIM_2DMS => (3, VK_IMAGE_VIEW_TYPE_2D, 1),
            SDIM_2DMS_ARRAY => (3, VK_IMAGE_VIEW_TYPE_2D_ARRAY, 1),
            _ => (1, VK_IMAGE_VIEW_TYPE_2D, 1),
        };
        return (image, view_type, format, layers);
    }
    let array = binding - BINDING_STORAGE_BASE;
    let (r32, format) = match array / UDIM_COUNT {
        UFAM_U32_UNKNOWN => (0, VK_FORMAT_R32G32B32A32_UINT),
        UFAM_I32_UNKNOWN => (0, VK_FORMAT_R32G32B32A32_SINT),
        UFAM_R32UI => (4, VK_FORMAT_R32_UINT),
        UFAM_R32I => (4, VK_FORMAT_R32_SINT),
        _ => (0, VK_FORMAT_R32G32B32A32_SFLOAT),
    };
    let (image, view_type) = match array % UDIM_COUNT {
        UDIM_1D => (0, VK_IMAGE_VIEW_TYPE_1D),
        UDIM_3D => (2, VK_IMAGE_VIEW_TYPE_3D),
        UDIM_1D_ARRAY => (0, VK_IMAGE_VIEW_TYPE_1D_ARRAY),
        UDIM_2D_ARRAY => (1, VK_IMAGE_VIEW_TYPE_2D_ARRAY),
        UDIM_2DMS => (3, VK_IMAGE_VIEW_TYPE_2D),
        UDIM_2DMS_ARRAY => (3, VK_IMAGE_VIEW_TYPE_2D_ARRAY),
        _ => (1, VK_IMAGE_VIEW_TYPE_2D),
    };
    (r32 + image, view_type, format, 1)
}

struct Slots {
    most: u32,
    next: HashMap<u32, u32>,
    free: HashMap<u32, Vec<u32>>,
    retired: Arc<Mutex<Vec<(u32, u32)>>>,
    views: HashMap<VkImageView, Vec<(u32, u32)>>,
    samplers: HashMap<crate::vk::SamplerDesc, (VkSampler, u32)>,
    literals: HashMap<LiteralKey, u32>,
    next_literal: u32,
    live: HashMap<u32, u64>,
    full: HashMap<u32, u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ArraySlots {
    pub live: u64,
    pub held: u64,
    pub capacity: u64,
    pub full: u64,
}

impl Slots {
    fn new(most: u32) -> Self {
        Self {
            most,
            next: HashMap::new(),
            free: HashMap::new(),
            retired: Arc::default(),
            views: HashMap::new(),
            samplers: HashMap::new(),
            literals: HashMap::new(),
            next_literal: FIRST_LITERAL_SLOT,
            live: HashMap::new(),
            full: HashMap::new(),
        }
    }

    fn census(&self, binding: u32) -> ArraySlots {
        let given = u64::from(self.next.get(&binding).copied().unwrap_or(1).saturating_sub(1));
        let live = self.live.get(&binding).copied().unwrap_or(0);
        let free = self.free.get(&binding).map_or(0, Vec::len) as u64;
        let retired = self
            .retired
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(b, _)| b == binding)
            .count() as u64;
        ArraySlots {
            live,
            held: given.saturating_sub(live + free + retired),
            capacity: u64::from(capacity(binding, self.most)),
            full: self.full.get(&binding).copied().unwrap_or(0),
        }
    }

    fn image(&mut self, view: VkImageView, binding: u32) -> Option<(u32, bool)> {
        if let Some(&(_, slot)) = self
            .views
            .get(&view)
            .and_then(|held| held.iter().find(|&&(b, _)| b == binding))
        {
            return Some((slot, false));
        }
        for (binding, slot) in self
            .retired
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            self.free.entry(binding).or_default().push(slot);
        }
        let slot = match self.free.get_mut(&binding).and_then(Vec::pop) {
            Some(slot) => slot,
            None => {
                let next = self.next.entry(binding).or_insert(1);
                if *next >= capacity(binding, self.most) {
                    *self.full.entry(binding).or_default() += 1;
                    return None;
                }
                let slot = *next;
                *next += 1;
                slot
            }
        };
        self.views.entry(view).or_default().push((binding, slot));
        *self.live.entry(binding).or_default() += 1;
        Some((slot, true))
    }

    fn release(&mut self, view: VkImageView) -> Vec<(u32, u32)> {
        let freed = self.views.remove(&view).unwrap_or_default();
        for &(binding, _) in &freed {
            if let Some(live) = self.live.get_mut(&binding) {
                *live = live.saturating_sub(1);
            }
        }
        freed
    }

    fn repoint(&mut self, old: VkImageView, new: VkImageView) -> Vec<(u32, u32)> {
        if old == new {
            return Vec::new();
        }
        let moved = self.views.remove(&old).unwrap_or_default();
        if !moved.is_empty() {
            self.views.entry(new).or_default().extend(&moved);
        }
        moved
    }

    fn retiring(&self, freed: Vec<(u32, u32)>) -> Retiring {
        Retiring {
            freed,
            retired: self.retired.clone(),
        }
    }

    fn next_sampler(&self) -> u32 {
        LITERAL_SAMPLERS + self.samplers.len() as u32
    }

    /// `key`'s slot among the programs' own, and whether it was given just now. `None` when full: the program reads the default sampler's slot, not remembered past this run.
    fn literal(&mut self, key: LiteralKey) -> Option<(u32, bool)> {
        if let Some(&slot) = self.literals.get(&key) {
            return Some((slot, false));
        }
        let slot = self.next_literal;
        if slot >= LITERAL_SAMPLERS {
            return None;
        }
        self.next_literal += 1;
        self.literals.insert(key, slot);
        Some((slot, true))
    }

    fn unmade(&mut self, key: LiteralKey) {
        self.literals.remove(&key);
        self.next_literal -= 1;
    }

    /// The `i`th kept `S#` takes slot `i + FIRST_LITERAL_SLOT` whatever became of those before it, as the programs that run remembered read them.
    fn rekept(&mut self, key: LiteralKey, made: bool) -> Option<u32> {
        let slot = self.next_literal;
        if slot >= LITERAL_SAMPLERS {
            return None;
        }
        self.next_literal += 1;
        if made {
            self.literals.entry(key).or_insert(slot);
        }
        Some(slot)
    }
}

#[derive(Default)]
struct KeptFile {
    file: Option<std::fs::File>,
    backup: Option<std::path::PathBuf>,
    next_slot: u32,
    pending: BTreeMap<u32, LiteralKey>,
    stopped: Option<fn()>,
}

impl KeptFile {
    fn append(&mut self, slot: u32, key: LiteralKey) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        self.pending.insert(slot, key);
        while let Some(key) = self.pending.remove(&self.next_slot) {
            // each slot must survive a crash before the next one is written
            let written = file
                .write_all(&literal_record(key))
                .and_then(|()| file.sync_data())
                .and_then(|()| match &self.backup {
                    Some(path) => checkpoint(path, file),
                    None => Ok(()),
                });
            if let Err(e) = written {
                tracing::warn!(err = %e, "indexed descriptors: literal samplers no longer kept");
                self.stop();
                self.file = None;
                self.pending.clear();
                return;
            }
            self.next_slot += 1;
        }
    }

    fn waiting_for(&self, slot: u32) -> bool {
        self.file.is_some() && self.next_slot <= slot
    }

    fn stop(&mut self) {
        if let Some(stopped) = self.stopped.take() {
            stopped();
        }
    }
}

#[derive(Default)]
struct LiteralLedger {
    file: Mutex<KeptFile>,
    changed: Condvar,
}

impl LiteralLedger {
    fn intern(
        &self,
        slots: &Mutex<Slots>,
        key: LiteralKey,
        make: impl FnOnce(u32) -> bool,
    ) -> Result<u32, (u32, &'static str)> {
        let placed = {
            let mut slots = slots.lock().unwrap_or_else(|e| e.into_inner());
            match slots.literal(key) {
                Some((slot, new)) if !new || make(slot) => Ok((slot, new)),
                Some(_) => {
                    slots.unmade(key);
                    Err("a program's own sampler is not made and reads the default sampler")
                }
                None => {
                    tracing::warn!("indexed descriptors: literal sampler slots full");
                    Err(
                        "a program's own sampler finds the literal sampler slots full and reads the default sampler",
                    )
                }
            }
        };
        let (slot, new) = placed.inspect_err(|_| {
            self.file.lock().unwrap_or_else(|e| e.into_inner()).stop();
        }).map_err(|why| (key.default_slot(), why))?;
        self.keep(slot, new.then_some(key));
        Ok(slot)
    }

    fn keep(&self, slot: u32, new: Option<LiteralKey>) {
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = new {
            file.append(slot, key);
            self.changed.notify_all();
        }
        self.wait_for(file, slot);
    }

    fn wait_for(&self, file: MutexGuard<'_, KeptFile>, slot: u32) {
        // even a second caller for the same slot must wait before it can save a program ID
        let _file = self
            .changed
            .wait_while(file, |file| file.waiting_for(slot))
            .unwrap_or_else(|e| e.into_inner());
    }

    #[cfg(test)]
    fn unlock(&self) {
        if let Some(file) = self.file.lock().unwrap_or_else(|e| e.into_inner()).file.as_ref() {
            let _ = file.unlock();
        }
    }
}

/// Released slots (pointed at their array's dummy) return to [`Slots`] only once every command buffer recording now is reset or released and the card passed every submission made by now (the sweep reads each lane's point under its lock).
/// Not since 0: a list the title closed once and keeps would hold every slot released after it opened, and a streamed tour releases more 1D textures than the 1D array holds, so it would fill.
fn give_back(retiring: Retiring) {
    crate::d3d12x::sync::retire_since(retiring, crate::d3d12x::sync::now());
}

struct Retiring {
    freed: Vec<(u32, u32)>,
    retired: Arc<Mutex<Vec<(u32, u32)>>>,
}

impl Drop for Retiring {
    fn drop(&mut self) {
        let mut retired = self.retired.lock().unwrap_or_else(|e| e.into_inner());
        retired.append(&mut self.freed);
        #[cfg(test)]
        {
            drop(retired);
            drop(SLOTS_DROPPED.0.lock().unwrap_or_else(|e| e.into_inner()));
            SLOTS_DROPPED.1.notify_all();
        }
    }
}

#[cfg(test)]
static SLOTS_DROPPED: (Mutex<()>, pengvin_probe::Condvar) = (Mutex::new(()), pengvin_probe::Condvar::new());

#[derive(Clone, Copy)]
struct LiteralFile<'a> {
    path: &'a Path,
    lost: fn() -> bool,
    held_elsewhere: fn(),
    stopped: fn(),
}

impl LiteralFile<'_> {
    fn open(&self) -> (Vec<LiteralKey>, Option<std::fs::File>) {
        let (kept, file) = open_literals(self.path, self.lost, self.held_elsewhere);
        if file.is_none() {
            (self.stopped)();
        }
        (kept, file)
    }
}

pub(crate) struct IndexedDescriptors {
    ctx: &'static VkContext,
    set_layout: VkDescriptorSetLayout,
    set: VkDescriptorSet,
    dummies: Vec<VkImageView>,
    dummy_images: Vec<VkImage>,
    default_samplers: [VkSampler; 2],
    slots: Mutex<Slots>,
    ledger: LiteralLedger,
}

impl IndexedDescriptors {
    pub(crate) fn new(ctx: &'static VkContext) -> Result<Self, VkError> {
        let path = crate::d3d12x::object_store::shaders_dir().join(LITERALS_FILE);
        let literals = Some(LiteralFile {
            path: &path,
            lost: crate::d3d12x::object_store::new_sampler_generation,
            held_elsewhere: crate::d3d12x::object_store::forget_here,
            stopped: crate::d3d12x::object_store::stop_keeping,
        });
        Self::with_most(ctx, u32::MAX, literals)
    }

    fn with_most(
        ctx: &'static VkContext,
        most: u32,
        literals: Option<LiteralFile>,
    ) -> Result<Self, VkError> {
        if let Some(why) = unsupported(&ctx.descriptor_indexing, most) {
            return Err(VkError::Unsupported(why));
        }
        let mut made = Made::default();
        let set = made.set_0(ctx, most).inspect_err(|_| made.destroy(ctx))?;
        tracing::info!(bindings = TOTAL_BINDINGS, "indexed descriptors: set 0 made");
        let mut set_0 = Self {
            ctx,
            set_layout: made.set_layout,
            set,
            dummies: made.views,
            dummy_images: made.images.iter().map(|&(image, _)| image).collect(),
            default_samplers: made.default_samplers,
            slots: Mutex::new(Slots::new(most)),
            ledger: LiteralLedger::default(),
        };
        if let Some(literals) = literals {
            set_0.keep_literals(literals);
        }
        Ok(set_0)
    }

    fn keep_literals(&mut self, literals: LiteralFile) {
        let (kept, file) = literals.open();
        let slots = self.slots.get_mut().unwrap_or_else(|e| e.into_inner());
        for &key in &kept {
            let ssharp = key.ssharp;
            let sampler = literal_sampler(self.ctx, key, |why| {
                report_sampler_approximation(why, format_args!("literal S# {ssharp:08x?}"));
            });
            let Some(slot) = slots.rekept(key, sampler.is_some()) else {
                tracing::warn!("indexed descriptors: literal sampler slots full");
                break;
            };
            write_image(
                self.ctx,
                self.set,
                BINDING_SAMPLERS,
                slot,
                VK_DESCRIPTOR_TYPE_SAMPLER,
                key.sampler_or_default(sampler, self.default_samplers),
                VK_NULL_HANDLE,
            );
        }
        tracing::info!(
            literal_samplers = kept.len(),
            persistent = file.is_some(),
            "indexed descriptors: literal samplers"
        );
        *self.ledger.file.get_mut().unwrap_or_else(|e| e.into_inner()) = KeptFile {
            stopped: file.as_ref().map(|_| literals.stopped),
            backup: Some(literals.path.to_owned()),
            file,
            next_slot: slots.next_literal,
            ..KeptFile::default()
        };
    }

    pub(crate) fn set_layouts(&self) -> &[VkDescriptorSetLayout] {
        std::slice::from_ref(&self.set_layout)
    }

    pub(crate) fn layout_description(&self) -> Vec<u8> {
        let most = self.slots.lock().unwrap_or_else(|e| e.into_inner()).most;
        layout_description(most)
    }

    #[inline]
    pub(crate) fn bind(&self, cmd: VkCommandBuffer, bind_point: u32, layout: VkPipelineLayout) {
        table::bind(self.ctx,self.set,cmd,bind_point,layout);
    }

    pub(crate) fn sampled_image_slot(
        &self,
        view: VkImageView,
        key: ImageViewKey,
        vk_format: crate::d3d12x::backend::VkFormat,
        samples: u32,
        extent: [u32; 2],
    ) -> Option<ImageSlotWords> {
        let dim = view_type_to_sdim(key.view_type, samples > 1);
        let class = dxgi_numeric_class(handle_format(key, vk_format));
        let slot = self.image_slot(view, sampled_binding(class, dim))?;
        let words = sampled_handle(dim, class, slot, extent, key);
        Some(ImageSlotWords { slot: words })
    }

    pub(crate) fn storage_image_slot(
        &self,
        view: VkImageView,
        atomic_view: Option<VkImageView>,
        key: ImageViewKey,
        vk_format: crate::d3d12x::backend::VkFormat,
        samples: u32,
        extent: [u32; 2],
    ) -> Option<ImageSlotWords> {
        let dim = view_type_to_sdim(key.view_type, samples > 1);
        let udim = sdim_to_udim(dim);
        let (class, family) = storage_class(key, vk_format);
        let slot = self.image_slot(view, storage_binding(family, udim))?;
        let atomic_family = if class == NUM_I32 {
            UFAM_R32I
        } else {
            UFAM_R32UI
        };
        let atomic = atomic_view
            .and_then(|atomic| self.image_slot(atomic, storage_binding(atomic_family, udim)))
            .unwrap_or(0);
        let words = storage_handle(dim, class, slot, atomic, extent, key.base_mip);
        Some(ImageSlotWords { slot: words })
    }

    fn image_slot(&self, view: VkImageView, binding: u32) -> Option<u32> {
        if view == VK_NULL_HANDLE {
            return None;
        }
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let Some((slot, new)) = slots.image(view, binding) else {
            tracing::warn!(binding, "indexed descriptors: image array full");
            return None;
        };
        if new {
            write_image(
                self.ctx,
                self.set,
                binding,
                slot,
                kind(binding),
                VK_NULL_HANDLE,
                view,
            );
        }
        Some(slot)
    }

    pub(crate) fn sampler_slot(&self, desc: &SamplerDesc) -> (VkSampler, [u32; 4]) {
        let mut desc = to_vk_sampler_desc(desc);
        indexed_reduction(
            &mut desc,
            self.ctx.sampler_filter_minmax,
            self.ctx.filter_minmax_image_component_mapping,
            |why| report_sampler_approximation(why, format_args!("indexed sampler")),
        );
        let lod = lod_words(&desc);
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(sampler, slot)) = slots.samplers.get(&desc) {
            return (sampler, encode_sampler_handle_lod(slot, lod));
        }
        let slot = slots.next_sampler();
        if slot >= sampler_slots(slots.most) {
            tracing::warn!("indexed descriptors: sampler array full");
            return (VK_NULL_HANDLE, encode_sampler_handle(0));
        }
        let sampler = match self.ctx.sampler_ssharp(&desc) {
            Ok((sampler, _)) => sampler,
            Err(e) => {
                tracing::warn!(err = %e, "indexed descriptors: sampler not made");
                return (VK_NULL_HANDLE, encode_sampler_handle(0));
            }
        };
        write_image(
            self.ctx,
            self.set,
            BINDING_SAMPLERS,
            slot,
            VK_DESCRIPTOR_TYPE_SAMPLER,
            sampler,
            VK_NULL_HANDLE,
        );
        slots.samplers.insert(desc, (sampler, slot));
        (sampler, encode_sampler_handle_lod(slot, lod))
    }

    /// Falls back to the default sampler for this instruction's comparison mode.
    pub(crate) fn intern_literal_sampler(&self, ssharp: [u32; 4], compare: bool) -> u32 {
        let key = LiteralKey { ssharp, compare };
        let mut approximations = Vec::new();
        let placed = self.ledger.intern(&self.slots, key, |slot| {
            let Some(sampler) = literal_sampler(self.ctx, key, |why| approximations.push(why))
            else {
                return false;
            };
            write_image(
                self.ctx,
                self.set,
                BINDING_SAMPLERS,
                slot,
                VK_DESCRIPTOR_TYPE_SAMPLER,
                sampler,
                VK_NULL_HANDLE,
            );
            true
        });
        for why in approximations {
            report_sampler_approximation(why, format_args!("literal S# {ssharp:08x?}"));
        }
        match placed {
            Ok(slot) => slot,
            Err((fallback_slot, _)) => fallback_slot,
        }
    }

    /// Until the slots are given back (see [`give_back`]) a handle the title still holds reads the dummy, never the destroyed view.
    pub(crate) fn unregister_image_view(&self, view: VkImageView) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let freed = slots.release(view);
        if freed.is_empty() {
            return;
        }
        for &(binding, slot) in &freed {
            let dummy = self.dummies[(binding - BINDING_SAMPLED_BASE) as usize];
            write_image(
                self.ctx,
                self.set,
                binding,
                slot,
                kind(binding),
                VK_NULL_HANDLE,
                dummy,
            );
        }
        let retiring = slots.retiring(freed);
        drop(slots);
        give_back(retiring);
    }

    pub(crate) fn slot_line(&self) -> String {
        const DIMS: [&str; SDIM_COUNT as usize] = [
            "1d",
            "2d",
            "3d",
            "cube",
            "1d_array",
            "2d_array",
            "cube_array",
            "2dms",
            "2dms_array",
        ];
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let sum = |bindings: &mut dyn Iterator<Item = u32>| {
            bindings
                .map(|b| slots.census(b))
                .fold(ArraySlots::default(), |a, c| ArraySlots {
                    live: a.live + c.live,
                    held: a.held + c.held,
                    capacity: a.capacity + c.capacity,
                    full: a.full + c.full,
                })
        };
        let part = |name: &str, a: ArraySlots| {
            format!(
                " {name}={}+{}/{} full_{name}={}",
                a.live, a.held, a.capacity, a.full
            )
        };
        let mut line = String::from("stats: set0");
        for (sdim, name) in (0..SDIM_COUNT).zip(DIMS) {
            let classes = &mut (0..NUM_COUNT).map(|class| sampled_binding(class, sdim));
            line.push_str(&part(name, sum(classes)));
        }
        line.push_str(&part(
            "storage",
            sum(&mut (BINDING_STORAGE_BASE..TOTAL_BINDINGS)),
        ));
        line
    }

    /// Set 0's image bindings are `UPDATE_AFTER_BIND | PARTIALLY_BOUND | UPDATE_UNUSED_WHILE_PENDING`: a slot a submitted command buffer still reads may not be written, and `repoint` does not make sure of that; its caller must.
    /// `old` and its image are the caller's to keep until the card is past every submission made by now, then to destroy.
    pub(crate) fn repoint(&self, old: VkImageView, new: VkImageView) -> usize {
        if new == VK_NULL_HANDLE {
            return 0;
        }
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let moved = slots.repoint(old, new);
        for &(binding, slot) in &moved {
            write_image(
                self.ctx,
                self.set,
                binding,
                slot,
                kind(binding),
                VK_NULL_HANDLE,
                new,
            );
        }
        moved.len()
    }

    /// A view of its array's dummy image of its own, for [`Self::repoint`] to point at a view made later; the caller's to destroy once it holds no slot.
    pub(crate) fn placeholder(
        &self,
        key: ImageViewKey,
        vk_format: crate::d3d12x::backend::VkFormat,
        samples: u32,
    ) -> Option<VkImageView> {
        let dim = view_type_to_sdim(key.view_type, samples > 1);
        let binding = sampled_binding(dxgi_numeric_class(handle_format(key, vk_format)), dim);
        let image = *self.dummy_images.get(dummy_view(binding).0)?;
        view_of_dummy(self.ctx, image, binding).ok()
    }

    #[cfg(test)]
    pub(crate) fn for_test(ctx: &'static VkContext, most: u32) -> Result<Self, VkError> {
        Self::with_most(ctx, most, None)
    }

    #[cfg(test)]
    pub(crate) fn sampled_census(&self, sdim: u32) -> ArraySlots {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        (0..NUM_COUNT)
            .map(|class| slots.census(sampled_binding(class, sdim)))
            .fold(ArraySlots::default(), |a, c| ArraySlots {
                live: a.live + c.live,
                held: a.held + c.held,
                capacity: a.capacity + c.capacity,
                full: a.full + c.full,
            })
    }

    /// The plane a `ClearUnorderedAccessView*` clears is the one its handle reads: a stencil
    /// handle clears the stencil twin.
    pub(crate) fn resolve_uav_clear_image(
        &self,
        address: u64,
        primary: NativeImageHandle,
        cpu_handle: u64,
    ) -> NativeImageHandle {
        let stencil = cpu_handle != 0
            && stencil_handle(unsafe { (cpu_handle as *const u32).read_unaligned() });
        textures::twin_for_plane(address, primary.image, stencil).unwrap_or(primary)
    }
}

pub(crate) fn atomic_uav_key(key: ImageViewKey) -> Option<ImageViewKey> {
    if key.is_stencil() {
        return None;
    }
    match key.dxgi_format {
        42 | 43 => Some(key),
        39 | 41 => Some(ImageViewKey {
            dxgi_format: 42,
            ..key
        }),
        _ => None,
    }
}

#[cfg(test)]
use super::sampler::decode_gfx10_ssharp;

fn report_sampler_approximation(why: &'static str, sampler: std::fmt::Arguments<'_>) {
    static REPORTED: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let first = REPORTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(why);
    if first {
        tracing::error!("{sampler}: {why}");
    }
}

use super::sampler::indexed_reduction;

fn default_literal_desc(compare: bool) -> crate::vk::SamplerDesc {
    crate::vk::SamplerDesc {
        mag_filter: VK_FILTER_NEAREST,
        min_filter: VK_FILTER_NEAREST,
        mipmap_mode: VK_SAMPLER_MIPMAP_MODE_NEAREST,
        address_u: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        address_v: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        address_w: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        max_lod_bits: canonical_f32_bits(1000.0),
        compare_enable: compare,
        compare_op: crate::vk::ffi::VK_COMPARE_OP_NEVER,
        ..crate::vk::SamplerDesc::default()
    }
}

fn literal_sampler(
    ctx: &VkContext,
    key: LiteralKey,
    late: impl FnMut(&'static str),
) -> Option<VkSampler> {
    let desc = literal_sampler_desc(
        key,
        ctx.max_sampler_lod_bias,
        ctx.sampler_filter_minmax,
        ctx.filter_minmax_image_component_mapping,
        late,
    );
    match ctx.sampler_ssharp(&desc) {
        Ok((sampler, _)) => Some(sampler),
        Err(e) => {
            tracing::warn!(err = %e, ?key, "indexed descriptors: literal sampler not made");
            None
        }
    }
}

fn literal_sampler_desc(
    LiteralKey { ssharp, compare }: LiteralKey,
    max_bias: f32,
    sampler_filter_minmax: bool,
    filter_minmax_image_component_mapping: bool,
    late: impl FnMut(&'static str),
) -> crate::vk::SamplerDesc {
    super::sampler::literal_sampler_desc(ssharp,compare,super::lod_bias,max_bias,sampler_filter_minmax,filter_minmax_image_component_mapping,late)
}

fn literal_record(key: LiteralKey) -> [u8; LITERAL_RECORD_SIZE] {
    let mut record = [0; LITERAL_RECORD_SIZE];
    for (bytes, word) in record[..16].as_chunks_mut::<4>().0.iter_mut().zip(key.ssharp) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    record[16] = u8::from(key.compare);
    record
}

fn literal_records(data: &[u8]) -> Option<&[[u8; LITERAL_RECORD_SIZE]]> {
    let (records, _) = data.strip_prefix(LITERALS_MAGIC)?.as_chunks::<LITERAL_RECORD_SIZE>();
    let valid = records.iter().position(|record| record[16] > 1).unwrap_or(records.len());
    Some(&records[..valid])
}

fn whole(data: &[u8]) -> bool {
    literal_records(data).is_some_and(|records| {
        LITERALS_MAGIC.len() + records.len() * LITERAL_RECORD_SIZE == data.len()
            && records.len() <= (LITERAL_SAMPLERS - FIRST_LITERAL_SLOT) as usize
    })
}

fn checkpoint(path: &Path, file: &std::fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    let mut bytes = vec![0; file.metadata()?.len() as usize];
    file.read_exact_at(&mut bytes, 0)?;
    let mut copy = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    copy.write_all(blake3::hash(&bytes).as_bytes())?;
    copy.write_all(&bytes)?;
    copy.as_file().sync_data()?;
    copy.persist(path.with_extension("backup"))?;
    Ok(())
}

fn backup(path: &Path) -> Option<Vec<u8>> {
    let copy = std::fs::read(path.with_extension("backup")).ok()?;
    let (checksum, bytes) = copy.split_first_chunk::<32>()?;
    (whole(bytes) && blake3::hash(bytes).as_bytes() == checksum).then(|| bytes.to_vec())
}

pub(crate) fn literals_intact(dir: &Path) -> bool {
    let path = dir.join(LITERALS_FILE);
    std::fs::read(&path).is_ok_and(|data| whole(&data) && backup(&path).is_none_or(|copy| data.starts_with(&copy)))
}

fn open_literals(
    path: &Path,
    lost: fn() -> bool,
    held_elsewhere: fn(),
) -> (Vec<LiteralKey>, Option<std::fs::File>) {
    // written at its end without `append`, which on Windows gives no right to cut it
    let opened = (|| {
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .ok()
    })();
    let Some(mut file) = opened else {
        tracing::warn!("indexed descriptors: literal samplers cannot be opened");
        held_elsewhere();
        return (Vec::new(), None);
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            tracing::warn!("indexed descriptors: literal samplers held by another run");
            held_elsewhere();
            return (Vec::new(), None);
        }
        Err(std::fs::TryLockError::Error(e)) => {
            tracing::warn!(err = %e, "indexed descriptors: literal samplers cannot be locked");
            held_elsewhere();
            return (Vec::new(), None);
        }
    }
    let mut data = Vec::new();
    if file.read_to_end(&mut data).is_err() {
        held_elsewhere();
        return (Vec::new(), None);
    }
    if let Some(copy) = backup(path)
        && (!whole(&data) || !data.starts_with(&copy))
    {
        let restored = (|| -> std::io::Result<()> {
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&copy)?;
            file.set_len(copy.len() as u64)?;
            file.sync_data()
        })();
        if restored.is_err() {
            held_elsewhere();
            return (Vec::new(), None);
        }
        tracing::info!(
            slots = (copy.len() - LITERALS_MAGIC.len()) / LITERAL_RECORD_SIZE,
            "restored literal sampler positions"
        );
        data = copy;
    }
    let Some(records) = literal_records(&data) else {
        if !lost() {
            return (Vec::new(), None);
        }
        let begun = (|| {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(LITERALS_MAGIC)?;
            file.sync_data()?;
            checkpoint(path, &file)
        })();
        return (Vec::new(), begun.is_ok().then_some(file));
    };
    let kept: Vec<LiteralKey> = records
        .iter()
        .map(|record| {
            let compare = record[16] == 1;
            let ssharp = std::array::from_fn(|i| {
                u32::from_le_bytes(record[i * 4..i * 4 + 4].try_into().unwrap())
            });
            LiteralKey { ssharp, compare }
        })
        .collect();
    let whole = LITERALS_MAGIC.len() + kept.len() * LITERAL_RECORD_SIZE;
    if whole < data.len() && !lost() {
        return (Vec::new(), None);
    }
    let at_end = (|| {
        file.set_len(whole as u64)?;
        file.seek(SeekFrom::Start(whole as u64))?;
        checkpoint(path, &file)
    })();
    (kept, at_end.is_ok().then_some(file))
}

fn view_of_dummy(ctx: &VkContext, image: VkImage, binding: u32) -> Result<VkImageView, VkError> {
    let (_, view_type, format, layers) = dummy_view(binding);
    let info = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        image,
        viewType: view_type,
        format,
        components: VkComponentMapping::default(),
        subresourceRange: VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: layers,
        },
    };
    let mut view = VK_NULL_HANDLE;
    let res =
        unsafe { (ctx.dev.create_image_view)(ctx.device, &info, std::ptr::null(), &mut view) };
    VkError::check("vkCreateImageView", res).map(|()| view)
}

#[derive(Default)]
struct Made {
    set_layout: VkDescriptorSetLayout,
    pool: VkDescriptorPool,
    globals: Option<VkBufferAlloc>,
    images: Vec<(VkImage, VkDeviceMemory)>,
    views: Vec<VkImageView>,
    default_samplers: [VkSampler; 2],
}

impl Made {
    fn set_0(&mut self, ctx: &VkContext, most: u32) -> Result<VkDescriptorSet, VkError> {
        self.set_layout = set_layout(ctx, most)?;
        self.pool = pool(ctx, most)?;
        let set = allocate_set(ctx, self.pool, self.set_layout)?;

        let words = globals(ctx.host().title_memory());
        let globals = self.globals.insert(ctx.create_shared_buffer(
            size_of_val(&words) as u64,
            VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )?);
        unsafe { globals.mapped.cast::<RuntimeGlobals>().write(words) };
        let buffer = VkDescriptorBufferInfo {
            buffer: globals.buffer,
            offset: 0,
            range: size_of_val(&words) as u64,
        };
        write(
            ctx,
            &[descriptor(
                set,
                BINDING_GLOBALS,
                0,
                VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                std::ptr::null(),
                &buffer,
            )],
        );

        for slot in [DEFAULT_LITERAL_SLOT, DEFAULT_COMPARE_LITERAL_SLOT] {
            let (sampler, _) =
                ctx.sampler_ssharp(&default_literal_desc(slot == DEFAULT_COMPARE_LITERAL_SLOT))?;
            self.default_samplers[slot as usize] = sampler;
            write_image(
                ctx,
                set,
                BINDING_SAMPLERS,
                slot,
                VK_DESCRIPTOR_TYPE_SAMPLER,
                sampler,
                VK_NULL_HANDLE,
            );
        }

        self.dummy_images(ctx)?;
        self.dummies(ctx, set)?;
        Ok(set)
    }

    fn dummy_images(&mut self, ctx: &VkContext) -> Result<(), VkError> {
        let shapes = [
            (VK_IMAGE_TYPE_1D, 1, 1, 0),
            (VK_IMAGE_TYPE_2D, 6, 1, VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT),
            (VK_IMAGE_TYPE_3D, 1, 1, 0),
            (VK_IMAGE_TYPE_2D, 1, 4, 0),
        ];
        let wide = VK_IMAGE_USAGE_SAMPLED_BIT
            | VK_IMAGE_USAGE_STORAGE_BIT
            | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
        let narrow = VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
        let mut layers_of = Vec::with_capacity(8);
        for (format, usage, r32) in [
            (VK_FORMAT_R32G32B32A32_UINT, wide, false),
            (VK_FORMAT_R32_UINT, narrow, true),
        ] {
            for (image_type, layers, samples, flags) in shapes {
                let (layers, flags) = if r32 { (1, 0) } else { (layers, flags) };
                self.dummy_image(ctx, image_type, layers, samples, format, flags, usage)?;
                layers_of.push(layers);
            }
        }
        let range = |layers| VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: layers,
        };
        let barriers: Vec<VkImageMemoryBarrier2> = self
            .images
            .iter()
            .map(|&(image, _)| VkImageMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
                pNext: std::ptr::null(),
                srcStageMask: VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
                srcAccessMask: 0,
                dstStageMask: VK_PIPELINE_STAGE_2_CLEAR_BIT,
                dstAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                oldLayout: VK_IMAGE_LAYOUT_UNDEFINED,
                newLayout: VK_IMAGE_LAYOUT_GENERAL,
                srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                image,
                subresourceRange: range(VK_REMAINING_ARRAY_LAYERS),
            })
            .collect();
        let cleared = VkMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            pNext: std::ptr::null(),
            srcStageMask: VK_PIPELINE_STAGE_2_CLEAR_BIT,
            srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
            dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            dstAccessMask: VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_SHADER_WRITE_BIT,
        };
        let dependency =
            |barriers: &[VkImageMemoryBarrier2], memory: &[VkMemoryBarrier2]| VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                pNext: std::ptr::null(),
                dependencyFlags: 0,
                memoryBarrierCount: memory.len() as u32,
                pMemoryBarriers: memory.as_ptr(),
                bufferMemoryBarrierCount: 0,
                pBufferMemoryBarriers: std::ptr::null(),
                imageMemoryBarrierCount: barriers.len() as u32,
                pImageMemoryBarriers: barriers.as_ptr(),
            };
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dependency(&barriers, &[])) };
            for (&(image, _), &layers) in self.images.iter().zip(&layers_of) {
                unsafe {
                    (ctx.dev.cmd_clear_color_image)(
                        cmd,
                        image,
                        VK_IMAGE_LAYOUT_GENERAL,
                        &[0.0; 4],
                        1,
                        &range(layers),
                    );
                }
            }
            unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dependency(&[], &[cleared])) };
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn dummy_image(
        &mut self,
        ctx: &VkContext,
        image_type: u32,
        layers: u32,
        samples: u32,
        format: VkFormat,
        flags: VkFlags,
        usage: VkFlags,
    ) -> Result<(), VkError> {
        let shared = Some(ctx.shared_families.as_slice()).filter(|f| f.len() > 1);
        let info = VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | flags,
            imageType: image_type,
            format,
            extent: VkExtent3D {
                width: 1,
                height: 1,
                depth: 1,
            },
            mipLevels: 1,
            arrayLayers: layers,
            samples,
            tiling: VK_IMAGE_TILING_OPTIMAL,
            usage,
            sharingMode: shared.map_or(VK_SHARING_MODE_EXCLUSIVE, |_| VK_SHARING_MODE_CONCURRENT),
            queueFamilyIndexCount: shared.map_or(0, |f| f.len() as u32),
            pQueueFamilyIndices: shared.map_or(std::ptr::null(), |f| f.as_ptr()),
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
        };
        let mut image = VK_NULL_HANDLE;
        let res =
            unsafe { (ctx.dev.create_image)(ctx.device, &info, std::ptr::null(), &mut image) };
        VkError::check("vkCreateImage", res)?;
        let at = self.images.len();
        self.images.push((image, VK_NULL_HANDLE));
        let mut needs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut needs) };
        let memory_type = ctx
            .find_memory_type(needs.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0)
            .or_else(|| ctx.find_memory_type(needs.memoryTypeBits, 0, 0))
            .ok_or_else(|| VkError::Unsupported("no memory type for a dummy image".into()))?;
        let alloc = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: needs.size,
            memoryTypeIndex: memory_type,
        };
        let mut memory = VK_NULL_HANDLE;
        crate::footprint::site(crate::footprint::Site::DescriptorHeap);
        let res =
            unsafe { (ctx.dev.allocate_memory)(ctx.device, &alloc, std::ptr::null(), &mut memory) };
        VkError::check("vkAllocateMemory", res)?;
        self.images[at].1 = memory;
        let res = unsafe { (ctx.dev.bind_image_memory)(ctx.device, image, memory, 0) };
        VkError::check("vkBindImageMemory", res)
    }

    fn dummies(&mut self, ctx: &VkContext, set: VkDescriptorSet) -> Result<(), VkError> {
        for binding in BINDING_SAMPLED_BASE..TOTAL_BINDINGS {
            let image = self.images[dummy_view(binding).0].0;
            self.views.push(view_of_dummy(ctx, image, binding)?);
        }
        let infos: Vec<VkDescriptorImageInfo> = self
            .views
            .iter()
            .map(|&view| VkDescriptorImageInfo {
                sampler: VK_NULL_HANDLE,
                imageView: view,
                imageLayout: VK_IMAGE_LAYOUT_GENERAL,
            })
            .collect();
        let writes: Vec<VkWriteDescriptorSet> = (BINDING_SAMPLED_BASE..TOTAL_BINDINGS)
            .zip(&infos)
            .map(|(binding, info)| {
                descriptor(set, binding, 0, kind(binding), info, std::ptr::null())
            })
            .collect();
        write(ctx, &writes);
        Ok(())
    }

    fn destroy(&mut self, ctx: &VkContext) {
        unsafe {
            for view in self.views.drain(..) {
                (ctx.dev.destroy_image_view)(ctx.device, view, std::ptr::null());
            }
            for (image, memory) in self.images.drain(..) {
                (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null());
                if memory != VK_NULL_HANDLE {
                    (ctx.dev.free_memory)(ctx.device, memory, std::ptr::null());
                }
            }
            if let Some(globals) = self.globals.take() {
                ctx.destroy_buffer_alloc(globals);
            }
            (ctx.dev.destroy_descriptor_pool)(ctx.device, self.pool, std::ptr::null());
            (ctx.dev.destroy_descriptor_set_layout)(ctx.device, self.set_layout, std::ptr::null());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12x::descriptors::encode_gfx10_ssharp;
    use crate::vk::ffi::{
        VK_BORDER_COLOR_FLOAT_OPAQUE_WHITE, VK_COMPARE_OP_LESS_OR_EQUAL,
        VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER, VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE,
        VK_FILTER_LINEAR, VK_SAMPLER_ADDRESS_MODE_REPEAT, VK_SAMPLER_MIPMAP_MODE_LINEAR,
        VK_SAMPLER_REDUCTION_MODE_MAX, VK_SAMPLER_REDUCTION_MODE_MIN,
    };
    use pengvin_shader::indexed_abi::{NUM_F32, SAMP_MAGIC, SDIM_2D, UDIM_2D, UFAM_F32_UNKNOWN};

    const FULL: u32 = u32::MAX;

    #[test]
    fn set_0_rebases_by_the_layers_arena_and_by_nothing_where_the_driver_maps_the_title() {
        let arena = TitleMemory::Rebased { base: 0x7f12_3400_0000, size: 1 << 36 };
        let layer = globals(arena);
        assert_eq!((layer.arena_gpu_va, layer.space_size), (0x7f12_3400_0000, 1 << 36));

        let driver = globals(TitleMemory::Identity);
        assert_eq!((driver.arena_gpu_va, driver.space_size), (0, 1 << 37));

        for (words, memory) in [(layer, arena), (driver, TitleMemory::Identity)] {
            assert_eq!(words.arena_gpu_va, memory.card_base());
            assert!(memory.holds(0, words.space_size));
            assert_eq!((words.flags, words.code_dir_va, words.code_dir_mask), (0, 0, 0));
        }
    }

    /// The `S#` literals the title's programs carry: a shadow compare, a 4x anisotropic wrapping, and an opaque-white-border clamping sampler.
    const SHADOW: LiteralKey = LiteralKey {
        ssharp: [0x0000_3092, 0x00c0_0000, 0x1850_0000, 0],
        compare: true,
    };
    const ANISO: LiteralKey = LiteralKey {
        ssharp: [0x0001_0400, 0x08c0_0000, 0x18f0_0000, 0],
        compare: false,
    };
    const WHITE: LiteralKey = LiteralKey {
        ssharp: [0x0000_00b6, 0x00c0_0000, 0x1850_0000, 0x8000_0000],
        compare: false,
    };

    fn sampler() -> SamplerDesc {
        SamplerDesc {
            mag: 1,
            min: 1,
            mip: 2,
            z: 0,
            mode: 0,
            address: [3, 3, 3],
            min_lod: 0.0,
            max_lod: 15.0,
            bias: 0.0,
            bias_secondary: 0.0,
            anisotropy: 1,
            compare: 0,
            border: [0.0; 4],
            unnormalized: false,
            truncate: false,
            cube_wrap: true,
            aniso_override: true,
            perf_mip: None,
            perf_z: 0,
        }
    }

    fn scratch(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pengvin-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn key(dxgi_format: u32, view_type: u32) -> ImageViewKey {
        ImageViewKey {
            dxgi_format,
            view_type,
            base_mip: 0,
            mip_count: 1,
            base_layer: 0,
            layer_count: 1,
            swizzle_mapping: 0,
            usage: VK_IMAGE_USAGE_SAMPLED_BIT,
            min_lod: 0,
            plane_slice: 0,
        }
    }

    #[test]
    fn set_0_bindings_follow_the_translators_numbering() {
        assert_eq!(sampled_binding(NUM_F32, SDIM_1D), 2);
        assert_eq!(sampled_binding(NUM_F32, SDIM_2D), 3);
        assert_eq!(sampled_binding(NUM_I32, SDIM_2DMS_ARRAY), 28);
        assert_eq!(storage_binding(UFAM_F32_UNKNOWN, UDIM_1D), 29);
        assert_eq!(storage_binding(UFAM_R32I, UDIM_2DMS_ARRAY), 63);
        assert_eq!(kind(28), VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE);
        assert_eq!(kind(29), VK_DESCRIPTOR_TYPE_STORAGE_IMAGE);
    }

    #[test]
    fn handles_carry_dimension_class_flags_and_slots() {
        let sampled = encode_image_handle(SDIM_CUBE_ARRAY, NUM_U32, false, true, 7, 0);
        assert_eq!(
            sampled,
            [
                0x4E56_0000 | IMG_FLAG_IS_CUBE_ARRAY | (NUM_U32 << 4) | SDIM_CUBE_ARRAY,
                7,
                0,
                0,
                0,
                0,
                0,
                0
            ]
        );
        let storage = storage_handle(SDIM_2D, NUM_F32, 9, 11, [1024, 4096], 1);
        let view = ImageViewKey { base_mip: 1, ..key(28, VK_IMAGE_VIEW_TYPE_2D) };
        let depth = sampled_handle(SDIM_2D, NUM_F32, 7, [1024, 4096], view);
        for (words, slot) in [(storage, 9 | (11 << 16)), (depth, 7)] {
            let width = ((words[2] & 0xFFF) << 2 | (words[1] >> 30)) + 1;
            let height = ((words[2] >> 14) & 0x3FFF) + 1;
            let mip = (words[3] >> 12) & 15;
            assert_eq!([width >> mip, height >> mip], [512, 2048]);
            assert_eq!(words[1] & IMG_SLOT_MASK, slot);
            assert!(is_image_handle(&words));
        }
    }

    #[test]
    fn a_stencil_storage_handle_clears_the_stencil_plane() {
        let depth = encode_image_handle(SDIM_2D, NUM_F32, true, false, 7, 0);
        let stencil = encode_image_handle(SDIM_2D, NUM_U32, true, false, 9, 0);
        let sampled_stencil = encode_image_handle(SDIM_2D, NUM_U32, false, false, 9, 0);
        assert!(!stencil_handle(depth[0]));
        assert!(stencil_handle(stencil[0]));
        assert!(!stencil_handle(sampled_stencil[0]));
        assert!(!stencil_handle(0));
    }

    #[test]
    fn only_handles_given_out_are_image_handles() {
        let palette = |width, base_mip| {
            let view = ImageViewKey { base_mip, ..key(28, VK_IMAGE_VIEW_TYPE_1D) };
            sampled_handle(SDIM_1D, NUM_F32, 7, [width, 1], view)
        };
        let line = palette(2048, 1);
        for (words, fields) in [
            (line, [0xC000_0007, 0x1FF, 0x1000]),
            (palette(0, 0), [7, 0, 0]),
            (palette(16_385, 16), [0xC000_0007, 0xFFF, 0xF000]),
        ] {
            assert_eq!(words[1..4], fields);
            assert!(is_image_handle(&words));
        }

        let mut srv = encode_image_handle(SDIM_CUBE_ARRAY, NUM_F32, false, true, 262_143, 0);
        srv[IMG_MIN_LOD_WORD] = 4095;
        assert!(is_image_handle(&srv));
        let storage = storage_handle(SDIM_2DMS_ARRAY, NUM_I32, 16_383, 16_383, [16_384, 16_385], 0);
        assert_eq!(storage[2], 0x0FFF_CFFF);
        assert!(is_image_handle(&storage));
        let row = storage_handle(SDIM_1D, NUM_U32, 1, 0, [8, 1], 0);
        assert!(is_image_handle(&row));
        for (mut stray, word, bit) in [
            (line, 1, 29),
            (line, 2, 12),
            (line, 3, 11),
            (line, 3, 16),
            (row, 2, 14),
            (storage, 1, 14),
            (storage, 2, 12),
            (storage, 2, 28),
        ] {
            stray[word] |= 1 << bit;
            assert!(!is_image_handle(&stray), "{stray:x?}");
        }

        let (class, family) = storage_class(key(86, VK_IMAGE_VIEW_TYPE_2D), VK_FORMAT_R16_UINT as u32);
        assert_eq!((class, family), (UAV_B5G5R5A1, UFAM_U32_UNKNOWN));
        assert!(is_image_handle(&storage_handle(SDIM_2D, class, 7, 0, [8, 8], 0)));

        let sampler = [SAMP_MAGIC, LITERAL_SAMPLERS, 0, 0, 0, 0, 0, 0];
        let unslotted = encode_image_handle(SDIM_2D, NUM_F32, false, false, 0, 0);
        let mut missing_atomic = row;
        missing_atomic[0] |= IMG_FLAG_IS_R32_ATOMIC;
        let mut atomic_unflagged = storage;
        atomic_unflagged[0] &= !IMG_FLAG_IS_R32_ATOMIC;
        let mut tail = encode_image_handle(SDIM_2D, NUM_F32, false, false, 3, 0);
        tail[7] = 1;
        for words in [
            [0; 8],
            sampler,
            unslotted,
            missing_atomic,
            atomic_unflagged,
            tail,
            encode_image_handle(SDIM_COUNT, NUM_F32, false, false, 3, 0),
            encode_image_handle(SDIM_2D, NUM_COUNT, false, false, 3, 0),
            encode_image_handle(SDIM_2D, class, true, false, 7, 8),
        ] {
            assert!(!is_image_handle(&words), "{words:x?}");
        }
    }

    #[test]
    fn views_are_classed_by_what_a_program_reads() {
        assert_eq!(dxgi_numeric_class(28), NUM_F32);
        assert_eq!(dxgi_numeric_class(42), NUM_U32);
        assert_eq!(dxgi_numeric_class(43), NUM_I32);
        assert_eq!(handle_format(key(41, 1), VK_FORMAT_R32_UINT as u32), 41);
        assert_eq!(
            handle_format(
                ImageViewKey {
                    plane_slice: 1,
                    ..key(45, 1)
                },
                0
            ),
            62
        );
        assert_eq!(
            handle_format(key(61, 1), VK_FORMAT_D24_UNORM_S8_UINT as u32),
            62
        );
        assert_eq!(
            handle_format(key(40, 1), VK_FORMAT_D32_SFLOAT_S8_UINT as u32),
            40
        );
    }

    #[test]
    fn view_types_map_to_array_dimensions() {
        assert_eq!(view_type_to_sdim(1, false), SDIM_2D);
        assert_eq!(view_type_to_sdim(1, true), SDIM_2DMS);
        assert_eq!(view_type_to_sdim(5, true), SDIM_2DMS_ARRAY);
        assert_eq!(view_type_to_sdim(6, false), SDIM_CUBE_ARRAY);
        assert_eq!(sdim_to_udim(SDIM_CUBE), UDIM_2D_ARRAY);
        assert_eq!(sdim_to_udim(SDIM_CUBE_ARRAY), UDIM_2D_ARRAY);
        assert_eq!(sdim_to_udim(SDIM_2DMS), UDIM_2DMS);
    }

    #[test]
    fn every_dummy_view_matches_its_array() {
        for binding in BINDING_SAMPLED_BASE..TOTAL_BINDINGS {
            let (image, view_type, format, layers) = dummy_view(binding);
            let r32 = matches!(format, VK_FORMAT_R32_UINT | VK_FORMAT_R32_SINT);
            assert_eq!(image >= 4, r32, "binding {binding}");
            assert_eq!(
                layers == 6,
                matches!(
                    view_type,
                    VK_IMAGE_VIEW_TYPE_CUBE | VK_IMAGE_VIEW_TYPE_CUBE_ARRAY
                )
            );
            if binding >= BINDING_STORAGE_BASE {
                assert!(!matches!(
                    view_type,
                    VK_IMAGE_VIEW_TYPE_CUBE | VK_IMAGE_VIEW_TYPE_CUBE_ARRAY
                ));
            }
        }
        assert_eq!(
            dummy_view(storage_binding(UFAM_R32UI, UDIM_2DMS)),
            (7, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_R32_UINT, 1)
        );
        assert_eq!(
            dummy_view(sampled_binding(NUM_I32, SDIM_CUBE)),
            (1, VK_IMAGE_VIEW_TYPE_CUBE, VK_FORMAT_R32G32B32A32_SINT, 6)
        );
    }

    #[test]
    fn a_view_keeps_its_slot_and_a_released_slot_is_reused_once_retired() {
        let mut slots = Slots::new(FULL);
        let binding = sampled_binding(NUM_F32, SDIM_2D);
        assert_eq!(slots.image(10, binding), Some((1, true)));
        assert_eq!(slots.image(10, binding), Some((1, false)));
        assert_eq!(
            slots.image(10, storage_binding(UFAM_F32_UNKNOWN, UDIM_2D)),
            Some((1, true))
        );
        assert_eq!(slots.image(11, binding), Some((2, true)));

        let freed = slots.release(10);
        assert_eq!(
            freed,
            [
                (binding, 1),
                (storage_binding(UFAM_F32_UNKNOWN, UDIM_2D), 1)
            ]
        );
        let retiring = slots.retiring(freed);
        assert_eq!(slots.release(10), []);
        assert_eq!(slots.image(12, binding), Some((3, true)));
        drop(retiring);
        assert_eq!(slots.image(13, binding), Some((1, true)));
        assert_eq!(slots.image(14, binding), Some((4, true)));
    }

    #[test]
    fn a_repointed_view_hands_its_slots_to_the_new_one() {
        let mut slots = Slots::new(FULL);
        let sampled = sampled_binding(NUM_F32, SDIM_2D);
        let cube = sampled_binding(NUM_F32, SDIM_CUBE);
        assert_eq!(slots.image(10, sampled), Some((1, true)));
        assert_eq!(slots.image(10, cube), Some((1, true)));
        assert_eq!(slots.image(11, sampled), Some((2, true)));

        assert_eq!(slots.repoint(10, 20), [(sampled, 1), (cube, 1)]);
        assert_eq!(
            slots.image(20, sampled),
            Some((1, false)),
            "the slot is the new view's"
        );
        assert_eq!(slots.image(20, cube), Some((1, false)));
        assert_eq!(slots.release(10), [], "the old view holds no slot");
        assert_eq!(slots.repoint(10, 30), [], "nor has any to hand on");
        assert_eq!(
            slots.repoint(20, 20),
            [],
            "a view repointed at itself keeps its slots"
        );
        assert_eq!(
            slots.image(11, sampled),
            Some((2, false)),
            "another view's slot stays"
        );

        assert_eq!(slots.repoint(20, 11), [(sampled, 1), (cube, 1)]);
        assert_eq!(slots.release(11), [(sampled, 2), (sampled, 1), (cube, 1)]);
        assert_eq!(
            slots.image(12, sampled),
            Some((3, true)),
            "released slots wait to retire"
        );
    }

    #[test]
    fn slots_released_at_different_times_come_back_as_each_retires() {
        let mut slots = Slots::new(FULL);
        let binding = sampled_binding(NUM_F32, SDIM_2D);
        for view in 1..=4 {
            assert_eq!(slots.image(view, binding), Some((view as u32, true)));
        }
        let mut release = |view| {
            let freed = slots.release(view);
            slots.retiring(freed)
        };
        let (first, second, third) = (release(1), release(2), release(3));
        assert_eq!(slots.image(5, binding), Some((5, true)));

        drop(second);
        assert_eq!(slots.image(6, binding), Some((2, true)));
        assert_eq!(slots.image(7, binding), Some((6, true)));

        drop(third);
        drop(first);
        let mut back = [slots.image(8, binding), slots.image(9, binding)];
        back.sort();
        assert_eq!(back, [Some((1, true)), Some((3, true))]);
        assert_eq!(slots.image(10, binding), Some((7, true)));
    }

    fn released(slots: &Mutex<Slots>, view: VkImageView) {
        let mut held = slots.lock().unwrap();
        let freed = held.release(view);
        let retiring = held.retiring(freed);
        drop(held);
        give_back(retiring);
    }

    fn given_back(slots: &Mutex<Slots>, cmds: &[VkCommandBuffer], binding: u32) -> bool {
        let ours = slots.lock().unwrap().retired.clone();
        crate::d3d12x::sync::retire_passed::<Retiring>(cmds, |r| Arc::ptr_eq(&r.retired, &ours));
        let dropped = SLOTS_DROPPED.0.lock().unwrap_or_else(|e| e.into_inner());
        let (_dropped, wait) = SLOTS_DROPPED
            .1
            .wait_timeout_while(dropped, std::time::Duration::from_secs(5), |_| {
                slots.lock().unwrap().census(binding).held != 0
            })
            .unwrap_or_else(|e| e.into_inner());
        !wait.timed_out()
    }

    #[test]
    fn slots_released_after_a_list_closed_and_kept_come_back() {
        let slots = Mutex::new(Slots::new(3));
        let binding = sampled_binding(NUM_F32, SDIM_1D);
        let kept: VkCommandBuffer = 0xD126_06C1;
        crate::d3d12x::sync::opened(kept);
        crate::d3d12x::sync::closed(kept);
        assert_eq!(slots.lock().unwrap().image(10, binding), Some((1, true)));
        assert_eq!(slots.lock().unwrap().image(11, binding), Some((2, true)));
        released(&slots, 10);
        released(&slots, 11);
        let back = given_back(&slots, &[kept], binding);
        crate::d3d12x::sync::discarded(&[kept]);
        assert!(back, "the kept list holds back the released slots: {:?}", slots.lock().unwrap().census(binding));
        let mut held = slots.lock().unwrap();
        let mut given = [held.image(12, binding), held.image(13, binding)];
        given.sort();
        assert_eq!(given, [Some((1, true)), Some((2, true))]);
    }

    #[test]
    fn a_slot_released_while_a_list_records_waits_for_its_reset() {
        let slots = Mutex::new(Slots::new(3));
        let binding = sampled_binding(NUM_F32, SDIM_1D);
        assert_eq!(slots.lock().unwrap().image(10, binding), Some((1, true)));
        assert_eq!(slots.lock().unwrap().image(11, binding), Some((2, true)));
        let open: VkCommandBuffer = 0xD126_06C2;
        let turn = crate::d3d12x::sync::opened(open);
        released(&slots, 10);
        let ours = slots.lock().unwrap().retired.clone();
        let pass = || crate::d3d12x::sync::retire_passed::<Retiring>(&[open], |r| Arc::ptr_eq(&r.retired, &ours));
        pass();
        assert_eq!(slots.lock().unwrap().census(binding).held, 1, "while it records");
        crate::d3d12x::sync::closed(open);
        pass();
        assert_eq!(slots.lock().unwrap().census(binding).held, 1, "closed after the release");
        let later: VkCommandBuffer = 0xD126_06C3;
        crate::d3d12x::sync::opened(later);
        crate::d3d12x::sync::closed(later);
        crate::d3d12x::sync::abandoned(open, turn);
        let back = given_back(&slots, &[open, later], binding);
        crate::d3d12x::sync::discarded(&[later]);
        assert!(back, "reset, with a list opened after the release open");
        assert_eq!(slots.lock().unwrap().image(12, binding), Some((1, true)));
    }

    #[test]
    fn views_released_past_a_kept_list_never_fill_the_array() {
        let slots = Mutex::new(Slots::new(4));
        let binding = sampled_binding(NUM_F32, SDIM_1D);
        let kept: VkCommandBuffer = 0xD126_06C4;
        crate::d3d12x::sync::opened(kept);
        crate::d3d12x::sync::closed(kept);
        let mut refused = None;
        for view in 100..130 {
            if slots.lock().unwrap().image(view, binding).is_none() {
                refused = Some(view);
                break;
            }
            if view % 2 == 1 {
                released(&slots, view - 1);
                released(&slots, view);
                given_back(&slots, &[kept], binding);
            }
        }
        crate::d3d12x::sync::discarded(&[kept]);
        let census = slots.lock().unwrap().census(binding);
        assert_eq!(refused, None, "image array full: {census:?}");
        assert_eq!((census.held, census.full), (0, 0));
    }

    #[test]
    fn a_full_array_gives_no_slot() {
        let mut slots = Slots::new(FULL);
        let binding = storage_binding(UFAM_R32UI, UDIM_3D);
        for view in 1..u64::from(MAX_STORAGE_IMAGES) {
            assert_eq!(slots.image(view, binding), Some((view as u32, true)));
        }
        assert_eq!(slots.image(u64::from(MAX_STORAGE_IMAGES), binding), None);
        assert!(!slots.views.contains_key(&u64::from(MAX_STORAGE_IMAGES)));
    }

    #[test]
    fn a_small_set_0_fills_its_arrays_sooner() {
        let mut slots = Slots::new(3);
        let binding = sampled_binding(NUM_F32, SDIM_2D);
        assert_eq!(slots.image(1, binding), Some((1, true)));
        assert_eq!(slots.image(2, binding), Some((2, true)));
        assert_eq!(slots.image(3, binding), None);
    }

    impl Slots {
        fn heap_sampler(&self, slot: u32) -> Option<(crate::vk::SamplerDesc, VkSampler)> {
            self.samplers
                .iter()
                .find_map(|(&desc, &(sampler, index))| (index == slot).then_some((desc, sampler)))
        }
    }

    impl IndexedDescriptors {
    }

    #[test]
    fn the_titles_samplers_start_past_the_programs_own() {
        let mut slots = Slots::new(FULL);
        assert_eq!(slots.next_sampler(), LITERAL_SAMPLERS);
        let desc = crate::vk::SamplerDesc::default();
        slots.samplers.insert(desc, (1, LITERAL_SAMPLERS));
        assert_eq!(slots.heap_sampler(0), None);
        assert_eq!(slots.heap_sampler(LITERAL_SAMPLERS), Some((desc, 1)));
        assert_eq!(slots.heap_sampler(LITERAL_SAMPLERS + 1), None);
        assert_eq!(slots.next_sampler(), LITERAL_SAMPLERS + 1);
    }

    #[test]
    fn gfx10_ssharp_decodes_raw_sampler_words() {
        // AMD RDNA ISA, table 46 (SQ_IMG_SAMP_WORD0..3).
        let word0 =
            1 | (6 << 3) | (3 << 6) | (3 << 9) | (5 << 12) | (1 << 15) | (1 << 27) | (1 << 28);
        let word1 = 0x180 | (0xC40 << 12) | (9 << 24) | (3 << 28);
        let word2 =
            0x3EC0 | (0x30 << 14) | (3 << 20) | (2 << 22) | (1 << 24) | (3 << 26) | (1 << 29);
        for mode in [1, 2] {
            assert_eq!(
                decode_gfx10_ssharp([word0 | (mode << 29), word1, word2, 1 << 30]),
                SamplerDesc {
                    mag: 3,
                    min: 2,
                    mip: 3,
                    z: 1,
                    mode,
                    address: [2, 4, 5],
                    min_lod: 1.5,
                    max_lod: 12.25,
                    bias: -1.25,
                    bias_secondary: -1.0,
                    anisotropy: 8,
                    compare: 6,
                    border: [0.0, 0.0, 0.0, 1.0],
                    unnormalized: true,
                    truncate: true,
                    cube_wrap: false,
                    aniso_override: true,
                    perf_mip: Some(9),
                    perf_z: 3,
                }
            );
        }
        assert_eq!(decode_gfx10_ssharp([0; 4]).compare, 1);
        let shadow = decode_gfx10_ssharp(SHADOW.ssharp);
        assert_eq!((shadow.compare, shadow.mip, shadow.max_lod), (4, 2, 12.0));
        assert_eq!(shadow.address, [3; 3]);
    }

    #[test]
    fn an_ssharp_decodes_to_the_sampler_it_was_encoded_from() {
        let base = sampler();
        let desc = SamplerDesc {
            mag: 3,
            min: 2,
            mip: 1,
            z: 2,
            mode: 2,
            address: [1, 4, 5],
            min_lod: 0.5,
            max_lod: 12.0,
            bias: -1.25,
            bias_secondary: -0.25,
            anisotropy: 8,
            compare: 6,
            border: [1.0; 4],
            unnormalized: true,
            truncate: true,
            cube_wrap: false,
            aniso_override: false,
            perf_mip: None,
            perf_z: 3,
        };
        let ssharp = encode_gfx10_ssharp(&desc);
        assert_eq!((ssharp[2] >> 14) & 0x3F, 0x3C);
        assert_eq!(
            decode_gfx10_ssharp(ssharp),
            SamplerDesc {
                perf_mip: Some(9),
                ..desc
            }
        );

        let mut descs = vec![base, desc];
        descs.extend(
            [[1, 2, 3], [4, 5, 1], [5, 4, 2]].map(|address| SamplerDesc { address, ..base }),
        );
        descs
            .extend((0..4).flat_map(|mag| (0..4).map(move |min| SamplerDesc { mag, min, ..base })));
        descs.extend((0..3).map(|mip| SamplerDesc { mip, ..base }));
        descs.extend((0..=8).map(|compare| SamplerDesc { compare, ..base }));
        descs.extend(
            [[0.0; 4], [0.0, 0.0, 0.0, 1.0], [1.0; 4]].map(|border| SamplerDesc {
                address: [4; 3],
                border,
                ..base
            }),
        );
        descs.extend(
            [
                (0.0, 0.0, -32.0),
                (1.0, 2.5, 0.25),
                (15.0, 15.0, 31.0),
                (-1.0, 99.0, 0.0),
            ]
            .map(|(min_lod, max_lod, bias)| SamplerDesc {
                min_lod,
                max_lod,
                bias,
                ..base
            }),
        );
        descs.extend([2, 4, 8, 16].map(|anisotropy| SamplerDesc {
            mag: 3,
            min: 3,
            anisotropy,
            ..base
        }));
        for desc in descs {
            let words = encode_gfx10_ssharp(&desc);
            assert_eq!(
                encode_gfx10_ssharp(&decode_gfx10_ssharp(words)),
                words,
                "{desc:?}"
            );
        }
    }

    fn sampler_desc(words: [u32; 4], max_bias: f32) -> crate::vk::SamplerDesc {
        literal_sampler_desc(
            LiteralKey {
                ssharp: words,
                compare: false,
            },
            max_bias,
            true,
            true,
            |_| {},
        )
    }

    fn assert_reasons(reasons: &[&str], fields: &[&str]) {
        assert!(
            reasons.len() == fields.len()
                && reasons.iter().zip(fields).all(|(why, field)| why.contains(field)),
            "{reasons:?} should name {fields:?}"
        );
    }

    #[test]
    fn captured_literal_samplers_need_no_strict_fallback() {
        for key in [SHADOW, ANISO, WHITE] {
            literal_sampler_desc(key, 15.0, true, true, |why| panic!("{key:08x?}: {why}"));
        }
    }

    #[test]
    fn sampler_x_minmax_ignores_compare_for_indexed_reduction() {
        use crate::d3d12x::views::parse_sampler_x;

        let mut words = [0; 27];
        for (mode, reduction) in [
            (1, VK_SAMPLER_REDUCTION_MODE_MIN),
            (2, VK_SAMPLER_REDUCTION_MODE_MAX),
        ] {
            words[5] = mode;
            for compare in [1, 4] {
                words[16] = compare;
                let mut desc = to_vk_sampler_desc(&parse_sampler_x(&words, true));
                indexed_reduction(&mut desc, true, true, |why| panic!("{why}"));
                assert_eq!(desc.reduction_mode, reduction);
                assert!(!desc.compare_enable);

                let native = encode_gfx10_ssharp(&parse_sampler_x(&words, false));
                assert_eq!((native[0] >> 12) & 7, compare - 1);
                assert_eq!((native[0] >> 29) & 3, mode);
            }
        }
        words[5] = 0;
        assert!(to_vk_sampler_desc(&parse_sampler_x(&words, true)).compare_enable);
    }

    #[test]
    fn minmax_reduction_requires_component_mapping_for_guest_swizzles() {
        for mode in [VK_SAMPLER_REDUCTION_MODE_MIN, VK_SAMPLER_REDUCTION_MODE_MAX] {
            let mut desc = crate::vk::SamplerDesc {
                reduction_mode: mode,
                ..crate::vk::SamplerDesc::default()
            };
            let mut reasons = Vec::new();
            indexed_reduction(&mut desc, true, false, |why| reasons.push(why));
            assert_eq!(desc.reduction_mode, VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE);
            assert_reasons(&reasons, &["filterMinmaxImageComponentMapping"]);
        }
    }

    #[test]
    fn lowered_unnormalized_aniso_literal_needs_no_sampler_approximation() {
        use pengvin_shader::{
            Descriptors, ShaderOptions, ShaderStage, Target, translate_gfx10_to_spirv,
        };

        let mut ssharp = ANISO.ssharp;
        ssharp[0] |= 1 << 15;
        ssharp[1] |= 1 << 28;
        ssharp[2] |= 1 << 14;
        let mut words = Vec::new();
        for (reg, word) in ssharp.into_iter().enumerate() {
            words.extend([0xBE90_03FF + ((reg as u32) << 16), word]);
        }
        words.extend([0xF080_0108, 0x0082_0004, 0xBF81_0000]);
        let code: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let options = ShaderOptions {
            stage: ShaderStage::Pixel,
            target: Target {
                descriptors: Descriptors::Indexed,
                ..Target::default()
            },
            ..ShaderOptions::default()
        };
        let shader = translate_gfx10_to_spirv(&code, &options).unwrap();
        let [literal] = shader.literal_samplers.as_slice() else {
            panic!("expected one lowered literal sampler");
        };
        let sampler = literal_sampler_desc(
            LiteralKey {
                ssharp: literal.ssharp,
                compare: literal.compare,
            },
            15.0,
            true,
            true,
            |why| panic!("{why}"),
        );
        assert_eq!(literal.ssharp, [0x0001_0000, 0, 0x18f0_0000, 0]);
        assert!(!sampler.unnormalized_coordinates);
        assert!(!sampler.anisotropy_enable);
    }

    #[test]
    fn the_titles_literal_samplers_sample_as_their_ssharp_says() {
        let shadow = literal_sampler_desc(SHADOW, 15.0, true, true, |_| {});
        let edge = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
        assert_eq!(
            (shadow.address_u, shadow.address_v, shadow.address_w),
            (edge, edge, edge)
        );
        assert!(shadow.compare_enable);
        assert_eq!(shadow.compare_op, VK_COMPARE_OP_LESS_OR_EQUAL);
        assert_eq!(
            (shadow.mag_filter, shadow.min_filter, shadow.mipmap_mode),
            (
                VK_FILTER_LINEAR,
                VK_FILTER_LINEAR,
                VK_SAMPLER_MIPMAP_MODE_LINEAR
            )
        );
        assert_eq!(f32::from_bits(shadow.max_lod_bits), 12.0);
        assert!(!shadow.anisotropy_enable);
        assert!(!shadow.unnormalized_coordinates);

        let aniso = sampler_desc(ANISO.ssharp, 15.0);
        let repeat = VK_SAMPLER_ADDRESS_MODE_REPEAT;
        assert_eq!(
            (aniso.address_u, aniso.address_v, aniso.address_w),
            (repeat, repeat, repeat)
        );
        assert!(aniso.anisotropy_enable);
        assert_eq!(f32::from_bits(aniso.max_anisotropy_bits), 4.0);
        assert!(!aniso.compare_enable);

        let white = sampler_desc(WHITE.ssharp, 15.0);
        let border = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER;
        assert_eq!(
            (white.address_u, white.address_v, white.address_w),
            (border, border, edge)
        );
        assert_eq!(white.border_color, VK_BORDER_COLOR_FLOAT_OPAQUE_WHITE);
    }

    #[test]
    fn an_unnormalized_literal_sampler_is_one_vulkan_allows() {
        let ssharp = encode_gfx10_ssharp(&SamplerDesc {
            mag: 0,
            min: 3,
            anisotropy: 4,
            compare: 4,
            address: [1, 4, 1],
            min_lod: 1.0,
            unnormalized: true,
            ..sampler()
        });
        let mut reasons = Vec::new();
        let key = LiteralKey {
            ssharp,
            compare: true,
        };
        let vk = literal_sampler_desc(key, 15.0, true, true, |why| reasons.push(why));
        assert_reasons(&reasons, &["unnormalized"]);
        assert!(vk.unnormalized_coordinates);
        assert_eq!(
            (vk.mag_filter, vk.min_filter, vk.mipmap_mode),
            (
                VK_FILTER_NEAREST,
                VK_FILTER_NEAREST,
                VK_SAMPLER_MIPMAP_MODE_NEAREST
            )
        );
        assert_eq!(
            (vk.address_u, vk.address_v, vk.address_w),
            (
                VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
                VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER,
                VK_SAMPLER_ADDRESS_MODE_REPEAT
            )
        );
        assert!(!vk.anisotropy_enable);
        assert_eq!(vk.max_anisotropy_bits, 1.0f32.to_bits());
        assert!(!vk.compare_enable);
        assert_eq!((vk.min_lod_bits, vk.max_lod_bits), (0, 0));
    }

    thread_local! {
        static LOST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        static STOPPED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        static HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    fn lost() -> bool {
        LOST.set(LOST.get() + 1);
        true
    }

    fn held_elsewhere() {
        HELD.set(HELD.get() + 1);
    }

    fn stopped() {
        STOPPED.set(STOPPED.get() + 1);
    }

    fn unlock_and_drop(file: Option<std::fs::File>) {
        if let Some(file) = file {
            let _ = file.unlock();
        }
    }

    #[test]
    fn derivative_adjustment_and_comparison_survive_literal_replay() {
        let dir = scratch("literal-derivative-adjustment");
        let path = dir.join(LITERALS_FILE);
        let literals = LiteralFile {
            path: &path,
            lost,
            held_elsewhere,
            stopped,
        };
        let (_, file) = literals.open();
        let ledger = LiteralLedger {
            file: Mutex::new(KeptFile {
                file,
                next_slot: FIRST_LITERAL_SLOT,
                ..KeptFile::default()
            }),
            ..LiteralLedger::default()
        };
        let slots = Mutex::new(Slots::new(FULL));
        let mut compare = SHADOW;
        compare.ssharp[2] |= 1 << 31;
        let ordinary = LiteralKey {
            compare: false,
            ..compare
        };
        assert_eq!(ledger.intern(&slots, compare, |_| true), Ok(FIRST_LITERAL_SLOT));
        assert_eq!(ledger.intern(&slots, ordinary, |_| true), Ok(FIRST_LITERAL_SLOT + 1));
        ledger.unlock();
        drop(ledger);

        let data = std::fs::read(&path).unwrap();
        let header = LITERALS_MAGIC.len();
        assert_eq!(data.len(), header + 2 * LITERAL_RECORD_SIZE);
        assert_eq!(data[header + 11], 0x98);
        assert_eq!(data[header + 16], 1);
        assert_eq!(data[header + LITERAL_RECORD_SIZE + 11], 0x98);
        assert_eq!(data[header + LITERAL_RECORD_SIZE + 16], 0);

        let (keys, file) = literals.open();
        assert_eq!(keys, [compare, ordinary]);
        for key in keys {
            let mut reasons = Vec::new();
            let desc = literal_sampler_desc(key, 15.0, true, true, |why| reasons.push(why));
            assert_reasons(&reasons, &["DERIV_ADJUST_EN"]);
            assert_eq!(desc.compare_enable, key.compare);
        }
        unlock_and_drop(file);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_literal_samplers_bias_and_lod_range_are_ones_vulkan_allows() {
        let desc_on = |max_bias, bias, min_lod, max_lod| {
            sampler_desc(
                encode_gfx10_ssharp(&SamplerDesc {
                    bias,
                    min_lod,
                    max_lod,
                    ..sampler()
                }),
                max_bias,
            )
        };
        let desc = |bias, min_lod, max_lod| desc_on(16.0, bias, min_lod, max_lod);
        let bias = |desc: crate::vk::SamplerDesc| f32::from_bits(desc.mip_lod_bias_bits);
        let lods = |desc: crate::vk::SamplerDesc| {
            (
                f32::from_bits(desc.min_lod_bits),
                f32::from_bits(desc.max_lod_bits),
            )
        };
        assert_eq!(bias(desc(-32.0, 0.0, 15.0)), -15.0);
        assert_eq!(bias(desc(8191.0 / 256.0, 0.0, 15.0)), 15.0);
        assert_eq!(bias(desc(-1.25, 0.0, 15.0)), -1.25);
        assert_eq!(lods(desc(0.0, 6.0, 2.0)), (6.0, 6.0));
        assert_eq!(lods(desc(0.0, 2.0, 6.0)), (2.0, 6.0));
        assert_eq!(bias(desc_on(2.0, -3.5, 0.0, 15.0)), -2.0);
        assert_eq!(bias(desc_on(2.0, 1.25, 0.0, 15.0)), 1.25);
        assert_eq!(bias(desc_on(f32::NAN, 31.0, 0.0, 15.0)), 15.0);

        let unnormalized = sampler_desc(
            encode_gfx10_ssharp(&SamplerDesc {
                bias: 3.5,
                unnormalized: true,
                ..sampler()
            }),
            15.0,
        );
        assert_eq!(bias(unnormalized), 0.0);
    }

    #[test]
    fn lod_words_pack_the_console_fields() {
        let desc = crate::vk::SamplerDesc::default()
            .with_lod_range(0.5, 2.0)
            .with_mip_lod_bias(-1.0);
        assert_eq!(
            lod_words(&desc),
            [128 | (512 << 12), (-256i32 as u32) & 0x3FFF]
        );
        let far = crate::vk::SamplerDesc {
            unnormalized_coordinates: true,
            ..desc.with_lod_range(0.0, 1000.0)
        };
        assert_eq!(
            lod_words(&far),
            [4095 << 12, ((-256i32 as u32) & 0x3FFF) | (1 << 31)]
        );
    }

    #[test]
    fn image_atomics_go_through_an_r32_view() {
        assert_eq!(atomic_uav_key(key(41, 1)), Some(key(42, 1)));
        assert_eq!(atomic_uav_key(key(39, 1)), Some(key(42, 1)));
        assert_eq!(atomic_uav_key(key(43, 5)), Some(key(43, 5)));
        assert_eq!(atomic_uav_key(key(28, 1)), None);
        assert_eq!(
            atomic_uav_key(ImageViewKey {
                plane_slice: 1,
                ..key(41, 1)
            }),
            None
        );
    }

}
