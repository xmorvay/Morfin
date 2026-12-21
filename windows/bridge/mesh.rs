//! Snapshot the completed instance table before the host recycles it. Keep
//! geometry on the GPU. Each retained buffer has a recording and a present owner.
use super::*;
use crate::hostmem::Pool;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("MORFIN_VK_COMPOSE").as_deref() == Ok("1")
            && matches!(
                std::env::var("MORFIN_VK_WORLD").as_deref(),
                Ok("mesh" | "split" | "normals")
            )
    })
}
use pengvin_vk::vk::interop::{WORLD_GROUPS, WORLD_PACKET_BYTES as SIZE};
type Key = (usize, u64);
fn key(l: &HostList) -> Key {
    (std::ptr::from_ref(l) as usize, l.id())
}
use pengvin_vk::vk::interop::Surface;
type Buffer = Arc<ID3D12Resource>;
type Pending<T> = (Key, T, std::sync::Weak<Buffer>);
#[derive(Default)]
struct Bank {
    pool: Vec<Buffer>,
    pending: Vec<Pending<u32>>,
    latest: Option<(u32, Buffer)>,
    maps: Vec<Buffer>,
    textures: Vec<Pending<Surface>>,
    material: Option<(Surface, Buffer)>,
}
fn bank() -> std::sync::MutexGuard<'static, Bank> {
    static STATE: OnceLock<Mutex<Bank>> = OnceLock::new();
    STATE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}
// A weak recording (separate from the reusable buffer) expires on list
// reset, including lists discarded without being submitted.
fn reserve(pool: &mut Vec<Buffer>, size: u64) -> Option<Buffer> {
    if let Some(i) = pool.iter().position(|p| Arc::strong_count(p) == 1) {
        if unsafe { pool[i].GetDesc() }.Width >= size {
            return Some(pool[i].clone());
        }
        pool.swap_remove(i);
    }
    if pool.len() >= 5 {
        return None;
    }
    let buf = Arc::new(host()?.uav_buffer(Pool::Diagnostics, size)?);
    pool.push(buf.clone());
    Some(buf)
}
fn retain<T>(l: &HostList, tag: T, buf: &Buffer) -> Pending<T> {
    let r = Arc::new(buf.clone());
    let w = Arc::downgrade(&r);
    l.hold(Box::new(r));
    (key(l), tag, w)
}
pub(crate) fn reserve_material(l: &HostList, shape: Surface) -> Option<Buffer> {
    let mut s = bank();
    s.textures.retain(|(_, _, r)| r.strong_count() > 0);
    if s.textures.iter().any(|(id, _, _)| *id == key(l)) {
        return None;
    }
    let pitch = (shape.width * 4).next_multiple_of(256);
    let buf = reserve(&mut s.maps, u64::from(pitch) * u64::from(shape.height))?;
    s.textures.push(retain(l, shape, &buf));
    Some(buf)
}
pub(crate) fn submitted(l: &HostList) {
    let mut s = bank();
    let mut best = s.latest.take();
    let mut map = s.material.take();
    s.pending.retain(|(id, n, w)| {
        if *id != key(l) {
            return true;
        }
        if best.as_ref().is_none_or(|(old, _)| n > old)
            && let Some(buf) = w.upgrade()
        {
            best = Some((*n, (*buf).clone()))
        }
        false
    });
    s.textures.retain(|(id, shape, w)| {
        if *id != key(l) {
            return true;
        }
        if let Some(buf) = w.upgrade() {
            map = Some((*shape, (*buf).clone()))
        }
        false
    });
    s.latest = best;
    s.material = map;
}
pub(crate) fn take() -> (Option<Buffer>, Option<(Surface, Buffer)>) {
    let mut s = bank();
    (s.latest.take().map(|p| p.1), s.material.take())
}
struct Stats(ID3D12Resource, u64, u32);
impl Drop for Stats {
    fn drop(&mut self) {
        let mut ptr = std::ptr::null_mut();
        // SAFETY: the list has retired and this readback is never reused.
        unsafe {
            if self
                .0
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 16 }), Some(&mut ptr))
                .is_err()
                || ptr.is_null()
            {
                return;
            }
            let a = std::slice::from_raw_parts(ptr.cast::<u32>(), 4);
            tracing::info!(
                frame = self.1,
                instances = self.2,
                groups = a[0],
                triangles = a[1],
                valid = a[2],
                visible = a[3],
                overflow = a[0] > WORLD_GROUPS,
                "Morfin: mesh packet"
            );
            self.0.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}
