//! game locations belong to the Windows account, never to a portable package.
use anyhow::{Context, Result};
use std::{
    env, fs,
    io::Write,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::Win32::{
    Foundation::ERROR_CANCELLED,
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    },
    UI::{
        Input::KeyboardAndMouse::GetActiveWindow,
        Shell::{
            FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog,
            IFileOpenDialog, SIGDN_FILESYSPATH,
        },
    },
};

fn location() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA")?)
            .join("Morfin/Windows/game.path"),
    )
}

pub fn current() -> Option<PathBuf> {
    let path = read(&location().ok()?)?;
    path.join(morfin_loader::windows::EXECUTABLE)
        .is_file()
        .then_some(path)
}

fn read(file: &Path) -> Option<PathBuf> {
    let bytes = fs::read(file).ok()?;
    if bytes.is_empty() || bytes.len() % 2 != 0 {
        return None;
    }
    let wide: Vec<_> = bytes
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    Some(std::ffi::OsString::from_wide(&wide).into())
}

fn store(file: &Path, path: &Path) -> Result<()> {
    let parent = file.parent().context("Local settings")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let bytes: Vec<_> = path
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    temp.write_all(&bytes)?;
    temp.persist(file)?;
    Ok(())
}

pub fn choose() -> Result<Option<PathBuf>> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: the matching initialization succeeded on the calling thread.
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: the modal picker and all COM objects stay on the window thread.
    // the shell owns the PIDL. GetDisplayName returns a caller-owned UTF-16 string.
    let path = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let picker: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        picker.SetOptions(
            picker.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
        )?;
        picker.SetTitle(windows::core::w!("Select the game folder"))?;
        if let Err(err) = picker.Show(Some(GetActiveWindow())) {
            if err.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(err.into());
        }
        let name = picker.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.0.cast()));
        path
    };
    morfin_loader::windows::check_folder(&path)?;
    store(&location()?, &path)?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_round_trip_and_reject_truncation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("profile/game.path");
        let path = Path::new("D:/Oyunlar/\u{130}stanbul \u{015f}ehir");
        store(&file, path)?;
        assert_eq!(read(&file).as_deref(), Some(path));
        fs::write(&file, [1, 2, 3])?;
        assert!(read(&file).is_none());
        Ok(())
    }
}
