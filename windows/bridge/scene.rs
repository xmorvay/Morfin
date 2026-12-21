//! One optional replay at a time. A request is serviced on the present thread,
//! copies are recorded on the original list and consumed only after retirement.
use super::{HostList, LIST_MOST, Root, State, This};
use crate::{
    barriers,
    descriptor::View,
    host::{host, transition},
    hostmem::Pool,
    resource,
};
use pengvin_vk::vk::interop::{Geometry, Presenter, SceneTexture, Surface, VertexLayout};
use std::sync::{
    Mutex, OnceLock,
    atomic::{
        AtomicBool,
        Ordering::{Acquire, Release},
    },
};
use windows::Win32::Graphics::Direct3D12::*;

// A bounded check. No per-frame readbacks or indefinite allocation growth.
const SAMPLES: u32 = 3;
const SPACING: u64 = 120;
static RECORDING: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(true);
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static COMPLETED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static SLOT: Mutex<Slot> = Mutex::new(Slot::Empty);
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    Material,
    Volume,
}
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        if std::env::var("MORFIN_VK_COMPOSE").as_deref() != Ok("1") {
            return Mode::Off;
        }
        match std::env::var("MORFIN_VK_WORLD").as_deref() {
            Ok("1") => Mode::Material,
            Ok("volume") => Mode::Volume,
            _ => Mode::Off,
        }
    })
}
pub(crate) fn enabled() -> bool {
    mode() != Mode::Off
}

type Key = (usize, u64);
fn key(list: &HostList) -> Key {
    (std::ptr::from_ref(list) as usize, list.id())
}
enum Slot {
    Empty,
    Want(Surface),
    Ready(SceneTexture),
    Recording(Key, bool),
    Retired(Packet),
    Working,
    Done,
}
fn slot() -> std::sync::MutexGuard<'static, Slot> {
    SLOT.lock().unwrap_or_else(|p| p.into_inner())
}

struct Packet {
    material: SceneTexture,
    buffer: ID3D12Resource,
    frame: u64,
    stride: u32,
    layout: VertexLayout,
    instances: u32,
    base: i32,
    wide: bool,
    vertex_bytes: usize,
    index_bytes: usize,
    binding: (u32, usize),
}
struct Pending(Option<Packet>);
impl Drop for Pending {
    fn drop(&mut self) {
        let Some(packet) = self.0.take() else { return };
        let mut state = slot();
        RECORDING.store(false, Release);
        *state = if matches!(*state, Slot::Recording(_, true)) {
            Slot::Retired(packet)
        } else {
            Slot::Ready(packet.material)
        };
    }
}

// A reset can discard an unsubmitted list. Never use bytes from that case.
pub(crate) fn submitted(list: &HostList) {
    if !RECORDING.load(Acquire) {
        return;
    }
    if let Slot::Recording(id, ran) = &mut *slot() {
        if *id == key(list) {
            *ran = true
        }
    }
}

impl Packet {
    fn replay(&self, stage: &mut Presenter) -> Result<(), String> {
        let length = self.vertex_bytes + self.index_bytes;
        let mut data = std::ptr::null_mut();
        // SAFETY: the originating list has retired. The readback heap is
        // coherent, the buffer is held, and no pointer survives Unmap.
        unsafe {
            self.buffer.Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: length,
                }),
                Some(&mut data),
            )
        }
        .map_err(|e| e.to_string())?;
        if data.is_null() {
            return Err("empty readback".into());
        }
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) };
        let (vertices, indices) = bytes.split_at(self.vertex_bytes);
        let result = unsafe {
            stage.draw_scene(
                &self.material,
                Geometry {
                    vertices,
                    indices,
                    stride: self.stride,
                    layout: self.layout,
                    base: self.base,
                    wide: self.wide,
                },
            )
        };
        unsafe { self.buffer.Unmap(0, Some(&D3D12_RANGE::default())) }
        let report = result?;
        tracing::info!(frame=self.frame,layout=?self.layout,source_instances=self.instances,texture=?self.material.shape(),binding=?self.binding,geometry_bytes=length,?report,
            "Morfin: PengVIn Vulkan indexed draw completed offscreen");
        Ok(())
    }
}

