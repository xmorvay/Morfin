//! Capture one title frame in queue submission order. Only inputs cross
//! the API boundary. Host colour/depth attachments never enter the renderer.
use super::*;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

pub(super) fn requested() -> bool {
    static RUN: OnceLock<bool> = OnceLock::new();
    *RUN.get_or_init(|| std::env::var("MORFIN_VK_WORLD").as_deref() == Ok("frame"))
}
fn target() -> u64 {
    static AT: OnceLock<u64> = OnceLock::new();
    *AT.get_or_init(|| {
        std::env::var("MORFIN_VK_FRAME")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3754)
    })
}
static CHARGED: AtomicU64 = AtomicU64::new(0);
static EXHAUSTED: AtomicU64 = AtomicU64::new(0);
fn charge(used: &AtomicU64, bytes: u64, limit: u64) -> bool {
    used.try_update(Relaxed, Relaxed, |u| {
        u.checked_add(bytes).filter(|v| *v <= limit)
    })
    .is_ok()
}
pub(super) fn reserve(bytes: u64) -> bool {
    static CAP: OnceLock<u64> = OnceLock::new();
    let limit = *CAP.get_or_init(|| {
        std::env::var("MORFIN_VK_FRAME_MIB")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1024u64)
            .clamp(64, 2048)
            << 20
    });
    let ok = charge(&CHARGED, bytes, limit);
    if !ok {
        EXHAUSTED.fetch_add(1, Relaxed);
    }
    ok
}

#[derive(Default)]
struct Capture {
    mesh: u64,
    indexed: u64,
    direct: u64,
    six: u64,
    tried: u64,
    recorded: u64,
    discarded: u64,
    next_list: u64,
    pending: HashMap<Key, Arc<AtomicU64>>,
    pages: HashMap<(Key, u64), Vec<Page>>,
    images: HashMap<Key, HashMap<TextureKey, SampledImage>>,
    ready: Vec<Item>,
}
static CAPTURE: OnceLock<Mutex<Capture>> = OnceLock::new();
static DONE: AtomicBool = AtomicBool::new(false);
fn capture() -> std::sync::MutexGuard<'static, Capture> {
    CAPTURE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
struct Item {
    order: (u64, u64),
    probe: Box<Probe>,
}
struct Receipt(Arc<AtomicU64>, Option<Item>);
impl Drop for Receipt {
    fn drop(&mut self) {
        let Some(mut item) = self.1.take() else {
            return;
        };
        item.order.0 = self.0.load(Acquire);
        let mut c = capture();
        if item.order.0 == 0 {
            c.discarded += 1;
        } else {
            c.ready.push(item);
        }
    }
}
pub(super) fn submitted(list: &HostList) {
    if DONE.load(Relaxed) || CAPTURE.get().is_none() {
        return;
    }
    let mut c = capture();
    c.images.remove(&key(list));
    c.pages.retain(|(k, _), _| *k != key(list));
    if let Some(ticket) = c.pending.remove(&key(list)) {
        c.next_list += 1;
        ticket.store(c.next_list, Release);
    }
}
pub(super) fn observe(s: &State, list: &HostList, call: Call) {
    if DONE.load(Relaxed) || crate::frame::current() != target() {
        return;
    }
    let n = {
        let mut c = capture();
        match call {
            Call::Vertices(..) => {
                c.direct += 1;
                return;
            }
            Call::Indexed(..) => {
                c.indexed += 1;
                return;
            }
            Call::Mesh(n) => {
                c.mesh += 1;
                if s.targets.len() != 6 {
                    return;
                }
                c.six += 1;
                n
            }
        }
    };
    let mut key_name = None;
    morfin_world::with_key(s.pipeline as This, |k| key_name = Some(k.to_owned()));
    let Some(k) = key_name else { return };
    if live_materials().is_some_and(|set| !set.contains(&k)) {
        return;
    }
    capture().tried += 1;
    let Some(p) = prepare_mesh(s, list, &k, n, None) else {
        return;
    };
    let (ticket, ordinal) = {
        let mut c = capture();
        c.recorded += 1;
        (c.pending.entry(key(list)).or_default().clone(), c.recorded)
    };
    list.hold(Box::new(Receipt(
        ticket,
        Some(Item {
            order: (0, ordinal),
            probe: p,
        }),
    )));
}
pub(crate) fn present(device: &ID3D12Device, frame: u64) {
    if !requested() || DONE.load(Relaxed) || frame <= target().saturating_add(3) {
        return;
    }
    let mut c = capture();
    if c.ready.len() as u64 + c.discarded != c.recorded {
        return;
    }
    if DONE.swap(true, Acquire) {
        return;
    }
    let data = std::mem::take(&mut *c);
    drop(c);
    tracing::info!(
        frame = target(),
        mesh = data.mesh,
        six = data.six,
        indexed = data.indexed,
        direct = data.direct,
        tried = data.tried,
        recorded = data.recorded,
        retired = data.ready.len(),
        discarded = data.discarded,
        bytes = CHARGED.load(Relaxed),
        reused = REUSED.load(Relaxed),
        view_hits = HITS.load(Relaxed),
        budget_misses = EXHAUSTED.load(Relaxed),
        "Morfin: Vulkan geometry capture"
    );
    if data.ready.is_empty() {
        tracing::warn!("Morfin: no eligible Vulkan mesh draws");
        return;
    }
    let device = device.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("morfin-vk-frame".into())
        .spawn(move || {
            if let Err(error) = render(&device, data.ready) {
                tracing::warn!(%error,"Morfin: Vulkan geometry frame failed");
            }
        })
    {
        tracing::warn!(%e,"Morfin: Vulkan geometry worker unavailable");
    }
}

