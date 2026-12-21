//! The display's luminance, as the title is told it and as the swapchain's HDR metadata says it.
//!
//! HDR10 passes through: the title's PQ picture reaches the compositor as the title encoded it, so the title's own
//! settings decide how bright it is. What PengVIn owes the title is the truth about the display, which the
//! compositor gives (`wp_color_manager_v1`); `display.hdr_peak` overrides the peak where the display reports none
//! or a wrong one.

use std::sync::OnceLock;

use pengvin_win32::wayland::Luminance;

/// BT.2408's reference white: what PengVIn's own menus and HUD are drawn at when nothing says otherwise.
pub const REFERENCE_WHITE_NITS: f32 = 203.0;
const MIN_LUMINANCE_NITS: f32 = 0.01;
const PEAK_NITS: f32 = 1000.0;
const FULL_FRAME_NITS: f32 = 250.0;
const PQ_MAX_NITS: f32 = 10000.0;

/// Where a value came from, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Display,
    Config,
    Default,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrSettings {
    pub min: f32,
    pub peak: f32,
    pub full_frame: f32,
    /// PengVIn's own menus and HUD over an HDR10 picture.
    pub ui_white: f32,
    pub peak_from: Source,
}

impl Default for HdrSettings {
    fn default() -> Self {
        resolve(None, None, None)
    }
}

pengvin_core::bounded!(
    pub struct PeakNits(f32) = PEAK_NITS,
    nits if (100.0..=PQ_MAX_NITS).contains(&nits),
    "nits from 100 to 10000"
);

pengvin_core::bounded!(
    pub struct WhiteNits(f32) = REFERENCE_WHITE_NITS,
    nits if (80.0..=1000.0).contains(&nits),
    "nits from 80 to 1000"
);

static SETTINGS: OnceLock<HdrSettings> = OnceLock::new();

/// Asks the compositor once, the first time HDR needs it, when HDR is on.
pub fn settings() -> &'static HdrSettings {
    SETTINGS.get_or_init(|| {
        let hdr = &crate::settings::settings().hdr;
        // With HDR off nothing is shown in HDR10, so the compositor is not asked (tools and tests run so).
        let asked = if hdr.on { pengvin_win32::window::display_luminances() } else { Err("HDR is off".into()) };
        let (detected, output) = match asked.as_deref().map(|outputs| (outputs, shown(outputs))) {
            Ok((_, Some((luminance, output)))) => (Some(*luminance), Some(output.clone())),
            Ok((outputs, None)) => {
                tracing::warn!(
                    ?outputs,
                    "HDR: the window is on no output yet and the ones it may open on are no one HDR display beside \
                     outputs known to be SDR; none is used (display.monitor with display.fullscreen names the output)"
                );
                (None, None)
            }
            Err(reason) => {
                tracing::info!(%reason, "HDR: the display's luminance is unknown");
                (None, None)
            }
        };
        if detected.as_ref().is_some_and(|l| peak_of(l).is_none()) {
            tracing::warn!(
                ?output,
                ?detected,
                "HDR: the output describes itself as SDR (is HDR on in the desktop's display settings?); its values are not used"
            );
        }
        let resolved = resolve(
            detected.as_ref(),
            hdr.peak.map(PeakNits::get),
            hdr.ui_white.map(WhiteNits::get),
        );
        tracing::info!(
            ?output,
            ?detected,
            peak_nits = resolved.peak,
            peak_from = ?resolved.peak_from,
            min_nits = resolved.min,
            full_frame_nits = resolved.full_frame,
            ui_white_nits = resolved.ui_white,
            "HDR: display luminance"
        );
        if let (Some(set), Some(shown)) = (hdr.peak, detected.as_ref().and_then(peak_of))
            && (set.get() - shown).abs() >= 1.0
        {
            tracing::warn!(
                display_hdr_peak = set.get(),
                display_reports = shown,
                "HDR: display.hdr_peak overrides the peak the display reports"
            );
        }
        resolved
    })
}

/// The output whose description is the display's, of the outputs the title's window may be shown on. The only one;
/// or, the window being on none yet, the one HDR display among them: on an SDR output the compositor maps the
/// picture down whatever the title was told, so only an HDR one has values to be right about. HDR displays that
/// differ leave it unknown: the title is told once, and a 400-nit panel's values would cap what it shows on a
/// 1400-nit one. So does an output that sends no luminance, which may be another HDR display as well as an SDR one.
fn shown(outputs: &[(Luminance, String)]) -> Option<&(Luminance, String)> {
    if let [only] = outputs {
        return Some(only);
    }
    let mut hdr = outputs.iter().filter(|(l, _)| peak_of(l).is_some());
    let first = hdr.next()?;
    (outputs.iter().all(|(l, _)| sends_luminance(l)) && hdr.all(|(l, _)| l == &first.0)).then_some(first)
}

