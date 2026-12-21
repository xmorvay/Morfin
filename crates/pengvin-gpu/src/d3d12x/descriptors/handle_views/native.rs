//! A table write with no known source identifies a handle only by its words.
//! Placeholders therefore get distinct `MIN_LOD` clamps ([`Placeholders`]).
//! Within one handle, several views can clamp to the same words. Follow the
//! view at each slot we publish or copy so they can separate on the next show.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::Arc;
use pengvin_probe::{Mutex, MutexGuard};
use smallvec::SmallVec;

use pengvin_linux::title::{self, Bits};

use super::HandleView;
use super::seam::{BatchEndState, Card, Gone, HandleViews};
use crate::d3d12x::descriptors::ImageSlotWords;
use crate::d3d12x::descriptors::native::NativeDescriptors;
use crate::d3d12x::host_textures::{HostTexture, PreparedView};
use crate::d3d12x::slot_map::{self, FastMap, HandleSlot, HeldSlot, HeldSlots};
use crate::d3d12x::textures::ImageViewKey;
use crate::resource::ResourceDesc;
use crate::vk::NativeImage;
use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use crate::vk::image::{NativeImageDesc, dxgi_format_info, view_format};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub rewritten: u64,
    pub refused: u64,
    pub cleared: u64,
    pub unmirrored: u64,
    pub placeholders: u64,
    pub pools: u64,
    pub not_unique: u64,
    pub swept: u64,
    pub pinned: u64,
    pub unpinned: u64,
}

const REWRITTEN: usize = 0;
const REFUSED: usize = 1;
const CLEARED: usize = 2;
const UNMIRRORED: usize = 3;
const PLACEHOLDERS: usize = 4;
const POOLS: usize = 5;
const NOT_UNIQUE: usize = 6;
const SWEPT: usize = 7;
const PINNED: usize = 8;
const UNPINNED: usize = 9;
const COUNTS: usize = 10;

const SWEEPS: usize = 2;

struct Show {
    holders: Option<HeldSlots>,
    moved: SmallVec<[Moved; 4]>,
    drained: bool,
}

#[derive(Clone, Copy, Debug)]
struct Moved {
    view: VkImageView,
    words: [u32; 8],
    now: Option<HandleSlot>,
}

struct Pin {
    moved: Moved,
    texture: Option<Arc<HostTexture>>,
    since: u64,
}

#[derive(Default)]
pub(crate) struct PendingEnd {
    moved: SmallVec<[Moved; 4]>,
    pins: Vec<Pin>,
}

