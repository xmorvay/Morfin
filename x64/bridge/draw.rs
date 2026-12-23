//! Only observe successfully prepared direct commands. A bounded opt-in test
//! compares independent Vulkan output after the original host list retires.
#[path = "fidelity.rs"]
mod fidelity;
#[path = "frame.rs"]
pub(crate) mod frame;
#[path = "handoff.rs"]
pub(crate) mod handoff;
use super::{HostList, Root, State, This, View};
use crate::{barriers, host::host, pipeline::morfin_world, resource};
use morfin_vk::vk::{
    interop::{Presenter, SceneTexture, Surface},
    world_pipeline::{
        DirectDraw, DrawViewport, InputKind, ResourceInput, SampledImage, constants_and_buffers,
    },
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Release},
        },
    },
};
use windows::Win32::Graphics::Direct3D12::*;

#[derive(Debug, Clone, Copy)]
pub(super) enum Call {
    Vertices(u32, u32, u32, u32),
    Indexed(u32, u32, u32, i32, u32),
    Mesh(u32),
}
fn enabled() -> bool {
    static RUN: OnceLock<bool> = OnceLock::new();
    *RUN.get_or_init(|| {
        std::env::var("MORFIN_NATIVE_COMPARE").as_deref() == Ok("1")
            && std::env::var("MORFIN_VK_COMPOSE").as_deref() == Ok("1")
    })
}
type Key = (usize, u64);
fn key(l: &HostList) -> Key {
    (std::ptr::from_ref(l) as usize, l.id())
}
struct Sample {
    extra: Vec<Readback>,
    mesh_read: Option<MeshRead>,
    before: Option<Planes>,
    packet: DirectDraw,
    frame: u64,
    key: String,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    _pin: Arc<resource::HostTexture>,
}
struct Retire(Arc<AtomicBool>, Option<Sample>);
static PENDING: Mutex<Vec<(Key, Weak<AtomicBool>)>> = Mutex::new(Vec::new());
static READY: Mutex<Vec<Sample>> = Mutex::new(Vec::new());
impl Drop for Retire {
    fn drop(&mut self) {
        if self.0.load(Acquire)
            && let Some(sample) = self.1.take()
        {
            READY.lock().unwrap_or_else(|e| e.into_inner()).push(sample);
        }
    }
}
pub(crate) fn submitted(list: &HostList) {
    if frame::requested() {
        return frame::submitted(list);
    }
    if !enabled() {
        return;
    }
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(k, w)| {
            let Some(sent) = w.upgrade() else {
                return false;
            };
            if *k != key(list) {
                return true;
            }
            sent.store(true, Release);
            false
        });
}

pub(super) fn observe(s: &mut State, list: &HostList, call: Call) {
    let _ = before_draw(s, list, call);
}
pub(crate) struct Probe {
    geometry: Vec<Interval>,
    mesh_read: Option<MeshRead>,
    before: Option<Planes>,
    packet: DirectDraw,
    tx: Arc<resource::HostTexture>,
    frame: u64,
    name: String,
}

// Remember only numeric slot hints between probes. Every descriptor and
// resource has to be resolved and pinned again on the current command list.
// A pipeline can serve many unrelated materials. Match the inline argument
// blocks actually consumed by that specific shader, not the draw order.
#[derive(Clone, Default, PartialEq, Eq)]
struct Arguments(Vec<(u8, Vec<u32>)>);
impl Arguments {
    fn from_draw(draw: &DirectDraw) -> Self {
        Self(
            draw.inputs
                .iter()
                .filter(|(r, _, _)| r.kind == InputKind::Inline)
                .map(|(r, _, bytes)| {
                    (
                        r.slot,
                        bytes
                            .chunks_exact(4)
                            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
                            .collect(),
                    )
                })
                .collect(),
        )
    }
    fn matches(&self, s: &State) -> bool {
        self.0.iter().all(|(slot,values)| matches!(
            s.roots_ref(false).get(*slot as usize), Some(Root::Constants(actual)) if actual.as_slice()==values.as_slice()
        ))
    }
}
#[derive(Default)]
struct Viewed {
    // Numbers only. No retained heap pointer, owner, or GPU allocation.
    entries: std::collections::VecDeque<(Arguments, Vec<u32>)>,
    retry: Option<(Arguments, u64)>,
    visible: u8,
}
impl Viewed {
    fn update(&mut self, args: Arguments, missing: &[u32], frame: u64) {
        self.retry = if !missing.is_empty() && !args.0.is_empty() {
            Some((args.clone(), frame.saturating_add(180)))
        } else {
            None
        };
        // Dynamic indices can alternate across objects with identical roots.
        // Prefer new misses and retain previous misses within the slot limit.
        // Direct and statically resolved views need no history.
        let prior = self
            .entries
            .iter()
            .position(|(tag, _)| *tag == args)
            .and_then(|i| self.entries.remove(i))
            .map(|(_, ids)| ids)
            .unwrap_or_default();
        let mut ids = Vec::new();
        for id in missing.iter().copied().chain(prior) {
            if !ids.contains(&id) {
                ids.push(id);
                if ids.len() == 32 {
                    break;
                }
            }
        }
        if !ids.is_empty() {
            self.entries.push_front((args, ids));
        }
        self.entries.truncate(8);
    }
}
type ViewHistory = HashMap<String, Viewed>;
fn view_history() -> &'static Mutex<ViewHistory> {
    static HISTORY: OnceLock<Mutex<ViewHistory>> = OnceLock::new();
    HISTORY.get_or_init(|| Mutex::new(HashMap::new()))
}

// Bounded isolated comparisons per selected PSO. Keep the normal sampler
// unchanged when no explicit selection is present.
fn live_materials() -> Option<&'static HashSet<String>> {
    static KEYS: OnceLock<Option<HashSet<String>>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let raw = std::env::var("MORFIN_LIVE_MATERIALS").ok()?;
        let keys: HashSet<_> = raw
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        if keys.len() > 16
            || keys
                .iter()
                .any(|k| k.len() != 32 || !k.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            tracing::warn!("Morfin: invalid live material selection");
            return Some(HashSet::new());
        }
        tracing::info!(count = keys.len(), "Morfin: selected live materials");
        Some(keys)
    })
    .as_ref()
}
// Keep the title state for unmeasured materials. Keys include the
// unmodified shaders and fixed state, never a transient texture index.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MipPolicy {
    Host,
    Primary,
    Title,
}
fn mip_policy(key: &str) -> MipPolicy {
    let policy = match key {
        "ed21e37f52cc92f3cc824d9b4f46b2e7" | "e765117d551d08e0cad8b22223820a2b" => {
            MipPolicy::Primary
        }
        "7e53b81b2925746d5a5ce9acb60e59e1" => MipPolicy::Title,
        _ => return MipPolicy::Host,
    };
    if (frame::requested() || std::env::var("MORFIN_VK_WORLD").as_deref() == Ok("native"))
        && std::env::var_os(crate::mip_bias::SWITCH).is_none()
        && std::env::var_os("MORFIN_SECONDARY_MIP_BIAS").is_none()
    {
        policy
    } else {
        MipPolicy::Host
    }
}

