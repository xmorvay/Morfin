//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

// Adapted from hodenbaer's #1505 (bbc4959765855a2c1938f800e5d4c37eae6aa3af).
/// Pipeline workers catch translation panics and reuse the thread. Restore
/// each temporary mode on unwind too, before another shader can inherit it.
fn with_translation_setting<T: Copy + 'static, R>(
    key: &'static std::thread::LocalKey<std::cell::Cell<T>>,
    value: T,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore<'a, T: Copy>(&'a std::cell::Cell<T>, T);
    impl<T: Copy> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }

    key.with(|cell| {
        let _restore = Restore(cell, cell.replace(value));
        f()
    })
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

/// The switches the translation of a shader reads (`MORFIN_...`): part of
/// what a kept translation was made with. The screen effect options
/// (`MORFIN_DEPTH_OF_FIELD`, `MORFIN_VIGNETTE`, `MORFIN_DARK_EDGES` and their `F10`
/// rows) are not among them: the translator reads none of them, `morfin-gpu`'s
/// `shader_cache` takes them from the settings and keys only the programs they change
/// ([`emit::with_postfx_strips`]). Both caches include the effective
/// [`emit::shader_opt`] mask directly, so `MORFIN_AMD_FAST_FP` changes their
/// keys only through that mask.
pub const SWITCHES: &[&str] = &[
    "MORFIN_BVH_FENCES",
    "MORFIN_CLASSIFIER_UINT",
    "MORFIN_COHERENT_VIEWS",
    "MORFIN_F16_NATIVE",
    "MORFIN_HEAP_FIRST_LANE",
    "MORFIN_HEAP_NONUNIFORM",
    "MORFIN_INTERP_HIGH_HALF",
    "MORFIN_LOOP_REPORT",
    "MORFIN_LOOP_SHAPE",
    "MORFIN_LOOP_SHAPE_DEMOTE",
    "MORFIN_LOOP_SHAPE_OFF",
    "MORFIN_MESH_EDGE_FLAGS",
    "MORFIN_MESH_EXACT",
    "MORFIN_NO_LIVE_QUADS",
    "MORFIN_PLAIN_INTS",
    "MORFIN_SHADER_LOOP_LIMIT",
    "MORFIN_SHADER_OPT",
];
