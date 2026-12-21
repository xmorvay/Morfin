use anyhow::Result;

pub(crate) struct Mapped {
    pub(crate) base: usize,
    pub(crate) size: usize,
}

impl pengvin_game::hooks::Image for Mapped {
    fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]> {
        if rva.checked_add(len)? > self.size {
            return None;
        }
        // SAFETY: the image of `size` bytes stays mapped for the process.
        Some(unsafe { std::slice::from_raw_parts((self.base + rva) as *const u8, len) })
    }
}

/// # Safety
/// The caller checked RETAIL_BLAKE3 and the image remains mapped for this
/// process. Install before the first title thread runs.
pub(crate) unsafe fn install_turkish_subtitles(image: &Mapped) -> Result<()> {
    #[cfg(windows)]
    use larp_loader::call_site;
    use morfin_subtitles::guest::{self, CALL_BYTES, CALL_RVA, LOOKUP_BYTES, LOOKUP_RVA};
    use pengvin_game::hooks::Image;
    #[cfg(not(windows))]
    use pengvin_loader::detour::{DetourError, call_site};

    let Some(dir) = morfin_subtitles::resolve_dir(
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("MORFIN_NATIVE_SUBTITLES").as_deref(),
    ) else {
        return Ok(());
    };
    if image.bytes_at(LOOKUP_RVA, LOOKUP_BYTES.len()) != Some(LOOKUP_BYTES.as_slice())
        || image.bytes_at(CALL_RVA, CALL_BYTES.len()) != Some(CALL_BYTES.as_slice())
    {
        tracing::warn!("subtitles: unexpected text lookup or call, keeping original text");
        return Ok(());
    }
    let dictionary = match morfin_subtitles::Dictionary::load(&dir) {
        Ok(Some(dictionary)) => dictionary,
        Ok(None) => return Ok(()),
        Err(error) => {
            tracing::warn!(%error, "subtitles: Turkish tables unavailable, keeping original text");
            return Ok(());
        }
    };
    let (entries, files, log) = (
        dictionary.entries(),
        dictionary.files,
        dictionary.log_enabled,
    );
    // SAFETY: the retail lookup entry and its caller were both verified above.
    let lookup = unsafe { std::mem::transmute::<usize, guest::Lookup>(image.base + LOOKUP_RVA) };
    let Some(callback) = (unsafe { guest::prepare(dictionary, lookup) }) else {
        return Ok(());
    };
    // SAFETY: both functions share the guest Win64 ABI. The loader verifies
    // the call bytes again, and the callback's storage lives for the process.
    match unsafe { call_site(image.base + CALL_RVA, &CALL_BYTES, callback as usize) } {
        Ok(()) if log => tracing::info!(entries, files, "subtitles: native Turkish text loaded"),
        Ok(()) => {}
        #[cfg(not(windows))]
        Err(DetourError::Write(_, error)) if error.written || !error.left.is_empty() => {
            anyhow::bail!(
                "subtitles: the failed write changed the title or its protections: {error}"
            );
        }
        Err(error) => tracing::warn!(%error, "subtitles: keeping original text"),
    }
    Ok(())
}
