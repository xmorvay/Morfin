//! The Colour Filter: natural-light colour correction of the scene that takes the title's warm yellow-green tint out.
//!
//! Applied to the bottom plane (the world image) only, on an SDR output, as the composer draws it onto the screen. The
//! HUD is drawn over it and stays as the title made it. The values are baked into the shaders as constants; whether the
//! corrected pipelines are used is [`enabled`], switched live from the menu.
//!
//! Per pixel, in linear light: a luminance-keeping white balance that fades out toward white, then saturation and
//! vibrance (muted colours lifted more than vivid ones). Then, on the sRGB-encoded value, a contrast S-curve that keeps
//! black, middle grey and white in place.
//!
//! The values come from `colour.toml` beside `config.toml` (`key = number` lines, `#` comments) and default to
//! [`Asked::DEFAULT`] when it is missing.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Spirv, op, spv};

/// Rec. 709 luminance weights.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
/// Stops a channel moves per unit of `temperature` (red, green, blue).
const WARMTH: [f32; 3] = [-0.396, 0.0, 0.465];
/// Stops green moves per unit of `tint`.
const TINT: f32 = -0.4;
/// Encoded luminance where the white balance starts to fade, and over how much it fades.
const FADE_FROM: f32 = 0.6;
const FADE_OVER: f32 = 0.4;
const FADE_GAMMA: f32 = 1.0 / 2.2;
/// Keeps the saturation measure finite for black.
const TINY: f32 = 1.0e-6;

pub(super) static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether the scene is drawn corrected.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Switches the correction; takes effect from the next composed frame.
pub fn set(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

/// The settings, as `colour.toml` asks for them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Asked {
    pub temperature: f32,
    pub tint: f32,
    pub saturation: f32,
    pub vibrance: f32,
    pub contrast: f32,
    pub highlights: f32,
}

impl Asked {
    /// Chosen from the measured asphalt, road paint and sky of a gameplay recording.
    pub const DEFAULT: Self = Self {
        temperature: 1.0,
        tint: 0.0,
        saturation: 1.0,
        vibrance: 0.35,
        contrast: 1.12,
        highlights: 0.7,
    };

    /// Every key with the range it accepts.
    const KEYS: [(&'static str, f32, f32); 6] = [
        ("temperature", -2.0, 2.0),
        ("tint", -1.0, 1.0),
        ("saturation", 0.0, 2.0),
        ("vibrance", -1.0, 1.0),
        ("contrast", 0.5, 1.5),
        ("highlights", 0.0, 1.0),
    ];

    fn slot(&mut self, key: &str) -> Option<&mut f32> {
        Some(match key {
            "temperature" => &mut self.temperature,
            "tint" => &mut self.tint,
            "saturation" => &mut self.saturation,
            "vibrance" => &mut self.vibrance,
            "contrast" => &mut self.contrast,
            "highlights" => &mut self.highlights,
            _ => return None,
        })
    }

    /// `text` over the defaults; refused with the reason for an unknown key, a bad number or one out of range.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut asked = Self::DEFAULT;
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| format!("line {}: `{line}` is not `key = number`", n + 1))?;
            let key = key.trim();
            let value: f32 = value
                .trim()
                .parse()
                .map_err(|_| format!("line {}: `{}` is not a number", n + 1, value.trim()))?;
            let (_, low, high) = Self::KEYS
                .iter()
                .find(|(name, ..)| *name == key)
                .ok_or_else(|| format!("line {}: unknown key `{key}`", n + 1))?;
            if !(*low..=*high).contains(&value) {
                return Err(format!("line {}: {key} = {value} is outside {low} to {high}", n + 1));
            }
            *asked.slot(key).expect("every key in KEYS has a slot") = value;
        }
        Ok(asked)
    }
}

/// The correction, ready to emit or apply.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grade {
    /// White-balance gains with luminance 1.
    gains: [f32; 3],
    highlights: f32,
    saturation: f32,
    vibrance: f32,
    contrast: f32,
}

impl Grade {
    /// None when the settings change nothing.
    pub fn new(asked: Asked) -> Option<Self> {
        let stops = [0, 1, 2].map(|k| {
            asked.temperature * WARMTH[k] + if k == 1 { asked.tint * TINT } else { 0.0 }
        });
        let raw = stops.map(f32::exp2);
        let luma: f32 = (0..3).map(|k| raw[k] * LUMA[k]).sum();
        let gains = raw.map(|g| g / luma);
        let grade = Self {
            gains,
            highlights: asked.highlights,
            saturation: asked.saturation,
            vibrance: asked.vibrance,
            contrast: asked.contrast,
        };
        let neutral = gains.iter().all(|g| (g - 1.0).abs() < 1.0e-6)
            && asked.saturation == 1.0
            && asked.vibrance == 0.0
            && asked.contrast == 1.0;
        (!neutral).then_some(grade)
    }