// Compare pinned host objects for identity only. Never read their pixels.
// Preserve the observed queue order throughout each pass.
fn render(device: &ID3D12Device, mut items: Vec<Item>) -> Result<(), String> {
    items.sort_unstable_by_key(|v| v.order);
    let mut groups: Vec<Vec<Box<Probe>>> = Vec::new();
    for item in items {
        let p = item.probe;
        let same = |q: &Probe| {
            Arc::ptr_eq(&p.tx, &q.tx)
                && p.before
                    .as_ref()
                    .zip(q.before.as_ref())
                    .is_some_and(|(a, b)| {
                        a.colors.len() == 6
                            && b.colors.len() == 6
                            && a.colors
                                .iter()
                                .zip(&b.colors)
                                .all(|(l, r)| Arc::ptr_eq(l, r))
                    })
        };
        if let Some(g) = groups.iter_mut().find(|g| same(&g[0])) {
            g.push(p);
        } else {
            groups.push(vec![p]);
        }
    }
    let passes = groups.len();
    let main = groups
        .into_iter()
        .max_by_key(|v| v.len())
        .ok_or("no matching attachments")?;
    let count = main.len();
    let mut packets = Vec::new();
    let mut keys = Vec::new();
    let mut images = 0;
    let mut geometry = 0u64;
    let mut compares = [0u32; 8];
    for p in main {
        let Probe {
            mut packet,
            mesh_read,
            name,
            ..
        } = *p;
        if let Some(r) = mesh_read
            && r.resolve(&mut packet).is_none()
        {
            continue;
        }
        if let Some(a) = compares.get_mut(packet.state.compare as usize) {
            *a += 1;
        }
        images += packet.textures.len();
        geometry += packet
            .mesh_depth
            .as_ref()
            .and_then(|m| m.resident.as_ref())
            .map_or(0, |m| m.geometry_bytes());
        keys.push(name);
        packets.push(packet);
    }
    tracing::info!(
        passes,
        count,
        resolved = packets.len(),
        images,
        geometry,
        ?compares,
        programs = keys.iter().collect::<HashSet<_>>().len(),
        "Morfin: Vulkan frame inputs"
    );
    let visible = std::env::var("MORFIN_VK_FRAME_HIDDEN").as_deref() != Ok("1");
    let out = std::env::var_os("MORFIN_VK_FRAME_OUT").map(std::path::PathBuf::from);
    let report =
        morfin_vk::vk::interop::render_geometry_frame(device, packets, visible, out.as_deref())?;
    for (index, error) in report.rejected.iter().take(6) {
        tracing::warn!(program=keys[*index],%error,"Morfin: Vulkan frame packet rejected");
    }
    let covered = report
        .rgba
        .as_ref()
        .map(|pixels| pixels.chunks_exact(4).filter(|p| *p != [0; 4]).count());
    tracing::info!(?covered,size=?report.size,commands=report.commands,rejected=report.rejected.len(),missing_views=report.missing_views,bad_samplers=report.bad_samplers,"Morfin: Vulkan material buffer presented");
    Ok(())
}