pub(crate) struct NativeViews {
    ctx: &'static VkContext,
    native: &'static NativeDescriptors,
    placeholders: Mutex<Placeholders>,
    shows: Mutex<FastMap<u64, Show>>,
    pins: Mutex<FastMap<u64, Vec<Pin>>>,
    pins_len: AtomicUsize,
    counts: [AtomicU64; COUNTS],
    #[cfg(test)]
    after_read: Mutex<Option<Box<dyn FnMut() + Send>>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl NativeViews {
    pub(crate) fn new(ctx: &'static VkContext, native: &'static NativeDescriptors) -> Self {
        Self {
            ctx,
            native,
            placeholders: Mutex::new(Placeholders::default()),
            shows: Mutex::new(FastMap::default()),
            pins: Mutex::new(FastMap::default()),
            pins_len: AtomicUsize::new(0),
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
            #[cfg(test)]
            after_read: Mutex::new(None),
        }
    }

    pub(crate) fn counts(&self) -> Counts {
        let c = |i: usize| self.counts[i].load(Relaxed);
        Counts {
            rewritten: c(REWRITTEN),
            refused: c(REFUSED),
            cleared: c(CLEARED),
            unmirrored: c(UNMIRRORED),
            placeholders: c(PLACEHOLDERS),
            pools: c(POOLS),
            not_unique: c(NOT_UNIQUE),
            swept: c(SWEPT),
            pinned: c(PINNED),
            unpinned: c(UNPINNED),
        }
    }

    fn count(&self, what: usize, n: u64) {
        self.counts[what].fetch_add(n, Relaxed);
    }

    /// Drains the title's table-write log before the holders are read, so a slot its writers filled since the last drain is a holder too.
    fn drain(&self) {
        slot_map::drain_table_log();
    }

    fn prepare(&self, view: VkImageView) -> PreparedView {
        let words = self.native.sampled_image_tsharp(view);
        PreparedView { view, words }
    }

    fn holders(&self, handle: u64, words: &[u32; 8], view: VkImageView) -> HeldSlots {
        let (showing, already_drained) = {
            let mut shows = locked(&self.shows);
            if let Some(show) = shows.get_mut(&handle) {
                if let Some(by) = show.holders.as_mut() {
                    return slot_map::take_view(by, words, view);
                }
                (true, show.drained)
            } else {
                (false, false)
            }
        };
        if !already_drained {
            self.drain();
        }
        let mut rest = slot_map::held_by(handle);
        let out = slot_map::take_view(&mut rest, words, view);
        if showing {
            self.after_read();
            if let Some(show) = locked(&self.shows).get_mut(&handle) {
                show.holders = Some(rest);
            }
        }
        out
    }

    #[cfg(test)]
    fn after_read(&self) {
        if let Some(after) = locked(&self.after_read).as_mut() {
            after();
        }
    }

    #[cfg(not(test))]
    fn after_read(&self) {}

    fn moved(&self, handle: u64, moved: Moved) {
        if let Some(show) = locked(&self.shows).get_mut(&handle) {
            show.moved.push(moved);
        }
    }

    fn rewrite(
        &self,
        handle: u64,
        holders: &[HeldSlot],
        now: Option<HandleSlot>,
    ) -> usize {
        let mut done = 0;
        for old in holders {
            let at = old.at;
            let slot = now.map_or([0; 8], |s| s.words);
            let wrote = slot_map::rewrite_handle_slot(
                old,
                now,
                handle,
                || {
                    // Guarded: the title may have made the holder's page read-only since it was
                    // read (#1838's review); a refused store leaves the slot as it is.
                    // SAFETY: a holder is a descriptor slot of the title's, which it named in a
                    // view call: title memory (in its heap or not), never a Rust object.
                    unsafe { title::write_unchecked(at as usize, slot.as_bytes()) }.is_ok()
                },
            );
            if !wrote {
                self.count(REFUSED, 1);
                continue;
            }
            done += 1;
            if crate::d3d12x::bindless_split::mirrored() {
                crate::d3d12x::bindless_split::mark_dirty_slot(at);
            } else {
                self.count(UNMIRRORED, 1);
            }
        }
        done
    }

    fn sweep(&self, handle: u64, targets: &[Moved], already_drained: bool) -> HashSet<[u32; 8]> {
        for sweep in 0..=SWEEPS {
            if !(already_drained && sweep == 0) {
                self.drain();
            }
            let (holders, complete) = slot_map::read_holders(handle);
            if !complete {
                return targets.iter().map(|m| m.words).collect();
            }
            let found: SmallVec<[(HeldSlot, &Moved); 2]> = holders
                .into_iter()
                .filter_map(|held| {
                    // A late table copy can replace a direct store with different words.
                    // Prefer its recorded view when both still agree.
                    let target = targets
                        .iter()
                        .find(|m| m.words == held.words && m.view == held.view)
                        .or_else(|| targets.iter().find(|m| m.words == held.words))?;
                    Some((held, target))
                })
                .collect();
            self.after_read();
            if found.is_empty() {
                break;
            }
            if sweep == SWEEPS {
                return found.iter().map(|(_, m)| m.words).collect();
            }
            for (slot, m) in found {
                let done = self.rewrite(handle, &[slot], m.now);
                self.count(SWEPT, done as u64);
            }
        }
        HashSet::new()
    }

    fn take_pins(&self, handle: u64) -> Vec<Pin> {
        if self.pins_len.load(Acquire) != 0 {
            let mut map = locked(&self.pins);
            let removed = map.remove(&handle).unwrap_or_default();
            self.pins_len.store(map.len(), Release);
            removed
        } else {
            Vec::new()
        }
    }

    fn finish_show(&self, handle: u64, gone: &mut Gone<Self>) {
        let targets = locked(&self.shows)
            .remove(&handle)
            .map(|show| show.moved)
            .unwrap_or_default();
        let pins = self.take_pins(handle);
        self.finish_targets(handle, targets, pins, gone, false);
    }

    fn finish_targets(
        &self,
        handle: u64,
        mut targets: SmallVec<[Moved; 4]>,
        mut pins: Vec<Pin>,
        gone: &mut Gone<Self>,
        already_drained: bool,
    ) {
        let moved = targets.len();
        for pin in &mut pins {
            if let Some(now) = pin.moved.now
                && let Some(next) = targets[..moved].iter().find(|m| m.view == now.view)
            {
                pin.moved.now = next.now;
            }
            targets.push(pin.moved);
        }
        if targets.is_empty() {
            return;
        }
        let left = self.sweep(handle, &targets, already_drained);
        if !left.is_empty() {
            gone.views.retain(|view| {
                let Some(&target) = targets[..moved].iter().find(|m| m.view == view.view) else {
                    return true;
                };
                if !left.contains(&target.words) {
                    return true;
                }
                self.count(PINNED, 1);
                pins.push(Pin {
                    moved: target,
                    texture: gone.textures.first().cloned(),
                    since: gone.since,
                });
                false
            });
        }
        for pin in pins.extract_if(.., |pin| !left.contains(&pin.moved.words)) {
            self.count(UNPINNED, 1);
            gone.since = gone.since.min(pin.since);
            gone.views.push(PreparedView {
                view: pin.moved.view,
                words: Some(pin.moved.words),
            });
            if let Some(texture) = pin.texture {
                gone.textures.push(texture);
            }
        }
        if !pins.is_empty() {
            let mut map = locked(&self.pins);
            map.entry(handle).or_default().extend(pins);
            self.pins_len.store(map.len(), Release);
        }
    }
}

impl Card for NativeViews {
    type Texture = HostTexture;
    type View = PreparedView;
    type PendingEnd = PendingEnd;

