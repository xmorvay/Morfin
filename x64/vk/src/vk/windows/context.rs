//! Windows host for PengVIn's Vulkan translator. every queue used here is synchronous.
//! the guest address space and its streaming queues are separate from this bootstrap.
use super::policy::ArenaFacts;
use super::win_surface::Window;
use super::{
    VkError,
    ffi::*,
    policy::{F32Denormals, PoolPolicy, ShaderFacts, TargetCaps},
};
use morfin_probe::{Mutex, MutexGuard};
use std::sync::Arc;
use std::{
    ffi::CStr,
    ptr::{null, null_mut},
};

#[derive(Clone)]
pub struct VkQueueHandle {
    family: u32,
    queue: Arc<Mutex<VkQueue>>,
}

impl VkQueueHandle {
    pub fn family(&self) -> u32 {
        self.family
    }
    pub fn lock(&self) -> MutexGuard<'_, VkQueue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(super) fn wait_gpu(
    timeout: u64,
    _why: &str,
    mut wait: impl FnMut(u64) -> VkResult,
) -> VkResult {
    wait(timeout)
}

pub(super) type Result<T> = std::result::Result<T, VkError>;
// Windows draw translation and presentation can share the same queue from
// different threads. serialize only submission/idle, not command recording.
pub(super) static SUBMIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn unsupported(what: &str) -> VkError {
    VkError::Unsupported(what.into())
}

pub(super) struct Instance {
    pub handle: VkInstance,
    pub fns: VkInstanceFns,
    pub surface: VkSurfaceKHR,
    pub window: Option<Window>,
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the context releases its device and swapchains first. HWND outlives the surface.
        unsafe {
            if self.surface != 0
                && let Some(destroy) = self.fns.destroy_surface_khr
            {
                destroy(self.handle, self.surface, null());
            }
            (self.fns.destroy_instance)(self.handle, null());
        }
    }
}

impl Instance {
    fn open(window: Option<Window>) -> Result<Self> {
        let lib = VulkanLibrary::load().map_err(VkError::Loader)?;
        let extensions = [c"VK_KHR_surface".as_ptr(), c"VK_KHR_win32_surface".as_ptr()];
        // SAFETY: structures contain POD Vulkan scalars and pointers, the extension list
        // and application name are valid for the entire instance creation call.
        unsafe {
            let create: PFN_vkCreateInstance = lib
                .load_instance_fn(0, c"vkCreateInstance")
                .ok_or_else(|| unsupported("vkCreateInstance"))?;
            let app = VkApplicationInfo {
                sType: VK_STRUCTURE_TYPE_APPLICATION_INFO,
                pApplicationName: c"Morfin".as_ptr(),
                pEngineName: c"PengVIn".as_ptr(),
                apiVersion: VK_API_VERSION_1_3,
                ..std::mem::zeroed()
            };
            let info = VkInstanceCreateInfo {
                sType: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                pApplicationInfo: &app,
                enabledExtensionCount: extensions.len() as u32,
                ppEnabledExtensionNames: extensions.as_ptr(),
                ..std::mem::zeroed()
            };
            let mut handle = 0;
            VkError::check("vkCreateInstance", create(&info, null(), &mut handle))?;
            let fns = VkInstanceFns::load(&lib, handle).map_err(|why| {
                if let Some(destroy) =
                    lib.load_instance_fn::<PFN_vkDestroyInstance>(handle, c"vkDestroyInstance")
                {
                    destroy(handle, null());
                }
                VkError::Loader(why)
            })?;
            let mut instance = Self {
                handle,
                fns,
                surface: 0,
                window,
            };
            if instance.fns.destroy_surface_khr.is_none() {
                return Err(unsupported("VK_KHR_surface"));
            }
            if let Some(window) = &instance.window {
                instance.surface = window.surface(&lib, handle)?;
            }
            Ok(instance)
        }
    }
}

