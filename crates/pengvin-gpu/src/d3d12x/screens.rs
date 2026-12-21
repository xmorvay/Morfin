//! Screens (mod ABI v1.4), the GPU side: when the title stops drawing a picture a mod watches, the
//! list it was drawn in copies the regions due a read into host memory, then lays the mods'
//! paints over the picture: a plain one is copied, one that blends or has a condition goes
//! through `screen_look`. `pengvin_loader::screens` keeps the watchers; the list decides when.
//!
//! A paint's pixels and a read's are kept in [`HostMemory`], which the mods write and read where
//! the card does. The first list that lays a paint copies it onto the card and lays it from there,
//! as do the lists after that copy is done ([`OnCard`]); the work `screen_look` does stays on the
//! card.
//! Every buffer goes back to a pool of its kind when the last list that uses it has run.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pengvin_loader::screens::{Memory, Paint, Rect, Work};

use crate::d3d12x::backend::{
    self, VK_ACCESS_2_MEMORY_READ_BIT, VK_ACCESS_2_MEMORY_WRITE_BIT,
    VK_ACCESS_2_SHADER_STORAGE_READ_BIT, VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
    VK_ACCESS_2_TRANSFER_READ_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT, VK_IMAGE_ASPECT_COLOR_BIT,
    VK_IMAGE_LAYOUT_GENERAL, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
    VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_2_COPY_BIT,
    VK_STRUCTURE_TYPE_DEPENDENCY_INFO, VK_STRUCTURE_TYPE_MEMORY_BARRIER_2, VkBackend, VkBuffer,
    VkBufferCopy, VkBufferImageCopy, VkCommandBuffer, VkDependencyInfo, VkExtent3D, VkImage,
    VkImageSubresourceLayers, VkMemoryBarrier2, VkOffset3D,
};
use crate::d3d12x::screen_look::{self, Look};
use crate::vk::ffi::{
    VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
    VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
    VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_PIPELINE_STAGE_2_CLEAR_BIT,
};
use crate::vk::{VkBufferAlloc, VkContext};

const VK_PIPELINE_STAGE_2_HOST_BIT: u64 = 0x0000_4000;
const VK_ACCESS_2_HOST_READ_BIT: u64 = 0x0000_2000;

/// The device the screens' work is recorded for, and the calls it records: the backend's in the
/// title, and a plain context's in tests, where the backend cannot start.
pub(super) struct Gpu {
    pub ctx: &'static VkContext,
    pub fns: Fns,
}

/// The commands [`record`] records.
pub(super) struct Fns {
    cmd_pipeline_barrier2: unsafe extern "system" fn(VkCommandBuffer, *const VkDependencyInfo),
    cmd_copy_buffer:
        unsafe extern "system" fn(VkCommandBuffer, VkBuffer, VkBuffer, u32, *const VkBufferCopy),
    cmd_fill_buffer: unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u64, u32),
    cmd_copy_buffer_to_image: unsafe extern "system" fn(
        VkCommandBuffer,
        VkBuffer,
        VkImage,
        u32,
        u32,
        *const VkBufferImageCopy,
    ),
    cmd_copy_image_to_buffer: unsafe extern "system" fn(
        VkCommandBuffer,
        VkImage,
        u32,
        VkBuffer,
        u32,
        *const VkBufferImageCopy,
    ),
}

impl Gpu {
    pub(super) fn of(vk: &VkBackend) -> Gpu {
        Gpu {
            ctx: vk.ctx,
            fns: Fns {
                cmd_pipeline_barrier2: vk.fns.cmd_pipeline_barrier2,
                cmd_copy_buffer: vk.fns.cmd_copy_buffer,
                cmd_fill_buffer: vk.fns.cmd_fill_buffer,
                cmd_copy_buffer_to_image: vk.fns.cmd_copy_buffer_to_image,
                cmd_copy_image_to_buffer: vk.fns.cmd_copy_image_to_buffer,
            },
        }
    }
}

/// The picture the title finished drawing: its image and the subresource drawn.
#[derive(Clone, Copy)]
pub(super) struct Screen {
    pub image: VkImage,
    pub mip: u32,
    pub layer: u32,
}

