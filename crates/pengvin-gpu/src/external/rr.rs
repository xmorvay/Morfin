use super::dlss::guides;
use crate::d3d12x::{backend, crumbs, release_slots, sync, textures};
use crate::host_rt::{
    self,
    parts::{self, Part},
};
use crate::vk::{NativeImage, dlssg, ffi::*};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

pub(crate) const REFLECTIONS: u32 = 0xffe0_c0cb;
const DIFFUSE: u32 = 0x845c_3237;
const DIFFUSE_NO_HALF: u32 = 0x20bf_e5a6;
pub(crate) const DISTANT_SHADOWS: u32 = 0x3a87_e43f;

pub(crate) fn trace_only(code: &mut [u8]) -> Option<()> {
    if code.len() != 23528
        || Sha256::digest(&*code)[..]
            != [
                0xbb, 0xdc, 0x07, 0x3f, 0xc8, 0xe1, 0xa6, 0x2b, 0xd3, 0x15, 0xa4, 0xff, 0x4a, 0xac,
                0xa3, 0x9d, 0x41, 0xa4, 0xf9, 0xf8, 0x79, 0x81, 0x2d, 0x6c, 0x4a, 0xcc, 0xf5, 0xae,
                0xaf, 0x7f, 0xfa, 0x86,
            ]
    {
        return None;
    }
    for history in [0x3bf8, 0x4490, 0x4d04, 0x5550] {
        code[history + 2..history + 4].copy_from_slice(&0xbf82u16.to_le_bytes());
    }
    Some(())
}

pub(crate) fn lighting_part(program: u32) -> Option<Part> {
    let part = match program {
        DIFFUSE | DIFFUSE_NO_HALF => Part::Lighting,
        DISTANT_SHADOWS => Part::Shadows,
        _ => return None,
    };
    (PROVIDER.get().is_some() && active(part)).then_some(part)
}

fn active(part: Part) -> bool {
    host_rt::ray_tracing() && parts::parts_off() & part.bit() == 0
}

pub(crate) type Lighting = [[u32; 8]; 2];

pub const DLL: &str = "amd_fidelityfx_denoiser_dx12.dll";
pub const LIB: &str = "libpengvin_rr.so";
pub const SHA: &str = "4ca5182d5c8a855441e0c82673716e4776f9afcfadfdb4225d2fc6113b0f853c";

pub fn verify(image: &[u8]) -> bool {
    format!("{:x}", Sha256::digest(image)) == SHA
}

type Create = unsafe extern "C" fn(
    VkPhysicalDevice,
    VkDevice,
    &[usize; 3],
    u32,
    u32,
    u32,
    &mut usize,
    &mut [VkImageView; 2],
) -> *const c_char;
type Plan = unsafe extern "C" fn(usize, &Frame, &mut u32) -> *const c_char;
type Record = unsafe extern "C" fn(usize, VkCommandBuffer, &Frame);
type Destroy = unsafe extern "C" fn(usize);
type Import = unsafe extern "C" fn(u32) -> usize;

pub struct Bridge {
    create: Create,
    plan: Plan,
    record: Record,
    destroy: Destroy,
    import: Import,
}

impl Bridge {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join(LIB);
        let symbol = super::dlss::symbols(&path)?;
        unsafe {
            Ok(Self {
                create: std::mem::transmute::<*mut c_void, Create>(symbol(
                    c"rr_create_lighting_v1",
                )?),
                plan: std::mem::transmute::<*mut c_void, Plan>(symbol(c"rr_plan")?),
                record: std::mem::transmute::<*mut c_void, Record>(symbol(c"rr_record")?),
                destroy: std::mem::transmute::<*mut c_void, Destroy>(symbol(c"rr_destroy")?),
                import: std::mem::transmute::<*mut c_void, Import>(symbol(c"rr_import")?),
            })
        }
    }

    pub fn imports(&self) -> Result<[usize; 3], String> {
        let imports = std::array::from_fn(|i| unsafe { (self.import)(i as u32) });
        if imports.contains(&0) {
            return Err("Incomplete denoiser interface".into());
        }
        Ok(imports)
    }

    pub fn install(self, api: [usize; 3]) -> Result<(), String> {
        PROVIDER
            .set(Mutex::new(Provider {
                bridge: self,
                effects: Part::ALL.map(|part| Effect {
                    api: Some(api),
                    part,
                    current: None,
                    previous: None,
                }),
                measurement: None,
                _tracking: guides::track(),
            }))
            .map_err(|_| "Denoiser already installed".into())
    }
}

struct Context {
    handle: usize,
    destroy: Destroy,
    lighting: Option<Lighting>,
    size: [u32; 2],
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.handle) };
    }
}

