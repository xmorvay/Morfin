//! The eye stays in front of the head in first person where a context of the title's gives it no
//! offset: dancing at a radio, for one.
//!
//! What the title does (retail build, image offsets): its first-person camera (vtable +0x65b5f10,
//! made by +0x41fa9c0; updated only in first person) puts the eye at an offset from the point near
//! the head that it follows. An object of the camera's at `+0xae0` (vtable +0x65b8c60, made by
//! +0x58596f0) gives that offset in the camera's frame (+0x4a8c10: x, y ahead, z up), each axis a
//! value node's (base + add) x weight. The bases of y and z (the nodes `+0x3e0` and `+0x28`) are
//! bound (the binding at the node's `+0x18 + 0x48`: the camera's `+0xf20` and `+0xb68`, vtable
//! +0x66e1a50) to the top of a stack of layers, 0 with none. The rules of the camera's contexts
//! push them: a rule's entry (+0x1545de0) calls +0x1545e20, the binding's push, with the binding,
//! a descriptor of the rule's (vtable +0x6641410, its value `+0x18`) and the entry.
//!
//! The rules of the camera's contexts are of one class (vtable +0x65bb790): each has its
//! descriptors of x, y and z at `+0xb0`, `+0x90` and `+0xd0`, pushed by +0x427f1f0, and its
//! definition at `+0x48`, from which its update (+0x427e020) sets their values. On foot one rule
//! gives y 0.05 and z 0.149, which follow the camera's pitch: about 0 and 0.05 looking ahead, 0.05
//! and 0.19 looking straight down, where the eye then sits some 0.18 m ahead of the point it
//! follows and the body below is in view. A rule pushes its descriptors once, as the camera becomes
//! its target; the first time the camera is made, before the rule ever updated them, so both are 0
//! then. Dancing at the radio switches on a context whose rule's definition has the flag at `+0xb8`
//! set, with which the update gives all three 0 (+0x427e502): pushed on top, the eye sits at the
//! point it follows, inside the neck with the head hidden. Looking down shows the inside of the
//! shirt's collar (seen in play, the bindings' layers and values read from the title's memory while
//! dancing and not).
//!
//! So that call (+0x1545e04) goes to [`push`]: the push as the title makes it, unless the binding
//! is the base of the first-person camera's y or z, the descriptor's value is 0 and the descriptor
//! is a rule's whose definition has that flag. The layer below stays on top, and the eye keeps its
//! offset on foot, pitch and all. A rule without the flag is pushed even at 0, as the on-foot one
//! is at its first push: it gets its values at its next update, where one left out would be gone
//! until the view next came back to first person. The title's other entries, for these bindings
//! and every other, are pushed as before; a layer is dropped by its binding once its entries are
//! gone (+0x4f58e40), so one never pushed leaves nothing behind.
//!
//! Before anything is written: the entry's function to its end, the push it calls, and where the
//! camera's constructor, its object's and their nodes' put the vtable, the object, the nodes and
//! the bindings, the offset's reads of the two bases, and where the on-foot rule's push finds its
//! descriptors, and the rule's update from where it reads its definition to where it sets the
//! values.

use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

use super::{DetourError, Patched, failed, fnv};

/// The entry's call of the binding's push (image offset) and its bytes.
pub(super) const SITE: usize = 0x154_5e04;
const CALL: [u8; 5] = [0xe8, 0x17, 0x00, 0x00, 0x00];
/// The binding's push: (binding, descriptor, entry), through the binding's vtable.
const PUSH: usize = 0x154_5e20;
type Push = unsafe extern "win64" fn(usize, usize, usize);

/// The first-person camera's vtable, and where its bindings of the eye's y and z bases are.
const CAMERA: usize = 0x65b_5f10;
const BASES: [usize; 2] = [0xf20, 0xb68];
/// The rules' descriptor of a value: its vtable, and the value's field (an `f32`).
const DESCRIPTOR: usize = 0x664_1410;
const VALUE: usize = 0x18;
/// The rules' class (vtable), where a rule keeps its descriptors of a value and its definition,
/// and the definition's flag (a byte) with which the rule's update gives every value 0.
const RULE_CLASS: usize = 0x65b_b790;
const RULE_VALUES: [usize; 3] = [0x90, 0xb0, 0xd0];
const RULE_DEFINITION: usize = 0x48;
const NO_OFFSET: usize = 0xb8;

