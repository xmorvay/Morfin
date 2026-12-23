use std::path::PathBuf;

use morfin_heart::config::Installed;
use morfin_heart::paths::Place;

use crate::frame_rate::Interval;
use crate::resolution::{Fsr4, Output, RenderScale};
use crate::script_hook::Script;

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub output: Option<Output>,
    pub render_scale: Option<RenderScale>,
    pub fsr4: Fsr4,
    pub frame_interval: Interval,
    pub hold_watchdog: bool,
    /// frame generation is on: the script hook reads the title's camera for it.
    pub frame_generation: bool,
    pub separate_ui: bool,
    pub first_person: bool,
    pub asi: Option<Place>,
    pub discord: Option<crate::presence::Show>,
    pub script: Option<Script>,
    pub benchmark_session: Option<Place>,
    pub geometry_probe: Option<Place>,
    pub geometry_probe_verify_candidates: bool,
}

/// host session identity and completed export states.
#[derive(Debug, serde::Deserialize)]
pub struct SessionView {
    pub session_id: String,
    pub route_path: PathBuf,
    pub runs: Vec<SessionRun>,
}

#[derive(Debug, serde::Deserialize)]
pub struct SessionRun {
    pub run_id: String,
    pub state: SessionRunState,
    pub path: Option<PathBuf>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRunState {
    Saving,
    Saved,
    Failed,
}

static SETTINGS: Installed<Settings> = Installed::new();

pub fn install(settings: Settings) {
    SETTINGS.install(settings);
}

pub fn settings() -> &'static Settings {
    SETTINGS.get_or_install(Settings::default)
}

/// whether an ASI root is configured (`title.mods`): gates the always-on
/// loader deltas (TEB/TLS registration) so plain runs keep main's
/// historical behaviour. the ASI host (top stacked PR) reads the
/// same field for its root path.
pub fn asi_enabled() -> bool {
    settings()
        .asi
        .clone()
        .map(PathBuf::from)
        .is_some_and(|p| !p.as_os_str().is_empty())
}
