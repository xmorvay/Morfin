//! `MORFIN_MIP_BIAS`: an opt-in texture LOD bias added to the samplers the title
//! makes (`CreateSampler` and `CreateSamplerX`), off by default. Unset or
//! empty: no extra offset. For D3D12 console samplers the default is the
//! world texture rule below. Set MORFIN_MIP_BIAS=0 for the title's own bias.
//!
//! - `auto`: NVIDIA's advice for DLSS (Programming Guide 3.5, `DlssMipLevelBias
//!   = NativeBias + log2(render width / display width) - 1.0`): the title's
//!   bias plus `log2(ratio) - 1`, only while an upscaler (DLSS/FSR) is active
//!   (else nothing). At 720 to 1080, 1440, 2160: -1.585, -2.0, -2.585.
//! - `auto-soft`: `log2(ratio)` only (the guide's bound when `auto` flickers;
//!   Intel's XeSS / AMD FSR formula): -0.585, -1.0, -1.585.
//! - a number (`-1.5`, `0.5`): that offset.
//!
//! The offset is added to the title's incoming `desc.MipLODBias` (so it stacks
//! on top of any in-game `manual_mip_bias` or title upscaler bias already
//! written into the descriptor) and the sum is clamped to the D3D12 range.
//! Kept as the title made them: comparison samplers, minimum and maximum
//! reduction samplers, samplers whose LOD range is flat (no mip filter, or
//! `min_lod >= max_lod`), and point samplers (point minification and
//! magnification, not anisotropic).
//!
//! Timing: `auto` and `auto-soft` read the active render/display ratio at the
//! moment `host::make` builds the sampler (`dlss::resetting` / `dlss::dispatch`
//! populate the ratio). Samplers created before the first upscaler reset or
//! dispatch receive offset `0.0` until recreated; static samplers in root
//! signatures are not touched. One INFO line logs the mode; once, after 30 s
//! or 256 samplers, a second logs the histogram of incoming title biases and
//! changed/kept counts, after which the enabled path is lock-free.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

/// The environment variable name.
pub(crate) const SWITCH: &str = "MORFIN_MIP_BIAS";

/// Samplers seen after which the summary is logged (or [`SUMMARY_AFTER`]).
const SUMMARY_SAMPLERS: u64 = 256;
const SUMMARY_AFTER: Duration = Duration::from_secs(30);
/// The most an offset can be (the D3D12 range's size).
const MAX_OFFSET: f32 = 16.0;

/// The scene's width over the display's width while DLSS/FSR is active, as f32
/// bits (`0`: upscaler off or unknown). Updated by `crate::dlss` via [`set_scale`].
static RENDER_RATIO: AtomicU32 = AtomicU32::new(0);
/// Set once the one-time histogram summary has been logged so steady-state
/// sampler creation never touches the stats mutex.
static SUMMARISED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Mode {
    Off,
    Auto,
    AutoSoft,
    Offset(f32),
}

/// The mode a value names; anything unreadable is off.
pub(crate) fn parse(value: &str) -> Mode {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        return Mode::Auto;
    }
    if value.eq_ignore_ascii_case("auto-soft") {
        return Mode::AutoSoft;
    }
    match value.parse::<f32>() {
        Ok(v) if v.is_finite() => Mode::Offset(v.clamp(-MAX_OFFSET, MAX_OFFSET)),
        _ => Mode::Off,
    }
}

/// The mode configured by `MORFIN_MIP_BIAS` at startup.
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| std::env::var(SWITCH).map_or(Mode::Off, |v| parse(&v)))
}

/// Updates the render-to-display width ratio used by `MORFIN_MIP_BIAS=auto`
/// and `auto-soft`. Pass `Some(render_width / display_width)` while an
/// upscaler is active, or `None` when off.
pub(crate) fn set_scale(ratio: Option<f32>) {
    let bits = ratio.filter(|r| r.is_finite() && *r > 0.0).map_or(0, f32::to_bits);
    RENDER_RATIO.store(bits, Relaxed);
}

pub(crate) fn render_ratio() -> Option<f32> {
    let bits = RENDER_RATIO.load(Relaxed);
    (bits != 0).then(|| f32::from_bits(bits))
}

fn describe(mode: Mode) -> String {
    match mode {
        Mode::Off => "off, the title's own bias".into(),
        Mode::Auto => "auto, log2(render/display) - 1 with upscaler on, else 0".into(),
        Mode::AutoSoft => "auto-soft, log2(render/display) with upscaler on, else 0".into(),
        Mode::Offset(v) => format!("offset {v:+.3}"),
    }
}