    /// The correction `colour.toml` asks for, read once: the defaults when the file is missing or refused.
    pub fn asked() -> Option<Self> {
        static ASKED: OnceLock<Option<Grade>> = OnceLock::new();
        *ASKED.get_or_init(|| {
            // Tests see the defaults, whatever the user's file says.
            if cfg!(test) {
                return Self::new(Asked::DEFAULT);
            }
            #[cfg(not(windows))]
            let path = morfin_heart::paths::config_home().join("colour.toml");
            #[cfg(windows)]
            let path = std::env::current_exe().ok()?.with_file_name("colour.toml");
            let asked = match std::fs::read_to_string(&path) {
                Ok(text) => Asked::parse(&text).unwrap_or_else(|refused| {
                    tracing::warn!("colour correction: {} refused ({refused}); using the defaults", path.display());
                    Asked::DEFAULT
                }),
                Err(_) => Asked::DEFAULT,
            };
            tracing::debug!(?asked, "SDR colour filter parameters");
            Self::new(asked)
        })
    }

    /// Pass the same normalized gains and curve parameters to the Windows SDR shader.
    #[cfg(windows)]
    pub fn shader_parameters(&self) -> ([f32; 3], f32, f32, f32, f32) {
        (self.gains, self.highlights, self.saturation, self.vibrance, self.contrast)
    }

    /// The correction on the CPU, sRGB-encoded in and out: the reference the shaders are checked against.
    pub fn apply(&self, encoded: [f32; 3]) -> [f32; 3] {
        let linear = encoded.map(decode);
        let graded = self.linear(linear);
        graded.map(|v| self.curve(encode(v)))
    }

    fn linear(&self, c: [f32; 3]) -> [f32; 3] {
        let luma = |c: [f32; 3]| (0..3).map(|k| c[k] * LUMA[k]).sum::<f32>();
        let l = luma(c).max(0.0);
        let fade = ((l.powf(FADE_GAMMA) - FADE_FROM) / FADE_OVER).clamp(0.0, 1.0);
        let kept = 1.0 - self.highlights * fade;
        let c = [0, 1, 2].map(|k| c[k] * (1.0 + (self.gains[k] - 1.0) * kept));
        let l = luma(c);
        let (max, min) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
        let s = (max - min) / max.max(TINY);
        let factor = self.saturation * (1.0 + self.vibrance * (1.0 - s));
        c.map(|v| (l + (v - l) * factor).clamp(0.0, 1.0))
    }

    fn curve(&self, e: f32) -> f32 {
        let e = e.clamp(0.0, 1.0);
        let a = e.powf(self.contrast);
        let b = (1.0 - e).powf(self.contrast);
        a / (a + b)
    }

    /// The constants the shader's steps use, declared before the shader's function.
    pub(super) fn declare(&self, s: &mut Spirv, glsl: u32, float: u32, vec3: u32) -> Declared {
        let vector = |s: &mut Spirv, v: [f32; 3]| {
            let parts = v.map(|x| s.float(float, x));
            s.val(op::CONSTANT_COMPOSITE, vec3, &parts)
        };
        let luma = vector(s, LUMA);
        let gains = vector(s, self.gains);
        let one3 = vector(s, [1.0; 3]);
        let zero3 = vector(s, [0.0; 3]);
        let contrast = vector(s, [self.contrast; 3]);
        Declared {
            glsl,
            float,
            vec3,
            luma,
            gains,
            one3,
            zero3,
            contrast,
            f0: s.float(float, 0.0),
            f1: s.float(float, 1.0),
            fade_gamma: s.float(float, FADE_GAMMA),
            fade_from: s.float(float, FADE_FROM),
            per_fade: s.float(float, 1.0 / FADE_OVER),
            highlights: s.float(float, self.highlights),
            tiny: s.float(float, TINY),
            saturation: s.float(float, self.saturation),
            vibrance: s.float(float, self.vibrance),
        }
    }
}