pub struct VkContext {
    pub(super) inst: Instance,
    pub(super) device: VkDevice,
    pub(super) dev: VkDeviceFns,
    pub(super) physical: VkPhysicalDevice,
    pub(super) queue: VkQueue,
    pub(super) family: u32,
    sparse: ArenaFacts,
    pub(super) sparse_images: bool,
    pub(super) memory_properties: VkPhysicalDeviceMemoryProperties,
    budget_ext: bool,
    pub name: String,
    pub vendor_id: u32,
    pub driver_id: u32,
    pub target: morfin_shader::Target,
    pub(super) mesh_pipelines: super::world_pipeline::mesh_cache::Cache,
    pub(super) mesh_programs: super::world::MeshPrograms<super::world::DrawProgram>,
    pub pool: PoolPolicy,
    pub mesh: bool,
    pub(super) indexed_updates:bool,
    pub geometry_stage: bool,
    pub(super) conservative_rasterization: bool,
    pub ftz_failures: usize,
}

impl Drop for VkContext {
    fn drop(&mut self) {
        // SAFETY: self owns the device, no swapchain borrows self on drop.
        unsafe {
            (self.dev.device_wait_idle)(self.device);
            for pipe in self.mesh_pipelines.drain() {
                (self.dev.destroy_pipeline)(self.device,pipe,null());
            }
            (self.dev.destroy_device)(self.device, null());
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Vram {
    pub heap: u64,
    pub reserve: u64,
    pub budget: Option<u64>,
    pub used: Option<u64>,
}

impl Vram {
    pub fn available(&self) -> Option<u64> {
        Some(
            self.heap
                .min(self.budget?)
                .saturating_sub(self.reserve)
                .saturating_sub(self.used?),
        )
    }
}

fn adapter_rank(vendor: u32, kind: u32) -> (bool, bool) {
    (
        kind == VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU,
        vendor == 0x10de,
    )
}

impl VkContext {
    pub fn open(visible: bool) -> Result<Self> {
        Self::create(Some(Window::new(visible)?), None)
    }

    /// no window or swapchain is needed for the offline graphics pipeline check.
    pub fn headless() -> Result<Self> {
        Self::create(None,None)
    }

    pub(super) fn for_adapter(luid: [u8; 8]) -> Result<Self> {
        Self::create(None, Some(luid))
    }

    fn create(window: Option<Window>, luid: Option<[u8; 8]>) -> Result<Self> {
        let inst = Instance::open(window)?;
        let api = &inst.fns;
        let mut count = 0;
        // SAFETY: each Vulkan enumeration is a size query followed by a bounded fill.
        let mut cards = unsafe {
            VkError::check(
                "vkEnumeratePhysicalDevices",
                (api.enumerate_physical_devices)(inst.handle, &mut count, null_mut()),
            )?;
            let mut cards = vec![0; count as usize];
            VkError::check(
                "vkEnumeratePhysicalDevices",
                (api.enumerate_physical_devices)(inst.handle, &mut count, cards.as_mut_ptr()),
            )?;
            cards.truncate(count as usize);
            cards
        };
        cards.sort_by_key(|&card| {
            // SAFETY: enumerated physical device of this instance.
            let p = unsafe {
                let mut p: VkPhysicalDeviceProperties = std::mem::zeroed();
                (api.get_physical_device_properties)(card, &mut p);
                p
            };
            std::cmp::Reverse(adapter_rank(p.vendorID, p.deviceType))
        });
        let mut last = unsupported("no Vulkan graphics adapter");
        for card in cards {
            if let Some(expected) = luid
                && super::interop::adapter_id(api, card) != Some(expected)
            {
                last = unsupported("Vulkan and D3D12 must use the same adapter LUID");
                continue;
            }
            match Self::select(&inst, card) {
                Ok(info) => {
                    let mut ctx = Self {
                        inst,
                        device: info.device,
                        dev: info.dev,
                        physical: card,
                        queue: info.queue,
                        family: info.family,
                        sparse: info.sparse,
                        sparse_images: info.sparse_images,
                        memory_properties: info.memory,
                        budget_ext: info.budget_ext,
                        name: info.name,
                        vendor_id: info.vendor_id,
                        driver_id: info.driver_id,
                        target: info.target,
                        mesh_pipelines: Default::default(),
                        mesh_programs: Default::default(),
                        pool: info.pool,
                        mesh: info.mesh,
                        indexed_updates:info.indexed_updates,
                        geometry_stage: info.geometry_stage,
                        conservative_rasterization: info.conservative_rasterization,
                        ftz_failures: 0,
                    };
                    let out = super::ftz_probe::run_probe(&ctx)?;
                    let failures = morfin_shader::spirv::ftz_probe::ftz_probe_failures(&out);
                    ctx.ftz_failures = failures.len();
                    ctx.target.partial_hw_f32_flush = ctx.driver_id
                        == VK_DRIVER_ID_NVIDIA_PROPRIETARY
                        && !ctx.target.flushes_f32_denormals
                        && !ctx.target.keeps_f32_denormals
                        && failures.is_empty();
                    return Ok(ctx);
                }
                Err(err) => last = err,
            }
        }
        Err(last)
    }

    fn select(inst: &Instance, physical: VkPhysicalDevice) -> Result<Adapter> {
        let api = &inst.fns;
        // SAFETY: all output records below are Vulkan POD initialized with the declared
        // structure type. their pNext chain lives until the last query/create call.
        unsafe {
            let mut props: VkPhysicalDeviceProperties = std::mem::zeroed();
            (api.get_physical_device_properties)(physical, &mut props);
            if props.apiVersion < VK_API_VERSION_1_3 {
                return Err(unsupported("Vulkan 1.3"));
            }
            let mut count = 0;
            (api.get_physical_device_queue_family_properties)(physical, &mut count, null_mut());
            let mut families = vec![VkQueueFamilyProperties::default(); count as usize];
            (api.get_physical_device_queue_family_properties)(
                physical,
                &mut count,
                families.as_mut_ptr(),
            );
            let present = api
                .get_physical_device_surface_support_khr
                .ok_or_else(|| unsupported("VK_KHR_surface"))?;
            let mask = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT;
            let family = families
                .iter()
                .enumerate()
                .find_map(|(i, q)| {
                    let mut yes = 0;
                    (q.queueCount > 0
                        && q.queueFlags & mask == mask
                        && (inst.surface == 0 || (present(physical, i as u32, inst.surface, &mut yes) == VK_SUCCESS
                        && yes != 0)))
                        .then_some(i as u32)
                })
                .ok_or_else(|| unsupported("Win32 graphics + compute + present queue"))?;
            let mut n = 0;
            VkError::check(
                "vkEnumerateDeviceExtensionProperties",
                (api.enumerate_device_extension_properties)(physical, null(), &mut n, null_mut()),
            )?;
            let mut exts = vec![VkExtensionProperties::default(); n as usize];
            VkError::check(
                "vkEnumerateDeviceExtensionProperties",
                (api.enumerate_device_extension_properties)(
                    physical,
                    null(),
                    &mut n,
                    exts.as_mut_ptr(),
                ),
            )?;
            let has = |ext: &CStr| {
                exts.iter()
                    .any(|e| CStr::from_ptr(e.extensionName.as_ptr()) == ext)
            };
            if !has(c"VK_KHR_swapchain") {
                return Err(unsupported("VK_KHR_swapchain"));
            }
            let budget_ext = has(c"VK_EXT_memory_budget");
            let mut mesh: VkPhysicalDeviceMeshShaderPropertiesEXT = std::mem::zeroed();
            mesh.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_PROPERTIES_EXT;
            let mut driver: VkPhysicalDeviceDriverProperties = std::mem::zeroed();
            driver.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES;
            if has(c"VK_EXT_mesh_shader") {
                driver.pNext = (&raw mut mesh).cast();
            }
            let mut sub: VkPhysicalDeviceSubgroupSizeControlProperties = std::mem::zeroed();
            sub.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_SIZE_CONTROL_PROPERTIES;
            sub.pNext = (&raw mut driver).cast();
            let mut float: VkPhysicalDeviceFloatControlsProperties = std::mem::zeroed();
            float.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FLOAT_CONTROLS_PROPERTIES;
            float.pNext = (&raw mut sub).cast();
            let mut maintenance: VkPhysicalDeviceMaintenance4Properties = std::mem::zeroed();
            maintenance.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_4_PROPERTIES;
            maintenance.pNext = (&raw mut float).cast();
            let mut props2 = VkPhysicalDeviceProperties2 {
                sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                pNext: (&raw mut maintenance).cast(),
                properties: props,
            };
            (api.get_physical_device_properties2)(physical, &mut props2);
            let mut mesh_features: VkPhysicalDeviceMeshShaderFeaturesEXT = std::mem::zeroed();
            mesh_features.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT;
            let mut v13: VkPhysicalDeviceVulkan13Features = std::mem::zeroed();
            v13.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES;
            if has(c"VK_EXT_mesh_shader") {
                v13.pNext = (&raw mut mesh_features).cast();
            }
            let mut v12: VkPhysicalDeviceVulkan12Features = std::mem::zeroed();
            v12.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES;
            v12.pNext = (&raw mut v13).cast();
            let mut features: VkPhysicalDeviceFeatures2 = std::mem::zeroed();
            features.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
            features.pNext = (&raw mut v12).cast();
            (api.get_physical_device_features2)(physical, &mut features);
            if features.features.textureCompressionBC == 0 {
                return Err(unsupported("BC texture compression"));
            }
            if v12.bufferDeviceAddress == 0
                || v13.synchronization2 == 0
                || features.features.shaderInt64 == 0
                || v12.runtimeDescriptorArray == 0
                || v12.descriptorBindingPartiallyBound == 0
            {
                return Err(unsupported(
                    "buffer device address, synchronization2, shaderInt64 and descriptor indexing",
                ));
            }
            let caps = TargetCaps::resolve(
                false,
                v13.subgroupSizeControl != 0,
                v13.computeFullSubgroups != 0,
                sub.requiredSubgroupSizeStages,
                sub.minSubgroupSize,
                sub.maxSubgroupSize,
                v12.vulkanMemoryModel != 0,
                [false; 2],
                false,
            );
            let facts = ShaderFacts::resolve(
                driver.driverID,
                has(c"VK_EXT_shader_stencil_export"),
                float.shaderRoundingModeRTZFloat16 != 0,
                F32Denormals {
                    flush_to_zero: float.shaderDenormFlushToZeroFloat32 != 0,
                    preserve: float.shaderDenormPreserveFloat32 != 0,
                    independence: float.denormBehaviorIndependence,
                },
                props.limitsAndSparse[27] as u32,
                mesh.maxMeshSharedMemorySize,
                mesh.maxTaskSharedMemorySize,
            );
            let mut base = facts.target(morfin_shader::HostGfx::Gfx10_3);
            base.turns = false;
            base.quad_mask_word = true;
            base.mesh_via_compute = mesh_features.meshShader == 0;
            let target = caps
                .supported_targets(base, false)
                .into_iter()
                .next()
                .ok_or_else(|| unsupported("native wave64 or paired wave32"))?;
            let mut memory: VkPhysicalDeviceMemoryProperties = std::mem::zeroed();
            (api.get_physical_device_memory_properties)(physical, &mut memory);
            let (sparse_address_space, non_resident_strict) = ArenaFacts::sparse_limits(&props);
            let sparse = ArenaFacts {
                sparse_binding: features.features.sparseBinding != 0 && v12.timelineSemaphore != 0,
                sparse_residency_buffer: features.features.sparseResidencyBuffer != 0,
                sparse_residency_aliased: features.features.sparseResidencyAliased != 0,
                sparse_queue: families[family as usize].queueFlags & VK_QUEUE_SPARSE_BINDING_BIT
                    != 0,
                sparse_address_space,
                max_buffer_size: maintenance.maxBufferSize,
                card_memory: ArenaFacts::card_memory(&memory, u32::MAX),
                non_resident_strict,
            };
            let pool = PoolPolicy::resolve(
                false,
                driver.driverID,
                &memory.memoryHeaps.map(|h| h.size),
                &memory.memoryTypes.map(|t| t.propertyFlags),
            );
            let mut extensions = vec![c"VK_KHR_swapchain".as_ptr()];
            if inst.surface == 0 {
                if v12.timelineSemaphore == 0 || v13.dynamicRendering == 0 {
                    return Err(unsupported("timelineSemaphore + dynamicRendering"));
                }
                for ext in [c"VK_KHR_external_memory_win32", c"VK_KHR_external_semaphore_win32",
                            c"VK_KHR_push_descriptor"] {
                    if !has(ext) {
                        return Err(unsupported(&ext.to_string_lossy()));
                    }
                    extensions.push(ext.as_ptr());
                }
            }
            let conservative_rasterization = has(c"VK_EXT_conservative_rasterization");
            if conservative_rasterization {
                extensions.push(c"VK_EXT_conservative_rasterization".as_ptr());
            }
            if budget_ext {
                extensions.push(c"VK_EXT_memory_budget".as_ptr());
            }
            if facts.stencil_export {
                extensions.push(c"VK_EXT_shader_stencil_export".as_ptr());
            }
            if has(c"VK_EXT_mesh_shader") {
                extensions.push(c"VK_EXT_mesh_shader".as_ptr());
            }
            let priority = 1.0f32;
            let qi = VkDeviceQueueCreateInfo {
                sType: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                queueFamilyIndex: family,
                queueCount: 1,
                pQueuePriorities: &priority,
                ..std::mem::zeroed()
            };
            let ci = VkDeviceCreateInfo {
                sType: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                pNext: (&raw const features).cast(),
                queueCreateInfoCount: 1,
                pQueueCreateInfos: &qi,
                enabledExtensionCount: extensions.len() as u32,
                ppEnabledExtensionNames: extensions.as_ptr(),
                ..std::mem::zeroed()
            };
            let mut device = 0;
            VkError::check(
                "vkCreateDevice",
                (api.create_device)(physical, &ci, null(), &mut device),
            )?;
            let dev = VkDeviceFns::load(api.get_device_proc_addr, device).map_err(|why| {
                if let Some(destroy) = load_device_fn::<PFN_vkDestroyDevice>(
                    api.get_device_proc_addr,
                    device,
                    c"vkDestroyDevice",
                ) {
                    destroy(device, null());
                }
                VkError::Loader(why)
            })?;
            let mut queue = 0;
            (dev.get_device_queue)(device, family, 0, &mut queue);
            let name = String::from_utf8_lossy(
                props
                    .deviceName
                    .split(|&b| b == 0)
                    .next()
                    .unwrap_or_default(),
            )
            .into_owned();
            Ok(Adapter {
                device,
                dev,
                queue,
                family,
                sparse,
                sparse_images: super::sparse_image::sparse_images_missing(
                    sparse.sparse_binding,
                    features.features.sparseResidencyImage2D != 0,
                    sparse.sparse_queue,
                )
                .is_none(),
                budget_ext,
                memory,
                name,
                vendor_id: props.vendorID,
                driver_id: driver.driverID,
                pool,
                target,
                mesh: mesh_features.meshShader != 0,
                indexed_updates:v12.descriptorBindingSampledImageUpdateAfterBind!=0
                    && v12.descriptorBindingStorageImageUpdateAfterBind!=0
                    && v12.descriptorBindingUpdateUnusedWhilePending!=0,
                geometry_stage: features.features.geometryShader != 0,
                conservative_rasterization,
            })
        }
    }

    pub fn vram(&self) -> Option<Vram> {
        let (i, heap) = self.memory_properties.memoryHeaps
            [..self.memory_properties.memoryHeapCount as usize]
            .iter()
            .enumerate()
            .filter(|(_, h)| h.flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT != 0)
            .max_by_key(|(_, h)| h.size)?;
        let sample = self.heap_budget(i as u32);
        Some(Vram {
            heap: heap.size,
            reserve: self.heap_headroom(i as u32),
            budget: sample.map(|(budget, _)| budget),
            used: sample.map(|(_, usage)| usage),
        })
    }

    pub(super) fn heap_headroom(&self, heap: u32) -> u64 {
        self.pool.headroom(heap)
    }

    pub(super) fn heap_budget(&self, heap: u32) -> Option<(u64, u64)> {
        if !self.budget_ext || heap >= self.memory_properties.memoryHeapCount {
            return None;
        }
        let i = heap as usize;
        // SAFETY: the memory budget extension is supported and both records outlive this query.
        unsafe {
            let mut ext: VkPhysicalDeviceMemoryBudgetPropertiesEXT = std::mem::zeroed();
            ext.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT;
            let mut mem = VkPhysicalDeviceMemoryProperties2 {
                sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
                pNext: (&raw mut ext).cast(),
                memoryProperties: std::mem::zeroed(),
            };
            (self.inst.fns.get_physical_device_memory_properties2)(self.physical, &mut mem);
            let limit = self.memory_properties.memoryHeaps[i].size;
            (ext.heapBudget[i] != 0).then_some((ext.heapBudget[i].min(limit), ext.heapUsage[i]))
        }
    }

    pub(super) fn find_memory_type(
        &self,
        bits: u32,
        required: VkFlags,
        preferred: VkFlags,
    ) -> Option<u32> {
        let find = |flags| {
            (0..self.memory_properties.memoryTypeCount).find(|&i| {
                bits & (1 << i) != 0
                    && self.memory_properties.memoryTypes[i as usize].propertyFlags & flags == flags
            })
        };
        find(required | preferred).or_else(|| find(required))
    }

    pub(super) fn arena(&self) -> Result<super::arena::Arena> {
        use super::arena::{Arena, On, SPAN};
        if let Some(reason) = self.sparse.missing(SPAN) {
            return Err(VkError::Unsupported(reason.to_string()));
        }
        let queue = VkQueueHandle {
            family: self.family,
            queue: Arc::new(Mutex::new(self.queue)),
        };
        let on = On {
            device: self.device,
            dev: &self.dev,
            get_device_proc_addr: self.inst.fns.get_device_proc_addr,
            queue: queue.clone(),
            copy: queue,
            families: &[self.family],
            memory: &self.memory_properties,
            acceleration_structure: false,
            capture_replay: false,
        };
        Arena::new(on, SPAN).map_err(|e| VkError::Unsupported(e.to_string()))
    }

    pub(super) fn compute_queue(&self) -> VkQueue {
        self.queue
    }

    pub(super) fn create_shared_buffer(
        &self,
        size: u64,
        usage: VkFlags,
        memory_props: VkFlags,
        bda: bool,
    ) -> Result<VkBufferAlloc> {
        self.shared_buffer_preferring(size, usage, memory_props, bda, 0)
    }

    // a coherent mapping can be write-combined. CPU reads of a feedback
    // bitset or a whole attachment then serialize on the device. prefer a
    // cached mapping for those buffers, preserving the required flags.
    pub(super) fn shared_buffer_preferring(
        &self,
        size: u64,
        usage: VkFlags,
        memory_props: VkFlags,
        bda: bool,
        preferred: VkFlags,
    ) -> Result<VkBufferAlloc> {
        let full_usage = if bda {
            usage | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT
        } else {
            usage
        };
        let buf_info = VkBufferCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            size,
            usage: full_usage,
            sharingMode: VK_SHARING_MODE_EXCLUSIVE,
            ..unsafe { std::mem::zeroed() }
        };
        let mut buffer = VK_NULL_HANDLE;
        let res = unsafe {
            (self.dev.create_buffer)(self.device, &buf_info, std::ptr::null(), &mut buffer)
        };
        VkError::check("vkCreateBuffer", res)?;

        let mut reqs = VkMemoryRequirements::default();
        unsafe { (self.dev.get_buffer_memory_requirements)(self.device, buffer, &mut reqs) };

        let Some(mem_type) = self.find_memory_type(reqs.memoryTypeBits, memory_props, preferred)
        else {
            unsafe { (self.dev.destroy_buffer)(self.device, buffer, std::ptr::null()) };
            return Err(VkError::Unsupported(format!(
                "no Vulkan memory type matching bits={:#x} props={:#x}",
                reqs.memoryTypeBits, memory_props
            )));
        };

        let alloc_flags = VkMemoryAllocateFlagsInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO,
            pNext: std::ptr::null(),
            flags: VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT,
            deviceMask: 0,
        };
        let alloc_info = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: if bda {
                (&raw const alloc_flags).cast()
            } else {
                std::ptr::null()
            },
            allocationSize: reqs.size,
            memoryTypeIndex: mem_type,
        };
        let mut memory = VK_NULL_HANDLE;

        let res = unsafe {
            (self.dev.allocate_memory)(self.device, &alloc_info, std::ptr::null(), &mut memory)
        };
        if res != VK_SUCCESS {
            unsafe { (self.dev.destroy_buffer)(self.device, buffer, std::ptr::null()) };
            return Err(VkError::Vulkan("vkAllocateMemory", res));
        }

        let res = unsafe { (self.dev.bind_buffer_memory)(self.device, buffer, memory, 0) };
        if res != VK_SUCCESS {
            unsafe {
                (self.dev.free_memory)(self.device, memory, std::ptr::null());
                (self.dev.destroy_buffer)(self.device, buffer, std::ptr::null());
            }
            return Err(VkError::Vulkan("vkBindBufferMemory", res));
        }

        let device_address = if bda {
            let bda_info = VkBufferDeviceAddressInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
                pNext: std::ptr::null(),
                buffer,
            };
            unsafe { (self.dev.get_buffer_device_address)(self.device, &bda_info) }
        } else {
            0
        };

