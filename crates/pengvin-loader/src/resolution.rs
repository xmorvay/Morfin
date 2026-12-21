use std::sync::OnceLock;


use crate::frame_rate::Patched;

pub(crate) const MODES: [(u32, u32); 5] = [
    (1280, 720),
    (1664, 936),
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
];

static LISTED_WIDE: OnceLock<(u32, u32)> = OnceLock::new();

/// The render size over the output size FidelityFX was last patched to, as f32 bits; 0 while it is not.
static RENDER_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The render size over the output size the upscaler renders at, once one is patched in.
pub fn render_scale() -> Option<f32> {
    let bits = RENDER_SCALE.load(std::sync::atomic::Ordering::Relaxed);
    (bits != 0).then(|| f32::from_bits(bits))
}

/// The wide output listed in place of the title's 4K mode, once it is.
pub fn listed_wide() -> Option<(u32, u32)> {
    LISTED_WIDE.get().copied()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Monitor,
    Size(u32, u32),
}

impl Output {
    pub fn size(width: u32, height: u32) -> Result<Self, String> {
        if supported((width, height)) {
            Ok(Self::Size(width, height))
        } else {
            Err(format!("{width}x{height} is not {SUPPORTED}, or \"monitor\""))
        }
    }
}

impl std::fmt::Display for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Monitor => f.write_str("monitor"),
            Self::Size(width, height) => write!(f, "{width}x{height}"),
        }
    }
}

pengvin_core::choices!(open Output {
    Output::Size(1280, 720) => "1280 × 720",
    Output::Size(1664, 936) => "1664 × 936",
    Output::Size(1920, 1080) => "1920 × 1080",
    Output::Size(2560, 1440) => "2560 × 1440",
    Output::Size(3840, 2160) => "3840 × 2160",
    Output::Size(1280, 800) => "1280 × 800",
    Output::Size(1440, 900) => "1440 × 900",
    Output::Size(1680, 1050) => "1680 × 1050",
    Output::Size(1920, 1200) => "1920 × 1200",
    Output::Size(2240, 1400) => "2240 × 1400",
    Output::Size(2560, 1600) => "2560 × 1600",
    Output::Size(2880, 1800) => "2880 × 1800",
    Output::Size(3072, 1920) => "3072 × 1920",
    Output::Size(3200, 2000) => "3200 × 2000",
    Output::Size(3840, 2400) => "3840 × 2400",
    Output::Size(3840, 2560) => "3840 × 2560",
    Output::Size(2560, 1080) => "2560 × 1080",
    Output::Size(3440, 1440) => "3440 × 1440",
    Output::Size(5120, 1440) => "5120 × 1440",
});

impl serde::Serialize for Output {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Output {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == "monitor" {
            return Ok(Self::Monitor);
        }
        let size = text.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
        let Some((width, height)) = size else {
            return Err(serde::de::Error::custom(format!(
                "`{text}` is not WIDTHxHEIGHT, like 2560x1440, or \"monitor\""
            )));
        };
        Self::size(width, height).map_err(serde::de::Error::custom)
    }
}

pengvin_core::bounded!(
    pub struct RenderScale(f32),
    scale if (0.5..=1.0).contains(&scale),
    "a scale from 0.5 to 1.0"
);

/// The size asked for: a set size, else the monitor's (an older "monitor" value is the same).
pub fn asked_output() -> Option<(u32, u32)> {
    match crate::settings::settings().output {
        Some(Output::Size(width, height)) => Some((width, height)),
        Some(Output::Monitor) | None => automatic_output(),
    }
}

/// The monitor's size when the title can run at it, else the largest of the title's modes that fits on it.
pub fn automatic_output() -> Option<(u32, u32)> {
    let (width, height) = pengvin_win32::window::screen_size()?;
    if native_tall((width, height)) || wide((width, height)) {
        return Some((width, height));
    }
    MODES.iter().rev().copied().find(|&(w, h)| w <= width && h <= height).filter(|&size| size != FOUR_K)
}

pub fn output() -> (u32, u32) {
    asked_output().unwrap_or(FOUR_K)
}

/// The size the title runs at when nothing was asked for and nothing applied.
pub fn default_output() -> (u32, u32) {
    FOUR_K
}

/// The common sizes of each aspect, largest first: the ones monitors and games use, not exact multiples (a
/// "21:9" monitor is 2560x1080 or 3440x1440, neither of them 21/9).
const COMMON_SIZES: [(f32, &[(u32, u32)]); 6] = [
    (3.0 / 2.0, &[(3840, 2560), (3000, 2000), (2880, 1920), (2400, 1600), (2160, 1440), (1920, 1280), (1440, 960)]),
    (16.0 / 9.0, &[(3840, 2160), (2560, 1440), (1920, 1080), (1600, 900), (1366, 768), (1280, 720), (960, 540), (854, 480), (640, 360)]),
    (16.0 / 10.0, &[(3840, 2400), (3200, 2000), (3072, 1920), (2880, 1800), (2560, 1600), (2240, 1400), (1920, 1200), (1680, 1050), (1440, 900), (1280, 800), (1024, 640), (768, 480)]),
    (43.0 / 18.0, &[(5120, 2160), (3840, 1600), (3440, 1440), (2560, 1080), (1720, 720), (1280, 540), (860, 360)]),
    (32.0 / 9.0, &[(7680, 2160), (5120, 1440), (3840, 1080), (2560, 720)]),
    (4.0 / 3.0, &[(1600, 1200), (1440, 1080), (1280, 960), (1024, 768), (800, 600), (640, 480)]),
];

/// The common sizes of the aspect nearest `aspect`.
pub fn common_sizes(aspect: f32) -> &'static [(u32, u32)] {
    COMMON_SIZES
        .iter()
        .min_by(|a, b| (a.0 - aspect).abs().total_cmp(&(b.0 - aspect).abs()))
        .map_or(&[], |&(_, sizes)| sizes)
}

pub const SUPPORTED: &str = "a listed resolution, an even 16:10 (768 to 3840 wide), 3:2 (1280 to 3840 wide), or ultrawide size (720 to 2160 high, at most 7680 wide)";

