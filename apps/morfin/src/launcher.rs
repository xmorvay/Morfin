//! The launcher window. It shows the settings files and starts the host.
use crate::{
    checks, impact, library, mods,
    session::{self, Record, Shared},
    settings::{CONSOLE, GAME, LANGUAGE, SNOW, Settings, THEME, strings},
    upcoming,
};
use anyhow::{Context, Result, ensure};
use morfin_gui::{
    Activity, App, AppWindow, GraphicsHelp, GraphicsImpact, Ink, Locale, LogItem, ModEntry, Mods,
    Optimizer, Page, Privacy, ProfileItem, Reports, StepState, Theme, locale,
    slint::{
        self, CloseRequestResponse, ComponentHandle, ModelRc, SharedString, Timer, TimerMode,
        VecModel,
    },
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SPI_GETWORKAREA, SW_SHOWNORMAL, SystemParametersInfoW,
};

const POLL: Duration = Duration::from_millis(300);
const CLOSE_GRACE: Duration = Duration::from_secs(10);
const WIDTH: f32 = 1360.;
const HEIGHT: f32 = 860.;
const LOG_LEVELS: [&str; 3] = ["Everything", "Warnings", "Errors"];

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn severity(line: &str) -> i32 {
    let has = |words: &[&str]| words.iter().any(|word| line.contains(word));
    if has(&["[FAIL]", "ERROR", "error", "panicked", "exception"]) {
        2
    } else if has(&["[WARN]", "WARN", "warning"]) {
        1
    } else {
        0
    }
}

struct Launcher {
    settings: Settings,
    user: PathBuf,
    record: Record,
    session: Shared,
    log: PathBuf,
    started: Instant,
    shown: u64,
    stop_at: Option<Instant>,
    quit: bool,
}

impl Launcher {
    fn open(preview: bool) -> Result<Self> {
        let user = if preview {
            PathBuf::new()
        } else {
            library::user_dir()?
        };
        Ok(Self {
            settings: Settings::open(preview)?,
            record: Record::load(&user.join("sessions.toml")),
            user,
            session: Shared::default(),
            log: PathBuf::new(),
            started: Instant::now(),
            shown: 0,
            stop_at: None,
            quit: false,
        })
    }

    fn show(&self, window: &AppWindow) {
        self.show_settings(window);
        self.show_record(window);
        self.show_mods(window);
        self.show_logs(window);
    }

    fn show_settings(&self, window: &AppWindow) {
        let app = window.global::<App>();
        let settings = &self.settings;
        let series_x = settings.series_x();
        app.set_ready(settings.preview || settings.folder.is_some());
        app.set_console_mode(series_x as i32);
        let path = settings.bin.join("config.toml");
        app.set_config_exists(path.is_file());
        app.set_config_path(path.display().to_string().into());
        app.set_config_shown(path.display().to_string().into());
        app.set_steps(model(settings.steps()));
        app.set_steps_installed(
            settings
                .steps()
                .iter()
                .filter(|step| step.state == StepState::Done)
                .count() as i32,
        );
        app.set_places(model(settings.places()));
        let checks = checks::list(settings);
        let (mark, headline) = checks::summary(&checks);
        app.set_checks_mark(mark);
        app.set_headline(headline.into());
        app.set_checks(model(checks));
        show_theme(window, settings.theme());
        let ink = window.global::<Ink>();
        ink.set_snow(settings.profile.value(SNOW) != Some("false"));
        show_language(window, settings.profile.value(LANGUAGE).unwrap_or(""));
        self.show_list(window);
    }

