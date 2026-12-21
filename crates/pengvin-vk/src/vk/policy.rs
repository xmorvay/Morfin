//! Device policy shared by the Linux and Win32 Vulkan hosts.
use super::ffi::{
    VK_DRIVER_ID_MESA_RADV, VK_DRIVER_ID_NVIDIA_PROPRIETARY, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
    VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
    VK_MEMORY_PROPERTY_LAZILY_ALLOCATED_BIT, VK_MEMORY_PROPERTY_PROTECTED_BIT,
    VK_SHADER_STAGE_COMPUTE_BIT, VkPhysicalDeviceMemoryProperties, VkPhysicalDeviceProperties,
    VkResult,
};
use pengvin_shader::HostGfx;

const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;

const UNIFIED_BLOCK: u64 = 64 * MIB;
const UNIFIED_STEP: u64 = 2 * MIB;
const UNIFIED_LOW_WATER: u64 = UNIFIED_BLOCK / 2;
const UNIFIED_SPARE: u64 = 2 * UNIFIED_BLOCK;
const UNIFIED_MOST_SPARE: u64 = 4 * UNIFIED_BLOCK;
const DEFAULT_VRAM_SLACK_SHARE: u64 = 32;

const PLAIN_SMALL_BLOCK: u64 = 4 * MIB;
const PLAIN_SMALL_CUTOFF: u64 = MIB;
const PLAIN_CARD_BLOCK: u64 = 16 * MIB;
const PLAIN_SPILL_BLOCK: u64 = 64 * MIB;
const PLAIN_STEP: u64 = 64 * KIB;
const PLAIN_LOW_WATER: u64 = 8 * MIB;
const PLAIN_SPARE: u64 = 32 * MIB;
const PLAIN_MOST_SPARE: u64 = 64 * MIB;

/// Quirk for `VK_DRIVER_ID_NVIDIA_PROPRIETARY`: keep 1/16 of VRAM (clamped to 768 MiB–1 GiB,
/// capped at half the heap) free to avoid driver PCIe migrations and `vkQueueSubmit2` stalls
/// (#13, #259).
const MIGRATION_SLACK_SHARE: u64 = 16;
const MIGRATION_SLACK_MIN: u64 = 768 * MIB;
const MIGRATION_SLACK_MAX: u64 = 1024 * MIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadroomRule {
    pub share: u64,
    pub clamp: Option<(u64, u64)>,
}