pub fn supported(size: (u32, u32)) -> bool {
    MODES.contains(&size) || native_tall(size) || wide(size) || COMMON_SIZES.iter().any(|(_, sizes)| sizes.contains(&size))
}

pub fn native_tall((width, height): (u32, u32)) -> bool {
    three_by_two((width, height))
        || (768..=3840).contains(&width) && height.is_multiple_of(2) && u64::from(width) * 10 == u64::from(height) * 16
}

pub fn three_by_two((width, height): (u32, u32)) -> bool {
    (1280..=3840).contains(&width) && width.is_multiple_of(2) && u64::from(width) * 2 == u64::from(height) * 3
}

/// Wider than 16:9 by more than 1% (21:9, 32:9); the title lays its UI out at 3840x2160 for it and the host keeps the UI at 16:9, centred.
pub(crate) fn wide((width, height): (u32, u32)) -> bool {
    width % 2 == 0
        && height % 2 == 0
        && (720..=2160).contains(&height)
        && width <= 7680
        && f64::from(width) / f64::from(height) > 16.0 / 9.0 * 1.01
}

/// Below 2/3 the title's largest render size (+0x94, max(2/3, scale)) stays at 2/3.
pub(crate) fn asked_render_scale() -> Option<f32> {
    crate::settings::settings().render_scale.map(RenderScale::get)
}

pub(crate) struct Site {
    pub at: usize,
    pub what: &'static str,
    pub bytes: &'static [u8],
}

pub(crate) const SET_SCREEN_SIZE: usize = 0x2478130;
pub(crate) const SCREEN_HEIGHT: usize = 0xa9438d0;
pub(crate) const HEIGHT_CHANGED: usize = 0xd8c3a0;

/// +0x22434a0 from +0x224352b to +0x2243568: the settings' size handed to
/// the screen size.
pub(crate) const OUTPUT: Site = Site {
    at: 0x224352b,
    what: "settings' output size applied",
    bytes: &[
        0x8b, 0x0d, 0x9b, 0x03, 0x70, 0x08,
        0x8b, 0x86, 0x04, 0x02, 0x00, 0x00,
        0x39, 0xc1, 0x75, 0x0d,
        0x8b, 0x96, 0x08, 0x02, 0x00, 0x00,
        0xe8, 0xea, 0x4b, 0x23, 0x00, 0xeb, 0x20,
        0x8b, 0xbe, 0x08, 0x02, 0x00, 0x00,
        0x8b, 0x2d, 0x7c, 0x03, 0x70, 0x08,
        0x89, 0xc1, 0x89, 0xfa,
        0xe8, 0xd3, 0x4b, 0x23, 0x00,
        0x39, 0xfd, 0x74, 0x07, 0xb1, 0x01,
        0xe8, 0x38, 0x8e, 0xb4, 0xfe,
    ],
};

/// +0x247ad10 is `int3` unless less than 2 MB of the back buffers' pool is left over; for another output size the check becomes a jump over the `int3`.
pub(crate) const POOL_CHECK: Site = Site {
    at: 0x247af25,
    what: "back buffer pool's left-over check",
    bytes: &[0x48, 0x3d, 0xff, 0xff, 0x1f, 0x00, 0x76, 0x01, 0xcc],
};

pub(crate) fn pool_check_code() -> Vec<u8> {
    let mut c = POOL_CHECK.bytes[..8].to_vec();
    c[6] = 0xeb;
    c
}

pub(crate) const FOUR_K: (u32, u32) = (3840, 2160);

pub(crate) const FOUR_K_MODE: Site = Site {
    at: 0x615c100,
    what: "the title's 3840x2160 mode",
    bytes: &[0x00, 0x0f, 0x00, 0x00, 0x70, 0x08, 0x00, 0x00],
};

pub(crate) const BACK_BUFFER_POOLS: Site = Site {
    at: 0x247ad45,
    what: "back buffer pools",
    bytes: &[0xb8, 0, 0, 0x20, 5, 0xb9, 0, 0, 0, 4],
};

pub(crate) fn tiled_pool(output: (u32, u32), ui: (u32, u32)) -> u64 {
    let tiled = |(w, h): (u32, u32)| u64::from(w.div_ceil(128)) * u64::from(h.div_ceil(128)) * 64 * 1024;
    (2 * tiled(output) + 2 * tiled(ui)).next_multiple_of(2 << 20)
}

pub(crate) fn back_buffer_pool(width: u32, height: u32) -> u32 {
    const MIB: u64 = 1 << 20;
    let four_k = u64::from(FOUR_K.0 * FOUR_K.1);
    let output = (64 * MIB * u64::from(width) * u64::from(height)).div_ceil(four_k);
    let bytes = 64 * MIB + output + 2 * MIB;
    // At least two output and two 3840x2160 UI RGBA8 buffers in 64 KiB tiles of 128x128, rounded up to 2 MiB; the share above falls short of it for a wide output.
    let laid_out = tiled_pool((width, height), FOUR_K);
    (bytes.max(laid_out).next_multiple_of(0x10000)) as u32
}

pub(crate) fn back_buffer_pool_s(width: u32, height: u32) -> u32 {
    back_buffer_pool(width, height) + (0x520_0000 - 0x400_0000)
}

pub(crate) fn pool_code(series_s: u32, series_x: u32) -> Vec<u8> {
    let mut code = BACK_BUFFER_POOLS.bytes.to_vec();
    code[1..5].copy_from_slice(&series_s.to_le_bytes());
    code[6..10].copy_from_slice(&series_x.to_le_bytes());
    code
}

/// The title's own upscaler, its method +0x28f1e70: `mov dword [rcx+90h],
/// 2/3` (the scale +0x7e9440 renders at).
pub(crate) const OWN_SCALE: Site = Site {
    at: 0x28f1e78,
    what: "the title's own upscaler's render scale",
    bytes: &[0xc7, 0x81, 0x90, 0x00, 0x00, 0x00, 0xab, 0xaa, 0x2a, 0x3f],
};