fn color_probe() -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    *ACTIVE.get_or_init(|| std::env::var("MORFIN_COLOR_PROBE").as_deref() == Ok("1"))
}
// A stream can still be transitioning when the first matching mesh is
// recorded. Only a successfully prepared handoff consumes a sample, with a
// separate hard cap on retries even if the resource is never available.
fn attempt_limit(limit: u8, paired: bool, rejected: u8) -> u8 {
    if paired {
        limit.saturating_mul(3)
    } else {
        limit.saturating_add(rejected.min(limit))
    }
}
pub(super) fn before_draw(s: &mut State, list: &HostList, call: Call) -> Option<Box<Probe>> {
    if frame::requested() {
        frame::observe(s, list, call);
        return None;
    }
    static TRACE: OnceLock<bool> = OnceLock::new();
    let trace = *TRACE.get_or_init(|| std::env::var("MORFIN_DRAW_TRACE").as_deref() == Ok("1"));
    if !trace && (!enabled() || !matches!(call, Call::Vertices(_, 1, _, 0) | Call::Mesh(_))) {
        return None;
    }
    static FROM: OnceLock<u64> = OnceLock::new();
    if (crate::frame::current() as u64)
        < *FROM.get_or_init(|| {
            std::env::var("MORFIN_NATIVE_FROM_FRAME")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        })
    {
        return None;
    }
    // Do not consume a pipeline's single validation sample with an early
    // offscreen meshlet if the caller requested large world draws.
    if let Call::Mesh(groups) = call {
        static MIN: OnceLock<u32> = OnceLock::new();
        let threshold = *MIN.get_or_init(|| {
            std::env::var("MORFIN_MESH_MIN_GROUPS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1)
        });
        if groups < threshold {
            return None;
        }
    }
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let this = s.pipeline as This;
    let mut probe = None;
    morfin_world::with_key(this, |k| {
        let selected = live_materials();
        if selected.is_some_and(|keys| !matches!(call, Call::Mesh(_)) || !keys.contains(k)) {
            return;
        }
        let mut seen = SEEN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if selected.is_none() && (seen.contains(k) || seen.len() >= 4096) {
            return;
        }
        #[derive(Default)]
        struct SampleState {
            next: u64,
            count: u8,
            skip: u8,
            rejected: u8,
        }
        static SAMPLES: OnceLock<Mutex<HashMap<String, SampleState>>> = OnceLock::new();
        if selected.is_some() {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let frame = crate::frame::current();
            if frame < NEXT.load(Acquire) {
                return;
            }
            let mut samples = SAMPLES
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !samples.contains_key(k) {
                samples.insert(k.to_owned(), SampleState::default());
            }
            let sample = samples.get_mut(k).unwrap();
            static LIMIT: OnceLock<u8> = OnceLock::new();
            let limit = *LIMIT.get_or_init(|| {
                std::env::var("MORFIN_MATERIAL_SAMPLES")
                    .ok()
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or(4)
                    .clamp(1, 8)
            });
            let paired = color_probe();
            // An occluded draw is useful for checking the depth test, but
            // provides no color sample. Bound retries even if the object never
            // becomes visible. The process-wide budget is still enforced.
            let attempts = attempt_limit(limit, paired, sample.rejected);
            if sample.count >= attempts || frame < sample.next {
                return;
            }
            // Retry the material that actually missed, if it is still visible.
            // Do not starve other materials when that object leaves the frame.
            {
                let history = view_history().lock().unwrap_or_else(|e| e.into_inner());
                if let Some(v) = history.get(k) {
                    if paired && v.visible >= limit {
                        return;
                    }
                    if let Some((tag, until)) = &v.retry {
                        if frame <= *until && !tag.matches(s) {
                            return;
                        }
                        sample.skip = 0;
                    }
                }
            }
            // Rotate through repeated commands: the first meshlet of a PSO
            // can remain occluded forever. Sparse keys wait a few frames.
            if sample.skip > 0 {
                sample.skip -= 1;
                return;
            }
            sample.count += 1;
            sample.skip = if paired {
                [0, 1, 3, 0, 2, 5, 1, 7][usize::from(sample.count) % 8]
            } else {
                match sample.count {
                    2 => 1,
                    3 => 3,
                    _ => 0,
                }
            };
            // Consume more of the camera sweep while a rare material is
            // still visible. Standard replay cadence is unchanged.
            let (repeat, gap) = if color_probe() { (40, 14) } else { (96, 34) };
            sample.next = frame.saturating_add(repeat);
            NEXT.store(frame.saturating_add(gap), Release);
        }
        if selected.is_none() {
            seen.insert(k.to_owned());
        }
        drop(seen);
        if trace && let Some(info) = morfin_world::describe(this) {
            let viewport = s.viewports.first().map(|v| (v.Width, v.Height));
            let args = match call {
                Call::Vertices(n, i, first, instance) => [n, i, first, 0, instance],
                Call::Indexed(n, i, first, base, instance) => [n, i, first, base as u32, instance],
                Call::Mesh(n) => [n, 1, 1, 0, 0],
            };
            tracing::info!(frame=crate::frame::current(),key=k,?call,?args,?viewport,topology=s.topology,quad=s.quad_mask.is_some(),%info,"Morfin: native draw");
        }
        if enabled()
            && let Call::Mesh(n) = call
        {
            // In handoff mode this is the head of a split, before the
            // ordinary dispatch path. Do not prepare every candidate twice
            // while waiting for the requested frame, groups or sample slot.
            if handoff::active() && (s.masked_out() || s.prepare_for(list, true).is_none()) {
                return;
            }
            probe = prepare_mesh(s, list, k, n, None);
            if probe.is_none()
                && handoff::active()
                && let Some(samples) = SAMPLES.get()
                && let Some(sample) = samples.lock().unwrap_or_else(|e| e.into_inner()).get_mut(k)
            {
                sample.rejected = sample.rejected.saturating_add(1);
            }
        }
        if enabled()
            && let Call::Vertices(n, 1, first, 0) = call
            && s.topology == 4
            && s.targets.len() == 1
            && s.depth == 0
            && n <= 65536
            && n > 0
        {
            probe = prepare(s, list, k, n, first);
        }
    });
    probe
}

// Only use title-backed, bound ranges. Do not substitute zeros or another
// buffer when the most recent write belongs to a GPU queue.
fn bytes(addr: u64, len: u64) -> Option<Vec<u8>> {
    if addr == 0
        || len == 0
        || len > 2 * 1024 * 1024
        || crate::host::flights_write(addr as usize, addr.checked_add(len)? as usize)
    {
        return None;
    }
    let mut b = vec![0; len as usize];
    crate::host::read_title(addr as *const u8, &mut b).then_some(b)
}
fn prepare(s: &State, list: &HostList, k: &str, n: u32, first: u32) -> Option<Box<Probe>> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static TOTAL: AtomicUsize = AtomicUsize::new(0);
    if TOTAL.load(Relaxed) >= 16 {
        return None;
    }
    let frame = crate::frame::current();
    let (mut packet, tx) = packet(s, n, first, Some(list))?;
    let h = host()?;
    if TOTAL.fetch_add(1, Relaxed) >= 16 {
        return None;
    }
    // Preserve masked channels from the target before either renderer has
    // performed this draw. Never import the reference result as the initial state.
    if packet.format == 24 && packet.state.attachments[0].colorWriteMask != 15 {
        let [width, height] = packet.size;
        if unsafe { tx.texture.GetDesc() }.Format.0 != 24 {
            return None;
        }
        let image = SceneTexture::attachment(
            &h.device,
            Surface {
                width,
                height,
                dxgi_format: 24,
            },
        )
        .ok()?;
        let dst = image.resource();
        list.hold(Box::new((dst.clone(), tx.clone())));
        let [before, after] = barriers::around(
            &tx.texture,
            barriers::WHOLE,
            barriers::state_layout(4),
            barriers::ACCESS_COPY_SOURCE,
        );
        barriers::record_textures(&list.list, &[before]);
        // SAFETY: both are same-format, single-sample 2D images of exactly
        // the target size. The list keeps the source and destination alive.
        unsafe {
            use crate::host::transition;
            list.list.ResourceBarrier(&[transition(
                dst,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list.list.CopyResource(dst, &tx.texture);
            list.list.ResourceBarrier(&[transition(
                dst,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        barriers::record_textures(&list.list, &[after]);
        packet.initial = Some(image);
    }
    Some(Box::new(Probe {
        packet,
        tx,
        frame,
        name: k.to_owned(),
        before: None,
        geometry: Vec::new(),
        mesh_read: None,
    }))
}
pub(super) fn finish(list: &HostList, probe: Box<Probe>) -> Option<()> {
    let Probe {
        packet,
        tx,
        frame,
        name: k,
        before: initial_read,
        mesh_read,
        ..
    } = *probe;
    let mut extra = Vec::new();
    let (buffer, footprint) = if let Some(set) = &initial_read {
        let mut after = read_planes(list, &tx, &set.colors)?;
        let primary = after.remove(0);
        extra = after;
        primary
    } else {
        let h = host()?;
        // This list just drew to the single-subresource RT. Restore its layout on
        // success and allocation failure before any more host draws can be added.
        let [before, after] = barriers::around(
            &tx.texture,
            barriers::WHOLE,
            barriers::state_layout(4),
            barriers::ACCESS_COPY_SOURCE,
        );
        barriers::record_textures(&list.list, &[before]);
        let result = crate::capture::read_back(&h.device, &list.list, &tx.texture);
        barriers::record_textures(&list.list, &[after]);
        result?
    };
    let sent = Arc::new(AtomicBool::new(false));
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((key(list), Arc::downgrade(&sent)));
    tracing::info!(frame,key=k,initial=packet.initial.is_some(),format=packet.format,shape=?packet.size,?packet.viewport,"Morfin: native direct recorded");
    list.hold(Box::new(Retire(
        sent,
        Some(Sample {
            extra,
            before: initial_read,
            mesh_read,
            packet,
            frame,
            key: k,
            buffer,
            footprint,
            _pin: tx,
        }),
    )));
    Some(())
}

pub(crate) fn present(stage: &mut Presenter) {
    if !enabled() {
        return;
    }
    let Some(sample) = READY.lock().unwrap_or_else(|e| e.into_inner()).pop() else {
        return;
    };
    let Sample {
        extra,
        mesh_read,
        before,
        mut packet,
        frame,
        key,
        buffer,
        footprint,
        ..
    } = sample;
    let gpu_bytes = mesh_read.as_ref().map_or(0, |m| m.bytes);
    if let Some(m) = mesh_read
        && m.resolve(&mut packet).is_none()
    {
        tracing::warn!(frame, key, "Morfin: mesh readback unavailable");
        return;
    }
    let [w, h] = packet.size;
    let textures = packet.textures.len();
    if let Some(mesh) = &mut packet.mesh_depth {
        let resident_bytes = mesh.resident.as_ref().map_or(0, |g| g.geometry_bytes());
        let Some(before) = before else { return };
        let Some(input) = pack_planes(&before.reads, packet.size, mesh.colors.len()) else {
            return;
        };
        let after: Vec<_> = std::iter::once((buffer, footprint)).chain(extra).collect();
        let Some(reference) = pack_planes(&after, packet.size, mesh.colors.len()) else {
            return;
        };
        let targets = mesh.colors.len();
        mesh.previous = input.clone();
        let groups = mesh.groups;
        let pixel_stage = !packet.pixel.is_empty();
        let args = Arguments::from_draw(&packet);
        // D3D12 did not change RT0 for occluded draws. Keep the full
        // validation draw and view feedback but skip redundant color trials.
        let plane = (w as usize) * (h as usize);
        let result = if targets == 6
            && packet.heaps.feedback
            && color_probe()
            && input[5 * plane..9 * plane] != reference[5 * plane..9 * plane]
        {
            stage.sample_color_variants(packet, &reference)
        } else {
            stage.draw_title(packet)
        };
        match result {
            Ok(out) => {
                if let Some(access) = &out.access {
                    let mut hints = view_history().lock().unwrap_or_else(|e| e.into_inner());
                    let last = hints.entry(key.clone()).or_default();
                    last.update(args.clone(), &access.missing, frame);
                    tracing::info!(
                        frame,
                        key,
                        read = access.views.len(),
                        missing = access.missing.len(),
                        explicit_nulls=access.explicit_nulls,
                        unavailable = ?&access.missing[..access.missing.len().min(16)],
                        sampler_fault = access.invalid_sampler,
                        prefetch = last.entries.front().filter(|(a,_)| *a == args).map_or(0, |v|v.1.len()),
                        "Morfin: shader heap feedback"
                    );
                }
                if targets > 0 {
                    let Some(stats) = out.compare_color(&input, &reference, [w, h], targets) else {
                        tracing::warn!(frame, key, "Morfin: mesh plane size mismatch");
                        return;
                    };
                    let verified = !out.default_table && stats.verified();
                    if !out.default_table && stats.written[2] != 0 {
                        if targets == 6 && color_probe() && out.access.is_some() {
                            let mut history =
                                view_history().lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(view) = history.get_mut(&key) {
                                view.visible = view.visible.saturating_add(1);
                            }
                        }
                        if targets == 6
                            && color_probe()
                            && let Some(m) =
                                fidelity::measure(&input, &reference, &out.pixels, plane)
                        {
                            tracing::info!(frame,key,shared=m.shared,mask_delta=m.mask_delta,invalid=m.invalid,
                                depth_ppb=(m.depth_peak*1e9).round() as u64,
                                normals=m.normals,normal_sum_mdeg=(m.normal_sum*1e3).round() as u64,
                                normal_peak_mdeg=(m.normal_peak*1e3).round() as u64,
                                within_two=m.within_two,signed_rgb=?m.signed_rgb,"Morfin: pixel fidelity");
                        }
                        for (variant, sample) in &out.trials {
                            let channel = &sample.color_channels[0];
                            let variant = match *variant {
                                "alternate_bias" if mip_policy(&key) != MipPolicy::Host => {
                                    "host_bias"
                                }
                                "alternate_bias" => "primary",
                                other => other,
                            };
                            tracing::info!(frame,key,variant,n=channel.total,abs=?channel.abs,peak=?channel.peak,
                                bins=?channel.rgb_bins,differences=?sample.differences,"Morfin: paired color trial");
                        }
                    }
                    let written = stats.written;
                    let changed = stats.changed;
                    let differences = stats.differences;
                    let peak_byte_delta = stats.peak_byte_delta;
                    if live_materials().is_some() {
                        for (target, channel) in stats.color_channels.iter().enumerate() {
                            if channel.total != 0 {
                                tracing::info!(frame,key,target,n=channel.total,errors=?channel.errors,abs=?channel.abs,peak=?channel.peak,
                                    bins=?channel.rgb_bins,host=?channel.worst_host,vk=?channel.worst_vk,"Morfin: target bytes");
                            }
                        }
                        tracing::info!(frame,key,common=?stats.common_writes,errors=?stats.common_errors,peak=?stats.common_peak,"Morfin: common writes");
                    }
                    tracing::info!(
                        frame,
                        key,
                        w,
                        h,
                        groups,
                        targets,
                        resident_bytes,
                        textures,
                        ?written,
                        ?changed,
                        ?differences,
                        ?peak_byte_delta,
                        default_table = out.default_table,
                        verified,
                        "Morfin: PengVIn mesh color compared"
                    );
                    return;
                }
                let Some(stats) = out.compare_depth(&input, &reference) else {
                    tracing::warn!(frame, key, "Morfin: mesh depth size mismatch");
                    return;
                };
                tracing::info!(
                    frame,
                    key,
                    groups,
                    w,
                    h,
                    gpu_bytes,
                    resident_bytes,
                    pixel_stage,
                    textures,
                    host_changed = stats.host_changed,
                    vk_changed = out.changed,
                    changed_union = stats.changed_union,
                    equal = stats.equal,
                    pixels = stats.pixels,
                    peak = stats.peak,
                    verified = stats.verified(),
                    arena = out.bytes,
                    "Morfin: PengVIn mesh depth compared"
                );
            }
            Err(error) if targets > 0 => {
                tracing::warn!(frame,key,targets,%error,"Morfin: mesh color rejected")
            }
            Err(error) => tracing::warn!(frame,key,%error,"Morfin: mesh depth rejected"),
        }
        return;
    }
    let mask = packet.state.attachments[0].colorWriteMask;
    let packed = packet.format == 24;
    let result = stage.draw_title(packet);
    let report = match result {
        Ok(r) => r,
        Err(error) => {
            tracing::warn!(frame,key,%error,"Morfin: native direct rejected");
            return;
        }
    };
    let count = (w * h) as usize;
    let texel = report.pixels.len() / count;
    let row = w as usize * texel;
    let pitch = footprint.Footprint.RowPitch as usize;
    let begin = footprint.Offset as usize;
    let end = begin + pitch * (h as usize - 1) + row;
    let mut ptr = std::ptr::null_mut();
    let mut channel_error = [0u64; 4];
    let mut channel_peak = [0u32; 4];
    let mut rgb_equal = 0usize;
    let mut rgb_within_one = 0usize;
    let mut written_equal = 0usize;
    let mut alpha = [[0usize; 4]; 2];
    // SAFETY: only submitted and retired lists reach READY. Check the actual
    // allocation and row stride before inspecting a single readback byte.
    let (equal, host_nonzero) = unsafe {
        if pitch < row
            || end as u64 > buffer.GetDesc().Width
            || buffer
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: begin,
                        End: end,
                    }),
                    Some(&mut ptr),
                )
                .is_err()
            || ptr.is_null()
        {
            return;
        }
        let mut equal = 0;
        let mut nz = 0;
        for (y, out) in report.pixels.chunks_exact(row).enumerate() {
            let actual = std::slice::from_raw_parts(ptr.cast::<u8>().add(begin + pitch * y), row);
            for (a, b) in actual.chunks_exact(texel).zip(out.chunks_exact(texel)) {
                equal += usize::from(a == b);
                nz += usize::from(a.iter().any(|c| *c != 0));
                if packed && texel == 4 {
                    let x = u32::from_le_bytes(a.try_into().unwrap());
                    let y = u32::from_le_bytes(b.try_into().unwrap());
                    alpha[0][(x >> 30) as usize] += 1;
                    alpha[1][(y >> 30) as usize] += 1;
                    let mut differs = 0u32;
                    let mut max_rgb = 0;
                    for i in 0..4 {
                        let delta = ((x >> (10 * i)) & 1023).abs_diff((y >> (10 * i)) & 1023);
                        channel_error[i] += u64::from(delta);
                        channel_peak[i] = channel_peak[i].max(delta);
                        if delta > 0 {
                            differs |= 1 << i;
                        }
                        if i < 3 {
                            max_rgb = max_rgb.max(delta);
                        }
                    }
                    rgb_equal += usize::from(max_rgb == 0);
                    rgb_within_one += usize::from(max_rgb <= 1);
                    written_equal += usize::from(differs & mask == 0);
                }
            }
        }
        buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        (equal, nz)
    };
    if packed {
        tracing::info!(
            frame,
            key,
            mask,
            rgb_equal,
            rgb_within_one,
            written_equal,
            ?channel_error,
            ?channel_peak,
            ?alpha,
            "Morfin: native RGB10A2 difference"
        );
    }
    tracing::info!(
        frame,
        key,
        textures,
        pixels = count,
        equal,
        host_nonzero,
        vulkan_nonzero = report.changed,
        distinct = report.distinct,
        arena = report.bytes,
        "Morfin: PengVIn native direct compared"
    );
}

// Snapshot only the texture actually named by this draw. Copy on its own
// host command list so preceding rendering and resource barriers are respected.
// The Vulkan consumer runs only after the corresponding D3D12 fence retires.
fn snapshot(
    s: &State,
    list: &HostList,
    input: &ResourceInput,
    view: &View,
    mut heap_budget: Option<&mut u64>,
) -> Option<SampledImage> {
    use crate::host::transition;
    let p = crate::pipeline::peek_host_pipeline(s.pipeline as This)?;
    if !p
        .stages
        .iter()
        .flat_map(|stage| stage.plan.tables.iter())
        .any(|t| t.slot == input.slot && t.named.get(input.offset / 8).is_some_and(Option::is_some))
    {
        tracing::info!(?input, "Morfin: native image unbound");
        return None;
    }
    // Use the host's cast/alias registry. Never treat a placed address as a
    // resource pointer or guess which allocation is bound there.
    let resolved = crate::descriptor::host::placed_texture(view);
    let (object, streamed, view) = match resolved.as_ref().unwrap_or(view) {
        &View::Shader(res, view) if res != s.depth && !s.targets.contains(&res) => {
            let pin = resource::held_texture(res)?;
            let tx = resource::host_copy_made(pin.get())?;
            (Some((pin, tx)), None, view)
        }
        view if crate::texevents::takes(view) => {
            // Lookup returns adjusted first mip and count for the resident range.
            // Never initiate a drain or promote a still-streaming level here.
            let (owner, mut words) = crate::texevents::lookup(view).ok()?;
            if !owner.ready()
                || owner.unlanded()
                || owner.rest().0 & D3D12_RESOURCE_STATE_COPY_SOURCE.0 == 0
            {
                tracing::info!(
                    ?input,
                    ready = owner.ready(),
                    rest = owner.rest().0,
                    "Morfin: streamed view not copyable"
                );
                return None;
            }
            let v = crate::descriptor::host::event_srv(owner.made()?, &words)?;
            words[0] = v.Format.0 as u32;
            (None, Some(owner), Some(words))
        }
        _ => return None,
    };
    let src = if let Some((_, tx)) = &object {
        &tx.texture
    } else {
        streamed.as_ref()?.made()?
    };
    // Streamed mip intervals stay read-only for this recording. The host
    // retains the stream owner through retirement. Never cache render targets.
    let cached = if frame::requested() {
        use windows::core::Interface;
        // The same resource and SRV may be referenced by hundreds of
        // materials. Never reuse a renderable view or span a write epoch.
        let writes =
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0;
        let read_only = p.stages.iter().all(|s| {
            let shader = s.translated();
            !shader.stores && !shader.replaced
        });
        // SAFETY: source owners are pinned above and held by the list.
        let flags = unsafe { src.GetDesc() }.Flags.0;
        let safe = flags & writes == 0
            && (read_only || flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0);
        (streamed.is_some() || safe).then(|| (src.as_raw() as usize, view))
    } else {
        None
    };
    if let Some(id) = cached
        && let Some(image) = frame::find_image(list, id)
    {
        return Some(image);
    }
    // SAFETY: the object or stream owner retains the resource.
    let d = unsafe { src.GetDesc() };
    let mip = view.map_or(0, |w| w[4]);
    let format = view.map_or(d.Format.0 as u32, |w| w[0]);
    tracing::info!(
        ?input,
        format,
        source = d.Format.0,
        flags=d.Flags.0,
        rest=?object.as_ref().and_then(|(_,tx)|tx.rest()),
        layout=?object.as_ref().and_then(|(_,tx)|list.layout_of_now(tx,mip)),
        width = d.Width,
        height = d.Height,
        mips = d.MipLevels,
        layers = d.DepthOrArraySize,
        ?view,
        "Morfin: native image input"
    );
    let volume = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    // A volume has one subresource per mip, not one per Z slice.
    let layers = if volume {
        1
    } else {
        u32::from(d.DepthOrArraySize)
    };
    let one_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D;
    // A single scanline can be a long color lookup table. Keep the tighter
    // snapshot cap for surfaces and the allocation budget for all dimensions.
    let max_width = if one_d {
        u64::from(D3D12_REQ_TEXTURE1D_U_DIMENSION)
    } else {
        2048
    };
    if (volume && heap_budget.is_none())
        || (one_d && (layers != 1 || d.Height != 1))
        || (!one_d && !volume && d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D)
        || !(1..=64).contains(&layers)
        || (layers > 1
            && (view.is_none()
                || !morfin_vk::vk::interop::shared_array_supported(
                    d.Width.try_into().ok()?,
                    d.Height,
                    format,
                )))
        || d.SampleDesc.Count != 1
        || !(1..=max_width).contains(&d.Width)
        || !(1..=2048).contains(&d.Height)
        || !matches!(
            format,
            2 | 10
                | 16
                | 24
                | 26
                | 28
                | 29
                | 34
                | 35
                | 41
                | 49
                | 54
                | 56
                | 61
                | 65
                | 87
                | 91
                | 71
                | 72
                | 74
                | 75
                | 77
                | 78
                | 80
                | 81
                | 83
                | 84
                | 95
                | 96
                | 98
                | 99
        )
        || (d.Format.0 as u32 != format
            && !matches!(
                (d.Format.0, format),
                (9, 10)
                    | (15, 16)
                    | (23, 24)
                    | (27, 28 | 29)
                    | (70, 71 | 72)
                    | (73, 74 | 75)
                    | (76, 77 | 78)
                    | (79, 80 | 81)
                    | (82, 83 | 84)
                    | (94, 95 | 96)
                    | (97, 98 | 99)
                    | (33, 34 | 35)
                    | (39, 41)
                    | (48, 49)
                    | (53, 54 | 56)
                    | (60, 61)
                    | (90, 87 | 91)
            ))
        || view.is_some_and(|w| {
            w[1] != (if volume {
                D3D12_SRV_DIMENSION_TEXTURE3D.0 as u32
            } else if one_d {
                2
            } else if layers > 1 {
                5
            } else {
                4
            }) || mip >= u32::from(d.MipLevels)
                || mip > 14
                || w[6] != 0
                || (!volume && !one_d && layers == 1 && w[7] != 0)
                || (layers > 1 && (w[7] != layers || w[8] != 0 || w[9] != 0))
                || w[2] != D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        })
    {
        return None;
    }
    let remaining = u32::from(d.MipLevels).checked_sub(mip)?;
    let levels = match view.map(|v| v[5]) {
        None | Some(u32::MAX) => remaining,
        Some(n) if (1..=remaining).contains(&n) => n,
        _ => return None,
    };
    if levels == 0 || levels > 15 {
        return None;
    }
    // D3D12 numbers mips within each array layer. The destination may have
    // fewer levels than the source, so calculate both strides independently.
    let subresources = || {
        (0..layers).flat_map(|layer| {
            (0..levels).map(move |level| {
                (
                    layer * levels + level,
                    layer * u32::from(d.MipLevels) + mip + level,
                )
            })
        })
    };
    let mut prepare = Vec::new();
    let mut restore = Vec::new();
    let mut restore_rest = None;
    if let Some((_, tx)) = &object {
        if let Some(rest) = tx.rest() {
            if rest & D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32 == 0 {
                // HostList::uses performs the transition for owned SRVs.
                let read = (D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0
                    | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0)
                    as u32;
                if !frame::requested() || rest & read == 0 {
                    return None;
                }
                restore_rest = Some(rest);
            }
        } else {
            for (_, mip) in subresources() {
                let layout = list.layout_of_now(tx, mip)?;
                let shader = barriers::holds(layout, barriers::ACCESS_SHADER_RESOURCE);
                // The title can leave a resource in UAV or COPY_DEST between
                // command lists. Follow the host's block-read path, bracket
                // each mip and restore its exact incoming scope.
                if !shader
                    && !(frame::requested()
                        && (matches!(
                            layout,
                            barriers::LAYOUT_UNORDERED_ACCESS
                                | barriers::LAYOUT_COPY_DEST
                                | 20
                                | 26
                                | 23
                                | 29
                        ) || barriers::holds(layout, barriers::ACCESS_COPY_SOURCE)))
                {
                    if frame::requested() {
                        tracing::debug!(layout, format, "Morfin: incompatible texture layout");
                    }
                    return None;
                }
                if !barriers::holds(layout, barriers::ACCESS_COPY_SOURCE) {
                    let [mut a, mut b] = barriers::around(
                        &tx.texture,
                        [mip, 0, 0, 0, 0, 0],
                        layout,
                        barriers::ACCESS_COPY_SOURCE,
                    );
                    if shader {
                        a.access[0] = barriers::ACCESS_SHADER_RESOURCE;
                        b.access[1] = barriers::ACCESS_SHADER_RESOURCE;
                    }
                    prepare.push(a);
                    restore.push(b);
                }
            }
        }
    }
    let shape = Surface {
        width: (d.Width as u32 >> mip).max(1),
        height: (d.Height >> mip).max(1),
        dxgi_format: format,
    };
    if matches!(
        format,
        71 | 72 | 74 | 75 | 77 | 78 | 80 | 81 | 83 | 84 | 95 | 96 | 98 | 99
    ) && (shape.width % 4 != 0 || shape.height % 4 != 0)
    {
        return None;
    }
    let depth_or_layers = if volume {
        let z = u32::from(d.DepthOrArraySize).checked_shr(mip)?.max(1);
        if !morfin_vk::vk::interop::shared_volume_supported(shape, z) {
            return None;
        }
        z
    } else {
        layers
    };
    let device = &host()?.device;
    // The frame path stages a packed linear upload. Only the legacy
    // comparison and handoff paths require importable D3D images.
    let requested = D3D12_RESOURCE_DESC {
        Dimension: d.Dimension,
        Width: u64::from(shape.width),
        Height: shape.height,
        DepthOrArraySize: depth_or_layers as u16,
        MipLevels: levels as u16,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32),
        SampleDesc: d.SampleDesc,
        ..Default::default()
    };
    let mut charge = |bytes| match heap_budget {
        Some(ref mut budget) if bytes != 0 && bytes <= **budget => {
            if frame::requested() && !frame::reserve_image(bytes) {
                return false;
            }
            **budget -= bytes;
            true
        }
        None => true,
        _ => false,
    };
    enum Input {
        Image(SceneTexture),
        Linear(morfin_vk::vk::interop::TextureUpload),
    }
    let material = if frame::requested() {
        let upload = morfin_vk::vk::interop::TextureUpload::new(device, &requested, &mut charge)
            .map_err(|error| {
                if error != "texture upload budget" {
                    tracing::warn!(%error,"Morfin: frame texture staging failed");
                }
            })
            .ok()?;
        Input::Linear(upload)
    } else {
        if !charge(unsafe {
            device
                .GetResourceAllocationInfo(0, &[requested])
                .SizeInBytes
        }) {
            return None;
        }
        let image = if volume {
            SceneTexture::sampled_3d(device, shape, levels, depth_or_layers)
        } else if one_d {
            SceneTexture::sampled_1d(device, shape, levels)
        } else if layers == 1 {
            SceneTexture::sampled(device, shape, levels)
        } else {
            SceneTexture::sampled_array(device, shape, levels, layers)
        }
        .map_err(|error| tracing::warn!(%error,"Morfin: native image import failed"))
        .ok()?;
        Input::Image(image)
    };
    let dst = match &material {
        Input::Linear(u) => u.resource(),
        Input::Image(t) => t.resource(),
    };
    // Retain the COM resources even if a later descriptor fails validation.
    list.hold(Box::new(dst.clone()));
    if let Some((pin, tx)) = &object {
        list.hold(Box::new(tx.clone()));
        list.uses(pin.get(), tx, barriers::ACCESS_COPY_SOURCE);
    } else {
        list.hold(Box::new(streamed.as_ref()?.clone()));
    }
    list.flush_pending_barriers();
    if !prepare.is_empty() {
        barriers::record_textures(&list.list, &prepare);
    }
    // SAFETY: the validated view covers complete subresources with one sample. Its
    // first mip becomes level zero and every following level halves in lockstep.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            dst,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        let location = |p: &ID3D12Resource, sub| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(p),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: sub,
            },
        };
        for (target_level, source_level) in subresources() {
            let target = match &material {
                Input::Image(_) => location(dst, target_level),
                Input::Linear(u) => D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(dst),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: u.footprint(target_level).expect("checked view extent"),
                    },
                },
            };
            list.list
                .CopyTextureRegion(&target, 0, 0, 0, &location(src, source_level), None);
        }
        list.list.ResourceBarrier(&[transition(
            dst,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    if !restore.is_empty() {
        barriers::record_textures(&list.list, &restore);
    }
    if let (Some(rest), Some((pin, tx))) = (restore_rest, &object) {
        list.uses(pin.get(), tx, rest);
        list.flush_pending_barriers();
    }
    let extent = [d.Width as u32, d.Height];
    let image = match material {
        Input::Image(t) => SampledImage::new(t, extent, mip),
        Input::Linear(u) => SampledImage::staged(u, extent, mip),
    };
    if let Some(id) = cached {
        frame::keep_image(list, id, image.clone(), streamed.is_some());
    }
    Some(image)
}

fn packet(
    s: &State,
    n: u32,
    first: u32,
    capture: Option<&HostList>,
) -> Option<(DirectDraw, Arc<resource::HostTexture>)> {
    let mut packet = morfin_world::direct(s.pipeline as This)?;
    packet.quad_mask = s.quad_mask;
    let inputs = constants_and_buffers(&packet.vertex, &packet.pixel).ok()?;
    if inputs.len() > 4
        || !matches!(
            packet.format,
            10 | 24 | 26 | 28 | 29 | 34 | 35 | 41 | 42 | 49 | 54 | 61
        )
    {
        return None;
    }
    let [v] = s.viewports.as_slice() else {
        return None;
    };
    let [r] = s.scissors.as_slice() else {
        return None;
    };
    packet.viewport = DrawViewport {
        x: v.TopLeftX,
        y: v.TopLeftY,
        width: v.Width,
        height: v.Height,
        near: v.MinDepth,
        far: v.MaxDepth,
        clip: [r.left, r.top, r.right, r.bottom],
    };
    packet.vertices = n;
    packet.instances = 1;
    packet.first = first;
    let pin = resource::held_texture(s.targets[0])?;
    let tx = resource::host_copy_made(pin.get())?;
    let d = unsafe { tx.texture.GetDesc() };
    if tx.rest().is_some()
        || d.Width > 4096
        || d.Height > 4096
        || d.Width * u64::from(d.Height) > 2097152
        || d.MipLevels != 1
        || d.DepthOrArraySize != 1
        || d.SampleDesc.Count != 1
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
    {
        return None;
    }
    packet.size = [d.Width as u32, d.Height];
    for input in inputs {
        let &Root::Table(addr) = s.roots_ref(false).get(input.slot as usize)? else {
            return None;
        };
        let view = crate::descriptor::view(addr.checked_add(input.offset as u64 * 4)?)?;
        if input.kind == InputKind::Texture {
            packet
                .textures
                .push(snapshot(s, capture?, &input, &view, None)?);
            packet.inputs.push((input, 0, Vec::new()));
            continue;
        }
        let (va, len, stride) = match (&view, input.kind) {
            (View::Constant(a, size), InputKind::Constants) => (*a, u64::from(*size), 0),
            (_, InputKind::Buffer) => {
                let (a, len) = crate::descriptor::host::buffer_range(&view)?;
                let words: &[u32] = match &view {
                    View::Shader(_, Some(d)) => d,
                    View::Placed(false, _, d) => d,
                    _ => return None,
                };
                if words[1] != 1 || (words[7] == 0 && words[8] & 1 == 0) {
                    return None;
                }
                (a, len, words[7])
            }
            _ => return None,
        };
        let data = bytes(va, len)?;
        packet.inputs.push((input, stride, data));
    }
    for el in &packet.layout {
        if packet.vertex_buffers.iter().any(|a| a.0 == el.slot) {
            continue;
        }
        let vb = s.vertex.get(el.slot as usize)?;
        let data = bytes(vb.address, vb.size.into())?;
        packet.vertex_buffers.push((el.slot, vb.stride, data));
    }
    Some((packet, tx))
}

// Pipeline identities include the unmodified title shaders and the fixed
// graphics state. Only these full-coverage, no-depth, no-blend procedural
// targets have been compared against the original host output. Never replace
// arbitrary three-vertex draws or draws whose coverage depends on a mask.
fn verified_target(key: &str) -> Option<([u32; 2], u32)> {
    match key {
        "07c935b99a4c19f9c77e23da34dfb356" => Some(([64, 2], 26)),
        "3efa5a6b6027c50eac1ec9318838d924" => Some(([64, 64], 10)),
        "7b7f24c4c46a86a882777243ccdd4ff9" => Some(([127, 128], 35)),
        "20427c062b9aa08c94917d711da3c8e5" => Some(([256, 256], 26)),
        "a088f2a2540a221d679aa316ae9da7d2" => Some(([256, 256], 34)),
        _ => None,
    }
}
pub(super) fn replace_direct(
    s: &State,
    list: &HostList,
    n: u32,
    instances: u32,
    first: u32,
    first_instance: u32,
) -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    if !*ACTIVE.get_or_init(|| {
        std::env::var("MORFIN_VK_WORLD").as_deref() == Ok("native")
            && std::env::var("MORFIN_VK_COMPOSE").as_deref() == Ok("1")
    }) || (n, instances, first, first_instance) != (3, 1, 0, 0)
        || s.topology != 4
        || s.quad_mask.is_some()
        || s.targets.len() != 1
        || s.depth != 0
    {
        return false;
    }
    let mut replaced = false;
    morfin_world::with_key(s.pipeline as This, |k| {
        if let Some((size, format)) = verified_target(k) {
            replaced = route(s, list, k, size, format).is_some();
            if !replaced {
                tracing::warn!(key = k, "Morfin: native target fallback");
            }
        }
    });
    replaced
}
fn route(s: &State, list: &HostList, k: &str, size: [u32; 2], format: u32) -> Option<()> {
    use crate::host::transition;
    let (draw, tx) = packet(s, 3, 0, None)?;
    let v = draw.viewport;
    let [w, h] = size;
    if draw.size != size
        || draw.format != format
        || draw.inputs.len() != 1
        || draw.inputs[0].0.kind != InputKind::Buffer
        || !draw.layout.is_empty()
        || v.x != 0.
        || v.y != 0.
        || v.width != w as f32
        || v.height != h as f32
        || v.clip != [0, 0, w as i32, h as i32]
    {
        return None;
    }
    let actual = unsafe { tx.texture.GetDesc() }.Format.0 as u32;
    if actual != format && !matches!((format, actual), (10, 9) | (34 | 35, 33)) {
        return None;
    }
    let shared = morfin_vk::vk::interop::render_title(&host()?.device, draw)
        .map_err(|error| tracing::warn!(key=k,%error,"Morfin: native target unavailable"))
        .ok()?;
    let [before, after] = barriers::around(
        &tx.texture,
        barriers::WHOLE,
        barriers::state_layout(4),
        barriers::ACCESS_COPY_DEST,
    );
    barriers::record_textures(&list.list, &[before]);
    // SAFETY: the imported image has completed and is in COMMON. The list
    // retains both resources and restores the title's single RT subresource.
    unsafe {
        let src = shared.resource();
        list.list.ResourceBarrier(&[transition(
            src,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyResource(&tx.texture, src);
        list.list.ResourceBarrier(&[transition(
            src,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    barriers::record_textures(&list.list, &[after]);
    list.hold(Box::new((shared, tx)));
    tracing::info!(
        frame = crate::frame::current(),
        key = k,
        width = w,
        height = h,
        format,
        "Morfin: native Vulkan target recorded instead of host draw"
    );
    Some(())
}

/// Read on the presentation thread, only after this exact command list has
/// retired. Drop padding between rows. Never seed a draw from its own output.
type Readback = (ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT);
struct Planes {
    colors: Vec<Arc<resource::HostTexture>>,
    reads: Vec<Readback>,
}
fn pack_planes(planes: &[Readback], size: [u32; 2], colors: usize) -> Option<Vec<u8>> {
    if colors == 0 && planes.len() == 1 {
        return plane_bytes(&planes[0], size, 2);
    }
    if !matches!(colors, 2 | 6) || planes.len() != 2 + colors {
        return None;
    }
    let mut result = Vec::with_capacity(size[0] as usize * size[1] as usize * (5 + 4 * colors));
    for (i, plane) in planes.iter().enumerate() {
        result.extend(plane_bytes(plane, size, if i == 1 { 1 } else { 4 })?)
    }
    Some(result)
}
fn plane_bytes((buffer, footprint): &Readback, [w, h]: [u32; 2], stride: usize) -> Option<Vec<u8>> {
    let row = w as usize * stride;
    let rows = h as usize;
    let pitch = footprint.Footprint.RowPitch as usize;
    let start = usize::try_from(footprint.Offset).ok()?;
    if w == 0
        || h == 0
        || pitch < row
        || footprint.Footprint.Width != w
        || footprint.Footprint.Height != h
    {
        return None;
    }
    let end = start
        .checked_add(pitch.checked_mul(rows - 1)?)?
        .checked_add(row)?;
    let mut result = Vec::with_capacity(row * rows);
    let mut ptr = std::ptr::null_mut();
    // SAFETY: only the verified [start,end) part of a completed readback is read.
    unsafe {
        if end as u64 > buffer.GetDesc().Width {
            return None;
        }
        buffer
            .Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: start,
                    End: end,
                }),
                Some(&mut ptr),
            )
            .ok()?;
        if !ptr.is_null() {
            for y in 0..rows {
                result.extend_from_slice(std::slice::from_raw_parts(
                    ptr.cast::<u8>().add(start + pitch * y),
                    row,
                ));
            }
        }
        buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
    }
    (result.len() == row * rows).then_some(result)
}

// A D32_FLOAT_S8X24 texture has two separate copy planes. Preserve both
// across the draw, along with every bound color channel (including masked ones).
fn read_planes(
    list: &HostList,
    depth: &Arc<resource::HostTexture>,
    colors: &[Arc<resource::HostTexture>],
) -> Option<Vec<Readback>> {
    let h = host()?;
    let mut reads = Vec::with_capacity(colors.len() + 2);
    for (i, tx) in std::iter::once(depth).chain(colors).enumerate() {
        let state = if i == 0 { super::DEPTH_WRITE } else { 4 };
        let [src, restore] = barriers::around(
            &tx.texture,
            barriers::WHOLE,
            barriers::state_layout(state),
            barriers::ACCESS_COPY_SOURCE,
        );
        barriers::record_textures(&list.list, &[src]);
        let planes = if i == 0 && !colors.is_empty() { 2 } else { 1 };
        let mut ok = true;
        for plane in 0..planes {
            let Some(copy) =
                crate::capture::read_back_of(&h.device, &list.list, &tx.texture, plane)
            else {
                ok = false;
                break;
            };
            // Keep earlier copies live even if a subsequent allocation fails.
            list.hold(Box::new((copy.0.clone(), tx.clone())));
            reads.push(copy);
        }
        barriers::record_textures(&list.list, &[restore]);
        if !ok {
            return None;
        }
    }
    Some(reads)
}

fn color_targets(
    s: &State,
    formats: &[u32],
    size: [u32; 2],
) -> Option<Vec<Arc<resource::HostTexture>>> {
    if formats.len() != s.targets.len() || formats.len() != s.target_views.len() {
        return None;
    }
    let mut result = Vec::new();
    for (i, (&res, &fmt)) in s.targets.iter().zip(formats).enumerate() {
        if res == s.depth || s.targets[..i].contains(&res) {
            return None;
        }
        let v = s.target_views[i].desc()?;
        if v.Format.0 as u32 != fmt
            || !matches!(
                v.ViewDimension,
                D3D12_RTV_DIMENSION_TEXTURE2D | D3D12_RTV_DIMENSION_TEXTURE2DARRAY
            )
        {
            return None;
        }
        let pin = resource::held_texture(res)?;
        let tx = resource::host_copy_made(pin.get())?;
        // SAFETY: the pin and the copied COM reference outlive GetDesc.
        let d = unsafe { tx.texture.GetDesc() };
        if tx.rest().is_some()
            || d.Width != u64::from(size[0])
            || d.Height != size[1]
            || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || d.MipLevels != 1
            || d.DepthOrArraySize != 1
            || d.SampleDesc.Count != 1
            || (d.Format.0 as u32 != fmt
                && !matches!((d.Format.0, fmt), (27, 28 | 29) | (33, 34) | (90, 87)))
        {
            return None;
        }
        result.push(tx);
    }
    Some(result)
}
fn prepare_mesh(
    s: &State,
    list: &HostList,
    k: &str,
    n: u32,
    leader: Option<&Probe>,
) -> Option<Box<Probe>> {
    let following = leader.is_some();
    use morfin_vk::vk::world_pipeline::{LIVE_SLOTS, mesh_material};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static TOTAL: AtomicUsize = AtomicUsize::new(0);
    static LARGE: AtomicUsize = AtomicUsize::new(0);
    static COLOR: OnceLock<String> = OnceLock::new();
    let frame = frame::requested();
    let mode = if frame {
        "only"
    } else {
        COLOR
            .get_or_init(|| std::env::var("MORFIN_MESH_COLOR").unwrap_or_default())
            .as_str()
    };
    let color = !s.targets.is_empty();
    // When requested, log only the last completed validation step for a
    // rejected draw, never the descriptor addresses or the actual contents.
    struct Audit<'a> {
        key: &'a str,
        phase: &'static str,
        slot: usize,
        count: u64,
        on: bool,
    }
    impl Drop for Audit<'_> {
        fn drop(&mut self) {
            if frame::requested() && !self.phase.is_empty() {
                frame::skipped(self.phase);
            }
            if self.on {
                tracing::info!(
                    key = self.key,
                    phase = self.phase,
                    slot = self.slot,
                    bytes = self.count,
                    "Morfin: mesh color skipped"
                );
            }
        }
    }
    static AUDIT: OnceLock<bool> = OnceLock::new();
    let mut audit = Audit {
        key: k,
        phase: "depth state",
        slot: 0,
        count: u64::from(s.depth_state),
        on: color
            && matches!(s.targets.len(), 2 | 6)
            && *AUDIT.get_or_init(|| std::env::var("MORFIN_DRAW_TRACE").as_deref() == Ok("1")),
    };
    if n == 0
        || n > 65535
        || (color
            && (!matches!(s.targets.len(), 2 | 6) || !matches!(mode, "1" | "only" | "textures")))
        || (!color && matches!(mode, "only" | "textures"))
        || s.depth == 0
        || s.depth_state != super::DEPTH_WRITE
    {
        return None;
    }
    if !frame && TOTAL.load(Relaxed) >= 32 {
        audit.phase = "session sample limit";
        return None;
    }
    audit.phase = "pipeline";
    let mut packet = morfin_world::mesh(s.pipeline as This, n)?;
    packet.quad_mask = s.quad_mask;
    audit.phase = "viewport or depth";
    let [v] = s.viewports.as_slice() else {
        return None;
    };
    let [r] = s.scissors.as_slice() else {
        return None;
    };
    packet.viewport = DrawViewport {
        x: v.TopLeftX,
        y: v.TopLeftY,
        width: v.Width,
        height: v.Height,
        near: v.MinDepth,
        far: v.MaxDepth,
        clip: [r.left, r.top, r.right, r.bottom],
    };
    packet.instances = 1;
    let pin = resource::held_texture(s.depth)?;
    let tx = resource::host_copy_made(pin.get())?;
    // SAFETY: the pinned target stays alive while inspecting its resource.
    let desc = unsafe { tx.texture.GetDesc() };
    if tx.rest().is_some()
        || if color {
            !matches!(desc.Format.0, 19 | 20)
                || desc.Width * u64::from(desc.Height) > 2097152
                || desc.Width * u64::from(desc.Height) % 4 != 0
        } else {
            !matches!(desc.Format.0, 53 | 55)
        }
        || desc.MipLevels != 1
        || desc.DepthOrArraySize != 1
        || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || desc.Width > 4096
        || desc.Height > 8192
        || desc.Width * u64::from(desc.Height) > 8388608
        || !s.depth_view.as_ref()?.depth_desc().is_some_and(|v| {
            v.Format.0 as u32 == packet.format
                && matches!(
                    v.ViewDimension,
                    D3D12_DSV_DIMENSION_TEXTURE2D | D3D12_DSV_DIMENSION_TEXTURE2DARRAY
                )
        })
    {
        return None;
    }
    packet.size = [desc.Width as u32, desc.Height];
    audit.phase = "render targets";
    let formats = &packet.mesh_depth.as_ref()?.colors;
    let colors = if color {
        color_targets(s, formats, packet.size)?
    } else {
        Vec::new()
    };
    for face in &mut packet.state.faces {
        face[6] = s.stencil.unwrap_or(0) & 255;
    }
    audit.phase = "shader resources";
    let (inputs, plan) = mesh_material(&packet.vertex, &packet.pixel)
        .map_err(|error| {
            if audit.on {
                tracing::info!(key=k,%error,"Morfin: mesh resource requirements")
            }
        })
        .ok()?;
    if color {
        tracing::debug!(key = k, ?formats, ?inputs, "Morfin: mesh material bindings");
    }
    if inputs.len() > morfin_vk::vk::interop::MAX_MESH_INPUTS {
        return None;
    }
    packet.heaps.feedback = color
        && plan.resource_word.is_some()
        && (frame
            || (live_materials().is_some()
                && std::env::var("MORFIN_HEAP_FEEDBACK").as_deref() == Ok("1")));
    let mut total = 0;
    let mut sources = Vec::new();
    let mut resident = Vec::new();
    let mut images = Vec::new();
    let mut indirect = Vec::new();
    static VRAM: OnceLock<bool> = OnceLock::new();
    let large =
        frame || *VRAM.get_or_init(|| std::env::var("MORFIN_MESH_VRAM").as_deref() == Ok("1"));
    let mut total_gpu = 0u64;
    let isolated = frame
        || color
            && !handoff::active()
            && live_materials().is_some()
            && std::env::var("MORFIN_MESH_WIDE_PROBE").as_deref() == Ok("1");
    let geometry_budget = if isolated {
        morfin_vk::vk::interop::MeshBuffer::PROBE_BYTES
    } else {
        morfin_vk::vk::interop::MeshBuffer::LIVE_BYTES
    };
    for input in inputs {
        audit.phase = "descriptor";
        audit.slot = packet.inputs.len();
        audit.count = 0;
        let mut pinned = None;
        let root = s.roots_ref(false).get(input.slot as usize)?;
        let (a, len, stride) = match (root, input.kind) {
            (Root::Constants(words), InputKind::Inline) if (1..=16).contains(&words.len()) => {
                packet.inputs.push((
                    input,
                    0,
                    words.iter().flat_map(|w| w.to_le_bytes()).collect(),
                ));
                continue;
            }
            (&Root::View(a, 0), InputKind::RootBuffer) if frame => {
                // A sizeless SRV points to the tail of its original allocation.
                // Match State::root_srv, never extend it to the containing
                // D3D upload slab or read an arbitrary range through the CPU.
                audit.phase = "unsized root";
                if crate::shadow::in_null_page(a) {
                    return None;
                }
                let src = bound_source(s, packet.inputs.len(), a, 0, input.kind, None)?;
                let left = if let Some(shadow) = &src.pin {
                    shadow.left(a)
                } else {
                    s.upload_blocks
                        .iter()
                        .find_map(|b| root_tail(b.start, b.len, a))?
                };
                audit.count = left;
                total_gpu = total_gpu.checked_add(left)?;
                if left == 0 || total_gpu > geometry_budget {
                    return None;
                }
                resident.push(MeshSource { len: left, ..src });
                packet.inputs.push((input, 0, Vec::new()));
                continue;
            }
            (&Root::View(a, len), InputKind::RootBuffer) => (a, len, 0),
            (&Root::Table(address), kind) => {
                let view = crate::descriptor::view(address.checked_add(input.offset as u64 * 4)?)?;
                match (&view, kind) {
                    (_, InputKind::Texture) => {
                        if images.len() + 1 >= LIVE_SLOTS as usize {
                            return None;
                        }
                        if plan.resource_word.is_some() && s.heaps[0] != 0 {
                            let heap = crate::descriptor::heap(s.heaps[0] as This);
                            let handle = address.checked_add(input.offset as u64 * 4)?;
                            if let Some(index) = heap.index(handle)
                                && heap.handle(index) == Some(handle)
                            {
                                packet.heaps.alias_image(index, images.len());
                            }
                        }
                        images.push((input, view));
                        packet.inputs.push((input, 0, Vec::new()));
                        continue;
                    }
                    (View::Constant(a, l), InputKind::Constants) => (*a, u64::from(*l), 0),
                    (_, InputKind::Buffer) => {
                        let (a, l) = crate::descriptor::host::buffer_range(&view)?;
                        let desc: &[u32] = match &view {
                            View::Shader(_, Some(words)) => words,
                            View::Placed(false, _, words) => words,
                            _ => return None,
                        };
                        audit.phase = "buffer type";
                        audit.count = u64::from(desc[0]);
                        if desc[1] != 1 {
                            return None;
                        }
                        let element = match desc[0] {
                            2 => 16,
                            62 if frame => 1,
                            _ => 0,
                        };
                        if element > 0
                            && desc[7] == 0
                            && desc[8] == 0
                            && l > 0
                            && l == u64::from(desc[6]) * element
                        {
                            packet
                                .heaps
                                .bind_typed(packet.inputs.len(), desc[0], desc[2]);
                        } else if !(desc[0] == 39 && desc[8] & 1 != 0
                            || desc[0] == 0 && desc[7] > 0)
                        {
                            return None;
                        }
                        if let Some((copy, from, len)) =
                            crate::descriptor::host::try_buffer_copy(&view).ok()?
                        {
                            if (from, len) != (a, l) {
                                return None;
                            }
                            pinned = Some(copy.shared());
                        }
                        (a, l, desc[7])
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        // Candidate slots come exclusively from the draw's bound, CPU-current
        // index SRV. Never read an owned GPU buffer through its CPU shadow.
        if color && input.kind == InputKind::Buffer && plan.resource_word.is_some() {
            for read in plan.views.iter().filter(|r| {
                r.table_slot == input.slot
                    && r.table_word as usize == input.word
                    && r.table_offset as usize == input.offset
            }) {
                let index = (|| {
                    if audit.on {
                        tracing::info!(
                            key = k,
                            offset = read.offset,
                            source_size = len,
                            heap = s.heaps[0] != 0,
                            owned = pinned.as_ref().is_some_and(|shadow| shadow.owned()),
                            "Morfin: material index source"
                        );
                    }
                    if s.heaps[0] == 0 || pinned.as_ref().is_some_and(|shadow| shadow.owned()) {
                        return None;
                    }
                    let Root::Constants(words) =
                        s.roots_ref(false).get(read.constant_slot as usize)?
                    else {
                        return None;
                    };
                    let offset = read.byte_offset(words, len)?;
                    let pos = a.checked_add(offset)?;
                    if crate::regions::touches_owned(pos as usize, 4) {
                        return None;
                    }
                    let id = u32::from_le_bytes(bytes(pos, 4)?.try_into().ok()?);
                    let heap = crate::descriptor::heap(s.heaps[0] as This);
                    let handle = heap.handle(id)?;
                    if heap.samplers() {
                        return None;
                    }
                    Some((id, handle))
                })();
                if let Some((id, handle)) = index {
                    if !indirect.iter().any(|&(_, idx, _)| idx == id) {
                        indirect.push((input, id, handle));
                    }
                } else {
                    packet.heaps.mark_missing();
                }
            }
        }
        audit.phase = "buffer source";
        audit.count = len;
        // Material commands can name several sub-2 MiB views in one packet.
        // Keep their GPU-owned ranges resident too, preserving the small CPU limit.
        if large
            && input.kind == InputKind::Buffer
            && (len > 2 * 1024 * 1024 || (color && len >= 32768 && pinned.is_some()))
        {
            total_gpu = total_gpu.checked_add(len)?;
            if total_gpu > geometry_budget {
                audit.phase = "geometry budget";
                audit.count = total_gpu;
                return None;
            }
            audit.phase = "GPU buffer binding";
            if !color && desc.Height < 640 {
                return None;
            }
            let src = bound_source(s, packet.inputs.len(), a, len, input.kind, pinned)?;
            resident.push(src);
            packet.inputs.push((input, stride, Vec::new()));
            continue;
        }
        total = u64::checked_add(total, len)?;
        if total > 2 * 1024 * 1024 {
            return None;
        }
        let data =
            if let Some(src) = bound_source(s, packet.inputs.len(), a, len, input.kind, pinned) {
                sources.push(src);
                Vec::new()
            } else {
                bytes(a, len).or_else(|| {
                    tracing::info!(key = k, ?input, len, "Morfin: mesh buffer unavailable");
                    None
                })?
            };
        packet.inputs.push((input, stride, data));
    }
    indirect.retain(|&(_, index, _)| !packet.heaps.has_image(index));
    let required = indirect.len();
    if packet.heaps.feedback
        && s.heaps[0] != 0
        && let Some(source) = indirect.first().map(|p| p.0).or_else(|| {
            packet.inputs.iter().map(|p| p.0).find(|i| {
                plan.views.iter().any(|v| {
                    v.table_slot == i.slot
                        && v.table_word as usize == i.word
                        && v.table_offset as usize == i.offset
                })
            })
        })
    {
        let args = Arguments::from_draw(&packet);
        let hints = view_history()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(k)
            .and_then(|v| v.entries.iter().find(|(tag, _)| *tag == args))
            .map(|(_, ids)| ids.clone())
            .unwrap_or_default();
        if audit.on {
            tracing::info!(
                key = k,
                blocks = args.0.len(),
                hints = hints.len(),
                "Morfin: material argument match"
            );
        }
        let heap = crate::descriptor::heap(s.heaps[0] as This);
        for id in hints {
            if heap.samplers() || images.len() + indirect.len() + 1 >= LIVE_SLOTS as usize {
                break;
            }
            if !packet.heaps.has_image(id)
                && !indirect.iter().any(|p| p.1 == id)
                && let Some(handle) = heap.handle(id)
            {
                indirect.push((source, id, handle));
            }
        }
    }
    let image_count = images.len() + indirect.len();
    if image_count >= LIVE_SLOTS as usize {
        audit.phase = "material image capacity";
        return None;
    }
    // An unimportable view must not claim the only textured sample. Limit
    // attempts separately so partial copies cannot consume unbounded memory.
    struct Reservation(Option<&'static AtomicUsize>);
    impl Drop for Reservation {
        fn drop(&mut self) {
            if let Some(counter) = self.0 {
                counter.store(0, Relaxed);
            }
        }
    }
    let mut reservation = Reservation(None);
    if color && !frame {
        audit.phase = "sample budget";
        static PAIR: AtomicUsize = AtomicUsize::new(0);
        static GBUFFER: AtomicUsize = AtomicUsize::new(0);
        static TEXTURED: AtomicUsize = AtomicUsize::new(0);
        static LAYERED: AtomicUsize = AtomicUsize::new(0);
        if image_count == 0 && mode == "textures" {
            return None;
        }
        let limit = if colors.len() == 2 {
            &PAIR
        } else if image_count == 0 {
            &GBUFFER
        } else if image_count >= 3 {
            &LAYERED
        } else {
            &TEXTURED
        };
        if live_materials().is_none() {
            if limit.compare_exchange(0, 1, Relaxed, Relaxed).is_err() {
                return None;
            }
            reservation.0 = Some(limit);
        }
        static ATTEMPTS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
        let class = if colors.len() == 2 {
            0
        } else if image_count >= 3 {
            2
        } else {
            1
        };
        if live_materials().is_none()
            && image_count != 0
            && ATTEMPTS[class].fetch_add(1, Relaxed) >= 3
        {
            return None;
        }
    } else if !frame && desc.Width * u64::from(desc.Height) > 262144 {
        // Bound transient memory even if several command lists retire together.
        static WIDE: AtomicUsize = AtomicUsize::new(0);
        if total_gpu > 64 * 1024 * 1024 {
            if WIDE.fetch_add(1, Relaxed) >= 1 {
                return None;
            }
        } else if LARGE.fetch_add(1, Relaxed) >= 2 {
            return None;
        }
    }
    if !frame && TOTAL.fetch_add(1, Relaxed) >= 32 {
        return None;
    }
    if color && image_count != 0 && plan.uses_samplers() {
        audit.phase = "sampler heap";
        if s.heaps[1] == 0 {
            return None;
        }
        let heap = crate::descriptor::heap(s.heaps[1] as This);
        if !heap.samplers() {
            return None;
        }
        let count = u32::try_from(heap.end().checked_sub(heap.start)? / 16).ok()?;
        let policy = mip_policy(k);
        let probe = packet.heaps.feedback && color_probe();
        packet
            .heaps
            .capture_sampler_pairs(&plan, count, |index| {
                match crate::descriptor::view(heap.handle(index)?)? {
                    View::ConsoleSampler(mut words) => {
                        let host = crate::mip_bias::adjust_console(&words);
                        if policy == MipPolicy::Title {
                            // Retain the title's explicit bias, without another
                            // render-scale adjustment for this material.
                            let title = crate::sampler::console(&words);
                            return Some((
                                title,
                                if probe {
                                    host.MipLODBias
                                } else {
                                    title.MipLODBias
                                },
                            ));
                        }
                        if (policy == MipPolicy::Host && !probe) || f32::from_bits(words[12]) == 0.0
                        {
                            return Some((host, host.MipLODBias));
                        }
                        // Modify a private copy only. Reuse the same scale, filtering,
                        // limits and address modes as the host descriptor.
                        words[12] = 0;
                        let native = crate::mip_bias::adjust_console(&words);
                        if policy == MipPolicy::Primary {
                            Some((
                                native,
                                if probe {
                                    host.MipLODBias
                                } else {
                                    native.MipLODBias
                                },
                            ))
                        } else {
                            Some((host, native.MipLODBias))
                        }
                    }
                    View::Sampler(words) => {
                        // SAFETY: the standard descriptor is exactly thirteen DWORDs.
                        const {
                            assert!(std::mem::size_of::<D3D12_SAMPLER_DESC>() == 52);
                        }
                        let raw =
                            unsafe { words.as_ptr().cast::<D3D12_SAMPLER_DESC>().read_unaligned() };
                        let host = crate::mip_bias::adjust(raw);
                        Some((host, host.MipLODBias))
                    }
                    _ => None,
                }
            })
            .map_err(|error| tracing::info!(key=k,%error,"Morfin: sampler unavailable"))
            .ok()?;
    }
    audit.phase = "texture import";
    audit.count = images.len() as u64;
    // Direct and indexed descriptors share a single per-draw copy budget.
    const HEAP_BUDGET: u64 = 128 * 1024 * 1024;
    let mut heap_budget = HEAP_BUDGET;
    for (input, view) in images {
        audit.slot = usize::from(input.slot);
        let image = snapshot(s, list, &input, &view, Some(&mut heap_budget)).or_else(|| {
            if audit.on {
                tracing::info!(
                    key = k,
                    ?input,
                    remaining = heap_budget,
                    "Morfin: direct material view unavailable"
                );
            }
            None
        })?;
        packet.textures.push(image);
    }
    // Only the indexed table sees these views. Keep explicit descriptors
    // first and never let a failed import shift a later shader's lookup.
    audit.phase = "heap image import";
    let static_count = packet.textures.len();
    let requested = indirect.len();
    for (i, (source, index, handle)) in indirect.into_iter().enumerate() {
        let view = crate::descriptor::view(handle);
        // A null SRV is a real D3D12 descriptor. An absent descriptor,
        // rejected format or failed snapshot still counts as unresolved.
        if matches!(view.as_ref(), Some(View::Shader(0, _))) {
            packet.heaps.bind_null_srv(index);
            continue;
        }
        let Some(tex) = view
            .as_ref()
            .and_then(|view| snapshot(s, list, &source, view, Some(&mut heap_budget)))
        else {
            if packet.heaps.feedback {
                let kind = match view.as_ref() {
                    None => "none",
                    Some(View::Shader(..)) => "srv",
                    Some(View::Placed(false, ..)) => "placed",
                    Some(_) => "other",
                };
                tracing::info!(key = k, index, kind, "Morfin: heap slot unavailable");
            }
            if i < required {
                packet.heaps.mark_missing();
            }
            continue;
        };
        packet.heaps.alias_image(index, packet.textures.len());
        packet.textures.push(tex);
    }
    if audit.on && !plan.views.is_empty() {
        let imported = packet.textures.len() - static_count;
        tracing::info!(
            key = k,
            static_count,
            expected = plan.views.len(),
            slots = packet.heaps.sampler_count(),
            incomplete = packet.heaps.unresolved(),
            "Morfin: live bindings"
        );
        let bytes = HEAP_BUDGET - heap_budget;
        tracing::info!(
            key = k,
            reads = plan.views.len(),
            requested,
            imported,
            bytes,
            "Morfin: indexed material views"
        );
    }
    if image_count != 0 && packet.textures.is_empty() {
        return None;
    }
    if color && !packet.textures.is_empty() {
        audit.phase = "material bindings";
        let incomplete = packet
            .material_needs_defaults()
            .map_err(|error| tracing::info!(key=k,%error,"Morfin: material unavailable"))
            .ok()?;
        if (frame || following) && incomplete {
            // Leave the original command on the host. The first draw can
            // still learn its own accesses without losing a valid prefix.
            audit.phase = "batch material discovery";
            return None;
        }
    }
    audit.phase = "GPU handoff";
    // Small pinned buffers, including root SRVs and CBVs, already belong
    // to this command list. Pack them beside the large geometry instead of
    // reading them back and uploading the same bytes again on the CPU.
    if large && color && !resident.is_empty() && !sources.is_empty() {
        let bytes = resident.iter().chain(&sources).try_fold(0u64, |n, s| {
            n.checked_add(s.len.checked_next_multiple_of(256)?)
        });
        if bytes.is_some_and(|v| v <= geometry_budget) && sources.iter().all(|s| s.len > 0) {
            if audit.on {
                tracing::info!(
                    key = k,
                    inputs = sources.len(),
                    bytes = sources.iter().map(|s| s.len).sum::<u64>(),
                    "Morfin: mesh arguments kept on GPU"
                );
            }
            resident.append(&mut sources);
        }
    }
    // In frame mode publishing the geometry ends preparation. Do all
    // fallible reads first. Preserve the original order on the live path.
    let record = |sources: &mut Vec<MeshSource>| {
        if sources.is_empty() {
            return Some(None);
        }
        MeshRead::record(list, std::mem::take(sources))
            .map(Some)
            .or_else(|| {
                tracing::info!(key = k, "Morfin: mesh recording failed");
                None
            })
    };
    let mut mesh_read = if frame { record(&mut sources)? } else { None };
    let mut geometry = Vec::new();
    if !resident.is_empty() {
        if !following && handoff::batch_limit() > 1 {
            geometry = resident.iter().map(Interval::from_source).collect();
        }
        packet.mesh_depth.as_mut()?.resident = Some(
            share_geometry(
                list,
                resident,
                leader,
                isolated,
                frame
                    && crate::pipeline::peek_host_pipeline(s.pipeline as This).is_some_and(|p| {
                        p.stages.iter().all(|stage| {
                            let shader = stage.translated();
                            !shader.stores && !shader.replaced
                        })
                    }),
            )
            .map_err(|error| {
                if error != "frame input budget" {
                    tracing::warn!(key=k,%error,"Morfin: shared geometry unavailable");
                }
            })
            .ok()?,
        );
    }
    if !frame {
        mesh_read = record(&mut sources)?;
    }
    let mode = handoff::shared_mode();
    if let Some(verify) = mode
        && !following
    {
        let gpu = morfin_vk::vk::interop::MeshPlanes::new(&host()?.device, packet.size, verify)
            .map_err(|error| tracing::warn!(key=k,%error,"Morfin: shared G-buffer unavailable"))
            .ok()?;
        packet.mesh_depth.as_mut()?.planes = Some(gpu);
    }
    let reads = if frame || following || mode == Some(false) {
        Vec::new()
    } else {
        read_planes(list, &tx, &colors)?
    };
    let before = Planes { colors, reads };
    reservation.0 = None;
    audit.on = false;
    audit.phase = "";
    Some(Box::new(Probe {
        packet,
        tx,
        frame: crate::frame::current(),
        name: k.to_owned(),
        before: Some(before),
        geometry,
        mesh_read,
    }))
}
// Valid only while the original sources are pinned by this exact prefix.
// Matching a guest address alone would alias recycled shadow allocations.
#[derive(Clone, Copy)]
struct Interval {
    slot: usize,
    resource: usize,
    offset: u64,
    length: u64,
}
impl Interval {
    fn from_source(s: &MeshSource) -> Self {
        use windows::core::Interface;
        Self {
            slot: s.slot,
            resource: s.src.as_raw() as usize,
            offset: s.offset,
            length: s.len,
        }
    }
    fn same_bytes(&self, other: &Self) -> bool {
        self.resource == other.resource
            && self.offset == other.offset
            && self.length == other.length
    }
}
#[test]
fn morfin_mesh_reuse_requires_an_identical_pinned_interval() {
    let a = Interval {
        slot: 1,
        resource: 42,
        offset: 0,
        length: 131072,
    };
    assert!(a.same_bytes(&Interval { slot: 2, ..a }));
    assert!(!a.same_bytes(&Interval { resource: 43, ..a }));
    assert!(!a.same_bytes(&Interval { offset: 4, ..a }));
    assert!(!a.same_bytes(&Interval { length: 65536, ..a }));
}

struct MeshSource {
    slot: usize,
    buffer_view: bool,
    src: ID3D12Resource,
    offset: u64,
    len: u64,
    /// Keep a pooled allocation alive in addition to the backing buffer.
    pin: Option<Arc<crate::shadow::Shadow>>,
}
struct MeshRead {
    buffer: ID3D12Resource,
    bytes: usize,
    copies: Vec<(usize, usize, usize)>,
}
impl MeshRead {
    fn record(list: &HostList, sources: Vec<MeshSource>) -> Option<Self> {
        use crate::{barriers::Wait, hostmem::Pool};
        let mut bytes = 0usize;
        let mut copies = Vec::new();
        for part in &sources {
            // SAFETY: the source is the pinned upload block or shadow of the bound descriptor.
            let desc = unsafe { part.src.GetDesc() };
            if part.len == 0
                || desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
                || part.offset.checked_add(part.len)? > desc.Width
            {
                tracing::info!(
                    slot = part.slot,
                    len = part.len,
                    offset = part.offset,
                    width = desc.Width,
                    "Morfin: invalid mesh readback range"
                );
                return None;
            }
            copies.push((part.slot, bytes, part.len as usize));
            bytes = bytes
                .checked_add(usize::try_from(part.len).ok()?)?
                .next_multiple_of(16);
        }
        let buffer = host()?.read_back_buffer(Pool::Diagnostics, bytes as u64)?;
        list.flush_pending_barriers();
        for (s, (_, at, _)) in sources.iter().zip(&copies) {
            if s.pin.as_ref().is_some_and(|p| p.owned()) {
                barriers::wait_for_copy(list, Wait::CopyBefore, &s.src, None);
            }
            // SAFETY: bounded non-overlapping destinations in a private readback buffer.
            unsafe {
                list.list
                    .CopyBufferRegion(&buffer, *at as u64, &s.src, s.offset, s.len);
            }
            if s.pin.as_ref().is_some_and(|p| p.owned()) {
                barriers::wait_for_copy(list, Wait::CopyAfter, &s.src, None);
            }
        }
        list.hold(Box::new((sources, buffer.clone())));
        Some(Self {
            buffer,
            bytes,
            copies,
        })
    }
    fn resolve(&self, packet: &mut DirectDraw) -> Option<()> {
        let mut ptr = std::ptr::null_mut();
        if self.copies.iter().any(|&(slot, at, len)| {
            slot >= packet.inputs.len()
                || !packet.inputs[slot].2.is_empty()
                || at.checked_add(len).is_none_or(|n| n > self.bytes)
        }) {
            return None;
        }
        // SAFETY: the owning list has retired, and every recorded region is in bounds.
        unsafe {
            if self.buffer.GetDesc().Width < self.bytes as u64 {
                return None;
            }
            self.buffer
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: self.bytes,
                    }),
                    Some(&mut ptr),
                )
                .ok()?;
            if !ptr.is_null() {
                for &(slot, at, len) in &self.copies {
                    packet.inputs[slot].2 =
                        std::slice::from_raw_parts(ptr.cast::<u8>().add(at), len).to_vec();
                }
            }
            self.buffer
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        (!ptr.is_null()).then_some(())
    }
}

fn root_tail(start: u64, len: u64, at: u64) -> Option<u64> {
    start.checked_add(len)?;
    len.checked_sub(at.checked_sub(start)?).filter(|n| *n > 0)
}
#[test]
fn morfin_root_tail_stops_at_the_upload_block_boundary() {
    assert_eq!(root_tail(256, 32, 256), Some(32));
    assert_eq!(root_tail(256, 32, 272), Some(16));
    assert_eq!(root_tail(256, 32, 288), None);
    assert_eq!(root_tail(256, 32, 255), None);
    assert_eq!(root_tail(u64::MAX - 1, 32, u64::MAX), None);
}
fn bound_source(
    s: &State,
    slot: usize,
    addr: u64,
    len: u64,
    kind: InputKind,
    copy: Option<Arc<crate::shadow::Shadow>>,
) -> Option<MeshSource> {
    if kind == InputKind::RootBuffer
        && let Some(b) = s
            .upload_blocks
            .iter()
            .find(|b| addr >= b.start && addr - b.start < b.len)
    {
        let (buffer, at, _) = b.copy.as_ref()?;
        let skip = addr - b.start;
        if len > b.len - skip {
            return None;
        }
        return Some(MeshSource {
            slot,
            buffer_view: false,
            src: buffer.clone(),
            offset: at.checked_add(skip)?,
            len,
            pin: None,
        });
    }
    let shadow = match kind {
        InputKind::Buffer => copy?,
        InputKind::RootBuffer => crate::shadow::find(addr, 1)?,
        InputKind::Constants => crate::shadow::find(addr, len).filter(|s| s.owned())?,
        _ => return None,
    };
    if shadow.left(addr) < len {
        return None;
    }
    Some(MeshSource {
        slot,
        buffer_view: kind == InputKind::Buffer,
        src: shadow.buffer.clone(),
        offset: shadow.offset_in(addr)?,
        len,
        pin: Some(shadow),
    })
}

/// Preserve the exact descriptor ranges, including FirstElement and slab offset.
/// No host mapping is requested for these geometry bytes.
fn share_geometry(
    list: &HostList,
    mut sources: Vec<MeshSource>,
    leader: Option<&Probe>,
    isolated: bool,
    read_only: bool,
) -> Result<morfin_vk::vk::interop::MeshBuffer, String> {
    use crate::{barriers::Wait, host::transition};
    let device = &host().ok_or("missing device")?.device;
    // The thin translator admits only read-only state updates between
    // these draws. All ranges in the first copy stay pinned by list.hold.
    let reuse = leader.and_then(|p| {
        let depth = p.packet.mesh_depth.as_ref()?;
        let plan: Vec<_> = sources
            .iter()
            .map(|s| {
                let request = Interval::from_source(s);
                let parent = p
                    .geometry
                    .iter()
                    .find(|r| r.same_bytes(&request))
                    .map(|r| r.slot);
                (s.slot, s.len, parent)
            })
            .collect();
        let index = depth.following.len() + 1;
        let member = depth.resident.as_ref()?.batch_member(index, &plan)?;
        let reused: u64 = plan.iter().filter(|p| p.2.is_some()).map(|p| p.1).sum();
        sources.retain(|s| !plan.iter().any(|p| p.0 == s.slot && p.2.is_some()));
        tracing::info!(
            member = index,
            reused,
            private = sources.iter().map(|s| s.len).sum::<u64>(),
            "Morfin: shared batch geometry"
        );
        Some(member)
    });
    let gpu = if frame::requested() {
        let gpu = frame::geometry(device, list, &mut sources, read_only)?;
        if sources.is_empty() {
            return Ok(gpu);
        }
        gpu
    } else if let Some(view) = reuse {
        if sources.is_empty() {
            return Ok(view);
        }
        view
    } else {
        let plan: Vec<_> = sources.iter().map(|s| (s.slot, s.len)).collect();
        if isolated {
            morfin_vk::vk::interop::MeshBuffer::isolated_probe(device, &plan)?
        } else {
            morfin_vk::vk::interop::MeshBuffer::new(device, &plan)?
        }
    };
    let dst = gpu.resource();
    let mut destinations = Vec::new();
    for s in &sources {
        // SAFETY: the command list owns a reference to each source allocation.
        let desc = unsafe { s.src.GetDesc() };
        let (offset, n) = gpu.destination(s.slot).ok_or_else(|| {
            if frame::requested() {
                frame::invalidate();
            }
            "missing range"
        })?;
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
            || s.len != u64::from(n)
            || s.offset
                .checked_add(s.len)
                .is_none_or(|end| end > desc.Width)
        {
            if frame::requested() {
                frame::invalidate();
            }
            return Err("geometry extent".into());
        }
        destinations.push(offset);
    }
    list.flush_pending_barriers();
    // SAFETY: distinct source and destination buffers. Only the original list
    // writes these ranges. Its retirement precedes the external acquire.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            dst,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        for (s, offset) in sources.iter().zip(destinations) {
            if s.pin.as_ref().is_some_and(|p| p.owned()) {
                barriers::wait_for_copy(list, Wait::CopyBefore, &s.src, None);
            }
            list.list
                .CopyBufferRegion(dst, offset, &s.src, s.offset, s.len);
            if s.pin.as_ref().is_some_and(|p| p.owned()) {
                barriers::wait_for_copy(list, Wait::CopyAfter, &s.src, None);
            }
        }
        list.list.ResourceBarrier(&[transition(
            dst,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    list.hold(Box::new((sources, dst.clone())));
    Ok(gpu)
}
