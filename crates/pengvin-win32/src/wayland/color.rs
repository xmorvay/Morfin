//! What the compositor says the display can show, from `wp_color_manager_v1` (color-management-v1): the image
//! description of the output the title is shown on. An output's description, unlike a surface's preferred one, needs
//! no window: the title asks before its window is made, and a surface on no output gets the compositor's SDR default.
//! Before the window is on an output there may be several it can open on; each is then described.
//!
//! The query runs on its own event queue and its own registry, dispatched by the thread that asks, so it neither
//! waits on nor disturbs the event thread.

use std::cell::Cell;
use std::ffi::{CStr, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use super::{
    Display, WL_DISPLAY_GET_REGISTRY, WL_MARSHAL_FLAG_DESTROY, WL_REGISTRY_BIND, Wayland, WlArgument, WlInterface, WlMessage, WlProxy,
    alloc_interface, leak_messages, leak_types,
};

const WP_COLOR_MANAGER_V1_DESTROY: u32 = 0;
const WP_COLOR_MANAGER_V1_GET_OUTPUT: u32 = 1;
const OUTPUT_DESTROY: u32 = 0;
const OUTPUT_GET_IMAGE_DESCRIPTION: u32 = 1;
const DESCRIPTION_DESTROY: u32 = 0;
const DESCRIPTION_GET_INFORMATION: u32 = 1;

const DESCRIPTION_FAILED: u32 = 0;
const DESCRIPTION_READY: u32 = 1;
const DESCRIPTION_READY2: u32 = 2;

const INFO_DONE: u32 = 0;
const INFO_ICC_FILE: u32 = 1;
const INFO_TF_NAMED: u32 = 5;
const INFO_LUMINANCES: u32 = 6;
const INFO_TARGET_LUMINANCE: u32 = 8;
const INFO_TARGET_MAX_CLL: u32 = 9;
const INFO_TARGET_MAX_FALL: u32 = 10;

/// Roundtrips allowed for each answer; a compositor answers in one.
const ROUNDTRIPS: usize = 4;

/// The luminances of an output's image description, in cd/m² (nits). An event the compositor did not send is None.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Luminance {
    /// `luminances`: the primary colour volume's range and its reference white.
    pub min: Option<f32>,
    pub max: Option<f32>,
    pub reference: Option<f32>,
    /// `target_luminance`: the range the description targets, the display's own (ST 2086's mastering display).
    pub target_min: Option<f32>,
    pub target_max: Option<f32>,
    /// `target_max_cll` and `target_max_fall` (CTA-861-H); 0 is "unknown", given as None.
    pub max_cll: Option<f32>,
    pub max_fall: Option<f32>,
    /// `tf_named`: wp_color_manager_v1.transfer_function.
    pub transfer: Option<u32>,
}

struct Interfaces {
    manager: *const WlInterface,
    output: *const WlInterface,
    description: *const WlInterface,
    info: *const WlInterface,
}

// SAFETY: built once and never written again; libwayland only reads them.
unsafe impl Send for Interfaces {}
// SAFETY: as above.
unsafe impl Sync for Interfaces {}

fn interfaces(wl: &Wayland) -> &'static Interfaces {
    static INTERFACES: OnceLock<Interfaces> = OnceLock::new();
    INTERFACES.get_or_init(|| build(wl.wl_surface_interface, wl.wl_output_interface))
}