/// Even in both directions: an odd render width puts purple speckles on the right half in the title's ray traced diffuse lighting.
/// For a wide output the width rounds down to a multiple of 16 ([`WHOLE_TILES`]): its lighting works in 8 pixel tiles at half size, and a partial last column of tiles goes untraced.
/// The title's own upscaler (+0x7e9440): width through rdx, height through r8.
pub(crate) const OWN_SIZE: Site = Site {
    at: 0x7e947b,
    what: "the title's own upscaler's render size",
    bytes: &[
        0xc5, 0xfa, 0x2c, 0xc1,
        0xc5, 0xfa, 0x59, 0xc2,
        0x89, 0x02,
        0xc5, 0xfa, 0x2c, 0xc0,
        0x41, 0x89, 0x00,
        0xc3,
    ],
};

/// FidelityFX's (+0x28ef680, FSR 4): width through rdi, height through rsi, then its epilogue.
pub(crate) const FSR_SIZE: Site = Site {
    at: 0x28ef6c8,
    what: "FidelityFX's render size",
    bytes: &[
        0xc5, 0xfa, 0x2c, 0xc1,
        0x89, 0x07,
        0xc5, 0xfa, 0x59, 0xc2,
        0xc5, 0xfa, 0x2c, 0xc0,
        0x89, 0x06,
        0x48, 0x83, 0xc4, 0x28,
        0x5b, 0x5f, 0x5e, 0x41, 0x5e,
        0xc3,
    ],
};

pub(crate) const EVEN: u8 = 0xfe;
pub(crate) const WHOLE_TILES: u8 = 0xf0;

/// The title's own upscaler and Native AA use even dimensions and whole tile
/// columns on wide outputs. Trim a lone row in the last half-resolution tile.
pub fn render_size((width, height): (u32, u32), scale: f32) -> (u32, u32) {
    let first = if wide((width, height)) { WHOLE_TILES } else { EVEN };
    // The title's stub masks the low byte (`and al, mask`), so the higher bits of the size stay.
    let rounded = |length: u32, mask: u8| ((length as f32 * scale) as u32) & (u32::from(mask) | 0xFFFF_FF00);
    let height = rounded(height, EVEN);
    let height = if height % 16 == 2 { height - 2 } else { height };
    (rounded(width, first), height)
}

/// Partial 16x16 tiles leave dark steps on skin at silhouettes and clothing.
/// At 4K Balanced, trimming 2258x1270 to 2256x1270 still leaves steps along
/// horizontal edges. Align both axes when upscaling. Keep Native AA unchanged.
pub fn fidelityfx_render_size(output: (u32, u32), scale: f32) -> (u32, u32) {
    if scale >= 1.0 {
        return render_size(output, scale);
    }
    let tiled = |length: u32| ((length as f32 * scale) as u32) & !15;
    (tiled(output.0), tiled(output.1))
}

fn size_tail(site: &Site, width: u8, height: u8) -> Vec<u8> {
    let mut stub = Vec::with_capacity(site.bytes.len() + 10);
    let mut i = 0;
    while i < site.bytes.len() {
        if site.bytes[i..].starts_with(&[0xc5, 0xfa, 0x2c]) {
            stub.extend(&site.bytes[i..i + 4]);
            let is_height = site.bytes[i + 3] == 0xc0; // xmm0 holds height, xmm1 width
            stub.extend([0x24, if is_height { height } else { width }]); // and al, mask
            if is_height && height == EVEN {
                // After rounding to even, only remainders 0 and 2 have bits 2 and 3 clear.
                stub.extend([0xa8, 0x0c]); // test al, 0x0c
                stub.extend([0x75, 0x02]); // jnz past the last mask
                stub.extend([0x24, WHOLE_TILES]); // and al, 0xf0
            }
            i += 4;
        } else {
            stub.push(site.bytes[i]);
            i += 1;
        }
    }
    stub
}

/// At entry xmm0 still holds the scale, xmm1 the scaled width and xmm2 the
/// output height. Select the rounding here so live preset changes work too.
pub(crate) fn render_size_stub(site: &Site, width: u8) -> Vec<u8> {
    let original = size_tail(site, width, EVEN);
    if site.at != FSR_SIZE.at {
        return original;
    }
    let scaled = size_tail(site, WHOLE_TILES, WHOLE_TILES);
    let mut stub = vec![0xc5, 0xfa, 0x2c, 0xc0]; // vcvttss2si eax, xmm0
    stub.extend([0x85, 0xc0]); // test eax, eax (0 for every scale below 1)
    let skip = i8::try_from(scaled.len()).expect("scaled size code fits a short jump");
    stub.extend([0x75, skip as u8]); // jnz native
    stub.extend(scaled);
    stub.extend(original);
    stub
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
pub unsafe fn apply_even_render_size(base: usize, size: usize, output: Option<(u32, u32)>) -> bool {
    let sites = [&OWN_SIZE, &FSR_SIZE];
    let width = if output.is_some_and(wide) { WHOLE_TILES } else { EVEN };
    for site in sites {
        // SAFETY: the caller's promise.
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            tracing::warn!(site = format_args!("{:#x}", site.at), what = site.what, ?found, "render size: not kept even, the title's bytes there are not the ones expected (another build?)");
            println!("render size: not kept even: {} at title+{:#x}: {found:?}", site.what, site.at);
            return false;
        }
    }
    for site in sites {
        let at = base + site.at;
        let jump = crate::near::place_near("render size kept even", at, &render_size_stub(site, width)).and_then(|stub| crate::near::jump(at, stub));
        let Some(jump) = jump else {
            tracing::warn!(site = format_args!("{:#x}", site.at), what = site.what, "render size: not kept even, no memory for its stub within reach");
            println!("render size: not kept even: no stub memory near {} at title+{:#x}", site.what, site.at);
            return false;
        };
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, &jump) };
        tracing::info!(site = format_args!("{:#x}", site.at), what = site.what, ?done, "render size: rounded down");
        if done != Patched::Done {
            return false;
        }
    }
    println!("render size: scaled FidelityFX inputs rounded down to whole 16x16 tiles");
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fsr4Preset {
    #[serde(rename = "native")]
    NativeAA,
    UltraQuality,
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}

