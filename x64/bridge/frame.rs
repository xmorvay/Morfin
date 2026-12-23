//! capture one title frame in queue submission order. only inputs cross
//! the API boundary. host colour/depth attachments never enter the renderer.
use super::*;
#[path = "feed.rs"]
pub(crate) mod feed;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

pub(crate) fn requested() -> bool {
    static RUN: OnceLock<bool> = OnceLock::new();
    *RUN.get_or_init(|| std::env::var("MORFIN_VK_WORLD").as_deref() == Ok("frame"))
}
fn start() -> u64 {
    static AT: OnceLock<u64> = OnceLock::new();
    *AT.get_or_init(|| {
        std::env::var("MORFIN_VK_FRAME")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3754)
    })
}
// an optional shader prefix selects the first matching title tick in
// the next 120 ticks. all following draws still belong to that one tick.
static SELECTED: AtomicU64 = AtomicU64::new(0);
fn marker() -> Option<&'static str> {
    static KEY: OnceLock<Option<String>> = OnceLock::new();
    KEY.get_or_init(|| {
        std::env::var("MORFIN_VK_FRAME_TRIGGER")
            .ok()
            .filter(|p| (6..=32).contains(&p.len()) && p.bytes().all(|v| v.is_ascii_hexdigit()))
            .map(|p| p.to_ascii_lowercase())
    })
    .as_deref()
}
fn target() -> u64 {
    if marker().is_none() {
        return start();
    }
    match SELECTED.load(Acquire) {
        0 => start().saturating_add(120),
        n => n,
    }
}
fn selected(s: &State, call: Call) -> bool {
    let current = crate::frame::current();
    if current < start() {
        return false;
    }
    if current < target()
        && s.targets.len() == 6
        && matches!(call, Call::Mesh(_))
        && SELECTED.load(Acquire) == 0
        && let Some(prefix) = marker()
    {
        morfin_world::with_key(s.pipeline as This, |key| {
            if key.starts_with(prefix) {
                let _ = SELECTED.compare_exchange(0, current, Release, Relaxed);
            }
        });
    }
    current == target()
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
    reserve_for(bytes, Budget::Geometry)
}
enum Budget {
    Geometry,
    Texture,
    Publication,
}
fn ceiling(limit: u64, kind: Budget) -> u64 {
    match kind {
        Budget::Geometry => limit - (limit / 8).min(192 << 20),
        Budget::Texture => limit - (limit / 32).min(48 << 20),
        Budget::Publication => limit,
    }
}
fn reserve_for(bytes: u64, kind: Budget) -> bool {
    static CAP: OnceLock<u64> = OnceLock::new();
    let limit = *CAP.get_or_init(|| {
        std::env::var("MORFIN_VK_FRAME_MIB")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1024u64)
            .clamp(64, 2048)
            << 20
    });
    // leave a tail for late texture mips on pages already in flight.
    // a failed geometry allocation must not also starve unrelated SRVs.
    let ok = charge(&CHARGED, bytes, ceiling(limit, kind));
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
    indexed_six: u64,
    direct_six: u64,
    six: u64,
    tried: u64,
    recorded: u64,
    discarded: u64,
    failures: std::collections::BTreeMap<&'static str, u64>,
    building: usize,
    continuing: HashSet<Key>,
    continued: u64,
    next_list: u64,
    pending: HashMap<Key, Arc<AtomicU64>>,
    pages: Vec<Page>,
    images: HashMap<Key, HashMap<TextureKey, CachedView>>,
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
pub(super) fn skipped(phase: &'static str) {
    *capture().failures.entry(phase).or_default() += 1;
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
    feed::submitted(list);
    c.continuing.remove(&key(list));
    c.images.remove(&key(list));
    if let Some(ticket) = c.pending.remove(&key(list)) {
        c.next_list += 1;
        ticket.store(c.next_list, Release);
    }
}
pub(super) fn observe(s: &State, list: &HostList, call: Call) {
    if DONE.load(Relaxed) || list.compute {
        return;
    }
    let in_tick = selected(s, call);
    if !in_tick && (CAPTURE.get().is_none() || crate::frame::current() <= target()) {
        return;
    }
    struct Building;
    impl Drop for Building {
        fn drop(&mut self) {
            capture().building -= 1;
        }
    }
    let (n, _producer) = {
        let mut c = capture();
        if DONE.load(Relaxed) {
            return;
        }
        // a worker may still be recording the selected list when the title
        // clock advances. a reset changes its ID, even at the same address.
        if !in_tick && !c.continuing.contains(&key(list)) {
            return;
        }
        match call {
            Call::Vertices(..) => {
                c.direct += 1;
                c.direct_six += u64::from(s.targets.len() == 6);
                return;
            }
            Call::Indexed(..) => {
                c.indexed += 1;
                c.indexed_six += u64::from(s.targets.len() == 6);
                return;
            }
            Call::Mesh(n) => {
                c.mesh += 1;
                if s.targets.len() != 6 {
                    return;
                }
                if in_tick {
                    c.continuing.insert(key(list));
                } else {
                    c.continued += 1;
                }
                c.six += 1;
                c.building += 1;
                (n, Building)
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
    // commands emitted by prepare_mesh only read the game's inputs. its
    // own CopyBefore/CopyAfter barriers still advance the host write epoch.
    // carry the cache through exactly this interval, never over a title op.
    let start = list.indirect_epoch();
    let result = prepare_mesh(s, list, &k, n, None);
    let end = list.indirect_epoch();
    if end != start {
        let list_key = key(list);
        let mut c = capture();
        if let Some(views) = c.images.get_mut(&list_key) {
            for entry in views.values_mut() {
                if entry.version.is_some_and(|v| v >= start && v < end) {
                    entry.version = Some(end);
                }
            }
        }
        for page in &mut c.pages {
            for seed in &mut page.seed {
                seed.after_read(list_key, start, end);
            }
        }
    }
    let Some(p) = result else { return };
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
    if !feed::ready() || c.building != 0 || c.ready.len() as u64 + c.discarded != c.recorded {
        return;
    }
    if DONE.swap(true, Acquire) {
        return;
    }
    let data = std::mem::take(&mut *c);
    feed::finish();
    drop(c);
    tracing::info!(
        frame = target(),
        mesh = data.mesh,
        six = data.six,
        continued = data.continued,
        indexed = data.indexed,
        direct = data.direct,
        direct_six = data.direct_six,
        indexed_six = data.indexed_six,
        tried = data.tried,
        recorded = data.recorded,
        retired = data.ready.len(),
        discarded = data.discarded,
        skipped = ?data.failures,
        bytes = CHARGED.load(Relaxed),
        reused = REUSED.load(Relaxed),
        rollover_hits=ROLLOVERS.load(Relaxed),
        subview_bytes = SUBVIEWS.load(Relaxed),
        view_hits = HITS.load(Relaxed),
        local_hits = LOCAL_HITS.load(Relaxed),
        refused_images=REFUSED.load(Relaxed),
        budget_misses = EXHAUSTED.load(Relaxed),
        "Morfin: Vulkan geometry capture"
    );
    if data.discarded != 0 || INVALID.load(Acquire) {
        tracing::warn!("Morfin: incomplete geometry producers, frame cancelled");
        return;
    }
    if data.ready.is_empty() {
        tracing::warn!("Morfin: no eligible Vulkan mesh draws");
        return;
    }
    // every producer has retired. evict the lookup references before the
    // worker binds device-local pages. packets own all surviving inputs.
    drop(data.pages);
    drop(data.images);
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

// compare pinned host objects for identity only. never read their pixels.
// preserve the observed queue order throughout each pass.
fn render(device: &ID3D12Device, mut items: Vec<Item>) -> Result<(), String> {
    fn fourth(p: &Probe) -> Option<u32> {
        p.packet.mesh_depth.as_ref()?.colors.get(4).copied()
    }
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
                                .enumerate()
                                .all(|(i, (l, r))| {
                                    // same four shared planes, two distinct auxiliary
                                    // planes. do not alias a fifth buffer by format alone.
                                    Arc::ptr_eq(l, r) == (i < 4 || fourth(&p) == fourth(q))
                                })
                    })
        };
        // slot four switches between UNORM and RG16_FLOAT. slot five
        // changes identity too. keep exactly one auxiliary pair per layout.
        if let Some(g) = groups.iter_mut().find(|g| {
            same(&g[0])
                && g.iter()
                    .find(|v| fourth(v) == fourth(&p))
                    .is_none_or(|v| same(v))
        }) {
            g.push(p);
        } else {
            groups.push(vec![p]);
        }
    }
    let passes = groups.len();
    for group in &groups {
        let first = &groups[0][0];
        let depth = Arc::ptr_eq(&first.tx, &group[0].tx);
        let shared = first
            .before
            .as_ref()
            .zip(group[0].before.as_ref())
            .map(|(a, b)| {
                a.colors
                    .iter()
                    .zip(&b.colors)
                    .enumerate()
                    .fold(0u8, |mask, (i, (l, r))| {
                        mask | (u8::from(Arc::ptr_eq(l, r)) << i)
                    })
            });
        let n = group.iter().filter(|v| fourth(v) == Some(34)).count();
        tracing::info!(
            depth,
            ?shared,
            float = n,
            unorm = group.len() - n,
            "Morfin: Vulkan attachment set"
        );
    }
    // optional diagnostic selection. keep each draw's own depth and
    // never count the other group's pixels toward a selected layout.
    let aux = match std::env::var("MORFIN_VK_FRAME_SET").as_deref() {
        Ok("float") => Some(34),
        Ok("unorm") => Some(28),
        _ => None,
    };
    let main = groups
        .into_iter()
        .filter_map(|mut g| {
            if let Some(fmt) = aux {
                g.retain(|p| fourth(p) == Some(fmt));
            }
            (!g.is_empty()).then_some(g)
        })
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
    let typed: Vec<_> = packets.iter().map(|p| p.heaps.uses_r8_uint()).collect();
    let visible = std::env::var("MORFIN_VK_FRAME_HIDDEN").as_deref() != Ok("1");
    let out = std::env::var_os("MORFIN_VK_FRAME_OUT").map(std::path::PathBuf::from);
    let stats = std::env::var("MORFIN_VK_FRAME_STATS").as_deref() == Ok("1");
    let report = morfin_vk::vk::interop::render_geometry_frame(
        device,
        packets,
        visible,
        out.as_deref(),
        stats,
    )?;
    for (index, error) in report.rejected.iter().take(6) {
        tracing::warn!(program=keys[*index],%error,"Morfin: Vulkan frame packet rejected");
    }
    let measured = report
        .rgba
        .as_deref()
        .and_then(|rgba| coverage(rgba, report.size));
    let rejected: HashSet<_> = report.rejected.iter().map(|(i, _)| *i).collect();
    let mut programs = std::collections::BTreeMap::new();
    for (i, k) in keys.iter().enumerate() {
        if !rejected.contains(&i) {
            *programs.entry(k.get(..8).unwrap_or(k)).or_insert(0usize) += 1;
        }
    }
    tracing::info!(
        ?programs,
        r8_draws = typed
            .iter()
            .enumerate()
            .filter(|(i, v)| **v && !rejected.contains(i))
            .count(),
        "Morfin: Vulkan mesh programs"
    );
    let covered = measured.map(|(n, _)| n);
    let coverage_percent =
        measured.map_or_else(|| "unmeasured".into(), |(_, pct)| format!("{pct:.4}"));
    tracing::info!(
        ?covered, %coverage_percent, size = ?report.size,
        commands = report.commands,
        arena_bytes = report.geometry_pages,
        texture_bytes = report.texture_bytes,
        unique_images = report.texture_count,
        subresources = report.texture_regions,
        uploaded_bytes = report.copied_geometry,
        rejected = report.rejected.len(),
        missing_views = report.missing_views,
        bad_samplers = report.bad_samplers,
        "Morfin: Vulkan material buffer presented"
    );
    Ok(())
}