pub(crate) fn present(device: &ID3D12Device, stage: &mut Presenter) {
    if !enabled() {
        return;
    }
    let work = {
        let mut state = slot();
        if matches!(*state, Slot::Empty | Slot::Ready(_)) {
            // Use the host's continuous 3D-world detector. Loading screens
            // can briefly have a depth buffer and draw real geometry.
            let available = super::world_drawn_for().is_some_and(|dt| dt.as_secs() >= 3)
                && crate::frame::current() >= NEXT.load(Acquire);
            BUSY.store(!available, Release);
            return;
        }
        if !matches!(*state, Slot::Want(_) | Slot::Retired(_)) {
            return;
        }
        std::mem::replace(&mut *state, Slot::Working)
    };
    let next = match work {
        Slot::Want(desc) => match stage.scene_texture(device, desc) {
            Ok(image) => {
                tracing::info!(?desc, "Morfin: shared scene texture ready");
                Slot::Ready(image)
            }
            Err(error) => {
                tracing::warn!(%error,"Morfin: shared scene texture unavailable");
                Slot::Done
            }
        },
        Slot::Retired(packet) => match packet.replay(stage) {
            Ok(()) if COMPLETED.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1 < SAMPLES => {
                NEXT.store(packet.frame.saturating_add(SPACING), Release);
                Slot::Ready(packet.material)
            }
            result => {
                if let Err(error) = result {
                    tracing::warn!(%error,"Morfin: indexed replay skipped")
                }
                stage.release_scene();
                tracing::info!(
                    completed = COMPLETED.load(Acquire),
                    "Morfin: world sample finished, releasing shared resources"
                );
                Slot::Done
            }
        },
        _ => unreachable!(),
    };
    *slot() = next;
}