impl Fsr4Preset {
    pub const ALL: [Self; 6] = [
        Self::NativeAA,
        Self::UltraQuality,
        Self::Quality,
        Self::Balanced,
        Self::Performance,
        Self::UltraPerformance,
    ];

    pub fn label(self, upscaler: Upscaler) -> &'static str {
        match self {
            Self::NativeAA => "Native AA (100%)",
            Self::UltraQuality => "Ultra Quality (77%)",
            Self::Quality => "Quality (67%)",
            Self::Balanced => "Balanced (59%)",
            Self::Performance => "Performance (50%)",
            Self::UltraPerformance if upscaler == Upscaler::Title => "Performance (50%)",
            Self::UltraPerformance => "Ultra Performance (33%)",
        }
    }

    pub fn available(upscaler: Upscaler) -> &'static [Self] {
        if upscaler == Upscaler::Title { &Self::ALL[..5] } else { &Self::ALL }
    }

    pub fn choices(upscaler: Upscaler) -> pengvin_core::config::Shape {
        use pengvin_core::config::{Choice, Shape};

        let options = Self::available(upscaler).iter().map(|preset| Choice::new(preset, preset.label(upscaler))).collect();
        Shape::Choice { options, open: false }
    }

    pub fn asked() -> Option<Self> {
        crate::settings::settings().fsr4.preset()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::NativeAA => "native",
            Self::UltraQuality => "ultra_quality",
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::UltraPerformance => "ultra_performance",
        }
    }

    fn mode(self) -> u8 {
        match self {
            Self::NativeAA => 0,
            Self::UltraQuality => 1,
            Self::Quality => 1,
            Self::Balanced => 2,
            Self::Performance => 3,
            Self::UltraPerformance => 4,
        }
    }

    pub fn scale(self) -> f32 {
        match self {
            Self::NativeAA => 1.0,
            Self::UltraQuality => 1.0 / 1.3,
            Self::Quality => 2.0 / 3.0,
            Self::Balanced => 1.0 / 1.7,
            Self::Performance => 0.5,
            Self::UltraPerformance => 1.0 / 3.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Fsr4(Option<Fsr4Preset>);

impl Fsr4 {
    pub const OFF: Self = Self(None);

    pub const fn with(preset: Fsr4Preset) -> Self {
        Self(Some(preset))
    }

    pub const fn preset(self) -> Option<Fsr4Preset> {
        self.0
    }
}

pengvin_core::choices!(Fsr4 {
    Fsr4::OFF => "Off",
    Fsr4::with(Fsr4Preset::NativeAA) => "Native AA",
    Fsr4::with(Fsr4Preset::UltraQuality) => "Ultra Quality",
    Fsr4::with(Fsr4Preset::Quality) => "Quality",
    Fsr4::with(Fsr4Preset::Balanced) => "Balanced",
    Fsr4::with(Fsr4Preset::Performance) => "Performance",
    Fsr4::with(Fsr4Preset::UltraPerformance) => "Ultra Performance",
});

impl serde::Serialize for Fsr4 {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Some(preset) => preset.serialize(serializer),
            None => serializer.serialize_str("off"),
        }
    }
}

impl<'de> serde::Deserialize<'de> for Fsr4 {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == "off" {
            return Ok(Self::OFF);
        }
        pengvin_core::config::text::<Fsr4Preset>(&text)
            .map(Self::with)
            .map_err(|e| serde::de::Error::custom(format!(
                "`{text}` is not off, native, ultra_quality, quality, balanced, performance or ultra_performance: {e}"
            )))
    }
}

impl pengvin_core::config::Setting for Fsr4Preset {
    fn shape() -> pengvin_core::config::Shape {
        Self::choices(Upscaler::Fsr4)
    }
}

/// Which upscaler makes the output picture from the render size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Upscaler {
    /// The title's own temporal upscaler.
    #[default]
    Title,
    /// AMD FSR 4 through FidelityFX on Vulkan.
    Fsr4,
    /// AMD FSR 3.1 through FidelityFX on Vulkan.
    Fsr3,
    Dlss,
    Xess,
    /// No upscaler: the title renders at the output size.
    Off,
}

pengvin_core::choices!(Upscaler {
    Upscaler::Title => "Built-in TAAU",
    Upscaler::Fsr4 => "AMD FSR 4",
    Upscaler::Fsr3 => "AMD FSR 3.1",
    Upscaler::Dlss => "DLSS",
    Upscaler::Xess => "Intel XeSS",
    Upscaler::Off => "Off (Native)",
});

impl Upscaler {
    /// FidelityFX supplies the render inputs for FSR, DLSS and XeSS.
    pub fn fidelityfx(self, quality: Fsr4Preset) -> Fsr4 {
        match self {
            Self::Fsr4 | Self::Fsr3 | Self::Dlss | Self::Xess => Fsr4::with(quality),
            Self::Title | Self::Off => Fsr4::OFF,
        }
    }
}

/// `mov eax, 6 ; cmovne eax, ecx`: the upscaler +0x7e93f0 picks.
pub(crate) const RENDERER: Site = Site {
    at: 0x7e9421,
    what: "the upscaler the title picks",
    bytes: &[0xb8, 0x06, 0x00, 0x00, 0x00, 0x0f, 0x45, 0xc1],
};

/// `movzx eax, al ; mov [r14+90h], eax ; test al, al ; jne +0xa`: FidelityFX's quality mode, and the scaled
/// branch taken when it is not 0.
pub(crate) const FSR_MODE: Site = Site {
    at: 0x28ef69a,
    what: "FidelityFX's quality mode",
    bytes: &[0x0f, 0xb6, 0xc0, 0x41, 0x89, 0x86, 0x90, 0x00, 0x00, 0x00, 0x84, 0xc0, 0x75, 0x0a],
};

pub(crate) const FSR_NATIVE_LOAD: Site = Site {
    at: 0x28ef6a8,
    what: "FidelityFX's native scale",
    bytes: &[0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08],
};

/// `vmovss xmm0, [+0x615d95c]` (2/3): FidelityFX's scale with any other mode.
pub(crate) const FSR_SCALED_LOAD: Site = Site {
    at: 0x28ef6b2,
    what: "FidelityFX's render scale",
    bytes: &[0xc5, 0xfa, 0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03],
};

