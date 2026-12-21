//! Win32 surface and synchronized transfer presenter for the Windows bootstrap.
use super::{
    VkContext, VkError,
    context::{Result, unsupported},
    ffi::*,
};
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HINSTANCE, HWND, RECT},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};
use windows_sys::core::w;

#[repr(C)]
struct Win32SurfaceInfo {
    s_type: u32,
    next: *const c_void,
    flags: u32,
    hinstance: HINSTANCE,
    hwnd: HWND,
}

type CreateSurface = unsafe extern "system" fn(
    VkInstance,
    *const Win32SurfaceInfo,
    *const c_void,
    *mut VkSurfaceKHR,
) -> VkResult;
pub(super) struct Window {
    hwnd: HWND,
    module: HINSTANCE,
}

impl Window {
    pub fn new(visible: bool) -> Result<Self> {
        // SAFETY: STATIC is a system class. This thread owns and pumps the window.
        unsafe {
            let module = GetModuleHandleW(null());
            let style =
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | if visible { WS_VISIBLE } else { 0 };
            let mut bounds = RECT {
                left: 0,
                top: 0,
                right: 960,
                bottom: 580,
            };
            if AdjustWindowRect(&mut bounds, style, 0) == 0 {
                return Err(VkError::Loader(std::io::Error::last_os_error().to_string()));
            }
            let hwnd = CreateWindowExW(
                0,
                w!("STATIC"),
                w!("Morfin · Windows Vulkan"),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                null_mut(),
                null_mut(),
                module,
                null(),
            );
            if hwnd.is_null() {
                return Err(VkError::Loader(std::io::Error::last_os_error().to_string()));
            }
            // Resource 1 belongs to the executable. The system owns the shared icon.
            let icon = LoadIconW(module, std::ptr::without_provenance(1));
            if !icon.is_null() {
                SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon as isize);
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon as isize);
            }
            Ok(Self { hwnd, module })
        }
    }
    pub fn surface(&self, lib: &VulkanLibrary, instance: VkInstance) -> Result<VkSurfaceKHR> {
        let info = Win32SurfaceInfo {
            s_type: 1_000_009_000,
            next: null(),
            flags: 0,
            hinstance: self.module,
            hwnd: self.hwnd,
        };
        let mut surface = 0;
        // SAFETY: the function belongs to this instance, both native handles are live.
        unsafe {
            let create: CreateSurface = lib
                .load_instance_fn(instance, c"vkCreateWin32SurfaceKHR")
                .ok_or_else(|| unsupported("VK_KHR_win32_surface"))?;
            VkError::check(
                "vkCreateWin32SurfaceKHR",
                create(instance, &info, null(), &mut surface),
            )?;
        }
        Ok(surface)
    }
    fn pump(&self, events: &mut Vec<Input>) -> bool {
        // SAFETY: called by the owning thread only. Defer close until the surface has been released.
        unsafe {
            let mut msg = std::mem::zeroed();
            while PeekMessageW(&mut msg, self.hwnd, 0, 0, PM_REMOVE) != 0 {
                match msg.message {
                    WM_CLOSE | WM_QUIT => return false,
                    WM_KEYDOWN => {
                        if msg.lParam & (1 << 30) == 0 || matches!(msg.wParam, 37..=40) {
                            events.push(Input::Key(msg.wParam as u32));
                        }
                        continue;
                    }
                    WM_LBUTTONDOWN => {
                        events.push(Input::Click(
                            msg.lParam as i16 as i32,
                            (msg.lParam >> 16) as i16 as i32,
                        ));
                        continue;
                    }
                    _ => {}
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            IsWindow(self.hwnd) != 0
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the window is thread-local and always destroyed after its surface.
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Input {
    Key(u32),
    Click(i32, i32),
}
impl VkContext {
    pub fn pump(&self, events: &mut Vec<Input>) -> bool {
        self.inst.window.as_ref().is_some_and(|window| window.pump(events))
    }
}

/// A fixed-size Win32 presenter. Recreation on resize is left to the caller.
/// Acquisitions and transfers complete on the host before we submit a present.
pub struct Presenter<'a> {
    ctx: &'a VkContext,
    chain: VkSwapchainKHR,
    images: Vec<VkImage>,
    size: VkExtent2D,
    destroy: PFN_vkDestroySwapchainKHR,
    acquire: PFN_vkAcquireNextImageKHR,
    present: PFN_vkQueuePresentKHR,
}

impl Drop for Presenter<'_> {
    fn drop(&mut self) {
        // SAFETY: the presentation queue must release its images before the swapchain goes away.
        unsafe {
            (self.ctx.dev.queue_wait_idle)(self.ctx.queue);
            (self.destroy)(self.ctx.device, self.chain, null());
        }
    }
}

impl<'a> Presenter<'a> {
    pub fn new(ctx: &'a VkContext) -> Result<Self> {
        let inst = &ctx.inst;
        let f = &inst.fns;
        let dev = &ctx.dev;
        let missing = || unsupported("VK_KHR_swapchain");
        let capabilities = f
            .get_physical_device_surface_capabilities_khr
            .ok_or_else(missing)?;
        let formats = f
            .get_physical_device_surface_formats_khr
            .ok_or_else(missing)?;
        let create = dev.create_swapchain_khr.ok_or_else(missing)?;
        let destroy = dev.destroy_swapchain_khr.ok_or_else(missing)?;
        let get_images = dev.get_swapchain_images_khr.ok_or_else(missing)?;
        let acquire = dev.acquire_next_image_khr.ok_or_else(missing)?;
        let present = dev.queue_present_khr.ok_or_else(missing)?;
        let mut caps = VkSurfaceCapabilitiesKHR::default();
        // SAFETY: this surface belongs to ctx. Queries fill only the declared lengths.
        unsafe {
            VkError::check(
                "vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
                capabilities(ctx.physical, inst.surface, &mut caps),
            )?;
            let mut count = 0;
            VkError::check(
                "vkGetPhysicalDeviceSurfaceFormatsKHR",
                formats(ctx.physical, inst.surface, &mut count, null_mut()),
            )?;
            let mut choices = vec![VkSurfaceFormatKHR::default(); count as usize];
            VkError::check(
                "vkGetPhysicalDeviceSurfaceFormatsKHR",
                formats(ctx.physical, inst.surface, &mut count, choices.as_mut_ptr()),
            )?;
            let format = choices
                .iter()
                .find(|c| {
                    matches!(c.format, VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_B8G8R8A8_SRGB)
                        && c.colorSpace == VK_COLOR_SPACE_SRGB_NONLINEAR_KHR
                })
                .ok_or_else(|| unsupported("BGRA8 surface"))?;
            let size = caps.currentExtent;
            if size.width == 0
                || size.height == 0
                || size.width > 16384
                || size.height > 16384
                || caps.supportedUsageFlags & VK_IMAGE_USAGE_TRANSFER_DST_BIT == 0
                || caps.supportedCompositeAlpha & VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR == 0
            {
                return Err(unsupported("Win32 surface size, transfer or alpha mode"));
            }
            let mut n = caps.minImageCount.max(2);
            if caps.maxImageCount > 0 {
                n = n.min(caps.maxImageCount);
            }
            let info = VkSwapchainCreateInfoKHR {
                sType: VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                surface: inst.surface,
                minImageCount: n,
                imageFormat: format.format,
                imageColorSpace: format.colorSpace,
                imageExtent: size,
                imageArrayLayers: 1,
                imageUsage: VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                imageSharingMode: VK_SHARING_MODE_EXCLUSIVE,
                preTransform: caps.currentTransform,
                compositeAlpha: VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
                presentMode: VK_PRESENT_MODE_FIFO_KHR,
                clipped: 1,
                ..std::mem::zeroed()
            };
            let mut chain = 0;
            VkError::check(
                "vkCreateSwapchainKHR",
                create(ctx.device, &info, null(), &mut chain),
            )?;
            let mut out = Self {
                ctx,
                chain,
                size,
                destroy,
                acquire,
                present,
                images: Vec::new(),
            };
            let mut n = 0;
            VkError::check(
                "vkGetSwapchainImagesKHR",
                get_images(ctx.device, chain, &mut n, null_mut()),
            )?;
            out.images.resize(n as usize, 0);
            VkError::check(
                "vkGetSwapchainImagesKHR",
                get_images(ctx.device, chain, &mut n, out.images.as_mut_ptr()),
            )?;
            Ok(out)
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.size.width, self.size.height)
    }

    pub fn show_bgra(&mut self, pixels: &[u8]) -> Result<()> {
        let (width, height) = self.size();
        if pixels.len() != width as usize * height as usize * 4 {
            return Err(VkError::InvalidArgument(
                "expected tightly packed BGRA8".into(),
            ));
        }
        let ctx = self.ctx;
        let staging = ctx.create_shared_buffer(
            pixels.len() as u64,
            VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )?;
        let result = (|| {
            // SAFETY: a coherent buffer of exactly the supplied length is mapped until the queue is idle.
            unsafe {
                std::ptr::copy_nonoverlapping(pixels.as_ptr(), staging.mapped, pixels.len());
            }
            let mut index = 0;
            // SAFETY: the acquisition fence is fresh and not reused. A successful acquisition is
            // waited to completion before writing to its image.
            unsafe {
                let ci = VkFenceCreateInfo {
                    sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
                    pNext: null(),
                    flags: 0,
                };
                let mut fence = 0;
                VkError::check(
                    "vkCreateFence",
                    (ctx.dev.create_fence)(ctx.device, &ci, null(), &mut fence),
                )?;
                let res =
                    (self.acquire)(ctx.device, self.chain, 2_000_000_000, 0, fence, &mut index);
                let waited = if matches!(res, VK_SUCCESS | VK_SUBOPTIMAL_KHR) {
                    VkError::check(
                        "vkWaitForFences",
                        (ctx.dev.wait_for_fences)(ctx.device, 1, &fence, 1, u64::MAX),
                    )
                } else {
                    Err(VkError::Vulkan("vkAcquireNextImageKHR", res))
                };
                (ctx.dev.destroy_fence)(ctx.device, fence, null());
                waited?;
            }
            let image = *self
                .images
                .get(index as usize)
                .ok_or_else(|| unsupported("swapchain image index"))?;
            ctx.submit_one_shot(ctx.queue, |cmd| {
                let barrier =
                    |old, new, src: (VkFlags64, VkFlags64), dst: (VkFlags64, VkFlags64)| {
                        super::barriers::cmd_transition_image(
                            ctx,
                            cmd,
                            image,
                            VK_IMAGE_ASPECT_COLOR_BIT,
                            old,
                            new,
                            src.0,
                            src.1,
                            dst.0,
                            dst.1,
                        );
                    };
                barrier(
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    (VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT, 0),
                    (VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT),
                );
                let region = VkBufferImageCopy2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                    pNext: std::ptr::null(),
                    bufferOffset: 0,
                    bufferRowLength: 0,
                    bufferImageHeight: 0,
                    imageSubresource: VkImageSubresourceLayers {
                        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                        mipLevel: 0,
                        baseArrayLayer: 0,
                        layerCount: 1,
                    },
                    imageOffset: VkOffset3D::default(),
                    imageExtent: VkExtent3D {
                        width,
                        height,
                        depth: 1,
                    },
                };
                let copy = VkCopyBufferToImageInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                    pNext: std::ptr::null(),
                    srcBuffer: staging.buffer,
                    dstImage: image,
                    dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    regionCount: 1,
                    pRegions: &region,
                };
                // SAFETY: as above.
                unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy) };
                barrier(
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                    (VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT),
                    (0, 0),
                );

                Ok(())
            })?;
            // SAFETY: the copy and final image barrier have already completed on this queue.
            unsafe {
                let info = VkPresentInfoKHR {
                    sType: VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                    swapchainCount: 1,
                    pSwapchains: &self.chain,
                    pImageIndices: &index,
                    ..std::mem::zeroed()
                };
                let code = (self.present)(ctx.queue, &info);
                if code == VK_SUBOPTIMAL_KHR {
                    Ok(())
                } else {
                    VkError::check("vkQueuePresentKHR", code)
                }
            }
        })();
        ctx.destroy_buffer_alloc(staging);
        result
    }
}
