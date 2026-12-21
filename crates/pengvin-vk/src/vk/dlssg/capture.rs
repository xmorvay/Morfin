//! Captures real frame generation inputs (`backbuffer`, `depth`, `motion vectors`, and `Prepare`
//! metadata) into a `.pvfg` file during live gameplay for deterministic offline A/B replay.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crate::vk::context::{VkBufferAlloc, VkContext};
use crate::vk::ffi::*;

use super::{COLOUR, Inputs, OwnImage, Prepare, barrier};

const MAGIC: &[u8; 8] = b"PVFG0001";

#[derive(Clone, Copy, Debug)]
pub struct FileHeader {
    pub width: u32,
    pub height: u32,
    pub depth_size: [u32; 2],
    pub motion_size: [u32; 2],
    pub color_format: VkFormat,
    pub depth_format: VkFormat,
    pub depth_aspect: VkFlags,
    pub motion_format: VkFormat,
    pub frame_count: u32,
    pub duration_ms: u32,
}

impl FileHeader {
    pub const SIZE: usize = 64;

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        buf[0..8].copy_from_slice(MAGIC);
        let fields = [
            self.width,
            self.height,
            self.depth_size[0],
            self.depth_size[1],
            self.motion_size[0],
            self.motion_size[1],
            self.color_format as u32,
            self.depth_format as u32,
            self.depth_aspect,
            self.motion_format as u32,
            self.frame_count,
            self.duration_ms,
            0,
            0,
        ];
        for (i, v) in fields.iter().enumerate() {
            buf[8 + i * 4..12 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf
    }

    pub fn from_bytes(buf: &[u8; Self::SIZE]) -> Result<Self, String> {
        if &buf[0..8] != MAGIC {
            return Err(String::from("not a PVFG0001 capture file"));
        }
        let u = |i: usize| u32::from_le_bytes(buf[8 + i * 4..12 + i * 4].try_into().unwrap());
        Ok(Self {
            width: u(0),
            height: u(1),
            depth_size: [u(2), u(3)],
            motion_size: [u(4), u(5)],
            color_format: u(6) as VkFormat,
            depth_format: u(7) as VkFormat,
            depth_aspect: u(8),
            motion_format: u(9) as VkFormat,
            frame_count: u(10),
            duration_ms: u(11),
        })
    }

    /// Measured native capture frame rate when `duration_ms` was recorded.
    pub fn captured_fps(&self) -> Option<f64> {
        if self.frame_count >= 2 && self.duration_ms > 0 {
            Some((self.frame_count - 1) as f64 * 1000.0 / self.duration_ms as f64)
        } else {
            None
        }
    }

    pub fn color_bytes(&self) -> usize {
        (self.width as usize) * (self.height as usize) * 4
    }

    pub fn depth_bytes(&self) -> usize {
        (self.depth_size[0] as usize) * (self.depth_size[1] as usize) * 4
    }

    pub fn motion_bytes(&self) -> usize {
        (self.motion_size[0] as usize) * (self.motion_size[1] as usize) * 4
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    pub title_frame: u64,
    pub values: Prepare,
}

impl FrameMeta {
    pub const SIZE: usize = 104;

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        let v = &self.values;
        buf[0..8].copy_from_slice(&self.title_frame.to_le_bytes());
        let mut off = 8;
        let mut put = |x: u32| {
            buf[off..off + 4].copy_from_slice(&x.to_le_bytes());
            off += 4;
        };
        put(v.render[0]);
        put(v.render[1]);
        put(v.jitter[0].to_bits());
        put(v.jitter[1].to_bits());
        put(v.motion_scale[0].to_bits());
        put(v.motion_scale[1].to_bits());
        put(v.near.to_bits());
        put(v.far.to_bits());
        put(v.fov.to_bits());
        put(v.upscaler_flags);
        put(u32::from(v.camera.is_some()));
        let cam = v.camera.unwrap_or([[0.0; 3]; 4]);
        for row in cam {
            for c in row {
                put(c.to_bits());
            }
        }
        debug_assert_eq!(off, 100);
        buf
    }

    pub fn from_bytes(buf: &[u8; Self::SIZE]) -> Self {
        let title_frame = u64::from_le_bytes(buf[0..8].try_into().unwrap());
        let mut off = 8;
        let mut get = || {
            let x = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
            off += 4;
            x
        };
        let render = [get(), get()];
        let jitter = [f32::from_bits(get()), f32::from_bits(get())];
        let motion_scale = [f32::from_bits(get()), f32::from_bits(get())];
        let near = f32::from_bits(get());
        let far = f32::from_bits(get());
        let fov = f32::from_bits(get());
        let upscaler_flags = get();
        let has_camera = get() != 0;
        let mut cam = [[0.0f32; 3]; 4];
        for row in &mut cam {
            for c in row {
                *c = f32::from_bits(get());
            }
        }
        debug_assert_eq!(off, 100);
        Self {
            title_frame,
            values: Prepare {
                render,
                jitter,
                motion_scale,
                near,
                far,
                fov,
                upscaler_flags,
                camera: has_camera.then_some(cam),
                // Not in the capture format: what FSR frame generation alone reads.
                frame_ms: 0.0,
                metres: 0.0,
            },
        }
    }
}

pub struct CapturedFrame {
    pub meta: FrameMeta,
    pub color: Vec<u8>,
    pub depth: Vec<u8>,
    pub motion: Vec<u8>,
}

pub struct Reader {
    pub header: FileHeader,
    file: File,
    read: u32,
}

impl Reader {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut hbuf = [0u8; FileHeader::SIZE];
        file.read_exact(&mut hbuf).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut header = FileHeader::from_bytes(&hbuf)?;
        if header.frame_count == 0
            && let Ok(meta) = file.metadata()
        {
            let stride = FrameMeta::SIZE + header.color_bytes() + header.depth_bytes() + header.motion_bytes();
            let avail = meta.len().saturating_sub(FileHeader::SIZE as u64) as usize;
            if stride > 0 {
                header.frame_count = (avail / stride) as u32;
            }
        }
        Ok(Self { header, file, read: 0 })
    }

