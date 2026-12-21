pub(crate) use pengvin_vk::d3d12x::accounts;
pub(crate) use pengvin_vk::d3d12x::usage;
pub(crate) mod backend;
pub(crate) mod barriers;
pub(crate) mod bindless_split;
pub(crate) mod bound;
pub(crate) mod last_binds;
pub(crate) mod marks;
pub(crate) mod capture;
mod c2;
pub use c2::{SunMaps, configure_sun_maps};
pub(crate) mod compiler;
mod console_side;
pub(crate) mod crumbs;
pub(crate) mod descriptors;
pub mod dispatch_time;
pub use pengvin_vk::d3d12x::discard_zero;
pub mod draw_probe;
pub(crate) mod draw_state;
pub(crate) mod dxgi;
pub(crate) mod fence;
pub(crate) mod first_use;
mod floating_ui;
pub(crate) mod heap;
pub(crate) mod card_formats;
pub(crate) mod indirect;
pub(crate) mod list;
mod native;
mod radiance;
pub(crate) mod object_store;
pub(crate) mod objects;
pub use objects::warm::{frontend as shader_frontend, start as warm_objects};
pub(crate) mod readback;
pub(crate) mod rq_null_tlas;
pub(crate) mod sample_mask;
mod screen_look;
pub(crate) mod screens;
pub(crate) mod streamed_textures;
pub(crate) mod host_textures;
pub mod streamed;
pub mod texture_layers;
pub mod texture_override;
pub(crate) mod kernels;
pub(crate) mod pipeline;
pub mod precompile;
pub(crate) mod queue;
pub(crate) mod sends;
pub(crate) mod shipped;
pub(crate) mod sync;
pub(crate) mod textures;
pub(crate) mod release_slots;
pub mod rt_shadow_denoise;
pub(crate) mod slot_map;
pub(crate) mod ui_layouts;
pub(crate) mod code_layouts;
pub(crate) mod views;
pub use descriptors::{encode_typed_buffer_vsharp, encode_vertex_buffer_vsharp};

#[cfg(test)]
mod tests;

#[doc(hidden)]
pub use backend::set_compile_concurrency;
#[doc(hidden)]
pub use compiler::{drain_pool, set_pool_workers};
#[doc(hidden)]
pub use pipeline::{
    DumpCompile, DumpStage, PooledPso, census_shipped_stencil_back_masks,
    compile_dump_pso_radv, measure_compute_object, set_translate_only,
    compile_shipped_compute_indices_radv, create_dump_pso,
};

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};

use crate::object::HRESULT;
pub(crate) use crate::frame::{count_draws, drawn};