/// The offset to add for `mode`, given the scene's width over the display's
/// (`None`: upscaler off). Always finite.
pub(crate) fn offset(mode: Mode, ratio: Option<f32>) -> f32 {
    let log = |ratio: Option<f32>| ratio.filter(|r| r.is_finite() && *r > 0.0).map(f32::log2);
    let v = match mode {
        Mode::Off => 0.0,
        Mode::Auto => log(ratio).map_or(0.0, |l| l - 1.0),
        Mode::AutoSoft => log(ratio).unwrap_or(0.0),
        Mode::Offset(v) => v,
    };
    if v.is_finite() {
        v.clamp(-MAX_OFFSET, MAX_OFFSET)
    } else {
        0.0
    }
}

/// What became of one sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Changed,
    /// The offset was 0 or the sum clamped back to the same bias.
    Same,
    Comparison,
    Reduction,
    FlatLod,
    Point,
}

/// `desc` with `offset` added to its bias, or as it was when it is one of the
/// kinds kept.
fn apply(mut desc: D3D12_SAMPLER_DESC, offset: f32) -> (D3D12_SAMPLER_DESC, Verdict) {
    let filter = desc.Filter.0;
    let reduction = (filter >> 7) & 3;
    // D3D12 selects comparison sampling through Filter. Ordinary filters can carry
    // an unused ComparisonFunc, including ALWAYS from CreateSamplerX.
    let verdict = if reduction == 1 {
        Verdict::Comparison
    } else if reduction != 0 {
        Verdict::Reduction
    } else if desc.MinLOD >= desc.MaxLOD {
        Verdict::FlatLod
    } else if filter & 0x40 == 0 && filter & 0x14 == 0 {
        Verdict::Point
    } else if offset == 0.0 {
        Verdict::Same
    } else {
        let bias = if desc.MipLODBias.is_nan() { 0.0 } else { desc.MipLODBias };
        let new = (bias + offset).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
        if new == desc.MipLODBias {
            Verdict::Same
        } else {
            desc.MipLODBias = new;
            Verdict::Changed
        }
    };
    (desc, verdict)
}

/// Bucket edges of the title's own biases (upper bounds, the last open).
const EDGES: [f32; 6] = [-1.0, -0.5, -0.01, 0.01, 0.5, 1.0];
const LABELS: [&str; 7] = ["<-1", "-1..-0.5", "-0.5..0", "0", "0..0.5", "0.5..1", ">1"];

#[derive(Default)]
struct Stats {
    first: Option<Instant>,
    announced: bool,
    summarised: bool,
    total: u64,
    buckets: [u64; 7],
    changed: u64,
    same: u64,
    kept: [u64; 4],
}

impl Stats {
    fn add(&mut self, own: f32, verdict: Verdict) {
        self.total += 1;
        let own = if own.is_nan() { 0.0 } else { own };
        self.buckets[EDGES.iter().position(|&e| own < e).unwrap_or(EDGES.len())] += 1;
        match verdict {
            Verdict::Changed => self.changed += 1,
            Verdict::Same => self.same += 1,
            Verdict::Comparison => self.kept[0] += 1,
            Verdict::Reduction => self.kept[1] += 1,
            Verdict::FlatLod => self.kept[2] += 1,
            Verdict::Point => self.kept[3] += 1,
        }
    }

    fn summary(&self) -> String {
        let hist = LABELS
            .iter()
            .zip(self.buckets)
            .map(|(l, n)| format!("{l}: {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "MORFIN_MIP_BIAS: {} samplers; the title's own biases {hist}; changed {}, unchanged by the sum {}, kept: comparison {}, min/max {}, flat LOD range {}, point {}",
            self.total, self.changed, self.same, self.kept[0], self.kept[1], self.kept[2], self.kept[3]
        )
    }
}

fn stats() -> &'static Mutex<Stats> {
    static STATS: OnceLock<Mutex<Stats>> = OnceLock::new();
    STATS.get_or_init(Mutex::default)
}

