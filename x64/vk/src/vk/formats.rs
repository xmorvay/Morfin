//! DXGI resource and view formats shared by the two Vulkan hosts.
use super::ffi::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatInfo {
    pub dxgi_format: u32,
    pub vk_format: VkFormat,
    pub element_bytes: u32,
    pub block_dim: u32,
    pub is_compressed: bool,
    pub is_srgb: bool,
    pub has_depth: bool,
    pub has_stencil: bool,
    pub storage_view_format: VkFormat,
}

impl FormatInfo {
    pub fn aspect_mask(&self) -> VkFlags {
        let mut mask = 0;
        if self.has_depth {
            mask |= VK_IMAGE_ASPECT_DEPTH_BIT;
        }
        if self.has_stencil {
            mask |= VK_IMAGE_ASPECT_STENCIL_BIT;
        }
        if mask == 0 {
            VK_IMAGE_ASPECT_COLOR_BIT
        } else {
            mask
        }
    }

    pub fn is_depth_stencil(&self) -> bool {
        self.has_depth || self.has_stencil
    }
}

pub const fn raw_uint_storage_format(element_bytes: u32) -> VkFormat {
    match element_bytes {
        1 => VK_FORMAT_R8_UINT,
        2 => VK_FORMAT_R16_UINT,
        4 => VK_FORMAT_R32_UINT,
        8 => VK_FORMAT_R32G32_UINT,
        16 => VK_FORMAT_R32G32B32A32_UINT,
        _ => VK_FORMAT_UNDEFINED,
    }
}

pub const D16_S8_REQUIRED_FEATURES: VkFlags =
    VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatSupport {
    pub d16_unorm_s8_uint: bool,
    /// The card renders to the shared-exponent format; GFX10.1 only samples it.
    pub e5b9g9r9_color: bool,
}

impl Default for FormatSupport {
    fn default() -> Self {
        Self { d16_unorm_s8_uint: true, e5b9g9r9_color: true }
    }
}

impl FormatSupport {
    pub const fn from_features(d16_s8_optimal_features: VkFlags) -> Self {
        Self {
            d16_unorm_s8_uint: (d16_s8_optimal_features & D16_S8_REQUIRED_FEATURES)
                == D16_S8_REQUIRED_FEATURES,
            e5b9g9r9_color: true,
        }
    }

    pub const fn with_e5b9g9r9(self, optimal_features: VkFlags) -> Self {
        const NEEDED: VkFlags = VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;
        Self { e5b9g9r9_color: optimal_features & NEEDED == NEEDED, ..self }
    }

    pub fn probe(inst: &VkInstanceFns, physical_device: VkPhysicalDevice, rdna1: bool) -> Self {
        let optimal = |format| {
            let mut props = VkFormatProperties::default();
            unsafe { (inst.get_physical_device_format_properties)(physical_device, format, &mut props) };
            props.optimalTilingFeatures
        };
        let support = Self::from_features(optimal(VK_FORMAT_D16_UNORM_S8_UINT));
        if rdna1 { support.with_e5b9g9r9(optimal(VK_FORMAT_E5B9G9R9_UFLOAT_PACK32)) } else { support }
    }
}

static D16_S8_SUPPORTED: AtomicBool = AtomicBool::new(true);
static E5B9G9R9_COLOR_SUPPORTED: AtomicBool = AtomicBool::new(true);

pub fn format_support() -> FormatSupport {
    FormatSupport {
        d16_unorm_s8_uint: D16_S8_SUPPORTED.load(Ordering::Relaxed),
        e5b9g9r9_color: E5B9G9R9_COLOR_SUPPORTED.load(Ordering::Relaxed),
    }
}

pub fn set_format_support(support: FormatSupport) {
    D16_S8_SUPPORTED.store(support.d16_unorm_s8_uint, Ordering::Relaxed);
    E5B9G9R9_COLOR_SUPPORTED.store(support.e5b9g9r9_color, Ordering::Relaxed);
}

pub fn dxgi_format_info(dxgi: u32) -> Option<FormatInfo> {
    dxgi_format_info_for(dxgi, format_support())
}