    pub fn next_frame(&mut self) -> Result<Option<CapturedFrame>, String> {
        if self.read >= self.header.frame_count {
            return Ok(None);
        }
        let mut mbuf = [0u8; FrameMeta::SIZE];
        self.file.read_exact(&mut mbuf).map_err(|e| format!("frame {}: {e}", self.read))?;
        let meta = FrameMeta::from_bytes(&mbuf);
        let mut color = vec![0u8; self.header.color_bytes()];
        let mut depth = vec![0u8; self.header.depth_bytes()];
        let mut motion = vec![0u8; self.header.motion_bytes()];
        self.file.read_exact(&mut color).map_err(|e| format!("frame {} color: {e}", self.read))?;
        self.file.read_exact(&mut depth).map_err(|e| format!("frame {} depth: {e}", self.read))?;
        self.file.read_exact(&mut motion).map_err(|e| format!("frame {} motion: {e}", self.read))?;
        self.read += 1;
        Ok(Some(CapturedFrame { meta, color, depth, motion }))
    }

    pub fn read_all(path: &Path) -> Result<(FileHeader, Vec<CapturedFrame>), String> {
        let mut reader = Self::open(path)?;
        let header = reader.header;
        let mut frames = Vec::with_capacity(header.frame_count as usize);
        while let Some(frame) = reader.next_frame()? {
            frames.push(frame);
        }
        Ok((header, frames))
    }
}

struct SlotBuffer {
    alloc: VkBufferAlloc,
    pending: Option<FrameMeta>,
}

const MANUAL_MAX_FRAMES: u32 = 1500;

/// Asynchronous live recorder attached to `Generator`. Copies `back`, `depth`, and `motion` into
/// per-slot host-visible readback buffers on the GPU, then hands completed frames to a background
/// writer thread once the slot's fence has passed.
pub(crate) struct Recorder {
    ctx: &'static VkContext,
    path: PathBuf,
    target_frames: u32,
    skip_frames: u32,
    on_measured: bool,
    seen: u32,
    queued: u32,
    waiting_hotkey: bool,
    stopped: bool,
    last_toggles: u8,
    header: Option<FileHeader>,
    slots: Vec<Option<SlotBuffer>>,
    tx: Option<mpsc::SyncSender<CapturedFrame>>,
    writer: Option<std::thread::JoinHandle<()>>,
    failed: bool,
}

impl Recorder {
    pub fn from_settings(ctx: &'static VkContext, slot_count: usize) -> Option<Self> {
        let cfg = crate::settings::settings().fg_capture.as_ref()?;
        let path = PathBuf::from(cfg.path.as_ref());
        let waiting_hotkey = cfg.frames == 0;
        let target_frames = if waiting_hotkey { MANUAL_MAX_FRAMES } else { cfg.frames };
        let last_toggles = pengvin_core::hud::fg_capture_toggles();
        tracing::info!(
            path = %path.display(),
            frames = target_frames,
            skip = cfg.skip,
            manual_hotkey = waiting_hotkey,
            "Frame generation capture armed (Shift+F9 to start/stop)"
        );
        Some(Self {
            ctx,
            path,
            target_frames,
            skip_frames: cfg.skip,
            on_measured: cfg.on_measured,
            seen: 0,
            queued: 0,
            waiting_hotkey,
            stopped: false,
            last_toggles,
            header: None,
            slots: (0..slot_count).map(|_| None).collect(),
            tx: None,
            writer: None,
            failed: false,
        })
    }