fn build(wl_surface: *const WlInterface, wl_output: *const WlInterface) -> Interfaces {
    let nulls = leak_types(vec![ptr::null(); 8]);
    let msg = |name: &'static CStr, signature: &'static CStr, types| WlMessage {
        name: name.as_ptr(),
        signature: signature.as_ptr(),
        types,
    };
    let manager = alloc_interface();
    let output = alloc_interface();
    let description = alloc_interface();
    let info = alloc_interface();
    // SAFETY: each pointer is uniquely owned here until published immutably in `Interfaces`. Messages are in the
    // protocol's order (color-management-v1, version 1); a signature's leading digit is the version it came in.
    unsafe {
        *manager = WlInterface {
            name: c"wp_color_manager_v1".as_ptr(),
            version: 1,
            method_count: 9,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"get_output", c"no", leak_types(vec![output.cast_const(), wl_output])),
                msg(c"get_surface", c"no", leak_types(vec![ptr::null(), wl_surface])),
                msg(c"get_surface_feedback", c"no", leak_types(vec![ptr::null(), wl_surface])),
                msg(c"create_icc_creator", c"n", nulls),
                msg(c"create_parametric_creator", c"n", nulls),
                msg(c"create_windows_scrgb", c"n", nulls),
                msg(c"get_image_description", c"2no", nulls),
                msg(c"create_windows_bt2100", c"3n", nulls),
            ]),
            event_count: 5,
            events: leak_messages(vec![
                msg(c"supported_intent", c"u", nulls),
                msg(c"supported_feature", c"u", nulls),
                msg(c"supported_tf_named", c"u", nulls),
                msg(c"supported_primaries_named", c"u", nulls),
                msg(c"done", c"", nulls),
            ]),
        };
        *output = WlInterface {
            name: c"wp_color_management_output_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"get_image_description", c"n", leak_types(vec![description.cast_const()])),
            ]),
            event_count: 1,
            events: leak_messages(vec![msg(c"image_description_changed", c"", nulls)]),
        };
        *description = WlInterface {
            name: c"wp_image_description_v1".as_ptr(),
            version: 1,
            method_count: 2,
            methods: leak_messages(vec![
                msg(c"destroy", c"", nulls),
                msg(c"get_information", c"n", leak_types(vec![info.cast_const()])),
            ]),
            event_count: 3,
            events: leak_messages(vec![
                msg(c"failed", c"us", nulls),
                msg(c"ready", c"u", nulls),
                msg(c"ready2", c"2uu", nulls),
            ]),
        };
        *info = WlInterface {
            name: c"wp_image_description_info_v1".as_ptr(),
            version: 1,
            method_count: 0,
            methods: ptr::null(),
            event_count: 11,
            events: leak_messages(vec![
                msg(c"done", c"", nulls),
                msg(c"icc_file", c"hu", nulls),
                msg(c"primaries", c"iiiiiiii", nulls),
                msg(c"primaries_named", c"u", nulls),
                msg(c"tf_power", c"u", nulls),
                msg(c"tf_named", c"u", nulls),
                msg(c"luminances", c"uuu", nulls),
                msg(c"target_primaries", c"iiiiiiii", nulls),
                msg(c"target_luminance", c"uu", nulls),
                msg(c"target_max_cll", c"u", nulls),
                msg(c"target_max_fall", c"u", nulls),
            ]),
        };
    }
    Interfaces {
        manager: manager.cast_const(),
        output: output.cast_const(),
        description: description.cast_const(),
        info: info.cast_const(),
    }
}

/// What the dispatchers fill in: touched only by the asking thread, the one that dispatches the query's queue.
struct Query {
    wl: &'static Wayland,
    interfaces: &'static Interfaces,
    manager: Cell<*mut WlProxy>,
    /// Some(Ok) once the description is ready, Some(Err) once it failed.
    ready: Cell<Option<Result<(), u32>>>,
    done: Cell<bool>,
    luminance: Cell<Luminance>,
}

unsafe fn query<'a>(data: *const c_void) -> &'a Query {
    // SAFETY: `data` is the `Query` the asking thread keeps alive across every dispatch of its queue.
    unsafe { &*data.cast::<Query>() }
}

unsafe extern "C" fn dispatch_registry(
    data: *const c_void,
    registry: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    // wl_registry.global(name, interface, version); global_remove is 1.
    if opcode != 0 {
        return 0;
    }
    let q = unsafe { query(data) };
    let (wl, interfaces) = (q.wl, q.interfaces);
    // SAFETY: libwayland passes `global`'s arguments as the protocol types them.
    let (name, interface) = unsafe { ((*args).u, (*args.add(1)).s) };
    if interface.is_null()
        || !q.manager.get().is_null()
        || unsafe { CStr::from_ptr(interface) }.to_bytes() != b"wp_color_manager_v1"
    {
        return 0;
    }
    // SAFETY: `registry` is the live query registry; the interface is `'static`.
    let manager = unsafe {
        let mut bind = [
            WlArgument { u: name },
            WlArgument { s: (*interfaces.manager).name },
            WlArgument { u: 1 },
            WlArgument { o: ptr::null_mut() },
        ];
        (wl.proxy_marshal_array_flags)(registry, WL_REGISTRY_BIND, interfaces.manager, 1, 0, bind.as_mut_ptr())
    };
    q.manager.set(manager);
    0
}

