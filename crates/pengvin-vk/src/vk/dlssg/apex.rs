use super::*;
use pengvin_win32::vk_thunk;
use sha2::{Digest, Sha256};

pub const DLL: &str = "nvngx_dlssg.dll";
pub const PROVIDER: &str = "Apex Neural Rendering FG/dlssg";
pub const SHA: &str = "138abe36a55003847dcf2b18c5e208138fb8e542b263cfeeb36613f362cee6f6";

pub fn verify(image: &[u8]) -> bool {
    format!("{:x}", Sha256::digest(image)) == SHA
}

pub fn has_models(dir: &Path) -> bool {
    [
        "nr_fg.ini",
        "path_table.json",
        "size_table.json",
        "adapters/pack.nrx",
        "kernels/pack.nrx",
        "kernels-portable/pack.nrx",
    ]
    .iter()
    .all(|name| dir.join(name).is_file())
        && ["portable", "dp4a", "packed", "coopmat", "portable-linalg"]
            .iter()
            .all(|path| {
                ["srgb8", "pq10"].iter().all(|color| {
                    dir.join(format!("programs/fg-lite-any-{path}-{color}/pack.nrx"))
                        .is_file()
                })
            })
}

static FAILED: AtomicBool = AtomicBool::new(false);
static API: OnceLock<Api> = OnceLock::new();
static LIB: OnceLock<Result<Library, String>> = OnceLock::new();

pub fn available() -> bool {
    API.get().is_some() && !FAILED.load(Ordering::Acquire)
}

pub(super) fn failed(why: &str) {
    if !FAILED.swap(true, Ordering::AcqRel) {
        release_inputs();
        tracing::error!(why, "Apex NR disabled; presenting rendered frames");
    }
}

type Init = unsafe extern "win64" fn(
    u64,
    *const u16,
    VkInstance,
    VkPhysicalDevice,
    VkDevice,
    usize,
    usize,
    u32,
    *const c_void,
) -> u32;
type Populate = unsafe extern "win64" fn(*mut c_void) -> u32;
type Create =
    unsafe extern "win64" fn(VkDevice, VkCommandBuffer, i32, *mut c_void, *mut *mut c_void) -> u32;
type Evaluate =
    unsafe extern "win64" fn(VkCommandBuffer, *const c_void, *mut c_void, *const c_void) -> u32;
type Release = unsafe extern "win64" fn(*mut c_void) -> u32;

struct Api {
    init: Init,
    populate: Populate,
    create: Create,
    evaluate: Evaluate,
    release: Release,
}

pub unsafe fn install(base: usize) -> Result<(), String> {
    let get = |name: &str| {
        pengvin_loader::proc_address(base, name, &|_, _| None)
            .ok_or_else(|| format!("Apex NR: missing {name}"))
    };
    let api = unsafe {
        Api {
            init: std::mem::transmute::<usize, Init>(get("NVSDK_NGX_VULKAN_Init_Ext2")?),
            populate: std::mem::transmute::<usize, Populate>(get(
                "NVSDK_NGX_VULKAN_PopulateParameters_Impl",
            )?),
            create: std::mem::transmute::<usize, Create>(get("NVSDK_NGX_VULKAN_CreateFeature1")?),
            evaluate: std::mem::transmute::<usize, Evaluate>(get(
                "NVSDK_NGX_VULKAN_EvaluateFeature",
            )?),
            release: std::mem::transmute::<usize, Release>(get("NVSDK_NGX_VULKAN_ReleaseFeature")?),
        }
    };
    API.set(api)
        .map_err(|_| "Apex NR is already loaded".to_owned())
}

#[repr(C)]
struct WindowsVtable {
    set_ptr: unsafe extern "win64" fn(*mut Params, *const c_char, *mut c_void),
    set_d3d12: unsafe extern "win64" fn(*mut Params, *const c_char, *mut c_void),
    set_d3d11: unsafe extern "win64" fn(*mut Params, *const c_char, *mut c_void),
    set_i32: unsafe extern "win64" fn(*mut Params, *const c_char, i32),
    set_u32: unsafe extern "win64" fn(*mut Params, *const c_char, u32),
    set_f64: unsafe extern "win64" fn(*mut Params, *const c_char, f64),
    set_f32: unsafe extern "win64" fn(*mut Params, *const c_char, f32),
    set_u64: unsafe extern "win64" fn(*mut Params, *const c_char, u64),
    get_ptr: unsafe extern "win64" fn(*const Params, *const c_char, *mut *mut c_void) -> u32,
    get_d3d12: unsafe extern "win64" fn(*const Params, *const c_char, *mut *mut c_void) -> u32,
    get_d3d11: unsafe extern "win64" fn(*const Params, *const c_char, *mut *mut c_void) -> u32,
    get_i32: unsafe extern "win64" fn(*const Params, *const c_char, *mut i32) -> u32,
    get_u32: unsafe extern "win64" fn(*const Params, *const c_char, *mut u32) -> u32,
    get_f64: unsafe extern "win64" fn(*const Params, *const c_char, *mut f64) -> u32,
    get_f32: unsafe extern "win64" fn(*const Params, *const c_char, *mut f32) -> u32,
    get_u64: unsafe extern "win64" fn(*const Params, *const c_char, *mut u64) -> u32,
    reset: unsafe extern "win64" fn(*mut Params),
}