/// Whether a description says how bright its output is. A parametric one must send `luminances` and
/// `target_luminance`; one that holds only an ICC profile sends neither, so it is not known to be SDR.
fn sends_luminance(l: &Luminance) -> bool {
    l.max.is_some() || l.target_max.is_some() || l.max_cll.is_some()
}

/// wp_color_manager_v1.transfer_function: BT.1886, whose reference white where the description sends none is
/// BT.2035's 100 nits (any other SDR one has sRGB's 80), and the two HDR ones.
const TF_BT1886: u32 = 1;
const TF_ST2084_PQ: u32 = 11;
const TF_HLG: u32 = 13;

/// The display's peak: the top of the description's target range (`target_luminance`, the display's own volume),
/// else its max CLL, which color-management-v1 defines for content but a compositor may fill from the display. A
/// value no HDR display has (under 100) is none.
///
/// Nor is the top of an SDR description, which 100 nits can be (BT.1886's default). A description is an HDR
/// display's where its transfer function is PQ or HLG, or where its top stands above its reference white: KWin
/// describes an HDR output with gamma 2.2, its peak at 1400 over a white at 360, while an SDR description tops out
/// at its white (BT.1886: 100 over 100; sRGB: 80 over 80).
fn peak_of(l: &Luminance) -> Option<f32> {
    let usable = |nits: &f32| (100.0..=PQ_MAX_NITS).contains(nits);
    let top = l.target_max.filter(usable).or(l.max_cll.filter(usable))?;
    let white = || {
        let default = if l.transfer == Some(TF_BT1886) { 100.0 } else { 80.0 };
        l.reference.filter(|&nits| nits > 0.0).unwrap_or(default)
    };
    (matches!(l.transfer, Some(TF_ST2084_PQ | TF_HLG)) || top > white()).then_some(top)
}