    fn levels(&self, texture: &HostTexture) -> u32 {
        texture.desc().mip_levels.max(1)
    }

    fn make(&self, texture: &HostTexture, key: &ImageViewKey) -> Option<PreparedView> {
        texture.take_ready(key).or_else(|| {
            super::card::sampled_view(self.ctx, texture.image()?, key).map(|view| self.prepare(view))
        })
    }

    fn make_ready(&self, texture: &HostTexture, keys: &[ImageViewKey]) {
        texture.make_ready(keys, |image, key| {
            super::card::sampled_view(self.ctx, image, key).map(|view| self.prepare(view))
        });
    }

    fn unused_ready(&self, texture: &HostTexture) -> Vec<PreparedView> {
        texture.unused_ready()
    }

    fn placeholder(&self, key: &ImageViewKey) -> Option<PreparedView> {
        let reuse_key = PlaceholderKey::from_view_key(key);
        let view = {
            let mut placeholders = locked(&self.placeholders);
            if let Some(prepared) = placeholders.take_reused(reuse_key) {
                drop(placeholders);
                self.count(PLACEHOLDERS, 1);
                return Some(prepared);
            }
            placeholders.make(self.ctx, key, reuse_key, &|what| self.count(what, 1))?
        };
        self.count(PLACEHOLDERS, 1);
        Some(self.prepare(view))
    }

    fn words(
        &self,
        host: PreparedView,
        _: Option<&Arc<HostTexture>>,
        _: &HandleView,
        _: u64,
    ) -> Option<ImageSlotWords> {
        Some(ImageSlotWords { slot: host.words? })
    }