pub fn dxgi_format_info_for(dxgi: u32, support: FormatSupport) -> Option<FormatInfo> {
    const fn color(dxgi: u32, vk: VkFormat, bytes: u32, srgb: bool) -> FormatInfo {
        FormatInfo {
            dxgi_format: dxgi,
            vk_format: vk,
            element_bytes: bytes,
            block_dim: 1,
            is_compressed: false,
            is_srgb: srgb,
            has_depth: false,
            has_stencil: false,
            storage_view_format: raw_uint_storage_format(bytes),
        }
    }
    const fn bc(dxgi: u32, vk: VkFormat, block_bytes: u32, srgb: bool) -> FormatInfo {
        FormatInfo {
            dxgi_format: dxgi,
            vk_format: vk,
            element_bytes: block_bytes,
            block_dim: 4,
            is_compressed: true,
            is_srgb: srgb,
            has_depth: false,
            has_stencil: false,
            storage_view_format: raw_uint_storage_format(block_bytes),
        }
    }
    const fn ds(dxgi: u32, vk: VkFormat, bytes: u32, depth: bool, stencil: bool) -> FormatInfo {
        FormatInfo {
            dxgi_format: dxgi,
            vk_format: vk,
            element_bytes: bytes,
            block_dim: 1,
            is_compressed: false,
            is_srgb: false,
            has_depth: depth,
            has_stencil: stencil,
            storage_view_format: VK_FORMAT_UNDEFINED,
        }
    }

    let info = match dxgi {
        1 | 2 => color(dxgi, VK_FORMAT_R32G32B32A32_SFLOAT, 16, false),
        3 => color(dxgi, VK_FORMAT_R32G32B32A32_UINT, 16, false),
        4 => color(dxgi, VK_FORMAT_R32G32B32A32_SINT, 16, false),

        5 | 6 => color(dxgi, VK_FORMAT_R32G32B32_SFLOAT, 12, false),
        7 => color(dxgi, VK_FORMAT_R32G32B32_UINT, 12, false),
        8 => color(dxgi, VK_FORMAT_R32G32B32_SINT, 12, false),

        9 | 10 => color(dxgi, VK_FORMAT_R16G16B16A16_SFLOAT, 8, false),
        11 => color(dxgi, VK_FORMAT_R16G16B16A16_UNORM, 8, false),
        12 => color(dxgi, VK_FORMAT_R16G16B16A16_UINT, 8, false),
        13 => color(dxgi, VK_FORMAT_R16G16B16A16_SNORM, 8, false),
        14 => color(dxgi, VK_FORMAT_R16G16B16A16_SINT, 8, false),
        15 | 16 => color(dxgi, VK_FORMAT_R32G32_SFLOAT, 8, false),
        17 => color(dxgi, VK_FORMAT_R32G32_UINT, 8, false),
        18 => color(dxgi, VK_FORMAT_R32G32_SINT, 8, false),

        19 => color(dxgi, VK_FORMAT_R32G32_UINT, 8, false),
        20..=22 => ds(dxgi, VK_FORMAT_D32_SFLOAT_S8_UINT, 4, true, true),

        23 | 24 => color(dxgi, VK_FORMAT_A2B10G10R10_UNORM_PACK32, 4, false),
        25 => color(dxgi, VK_FORMAT_A2B10G10R10_UINT_PACK32, 4, false),
        26 => color(dxgi, VK_FORMAT_B10G11R11_UFLOAT_PACK32, 4, false),
        27 | 28 => color(dxgi, VK_FORMAT_R8G8B8A8_UNORM, 4, false),
        29 => color(dxgi, VK_FORMAT_R8G8B8A8_SRGB, 4, true),
        30 => color(dxgi, VK_FORMAT_R8G8B8A8_UINT, 4, false),
        31 => color(dxgi, VK_FORMAT_R8G8B8A8_SNORM, 4, false),
        32 => color(dxgi, VK_FORMAT_R8G8B8A8_SINT, 4, false),
        33 | 34 => color(dxgi, VK_FORMAT_R16G16_SFLOAT, 4, false),
        35 => color(dxgi, VK_FORMAT_R16G16_UNORM, 4, false),
        36 => color(dxgi, VK_FORMAT_R16G16_UINT, 4, false),
        37 => color(dxgi, VK_FORMAT_R16G16_SNORM, 4, false),
        38 => color(dxgi, VK_FORMAT_R16G16_SINT, 4, false),
        39 | 41 => color(dxgi, VK_FORMAT_R32_SFLOAT, 4, false),
        40 => ds(dxgi, VK_FORMAT_D32_SFLOAT, 4, true, false),
        42 => color(dxgi, VK_FORMAT_R32_UINT, 4, false),
        43 => color(dxgi, VK_FORMAT_R32_SINT, 4, false),

        44 => color(dxgi, VK_FORMAT_R32_UINT, 4, false),
        45..=47 => ds(dxgi, VK_FORMAT_D32_SFLOAT_S8_UINT, 4, true, true),

        48 | 49 => color(dxgi, VK_FORMAT_R8G8_UNORM, 2, false),
        50 => color(dxgi, VK_FORMAT_R8G8_UINT, 2, false),
        51 => color(dxgi, VK_FORMAT_R8G8_SNORM, 2, false),
        52 => color(dxgi, VK_FORMAT_R8G8_SINT, 2, false),
        53 | 54 => color(dxgi, VK_FORMAT_R16_SFLOAT, 2, false),
        55 => ds(dxgi, VK_FORMAT_D16_UNORM, 2, true, false),
        56 => color(dxgi, VK_FORMAT_R16_UNORM, 2, false),
        57 => color(dxgi, VK_FORMAT_R16_UINT, 2, false),
        58 => color(dxgi, VK_FORMAT_R16_SNORM, 2, false),
        59 => color(dxgi, VK_FORMAT_R16_SINT, 2, false),

        60 | 61 => color(dxgi, VK_FORMAT_R8_UNORM, 1, false),
        65 => FormatInfo {
            storage_view_format: VK_FORMAT_UNDEFINED,
            ..color(dxgi, VK_FORMAT_A8_UNORM_KHR, 1, false)
        },
        62 => color(dxgi, VK_FORMAT_R8_UINT, 1, false),
        63 => color(dxgi, VK_FORMAT_R8_SNORM, 1, false),
        64 => color(dxgi, VK_FORMAT_R8_SINT, 1, false),

        67 => color(dxgi, VK_FORMAT_E5B9G9R9_UFLOAT_PACK32, 4, false),

        70 | 71 => bc(dxgi, VK_FORMAT_BC1_RGBA_UNORM_BLOCK, 8, false),
        72 => bc(dxgi, VK_FORMAT_BC1_RGBA_SRGB_BLOCK, 8, true),
        73 | 74 => bc(dxgi, VK_FORMAT_BC2_UNORM_BLOCK, 16, false),
        75 => bc(dxgi, VK_FORMAT_BC2_SRGB_BLOCK, 16, true),
        76 | 77 => bc(dxgi, VK_FORMAT_BC3_UNORM_BLOCK, 16, false),
        78 => bc(dxgi, VK_FORMAT_BC3_SRGB_BLOCK, 16, true),
        79 | 80 => bc(dxgi, VK_FORMAT_BC4_UNORM_BLOCK, 8, false),
        81 => bc(dxgi, VK_FORMAT_BC4_SNORM_BLOCK, 8, false),
        82 | 83 => bc(dxgi, VK_FORMAT_BC5_UNORM_BLOCK, 16, false),
        84 => bc(dxgi, VK_FORMAT_BC5_SNORM_BLOCK, 16, false),

        85 => color(dxgi, VK_FORMAT_R5G6B5_UNORM_PACK16, 2, false),
        86 => color(dxgi, VK_FORMAT_A1R5G5B5_UNORM_PACK16, 2, false),

        87 | 88 | 90 | 92 => color(dxgi, VK_FORMAT_B8G8R8A8_UNORM, 4, false),
        89 => color(dxgi, VK_FORMAT_A2B10G10R10_UNORM_PACK32, 4, false),
        91 | 93 => color(dxgi, VK_FORMAT_B8G8R8A8_SRGB, 4, true),

        94 | 95 => bc(dxgi, VK_FORMAT_BC6H_UFLOAT_BLOCK, 16, false),
        96 => bc(dxgi, VK_FORMAT_BC6H_SFLOAT_BLOCK, 16, false),
        97 | 98 => bc(dxgi, VK_FORMAT_BC7_UNORM_BLOCK, 16, false),
        99 => bc(dxgi, VK_FORMAT_BC7_SRGB_BLOCK, 16, true),

        115 => color(dxgi, VK_FORMAT_A4R4G4B4_UNORM_PACK16, 2, false),

        116 | 117 => color(dxgi, VK_FORMAT_A2B10G10R10_UNORM_PACK32, 4, false),
        118..=120 => {
            let vk_fmt = if support.d16_unorm_s8_uint {
                VK_FORMAT_D16_UNORM_S8_UINT
            } else {
                VK_FORMAT_D32_SFLOAT_S8_UINT
            };
            ds(dxgi, vk_fmt, 2, true, true)
        }
        189 => color(dxgi, VK_FORMAT_A2B10G10R10_SNORM_PACK32, 4, false),
        190 => color(dxgi, VK_FORMAT_R4G4_UNORM_PACK8, 1, false),
        191 => color(dxgi, VK_FORMAT_R8G8B8A8_UINT, 4, false),

        _ => return None,
    };
    Some(info)
}