    fn show_list(&self, window: &AppWindow) {
        let app = window.global::<App>();
        let query = app.get_settings_query().trim().to_lowercase();
        let group = app.get_group();
        let items: Vec<_> = self
            .settings
            .items()
            .into_iter()
            .filter(|(name, item)| {
                if query.is_empty() {
                    return group == *name;
                }
                [&item.title, &item.help, &item.section]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&query))
            })
            .map(|(name, mut item)| {
                if !query.is_empty() {
                    item.section = format!("{name} · {}", item.section).into();
                }
                item
            })
            .collect();
        app.set_settings_searching(!query.is_empty());
        app.set_group_reset(query.is_empty() && items.iter().any(|item| item.resettable));
        app.set_settings(model(items));
    }

    fn show_record(&self, window: &AppWindow) {
        let app = window.global::<App>();
        let record = &self.record;
        let when = session::log_time(&record.last_log);
        let (played, count) = session::played(record.seconds);
        app.set_play_time(played.into());
        app.set_play_time_value(count.into());
        app.set_has_last(when.is_some());
        app.set_last_bad(record.error.is_some());
        app.set_last_detail(match &record.error {
            Some(error) => error.into(),
            None => "The title closed normally.".into(),
        });
        app.set_last_started(when.clone().unwrap_or_default().into());
        app.set_last_played(when.unwrap_or_else(|| "Never".into()).into());
    }

    fn mods_dir(&self) -> PathBuf {
        library::mods_dir(&self.user)
    }

    fn show_mods(&self, window: &AppWindow) {
        let view = window.global::<Mods>();
        let found = if self.settings.preview {
            Vec::new()
        } else {
            mods::list(&self.mods_dir())
        };
        let on: Vec<_> = found.iter().filter(|item| item.enabled).collect();
        view.set_installed_count(found.len() as i32);
        view.set_enabled_count(on.len() as i32);
        view.set_enabled_name(match on.as_slice() {
            [only] => only.title.clone(),
            _ => SharedString::new(),
        });
        view.set_no_files(found.is_empty());
        view.set_modded(!on.is_empty());
        view.set_folder(self.mods_dir().display().to_string().into());
        let query = view.get_query().trim().to_lowercase();
        let items: Vec<ModEntry> = found
            .into_iter()
            .filter(|item| item.title.to_lowercase().contains(&query))
            .collect();
        let chosen = view.get_chosen().file;
        let chosen = items.iter().find(|item| item.file == chosen);
        view.set_chosen(chosen.or(items.first()).cloned().unwrap_or_default());
        view.set_items(model(items));
    }

    fn show_logs(&self, window: &AppWindow) {
        let app = window.global::<App>();
        if self.settings.preview {
            return;
        }
        let dir = self.user.join("logs");
        let mut logs = Vec::new();
        if app.get_activity() == Activity::Playing {
            logs.push(LogItem {
                name: "Current session".into(),
                when: "Running".into(),
                live: true,
                path: SharedString::new(),
            });
        }
        for path in session::logs(&dir) {
            if app.get_activity() == Activity::Playing && path == self.log {
                continue;
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            logs.push(LogItem {
                name: "Session".into(),
                when: session::log_time(&name).unwrap_or_default().into(),
                live: false,
                path: path.display().to_string().into(),
            });
        }
        for (name, path) in [
            ("Crashes", self.settings.ini.with_file_name("crashes.log")),
            ("Stalls", library::data_dir(&self.user).join("stalls.log")),
        ] {
            if let Ok(info) = path.metadata() {
                logs.push(LogItem {
                    name: name.into(),
                    when: format!("{} KB", info.len().div_ceil(1024)).into(),
                    live: false,
                    path: path.display().to_string().into(),
                });
            }
        }
        app.set_logs_folder(if dir.is_dir() {
            dir.display().to_string().into()
        } else {
            SharedString::new()
        });
        let open = app.get_log();
        let kept = logs
            .iter()
            .find(|log| log.live == open.live && log.path == open.path);
        let next = kept.or(logs.first()).cloned().unwrap_or_default();
        app.set_logs(model(logs));
        self.open_log(window, next);
    }

    fn open_log(&self, window: &AppWindow, log: LogItem) {
        let app = window.global::<App>();
        app.set_log(log);
        app.set_log_source(app.get_log_source() + 1);
        self.show_log(window);
    }

    fn show_log(&self, window: &AppWindow) {
        let app = window.global::<App>();
        let log = app.get_log();
        let (text, cut) = if log.live {
            (session::lock(&self.session).log.clone(), false)
        } else if log.path.is_empty() {
            (String::new(), false)
        } else {
            match session::read_log(Path::new(log.path.as_str())) {
                Ok(found) => found,
                Err(err) => {
                    app.set_log_text(SharedString::new());
                    app.set_log_status(format!("Could not open the log: {err}").into());
                    return;
                }
            }
        };
        let query = app.get_log_query().trim().to_lowercase();
        let level = app.get_log_level();
        if query.is_empty() && level == 0 {
            app.set_log_text(text.into());
            let status = if cut {
                "Showing the end of a long log."
            } else {
                ""
            };
            app.set_log_status(status.into());
            return;
        }
        let lines: Vec<_> = text
            .lines()
            .filter(|line| severity(line) >= level && line.to_lowercase().contains(&query))
            .collect();
        app.set_log_status(format!("{} of {} lines", lines.len(), text.lines().count()).into());
        app.set_log_text(lines.join("\n").into());
    }

    fn apply(&mut self, window: &AppWindow, change: impl FnOnce(&mut Settings) -> Result<()>) {
        let app = window.global::<App>();
        app.set_message(SharedString::new());
        if let Err(err) = change(&mut self.settings).and_then(|()| self.settings.reload()) {
            app.set_message(format!("Could not save the setting: {err:#}").into());
        }
        self.show_settings(window);
    }

    fn apply_mod(&mut self, window: &AppWindow, change: impl FnOnce(&Path) -> Result<()>) {
        if let Err(err) = change(&self.mods_dir()) {
            let app = window.global::<App>();
            app.set_message(format!("Could not change the mod: {err:#}").into());
        }
        self.show_mods(window);
    }

    fn start(&mut self, window: &AppWindow, with_mods: bool) -> Result<()> {
        self.settings.reload()?;
        let folder = self
            .settings
            .folder
            .clone()
            .context("Game files moved. Choose the folder again.")?;
        ensure!(
            self.settings.bin.join("Morfin.exe").is_file(),
            "Install the full package to restore Morfin.exe."
        );
        self.log = session::new_log(&self.user.join("logs"))?;
        self.session = session::start(folder, self.settings.mode, with_mods, &self.log)?;
        self.started = Instant::now();
        self.shown = 0;
        self.stop_at = None;
        let app = window.global::<App>();
        app.set_activity(Activity::Playing);
        app.set_stopping(false);
        app.set_force_available(false);
        app.set_log(LogItem {
            live: true,
            ..Default::default()
        });
        self.show_logs(window);
        Ok(())
    }

    fn stop(&mut self, window: &AppWindow, force: bool) {
        let mut session = session::lock(&self.session);
        session.cancelled = true;
        if let Some(id) = session.host {
            session::close_host(id, force);
        }
        self.stop_at.get_or_insert_with(Instant::now);
        let app = window.global::<App>();
        app.set_stopping(true);
        app.set_force_available(false);
    }

    /// Returns true once the session has ended.
    fn poll(&mut self, window: &AppWindow) -> bool {
        let app = window.global::<App>();
        let (revision, finished) = {
            let mut session = session::lock(&self.session);
            (session.revision, session.finished.take())
        };
        let Some(result) = finished else {
            if revision != self.shown && app.get_page() == Page::Logs && app.get_log().live {
                self.shown = revision;
                self.show_log(window);
            }
            app.set_force_available(self.stop_at.is_some_and(|at| at.elapsed() >= CLOSE_GRACE));
            return false;
        };
        let seconds = self.started.elapsed().as_secs();
        let name = self.log.file_name().unwrap_or_default();
        self.record = Record {
            seconds: self.record.seconds + seconds,
            last_seconds: seconds,
            last_log: name.to_string_lossy().into_owned(),
            error: result.err(),
        };
        if let Err(err) = self.record.save(&self.user.join("sessions.toml")) {
            app.set_message(format!("Could not save the play time: {err:#}").into());
        }
        if self.record.error.is_some() {
            app.set_message("The game ended with an error. The log has the details.".into());
        }
        app.set_activity(Activity::Idle);
        app.set_stopping(false);
        app.set_force_available(false);
        if app.get_log().live {
            app.set_log(LogItem {
                path: self.log.display().to_string().into(),
                ..Default::default()
            });
        }
        if self.quit {
            let _ = slint::quit_event_loop();
        }
        let _ = self.settings.reload();
        self.show(window);
        true
    }
}