pub(super) fn indexed(
    s: &State,
    list: &HostList,
    indices: u32,
    instances: u32,
    first: u32,
    base: i32,
) {
    if BUSY.load(Acquire)
        || s.depth == 0
        || s.topology != 4
        || instances == 0
        || (mode() == Mode::Material && instances != 1)
        || indices < 60
        || indices % 3 != 0
        || !matches!(s.index.format, 42 | 57)
    {
        return;
    }
    let Some(p) = crate::pipeline::peek_host_pipeline(s.pipeline as This) else {
        return;
    };
    let volume = mode() == Mode::Volume;
    let format = if volume { 10 } else { 6 };
    let Some(pos) = p
        .inputs
        .iter()
        .find(|v| v.format == format && v.offset == 0 && v.slot < 32)
    else {
        return;
    };
    let v = s.vertex[pos.slot as usize];
    if v.size > 4 * 1024 * 1024 || !(8..=256).contains(&v.stride) || v.size < v.stride * 3 {
        return;
    }
    let layout = if volume {
        if p.inputs.len() != 1 || v.stride != 8 {
            return;
        }
        VertexLayout::VolumeHalf4
    } else {
        let Some(uv) = p.inputs.iter().find(|t| {
            t.slot == pos.slot && t.format == 16 && t.offset >= 12 && t.offset <= v.stride - 8
        }) else {
            return;
        };
        VertexLayout::PositionUv { uv: uv.offset }
    };
    let wide = s.index.format == 42;
    let size = if wide { 4u64 } else { 2u64 };
    let skip = u64::from(first) * size;
    let bytes = u64::from(indices) * size;
    if skip + bytes > u64::from(s.index.size) || bytes > 1024 * 1024 {
        return;
    }
    let bound = |index: bool, addr: u64, len: u32| {
        let (_, shadow, _, _) = s
            .input_copies
            .iter()
            .find(|(i, _, a, n)| *i == index && *a == addr && *n == u64::from(len))?;
        if shadow.left(addr) < u64::from(len) {
            return None;
        }
        Some((&shadow.buffer, shadow.offset_in(addr)?))
    };
    let Some((vb, vo)) = bound(false, v.address, v.size) else {
        return;
    };
    let Some((ib, io)) = bound(true, s.index.address, s.index.size) else {
        return;
    };
    let Some(host) = host() else { return };
    for stage in &p.stages {
        for t in &stage.plan.tables {
            let Some(&Root::Table(addr)) = s.roots_ref(false).get(usize::from(t.slot)) else {
                continue;
            };
            for (k, n) in t.named.iter().take(LIST_MOST as usize).enumerate() {
                if n.is_none() {
                    continue;
                }
                let Some(handle) = addr.checked_add(k as u64 * 32) else {
                    continue;
                };
                let Some(View::Shader(res, view)) = crate::descriptor::view(handle) else {
                    continue;
                };
                if res == s.depth || s.targets.contains(&res) {
                    continue;
                }
                let Some(pin) = resource::held_texture(res) else {
                    continue;
                };
                let Some(tx) = resource::host_copy_made(pin.get()) else {
                    continue;
                };
                let d = unsafe { tx.texture.GetDesc() };
                if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                    || d.SampleDesc.Count != 1
                    || d.DepthOrArraySize != 1
                    || !(1..=2048).contains(&d.Width)
                    || !(1..=2048).contains(&d.Height)
                    || (volume && (d.Width < 320 || d.Height < 180 || d.Format.0 != 28))
                    || !matches!(d.Format.0, 24 | 28 | 87)
                    || view.is_some_and(|v| v[0] != d.Format.0 as u32 || v[1] != 4 || v[4] != 0)
                {
                    continue;
                }
                let desc = Surface {
                    width: d.Width as u32,
                    height: d.Height,
                    dxgi_format: d.Format.0 as u32,
                };
                let mut bracket = None;
                if tx.rest().is_none() {
                    let Some(layout) = list.layout_of_now(&tx, 0) else {
                        continue;
                    };
                    if !barriers::holds(layout, barriers::ACCESS_SHADER_RESOURCE) {
                        continue;
                    }
                    if !barriers::holds(layout, barriers::ACCESS_COPY_SOURCE) {
                        let [mut a, mut b] = barriers::around(
                            &tx.texture,
                            [0; 6],
                            layout,
                            barriers::ACCESS_COPY_SOURCE,
                        );
                        a.access[0] = barriers::ACCESS_SHADER_RESOURCE;
                        b.access[1] = barriers::ACCESS_SHADER_RESOURCE;
                        bracket = Some((a, b));
                    }
                } else if tx
                    .rest()
                    .is_some_and(|r| r & D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32 == 0)
                {
                    continue;
                }
                let material = {
                    let mut current = slot();
                    match &*current {
                        Slot::Empty => {
                            *current = Slot::Want(desc);
                            BUSY.store(true, Release);
                            return;
                        }
                        Slot::Ready(m) if m.shape() != desc => continue,
                        Slot::Ready(_) => {}
                        _ => return,
                    }
                    let Slot::Ready(material) =
                        std::mem::replace(&mut *current, Slot::Recording(key(list), false))
                    else {
                        unreachable!()
                    };
                    BUSY.store(true, Release);
                    material
                };
                let Some(buffer) =
                    host.read_back_buffer(Pool::Diagnostics, u64::from(v.size) + bytes)
                else {
                    *slot() = Slot::Done;
                    return;
                };
                list.uses(pin.get(), &tx, barriers::ACCESS_COPY_SOURCE);
                list.flush_pending_barriers();
                if let Some((a, _)) = &bracket {
                    barriers::record_textures(&list.list, std::slice::from_ref(a))
                }
                // SAFETY: exact same view and sample count. Only the requested mip is copied.
                // Both geometry bindings are still those resolved by prepare_with.
                unsafe {
                    let dst = material.resource();
                    list.list.ResourceBarrier(&[transition(
                        dst,
                        D3D12_RESOURCE_STATE_COMMON,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                    let location = |p: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(p),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    };
                    list.list.CopyTextureRegion(
                        &location(dst),
                        0,
                        0,
                        0,
                        &location(&tx.texture),
                        None,
                    );
                    list.list.ResourceBarrier(&[transition(
                        dst,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COMMON,
                    )]);
                    list.list
                        .CopyBufferRegion(&buffer, 0, vb, vo, u64::from(v.size));
                    list.list
                        .CopyBufferRegion(&buffer, u64::from(v.size), ib, io + skip, bytes);
                }
                if let Some((_, b)) = &bracket {
                    barriers::record_textures(&list.list, std::slice::from_ref(b))
                }
                let frame = crate::frame::current();
                RECORDING.store(true, Release);
                list.hold(Box::new(Pending(Some(Packet {
                    material,
                    buffer,
                    frame,
                    stride: v.stride,
                    layout,
                    instances,
                    base,
                    wide,
                    vertex_bytes: v.size as usize,
                    index_bytes: bytes as usize,
                    binding: (t.slot as u32, k),
                }))));
                tracing::info!(
                    frame,
                    indices,
                    ?desc,
                    "Morfin: indexed material snapshot recorded"
                );
                return;
            }
        }
    }
}

// The deferred local light pass samples the pre-light sRGB base colour at
// t73 in the pinned host. Do not use the swapchain as an albedo source.
pub(super) fn material(s: &State, list: &HostList, instances: u32) {
    use crate::rt::morfin_mesh;
    static WANT: OnceLock<bool> = OnceLock::new();
    if !*WANT.get_or_init(|| std::env::var("MORFIN_VK_WORLD").as_deref() != Ok("normals"))
        || instances == 0
        || s.depth == 0
        || s.topology != 4
    {
        return;
    }
    let Some(p) = crate::pipeline::peek_host_pipeline(s.pipeline as This) else {
        return;
    };
    if p.inputs.len() != 1 || p.inputs[0].format != 10 || p.inputs[0].offset != 0 {
        return;
    }
    let used = p.stages.iter().any(|stage| {
        stage
            .plan
            .tables
            .iter()
            .any(|t| t.slot == 0 && t.named.get(73).is_some_and(Option::is_some))
    });
    if !used {
        return;
    }
    let Some(&Root::Table(addr)) = s.roots_ref(false).first() else {
        return;
    };
    let Some(handle) = addr.checked_add(73 * 32) else {
        return;
    };
    let Some(View::Shader(res, Some(view))) = crate::descriptor::view(handle) else {
        return;
    };
    if res == s.depth || s.targets.contains(&res) || view[0] != 29 || view[1] != 4 || view[4] != 0 {
        return;
    }
    let Some(pin) = resource::held_texture(res) else {
        return;
    };
    let Some(tx) = resource::host_copy_made(pin.get()) else {
        return;
    };
    let d = unsafe { tx.texture.GetDesc() };
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.SampleDesc.Count != 1
        || d.DepthOrArraySize != 1
        || !(320..=4096).contains(&d.Width)
        || !(180..=4096).contains(&d.Height)
        || !matches!(d.Format.0, 27 | 29)
    {
        return;
    }
    // t73 is a bound SRV on this very draw. The pinned host's
    // barriers::side promotes shader reads to GENERIC_READ with COPY_SOURCE
    // and SYNC_COPY. Other lists can still be recording the producer, so
    // layout_of_now (last submitted state) is not this draw's actual state.
    // Never invent a transition from that stale layout. Skip host-owned
    // legacy textures, which do not follow the title's enhanced barriers.
    if tx.rest().is_some() {
        return;
    }
    let shape = Surface {
        width: d.Width as u32,
        height: d.Height,
        dxgi_format: 28,
    };
    let Some(buffer) = morfin_mesh::reserve_material(list, shape) else {
        return;
    };
    list.uses(pin.get(), &tx, barriers::ACCESS_COPY_SOURCE);
    list.flush_pending_barriers();
    // SAFETY: mip zero of an uncompressed single-sample texture. Row pitch
    // and allocation agree. The UAV-capable buffer promotes to COPY_DEST
    // and decays at the end of the submitted batch.
    unsafe {
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(buffer.as_ref()),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: shape.width,
                        Height: shape.height,
                        Depth: 1,
                        RowPitch: (shape.width * 4).next_multiple_of(256),
                    },
                },
            },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&tx.texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
    }
}
