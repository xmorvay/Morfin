#[cfg(windows)]
#[path = "windows/residency.rs"]
mod residency;
#[cfg(windows)]
#[path = "windows/translated.rs"]
mod translated;
#[cfg(windows)]
#[path = "windows/context.rs"]
pub mod context;
#[cfg(windows)]
pub use context::VkContext;
#[cfg(windows)]
pub mod win_surface;
pub mod policy;

#[cfg(not(windows))]
pub mod anti_lag;
mod changes;
mod barriers;
#[cfg_attr(windows, allow(dead_code))]
pub mod arena;
#[cfg_attr(windows, allow(dead_code))]
pub mod compose;
#[cfg(windows)]
#[path = "windows/interop.rs"]
pub mod interop;
#[cfg(windows)]
#[path = "windows/composition_test.rs"]
pub mod composition_test;
#[cfg(windows)]
#[path = "windows/world.rs"]
pub mod world;
#[cfg(windows)]
#[path = "windows/world_pipeline.rs"]
pub mod world_pipeline;
#[cfg(windows)]
#[path = "../../../pengvin-gpu/src/d3d12x/descriptors/indexed/table.rs"]
#[allow(dead_code)]
mod indexed_table;
#[cfg(windows)]
#[path = "../../../pengvin-gpu/src/d3d12x/descriptors/buffer.rs"]
mod draw_buffer;
#[cfg(windows)]
#[path = "../../../pengvin-gpu/src/d3d12x/descriptors/sampler.rs"]
mod draw_sampler;
#[cfg(windows)]
pub use draw_sampler::world_mip_bias;
#[cfg(not(windows))]
pub mod context;
#[cfg_attr(windows,allow(dead_code))]
pub mod descriptors;
#[cfg(not(windows))]
pub mod dlssg;
#[cfg(not(windows))]
pub mod directory;
#[cfg(not(windows))]
pub mod feed;
pub mod ffi;
#[cfg_attr(windows, allow(dead_code))]
mod formats;
#[cfg(not(windows))]
pub mod frame_pacer;
#[cfg(not(windows))]
pub mod framegen;
pub(crate) mod ftz_probe;
#[cfg(not(windows))]
pub mod harness;
#[cfg(not(windows))]
pub mod hdr_surface;
#[cfg(not(windows))]
pub mod hdr_settings;
#[cfg(not(windows))]
pub mod host;
#[cfg(not(windows))]
pub mod image;
#[cfg(not(windows))]
mod layout;
#[cfg(not(windows))]
pub mod memory;
#[cfg(not(windows))]
pub mod probe;
#[cfg(not(windows))]
pub mod provider;
mod sparse_image;
#[cfg(not(windows))]
pub mod retile;
#[cfg(not(windows))]
pub(crate) mod shown;
#[cfg(not(windows))]
mod smem_shadow;
#[cfg(not(windows))]
pub mod swapchain;
pub mod texture_heap;

#[cfg(test)]
#[cfg(not(windows))]
mod instructions;
#[cfg(test)]
#[cfg(not(windows))]
mod merged;
#[cfg(test)]
#[cfg(not(windows))]
mod ngx;
#[cfg(test)]
#[cfg(not(windows))]
mod native_mix_tests;
#[cfg(test)]
#[cfg(not(windows))]
mod tests;

use std::fmt;

#[cfg(not(windows))]
pub use context::{VkBufferAlloc, VkContext, VkExtensions, VkQueueHandle};
#[cfg(not(windows))]
pub use descriptors::{DescriptorExtractor, SamplerDesc};
pub use ffi::VkResult;
#[cfg(not(windows))]
pub use hdr_settings::{HdrSettings, settings as hdr_settings};
#[cfg(not(windows))]
pub use hdr_surface::probe_hdr10_surface;
#[cfg(not(windows))]
pub use image::{
    FormatInfo, FormatSupport, NativeImage, NativeImageDesc, SharedMemoryHeap, dxgi_format_info,
    dxgi_format_info_for, dxgi_to_vk_format, dxgi_to_vk_format_for,
};
#[cfg(not(windows))]
pub use retile::{
    ElementSize, GpuRetiler, RetileDim, RetileParams, cmd_transition_image, extract_flips_table,
    generate_retile_spirv,
};
#[cfg(not(windows))]
pub use compose::{Composer, Plane};
#[cfg(not(windows))]
pub use swapchain::SwapchainPresenter;

#[cfg(not(windows))]
use std::sync::OnceLock;

#[cfg(not(windows))]
static PHYSICAL_DEVICE: OnceLock<fn(u32, u32, &str)> = OnceLock::new();

/// Reports the physical device the backend opens, for the benchmark to name the card the title ran on.
#[cfg(not(windows))]
pub fn on_physical_device_selected(report: fn(u32, u32, &str)) {
    let _ = PHYSICAL_DEVICE.set(report);
}

#[cfg(not(windows))]
pub(crate) fn report_physical_device(vendor: u32, device: u32, name: &str) {
    if let Some(report) = PHYSICAL_DEVICE.get() {
        report(vendor, device, name);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VkError {
    Loader(String),
    Vulkan(&'static str, VkResult),
    Unsupported(String),
    InvalidArgument(String),
}

impl VkError {
    #[inline]
    pub fn check(op: &'static str, result: VkResult) -> Result<(), Self> {
        if result == ffi::VK_SUCCESS {
            Ok(())
        } else {
            Err(Self::Vulkan(op, result))
        }
    }
}

impl fmt::Display for VkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loader(msg) => write!(f, "Vulkan loader error: {msg}"),
            Self::Vulkan(op, code) => write!(f, "{op} failed with VkResult({code})"),
            Self::Unsupported(msg) => write!(f, "Vulkan unsupported: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "Vulkan invalid argument: {msg}"),
        }
    }
}

impl std::error::Error for VkError {}

#[cfg(not(windows))]
impl VkContext {
    #[inline]
    pub fn sampled_image_tsharp(
        &self,
        view: ffi::VkImageView,
        layout: ffi::VkImageLayout,
    ) -> [u32; 8] {
        self.descriptors().sampled_image_tsharp(view, layout)
    }

    #[inline]
    pub fn storage_image_tsharp(
        &self,
        view: ffi::VkImageView,
        layout: ffi::VkImageLayout,
    ) -> [u32; 8] {
        self.descriptors().storage_image_tsharp(view, layout)
    }

    #[inline]
    pub fn texel_buffer_tsharp(
        &self,
        va: u64,
        size: u64,
        format: ffi::VkFormat,
        is_storage: bool,
    ) -> [u32; 8] {
        self.descriptors()
            .texel_buffer_tsharp(va, size, format, is_storage)
    }

    #[inline]
    pub fn sampler_ssharp(&self, info: &SamplerDesc) -> Result<(ffi::VkSampler, [u32; 4]), VkError> {
        self.descriptors().sampler_ssharp(info)
    }
}