/// Buffers whose lists have run, kept for the next one of the same size: a video paints a new
/// picture many times a second and reads come every few frames, and a fresh allocation for each
/// would stall. At most [`Pool::KEPT`] buffers and [`Pool::BYTES`] are kept; the oldest go first.
struct Pool {
    spare: Mutex<Vec<VkBufferAlloc>>,
    /// Host memory, which the CPU reads and writes, or memory on the card.
    host: bool,
}

/// Every buffer can be copied to and from and read by `screen_look`, so any spare of a pool fits.
const USAGE: u32 = VK_BUFFER_USAGE_TRANSFER_SRC_BIT
    | VK_BUFFER_USAGE_TRANSFER_DST_BIT
    | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;

static HOST: Pool = Pool::new(true);
static CARD: Pool = Pool::new(false);

impl Pool {
    const KEPT: usize = 16;
    const BYTES: u64 = 64 << 20;

    const fn new(host: bool) -> Pool {
        Pool {
            spare: Mutex::new(Vec::new()),
            host,
        }
    }

    fn spare(&self) -> std::sync::MutexGuard<'_, Vec<VkBufferAlloc>> {
        self.spare.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A buffer of `bytes`: a spare, or a new one. Host memory is mapped.
    fn take(&self, vk: &Gpu, bytes: u64) -> Option<VkBufferAlloc> {
        {
            let mut spare = self.spare();
            if let Some(i) = spare.iter().position(|b| b.size == bytes) {
                return Some(spare.swap_remove(i));
            }
        }
        let made = if self.host {
            let coherent =
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
            let cached = coherent | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
            vk.ctx
                .create_buffer(bytes, USAGE, cached, false)
                .or_else(|_| vk.ctx.create_buffer(bytes, USAGE, coherent, false))
        } else {
            vk.ctx
                .create_buffer(bytes, USAGE, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, false)
        };
        let buffer = made.ok()?;
        if self.host && buffer.mapped.is_null() {
            vk.ctx.destroy_buffer_alloc(buffer);
            return None;
        }
        Some(buffer)
    }

    /// A buffer no list uses any more: kept while there is room, freed otherwise.
    fn give(&self, buffer: VkBufferAlloc) {
        let Ok(ctx) = VkContext::global() else {
            return;
        };
        let mut spare = self.spare();
        spare.push(buffer);
        while spare.len() > Self::KEPT || spare.iter().map(|b| b.size).sum::<u64>() > Self::BYTES {
            ctx.destroy_buffer_alloc(spare.remove(0));
        }
    }
}

/// A buffer of the host pool, its first `len` bytes the pixels.
struct HostMemory {
    buffer: VkBufferAlloc,
    len: usize,
}

impl HostMemory {
    fn new(vk: &Gpu, len: usize, room: usize) -> Option<HostMemory> {
        let buffer = HOST.take(vk, room as u64)?;
        Some(HostMemory { buffer, len })
    }
}

impl Memory for HostMemory {
    fn bytes(&self) -> &[u8] {
        // SAFETY: mapped for at least `len` bytes while it is held; the card writes it only in a
        // list that has run before the CPU is handed it.
        unsafe { std::slice::from_raw_parts(self.buffer.mapped, self.len) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and held by one owner.
        unsafe { std::slice::from_raw_parts_mut(self.buffer.mapped, self.len) }
    }
}

impl Drop for HostMemory {
    fn drop(&mut self) {
        HOST.give(std::mem::replace(&mut self.buffer, empty()));
    }
}

/// A buffer of the card's pool, for work that stays on the card.
struct CardMemory(VkBufferAlloc);

impl Drop for CardMemory {
    fn drop(&mut self) {
        CARD.give(std::mem::replace(&mut self.0, empty()));
    }
}

fn empty() -> VkBufferAlloc {
    VkBufferAlloc {
        buffer: 0,
        memory: 0,
        size: 0,
        device_address: 0,
        mapped: std::ptr::null_mut(),
    }
}

/// Memory for a mod's pixels the card copies from directly, once the card is up.
pub(crate) fn memory(bytes: usize) -> Option<Box<dyn Memory>> {
    let vk = Gpu::of(backend::initialized()?);
    Some(Box::new(HostMemory::new(&vk, bytes, bytes)?))
}

/// A paint's pixels and points in host memory, and a copy of them on the card, made by the first
/// list that lays the paint, which lays it from that copy. Other lists lay the paint from host
/// memory until that list has run; if it never ran, the next list to lay the paint copies it
/// again.
struct OnCard {
    host: HostMemory,
    card: CardMemory,
    /// The word the copying list writes 1 into once its copy is done, 0 until then.
    done: HostMemory,
    /// True while a list that copies the paint onto the card is held.
    copying: Arc<AtomicBool>,
}

impl OnCard {
    fn done(&self) -> bool {
        // SAFETY: mapped for its 4 bytes while it is held; the card writes it only once.
        unsafe { self.done.buffer.mapped.cast::<u32>().read_volatile() == 1 }
    }