fn system_parameter<T: Default>(action: u32) -> Option<T> {
    let mut value = T::default();
    // SAFETY: each caller names an SPI_GET action and the type it writes.
    let ok = unsafe { SystemParametersInfoW(action, 0, (&raw mut value).cast(), 0) };
    (ok != 0).then_some(value)
}

fn open_path(path: &str) {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: both strings are terminated and live for the call.
    unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::w!("open"),
            windows::core::PCWSTR(wide.as_ptr()),
            None,
            None,
            windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD(SW_SHOWNORMAL),
        );
    }
}

fn prepare(window: &AppWindow) {
    let app = window.global::<App>();
    let groups = upcoming::GROUPS;
    app.set_title_groups(groups.len() as i32);
    app.set_groups(strings(groups.iter().map(|(name, _)| (*name).to_owned())));
    app.set_group(groups[0].0.into());
    app.set_group_index(0);
    app.set_log_levels(strings(LOG_LEVELS.map(str::to_owned)));
    app.set_profile("default".into());
    app.set_profiles(model(vec![ProfileItem {
        name: "default".into(),
        colour: slint::Color::from_rgb_u8(0xd1, 0x14, 0x30),
        active: true,
        overrides: 0,
    }]));
    if let Some(gpu) = checks::gpu() {
        app.set_gpus(strings([gpu.name.clone()]));
    }
    app.set_has_install(true);
    app.set_installed(env!("CARGO_PKG_VERSION").into());
    // Gives the card its "Check again" button, which opens the releases page.
    app.set_up_to_date(true);
    app.set_update_message("Updates are published on GitHub".into());
    app.set_achievements_count("0 / 0".into());
    app.set_photo_count("0".into());
    window.global::<GraphicsHelp>().on_lookup(|key| {
        impact::lookup(&key).map_or_else(GraphicsImpact::default, |found| GraphicsImpact {
            visual: found.visual.into(),
            performance: found.performance.into(),
        })
    });
    // Nothing is shared from this build, so the pages that need it stay on their explanation.
    window.global::<Privacy>().set_blocked(true);
    let speech = window.global::<Locale>();
    speech.on_lookup(|code, source| locale::lookup(&code, &source).into());
    speech.on_fill(|text, name, value| locale::fill(&text, &name, &value).into());
    app.set_languages(strings(
        std::iter::once("System language".to_owned()).chain(
            locale::languages()
                .iter()
                .map(|language| language.name.clone()),
        ),
    ));
}