    /// The words are entered in the slot map under the handle's key, under its shard lock, with
    /// the write.
    fn store(
        &self,
        at: u64,
        view: &HandleView,
        host: Self::View,
        texture: Option<&Arc<HostTexture>>,
        words: &[u32; 8],
        store: &mut dyn FnMut(),
    ) {
        let first = texture.map_or(0, |t| t.first());
        slot_map::publish_handle_view(
            at,
            HandleSlot { words: *words, view: host.view, first },
            view.handle,
            store,
        );
    }

    fn repoint(
        &self,
        handle: u64,
        old: PreparedView,
        new: PreparedView,
        _: Option<&Arc<HostTexture>>,
        texture: &Arc<HostTexture>,
    ) -> usize {
        let (Some(was), Some(now)) = (old.words, new.words) else {
            return 0;
        };
        let now = Some(HandleSlot { words: now, view: new.view, first: texture.first() });
        let holders = self.holders(handle, &was, old.view);
        let done = self.rewrite(handle, &holders, now);
        self.count(REWRITTEN, done as u64);
        self.moved(handle, Moved { view: old.view, words: was, now });
        done
    }

    fn unregister(&self, handle: u64, view: PreparedView) {
        let Some(was) = view.words else {
            return;
        };
        let (cached, already_drained) = {
            let mut shows = locked(&self.shows);
            if let Some(show) = shows.get_mut(&handle) {
                if let Some(by) = show.holders.as_mut() {
                    (Some(slot_map::take_view(by, &was, view.view)), show.drained)
                } else {
                    (None, show.drained)
                }
            } else {
                (None, false)
            }
        };
        if let Some(holders) = cached {
            let done = self.rewrite(handle, &holders, None);
            self.count(CLEARED, done as u64);
            self.moved(handle, Moved { view: view.view, words: was, now: None });
            return;
        }
        if !already_drained {
            self.drain();
        }
        let zero = [0u32; 8];
        let (cleared, refused) = slot_map::clear_handle_view(handle, &was, view.view, |at| {
            // SAFETY: a holder is a descriptor slot of the title's, never a Rust object.
            unsafe { title::write_unchecked(at as usize, zero.as_bytes()) }.is_ok()
        });
        if refused != 0 {
            self.count(REFUSED, refused as u64);
        }
        if !cleared.is_empty() {
            self.count(CLEARED, cleared.len() as u64);
            if crate::d3d12x::bindless_split::mirrored() {
                for at in cleared {
                    crate::d3d12x::bindless_split::mark_dirty_slot(at);
                }
            } else {
                self.count(UNMIRRORED, cleared.len() as u64);
            }
        }
        self.moved(handle, Moved { view: view.view, words: was, now: None });
    }

    fn drain_once(&self) {
        self.drain();
    }

    fn begin(&self, handle: u64) {
        locked(&self.shows).insert(
            handle,
            Show {
                holders: None,
                moved: SmallVec::new(),
                drained: false,
            },
        );
    }

    fn begin_drained(&self, handle: u64) {
        locked(&self.shows).insert(
            handle,
            Show {
                holders: None,
                moved: SmallVec::new(),
                drained: true,
            },
        );
    }

    fn end(&self, handle: u64, gone: &mut Gone<Self>) {
        self.finish_show(handle, gone);
    }

    fn has_pins(&self) -> bool {
        self.pins_len.load(Acquire) != 0
    }

    fn take_end(&self, handle: u64) -> PendingEnd {
        let moved = locked(&self.shows)
            .remove(&handle)
            .map(|show| show.moved)
            .unwrap_or_default();
        let pins = self.take_pins(handle);
        PendingEnd { moved, pins }
    }