    /// Records the copy onto the card into `cmd`; `done` is filled once [`record`] has put the
    /// copies before it.
    fn copy(&self, vk: &Gpu, cmd: VkCommandBuffer, done: &mut Vec<VkBuffer>) -> Copying {
        // SAFETY: mapped for its 4 bytes; no list writes it, as none is copying.
        unsafe { self.done.buffer.mapped.cast::<u32>().write_volatile(0) };
        self.copying.store(true, Ordering::Release);
        let whole = VkBufferCopy {
            src_offset: 0,
            dst_offset: 0,
            size: self.host.len as u64,
        };
        // SAFETY: both buffers hold `len` bytes and stay alive while the list holds the paint.
        unsafe {
            (vk.fns.cmd_copy_buffer)(cmd, self.host.buffer.buffer, self.card.0.buffer, 1, &whole)
        };
        done.push(self.done.buffer.buffer);
        Copying(Arc::clone(&self.copying))
    }
}

impl Memory for OnCard {
    fn bytes(&self) -> &[u8] {
        self.host.bytes()
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        self.host.bytes_mut()
    }
}

/// Held by the list that copies a paint onto the card, until it has run or was dropped.
struct Copying(Arc<AtomicBool>);

impl Drop for Copying {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// What a paint's memory holds while it is moved into an [`OnCard`].
struct Moving;

impl Memory for Moving {
    fn bytes(&self) -> &[u8] {
        &[]
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut []
    }
}

/// The buffer `paint` is laid from in `cmd`: its copy on the card once that is done or when `cmd`
/// makes it, or else its host memory. The copy onto the card is recorded when no list is making
/// it, and the word to say it is done pushed onto `done`; [`record`] puts a barrier after the
/// copies before any paint is laid. A paint made before the card was up is in ordinary memory, and
/// moves into host memory first.
fn paint_buffer(
    vk: &Gpu,
    cmd: VkCommandBuffer,
    paint: &Arc<Paint>,
    done: &mut Vec<VkBuffer>,
    hold: &mut impl FnMut(Box<dyn Send>),
) -> Option<VkBuffer> {
    let mut memory = paint.memory();
    if let Some(on_card) = (&**memory as &dyn Any).downcast_ref::<OnCard>() {
        if on_card.done() {
            return Some(on_card.card.0.buffer);
        }
        if on_card.copying.load(Ordering::Acquire) {
            return Some(on_card.host.buffer.buffer);
        }
        hold(Box::new(on_card.copy(vk, cmd, done)));
        hold(Box::new(Arc::clone(paint)));
        return Some(on_card.card.0.buffer);
    }
    let host = if (&**memory as &dyn Any).is::<HostMemory>() {
        let moving: Box<dyn Memory> = Box::new(Moving);
        let moved = std::mem::replace(&mut *memory, moving) as Box<dyn Any>;
        *moved.downcast::<HostMemory>().ok()?
    } else {
        let len = memory.bytes().len();
        let mut host = HostMemory::new(vk, len, len)?;
        host.bytes_mut().copy_from_slice(memory.bytes());
        host
    };
    let len = host.len as u64;
    let card = CARD.take(vk, len).map(CardMemory);
    let word = HostMemory::new(vk, 4, 4);
    let (Some(card), Some(word)) = (card, word) else {
        // No room on the card now: laid from host memory, and tried again next time.
        let buffer = host.buffer.buffer;
        *memory = Box::new(host);
        return Some(buffer);
    };
    let on_card = OnCard {
        host,
        card,
        done: word,
        copying: Arc::new(AtomicBool::new(false)),
    };
    hold(Box::new(on_card.copy(vk, cmd, done)));
    hold(Box::new(Arc::clone(paint)));
    let buffer = on_card.card.0.buffer;
    *memory = Box::new(on_card);
    Some(buffer)
}

/// A read in flight. The list writes 1 after the pixels once it has copied them; a list that never
/// ran leaves 0 there, and that read is dropped.
struct ReadBack {
    watcher: u64,
    screen: u64,
    memory: Option<HostMemory>,
}

impl Drop for ReadBack {
    fn drop(&mut self) {
        let Some(memory) = self.memory.take() else {
            return;
        };
        // SAFETY: held until the list that copies into it has run or was dropped; mapped with room
        // for the pixels and the word after them.
        let done = unsafe {
            memory
                .buffer
                .mapped
                .add(memory.len)
                .cast::<u32>()
                .read_unaligned()
        };
        if done == 1 {
            pengvin_loader::screens::deliver(self.watcher, self.screen, Box::new(memory));
        } else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::info!("screens: a read was dropped: its list never ran"));
        }
    }
}

