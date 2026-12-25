#![recursion_limit = "256"]

pub mod brand;
pub mod fixed;

#[cfg(windows)]
#[path = "hud/windows.rs"]
pub mod hud;
pub mod vk;

pub const AT_DEVICE_LOSS: &str = "at the device's loss";

