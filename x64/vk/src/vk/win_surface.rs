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
        Self::sized(visible, [960, 580])
    }

    fn sized(visible: bool, [width, height]: [i32; 2]) -> Result<Self> {
        // SAFETY: STATIC is a system class. this thread owns and pumps the window.
        unsafe {
            let module = GetModuleHandleW(null());
            let style =
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | if visible { WS_VISIBLE } else { 0 };
            let mut bounds = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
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
            // resource 1 belongs to the executable. the system owns the shared icon.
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
        // SAFETY: called by the owning thread only. defer close until the surface has been released.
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
        self.inst
            .window
            .as_ref()
            .is_some_and(|window| window.pump(events))
    }
}

/// a fixed-size Win32 presenter. recreation on resize is left to the caller.
/// acquisitions and transfers complete on the host before we submit a present.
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
        let _lock = super::context::SUBMIT
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        unsafe {
            (self.ctx.dev.queue_wait_idle)(self.ctx.queue);
            (self.destroy)(self.ctx.device, self.chain, null());
        }
    }
}

impl<'a> Presenter<'a> {
    pub fn new(ctx: &'a VkContext) -> Result<Self> {
        Self::on_surface(ctx, ctx.inst.surface, false)
    }

    fn on_surface(ctx: &'a VkContext, surface: VkSurfaceKHR, srgb: bool) -> Result<Self> {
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
        // SAFETY: this surface belongs to ctx. queries fill only the declared lengths.
        unsafe {
            VkError::check(
                "vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
                capabilities(ctx.physical, surface, &mut caps),
            )?;
            let mut count = 0;
            VkError::check(
                "vkGetPhysicalDeviceSurfaceFormatsKHR",
                formats(ctx.physical, surface, &mut count, null_mut()),
            )?;
            let mut choices = vec![VkSurfaceFormatKHR::default(); count as usize];
            VkError::check(
                "vkGetPhysicalDeviceSurfaceFormatsKHR",
                formats(ctx.physical, surface, &mut count, choices.as_mut_ptr()),
            )?;
            choices.truncate(count as usize);
            if srgb {
                choices.retain(|f| f.format == VK_FORMAT_B8G8R8A8_SRGB);
            }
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
                surface,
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

    fn acquire_image(&self) -> Result<(u32, VkImage)> {
        let ctx = self.ctx;
        let mut index = 0;
        // SAFETY: the acquisition fence is fresh and not reused. a successful acquisition is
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
            let res = (self.acquire)(ctx.device, self.chain, 2_000_000_000, 0, fence, &mut index);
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
        Ok((index, image))
    }

    fn present_image(&self, index: u32) -> Result<()> {
        let ctx = self.ctx;
        let _lock = super::context::SUBMIT
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
            let (index, image) = self.acquire_image()?;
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
            self.present_image(index)
        })();
        ctx.destroy_buffer_alloc(staging);
        result
    }
}

