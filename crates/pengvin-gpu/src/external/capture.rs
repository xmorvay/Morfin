//! Captures real pre-upscale inputs (`color`, `depth`, `motion vectors`, `output` reference, and
//! dispatch metadata) into a `.pvup` file during live gameplay or benchmark flights for
//! deterministic offline A/B upscaler replay.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use pengvin_probe::Mutex;

use crate::d3d12x::backend;
use crate::vk::context::{VkBufferAlloc, VkContext};
use crate::vk::ffi::*;

use super::{
    FFX_R9G9B9E5_SHAREDEXP, FFX_R11G11B10_FLOAT, FFX_R16G16_FLOAT, FFX_R16G16B16A16_FLOAT,
    FFX_R32_FLOAT, FFX_USAGE_DEPTHTARGET, Image, VK_B10G11R11_UFLOAT, VK_D32_SFLOAT,
    VK_E5B9G9R9_UFLOAT, VK_R16G16_SFLOAT, VK_R16G16B16A16_SFLOAT, VK_R32_SFLOAT,
};

const MAGIC: &[u8; 8] = b"PVUP0001";
const RING_SLOTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileHeader {
    pub render_size: [u32; 2],
    pub output_size: [u32; 2],
    pub color_format: VkFormat,
    pub depth_format: VkFormat,
    pub depth_aspect: VkFlags,
    pub motion_format: VkFormat,
    pub output_format: VkFormat,
    pub upscaler_flags: u32,
    pub frame_count: u32,
    pub color_bpp: u32,
    pub depth_bpp: u32,
    pub motion_bpp: u32,
    pub output_bpp: u32,
}

