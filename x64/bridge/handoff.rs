//! Opt-in, bounded mesh handoff. The prefix produces this draw's inputs.
//! The continuation starts with a one-command indirect D3D12 fallback.
//! Only a completed Vulkan draw with valid resources can suppress it.
use super::*;
use std::time::Instant;
use windows::core::Interface;

pub(crate) fn active() -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    *ACTIVE.get_or_init(|| {
        enabled()
            && std::env::var("MORFIN_MESH_HANDOFF").as_deref() == Ok("1")
            && std::env::var("MORFIN_VK_WORLD").as_deref() == Ok("native")
            && !color_probe()
            && live_materials().is_some_and(|s| (1..=3).contains(&s.len()))
    })
}

fn eligible(key: &str, formats: &[u32]) -> bool {
    eligible_for(key, formats, shared_mode() == Some(true))
}

fn eligible_for(key: &str, formats: &[u32], verifying: bool) -> bool {
    // Limit live experiments to measured, opaque G-buffer layouts.
    if !matches!(formats, [29, 28, 28, 28, 28 | 34, 28]) {
        return false;
    }
    matches!(
        key,
        "8931e09802ae50d9b890c8ee4d4f109f"
            | "4629667c8db832d46d80a7a0228595a1"
            | "ef1137b32f6e1eb8ea6b631d8eb502f4"
    ) || (verifying
        && matches!(
            key,
            "ed21e37f52cc92f3cc824d9b4f46b2e7"
                | "e765117d551d08e0cad8b22223820a2b"
                | "7e53b81b2925746d5a5ce9acb60e59e1"
        ))
}

use morfin_vk::vk::interop::MeshPlanes;

pub(super) fn shared_mode() -> Option<bool> {
    static MODE: OnceLock<Option<bool>> = OnceLock::new();
    *MODE.get_or_init(|| {
        (active() && std::env::var("MORFIN_MESH_SHARED").as_deref() == Ok("1"))
            .then(|| std::env::var("MORFIN_MESH_VERIFY").as_deref() != Ok("0"))
    })
}

// Validate every footprint before touching the live prefix. A failure
// leaves the original DispatchMesh and resource states intact.
fn record_shared(
    head: &HostList,
    tail: &HostList,
    list: &ID3D12GraphicsCommandList,
    probe: &Probe,
    gpu: &MeshPlanes,
) -> Option<()> {
    use crate::host::transition;
    let before = probe.before.as_ref()?;
    let device = &host()?.device;
    let [w, height] = probe.packet.size;
    let targets = || std::iter::once(&probe.tx).chain(&before.colors).enumerate();
    let mut regions = Vec::with_capacity(8);
    for (i, tx) in targets() {
        for sub in 0..if i == 0 { 2 } else { 1 } {
            let index = regions.len();
            let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut rows = 0;
            let mut bytes = 0;
            // SAFETY: validated single-sample targets, queried one plane at a time.
            unsafe {
                device.GetCopyableFootprints(
                    &tx.texture.GetDesc(),
                    sub,
                    1,
                    0,
                    Some(&mut fp),
                    Some(&mut rows),
                    Some(&mut bytes),
                    None,
                );
            }
            let (input, pitch) = gpu.plane(index, false)?;
            let (output, _) = gpu.plane(index, true)?;
            if fp.Footprint.Width != w
                || fp.Footprint.Height != height
                || fp.Footprint.Depth != 1
                || rows != height
                || bytes != u64::from(w) * if index == 1 { 1 } else { 4 }
                || bytes > u64::from(pitch)
            {
                return None;
            }
            fp.Footprint.RowPitch = pitch;
            regions.push((fp, input, output));
        }
    }
    if regions.len() != 8 {
        return None;
    }
    let resource = gpu.resource();
    head.flush_pending_barriers();
    for (commands, out, owner) in [(&head.list, false, head), (list, true, tail)] {
        let state = if out {
            D3D12_RESOURCE_STATE_COPY_SOURCE
        } else {
            D3D12_RESOURCE_STATE_COPY_DEST
        };
        let access = if out {
            barriers::ACCESS_COPY_DEST
        } else {
            barriers::ACCESS_COPY_SOURCE
        };
        owner.hold(Box::new(resource.clone()));
        // SAFETY: all footprints and barriers were checked above. The head
        // and tail retain both resources until their own completion fences.
        unsafe {
            commands.ResourceBarrier(&[transition(resource, D3D12_RESOURCE_STATE_COMMON, state)]);
        }
        let mut index = 0;
        for (i, tx) in targets() {
            owner.hold(Box::new(tx.clone()));
            let layout = barriers::state_layout(if i == 0 { super::super::DEPTH_WRITE } else { 4 });
            let [enter, exit] = barriers::around(&tx.texture, barriers::WHOLE, layout, access);
            barriers::record_textures(commands, &[enter]);
            for sub in 0..if i == 0 { 2 } else { 1 } {
                let (mut fp, input, output) = regions[index];
                fp.Offset = if out { output } else { input };
                index += 1;
                // SAFETY: borrowed COM references in ManuallyDrop fields.
                unsafe {
                    let buffer = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(resource),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: fp,
                        },
                    };
                    let image = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&tx.texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: sub,
                        },
                    };
                    let (src, dst) = if out {
                        (&buffer, &image)
                    } else {
                        (&image, &buffer)
                    };
                    commands.CopyTextureRegion(dst, 0, 0, 0, src, None);
                }
            }
            barriers::record_textures(commands, &[exit]);
        }
        unsafe {
            commands.ResourceBarrier(&[transition(resource, state, D3D12_RESOURCE_STATE_COMMON)]);
        }
    }
    Some(())
}

