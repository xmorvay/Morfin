//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

pub mod firstperson;
mod host;
pub mod modules;
pub mod mouselook;
pub mod native_actions;
pub mod population;
mod registry;
pub mod rainrange;
pub mod runtime;
pub mod settings;
// Ported from larpcity/larp v1.3.0 (#3179): rescues the title's spatial audio setup when the
// default endpoint refuses it, which otherwise leaves the game silent.
pub mod spatial_fallback;
pub mod vehicle;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use morfin_host_gpu::bvh;
pub use morfin_host_gpu::cardmem;
pub use morfin_host_gpu::cardzones;
pub use morfin_host_gpu::dlss;
pub use morfin_host_gpu::dlssfg;
pub use morfin_host_gpu::rr;
pub use morfin_host_gpu::ffx;
pub use morfin_host_gpu::fsr;
pub use morfin_host_gpu::xess;
pub use morfin_host_gpu::xefg;
pub use morfin_host_gpu::sharpen;
pub use morfin_host_gpu::console;
pub use morfin_host_gpu::copyback;
pub use morfin_host_gpu::descriptor::translate_as_host;
pub use morfin_host_gpu::reflex;
pub use morfin_host_gpu::nvprofile;
pub use modules::xmem::alias_pool_pages;
pub use morfin_host_gpu::title_wc_heap;
pub use morfin_host_gpu::wcdemand;
pub use morfin_host_gpu::descriptor::view_slot_freed;
pub use morfin_host_gpu::descriptor::view_slot_freeing;
pub use morfin_host_gpu::heapfeed;
pub use morfin_host_gpu::mips;
pub use morfin_host_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use morfin_host_gpu::tableslots;
pub use morfin_host_gpu::rootsize;
pub use morfin_host_gpu::pager;
pub use morfin_host_gpu::pieces;
pub use morfin_host_gpu::streamed;
pub use morfin_host_gpu::tablefill;
pub use morfin_host_gpu::texevents;
pub use morfin_host_gpu::fence::wait_on_address;
pub use morfin_host_gpu::list::thin_drain;
pub use morfin_host_gpu::wcheap;

use morfin_host_loader::{ImportResolver, Provenance, Resolution};
use morfin_host_pe::ImportSymbol;

// Adapted from readmet3xt-lab/Beer-by-Foxhound 9b40356 (GPL-3.0-or-later).
// A return hook without a saved address cannot safely resume the caller.
#[cold]
pub(crate) fn abort_lost_return(site: &str) -> ! {
    use std::io::Write;
    let current = std::thread::current();
    let thread = current.name().unwrap_or("unnamed");
    tracing::error!(site, thread, "camera hook lost its return address");
    morfin_host_loader::log_crash(&format!("camera hook {site} lost its return address on thread {thread:?}"));
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::abort()
}

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}

#[path = "../../../../../x64/bridge/shortcut.rs"]
pub mod morfin_shortcut;