impl FileHeader {
    pub const SIZE: usize = 64;

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        buf[0..8].copy_from_slice(MAGIC);
        let fields = [
            self.render_size[0],
            self.render_size[1],
            self.output_size[0],
            self.output_size[1],
            self.color_format as u32,
            self.depth_format as u32,
            self.depth_aspect,
            self.motion_format as u32,
            self.output_format as u32,
            self.upscaler_flags,
            self.frame_count,
            self.color_bpp,
            self.depth_bpp,
            (self.motion_bpp & 0xffff) | ((self.output_bpp & 0xffff) << 16),
        ];
        for (i, v) in fields.iter().enumerate() {
            buf[8 + i * 4..12 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf
    }

    pub fn from_bytes(buf: &[u8; Self::SIZE]) -> Result<Self, String> {
        if &buf[0..8] != MAGIC {
            return Err(String::from("not a PVUP0001 upscaler capture file"));
        }
        let u = |i: usize| u32::from_le_bytes(buf[8 + i * 4..12 + i * 4].try_into().unwrap());
        let packed = u(13);
        Ok(Self {
            render_size: [u(0), u(1)],
            output_size: [u(2), u(3)],
            color_format: u(4) as VkFormat,
            depth_format: u(5) as VkFormat,
            depth_aspect: u(6),
            motion_format: u(7) as VkFormat,
            output_format: u(8) as VkFormat,
            upscaler_flags: u(9),
            frame_count: u(10),
            color_bpp: u(11),
            depth_bpp: u(12),
            motion_bpp: packed & 0xffff,
            output_bpp: (packed >> 16) & 0xffff,
        })
    }

    pub fn color_bytes(&self) -> usize {
        self.render_size[0] as usize * self.render_size[1] as usize * self.color_bpp as usize
    }

    pub fn depth_bytes(&self) -> usize {
        self.render_size[0] as usize * self.render_size[1] as usize * self.depth_bpp as usize
    }

    pub fn motion_bytes(&self) -> usize {
        self.render_size[0] as usize * self.render_size[1] as usize * self.motion_bpp as usize
    }

    pub fn output_bytes(&self) -> usize {
        self.output_size[0] as usize * self.output_size[1] as usize * self.output_bpp as usize
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    pub render_size: [u32; 2],
    pub output_size: [u32; 2],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub frame_ms: f32,
    pub pre_exposure: f32,
    pub near: f32,
    pub far: f32,
    pub fov: f32,
    pub reset: u32,
    pub flags: u32,
}

impl FrameMeta {
    pub const SIZE: usize = 64;

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        let fields = [
            self.render_size[0],
            self.render_size[1],
            self.output_size[0],
            self.output_size[1],
            self.jitter[0].to_bits(),
            self.jitter[1].to_bits(),
            self.motion_scale[0].to_bits(),
            self.motion_scale[1].to_bits(),
            self.frame_ms.to_bits(),
            self.pre_exposure.to_bits(),
            self.near.to_bits(),
            self.far.to_bits(),
            self.fov.to_bits(),
            self.reset,
            self.flags,
            0,
        ];
        for (i, v) in fields.iter().enumerate() {
            buf[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf
    }

    pub fn from_bytes(buf: &[u8; Self::SIZE]) -> Self {
        let u = |i: usize| u32::from_le_bytes(buf[i * 4..(i + 1) * 4].try_into().unwrap());
        Self {
            render_size: [u(0), u(1)],
            output_size: [u(2), u(3)],
            jitter: [f32::from_bits(u(4)), f32::from_bits(u(5))],
            motion_scale: [f32::from_bits(u(6)), f32::from_bits(u(7))],
            frame_ms: f32::from_bits(u(8)),
            pre_exposure: f32::from_bits(u(9)),
            near: f32::from_bits(u(10)),
            far: f32::from_bits(u(11)),
            fov: f32::from_bits(u(12)),
            reset: u(13),
            flags: u(14),
        }
    }
}

pub struct CapturedFrame {
    pub meta: FrameMeta,
    pub color: Vec<u8>,
    pub depth: Vec<u8>,
    pub motion: Vec<u8>,
    pub reference_output: Vec<u8>,
}

pub struct Reader;

impl Reader {
    pub fn read_all(path: &Path) -> Result<(FileHeader, Vec<CapturedFrame>), String> {
        let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut hbuf = [0u8; FileHeader::SIZE];
        file.read_exact(&mut hbuf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let mut header = FileHeader::from_bytes(&hbuf)?;
        if header.render_size.into_iter().chain(header.output_size).any(|n| !(1..=16384).contains(&n))
            || [header.color_bpp, header.depth_bpp, header.motion_bpp, header.output_bpp].into_iter().any(|n| !matches!(n, 4 | 8))
        {
            return Err("Invalid PVUP image dimensions or pixel size".into());
        }
        let (cb, db, mb, ob) = (
            header.color_bytes(),
            header.depth_bytes(),
            header.motion_bytes(),
            header.output_bytes(),
        );
        let stride = FrameMeta::SIZE + cb + db + mb + ob;
        let payload = file.metadata().map_err(|e| e.to_string())?.len() - FileHeader::SIZE as u64;
        if payload == 0 || payload % stride as u64 != 0 {
            return Err("Incomplete PVUP capture".into());
        }
        let count = u32::try_from(payload / stride as u64).map_err(|e| e.to_string())?;
        if header.frame_count != 0 && header.frame_count != count {
            return Err("PVUP frame count does not match the capture".into());
        }
        header.frame_count = count;
        let mut frames = Vec::with_capacity(header.frame_count as usize);
        let mut mbuf = [0u8; FrameMeta::SIZE];
        for _ in 0..header.frame_count {
            file.read_exact(&mut mbuf).map_err(|e| e.to_string())?;
            let meta = FrameMeta::from_bytes(&mbuf);
            let mut color = vec![0u8; cb];
            let mut depth = vec![0u8; db];
            let mut motion = vec![0u8; mb];
            let mut reference_output = vec![0u8; ob];
            for data in [&mut color, &mut depth, &mut motion, &mut reference_output] {
                file.read_exact(data).map_err(|e| e.to_string())?;
            }
            frames.push(CapturedFrame {
                meta,
                color,
                depth,
                motion,
                reference_output,
            });
        }
        Ok((header, frames))
    }
}

fn ffx_to_vk(desc: &[u32; 8]) -> Option<(VkFormat, VkFlags, u32)> {
    let is_depth = (desc[7] & FFX_USAGE_DEPTHTARGET) != 0;
    match desc[1] {
        FFX_R16G16B16A16_FLOAT => Some((VK_R16G16B16A16_SFLOAT as VkFormat, VK_IMAGE_ASPECT_COLOR_BIT, 8)),
        FFX_R11G11B10_FLOAT => Some((VK_B10G11R11_UFLOAT as VkFormat, VK_IMAGE_ASPECT_COLOR_BIT, 4)),
        FFX_R9G9B9E5_SHAREDEXP => Some((VK_E5B9G9R9_UFLOAT as VkFormat, VK_IMAGE_ASPECT_COLOR_BIT, 4)),
        FFX_R16G16_FLOAT => Some((VK_R16G16_SFLOAT as VkFormat, VK_IMAGE_ASPECT_COLOR_BIT, 4)),
        FFX_R32_FLOAT if is_depth => Some((VK_D32_SFLOAT as VkFormat, VK_IMAGE_ASPECT_DEPTH_BIT, 4)),
        FFX_R32_FLOAT => Some((VK_R32_SFLOAT as VkFormat, VK_IMAGE_ASPECT_COLOR_BIT, 4)),
        _ => None,
    }
}

struct SlotBuffer {
    alloc: VkBufferAlloc,
    pending: Option<FrameMeta>,
}

struct Recorder {
    ctx: &'static VkContext,
    path: PathBuf,
    target_frames: u32,
    skip_frames: u32,
    on_measured: bool,
    seen: u32,
    queued: u32,
    next_slot: usize,
    header: Option<FileHeader>,
    slots: Vec<Option<SlotBuffer>>,
    tx: Option<mpsc::SyncSender<CapturedFrame>>,
    writer: Option<std::thread::JoinHandle<()>>,
    failed: bool,
}

impl Recorder {
    fn new(ctx: &'static VkContext, cfg: &crate::settings::UpscalerCapture) -> Self {
        tracing::info!(
            path = %cfg.path.as_ref().display(),
            frames = cfg.frames,
            skip = cfg.skip,
            on_measured = cfg.on_measured,
            "Upscaler capture armed"
        );
        Self {
            ctx,
            path: PathBuf::from(cfg.path.as_ref()),
            target_frames: cfg.frames,
            skip_frames: cfg.skip,
            on_measured: cfg.on_measured,
            seen: 0,
            queued: 0,
            next_slot: 0,
            header: None,
            slots: (0..RING_SLOTS).map(|_| None).collect(),
            tx: None,
            writer: None,
            failed: false,
        }
    }

    fn start_writer(&mut self, header: FileHeader) -> Result<(), String> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut file = File::create(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        file.write_all(&header.to_bytes()).map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::sync_channel::<CapturedFrame>(4);
        let path = self.path.clone();
        let handle = std::thread::Builder::new()
            .name("pvup-writer".into())
            .spawn(move || {
                let mut writer = BufWriter::with_capacity(4 * 1024 * 1024, file);
                let mut count = 0u32;
                while let Ok(frame) = rx.recv() {
                    if writer.write_all(&frame.meta.to_bytes()).is_err()
                        || writer.write_all(&frame.color).is_err()
                        || writer.write_all(&frame.depth).is_err()
                        || writer.write_all(&frame.motion).is_err()
                        || writer.write_all(&frame.reference_output).is_err()
                    {
                        tracing::warn!(path = %path.display(), "Upscaler capture: write failed");
                        return;
                    }
                    count += 1;
                }
                if writer.flush().is_ok()
                    && let Ok(mut f) = writer.into_inner()
                {
                    let mut final_header = header;
                    final_header.frame_count = count;
                    let _ = f.seek(SeekFrom::Start(0));
                    let _ = f.write_all(&final_header.to_bytes());
                    let _ = f.flush();
                    tracing::info!(path = %path.display(), frames = count, "Upscaler capture written");
                }
            })
            .map_err(|e| e.to_string())?;
        self.tx = Some(tx);
        self.writer = Some(handle);
        Ok(())
    }

    fn collect_slot(&mut self, slot: usize) {
        let Some(header) = self.header else { return };
        let Some(Some(sb)) = self.slots.get_mut(slot) else { return };
        let Some(meta) = sb.pending.take() else { return };
        let (cb, db, mb, ob) = (
            header.color_bytes(),
            header.depth_bytes(),
            header.motion_bytes(),
            header.output_bytes(),
        );
        let total = cb + db + mb + ob;
        // SAFETY: ring slot has aged `RING_SLOTS` frames since submission; staging is host-visible.
        let src = unsafe { std::slice::from_raw_parts(sb.alloc.mapped, total) };
        let frame = CapturedFrame {
            meta,
            color: src[..cb].to_vec(),
            depth: src[cb..cb + db].to_vec(),
            motion: src[cb + db..cb + db + mb].to_vec(),
            reference_output: src[cb + db + mb..total].to_vec(),
        };
        if let Some(tx) = &self.tx
            && tx.send(frame).is_err()
        {
            self.failed = true;
        }
        if self.queued >= self.target_frames
            && self.slots.iter().all(|s| s.as_ref().is_none_or(|b| b.pending.is_none()))
        {
            self.tx = None;
            if let Some(w) = self.writer.take() {
                let _ = w.join();
            }
        }
    }

    fn record_frame(
        &mut self,
        cmd: VkCommandBuffer,
        color: &Image,
        depth: &Image,
        motion: &Image,
        output: &Image,
        meta: FrameMeta,
    ) {
        if self.failed {
            return;
        }
        let slot = self.next_slot % RING_SLOTS;
        self.collect_slot(slot);
        if self.queued >= self.target_frames {
            self.next_slot += 1;
            return;
        }
        if self.on_measured && !crate::frame::benchmark_measured_active() {
            return;
        }
        self.seen += 1;
        if self.seen <= self.skip_frames {
            return;
        }
        let (Some((cf, ca, cbpp)), Some((df, da, dbpp)), Some((mf, ma, mbpp)), Some((of, oa, obpp))) = (
            ffx_to_vk(&color.description),
            ffx_to_vk(&depth.description),
            ffx_to_vk(&motion.description),
            ffx_to_vk(&output.description),
        ) else {
            return;
        };
        let wanted = FileHeader {
            render_size: [color.description[2], color.description[3]],
            output_size: [output.description[2], output.description[3]],
            color_format: cf,
            depth_format: df,
            depth_aspect: da,
            motion_format: mf,
            output_format: of,
            upscaler_flags: meta.flags,
            frame_count: 0,
            color_bpp: cbpp,
            depth_bpp: dbpp,
            motion_bpp: mbpp,
            output_bpp: obpp,
        };
        if let Some(existing) = self.header {
            if existing != wanted {
                self.queued = self.target_frames;
                return;
            }
        } else {
            if let Err(why) = self.start_writer(wanted) {
                tracing::warn!(%why, "Upscaler capture: could not start writer");
                self.failed = true;
                return;
            }
            self.header = Some(wanted);
        }
        let header = self.header.unwrap();
        let (cb, db, mb, ob) = (
            header.color_bytes(),
            header.depth_bytes(),
            header.motion_bytes(),
            header.output_bytes(),
        );
        let total = (cb + db + mb + ob) as u64;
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
                    tracing::warn!(%why, "Upscaler capture: staging buffer alloc failed");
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
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: aspect,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: VkOffset3D::default(),
            imageExtent: VkExtent3D {
                width: size[0],
                height: size[1],
                depth: 1,
            },
        };
        crate::d3d12x::sync::memory_barrier(cmd);
        for (img, r) in [
            (color.image, region(0, ca, header.render_size)),
            (depth.image, region(cb, da, header.render_size)),
            (motion.image, region(cb + db, ma, header.render_size)),
            (output.image, region(cb + db + mb, oa, header.output_size)),
        ] {
            let info = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: img,
                srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                dstBuffer: sb.alloc.buffer,
                regionCount: 1,
                pRegions: &r,
            };
            // SAFETY: recording command buffer; images are in GENERAL and staging buffer is live.
            unsafe { (self.ctx.dev.cmd_copy_image_to_buffer2)(cmd, &info) };
        }
        sb.pending = Some(meta);
        self.queued += 1;
        self.next_slot += 1;
    }
}

static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

/// Records pre-upscale inputs and reference output into the configured `.pvup` file if armed.
pub fn record(
    cmd: VkCommandBuffer,
    color: &Image,
    depth: &Image,
    motion: &Image,
    output: &Image,
    meta: FrameMeta,
) {
    let Some(cfg) = crate::settings::settings().upscaler_capture.as_ref() else {
        return;
    };
    let Some(vk) = backend::get() else { return };
    let mut guard = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    let rec = guard.get_or_insert_with(|| Recorder::new(vk.ctx, cfg));
    rec.record_frame(cmd, color, depth, motion, output, meta);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pvup_header_and_frame_meta_binary_round_trip() {
        let hdr = FileHeader {
            render_size: [1706, 960],
            output_size: [2560, 1440],
            color_format: VK_R16G16B16A16_SFLOAT as VkFormat,
            depth_format: VK_D32_SFLOAT as VkFormat,
            depth_aspect: VK_IMAGE_ASPECT_DEPTH_BIT,
            motion_format: VK_R16G16_SFLOAT as VkFormat,
            output_format: VK_R16G16B16A16_SFLOAT as VkFormat,
            upscaler_flags: 0x19,
            frame_count: 60,
            color_bpp: 8,
            depth_bpp: 4,
            motion_bpp: 4,
            output_bpp: 8,
        };
        let decoded = FileHeader::from_bytes(&hdr.to_bytes()).expect("valid PVUP header");
        assert_eq!(decoded.render_size, [1706, 960]);
        assert_eq!(decoded.output_size, [2560, 1440]);
        assert_eq!(decoded.color_bpp, 8);
        assert_eq!(decoded.motion_bpp, 4);
        assert_eq!(decoded.output_bpp, 8);
        assert_eq!(decoded.frame_count, 60);

        let meta = FrameMeta {
            render_size: [1706, 960],
            output_size: [2560, 1440],
            jitter: [0.25, -0.375],
            motion_scale: [-1706.0, -960.0],
            frame_ms: 16.667,
            pre_exposure: 1.0,
            near: 0.1,
            far: 10000.0,
            fov: 1.047,
            reset: 1,
            flags: 0x19,
        };
        let dec_meta = FrameMeta::from_bytes(&meta.to_bytes());
        assert_eq!(dec_meta.jitter, meta.jitter);
        assert_eq!(dec_meta.motion_scale, meta.motion_scale);
        assert_eq!(dec_meta.reset, 1);
    }
}