    fn finish_end_drained(
        &self,
        handle: u64,
        mut pending: PendingEnd,
        keys: &[ImageViewKey],
        gone: &mut Gone<Self>,
        state: BatchEndState<'_, Self>,
    ) {
        match state {
            BatchEndState::Current => {}
            BatchEndState::Superseded { views, texture } => {
                for (target, key) in pending.moved.iter_mut().zip(keys.iter()) {
                    target.now = views
                        .iter()
                        .find(|(k, _)| k == key)
                        .and_then(|(_, v)| Some((v.words?, v.view, texture?)))
                        .map(|(words, view, tex)| HandleSlot {
                            words,
                            view,
                            first: tex.first(),
                        });
                }
                for pin in &mut pending.pins {
                    if let Some(now) = pin.moved.now
                        && !views.iter().any(|(_, v)| v.view == now.view)
                    {
                        pin.moved.now = None;
                    }
                }
            }
            BatchEndState::Released { .. } => {
                for target in &mut pending.moved {
                    target.now = None;
                }
                for pin in &mut pending.pins {
                    pin.moved.now = None;
                }
            }
        }
        self.finish_targets(handle, pending.moved, pending.pins, gone, true);
    }

    fn pinned_handles(&self) -> Vec<u64> {
        if self.pins_len.load(Acquire) == 0 {
            return Vec::new();
        }
        locked(&self.pins).keys().copied().collect()
    }

    fn released(&self, handle: u64) {
        if self.pins_len.load(Acquire) != 0
            && let Some(pins) = locked(&self.pins).get_mut(&handle)
        {
            for pin in pins {
                pin.moved.now = None;
            }
            return;
        }
        let id = slot_map::handle_image(handle);
        crate::d3d12x::release_slots::forget(&[id]);
    }

    fn arm_counts(&self) -> Vec<(&'static str, u64)> {
        let c = self.counts();
        vec![
            ("native_rewritten", c.rewritten),
            ("native_refused", c.refused),
            ("native_cleared", c.cleared),
            ("native_unmirrored", c.unmirrored),
            ("native_swept", c.swept),
            ("native_pinned", c.pinned),
            ("native_unpinned", c.unpinned),
            ("native_not_unique", c.not_unique),
        ]
    }

    fn destroy(&self, prepared: PreparedView) {
        let view = prepared.view;
        {
            let mut placeholders = locked(&self.placeholders);
            if placeholders.shared.contains(&view) || placeholders.recycle(prepared) {
                return;
            }
        }
        // SAFETY: a view made here, which no slot holds and no list reads any more.
        unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
    }
}

impl Drop for NativeViews {
    fn drop(&mut self) {
        let reusable = std::mem::take(&mut locked(&self.placeholders).reusable);
        for views in reusable.into_values() {
            for prepared in views {
                // SAFETY: recycled placeholder view no longer held by any slot or list.
                unsafe {
                    (self.ctx.dev.destroy_image_view)(self.ctx.device, prepared.view, std::ptr::null())
                };
            }
        }
    }
}

impl HandleViews<NativeViews> {
    /// Retired only after every command buffer open then, or closed since its views began to be made ([`Gone::since`]), has retired.
    /// Not since 0: a list the title closed once and keeps would hold every view and texture let go after it was opened.
    pub(crate) fn native_after_lists(card: NativeViews) -> Self {
        Self::new(card, |gone: Gone<NativeViews>| {
            let since = gone.since();
            crate::d3d12x::sync::retire_since(gone, since)
        })
    }
}


const SIDE_2D: u32 = 64;
const SIDE_1D: u32 = 4096;
const SIDE_3D: u32 = 32;

/// The clamp of a placeholder, in 1/256 of a level: the `T#`'s `MIN_LOD` is 8 fractional bits.
const STEPS: u32 = 256;

struct Clamps {
    most: u32,
    free: Vec<u32>,
    next: u32,
}

impl Clamps {
    fn new(levels: u32) -> Self {
        Self {
            most: levels.saturating_sub(1) * STEPS,
            free: Vec::new(),
            next: 0,
        }
    }

