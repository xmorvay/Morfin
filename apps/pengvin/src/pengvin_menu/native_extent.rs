//! The discard table's sizes under `display.upscaler = "off"`, where no upscaling tells them.
use pengvin_loader::resolution::Upscaler;
use std::sync::OnceLock;

/// The output the boot patches wrote into the title; unset when they wrote none.
static APPLIED_OUTPUT: OnceLock<(u32, u32)> = OnceLock::new();

pub fn output_applied(output: Option<(u32, u32)>) {
    if let Some(output) = output {
        let _ = APPLIED_OUTPUT.set(output);
    }
}

/// The extent to publish as render and output size ([0, 0]: unknown); None when the answer is not about the scene.
fn extent(upscaler: Upscaler, applied: Option<(u32, u32)>, output: (u32, u32), render: (u32, u32)) -> Option<[u32; 2]> {
    if upscaler != Upscaler::Off || applied != Some(output) {
        return None;
    }
    let usable = |side: u32| side != 0 && side.is_multiple_of(2) && u16::try_from(side).is_ok();
    Some(if render == output && usable(output.0) && usable(output.1) { [output.0, output.1] } else { [0, 0] })
}

/// One answer of the title's size query; other outputs (its 3840x2160 UI) leave the table as it is.
pub(super) fn render_size_answered(upscaler: Upscaler, output: (u32, u32), render: (u32, u32)) {
    let Some(boot) = APPLIED_OUTPUT.get() else { return };
    let live = super::config::live_output();
    let applied = Some(if live == (0, 0) { *boot } else { live });
    if let Some(side) = extent(upscaler, applied, output, render) {
        pengvin_gpu::d3d12x::discard_zero::upscaling(side, side);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_native_answer_for_the_applied_output_names_an_extent() {
        let (uhd, qhd, wide) = ((3840, 2160), (2560, 1440), (3440, 1440));
        let off = Upscaler::Off;
        let unknown = Some([0, 0]);
        let cases = [
            ("4K", off, Some(uhd), uhd, uhd, Some([3840, 2160])),
            ("ultrawide", off, Some(wide), wide, wide, Some([3440, 1440])),
            ("1440p", off, Some(qhd), qhd, qhd, Some([2560, 1440])),
            ("1440p, the title's 4K UI", off, Some(qhd), uhd, uhd, None),
            ("no output patch applied", off, None, uhd, uhd, None),
            ("the title's own upscaler", Upscaler::Title, Some(uhd), uhd, uhd, None),
            ("FSR 4, also without its files", Upscaler::Fsr4, Some(uhd), uhd, uhd, None),
            ("FSR 3", Upscaler::Fsr3, Some(uhd), uhd, uhd, None),
            ("the scale patch failed", off, Some(uhd), uhd, qhd, unknown),
            ("a wide width rounded down", off, Some((2580, 1080)), (2580, 1080), (2576, 1080), unknown),
            ("one row short", off, Some(uhd), uhd, (3840, 2158), unknown),
            ("odd", off, Some((2561, 1440)), (2561, 1440), (2561, 1440), unknown),
            ("zero", off, Some((0, 2160)), (0, 2160), (0, 2160), unknown),
            ("past 16 bits", off, Some((0x1_0000, 2160)), (0x1_0000, 2160), (0x1_0000, 2160), unknown),
        ];
        for (case, upscaler, applied, output, render, want) in cases {
            assert_eq!(extent(upscaler, applied, output, render), want, "{case}");
        }
    }
}
