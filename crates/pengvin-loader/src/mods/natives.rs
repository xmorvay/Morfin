//! Resolve native handlers once at launch by live `.text` discovery.
//!
//! Every callable handler must be located by the install-time scan (unique `mov rcx, id` in a
//! `.pdata` function of handler shape); on the pinned 1.0.2.1 build, catalog and profile entries
//! act as a cross-check (disagreements and scan misses are refused fail-closed).
pub(crate) use crate::native_catalog as catalog;

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, ensure};
use pengvin_mod::Utf8;
use pengvin_mod::hooks::NativesApi;
use serde::Deserialize;

use crate::script_hook;

/// PE `TimeDateStamp` of the title build 1.0.2.1 (`1794606036`).
const BUILD_1_0_2_1_TIMESTAMP: u32 = 0x6af7_83d4;

/// Maximum argument cells accepted by [`invoke`].
pub(super) const MAX_NATIVE_ARGS: usize = 32;
/// Maximum return cells accepted by [`invoke`].
pub(super) const MAX_NATIVE_RESULTS: usize = 16;

#[derive(Deserialize)]
struct Profile {
    schema: String,
    build: String,
    natives: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    hash: String,
    rva: String,
}

#[derive(Default)]
pub(super) struct Registry {
    names: HashMap<String, u64>,
    handlers: HashMap<u64, usize>,
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

thread_local! {
    static IN_TICK: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn during_tick(run: impl FnOnce()) {
    struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            IN_TICK.set(false);
        }
    }
    if !IN_TICK.replace(true) {
        let _scope = Scope;
        run();
    }
}

pub(super) fn on_script_thread() -> bool {
    IN_TICK.get()
}

pub(crate) fn handler_for_hash(hash: u64) -> Option<usize> {
    if hash == 0 {
        return None;
    }
    REGISTRY.get()?.handlers.get(&hash).copied()
}

struct ImageLayout<'a> {
    base: usize,
    text: std::ops::Range<usize>,
    functions: &'a [(u32, u32)],
    cross_check_catalog: bool,
}

impl ImageLayout<'_> {
    fn is_exact_pdata_start(&self, rva: usize) -> bool {
        self.text.contains(&rva)
            && u32::try_from(rva).ok().is_some_and(|rva| {
                self.functions
                    .binary_search_by_key(&rva, |&(begin, _)| begin)
                    .is_ok()
            })
    }
}

impl Registry {
    fn from_discovered(base: usize, verified: &HashMap<u64, usize>) -> Self {
        let handlers = verified
            .iter()
            .filter(|&(&hash, _)| hash != 0)
            .map(|(&hash, &rva)| (hash, base + rva))
            .collect();
        Self {
            names: HashMap::new(),
            handlers,
        }
    }

    fn contains(&self, hash: u64) -> bool {
        hash != 0 && self.handlers.contains_key(&hash)
    }

    /// The name `lookup` maps to callable `hash`; the smallest when several alias it.
    fn name_of(&self, hash: u64) -> Option<&str> {
        if !self.contains(hash) {
            return None;
        }
        self.names
            .iter()
            .filter(|&(_, &h)| h == hash)
            .map(|(name, _)| name.as_str())
            .min()
    }

    fn lookup(&self, name: &str) -> Option<u64> {
        self.names.get(name).copied().or_else(|| {
            name.bytes()
                .any(|b| b.is_ascii_lowercase())
                .then(|| self.names.get(&name.to_ascii_uppercase()).copied())
                .flatten()
        })
    }

    fn bind(
        &mut self,
        base: usize,
        name: String,
        hash: u64,
        expected: usize,
        found: Option<usize>,
    ) {
        if hash != 0 && found == Some(expected) {
            self.handlers.insert(hash, base + expected);
            self.names.insert(name, hash);
        }
    }

    fn bind_verified(
        &mut self,
        layout: &ImageLayout<'_>,
        name: String,
        hash: u64,
        expected: usize,
        found: Option<usize>,
    ) -> bool {
        if hash == 0 {
            return false;
        }
        match found {
            Some(discovered) if discovered == expected && layout.is_exact_pdata_start(expected) => {
                self.bind(layout.base, name, hash, expected, Some(discovered));
                true
            }
            Some(_) => {
                // On the pinned catalog build, a catalog/scan RVA disagreement
                // refuses the handler fail-closed rather than guessing.
                if layout.cross_check_catalog {
                    self.handlers.remove(&hash);
                }
                false
            }
            // Fail closed on scan miss: never call a catalog RVA without a live scan hit.
            None => false,
        }
    }

    fn populate(
        layout: &ImageLayout<'_>,
        verified: &HashMap<u64, usize>,
        catalog_entries: &[(&str, u64, u32)],
        extra_entries: Vec<(String, u64, usize)>,
    ) -> Self {
        let mut registry = Self::from_discovered(layout.base, verified);
        for &(name, hash, rva) in catalog_entries {
            registry.bind_verified(
                layout,
                name.to_owned(),
                hash,
                rva as usize,
                verified.get(&hash).copied(),
            );
        }
        for (name, hash, rva) in extra_entries {
            registry.bind_verified(layout, name, hash, rva, verified.get(&hash).copied());
        }
        registry
    }