struct Transfers {
    _allocator: ID3D12CommandAllocator,
    command: ID3D12CommandList,
    planes: Vec<Upload>,
}
struct Upload {
    buffer: ID3D12Resource,
    pitch: usize,
    row: usize,
    height: usize,
}
impl Upload {
    fn fill(&self, pixels: &[u8]) -> Option<()> {
        if pixels.len() != self.height.checked_mul(self.row)? || self.pitch < self.row {
            return None;
        }
        let len = self.pitch.checked_mul(self.height)?;
        let mut addr = std::ptr::null_mut();
        // SAFETY: this upload belongs to an unsent copy list. No GPU uses it yet.
        unsafe {
            if len as u64 > self.buffer.GetDesc().Width {
                return None;
            }
            self.buffer
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut addr))
                .ok()?;
            if addr.is_null() {
                self.buffer.Unmap(0, None);
                return None;
            }
            for (y, row) in pixels.chunks_exact(self.row).enumerate() {
                std::ptr::copy_nonoverlapping(
                    row.as_ptr(),
                    addr.cast::<u8>().add(self.pitch * y),
                    self.row,
                );
            }
            self.buffer
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: len }));
        }
        Some(())
    }
}

impl Transfers {
    fn record(head: &HostList, tail: &HostList, probe: &Probe) -> Option<Self> {
        let h = host()?;
        let before = probe.before.as_ref()?;
        let shared = probe.packet.mesh_depth.as_ref()?.planes.as_ref();
        if before.colors.len() != 6 || (shared.is_none() && before.reads.len() != 8) {
            return None;
        }
        let [w, height] = probe.packet.size;
        let ty = D3D12_COMMAND_LIST_TYPE_DIRECT;
        // SAFETY: a fresh allocator for this transfer, retained with the list.
        let allocator: ID3D12CommandAllocator =
            unsafe { h.device.CreateCommandAllocator(ty).ok()? };
        let list: ID3D12GraphicsCommandList =
            unsafe { h.device.CreateCommandList(0, ty, &allocator, None).ok()? };
        let mut planes = Vec::with_capacity(8);
        if let Some(gpu) = shared {
            record_shared(head, tail, &list, probe, gpu)?;
        } else {
            for (index, tx) in std::iter::once(&probe.tx).chain(&before.colors).enumerate() {
                let state = if index == 0 {
                    super::super::DEPTH_WRITE
                } else {
                    4
                };
                let [dst, restore] = barriers::around(
                    &tx.texture,
                    barriers::WHOLE,
                    barriers::state_layout(state),
                    barriers::ACCESS_COPY_DEST,
                );
                barriers::record_textures(&list, &[dst]);
                for sub in 0..if index == 0 { 2 } else { 1 } {
                    let plane = planes.len();
                    let mut footprint = before.reads[plane].1;
                    footprint.Offset = 0;
                    let shape = footprint.Footprint;
                    let row = w as usize * if plane == 1 { 1 } else { 4 };
                    if shape.Width != w
                        || shape.Height != height
                        || shape.Depth != 1
                        || (shape.RowPitch as usize) < row
                    {
                        return None;
                    }
                    let (buffer, _) =
                        tail.upload(h, u64::from(shape.RowPitch) * u64::from(height))?;
                    // SAFETY: these are borrowed COM references in ManuallyDrop fields.
                    // The original resources and the uploads live through completion.
                    // Use the exact GetCopyableFootprints result, including both DS planes.
                    unsafe {
                        let from = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&buffer),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                PlacedFootprint: footprint,
                            },
                        };
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&tx.texture),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                SubresourceIndex: sub,
                            },
                        };
                        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    }
                    planes.push(Upload {
                        buffer,
                        pitch: shape.RowPitch as usize,
                        row,
                        height: height as usize,
                    });
                }
                barriers::record_textures(&list, &[restore]);
            }
        }
        // SAFETY: the complete, single-use list has no open pass.
        unsafe {
            list.Close().ok()?;
        }
        Some(Self {
            _allocator: allocator,
            command: list.cast().ok()?,
            planes,
        })
    }
    fn fill(&self, mut pixels: &[u8]) -> Option<()> {
        for plane in &self.planes {
            let (src, rest) = pixels.split_at_checked(plane.row.checked_mul(plane.height)?)?;
            plane.fill(src)?;
            pixels = rest;
        }
        pixels.is_empty().then_some(())
    }
}

