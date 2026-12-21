use crate::frame_rate::Patched;
use crate::resolution::{Site, matches, write};

const MIB: u64 = 1 << 20;

pub(crate) const POOL_2: [Site; 2] = [
    Site { at: 0x6186268, what: "Series S pool 2's size", bytes: &[0x00, 0x00, 0xd0, 0x4f, 0, 0, 0, 0] },
    Site { at: 0x61862b8, what: "Series X pool 2's size", bytes: &[0x00, 0x00, 0x70, 0x89, 0, 0, 0, 0] },
];

pub(crate) const TRANSIENT: Site = Site {
    at: 0x1d488ac,
    what: "the transient pages (Series S, Series X)",
    bytes: &[0xb8, 0x90, 0x12, 0x00, 0x00, 0xbe, 0x60, 0x2c, 0x00, 0x00],
};

/// Pool 2's built-in allocator hands out 32-bit offsets (0xffffffff for none): without `slot2_demand`,
/// it takes less than 4 GiB.
pub const POOL_2_LARGEST_MB: u64 = 4095;

/// With `slot2_demand` replacing Pool 2's vtable with PengVIn's 64-bit demand-committed chunk
/// allocator, the heap can reserve more than 4 GiB (only committing 64 MiB chunks as used).
const POOL_2_DEMAND_LARGEST_MB: u64 = 8192;

/// Extra Pool 2 headroom when high graphics settings combine with renders above 1440p: the
/// `slot2_demand` allocator uses 64 MiB chunks, and 4K Native + full Ultra overrides exceeds
/// 4,095 MiB. Rounding up to 64 MiB multiples keeps the whole reservation chunk-aligned.
const POOL_2_CHUNK_MB: u64 = 64;

/// `graphics.preset = "ps5_pro"`: the PS5 Pro preset (Ultra BVH, RT sun and local shadows) needs pool 2 above the
/// Series X 2,199 MiB (its allocator asserts at +0x2219650) and about 835 MiB of transient (RT pool) pages at
/// 1440p, above Series X's 710; Hufflez's Linux build gives it 896 MiB of those (rt_pool_frames 0x3800). Its
/// graphics.gpu_heap writes 2,816 MiB for pool 2 by default, but its demand_slot2 mode (on by default) reserves
/// 3,840: with the Ultra overlay at a 2560x1440 render 2,816 was full 13 s into the boot (crash context "Game
/// Physical: 2841000192/2952790016", the assert above on a 2.6 MiB request).
const PS5_PRO_POOL_2_MB: u64 = 3840;
const PS5_PRO_TRANSIENT_MB: u64 = 896;

/// Minimum `(pool_2_mb, transient_mb)` needed when high graphics settings exceed Series X defaults.
pub fn high_graphics_minimum() -> (u64, u64) {
    (PS5_PRO_POOL_2_MB, PS5_PRO_TRANSIENT_MB)
}

const TRANSIENT_LARGEST_MB: u64 = 4095;

const OWN_PIXELS: u64 = 2560 * 1440;
const MEASURED_PIXELS: u64 = 3840 * 2160;
const SERIES_X_POOL_2_MB: u64 = 2199;
const POOL_2_HELD_MB: u64 = 3223;
const SERIES_X_TRANSIENT_MB: u64 = 710;

/// A Series S pool 2 (1,277 MiB) holds the console's stock 1920x1080 output rendered at 2/3 scale
/// (1280x720) with the Series S graphics preset. Above 1920x1080 output (with the 3840x2160 UI
/// overlay), above 1280x720 internal render (e.g. Ultra Quality ~1476x830 or Native 1920x1080),
/// or with graphics settings above Series S, it refuses allocations during Game Init (int3 at
/// +0x2219650).
const SERIES_S_OUTPUT_PIXELS: u64 = 1920 * 1080;
const SERIES_S_RENDER_PIXELS: u64 = 1280 * 720;

