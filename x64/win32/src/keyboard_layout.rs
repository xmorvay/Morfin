//! layout-aware letters for typing; gameplay virtual keys remain physical.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::OnceLock;

type Object = *mut c_void;

struct Api {
    context_new: unsafe extern "C" fn(u32) -> Object,
    context_unref: unsafe extern "C" fn(Object),
    keymap_new_from_string: unsafe extern "C" fn(Object, *const c_char, u32, u32) -> Object,
    keymap_unref: unsafe extern "C" fn(Object),
    state_new: unsafe extern "C" fn(Object) -> Object,
    state_unref: unsafe extern "C" fn(Object),
    state_update_mask: unsafe extern "C" fn(Object, u32, u32, u32, u32, u32, u32) -> u32,
    state_key_get_utf32: unsafe extern "C" fn(Object, u32) -> u32,
}

// libraries stay loaded for the lifetime of their function pointers.
fn library(name: &CStr) -> Option<Object> {
    let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    (!lib.is_null()).then_some(lib)
}

unsafe fn symbol<F: Copy>(lib: Object, name: &CStr) -> Option<F> {
    let address = unsafe { libc::dlsym(lib, name.as_ptr()) };
    assert_eq!(size_of::<F>(), size_of::<Object>());
    (!address.is_null()).then(|| unsafe { std::mem::transmute_copy(&address) })
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let lib = library(c"libxkbcommon.so.0")?;
        // SAFETY: signatures from xkbcommon.h.
        unsafe {
            Some(Api {
                context_new: symbol(lib, c"xkb_context_new")?,
                context_unref: symbol(lib, c"xkb_context_unref")?,
                keymap_new_from_string: symbol(lib, c"xkb_keymap_new_from_string")?,
                keymap_unref: symbol(lib, c"xkb_keymap_unref")?,
                state_new: symbol(lib, c"xkb_state_new")?,
                state_unref: symbol(lib, c"xkb_state_unref")?,
                state_update_mask: symbol(lib, c"xkb_state_update_mask")?,
                state_key_get_utf32: symbol(lib, c"xkb_state_key_get_utf32")?,
            })
        }
    })
    .as_ref()
}

pub(crate) struct Layout {
    api: &'static Api,
    state: Object,
}

// SAFETY: a layout owns its state; Wayland accesses it only under its state mutex.
unsafe impl Send for Layout {}

impl Drop for Layout {
    fn drop(&mut self) {
        unsafe { (self.api.state_unref)(self.state) };
    }
}

impl Layout {
    pub(crate) fn from_keymap(text: &CStr) -> Option<Self> {
        let api = api()?;
        // SAFETY: the string is NUL terminated. each owned reference is released;
        // the state retains the keymap it needs.
        unsafe {
            let context = (api.context_new)(0);
            if context.is_null() {
                return None;
            }
            let keymap = (api.keymap_new_from_string)(context, text.as_ptr(), 1, 0);
            (api.context_unref)(context);
            if keymap.is_null() {
                return None;
            }
            let state = (api.state_new)(keymap);
            (api.keymap_unref)(keymap);
            (!state.is_null()).then(|| Self { api, state })
        }
    }

    pub(crate) fn modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        unsafe {
            (self.api.state_update_mask)(self.state, depressed, latched, locked, 0, 0, group)
        };
    }

    pub(crate) fn character(&self, vk: u8) -> u32 {
        // our virtual keys describe evdev positions, not layout symbols.
        let Some(evdev) = (0..256).find(|&code| crate::keys::virtual_key_evdev(code) == Some(vk))
        else {
            return 0;
        };
        unsafe { (self.api.state_key_get_utf32)(self.state, evdev + 8) }
    }
}

struct X11Api {
    setup: unsafe extern "C" fn(Object, u16, u16, u32, *mut u16, *mut u16, *mut u8, *mut u8) -> i32,
    device: unsafe extern "C" fn(Object) -> i32,
    keymap: unsafe extern "C" fn(Object, Object, i32, u32) -> Object,
    state: unsafe extern "C" fn(Object, Object, i32) -> Object,
}

