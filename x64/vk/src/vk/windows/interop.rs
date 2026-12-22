//! Import SDR planes from the Windows host without mapping a frame into CPU memory.
//! One direct queue writes the inputs, signals 2n+1, waits on Vulkan's 2n+2,
//! then consumes the output before the next copy. The queue order makes one
//! reusable image set sufficient, even with multiple frames submitted ahead.
#[path = "mesh_buffer.rs"]
mod mesh_buffer;
#[path = "texture_upload.rs"]
mod texture_upload;
use super::compose::mesh;
use super::{
    VkContext, VkError,
    compose::{Composer, Output, Plane, Space},
    ffi::*,
};
pub use mesh_buffer::{FrameFeed, FramePage, FrameTile, MAX_MESH_INPUTS, MeshBuffer, MeshPlanes};
use std::sync::Arc;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    sync::OnceLock,
};
pub use texture_upload::TextureUpload;
use windows::Win32::{
    Foundation::{CloseHandle, GENERIC_ALL, HANDLE},
    Graphics::{Direct3D12::*, Dxgi::Common::*},
};
use windows::core::PCWSTR;
type Result<T> = std::result::Result<T, String>;

pub const WORLD_PACKET_BYTES: u64 = mesh::WIDTH as u64 * mesh::HEIGHT as u64 * 16;
pub const WORLD_GROUPS: u32 = mesh::GROUPS;
const RESOURCE: u32 = 0x40; // VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D12_RESOURCE_BIT
const D3D_FENCE: u32 = 0x08; // VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT
pub(super) const EXTERNAL: u32 = !1; // VK_QUEUE_FAMILY_EXTERNAL
const ALL: u64 = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT;

#[repr(C)]
struct DeviceId {
    kind: u32,
    next: *mut c_void,
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
    luid: [u8; 8],
    mask: u32,
    valid: u32,
}

pub(super) fn adapter_id(api: &VkInstanceFns, physical: VkPhysicalDevice) -> Option<[u8; 8]> {
    // SAFETY: VkPhysicalDeviceIDProperties is a Vulkan 1.1 output chain node.
    unsafe {
        let mut id: DeviceId = std::mem::zeroed();
        id.kind = 1_000_071_004;
        let mut props = VkPhysicalDeviceProperties2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
            pNext: (&raw mut id).cast(),
            properties: std::mem::zeroed(),
        };
        (api.get_physical_device_properties2)(physical, &mut props);
        (id.valid != 0 && id.mask == 1).then_some(id.luid)
    }
}

struct Device {
    ctx: VkContext,
    // Initialized only after the once cell has reached its final address.
    mesh_heap: OnceLock<super::texture_heap::TextureHeap>,
}
// SAFETY: no window, one process-lifetime device. The live presenter and
// isolated native draws synchronize queue access via context::SUBMIT.
// The heap synchronizes ranges internally and never shares live images.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

fn context(device: &ID3D12Device) -> Result<&'static VkContext> {
    Ok(&adapter(device)?.ctx)
}

fn adapter(device: &ID3D12Device) -> Result<&'static Device> {
    static CTX: OnceLock<std::result::Result<Device, String>> = OnceLock::new();
    // SAFETY: non-null owning COM reference.
    let id = unsafe { device.GetAdapterLuid() };
    let luid = ((id.HighPart as u64) << 32 | u64::from(id.LowPart)).to_le_bytes();
    let ctx = CTX
        .get_or_init(|| {
            VkContext::for_adapter(luid)
                .map(|ctx| Device {
                    ctx,
                    mesh_heap: OnceLock::new(),
                })
                .map_err(err)
        })
        .as_ref()
        .map_err(Clone::clone)?;
    if adapter_id(&ctx.ctx.inst.fns, ctx.ctx.physical) != Some(luid) {
        return Err("D3D12 adapter changed".into());
    }
    Ok(ctx)
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn check(op: &'static str, code: VkResult) -> Result<()> {
    VkError::check(op, code).map_err(err)
}