/// Reuse the PengVIn world texture rule. Its input is the primary bias.
/// Console samplers may also carry a negative upscaling correction in
/// word 12. Adding the scale to that correction again causes shimmer.
fn world_sampler(
    mut desc: D3D12_SAMPLER_DESC,
    words: &[u32; 27],
    scale: Option<f32>,
) -> D3D12_SAMPLER_DESC {
    let Some(ratio) = scale.filter(|r| *r > 0.0 && *r < 1.0) else { return desc };
    if desc.Filter != D3D12_FILTER_ANISOTROPIC || desc.MinLOD >= desc.MaxLOD
        || words[2] < 2 || words[3] < 2
    {
        return desc;
    }
    let primary = f32::from_bits(words[11]);
    if !primary.is_finite() {
        return desc;
    }
    let bias = morfin_vk::vk::world_mip_bias(primary, words[2], words[3], Some(ratio));
    desc.MipLODBias = bias.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    desc
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Policy {
    Title,
    World,
    NativeProbe,
}

fn policy(overridden: bool, world: Option<&str>, compose: bool) -> Policy {
    match (overridden, world, compose) {
        (false, Some("native"), _) => Policy::NativeProbe,
        (false, None, false) => Policy::World,
        _ => Policy::Title,
    }
}

pub(crate) fn adjust_console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    let desc = crate::sampler::console(words);
    static POLICY: OnceLock<Policy> = OnceLock::new();
    let selected = *POLICY.get_or_init(|| policy(
        std::env::var_os(SWITCH).is_some(),
        std::env::var("MORFIN_VK_WORLD").ok().as_deref(),
        std::env::var("MORFIN_VK_COMPOSE").as_deref() == Ok("1"),
    ));
    let scale = render_ratio();
    let out = match selected {
        Policy::Title => return adjust(desc),
        Policy::World => world_sampler(desc, words, scale),
        Policy::NativeProbe => {
            let bias = morfin_vk::vk::world_mip_bias(desc.MipLODBias, words[2], words[3], scale);
            D3D12_SAMPLER_DESC {
                MipLODBias: bias.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX),
                ..desc
            }
        }
    };
    if out.MipLODBias != desc.MipLODBias {
        static LOG: std::sync::Once = std::sync::Once::new();
        LOG.call_once(|| tracing::info!(?scale, ?selected, old = desc.MipLODBias,
            bias = out.MipLODBias, anisotropy = out.MaxAnisotropy, "Morfin: PengVIn world mip selection"));
    }
    out
}

