use super::*;
use crate::d3d12x::backend::NativeImageHandle;
use crate::d3d12x::textures;
use crate::vk::ffi::{VK_IMAGE_TYPE_2D, VK_IMAGE_USAGE_SAMPLED_BIT};
use crate::vk::{NativeImage, dlssg};
use std::sync::atomic::{AtomicUsize, Ordering};

static USERS: AtomicUsize = AtomicUsize::new(0);
static MATERIAL: Mutex<Option<Material>> = Mutex::new(None);

pub(crate) struct Tracking;

#[derive(Default)]
pub(super) struct Borrowed {
    views: [[OnceLock<Arc<NativeImage>>; 2]; 3],
}

pub(crate) fn track() -> Tracking {
    USERS.fetch_add(1, Ordering::Relaxed);
    Tracking
}

impl Drop for Tracking {
    fn drop(&mut self) {
        if USERS.fetch_sub(1, Ordering::Relaxed) == 1 {
            MATERIAL.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

pub(crate) fn enabled() -> bool {
    USERS.load(Ordering::Relaxed) != 0
}

struct Material {
    frame: u64,
    sequence: u64,
    depth: [u64; 2],
    motion: (u64, u64),
    targets: [(u64, NativeImageHandle); 3],
}

pub(crate) fn observe(depth: [u64; 2], motion: (u64, u64), targets: [(u64, NativeImageHandle); 3]) {
    let frame = crate::frame::current();
    let sequence = crate::external::upscaler_dispatches();
    *MATERIAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(Material {
        frame,
        sequence,
        depth,
        motion,
        targets,
    });
}

pub(super) struct Inputs {
    pub images: [RawImage; 3],
    pub view: [[f32; 4]; 4],
    pub projection: [[f32; 4]; 4],
    resources: Resources,
}

pub(super) struct Resources {
    _held: [Arc<NativeImage>; 3],
    sources: [Option<Arc<NativeImage>>; 3],
}

fn sampled(va: u64, image: u64, format: i32, size: [u32; 2]) -> Option<Arc<NativeImage>> {
    let (native, _) = textures::native_at(va, image)?;
    let desc = &native.desc;
    if [desc.width, desc.height] != size
        || desc.image_type != VK_IMAGE_TYPE_2D
        || desc.array_layers != 1
        || desc.samples != 1
        || native.default_view == 0
        || native.format_info.vk_format != format
        || native.effective_usage & VK_IMAGE_USAGE_SAMPLED_BIT == 0
    {
        return None;
    }
    Some(native)
}

impl Borrowed {
    pub(super) fn bind(&self, inputs: Inputs, raw: &mut RawFrame) -> Resources {
        for ((source, plane), views) in inputs
            .resources
            .sources
            .iter()
            .zip([&mut raw.color, &mut raw.motion, &mut raw.depth])
            .zip(&self.views)
        {
            let Some(native) = source else { continue };
            if views
                .iter()
                .any(|slot| Arc::ptr_eq(slot.get_or_init(|| Arc::clone(native)), native))
            {
                plane.view = native.default_view;
            }
        }
        inputs.resources
    }
}

pub(super) fn take(u: &Upscale, frame: &Frame, raw: &RawFrame) -> Option<Inputs> {
    let material = MATERIAL.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    if material.sequence != crate::external::upscaler_dispatches()
        || !material.depth.contains(&u.depth.image)
        || u.depth.image == 0
        || material.motion.1 != u.motion.image
        || u.motion.image == 0
        || !(frame.fov > 0.0
            && frame.fov < std::f32::consts::PI
            && frame.near > 0.0
            && frame.far > 0.0)
        || !frame.camera?.as_flattened().iter().all(|v| v.is_finite())
    {
        return None;
    }
    let view = dlssg::invert(&dlssg::view_to_world(&frame.camera?, [0.; 3]))?;
    let inverted = raw.depth_inverted != 0;
    let (near, far) = if inverted && frame.near > frame.far {
        (frame.far, frame.near)
    } else {
        (frame.near, frame.far)
    };
    let infinite = frame.context_flags & FFX_DEPTH_INFINITE != 0 || far.is_infinite();
    if !near.is_finite() || (!infinite && far <= near) {
        return None;
    }
    let projection = dlssg::view_to_clip(
        frame.fov,
        frame.output[0] as f32 / frame.output[1] as f32,
        near,
        far,
        inverted,
        infinite,
    );
    if !view
        .as_flattened()
        .iter()
        .chain(projection.as_flattened())
        .all(|v| v.is_finite())
    {
        return None;
    }
    let size = [u.color.description[2], u.color.description[3]];
    let [a, b, c] = material
        .targets
        .map(|(va, h)| sampled(va, h.image, h.format as i32, size));
    let held = [a?, b?, c?];
    let images = held.each_ref().map(|i| RawImage {
        image: i.image,
        view: i.default_view,
        format: i.format_info.vk_format,
        layout: VK_IMAGE_LAYOUT_GENERAL,
        aspect: VK_IMAGE_ASPECT_COLOR_BIT,
        x: 0,
        y: 0,
    });
    let sources = std::array::from_fn(|i| {
        let plane = [raw.color, raw.motion, raw.depth][i];
        if (i == 0 && plane.format != VK_R16G16B16A16_SFLOAT as i32)
            || plane.image == raw.output.image
        {
            return None;
        }
        sampled(
            u.input_addresses[i],
            plane.image,
            plane.format,
            frame.render,
        )
    });
    Some(Inputs {
        images,
        view,
        projection,
        resources: Resources {
            sources,
            _held: held,
        },
    })
}

pub(crate) fn lighting_materials(
    frame: u64,
    depth: Option<u64>,
    motion: Option<u64>,
    size: [u32; 2],
) -> Option<[Arc<NativeImage>; 4]> {
    let ([(ba, b), (na, n), (sa, s)], (ma, motion)) = {
        let material = MATERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let m = material.as_ref()?;
        if frame.wrapping_sub(m.frame) > 1
            || crate::external::upscaler_dispatches().wrapping_sub(m.sequence) > 1
            || depth.is_some_and(|d| !m.depth.contains(&d))
            || motion.is_some_and(|v| v != m.motion.1)
        {
            return None;
        }
        (m.targets, m.motion)
    };
    Some([
        sampled(ba, b.image, b.format as i32, size)?,
        sampled(na, n.image, n.format as i32, size)?,
        sampled(sa, s.image, s.format as i32, size)?,
        sampled(ma, motion, crate::vk::ffi::VK_FORMAT_R16G16_SFLOAT, size)?,
    ])
}
