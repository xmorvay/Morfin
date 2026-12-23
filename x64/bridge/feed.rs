//! snapshot the title's graphics heap by upload generation. CPU-written
//! tiles only change through heap_send. GPU-writable tiles are recorded on
//! the exact list that reads them, never taken from CPU memory.
use super::*;
use crate::{barriers::Wait, host::transition};
use morfin_vk::vk::interop::{FrameFeed, FrameTile, MeshBuffer};

const PAGE: u64 = FrameFeed::PAGE;
struct Request {
    feed: Arc<FrameFeed>,
    slots: Vec<Option<FrameTile>>,
    start: u64,
    heap_bytes: u64,
    first: usize,
}
#[derive(Default)]
struct State {
    waiting: HashMap<Key, Vec<Request>>,
    sending: Vec<Request>,
    stable: Vec<Option<FrameTile>>,
    pins: Vec<Arc<MeshBuffer>>,
    through: u64,
    copied: u64,
    reused: u64,
    volatile: u64,
    reserved: Option<u64>,
}
static STATE: OnceLock<Mutex<State>> = OnceLock::new();
fn state() -> std::sync::MutexGuard<'static, State> {
    STATE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
fn dirty<T>(slots: &mut [Option<T>], at: u64, len: u64) {
    if len == 0 {
        return;
    }
    let last = at
        .saturating_add(len)
        .div_ceil(PAGE)
        .min(slots.len() as u64);
    for i in at / PAGE..last {
        slots[i as usize] = None;
    }
}
pub(crate) fn changed(copies: &[crate::host::CopyUp<&ID3D12Resource>]) {
    if STATE.get().is_none() || DONE.load(Relaxed) {
        return;
    }
    let mut s = state();
    for c in copies {
        dirty(&mut s.stable, c.at, c.len);
    }
}
pub(super) fn submitted(list: &HostList) {
    if STATE.get().is_none() {
        return;
    }
    let mut s = state();
    if let Some(v) = s.waiting.remove(&key(list)) {
        s.sending.extend(v);
    }
}
pub(crate) fn pending() -> bool {
    STATE.get().is_some() && !DONE.load(Relaxed) && !state().sending.is_empty()
}
pub(super) fn ready() -> bool {
    if STATE.get().is_none() {
        return true;
    }
    let s = state();
    s.sending.is_empty() && s.through <= crate::host::finished()
}
pub(super) fn finish() {
    if STATE.get().is_none() {
        return;
    }
    let s = std::mem::take(&mut *state());
    CHARGED.fetch_sub(s.reserved.unwrap_or(0), Relaxed);
    tracing::info!(
        static_bytes = s.copied,
        private_bytes = s.volatile,
        shared_bytes = s.reused,
        "Morfin: Vulkan heap generations"
    );
}
fn allocation(device: &ID3D12Device, pages: usize) -> Result<Arc<MeshBuffer>, String> {
    let size = pages as u64 * PAGE;
    if !reserve(size) {
        return Err("frame input budget".into());
    }
    MeshBuffer::transfer(device, size).map(Arc::new)
}
fn copy(
    list: &ID3D12GraphicsCommandList,
    source: &ID3D12Resource,
    bytes: u64,
    dest: &MeshBuffer,
    indices: &[usize],
) {
    let dst = dest.resource();
    // SAFETY: each run fits the pinned heap and the packed transfer. both
    // resources are kept alive through the submission's completion.
    unsafe {
        list.ResourceBarrier(&[transition(
            dst,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        let mut i = 0;
        while i < indices.len() {
            let start = i;
            i += 1;
            while i < indices.len() && indices[i] == indices[i - 1] + 1 {
                i += 1;
            }
            let at = indices[start] as u64 * PAGE;
            list.CopyBufferRegion(
                dst,
                start as u64 * PAGE,
                source,
                at,
                (bytes - at).min((i - start) as u64 * PAGE),
            );
        }
        list.ResourceBarrier(&[transition(
            dst,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
}
pub(super) fn candidate(s: &MeshSource) -> bool {
    s.buffer_view
        && s.offset % 16 == 0
        && s.len >= 1 << 20
        && s.len % 4 == 0
        && s.pin.as_ref().is_some_and(|p| {
            p.fed()
                && p.fed_mapping().is_none()
                && p.offset_in(p.span().0) == Some(0)
                && (128 << 20..=256 << 20).contains(&p.span().1)
                && s.offset
                    .checked_add(s.len)
                    .is_some_and(|end| end <= p.span().1)
        })
}
pub(super) fn record(
    device: &ID3D12Device,
    list: &HostList,
    src: &MeshSource,
) -> Result<Arc<FrameFeed>, String> {
    let (_, start, bytes) = crate::heapfeed::card_buffer().ok_or("frame graphics heap")?;
    if !candidate(src) || src.pin.as_ref().map(|p| p.span()) != Some((start, bytes)) {
        return Err("frame graphics heap size".into());
    }
    // round copies outwards at both ends. the descriptor sees only the
    // requested bytes; global page identities survive narrower SRVs.
    let first = (src.offset / PAGE) as usize;
    let stop = (src.offset + src.len).next_multiple_of(PAGE).min(bytes);
    let span = stop - first as u64 * PAGE;
    let feed = Arc::new(FrameFeed::window(span, src.offset % PAGE, src.len)?);
    let mut slots = vec![None; span.div_ceil(PAGE) as usize];
    let indices: Vec<_> = (first..first + slots.len())
        .filter(|&i| {
            let at = i as u64 * PAGE;
            crate::heapfeed::touches_cards_own(start + at, (bytes - at).min(PAGE))
        })
        .collect();
    {
        // submission is delayed relative to recording. hold room for the
        // first generation and dirty replacements before capturing textures.
        let mut s = state();
        if s.reserved.is_none() {
            // the first draw can name just a slice. hold enough credit
            // for subsequent full views, before admitting other pages.
            let size = bytes.next_multiple_of(PAGE) + (32 << 20);
            if !reserve(size) {
                return Err("frame input budget".into());
            }
            s.reserved = Some(size);
        }
    }
    if !indices.is_empty() {
        let dst = allocation(device, indices.len())?;
        list.hold(Box::new((src.src.clone(), dst.clone())));
        list.flush_pending_barriers();
        barriers::wait_for_copy(list, Wait::CopyBefore, &src.src, None);
        copy(&list.list, &src.src, bytes, &dst, &indices);
        barriers::wait_for_copy(list, Wait::CopyAfter, &src.src, None);
        for (i, &idx) in indices.iter().enumerate() {
            slots[idx - first] = Some(FrameTile {
                source: dst.clone(),
                offset: i as u64 * PAGE,
            });
        }
    }
    let mut s = state();
    s.volatile += indices.len() as u64 * PAGE;
    s.waiting.entry(key(list)).or_default().push(Request {
        feed: feed.clone(),
        slots,
        start,
        first,
        heap_bytes: bytes,
    });
    Ok(feed)
}

// called once at the end of the graphics submission, after its final heap
// drain. all lists in this submission see exactly this CPU-upload generation.
pub(crate) fn publish(device: &ID3D12Device, number: u64, list: &ID3D12GraphicsCommandList) {
    let mut s = state();
    s.through = number;
    if let Err(error) = publish_inner(&mut s, device, list) {
        invalidate();
        tracing::warn!(%error,"Morfin: heap generation unavailable");
    }
}
fn publish_inner(
    s: &mut State,
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
) -> Result<(), String> {
    let (src, start, bytes) = crate::heapfeed::card_buffer().ok_or("lost frame heap")?;
    let sending = std::mem::take(&mut s.sending);
    if INVALID.load(Acquire) {
        return Ok(());
    }
    let count = bytes.div_ceil(PAGE) as usize;
    s.stable.resize(count, None);
    for mut request in sending {
        if request.start != start
            || request.heap_bytes != bytes
            || request.first + request.slots.len() > count
        {
            return Err("frame heap changed".into());
        }
        let mut indices = Vec::new();
        for (local, tile) in request.slots.iter_mut().enumerate() {
            let i = local + request.first;
            let at = i as u64 * PAGE;
            let owned = crate::heapfeed::touches_cards_own(start + at, (bytes - at).min(PAGE));
            if owned != tile.is_some() {
                return Err("GPU ownership changed".into());
            }
            if owned {
                s.stable[i] = None;
            } else if let Some(t) = &s.stable[i] {
                *tile = Some(t.clone());
                s.reused += (bytes - at).min(PAGE);
            } else {
                indices.push(i);
            }
        }
        if !indices.is_empty() {
            let cost = indices.len() as u64 * PAGE;
            let credit = s.reserved.as_mut().ok_or("missing heap reservation")?;
            if cost > *credit && !reserve_for(cost - *credit, Budget::Publication) {
                return Err("frame input budget".into());
            }
            *credit = credit.saturating_sub(cost);
            let dst = Arc::new(MeshBuffer::transfer(device, cost)?);
            s.pins.push(dst.clone());
            copy(list, &src, bytes, &dst, &indices);
            s.copied += indices.len() as u64 * PAGE;
            for (i, idx) in indices.into_iter().enumerate() {
                let tile = FrameTile {
                    source: dst.clone(),
                    offset: i as u64 * PAGE,
                };
                s.stable[idx] = Some(tile.clone());
                request.slots[idx - request.first] = Some(tile);
            }
        }
        let tiles = request
            .slots
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or("frame heap hole")?;
        request
            .feed
            .tiles
            .set(tiles)
            .map_err(|_| "duplicate heap publication")?;
    }
    Ok(())
}
#[test]
fn morfin_feed_only_dirties_touched_pages() {
    let mut a = [Some(1); 5];
    dirty(&mut a, PAGE - 1, 2);
    assert_eq!(a, [None, None, Some(1), Some(1), Some(1)]);
    dirty(&mut a, 3 * PAGE, PAGE);
    dirty(&mut a, 2 * PAGE, 0);
    dirty(&mut a, u64::MAX, 8);
    assert_eq!(a, [None, None, Some(1), None, Some(1)]);
}