/// The image's base, set before the call is patched.
static BASE: OnceLock<usize> = OnceLock::new();
/// How many pushes left out are logged.
const LOGGED: u64 = 4;
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Whether the push of `descriptor`'s value onto `binding` is left out: the binding is one of the
/// first-person camera's eye bases, the value 0, and the descriptor a rule's whose definition
/// gives it no offset.
/// `read` reads a qword of the title's memory (none: unreadable); `base` is the image's.
fn left_out(binding: usize, descriptor: usize, base: usize, read: impl Fn(usize) -> Option<u64>) -> bool {
    let camera = (base + CAMERA) as u64;
    let eye = BASES
        .iter()
        .any(|&at| binding.checked_sub(at).and_then(&read) == Some(camera));
    let no_offset = RULE_VALUES.iter().any(|&at| {
        descriptor.checked_sub(at).is_some_and(|rule| {
            read(rule) == Some((base + RULE_CLASS) as u64)
                && rule
                    .checked_add(RULE_DEFINITION)
                    .and_then(&read)
                    .and_then(|definition| (definition as usize).checked_add(NO_OFFSET))
                    .and_then(&read)
                    .is_some_and(|flags| flags as u8 != 0)
        })
    });
    eye && no_offset
        && read(descriptor) == Some((base + DESCRIPTOR) as u64)
        && descriptor
            .checked_add(VALUE)
            .and_then(&read)
            .is_some_and(|value| f32::from_bits(value as u32) == 0.0)
}

fn read(at: usize) -> Option<u64> {
    let mut bytes = [0; 8];
    crate::title_read::read(at as u64, &mut bytes).then(|| u64::from_le_bytes(bytes))
}

/// The entry's call of the binding's push.
unsafe extern "win64" fn push(binding: usize, descriptor: usize, entry: usize) {
    let Some(&base) = BASE.get() else {
        return;
    };
    super::look_lift::note(binding, descriptor, entry, base, read);
    if left_out(binding, descriptor, base, read) {
        if LEFT_OUT.fetch_add(1, Relaxed) < LOGGED {
            tracing::info!(binding = %format_args!("{binding:#x}"), "first person: an eye offset of 0 left out");
        }
        return;
    }
    // SAFETY: the title's push, with the arguments of the title's call.
    unsafe { std::mem::transmute::<usize, Push>(base + PUSH)(binding, descriptor, entry) };
}