/// Why a boot's Series S pool 2 (1,277 MiB) needs to grow to the Series X stock (2,199 MiB), or
/// `None` when the Series S stock size already holds it.
pub fn series_s_growth_reason(
    output: (u32, u32),
    render: Option<(u32, u32)>,
    series_s_heavy_graphics: bool,
) -> Option<String> {
    if u64::from(output.0) * u64::from(output.1) > SERIES_S_OUTPUT_PIXELS {
        return Some(format!("for a {}x{} output", output.0, output.1));
    }
    if let Some((w, h)) = render
        && u64::from(w) * u64::from(h) > SERIES_S_RENDER_PIXELS
    {
        return Some(format!("for a {w}x{h} render"));
    }
    if series_s_heavy_graphics {
        return Some("for graphics settings above Series S".to_string());
    }
    None
}

pub fn outgrows_series_s(
    output: (u32, u32),
    render: Option<(u32, u32)>,
    series_s_heavy_graphics: bool,
) -> bool {
    series_s_growth_reason(output, render, series_s_heavy_graphics).is_some()
}

pub fn render_size((width, height): (u32, u32), scale: f32) -> (u32, u32) {
    let side = |n: u32| ((n as f32 * scale) as u32) & !1;
    (side(width), side(height))
}

pub(crate) fn sized(pixels: u64) -> Option<(u64, u64)> {
    if pixels <= OWN_PIXELS {
        return None;
    }
    let delta = u128::from(pixels - OWN_PIXELS);
    let pool_2 = (u128::from(SERIES_X_POOL_2_MB)
        + u128::from(POOL_2_HELD_MB - SERIES_X_POOL_2_MB) * delta
            / u128::from(MEASURED_PIXELS - OWN_PIXELS))
        .clamp(u128::from(POOL_2_HELD_MB), u128::from(POOL_2_LARGEST_MB)) as u64;
    let need = 183 + 135 * u128::from(pixels) / 1_000_000;
    let transient = (need * 115)
        .div_ceil(100)
        .clamp(u128::from(SERIES_X_TRANSIENT_MB), u128::from(TRANSIENT_LARGEST_MB)) as u64;
    Some((pool_2, transient))
}

pub(crate) fn pool_2_code(mb: u64) -> Vec<u8> {
    (mb * MIB).to_le_bytes().to_vec()
}

pub(crate) fn transient_code(mb: u64) -> Vec<u8> {
    let pages = u32::try_from(mb * 16).expect("a size in range is under 2^32 pages");
    let mut code = vec![0xb8];
    code.extend(pages.to_le_bytes());
    code.push(0xbe);
    code.extend(pages.to_le_bytes());
    code
}

/// # Safety
/// As [`apply`]'s.
unsafe fn write_all(base: usize, size: usize, name: &str, asked: &[(&Site, Vec<u8>)]) -> bool {
    for (site, _) in asked {
        // SAFETY: the caller's promise.
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            println!("{name}: not applied: {} at title+{:#x}: {found:?}", site.what, site.at);
            return false;
        }
    }
    for (site, code) in asked {
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, code) };
        tracing::info!(site = format_args!("{:#x}", site.at), what = site.what, ?done, "{name}: patched");
        if done != Patched::Done {
            println!("{name}: not applied: {} at title+{:#x}: {done:?}", site.what, site.at);
            return false;
        }
    }
    true
}

/// Computes the uncapped Pool 2 size (MiB) and transient page size (MiB) needed for `render` and
/// `heavy_graphics`, before clamping to the allocator's limit (`POOL_2_LARGEST_MB` for the title's
/// 32-bit allocator, or `POOL_2_DEMAND_LARGEST_MB` when `slot2_demand` replaces it).
pub fn desired_pool_2_mb(render: Option<(u32, u32)>, heavy_graphics: bool) -> Option<u64> {
    let by_render = render.and_then(|(w, h)| sized(u64::from(w) * u64::from(h)));
    let graphics_extra = PS5_PRO_POOL_2_MB - SERIES_X_POOL_2_MB;
    match (by_render, heavy_graphics) {
        (Some((p, _)), false) => Some(p),
        (Some((p, _)), true) => {
            // 4K Native + Ultra overrides needs >4 GiB; add extra chunk-aligned headroom for the
            // 64-bit demand heap (only reserved, committed in 64 MiB chunks as used).
            let raw = p + graphics_extra + 1024;
            let aligned = raw.div_ceil(POOL_2_CHUNK_MB) * POOL_2_CHUNK_MB;
            Some(aligned.min(POOL_2_DEMAND_LARGEST_MB))
        }
        (None, true) => Some(PS5_PRO_POOL_2_MB),
        (None, false) => None,
    }
}

