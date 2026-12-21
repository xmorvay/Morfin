// Host-only cascade attachments. Leave the guest's DSV, descriptor and target cache
// pointing at the complete atlas, including while recording indirect draws.
const C2_TILE: u32 = super::SHADOW_TILE;
fn cascade(side: u32) -> usize {
    match side {
        1024 => 0,
        2048 => 1,
        8192 => 2,
        _ => unreachable!("private side"),
    }
}

fn c2_attachment(atlas: BoundAttachment, side: u32) -> Option<BoundAttachment> {
    let original = atlas.native?;
    if atlas.width != C2_TILE
        || atlas.height != 4 * C2_TILE
        || atlas.format != crate::vk::ffi::VK_FORMAT_D16_UNORM as u32
        || atlas.view == VK_NULL_HANDLE
        || atlas.mip != 0
        || atlas.first_layer != 0
        || atlas.layer_count != 1
        || original.samples != 1
        || original.format != atlas.format
        || original.width != atlas.width
        || original.height != atlas.height
    {
        return None;
    }
    let Some((image, _)) = textures::native_at(atlas.va, original.image) else {
        warn_once!("sun shadows: cannot validate C2 compatibility destination");
        return None;
    };
    if image.effective_usage & crate::vk::ffi::VK_IMAGE_USAGE_TRANSFER_DST_BIT == 0 {
        warn_once!("sun shadows: C2 compatibility destination lacks transfer usage");
        return None;
    }
    let (native, view) = super::c2::target(original.image, side)?;
    Some(BoundAttachment {
        native: Some(native),
        view,
        width: side,
        height: side,
        twin: None,
        shared_shadow: false,
        stencil_twin: None,
        packed4: None,
        ..atlas
    })
}

// Intersect in atlas space before rounding outward at the raster scale.
fn c2_rect(r: VkRect2D, side: u32) -> Option<VkRect2D> {
    let y0 = (cascade(side) as u32 * C2_TILE) as i32;
    let axis = |pos: i32, len: u32, start: i32| {
        let lo = pos.max(start);
        let hi = pos.saturating_add_unsigned(len).min(start + C2_TILE as i32);
        if hi <= lo {
            return None;
        }
        let first = (lo - start) as u32 * side / C2_TILE;
        let end = ((hi - start) as u32 * side).div_ceil(C2_TILE);
        Some((first as i32, end - first))
    };
    let (x, width) = axis(r.offset.x, r.extent.width, 0)?;
    let (y, height) = axis(r.offset.y, r.extent.height, y0)?;
    Some(VkRect2D {
        offset: VkOffset2D { x, y },
        extent: VkExtent2D { width, height },
    })
}

impl CommandList {
    fn c2_clear(&mut self, atlas: BoundAttachment, value: VkClearValue, rects: &[VkRect2D]) {
        for &side in super::c2::sides() {
            let mapped: Vec<_> = rects.iter().filter_map(|&r| c2_rect(r, side)).collect();
            if mapped.is_empty() {
                continue;
            }
            let Some(private) = c2_attachment(atlas, side) else {
                continue;
            };
            super::sync::memory_barrier(self.cmd);
            if clear_attachment(
                self,
                private,
                true,
                VK_IMAGE_ASPECT_DEPTH_BIT,
                value,
                &mapped,
            ) {
                static FIRST: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
                FIRST[cascade(side)]
                    .call_once(|| tracing::info!(side, ?mapped, "shadow private clear"));
            }
            super::sync::memory_barrier(self.cmd);
        }
    }

    fn c2_draw_target(&self) -> Option<BoundAttachment> {
        let d = self.dsv?;
        if self.has_rtv
            || self.scissor_count != 1
            || self.viewport_count != 1
            || d.height != 4 * d.width
            || d.format != crate::vk::ffi::VK_FORMAT_D16_UNORM as u32
            || !super::c2::enabled()
        {
            return None;
        }
        let vp = self.viewports[0];
        let tile = d.width as f32;
        let index = (vp.y / tile) as usize;
        if !(1..=4).contains(&index)
            || (vp.x, vp.y, vp.width, vp.height) != (0., index as f32 * tile, tile, -tile)
        {
            return None;
        }
        let slot = index - 1;
        let private = super::c2::sides().iter().find(|&&s| cascade(s) == slot);
        let next = if d.width == C2_TILE
            && let Some(&side) = private
        {
            c2_rect(self.scissors[0], side)?;
            let target = c2_attachment(d, side);
            if target.is_none() {
                warn_once!("private shadow target missing, using the original atlas");
            }
            target
        } else {
            None
        };
        let raster = next.map_or(d.width, |n| n.width);
        static HIT: [std::sync::Once; 4] = [const { std::sync::Once::new() }; 4];
        HIT[slot].call_once(|| tracing::info!(slot, raster, atlas = d.width, "shadow raster"));
        next
    }

    // Called after the previous mesh row batch has drained. Targets() already
    // closes passes on DSV changes, but a viewport-only cascade switch needn't.
    fn c2_select_pass(&mut self) {
        if self.rendering && self.dynamic_dirty & (DYN_VIEWPORT | DYN_SCISSOR) == 0 {
            return;
        }
        let next = self.c2_draw_target();
        if self.rendering {
            if self.c2_pass.map(|d| d.view) == next.map(|d| d.view) {
                return;
            }
            self.pause_rendering();
        }
        if let Some(att) = next {
            super::sync::memory_barrier(self.cmd);
            self.dynamic_dirty |= DYN_VIEWPORT | DYN_SCISSOR;
            self.c2_pass = Some(att);
        }
    }