struct Provider {
    bridge: Bridge,
    effects: [Effect; 3],
    measurement: Option<Measurement>,
    _tracking: guides::Tracking,
}
struct Effect {
    api: Option<[usize; 3]>,
    part: Part,
    current: Option<Arc<Context>>,
    previous: Option<Camera>,
}
static PROVIDER: OnceLock<Mutex<Provider>> = OnceLock::new();

struct Measurement {
    start: u64,
    filtered: [u64; 3],
    enabled: [bool; 3],
}

pub fn begin_measurement() {
    if let Some(provider) = PROVIDER.get() {
        provider
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .measurement = Some(Measurement {
            start: crate::frame::current(),
            filtered: [0; 3],
            enabled: Part::ALL.map(active),
        });
    }
}

pub fn measurement_complete() -> bool {
    let Some(provider) = PROVIDER.get() else {
        return false;
    };
    let mut state = provider.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Measurement {
        start,
        filtered,
        enabled,
    }) = state.measurement.take()
    else {
        return false;
    };
    let frames = crate::frame::current().saturating_sub(start);
    tracing::info!(
        frames,
        ?filtered,
        ?enabled,
        "AMD Ray Regeneration: measured coverage"
    );
    enabled.contains(&true)
        && enabled == Part::ALL.map(active)
        && enabled
            .into_iter()
            .zip(filtered)
            .all(|(on, n)| !on || n > 0 && frames.abs_diff(n) <= 1)
}

type Matrix = [[f32; 4]; 4];
#[repr(C)]
struct Frame {
    inputs: [VkImageView; 7],
    output: VkImageView,
    view: Matrix,
    projection: Matrix,
    camera_delta: [f32; 3],
    jitter: [f32; 2],
    previous_z: [f32; 4],
    reset: u32,
}

const _: () = {
    assert!(size_of::<Frame>() == 232);
    assert!(std::mem::offset_of!(Frame, output) == 56);
    assert!(std::mem::offset_of!(Frame, view) == 64);
    assert!(std::mem::offset_of!(Frame, projection) == 128);
    assert!(std::mem::offset_of!(Frame, camera_delta) == 192);
    assert!(std::mem::offset_of!(Frame, jitter) == 204);
    assert!(std::mem::offset_of!(Frame, previous_z) == 212);
    assert!(std::mem::offset_of!(Frame, reset) == 228);
};

/// How far apart the frame counts of two consecutive passes may be. The count moves when the title starts a frame
/// on its own thread, while the pass is recorded later on another: one pass can read the count before it moves and
/// the next after it has moved twice. Asking for exactly one apart threw the history away many times a second, and
/// the indirect light jumped brighter with each reset and settled again over seconds.
const FRAME_JITTER: u64 = 2;

/// Whether a pass at frame count `next` can take on the history of the pass at `last`.
fn follows(last: u64, next: u64) -> bool {
    next.checked_sub(last).is_some_and(|gap| gap <= FRAME_JITTER)
}

struct Camera {
    number: u64,
    basis: [[f32; 3]; 4],
    scale: [f32; 2],
    near: f32,
    far: f32,
    jitter: [f32; 2],
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn words<const N: usize>(at: u64) -> Option<[u32; N]> {
    let mut data = [0u32; N];
    let bytes = unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<u8>(), N * 4) };
    crumbs::peek(at, bytes).then_some(data)
}

fn constants(table: u32, slot: u64) -> Option<u64> {
    let [lo, hi] = words(u64::from(table) + slot * 32)?;
    (lo != 0).then_some(u64::from(lo) | (u64::from(hi & 0xffff) << 32))
}

fn image(table: u32, slot: u64, format: u32, size: [u32; 2]) -> Option<Arc<NativeImage>> {
    let (va, 0, id) = release_slots::view_of(&words(u64::from(table) + slot * 32)?)? else {
        return None;
    };
    let native = textures::from_slot(va, id)?;
    let d = &native.desc;
    (d.dxgi_format == format
        && [d.width, d.height] == size
        && d.samples == 1
        && d.array_layers == 1
        && d.image_type == VK_IMAGE_TYPE_2D
        && native.default_view != 0
        && native.effective_usage & VK_IMAGE_USAGE_SAMPLED_BIT != 0)
        .then_some(native)
}

struct Inputs {
    size: [u32; 2],
    camera: Camera,
    images: [Arc<NativeImage>; 7],
    output: VkImageView,
}