/// The upscaler's byte at +0x98 is cleared by its constructor (+0x56d9c20) and set by nothing; each of the three `cmp byte ptr [reg+98h], 1` that test it compares with 0 instead, so the masks' branch is taken.
pub(crate) const FSR_MASKS: [Site; 3] = [
    Site { at: 0x28f094e, what: "FidelityFX makes its masks", bytes: &[0x80, 0xbe, 0x98, 0x00, 0x00, 0x00, 0x01] },
    Site { at: 0x28ef77f, what: "FidelityFX fills its masks", bytes: &[0x80, 0xbf, 0x98, 0x00, 0x00, 0x00, 0x01] },
    Site { at: 0x28f003c, what: "FidelityFX passes its masks", bytes: &[0x80, 0xbf, 0x98, 0x00, 0x00, 0x00, 0x01] },
];

pub(crate) fn fsr4_mask_code() -> Vec<(&'static Site, Vec<u8>)> {
    FSR_MASKS.iter().map(|site| (site, [&site.bytes[..6], &[0x00]].concat())).collect()
}

/// The constructor's store at +0x144 sets +0x146 (auto exposure) to 1; writing 0 there makes FidelityFX take the title's own exposure texture (flags 0x09 instead of 0x29).
pub(crate) const FSR_AUTO_EXPOSURE: Site = Site {
    at: 0x56d9cdc,
    what: "FidelityFX's auto exposure",
    bytes: &[0xc7, 0x05, 0x66, 0xf2, 0x4b, 0x02, 0x00, 0x01, 0x01, 0x01],
};

pub(crate) fn fsr4_exposure_code() -> (&'static Site, Vec<u8>) {
    let mut code = FSR_AUTO_EXPOSURE.bytes.to_vec();
    code[8] = 0;
    (&FSR_AUTO_EXPOSURE, code)
}

pub(crate) fn fsr4_code(preset: Fsr4Preset) -> Vec<(&'static Site, Vec<u8>)> {
    let mut mode = vec![0xb8, preset.mode(), 0, 0, 0];
    mode.extend(&FSR_MODE.bytes[3..10]);
    mode.extend([0xeb, 0x0a]);
    let mut sites = vec![(&RENDERER, vec![0xb8, 0x07, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90]), (&FSR_MODE, mode)];
    if preset != Fsr4Preset::Quality {
        let literal = FSR_NATIVE_LOAD.at + 4;
        let mut native = FSR_NATIVE_LOAD.bytes[..4].to_vec();
        native.extend(preset.scale().to_le_bytes());
        let mut scaled = FSR_SCALED_LOAD.bytes[..4].to_vec();
        scaled.extend(rel(literal, FSR_SCALED_LOAD.at + 8));
        sites.push((&FSR_NATIVE_LOAD, native));
        sites.push((&FSR_SCALED_LOAD, scaled));
    }
    sites
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
pub unsafe fn apply_upscaler(base: usize, size: usize, preset: Fsr4Preset, upscaler: Upscaler, switching: bool) -> bool {
    let mut sites = fsr4_code(preset);
    if switching || upscaler != Upscaler::Xess {
        sites.extend(fsr4_mask_code());
        sites.push(fsr4_exposure_code());
    }
    for (site, _) in &sites {
        // SAFETY: the caller's promise.
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            tracing::warn!(site = format_args!("{:#x}", site.at), what = site.what, ?found, "upscaler: not applied, the title's bytes there are not the ones expected (another build?)");
            println!("upscaler: not applied: {} at title+{:#x}: {found:?}", site.what, site.at);
            return false;
        }
    }
    for (site, code) in &sites {
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, code) };
        tracing::info!(site = format_args!("{:#x}", site.at), what = site.what, preset = preset.name(), ?done, "upscaler: patched");
        if done != Patched::Done {
            return false;
        }
    }
    RENDER_SCALE.store(preset.scale().to_bits(), std::sync::atomic::Ordering::Relaxed);
    println!("upscaler: {upscaler:?}, {} ({:.3} of the output)", preset.name(), preset.scale());
    true
}

/// Renderer 6 kept whatever the title's own pick says (the ultrawide patch's form of `RENDERER`).
const RENDERER_6: [u8; 8] = [0xb8, 0x06, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90];

/// What a running title is switched to: renderer 7 with FidelityFX at `fsr`, or renderer 6. The renderer comes
/// last, so FidelityFX's code is in place before the title can pick it.
pub(crate) fn live_upscaler_code(fsr: Option<Fsr4Preset>) -> Vec<(&'static Site, Vec<u8>)> {
    let Some(preset) = fsr else { return vec![(&RENDERER, RENDERER_6.to_vec())] };
    let mut sites = fsr4_code(preset);
    if preset == Fsr4Preset::Quality {
        // The title's own 2/3, where another preset may have left its literal.
        sites.push((&FSR_NATIVE_LOAD, FSR_NATIVE_LOAD.bytes[..8].to_vec()));
        sites.push((&FSR_SCALED_LOAD, FSR_SCALED_LOAD.bytes.to_vec()));
    }
    sites.extend(fsr4_mask_code());
    sites.push(fsr4_exposure_code());
    sites.rotate_left(1);
    sites
}