fn show_language(window: &AppWindow, code: &str) {
    window
        .global::<Locale>()
        .set_language(locale::chosen(code).code.into());
    let index = locale::languages()
        .iter()
        .position(|language| !code.is_empty() && language.code == code);
    window
        .global::<App>()
        .set_language_index(index.map_or(0, |index| index as i32 + 1));
}

// The window runs the fade itself once it sees where it starts from.
fn show_theme(window: &AppWindow, theme: Theme) {
    let ink = window.global::<Ink>();
    if ink.get_theme() != theme && ink.get_motion() && window.window().is_visible() {
        if theme == ink.get_from_theme() && ink.get_fade() == 0. {
            ink.set_fade(1.);
        } else {
            ink.set_from_theme(ink.get_theme());
            ink.set_fade(0.);
        }
    }
    ink.set_theme(theme);
}

/// Sized so a 1080p screen shows the interface at 83%, and larger screens in proportion.
fn fit_scale() {
    // SAFETY: an all-zero DEVMODEW is valid once its size is set, and the call only fills it.
    let height = unsafe {
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode);
        mode.dmPelsHeight
    };
    if height == 0 || std::env::var_os("SLINT_SCALE_FACTOR").is_some() {
        return;
    }
    let scale = (height as f32 / 1300.).clamp(0.75, 2.);
    // SAFETY: called before the window and any other thread exist.
    unsafe { std::env::set_var("SLINT_SCALE_FACTOR", scale.to_string()) };
}