impl HeadroomRule {
    pub fn bytes_for(self, heap_size: u64) -> u64 {
        let raw = heap_size / self.share;
        match self.clamp {
            Some((min, max)) => raw.clamp(min, max).min(heap_size / 2),
            None => raw,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpillTypes {
    pub host_visible_uncached: u32,
    pub host_visible_cached: u32,
    pub system_only: u32,
}

impl SpillTypes {
    pub fn from_flags(flags_list: &[u32], allow_system_only: bool) -> Self {
        let mut out = Self::default();
        for (k, &flags) in flags_list.iter().take(32).enumerate() {
            if flags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT != 0 {
                continue;
            }
            let bit = 1u32 << k;
            if flags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT != 0 {
                if flags & VK_MEMORY_PROPERTY_HOST_CACHED_BIT == 0 {
                    out.host_visible_uncached |= bit;
                } else {
                    out.host_visible_cached |= bit;
                }
            } else if allow_system_only {
                out.system_only |= bit;
            }
        }
        out
    }

    pub fn select(self, memory_type_bits: u32) -> Option<u32> {
        for mask in [
            self.host_visible_uncached,
            self.host_visible_cached,
            self.system_only,
        ] {
            let m = mask & memory_type_bits;
            if m != 0 {
                return Some(m.trailing_zeros());
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolPolicy {
    pub block: u64,
    pub card_block: u64,
    pub spill_block: u64,
    pub small_card_block: u64,
    pub small_card_cutoff: u64,
    pub floor_caller_blocks: bool,
    pub step: u64,
    pub low_water: u64,
    pub spare: u64,
    pub most_spare: u64,
    pub drop_spares_under_pressure: bool,
    pub spill_types: SpillTypes,
    pub spill_textures_on_budget: bool,
    pub heap_headroom: [u64; 16],
}

impl PoolPolicy {
    pub const UNIFIED: Self = Self {
        block: UNIFIED_BLOCK,
        card_block: UNIFIED_BLOCK,
        spill_block: UNIFIED_BLOCK,
        small_card_block: 0,
        small_card_cutoff: 0,
        floor_caller_blocks: false,
        step: UNIFIED_STEP,
        low_water: UNIFIED_LOW_WATER,
        spare: UNIFIED_SPARE,
        most_spare: UNIFIED_MOST_SPARE,
        drop_spares_under_pressure: false,
        spill_types: SpillTypes {
            host_visible_uncached: 0,
            host_visible_cached: 0,
            system_only: 0,
        },
        spill_textures_on_budget: false,
        heap_headroom: [0; 16],
    };

    pub const PLAIN_VULKAN: Self = Self {
        block: UNIFIED_BLOCK,
        card_block: PLAIN_CARD_BLOCK,
        spill_block: PLAIN_SPILL_BLOCK,
        small_card_block: PLAIN_SMALL_BLOCK,
        small_card_cutoff: PLAIN_SMALL_CUTOFF,
        floor_caller_blocks: true,
        step: PLAIN_STEP,
        low_water: PLAIN_LOW_WATER,
        spare: PLAIN_SPARE,
        most_spare: PLAIN_MOST_SPARE,
        drop_spares_under_pressure: true,
        spill_types: SpillTypes {
            host_visible_uncached: 0,
            host_visible_cached: 0,
            system_only: 0,
        },
        spill_textures_on_budget: false,
        heap_headroom: [0; 16],
    };

    pub(crate) fn resolve(
        unified_memory: bool,
        driver_id: u32,
        heap_sizes: &[u64],
        memory_type_flags: &[u32],
    ) -> Self {
        let mut policy = if unified_memory {
            Self::UNIFIED
        } else {
            Self::PLAIN_VULKAN
        };
        let nvidia_proprietary = driver_id == VK_DRIVER_ID_NVIDIA_PROPRIETARY;
        let headroom_rule = if nvidia_proprietary {
            HeadroomRule {
                share: MIGRATION_SLACK_SHARE,
                clamp: Some((MIGRATION_SLACK_MIN, MIGRATION_SLACK_MAX)),
            }
        } else {
            HeadroomRule {
                share: DEFAULT_VRAM_SLACK_SHARE,
                clamp: None,
            }
        };
        policy.spill_types = SpillTypes::from_flags(memory_type_flags, nvidia_proprietary);
        policy.spill_textures_on_budget = driver_id != VK_DRIVER_ID_MESA_RADV;
        for (slot, &size) in policy
            .heap_headroom
            .iter_mut()
            .zip(heap_sizes.iter().take(16))
        {
            *slot = headroom_rule.bytes_for(size);
        }
        policy
    }

    pub fn block_size(&self, ours: bool, device_local: bool) -> u64 {
        if ours {
            self.block
        } else if device_local {
            self.card_block
        } else {
            self.spill_block
        }
    }

    pub fn caller_min_block(&self, ours: bool, device_local: bool, size: u64) -> u64 {
        if !self.floor_caller_blocks || ours {
            0
        } else if !device_local {
            self.spill_block
        } else if size <= self.small_card_cutoff {
            self.small_card_block
        } else {
            self.card_block
        }
    }

    pub fn headroom(&self, heap: u32) -> u64 {
        self.heap_headroom.get(heap as usize).copied().unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct F32Denormals {
    pub flush_to_zero: bool,
    pub preserve: bool,
    pub independence: u32,
}

impl F32Denormals {
    fn independence(self) -> pengvin_shader::spirv::DenormIndependence {
        use pengvin_shader::spirv::DenormIndependence;
        match self.independence {
            0 => DenormIndependence::Bits32Only,
            1 => DenormIndependence::All,
            _ => DenormIndependence::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderFacts {
    pub stencil_export: bool,
    pub pack_half_not_rtz: bool,
    pub rounds_halves_toward_zero: bool,
    pub lds_limits: pengvin_shader::LdsLimits,
    pub uniform_mesh_outputs: bool,
    pub guarded_lane_shuffle: bool,
    pub widen_rcp_f16: bool,
    pub nvidia_shapes: bool,
    pub flushes_f32_denormals: bool,
    pub keeps_f32_denormals: bool,
    pub denorm_independence: pengvin_shader::spirv::DenormIndependence,
    pub partial_hw_f32_flush: bool,
    pub keeps_nan_payloads: bool,
    pub split_utof: bool,
    pub log2: bool,
    pub abs_as_select: bool,
}

impl ShaderFacts {
    pub(crate) fn resolve(
        driver_id: u32,
        shader_stencil_export: bool,
        shader_rounding_mode_rtz_f16: bool,
        f32_denormals: F32Denormals,
        max_compute_lds: u32,
        max_mesh_lds: u32,
        max_task_lds: u32,
    ) -> Self {
        let nvidia_proprietary = driver_id == VK_DRIVER_ID_NVIDIA_PROPRIETARY;
        let radv = driver_id == VK_DRIVER_ID_MESA_RADV;
        let defaults = pengvin_shader::LdsLimits::DEFAULT;
        let clamp = |reported: u32, cap: u32| if reported > 0 { reported.min(cap) } else { cap };
        Self {
            stencil_export: shader_stencil_export,
            pack_half_not_rtz: !radv,
            rounds_halves_toward_zero: shader_rounding_mode_rtz_f16,
            lds_limits: pengvin_shader::LdsLimits {
                compute: clamp(max_compute_lds, defaults.compute),
                mesh: clamp(max_mesh_lds, defaults.mesh),
                task: clamp(max_task_lds, defaults.task),
            },
            uniform_mesh_outputs: nvidia_proprietary,
            guarded_lane_shuffle: nvidia_proprietary,
            widen_rcp_f16: nvidia_proprietary,
            nvidia_shapes: nvidia_proprietary,
            flushes_f32_denormals: f32_denormals.flush_to_zero,
            keeps_f32_denormals: f32_denormals.preserve,
            denorm_independence: f32_denormals.independence(),
            partial_hw_f32_flush: false,
            // No property reports it either: RADV's conversions are the card's own and keep a
            // NaN's sign and payload; NVIDIA's give a canonical NaN.
            keeps_nan_payloads: radv,
            split_utof: nvidia_proprietary,
            // RADV's compiler makes GLSL `Log2` the card's own `v_log_f32`. NVIDIA's misses
            // the `v_log_f32` row of pengvin-shader's `harness/instructions.rs` on the card, so
            // everywhere else the translation works the logarithm out itself.
            log2: radv,
            abs_as_select: nvidia_proprietary,
        }
    }

    pub fn apply(self, target: &mut pengvin_shader::Target) {
        target.stencil_export = self.stencil_export;
        target.pack_half_not_rtz = self.pack_half_not_rtz;
        target.rounds_halves_toward_zero = self.rounds_halves_toward_zero;
        target.lds_limits = self.lds_limits;
        target.uniform_mesh_outputs = self.uniform_mesh_outputs;
        target.guarded_lane_shuffle = self.guarded_lane_shuffle;
        target.widen_rcp_f16 = self.widen_rcp_f16;
        target.nvidia_shapes = self.nvidia_shapes;
        target.flushes_f32_denormals = self.flushes_f32_denormals;
        target.keeps_f32_denormals = self.keeps_f32_denormals;
        target.denorm_independence = self.denorm_independence;
        target.partial_hw_f32_flush = self.partial_hw_f32_flush;
        target.keeps_nan_payloads = self.keeps_nan_payloads;
        target.split_utof = self.split_utof;
        target.log2 = self.log2;
        target.abs_as_select = self.abs_as_select;
    }

    pub fn target(self, gfx: HostGfx) -> pengvin_shader::Target {
        let mut target = pengvin_shader::Target {
            gfx,
            ..pengvin_shader::Target::default()
        };
        self.apply(&mut target);
        target
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetCaps {
    pub compute_wave64: bool,
    pub compute_wave32_paired: bool,
    pub raw_descriptors: bool,
    pub compute_derivative_groups: [bool; 2],
    pub fragment_barycentric: bool,
}

impl TargetCaps {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve(
        unified_memory: bool,
        subgroup_size_control: bool,
        compute_full_subgroups: bool,
        required_subgroup_size_stages: u32,
        min_subgroup_size: u32,
        max_subgroup_size: u32,
        vulkan_memory_model: bool,
        compute_derivative_groups: [bool; 2],
        fragment_barycentric: bool,
    ) -> Self {
        let compute_subgroups = subgroup_size_control
            && compute_full_subgroups
            && (required_subgroup_size_stages & VK_SHADER_STAGE_COMPUTE_BIT) != 0;
        let has_lanes = |lanes: u32| {
            compute_subgroups && lanes >= min_subgroup_size && lanes <= max_subgroup_size
        };
        Self {
            compute_wave64: has_lanes(64),
            compute_wave32_paired: has_lanes(32) && vulkan_memory_model,
            raw_descriptors: unified_memory,
            compute_derivative_groups,
            fragment_barycentric,
        }
    }

    pub fn supported_targets(
        self,
        base: pengvin_shader::Target,
        native_bvh64: bool,
    ) -> Vec<pengvin_shader::Target> {
        use pengvin_shader::spirv::{
            Addresses, Descriptors as ShaderDescriptors, RayNodes, Wave64,
        };

        let mut wave64s = Vec::with_capacity(2);
        if self.compute_wave64 {
            wave64s.push(Wave64::Native);
        }
        if self.compute_wave32_paired {
            wave64s.push(Wave64::Paired);
        }

        let mut descriptor_modes = Vec::with_capacity(2);
        if self.raw_descriptors {
            descriptor_modes.push(ShaderDescriptors::Raw);
        }
        descriptor_modes.push(ShaderDescriptors::Indexed);

        let mut address_modes = Vec::with_capacity(2);
        if self.raw_descriptors {
            address_modes.push(Addresses::Identity);
        }
        address_modes.push(Addresses::Rebased);

        let mut ray_modes = Vec::with_capacity(2);
        if self.raw_descriptors && native_bvh64 {
            ray_modes.push(RayNodes::Native);
        }
        ray_modes.push(RayNodes::Lowered);

        let mut targets = Vec::new();
        for &wave64 in &wave64s {
            for &descriptors in &descriptor_modes {
                for &addresses in &address_modes {
                    for &ray_nodes in &ray_modes {
                        let target = pengvin_shader::Target {
                            descriptors,
                            addresses,
                            wave64,
                            ray_nodes,
                            compute_derivative_groups: self.compute_derivative_groups,
                            fragment_barycentric: self.fragment_barycentric,
                            ..base
                        };
                        if target.unported().is_none() {
                            targets.push(target);
                        }
                    }
                }
            }
        }
        targets
    }
}

pub(super) const NVIDIA_F32_DENORMALS: F32Denormals = F32Denormals {
    flush_to_zero: false,
    preserve: false,
    independence: 1,
};

pub fn nvidia_target() -> pengvin_shader::Target {
    let mut base = pengvin_shader::Target {
        turns: false,
        quad_mask_word: true,
        ..pengvin_shader::Target::default()
    };
    ShaderFacts::resolve(
        VK_DRIVER_ID_NVIDIA_PROPRIETARY,
        false,
        false,
        NVIDIA_F32_DENORMALS,
        49_152,
        28_672,
        32_768,
    )
    .apply(&mut base);
    let caps = TargetCaps::resolve(
        false,
        true,
        true,
        VK_SHADER_STAGE_COMPUTE_BIT,
        32,
        32,
        true,
        [true, true],
        true,
    );
    caps.supported_targets(base, false)[0]
}

pub const fn wave_lanes(wave64: bool, mode: pengvin_shader::spirv::Wave64) -> u32 {
    match (wave64, mode) {
        (true, pengvin_shader::spirv::Wave64::Native) => 64,
        (true, pengvin_shader::spirv::Wave64::Paired) | (false, _) => 32,
    }
}

pub fn describe_target(target: &pengvin_shader::Target) -> String {
    format!(
        "gfx={:?} descriptors={:?} addresses={:?} wave64={:?} ray_nodes={:?}",
        target.gfx, target.descriptors, target.addresses, target.wave64, target.ray_nodes
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArenaFacts {
    pub sparse_binding: bool,
    pub sparse_residency_buffer: bool,
    pub sparse_residency_aliased: bool,
    pub sparse_queue: bool,
    pub sparse_address_space: u64,
    pub max_buffer_size: u64,
    pub card_memory: Option<u32>,
    pub non_resident_strict: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArenaMissing {
    SparseBinding,
    SparseResidencyBuffer,
    SparseResidencyAliased,
    SparseQueue,
    AddressSpace {
        has: u64,
        needs: u64,
    },
    BufferSize {
        has: u64,
        needs: u64,
    },
    CardMemory,
    Made {
        call: &'static str,
        result: VkResult,
    },
}

impl std::fmt::Display for ArenaMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::SparseBinding => f.write_str("the device has no sparseBinding"),
            Self::SparseResidencyBuffer => f.write_str("the device has no sparseResidencyBuffer"),
            Self::SparseResidencyAliased => f.write_str("the device has no sparseResidencyAliased"),
            Self::SparseQueue => f.write_str("no queue family binds sparse memory"),
            Self::AddressSpace { has, needs } => write!(
                f,
                "sparseAddressSpaceSize is {has:#x} and the title's addresses take {needs:#x}"
            ),
            Self::BufferSize { has, needs } => {
                write!(
                    f,
                    "maxBufferSize is {has:#x} and the title's addresses take {needs:#x}"
                )
            }
            Self::CardMemory => {
                f.write_str("the device has no device-local memory type a sparse buffer binds")
            }
            Self::Made { call, result } => write!(f, "{call} failed ({result})"),
        }
    }
}

impl ArenaFacts {
    pub fn card_memory(memory: &VkPhysicalDeviceMemoryProperties, allowed: u32) -> Option<u32> {
        let types = &memory.memoryTypes[..(memory.memoryTypeCount as usize).min(32)];
        let heaps = &memory.memoryHeaps[..(memory.memoryHeapCount as usize).min(16)];
        let flags = |kind: u32| types[kind as usize].propertyFlags;
        let size = |kind: u32| {
            heaps
                .get(types[kind as usize].heapIndex as usize)
                .map_or(0, |heap| heap.size)
        };
        let binds = |&kind: &u32| {
            allowed & (1 << kind) != 0
                && flags(kind) & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT != 0
                && flags(kind)
                    & (VK_MEMORY_PROPERTY_LAZILY_ALLOCATED_BIT | VK_MEMORY_PROPERTY_PROTECTED_BIT)
                    == 0
        };
        let hidden = |kind: u32| flags(kind) & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT == 0;
        (0..types.len() as u32)
            .rev()
            .filter(binds)
            .max_by_key(|&kind| (hidden(kind), size(kind)))
    }

    pub fn sparse_limits(props: &VkPhysicalDeviceProperties) -> (u64, bool) {
        (
            props.limitsAndSparse[56 / 8],
            props.limitsAndSparse[520 / 8] as u32 != 0,
        )
    }

    pub const fn missing(&self, span: u64) -> Option<ArenaMissing> {
        if !self.sparse_binding {
            Some(ArenaMissing::SparseBinding)
        } else if !self.sparse_residency_buffer {
            Some(ArenaMissing::SparseResidencyBuffer)
        } else if !self.sparse_residency_aliased {
            Some(ArenaMissing::SparseResidencyAliased)
        } else if !self.sparse_queue {
            Some(ArenaMissing::SparseQueue)
        } else if self.sparse_address_space < span {
            Some(ArenaMissing::AddressSpace {
                has: self.sparse_address_space,
                needs: span,
            })
        } else if self.max_buffer_size < span {
            Some(ArenaMissing::BufferSize {
                has: self.max_buffer_size,
                needs: span,
            })
        } else if self.card_memory.is_none() {
            Some(ArenaMissing::CardMemory)
        } else {
            None
        }
    }
}