#[repr(C)]
struct ExternalImage {
    kind: u32,
    next: *const c_void,
    types: u32,
}
#[repr(C)]
struct Dedicated {
    kind: u32,
    next: *const c_void,
    image: VkImage,
    buffer: VkBuffer,
}
#[repr(C)]
struct ImportMemory {
    kind: u32,
    next: *const c_void,
    ty: u32,
    handle: HANDLE,
    name: *const u16,
}
#[repr(C)]
struct MemoryProps {
    kind: u32,
    next: *mut c_void,
    bits: u32,
}
#[repr(C)]
struct ImportSync {
    kind: u32,
    next: *const c_void,
    semaphore: VkSemaphore,
    flags: u32,
    ty: u32,
    handle: HANDLE,
    name: *const u16,
}
type HandleProps = unsafe extern "system" fn(VkDevice, u32, HANDLE, *mut MemoryProps) -> VkResult;
type ImportSemaphore = unsafe extern "system" fn(VkDevice, *const ImportSync) -> VkResult;

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the D3D12 NT handle remains application-owned after Vulkan import.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Surface {
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
}
impl Surface {
    fn format(self) -> Result<VkFormat> {
        if self.width == 0 || self.height == 0 || self.width > 16384 || self.height > 16384 {
            return Err(format!("invalid plane extent {self:?}"));
        }
        match self.dxgi_format {
            2 | 10 | 16 | 26 | 34 | 35 | 41 | 49 | 54 | 61 => {
                super::formats::dxgi_to_vk_format(self.dxgi_format)
                    .ok_or_else(|| "unsupported shared format".to_owned())
            }
            3 => Ok(VK_FORMAT_R32G32B32A32_UINT),
            28 => Ok(VK_FORMAT_R8G8B8A8_UNORM),
            87 => Ok(VK_FORMAT_B8G8R8A8_UNORM),
            24 => Ok(VK_FORMAT_A2B10G10R10_UNORM_PACK32),
            _ => Err(format!("unsupported SDR format {}", self.dxgi_format)),
        }
    }
}
pub(super) struct Format {
    pub vk_format: VkFormat,
    pub is_srgb: bool,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Dimension {
    Line,
    Plane,
    Volume(u32),
}

pub struct NativeImage {
    pub(super) ctx: &'static VkContext,
    texture: ID3D12Resource,
    pub(super) image: VkImage,
    memory: VkDeviceMemory,
    pub(super) default_view: VkImageView,
    pub(super) desc: Surface,
    levels: u32,
    pub(super) layers: u32,
    pub(super) dimension: Dimension,
    pub(super) format_info: Format,
}

fn range(levels: u32, layers: u32) -> VkImageSubresourceRange {
    VkImageSubresourceRange {
        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
        baseMipLevel: 0,
        levelCount: levels,
        baseArrayLayer: 0,
        layerCount: layers,
    }
}
// The title uses multi-mip BC7 arrays for world materials. At most
// 512 x 512 x 64 BC7 texels plus mips (~22 MiB), never a full-size
// render target. The replay also checks the actual adapter allocation.
pub fn shared_array_supported(width: u32, height: u32, format: u32) -> bool {
    let max = if matches!(format, 98 | 99) { 512 } else { 256 };
    (1..=max).contains(&width) && (1..=max).contains(&height)
}
// Keep the isolated replay bounded. Volume mips shrink along all three
// axes and are never interchangeable with a stack of array layers.
pub fn shared_volume_supported(desc: Surface, depth: u32) -> bool {
    [desc.width, desc.height, depth]
        .into_iter()
        .all(|n| (1..=128).contains(&n))
        && matches!(
            desc.dxgi_format,
            2 | 10 | 16 | 24 | 26 | 28 | 29 | 34 | 35 | 41 | 49 | 54 | 56 | 61
        )
}
// Match textures::view_mapping for sampled A8_UNORM. The shared D3D12
// resource retains its native byte layout for CopyTextureRegion. Vulkan
// reads that byte as R8, exposing (0, 0, 0, R) to the pixel shader.
pub(super) fn sampled_mapping(dxgi: u32) -> VkComponentMapping {
    if dxgi == 65 {
        VkComponentMapping {
            r: VK_COMPONENT_SWIZZLE_ZERO,
            g: VK_COMPONENT_SWIZZLE_ZERO,
            b: VK_COMPONENT_SWIZZLE_ZERO,
            a: VK_COMPONENT_SWIZZLE_R,
        }
    } else {
        VkComponentMapping {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        }
    }
}
#[cfg(test)]
#[test]
fn alpha_only_views_do_not_change_red_or_rgba_textures() {
    for (dxgi, expected) in [(65, [1, 1, 1, 3]), (61, [0; 4]), (28, [0; 4])] {
        let v = sampled_mapping(dxgi);
        assert_eq!([v.r, v.g, v.b, v.a], expected);
    }
}
fn sample_format(
    desc: Surface,
    levels: u32,
    layers: u32,
    dimension: Dimension,
    output: bool,
    render: bool,
) -> Result<VkFormat> {
    let one_d = dimension == Dimension::Line;
    let depth = match dimension {
        Dimension::Volume(n) => {
            if layers != 1 || output || render || !shared_volume_supported(desc, n) {
                return Err("invalid 3D material shape".into());
            }
            n
        }
        _ => 1,
    };
    if one_d && (layers != 1 || desc.height != 1 || output || render) {
        return Err("invalid 1D material shape".into());
    }
    if levels == 0
        || !(1..=64).contains(&layers)
        || (layers > 1
            && (output
                || render
                || !shared_array_supported(desc.width, desc.height, desc.dxgi_format)))
        || levels > 32 - desc.width.max(desc.height).max(depth).leading_zeros()
        || (levels != 1 && (output || render))
    {
        return Err("invalid shared mip count".into());
    }
    let format = match desc.dxgi_format {
        65 if !output && !render && dimension == Dimension::Plane && layers == 1 => {
            VK_FORMAT_R8_UNORM
        }
        29 | 56 | 71 | 72 | 74 | 75 | 77 | 78 | 80 | 81 | 83 | 84 | 91 | 95 | 96 | 98 | 99
            if !output && !render =>
        {
            super::formats::dxgi_to_vk_format(desc.dxgi_format)
                .ok_or("unsupported material format")?
        }
        _ => desc.format()?,
    };
    Ok(format)
}
impl NativeImage {
    fn new(
        ctx: &'static VkContext,
        device: &ID3D12Device,
        desc: Surface,
        output: bool,
        render: bool,
    ) -> Result<Self> {
        Self::with_levels(ctx, device, desc, output, render, 1, 1, Dimension::Plane)
    }
    fn with_levels(
        ctx: &'static VkContext,
        device: &ID3D12Device,
        desc: Surface,
        output: bool,
        render: bool,
        levels: u32,
        layers: u32,
        dimension: Dimension,
    ) -> Result<Self> {
        let format = sample_format(desc, levels, layers, dimension, output, render)?;
        let one_d = dimension == Dimension::Line;
        let depth = if let Dimension::Volume(n) = dimension {
            n
        } else {
            1
        };
        // SAFETY: one dedicated allocation per imported committed resource. Each
        // handle is closed after import. Partially created objects drop in order.
        unsafe {
            let mut texture: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_SHARED,
                    &D3D12_RESOURCE_DESC {
                        Dimension: match dimension {
                            Dimension::Line => D3D12_RESOURCE_DIMENSION_TEXTURE1D,
                            Dimension::Plane => D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Dimension::Volume(_) => D3D12_RESOURCE_DIMENSION_TEXTURE3D,
                        },
                        Width: u64::from(desc.width),
                        Height: desc.height,
                        DepthOrArraySize: layers.max(depth) as u16,
                        MipLevels: levels as u16,
                        Format: DXGI_FORMAT(desc.dxgi_format as i32),
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Flags: if output || render {
                            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
                        } else {
                            D3D12_RESOURCE_FLAG_NONE
                        },
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut texture,
                )
                .map_err(err)?;
            let mut this = Self {
                ctx,
                texture: texture.ok_or("shared texture")?,
                image: 0,
                memory: 0,
                default_view: 0,
                desc,
                levels,
                layers,
                dimension,
                format_info: Format {
                    vk_format: format,
                    is_srgb: matches!(desc.dxgi_format, 29 | 72 | 75 | 78 | 91 | 99),
                },
            };
            let handle = OwnedHandle(
                device
                    .CreateSharedHandle(&this.texture, None, GENERIC_ALL.0, PCWSTR::null())
                    .map_err(err)?,
            );
            let external = ExternalImage {
                kind: 1_000_072_001,
                next: null(),
                types: RESOURCE,
            };
            let info = VkImageCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                pNext: (&raw const external).cast(),
                imageType: match dimension {
                    Dimension::Line => VK_IMAGE_TYPE_1D,
                    Dimension::Plane => VK_IMAGE_TYPE_2D,
                    Dimension::Volume(_) => VK_IMAGE_TYPE_3D,
                },
                format,
                extent: VkExtent3D {
                    width: desc.width,
                    height: desc.height,
                    depth,
                },
                mipLevels: levels,
                arrayLayers: layers,
                samples: VK_SAMPLE_COUNT_1_BIT,
                usage: if output {
                    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                } else {
                    VK_IMAGE_USAGE_SAMPLED_BIT
                        | VK_IMAGE_USAGE_TRANSFER_DST_BIT
                        | if render {
                            VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                        } else if desc.dxgi_format == 41 {
                            VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                        } else {
                            0
                        }
                },
                ..std::mem::zeroed()
            };
            let dev = &ctx.dev;
            check(
                "vkCreateImage(shared)",
                (dev.create_image)(ctx.device, &info, null(), &mut this.image),
            )?;
            let get: HandleProps = load_device_fn(
                ctx.inst.fns.get_device_proc_addr,
                ctx.device,
                c"vkGetMemoryWin32HandlePropertiesKHR",
            )
            .ok_or("VK_KHR_external_memory_win32")?;
            let mut props = MemoryProps {
                kind: 1_000_073_002,
                next: null_mut(),
                bits: 0,
            };
            check(
                "vkGetMemoryWin32HandlePropertiesKHR",
                get(ctx.device, RESOURCE, handle.0, &mut props),
            )?;
            let mut req = VkMemoryRequirements::default();
            (dev.get_image_memory_requirements)(ctx.device, this.image, &mut req);
            let kind = ctx
                .find_memory_type(
                    req.memoryTypeBits & props.bits,
                    VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                    0,
                )
                .ok_or("no common local memory type")?;
            let dedicated = Dedicated {
                kind: 1_000_127_001,
                next: null(),
                image: this.image,
                buffer: 0,
            };
            let import = ImportMemory {
                kind: 1_000_073_000,
                next: (&raw const dedicated).cast(),
                ty: RESOURCE,
                handle: handle.0,
                name: null(),
            };
            let alloc = VkMemoryAllocateInfo {
                sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                pNext: (&raw const import).cast(),
                allocationSize: req.size,
                memoryTypeIndex: kind,
            };
            check(
                "vkAllocateMemory(D3D12_RESOURCE)",
                (dev.allocate_memory)(ctx.device, &alloc, null(), &mut this.memory),
            )?;
            check(
                "vkBindImageMemory(shared)",
                (dev.bind_image_memory)(ctx.device, this.image, this.memory, 0),
            )?;
            let view = VkImageViewCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                image: this.image,
                viewType: if matches!(dimension, Dimension::Volume(_)) {
                    VK_IMAGE_VIEW_TYPE_3D
                } else if one_d {
                    VK_IMAGE_VIEW_TYPE_1D
                } else if layers > 1 {
                    VK_IMAGE_VIEW_TYPE_2D_ARRAY
                } else {
                    VK_IMAGE_VIEW_TYPE_2D
                },
                format,
                components: sampled_mapping(desc.dxgi_format),
                subresourceRange: range(levels, layers),
                ..std::mem::zeroed()
            };
            check(
                "vkCreateImageView(shared)",
                (dev.create_image_view)(ctx.device, &view, null(), &mut this.default_view),
            )?;
            Ok(this)
        }
    }
}
impl Drop for NativeImage {
    fn drop(&mut self) {
        // SAFETY: Presenter drains its queue before retiring images. Vulkan null handles are valid on destroy.
        unsafe {
            let (d, dev) = (self.ctx.device, &self.ctx.dev);
            (dev.destroy_image_view)(d, self.default_view, null());
            (dev.destroy_image)(d, self.image, null());
            (dev.free_memory)(d, self.memory, null());
        }
    }
}