    fn candidates(profile: Option<Profile>) -> Result<Vec<(String, u64, usize)>> {
        let mut candidates: Vec<_> = script_hook::known_natives()
            .map(|(name, hash, rva)| (name.to_owned(), hash, rva))
            .collect();
        if let Some(profile) = profile {
            ensure!(
                profile.schema == "vise.native_map.v1" && profile.build == "1.0.2.1",
                "incompatible native profile map"
            );
            let mut names = std::collections::HashSet::new();
            for entry in profile.natives {
                ensure!(
                    entry.name.contains("::") && names.insert(entry.name.clone()),
                    "invalid or duplicate native profile entry {}",
                    entry.name
                );
                let number = |s: &str| {
                    let hex = s
                        .strip_prefix("0x")
                        .or_else(|| s.strip_prefix("0X"))
                        .unwrap_or(s);
                    u64::from_str_radix(hex, 16)
                };
                candidates.push((
                    entry.name,
                    number(&entry.hash)?,
                    number(&entry.rva)? as usize,
                ));
            }
        }
        Ok(candidates)
    }
}

fn find_profile_path(root: &Path) -> Result<Option<PathBuf>> {
    for rel in [
        "vise/profiles/natives.1.0.2.1.json",
        "profiles/natives.1.0.2.1.json",
        "natives.1.0.2.1.json",
    ] {
        let path = root.join(rel);
        if path.try_exists()? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// # Safety
/// Called serially while the title image and its section headers are mapped.
unsafe fn build_registry(
    root: &Path,
    base: usize,
    info: &pengvin_pe::ImageInfo,
) -> Result<Registry> {
    // SAFETY: forwarded under the caller's contract.
    unsafe { build_registry_with_catalog(root, base, info, catalog::NATIVES) }
}

/// # Safety
/// Called serially while the title image and its section headers are mapped.
unsafe fn build_registry_with_catalog(
    root: &Path,
    base: usize,
    info: &pengvin_pe::ImageInfo,
    catalog_entries: &[(&str, u64, u32)],
) -> Result<Registry> {
    let section = |name: &str| info.sections.iter().find(|s| s.name == name);
    let text = section(".text").context("missing .text")?;
    let pdata = section(".pdata").context("missing .pdata")?;
    let range = text.rva as usize..text.rva as usize + text.virtual_size as usize;
    ensure!(
        range.end <= info.size_of_image as usize
            && pdata.rva as usize + pdata.virtual_size as usize <= info.size_of_image as usize,
        "invalid title sections"
    );
    let is_build_1_0_2_1 = info.timestamp == BUILD_1_0_2_1_TIMESTAMP;
    let extra_entries = if is_build_1_0_2_1 {
        let profile = match find_profile_path(root)? {
            Some(path) => Some(
                serde_json::from_slice(&std::fs::read(&path)?)
                    .with_context(|| path.display().to_string())?,
            ),
            None => None,
        };
        Registry::candidates(profile)?
    } else {
        Vec::new()
    };
    let functions = script_hook::functions(base, pdata);
    // SAFETY: the loader has mapped the headers and code through the end of `.text`.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, range.end) };
    let verified = script_hook::discover_all_handlers(image, range.clone(), &functions);
    let layout = ImageLayout {
        base,
        text: range,
        functions: &functions,
        cross_check_catalog: is_build_1_0_2_1,
    };
    let registry = Registry::populate(&layout, &verified, catalog_entries, extra_entries);
    ensure!(
        !registry.handlers.is_empty(),
        "no verified script natives for this build"
    );
    Ok(registry)
}

/// # Safety
/// Called serially while the title image and its section headers are mapped.
pub(super) unsafe fn prepare(root: &Path, base: usize, info: &pengvin_pe::ImageInfo) -> Result<()> {
    if REGISTRY.get().is_some() {
        return Ok(());
    }
    // SAFETY: forwarded under the caller's contract.
    let registry = unsafe { build_registry(root, base, info)? };
    let _ = REGISTRY.set(registry);
    Ok(())
}

fn count_in(registry: Option<&Registry>) -> usize {
    registry.map_or(0, |r| r.handlers.len())
}

pub(super) fn count() -> usize {
    count_in(REGISTRY.get())
}

pub(super) fn name_of(hash: u64) -> Option<&'static str> {
    REGISTRY.get()?.name_of(hash)
}

pub(super) fn exists(hash: u64) -> bool {
    hash != 0 && REGISTRY.get().is_some_and(|r| r.contains(hash))
}

unsafe fn resolve_in(registry: Option<&Registry>, name: Utf8) -> u64 {
    // SAFETY: caller lends the UTF-8 byte view for this synchronous lookup.
    let Some(name) = (unsafe { name.text(1024) }) else {
        return 0;
    };
    if name.is_empty() {
        return 0;
    }
    registry.and_then(|r| r.lookup(name)).unwrap_or(0)
}

unsafe fn call_in(
    registry: Option<&Registry>,
    hash: u64,
    args: &[u64],
) -> Option<[u64; MAX_NATIVE_RESULTS]> {
    if !on_script_thread() || hash == 0 || args.len() > MAX_NATIVE_ARGS {
        return None;
    }
    let address = *registry?.handlers.get(&hash)?;
    // SAFETY: checked script thread, arg bound, and verified handler address; guarded against faults.
    unsafe { script_hook::mod_call_16_guarded(hash, address, args) }.ok()
}

unsafe fn invoke_in(
    registry: Option<&Registry>,
    hash: u64,
    args: *const u64,
    arg_count: usize,
    results: *mut u64,
    result_cap: usize,
) -> bool {
    if arg_count > MAX_NATIVE_ARGS
        || result_cap > MAX_NATIVE_RESULTS
        || (arg_count != 0 && (args.is_null() || !args.is_aligned()))
        || (result_cap != 0 && (results.is_null() || !results.is_aligned()))
    {
        return false;
    }
    let arg_slice = if arg_count == 0 {
        &[]
    } else {
        // SAFETY: caller lends `arg_count` readable argument cells for this synchronous call.
        unsafe { std::slice::from_raw_parts(args, arg_count) }
    };
    let Some(output) = (unsafe { call_in(registry, hash, arg_slice) }) else {
        return false;
    };
    if result_cap > 0 {
        // SAFETY: caller lends `result_cap <= MAX_NATIVE_RESULTS` writable result cells.
        unsafe {
            std::ptr::copy_nonoverlapping(output.as_ptr(), results, result_cap);
        }
    }
    true
}

/// Invokes a verified title script native on the script thread (up to 32 args, up to 16 results).
///
/// # Safety
/// Must be called on the script thread with valid readable `args` (when `arg_count > 0`) and
/// writable `results` (when `result_cap > 0`).
pub(super) unsafe fn invoke(
    hash: u64,
    args: *const u64,
    arg_count: usize,
    results: *mut u64,
    result_cap: usize,
) -> bool {
    // SAFETY: forwarded against the published global registry.
    unsafe { invoke_in(REGISTRY.get(), hash, args, arg_count, results, result_cap) }
}

pub(super) unsafe extern "C" fn resolve_ffi(name: Utf8) -> u64 {
    // SAFETY: forwarded under the FFI caller's contract.
    unsafe { resolve_in(REGISTRY.get(), name) }
}

pub(super) extern "C" fn exists_ffi(hash: u64) -> bool {
    exists(hash)
}

pub(super) extern "C" fn on_script_thread_ffi() -> bool {
    on_script_thread()
}

pub(super) extern "C" fn script_thread_ffi() -> usize {
    crate::script_hook::current_script_thread()
}

pub(super) unsafe extern "C" fn invoke_ffi(
    hash: u64,
    args: *const u64,
    arg_count: usize,
    results: *mut u64,
    result_cap: usize,
) -> bool {
    // SAFETY: forwarded under the FFI caller's contract.
    unsafe { invoke(hash, args, arg_count, results, result_cap) }
}

pub(super) fn api() -> NativesApi {
    NativesApi {
        resolve: resolve_ffi,
        exists: exists_ffi,
        invoke: invoke_ffi,
        on_script_thread: on_script_thread_ffi,
        script_thread: script_thread_ffi,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unverified_or_moved_handler_is_never_published() {
        let mut registry = Registry::default();
        for (hash, found) in [(1, None), (2, Some(99)), (3, Some(100))] {
            registry.bind(1000, hash.to_string(), hash, 100, found);
        }
        assert_eq!(registry.names, HashMap::from([("3".to_owned(), 3)]));
        assert_eq!(registry.handlers, HashMap::from([(3, 1100)]));
    }

    #[test]
    fn a_script_call_cannot_reenter_dispatch_or_run_on_another_thread() {
        during_tick(|| {
            assert!(on_script_thread());
            assert!(on_script_thread_ffi());
            during_tick(|| panic!("recursive dispatch"));
            assert!(!std::thread::spawn(on_script_thread).join().unwrap());
        });
        assert!(!on_script_thread());
        assert!(!on_script_thread_ffi());
    }

    #[test]
    fn discovered_handlers_stay_callable_by_hash_while_only_matching_names_bind() {
        let verified = HashMap::from([(0, 0x50), (0x10, 0x100), (0x20, 0x250), (0x30, 0x300)]);
        let base = 0x1000;
        let mut registry = Registry::from_discovered(base, &verified);
        registry.bind(
            base,
            "MISSING".to_owned(),
            0x40,
            0x400,
            verified.get(&0x40).copied(),
        );
        registry.bind(
            base,
            "MOVED".to_owned(),
            0x20,
            0x200,
            verified.get(&0x20).copied(),
        );
        registry.bind(
            base,
            "MATCHED".to_owned(),
            0x10,
            0x100,
            verified.get(&0x10).copied(),
        );

        assert_eq!(
            registry.names,
            HashMap::from([("MATCHED".to_owned(), 0x10)])
        );
        assert_eq!(
            registry.handlers,
            HashMap::from([(0x10, 0x1100), (0x20, 0x1250), (0x30, 0x1300)])
        );
        assert!(!registry.contains(0));
        assert!(registry.contains(0x10));
        assert!(registry.contains(0x20));
        assert!(registry.contains(0x30));
        assert!(!registry.contains(0x40));
    }

    #[test]
    fn count_and_name_of_cover_callable_natives_only() {
        let verified = HashMap::from([(0x10, 0x100), (0x20, 0x200)]);
        let base = 0x1000;
        let mut registry = Registry::from_discovered(base, &verified);
        for name in ["PLAYER::B", "PLAYER::A"] {
            registry.bind(base, name.to_owned(), 0x10, 0x100, Some(0x100));
        }
        registry.names.insert("STALE".to_owned(), 0x40);

        assert_eq!(count_in(None), 0);
        assert_eq!(count_in(Some(&registry)), 2);
        let cases = [
            ("aliased name picks the smallest", 0x10, Some("PLAYER::A")),
            ("hash-only handler has no name", 0x20, None),
            ("named but not callable", 0x40, None),
            ("unknown", 0x99, None),
            ("zero", 0, None),
        ];
        for (label, hash, want) in cases {
            assert_eq!(registry.name_of(hash), want, "{label}");
        }
    }

    #[test]
    fn build_registry_discovers_hash_only_handlers_on_other_builds_and_checks_sections() {
        let mut handler = vec![
            0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE, 0x78, 0,
        ];
        handler.extend([0x90u8; 8]);
        handler.extend([0x48, 0x83, 0xC4, 0x38, 0x5F, 0x5E, 0xC3]);
        handler[14] = (handler.len() - 15) as u8;
        handler.extend([0x48, 0x8B, 0x06, 0x48, 0xB9]);
        let hash = 0xCAFE_BABE_1234_5678u64;
        handler.extend(hash.to_le_bytes());
        handler.extend([0x48, 0x89, 0x08, 0xEB, 0x00]);

        let mut words = vec![0u32; 0x100];
        // SAFETY: `words` owns `0x400` writable bytes.
        let raw = unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), 0x400) };
        raw[0x40..0x40 + handler.len()].copy_from_slice(&handler);
        words[0x40] = 0x40;
        words[0x41] = (0x40 + handler.len()) as u32;
        words[0x42] = 0x200;

        let make_info = |size_of_image: u32| pengvin_pe::ImageInfo {
            machine: 0x8664,
            characteristics: 0,
            timestamp: 0x1234_5678,
            subsystem: 0,
            dll_characteristics: 0,
            image_base: 0x1_4000_0000,
            size_of_image,
            entry_rva: 0x40,
            stack_reserve: 0,
            stack_commit: 0,
            sections: vec![
                pengvin_pe::SectionInfo {
                    name: ".text".to_owned(),
                    rva: 0x40,
                    virtual_size: 0x80,
                    file_offset: 0,
                    file_size: 0,
                    characteristics: 0,
                },
                pengvin_pe::SectionInfo {
                    name: ".pdata".to_owned(),
                    rva: 0x100,
                    virtual_size: 12,
                    file_offset: 0,
                    file_size: 0,
                    characteristics: 0,
                },
            ],
            imports: Vec::new(),
            delay_imports: Vec::new(),
            exports: Vec::new(),
            tls: None,
            has_relocations: false,
            has_exception_table: true,
            has_load_config: false,
            codeview: None,
        };

        let dir = tempfile::tempdir().unwrap();
        let base = words.as_ptr() as usize;
        let registry = unsafe { build_registry(dir.path(), base, &make_info(0x400)) }.unwrap();
        assert!(registry.names.is_empty());
        assert_eq!(registry.handlers, HashMap::from([(hash, base + 0x40)]));

        // Out-of-bounds `.pdata` is rejected.
        assert!(unsafe { build_registry(dir.path(), base, &make_info(0x100)) }.is_err());

        // An image with zero verified handlers fails cleanly.
        words[0x41] = 0x40;
        let base = words.as_ptr() as usize;
        assert!(unsafe { build_registry(dir.path(), base, &make_info(0x400)) }.is_err());
    }

    #[test]
    fn invoke_validates_thread_bounds_and_partial_or_void_result_slices() {
        extern "win64" fn echo16(raw: *mut script_hook::Context) {
            // SAFETY: `mod_call_16_guarded` supplies 32 argument cells and 16 result cells.
            unsafe {
                let ctx = &mut *raw;
                for i in 0..16 {
                    let arg = if ctx.argc == 0 {
                        0
                    } else {
                        *ctx.args.add(i % ctx.argc as usize)
                    };
                    ctx.ret
                        .add(i)
                        .write(0xA000 + (ctx.argc as u64) * 0x100 + i as u64 + arg);
                }
            }
        }

        let hash = 0xDEAD_BEEF_CAFE_0001;
        let mut registry = Registry::default();
        registry.handlers.insert(hash, echo16 as *const () as usize);

        let args33 = [7u64; 33];
        let mut out = [0xFFFFu64; 16];

        // Off script thread: rejected without mutating output.
        assert!(!unsafe {
            invoke_in(
                Some(&registry),
                hash,
                args33.as_ptr(),
                4,
                out.as_mut_ptr(),
                16,
            )
        });
        assert_eq!(out, [0xFFFF; 16]);

        during_tick(|| {
            assert!(!exists_ffi(0));
            assert!(!exists_ffi(hash));
            assert!(!unsafe { invoke(hash, std::ptr::null(), 0, out.as_mut_ptr(), 16) });

            let mut unaligned_buf = [0u64; 4];
            // SAFETY: offset by 1 byte inside an 8-byte-aligned `[u64; 4]` gives non-null, unaligned `u64` ptrs.
            let unaligned_ptr =
                unsafe { unaligned_buf.as_mut_ptr().cast::<u8>().add(1).cast::<u64>() };
            let unaligned_args: *const u64 = unaligned_ptr;
            let unaligned_results: *mut u64 = unaligned_ptr;
            assert!(!unaligned_args.is_aligned() && !unaligned_results.is_aligned());

            // Invalid argument / result bounds, null pointers, and unaligned pointers rejected.
            let invalid_cases: &[(&str, u64, *const u64, usize, *mut u64, usize)] = &[
                (
                    "arg_count > 32",
                    hash,
                    args33.as_ptr(),
                    33,
                    out.as_mut_ptr(),
                    16,
                ),
                (
                    "null args with nonzero count",
                    hash,
                    std::ptr::null(),
                    1,
                    out.as_mut_ptr(),
                    16,
                ),
                (
                    "unaligned args with nonzero count",
                    hash,
                    unaligned_args,
                    1,
                    out.as_mut_ptr(),
                    16,
                ),
                (
                    "result_cap > 16",
                    hash,
                    args33.as_ptr(),
                    1,
                    out.as_mut_ptr(),
                    17,
                ),
                (
                    "null results with nonzero cap",
                    hash,
                    args33.as_ptr(),
                    1,
                    std::ptr::null_mut(),
                    1,
                ),
                (
                    "unaligned results with nonzero cap",
                    hash,
                    args33.as_ptr(),
                    1,
                    unaligned_results,
                    1,
                ),
                (
                    "unknown hash",
                    0x9999,
                    std::ptr::null(),
                    0,
                    out.as_mut_ptr(),
                    16,
                ),
                ("zero hash", 0, std::ptr::null(), 0, out.as_mut_ptr(), 0),
            ];
            for &(label, h, a_ptr, a_len, r_ptr, r_cap) in invalid_cases {
                assert!(
                    !unsafe { invoke_in(Some(&registry), h, a_ptr, a_len, r_ptr, r_cap) },
                    "invalid case {label}"
                );
            }
            assert_eq!(out, [0xFFFF; 16]);

            // Void call: null results with result_cap == 0 succeeds.
            assert!(unsafe {
                invoke_in(
                    Some(&registry),
                    hash,
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    0,
                )
            });

            // Partial result slice (cap == 4): only cells 0..4 are written; 4..16 remain untouched.
            assert!(unsafe {
                invoke_in(
                    Some(&registry),
                    hash,
                    std::ptr::null(),
                    0,
                    out.as_mut_ptr(),
                    4,
                )
            });
            assert_eq!(&out[..4], &[0xA000, 0xA001, 0xA002, 0xA003]);
            assert_eq!(&out[4..], &[0xFFFF; 12]);

            // Full 32 args + 16 result cells.
            let args32: [u64; 32] = std::array::from_fn(|i| (i as u64) + 1);
            assert!(unsafe {
                invoke_in(
                    Some(&registry),
                    hash,
                    args32.as_ptr(),
                    32,
                    out.as_mut_ptr(),
                    16,
                )
            });
            let want32: [u64; 16] =
                std::array::from_fn(|i| 0xA000 + 32 * 0x100 + i as u64 + args32[i]);
            assert_eq!(out, want32);
        });
    }

    fn make_scanned_handler_bytes(hash: u64) -> Vec<u8> {
        let mut handler = vec![
            0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE, 0x78, 0,
        ];
        handler.extend([0x90u8; 8]);
        handler.extend([0x48, 0x83, 0xC4, 0x38, 0x5F, 0x5E, 0xC3]);
        handler[14] = (handler.len() - 15) as u8;
        handler.extend([0x48, 0x8B, 0x06, 0x48, 0xB9]);
        handler.extend(hash.to_le_bytes());
        handler.extend([0x48, 0x89, 0x08, 0xEB, 0x00]);
        handler
    }

    fn make_synthetic_image(
        timestamp: u32,
        text_rva: u32,
        text_size: u32,
        pdata_rva: u32,
        pdata_entries: &[(u32, u32)],
        size_of_image: u32,
    ) -> (Vec<u32>, pengvin_pe::ImageInfo) {
        let mut words = vec![0u32; (size_of_image as usize).div_ceil(4)];
        let pdata_word_base = (pdata_rva as usize) / 4;
        for (i, &(begin, end)) in pdata_entries.iter().enumerate() {
            words[pdata_word_base + i * 3] = begin;
            words[pdata_word_base + i * 3 + 1] = end;
            words[pdata_word_base + i * 3 + 2] = pdata_rva + 0x100;
        }
        let info = pengvin_pe::ImageInfo {
            machine: 0x8664,
            characteristics: 0,
            timestamp,
            subsystem: 0,
            dll_characteristics: 0,
            image_base: 0x1_4000_0000,
            size_of_image,
            entry_rva: text_rva,
            stack_reserve: 0,
            stack_commit: 0,
            sections: vec![
                pengvin_pe::SectionInfo {
                    name: ".text".to_owned(),
                    rva: text_rva,
                    virtual_size: text_size,
                    file_offset: 0,
                    file_size: 0,
                    characteristics: 0,
                },
                pengvin_pe::SectionInfo {
                    name: ".pdata".to_owned(),
                    rva: pdata_rva,
                    virtual_size: (pdata_entries.len() * 12) as u32,
                    file_offset: 0,
                    file_size: 0,
                    characteristics: 0,
                },
            ],
            imports: Vec::new(),
            delay_imports: Vec::new(),
            exports: Vec::new(),
            tls: None,
            has_relocations: false,
            has_exception_table: true,
            has_load_config: false,
            codeview: None,
        };
        (words, info)
    }

    fn write_image_bytes(words: &mut [u32], rva: usize, bytes: &[u8]) {
        // SAFETY: `words` owns `words.len() * 4` writable bytes.
        let raw = unsafe {
            std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), words.len() * 4)
        };
        raw[rva..rva + bytes.len()].copy_from_slice(bytes);
    }

    #[test]
    fn embedded_catalog_is_sorted_unique_and_resolves_by_name_and_hash() {
        assert_eq!(catalog::NATIVES.len(), 6829);
        let mut hashes = std::collections::HashSet::with_capacity(catalog::NATIVES.len());
        for pair in catalog::NATIVES.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "catalog must stay strictly sorted: {} >= {}",
                pair[0].0,
                pair[1].0
            );
        }
        for &(name, hash, rva) in catalog::NATIVES {
            assert_ne!(hash, 0, "zero hash for {name}");
            assert_ne!(rva, 0, "zero rva for {name}");
            assert!(hashes.insert(hash), "duplicate hash {hash:#x} for {name}");
        }

        const INVINCIBLE_NAME: &str = "ENTITY::SET_ENTITY_INVINCIBLE";
        const INVINCIBLE_HASH: u64 = 0x3BD9_0347_5A3C_78C9;
        const INVINCIBLE_RVA: u32 = 0x03C1_4370;

        let name_cases = [
            (
                "exact",
                INVINCIBLE_NAME,
                Some((INVINCIBLE_NAME, INVINCIBLE_HASH, INVINCIBLE_RVA)),
            ),
            (
                "lowercase",
                "entity::set_entity_invincible",
                Some((INVINCIBLE_NAME, INVINCIBLE_HASH, INVINCIBLE_RVA)),
            ),
            ("unknown", "NOPE::MISSING", None),
        ];
        for (label, query, want) in name_cases {
            assert_eq!(catalog::by_name(query), want, "by_name case {label}");
        }

        assert_eq!(
            catalog::by_hash(INVINCIBLE_HASH),
            Some((INVINCIBLE_NAME, INVINCIBLE_HASH, INVINCIBLE_RVA))
        );
        assert_eq!(catalog::by_hash(0), None);
        assert_eq!(catalog::by_hash(0xDEAD_BEEF_0000_0001), None);
    }

    #[test]
    fn build_1_0_2_1_resolution_fails_closed_on_scan_miss_and_catalog_mismatch() {
        let base = 0x10_0000;
        let functions = [(0x0040u32, 0x0090u32), (0x00A0, 0x00E0), (0x0240, 0x0280)];
        let layout = ImageLayout {
            base,
            text: 0x0040..0x0100,
            functions: &functions,
            cross_check_catalog: true,
        };
        let verified = HashMap::from([
            (0x1001u64, 0x0040usize),
            (0x1002u64, 0x0040usize),
            (0x1099u64, 0x00A0usize),
        ]);
        let test_catalog: &[(&str, u64, u32)] = &[
            ("CAT::SCANNED_MATCH", 0x1001, 0x0040),
            ("CAT::SCANNED_MISMATCH", 0x1002, 0x00A0),
            ("CAT::SCAN_MISS", 0x1003, 0x00A0),
            ("CAT::MID_FUNCTION", 0x1004, 0x00B0),
            ("CAT::OUTSIDE_TEXT", 0x1005, 0x0240),
            ("CAT::ZERO_HASH", 0, 0x00A0),
        ];

        let registry = Registry::populate(&layout, &verified, test_catalog, Vec::new());

        let cases = [
            (
                "scanned_match",
                "CAT::SCANNED_MATCH",
                0x1001,
                Some(0x1001),
                Some(base + 0x0040),
            ),
            (
                "scanned_mismatch",
                "CAT::SCANNED_MISMATCH",
                0x1002,
                None,
                None,
            ),
            ("scan_miss", "CAT::SCAN_MISS", 0x1003, None, None),
            ("mid_function", "CAT::MID_FUNCTION", 0x1004, None, None),
            ("outside_text", "CAT::OUTSIDE_TEXT", 0x1005, None, None),
            ("zero_hash", "CAT::ZERO_HASH", 0, None, None),
        ];
        for (label, name, hash, want_lookup, want_handler) in cases {
            assert_eq!(registry.lookup(name), want_lookup, "lookup case {label}");
            assert_eq!(
                registry.handlers.get(&hash).copied(),
                want_handler,
                "handler case {label}"
            );
        }
        assert_eq!(registry.handlers.get(&0x1099).copied(), Some(base + 0x00A0));

        // End-to-end through `build_registry_with_catalog` with a build 1.0.2.1 PE image.
        let scanned_hash = 0xAA00_0000_0000_0001u64;
        let scan_miss_hash = 0xAA00_0000_0000_0002u64;
        let scanned_bytes = make_scanned_handler_bytes(scanned_hash);
        let (mut words, info) = make_synthetic_image(
            BUILD_1_0_2_1_TIMESTAMP,
            0x40,
            0xC0,
            0x200,
            &[(0x40, 0x40 + scanned_bytes.len() as u32), (0xA0, 0xC0)],
            0x400,
        );
        write_image_bytes(&mut words, 0x40, &scanned_bytes);
        write_image_bytes(&mut words, 0xA0, &[0xC3]);

        let dir = tempfile::tempdir().unwrap();
        let img_base = words.as_ptr() as usize;
        let mini_catalog: &[(&str, u64, u32)] = &[
            ("END2END::SCANNED", scanned_hash, 0x40),
            ("END2END::UNSCANNED", scan_miss_hash, 0xA0),
            ("END2END::MID", 0xAA00_0000_0000_0003, 0xA4),
        ];
        let reg = unsafe { build_registry_with_catalog(dir.path(), img_base, &info, mini_catalog) }
            .unwrap();
        assert_eq!(reg.lookup("END2END::SCANNED"), Some(scanned_hash));
        assert_eq!(reg.handlers.get(&scanned_hash), Some(&(img_base + 0x40)));
        assert_eq!(reg.lookup("END2END::UNSCANNED"), None);
        assert!(!reg.contains(scan_miss_hash));
        assert_eq!(reg.lookup("END2END::MID"), None);
        assert!(!reg.contains(0xAA00_0000_0000_0003));
    }

    #[test]
    fn non_1_0_2_1_build_refuses_unscanned_catalog_fallback_while_keeping_live_scans() {
        let matched_hash = 0xBB00_0000_0000_0001u64;
        let moved_hash = 0xBB00_0000_0000_0002u64;
        let unknown_hash = 0xBB00_0000_0000_0003u64;
        let unscanned_hash = 0xBB00_0000_0000_0004u64;

        let h1 = make_scanned_handler_bytes(matched_hash);
        let h2 = make_scanned_handler_bytes(moved_hash);
        let h3 = make_scanned_handler_bytes(unknown_hash);
        let (mut words, info) = make_synthetic_image(
            0x1234_5678,
            0x40,
            0x1C0,
            0x240,
            &[
                (0x40, 0x40 + h1.len() as u32),
                (0xA0, 0xA0 + h2.len() as u32),
                (0x100, 0x100 + h3.len() as u32),
                (0x160, 0x180),
            ],
            0x400,
        );
        write_image_bytes(&mut words, 0x40, &h1);
        write_image_bytes(&mut words, 0xA0, &h2);
        write_image_bytes(&mut words, 0x100, &h3);
        write_image_bytes(&mut words, 0x160, &[0xC3]);

        let mini_catalog: &[(&str, u64, u32)] = &[
            ("CROSS::MATCHED", matched_hash, 0x40),
            ("CROSS::MOVED", moved_hash, 0x160),
            ("CROSS::UNSCANNED", unscanned_hash, 0x160),
        ];

        let dir = tempfile::tempdir().unwrap();
        let base = words.as_ptr() as usize;
        let registry =
            unsafe { build_registry_with_catalog(dir.path(), base, &info, mini_catalog) }.unwrap();

        assert_eq!(registry.lookup("CROSS::MATCHED"), Some(matched_hash));
        assert_eq!(registry.lookup("CROSS::MOVED"), None);
        assert_eq!(registry.lookup("CROSS::UNSCANNED"), None);
        assert_eq!(registry.handlers.get(&matched_hash), Some(&(base + 0x40)));
        assert_eq!(registry.handlers.get(&moved_hash), Some(&(base + 0xA0)));
        assert_eq!(registry.handlers.get(&unknown_hash), Some(&(base + 0x100)));
        assert!(!registry.contains(unscanned_hash));
    }

    #[test]
    fn embedded_catalog_resolves_without_external_json_and_external_profile_overrides() {
        const TARGET_NAME: &str = "ENTITY::SET_ENTITY_INVINCIBLE";
        const TARGET_HASH: u64 = 0x3BD9_0347_5A3C_78C9;
        const TARGET_RVA: u32 = 0x03C1_4370;

        let empty_dir = tempfile::tempdir().unwrap();
        assert_eq!(find_profile_path(empty_dir.path()).unwrap(), None);
        let functions = [(TARGET_RVA, TARGET_RVA + 0x70)];
        let layout = ImageLayout {
            base: 0x1_0000_0000,
            text: 0x03C0_0000..0x03C2_0000,
            functions: &functions,
            cross_check_catalog: true,
        };
        let verified = HashMap::from([(TARGET_HASH, TARGET_RVA as usize)]);
        let registry = Registry::populate(&layout, &verified, catalog::NATIVES, Vec::new());

        let resolve_cases = [
            ("exact", Utf8::new(TARGET_NAME), TARGET_HASH),
            (
                "lowercase",
                Utf8::new("entity::set_entity_invincible"),
                TARGET_HASH,
            ),
            ("empty", Utf8::empty(), 0),
            (
                "null_nonzero",
                Utf8 {
                    data: std::ptr::null(),
                    len: 4,
                },
                0,
            ),
            ("unknown", Utf8::new("NOPE::MISSING"), 0),
        ];
        for (label, query, want) in resolve_cases {
            let got = unsafe { resolve_in(Some(&registry), query) };
            assert_eq!(got, want, "resolve_in case {label}");
        }
        assert!(registry.contains(TARGET_HASH));

        let profile_locations = [
            "natives.1.0.2.1.json",
            "profiles/natives.1.0.2.1.json",
            "vise/profiles/natives.1.0.2.1.json",
        ];
        let profile_json = r#"{
            "schema": "vise.native_map.v1",
            "build": "1.0.2.1",
            "natives": [
                { "name": "ENTITY::SET_ENTITY_INVINCIBLE", "hash": "0xCC00000000000001", "rva": "0x80" },
                { "name": "CUSTOM::ADDED", "hash": "0xCC00000000000002", "rva": "0xC0" },
                { "name": "CUSTOM::UNVERIFIED", "hash": "0xCC00000000000004", "rva": "0x100" },
                { "name": "CUSTOM::INVALID_MID", "hash": "0xCC00000000000003", "rva": "0x104" }
            ]
        }"#;
        let mini_catalog: &[(&str, u64, u32)] = &[(TARGET_NAME, TARGET_HASH, 0x40)];
        let make_handler = |hash: u64| {
            let mut code = vec![
                0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE, 0x78,
                0x01, 0x90, 0x48, 0x8B, 0x16, 0x48, 0xB9,
            ];
            code.extend_from_slice(&hash.to_le_bytes());
            code.push(0xC3);
            code
        };

        for rel in profile_locations {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, profile_json).unwrap();

            let (mut words, info) = make_synthetic_image(
                BUILD_1_0_2_1_TIMESTAMP,
                0x40,
                0x140,
                0x200,
                &[(0x40, 0x60), (0x80, 0xB0), (0xC0, 0xF0), (0x100, 0x120)],
                0x400,
            );
            write_image_bytes(&mut words, 0x40, &[0xC3]);
            write_image_bytes(&mut words, 0x80, &make_handler(0xCC00_0000_0000_0001));
            write_image_bytes(&mut words, 0xC0, &make_handler(0xCC00_0000_0000_0002));
            write_image_bytes(&mut words, 0x100, &[0xC3]);

            let base = words.as_ptr() as usize;
            let reg = unsafe { build_registry_with_catalog(dir.path(), base, &info, mini_catalog) }
                .unwrap();

            let resolved_override = unsafe { resolve_in(Some(&reg), Utf8::new(TARGET_NAME)) };
            assert_eq!(
                resolved_override, 0xCC00_0000_0000_0001,
                "override failed for {rel}"
            );
            assert_eq!(
                reg.handlers.get(&0xCC00_0000_0000_0001),
                Some(&(base + 0x80)),
                "override handler mismatch for {rel}"
            );
            assert_eq!(
                reg.lookup("CUSTOM::ADDED"),
                Some(0xCC00_0000_0000_0002),
                "augmented entry missing for {rel}"
            );
            assert_eq!(
                reg.lookup("CUSTOM::UNVERIFIED"),
                None,
                "unverified external profile entry must be refused for {rel}"
            );
            assert!(!reg.contains(0xCC00_0000_0000_0004));
            assert_eq!(
                reg.lookup("CUSTOM::INVALID_MID"),
                None,
                "invalid mid-function profile entry must be refused for {rel}"
            );
            assert!(!reg.contains(0xCC00_0000_0000_0003));
        }
    }
}