        let mut mapped: *mut u8 = std::ptr::null_mut();
        if (memory_props & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) != 0 {
            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let res = unsafe {
                (self.dev.map_memory)(self.device, memory, 0, VK_WHOLE_SIZE, 0, &mut ptr)
            };
            if res != VK_SUCCESS {
                unsafe {
                    (self.dev.destroy_buffer)(self.device, buffer, std::ptr::null());
                    (self.dev.free_memory)(self.device, memory, std::ptr::null());
                }
                return Err(VkError::Vulkan("vkMapMemory", res));
            }
            mapped = ptr.cast();
        }

        Ok(VkBufferAlloc {
            buffer,
            memory,
            device_address,
            mapped,
        })
    }

    pub(super) fn destroy_buffer_alloc(&self, alloc: VkBufferAlloc) {
        if !alloc.mapped.is_null() && alloc.memory != VK_NULL_HANDLE {
            unsafe { (self.dev.unmap_memory)(self.device, alloc.memory) };
        }
        if alloc.buffer != VK_NULL_HANDLE {
            unsafe { (self.dev.destroy_buffer)(self.device, alloc.buffer, std::ptr::null()) };
        }
        if alloc.memory != VK_NULL_HANDLE {
            unsafe { (self.dev.free_memory)(self.device, alloc.memory, std::ptr::null()) };
        }
    }

    pub(super) fn submit_one_shot<F>(&self, queue: VkQueue, record: F) -> Result<()>
    where
        F: FnOnce(VkCommandBuffer) -> Result<()>,
    {
        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_TRANSIENT_BIT,
            queueFamilyIndex: self.family,
        };
        let mut pool = VK_NULL_HANDLE;
        VkError::check("vkCreateCommandPool", unsafe {
            (self.dev.create_command_pool)(self.device, &pool_info, std::ptr::null(), &mut pool)
        })?;

        let alloc_info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        let alloc_res =
            unsafe { (self.dev.allocate_command_buffers)(self.device, &alloc_info, &mut cmd) };
        if alloc_res != VK_SUCCESS {
            unsafe { (self.dev.destroy_command_pool)(self.device, pool, std::ptr::null()) };
            return Err(VkError::Vulkan("vkAllocateCommandBuffers", alloc_res));
        }

        let begin_info = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        let mut result = VkError::check("vkBeginCommandBuffer", unsafe {
            (self.dev.begin_command_buffer)(cmd, &begin_info)
        });

        if result.is_ok() {
            result = record(cmd);
        }
        if result.is_ok() {
            result = VkError::check("vkEndCommandBuffer", unsafe {
                (self.dev.end_command_buffer)(cmd)
            });
        }

        if result.is_ok() {
            // only the queue submission needs external serialization. wait
            // on this command buffer's own fence without blocking the thread
            // submitting the next composition pass or draining unrelated work.
            unsafe {
                let command = VkCommandBufferSubmitInfo {
                    sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
                    commandBuffer: cmd,
                    ..std::mem::zeroed()
                };
                let info = VkSubmitInfo2 {
                    sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
                    commandBufferInfoCount: 1,
                    pCommandBufferInfos: &command,
                    ..std::mem::zeroed()
                };
                let create = VkFenceCreateInfo {
                    sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
                    ..std::mem::zeroed()
                };
                let mut done = VK_NULL_HANDLE;
                result = VkError::check(
                    "vkCreateFence(one shot)",
                    (self.dev.create_fence)(self.device, &create, null(), &mut done),
                );
                if result.is_ok() {
                    {
                        let _queue = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
                        result = VkError::check(
                            "vkQueueSubmit2",
                            (self.dev.queue_submit2)(queue, 1, &info, done),
                        );
                    }
                    if result.is_ok() {
                        result = VkError::check(
                            "vkWaitForFences(one shot)",
                            (self.dev.wait_for_fences)(self.device, 1, &done, 1, u64::MAX),
                        );
                        if result.is_err() {
                            // keep resources alive through a failed host wait.
                            let _queue = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
                            (self.dev.queue_wait_idle)(queue);
                        }
                    }
                    (self.dev.destroy_fence)(self.device, done, null());
                }
            }
        }
        unsafe { (self.dev.destroy_command_pool)(self.device, pool, null()) };
        result
    }
}