pub use super::compose::scene::{Geometry, SceneReport, VertexLayout};

pub struct SceneTexture(pub(super) NativeImage);
// SAFETY: one owner, no window. Queue operations require exclusive access to the presenter.
unsafe impl Send for SceneTexture {}
impl SceneTexture {
    /// Prepare an import for D3D12 to fill before the next Vulkan acquire.
    pub fn new(device: &ID3D12Device, shape: Surface) -> Result<Self> {
        Self::prepare(device, shape, false)
    }
    pub fn attachment(device: &ID3D12Device, shape: Surface) -> Result<Self> {
        Self::prepare(device, shape, true)
    }
    pub fn sampled(device: &ID3D12Device, shape: Surface, levels: u32) -> Result<Self> {
        Self::prepare_levels(device, shape, false, levels, 1)
    }
    pub fn sampled_array(
        device: &ID3D12Device,
        shape: Surface,
        levels: u32,
        layers: u32,
    ) -> Result<Self> {
        if layers < 2 {
            return Err("a layered view requires at least two slices".into());
        }
        Self::prepare_levels(device, shape, false, levels, layers)
    }
    fn prepare(device: &ID3D12Device, shape: Surface, render: bool) -> Result<Self> {
        Self::prepare_levels(device, shape, render, 1, 1)
    }
    fn prepare_levels(
        device: &ID3D12Device,
        shape: Surface,
        render: bool,
        levels: u32,
        layers: u32,
    ) -> Result<Self> {
        let ctx = context(device)?;
        let image = NativeImage::with_levels(
            ctx,
            device,
            shape,
            false,
            render,
            levels,
            layers,
            Dimension::Plane,
        )?;
        Self::release_to_host(image)
    }
    pub fn sampled_1d(device: &ID3D12Device, shape: Surface, levels: u32) -> Result<Self> {
        let image = NativeImage::with_levels(
            context(device)?,
            device,
            shape,
            false,
            false,
            levels,
            1,
            Dimension::Line,
        )?;
        Self::release_to_host(image)
    }
    pub fn sampled_3d(
        device: &ID3D12Device,
        shape: Surface,
        levels: u32,
        depth: u32,
    ) -> Result<Self> {
        let image = NativeImage::with_levels(
            context(device)?,
            device,
            shape,
            false,
            false,
            levels,
            1,
            Dimension::Volume(depth),
        )?;
        Self::release_to_host(image)
    }
    fn release_to_host(image: NativeImage) -> Result<Self> {
        let ctx = image.ctx;
        ctx.submit_one_shot(ctx.queue, |cmd| {
            Presenter::transfer_for(ctx, cmd, std::iter::once(&image), false, true);
            Ok(())
        })
        .map_err(err)?;
        Ok(Self(image))
    }

