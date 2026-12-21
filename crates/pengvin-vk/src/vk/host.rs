#[cfg(test)]
use super::ffi::{
    VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_SHADER_STAGE_COMPUTE_BIT,
};
use pengvin_shader::HostGfx;

use super::context::{UmFeatures, VkContext};
use super::image::FormatSupport;
use super::ffi::{
    VK_DRIVER_ID_MESA_RADV, VK_DRIVER_ID_NVIDIA_PROPRIETARY, VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
    VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU,
    VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU, VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU,
    VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV,
    VK_UM_IDENTITY_HEAP_SIZE_RADV, VkPhysicalDeviceMemoryProperties,
    VkPhysicalDeviceProperties,
};

pub(super) const GFX10_1: u32 = 0x0a01;
const GFX11_0: u32 = 0x0b00;

static GFX11_NATIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub fn gfx11_native_on(gfx11_0: bool) -> bool {
    *GFX11_NATIVE.get_or_init(|| gfx11_0)
}

pub fn gfx11_native() -> bool {
    GFX11_NATIVE.get().copied().unwrap_or(false)
}

pub use super::policy::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueFacts {
    pub extra_groups_costly: bool,
    pub provider_takes_a_queue: bool,
}

impl QueueFacts {
    pub(super) fn of(driver: u32, arena: bool, compute_lanes: bool) -> Self {
        // Named for what the host does, never for who made it. Extra channel groups were
        // proved costly on NVIDIA's GSP firmware (#755 U70, the plan `kowalski` made); the
        // arena's sparse binds need a queue wherever the arena is the provider.
        Self {
            extra_groups_costly: driver == VK_DRIVER_ID_NVIDIA_PROPRIETARY || !compute_lanes,
            provider_takes_a_queue: arena,
        }
    }
}

/// The memory type the patched RADV gives for objects at title addresses: no property flags, on a
/// heap with no flags of exactly `VK_UM_IDENTITY_HEAP_SIZE_RADV`. No stock driver reports it.
pub fn identity_type(memory: &VkPhysicalDeviceMemoryProperties) -> Option<u32> {
    let types = &memory.memoryTypes[..(memory.memoryTypeCount as usize).min(32)];
    let heaps = &memory.memoryHeaps[..(memory.memoryHeapCount as usize).min(16)];
    types.iter().position(|kind| {
        kind.propertyFlags == 0
            && heaps
                .get(kind.heapIndex as usize)
                .is_some_and(|heap| heap.flags == 0 && heap.size == VK_UM_IDENTITY_HEAP_SIZE_RADV)
    })
    .map(|kind| kind as u32)
}

