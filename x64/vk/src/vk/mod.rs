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
#[path = "d3d12x/table.rs"]
#[allow(dead_code)]
mod indexed_table;
#[cfg(windows)]
#[path = "d3d12x/buffer.rs"]
mod draw_buffer;
#[cfg(windows)]
#[path = "d3d12x/sampler.rs"]
mod draw_sampler;
#[cfg(windows)]
pub use draw_sampler::world_mip_bias;
#[cfg_attr(windows,allow(dead_code))]
pub mod descriptors;
pub mod ffi;
#[cfg_attr(windows, allow(dead_code))]
mod formats;
pub(crate) mod ftz_probe;
mod sparse_image;
pub mod texture_heap;


use std::fmt;

pub use ffi::VkResult;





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