pub(crate) const GRAPHICS_FIRST_USER: u32 = 8;
pub(crate) const COMPUTE_FIRST_USER: u32 = 4;
pub(crate) const GRAPHICS_USER_LIMIT: u32 = 32;
pub(crate) const COMPUTE_USER_LIMIT: u32 = 16;
const FORCE_MEMORY_BASED_ABI: u32 = 0x0100_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootLocation {
    UserSgpr(u32),
    Spill(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RootSlot {
    pub kind: u32,
    pub dwords: u32,
    pub location: RootLocation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UavTableRange {
    pub param: usize,
    pub offset: u32,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RootLayout {
    pub params: Vec<RootSlot>,
    pub uav_tables: Vec<UavTableRange>,
    pub end: u32,
    pub spill_dwords: u32,
    pub memory: bool,
}

fn rd_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

pub(crate) fn root_layout(rts0: &[u8], compute: bool) -> Option<RootLayout> {
    let version = rd_u32(rts0, 0)?;
    let count = rd_u32(rts0, 4)? as usize;
    let table_at = rd_u32(rts0, 8)? as usize;
    let (mut user, limit) = if compute {
        (COMPUTE_FIRST_USER, COMPUTE_USER_LIMIT)
    } else {
        (GRAPHICS_FIRST_USER, GRAPHICS_USER_LIMIT)
    };
    let memory = rd_u32(rts0, 20).is_some_and(|f| f & FORCE_MEMORY_BASED_ABI != 0);
    if memory {
        user = limit;
    }
    let mut spill = 0u32;
    let mut params = Vec::with_capacity(count.min(128));
    let mut uav_tables = Vec::new();
    let range_stride = if version == 1 { 20usize } else { 24usize };
    let range_off_field = if version == 1 { 16usize } else { 20usize };
    for i in 0..count.min(128) {
        let kind = rd_u32(rts0, table_at + 12 * i)?;
        let data = rd_u32(rts0, table_at + 12 * i + 8)? as usize;
        let dwords = match kind {
            0 => {
                if let (Some(range_count), Some(range_off)) =
                    (rd_u32(rts0, data), rd_u32(rts0, data + 4))
                {
                    let mut running = 0u32;
                    for j in 0..(range_count as usize).min(256) {
                        let Some(at) = (range_off as usize).checked_add(range_stride * j) else {
                            break;
                        };
                        let (Some(range_type), Some(num_desc), Some(off_raw)) = (
                            rd_u32(rts0, at),
                            rd_u32(rts0, at + 4),
                            rd_u32(rts0, at + range_off_field),
                        ) else {
                            break;
                        };
                        let offset = if off_raw == u32::MAX { running } else { off_raw };
                        if range_type == 1 && num_desc != 0 {
                            uav_tables.push(UavTableRange {
                                param: i,
                                offset,
                                count: num_desc,
                            });
                        }
                        if num_desc != u32::MAX {
                            running = offset.saturating_add(num_desc);
                        }
                    }
                }
                1
            }
            1 => rd_u32(rts0, data + 8)?,
            _ => 2,
        };
        let location = if user + dwords <= limit {
            let loc = RootLocation::UserSgpr(user);
            user += dwords;
            loc
        } else {
            let loc = RootLocation::Spill(spill);
            spill += dwords;
            loc
        };
        params.push(RootSlot {
            kind,
            dwords,
            location,
        });
    }
    Some(RootLayout {
        params,
        uav_tables,
        end: user,
        spill_dwords: spill,
        memory,
    })
}

static FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();
static LOST_REASON: AtomicI32 = AtomicI32::new(0);
static GUARDED: AtomicBool = AtomicBool::new(false);
static SHADOW_BATCH: AtomicBool = AtomicBool::new(false);

// Shared vertical depth atlas for the enhanced sun shadow presets.
pub const SHADOW_TILE: u32 = 4096;
/// The resolve must undo this projection stretch on normalized depth offsets.
pub const LONG_SHADOW_DEPTH_FACTOR: f32 = 6.;
// Publish the two decisions together so each resolve sees a consistent pair.
static SUN_FIT: AtomicU8 = AtomicU8::new(0);
const OUTER: u8 = 1;
const MIDDLE: u8 = 2;

pub fn set_sun_fit(middle: bool, outer: bool) {
    SUN_FIT.store(u8::from(outer) * OUTER | u8::from(middle) * MIDDLE, Ordering::Relaxed);
}

fn sun_resolve_words(fit: u8) -> [u32; 2] {
    // At low sun the last few metres of enlarged C2 can lack blockers.
    // Reserve 1% of the tile (1.55 m on a 155 m fit) for the extended C3.
    let scale = if fit & OUTER != 0 { LONG_SHADOW_DEPTH_FACTOR.recip() } else { 1.0 };
    let inset = if fit == (OUTER | MIDDLE) {
        pengvin_shader::spirv::SUN_INSET
    } else {
        0.0
    };
    [scale.to_bits(), inset.to_bits()]
}

#[test]
fn mixed_tiles_handoff_needs_both_fits() {
    for flags in [0, MIDDLE, OUTER, MIDDLE | OUTER] {
        let [scale, inset] = sun_resolve_words(flags).map(f32::from_bits);
        assert_eq!(scale, if flags & OUTER != 0 { 1. / 6. } else { 1. });
        if flags == (MIDDLE | OUTER) {
            // At maximum jitter a bridge blocker is still exclusive to C2.
            // At minimum jitter the last strip must already be using C3.
            assert!(0.476 < 0.4903 - inset);
            assert!(0.490 >= 0.4991 - inset);
        } else {
            assert_eq!(inset, 0.);
        }
    }
}

pub fn enable_shadow_batch() {
    SHADOW_BATCH.store(true, Ordering::Relaxed);
}

pub(crate) fn on_failure(report: fn(&str) -> !) {
    let _ = FAILURE.set(report);
}

static ON_DEVICE_LOST: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

pub fn on_shader_object_cache_opened(report: fn(pengvin_core::bench_stats::ShaderObjectCache)) {
    object_store::on_cache_opened(report);
}

pub fn shader_object_cache() -> Option<pengvin_core::bench_stats::ShaderObjectCache> {
    backend::initialized()?.shader_object_cache()
}

pub fn on_device_lost(tell: fn(&str)) {
    let _ = ON_DEVICE_LOST.set(tell);
}

#[cold]
pub(crate) fn report_failure(why: &'static str, device_lost: bool) {
    if LOST_REASON.swap(0x887A_0006_u32 as i32, Ordering::AcqRel) != 0 {
        return;
    }
    GUARDED.store(true, Ordering::Release);
    let told = if device_lost {
        let card = accounts::refresh_budget_sample(std::time::Duration::ZERO);
        ram_side_full(why, card.gtt_used, card.gtt_total, crate::um::card_unreached())
    } else {
        None
    };
    let told = told.as_deref().unwrap_or(why);
    if device_lost && let Some(tell) = ON_DEVICE_LOST.get() {
        tell(told);
    }
    let (send, done) = std::sync::mpsc::channel();
    let report = move || {
        report_diagnostics(why, device_lost);
        let _ = send.send(());
    };
    if std::thread::Builder::new().name("gpu loss".into()).spawn(report).is_err()
        || done.recv_timeout(std::time::Duration::from_secs(1)).is_err()
    {
        tracing::warn!("device fault: diagnostics did not finish");
    }
    if let Some(f) = FAILURE.get() {
        f(told);
    }
    tracing::error!(why = told, "d3d12x device failure");
}

/// The words a device loss carries when the kernel's RAM side for the card was full; the launcher looks for them.
pub const RAM_SIDE_FULL: &str = "the GPU ran out of system RAM it may use";

/// What a device loss says when the kernel's RAM side for the card was full: amdgpu then refuses command
/// submissions ("Not enough memory for command submission") and the driver reports the device lost.
fn ram_side_full(why: &str, used: u64, cap: u64, card_unreached: bool) -> Option<String> {
    const FULL_WITHIN: u64 = 256 << 20;
    if cap == 0 || cap.saturating_sub(used) >= FULL_WITHIN {
        return None;
    }
    let (used, cap) = (accounts::mb(used), accounts::mb(cap));
    let hint = if card_unreached {
        "resizable BAR is off, so the title's memory lives there: turn on Above 4G Decoding and Re-Size BAR in the BIOS, \
         with CSM off"
    } else {
        "close other programs using the GPU and try again"
    };
    Some(format!("{why}: {RAM_SIDE_FULL} ({used} of {cap} MB); {hint}"))
}

#[cfg(test)]
mod ram_side_tests {
    use super::ram_side_full;

    const MB: u64 = 1 << 20;

    #[test]
    fn a_full_ram_side_names_the_cause_and_the_bios_fix_when_resizable_bar_is_off() {
        let why = "VK_ERROR_DEVICE_LOST in vkQueueSubmit2";
        let told = ram_side_full(why, 7949 * MB, 7949 * MB, true).unwrap();
        assert_eq!(
            told,
            "VK_ERROR_DEVICE_LOST in vkQueueSubmit2: the GPU ran out of system RAM it may use (7949 of 7949 MB); \
             resizable BAR is off, so the title's memory lives there: turn on Above 4G Decoding and Re-Size BAR in the BIOS, \
             with CSM off"
        );
        let told = ram_side_full(why, 7900 * MB, 7949 * MB, false).unwrap();
        assert!(told.contains("(7900 of 7949 MB)") && !told.contains("resizable BAR"), "{told}");
    }

    #[test]
    fn room_left_or_no_reading_leaves_the_loss_as_it_was() {
        assert_eq!(ram_side_full("lost", 6000 * MB, 7949 * MB, true), None);
        assert_eq!(ram_side_full("lost", 7949 * MB - 256 * MB, 7949 * MB, true), None);
        assert_eq!(ram_side_full("lost", 0, 0, true), None);
    }
}

fn report_diagnostics(why: &str, device_lost: bool) {
    let faults = if device_lost { crate::vk::context::report_device_fault() } else { Vec::new() };
    for (reported, precision) in faults {
        let (at, len) = crate::vk::context::fault_window(reported, precision);
        crate::host_rt::report_fault(at, len);
        let owners = textures::owners_of(at, len);
        let gone = crate::vk::image::let_go_over(at, len);
        let blocks = crate::vk::memory::whose(at, len);
        let slabs = crate::vk::directory::slabs_over(at, len);
        let dir_blocks = crate::vk::directory::blocks_over(at, len);
        let range = format!("{at:#x}..={:#x}", at + (len - 1));
        if owners.is_none() {
            tracing::error!(address = format_args!("{reported:#x}"), %range, "device fault: the texture store is held by another thread, our images not looked at");
        }
        if gone.is_none() {
            tracing::error!(address = format_args!("{reported:#x}"), %range, "device fault: the ring of image memory let go is held by another thread, not looked at");
        }
        let (textures_looked, ring_looked) = (owners.is_some(), gone.is_some());
        let (owners, gone) = (owners.unwrap_or_default(), gone.unwrap_or_default());
        for owner in &owners {
            tracing::error!(address = format_args!("{reported:#x}"), %range, %owner, "device fault: one of our images overlaps the possible fault range now");
        }
        for what in &gone {
            tracing::error!(address = format_args!("{reported:#x}"), %range, %what, "device fault: image memory let go recently overlaps the possible fault range");
        }
        for block in &blocks {
            match block {
                crate::vk::memory::Whose::Live(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a block of our heaps overlaps the possible fault range now"
                ),
                crate::vk::memory::Whose::Freed(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a block of our heaps given back recently overlapped the possible fault range"
                ),
                crate::vk::memory::Whose::Skipped(what) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %what,
                    "device fault: a part of our heaps was not looked at"
                ),
            }
        }
        for slab in &slabs {
            match slab {
                crate::vk::directory::SlabMatch::Live(slab) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %slab,
                    "device fault: a live directory slab overlaps the possible fault range now"
                ),
                crate::vk::directory::SlabMatch::Freed(slab) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %slab,
                    "device fault: a directory slab freed recently overlapped the possible fault range"
                ),
                crate::vk::directory::SlabMatch::Skipped => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    "device fault: the directory slab tracker is held by another thread, not looked at"
                ),
            }
        }
        for block in &dir_blocks {
            match block {
                crate::vk::directory::BlockMatch::Live(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a live directory block overlaps the possible fault range now"
                ),
                crate::vk::directory::BlockMatch::DroppedPendingRetire(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a dropped directory block awaiting GPU retire overlaps the possible fault range"
                ),
                crate::vk::directory::BlockMatch::Retired(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a retired directory block overlapped the possible fault range"
                ),
                crate::vk::directory::BlockMatch::Skipped => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    "device fault: the directory block tracker is held by another thread, not looked at"
                ),
            }
        }
        let looked = textures_looked && ring_looked;
        if looked && owners.is_empty() && gone.is_empty() {
            tracing::error!(
                address = format_args!("{reported:#x}"),
                %range,
                "device fault: no image of ours overlaps the possible fault range now, and none of the last 65,536 image ranges let go does"
            );
        }
    }
    if device_lost {
        last_binds::tell(why);
    }
    crate::host_rt::run_ends();
    accounts::tell(AT_DEVICE_LOSS);
}