static FAILED: AtomicBool = AtomicBool::new(false);

type Expected = Arc<Mutex<Option<Vec<u8>>>>;

// Held by the continuation until its fence retires. Read AFTER the
// indirect fallback, so a second draw cannot silently change the result.
struct Verification {
    reads: Vec<Readback>,
    expected: Expected,
    frame: u64,
    key: String,
    size: [u32; 2],
}
impl Drop for Verification {
    fn drop(&mut self) {
        let Some(expected) = self
            .expected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return;
        };
        let confirmed =
            pack_planes(&self.reads, self.size, 6).is_some_and(|actual| actual == expected);
        if !confirmed {
            FAILED.store(true, Release);
        }
        tracing::info!(
            frame = self.frame,
            key = self.key,
            confirmed,
            planes = 8,
            "Morfin: retired Vulkan mesh output"
        );
    }
}
const MAX_DRAWS: usize = 4;
pub(crate) fn batch_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if shared_mode().is_some() {
            std::env::var("MORFIN_MESH_BATCH")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1usize)
                .clamp(1, MAX_DRAWS)
        } else {
            1
        }
    })
}
struct Work {
    expected: Expected,
    recorded: bool,
    probe: Option<Box<Probe>>,
    copies: Transfers,
    fence: ID3D12Fence,
}

