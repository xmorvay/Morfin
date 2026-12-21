//! The figures that are read from the system and from the host's own books a few times a second.

use pengvin_core::hud::Level;

use crate::d3d12x::{accounts, usage};
use crate::um::Origin;
use crate::vk::context::VkContext;

use super::layout::{Stats, Upscaler};

#[derive(Default)]
pub(super) struct Sampler {
    cpu: accounts::CpuSampler,
    last_upscale: Option<u64>,
    last_generate: Option<u64>,
}

impl Sampler {
    pub(super) fn gather(
        &mut self,
        ctx: &VkContext,
        output: (u32, u32),
        hdr: bool,
        level: Level,
    ) -> Stats {
        if level == Level::Mini {
            // Its line is the frame times alone: nothing is read.
            *self = Self::default();
            return Stats::default();
        }
        let mut stats = Stats {
            output,
            hdr,
            // "AMD Radeon RX 9070 XT (RADV GFX1201)": the driver's part does not fit the panel.
            adapter: ctx
                .device_name
                .split(" (")
                .next()
                .unwrap_or_default()
                .to_string(),
            ..Stats::default()
        };
        if level == Level::Ultra {
            stats.allocated = usage::by_use();
            stats.cpu = self.cpu.read();
            stats.upscaler_configured = super::appearance().upscaler;
            let upscale = crate::upscaler::upscaler_dispatches();
            stats.upscaler_active = self
                .last_upscale
                .replace(upscale)
                .map(|previous| upscale > previous);
            let framegen = crate::upscaler::generation_state();
            stats.framegen_configured = framegen.0 != crate::vk::framegen::FrameGen::Off;
            stats.framegen_active = self
                .last_generate
                .replace(framegen.1)
                .map(|previous| framegen.1 > previous);
            stats.framegen = Some(framegen);
        } else {
            *self = Self::default();
        }
        let appearance = super::appearance();
        stats.ray_tracing = appearance.ray_tracing;
        stats.build = appearance.build;
        stats.upscaler = upscaling(crate::upscaler::runs(), crate::d3d12x::discard_zero::sizes());
        stats.frame_generation = crate::upscaler::frame_generation().map(|runs| (runs.name, runs.note));
        stats.ram_used = accounts::process_rss().total.unwrap_or(0);
        if level == Level::Full {
            let by_origin = crate::um::accounts();
            let card = |origin: Origin| {
                crate::um::ORIGINS
                    .iter()
                    .position(|&o| o == origin)
                    .map_or(0, |i| by_origin[i].card)
            };
            stats.vram_parts = [
                card(Origin::Images),
                card(Origin::TitleCommitted)
                    + card(Origin::TitlePages)
                    + card(Origin::TitleResources),
                card(Origin::Ours),
            ];
        }
        let Some(pdev) = ctx.host().pci_pdev.as_deref() else {
            return stats;
        };
        if let Some(device) = accounts::device(pdev) {
            (stats.vram_used, stats.vram_total) = (device.vram_used, device.vram_total);
        }
        stats.evicted =
            accounts::refresh_budget_sample(std::time::Duration::from_millis(250)).evicted_vram;
        if let Some(dir) = accounts::card_dir(pdev) {
            let read = |path: std::path::PathBuf| std::fs::read_to_string(path).ok();
            stats.card_busy_percent =
                read(dir.join("gpu_busy_percent")).and_then(|s| s.trim().parse().ok());
            let hwmon = std::fs::read_dir(dir.join("hwmon"))
                .ok()
                .and_then(|mut d| d.next()?.ok())
                .map(|e| e.path());
            if let Some(hwmon) = hwmon {
                let number =
                    |name: &str| read(hwmon.join(name)).and_then(|s| s.trim().parse::<u64>().ok());
                // Microwatts and hertz.
                stats.card_power_w = number("power1_average")
                    .or_else(|| number("power1_input"))
                    .map(|uw| uw as f32 / 1e6);
                stats.card_mhz = number("freq1_input").map(|hz| (hz / 1_000_000) as u32);
            }
        }
        stats
    }
}

/// The upscaler line and its sizes. A library's upscaler names itself; without one, the sizes the title's own
/// upscaler published name it: "Native" where it renders at the output size, "TAAU" below it. Nothing is known
/// before the first upscaling.
fn upscaling(runs: Option<crate::upscaler::Runs>, (render, output): ((u32, u32), (u32, u32))) -> Option<Upscaler> {
    let render = if output.0 > 0 { render } else { (0, 0) };
    match runs {
        Some(runs) => Some(Upscaler { name: runs.name, note: runs.note, render, output }),
        None if render.0 > 0 => {
            let note = if render == output { "Native" } else { "TAAU" };
            Some(Upscaler { name: "Built-in".into(), note: note.into(), render, output })
        }
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::upscaling;
    use crate::upscaler::Runs;

    #[test]
    fn the_titles_own_upscaler_is_named_from_its_sizes_and_a_librarys_names_itself() {
        let fsr = || Some(Runs { name: "FSR 4.1.2".into(), note: "Quality".into() });
        let line = |runs, sizes| upscaling(runs, sizes).map(|u| (u.name, u.note, u.render, u.output));
        let (qhd, uhd) = ((2560, 1440), (3840, 2160));
        assert_eq!(line(fsr(), (qhd, uhd)), Some(("FSR 4.1.2".into(), "Quality".into(), qhd, uhd)));
        // Before its first dispatch a library is named without sizes.
        assert_eq!(line(fsr(), ((0, 0), (0, 0))), Some(("FSR 4.1.2".into(), "Quality".into(), (0, 0), (0, 0))));
        assert_eq!(line(None, (qhd, uhd)), Some(("Built-in".into(), "TAAU".into(), qhd, uhd)));
        assert_eq!(line(None, (qhd, qhd)), Some(("Built-in".into(), "Native".into(), qhd, qhd)));
        assert_eq!(line(None, ((0, 0), (0, 0))), None);
        assert_eq!(line(None, (qhd, (0, 0))), None);
    }
}