/// An SDR description (no peak above its reference white: a desktop without HDR on, or a compositor's default) says
/// nothing about what the display does in HDR, so none of its values are taken.
fn resolve(detected: Option<&Luminance>, peak: Option<f32>, ui_white: Option<f32>) -> HdrSettings {
    let detected = detected.filter(|l| peak_of(l).is_some());
    let (peak, peak_from) = match (peak, detected.and_then(peak_of)) {
        (Some(set), _) => (set, Source::Config),
        (None, Some(shown)) => (shown, Source::Display),
        (None, None) => (PEAK_NITS, Source::Default),
    };
    let min = detected
        .and_then(|l| l.target_min.or(l.min))
        .filter(|&nits| nits < peak)
        .unwrap_or(MIN_LUMINANCE_NITS);
    // `target_max_fall` is the protocol's only frame-average figure. The protocol defines it for content; on an
    // output's description the only content it can describe is what the display shows, so it is taken as the
    // full-frame luminance the title is told. Unsent, the old 250 nits stand.
    let full_frame = detected
        .and_then(|l| l.max_fall)
        .unwrap_or(FULL_FRAME_NITS)
        .min(peak);
    let ui_white = ui_white
        .or_else(|| detected.and_then(|l| l.reference).filter(|nits| (80.0..=1000.0).contains(nits)))
        .unwrap_or(REFERENCE_WHITE_NITS)
        .min(peak);
    HdrSettings { min, peak, full_frame, ui_white, peak_from }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kde() -> Luminance {
        Luminance {
            min: Some(0.005),
            max: Some(203.0),
            reference: Some(250.0),
            target_min: Some(0.005),
            target_max: Some(800.0),
            max_cll: Some(800.0),
            max_fall: Some(400.0),
            transfer: None,
        }
    }

    /// KWin's answer for a surface on no output: gamma 2.2 at 80 nits.
    fn unplaced() -> Luminance {
        Luminance {
            min: Some(0.2),
            max: Some(80.0),
            reference: Some(80.0),
            target_min: Some(0.2),
            target_max: Some(80.0),
            max_cll: Some(80.0),
            max_fall: Some(80.0),
            transfer: Some(2),
        }
    }

    /// KWin's answer for an SDR output at the desktop's brightness: gamma 2.2 at 200 nits, in a peak's range.
    fn sdr_output() -> Luminance {
        Luminance {
            min: Some(0.01),
            max: Some(200.0),
            reference: Some(200.0),
            target_min: Some(0.01),
            target_max: Some(200.0),
            max_cll: Some(200.0),
            max_fall: Some(200.0),
            transfer: Some(2),
        }
    }

    /// KWin's answer for an HDR output: an SDR transfer function, the peak above the white.
    fn hdr_output() -> Luminance {
        Luminance {
            min: Some(0.0),
            max: Some(1400.0),
            reference: Some(360.0),
            target_min: Some(0.005),
            target_max: Some(1400.0),
            max_cll: Some(1400.0),
            max_fall: Some(972.0),
            transfer: Some(2),
        }
    }

    #[test]
    fn of_several_possible_outputs_only_one_hdr_display_is_taken_for_the_windows() {
        let dim = Luminance { target_max: Some(400.0), max_cll: Some(400.0), max_fall: Some(300.0), ..hdr_output() };
        let named = |outputs: &[Luminance]| -> Vec<(Luminance, String)> {
            outputs.iter().enumerate().map(|(at, &l)| (l, format!("output {at}"))).collect()
        };
        let cases = [
            ("the only output, even an SDR one", named(&[sdr_output()]), Some(0)),
            ("the one HDR display among SDR outputs", named(&[sdr_output(), hdr_output(), sdr_output()]), Some(1)),
            ("two HDR displays alike", named(&[hdr_output(), sdr_output(), hdr_output()]), Some(0)),
            ("a 400-nit panel before a brighter one", named(&[dim, hdr_output()]), None),
            ("several outputs and none HDR", named(&[sdr_output(), sdr_output()]), None),
            // An output with only an ICC profile sends no luminance: it may be the brighter panel.
            ("an HDR display beside an output that sends no luminance", named(&[dim, Luminance::default()]), None),
            ("the same pair, the silent output first", named(&[Luminance::default(), dim]), None),
            ("the only output, though it sends no luminance", named(&[Luminance::default()]), Some(0)),
            ("no output", named(&[]), None),
        ];
        for (name, outputs, want) in cases {
            assert_eq!(shown(&outputs), want.map(|at| &outputs[at]), "case {name}");
        }
    }

    /// The title is told, for what the compositor said and what the config overrides: (peak, where the peak came
    /// from, min, full frame, UI white).
    #[test]
    fn the_luminance_comes_from_the_display_then_the_config_then_the_defaults() {
        let only_target = Luminance { max_cll: None, max_fall: None, ..kde() };
        let only_cll = Luminance { target_max: None, ..kde() };
        let target_below_cll = Luminance { target_max: Some(600.0), ..kde() };
        let sdr_target = Luminance { max_cll: None, target_max: Some(80.0), ..kde() };
        // The protocol's BT.1886 defaults, on a surface that offers HDR10: 100 nits is in a peak's range. The
        // transfer functions here are wp_color_manager_v1's numbers as the compositor sends them (bt1886 1,
        // st2084_pq 11, hlg 13), written out so that a wrong constant fails.
        let bt1886 = Luminance {
            min: Some(0.01),
            max: Some(100.0),
            reference: Some(100.0),
            target_min: Some(0.01),
            target_max: Some(100.0),
            max_cll: None,
            max_fall: None,
            transfer: Some(1),
        };
        let bt1886_unsent = Luminance { min: None, max: None, reference: None, ..bt1886 };
        // PQ says HDR by itself: a dim panel's top need not stand above BT.2408's white.
        let pq_dim = Luminance {
            reference: Some(203.0),
            target_max: Some(200.0),
            max_cll: None,
            max_fall: None,
            transfer: Some(11),
            ..kde()
        };
        let hlg_dim = Luminance { transfer: Some(13), ..pq_dim };
        let defaults = (PEAK_NITS, Source::Default, MIN_LUMINANCE_NITS, FULL_FRAME_NITS, REFERENCE_WHITE_NITS);
        let cases = [
            ("the display decides", Some(kde()), None, None, (800.0, Source::Display, 0.005, 400.0, 250.0)),
            ("the config overrides", Some(kde()), Some(600.0), Some(180.0), (600.0, Source::Config, 0.005, 400.0, 180.0)),
            ("no answer", None, None, None, defaults),
            ("no CLL: the target range", Some(only_target), None, None, (800.0, Source::Display, 0.005, FULL_FRAME_NITS, 250.0)),
            ("no target range: the CLL", Some(only_cll), None, None, (800.0, Source::Display, 0.005, 400.0, 250.0)),
            ("the target range before the CLL", Some(target_below_cll), None, None, (600.0, Source::Display, 0.005, 400.0, 250.0)),
            ("an SDR target and no CLL", Some(sdr_target), None, None, defaults),
            // It once told the title its full frame was 80.
            ("nothing of the answer for a surface on no output", Some(unplaced()), None, None, defaults),
            ("nothing of an SDR output at 200 nits", Some(sdr_output()), None, None, defaults),
            ("nothing of BT.1886 at 100 nits", Some(bt1886), None, None, defaults),
            ("BT.1886's own white where none is sent", Some(bt1886_unsent), None, None, defaults),
            ("gamma 2.2 with a peak above its white", Some(hdr_output()), None, None, (1400.0, Source::Display, 0.005, 972.0, 360.0)),
            ("PQ with its top under its white", Some(pq_dim), None, None, (200.0, Source::Display, 0.005, 200.0, 200.0)),
            ("HLG with its top under its white", Some(hlg_dim), None, None, (200.0, Source::Display, 0.005, 200.0, 200.0)),
        ];
        for (name, detected, peak, ui_white, want) in cases {
            let s = resolve(detected.as_ref(), peak, ui_white);
            assert_eq!((s.peak, s.peak_from, s.min, s.full_frame, s.ui_white), want, "case {name}");
        }
    }
}