/// [`Grade`]'s constants in a shader.
pub(super) struct Declared {
    glsl: u32,
    float: u32,
    vec3: u32,
    luma: u32,
    gains: u32,
    one3: u32,
    zero3: u32,
    contrast: u32,
    f0: u32,
    f1: u32,
    fade_gamma: u32,
    fade_from: u32,
    per_fade: u32,
    highlights: u32,
    tiny: u32,
    saturation: u32,
    vibrance: u32,
}

impl Declared {
    fn ext(&self, s: &mut Spirv, ty: u32, inst: u32, args: &[u32]) -> u32 {
        let mut operands = vec![self.glsl, inst];
        operands.extend_from_slice(args);
        s.val(op::EXT_INST, ty, &operands)
    }

    /// White balance, saturation and vibrance of a linear-light colour; the result is within 0 to 1.
    pub(super) fn linear(&self, s: &mut Spirv, c: u32) -> u32 {
        let (float, vec3) = (self.float, self.vec3);
        let luma = s.val(op::DOT, float, &[c, self.luma]);
        let luma = self.ext(s, float, spv::FMAX, &[luma, self.f0]);
        let e = self.ext(s, float, spv::POW, &[luma, self.fade_gamma]);
        let above = s.val(op::F_SUB, float, &[e, self.fade_from]);
        let scaled = s.val(op::F_MUL, float, &[above, self.per_fade]);
        let fade = self.ext(s, float, spv::FCLAMP, &[scaled, self.f0, self.f1]);
        let spared = s.val(op::F_MUL, float, &[self.highlights, fade]);
        let kept = s.val(op::F_SUB, float, &[self.f1, spared]);
        let kept3 = s.val(op::COMPOSITE_CONSTRUCT, vec3, &[kept, kept, kept]);
        let gains = self.ext(s, vec3, spv::FMIX, &[self.one3, self.gains, kept3]);
        let c = s.val(op::F_MUL, vec3, &[c, gains]);
        let luma = s.val(op::DOT, float, &[c, self.luma]);
        let [r, g, b] = [0, 1, 2].map(|k| s.val(op::COMPOSITE_EXTRACT, float, &[c, k]));
        let rg = self.ext(s, float, spv::FMAX, &[r, g]);
        let max = self.ext(s, float, spv::FMAX, &[rg, b]);
        let rg = self.ext(s, float, spv::FMIN, &[r, g]);
        let min = self.ext(s, float, spv::FMIN, &[rg, b]);
        let spread = s.val(op::F_SUB, float, &[max, min]);
        let safe = self.ext(s, float, spv::FMAX, &[max, self.tiny]);
        let saturated = s.val(op::F_DIV, float, &[spread, safe]);
        let muted = s.val(op::F_SUB, float, &[self.f1, saturated]);
        let lift = s.val(op::F_MUL, float, &[self.vibrance, muted]);
        let lift = s.val(op::F_ADD, float, &[self.f1, lift]);
        let factor = s.val(op::F_MUL, float, &[self.saturation, lift]);
        let grey = s.val(op::COMPOSITE_CONSTRUCT, vec3, &[luma, luma, luma]);
        let chroma = s.val(op::F_SUB, vec3, &[c, grey]);
        let chroma = s.val(op::VECTOR_TIMES_SCALAR, vec3, &[chroma, factor]);
        let c = s.val(op::F_ADD, vec3, &[grey, chroma]);
        self.ext(s, vec3, spv::FCLAMP, &[c, self.zero3, self.one3])
    }

    /// The contrast curve on an sRGB-encoded colour.
    pub(super) fn encoded(&self, s: &mut Spirv, e: u32) -> u32 {
        let vec3 = self.vec3;
        let e = self.ext(s, vec3, spv::FCLAMP, &[e, self.zero3, self.one3]);
        let a = self.ext(s, vec3, spv::POW, &[e, self.contrast]);
        let rest = s.val(op::F_SUB, vec3, &[self.one3, e]);
        let b = self.ext(s, vec3, spv::POW, &[rest, self.contrast]);
        let sum = s.val(op::F_ADD, vec3, &[a, b]);
        s.val(op::F_DIV, vec3, &[a, sum])
    }
}

fn decode(e: f32) -> f32 {
    let e = e.clamp(0.0, 1.0);
    if e > 0.040_45 { ((e + 0.055) / 1.055).powf(2.4) } else { e / 12.92 }
}

