//! the two platform backends share image preparation and import contracts.
pub mod prepare;
pub mod resolve;
pub use prepare::{PrepareError, PreparedImage, prepare};
pub use resolve::{ImportResolver, Provenance, Resolution};

#[cfg(windows)]
pub mod windows;

#[cfg(not(windows))]
include!("linux.rs");