    fn take(&mut self) -> Option<u32> {
        self.free.pop().or_else(|| {
            (self.next <= self.most).then(|| {
                self.next += 1;
                self.next - 1
            })
        })
    }

    fn give_back(&mut self, step: u32) {
        self.free.push(step);
    }
}

struct Pool {
    image: Arc<NativeImage>,
    clamps: Clamps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PlaceholderKey {
    dxgi_format: u32,
    view_type: u32,
    is_stencil: bool,
    layer_count: u32,
}

impl PlaceholderKey {
    fn from_view_key(key: &ImageViewKey) -> Self {
        let layer_count = match key.view_type {
            VK_IMAGE_VIEW_TYPE_CUBE | VK_IMAGE_VIEW_TYPE_CUBE_ARRAY => 6,
            VK_IMAGE_VIEW_TYPE_1D_ARRAY | VK_IMAGE_VIEW_TYPE_2D_ARRAY => key.layer_count.clamp(1, 6),
            _ => 1,
        };
        Self {
            dxgi_format: key.dxgi_format,
            view_type: key.view_type,
            is_stencil: key.is_stencil(),
            layer_count,
        }
    }
}

#[derive(Default)]
struct Placeholders {
    pools: HashMap<(u32, u32), Vec<Pool>>,
    given: FastMap<VkImageView, PlaceholderKey>,
    reusable: FastMap<PlaceholderKey, Vec<PreparedView>>,
    shared: HashSet<VkImageView>,
}

/// The kind of image a view kind is of: its D3D12 dimension (2: 1D, 3: 2D, 4: 3D).
fn pool_shape(view_type: u32) -> u32 {
    match view_type {
        VK_IMAGE_VIEW_TYPE_1D | VK_IMAGE_VIEW_TYPE_1D_ARRAY => 2,
        VK_IMAGE_VIEW_TYPE_3D => 4,
        _ => 3,
    }
}

fn pool_desc(key: &ImageViewKey) -> NativeImageDesc {
    let levels = |side: u32| 32 - side.leading_zeros();
    match pool_shape(key.view_type) {
        2 => NativeImageDesc {
            image_type: VK_IMAGE_TYPE_1D,
            ..NativeImageDesc::tex2d_array(key.dxgi_format, SIDE_1D, 1, 6, levels(SIDE_1D))
        },
        4 => NativeImageDesc::tex3d(key.dxgi_format, SIDE_3D, SIDE_3D, SIDE_3D, levels(SIDE_3D)),
        _ => NativeImageDesc {
            flags: VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT,
            is_cube: true,
            ..NativeImageDesc::tex2d_array(key.dxgi_format, SIDE_2D, SIDE_2D, 6, levels(SIDE_2D))
        },
    }
}

impl Placeholders {
    fn take_reused(&mut self, reuse_key: PlaceholderKey) -> Option<PreparedView> {
        let prepared = self.reusable.get_mut(&reuse_key)?.pop()?;
        self.given.insert(prepared.view, reuse_key);
        Some(prepared)
    }

    fn make(
        &mut self,
        ctx: &'static VkContext,
        key: &ImageViewKey,
        reuse_key: PlaceholderKey,
        count: &dyn Fn(usize),
    ) -> Option<VkImageView> {
        let pool_key = (key.dxgi_format, key.view_type);
        let pools = self.pools.entry(pool_key).or_default();
        let mut found = pools
            .iter_mut()
            .enumerate()
            .find_map(|(i, p)| p.clamps.take().map(|step| (i, step)));
        if found.is_none() {
            let Some(pool) = new_pool(ctx, key) else {
                count(NOT_UNIQUE);
                let view = crate::d3d12x::textures::zero_view(&zero_desc(key), *key)?;
                self.shared.insert(view);
                return Some(view);
            };
            count(POOLS);
            pools.push(pool);
            let i = pools.len() - 1;
            found = pools[i].clamps.take().map(|step| (i, step));
        }
        let (i, step) = found?;
        if !ctx.extensions.image_view_min_lod && step != 0 {
            count(NOT_UNIQUE);
        }
        let Some(view) = placeholder_view(ctx, &pools[i].image, key, step) else {
            pools[i].clamps.give_back(step);
            return None;
        };
        self.given.insert(view, reuse_key);
        Some(view)
    }