fn encode(l: f32) -> f32 {
    if l > 0.003_130_8 { 1.055 * l.powf(1.0 / 2.4) - 0.055 } else { l * 12.92 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratios(c: [f32; 3]) -> (f32, f32) {
        (c[0] / c[1], c[2] / c[1])
    }

    #[test]
    fn the_file_is_parsed_over_the_defaults_and_bad_lines_are_refused() {
        let asked = Asked::parse("# mine\ntemperature = 0.5 # less\n\nvibrance=0\n").expect("parses");
        assert_eq!(asked, Asked { temperature: 0.5, vibrance: 0.0, ..Asked::DEFAULT });
        assert!(Asked::parse("warmth = 1").is_err());
        assert!(Asked::parse("contrast = 3").is_err());
        assert!(Asked::parse("tint = blue").is_err());
        assert!(Asked::parse("tint").is_err());
    }

    #[test]
    fn bundled_daylight_preset_softens_the_white_balance_shift() {
        let text = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/colour.example.toml"));
        let mild = Grade::new(Asked::parse(text).expect("valid daylight preset")).expect("active correction");
        let standard = Grade::new(Asked::DEFAULT).unwrap();
        let warm = [0.60, 0.50, 0.40];
        let warmth = |rgb: [f32; 3]| rgb[0] - rgb[2];
        assert!(warmth(mild.apply(warm)) > warmth(standard.apply(warm)));
        assert!(mild.contrast < standard.contrast);
        assert_eq!(mild.apply([0.0; 3]), [0.0; 3]);
    }

    #[test]
    fn no_op_settings_ask_for_nothing() {
        let none = Asked { temperature: 0.0, tint: 0.0, saturation: 1.0, vibrance: 0.0, contrast: 1.0, highlights: 0.5 };
        assert!(Grade::new(none).is_none());
        assert!(Grade::new(Asked::DEFAULT).is_some());
    }

    #[test]
    fn the_white_balance_keeps_luminance_and_neutralises_the_asphalt() {
        let grade = Grade::new(Asked::DEFAULT).unwrap();
        let luma: f32 = (0..3).map(|k| grade.gains[k] * LUMA[k]).sum();
        assert!((luma - 1.0).abs() < 1.0e-5);
        let (r, b) = ratios(grade.gains);
        assert!((r - 0.76).abs() < 0.01 && (b - 1.38).abs() < 0.01, "{r} {b}");
        // The title's asphalt in sun, linear: red 1.35 and blue 0.70 of green.
        let only_balance = Grade { saturation: 1.0, vibrance: 0.0, ..grade };
        let asphalt = only_balance.linear([0.135, 0.1, 0.07]);
        let (r, b) = ratios(asphalt);
        assert!((r - 1.03).abs() < 0.03 && (b - 0.96).abs() < 0.03, "{r} {b}");
    }

    #[test]
    fn white_stays_white() {
        let grade = Grade::new(Asked::DEFAULT).unwrap();
        // `highlights` 0.7 spares 70% of the shift at white: what is left is about 7/255 off.
        let white = grade.apply([1.0; 3]);
        assert!(white.iter().all(|v| (v - 1.0).abs() < 0.03), "{white:?}");
        let unspared = Grade { highlights: 0.0, ..grade }.apply([1.0; 3]);
        assert!(unspared[0] < white[0] - 0.02, "{unspared:?} {white:?}");
    }

    #[test]
    fn contrast_keeps_black_middle_and_white() {
        let grade = Grade::new(Asked::DEFAULT).unwrap();
        assert_eq!(grade.curve(0.0), 0.0);
        assert!((grade.curve(0.5) - 0.5).abs() < 1.0e-6);
        assert!((grade.curve(1.0) - 1.0).abs() < 1.0e-6);
        assert!(grade.curve(0.25) < 0.25 && grade.curve(0.75) > 0.75);
    }

    #[test]
    fn vibrance_favours_muted_colours() {
        let grade = Grade::new(Asked { temperature: 0.0, contrast: 1.0, ..Asked::DEFAULT }).unwrap();
        let spread = |c: [f32; 3]| c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]);
        let muted = [0.30, 0.35, 0.40];
        let vivid = [0.60, 0.10, 0.05];
        let muted_gain = spread(grade.linear(muted)) / spread(muted);
        let vivid_gain = spread(grade.linear(vivid)) / spread(vivid);
        assert!(muted_gain > vivid_gain, "{muted_gain} {vivid_gain}");
    }

    #[test]
    fn zero_saturation_gives_grey() {
        let grade = Grade::new(Asked { saturation: 0.0, ..Asked::DEFAULT }).unwrap();
        let c = grade.linear([0.5, 0.2, 0.1]);
        assert!((c[0] - c[1]).abs() < 1.0e-6 && (c[1] - c[2]).abs() < 1.0e-6);
    }
}