impl Inputs {
    fn read(global: u32, pass: u32, part: Part) -> Option<Self> {
        let (projection, view_slot) = match part {
            Part::Reflections => (1, 11),
            Part::Lighting => (0, 27),
            Part::Shadows => (4, 12),
        };
        let cb = words::<19>(constants(pass, projection)?)?.map(f32::from_bits);
        let [w, h] = [cb[17] as u32, cb[18] as u32];
        if cb[17] != w as f32
            || cb[18] != h as f32
            || w == 0
            || h == 0
            || !w.is_multiple_of(2)
            || !h.is_multiple_of(2)
            || !cb[0..=14].iter().all(|v| v.is_finite())
            || !(cb[0] > 0.0 && cb[1] > 0.0 && cb[13] > 0.0 && cb[14] > cb[13])
        {
            return None;
        }
        let size = [w / 2, h / 2];
        let full = [w, h];
        let number = crate::frame::current();
        let (surface, velocity) = match part {
            Part::Reflections => (
                Some(image(global, 56, 20, full)?),
                Some(image(global, 66, 34, full)?),
            ),
            Part::Lighting => (Some(image(global, 86, 20, full)?), None),
            Part::Shadows => (None, Some(image(pass, 9, 34, full)?)),
        };
        let [base, normal, specular, motion] = guides::lighting_materials(
            number,
            surface.as_ref().map(|s| s.image),
            velocity.as_ref().map(|v| v.image),
            full,
        )?;
        let images = match part {
            Part::Reflections => [
                image(pass, 8, 26, size)?,
                image(pass, 2, 34, size)?,
                image(pass, 7, 41, size)?,
                motion,
                normal,
                specular,
                image(pass, 4, 42, size)?,
            ],
            Part::Lighting | Part::Shadows => {
                let (radiance, depth) = if part == Part::Shadows {
                    (image(pass, 10, 57, size)?, image(pass, 7, 41, full)?)
                } else {
                    (image(pass, 15, 42, full)?, surface?)
                };
                [
                    radiance,
                    specular,
                    depth,
                    motion,
                    normal.clone(),
                    base,
                    normal,
                ]
            }
        };
        let output = if part == Part::Lighting {
            0
        } else {
            if images[0].effective_usage & VK_IMAGE_USAGE_STORAGE_BIT == 0 {
                return None;
            }
            images[0].typed_storage_view().ok()?
        };
        let view = words::<12>(constants(pass, view_slot)?)?.map(f32::from_bits);
        let right = [view[0], view[4], view[8]];
        let up = [view[1], view[5], view[9]];
        let forward = [-view[2], -view[6], -view[10]];
        let position = pengvin_loader::script_hook::camera()?[0];
        if !position.iter().chain(view.iter()).all(|v| v.is_finite()) {
            return None;
        }
        let ray = [cb[6], cb[9], cb[12]];
        let jitter = [
            -dot(ray, right) * size[0] as f32 * 0.5 / cb[0],
            dot(ray, up) * size[1] as f32 * 0.5 / cb[1],
        ];
        if !jitter.iter().all(|j| j.is_finite()) {
            return None;
        }
        let camera = Camera {
            number,
            basis: [position, up, right, forward],
            scale: [cb[0], cb[1]],
            near: cb[13],
            far: cb[14],
            jitter,
        };
        Some(Self {
            size,
            camera,
            images,
            output,
        })
    }

    fn frame(&self, last: Option<&Camera>) -> Option<Frame> {
        let curr = &self.camera;
        let [position, up, right, forward] = curr.basis;
        let view = dlssg::invert(&dlssg::view_to_world(&curr.basis, [0.0; 3]))?;
        let projection = dlssg::view_to_clip(
            2.0 * curr.scale[1].atan(),
            curr.scale[0] / curr.scale[1],
            curr.near,
            curr.far,
            true,
            false,
        );
        if !view
            .as_flattened()
            .iter()
            .chain(projection.as_flattened())
            .all(|v| v.is_finite())
        {
            return None;
        }
        let last = last.filter(|p| {
            let delta = std::array::from_fn(|i| p.basis[0][i] - position[i]);
            follows(p.number, curr.number)
                && (curr.near / p.near - 1.0).abs() < 0.01
                && (curr.far / p.far - 1.0).abs() < 0.01
                && dot(delta, delta) < 25.0
                && dot(p.basis[3], forward) > 0.94
                && dot(p.basis[1], up) > 0.94
                && (0..2).all(|i| (curr.scale[i] / p.scale[i] - 1.0).abs() < 0.05)
        });
        let prev = last.unwrap_or(curr);
        let delta = std::array::from_fn(|i| prev.basis[0][i] - position[i]);
        let z = prev.basis[3];
        Some(Frame {
            inputs: self
                .images
                .each_ref()
                .map(|i| i.depth_view.unwrap_or(i.default_view)),
            output: self.output,
            view,
            projection,
            camera_delta: delta,
            jitter: curr.jitter,
            previous_z: [dot(right, z), dot(up, z), dot(forward, z), -dot(delta, z)],
            reset: u32::from(last.is_none()),
        })
    }
}