fn place(window: &AppWindow) {
    let Some(work) = system_parameter::<windows_sys::Win32::Foundation::RECT>(SPI_GETWORKAREA)
    else {
        return;
    };
    let scale = window.window().scale_factor();
    let (w, h) = (
        (work.right - work.left) as f32,
        (work.bottom - work.top) as f32,
    );
    let size = slint::PhysicalSize::new(
        (WIDTH * scale).min(w * 0.94) as u32,
        (HEIGHT * scale).min(h * 0.9) as u32,
    );
    window.window().set_size(size);
    window.window().set_position(slint::PhysicalPosition::new(
        work.left + (w as i32 - size.width as i32) / 2,
        work.top + (h as i32 - size.height as i32) / 2,
    ));
}

/// Open the window. A folder dropped on the launcher becomes the game folder.
pub fn run(dropped: Option<PathBuf>) -> Result<()> {
    fit_scale();
    let window = AppWindow::new()?;
    prepare(&window);
    let animate = system_parameter::<i32>(SPI_GETCLIENTAREAANIMATION).is_none_or(|on| on != 0);
    window.global::<Ink>().set_motion(animate);
    if let Some(folder) = dropped
        && let Err(err) = library::select(&folder)
    {
        folder_error(&window, &err);
    }
    let state = Rc::new(RefCell::new(Launcher::open(false)?));
    state.borrow().show(&window);
    connect(&window, &state);
    // A slow first frame would eat into the opening, so it starts once that frame is on screen.
    let weak = window.as_weak();
    let mut waiting = true;
    let notified = window.window().set_rendering_notifier(move |state, _| {
        if waiting && matches!(state, slint::RenderingState::AfterRendering) {
            waiting = false;
            let weak = weak.clone();
            slint::Timer::single_shot(Duration::ZERO, move || weak.unwrap().invoke_play_intro());
        }
    });
    window.show()?;
    place(&window);
    window.window().set_maximized(true);
    if notified.is_err() {
        window.invoke_play_intro();
    }
    slint::run_event_loop_until_quit()?;
    Ok(())
}

const RELEASES: &str = "https://github.com/xmorvay/Morfin/releases";