    pub fn resource(&self) -> &ID3D12Resource {
        self.0.texture()
    }
    pub fn shape(&self) -> Surface {
        self.0.desc
    }
}

/// Build a small procedural render target directly in shared GPU memory.
/// The queue has finished and released ownership to EXTERNAL on return.
/// The recording list retains this owner until its last copy has retired.
pub fn render_title(
    device: &ID3D12Device,
    packet: super::world_pipeline::DirectDraw,
) -> Result<SceneTexture> {
    let ctx = context(device)?;
    let [width, height] = packet.size;
    if !matches!(packet.format, 10 | 26 | 34 | 35) || width > 256 || height > 256 {
        return Err("unsupported procedural target".into());
    }
    let desc = Surface {
        width,
        height,
        dxgi_format: packet.format,
    };
    let output = NativeImage::new(ctx, device, desc, true, false)?;
    ctx.draw_title_into(packet, Some(&output)).map_err(err)?;
    Ok(SceneTexture(output))
}

/// The device only identifies the adapter for shared input buffers.
/// No host render target is passed in or returned.
pub fn render_geometry_frame(
    device: &ID3D12Device,
    packets: Vec<super::world_pipeline::DirectDraw>,
    visible: bool,
    capture: Option<&std::path::Path>,
    measure: bool,
) -> Result<super::world_pipeline::FrameReport> {
    let report = context(device)?
        .frame_geometry(packets, measure || capture.is_some(), visible)
        .map_err(err)?;
    if let (Some(path), Some(data)) = (capture, &report.rgba) {
        image::save_buffer_with_format(
            path,
            data,
            report.size[0],
            report.size[1],
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .map_err(err)?;
    }
    Ok(report)
}

/// Render a captured, fully-resolved mesh after the graphics prefix fence.
/// This does not borrow the presentation thread or the swap chain.
pub fn render_mesh(
    device: &ID3D12Device,
    packet: super::world_pipeline::DirectDraw,
) -> Result<super::world_pipeline::DrawReport> {
    if packet.mesh_depth.is_none() || !packet.heaps.feedback {
        return Err("mesh handoff requires descriptor feedback".into());
    }
    let adapter = adapter(device)?;
    let ctx = &adapter.ctx;
    let heap = adapter
        .mesh_heap
        .get_or_init(|| super::texture_heap::TextureHeap::new(ctx));
    let calls = heap.driver_calls();
    let before = calls.allocated();
    let result = ctx.draw_in_heap(packet, None, None, heap).map_err(err);
    // Preserve the full six-target working set only with budget to spare.
    // The pool frees idle blocks, never images still owned by a draw.
    for i in 0..ctx.memory_properties.memoryHeapCount {
        let cap = mesh_spare_bytes(ctx.heap_budget(i), ctx.heap_headroom(i));
        while heap.stats().empty_bytes > cap {
            if !heap.trim_one(i, true) {
                break;
            }
        }
    }
    let stats = heap.stats();
    tracing::info!(
        allocated = calls.allocated() - before,
        reserved = stats.block_bytes,
        idle = stats.empty_bytes,
        live = heap.images(),
        "Morfin: Vulkan mesh texture heap"
    );
    result
}

fn mesh_spare_bytes(budget: Option<(u64, u64)>, headroom: u64) -> u64 {
    use super::texture_heap::BLOCK;
    let Some((limit, used)) = budget else {
        return 2 * BLOCK;
    };
    match limit.saturating_sub(used.saturating_add(headroom)) {
        0 => 0,
        free if free >= BLOCK => 3 * BLOCK,
        _ => 2 * BLOCK,
    }
}

#[test]
fn mesh_spare_tracks_driver_budget() {
    use super::texture_heap::BLOCK;
    assert_eq!(mesh_spare_bytes(None, 0), 2 * BLOCK);
    let cap = |used| mesh_spare_bytes(Some((10 * BLOCK, used)), 2 * BLOCK);
    assert_eq!(cap(7 * BLOCK), 3 * BLOCK);
    assert_eq!(cap(7 * BLOCK + 1), 2 * BLOCK);
    assert_eq!(cap(8 * BLOCK), 0);
    assert_eq!(cap(u64::MAX), 0);
}

struct Admission;
static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
impl Drop for Admission {
    fn drop(&mut self) {
        ACTIVE.store(false, std::sync::atomic::Ordering::Release);
    }
}

struct Upload {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    ready: u64,
    packet: Option<Arc<ID3D12Resource>>,
    albedo: Option<Arc<ID3D12Resource>>,
}
pub struct Presenter {
    ctx: &'static VkContext,
    scene: std::cell::RefCell<Option<super::compose::scene::Resources>>,
    world: Option<mesh::World>,
    world_cmd: VkCommandBuffer,
    pending: Option<Arc<ID3D12Resource>>,
    albedo: Option<Arc<ID3D12Resource>>,
    material: Option<Surface>,
    material_cmd: VkCommandBuffer,
    composer: Composer,
    inputs: Vec<NativeImage>,
    plane_count: usize,
    output: NativeImage,
    uploads: Vec<Upload>,
    fence: ID3D12Fence,
    sync: VkSemaphore,
    pool: VkCommandPool,
    cmd: VkCommandBuffer,
    submitted: u64,
    _admission: Admission,
}
// SAFETY: The process-wide admission guard ensures exclusive queue use. Only
// the headless device, thread-safe COM objects and Vulkan handles are stored.
unsafe impl Send for Presenter {}

impl Presenter {
    pub fn new(device: &ID3D12Device, planes: &[Surface]) -> Result<Self> {
        Self::create(device, planes, None, None)
    }

    pub fn with_world(
        device: &ID3D12Device,
        planes: &[Surface],
        split: bool,
        material: Option<Surface>,
    ) -> Result<Self> {
        Self::create(device, planes, Some(split), material)
    }

    fn create(
        device: &ID3D12Device,
        planes: &[Surface],
        split: Option<bool>,
        material: Option<Surface>,
    ) -> Result<Self> {
        use std::sync::atomic::Ordering;
        if !(1..=2).contains(&planes.len()) {
            return Err("expected scene and optional HUD".into());
        }
        for &plane in planes {
            plane.format()?;
        }
        ACTIVE
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| "presenter already active")?;
        let guard = Admission;
        let ctx = context(device)?;
        let composer = Composer::new(ctx, planes[0].format()?, Output::Sdr).map_err(err)?;
        let mut inputs = planes
            .iter()
            .enumerate()
            .map(|(i, &desc)| NativeImage::new(ctx, device, desc, false, i == 0 && split.is_some()))
            .collect::<Result<Vec<_>>>()?;
        let world = if let Some(split) = split {
            let colour = material.unwrap_or(Surface {
                width: 1,
                height: 1,
                dxgi_format: 28,
            });
            if colour.dxgi_format != 28 {
                return Err("expected RGBA8 albedo".into());
            }
            inputs.push(NativeImage::new(ctx, device, colour, false, false)?);
            let desc = Surface {
                width: mesh::WIDTH,
                height: mesh::HEIGHT,
                dxgi_format: 3,
            };
            inputs.push(NativeImage::new(ctx, device, desc, false, false)?);
            Some(mesh::World::new(
                &composer,
                VkExtent2D {
                    width: planes[0].width,
                    height: planes[0].height,
                },
                split,
                inputs[planes.len() + 1].default_view,
                inputs[planes.len()].default_view,
            )?)
        } else {
            None
        };
        let output = NativeImage::new(ctx, device, planes[0], true, false)?;
        // SAFETY: valid D3D12 device on the same physical adapter.
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_SHARED) }.map_err(err)?;
        let mut this = Self {
            ctx,
            scene: Default::default(),
            world,
            world_cmd: 0,
            material,
            material_cmd: 0,
            albedo: None,
            pending: None,
            composer,
            inputs,
            plane_count: planes.len(),
            output,
            uploads: Vec::new(),
            fence,
            sync: 0,
            pool: 0,
            cmd: 0,
            submitted: 0,
            _admission: guard,
        };
        this.prepare(device)?;
        Ok(this)
    }

    pub fn adapter(&self) -> &str {
        &self.ctx.name
    }
    pub fn matches(&self, shapes: &[Surface]) -> bool {
        self.planes()
            .iter()
            .map(|p| p.desc)
            .eq(shapes.iter().copied())
    }

    fn planes(&self) -> &[NativeImage] {
        &self.inputs[..self.plane_count]
    }
    pub fn queue_world(
        &mut self,
        packet: Arc<ID3D12Resource>,
        material: Option<(Surface, Arc<ID3D12Resource>)>,
    ) -> bool {
        self.albedo = material.filter(|p| Some(p.0) == self.material).map(|p| p.1);
        if self.world.is_none() {
            return false;
        }
        self.pending = Some(packet);
        true
    }

    fn prepare(&mut self, device: &ID3D12Device) -> Result<()> {
        let ctx = self.ctx;
        let (d, dev) = (ctx.device, &ctx.dev);
        // SAFETY: imported NT handle outlives the import. The dedicated pool
        // and every referenced object last until the last Vulkan submission.
        unsafe {
            let handle = OwnedHandle(
                device
                    .CreateSharedHandle(&self.fence, None, GENERIC_ALL.0, PCWSTR::null())
                    .map_err(err)?,
            );
            let ty = VkSemaphoreTypeCreateInfo {
                sType: VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
                pNext: null(),
                semaphoreType: VK_SEMAPHORE_TYPE_TIMELINE,
                initialValue: 0,
            };
            let info = VkSemaphoreCreateInfo {
                sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
                pNext: (&raw const ty).cast(),
                flags: 0,
            };
            check(
                "vkCreateSemaphore(shared)",
                (dev.create_semaphore)(d, &info, null(), &mut self.sync),
            )?;
            let import: ImportSemaphore = load_device_fn(
                ctx.inst.fns.get_device_proc_addr,
                d,
                c"vkImportSemaphoreWin32HandleKHR",
            )
            .ok_or("VK_KHR_external_semaphore_win32")?;
            let imp = ImportSync {
                kind: 1_000_078_000,
                next: null(),
                semaphore: self.sync,
                flags: 0,
                ty: D3D_FENCE,
                handle: handle.0,
                name: null(),
            };
            check("vkImportSemaphoreWin32HandleKHR", import(d, &imp))?;
            let pool = VkCommandPoolCreateInfo {
                sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                pNext: null(),
                queueFamilyIndex: ctx.family,
                flags: 0,
            };
            check(
                "vkCreateCommandPool(compose)",
                (dev.create_command_pool)(d, &pool, null(), &mut self.pool),
            )?;
        }
        // Establish GENERAL before the first external copy, so the first
        // acquire never discards bytes produced by D3D12.
        ctx.submit_one_shot(ctx.queue, |cmd| {
            self.handoff(cmd, false, true);
            Ok(())
        })
        .map_err(err)?;
        self.cmd = self.record(None, false)?;
        if let Some(w) = &self.world {
            self.world_cmd = self.record(Some(w), false)?;
            if self.material.is_some() {
                self.material_cmd = self.record(Some(w), true)?;
            }
        }
        Ok(())
    }

    fn record(&self, world: Option<&mesh::World>, textured: bool) -> Result<VkCommandBuffer> {
        let (dev, d) = (&self.ctx.dev, self.ctx.device);
        let mut cmd = 0;
        unsafe {
            let alloc = VkCommandBufferAllocateInfo {
                sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                pNext: null(),
                commandPool: self.pool,
                level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
                commandBufferCount: 1,
            };
            check(
                "vkAllocateCommandBuffers(compose)",
                (dev.allocate_command_buffers)(d, &alloc, &mut cmd),
            )?;
            let begin = VkCommandBufferBeginInfo {
                sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                pNext: null(),
                flags: 4, // SIMULTANEOUS_USE
                pInheritanceInfo: null(),
            };
            check(
                "vkBeginCommandBuffer(compose)",
                (dev.begin_command_buffer)(cmd, &begin),
            )?;
        }
        self.handoff(cmd, true, false);
        let planes: Vec<_> = self
            .planes()
            .iter()
            .map(|image| Plane {
                image,
                space: Space::Srgb,
                source: None,
                placement: None,
                key: None,
            })
            .collect();
        let desc = self.output.desc;
        if let Some(world) = world {
            let base = &self.inputs[0];
            world.record(
                &self.composer,
                cmd,
                (base.image, base.default_view),
                VkExtent2D {
                    width: desc.width,
                    height: desc.height,
                },
                textured,
            );
        }
        self.composer.record_alone(
            cmd,
            &planes,
            (self.output.image, self.output.default_view),
            VkExtent2D {
                width: desc.width,
                height: desc.height,
            },
            VK_IMAGE_LAYOUT_GENERAL,
        );
        self.handoff(cmd, false, false);
        // SAFETY: the reusable command buffer is fully recorded.
        unsafe {
            check("vkEndCommandBuffer(compose)", (dev.end_command_buffer)(cmd))?;
        }
        Ok(cmd)
    }

    fn handoff(&self, cmd: VkCommandBuffer, acquire: bool, first: bool) {
        Self::transfer_for(
            self.ctx,
            cmd,
            self.inputs.iter().chain([&self.output]),
            acquire,
            first,
        );
    }

    pub(super) fn transfer_for<'a>(
        ctx: &VkContext,
        cmd: VkCommandBuffer,
        images: impl Iterator<Item = &'a NativeImage>,
        acquire: bool,
        first: bool,
    ) {
        let family = ctx.family;
        let rw = VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT;
        let barriers: Vec<_> = images
            .map(|p| VkImageMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
                pNext: null(),
                srcStageMask: if acquire { 0 } else { ALL },
                srcAccessMask: if acquire || first { 0 } else { rw },
                dstStageMask: if acquire { ALL } else { 0 },
                dstAccessMask: if acquire { rw } else { 0 },
                oldLayout: if first {
                    VK_IMAGE_LAYOUT_UNDEFINED
                } else {
                    VK_IMAGE_LAYOUT_GENERAL
                },
                newLayout: VK_IMAGE_LAYOUT_GENERAL,
                srcQueueFamilyIndex: if acquire { EXTERNAL } else { family },
                dstQueueFamilyIndex: if acquire { family } else { EXTERNAL },
                image: p.image,
                subresourceRange: range(p.levels, p.layers),
            })
            .collect();
        // SAFETY: the dependency only references images owned by this presenter.
        unsafe {
            let dep = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                imageMemoryBarrierCount: barriers.len() as u32,
                pImageMemoryBarriers: barriers.as_ptr(),
                ..std::mem::zeroed()
            };
            (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
        }
    }

    /// Allocate one dedicated device-local image for a live material. Establish
    /// the external layout before the producer can write its first texel.
    pub fn scene_texture(&mut self, device: &ID3D12Device, shape: Surface) -> Result<SceneTexture> {
        SceneTexture::new(device, shape)
    }

    /// # Safety
    /// The D3D12 list writing this texture must have retired and left it
    /// in COMMON. No D3D12 users are allowed until this returns.
    pub unsafe fn draw_scene(
        &mut self,
        texture: &SceneTexture,
        geometry: Geometry<'_>,
    ) -> Result<SceneReport> {
        if !std::ptr::eq(texture.0.ctx, self.ctx) {
            return Err("scene adapter changed".into());
        }
        self.draw_image(&texture.0, geometry)
    }

    pub fn draw_title(
        &mut self,
        packet: super::world_pipeline::DirectDraw,
    ) -> std::result::Result<super::world_pipeline::DrawReport, String> {
        self.ctx.draw_title(packet).map_err(|e| e.to_string())
    }

    pub fn sample_color_variants(
        &mut self,
        packet: super::world_pipeline::DirectDraw,
        reference: &[u8],
    ) -> std::result::Result<super::world_pipeline::DrawReport, String> {
        self.ctx
            .draw_profile(packet, None, Some(reference))
            .map_err(|e| e.to_string())
    }

    pub fn release_scene(&mut self) {
        self.scene.get_mut().take();
    }

    fn draw_image(&self, texture: &NativeImage, geometry: Geometry<'_>) -> Result<SceneReport> {
        self.composer.indexed_scene(
            &mut self.scene.borrow_mut(),
            geometry,
            texture.default_view,
            |cmd, acquire| {
                Self::transfer_for(self.ctx, cmd, std::iter::once(texture), acquire, false);
            },
        )
    }

    /// # Safety
    /// The check must wait for all outstanding D3D12 and Vulkan flights first.
    pub(super) unsafe fn verify_indexed(&mut self, wide: bool, half: bool) -> Result<SceneReport> {
        // The far quad is submitted last. Correct depth testing keeps
        // the near quad's depth even when the two surfaces fully overlap.
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for (offset, z) in [(0u32, -0.25f32), (4u32, 0.25)] {
            for (x, y) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
                vertices.extend([x, y, z, 0., 0.].into_iter().flat_map(f32::to_le_bytes));
            }
            for v in [1, 2, 3, 1, 3, if half { 3 } else { 4 }] {
                indices.extend_from_slice(&(offset + v).to_le_bytes()[..if wide { 4 } else { 2 }]);
            }
        }
        self.draw_image(
            &self.inputs[0],
            Geometry {
                vertices: &vertices,
                indices: &indices,
                stride: 20,
                layout: VertexLayout::PositionUv { uv: 12 },
                base: -1,
                wide,
            },
        )
    }

    /// # Safety
    /// The callback must enqueue the closed input list and then the supplied fence
    /// signal on this same direct queue. Inputs arrive and must leave in COPY_DEST. Keep
    /// their sources alive until execution. Consume the output on this queue in
    /// COMMON before subsequent calls. No CPU fence wait occurs in steady state.
    pub unsafe fn compose(
        &mut self,
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        copy: impl FnOnce(&ID3D12GraphicsCommandList, &[NativeImage]),
        send: impl FnOnce(&ID3D12GraphicsCommandList, &ID3D12Fence, u64) -> windows::core::Result<()>,
    ) -> Result<ID3D12Resource> {
        let done = self.submitted.checked_add(2).ok_or("timeline exhausted")?;
        let ready = done - 1;
        // SAFETY: the caller serializes access and upholds queue/lifetime rules.
        unsafe {
            let finished = self.fence.GetCompletedValue();
            if finished == u64::MAX {
                return Err("D3D12 device lost".into());
            }
            for old in &mut self.uploads {
                if old.ready <= finished {
                    old.packet.take();
                    old.albedo.take();
                }
            }
            let slot = if let Some(slot) = self.uploads.iter_mut().find(|x| x.ready <= finished) {
                slot.allocator.Reset().map_err(err)?;
                slot.list.Reset(&slot.allocator, None).map_err(err)?;
                slot
            } else {
                if self.uploads.len() >= 12 {
                    return Err("composition queue is over 12 frames behind".into());
                }
                let allocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .map_err(err)?;
                let list = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .map_err(err)?;
                self.uploads.push(Upload {
                    allocator,
                    list,
                    ready: 0,
                    packet: None,
                    albedo: None,
                });
                self.uploads.last_mut().unwrap()
            };
            // COPY_DEST writes do not decay to COMMON on ordinary textures.
            let transitions = |before, after| {
                self.inputs
                    .iter()
                    .map(|plane| D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            Transition: std::mem::ManuallyDrop::new(
                                D3D12_RESOURCE_TRANSITION_BARRIER {
                                    pResource: std::mem::transmute_copy(&plane.texture),
                                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                    StateBefore: before,
                                    StateAfter: after,
                                },
                            ),
                        },
                    })
                    .collect::<Vec<_>>()
            };
            slot.list.ResourceBarrier(&transitions(
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            ));
            copy(&slot.list, &self.inputs[..self.plane_count]);
            slot.packet = self.pending.take();
            slot.albedo = self.albedo.take();
            if let Some(map) = &slot.albedo {
                self.inputs[self.plane_count].upload(&slot.list, map)?;
            }
            if let Some(buf) = &slot.packet {
                self.inputs[self.plane_count + 1].upload(&slot.list, buf)?;
            }
            slot.list.ResourceBarrier(&transitions(
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            ));
            slot.list.Close().map_err(err)?;
            send(&slot.list, &self.fence, ready).map_err(err)?;
            slot.ready = ready;
            let timeline = |value| VkSemaphoreSubmitInfo {
                sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
                pNext: null(),
                semaphore: self.sync,
                value,
                stageMask: ALL,
                deviceIndex: 0,
            };
            let (wait, signal) = (timeline(ready), timeline(done));
            let cmd = VkCommandBufferSubmitInfo {
                sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
                pNext: null(),
                commandBuffer: if slot.albedo.is_some() {
                    self.material_cmd
                } else if slot.packet.is_some() {
                    self.world_cmd
                } else {
                    self.cmd
                },
                deviceMask: 1,
            };
            let submit = VkSubmitInfo2 {
                sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
                pNext: null(),
                flags: 0,
                waitSemaphoreInfoCount: 1,
                pWaitSemaphoreInfos: &wait,
                commandBufferInfoCount: 1,
                pCommandBufferInfos: &cmd,
                signalSemaphoreInfoCount: 1,
                pSignalSemaphoreInfos: &signal,
            };
            let _queue = super::context::SUBMIT
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            check(
                "vkQueueSubmit2(PengVIn composition)",
                (self.ctx.dev.queue_submit2)(self.ctx.queue, 1, &submit, 0),
            )?;
            self.submitted = done;
            queue.Wait(&self.fence, done).map_err(err)?;
        }
        Ok(self.output.texture.clone())
    }
}
impl NativeImage {
    // SAFETY: the caller must transition the image to COPY_DEST and keep
    // the buffer alive until the direct queue has signalled the upload.
    unsafe fn upload(&self, list: &ID3D12GraphicsCommandList, buf: &ID3D12Resource) -> Result<()> {
        let Surface {
            width,
            height,
            dxgi_format,
        } = self.desc;
        let bytes = match dxgi_format {
            3 => 16,
            28 => 4,
            _ => return Err("unexpected world format".into()),
        };
        let pitch = (width * bytes).next_multiple_of(256);
        let desc = unsafe { buf.GetDesc() };
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
            || desc.Width < u64::from(pitch) * u64::from(height)
        {
            return Err("invalid world upload".into());
        }
        unsafe {
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buf),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT(dxgi_format as i32),
                            Width: width,
                            Height: height,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
        Ok(())
    }
    pub fn texture(&self) -> &ID3D12Resource {
        &self.texture
    }
}
impl Drop for Presenter {
    fn drop(&mut self) {
        // SAFETY: only on teardown or resolution changes. Output copies retain
        // their own D3D12 COM references until their command lists retire.
        unsafe {
            let dev = &self.ctx.dev;
            if self.submitted != 0 {
                let _queue = super::context::SUBMIT
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                (dev.queue_wait_idle)(self.ctx.queue);
            }
            if let Some(ready) = self.uploads.iter().map(|u| u.ready).max()
                && self.fence.GetCompletedValue() < ready
            {
                let _ = self.fence.SetEventOnCompletion(ready, HANDLE::default());
            }
            (dev.destroy_command_pool)(self.ctx.device, self.pool, null());
            (dev.destroy_semaphore)(self.ctx.device, self.sync, null());
        }
    }
}