pub use crate::AT_DEVICE_LOSS;

pub fn at_crash() -> Option<String> {
    if lost().is_some() {
        return None;
    }
    last_binds::at_crash()
}

pub(crate) fn lost() -> Option<HRESULT> {
    let hr = LOST_REASON.load(Ordering::Acquire);
    (hr != 0).then_some(hr)
}

pub(crate) fn guarded() -> bool {
    GUARDED.load(Ordering::Acquire)
}

#[cfg(test)]
pub(crate) struct GuardedForTest {
    was: bool,
    _turn: pengvin_probe::MutexGuard<'static, ()>,
}

#[cfg(test)]
pub(crate) fn guarded_for_test(on: bool) -> GuardedForTest {
    static TURN: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    GuardedForTest { was: GUARDED.swap(on, Ordering::AcqRel), _turn }
}

#[cfg(test)]
impl Drop for GuardedForTest {
    fn drop(&mut self) {
        GUARDED.store(self.was, Ordering::Release);
    }
}

pub(crate) fn ready() -> Result<(), String> {
    backend::ready()
}

pub(crate) const fn device_methods(mut f: [*const (); 160]) -> [*const (); 160] {
    f[8] = queue::create as *const ();
    f[9] = list::create_allocator as *const ();
    f[10] = pipeline::create_graphics as *const ();
    f[11] = pipeline::create_compute as *const ();
    f[12] = list::create_list as *const ();
    f[14] = heap::create_heap as *const ();
    f[15] = heap::increment_size as *const ();
    f[17] = views::create_cbv as *const ();
    f[18] = views::create_srv as *const ();
    f[19] = views::create_uav as *const ();
    f[20] = views::create_rtv as *const ();
    f[21] = views::create_dsv as *const ();
    f[22] = views::create_sampler as *const ();
    f[23] = heap::copy as *const ();
    f[24] = heap::copy_simple as *const ();
    f[36] = fence::create as *const ();
    f[48] = queue::create_x as *const ();
    f[55] = pipeline::create_derived as *const ();
    f[57] = pipeline::create_native_graphics as *const ();
    f[61] = views::create_sampler_x as *const ();
    f[62] = pipeline::create_compute_x as *const ();
    f[67] = pipeline::create_native_compute as *const ();
    f[70] = views::create_placed_srv as *const ();
    f[71] = views::create_placed_uav as *const ();
    f[73] = list::create_list_x as *const ();
    f[86] = pipeline::create_stream as *const ();
    f[93] = pipeline::create_state_object as *const ();
    f
}