// The window keeps every control of the PengVIn launcher. These have nothing behind them on Windows yet.
fn explain_missing(window: &AppWindow) {
    let app = window.global::<App>();
    app.on_update(|| open_path(RELEASES));
    app.on_check_updates(|| open_path(RELEASES));
    macro_rules! missing {
        ($view:ty, $text:expr, $($name:ident($($arg:tt),*)),+ $(,)?) => {$(
            window.global::<$view>().$name({
                let weak = window.as_weak();
                move |$($arg),*| weak.unwrap().global::<App>().set_message($text.into())
            });
        )+};
    }
    missing!(
        App,
        "Profiles are not available on Windows yet.",
        on_create_profile(_)
    );
    missing!(
        App,
        "This is not available on Windows yet.",
        on_add_to_steam(_, _),
        on_add_shortcut(),
        on_export_settings(),
        on_import_settings(),
        on_import_saves(),
        on_benchmark(),
        on_record_frames(_),
        on_open_photos(),
        on_open_populate_achievements(),
        on_ask_reset_achievements(),
        on_toggle_achievements_edit(),
        on_edit_bindings(),
        on_set_christmas_splash(_),
        on_toggle_diagnostics(_),
    );
    missing!(
        App,
        "Run MorfinSetup.exe next to the launcher to install the NVIDIA components.",
        on_setup(_),
    );
    missing!(
        App,
        "New versions are on the Morfin releases page on GitHub.",
        on_set_update_notice(_),
        on_set_unstable_updates(_),
        on_set_update_source(_, _, _, _),
    );
    missing!(
        Optimizer,
        "This is not available on Windows yet.",
        on_open()
    );
    missing!(
        Privacy,
        "Morfin does not share anything.",
        on_set_blocked(_),
        on_allow(_, _)
    );
    missing!(
        Reports,
        "Reports are not available in Morfin.",
        on_start(),
        on_submit()
    );
    missing!(
        Mods,
        "This is not available on Windows yet.",
        on_browser_open(),
        on_choose_folder(),
    );
}

fn folder_error(window: &AppWindow, err: &anyhow::Error) {
    let app = window.global::<App>();
    app.set_message(format!("Choose a 1.0.2.1 game folder. {err:#}").into());
}