fn barrier(vk: &Gpu, cmd: VkCommandBuffer, src: (u64, u64), dst: (u64, u64)) {
    let mem = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: src.0,
        src_access_mask: src.1,
        dst_stage_mask: dst.0,
        dst_access_mask: dst.1,
    };
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 1,
        p_memory_barriers: &mem,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: 0,
        p_image_memory_barriers: std::ptr::null(),
    };
    // SAFETY: `cmd` is recording outside a render pass; the structs live for the call.
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

const COPY_READ: (u64, u64) = (VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_READ_BIT);
const COPY_WRITE: (u64, u64) = (VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT);
/// Fills of the words that say a copy is done, after the copies: `vkCmdFillBuffer` runs in the
/// clear stage.
const FILL: (u64, u64) = (
    VK_PIPELINE_STAGE_2_CLEAR_BIT,
    VK_ACCESS_2_TRANSFER_WRITE_BIT,
);
/// Copies that read or write after earlier ones.
const COPY_ANY: (u64, u64) = (
    VK_PIPELINE_STAGE_2_COPY_BIT,
    VK_ACCESS_2_TRANSFER_READ_BIT | VK_ACCESS_2_TRANSFER_WRITE_BIT,
);

fn region(screen: Screen, rect: Rect, buffer_offset: u64) -> VkBufferImageCopy {
    VkBufferImageCopy {
        buffer_offset,
        buffer_row_length: 0,
        buffer_image_height: 0,
        image_subresource: VkImageSubresourceLayers {
            aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
            mip_level: screen.mip,
            base_array_layer: screen.layer,
            layer_count: 1,
        },
        image_offset: VkOffset3D {
            x: rect.x as i32,
            y: rect.y as i32,
            z: 0,
        },
        image_extent: VkExtent3D {
            width: rect.width,
            height: rect.height,
            depth: 1,
        },
    }
}

fn copy_out(
    vk: &Gpu,
    cmd: VkCommandBuffer,
    screen: Screen,
    to: VkBuffer,
    regions: &[VkBufferImageCopy],
) {
    if regions.is_empty() {
        return;
    }
    // SAFETY: the image is alive in GENERAL with `TRANSFER_SRC`; `to` holds every region.
    unsafe {
        (vk.fns.cmd_copy_image_to_buffer)(
            cmd,
            screen.image,
            VK_IMAGE_LAYOUT_GENERAL,
            to,
            regions.len() as u32,
            regions.as_ptr(),
        );
    }
}

/// Card memory for `paint`'s pass, holding the screen's pixel at each of its points as the title
/// drew them, before any paint: the region under the paint goes before them once it is laid.
fn look_at_points(
    vk: &Gpu,
    cmd: VkCommandBuffer,
    screen: Screen,
    paint: &Paint,
) -> Option<CardMemory> {
    let bytes = paint.rect.bytes();
    let work = CardMemory(CARD.take(vk, Paint::bytes(paint.rect, paint.style.when.len()) as u64)?);
    let at = |x, y| Rect {
        x,
        y,
        width: 1,
        height: 1,
    };
    let copies: Vec<_> = paint
        .style
        .when
        .iter()
        .enumerate()
        .map(|(k, point)| region(screen, at(point.x, point.y), (bytes + k * 4) as u64))
        .collect();
    copy_out(vk, cmd, screen, work.0.buffer, &copies);
    Some(work)
}