pub(super) fn capture(l: &HostList, ready: &Ready, count: u32, gpu: u64, offset: u64) {
    static GATHER: OnceLock<Option<Pass>> = OnceLock::new();
    static I: AtomicU64 = AtomicU64::new(0);
    if count == 0 || count > 65535 || offset + 4 * u64::from(count) > pool_bytes() {
        return;
    }
    let Some(h) = host() else { return };
    let Some(c) = crate::dlssfg::morfin_camera() else {
        if I.fetch_add(1, Ordering::Relaxed) % 300 == 0 {
            tracing::warn!(count, "Morfin: missing camera at TLAS")
        }
        return;
    };
    let near = c.near.min(c.far);
    let far = c.near.max(c.far);
    let sy = (0.5 * c.fov_degrees.to_radians()).tan().recip();
    if !(near > 0.
        && far > near
        && far.is_finite()
        && sy > 0.
        && sy.is_finite()
        && (0.1..10.).contains(&c.aspect)
        && c.matrix.iter().flatten().all(|x| x.is_finite()))
    {
        return;
    }
    // Invalid viewports can be present during loading. Skip those frames.
    let axis = |i: usize| &c.matrix[i][..3];
    let dot = |i, j| axis(i).iter().zip(axis(j)).map(|(x, y)| x * y).sum::<f32>();
    if (0..3).any(|i| (dot(i, i) - 1.).abs() > 0.02 || (0..i).any(|j| dot(i, j).abs() > 0.02)) {
        return;
    }
    let Some(p) = GATHER.get_or_init(|| {
        pass(
            &h.device,
            "Morfin geometry",
            include_str!("mesh.hlsl"),
            &RootShape {
                constants: 24,
                srvs: 0,
                uavs: 3,
            },
        )
    }) else {
        return;
    };
    let buf = {
        let mut s = bank();
        s.pending.retain(|(_, _, w)| w.strong_count() > 0);
        if s.pending
            .iter()
            .any(|(k, n, _)| *k == key(l) && *n >= count)
        {
            return;
        }
        let Some(b) = reserve(&mut s.pool, SIZE) else {
            return;
        };
        s.pending.push(retain(l, count, &b));
        b
    };
    let mut constants = [0u32; 24];
    constants[..4].copy_from_slice(&[0, offset as u32, pool_bytes() as u32, WORLD_GROUPS]);
    for (v, f) in constants[4..20].iter_mut().zip(c.matrix.iter().flatten()) {
        *v = f.to_bits();
    }
    constants[20..].copy_from_slice(&[sy / c.aspect, sy, near, far].map(f32::to_bits));
    let i = I.fetch_add(1, Ordering::Relaxed);
    p.bind(l);
    // SAFETY: all three UAVs are alive through list retirement. The original
    // preparation pass populated both inputs on this list. Only u2 is written.
    unsafe {
        l.list.ResourceBarrier(&[uav_barrier()]);
        l.list
            .SetComputeRoot32BitConstants(0, 24, constants.as_ptr().cast(), 0);
        l.list.SetComputeRootUnorderedAccessView(1, gpu);
        l.list
            .SetComputeRootUnorderedAccessView(2, ready.copies.gpu);
        l.list
            .SetComputeRootUnorderedAccessView(3, buf.GetGPUVirtualAddress());
        l.list.Dispatch(1, 1, 1);
        l.list.ResourceBarrier(&[pool_uav_barrier(&buf)]);
        l.list.SetComputeRoot32BitConstant(0, 1, 0);
        l.list.Dispatch(count, 1, 1);
        l.list.ResourceBarrier(&[uav_barrier()]);
        static STATS: OnceLock<bool> = OnceLock::new();
        if *STATS.get_or_init(|| std::env::var("MORFIN_MESH_STATS").as_deref() == Ok("1"))
            && (i < 2 || i % 300 == 0)
            && let Some(rb) = h.read_back_buffer(Pool::Diagnostics, 16)
        {
            l.list.ResourceBarrier(&[transition(
                &buf,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            l.list.CopyBufferRegion(&rb, 0, &*buf, 0, 16);
            l.list.ResourceBarrier(&[transition(
                &buf,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
            l.hold(Box::new(Stats(rb, crate::frame::current(), count)));
        }
    }
}