pub(crate) struct Fallback {
    count: usize,
    issued: std::cell::Cell<usize>,
    job: Arc<Mutex<Option<Work>>>,
    signature: ID3D12CommandSignature,
    args: ID3D12Resource,
}
impl Fallback {
    fn new(tail: &HostList, x: u32, job: Arc<Mutex<Option<Work>>>) -> Option<Self> {
        let h = host()?;
        let (args, p) = tail.upload(h, (4 + MAX_DRAWS * 12) as u64)?;
        if p.is_null() {
            return None;
        }
        let arg = D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
            ..Default::default()
        };
        let desc = D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: 12,
            NumArgumentDescs: 1,
            pArgumentDescs: &arg,
            NodeMask: 0,
        };
        let mut signature: Option<ID3D12CommandSignature> = None;
        // SAFETY: the first DWORD is the command count. The following
        // twelve bytes match D3D12_DISPATCH_MESH_ARGUMENTS. No roots change.
        unsafe {
            std::ptr::copy_nonoverlapping([1u32, x, 1, 1].as_ptr().cast::<u8>(), p, 16);
            h.device
                .CreateCommandSignature(&desc, None, &mut signature)
                .ok()?;
        }
        Some(Self {
            count: 1,
            issued: std::cell::Cell::new(0),
            job,
            signature: signature?,
            args,
        })
    }
    // Only the thin translator can extend a recorded prefix. It has not
    // submitted either list and admits no intervening draw, target change,
    // query, queue wait or barrier. Fallbacks keep the original game order.
    pub(crate) fn append(
        &mut self,
        s: &mut State,
        head: &HostList,
        tail: &HostList,
        x: u32,
    ) -> Option<()> {
        if self.count >= batch_limit()
            || self.count != self.issued.get()
            || !(1..=65535).contains(&x)
            || tail.queries().open()
            || s.masked_out()
            || FAILED.load(Acquire)
        {
            return None;
        }
        let mut guard = self.job.lock().unwrap_or_else(|e| e.into_inner());
        let first = guard.as_mut()?.probe.as_mut()?;
        let mut same = false;
        morfin_world::with_key(s.pipeline as This, |k| same = k == first.name);
        if !same || s.prepare_for(tail, true).is_none() {
            return None;
        }
        let next = prepare_mesh(s, head, &first.name, x, Some(first))?;
        let before = first.before.as_ref()?;
        let colors = &next.before.as_ref()?.colors;
        let base = first.packet.mesh_depth.as_mut()?;
        let depth = next.packet.mesh_depth.as_ref()?;
        if !Arc::ptr_eq(&first.tx, &next.tx)
            || colors.len() != before.colors.len()
            || !colors
                .iter()
                .zip(&before.colors)
                .all(|(a, b)| Arc::ptr_eq(a, b))
            || first.packet.size != next.packet.size
            || base.colors != depth.colors
            || base.planes.is_none()
            || depth.resident.is_none()
            || next.mesh_read.is_some()
            || !next.packet.heaps.feedback
            || next.packet.textures.is_empty()
        {
            return None;
        }
        // One shared count controls every indirect command. Only its argument
        // offset changes, so validation cannot suppress part of a batch.
        let off = 4 + self.count * 12;
        let mut ptr = std::ptr::null_mut();
        unsafe {
            self.args
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut ptr))
                .ok()?;
            if ptr.is_null() {
                self.args.Unmap(0, None);
                return None;
            }
            std::ptr::copy_nonoverlapping(
                [x, 1, 1].as_ptr().cast::<u8>(),
                ptr.cast::<u8>().add(off),
                12,
            );
            self.args.Unmap(
                0,
                Some(&D3D12_RANGE {
                    Begin: off,
                    End: off + 12,
                }),
            );
        }
        census(s, x);
        base.following.push(next.packet);
        self.count += 1;
        Some(())
    }
    pub(crate) fn record(&self, tail: &HostList) {
        // SAFETY: the original PSO, descriptors and targets have been rebound
        // on the new list. The count remains one until a validated transfer.
        unsafe {
            tail.list.ExecuteIndirect(
                &self.signature,
                1,
                &self.args,
                4 + 12 * self.issued.get() as u64,
                &self.args,
                0,
            )
        };
        if self.issued.get() == 0 {
            tail.hold(Box::new((self.args.clone(), self.signature.clone())));
        }
        self.issued.set(self.issued.get() + 1);
    }
    pub(crate) fn finish(self, tail: &HostList) {
        if self.issued.get() != self.count {
            return;
        }
        if self.count > 1 {
            tracing::info!(draws = self.count, "Morfin: sealed contiguous mesh batch");
        }
        let mut lock = self.job.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = lock.as_mut() else { return };
        let Some(probe) = work.probe.as_ref() else {
            return;
        };
        let Some(before) = probe.before.as_ref() else {
            return;
        };
        if probe
            .packet
            .mesh_depth
            .as_ref()
            .and_then(|m| m.planes.as_ref())
            .is_some_and(|p| !p.verify())
        {
            work.recorded = true;
        } else if let Some(reads) = read_planes(tail, &probe.tx, &before.colors) {
            tail.hold(Box::new(Verification {
                reads,
                expected: work.expected.clone(),
                frame: probe.frame,
                key: probe.name.clone(),
                size: probe.packet.size,
            }));
            work.recorded = true;
        }
    }
}