/// Switches the running title's upscaler (see `live_upscaler_code`); the title takes it at its next reset, which
/// re-picks the renderer and rebuilds the upscaler. FidelityFX's sites are rewritten whole only while renderer 6
/// runs, as nothing runs them then; under renderer 7 only their values change.
pub fn apply_live_upscaler(base: usize, fsr: Option<Fsr4Preset>) -> bool {
    // SAFETY: the renderer's immediate lies inside the mapped image.
    let renderer_6_runs = unsafe { *((base + RENDERER.at + 1) as *const u8) } == 6;
    let mut writes = Vec::new();
    for (site, code) in live_upscaler_code(fsr) {
        // SAFETY: the site lies inside the mapped image, which stays mapped for the process.
        let cur = unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, code.len()) };
        let runs = crate::ultrawide::changed_runs(cur, &code);
        let whole = cur == &site.bytes[..code.len()] && (renderer_6_runs || std::ptr::eq(site, &RENDERER));
        if !whole && runs.iter().any(|&(_, len)| len > 8) {
            tracing::warn!(site = format_args!("{:#x}", site.at), what = site.what, "upscaler: live switch would rewrite running code; not applied");
            return false;
        }
        writes.push((site, code, runs));
    }
    for (site, code, runs) in writes {
        for (at, len) in runs {
            // SAFETY: inside the image; code that may run there sees only a value change (see above).
            if unsafe { pengvin_linux::mem::patch(base + site.at + at, len, |b| b.copy_from_slice(&code[at..at + len])) }.is_err() {
                return false;
            }
        }
    }
    RENDER_SCALE.store(fsr.map_or(0, |p| p.scale().to_bits()), std::sync::atomic::Ordering::Relaxed);
    tracing::info!(fsr = fsr.map(Fsr4Preset::name), "upscaler: live switch written");
    true
}

fn rel(to: usize, next: usize) -> [u8; 4] {
    ((to as i64 - next as i64) as i32).to_le_bytes()
}

pub(crate) fn output_code(width: u32, height: u32) -> Vec<u8> {
    let at = OUTPUT.at;
    let mut c = Vec::with_capacity(OUTPUT.bytes.len());
    c.push(0xb8);
    c.extend(width.to_le_bytes());
    c.extend([0x89, 0x86, 0x04, 0x02, 0x00, 0x00]);
    c.push(0xbf);
    c.extend(height.to_le_bytes());
    c.extend([0x89, 0xbe, 0x08, 0x02, 0x00, 0x00]);
    c.extend([0x8b, 0x2d]);
    c.extend(rel(SCREEN_HEIGHT, at + c.len() + 4));
    c.extend([0x89, 0xc1, 0x89, 0xfa]);
    c.push(0xe8);
    c.extend(rel(SET_SCREEN_SIZE, at + c.len() + 4));
    let end = OUTPUT.bytes.len();
    c.extend([0x39, 0xfd, 0x74, (end - (c.len() + 4)) as u8]);
    c.extend([0xb1, 0x01, 0xe8]);
    c.extend(rel(HEIGHT_CHANGED, at + c.len() + 4));
    c.extend([0xeb, (end - (c.len() + 2)) as u8]);
    c.resize(end, 0xcc);
    c
}

pub(crate) fn output_overlay_code(output: Option<(u32, u32)>, ui_size_at: usize) -> Vec<u8> {
    let at = OUTPUT.at;
    let mut c = Vec::with_capacity(OUTPUT.bytes.len());
    c.extend([0x48, 0x8d, 0xbe, 0xe8, 0x01, 0x00, 0x00]);
    c.extend([0xc6, 0x07, 0x01]);
    c.extend([0x48, 0x8b, 0x05]);
    c.extend(rel(ui_size_at, at + c.len() + 4));
    c.extend([0x48, 0x89, 0x47, 0x04]);
    if let Some((width, height)) = output {
        c.push(0xb9);
        c.extend(width.to_le_bytes());
        c.extend([0x89, 0x4f, 0x1c]);
        c.push(0xba);
        c.extend(height.to_le_bytes());
        c.extend([0x89, 0x57, 0x20]);
    } else {
        c.extend([0x8b, 0x4f, 0x1c, 0x8b, 0x57, 0x20]);
        c.resize(c.len() + 10, 0x90);
    }
    c.extend([0x89, 0xd7]);
    c.extend([0x8b, 0x2d]);
    c.extend(rel(SCREEN_HEIGHT, at + c.len() + 4));
    c.push(0xe8);
    c.extend(rel(SET_SCREEN_SIZE, at + c.len() + 4));
    let end = OUTPUT.bytes.len();
    c.extend([0x39, 0xfd, 0x74, (end - (c.len() + 4)) as u8]);
    c.extend([0xb1, 0x01, 0xe8]);
    c.extend(rel(HEIGHT_CHANGED, at + c.len() + 4));
    assert_eq!(c.len(), end);
    c
}

pub(crate) fn own_scale_code(scale: f32) -> Vec<u8> {
    let mut c = OWN_SCALE.bytes[..6].to_vec();
    c.extend(scale.to_le_bytes());
    c
}

/// # Safety
/// The image is mapped.
pub(crate) unsafe fn matches(base: usize, size: usize, site: &Site) -> Patched {
    if site
        .at
        .checked_add(site.bytes.len())
        .is_none_or(|end| end > size)
    {
        return Patched::Failed("outside the image");
    }
    // SAFETY: inside the mapped image (checked above).
    let there =
        unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) };
    if there == site.bytes {
        Patched::Done
    } else {
        Patched::Differs
    }
}

/// # Safety
/// The image stays mapped and no thread runs its code yet.
pub(crate) unsafe fn write(base: usize, size: usize, site: &Site, code: &[u8]) -> Patched {
    use pengvin_linux::mem;
    if code.len() > site.bytes.len() {
        return Patched::Failed("replacement longer than the bytes compared");
    }
    // SAFETY: the caller's promise.
    let found = unsafe { matches(base, size, site) };
    if found != Patched::Done {
        return found;
    }
    let at = base + site.at;
    // SAFETY: inside the image (checked); made writable for this and put back; nothing runs it yet.
    if unsafe { mem::patch(at, code.len(), |bytes| bytes.copy_from_slice(code)) }.is_err() {
        return Patched::Failed("the system would not make it writable");
    }
    Patched::Done
}

/// # Safety
/// As [`apply_asked`]'s.
unsafe fn list_wide(base: usize, size: usize, w: u32, h: u32) -> Option<usize> {
    let copy = crate::near::place_near("the output modes", base + OUTPUT.at, FOUR_K_MODE.bytes)?;
    let mut mode = w.to_le_bytes().to_vec();
    mode.extend(h.to_le_bytes());
    // SAFETY: the caller's promise.
    let done = unsafe { write(base, size, &FOUR_K_MODE, &mode) };
    println!("resolution: {w}x{h} listed in place of {} at title+{:#x}: {done:?}", FOUR_K_MODE.what, FOUR_K_MODE.at);
    if done != Patched::Done {
        tracing::warn!(?done, "resolution: wide output not listed");
        return None;
    }
    tracing::info!(width = w, height = h, "resolution: wide output listed in place of the 4K mode");
    let _ = LISTED_WIDE.set((w, h));
    Some(copy.wrapping_sub(base))
}