pub(crate) fn target_sizes(
    render: Option<(u32, u32)>,
    heavy_graphics: bool,
    slot2_demand: bool,
) -> Option<(u64, u64, String)> {
    let by_render = render.and_then(|(w, h)| sized(u64::from(w) * u64::from(h)).map(|s| (s, (w, h))));
    let max_pool_2 = if slot2_demand { POOL_2_DEMAND_LARGEST_MB } else { POOL_2_LARGEST_MB };
    let pool_2 = desired_pool_2_mb(render, heavy_graphics)?.min(max_pool_2);
    match (by_render, heavy_graphics) {
        (Some(((_, t), (w, h))), false) => Some((pool_2, t, format!("for a {w}x{h} render"))),
        (Some(((_, t), (w, h))), true) => Some((
            pool_2,
            t.max(PS5_PRO_TRANSIENT_MB),
            format!("for a {w}x{h} render and high graphics settings"),
        )),
        (None, true) => Some((
            pool_2,
            PS5_PRO_TRANSIENT_MB,
            "for high graphics settings".to_string(),
        )),
        (None, false) => None,
    }
}

/// Boot display and graphics sizing inputs for [`apply`].
#[derive(Debug, Clone, Copy)]
pub struct BootSizing {
    pub output: (u32, u32),
    /// Render size used for >1440p / Series X pool growth (may be `Some(output)` when live
    /// FidelityFX quality switching is active).
    pub render: Option<(u32, u32)>,
    /// Actual internal render size at boot, used so Series S keeps its stock 1,277 MiB pool 2 at
    /// 1080p Quality (1280x720) and below.
    pub boot_render: Option<(u32, u32)>,
    pub heavy_graphics: bool,
    pub series_s_heavy_graphics: bool,
    pub slot2_demand: bool,
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
pub unsafe fn apply(base: usize, size: usize, sizing: BootSizing) {
    let Some((pool_2_mb, transient_mb, why)) =
        target_sizes(sizing.render, sizing.heavy_graphics, sizing.slot2_demand)
    else {
        let code = pool_2_code(SERIES_X_POOL_2_MB);
        // SAFETY: the caller's promise.
        if let Some(why) =
            series_s_growth_reason(sizing.output, sizing.boot_render, sizing.series_s_heavy_graphics)
            && unsafe { write_all(base, size, "pool 2", &[(&POOL_2[0], code)]) }
        {
            println!("pool 2: {SERIES_X_POOL_2_MB} MiB as a Series S too {why}, in place of 1277");
        }
        return;
    };
    let code = pool_2_code(pool_2_mb);
    // SAFETY: the caller's promise.
    if unsafe { write_all(base, size, "pool 2", &[(&POOL_2[0], code.clone()), (&POOL_2[1], code)]) } {
        println!("pool 2: {pool_2_mb} MiB on either console {why}, in place of 2199 (Series X) and 1277 (Series S)");
    }
    let pages = transient_mb * 16;
    let room = crate::transient_pages::room();
    if pages > room {
        println!("transient pages: not applied: the title's page array holds {room} pages, not {pages}");
        return;
    }
    // SAFETY: the caller's promise.
    if unsafe { write_all(base, size, "transient pages", &[(&TRANSIENT, transient_code(transient_mb))]) } {
        println!("transient pages: {transient_mb} MiB on either console {why}, in place of 710 (Series X) and 297 (Series S)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_series_s_takes_the_series_x_pool_2_when_output_render_or_settings_outgrow_stock() {
        use crate::resolution::Fsr4Preset;

        assert_eq!(pool_2_code(SERIES_X_POOL_2_MB), POOL_2[1].bytes, "the size a Series X holds");
        let cases = [
            ("720p_stock", (1280, 720), None, false, false),
            ("720p_native", (1280, 720), Some((1280, 720)), false, false),
            ("936p_ultra_quality_fits_720p", (1664, 936), Some(render_size((1664, 936), Fsr4Preset::UltraQuality.scale())), false, false),
            ("936p_native_outgrows", (1664, 936), Some((1664, 936)), false, true),
            ("1080p_stock_no_render_override", (1920, 1080), None, false, false),
            ("1080p_ultra_performance", (1920, 1080), Some(render_size((1920, 1080), Fsr4Preset::UltraPerformance.scale())), false, false),
            ("1080p_performance", (1920, 1080), Some(render_size((1920, 1080), Fsr4Preset::Performance.scale())), false, false),
            ("1080p_balanced", (1920, 1080), Some(render_size((1920, 1080), Fsr4Preset::Balanced.scale())), false, false),
            ("1080p_quality_1280x720", (1920, 1080), Some(render_size((1920, 1080), Fsr4Preset::Quality.scale())), false, false),
            ("1080p_ultra_quality_1476x830", (1920, 1080), Some(render_size((1920, 1080), Fsr4Preset::UltraQuality.scale())), false, true),
            ("1080p_native_1920x1080", (1920, 1080), Some(render_size((1920, 1080), Fsr4Preset::NativeAA.scale())), false, true),
            ("1080p_render_scale_0_75", (1920, 1080), Some(render_size((1920, 1080), 0.75)), false, true),
            ("1080p_quality_with_series_s_heavy_graphics", (1920, 1080), Some((1280, 720)), true, true),
            ("1200p_performance_output_outgrows", (1920, 1200), Some((960, 600)), false, true),
            ("1440p_performance_output_outgrows", (2560, 1440), Some((1280, 720)), false, true),
            ("4k_stock_output_outgrows", (3840, 2160), None, false, true),
        ];
        for (name, output, render, series_s_heavy, want) in cases {
            assert_eq!(outgrows_series_s(output, render, series_s_heavy), want, "case {name}");
        }
    }

    #[test]
    fn target_sizes_grow_above_4_gib_only_with_slot2_demand() {
        assert_eq!(target_sizes(Some((2560, 1440)), false, false), None);
        assert_eq!(target_sizes(Some((2560, 1440)), false, true), None);

        let (p_1440_heavy, t_1440_heavy, _) = target_sizes(Some((2560, 1440)), true, false).unwrap();
        assert_eq!((p_1440_heavy, t_1440_heavy), (PS5_PRO_POOL_2_MB, PS5_PRO_TRANSIENT_MB));

        let (p_4k_stock, t_4k_stock, _) = target_sizes(Some((3840, 2160)), false, false).unwrap();
        assert_eq!(p_4k_stock, POOL_2_HELD_MB);
        assert!(t_4k_stock > PS5_PRO_TRANSIENT_MB);

        // Without slot2_demand, Pool 2 must stay under 4 GiB for the title's 32-bit allocator.
        let (p_4k_heavy_32, t_4k_heavy_32, _) = target_sizes(Some((3840, 2160)), true, false).unwrap();
        assert_eq!(p_4k_heavy_32, POOL_2_LARGEST_MB);
        assert_eq!(t_4k_heavy_32, t_4k_stock);

        // With slot2_demand, 4K + high graphics gets a 64 MiB-aligned reservation above 4 GiB.
        let (p_4k_heavy_64, t_4k_heavy_64, _) = target_sizes(Some((3840, 2160)), true, true).unwrap();
        assert!(p_4k_heavy_64 > POOL_2_LARGEST_MB);
        assert_eq!(p_4k_heavy_64 % POOL_2_CHUNK_MB, 0);
        assert!(p_4k_heavy_64 <= POOL_2_DEMAND_LARGEST_MB);
        assert_eq!(t_4k_heavy_64, t_4k_stock);
    }

    #[test]
    #[ignore = "title: needs the title's game_scarlett_master.exe in config.toml's game"]
    fn every_site_checks_out_on_the_title() {
        let image = crate::graphics_settings::title_image().expect("game in config.toml holds the title's exe");
        for site in POOL_2.iter().chain([&TRANSIENT]) {
            // SAFETY: a buffer holding the image.
            assert_eq!(unsafe { matches(image.as_ptr() as usize, image.len(), site) }, Patched::Done, "{}", site.what);
        }
    }
}
