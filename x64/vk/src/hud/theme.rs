//! Morfin. graphite surfaces, cherry red accents and warm white figures.

use super::paint::Colour;

/// the launcher's page: the surface an overlay floats on.
pub(crate) const PAGE: Colour = Colour(0x10, 0x10, 0x14, 255);
/// a card that sits on the page.
pub(crate) const RAISED: Colour = Colour(0x1b, 0x19, 0x1e, 255);
/// a sunken plot or chart well.
pub(crate) const WELL: Colour = Colour(0x09, 0x09, 0x0d, 255);
/// figures, values and headings.
pub(crate) const TEXT: Colour = Colour(0xff, 0xf9, 0xf3, 255);
/// names, units and the quieter half of a line.
pub(crate) const MUTED: Colour = Colour(0xd4, 0xcd, 0xd1, 255);
/// the quietest ink: section captions and axis labels.
pub(crate) const DISABLED: Colour = Colour(0xab, 0xa3, 0xaa, 255);
/// dividers, panel borders and empty tracks.
pub(crate) const LINE: Colour = Colour(0x39, 0x32, 0x38, 255);
/// the one accent.
pub(crate) const ACCENT: Colour = Colour(0xff, 0x40, 0x57, 255);
/// text and glyphs on the accent.
pub(crate) const ON_ACCENT: Colour = Colour(0xff, 0xf9, 0xf3, 255);
/// a run or a figure that counts.
pub(crate) const OK: Colour = Colour(0x6a, 0xd1, 0xbd, 255);
/// a warning, or a figure outside the band.
pub(crate) const WARN: Colour = Colour(0xff, 0xb8, 0x4e, 255);