unsafe extern "C" fn dispatch_description(
    data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    let q = unsafe { query(data) };
    match opcode {
        // SAFETY: `failed`'s first argument is its cause, a uint.
        DESCRIPTION_FAILED => q.ready.set(Some(Err(unsafe { (*args).u }))),
        DESCRIPTION_READY | DESCRIPTION_READY2 => q.ready.set(Some(Ok(()))),
        _ => {}
    }
    0
}

unsafe extern "C" fn dispatch_info(
    data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    let q = unsafe { query(data) };
    // SAFETY: libwayland passes each event's arguments as the protocol types them.
    let arg = |k: usize| unsafe { (*args.add(k)).u };
    let mut l = q.luminance.get();
    let nits = |v: u32| Some(v as f32);
    let known = |v: u32| (v > 0).then_some(v as f32);
    match opcode {
        INFO_DONE => q.done.set(true),
        INFO_ICC_FILE => {
            // SAFETY: the event hands the fd over; nothing here reads it.
            unsafe { libc::close((*args).h) };
        }
        INFO_TF_NAMED => l.transfer = Some(arg(0)),
        INFO_LUMINANCES => {
            l.min = Some(arg(0) as f32 / 10_000.0);
            l.max = nits(arg(1));
            l.reference = nits(arg(2));
        }
        INFO_TARGET_LUMINANCE => {
            l.target_min = Some(arg(0) as f32 / 10_000.0);
            l.target_max = nits(arg(1));
        }
        INFO_TARGET_MAX_CLL => l.max_cll = known(arg(0)),
        INFO_TARGET_MAX_FALL => l.max_fall = known(arg(0)),
        _ => {}
    }
    q.luminance.set(l);
    0
}

/// The proxies a query makes, destroyed in reverse on every path out.
struct Made<'a> {
    display: &'a Display,
    queue: *mut c_void,
    wrapper: *mut c_void,
    registry: *mut WlProxy,
    manager: *mut WlProxy,
    output: *mut WlProxy,
    description: *mut WlProxy,
    info: *mut WlProxy,
}

impl Made<'_> {
    /// Sends `proxy`'s destructor request, which frees it.
    fn request(&self, proxy: *mut WlProxy, opcode: u32) {
        if proxy.is_null() {
            return;
        }
        let wl = self.display.wl;
        // SAFETY: a live proxy this query made; the destructor request frees it.
        unsafe {
            let version = (wl.proxy_get_version)(proxy);
            (wl.proxy_marshal_array_flags)(proxy, opcode, ptr::null(), version, WL_MARSHAL_FLAG_DESTROY, ptr::null_mut());
        }
    }

    /// Destroys what was made for one output, the newest first: the next output's take their place.
    fn release_output(&mut self) {
        if !self.info.is_null() {
            // SAFETY: live and this query's own; `done` ended the info object on the compositor's side.
            unsafe { (self.display.wl.proxy_destroy)(self.info) };
        }
        self.request(self.description, DESCRIPTION_DESTROY);
        self.request(self.output, OUTPUT_DESTROY);
        (self.info, self.description, self.output) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    }
}

impl Drop for Made<'_> {
    fn drop(&mut self) {
        let wl = self.display.wl;
        self.release_output();
        self.request(self.manager, WP_COLOR_MANAGER_V1_DESTROY);
        // SAFETY: each is live and this query's own.
        unsafe {
            if !self.registry.is_null() {
                (wl.proxy_destroy)(self.registry);
            }
            if !self.wrapper.is_null() {
                (wl.proxy_wrapper_destroy)(self.wrapper);
            }
            (wl.display_flush)(self.display.display);
            if !self.queue.is_null() {
                (wl.event_queue_destroy)(self.queue);
            }
        }
    }
}