/// Copies the region under `paint` into `work`, which holds its points already, and lays the
/// paint there on the card; the caller copies the region back to the screen. False if the pass
/// could not be made, and the paint is skipped this time.
fn look(
    vk: &Gpu,
    cmd: VkCommandBuffer,
    screen: Screen,
    paint: &Paint,
    pixels: VkBuffer,
    work: VkBuffer,
) -> bool {
    copy_out(vk, cmd, screen, work, &[region(screen, paint.rect, 0)]);
    let shader = (
        VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
        VK_ACCESS_2_SHADER_STORAGE_READ_BIT | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
    );
    barrier(vk, cmd, COPY_WRITE, shader);
    let pass = Look {
        pixels: (paint.rect.bytes() / 4) as u32,
        points: paint.style.when.len() as u32,
        needed: paint.style.needed,
        blend: u32::from(paint.style.blend),
    };
    if let Err(e) = screen_look::record(cmd, pixels, work, &pass) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!("screens: a paint that blends or waits cannot be laid: {e}")
        });
        return false;
    }
    let written = (
        VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
        VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
    );
    barrier(vk, cmd, written, COPY_READ);
    true
}

/// Logs, once, how often a screen was finished more than once in a frame over its first
/// `SPAN` frames: its paints are laid each time, so one that blends lies over itself where the
/// title did not draw again in between.
fn note_finish(screen_id: u64) {
    const SPAN: u32 = 1800;
    struct Seen {
        screen: u64,
        frame: u64,
        times: u32,
        frames: u32,
        repeated: u32,
        most: u32,
    }
    static SEEN: Mutex<Seen> = Mutex::new(Seen {
        screen: 0,
        frame: 0,
        times: 0,
        frames: 0,
        repeated: 0,
        most: 0,
    });
    let frame = crate::frame::current();
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if (seen.screen, seen.frame) == (screen_id, frame) {
        seen.times += 1;
        return;
    }
    if seen.times > 0 && seen.frames < SPAN {
        seen.frames += 1;
        seen.repeated += u32::from(seen.times > 1);
        seen.most = seen.most.max(seen.times);
        if seen.frames == SPAN {
            tracing::info!(
                frames = SPAN,
                repeated = seen.repeated,
                most = seen.most,
                "screens: frames that finished a screen more than once"
            );
        }
    }
    (seen.screen, seen.frame, seen.times) = (screen_id, frame, 1);
}

