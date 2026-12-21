//! Only observe successfully prepared direct commands. A bounded opt-in test
//! compares independent Vulkan output after the original host list retires.
use super::{HostList, Root, State, This, View};
use crate::{barriers, host::host, pipeline::morfin_world, resource};
use pengvin_vk::vk::{
    interop::{Presenter, SceneTexture, Surface},
    world_pipeline::{
        DirectDraw, DrawViewport, InputKind, ResourceInput, SampledImage, constants_and_buffers,
    },
};
use std::{
    collections::HashSet,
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

pub(super) fn observe(s: &State, list: &HostList, call: Call) {
    let _ = before_draw(s, list, call);
}
pub(super) struct Probe {
    packet: DirectDraw,
    tx: Arc<resource::HostTexture>,
    frame: u64,
    name: String,
}

pub(super) fn before_draw(s: &State, list: &HostList, call: Call) -> Option<Box<Probe>> {
    static TRACE: OnceLock<bool> = OnceLock::new();
    let trace = *TRACE.get_or_init(|| std::env::var("MORFIN_DRAW_TRACE").as_deref() == Ok("1"));
    if !trace && (!enabled() || !matches!(call, Call::Vertices(_, 1, _, 0))) {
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
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let this = s.pipeline as This;
    let mut probe = None;
    morfin_world::with_key(this, |k| {
        let mut seen = SEEN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if seen.contains(k) || seen.len() >= 4096 {
            return;
        }
        seen.insert(k.to_owned());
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
    }))
}
pub(super) fn finish(list: &HostList, probe: Box<Probe>) -> Option<()> {
    let Probe {
        packet,
        tx,
        frame,
        name: k,
    } = *probe;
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
    let (buffer, footprint) = result?;
    let sent = Arc::new(AtomicBool::new(false));
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((key(list), Arc::downgrade(&sent)));
    tracing::info!(frame,key=k,initial=packet.initial.is_some(),format=packet.format,shape=?packet.size,?packet.viewport,"Morfin: native direct recorded");
    list.hold(Box::new(Retire(
        sent,
        Some(Sample {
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
        packet,
        frame,
        key,
        buffer,
        footprint,
        ..
    } = sample;
    let [w, h] = packet.size;
    let textures = packet.textures.len();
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
) -> Option<SampledImage> {
    use crate::host::transition;
    let p = crate::pipeline::peek_host_pipeline(s.pipeline as This)?;
    if !p
        .stages
        .iter()
        .flat_map(|stage| stage.plan.tables.iter())
        .any(|t| t.slot == input.slot && t.named.get(input.offset / 8).is_some_and(Option::is_some))
    {
        tracing::debug!(?input, "Morfin: native image unbound");
        return None;
    }
    let &View::Shader(res, view) = view else {
        return None;
    };
    if res == s.depth || s.targets.contains(&res) {
        return None;
    }
    let pin = resource::held_texture(res)?;
    let tx = resource::host_copy_made(pin.get())?;
    let d = unsafe { tx.texture.GetDesc() };
    let mip = view.map_or(0, |w| w[4]);
    let format = view.map_or(d.Format.0 as u32, |w| w[0]);
    tracing::info!(
        ?input,
        format,
        source = d.Format.0,
        width = d.Width,
        height = d.Height,
        mips = d.MipLevels,
        layers = d.DepthOrArraySize,
        ?view,
        "Morfin: native image input"
    );
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.DepthOrArraySize != 1
        || d.SampleDesc.Count != 1
        || !(1..=2048).contains(&d.Width)
        || !(1..=2048).contains(&d.Height)
        || !matches!(
            format,
            2 | 10 | 16 | 24 | 26 | 28 | 34 | 35 | 41 | 49 | 54 | 61 | 87
        )
        || (d.Format.0 as u32 != format
            && !matches!(
                (d.Format.0, format),
                (9, 10)
                    | (15, 16)
                    | (23, 24)
                    | (27, 28)
                    | (33, 34 | 35)
                    | (39, 41)
                    | (48, 49)
                    | (53, 54)
                    | (60, 61)
                    | (90, 87)
            ))
        || view.is_some_and(|w| {
            w[1] != 4
                || mip >= u32::from(d.MipLevels)
                || mip > 14
                || w[6] != 0
                || w[7] != 0
                || w[2] != D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        })
        || (d.MipLevels != 1 && !view.is_some_and(|w| w[5] == 1))
    {
        return None;
    }
    let mut bracket = None;
    if let Some(rest) = tx.rest() {
        if rest & D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32 == 0 {
            return None;
        }
    } else {
        let layout = list.layout_of_now(&tx, mip)?;
        if !barriers::holds(layout, barriers::ACCESS_SHADER_RESOURCE) {
            return None;
        }
        if !barriers::holds(layout, barriers::ACCESS_COPY_SOURCE) {
            let [mut a, mut b] = barriers::around(
                &tx.texture,
                [mip, 0, 0, 0, 0, 0],
                layout,
                barriers::ACCESS_COPY_SOURCE,
            );
            a.access[0] = barriers::ACCESS_SHADER_RESOURCE;
            b.access[1] = barriers::ACCESS_SHADER_RESOURCE;
            bracket = Some((a, b));
        }
    }
    let shape = Surface {
        width: (d.Width as u32 >> mip).max(1),
        height: (d.Height >> mip).max(1),
        dxgi_format: format,
    };
    let material = SceneTexture::new(&host()?.device, shape)
        .map_err(|error| tracing::warn!(%error,"Morfin: native image import failed"))
        .ok()?;
    // Retain the COM resources even if a later descriptor fails validation.
    list.hold(Box::new((material.resource().clone(), tx.clone())));
    list.uses(pin.get(), &tx, barriers::ACCESS_COPY_SOURCE);
    list.flush_pending_barriers();
    if let Some((a, _)) = &bracket {
        barriers::record_textures(&list.list, std::slice::from_ref(a))
    }
    // SAFETY: exact same view and sample count. Only the requested mip is copied.
    unsafe {
        let dst = material.resource();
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
        list.list.CopyTextureRegion(
            &location(dst, 0),
            0,
            0,
            0,
            &location(&tx.texture, mip),
            None,
        );
        list.list.ResourceBarrier(&[transition(
            dst,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    if let Some((_, b)) = bracket {
        barriers::record_textures(&list.list, &[b]);
    }
    Some(SampledImage {
        texture: material,
        extent: [d.Width as u32, d.Height],
        base_mip: mip,
    })
}

fn packet(
    s: &State,
    n: u32,
    first: u32,
    capture: Option<&HostList>,
) -> Option<(DirectDraw, Arc<resource::HostTexture>)> {
    let mut packet = morfin_world::direct(s.pipeline as This)?;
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
            packet.textures.push(snapshot(s, capture?, &input, &view)?);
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
    let shared = pengvin_vk::vk::interop::render_title(&host()?.device, draw)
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