/// # Safety
/// As [`super::apply_asked`].
pub(super) unsafe fn apply(base: usize, size: usize) -> Result<Patched, DetourError> {
    let regions = [
        (0x154_5de0, 0x35, 0xa912_a859_c593_96d3), // the entry: the call, then its flag
        (PUSH, 0xa, 0x8d7d_d062_28ac_b839),        // the binding's push, its vtable's
        (0x41f_a9ed, 0x1c, 0x04db_886d_04bc_f571), // the camera's vtable
        (0x41f_aaae, 0x1a, 0xf258_7791_c4e0_4cfc), // its object at +0xae0
        (0x585_9718, 0x76, 0x53ac_fa51_a6b9_da7c), // the object's nodes at +0x28 and +0x3e0
        (0x585_97c0, 0x62, 0x74a8_3a99_0e06_5233), // a node's base at +0x18
        (0x1b4_4790, 0x70, 0x1a0d_183a_d9bb_a89a), // the base's binding at +0x48
        (0x4a_8c10, 0x5c, 0x94a5_c54e_d8ab_5337),  // the offset from the bases
        (0x427_f1f0, 0x101, 0xc1ce_5b40_ba7a_e653), // a rule's push of its descriptors
        (0x427_e18b, 0x3a4, 0x2e57_f94d_9215_a91f), // its update: the definition's flag, the values
    ];
    for (at, len, hash) in regions {
        if at + len > size {
            return Ok(Patched::Failed("outside the image"));
        }
        // SAFETY: inside the mapped image (checked above).
        if fnv(unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) }) != hash {
            return Ok(Patched::Differs);
        }
    }
    BASE.get_or_init(|| base);
    // SAFETY: the direct call, inside the entry's checked bytes (no branch enters it); `push` has
    // the push's arguments and makes the same call; nothing runs yet.
    match unsafe { crate::detour::call_site(base + SITE, &CALL, push as *const () as usize) } {
        Ok(()) => Ok(Patched::Done),
        Err(error) => failed(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: usize = 0x1_4000_0000;
    const BINDING: usize = 0x9_0000_0000;
    const RULE: usize = 0x9_1000_0000;
    const DEFINITION: usize = 0x9_2000_0000;

    /// The title's memory: a camera of vtable `camera` with a binding `eye` bytes in at `BINDING`,
    /// and a descriptor of vtable `descriptor` and `value` at `RULE`, held `offset` bytes into a
    /// rule of vtable `owner` whose definition's flags, from the one at `NO_OFFSET`, are `flags`.
    fn memory(
        eye: usize,
        camera: usize,
        descriptor: usize,
        value: f32,
        owner: Option<(usize, usize, u64)>,
    ) -> impl Fn(usize) -> Option<u64> {
        move |at| match (at, owner) {
            (_, Some((vtable, offset, _))) if at == RULE - offset => Some(vtable as u64),
            (_, Some((_, offset, _))) if at == RULE - offset + RULE_DEFINITION => Some(DEFINITION as u64),
            (_, Some((_, _, flags))) if at == DEFINITION + NO_OFFSET => Some(flags),
            _ if at == BINDING - eye => Some(camera as u64),
            _ if at == RULE => Some(descriptor as u64),
            _ if at == RULE + VALUE => Some(u64::from(value.to_bits())),
            _ => None,
        }
    }

    #[test]
    fn only_a_zero_of_a_rule_without_offset_on_the_eye_bases_is_left_out() {
        let camera = IMAGE + CAMERA;
        let float = IMAGE + DESCRIPTOR;
        let rule = IMAGE + RULE_CLASS;
        // The bytes after the flag are other flags of the definition's, set or not.
        let none = Some((rule, 0xd0, 0x0101_0001));
        let cases = [
            ("zero on the eye's z", 0xb68, camera, float, 0.0, none, true),
            ("zero on the eye's y", 0xf20, camera, float, 0.0, Some((rule, 0x90, 1)), true),
            ("negative zero", 0xb68, camera, float, -0.0, none, true),
            ("a value not 0", 0xb68, camera, float, 0.05, none, false),
            ("another camera's binding", 0xb68, IMAGE + 0x65b_5f18, float, 0.0, none, false),
            ("another kind of descriptor", 0xb68, camera, IMAGE + 0x664_1418, 0.0, none, false),
            ("another binding of the camera", 0xb60, camera, float, 0.0, none, false),
            ("the on-foot rule's z, not yet updated", 0xb68, camera, float, 0.0, Some((rule, 0xd0, 0x0101_0100)), false),
            ("the on-foot rule's y, not yet updated", 0xf20, camera, float, 0.0, Some((rule, 0x90, 0)), false),
            ("an object of another class", 0xb68, camera, float, 0.0, Some((rule + 8, 0xd0, 1)), false),
            ("a descriptor of no rule", 0xb68, camera, float, 0.0, None, false),
        ];
        for (name, eye, camera, descriptor, value, owner, want) in cases {
            let memory = memory(eye, camera, descriptor, value, owner);
            assert_eq!(left_out(BINDING, RULE, IMAGE, memory), want, "case {name}");
        }
    }

    #[test]
    fn unreadable_memory_leaves_the_push_alone() {
        assert!(!left_out(BINDING, RULE, IMAGE, |_| None));
        assert!(!left_out(0x100, RULE, IMAGE, |_| Some((IMAGE + CAMERA) as u64)));
    }
}