// Each cache entry is pinned by the recording list. Only large, read-only
// buffer ranges can be shared. UAVs and all per-object arguments stay private.
type TextureKey = (usize, [u32; 10]);
static HITS: AtomicU64 = AtomicU64::new(0);
pub(super) fn find_image(list: &HostList, id: TextureKey) -> Option<SampledImage> {
    let found = capture().images.get(&key(list))?.get(&id)?.clone();
    HITS.fetch_add(1, Relaxed);
    Some(found)
}
pub(super) fn keep_image(list: &HostList, id: TextureKey, value: SampledImage) {
    capture()
        .images
        .entry(key(list))
        .or_default()
        .insert(id, value);
}
struct Page {
    seed: Vec<Interval>,
    storage: morfin_vk::vk::interop::FramePage,
}
static REUSED: AtomicU64 = AtomicU64::new(0);
pub(super) fn geometry(
    device: &ID3D12Device,
    list: &HostList,
    sources: &mut Vec<MeshSource>,
    read_only: bool,
) -> Result<morfin_vk::vk::interop::MeshBuffer, String> {
    use morfin_vk::vk::interop::{FramePage, MeshBuffer};
    let arena = (key(list), list.indirect_epoch());
    // The host advances its indirect epoch before a GPU write. Do
    // not seed from the writing command itself (it observes old bytes).
    let eligible = |s: &MeshSource| read_only && s.pin.is_some() && s.len >= 1024 * 1024;
    let seed: Vec<_> = sources
        .iter()
        .filter(|s| eligible(s))
        .map(Interval::from_source)
        .collect();
    if !seed.is_empty() {
        let mut c = capture();
        if let Some(pages) = c.pages.get_mut(&arena) {
            for page in pages.iter_mut() {
                let plan: Vec<_> = sources
                    .iter()
                    .map(|s| {
                        let input = Interval::from_source(s);
                        let matched = seed
                            .iter()
                            .any(|i| i.slot == s.slot)
                            .then(|| page.seed.iter().find(|i| i.same_bytes(&input)))
                            .flatten();
                        (s.slot, s.len, matched.map(|i| i.slot))
                    })
                    .collect();
                if let Some(draw) = page.storage.next_draw(&plan) {
                    REUSED.fetch_add(
                        plan.iter()
                            .filter(|p| p.2.is_some())
                            .map(|p| p.1)
                            .sum::<u64>(),
                        Relaxed,
                    );
                    sources.retain(|s| !plan.iter().any(|p| p.0 == s.slot && p.2.is_some()));
                    return Ok(draw);
                }
            }
        }
    }
    let plan: Vec<_> = sources.iter().map(|s| (s.slot, s.len)).collect();
    let private = seed.is_empty();
    static SAMPLES: AtomicU64 = AtomicU64::new(0);
    if SAMPLES.fetch_add(1, Relaxed) < 12 {
        tracing::info!(
            list = list.id(),
            epoch = list.indirect_epoch(),
            read_only,
            can_reuse = seed.iter().map(|s| s.length).sum::<u64>(),
            total = plan.iter().map(|s| s.1).sum::<u64>(),
            "Morfin: Vulkan geometry sources"
        );
    }
    let prefix = if private {
        4 * 1024 * 1024
    } else {
        FramePage::HEAD
    };
    let bytes = plan
        .iter()
        .try_fold(prefix, |sum, s| {
            sum.checked_add(s.1.checked_next_multiple_of(256)?)
        })
        .and_then(|v| v.checked_next_multiple_of(65536))
        .ok_or("geometry size overflow")?;
    if !reserve(bytes) {
        return Err("frame input budget".into());
    }
    if private {
        return MeshBuffer::isolated_probe(device, &plan);
    }
    let (storage, first) = FramePage::new(device, &plan)?;
    capture()
        .pages
        .entry(arena)
        .or_default()
        .push(Page { seed, storage });
    Ok(first)
}

#[test]
fn morfin_frame_budget_rejects_overflow_and_preserves_remaining_bytes() {
    let used = AtomicU64::new(2);
    assert!(!charge(&used, u64::MAX, 8));
    assert!(!charge(&used, 7, 8));
    assert!(charge(&used, 6, 8));
    assert_eq!(used.load(Relaxed), 8);
}