/// Records `work` on `screen` into `cmd`, which is recording outside a render pass, with the image
/// in `VK_IMAGE_LAYOUT_GENERAL`. `hold` keeps a thing until the list has run. Whether it bound a
/// compute pipeline, which the list must then bind again for the title's own work.
pub(super) fn record(
    vk: &Gpu,
    cmd: VkCommandBuffer,
    screen: Screen,
    screen_id: u64,
    work: &Work,
    mut hold: impl FnMut(Box<dyn Send>),
) -> bool {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        let (reads, paints) = (work.reads.len(), work.paints.len());
        tracing::info!(
            screen_id,
            reads,
            paints,
            "screens: the first watched screen is finished"
        );
    });
    note_finish(screen_id);
    let all_writes = (
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        VK_ACCESS_2_MEMORY_WRITE_BIT,
    );
    barrier(vk, cmd, all_writes, COPY_ANY);

    // Reads: every region is copied, then the word after each says it was.
    let reads: Vec<ReadBack> = work
        .reads
        .iter()
        .filter_map(|read| {
            let bytes = read.rect.bytes();
            let memory = HostMemory::new(vk, bytes, bytes + 4)?;
            // SAFETY: mapped for `bytes + 4`; the card has not touched it yet.
            unsafe {
                memory
                    .buffer
                    .mapped
                    .add(bytes)
                    .cast::<u32>()
                    .write_unaligned(0)
            };
            copy_out(
                vk,
                cmd,
                screen,
                memory.buffer.buffer,
                &[region(screen, read.rect, 0)],
            );
            Some(ReadBack {
                watcher: read.watcher,
                screen: screen_id,
                memory: Some(memory),
            })
        })
        .collect();
    if !reads.is_empty() {
        barrier(vk, cmd, COPY_WRITE, FILL);
        for read in reads {
            if let Some(memory) = &read.memory {
                // SAFETY: the word after the pixels is in the buffer and 4-byte aligned.
                unsafe {
                    (vk.fns.cmd_fill_buffer)(cmd, memory.buffer.buffer, memory.len as u64, 4, 1)
                };
            }
            hold(Box::new(read));
        }
        let host_read = (VK_PIPELINE_STAGE_2_HOST_BIT, VK_ACCESS_2_HOST_READ_BIT);
        barrier(
            vk,
            cmd,
            (COPY_WRITE.0 | FILL.0, COPY_WRITE.1),
            (host_read.0 | COPY_ANY.0, host_read.1 | COPY_ANY.1),
        );
    }

    // Every paint's points are looked at in the title's picture before any paint covers them.
    let mut points: Vec<Option<CardMemory>> = work
        .paints
        .iter()
        .map(|paint| {
            paint
                .style
                .looks()
                .then(|| look_at_points(vk, cmd, screen, paint))
                .flatten()
        })
        .collect();
    if points.iter().any(Option::is_some) {
        barrier(vk, cmd, COPY_WRITE, COPY_ANY);
    }
    // Every paint's buffer, and the copies onto the card of those laid for the first time: each
    // says it is done once its copy is.
    let mut done = Vec::new();
    let buffers: Vec<Option<VkBuffer>> = work
        .paints
        .iter()
        .map(|paint| paint_buffer(vk, cmd, paint, &mut done, &mut hold))
        .collect();
    if !done.is_empty() {
        // The paints copied onto the card are laid from there below, by a copy or `screen_look`.
        let laid = (
            FILL.0 | COPY_READ.0 | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            FILL.1 | COPY_READ.1 | VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
        );
        barrier(vk, cmd, COPY_WRITE, laid);
        for word in done {
            // SAFETY: a 4-byte buffer the list holds.
            unsafe { (vk.fns.cmd_fill_buffer)(cmd, word, 0, 4, 1) };
        }
        let host_read = (VK_PIPELINE_STAGE_2_HOST_BIT, VK_ACCESS_2_HOST_READ_BIT);
        barrier(vk, cmd, FILL, host_read);
    }
    let mut computed = false;
    let last = work.paints.len().saturating_sub(1);
    for (i, ((paint, points), pixels)) in work
        .paints
        .iter()
        .zip(points.iter_mut())
        .zip(buffers)
        .enumerate()
    {
        let points = points.take();
        let Some(pixels) = pixels else {
            if let Some(points) = points {
                hold(Box::new(points));
            }
            continue;
        };
        let source = if paint.style.looks() {
            // The list copies into the points' memory whether or not the paint is laid.
            let Some(points) = points else {
                continue;
            };
            let work = points.0.buffer;
            hold(Box::new(points));
            computed = true;
            if !look(vk, cmd, screen, paint, pixels, work) {
                continue;
            }
            work
        } else {
            pixels
        };
        let copy = region(screen, paint.rect, 0);
        // SAFETY: the image is alive in GENERAL with `TRANSFER_DST`; `source` holds the region.
        unsafe {
            (vk.fns.cmd_copy_buffer_to_image)(
                cmd,
                source,
                screen.image,
                VK_IMAGE_LAYOUT_GENERAL,
                1,
                &copy,
            );
        }
        hold(Box::new(Arc::clone(paint)));
        // Paints overlap in their order, and the next may read what this one wrote.
        if i < last {
            barrier(vk, cmd, COPY_WRITE, COPY_ANY);
        }
    }
    let everything = VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT;
    barrier(
        vk,
        cmd,
        COPY_WRITE,
        (VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, everything),
    );
    computed
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pengvin_loader::screens::{Paint, Point, Rect, Style, Work, write_points};

    use super::{Gpu, OnCard, Screen, record};
    use crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT;
    use crate::vk::harness::Runner;
    use crate::vk::{NativeImageDesc, VkContext, VkError};

    /// The title's picture under every test: 4 x 2 pixels of one colour.
    const DRAWN: [u8; 4] = [10, 20, 30, 255];
    const WIDTH: u32 = 4;
    const HEIGHT: u32 = 2;

    impl Gpu {
        /// A plain context's commands, where the backend cannot start.
        fn load(ctx: &'static VkContext) -> Gpu {
            fn get<T: Copy>(ctx: &VkContext, name: &std::ffi::CStr) -> T {
                // SAFETY: a live device and a command it has; `T` is that command's type.
                let f = unsafe { (ctx.inst.get_device_proc_addr)(ctx.device, name.as_ptr()) };
                let f = f.unwrap_or_else(|| panic!("{name:?}"));
                assert_eq!(size_of::<T>(), size_of_val(&f));
                // SAFETY: as above.
                unsafe { std::mem::transmute_copy(&f) }
            }
            Gpu {
                ctx,
                fns: super::Fns {
                    cmd_pipeline_barrier2: get(ctx, c"vkCmdPipelineBarrier2"),
                    cmd_copy_buffer: get(ctx, c"vkCmdCopyBuffer"),
                    cmd_fill_buffer: get(ctx, c"vkCmdFillBuffer"),
                    cmd_copy_buffer_to_image: get(ctx, c"vkCmdCopyBufferToImage"),
                    cmd_copy_image_to_buffer: get(ctx, c"vkCmdCopyImageToBuffer"),
                },
            }
        }
    }

    struct Card {
        runner: Runner,
        gpu: Gpu,
    }

    impl Card {
        fn new() -> Card {
            let ctx = VkContext::global().expect("VkContext::global");
            Card {
                runner: Runner::new(ctx).expect("a runner"),
                gpu: Gpu::load(ctx),
            }
        }

        /// Lays `paints` on a fresh picture of [`DRAWN`] in one list; the picture after, or the
        /// list's error when `run` is false and it is dropped instead of run.
        fn lay(&self, paints: &[Arc<Paint>], run: bool) -> Result<Vec<u8>, VkError> {
            let mut desc = NativeImageDesc::tex2d(28, WIDTH, HEIGHT, 1);
            desc.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
            let picture = DRAWN.repeat((WIDTH * HEIGHT) as usize);
            let image = self.runner.written(desc, &picture)?;
            let screen = Screen {
                image: image.image,
                mip: 0,
                layer: 0,
            };
            let work = Work {
                reads: Vec::new(),
                paints: paints.to_vec(),
            };
            let mut held = Vec::new();
            let ctx = self.gpu.ctx;
            let ran = ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                record(&self.gpu, cmd, screen, 1, &work, |thing| held.push(thing));
                if run {
                    Ok(())
                } else {
                    Err(VkError::InvalidArgument("not run".into()))
                }
            });
            drop(held);
            ran?;
            self.runner.read_image(&image)
        }

        /// Whether a list that is never run would lay `paint` from its copy on the card, and what
        /// that list held, to keep or drop.
        fn from_card(&self, paint: &Arc<Paint>) -> (bool, Vec<Box<dyn Send>>) {
            let mut held = Vec::new();
            let mut on_card = false;
            let ctx = self.gpu.ctx;
            let _never_run = ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                let mut hold = |thing| held.push(thing);
                let laid = super::paint_buffer(&self.gpu, cmd, paint, &mut Vec::new(), &mut hold);
                let memory = paint.memory();
                let card = (&**memory as &dyn std::any::Any).downcast_ref::<OnCard>();
                on_card = laid.is_some() && laid == card.map(|c| c.card.0.buffer);
                Err(VkError::InvalidArgument("not run".into()))
            });
            (on_card, held)
        }
    }

    fn paint(
        rect: Rect,
        pixels: &[[u8; 4]],
        blend: bool,
        when: &[Point],
        needed: u32,
    ) -> Arc<Paint> {
        let mut memory = pengvin_loader::screens::memory(Paint::bytes(rect, when.len()));
        let bytes = memory.bytes_mut();
        let (colours, after) = bytes.split_at_mut(rect.bytes());
        colours.copy_from_slice(pixels.as_flattened());
        write_points(after, when);
        Arc::new(Paint {
            rect,
            memory: Mutex::new(memory),
            style: Style {
                blend,
                when: when.into(),
                needed,
            },
        })
    }

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// The picture with `changed` pixels, by index, in place of [`DRAWN`].
    fn picture(changed: &[(usize, [u8; 4])]) -> Vec<u8> {
        let mut all = vec![DRAWN; (WIDTH * HEIGHT) as usize];
        for &(at, colour) in changed {
            all[at] = colour;
        }
        all.as_flattened().to_vec()
    }

    #[test]
    fn paints_are_laid_over_the_picture_as_their_style_says() {
        let card = Card::new();
        let red = [200, 0, 0, 255];
        let quarter = [200, 100, 0, 64];
        let at_origin = |colour: [u8; 3]| Point {
            x: 0,
            y: 0,
            colour,
            tolerance: 0,
        };
        let drawn = at_origin([10, 20, 30]);
        let other = at_origin([99, 99, 99]);
        let cases = [
            (
                "a plain paint replaces its region",
                paint(rect(1, 0, 2, 1), &[red, red], false, &[], 0),
                picture(&[(1, red), (2, red)]),
            ),
            (
                "a blended paint mixes by its alpha",
                paint(rect(0, 1, 1, 1), &[quarter], true, &[], 0),
                picture(&[(4, [58, 40, 22, 255])]),
            ),
            (
                "a paint whose point has its colour is laid",
                paint(rect(3, 1, 1, 1), &[red], false, &[drawn], 1),
                picture(&[(7, red)]),
            ),
            (
                "a paint whose point has another colour is not",
                paint(rect(3, 1, 1, 1), &[red], false, &[other], 1),
                picture(&[]),
            ),
            (
                "one point of two is enough when one is needed",
                paint(rect(3, 1, 1, 1), &[red], false, &[other, drawn], 1),
                picture(&[(7, red)]),
            ),
        ];
        for (name, paint, want) in cases {
            assert_eq!(card.lay(&[paint], true).expect(name), want, "{name}");
        }
    }

    #[test]
    fn a_paint_is_laid_from_its_copy_on_the_card_once_that_is_done() {
        let card = Card::new();
        let red = [200, 0, 0, 255];
        let laid = picture(&[(1, red), (2, red)]);
        let red = paint(rect(1, 0, 2, 1), &[red, red], false, &[], 0);
        let on_card = |p: &Arc<Paint>| {
            let memory = p.memory();
            let on = (&**memory as &dyn std::any::Any).downcast_ref::<OnCard>();
            on.map(|on| {
                (
                    on.done(),
                    on.copying.load(std::sync::atomic::Ordering::Acquire),
                )
            })
        };

        // A list that copied it but never ran leaves the next list to copy it again.
        assert!(card.lay(std::slice::from_ref(&red), false).is_err());
        assert_eq!(on_card(&red), Some((false, false)), "never copied");
        assert_eq!(card.lay(std::slice::from_ref(&red), true).unwrap(), laid);
        assert_eq!(on_card(&red), Some((true, false)), "copied");
        // From the card now: the host copy no longer says what is laid.
        red.memory().bytes_mut()[..4].copy_from_slice(&[0, 0, 200, 255]);
        assert_eq!(card.lay(std::slice::from_ref(&red), true).unwrap(), laid);
    }

    #[test]
    fn a_paint_is_laid_from_the_card_unless_another_list_is_copying_it_there() {
        let card = Card::new();
        let red = paint(rect(1, 0, 1, 1), &[[200, 0, 0, 255]], false, &[], 0);

        assert!(card.from_card(&red).0, "by the list that first copies it");
        assert!(card.from_card(&red).0, "by the list that copies it again");
        let (_, copying) = card.from_card(&red);
        assert!(!card.from_card(&red).0, "while another list is copying it");
        drop(copying);
        card.lay(std::slice::from_ref(&red), true).unwrap();
        assert!(card.from_card(&red).0, "once the copy is done");
    }
}