impl Display {
    /// The image description's luminances of each output the title's window may be shown on
    /// (`WindowState::possible_outputs`), with the output as the log names it. One where the window is on an output
    /// or is certain to open on one; else every output the compositor may place it on, for the asker to tell
    /// whether they agree: the answer is told to the title once, and one output's values taken for another's would
    /// be a guess.
    pub fn output_luminances(&self) -> Result<Vec<(Luminance, String)>, String> {
        let wl = self.wl;
        let interfaces = interfaces(wl);
        let q = Query {
            wl,
            interfaces,
            manager: Cell::new(ptr::null_mut()),
            ready: Cell::new(None),
            done: Cell::new(false),
            luminance: Cell::new(Luminance::default()),
        };
        let data = ptr::from_ref(&q).cast::<c_void>();
        // SAFETY: `self.display` is live for `self`; every proxy made here is destroyed by `made` before `q` goes,
        // so no dispatcher runs with a dangling `data`.
        let described = unsafe {
            let queue = (wl.display_create_queue)(self.display);
            if queue.is_null() {
                return Err("wl_display_create_queue failed".into());
            }
            let mut made = Made {
                display: self,
                queue,
                wrapper: ptr::null_mut(),
                registry: ptr::null_mut(),
                manager: ptr::null_mut(),
                output: ptr::null_mut(),
                description: ptr::null_mut(),
                info: ptr::null_mut(),
            };
            made.wrapper = (wl.proxy_create_wrapper)(self.display);
            if made.wrapper.is_null() {
                return Err("wl_proxy_create_wrapper failed".into());
            }
            (wl.proxy_set_queue)(made.wrapper, queue);
            let mut args = [WlArgument { o: ptr::null_mut() }];
            made.registry = (wl.proxy_marshal_array_flags)(
                made.wrapper,
                WL_DISPLAY_GET_REGISTRY,
                wl.wl_registry_interface,
                (wl.proxy_get_version)(made.wrapper),
                0,
                args.as_mut_ptr(),
            );
            if made.registry.is_null() {
                return Err("wl_display_get_registry failed".into());
            }
            (wl.proxy_add_dispatcher)(made.registry, dispatch_registry, data, ptr::null_mut());
            if (wl.display_roundtrip_queue)(self.display, queue) < 0 {
                return Err("the globals roundtrip failed".into());
            }
            made.manager = q.manager.get();
            if made.manager.is_null() {
                return Err("the compositor offers no wp_color_manager_v1".into());
            }

            let outputs: Vec<(usize, String)> = {
                let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let possible = state.possible_outputs(crate::settings::settings().fullscreen);
                possible.into_iter().map(|id| (id, state.describe_output(id))).collect()
            };
            if outputs.is_empty() {
                return Err("no wl_output".into());
            }
            let mut described = Vec::with_capacity(outputs.len());
            for (id, named) in outputs {
                q.ready.set(None);
                q.done.set(false);
                q.luminance.set(Luminance::default());
                made.output = {
                    // Held until the request is sent, so the wl_output cannot be released under it.
                    let p = self.inner.proxies.lock().unwrap_or_else(|e| e.into_inner());
                    // An output's id is its proxy's address (`dispatch_output`).
                    let wl_output = p.outputs.iter().copied().find(|&o| o as usize == id).ok_or("the output is gone")?;
                    let mut a = [WlArgument { o: ptr::null_mut() }, WlArgument { o: wl_output }];
                    (wl.proxy_marshal_array_flags)(
                        made.manager,
                        WP_COLOR_MANAGER_V1_GET_OUTPUT,
                        interfaces.output,
                        1,
                        0,
                        a.as_mut_ptr(),
                    )
                };
                if made.output.is_null() {
                    return Err("get_output failed".into());
                }
                let mut a = [WlArgument { o: ptr::null_mut() }];
                made.description = (wl.proxy_marshal_array_flags)(
                    made.output,
                    OUTPUT_GET_IMAGE_DESCRIPTION,
                    interfaces.description,
                    1,
                    0,
                    a.as_mut_ptr(),
                );
                if made.description.is_null() {
                    return Err("get_image_description failed".into());
                }
                (wl.proxy_add_dispatcher)(made.description, dispatch_description, data, ptr::null_mut());
                for _ in 0..ROUNDTRIPS {
                    if q.ready.get().is_some() {
                        break;
                    }
                    if (wl.display_roundtrip_queue)(self.display, queue) < 0 {
                        return Err("the output description roundtrip failed".into());
                    }
                }
                match q.ready.get() {
                    Some(Ok(())) => {}
                    Some(Err(cause)) => return Err(format!("the description of {named} failed (cause {cause})")),
                    None => return Err(format!("the compositor never made the description of {named} ready")),
                }

                let mut a = [WlArgument { o: ptr::null_mut() }];
                made.info = (wl.proxy_marshal_array_flags)(
                    made.description,
                    DESCRIPTION_GET_INFORMATION,
                    interfaces.info,
                    1,
                    0,
                    a.as_mut_ptr(),
                );
                if made.info.is_null() {
                    return Err("get_information failed".into());
                }
                (wl.proxy_add_dispatcher)(made.info, dispatch_info, data, ptr::null_mut());
                for _ in 0..ROUNDTRIPS {
                    if q.done.get() {
                        break;
                    }
                    if (wl.display_roundtrip_queue)(self.display, queue) < 0 {
                        return Err("the description information roundtrip failed".into());
                    }
                }
                if !q.done.get() {
                    return Err(format!("the compositor never finished the description information of {named}"));
                }
                described.push((q.luminance.get(), named));
                made.release_output();
            }
            drop(made);
            described
        };
        Ok(described)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(messages: *const WlMessage, count: c_int) -> Vec<String> {
        // SAFETY: the tables `build` leaked, `count` long.
        unsafe { std::slice::from_raw_parts(messages, count as usize) }
            .iter()
            .map(|m| unsafe { CStr::from_ptr(m.name) }.to_string_lossy().into_owned())
            .collect()
    }

    /// Opcodes are positions: the ones this file sends and reads must sit where color-management-v1 puts them.
    #[test]
    fn opcodes_match_the_protocol() {
        let i = build(ptr::null(), ptr::null());
        // SAFETY: `build` filled each interface.
        let (manager, output, description, info) = unsafe { (&*i.manager, &*i.output, &*i.description, &*i.info) };
        let methods = names(manager.methods, manager.method_count);
        assert_eq!(methods[WP_COLOR_MANAGER_V1_DESTROY as usize], "destroy");
        assert_eq!(methods[WP_COLOR_MANAGER_V1_GET_OUTPUT as usize], "get_output");
        let methods = names(output.methods, output.method_count);
        assert_eq!(methods[OUTPUT_DESTROY as usize], "destroy");
        assert_eq!(methods[OUTPUT_GET_IMAGE_DESCRIPTION as usize], "get_image_description");
        let methods = names(description.methods, description.method_count);
        assert_eq!(methods[DESCRIPTION_DESTROY as usize], "destroy");
        assert_eq!(methods[DESCRIPTION_GET_INFORMATION as usize], "get_information");
        let events = names(description.events, description.event_count);
        assert_eq!(events[DESCRIPTION_FAILED as usize], "failed");
        assert_eq!(events[DESCRIPTION_READY as usize], "ready");
        assert_eq!(events[DESCRIPTION_READY2 as usize], "ready2");
        let events = names(info.events, info.event_count);
        for (opcode, name) in [
            (INFO_DONE, "done"),
            (INFO_ICC_FILE, "icc_file"),
            (INFO_TF_NAMED, "tf_named"),
            (INFO_LUMINANCES, "luminances"),
            (INFO_TARGET_LUMINANCE, "target_luminance"),
            (INFO_TARGET_MAX_CLL, "target_max_cll"),
            (INFO_TARGET_MAX_FALL, "target_max_fall"),
        ] {
            assert_eq!(events[opcode as usize], name);
        }
    }
}
