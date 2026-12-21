use super::*;

#[repr(C)]
struct Input {
    base: RawFrame,
    pre_exposure: f32,
    frame_ms: f32,
    view: [[f32; 4]; 4],
    projection: [[f32; 4]; 4],
    material: [RawImage; 3],
}

const _: () = assert!(size_of::<Input>() == 464);

type Create = unsafe extern "C" fn(
    usize,
    usize,
    *const c_char,
    u32,
    u32,
    u32,
    u32,
    u32,
    u32,
    *mut *mut c_void,
) -> Error;
type Record = unsafe extern "C" fn(*mut c_void, usize, *const Input) -> Error;
struct Api {
    create: Create,
    record: Record,
    destroy: UpscalerDestroy,
}

fn api(dir: &Path) -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        let path = dir.join(ENGINE);
        let get = symbols(&path)?;
        unsafe {
            Ok(Api {
                create: std::mem::transmute::<*mut c_void, Create>(get(c"pengvin_dlss_create_v1")?),
                record: std::mem::transmute::<*mut c_void, Record>(get(c"pengvin_dlss_record_v1")?),
                destroy: std::mem::transmute::<*mut c_void, UpscalerDestroy>(get(
                    c"pengvin_dlss_destroy_v1",
                )?),
            })
        }
    })
    .as_ref()
    .map_err(Clone::clone)
}

struct Instance {
    raw: *mut c_void,
    api: &'static Api,
    render: [u32; 2],
    output: [u32; 2],
    borrowed: guides::Borrowed,
}
unsafe impl Send for Instance {}
unsafe impl Sync for Instance {}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { (self.api.destroy)(self.raw) }
    }
}

pub(super) struct Slot {
    pub active: Active,
    directory: CString,
    api: &'static Api,
    flags: u32,
    instance: Option<Arc<Instance>>,
    _tracking: Option<guides::Tracking>,
}

impl Slot {
    pub fn new(files: &Files, active: Active, flags: u32) -> Result<Self, String> {
        let ctx = backend::get().ok_or("no Vulkan device")?.ctx;
        let ext = &ctx.extensions;
        if ctx.subgroup_size_props.requiredSubgroupSizeStages
            & crate::vk::ffi::VK_SHADER_STAGE_COMPUTE_BIT
            == 0
            || !ext.dlss_basic
            || !ctx.vulkan_memory_model
            || !ctx.subgroup_size_control
            || !ctx.compute_full_subgroups
            || ctx.subgroup_size_props.minSubgroupSize > 32
            || ctx.subgroup_size_props.maxSubgroupSize < 32
        {
            return Err("DLSS needs 16-bit storage and 32-lane compute subgroups".into());
        }
        if flags & FFX_JITTERED_MOTION != 0 && !active.pwin() {
            return Err("model needs unjittered motion".into());
        }
        let wave64 = ctx.subgroup_size_props.maxSubgroupSize >= 64;
        if active.ray()
            && (flags & FFX_HDR == 0 || !ext.dlss_matrix || !wave64 || !ext.push_descriptor)
        {
            return Err(
                "Ray Reconstruction needs linear colour, cooperative matrices, push descriptors and wave64".into(),
            );
        }
        let mut matrix = ext.dlss_matrix && wave64;
        if active.pwin() {
            let network = std::env::var("D4R_ENGINE_K_NETWORK").ok();
            if network.as_deref() == Some("dot2") {
                matrix = false;
            }
            if (!matrix && (!ext.dlss_dot2 || network.as_deref() == Some("matrix")))
                || (!wave64
                    && std::env::var_os("D4R_ENGINE_K_STAGE_WAVE").is_none_or(|v| v != "32"))
            {
                return Err(format!(
                    "{} needs cooperative matrices with wave64 or dot2",
                    active.name()
                ));
            }
        }
        let mut name = active.folder().to_owned();
        if active.ray() && !active.legacy_ray() && !ext.fp8_cooperative_matrix {
            name.push_str("-gfx11");
        }
        if active.pwin() && flags & FFX_HDR == 0 {
            name.push_str("-ldr");
        }
        let dir = files.folder().join(name);
        let directory =
            CString::new(dir.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        let flags = (flags & FFX_HDR) | ((matrix as u32) << 1);
        Ok(Self {
            active,
            directory,
            api: api(files.folder())?,
            flags,
            instance: None,
            _tracking: active.ray().then(guides::track),
        })
    }

    pub fn retire(&mut self) {
        self.instance = None;
    }

    pub fn record(
        &mut self,
        cmd: usize,
        frame: &Frame,
        base: RawFrame,
        guides: Option<guides::Inputs>,
    ) -> Result<(), String> {
        let mut input = Input {
            base,
            pre_exposure: frame.pre_exposure,
            frame_ms: frame.frame_ms,
            view: [[0.; 4]; 4],
            projection: [[0.; 4]; 4],
            material: [RawImage::default(); 3],
        };
        if !input.pre_exposure.is_finite() || input.pre_exposure <= 0. {
            input.pre_exposure = 1.;
        }
        if !input.frame_ms.is_finite() || input.frame_ms <= 0. {
            input.frame_ms = 16.666667;
        }
        let recreated = self
            .instance
            .as_ref()
            .is_none_or(|old| old.render != frame.render || old.output != frame.output);
        if recreated {
            let ctx = backend::get().ok_or("no Vulkan device")?.ctx;
            let mut raw = std::ptr::null_mut();
            let made = unsafe {
                (self.api.create)(
                    ctx.physical_device,
                    ctx.device,
                    self.directory.as_ptr(),
                    self.active as u32,
                    self.flags,
                    frame.render[0],
                    frame.render[1],
                    frame.output[0],
                    frame.output[1],
                    &mut raw,
                )
            };
            if let Some(why) = error(made) {
                return Err(why);
            }
            if raw.is_null() {
                return Err("DLSS did not create a context".into());
            }
            self.instance = Some(Arc::new(Instance {
                raw,
                api: self.api,
                render: frame.render,
                output: frame.output,
                borrowed: guides::Borrowed::default(),
            }));
            input.base.reset = 1;
        }
        let instance = self.instance.as_ref().ok_or("missing DLSS instance")?;
        if let Some(guides) = guides {
            input.view = guides.view;
            input.projection = guides.projection;
            input.material = guides.images;
            let resources = instance.borrowed.bind(guides, &mut input.base);
            sync::hold(cmd, (Arc::clone(instance), resources));
        } else {
            sync::hold(cmd, Arc::clone(instance));
        }
        if let Some(why) = error(unsafe { (self.api.record)(instance.raw, cmd, &input) }) {
            return Err(why);
        }
        Ok(())
    }
}