fn id(list: &HostList) -> usize {
    (*list.list).as_raw() as usize
}
struct Entry {
    head: usize,
    tail: usize,
    head_owner: Weak<()>,
    tail_owner: Weak<()>,
    work: Weak<Mutex<Option<Work>>>,
    args: ID3D12Resource,
}
static WAITING: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

// Count real six-target mesh calls separately from successful transfers.
// One event per unique pipeline lets us distinguish a new fixed state with
// identical shader stages from a material that the camera never encountered.
fn census(s: &State, groups: u32) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("MORFIN_MESH_AUDIT").as_deref() == Ok("1")) {
        return;
    }
    #[derive(Default)]
    struct Counts {
        keys: HashSet<String>,
        calls: u64,
        selected: u64,
        next: u64,
    }
    static STATS: OnceLock<Mutex<Counts>> = OnceLock::new();
    let this = s.pipeline as This;
    morfin_world::with_key(this, |key| {
        let frame = crate::frame::current();
        let mut data = STATS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        data.calls += 1;
        let selected = live_materials().is_some_and(|keys| keys.contains(key));
        data.selected += u64::from(selected);
        if data.keys.len() < 4096 && !data.keys.contains(key) {
            data.keys.insert(key.to_owned());
            if let Some((mesh, pixel)) = morfin_world::stage_hashes(this) {
                tracing::info!(
                    frame,
                    key,
                    mesh,
                    pixel,
                    groups,
                    selected,
                    "Morfin: mesh pipeline observed"
                );
            }
        }
        if frame >= data.next {
            data.next = frame.saturating_add(300);
            tracing::info!(
                frame,
                calls = data.calls,
                selected = data.selected,
                distinct = data.keys.len(),
                "Morfin: six target mesh totals"
            );
        }
    });
}

pub(crate) fn capture(s: &mut State, head: &HostList, x: u32) -> Option<Box<Probe>> {
    if FAILED.load(Acquire) || head.compute || !(1..=65535).contains(&x) || s.targets.len() != 6 {
        return None;
    }
    census(s, x);
    // Never split an occlusion query. Log each excluded material just once,
    // so a missed sample can be distinguished from an absent pipeline.
    if head.queries().open() {
        static TRACE: OnceLock<bool> = OnceLock::new();
        if *TRACE.get_or_init(|| std::env::var("MORFIN_DRAW_TRACE").as_deref() == Ok("1")) {
            morfin_world::with_key(s.pipeline as This, |key| {
                if live_materials().is_some_and(|keys| keys.contains(key)) {
                    static BLOCKED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
                    let mut skip = BLOCKED
                        .get_or_init(Default::default)
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if !skip.contains(key) {
                        skip.insert(key.to_owned());
                        tracing::info!(
                            key,
                            groups = x,
                            frame = crate::frame::current(),
                            "Morfin: keeping queried mesh on host"
                        );
                    }
                }
            });
        }
        return None;
    }
    let probe = before_draw(s, head, Call::Mesh(x))?;
    let mesh = probe.packet.mesh_depth.as_ref()?;
    if !eligible(&probe.name, &mesh.colors)
        || !probe.packet.heaps.feedback
        || mesh.resident.is_none()
        || probe.packet.textures.is_empty()
    {
        return None;
    }
    Some(probe)
}

pub(crate) fn arm(probe: Box<Probe>, head: &HostList, tail: &HostList, x: u32) -> Option<Fallback> {
    let copies = Transfers::record(head, tail, &probe)?;
    // SAFETY: a private single-use completion fence, initially unsignaled.
    let fence = unsafe { host()?.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()? };
    tracing::info!(
        frame = probe.frame,
        key = probe.name,
        shared = shared_mode().is_some(),
        verify = shared_mode().unwrap_or(true),
        "Morfin: mesh handoff armed"
    );
    let work = Arc::new(Mutex::new(Some(Work {
        expected: Default::default(),
        recorded: false,
        probe: Some(probe),
        copies,
        fence,
    })));
    let fallback = Fallback::new(tail, x, work.clone())?;
    let mut pending = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    pending.retain(|entry| entry.work.strong_count() != 0);
    let head_owner = Arc::new(());
    let tail_owner = Arc::new(());
    pending.push(Entry {
        head_owner: Arc::downgrade(&head_owner),
        tail_owner: Arc::downgrade(&tail_owner),
        head: id(head),
        tail: id(tail),
        work: Arc::downgrade(&work),
        args: fallback.args.clone(),
    });
    drop(pending);
    head.hold(Box::new((head_owner, work.clone())));
    tail.hold(Box::new((tail_owner, work)));
    Some(fallback)
}