/// a dedicated WSI surface on the same Vulkan device as the translated
/// programs. only the owner thread creates, pumps and closes this window.
struct FrameSurface<'a> {
    ctx: &'a VkContext,
    handle: VkSurfaceKHR,
    window: Window,
}
impl Drop for FrameSurface<'_> {
    fn drop(&mut self) {
        // SAFETY: FrameDisplay drops its swapchain first, and the window last.
        unsafe {
            (self.ctx.inst.fns.destroy_surface_khr.unwrap())(
                self.ctx.inst.handle,
                self.handle,
                null(),
            )
        }
    }
}
pub(super) struct FrameDisplay<'a> {
    swap: Presenter<'a>,
    surface: FrameSurface<'a>,
}
impl<'a> FrameDisplay<'a> {
    pub(super) fn new(
        ctx: &'a VkContext,
        visible: bool,
        [width, height]: [u32; 2],
    ) -> Result<Self> {
        let lib = VulkanLibrary::load().map_err(VkError::Loader)?;
        let scale = (960.0 / width as f32).min(580.0 / height as f32).min(1.0);
        let size = [width, height].map(|v| (v as f32 * scale).round().max(1.0) as i32);
        let window = Window::sized(visible, size)?;
        let handle = window.surface(&lib, ctx.inst.handle)?;
        let surface = FrameSurface {
            ctx,
            handle,
            window,
        };
        let supports = ctx
            .inst
            .fns
            .get_physical_device_surface_support_khr
            .ok_or_else(|| unsupported("surface support query"))?;
        let mut supported = 0;
        // SAFETY: query the exact queue family and the new surface on this instance.
        unsafe {
            VkError::check(
                "vkGetPhysicalDeviceSurfaceSupportKHR",
                supports(ctx.physical, ctx.family, handle, &mut supported),
            )?;
        }
        if supported == 0 {
            return Err(unsupported("graphics queue cannot present this window"));
        }
        // Vulkan 1.0 optimal BLIT_SRC / BLIT_DST format feature bits.
        for (format, flag) in [
            (VK_FORMAT_R8G8B8A8_SRGB, 0x400),
            (VK_FORMAT_B8G8R8A8_SRGB, 0x800),
        ] {
            let mut props = VkFormatProperties::default();
            unsafe {
                (ctx.inst.fns.get_physical_device_format_properties)(
                    ctx.physical,
                    format,
                    &mut props,
                );
            }
            if props.optimalTilingFeatures & flag == 0 {
                return Err(unsupported("sRGB frame blit"));
            }
        }
        let swap = Presenter::on_surface(ctx, handle, true)?;
        Ok(Self { swap, surface })
    }

    pub(super) fn pump(&self) -> bool {
        let mut events = Vec::new();
        self.surface.window.pump(&mut events) && !events.iter().any(|e| matches!(e, Input::Key(27)))
    }

    // an unsuccessful recording discards this display, including its acquired
    // image. the caller must not retry on the same chain after an error.
    pub(super) fn render(
        &mut self,
        record: impl FnOnce(VkCommandBuffer) -> Result<(VkImage, [u32; 2])>,
    ) -> Result<()> {
        let ctx = self.surface.ctx;
        let (index, dst) = self.swap.acquire_image()?;
        let (w, h) = self.swap.size();
        ctx.submit_one_shot(ctx.queue, |cmd| {
            let (src, [width, height]) = record(cmd)?;
            let layers = VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            };
            let extent = |x, y| {
                [
                    VkOffset3D::default(),
                    VkOffset3D {
                        x: x as i32,
                        y: y as i32,
                        z: 1,
                    },
                ]
            };
            let region = VkImageBlit2 {
                sType: VK_STRUCTURE_TYPE_IMAGE_BLIT_2,
                pNext: null(),
                srcSubresource: layers,
                srcOffsets: extent(width, height),
                dstSubresource: layers,
                dstOffsets: extent(w, h),
            };
            let info = VkBlitImageInfo2 {
                sType: VK_STRUCTURE_TYPE_BLIT_IMAGE_INFO_2,
                pNext: null(),
                srcImage: src,
                srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                dstImage: dst,
                dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                regionCount: 1,
                pRegions: &region,
                filter: VK_FILTER_NEAREST,
            };
            use super::barriers::cmd_transition_image;
            // SAFETY: the caller retains the sRGB source and transitions it to
            // TRANSFER_SRC. the acquisition fence gives exclusive access to dst.
            unsafe {
                cmd_transition_image(
                    ctx,
                    cmd,
                    dst,
                    VK_IMAGE_ASPECT_COLOR_BIT,
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    0,
                    0,
                    VK_PIPELINE_STAGE_2_BLIT_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                );
                (ctx.dev.cmd_blit_image2)(cmd, &info);
                cmd_transition_image(
                    ctx,
                    cmd,
                    dst,
                    VK_IMAGE_ASPECT_COLOR_BIT,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                    VK_PIPELINE_STAGE_2_BLIT_BIT,
                    VK_ACCESS_2_TRANSFER_WRITE_BIT,
                    0,
                    0,
                );
            }
            Ok(())
        })?;
        self.swap.present_image(index)
    }
}