    fn poll_hotkey(&mut self) {
        let now = pengvin_core::hud::fg_capture_toggles();
        if now == self.last_toggles {
            return;
        }
        self.last_toggles = now;
        if self.stopped {
            return;
        }
        if self.waiting_hotkey || self.seen < self.skip_frames {
            self.waiting_hotkey = false;
            self.skip_frames = self.seen;
            tracing::info!(path = %self.path.display(), max_frames = self.target_frames, "Frame generation capture STARTED (Shift+F9)");
        } else if self.queued > 0 {
            self.stopped = true;
            tracing::info!(frames = self.queued, path = %self.path.display(), "Frame generation capture STOPPED (Shift+F9)");
        }
    }

    /// Collects the completed readback from `slot` (called in `Generator::begin`, after `slot`'s
    /// fence has passed) and sends it to the background writer thread.
    pub fn collect(&mut self, slot: usize) {
        let Some(header) = self.header else { return };
        let Some(Some(sb)) = self.slots.get_mut(slot) else { return };
        let Some(meta) = sb.pending.take() else { return };
        let (cb, db, mb) = (header.color_bytes(), header.depth_bytes(), header.motion_bytes());
        let total = cb + db + mb;
        // SAFETY: `slot`'s GPU submission has finished; `alloc` is host-visible and coherent.
        let src = unsafe { std::slice::from_raw_parts(sb.alloc.mapped, total) };
        let frame = CapturedFrame {
            meta,
            color: src[..cb].to_vec(),
            depth: src[cb..cb + db].to_vec(),
            motion: src[cb + db..total].to_vec(),
        };
        if let Some(tx) = &self.tx
            && tx.send(frame).is_err()
        {
            self.failed = true;
        }
        if (self.stopped || self.queued >= self.target_frames)
            && self.slots.iter().all(|s| s.as_ref().is_none_or(|b| b.pending.is_none()))
        {
            self.tx = None;
        }
    }