fn wait(queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: u64) -> Option<()> {
    use windows::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{CreateEventW, WaitForSingleObject},
    };
    // SAFETY: the fence belongs to one prefix. The auto-reset event is
    // private to this wait, and is closed on success, timeout or failure.
    unsafe {
        queue.Signal(fence, value).ok()?;
        match fence.GetCompletedValue() {
            u64::MAX => return None,
            v if v >= value => return Some(()),
            _ => {}
        }
        let event = CreateEventW(None, false, false, None).ok()?;
        let done = fence.SetEventOnCompletion(value, event).is_ok()
            && WaitForSingleObject(event, 350) == WAIT_OBJECT_0;
        let _ = CloseHandle(event);
        if !done {
            return None;
        }
        let completed = fence.GetCompletedValue();
        (completed != u64::MAX && completed >= value).then_some(())
    }
}

fn run(queue: &ID3D12CommandQueue, work: &mut Work, args: &ID3D12Resource) -> Option<()> {
    if !work.recorded || FAILED.load(Acquire) {
        return None;
    }
    let begin = Instant::now();
    wait(queue, &work.fence, 1)?;
    let prefix_us = begin.elapsed().as_micros() as u64;
    let Probe {
        mut packet,
        before,
        mesh_read,
        frame,
        name,
        ..
    } = *work.probe.take()?;
    let before = before?;
    let size = packet.size;
    let n = (size[0] as usize).checked_mul(size[1] as usize)?;
    if let Some(read) = mesh_read {
        read.resolve(&mut packet)?;
    }
    let depth = packet.mesh_depth.as_mut()?;
    let draws = 1 + depth.following.len();
    let shared = depth.planes.is_some();
    let verify = depth.planes.as_ref().is_none_or(|p| p.verify());
    let start = if verify {
        pack_planes(&before.reads, size, 6)?
    } else {
        Vec::new()
    };
    if !shared {
        depth.previous = start.clone();
    }
    let args_key = Arguments::from_draw(&packet);
    let render = Instant::now();
    let report = morfin_vk::vk::interop::render_mesh(&host()?.device, packet)
        .map_err(|error| tracing::warn!(frame,%error,"Morfin: mesh handoff draw failed"))
        .ok()?;
    let render_us = render.elapsed().as_micros() as u64;
    let resolve_us = (render.duration_since(begin).as_micros() as u64).saturating_sub(prefix_us);
    let access = report.access.as_ref()?;
    view_history()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(name.clone())
        .or_default()
        .update(args_key, &access.missing, frame);
    if report.default_table
        || access.invalid_sampler
        || !access.missing.is_empty()
        || report.pixels.len() != start.len()
    {
        tracing::info!(
            frame,
            key = name,
            missing = access.missing.len(),
            sampler_fault = access.invalid_sampler,
            "Morfin: incomplete handoff inputs"
        );
        return None;
    }
    let changed = if verify {
        let main = &report.pixels[5 * n..9 * n];
        let changed = main
            .chunks_exact(4)
            .zip(start[5 * n..9 * n].chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count();
        if changed == 0 {
            tracing::info!(frame, key = name, draws, "Morfin: no visible color change");
            return None;
        }
        if !shared {
            work.copies.fill(&report.pixels)?;
        }
        Some(changed)
    } else {
        None
    };
    let mut count = std::ptr::null_mut();
    // SAFETY: the fallback argument buffer belongs to the unsubmitted
    // continuation. Prefix and continuation are consecutive, single-use lists.
    unsafe {
        args.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut count))
            .ok()?;
        if count.is_null() {
            args.Unmap(0, None);
            return None;
        }
        count.cast::<u32>().write_unaligned(0);
        args.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 4 }));
        crate::residency::execute(queue, &[Some(work.copies.command.clone())]);
    }
    if verify {
        crate::capture::mesh_mask(
            &name,
            frame,
            size,
            &start[5 * n..9 * n],
            &report.pixels[5 * n..9 * n],
        );
        *work.expected.lock().unwrap_or_else(|e| e.into_inner()) = Some(report.pixels);
    }
    tracing::info!(
        frame,
        key = name,
        changed,
        draws,
        shared,
        verify,
        prefix_us,
        resolve_us,
        render_us,
        total_us = begin.elapsed().as_micros() as u64,
        "Morfin: Vulkan mesh output submitted instead of host dispatch"
    );
    Some(())
}

