//! Transfer footprints for the frame path. The host copies into linear
//! buffers. Vulkan owns the tiled images, their views and their lifetimes.
use super::mesh_buffer::MeshBuffer;
use super::*;
use std::mem::zeroed;

pub struct TextureUpload {
    pub(in crate::vk) shape: Surface,
    pub(in crate::vk) dimension: Dimension,
    pub(in crate::vk) layers: u32,
    pub(in crate::vk) levels: u32,
    pub(in crate::vk) format: VkFormat,
    pub(in crate::vk) storage: MeshBuffer,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
}
impl TextureUpload {
    pub fn new(
        device: &ID3D12Device,
        desc: &D3D12_RESOURCE_DESC,
        charge: impl FnOnce(u64) -> bool,
    ) -> Result<Self> {
        let dimension = match desc.Dimension {
            D3D12_RESOURCE_DIMENSION_TEXTURE1D => Dimension::Line,
            D3D12_RESOURCE_DIMENSION_TEXTURE2D => Dimension::Plane,
            D3D12_RESOURCE_DIMENSION_TEXTURE3D => {
                Dimension::Volume(u32::from(desc.DepthOrArraySize))
            }
            _ => return Err("expected texture".into()),
        };
        let layers = if matches!(dimension, Dimension::Volume(_)) {
            1
        } else {
            u32::from(desc.DepthOrArraySize)
        };
        let levels = u32::from(desc.MipLevels);
        let shape = Surface {
            width: desc.Width.try_into().map_err(err)?,
            height: desc.Height,
            dxgi_format: desc.Format.0 as u32,
        };
        if desc.SampleDesc.Count != 1
            || desc.SampleDesc.Quality != 0
            || shape.width == 0
            || shape.height == 0
            || shape.width > 16384
            || shape.height > 16384
            || desc.DepthOrArraySize == 0
        {
            return Err("invalid frame texture dimensions".into());
        }
        let format = sample_format(shape, levels, layers, dimension, false, false)?;
        let count = levels * layers;
        let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
        let mut bytes = 0;
        // SAFETY: single-plane formats validated above, length is layers times mips.
        unsafe {
            device.GetCopyableFootprints(
                desc,
                0,
                count,
                0,
                Some(footprints.as_mut_ptr()),
                None,
                None,
                Some(&mut bytes),
            );
        }
        let size = bytes
            .checked_next_multiple_of(65536)
            .filter(|&v| v > 0 && v <= 128 << 20)
            .ok_or("texture footprint size")?;
        if !charge(size) {
            return Err("texture upload budget".into());
        }
        let storage = MeshBuffer::transfer(device, size)?;
        Ok(Self {
            shape,
            dimension,
            layers,
            levels,
            format,
            storage,
            footprints,
        })
    }
    pub fn resource(&self) -> &ID3D12Resource {
        self.storage.resource()
    }
    pub fn footprint(&self, index: u32) -> Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT> {
        self.footprints.get(index as usize).copied()
    }
    pub(in crate::vk) fn extent(&self) -> VkExtent3D {
        VkExtent3D {
            width: self.shape.width,
            height: self.shape.height,
            depth: if let Dimension::Volume(z) = self.dimension {
                z
            } else {
                1
            },
        }
    }
    pub(in crate::vk) fn regions(&self) -> Result<Vec<VkBufferImageCopy2>> {
        let info = crate::vk::formats::dxgi_format_info(self.shape.dxgi_format)
            .ok_or("unknown frame format")?;
        let extent = self.extent();
        self.footprints
            .iter()
            .enumerate()
            .map(|(i, fp)| {
                let mip = i as u32 % self.levels;
                let layer = i as u32 / self.levels;
                let size = VkExtent3D {
                    width: (extent.width >> mip).max(1),
                    height: (extent.height >> mip).max(1),
                    depth: (extent.depth >> mip).max(1),
                };
                let f = fp.Footprint;
                if f.Width < size.width
                    || f.Height < size.height
                    || f.Depth != size.depth
                    || info.element_bytes == 0
                    || f.RowPitch % info.element_bytes != 0
                    || fp.Offset % u64::from(info.element_bytes) != 0
                {
                    return Err("frame texture pitch".into());
                }
                let row = f.RowPitch / info.element_bytes * info.block_dim;
                if row < size.width {
                    return Err("short row".into());
                }
                Ok(VkBufferImageCopy2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                    bufferOffset: fp.Offset,
                    bufferRowLength: row,
                    bufferImageHeight: 0,
                    imageSubresource: VkImageSubresourceLayers {
                        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                        mipLevel: mip,
                        baseArrayLayer: layer,
                        layerCount: 1,
                    },
                    imageExtent: size,
                    ..unsafe { zeroed() }
                })
            })
            .collect()
    }
}