// compare against the first attachment's transparent black clear value.
// a material can write that value, so this measures nonzero pixels, not
// fragment invocations or coverage of the completed game frame.
fn coverage(rgba: &[u8], [width, height]: [u32; 2]) -> Option<(usize, f64)> {
    let total = (width as usize).checked_mul(height as usize)?;
    if total == 0 || total.checked_mul(4)? != rgba.len() {
        return None;
    }
    let nonzero = rgba.chunks_exact(4).filter(|p| *p != [0; 4]).count();
    Some((nonzero, 100.0 * nonzero as f64 / total as f64))
}

#[test]
fn morfin_frame_coverage_checks_extent_and_counts_alpha() {
    assert_eq!(coverage(&[], [0, 1]), None);
    assert_eq!(coverage(&[], [u32::MAX; 2]), None);
    assert_eq!(coverage(&[0; 3], [1, 1]), None);
    assert_eq!(coverage(&[0; 4], [1, 1]), Some((0, 0.0)));
    assert_eq!(
        coverage(&[0, 0, 0, 255, 0, 0, 0, 0], [2, 1]),
        Some((1, 50.0))
    );
    assert_eq!(coverage(&[1, 0, 0, 0], [1, 1]), Some((1, 100.0)));
}

// texture keys include the exact SRV, array range and mip window.
// the recording list pins each stream owner until submission retires.
type TextureKey = (usize, Option<[u32; 10]>);
struct CachedView {
    version: Option<u64>,
    image: SampledImage,
}
static REFUSED: AtomicU64 = AtomicU64::new(0);
static LOCAL_HITS: AtomicU64 = AtomicU64::new(0);
pub(super) fn reserve_image(size: u64) -> bool {
    if reserve_for(size, Budget::Texture) {
        return true;
    }
    REFUSED.fetch_add(1, Relaxed);
    false
}
static HITS: AtomicU64 = AtomicU64::new(0);
pub(super) fn find_image(list: &HostList, id: TextureKey) -> Option<SampledImage> {
    let c = capture();
    let found = c.images.get(&key(list))?.get(&id)?;
    if found.version.is_some_and(|v| v != list.indirect_epoch()) {
        return None;
    }
    if found.version.is_some() {
        LOCAL_HITS.fetch_add(1, Relaxed);
    }
    HITS.fetch_add(1, Relaxed);
    Some(found.image.clone())
}
pub(super) fn keep_image(list: &HostList, id: TextureKey, value: SampledImage, streamed: bool) {
    capture().images.entry(key(list)).or_default().insert(
        id,
        CachedView {
            version: (!streamed).then(|| list.indirect_epoch()),
            image: value,
        },
    );
}
// keep a frame-local snapshot of the large geometry heaps. for sources
// that can change during a frame, retain the host list and write epoch.
// shadow IDs never repeat, even if the backing COM address gets recycled.
struct Seed {
    span: Interval,
    shadow: u64,
    version: Option<(Key, u64)>,
}
impl Seed {
    fn after_read(&mut self, list: Key, start: u64, end: u64) {
        if let Some((key, epoch)) = &mut self.version
            && *key == list
            && *epoch >= start
            && *epoch < end
        {
            *epoch = end;
        }
    }

