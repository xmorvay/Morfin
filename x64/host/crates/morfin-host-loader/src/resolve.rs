//! how imports get their addresses.

use morfin_host_pe::ImportSymbol;

/// who provides a bound import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provenance {
    /// our implementation of the console API.
    Hle,
    /// the host's own implementation (e.g. Windows API sets that behave the
    /// same on console and PC).
    Host,
    /// a DLL the title ships, mapped like the executable.
    Title,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Found {
        address: usize,
        provenance: Provenance,
    },
    /// nobody implements it; the loader installs a reporting stub.
    Missing,
}

/// supplies an address for each `dll!symbol` the title imports.
///
/// `dll` is passed exactly as written in the image; implementations should
/// compare case-insensitively.
pub trait ImportResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution;
}