/// The output size boot wrote at `OUTPUT`, and its form: with the UI overlay's size address, or plain.
static BOOT_OUTPUT: std::sync::Mutex<Option<((u32, u32), Option<usize>)>> = std::sync::Mutex::new(None);

/// Whether the output boot wrote can move to `w`x`h` while the title runs: no more pixels than boot sized the
/// back-buffer pool for.
pub fn live_output_fits(w: u32, h: u32) -> bool {
    if native_tall((w, h)) {
        return false;
    }
    BOOT_OUTPUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|((bw, bh), _)| u64::from(w) * u64::from(h) <= u64::from(bw) * u64::from(bh))
}

/// Moves the output boot wrote to `w`x`h` while the title runs: the code keeps its layout, so only its size
/// values change (`ultrawide::changed_runs`).
pub fn apply_live_output(base: usize, w: u32, h: u32) -> bool {
    let Some((_, ui)) = *BOOT_OUTPUT.lock().unwrap_or_else(|e| e.into_inner()) else { return false };
    if !live_output_fits(w, h) {
        return false;
    }
    let code = match ui {
        Some(at) => output_overlay_code(Some((w, h)), at),
        None => output_code(w, h),
    };
    // SAFETY: the site lies inside the mapped image, which stays mapped for the process.
    let cur = unsafe { std::slice::from_raw_parts((base + OUTPUT.at) as *const u8, code.len()) }.to_vec();
    let runs = crate::ultrawide::changed_runs(&cur, &code);
    if runs.iter().any(|&(_, len)| len > 8) {
        tracing::warn!(w, h, "resolution: live output would rewrite code; not applied");
        return false;
    }
    for (at, len) in runs {
        // SAFETY: inside the image; only a size value changes, so code running there reads the old or new one.
        if unsafe { pengvin_linux::mem::patch(base + OUTPUT.at + at, len, |b| b.copy_from_slice(&code[at..at + len])) }.is_err() {
            return false;
        }
    }
    tracing::info!(w, h, "resolution: live output");
    true
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
///
/// Returns the output size the patches applied, `Some` only when the output site was written: a
/// refused patch writes no output, so the title keeps its own default. `None` when the caller asked
/// for no output (or only a render scale) or the title's bytes refused it.
pub unsafe fn apply_asked(
    base: usize,
    size: usize,
    output: Option<(u32, u32)>,
) -> Option<(u32, u32)> {
    let mut asked: Vec<(&Site, Vec<u8>, String)> = Vec::new();
    let mut overlay: Option<Option<usize>> = None;
    let separate = crate::settings::settings().separate_ui;
    if let Some((w, h)) = output.or(separate.then_some(FOUR_K)) {
        let requested = output;
        let output = if requested.is_some() { format!("{w}x{h}") } else { "title modes".to_owned() };
        if (w, h) == FOUR_K && !separate {
            asked.push((&OUTPUT, output_code(w, h), output));
            overlay = Some(None);
        } else {
            // SAFETY: the caller keeps the image of `size` bytes at `base` mapped, as `matches` asks.
            let mode = unsafe { matches(base, size, &FOUR_K_MODE) };
            // Every site a wide output needs is compared before any is written, so another build of the title gets none of them rather than a listed mode without its output.
            let differs = [&OUTPUT, &BACK_BUFFER_POOLS, &POOL_CHECK]
                .into_iter()
                // SAFETY: as above, the caller keeps the image mapped.
                .map(|site| (site, unsafe { matches(base, size, site) }))
                .find(|(_, found)| *found != Patched::Done);
            let ui_size_at = match (mode, differs) {
                // SAFETY: `list_wide` asks what this function's caller promises: the image
                // stays mapped and no thread runs its code yet.
                (Patched::Done, None) if wide((w, h)) => unsafe { list_wide(base, size, w, h) },
                (Patched::Done, Some((site, found))) => {
                    tracing::warn!(site = %format!("{:#x}", site.at), what = site.what, ?found, "resolution: separate UI not enabled");
                    println!("resolution: {output} not listed: {} at title+{:#x}: {found:?}", site.what, site.at);
                    None
                }
                (Patched::Done, _) => Some(FOUR_K_MODE.at),
                (_, _) => None,
            };
            if (wide((w, h)) || requested.is_none()) && ui_size_at.is_none() {
                tracing::warn!(output, ?mode, "resolution: wide output left off");
                println!("resolution: {output} left off: the title's 4K mode could not take it ({mode:?})");
            } else if let Some(ui_size_at) = ui_size_at {
                overlay = Some(Some(ui_size_at));
                let bytes = back_buffer_pool(w, h);
                asked.push((&BACK_BUFFER_POOLS, pool_code(back_buffer_pool_s(w, h), bytes), format!("{bytes} bytes")));
                asked.push((&POOL_CHECK, pool_check_code(), output.clone()));
                asked.push((
                    &OUTPUT,
                    output_overlay_code(requested, ui_size_at),
                    format!("{output}, UI overlay 3840x2160"),
                ));
            } else {
                tracing::warn!(site = %format!("{:#x}", FOUR_K_MODE.at), what = FOUR_K_MODE.what, ?mode, "resolution: UI overlay left off");
                println!(
                    "resolution: UI overlay left off, {} at title+{:#x}: {mode:?}",
                    FOUR_K_MODE.what, FOUR_K_MODE.at
                );
                overlay = Some(None);
                asked.push((&OUTPUT, output_code(w, h), output));
            }
        }
    }
    if let Some(s) = asked_render_scale() {
        asked.push((&OWN_SCALE, own_scale_code(s), format!("{s}")));
    }
    let mut applied = None;
    for (site, code, value) in asked {
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, &code) };
        let offset = format!("{:#x}", site.at);
        if done != Patched::Done && [BACK_BUFFER_POOLS.at, POOL_CHECK.at].contains(&site.at) {
            tracing::warn!(?done, offset, "resolution: keeping the title's modes after a refused buffer patch");
            break;
        }
        match done {
            Patched::Done => {
                if site.at == OUTPUT.at {
                    applied = output;
                    if let (Some(size), Some(ui)) = (output, overlay) {
                        *BOOT_OUTPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some((size, ui));
                    }
                }
                tracing::info!(site = %offset, what = site.what, value, "resolution: patched")
            }
            Patched::Differs => {
                tracing::warn!(site = %offset, what = site.what, "resolution: not patched, the title's bytes there are not the ones expected (another build?)")
            }
            Patched::Failed(why) => {
                tracing::warn!(site = %offset, what = site.what, why, "resolution: not patched")
            }
        }
        println!(
            "resolution: {} ({value}) at title+{offset}: {done:?}",
            site.what
        );
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_series_s_back_buffer_pool_never_falls_below_its_stock_size() {
        for (w, h) in [(1280, 720), (1920, 1080), (2560, 1440), (3440, 1440), (5120, 1440)] {
            let pool = back_buffer_pool_s(w, h);
            assert!(pool >= 0x520_0000, "{w}x{h}: {pool:#x}");
            assert_eq!(pool % 0x10000, 0, "{w}x{h}: {pool:#x}");
        }
    }

    #[test]
    fn a_live_upscaler_switch_between_fidelityfx_presets_changes_only_values() {
        use Fsr4Preset as P;
        let presets = [P::NativeAA, P::UltraQuality, P::Quality, P::Balanced, P::Performance, P::UltraPerformance];
        let code = |fsr| live_upscaler_code(fsr).into_iter().map(|(site, code)| (site.at, code)).collect::<std::collections::BTreeMap<_, _>>();
        for from in presets {
            for to in presets {
                let (old, new) = (code(Some(from)), code(Some(to)));
                assert_eq!(old.keys().collect::<Vec<_>>(), new.keys().collect::<Vec<_>>(), "{from:?} -> {to:?}");
                for (at, bytes) in &new {
                    let runs = crate::ultrawide::changed_runs(&old[at], bytes);
                    assert!(runs.iter().all(|&(_, len)| len <= 8), "{from:?} -> {to:?} at {at:#x}: {runs:?}");
                }
            }
            let sites = live_upscaler_code(Some(from));
            assert_eq!(sites.last().map(|(site, _)| site.at), Some(RENDERER.at), "the renderer is written last");
            let off = live_upscaler_code(None);
            assert_eq!(crate::ultrawide::changed_runs(&off[0].1, &sites.last().unwrap().1), vec![(1, 1)], "6 and 7 differ in the renderer only");
        }
    }

    #[test]
    fn fidelityfx_size_stub_matches_live_resizing_across_preset_changes() {
        use pengvin_linux::mem::{Access, Mapping};

        // Supply the saved registers and stack space consumed by FSR_SIZE's epilogue.
        let mut code = vec![0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28];
        code.extend(render_size_stub(&FSR_SIZE, EVEN));
        let mut page = Mapping::anonymous(code.len(), Access::ReadWrite).unwrap();
        page.as_mut_slice().unwrap()[..code.len()].copy_from_slice(&code);
        page.protect(0..code.len(), Access::ReadExecute).unwrap();
        // SAFETY: SysV passes the outputs in rdi/rsi and the floats in xmm0..2,
        // as at the patch site. The mapping stays executable through the calls.
        let run: extern "C" fn(&mut u32, &mut u32, f32, f32, f32) =
            unsafe { std::mem::transmute(page.addr()) };
        for output in [FOUR_K, (1920, 1080), (2560, 1440)] {
            for preset in Fsr4Preset::ALL {
                let scale = preset.scale();
                let (mut w, mut h) = (0, 0);
                run(&mut w, &mut h, scale, output.0 as f32 * scale, output.1 as f32);
                assert_eq!((w, h), fidelityfx_render_size(output, scale), "{output:?} {preset:?}");
            }
        }
    }

    #[test]
    fn render_height_trims_only_a_single_row_at_half_resolution() {
        let scale = Fsr4Preset::UltraQuality.scale();
        assert_eq!(render_size((3440, 1440), scale), (2640, 1104));
        assert_eq!(render_size((2560, 1440), scale), (1968, 1104));
        for height in 1088..1120 {
            let even = height & !1;
            let expected = match even {
                1090 => 1088,
                1106 => 1104,
                _ => even,
            };
            assert_eq!(render_size((1920, height), 1.0).1, expected);
        }
    }

    #[test]
    fn a_site_is_written_only_over_its_bytes() {
        let site = Site {
            at: 0x100,
            what: "test",
            bytes: OWN_SCALE.bytes,
        };
        let mut image = vec![0u8; 0x1000];
        image[0x100..0x100 + site.bytes.len()].copy_from_slice(site.bytes);
        let place = pengvin_linux::mem::code(&image).unwrap().as_ptr();
        // SAFETY: the page is ours; nothing else uses it.
        unsafe {
            assert_eq!(
                write(place as usize, 0x1000, &site, &own_scale_code(0.5)),
                Patched::Done
            );
            assert_eq!(
                std::slice::from_raw_parts(place.add(0x106), 4),
                0.5f32.to_le_bytes()
            );
            assert_eq!(
                write(place as usize, 0x1000, &site, &own_scale_code(0.75)),
                Patched::Differs
            );
            assert_eq!(
                std::slice::from_raw_parts(place.add(0x106), 4),
                0.5f32.to_le_bytes()
            );
            let far = Site {
                at: 0xffa,
                what: "test",
                bytes: OWN_SCALE.bytes,
            };
            assert!(matches!(
                write(place as usize, 0x1000, &far, &own_scale_code(0.5)),
                Patched::Failed(_)
            ));
            // A refused output patch (the wide sites here are out of the image) applies nothing, so
            // the caller reports the title's own default instead of the requested size.
            assert_eq!(apply_asked(place as usize, 0x1000, Some((3440, 1440))), None);
        }
    }
}