    /// Records GPU-to-staging copies of `back`, `inputs.depth`, and `inputs.motion` into `slot`'s
    /// readback buffer. All three images must already be in `VK_IMAGE_LAYOUT_GENERAL`.
    pub(super) fn record(&mut self, cmd: VkCommandBuffer, slot: usize, back: &OwnImage, inputs: &Inputs, values: Prepare, title_frame: u64) {
        self.poll_hotkey();
        if self.failed || self.stopped || self.waiting_hotkey || self.queued >= self.target_frames {
            return;
        }
        if self.on_measured && !crate::frame::benchmark_measured_active() {
            return;
        }
        self.seen += 1;
        if self.seen <= self.skip_frames {
            return;
        }
        let wanted = FileHeader {
            width: back.size[0],
            height: back.size[1],
            depth_size: inputs.depth.size,
            motion_size: inputs.motion.size,
            color_format: back.format,
            depth_format: inputs.depth.format,
            depth_aspect: inputs.depth.aspect,
            motion_format: inputs.motion.format,
            frame_count: 0,
            duration_ms: 0,
        };
        if let Some(existing) = self.header {
            if existing.width != wanted.width
                || existing.height != wanted.height
                || existing.depth_size != wanted.depth_size
                || existing.motion_size != wanted.motion_size
            {
                tracing::warn!("Frame generation capture: resolution changed mid-capture; stopping capture");
                self.queued = self.target_frames;
                return;
            }
        } else {
            if let Err(why) = self.start_writer(wanted) {
                tracing::warn!(%why, "Frame generation capture: could not start writer");
                self.failed = true;
                return;
            }
            self.header = Some(wanted);
        }
        let header = self.header.unwrap();
        let (cb, db, mb) = (header.color_bytes(), header.depth_bytes(), header.motion_bytes());
        let total = (cb + db + mb) as u64;
        if self.slots[slot].is_none() {
            let cached = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
                | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
                | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
            let fallback = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
            match self
                .ctx
                .create_buffer(total, VK_BUFFER_USAGE_TRANSFER_DST_BIT, cached, false)
                .or_else(|_| self.ctx.create_buffer(total, VK_BUFFER_USAGE_TRANSFER_DST_BIT, fallback, false))
            {
                Ok(alloc) => self.slots[slot] = Some(SlotBuffer { alloc, pending: None }),
                Err(why) => {
                    tracing::warn!(%why, "Frame generation capture: could not allocate readback buffer");
                    self.failed = true;
                    return;
                }
            }
        }
        let Some(sb) = self.slots[slot].as_mut() else { return };
        let region = |offset: usize, aspect: VkFlags, size: [u32; 2]| VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            bufferOffset: offset as u64,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers { aspectMask: aspect, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
            imageOffset: VkOffset3D::default(),
            imageExtent: VkExtent3D { width: size[0], height: size[1], depth: 1 },
        };
        for (image, r) in [
            (back.image, region(0, COLOUR.aspectMask, back.size)),
            (inputs.depth.image, region(cb, inputs.depth.aspect, inputs.depth.size)),
            (inputs.motion.image, region(cb + db, COLOUR.aspectMask, inputs.motion.size)),
        ] {
            let info = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: image,
                srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                dstBuffer: sb.alloc.buffer,
                regionCount: 1,
                pRegions: &r,
            };
            // SAFETY: recording command buffer; `image` is in GENERAL and `sb.alloc` is live for `slot`.
            unsafe { (self.ctx.dev.cmd_copy_image_to_buffer2)(cmd, &info) };
        }
        barrier(self.ctx, cmd, &[]);
        sb.pending = Some(FrameMeta { title_frame, values });
        self.queued += 1;
        if self.queued == self.target_frames {
            tracing::info!(frames = self.queued, path = %self.path.display(), "Frame generation capture: queued final frame");
        }
    }

    fn start_writer(&mut self, header: FileHeader) -> Result<(), String> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let mut file = File::create(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        file.write_all(&header.to_bytes()).map_err(|e| format!("{}: {e}", self.path.display()))?;
        let path = self.path.clone();
        let target = self.target_frames;
        let (tx, rx) = mpsc::sync_channel::<CapturedFrame>(64);
        let writer = std::thread::Builder::new()
            .name("pengvin-fg-capture".into())
            .spawn(move || {
                let mut w = BufWriter::with_capacity(16 * 1024 * 1024, file);
                let mut count = 0u32;
                let mut hdr = header;
                let mut first_at: Option<std::time::Instant> = None;
                let mut last_at: Option<std::time::Instant> = None;
                while let Ok(frame) = rx.recv() {
                    let now = std::time::Instant::now();
                    first_at.get_or_insert(now);
                    last_at = Some(now);
                    if w.write_all(&frame.meta.to_bytes()).is_err()
                        || w.write_all(&frame.color).is_err()
                        || w.write_all(&frame.depth).is_err()
                        || w.write_all(&frame.motion).is_err()
                    {
                        tracing::warn!(path = %path.display(), "Frame generation capture: write failed");
                        return;
                    }
                    count += 1;
                    if count == target {
                        let _ = w.flush();
                        hdr.frame_count = count;
                        hdr.duration_ms = first_at
                            .zip(last_at)
                            .map_or(0, |(a, b)| b.duration_since(a).as_millis().min(u32::MAX as u128) as u32);
                        let f = w.get_mut();
                        let _ = f.seek(SeekFrom::Start(0));
                        let _ = f.write_all(&hdr.to_bytes());
                        let _ = f.flush();
                        let _ = f.seek(SeekFrom::End(0));
                    }
                }
                if w.flush().is_ok()
                    && let Ok(mut f) = w.into_inner()
                {
                    hdr.frame_count = count;
                    hdr.duration_ms = first_at
                        .zip(last_at)
                        .map_or(0, |(a, b)| b.duration_since(a).as_millis().min(u32::MAX as u128) as u32);
                    let _ = f.seek(SeekFrom::Start(0));
                    let _ = f.write_all(&hdr.to_bytes());
                    let _ = f.flush();
                }
                tracing::info!(frames = count, path = %path.display(), "Frame generation capture finished");
            })
            .map_err(|e| format!("writer thread: {e}"))?;
        self.tx = Some(tx);
        self.writer = Some(writer);
        Ok(())
    }

    /// Collects any remaining slots (caller must have waited for the graphics queue to go idle)
    /// and closes the file cleanly.
    pub fn finish(&mut self) {
        for slot in 0..self.slots.len() {
            self.collect(slot);
        }
        self.tx = None;
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        for slot in &mut self.slots {
            if let Some(sb) = slot.take() {
                self.ctx.destroy_buffer_alloc(sb.alloc);
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.finish();
    }
}