    fn matches(&self, b: &Self) -> bool {
        self.shadow == b.shadow && self.version == b.version && self.span.same_bytes(&b.span)
    }
}
// only read-only SRVs may alias. the widest enclosing view is canonical,
// breaking exact ties by slot so a subview never depends on another one.
#[derive(Debug, PartialEq)]
struct Subview {
    slot: usize,
    parent: usize,
    delta: u64,
    length: u64,
}
fn subviews(inputs: &[Seed]) -> Vec<Subview> {
    inputs
        .iter()
        .filter_map(|child| {
            let sub = child.span;
            let root = inputs
                .iter()
                .filter(|parent| {
                    let p = parent.span;
                    parent.shadow == child.shadow
                        && parent.version == child.version
                        && p.resource == sub.resource
                        && (p.length > sub.length || p.length == sub.length && p.slot < sub.slot)
                        && sub
                            .offset
                            .checked_sub(p.offset)
                            .is_some_and(|delta| delta % 16 == 0 && delta <= p.length - sub.length)
                })
                .max_by_key(|parent| (parent.span.length, std::cmp::Reverse(parent.span.slot)))?
                .span;
            Some(Subview {
                slot: sub.slot,
                parent: root.slot,
                delta: sub.offset - root.offset,
                length: sub.length,
            })
        })
        .collect()
}
static SUBVIEWS: AtomicU64 = AtomicU64::new(0);
fn with_subviews(
    mut draw: morfin_vk::vk::interop::MeshBuffer,
    views: &[Subview],
) -> Result<morfin_vk::vk::interop::MeshBuffer, String> {
    for view in views {
        draw.frame_subview(view.slot, view.parent, view.delta, view.length)
            .inspect_err(|_| invalidate())?;
    }
    SUBVIEWS.fetch_add(views.iter().map(|v| v.length).sum::<u64>(), Relaxed);
    Ok(draw)
}
struct Page {
    seed: Vec<Seed>,
    stream: Option<(usize, Arc<morfin_vk::vk::interop::FrameFeed>)>,
    storage: morfin_vk::vk::interop::FramePage,
}
static ROLLOVERS: AtomicU64 = AtomicU64::new(0);
static REUSED: AtomicU64 = AtomicU64::new(0);
static INVALID: AtomicBool = AtomicBool::new(false);
pub(super) fn invalidate() {
    INVALID.store(true, Release);
}
pub(super) fn geometry(
    device: &ID3D12Device,
    list: &HostList,
    sources: &mut Vec<MeshSource>,
    read_only: bool,
) -> Result<morfin_vk::vk::interop::MeshBuffer, String> {
    use morfin_vk::vk::interop::{FramePage, MeshBuffer};
    if list.compute {
        return Err("geometry requires the graphics queue".into());
    }
    let arena = (key(list), list.indirect_epoch());
    let mut seed = Vec::new();
    for s in sources.iter() {
        // SAFETY: validate all descriptors before publishing a shared page.
        let desc = unsafe { s.src.GetDesc() };
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
            || s.offset
                .checked_add(s.len)
                .is_none_or(|end| end > desc.Width)
        {
            return Err("geometry range".into());
        }
        if read_only
            && s.buffer_view
            && s.len >= 1024 * 1024
            && let Some(p) = &s.pin
        {
            let mutable = p.owned()
                || p.fed()
                || (p.host_shape().1.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) != 0;
            seed.push(Seed {
                span: Interval::from_source(s),
                shadow: p.id(),
                version: mutable.then_some(arena),
            });
        }
    }
    let views = subviews(&seed);
    if !views.is_empty() {
        seed.retain(|s| !views.iter().any(|v| v.slot == s.span.slot));
        sources.retain(|s| !views.iter().any(|v| v.slot == s.slot));
    }
    if !seed.is_empty() {
        let mut c = capture();
        for page in &mut c.pages {
            let plan: Vec<_> = sources
                .iter()
                .map(|s| {
                    let matched = seed
                        .iter()
                        .find(|i| i.span.slot == s.slot)
                        .and_then(|input| page.seed.iter().find(|i| i.matches(input)));
                    (s.slot, s.len, matched.map(|i| i.span.slot))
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
                return with_subviews(draw, &views);
            }
        }
    }
    let private = seed.is_empty();
    let stream = if private {
        None
    } else {
        sources
            .iter()
            .enumerate()
            .filter(|(_, s)| feed::candidate(s))
            .max_by_key(|(_, s)| s.len)
            .map(|(i, _)| i)
    };
    let plan: Vec<_> = sources
        .iter()
        .enumerate()
        .map(|(i, s)| (s.slot, if stream == Some(i) { 256 } else { s.len }))
        .collect();
    static SAMPLES: AtomicU64 = AtomicU64::new(0);
    if SAMPLES.fetch_add(1, Relaxed) < 12 {
        let layout: Vec<_> = sources
            .iter()
            .filter(|s| s.len >= 1024 * 1024)
            .map(|s| {
                let kind = s.pin.as_ref().map_or("upload", |p| {
                    if p.pieces_buffer() {
                        "stream"
                    } else if p.fed() {
                        "fed"
                    } else if p.owned() {
                        "gpu"
                    } else {
                        "host"
                    }
                });
                (
                    s.slot,
                    s.pin.as_ref().map(|p| p.id()).unwrap_or(0),
                    s.offset,
                    s.len,
                    kind,
                )
            })
            .collect();
        tracing::info!(
            ?layout,
            list = list.id(),
            epoch = list.indirect_epoch(),
            read_only,
            immutable = seed
                .iter()
                .filter(|s| s.version.is_none())
                .map(|s| s.span.length)
                .sum::<u64>(),
            can_reuse = seed.iter().map(|s| s.span.length).sum::<u64>(),
            total = plan.iter().map(|s| s.1).sum::<u64>(),
            "Morfin: Vulkan geometry sources"
        );
    }
    let prefix = if private {
        4 * 1024 * 1024
    } else {
        FramePage::head(&plan)
    };
    let bytes = plan
        .iter()
        .try_fold(prefix, |sum, s| {
            sum.checked_add(s.1.checked_next_multiple_of(256)?)
        })
        .and_then(|v| v.checked_next_multiple_of(65536))
        .ok_or("geometry size overflow")?;
    if bytes > prefix + MeshBuffer::PROBE_BYTES {
        return Err("geometry input too large".into());
    }
    if !reserve(bytes) {
        return Err("frame input budget".into());
    }
    if private {
        return MeshBuffer::isolated_probe(device, &plan);
    }
    let binding = if let Some(i) = stream {
        let source = sources.remove(i);
        // running out of argument space does not create a new geometry
        // generation. reuse the existing feed only for the same range,
        // allocation, command list and write epoch (including GPU tiles).
        let prior = seed
            .iter()
            .find(|s| s.span.slot == source.slot)
            .and_then(|input| {
                capture().pages.iter().rev().find_map(|p| {
                    let (slot, feed) = p.stream.as_ref()?;
                    p.seed
                        .iter()
                        .any(|s| s.span.slot == *slot && s.matches(input))
                        .then(|| feed.clone())
                })
            });
        let generation = if let Some(existing) = prior {
            ROLLOVERS.fetch_add(1, Relaxed);
            existing
        } else {
            feed::record(device, list, &source).inspect_err(|_| {
                // no private page was allocated. another stream may still fit.
                CHARGED.fetch_sub(bytes, Relaxed);
            })?
        };
        Some((source.slot, generation))
    } else {
        None
    };
    let (storage, first) = FramePage::new_with_feed(device, &plan, binding.clone())?;
    let first = with_subviews(first, &views)?;
    capture().pages.push(Page {
        seed,
        storage,
        stream: binding,
    });
    Ok(first)
}

#[test]
fn morfin_frame_subviews_require_same_bytes_and_keep_the_widest_range() {
    let view = |slot, shadow, epoch, offset, length| Seed {
        span: Interval {
            slot,
            resource: 27,
            offset,
            length,
        },
        shadow,
        version: Some(((7, 2), epoch)),
    };
    let inputs = [
        view(0, 1, 9, 123207696, 42991392),
        view(3, 1, 9, 0, 182452224),
        view(2, 1, 9, 0, 182452224),
        view(4, 1, 9, 123207712, 1024),
        view(5, 1, 9, 182452224 - 16, 32),
        view(6, 2, 9, 0, 32),
        view(7, 1, 10, 0, 32),
        view(8, 1, 9, 4, 32),
        view(9, 1, 9, 0, 182452224),
    ];
    let views = subviews(&inputs);
    assert_eq!(
        views
            .iter()
            .map(|v| (v.slot, v.parent, v.delta))
            .collect::<Vec<_>>(),
        vec![(0, 2, 123207696), (3, 2, 0), (4, 2, 123207712), (9, 2, 0)]
    );
}

#[test]
fn morfin_frame_shared_geometry_requires_matching_allocation_and_write_epoch() {
    let input = |shadow, version, offset| Seed {
        span: Interval {
            slot: 4,
            resource: 125,
            offset,
            length: 1048576,
        },
        shadow,
        version,
    };
    let a = Some(((4, 2), 10));
    let b = Some(((4, 2), 11));
    let pinned = input(1, a, 512);
    assert!(pinned.matches(&input(1, a, 512)));
    assert!(!pinned.matches(&input(2, a, 512)));
    assert!(!pinned.matches(&input(1, a, 1024)));
    assert!(!pinned.matches(&input(1, b, 512)));
    assert!(!pinned.matches(&input(1, None, 512)));
    assert!(input(1, None, 512).matches(&input(1, None, 512)));
    let mut source = input(1, a, 512);
    source.after_read((19, 2), 10, 14);
    assert!(source.matches(&pinned));
    source.after_read((4, 2), 10, 14);
    assert!(source.matches(&input(1, Some(((4, 2), 14)), 512)));
    // a title command changed epoch 14 to 15 before the next capture.
    source.after_read((4, 2), 15, 19);
    assert!(!source.matches(&input(1, Some(((4, 2), 19)), 512)));
}

#[test]
fn morfin_frame_budget_rejects_overflow_and_preserves_remaining_bytes() {
    let used = AtomicU64::new(2);
    assert!(!charge(&used, u64::MAX, 8));
    assert!(!charge(&used, 7, 8));
    assert!(charge(&used, 6, 8));
    assert_eq!(used.load(Relaxed), 8);
    for mib in [64u64, 1024, 1792, 2048] {
        let cap = mib << 20;
        let used = AtomicU64::new(ceiling(cap, Budget::Geometry));
        assert!(!charge(&used, 65536, ceiling(cap, Budget::Geometry)));
        let textures = ceiling(cap, Budget::Texture);
        assert!(charge(&used, textures - used.load(Relaxed), textures));
        assert!(!charge(&used, 65536, textures));
        assert!(charge(&used, 65536, ceiling(cap, Budget::Publication)));
        assert!(!charge(&used, cap, cap));
    }
}
