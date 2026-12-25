//! game locations belong to the Windows account, never to a portable package
use anyhow::{Context, Result};
use std::{
    env, fs,
    io::Write,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::ERROR_CANCELLED,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::{
            Input::KeyboardAndMouse::GetActiveWindow,
            Shell::{
                Common::COMDLG_FILTERSPEC, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
                FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
                SIGDN_FILESYSPATH,
            },
        },
    },
    core::w,
};

pub fn user_dir() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA")?)
            .join("Morfin")
            .join("Windows"),
    )
}

fn folder(name: &str, user: &Path, sub: &str) -> PathBuf {
    env::var_os(name).map_or_else(|| user.join(sub), PathBuf::from)
}

pub fn data_dir(user: &Path) -> PathBuf {
    folder("MORFIN_DATA_DIR", user, "data")
}

pub fn mods_dir(user: &Path) -> PathBuf {
    folder("MORFIN_MODS_DIR", user, "mods")
}

fn location() -> Result<PathBuf> {
    Ok(user_dir()?.join("game.path"))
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

/// Remember a game folder once its build has been verified.
pub fn select(path: &Path) -> Result<()> {
    morfin_loader::windows::check_folder(path)?;
    store(&location()?, path)
}

pub fn choose() -> Result<bool> {
    let Some(path) = pick(false)? else {
        return Ok(false);
    };
    select(&path)?;
    Ok(true)
}

pub fn choose_mod() -> Result<Option<PathBuf>> {
    pick(true)
}

fn pick(file: bool) -> Result<Option<PathBuf>> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: the matching initialization succeeded on the calling thread
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: the modal picker and all COM objects stay on the window thread.
    // The shell owns the PIDL. GetDisplayName returns a caller-owned UTF-16 string.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let picker: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let options = picker.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        if file {
            picker.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: w!("Mods"),
                pszSpec: w!("*.dll;*.asi"),
            }])?;
            picker.SetTitle(w!("Select a mod"))?;
            picker.SetOptions(options | FOS_FILEMUSTEXIST)?;
        } else {
            picker.SetTitle(w!("Select the game folder"))?;
            picker.SetOptions(options | FOS_PICKFOLDERS)?;
        }
        if let Err(err) = picker.Show(Some(GetActiveWindow())) {
            if err.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(err.into());
        }
        let name = picker.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(path))
    }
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