/// The sampler the title made, with the switch's offset on its bias. Off (the
/// default): `desc` as it came, at the cost of one `OnceLock` read.
pub(crate) fn adjust(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    let mode = mode();
    if mode == Mode::Off {
        return desc;
    }
    let ratio = render_ratio();
    let (out, verdict) = apply(desc, offset(mode, ratio));
    if SUMMARISED.load(Relaxed) {
        return out;
    }
    let mut stats = stats().lock().unwrap_or_else(|e| e.into_inner());
    let first = *stats.first.get_or_insert_with(Instant::now);
    if !stats.announced {
        stats.announced = true;
        tracing::info!(
            "MORFIN_MIP_BIAS: {}; offset now {:+.3} (render/display {})",
            describe(mode),
            offset(mode, ratio),
            ratio.map_or("n/a, upscaler off".to_string(), |r| format!("{r:.3}"))
        );
    }
    stats.add(desc.MipLODBias, verdict);
    if !stats.summarised && (stats.total >= SUMMARY_SAMPLERS || first.elapsed() >= SUMMARY_AFTER) {
        stats.summarised = true;
        SUMMARISED.store(true, Relaxed);
        tracing::info!("{}", stats.summary());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(words: impl FnOnce(&mut [u32; 27])) -> D3D12_SAMPLER_DESC {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear
        w[2] = 1;
        w[3] = 2; // linear mips
        w[10] = 1000.0f32.to_bits();
        words(&mut w);
        crate::sampler::console(&w)
    }

    fn world_words() -> [u32; 27] {
        let mut w = [0; 27];
        w[1..=3].copy_from_slice(&[3, 3, 2]);
        w[10] = 12.0f32.to_bits();
        w[11] = 0.25f32.to_bits();
        w[12] = (-1.5f32).to_bits();
        w[13] = 4;
        w
    }

    #[test]
    fn world_bias_uses_primary_once_at_every_scale() {
        let mut w = world_words();
        for ratio in [0.5, 2.0 / 3.0, 0.77] {
            for secondary in [0.0f32, -1.0, -1.5] {
                w[12] = secondary.to_bits();
                let raw = crate::sampler::console(&w);
                let out = world_sampler(raw, &w, Some(ratio));
                assert_eq!(out.MipLODBias, 0.25 + ratio.log2());
                assert_eq!(out.MaxAnisotropy, raw.MaxAnisotropy);
            }
        }
        w[11] = (-15.9f32).to_bits();
        assert_eq!(world_sampler(crate::sampler::console(&w), &w, Some(0.5)).MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
    }

    #[test]
    fn keep_shadows_point_reduction_flat_lod_and_native_resolution() {
        for (i, value) in [(16, 4), (5, 1), (5, 2), (2, 1), (3, 1), (10, 0), (11, f32::NAN.to_bits())] {
            let mut w = world_words();
            w[i] = value;
            let raw = crate::sampler::console(&w);
            assert_eq!(world_sampler(raw, &w, Some(0.5)).MipLODBias, raw.MipLODBias);
        }
        let w = world_words();
        let raw = crate::sampler::console(&w);
        for scale in [None, Some(1.0), Some(1.5), Some(f32::NAN), Some(0.0)] {
            assert_eq!(world_sampler(raw, &w, scale).MipLODBias, raw.MipLODBias);
        }
    }

    #[test]
    fn manual_bias_and_vulkan_experiments_keep_their_own_policy() {
        assert_eq!(policy(false, None, false), Policy::World);
        assert_eq!(policy(true, None, false), Policy::Title);
        assert_eq!(policy(false, None, true), Policy::Title);
        assert_eq!(policy(false, Some("frame"), false), Policy::Title);
        assert_eq!(policy(false, Some("native"), true), Policy::NativeProbe);
        assert_eq!(policy(true, Some("native"), true), Policy::Title);
    }

    #[test]
    fn the_switch_parses() {
        assert_eq!(parse(""), Mode::Off);
        assert_eq!(parse("nonsense"), Mode::Off);
        assert_eq!(parse("NaN"), Mode::Off);
        assert_eq!(parse("inf"), Mode::Off);
        assert_eq!(parse(" auto "), Mode::Auto);
        assert_eq!(parse("AUTO-SOFT"), Mode::AutoSoft);
        assert_eq!(parse("-1.5"), Mode::Offset(-1.5));
        assert_eq!(parse("0.5"), Mode::Offset(0.5));
        assert_eq!(parse("-99"), Mode::Offset(-MAX_OFFSET));
    }

    #[test]
    fn the_offsets_follow_the_guide() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        let r = |render: f32, display: f32| Some(render / display);
        assert!(close(offset(Mode::Auto, r(720.0, 1080.0)), -1.585));
        assert!(close(offset(Mode::Auto, r(720.0, 1440.0)), -2.0));
        assert!(close(offset(Mode::Auto, r(720.0, 2160.0)), -2.585));
        assert!(close(offset(Mode::AutoSoft, r(720.0, 1080.0)), -0.585));
        assert!(close(offset(Mode::AutoSoft, r(720.0, 1440.0)), -1.0));
        assert!(close(offset(Mode::AutoSoft, r(720.0, 2160.0)), -1.585));
        // Without upscaler, or an unusable ratio: nothing.
        for ratio in [None, Some(0.0), Some(-1.0), Some(f32::NAN), Some(f32::INFINITY)] {
            assert_eq!(offset(Mode::Auto, ratio), 0.0, "{ratio:?}");
            assert_eq!(offset(Mode::AutoSoft, ratio), 0.0, "{ratio:?}");
        }
        assert_eq!(offset(Mode::Offset(0.5), None), 0.5);
        assert_eq!(offset(Mode::Offset(f32::NAN), None), 0.0);
        assert_eq!(offset(Mode::Off, r(720.0, 1080.0)), 0.0);
    }

    #[test]
    fn the_offset_adds_to_the_titles_bias_and_clamps() {
        let own = desc(|w| w[11] = (-0.5f32).to_bits());
        let (d, v) = apply(own, -1.5);
        assert_eq!((d.MipLODBias, v), (-2.0, Verdict::Changed));
        // Everything else is as it was.
        let mut back = d;
        back.MipLODBias = own.MipLODBias;
        assert_eq!(format!("{back:?}"), format!("{own:?}"));
        let (d, _) = apply(own, -100.0);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
        let (d, _) = apply(own, 100.0);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        let (d, v) = apply(own, 0.0);
        assert_eq!((d.MipLODBias, v), (-0.5, Verdict::Same));
        // A bias already at the end the offset pushes towards stays.
        let at_min = desc(|w| w[11] = (-16.0f32).to_bits());
        assert_eq!(apply(at_min, -1.0).1, Verdict::Same);
    }

    #[test]
    fn normal_filters_ignore_unused_comparison_functions() {
        // CreateSamplerX maps ALWAYS to an ordinary filter. CreateSampler
        // can also carry an unused comparison function on a plain filter.
        for (min, mag) in [(1, 1), (3, 3)] {
            let plain = desc(|w| (w[1], w[2], w[16]) = (mag, min, 8));
            assert_eq!(plain.ComparisonFunc, D3D12_COMPARISON_FUNC_ALWAYS);
            for func in 1..=8 {
                let mut input = plain;
                input.ComparisonFunc = D3D12_COMPARISON_FUNC(func);
                for bias in [-0.5, 0.5] {
                    let (out, verdict) = apply(input, bias);
                    assert_eq!(verdict, Verdict::Changed);
                    assert_eq!(
                        out,
                        D3D12_SAMPLER_DESC {
                            MipLODBias: bias,
                            ..input
                        }
                    );
                }
                assert_eq!(apply(input, 0.0).0, input);
            }
        }
    }

    #[test]
    fn comparison_and_reduction_filters_always_keep_their_bias() {
        for mode in 0..=2 {
            let mut input = desc(|w| (w[5], w[11], w[16]) = (mode, 0.25f32.to_bits(), 4));
            let expected = if mode == 0 {
                Verdict::Comparison
            } else {
                Verdict::Reduction
            };
            for func in 1..=8 {
                input.ComparisonFunc = D3D12_COMPARISON_FUNC(func);
                assert_eq!(apply(input, -1.0), (input, expected));
            }
        }
    }

    #[test]
    fn the_kinds_kept_keep_the_titles_bias() {
        let bias = 0.25f32.to_bits();
        let kept = |d: D3D12_SAMPLER_DESC, why: Verdict| {
            let (out, v) = apply(d, -2.0);
            assert_eq!(v, why);
            assert_eq!(out.MipLODBias, 0.25);
        };
        kept(desc(|w| (w[11], w[16]) = (bias, 4)), Verdict::Comparison);
        kept(desc(|w| (w[11], w[5]) = (bias, 1)), Verdict::Reduction);
        kept(desc(|w| (w[11], w[5]) = (bias, 2)), Verdict::Reduction);
        kept(desc(|w| (w[11], w[3]) = (bias, 0)), Verdict::FlatLod);
        kept(desc(|w| (w[11], w[9], w[10]) = (bias, 3.0f32.to_bits(), 3.0f32.to_bits())), Verdict::FlatLod);
        kept(desc(|w| (w[11], w[1], w[2]) = (bias, 0, 0)), Verdict::Point);
        // Point magnification alone, or anisotropic, are biased.
        assert_eq!(apply(desc(|w| (w[11], w[1], w[2]) = (bias, 0, 1)), -2.0).1, Verdict::Changed);
        assert_eq!(apply(desc(|w| (w[11], w[1], w[2], w[13]) = (bias, 3, 3, 8)), -2.0).1, Verdict::Changed);
    }

    /// Off (the default) hands the description back as it came.
    #[test]
    fn unset_leaves_the_descriptor_alone() {
        if mode() != Mode::Off {
            return; // the environment sets it
        }
        for d in [
            desc(|w| w[11] = (-0.75f32).to_bits()),
            desc(|w| w[16] = 4),
            desc(|w| w[3] = 0),
        ] {
            assert_eq!(format!("{:?}", adjust(d)), format!("{d:?}"));
        }
        assert_eq!(stats().lock().unwrap_or_else(|e| e.into_inner()).total, 0);
    }

    #[test]
    fn the_histogram_buckets_the_titles_biases() {
        let mut s = Stats::default();
        for (own, v) in [
            (-2.0, Verdict::Changed),
            (-1.0, Verdict::Changed),
            (0.0, Verdict::Same),
            (0.0, Verdict::Point),
            (0.4, Verdict::Comparison),
            (7.0, Verdict::Reduction),
            (f32::NAN, Verdict::FlatLod),
        ] {
            s.add(own, v);
        }
        assert_eq!(s.buckets, [1, 1, 0, 3, 1, 0, 1]);
        assert_eq!((s.total, s.changed, s.same, s.kept), (7, 2, 1, [1, 1, 1, 1]));
        assert!(s.summary().contains("7 samplers"));
    }

    #[test]
    fn set_scale_updates_and_clears_render_ratio() {
        set_scale(Some(0.6667));
        assert_eq!(render_ratio(), Some(0.6667));
        set_scale(Some(0.0));
        assert_eq!(render_ratio(), None);
        set_scale(Some(-0.5));
        assert_eq!(render_ratio(), None);
        set_scale(Some(f32::NAN));
        assert_eq!(render_ratio(), None);
        set_scale(Some(0.5));
        assert_eq!(render_ratio(), Some(0.5));
        set_scale(None);
        assert_eq!(render_ratio(), None);
    }
}