pub fn dxgi_to_vk_format(dxgi: u32) -> Option<VkFormat> {
    dxgi_format_info(dxgi).map(|f| f.vk_format)
}

pub fn dxgi_to_vk_format_for(dxgi: u32, support: FormatSupport) -> Option<VkFormat> {
    dxgi_format_info_for(dxgi, support).map(|f| f.vk_format)
}

pub fn depth_family(dxgi: u32) -> Option<u32> {
    match dxgi {
        19..=22 => Some(20),
        39..=41 => Some(40),
        44..=47 => Some(45),
        53..=59 => Some(55),
        118..=120 => Some(118),
        _ => None,
    }
}

pub fn resource_format(dxgi: u32, flags: u32) -> u32 {
    resource_format_for(dxgi, flags, format_support())
}

pub fn resource_format_for(dxgi: u32, flags: u32, support: FormatSupport) -> u32 {
    match (dxgi, depth_family(dxgi)) {
        (67, _) if flags & 0x5 != 0 && !support.e5b9g9r9_color => 26,
        (_, Some(depth)) if flags & 0x2 != 0 => depth,
        (65, _) if flags & 0x1 == 0 => 61,
        _ => dxgi,
    }
}

pub fn rtv_vk_format_for(dxgi: u32, support: FormatSupport) -> Option<VkFormat> {
    let written = if dxgi == 67 && !support.e5b9g9r9_color { 26 } else { dxgi };
    dxgi_to_vk_format_for(written, support)
}