macro_rules! accessors {
    ($($set:ident, $get:ident: $t:ty;)*) => {$(
        unsafe extern "win64" fn $set(p: *mut Params, name: *const c_char, value: $t) {
            unsafe { super::$set(p, name, value) }
        }
        unsafe extern "win64" fn $get(p: *const Params, name: *const c_char, out: *mut $t) -> u32 {
            unsafe { super::$get(p, name, out) }
        }
    )*};
}
accessors! {
    set_ptr, get_ptr: *mut c_void;
    set_i32, get_i32: i32;
    set_u32, get_u32: u32;
    set_f64, get_f64: f64;
    set_f32, get_f32: f32;
    set_u64, get_u64: u64;
}
unsafe extern "win64" fn reset(p: *mut Params) {
    unsafe { super::reset(p) }
}

pub(super) fn params() -> Box<Params> {
    static VTABLE: WindowsVtable = WindowsVtable {
        set_ptr,
        set_d3d12: set_ptr,
        set_d3d11: set_ptr,
        set_i32,
        set_u32,
        set_f64,
        set_f32,
        set_u64,
        get_ptr,
        get_d3d12: get_ptr,
        get_d3d11: get_ptr,
        get_i32,
        get_u32,
        get_f64,
        get_f32,
        get_u64,
        reset,
    };
    let mut params = Params::new();
    params.vtable = (&raw const VTABLE).cast();
    params
}

unsafe extern "C" fn create(
    device: VkDevice,
    cmd: VkCommandBuffer,
    kind: i32,
    p: *mut c_void,
    handle: *mut *mut c_void,
) -> u32 {
    unsafe { (API.get().unwrap().create)(device, cmd, kind, p, handle) }
}
unsafe extern "C" fn evaluate(
    cmd: VkCommandBuffer,
    handle: *const c_void,
    p: *mut c_void,
    callback: *const c_void,
) -> u32 {
    unsafe { (API.get().unwrap().evaluate)(cmd, handle, p, callback) }
}
unsafe extern "C" fn release(handle: *mut c_void) -> u32 {
    unsafe { (API.get().unwrap().release)(handle) }
}

pub(super) fn library(ctx: &VkContext) -> Result<&'static Library, String> {
    LIB.get_or_init(|| {
        let api = API.get().ok_or("Apex NR is not installed")?;
        let data = crate::settings::settings().cache.join("apex-nr");
        std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
        let path: Vec<_> = pengvin_win32::fs::host_to_win_path(&data)
            .encode_utf16()
            .chain([0])
            .collect();
        let mut init = params();
        let code = unsafe {
            (api.init)(
                0x5045_4e47,
                path.as_ptr(),
                ctx.instance,
                ctx.physical_device,
                ctx.device,
                vk_thunk::instance_proc_addr(),
                vk_thunk::device_proc_addr(std::mem::transmute(ctx.inst.get_device_proc_addr)),
                NGX_VERSION_API,
                init.as_ptr(),
            )
        };
        if !ngx_ok(code) {
            return Err(format!("Apex NR Vulkan initialization failed ({code:#x})"));
        }
        let mut caps = params();
        let code = unsafe { (api.populate)(caps.as_ptr()) };
        let max = caps
            .get(c"DLSSG.MultiFrameCountMax")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .min(5) as u32;
        if !ngx_ok(code)
            || max == 0
            || caps
                .get(c"FrameGeneration.Available")
                .and_then(Value::as_u64)
                == Some(0)
        {
            return Err(format!("Apex NR unavailable on this device ({code:#x})"));
        }
        tracing::info!(max, "Apex NR initialized on Vulkan");
        Ok(Library {
            create,
            evaluate,
            release,
            multi_frame_max: Some(max),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

pub(super) fn transition(cmd: VkCommandBuffer, back: &OwnImage, inputs: &Inputs, entering: bool) {
    let barriers = [
        (back, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
        (&inputs.depth, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL),
        (&inputs.motion, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL),
    ]
    .map(|(image, layout)| {
        let (old, new) = if entering {
            (VK_IMAGE_LAYOUT_GENERAL, layout)
        } else {
            (layout, VK_IMAGE_LAYOUT_GENERAL)
        };
        image_barrier(image.image, image.range(), old, new)
    });
    barrier(back.ctx, cmd, &barriers);
}
