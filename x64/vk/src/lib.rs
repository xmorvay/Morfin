#![recursion_limit = "256"]

pub mod brand;
pub mod fixed;

#[cfg(not(windows))]
pub mod console;
#[cfg(not(windows))]
pub mod console_side;
#[cfg(not(windows))]
pub mod cpu_only;
#[cfg(not(windows))]
pub mod fast_hash;
#[cfg(not(windows))]
pub mod footprint;
#[cfg(not(windows))]
pub mod frame;
#[cfg(not(windows))]
pub mod gpu_only;
#[cfg(not(windows))]
pub mod hud;
#[cfg(windows)]
#[path = "hud/windows.rs"]
pub mod hud;
#[cfg(not(windows))]
pub mod light;
#[cfg(not(windows))]
pub mod menu_overlay;
#[cfg(not(windows))]
pub mod mod_overlay;
#[cfg(not(windows))]
pub mod object;
#[cfg(not(windows))]
pub mod pacing;
#[cfg(not(windows))]
pub mod root_signature;
#[cfg(not(windows))]
pub mod settings;
#[cfg(not(windows))]
pub mod title_memory;
#[cfg(not(windows))]
pub mod topology;
#[cfg(not(windows))]
pub mod um;
#[cfg(not(windows))]
pub mod upscaler;
pub mod vk;
#[cfg(not(windows))]
pub mod d3d12x {
    pub mod accounts;
    pub mod discard_zero;
    pub mod usage;
}

pub const AT_DEVICE_LOSS: &str = "at the device's loss";

/// only a served hook whose effect exists generates frames: `Wanted` is a request the swapchain may
/// refuse (`give_up`), and a served hook whose `make_effect` was refused generates nothing either.
#[cfg(not(windows))]
fn frame_generation_serves(state: vk::framegen::FrameGen, effect: bool) -> bool {
    effect && matches!(state, vk::framegen::FrameGen::Served)
}

/// whether the title's frame generation is served now, after the swapchain had its chance to give
/// it up. the boot estimate in the display report can be stale; this is the runtime truth.
#[cfg(not(windows))]
pub fn frame_generation_running() -> bool {
    vk::dlssg::serving() || frame_generation_serves(vk::framegen::state().0, vk::framegen::effect_ready())
}

#[cfg(not(windows))]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_served_hook_with_a_made_effect_counts_as_running() {
        use vk::framegen::FrameGen;

        let cases = [
            ("off", FrameGen::Off, true, false),
            ("asked but the swapchain gave up", FrameGen::Wanted, true, false),
            ("serving", FrameGen::Served, true, true),
            ("served but the DLL refused the effect", FrameGen::Served, false, false),
        ];
        for (case, state, effect, want) in cases {
            assert_eq!(
                frame_generation_serves(state, effect),
                want,
                "case {case}"
            );
        }
    }
}