fn check(error: *const c_char) -> Result<(), String> {
    if error.is_null() {
        Ok(())
    } else {
        Err(unsafe { CStr::from_ptr(error) }
            .to_string_lossy()
            .into_owned())
    }
}

impl Effect {
    fn record(
        &mut self,
        bridge: &Bridge,
        cmd: VkCommandBuffer,
        input: Inputs,
        emit: impl FnOnce(Option<&Lighting>),
    ) -> Result<bool, String> {
        let Some(api) = &self.api else {
            return Ok(false);
        };
        let part = self.part;
        let ctx = backend::get().ok_or("Vulkan device unavailable")?.ctx;
        let e = &ctx.extensions;
        if ctx.vendor_id != 0x1002
            || !e.fp8_cooperative_matrix
            || !e.dlss_matrix
            || !e.push_descriptor
            || !e.compute_derivative_groups[0]
            || !ctx.subgroup_size_control
        {
            return Err("Requires RDNA 4 with FP8 cooperative matrices, linear derivatives, subgroup size control and push descriptors".into());
        }
        let size = input.size;
        if self.current.as_ref().is_none_or(|c| c.size != size) {
            let mut handle = 0;
            let mut views = [0; 2];
            tracing::info!(?size, ?part, "AMD Ray Regeneration: creating context");
            check(unsafe {
                (bridge.create)(
                    ctx.physical_device,
                    ctx.device,
                    api,
                    size[0],
                    size[1],
                    match part {
                        Part::Reflections => 0,
                        Part::Lighting => 1,
                        Part::Shadows => 2,
                    },
                    &mut handle,
                    &mut views,
                )
            })?;
            if handle == 0 {
                return Err("Missing denoiser context".into());
            }
            self.current = Some(Arc::new(Context {
                handle,
                destroy: bridge.destroy,
                lighting: (part == Part::Lighting).then(|| {
                    views.map(|view| ctx.sampled_image_tsharp(view, VK_IMAGE_LAYOUT_GENERAL as i32))
                }),
                size,
            }));
            self.previous = None;
        }
        let Some(frame) = input.frame(self.previous.as_ref()) else {
            self.previous = None;
            return Ok(false);
        };
        let context = self.current.as_ref().ok_or("Missing denoiser context")?;
        let mut passes = 0;
        check(unsafe { (bridge.plan)(context.handle, &frame, &mut passes) })?;
        if part == Part::Shadows {
            emit(None);
            unsafe { (bridge.record)(context.handle, cmd, &frame) };
        } else {
            unsafe { (bridge.record)(context.handle, cmd, &frame) };
            if part == Part::Lighting {
                emit(context.lighting.as_ref());
            }
        }
        if self.previous.is_none() {
            tracing::info!(?size, ?part, passes, "AMD Ray Regeneration active");
        }
        sync::hold(cmd, (Arc::clone(context), input.images));
        self.previous = Some(input.camera);
        Ok(true)
    }
}

pub(crate) fn record(
    cmd: VkCommandBuffer,
    global: u32,
    pass: u32,
    part: Part,
    emit: impl FnOnce(Option<&Lighting>),
) -> bool {
    let Some(provider) = PROVIDER.get() else {
        return false;
    };
    let mut state = provider.lock().unwrap_or_else(|e| e.into_inner());
    let Provider {
        bridge,
        effects,
        measurement,
        ..
    } = &mut *state;
    let effect = &mut effects[part as usize];
    if !active(part) || effect.api.is_none() {
        effect.previous = None;
        return false;
    }
    let Some(input) = Inputs::read(global, pass, part) else {
        effect.previous = None;
        *measurement = None;
        return false;
    };
    match effect.record(bridge, cmd, input, emit) {
        Ok(true) => {
            if let Some(m) = measurement {
                m.filtered[part as usize] += 1;
            }
            true
        }
        result => {
            if let Err(why) = result {
                tracing::warn!(%why, ?part, "AMD Ray Regeneration disabled for this signal");
                effect.api = None;
                effect.current = None;
            }
            effect.previous = None;
            *measurement = None;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::follows;

    #[test]
    fn history_tolerates_frame_counter_jitter_but_rejects_gaps_and_rewinds() {
        for (last, next, keep) in [
            (1725, 1725, true),
            (1725, 1726, true),
            (1725, 1727, true),
            (1725, 1728, false),
            (1725, 1724, false),
            (u64::MAX, 0, false),
        ] {
            assert_eq!(follows(last, next), keep, "{last} to {next}");
        }
    }
}
