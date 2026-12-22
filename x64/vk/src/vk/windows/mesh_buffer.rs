//! One-shot D3D12 to Vulkan handoff for large mesh SRVs. The first part of
//! the buffer holds small, relocated shader arguments uploaded by Vulkan.
//! The second part holds geometry copied by the original D3D12 command list.
//! The host submits this buffer for replay only after that list retires.
use super::*;
use std::mem::zeroed;

const PREFIX: u64 = 4 * 1024 * 1024;
const LIMIT: u64 = 256 * 1024 * 1024;
const ALIGN: u64 = 256;
// A table consumes one shader register but can name many resources.
// Do not increase the number of push constants or the VRAM budget.
pub const MAX_MESH_INPUTS: usize = 64;

struct Range {
    slot: usize,
    offset: u64,
    len: u32,
}
fn ranges(sources: &[(usize, u64)]) -> Result<(Vec<Range>, u64)> {
    let mut cursor = PREFIX;
    let mut ranges = Vec::<Range>::new();
    if sources.is_empty() || sources.len() > MAX_MESH_INPUTS {
        return Err("mesh buffer count".into());
    }
    for &(slot, n) in sources {
        if n == 0 || n > LIMIT || slot >= MAX_MESH_INPUTS || ranges.iter().any(|r| r.slot == slot) {
            return Err("invalid mesh range".into());
        }
        ranges.push(Range {
            slot,
            offset: cursor,
            len: n as u32,
        });
        cursor = (cursor + n).next_multiple_of(ALIGN);
        if cursor > PREFIX + LIMIT {
            return Err("mesh buffer too large".into());
        }
    }
    Ok((ranges, cursor.next_multiple_of(65536)))
}