    fn recycle(&mut self, prepared: PreparedView) -> bool {
        let Some(reuse_key) = self.given.remove(&prepared.view) else {
            return false;
        };
        self.reusable.entry(reuse_key).or_default().push(prepared);
        true
    }
}

fn zero_desc(key: &ImageViewKey) -> ResourceDesc {
    ResourceDesc {
        dimension: pool_shape(key.view_type),
        alignment: 0,
        width: 1,
        height: 1,
        depth_or_array_size: 1,
        mip_levels: 1,
        format: key.dxgi_format,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags: 0,
    }
}

fn new_pool(ctx: &'static VkContext, key: &ImageViewKey) -> Option<Pool> {
    let image = Arc::new(NativeImage::create(ctx, pool_desc(key)).ok()?);
    let levels = image.desc.mip_levels.max(1);
    let layers = if image.desc.image_type == VK_IMAGE_TYPE_3D {
        1
    } else {
        image.desc.array_layers
    };
    crate::d3d12x::sync::init_image(crate::d3d12x::sync::ImageInit {
        image: image.clone(),
        aspect: image.format_info.aspect_mask(),
        mips: levels,
        layers,
    });
    crate::d3d12x::sync::zero_image(image.clone());
    Some(Pool {
        image,
        clamps: Clamps::new(levels),
    })
}

fn placeholder_view(
    ctx: &'static VkContext,
    image: &NativeImage,
    key: &ImageViewKey,
    step: u32,
) -> Option<VkImageView> {
    let (format, aspect) =
        view_format(&image.format_info, key.dxgi_format, false, key.is_stencil());
    if !image.allows_view_format(format) || dxgi_format_info(key.dxgi_format).is_none() {
        return None;
    }
    let layers = if image.desc.image_type == VK_IMAGE_TYPE_3D {
        1
    } else {
        image.desc.array_layers.max(1)
    };
    let layer_count = match key.view_type {
        VK_IMAGE_VIEW_TYPE_CUBE | VK_IMAGE_VIEW_TYPE_CUBE_ARRAY => 6,
        VK_IMAGE_VIEW_TYPE_1D_ARRAY | VK_IMAGE_VIEW_TYPE_2D_ARRAY => {
            key.layer_count.clamp(1, layers)
        }
        _ => 1,
    };
    let clamp = VkImageViewMinLodCreateInfoEXT {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT,
        pNext: std::ptr::null(),
        minLod: step as f32 / STEPS as f32,
    };
    let clamped = step != 0 && ctx.extensions.image_view_min_lod;
    let usage = VkImageViewUsageCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,
        pNext: if clamped {
            (&raw const clamp).cast()
        } else {
            std::ptr::null()
        },
        usage: VK_IMAGE_USAGE_SAMPLED_BIT,
    };
    let zero = VK_COMPONENT_SWIZZLE_ZERO;
    let info = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: (&raw const usage).cast(),
        flags: 0,
        image: image.image,
        viewType: key.view_type,
        format,
        components: VkComponentMapping {
            r: zero,
            g: zero,
            b: zero,
            a: zero,
        },
        subresourceRange: VkImageSubresourceRange {
            aspectMask: aspect,
            baseMipLevel: 0,
            levelCount: image.desc.mip_levels.max(1),
            baseArrayLayer: 0,
            layerCount: layer_count,
        },
    };
    let mut view = VK_NULL_HANDLE;
    // SAFETY: a view of a live image, of levels and layers inside it.
    let res =
        unsafe { (ctx.dev.create_image_view)(ctx.device, &info, std::ptr::null(), &mut view) };
    (res == VK_SUCCESS && view != VK_NULL_HANDLE).then_some(view)
}