pub fn driver_maps_title_memory(driver: u32, memory: &VkPhysicalDeviceMemoryProperties) -> bool {
    driver == VK_DRIVER_ID_MESA_RADV && identity_type(memory).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderChoice {
    Driver,
    Arena,
}

pub fn choose_provider(
    device: &str,
    driver_maps: bool,
    lacks: Option<super::provider::Lacks>,
    answers_facts: bool,
    missing: Option<ArenaMissing>,
) -> Result<ProviderChoice, Refusal> {
    if driver_maps {
        return match lacks {
            None => Ok(ProviderChoice::Driver),
            Some((entry, provider)) => Err(Refusal::NoEntry { device: device.to_string(), entry, provider }),
        };
    }
    if answers_facts {
        return Err(Refusal::NoIdentityMemory);
    }
    missing.map_or(Ok(ProviderChoice::Arena), |missing| Err(Refusal::NoArena(missing)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleMemory {
    Identity,
    Rebased { base: u64, size: u64 },
}

impl TitleMemory {
    pub const fn card_base(self) -> u64 {
        match self {
            Self::Identity => 0,
            Self::Rebased { base, .. } => base,
        }
    }

    pub const fn holds(self, va: u64, len: u64) -> bool {
        match self {
            Self::Identity => true,
            Self::Rebased { base, size } => {
                base != 0
                    && base.checked_add(size).is_some()
                    && match va.checked_add(len) {
                        Some(end) => end <= size,
                        None => false,
                    }
            }
        }
    }

    pub const fn pools_on_card(self) -> bool {
        matches!(self, Self::Identity)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderFacts {
    pub memory_waits_on_card: bool,
    /// The card also waits on 64-bit values.
    pub wide_memory_waits_on_card: bool,
    pub rect_lists_on_card: bool,
    /// A draw sets the console's per-pixel sample mask on the card (`vkCmdSetQuadMaskPENGVIN`); elsewhere every
    /// pixel stage reads it as a push word.
    pub quad_mask_on_card: bool,
    pub shows_device_memory: bool,
}

impl ProviderFacts {
    pub(crate) const fn resolve(unified: Option<UmFeatures>, title_memory: TitleMemory) -> Self {
        let driver_identity = unified.is_some() && matches!(title_memory, TitleMemory::Identity);
        let memory_wait = match unified {
            Some(f) => f.memory_wait,
            None => false,
        };
        let rect_lists = match unified {
            Some(f) => f.rect_list == VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV,
            None => false,
        };
        let quad_mask = match unified {
            Some(f) => f.quad_mask,
            None => false,
        };
        Self {
            memory_waits_on_card: memory_wait,
            wide_memory_waits_on_card: match unified {
                Some(f) => memory_wait && f.gfx_version != GFX10_1,
                None => false,
            },
            rect_lists_on_card: rect_lists,
            quad_mask_on_card: quad_mask,
            shows_device_memory: driver_identity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConcurrencyCap {
    pub thread_divisor: usize,
    pub min: usize,
    pub max: usize,
}

impl ConcurrencyCap {
    pub const fn limit(self, host_threads: usize) -> usize {
        let div = if self.thread_divisor == 0 {
            1
        } else {
            self.thread_divisor
        };
        let scaled = host_threads / div;
        if scaled < self.min {
            self.min
        } else if scaled > self.max {
            self.max
        } else {
            scaled
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrecompileBuckets {
    pub bucket_mb: [usize; 3],
    pub budget_pct: usize,
    pub small_reserve_mb: usize,
    pub primitive_geom_mult: usize,
    pub vertex_geom_mult: usize,
    pub wave64_pixel_mult: usize,
    pub wave32_pixel_mult: usize,
    pub wave64_compute_mult: usize,
    pub origin_graphics_mult: usize,
    pub graphics_heavy_weight: usize,
    pub compute_heavy_weight: usize,
    pub graphics_medium_weight: usize,
    pub compute_medium_weight: usize,
}

impl PrecompileBuckets {
    pub const fn budget_mb(self, host_memory_bytes: Option<u64>, pool_workers: usize) -> usize {
        let Some(bytes) = host_memory_bytes else {
            return usize::MAX;
        };
        let cap_mb = (bytes >> 20) as usize;
        let total_target = cap_mb.saturating_mul(self.budget_pct) / 100;
        let small_reserve = pool_workers.saturating_mul(self.small_reserve_mb);
        let floor = if self.bucket_mb[2] < total_target {
            self.bucket_mb[2]
        } else {
            total_target
        };
        let remaining = total_target.saturating_sub(small_reserve);
        if remaining > floor { remaining } else { floor }
    }

    /// The bucket whose memory a stage of `words` real SPIR-V words is charged, at the heavy
    /// charge's bytes per word, the same for graphics and compute.
    pub const fn bucket_for_words(self, words: usize, bytes_per_word: u64) -> u8 {
        let mb = (words as u64).saturating_mul(bytes_per_word) >> 20;
        if mb >= self.bucket_mb[2] as u64 {
            2
        } else if mb >= self.bucket_mb[1] as u64 {
            1
        } else {
            0
        }
    }

    pub const fn bucket(self, is_graphics: bool, is_primitive_or_w64_ps: bool, weight: usize) -> u8 {
        if (is_graphics && is_primitive_or_w64_ps && weight >= self.graphics_heavy_weight)
            || (!is_graphics && weight >= self.compute_heavy_weight)
        {
            2
        } else if (is_graphics && weight >= self.graphics_medium_weight)
            || (!is_graphics && weight >= self.compute_medium_weight)
        {
            1
        } else {
            0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RssWatermark {
    pub below_64gib_pct: u64,
    pub at_least_64gib_pct: u64,
}

impl RssWatermark {
    pub const fn limit_bytes(self, host_memory_bytes: u64) -> u64 {
        let pct = if host_memory_bytes >= (64u64 << 30) {
            self.at_least_64gib_pct
        } else {
            self.below_64gib_pct
        };
        host_memory_bytes.saturating_mul(pct) / 100
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompilePolicy {
    pub shared_compile_gate: bool,
    pub play_concurrency: Option<ConcurrencyCap>,
    pub precompile_buckets: Option<PrecompileBuckets>,
    pub precompile_rss_limit: Option<RssWatermark>,
    /// The most one heavy precompile build is charged; without an RSS checkpoint the budget over
    /// it gives a fixed count (#1562).
    pub precompile_heavy_build_bytes: u64,
    pub precompile_heavy_bytes_per_word: u64,
    pub precompile_heavy_min_bytes: u64,
}

impl CompilePolicy {
    pub const fn free() -> Self {
        Self {
            shared_compile_gate: false,
            play_concurrency: None,
            precompile_buckets: None,
            precompile_rss_limit: None,
            precompile_heavy_build_bytes: 512 << 20,
            // No RSS checkpoint: a fixed count, nothing charged.
            precompile_heavy_bytes_per_word: 0,
            precompile_heavy_min_bytes: 0,
        }
    }

    pub const fn bounded() -> Self {
        Self {
            shared_compile_gate: true,
            play_concurrency: Some(ConcurrencyCap {
                thread_divisor: 6,
                min: 2,
                max: 4,
            }),
            precompile_buckets: Some(PrecompileBuckets {
                bucket_mb: [0, 1024, 2500],
                budget_pct: 60,
                small_reserve_mb: 256,
                primitive_geom_mult: 5,
                vertex_geom_mult: 2,
                wave64_pixel_mult: 4,
                wave32_pixel_mult: 2,
                wave64_compute_mult: 4,
                origin_graphics_mult: 2,
                graphics_heavy_weight: 150_000,
                compute_heavy_weight: 200_000,
                graphics_medium_weight: 80_000,
                compute_medium_weight: 120_000,
            }),
            precompile_rss_limit: Some(RssWatermark {
                below_64gib_pct: 65,
                at_least_64gib_pct: 80,
            }),
            // Programs built alone on NVIDIA's driver took the whole step, baseline included, to
            // up to 5,618 MiB RSS: compute 2685 on an RTX 4060 Ti (driver 620.85.02); 182 at
            // 4,844-4,849 MiB on two rigs (#1562). Rounded up to 6 GiB.
            precompile_heavy_build_bytes: 6 << 30,
            // Incremental peak RSS per real SPIR-V word measured alone (`pengvin shaders alone`,
            // cold driver cache) on NVIDIA driver 620.85.02 across 389K-2.04M word compute
            // stages (#1548/#1562): 388,999 -> +281 MiB (757 B/word); 776,190 -> +739 MiB (998);
            // 941,195 -> +1,025 MiB (1,142); 993,295 -> +1,129 MiB (1,192); 1,340,273 -> +1,852
            // MiB (1,449); 1,474,756 -> +1,896 MiB (1,348); 1,561,232 -> +2,189 MiB (1,470);
            // 2,036,072 -> +1,838 MiB (947). `heavy_room` already adds process baseline `base`
            // separately, so charging incremental bytes per word at 1,664 B/word (1.625 KiB/word)
            // keeps +13% headroom above the 1,470 B/word worst case while the live RSS read and
            // checkpoint bound any remaining variance.
            precompile_heavy_bytes_per_word: 1664,
            // A stage of 16,384 words, heavy by its size alone, is 26 MiB at that rate. 64 MiB
            // counts the compiler's own working set for the smallest stages of a heavy job and
            // still lets a worker's worth of them run beside the large ones: 32 are 2 GiB.
            precompile_heavy_min_bytes: 64 << 20,
        }
    }

    /// Also the line heavy compiles are admitted up to, so the two cannot disagree (#1562).
    pub fn precompile_rss_checkpoint(self, memory: u64) -> Option<u64> {
        self.precompile_rss_limit
            .map(|watermark| watermark.limit_bytes(memory))
    }

    pub const fn for_driver(driver_id: u32) -> Self {
        if driver_id == VK_DRIVER_ID_NVIDIA_PROPRIETARY {
            Self::bounded()
        } else {
            Self::free()
        }
    }

    pub const fn shared_limit(
        self,
        host_threads: usize,
        full_width: bool,
        explicit_limit: usize,
    ) -> usize {
        if explicit_limit != 0 {
            return explicit_limit;
        }
        let threads = if host_threads == 0 { 1 } else { host_threads };
        if full_width {
            return threads;
        }
        match self.play_concurrency {
            Some(cap) => cap.limit(threads),
            None => threads,
        }
    }

    pub const fn clamp_workers(
        self,
        workers: usize,
        host_threads: usize,
        full_width: bool,
        explicit_limit: usize,
    ) -> usize {
        if self.play_concurrency.is_none() {
            return workers;
        }
        let limit = self.shared_limit(host_threads, full_width, explicit_limit);
        if workers < limit { workers } else { limit }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureSweepStep {
    pub budget: usize,
    pub idle_frames: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureSweepPolicy {
    pub normal: TextureSweepStep,
    pub under_pressure: TextureSweepStep,
}

impl TextureSweepPolicy {
    pub const fn pressure_adaptive() -> Self {
        Self {
            normal: TextureSweepStep {
                budget: 256,
                idle_frames: 120,
            },
            under_pressure: TextureSweepStep {
                budget: 2048,
                idle_frames: 30,
            },
        }
    }

    pub(crate) const fn for_host(images_by_level: bool) -> Option<Self> {
        if images_by_level {
            None
        } else {
            Some(Self::pressure_adaptive())
        }
    }

    pub const fn step(self, pressure_high: bool) -> TextureSweepStep {
        if pressure_high {
            self.under_pressure
        } else {
            self.normal
        }
    }
}

const fn supports_images_by_level(unified: Option<UmFeatures>) -> bool {
    matches!(
        unified,
        Some(f) if matches!(f.gfx_version, 0x0a03 | GFX11_0 | 0x0c00)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Card {
    pub vendor: u32,
    pub device: u32,
    pub pipeline_cache_uuid: [u8; 16],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rdna {
    None,
    Rdna2,
    Rdna3,
    Rdna4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dp4a {
    Present,
    RadeonBeforeRdna2,
    GeforceBeforeGtx10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuFacts {
    pub radeon: bool,
    pub rdna: Rdna,
    pub tensor_cores: bool,
    pub optical_flow: bool,
    pub dp4a: Dp4a,
}

impl MenuFacts {
    const VENDOR_NVIDIA: u32 = 0x10DE;
    const VENDOR_AMD: u32 = 0x1002;
    const VENDOR_INTEL: u32 = 0x8086;

    pub const NONE: Self = Self {
        radeon: false,
        rdna: Rdna::None,
        tensor_cores: false,
        optical_flow: false,
        dp4a: Dp4a::Present,
    };

    pub fn resolve(vendor: u32, device: u32, name: &str) -> Self {
        let maker = Self::maker(vendor, name);
        let nvidia = maker == Self::VENDOR_NVIDIA;
        let amd = maker == Self::VENDOR_AMD;
        let rtx = nvidia && Self::nvidia_rtx(device, name);
        let rdna = if amd { Self::rdna(device) } else { Rdna::None };
        let dp4a = if amd && rdna == Rdna::None {
            Dp4a::RadeonBeforeRdna2
        } else if nvidia && device != 0 && device < 0x1B00 {
            Dp4a::GeforceBeforeGtx10
        } else {
            Dp4a::Present
        };
        Self {
            radeon: amd,
            rdna,
            tensor_cores: rtx,
            optical_flow: nvidia && Self::nvidia_rtx40_plus(device, name),
            dp4a,
        }
    }

    fn name_has(name: &str, needle: &str) -> bool {
        name.to_ascii_uppercase().contains(&needle.to_ascii_uppercase())
    }

    fn maker(vendor: u32, name: &str) -> u32 {
        if vendor != Self::VENDOR_NVIDIA && (Self::name_has(name, "NVIDIA") || Self::name_has(name, "GEFORCE")) {
            return Self::VENDOR_NVIDIA;
        }
        if vendor != Self::VENDOR_INTEL && (Self::name_has(name, "INTEL") || Self::name_has(name, "ARC")) {
            return Self::VENDOR_INTEL;
        }
        if vendor != Self::VENDOR_AMD && (Self::name_has(name, "RADEON") || Self::name_has(name, "AMD")) {
            return Self::VENDOR_AMD;
        }
        vendor
    }

    fn nvidia_rtx(device: u32, name: &str) -> bool {
        if Self::name_has(name, "RTX") {
            return true;
        }
        if Self::name_has(name, "GTX") || Self::name_has(name, "MX") || Self::name_has(name, "GT ") {
            return false;
        }
        if device < 0x1E00 {
            return false;
        }
        if (0x1F80..=0x1FFF).contains(&device) || (0x2180..=0x21FF).contains(&device) {
            return false;
        }
        true
    }

    fn nvidia_rtx40_plus(device: u32, name: &str) -> bool {
        if Self::name_has(name, "RTX 40")
            || Self::name_has(name, "RTX 50")
            || Self::name_has(name, "RTX PRO")
            || Self::name_has(name, "ADA")
        {
            return true;
        }
        if Self::name_has(name, "RTX 20") || Self::name_has(name, "RTX 30") {
            return false;
        }
        device >= 0x2680
    }

    pub fn discrete_rdna2(device: u32) -> bool {
        (0x73A0..=0x743F).contains(&device)
    }

    pub fn discrete_rdna3(vendor: u32, device: u32) -> bool {
        vendor == Self::VENDOR_AMD && matches!(device, 0x744c | 0x747e | 0x7480 | 0x7483)
    }

    fn rdna(device: u32) -> Rdna {
        if (0x7550..=0x75FF).contains(&device) {
            return Rdna::Rdna4;
        }
        if (0x7440..=0x74FF).contains(&device) || matches!(device, 0x15BF | 0x1900 | 0x150E | 0x1586 | 0x1114) {
            return Rdna::Rdna3;
        }
        if Self::discrete_rdna2(device) || matches!(device, 0x1681 | 0x164E) {
            return Rdna::Rdna2;
        }
        Rdna::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Descriptors {
    Native,
    Indexed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Portable {
    #[default]
    Off,
    Descriptors,
}

pengvin_core::choices!(Portable {
    Portable::Off => "Off",
    Portable::Descriptors => "Descriptors",
});

impl Descriptors {
    fn of(unified_memory: bool, portable: Portable) -> Self {
        if unified_memory && portable == Portable::Off {
            Self::Native
        } else {
            Self::Indexed
        }
    }

    pub(super) fn before_device(driver_maps_title_memory: bool) -> Self {
        Self::of(driver_maps_title_memory, crate::settings::settings().portable)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NoUnifiedMemory(Option<ConsoleFeatures>),
    NoArena(ArenaMissing),
    NoIdentityMemory,
    UnknownGeneration(u32),
    NoEntry {
        device: String,
        entry: &'static std::ffi::CStr,
        provider: &'static str,
    },
    NoTarget,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoUnifiedMemory(answer) => {
                f.write_str("nothing maps the title's memory on this card: ")?;
                match answer {
                    None => f.write_str(
                        "the driver answers none of the console's features (VK_UM_FEATURES_TAG_RADV)",
                    )?,
                    Some(answer) => write!(f, "the driver answers the console's features without {}", answer.missing())?,
                }
                f.write_str("; the driver does once it is the patched RADV (see 'Patched Mesa' in README.md)")
            }
            Self::NoArena(missing) => write!(
                f,
                "nothing maps the title's memory on this card: the driver does not, and {missing}"
            ),
            Self::NoIdentityMemory => f.write_str(
                "nothing maps the title's memory on this card: the driver answers vkGetUnifiedMemoryFactsPENGVIN and has no memory type for memory at the title's addresses; it does once it is the patched RADV (see 'Patched Mesa' in README.md)",
            ),
            Self::UnknownGeneration(version) => {
                write!(f, "no descriptor conversion for this GPU generation ({version:#06x})")
            }
            Self::NoEntry { device, entry, provider } => {
                write!(f, "{device} has no {} (provided by {provider}), and the backend does not open without it", entry.to_string_lossy())
            }
            Self::NoTarget => f.write_str(
                "the device runs a compute wave neither on 64-lane subgroups nor on paired 32-lane ones with the Vulkan memory model, and the title's programs are translated for one of them",
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleFeatures {
    pub rect_list: bool,
    pub memory_wait: bool,
    pub generation: bool,
}

impl ConsoleFeatures {
    fn of(f: UmFeatures) -> Self {
        Self {
            rect_list: f.rect_list == VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV,
            memory_wait: f.memory_wait,
            generation: f.gfx_version != 0,
        }
    }

    const fn all(self) -> bool {
        self.rect_list && self.memory_wait && self.generation
    }

    fn missing(self) -> String {
        let names = [(self.rect_list, "rect lists"), (self.memory_wait, "memory waits"), (self.generation, "a GPU generation")];
        let missing: Vec<_> = names.iter().filter(|(has, _)| !has).map(|(_, name)| *name).collect();
        match missing.as_slice() {
            [] => "nothing".into(),
            [one] => (*one).into(),
            [first @ .., last] => format!("{} or {last}", first.join(", ")),
        }
    }
}

fn pci_pdev([domain, bus, device, function]: [u32; 4]) -> String {
    format!("{domain:04x}:{bus:02x}:{device:02x}.{function:x}")
}

#[derive(Debug, Clone)]
pub struct Host {
    pub card: Card,
    pub menu: MenuFacts,
    pub pci_pdev: Option<String>,
    pub amdgpu_info: Option<pengvin_linux::drm::AmdgpuDeviceInfo>,
    pub native_mix_f16: bool,
    pub shader_facts: ShaderFacts,
    pub target_caps: TargetCaps,
    native_bvh64: bool,
    mesh_via_compute: bool,
    pub formats: FormatSupport,
    pub compile: CompilePolicy,
    pub acceleration_structure: bool,
    pub ray_query: bool,
    pub ray_tracing_position_fetch: bool,
    pub low_half_structures: bool,
    pub texture_sweep: Option<TextureSweepPolicy>,
    pub pool: PoolPolicy,
    pub sparse_images: bool,
    pub provider: ProviderFacts,
    unified: Option<UmFeatures>,
    descriptors: Descriptors,
    title_memory: TitleMemory,
    no_arena: Option<ArenaMissing>,
    arena: bool,
}

impl Host {
    pub(super) fn resolve(ctx: &VkContext) -> Self {
        let mut properties: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
        unsafe { (ctx.inst.get_physical_device_properties)(ctx.physical_device, &mut properties) };

        let caps = ctx.um_caps();
        tracing::info!("{}", caps.line(ctx.driver_id));
        let unified = caps.features;
        let heap_count = (ctx.memory_properties.memoryHeapCount as usize).min(16);
        let mut heap_sizes = [0u64; 16];
        for (slot, heap) in heap_sizes.iter_mut().zip(&ctx.memory_properties.memoryHeaps[..heap_count]) {
            *slot = heap.size;
        }
        let type_count = (ctx.memory_properties.memoryTypeCount as usize).min(32);
        let mut type_flags = [0u32; 32];
        for (slot, mt) in type_flags.iter_mut().zip(&ctx.memory_properties.memoryTypes[..type_count]) {
            *slot = mt.propertyFlags;
        }
        let pool = PoolPolicy::resolve(
            unified.is_some(),
            ctx.driver_id,
            &heap_sizes[..heap_count],
            &type_flags[..type_count],
        );
        let target_caps = TargetCaps::resolve(
            unified.is_some(),
            ctx.subgroup_size_control,
            ctx.compute_full_subgroups,
            ctx.subgroup_size_props.requiredSubgroupSizeStages,
            ctx.subgroup_size_props.minSubgroupSize,
            ctx.subgroup_size_props.maxSubgroupSize,
            ctx.vulkan_memory_model,
            ctx.extensions.compute_derivative_groups,
            ctx.extensions.fragment_shader_barycentric,
        );
        let provider = ctx.title_provider();
        let title_memory = provider.map_or(TitleMemory::Identity, |provider| provider.title_memory());
        match provider {
            Ok(_) => tracing::info!("title memory: {title_memory:?}"),
            Err(refusal) => tracing::info!("title memory: no provider ({refusal})"),
        }
        let no_arena = match provider {
            Err(Refusal::NoArena(missing)) => Some(*missing),
            _ => None,
        };
        let mut provider_facts = ProviderFacts::resolve(unified, title_memory);
        let arena = matches!(provider, Ok(super::provider::Provider::Arena(_)));
        if arena {
            provider_facts.shows_device_memory = false;
        }
        let provider = provider_facts;
        let pci_pdev = ctx.pci_address.map(pci_pdev);
        let amdgpu_info = pci_pdev
            .as_deref()
            .filter(|_| properties.vendorID == MenuFacts::VENDOR_AMD)
            .and_then(pengvin_linux::drm::amdgpu_device_info_at_pci);
        let mut shader_facts = ShaderFacts::resolve(
            ctx.driver_id,
            ctx.extensions.shader_stencil_export,
            ctx.shader_rounding_mode_rtz_f16,
            ctx.f32_denormals,
            ctx.max_compute_lds,
            ctx.max_mesh_lds,
            ctx.max_task_lds,
        );
        if ctx.driver_id == VK_DRIVER_ID_NVIDIA_PROPRIETARY
            && !ctx.f32_denormals.flush_to_zero
            && !ctx.f32_denormals.preserve
        {
            shader_facts.partial_hw_f32_flush = super::ftz_probe::probe_partial_hw_f32_flush(ctx);
        }
        Self {
            card: Card {
                vendor: properties.vendorID,
                device: properties.deviceID,
                pipeline_cache_uuid: properties.pipelineCacheUUID,
            },
            menu: MenuFacts::resolve(properties.vendorID, properties.deviceID, &ctx.device_name),
            pci_pdev,
            amdgpu_info,
            native_mix_f16: caps.native_mix_f16,
            shader_facts,
            target_caps,
            native_bvh64: caps.bvh64,
            mesh_via_compute: unified.is_some() && !ctx.extensions.mesh_shader,
            formats: ctx.format_support,
            compile: CompilePolicy::for_driver(ctx.driver_id),
            acceleration_structure: ctx.extensions.acceleration_structure,
            ray_query: ctx.extensions.ray_query,
            ray_tracing_position_fetch: ctx.extensions.ray_tracing_position_fetch,
            low_half_structures: caps.low_half_structures,
            texture_sweep: TextureSweepPolicy::for_host(supports_images_by_level(unified)),
            pool,
            sparse_images: ctx.sparse_images,
            provider,
            unified,
            descriptors: Descriptors::of(unified.is_some(), crate::settings::settings().portable),
            title_memory,
            no_arena,
            arena,
        }
    }

    pub(super) fn local_vram_mib(memory: &VkPhysicalDeviceMemoryProperties) -> u64 {
        (0..memory.memoryHeapCount as usize)
            .filter(|&h| memory.memoryHeaps[h].flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT != 0)
            .map(|h| memory.memoryHeaps[h].size)
            .max()
            .unwrap_or(0)
            >> 20
    }

    pub(super) fn preference(
        properties: &VkPhysicalDeviceProperties,
        memory: &VkPhysicalDeviceMemoryProperties,
    ) -> u64 {
        let kind = match properties.deviceType {
            VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU => 3,
            VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU => 2,
            VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU => 1,
            _ => 0,
        };
        let local_mib = Self::local_vram_mib(memory);
        ((kind as u64) << 48) | local_mib.min((1 << 48) - 1)
    }

    pub fn unified_memory(&self) -> bool {
        self.unified.is_some()
    }

    pub fn compresses_card_only(&self) -> bool {
        self.unified.is_some_and(|f| f.gfx_version >= 0x0c00)
    }

    pub fn title_memory(&self) -> TitleMemory {
        self.title_memory
    }

    pub fn generation(&self) -> Option<HostGfx> {
        self.unified
            .and_then(|f| HostGfx::from_version(f.gfx_version))
    }

    pub fn shader_generation(&self) -> Result<HostGfx, Refusal> {
        if self.arena && self.unified.is_none() {
            return Ok(HostGfx::Gfx10_3);
        }
        Self::generation_for(self.unified, self.title_memory, self.no_arena)
    }

    fn generation_for(
        unified: Option<UmFeatures>,
        title_memory: TitleMemory,
        no_arena: Option<ArenaMissing>,
    ) -> Result<HostGfx, Refusal> {
        match unified {
            Some(f) if ConsoleFeatures::of(f).all() => {
                HostGfx::from_version(f.gfx_version)
                    .ok_or(Refusal::UnknownGeneration(f.gfx_version))
            }
            Some(f) => Err(Refusal::NoUnifiedMemory(Some(ConsoleFeatures::of(f)))),
            None if matches!(title_memory, TitleMemory::Rebased { .. }) => Ok(HostGfx::Gfx10_3),
            None => Err(no_arena.map_or(Refusal::NoUnifiedMemory(None), Refusal::NoArena)),
        }
    }

    pub fn gfx11_0(&self) -> bool {
        self.unified.is_some_and(|f| f.gfx_version == GFX11_0)
    }

    pub fn images_by_level(&self) -> bool {
        supports_images_by_level(self.unified)
    }

    pub fn host_rt(&self) -> bool {
        self.host_rt_refusal().is_none()
    }

    pub fn host_rt_refusal(&self) -> Option<&'static str> {
        if self.generation() == Some(HostGfx::Gfx10_1) {
            Some("RDNA 1 uses the title's BVH even when RADV emulates ray queries")
        } else if !self.acceleration_structure {
            Some("the device has no VK_KHR_acceleration_structure")
        } else if !self.ray_query {
            Some("the device has no VK_KHR_ray_query")
        } else if !self.low_half_structures {
            Some(
                "the driver does not say that its ray traversal reads a structure in the low half of the address \
                 space, where title memory is and the title's structures are built in place: a walk into one would \
                 not return (patches/mesa.patch has the driver that says so)",
            )
        } else {
            None
        }
    }

    pub fn descriptors(&self) -> Descriptors {
        self.descriptors
    }

    pub fn base_target(&self) -> pengvin_shader::Target {
        let mut target = pengvin_shader::Target {
            gfx: self.generation().unwrap_or(HostGfx::Gfx10_3),
            mesh_via_compute: self.mesh_via_compute,
            compute_derivative_groups: self.target_caps.compute_derivative_groups,
            native_mix_f16: self.native_mix_f16,
            turns: self.unified.is_some(),
            f2i_sat: self.native_mix_f16,
            rtz_f32: self.native_mix_f16,
            quad_mask_word: !self.provider.quad_mask_on_card,
            fragment_barycentric: self.target_caps.fragment_barycentric,
            gfx11_native_buffers: self.gfx11_0(),
            gfx11_mix_flushes_denormals: self.gfx11_0(),
            ..pengvin_shader::Target::default()
        };
        self.shader_facts.apply(&mut target);
        target
    }

    pub fn shader_target(&self) -> Option<pengvin_shader::Target> {
        let descriptors = match self.descriptors {
            Descriptors::Native => pengvin_shader::spirv::Descriptors::Raw,
            Descriptors::Indexed => pengvin_shader::spirv::Descriptors::Indexed,
        };
        self.supported_targets(self.native_bvh64)
            .into_iter()
            .find(|target| target.descriptors == descriptors)
    }

    pub fn supported_targets(&self, native_bvh64: bool) -> Vec<pengvin_shader::Target> {
        self.target_caps.supported_targets(self.base_target(), native_bvh64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk::ffi::{
        VK_DRIVER_ID_MESA_RADV, VkMemoryHeap, VkMemoryType,
    };

    fn memory(local: u64) -> VkPhysicalDeviceMemoryProperties {
        let mut m: VkPhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        m.memoryHeapCount = 2;
        m.memoryHeaps[0] = VkMemoryHeap { size: local, flags: VK_MEMORY_HEAP_DEVICE_LOCAL_BIT };
        m.memoryHeaps[1] = VkMemoryHeap { size: 32 << 30, flags: 0 };
        m
    }

    fn stock_memory(local: u64, host: u64) -> VkPhysicalDeviceMemoryProperties {
        let mut m = memory(local);
        m.memoryHeaps[1].size = host;
        m.memoryTypeCount = 4;
        m.memoryTypes[0] = VkMemoryType { propertyFlags: 0, heapIndex: 1 };
        m.memoryTypes[1] = VkMemoryType { propertyFlags: VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, heapIndex: 0 };
        m.memoryTypes[2] = VkMemoryType {
            propertyFlags: VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
            heapIndex: 1,
        };
        m.memoryTypes[3] = VkMemoryType {
            propertyFlags: VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
            heapIndex: 0,
        };
        m
    }

    fn patched_memory() -> VkPhysicalDeviceMemoryProperties {
        let mut m = stock_memory(16 << 30, 32 << 30);
        m.memoryHeapCount = 3;
        m.memoryHeaps[2] = VkMemoryHeap { size: VK_UM_IDENTITY_HEAP_SIZE_RADV, flags: 0 };
        m.memoryTypeCount = 5;
        m.memoryTypes[4] = VkMemoryType { propertyFlags: 0, heapIndex: 2 };
        m
    }

    #[test]
    fn the_driver_maps_the_titles_memory_only_as_radv_with_the_identity_type() {
        assert_eq!(identity_type(&patched_memory()), Some(4));
        assert!(driver_maps_title_memory(VK_DRIVER_ID_MESA_RADV, &patched_memory()));
        assert_eq!(identity_type(&stock_memory(16 << 30, 32 << 30)), None);
        assert!(!driver_maps_title_memory(VK_DRIVER_ID_MESA_RADV, &stock_memory(16 << 30, 32 << 30)));
        for host in [128 << 30, 256 << 30, VK_UM_IDENTITY_HEAP_SIZE_RADV - 1, VK_UM_IDENTITY_HEAP_SIZE_RADV + 1] {
            assert_eq!(identity_type(&stock_memory(24 << 30, host)), None, "{host:#x}");
        }
        let mut local = patched_memory();
        local.memoryHeaps[2].flags = VK_MEMORY_HEAP_DEVICE_LOCAL_BIT;
        assert_eq!(identity_type(&local), None);
        assert!(!driver_maps_title_memory(VK_DRIVER_ID_NVIDIA_PROPRIETARY, &patched_memory()));
    }

    const SPAN: u64 = 1 << 37;

    fn arena_facts() -> ArenaFacts {
        ArenaFacts {
            sparse_binding: true,
            sparse_residency_buffer: true,
            sparse_residency_aliased: true,
            sparse_queue: true,
            sparse_address_space: 1 << 40,
            max_buffer_size: 1 << 40,
            card_memory: Some(1),
            non_resident_strict: true,
        }
    }

    #[test]
    fn a_driver_that_maps_the_title_memory_is_the_provider_and_nothing_stands_in_for_its_door() {
        assert_eq!(choose_provider("card", true, None, true, None), Ok(ProviderChoice::Driver));
        let lacks = Some(ArenaMissing::SparseBinding);
        assert_eq!(choose_provider("card", true, None, false, lacks), Ok(ProviderChoice::Driver));
        let entries = [
            (c"vkSetDebugUtilsObjectTagEXT", "VK_EXT_debug_utils"),
            (c"vkMakeUnifiedMemoryPagesPENGVIN", "the patched RADV (see 'Patched Mesa' in README.md)"),
        ];
        for (entry, provider) in entries {
            for missing in [None, lacks] {
                assert_eq!(
                    choose_provider("card", true, Some((entry, provider)), true, missing),
                    Err(Refusal::NoEntry { device: "card".into(), entry, provider })
                );
            }
        }
    }

    #[test]
    fn a_patched_radv_without_its_memory_type_is_refused_and_not_given_the_arena() {
        for missing in [None, Some(ArenaMissing::SparseQueue)] {
            assert_eq!(choose_provider("card", false, None, true, missing), Err(Refusal::NoIdentityMemory));
        }
    }

    #[test]
    fn any_other_host_gets_the_arena_or_is_refused_with_what_it_lacks() {
        for entry in [None, Some((c"vkSetDebugUtilsObjectTagEXT", "VK_EXT_debug_utils"))] {
            assert_eq!(choose_provider("card", false, entry, false, None), Ok(ProviderChoice::Arena));
            let lacks = arena_facts_lacking_space().missing(SPAN).expect("too little sparse space");
            assert_eq!(choose_provider("card", false, entry, false, Some(lacks)), Err(Refusal::NoArena(lacks)));
        }
    }

    fn arena_facts_lacking_space() -> ArenaFacts {
        ArenaFacts { sparse_address_space: 2 << 30, ..arena_facts() }
    }

    const ARENA: u64 = 1 << 37;

    #[test]
    fn shader_facts_match_native_defaults_on_radv_and_resolve_quirks_on_nvidia_proprietary() {
        let defaults = pengvin_shader::Target::default();
        let radv = ShaderFacts::resolve(
            VK_DRIVER_ID_MESA_RADV,
            true,
            true,
            RADV_F32_DENORMALS,
            65_536,
            32_768,
            65_536,
        );
        assert_eq!(radv.stencil_export, defaults.stencil_export);
        assert_eq!(radv.pack_half_not_rtz, defaults.pack_half_not_rtz);
        assert_eq!(radv.rounds_halves_toward_zero, defaults.rounds_halves_toward_zero);
        assert_eq!(radv.lds_limits, defaults.lds_limits);
        assert_eq!(radv.uniform_mesh_outputs, defaults.uniform_mesh_outputs);
        assert_eq!(radv.guarded_lane_shuffle, defaults.guarded_lane_shuffle);
        assert_eq!(radv.widen_rcp_f16, defaults.widen_rcp_f16);
        assert_eq!(radv.nvidia_shapes, defaults.nvidia_shapes);
        assert_eq!(radv.flushes_f32_denormals, defaults.flushes_f32_denormals);
        assert_eq!(radv.keeps_f32_denormals, defaults.keeps_f32_denormals);
        assert_eq!(radv.denorm_independence, defaults.denorm_independence);
        assert_eq!(radv.keeps_nan_payloads, defaults.keeps_nan_payloads);
        assert_eq!(radv.log2, defaults.log2);
        assert_eq!(radv.abs_as_select, defaults.abs_as_select);

        let nv = ShaderFacts::resolve(
            VK_DRIVER_ID_NVIDIA_PROPRIETARY,
            false,
            false,
            NVIDIA_F32_DENORMALS,
            49_152,
            28_672,
            32_768,
        );
        assert!(!nv.stencil_export);
        assert!(nv.pack_half_not_rtz);
        assert!(!nv.rounds_halves_toward_zero);
        assert_eq!(
            nv.lds_limits,
            pengvin_shader::LdsLimits {
                compute: 49_152,
                mesh: 28_672,
                task: 32_768,
            }
        );
        assert!(nv.uniform_mesh_outputs);
        assert!(nv.guarded_lane_shuffle);
        assert!(nv.widen_rcp_f16);
        assert!(nv.nvidia_shapes);
        assert!(!nv.flushes_f32_denormals);
        assert!(!nv.keeps_f32_denormals);
        assert_eq!(nv.denorm_independence, pengvin_shader::spirv::DenormIndependence::All);
        assert!(!nv.keeps_nan_payloads);
        assert!(!nv.log2);
        assert!(nv.abs_as_select);
        let mut target = pengvin_shader::Target::default();
        nv.apply(&mut target);
        assert!(!target.declares_f32_flush());
        assert!(target.nvidia_shapes);
    }

    /// RADV, Mesa 26.3.1.
    const RADV_F32_DENORMALS: F32Denormals = F32Denormals { flush_to_zero: true, preserve: true, independence: 0 };

    #[derive(Debug, Clone, Copy)]
    struct Facts {
        driver: u32,
        unified: Option<UmFeatures>,
        arena: bool,
        portable: Portable,
        size_control: bool,
        full_subgroups: bool,
        stages: u32,
        lanes: (u32, u32),
        memory_model: bool,
    }

    fn host(facts: Facts) -> Host {
        let title_memory = if facts.arena {
            TitleMemory::Rebased { base: 0x7f00_0000_0000, size: ARENA }
        } else {
            TitleMemory::Identity
        };
        Host {
            card: Card { vendor: 0, device: 0, pipeline_cache_uuid: [0; 16] },
            menu: MenuFacts::NONE,
            pci_pdev: None,
            amdgpu_info: None,
            native_mix_f16: false,
            native_bvh64: facts.unified.is_some(),
            mesh_via_compute: false,
            shader_facts: ShaderFacts::resolve(facts.driver, true, true, if facts.driver == VK_DRIVER_ID_NVIDIA_PROPRIETARY { NVIDIA_F32_DENORMALS } else { RADV_F32_DENORMALS }, 0, 0, 0),
            target_caps: TargetCaps::resolve(
                facts.unified.is_some(),
                facts.size_control,
                facts.full_subgroups,
                facts.stages,
                facts.lanes.0,
                facts.lanes.1,
                facts.memory_model,
                [true; 2],
                true,
            ),
            formats: FormatSupport::default(),
            compile: CompilePolicy::for_driver(facts.driver),
            acceleration_structure: false,
            ray_query: false,
            ray_tracing_position_fetch: false,
            low_half_structures: false,
            texture_sweep: TextureSweepPolicy::for_host(supports_images_by_level(facts.unified)),
            pool: PoolPolicy::resolve(facts.unified.is_some(), facts.driver, &[], &[]),
            sparse_images: false,
            provider: ProviderFacts::resolve(facts.unified, title_memory),
            unified: facts.unified,
            descriptors: Descriptors::of(facts.unified.is_some(), facts.portable),
            title_memory,
            no_arena: None,
            arena: false,
        }
    }

    fn every_host() -> Vec<(Facts, Host)> {
        let radv = |gfx_version| {
            Some(UmFeatures { rect_list: VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV, memory_wait: true, gfx_version, quad_mask: true })
        };
        let mut hosts = Vec::new();
        for driver in [VK_DRIVER_ID_MESA_RADV, VK_DRIVER_ID_NVIDIA_PROPRIETARY] {
            for unified in [None, radv(0x0a03), radv(GFX11_0), radv(0x0c00)] {
                for arena in [false, true] {
                    for portable in [Portable::Off, Portable::Descriptors] {
                        for size_control in [false, true] {
                            for full_subgroups in [false, true] {
                                for stages in [0, VK_SHADER_STAGE_COMPUTE_BIT] {
                                    for lanes in [(4, 8), (8, 32), (32, 32), (32, 64), (64, 64)] {
                                        for memory_model in [false, true] {
                                            let facts = Facts {
                                                driver,
                                                unified,
                                                arena,
                                                portable,
                                                size_control,
                                                full_subgroups,
                                                stages,
                                                lanes,
                                                memory_model,
                                            };
                                            hosts.push((facts, host(facts)));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        hosts
    }

    #[test]
    fn the_titles_target_is_one_the_host_executes() {
        let mut opened = 0;
        let mut drifted = Vec::new();
        for (facts, host) in every_host() {
            let executed = host.supported_targets(host.unified_memory());
            if host.shader_generation().is_err() || executed.is_empty() {
                continue;
            }
            opened += 1;
            let target = host.shader_target().expect("a host that executes a target");
            if !executed.contains(&target) {
                drifted.push(format!(
                    "{}, executes {}, on {facts:?}",
                    describe_target(&target),
                    describe_target(&executed[0])
                ));
            }
        }
        assert!(
            drifted.is_empty(),
            "{} of {opened} hosts translate the title's programs for a target they do not execute, first:\n{}",
            drifted.len(),
            drifted[..drifted.len().min(4)].join("\n"),
        );
    }

    #[test]
    fn a_host_that_executes_no_target_has_none_for_the_title() {
        let mut none = 0;
        for (facts, host) in every_host() {
            let executes_none = host.supported_targets(host.unified_memory()).is_empty();
            assert_eq!(host.shader_target().is_none(), executes_none, "{facts:?}");
            none += usize::from(executes_none);
        }
        assert!(none > 0);
    }

    #[test]
    fn rdna1_waits_on_the_card_for_32_bit_values_only() {
        for (gfx_version, memory_wait, narrow, wide) in
            [(0x0a01, true, true, false), (0x0a03, true, true, true), (0x0a01, false, false, false), (0x0a03, false, false, false)]
        {
            let unified = UmFeatures { rect_list: VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV, memory_wait, gfx_version, quad_mask: true };
            let facts = ProviderFacts::resolve(Some(unified), TitleMemory::Identity);
            assert_eq!((facts.memory_waits_on_card, facts.wide_memory_waits_on_card), (narrow, wide), "{gfx_version:#06x}");
        }
    }

    #[test]
    fn the_titles_target_on_each_known_host() {
        use pengvin_shader::spirv::{Addresses, Descriptors as ShaderDescriptors, RayNodes, Wave64};

        let seams = |facts| {
            let target = host(facts).shader_target().unwrap();
            (target.descriptors, target.addresses, target.wave64, target.ray_nodes)
        };
        let patched_radv = Facts {
            driver: VK_DRIVER_ID_MESA_RADV,
            unified: Some(UmFeatures {
                rect_list: VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV,
                memory_wait: true,
                gfx_version: 0x0a03,
                quad_mask: true,
            }),
            arena: false,
            portable: Portable::Off,
            size_control: true,
            full_subgroups: true,
            stages: VK_SHADER_STAGE_COMPUTE_BIT,
            lanes: (32, 64),
            memory_model: true,
        };
        for gfx_version in [0x0a03, GFX11_0, 0x0c00] {
            let unified = Some(UmFeatures { gfx_version, ..patched_radv.unified.unwrap() });
            let native = host(Facts { unified, ..patched_radv });
            assert_eq!(native.shader_target(), Some(native.base_target()));
            assert!(native.base_target().native());
            let portable = host(Facts { unified, portable: Portable::Descriptors, ..patched_radv });
            assert_eq!(
                portable.shader_target(),
                Some(pengvin_shader::Target { descriptors: ShaderDescriptors::Indexed, ..portable.base_target() })
            );
        }
        assert_eq!(
            seams(Facts { unified: None, arena: true, ..patched_radv }),
            (ShaderDescriptors::Indexed, Addresses::Rebased, Wave64::Native, RayNodes::Lowered)
        );
        assert_eq!(
            seams(Facts {
                driver: VK_DRIVER_ID_NVIDIA_PROPRIETARY,
                unified: None,
                arena: true,
                lanes: (32, 32),
                ..patched_radv
            }),
            (ShaderDescriptors::Indexed, Addresses::Rebased, Wave64::Paired, RayNodes::Lowered)
        );
    }

    #[test]
    fn nvidia_heavy_compile_policy_calibrates_bytes_per_word_without_affecting_other_drivers() {
        // Arrange / Act / Assert: calibrated 1,664 B/word applies only to NVIDIA's bounded policy.
        let cases = [
            ("nvidia", VK_DRIVER_ID_NVIDIA_PROPRIETARY, 1664, true),
            ("radv", VK_DRIVER_ID_MESA_RADV, 0, false),
            ("other", 0, 0, false),
        ];
        for (label, driver_id, want_bpw, want_bounded) in cases {
            let policy = CompilePolicy::for_driver(driver_id);
            assert_eq!(policy.precompile_heavy_bytes_per_word, want_bpw, "{label}");
            assert_eq!(policy.precompile_buckets.is_some(), want_bounded, "{label}");
            assert_eq!(policy.precompile_rss_limit.is_some(), want_bounded, "{label}");
        }
        let nv = CompilePolicy::for_driver(VK_DRIVER_ID_NVIDIA_PROPRIETARY);
        let buckets = nv.precompile_buckets.unwrap();
        // At 1,664 B/word, ~1.0M words (1,576 MiB) and ~1.56M words (2,478 MiB, which would land
        // in bucket 2 at 2,560 B/word) both fit in bucket 1; 2.04M words (3,231 MiB) stays in 2.
        assert_eq!(buckets.bucket_for_words(993_295, nv.precompile_heavy_bytes_per_word), 1);
        assert_eq!(buckets.bucket_for_words(1_561_232, nv.precompile_heavy_bytes_per_word), 1);
        assert_eq!(buckets.bucket_for_words(2_036_072, nv.precompile_heavy_bytes_per_word), 2);
    }

}