pub struct MeshBuffer {
    ctx: &'static VkContext,
    resource: ID3D12Resource,
    buffer: VkBuffer,
    memory: VkDeviceMemory,
    address: u64,
    size: u64,
    ranges: Vec<Range>,
}
// SAFETY: the context is process-lifetime. Only one owner moves from the
// recording thread to the retirement queue, then to the presentation thread.
unsafe impl Send for MeshBuffer {}
impl Drop for MeshBuffer {
    fn drop(&mut self) {
        // SAFETY: partial imports use zero handles. The only Vulkan user is a
        // synchronous submission. D3D12 separately pins its own reference.
        unsafe {
            let dev = &self.ctx.dev;
            if self.buffer != 0 {
                (dev.destroy_buffer)(self.ctx.device, self.buffer, null());
            }
            if self.memory != 0 {
                (dev.free_memory)(self.ctx.device, self.memory, null());
            }
        }
    }
}
impl MeshBuffer {
    pub fn new(device: &ID3D12Device, sources: &[(usize, u64)]) -> Result<Self> {
        let (ranges, size) = ranges(sources)?;
        let ctx = context(device)?;
        let dev = &ctx.dev;
        // SAFETY: one dedicated committed allocation on the same adapter. All
        // create-info chains and the owned Win32 handle stay live until bind.
        unsafe {
            let mut resource: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_SHARED,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: size,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut resource,
                )
                .map_err(err)?;
            let mut this = Self {
                ctx,
                resource: resource.ok_or("shared mesh buffer")?,
                buffer: 0,
                memory: 0,
                address: 0,
                size,
                ranges,
            };
            let handle = OwnedHandle(
                device
                    .CreateSharedHandle(&this.resource, None, GENERIC_ALL.0, PCWSTR::null())
                    .map_err(err)?,
            );
            let ext = VkExternalMemoryBufferCreateInfo {
                sType: VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO,
                pNext: null(),
                handleTypes: RESOURCE,
            };
            let info = VkBufferCreateInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                pNext: (&raw const ext).cast(),
                size,
                usage: VK_BUFFER_USAGE_TRANSFER_DST_BIT
                    | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
                    | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT,
                ..zeroed()
            };
            check(
                "vkCreateBuffer(shared mesh)",
                (dev.create_buffer)(ctx.device, &info, null(), &mut this.buffer),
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
                "vkGetMemoryWin32HandlePropertiesKHR(mesh)",
                get(ctx.device, RESOURCE, handle.0, &mut props),
            )?;
            let mut req = VkMemoryRequirements::default();
            (dev.get_buffer_memory_requirements)(ctx.device, this.buffer, &mut req);
            if req.size > size {
                return Err("incompatible external buffer size".into());
            }
            let kind = ctx
                .find_memory_type(
                    req.memoryTypeBits & props.bits,
                    VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                    0,
                )
                .ok_or("no shared local buffer memory")?;
            let flags = VkMemoryAllocateFlagsInfo {
                sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO,
                pNext: null(),
                flags: VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT,
                deviceMask: 0,
            };
            let dedicated = Dedicated {
                kind: 1_000_127_001,
                next: (&raw const flags).cast(),
                image: 0,
                buffer: this.buffer,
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
                "vkAllocateMemory(shared mesh)",
                (dev.allocate_memory)(ctx.device, &alloc, null(), &mut this.memory),
            )?;
            check(
                "vkBindBufferMemory(shared mesh)",
                (dev.bind_buffer_memory)(ctx.device, this.buffer, this.memory, 0),
            )?;
            let info = VkBufferDeviceAddressInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
                pNext: null(),
                buffer: this.buffer,
            };
            this.address = (dev.get_buffer_device_address)(ctx.device, &info);
            if this.address == 0 {
                return Err("no shared mesh address".into());
            }
            Ok(this)
        }
    }
    pub fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }
    pub fn region(&self, slot: usize) -> Option<(u64, u32)> {
        self.ranges
            .iter()
            .find(|r| r.slot == slot)
            .map(|r| (r.offset, r.len))
    }
    pub fn geometry_bytes(&self) -> u64 {
        self.ranges.iter().map(|r| u64::from(r.len)).sum()
    }
    pub(in crate::vk) fn limits(&self, ctx: &VkContext, n: usize) -> Option<(u64, u64)> {
        (std::ptr::eq(ctx, self.ctx) && n > 0 && n as u64 <= PREFIX && n % 4 == 0)
            .then_some((self.address, self.size))
    }
    pub(in crate::vk) unsafe fn acquire(
        &self,
        cmd: VkCommandBuffer,
        upload: VkBuffer,
        offset: u64,
        n: u64,
    ) {
        let dev = &self.ctx.dev;
        let wait = |b: VkBufferMemoryBarrier2| {
            // SAFETY: consumed immediately by this command on the owning queue.
            unsafe {
                let dep = VkDependencyInfo {
                    sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                    bufferMemoryBarrierCount: 1,
                    pBufferMemoryBarriers: &b,
                    ..zeroed()
                };
                (dev.cmd_pipeline_barrier2)(cmd, &dep);
            }
        };
        // SAFETY: producer has retired and returned to COMMON. This buffer
        // is never sent back to D3D12. Only the reserved prefix is overwritten.
        unsafe {
            wait(VkBufferMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2,
                srcQueueFamilyIndex: EXTERNAL,
                dstQueueFamilyIndex: self.ctx.family,
                buffer: self.buffer,
                size: self.size,
                dstStageMask: ALL,
                dstAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT | VK_ACCESS_2_SHADER_READ_BIT,
                ..zeroed()
            });
            let region = VkBufferCopy {
                srcOffset: offset,
                dstOffset: 0,
                size: n,
            };
            (dev.cmd_copy_buffer)(cmd, upload, self.buffer, 1, &region);
            wait(VkBufferMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2,
                srcQueueFamilyIndex: self.ctx.family,
                dstQueueFamilyIndex: self.ctx.family,
                buffer: self.buffer,
                size: n,
                srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                dstStageMask: ALL,
                dstAccessMask: VK_ACCESS_2_SHADER_READ_BIT,
                ..zeroed()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mesh_regions_are_disjoint_bounded_and_aligned() {
        let (r, n) = ranges(&[(2, 42991392), (7, 182452224)]).unwrap();
        assert_eq!(r[0].offset, PREFIX);
        assert!(r[1].offset >= PREFIX + 42991392);
        assert_eq!(r[1].offset % 256, 0);
        assert!(n >= r[1].offset + 182452224);
        assert_eq!(n % 65536, 0);
        assert!(ranges(&[(31, 16)]).is_ok());
        let all: Vec<_> = (0..MAX_MESH_INPUTS).map(|i| (i, 256)).collect();
        assert_eq!(ranges(&all).unwrap().0.len(), MAX_MESH_INPUTS);
        for invalid in [
            &[(0, 0)][..],
            &[(MAX_MESH_INPUTS, 16)],
            &[(4, LIMIT), (5, 1)],
            &[(1, 16), (1, 8)],
            &[(1, u64::MAX)],
            &[],
        ] {
            assert!(ranges(invalid).is_err());
        }
    }
}