fn connect(window: &AppWindow, state: &Rc<RefCell<Launcher>>) {
    let (app, mod_view) = (window.global::<App>(), window.global::<Mods>());
    let timer = Rc::new(Timer::default());
    // Each callback borrows the launcher once and never re-enters another.
    macro_rules! on {
        ($view:ident, $name:ident, |$launcher:ident, $window:ident $(, $arg:ident)*| $body:expr) => {
            $view.$name({
                let (state, weak) = (state.clone(), window.as_weak());
                move |$($arg),*| {
                    let $window = weak.unwrap();
                    let $launcher = &mut *state.borrow_mut();
                    $body
                }
            })
        };
    }
    on!(app, on_choose, |launcher, window, key, index| launcher
        .apply(&window, |s| s.choose(&key, index as usize)));
    on!(app, on_set_switch, |launcher, window, key, on| launcher
        .apply(&window, |s| s.choose(&key, on as usize)));
    on!(app, on_select_console, |launcher, window, index| launcher
        .apply(&window, |s| s.choose(CONSOLE, index as usize)));
    on!(app, on_set_theme, |launcher, window, theme| {
        let raw = match theme {
            Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::Original => "original",
            Theme::Christmas => "christmas",
        };
        launcher.apply(&window, |s| s.write(THEME, raw))
    });
    on!(app, on_select_group, |launcher, window, group| {
        let app = window.global::<App>();
        app.set_settings_query(SharedString::new());
        let index = slint::Model::iter(&app.get_groups()).position(|name| name == group);
        app.set_group_index(index.map_or(-1, |index| index as i32));
        app.set_group(group);
        launcher.apply(&window, |_| Ok(()))
    });
    on!(app, on_clear, |launcher, window, key| launcher
        .apply(&window, |s| s.clear(&key)));
    on!(app, on_search_settings, |launcher, window, _query| launcher
        .show_list(&window));
    on!(app, on_set_text, |launcher, window, key, value| {
        if key == GAME {
            match library::select(Path::new(value.as_str())) {
                Ok(()) => launcher.apply(&window, |_| Ok(())),
                Err(err) => folder_error(&window, &err),
            }
        }
    });
    on!(app, on_reset_group, |launcher, window| {
        let items = window.global::<App>().get_settings();
        let keys: Vec<_> = slint::Model::iter(&items)
            .filter(|item| item.resettable)
            .map(|item| item.key)
            .collect();
        launcher.apply(&window, |s| keys.iter().try_for_each(|key| s.clear(key)))
    });
    on!(app, on_set_language, |launcher, window, index| {
        let code = (index as usize)
            .checked_sub(1)
            .map(|index| locale::languages()[index].code);
        launcher.apply(&window, |s| match code {
            Some(code) => s.write(LANGUAGE, code),
            None => s.clear(LANGUAGE),
        })
    });
    on!(app, on_set_snow, |launcher, window, on| launcher
        .apply(&window, |s| s
            .write(SNOW, if on { "true" } else { "false" })));
    on!(app, on_refresh, |launcher, window| launcher
        .apply(&window, |_| Ok(())));
    app.on_open_checks({
        let weak = window.as_weak();
        move || weak.unwrap().global::<App>().set_checks_open(true)
    });
    app.on_open_setup({
        let weak = window.as_weak();
        move || weak.unwrap().global::<App>().set_setup_open(true)
    });
    app.on_open_achievements({
        let weak = window.as_weak();
        move || weak.unwrap().global::<App>().set_achievements_open(true)
    });
    app.on_close_achievements({
        let weak = window.as_weak();
        move || weak.unwrap().global::<App>().set_achievements_open(false)
    });
    on!(app, on_navigate, |launcher, window, page| {
        window.global::<App>().set_page(page);
        match page {
            Page::Logs => launcher.show_logs(&window),
            Page::Mods => launcher.show_mods(&window),
            _ => {}
        }
    });
    on!(app, on_open_run_log, |launcher, window| {
        let app = window.global::<App>();
        let dir = launcher.user.join("logs");
        let last = dir.join(&launcher.record.last_log);
        app.set_log(LogItem {
            path: last.display().to_string().into(),
            ..Default::default()
        });
        app.set_page(Page::Logs);
        launcher.show_logs(&window)
    });
    on!(app, on_open_log, |launcher, window, log| launcher
        .open_log(&window, log));
    on!(app, on_filter_log, |launcher, window, level| {
        window.global::<App>().set_log_level(level);
        let log = window.global::<App>().get_log();
        launcher.open_log(&window, log)
    });
    on!(app, on_search_log, |launcher, window, _query| {
        let log = window.global::<App>().get_log();
        launcher.open_log(&window, log)
    });
    on!(mod_view, on_filter, |launcher, window| launcher
        .show_mods(&window));
    on!(mod_view, on_refresh, |launcher, window| launcher
        .show_mods(&window));
    on!(mod_view, on_toggle, |launcher, window, file, on| launcher
        .apply_mod(&window, |dir| mods::toggle(dir, &file, on)));
    on!(mod_view, on_browse, |launcher, window, _file| launcher
        .apply_mod(&window, |dir| {
            std::fs::create_dir_all(dir)?;
            open_path(&dir.display().to_string());
            Ok(())
        }));
    mod_view.on_install({
        let (state, weak) = (state.clone(), window.as_weak());
        move || {
            let window = weak.unwrap();
            let picked = library::choose_mod();
            state.borrow_mut().apply_mod(&window, |dir| match picked? {
                Some(path) => mods::install(dir, &path),
                None => Ok(()),
            });
        }
    });
    on!(app, on_stop, |launcher, window| launcher
        .stop(&window, false));
    on!(app, on_force_stop, |launcher, window| launcher
        .stop(&window, true));
    app.on_open(|path| open_path(&path));
    let choose_game = Rc::new({
        let (state, weak) = (state.clone(), window.as_weak());
        move || {
            let window = weak.unwrap();
            match library::choose() {
                Ok(false) => {}
                Ok(true) => state.borrow_mut().apply(&window, |_| Ok(())),
                Err(err) => folder_error(&window, &err),
            }
        }
    });
    app.on_choose_game({
        let choose_game = choose_game.clone();
        move || choose_game()
    });
    app.on_choose_path(move |key| {
        if key == GAME {
            choose_game();
        }
    });
    let play = Rc::new({
        let (state, weak) = (state.clone(), window.as_weak());
        move |with_mods: bool| {
            let window = weak.unwrap();
            let app = window.global::<App>();
            if app.get_activity() == Activity::Playing {
                return;
            }
            app.set_message(SharedString::new());
            if let Err(err) = state.borrow_mut().start(&window, with_mods) {
                app.set_message(format!("{err:#}").into());
                return;
            }
            let (state, weak) = (state.clone(), window.as_weak());
            let ticking = Rc::downgrade(&timer);
            timer.start(TimerMode::Repeated, POLL, move || {
                if state.borrow_mut().poll(&weak.unwrap())
                    && let Some(timer) = ticking.upgrade()
                {
                    timer.stop();
                }
            });
        }
    });
    app.on_play({
        let play = play.clone();
        move || play(true)
    });
    mod_view.on_launch(move |with_mods| play(with_mods));
    window.on_minimize_requested(morfin_gui::window::minimize(window.as_weak()));
    explain_missing(window);
    // The host writes to pipes this process reads, so a running game keeps it alive.
    window.window().on_close_requested({
        let (state, weak) = (state.clone(), window.as_weak());
        move || {
            if weak.unwrap().global::<App>().get_activity() == Activity::Playing {
                state.borrow_mut().quit = true;
            } else {
                let _ = slint::quit_event_loop();
            }
            CloseRequestResponse::HideWindow
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use morfin_gui::Offscreen;

    // Set MORFIN_SNAPSHOTS to a folder to keep the images.
    #[test]
    fn every_page_draws() -> Result<()> {
        // The default stack of a new thread is too small for the generated constructor.
        std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn(draw)?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    fn draw() -> Result<()> {
        let (width, height) = (WIDTH as u32, HEIGHT as u32);
        let screen = Offscreen::new(width, height)?;
        let window = AppWindow::new()?;
        prepare(&window);
        window.global::<Ink>().set_motion(false);
        let app = window.global::<App>();
        let launcher = Launcher::open(true)?;
        launcher.show(&window);
        window.invoke_skip_intro();
        window.show()?;
        let folder = std::env::var_os("MORFIN_SNAPSHOTS").map(PathBuf::from);
        let mut seen = std::collections::HashSet::new();
        let mut check = |name: &str| -> Result<()> {
            screen.frame();
            let pixels = screen.frame();
            if let Some(folder) = &folder {
                image::save_buffer(
                    folder.join(format!("{name}.png")),
                    &pixels,
                    width,
                    height,
                    image::ColorType::Rgb8,
                )?;
            }
            assert!(seen.insert(pixels), "{name} looks like another page");
            Ok(())
        };
        check("home")?;
        app.set_checks_open(true);
        check("checks")?;
        app.set_checks_open(false);
        app.set_page(Page::Mods);
        check("mods")?;
        app.set_page(Page::Logs);
        check("logs")?;
        for (name, page) in [
            ("experiments", Page::Experiments),
            ("benchmark", Page::Benchmark),
            ("profiles", Page::Profiles),
            ("updates", Page::Updates),
            ("privacy", Page::Privacy),
            ("photos", Page::Photos),
        ] {
            app.set_page(page);
            check(name)?;
        }
        app.set_page(Page::Settings);
        for (index, group) in slint::Model::iter(&app.get_groups()).enumerate() {
            app.set_group(group.clone());
            app.set_group_index(index as i32);
            launcher.show_list(&window);
            check(&group.to_lowercase())?;
        }
        app.set_settings_section(1);
        check("appearance")?;
        app.set_page(Page::Home);
        for (name, theme) in [
            ("light", Theme::Light),
            ("dark", Theme::Dark),
            ("original", Theme::Original),
        ] {
            show_theme(&window, theme);
            check(name)?;
        }
        Ok(())
    }

    #[test]
    fn log_lines_are_sorted_by_severity() {
        assert_eq!(severity("[10:00:00] [ OK ] Game closed"), 0);
        assert_eq!(severity("[10:00:00] [WARN] Unresolved imports"), 1);
        assert_eq!(severity("Morfin.exe ended with an error"), 2);
    }
}