/// snapshot the server's current layout and modifiers only when a letter is requested.
/// this also observes layout changes without another X11 event subscription.
pub(crate) unsafe fn x11_character(connection: Object, vk: u8) -> Option<u32> {
    static X11: OnceLock<Option<X11Api>> = OnceLock::new();
    let x11 = X11
        .get_or_init(|| {
            let lib = library(c"libxkbcommon-x11.so.0")?;
            // SAFETY: signatures from xkbcommon-x11.h.
            unsafe {
                Some(X11Api {
                    setup: symbol(lib, c"xkb_x11_setup_xkb_extension")?,
                    device: symbol(lib, c"xkb_x11_get_core_keyboard_device_id")?,
                    keymap: symbol(lib, c"xkb_x11_keymap_new_from_device")?,
                    state: symbol(lib, c"xkb_x11_state_new_from_device")?,
                })
            }
        })
        .as_ref()?;
    let api = api()?;
    // SAFETY: caller supplies a live XCB connection. all XKB references are owned
    // locally and released after the lookup, including on failure.
    unsafe {
        if (x11.setup)(
            connection,
            1,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) == 0
        {
            return None;
        }
        let device = (x11.device)(connection);
        if device < 0 {
            return None;
        }
        let context = (api.context_new)(0);
        if context.is_null() {
            return None;
        }
        let keymap = (x11.keymap)(context, connection, device, 0);
        (api.context_unref)(context);
        if keymap.is_null() {
            return None;
        }
        let state = (x11.state)(keymap, connection, device);
        (api.keymap_unref)(keymap);
        if state.is_null() {
            return None;
        }
        Some(Layout { api, state }.character(vk))
    }
}

/// the QTE's words use ASCII letters, with either case accepted. a known
/// non-letter must not fall back to the physical key's QWERTY label.
pub(crate) fn letter(character: u32) -> Option<u8> {
    // Turkish Q's I key produces dotless ı. the typing challenge compares
    // ASCII letters, while normal text input keeps the actual character.
    if matches!(char::from_u32(character), Some('ı' | 'İ')) {
        return Some(b'I');
    }
    u8::try_from(character)
        .ok()
        .filter(u8::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turkish_i_is_accepted_by_ascii_typing_prompts() {
        for c in ['i', 'I', 'ı', 'İ'] {
            assert_eq!(letter(u32::from(c)), Some(b'I'));
        }
        assert_eq!(letter(u32::from('ş')), None);
    }

    #[test]
    fn desktop_keymaps_translate_positions_and_follow_layout_switches() {
        #[repr(C)]
        struct Names {
            rules: *const c_char,
            model: *const c_char,
            layout: *const c_char,
            variant: *const c_char,
            options: *const c_char,
        }
        let api = api().expect("system libxkbcommon");
        let lib = library(c"libxkbcommon.so.0").unwrap();
        // build a real desktop keymap, then load its wire representation through
        // the same entry point as the compositor's wl_keyboard.keymap event.
        let mut layout = unsafe {
            let compile: unsafe extern "C" fn(Object, *const Names, u32) -> Object =
                symbol(lib, c"xkb_keymap_new_from_names").unwrap();
            let serialize: unsafe extern "C" fn(Object, u32) -> *mut c_char =
                symbol(lib, c"xkb_keymap_get_as_string").unwrap();
            let context = (api.context_new)(0);
            assert!(!context.is_null());
            let names = Names {
                rules: c"evdev".as_ptr(),
                model: c"pc105".as_ptr(),
                layout: c"us,fr,de".as_ptr(),
                variant: c"".as_ptr(),
                options: c"".as_ptr(),
            };
            let keymap = compile(context, &names, 0);
            (api.context_unref)(context);
            assert!(!keymap.is_null());
            let text = serialize(keymap, 1);
            (api.keymap_unref)(keymap);
            assert!(!text.is_null());
            let layout = Layout::from_keymap(CStr::from_ptr(text));
            libc::free(text.cast());
            layout.unwrap()
        };
        for (group, physical, expected) in [
            (0, b'Q', Some(b'Q')),
            (0, b'Y', Some(b'Y')),
            (0, 0xBA, None),
            (1, b'A', Some(b'Q')),
            (1, b'Q', Some(b'A')),
            (1, b'W', Some(b'Z')),
            (1, b'Z', Some(b'W')),
            (1, 0xBA, Some(b'M')),
            (1, b'M', None),
            (2, b'Y', Some(b'Z')),
            (2, b'Z', Some(b'Y')),
            (0, b'Y', Some(b'Y')),
        ] {
            for (depressed, locked) in [(0, 0), (1, 0), (0, 2)] {
                layout.modifiers(depressed, 0, locked, group);
                assert_eq!(
                    letter(layout.character(physical)),
                    expected,
                    "group {group}, physical {physical:#x}, modifiers {depressed}/{locked}"
                );
            }
        }
    }
}