    // apply_dynamic_state caches actual Vulkan values. Restore only the guest
    // values afterwards and force both states to be reconsidered on pass exit.
    fn c2_raster_state(&mut self, active: u16) -> Option<(VkViewport, VkRect2D)> {
        if self.c2_pass.is_none() || active & (DYN_VIEWPORT | DYN_SCISSOR) == 0 {
            return None;
        }
        let (vp, r) = (self.viewports[0], self.scissors[0]);
        let side = self.c2_pass?.width;
        self.scissors[0] = c2_rect(r, side)?;
        static APPLIED: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
        APPLIED[cascade(side)]
            .call_once(|| tracing::info!(side,rect=?self.scissors[0],"shadow private viewport"));
        self.viewports[0] = VkViewport {
            x: 0.,
            y: side as f32,
            width: side as f32,
            height: -(side as f32),
            ..vp
        };
        Some((vp, r))
    }

    fn c2_publish(&mut self, vk: &backend::VkBackend, private: BoundAttachment) {
        use crate::vk::ffi as v;
        self.dynamic_dirty |= DYN_VIEWPORT | DYN_SCISSOR;
        let src = private.native.expect("C2 private native image").image;
        let dst = self
            .dsv
            .and_then(|d| d.native)
            .expect("C2 native atlas")
            .image;
        let layers = v::VkImageSubresourceLayers {
            aspectMask: v::VK_IMAGE_ASPECT_DEPTH_BIT,
            mipLevel: 0,
            baseArrayLayer: 0,
            layerCount: 1,
        };
        let n = C2_TILE as i32;
        let side = private.width;
        let y0 = cascade(side) as i32 * n;
        let region = v::VkImageBlit2 {
            sType: v::VK_STRUCTURE_TYPE_IMAGE_BLIT_2,
            pNext: std::ptr::null(),
            srcSubresource: layers,
            srcOffsets: [
                v::VkOffset3D::default(),
                v::VkOffset3D {
                    x: side as i32,
                    y: side as i32,
                    z: 1,
                },
            ],
            dstSubresource: layers,
            dstOffsets: [
                v::VkOffset3D { x: 0, y: y0, z: 0 },
                v::VkOffset3D {
                    x: n,
                    y: y0 + n,
                    z: 1,
                },
            ],
        };
        let info = v::VkBlitImageInfo2 {
            sType: v::VK_STRUCTURE_TYPE_BLIT_IMAGE_INFO_2,
            pNext: std::ptr::null(),
            srcImage: src,
            srcImageLayout: v::VK_IMAGE_LAYOUT_GENERAL,
            dstImage: dst,
            dstImageLayout: v::VK_IMAGE_LAYOUT_GENERAL,
            regionCount: 1,
            pRegions: &region,
            filter: v::VK_FILTER_NEAREST,
        };
        // SAFETY: outside rendering, D16 single-sample depth images in GENERAL.
        // c2::target checks blit features and the source's transfer usage.
        super::sync::memory_barrier(self.cmd);
        unsafe { (vk.ctx.dev.cmd_blit_image2)(self.cmd, &info) };
        super::sync::memory_barrier(self.cmd);
        self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
        static FIRST: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
        FIRST[cascade(side)]
            .call_once(|| tracing::info!(src, dst, side, y0, "shadow compatibility blit"));
    }
}

#[cfg(test)]
#[test]
fn c2_clear_intersection() {
    let map = |y, h| {
        c2_rect(
            VkRect2D {
                offset: VkOffset2D { x: 0, y },
                extent: VkExtent2D {
                    width: 4096,
                    height: h,
                },
            },
            8192,
        )
        .map(|r| (r.offset.y, r.extent.width, r.extent.height))
    };
    assert_eq!(map(0, 16384), Some((0, 8192, 8192)));
    assert_eq!(map(8192, 4096), Some((0, 8192, 8192)));
    assert_eq!(map(8190, 4), Some((0, 8192, 4)));
    assert_eq!(map(12287, 4), Some((8190, 8192, 2)));
    assert_eq!(map(0, 8192), None);
    assert_eq!(map(12288, 4096), None);
}

#[cfg(test)]
#[test]
fn mixed_tiles_do_not_clear_their_neighbours() {
    let mapped = |y, height, side| {
        c2_rect(
            VkRect2D {
                offset: VkOffset2D { x: 0, y },
                extent: VkExtent2D {
                    width: 4096,
                    height,
                },
            },
            side,
        )
        .map(|r| (r.offset.y, r.extent.width, r.extent.height))
    };
    for (side, y0) in [(1024, 0), (2048, 4096)] {
        assert_eq!(mapped(0, 16384, side), Some((0, side, side)));
        assert_eq!(mapped(y0 - 1, 1, side), None);
        assert_eq!(mapped(y0 + 4096, 1, side), None);
        assert_eq!(mapped(y0 + 4095, 3, side), Some((side as i32 - 1, side, 1)));
        assert_eq!(mapped(y0 - 1, 2, side), Some((0, side, 1)));
    }
}
