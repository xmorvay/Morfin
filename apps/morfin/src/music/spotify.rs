use super::{Duration, Instant};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows_future::{AsyncStatus, IAsyncOperation};

fn wait<T: windows::core::RuntimeType>(op: IAsyncOperation<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_millis(650);
    loop {
        match op.Status().ok()? {
            AsyncStatus::Completed => return op.GetResults().ok(),
            AsyncStatus::Started if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = op.Cancel();
                return None;
            }
        }
    }
}
fn matches_app(s: &str) -> bool {
    let id = s.to_ascii_lowercase();
    matches!(id.as_str(), "spotify.exe" | "spotify")
        || id.ends_with("\\spotify.exe")
        || (id.starts_with("spotifyab.spotifymusic_") && id.ends_with("!spotify"))
}
pub(super) struct Remote {
    session: Option<Session>,
    initialized: bool,
}
impl Remote {
    pub fn new() -> Self {
        // This worker owns its apartment for the lifetime of the session.
        Self {
            session: None,
            initialized: unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok(),
        }
    }
    fn find(&self) -> Option<Session> {
        if !self.initialized {
            return None;
        }
        let sessions = wait(Manager::RequestAsync().ok()?)?.GetSessions().ok()?;
        (0..sessions.Size().ok()?)
            .filter_map(|i| sessions.GetAt(i).ok())
            .find(|s| {
                s.SourceAppUserModelId()
                    .is_ok_and(|id| matches_app(&id.to_string_lossy()))
            })
    }
    pub fn play(&mut self) -> bool {
        let Some(s) = self.find() else { return false };
        if s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).ok() == Some(Status::Playing)
            || s.TryPlayAsync().ok().and_then(wait) == Some(true)
        {
            self.session = Some(s);

            true
        } else {
            false
        }
    }
    pub fn metadata(&self) -> Option<(String, String)> {
        let media = wait(self.session.as_ref()?.TryGetMediaPropertiesAsync().ok()?)?;
        let title = media.Title().ok()?.to_string_lossy();
        let artist = media.Artist().ok()?.to_string_lossy();
        Some((title, artist))
    }
    pub fn playing(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.GetPlaybackInfo().ok()?.PlaybackStatus().ok())
            == Some(Status::Playing)
    }
    pub fn pause(&mut self) -> bool {
        let ok = self
            .session
            .as_ref()
            .and_then(|s| wait(s.TryPauseAsync().ok()?))
            == Some(true);

        ok
    }
    pub fn skip(&self, back: bool) -> bool {
        self.session.as_ref().and_then(|s| {
            wait(
                if back {
                    s.TrySkipPreviousAsync()
                } else {
                    s.TrySkipNextAsync()
                }
                .ok()?,
            )
        }) == Some(true)
    }
    pub fn release(&mut self) {
        if self.playing() {
            self.pause();
        }
        self.session = None;
    }
}
impl Drop for Remote {
    fn drop(&mut self) {
        self.release();
        if self.initialized {
            unsafe { RoUninitialize() }
        }
    }
}
#[test]
fn target_only_spotify() {
    assert!(matches_app("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"));
    assert!(matches_app("Spotify.exe"));
    assert!(!matches_app("notspotify.exe"));
    assert!(!matches_app("chrome.exe"));
}
#[test]
#[ignore]
fn check_session() {
    let mut remote = Remote::new();
    assert!(remote.initialized);
    remote.session = remote.find();
    let metadata = remote.metadata();
    remote.session = None;
    println!(
        "Spotify metadata available = {}",
        metadata.is_some_and(|(t, a)| !t.is_empty() && !a.is_empty())
    );
}