pub(super) struct VkBufferAlloc {
    pub buffer: VkBuffer,
    memory: VkDeviceMemory,
    pub device_address: VkDeviceAddress,
    pub mapped: *mut u8,
}

struct Adapter {
    device: VkDevice,
    dev: VkDeviceFns,
    queue: VkQueue,
    family: u32,
    sparse: ArenaFacts,
    pub(super) sparse_images: bool,
    memory: VkPhysicalDeviceMemoryProperties,
    budget_ext: bool,
    name: String,
    vendor_id: u32,
    driver_id: u32,
    target: morfin_shader::Target,
    pool: PoolPolicy,
    mesh: bool,
    indexed_updates:bool,
    geometry_stage: bool,
    conservative_rasterization: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtx_wins_among_discrete_devices() {
        let discrete = VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU;
        assert!(adapter_rank(0x10de, discrete) > adapter_rank(0x1002, discrete));
        assert!(
            adapter_rank(0x1002, discrete)
                > adapter_rank(0x10de, VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU)
        );
    }

    #[test]
    fn vram_respects_driver_budget_and_physical_capacity() {
        let mut m = Vram {
            heap: 12000,
            reserve: 768,
            used: Some(1000),
            budget: Some(11000),
        };
        assert_eq!(m.available(), Some(9232));
        m.used = Some(11001);
        assert_eq!(m.available(), Some(0));
        m.budget = Some(16000);
        m.used = Some(0);
        assert_eq!(m.available(), Some(11232));
        m.budget = None;
        assert_eq!(m.available(), None);
    }

    #[test]
    fn nvidia_policy_keeps_driver_slack_and_uses_paired_waves() {
        use morfin_shader::{Addresses, Descriptors, RayNodes, Wave64};
        let target = super::super::policy::nvidia_target();
        assert_eq!(target.wave64, Wave64::Paired);
        assert_eq!(target.addresses, Addresses::Rebased);
        assert_eq!(target.descriptors, Descriptors::Indexed);
        assert_eq!(target.ray_nodes, RayNodes::Lowered);
        let policy = PoolPolicy::resolve(
            false,
            VK_DRIVER_ID_NVIDIA_PROPRIETARY,
            &[12 << 30, 24 << 30],
            &[],
        );
        assert_eq!(policy.headroom(0), 768 << 20);
        assert_eq!(policy.headroom(1), 1024 << 20);
    }
}