// Split only at a known pair of adjacent host lists. A discarded, repeated,
// reordered or separately submitted pair retains its original draw.
fn location(ids: &[usize], head: usize, tail: usize) -> Option<usize> {
    if head == tail || ids.iter().filter(|&&v| v == head || v == tail).count() != 2 {
        return None;
    }
    ids.windows(2)
        .position(|pair| pair == [head, tail])
        .map(|p| p + 1)
}

pub(crate) fn execute(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    let submit = |batch: &[Option<ID3D12CommandList>]| {
        // SAFETY: caller is the host graphics submission path. Sub-slices
        // retain the same order, queue and lifetime as the original batch.
        unsafe { crate::residency::execute(queue, batch) };
    };
    if !active() {
        return submit(lists);
    }
    let mut pending = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    if pending.is_empty() {
        drop(pending);
        return submit(lists);
    }
    let ids: Vec<_> = lists
        .iter()
        .map(|v| v.as_ref().map_or(0, |v| v.as_raw() as usize))
        .collect();
    let mut jobs = Vec::new();
    pending.retain(|entry| {
        if entry.head_owner.upgrade().is_none() || entry.tail_owner.upgrade().is_none() {
            return false;
        }
        let Some(job) = entry.work.upgrade() else {
            return false;
        };
        if let Some(index) = location(&ids, entry.head, entry.tail) {
            jobs.push((index, job, entry.args.clone()));
            return false;
        }
        !ids.contains(&entry.head) && !ids.contains(&entry.tail)
    });
    drop(pending);
    jobs.sort_by_key(|v| v.0);
    let mut from = 0;
    for (index, job, args) in jobs {
        if index <= from {
            continue;
        }
        submit(&lists[from..index]);
        from = index;
        let mut guard = job.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(work) = guard.as_mut() {
            let frame = work.probe.as_ref().map(|p| p.frame);
            if run(queue, work, &args).is_none() {
                tracing::info!(?frame, "Morfin: preserving host mesh draw");
            }
        }
    }
    submit(&lists[from..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missed_mesh_input_has_a_bounded_retry_budget() {
        assert_eq!(attempt_limit(8, false, 0), 8);
        assert_eq!(attempt_limit(8, false, 2), 10);
        assert_eq!(attempt_limit(8, false, 255), 16);
        assert_eq!(attempt_limit(8, true, 255), 24);
    }
    #[test]
    fn handoff_requires_a_unique_ordered_boundary() {
        assert_eq!(location(&[1, 2, 3, 4], 2, 3), Some(2));
        for ids in [&[2, 2, 3][..], &[2, 3, 3], &[3, 2], &[2], &[2, 1, 3], &[]] {
            assert_eq!(location(ids, 2, 3), None);
        }
    }
    #[test]
    fn handoff_mip_variants_require_verified_shared_planes() {
        let formats = [29, 28, 28, 28, 28, 28];
        for name in [
            "ed21e37f52cc92f3cc824d9b4f46b2e7",
            "e765117d551d08e0cad8b22223820a2b",
            "7e53b81b2925746d5a5ce9acb60e59e1",
        ] {
            assert!(eligible_for(name, &formats, true));
            assert!(!eligible_for(name, &formats, false));
            assert!(!eligible_for(name, &formats[..5], true));
        }
        assert!(!eligible_for("unknown", &formats, true));
    }

    #[test]
    fn handoff_rejects_unmeasured_attachments() {
        let key = "8931e09802ae50d9b890c8ee4d4f109f";
        assert!(eligible(key, &[29, 28, 28, 28, 34, 28]));
        assert!(!eligible(key, &[29, 28]));
        assert!(!eligible(key, &[28, 28, 28, 28, 34, 28]));
        assert!(!eligible("unknown", &[29, 28, 28, 28, 34, 28]));
    }
}
