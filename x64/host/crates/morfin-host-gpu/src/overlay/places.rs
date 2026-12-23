//! each visible place has a latest view, at most one outstanding redraw
//! and a cached result (including "does not fit"). only presents request
//! redraws, so input polls between two frames coalesce.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};

use morfin_host_overlay::settings::{Row, Target};
use morfin_host_overlay::{Notice, PerfView, Point, SettingsView, Theme};
use super::copy::{self, Output, Pool, Prepared};
use super::fit::{self, Room};
use crate::host::Host;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Middle,
    Corner,
    Top,
    Alert,
    Sight,
    Signature,
}

// notices avoid the panels recorded before them. F10 has the advisor's
// information already and must stay above the non-interactive F9 panel.
pub(super) const PLACES: [Place; 6] = [
    Place::Sight, Place::Corner, Place::Top, Place::Alert, Place::Signature, Place::Middle,
];

enum Scene {
    Settings(SettingsView),
    Perf(PerfView),
    Notice(Notice),
    Sight,
    Signature,
}

struct Slot {
    scene: Arc<Scene>,
    pool: Arc<Mutex<Pool>>,
    pending: Option<Arc<Job>>,
    drawn: Option<Drawn>,
    presented: Option<Arc<Job>>,
}

pub(super) struct Job {
    scene: Arc<Scene>,
    output: Output,
    room: Room,
    pool: Arc<Mutex<Pool>>,
}

struct Drawn {
    job: Arc<Job>,
    panel: Option<Arc<Prepared>>,
}

static SLOTS: [Mutex<Option<Slot>>; PLACES.len()] = [const { Mutex::new(None) }; PLACES.len()];
static SHOWN: AtomicU32 = AtomicU32::new(0);

impl Place {
    fn slot(self) -> MutexGuard<'static, Option<Slot>> {
        SLOTS[self as usize].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn show(self, scene: Scene) {
        let mut guard = self.slot();
        let scene = Arc::new(scene);
        if let Some(slot) = guard.as_mut() {
            // ordinary settings changes (a drag in particular) can arrive
            // faster than a redraw, and so can samples on a busy machine.
            // let the redraw under way reach the screen unless its tab or
            // notice was replaced.
            let follows = match (&*slot.scene, &*scene) {
                (Scene::Settings(a), Scene::Settings(b)) => a.tab == b.tab,
                (Scene::Perf(_), Scene::Perf(_)) => true,
                _ => false,
            };
            if !follows {
                slot.pending = None;
            }
            slot.scene = scene;
        } else {
            *guard = Some(Slot {
                scene, pool: Arc::default(), pending: None, drawn: None, presented: None,
            });
            SHOWN.fetch_or(1 << self as u32, Ordering::Release);
        }
    }

    fn hide(self) {
        let previous = {
            let mut slot = self.slot();
            SHOWN.fetch_and(!(1 << self as u32), Ordering::Release);
            slot.take()
        };
        drop(previous);
    }

    pub(super) fn panel(self, host: &Host, output: Output, room: Room) -> Option<(Arc<Prepared>, Arc<Job>)> {
        let mut guard = self.slot();
        let slot = guard.as_mut()?;
        let room = if matches!(self, Self::Top | Self::Alert) { room } else { Room::default() };
        if let Some(job) = slot.request(output, room) {
            if matches!(self, Self::Middle | Self::Corner) && let Some(worker) = worker() {
                // a full channel already guarantees a scan of both slots.
                let _ = worker.try_send(());
            } else {
                // small notices, or a machine where thread creation failed.
                drop(guard);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.draw(host)))
                    .unwrap_or_else(|_| {
                        tracing::warn!("overlay: drawing panicked");
                        Ok(None)
                    });
                guard = self.slot();
                // another present may have replaced this request while we
                // were unlocked. never draw its result into this back buffer.
                if !guard.as_mut()?.finish(job, result) {
                    return None;
                }
            }
        }
        let drawn = guard.as_ref()?.drawn.as_ref()?;
        Some((drawn.panel.clone()?, drawn.job.clone()))
    }
}

impl Slot {
    fn request(&mut self, output: Output, room: Room) -> Option<Arc<Job>> {
        let current = |job: &Job| job.output == output && job.room == room;
        // while dragging a slider, let one in-flight raster finish. keep
        // the last visible panel until its replacement is ready, including
        // its exact pointer transform. never reuse it across a resize or move.
        let compatible = |job: &Job| job.output.size == output.size
            && job.output.position == output.position && job.room == room;
        if self.pending.as_ref().is_some_and(|job| compatible(job)) {
            return None;
        }
        self.pending = None;
        if let Some(drawn) = &self.drawn {
            if current(&drawn.job) && Arc::ptr_eq(&self.scene, &drawn.job.scene) {
                return None;
            }
            if !compatible(&drawn.job) || matches!(&*self.scene, Scene::Notice(_)) {
                self.drawn = None;
                self.presented = None;
            }
        }
        let job = Arc::new(Job { scene: self.scene.clone(), output, room, pool: self.pool.clone() });
        self.pending = Some(job.clone());
        Some(job)
    }

    fn finish(&mut self, job: Arc<Job>, result: Result<Option<Arc<Prepared>>, ()>) -> bool {
        // never publish an upload from a previous session, resize or corner.
        if self.pending.as_ref().is_none_or(|pending| !Arc::ptr_eq(pending, &job)) {
            return false;
        }
        self.pending = None;
        self.drawn = result.ok().map(|panel| Drawn { job, panel });
        if self.drawn.as_ref().is_none_or(|d| d.panel.is_none()) {
            self.presented = None;
        }
        true
    }
}

impl Job {
    /// a frame-generation list rejected by cadence never moves hit targets.
    pub fn presented(self: Arc<Self>) {
        if let Some(slot) = Place::Middle.slot().as_mut()
            && Arc::ptr_eq(&slot.pool, &self.pool)
        {
            slot.presented = Some(self);
        }
    }

    /// a failure to fit or a caught panic is cached. transient failures retry next present.
    fn draw(&self, host: &Host) -> Result<Option<Arc<Prepared>>, ()> {
        let size = self.output.size;
        let fit = match &*self.scene {
            Scene::Signature => {
                let Some((x, y, picture)) = morfin_host_overlay::signature::draw(size) else { return Ok(None) };
                let fit = fit::Fit { x, y, scale: 1.0, most: 0.0 };
                return copy::prepare(host, &self.pool, self.output, &picture, fit).map(Some).ok_or(());
            }
            Scene::Settings(_) => fit::settings(size, self.output.percent),
            Scene::Perf(view) => fit::corner(size, view.morfin_size(fit::panel_zoom(size.1, self.output.percent)), self.output.percent, self.output.position),
            Scene::Sight => {
                let n = sight::side(size.1);
                if size.0 < n || size.1 < n { return Ok(None); }
                Some(fit::Fit { x:(size.0-n)/2, y:(size.1-n)/2, scale:1., most:0. })
            }
            Scene::Notice(view) => fit::notice(size, self.room, view),
        };
        let Some(fit) = fit else { return Ok(None) };
        static THEME: OnceLock<Theme> = OnceLock::new();
        let theme = THEME.get_or_init(|| Theme::parse(&std::env::var("MORFIN_OVERLAY_THEME").unwrap_or_default()));
        let theme = &theme.for_opacity(self.output.opacity);
        let picture = match &*self.scene {
            Scene::Signature => unreachable!("prepared at native size"),
            Scene::Settings(view) => view.draw_with_opacity(theme, fit.scale, self.output.opacity),
            Scene::Perf(view) => view.draw_with_opacity(theme, fit.scale, self.output.opacity),
            Scene::Sight => {
                let n = sight::side(size.1);
                let (pixels, alpha) = (0..n*n).map(|p| sight::pixel(n,p%n,p/n)).unzip();
                morfin_host_overlay::Picture {width:n, height:n, pixels, alpha, corner:0}
            }
            Scene::Notice(view) => view.morfin_draw(theme, fit.scale, fit.most, self.output.opacity),
        };
        copy::prepare(host, &self.pool, self.output, &picture, fit).map(Some).ok_or(())
    }
}

fn worker() -> Option<&'static SyncSender<()>> {
    static WORKER: OnceLock<Option<SyncSender<()>>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (wake, requests) = mpsc::sync_channel(1);
        match std::thread::Builder::new().name("morfin-host-overlay".into()).spawn(move || draw_panels(requests)) {
            Ok(_) => Some(wake),
            Err(error) => {
                tracing::warn!(%error, "overlay: falling back to drawing on present");
                None
            }
        }
    }).as_ref()
}

fn draw_panels(requests: Receiver<()>) {
    while requests.recv().is_ok() {
        for place in [Place::Middle, Place::Corner] {
            let job = place.slot().as_ref().and_then(|s| s.pending.clone());
            let Some(job) = job else { continue };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                job.draw(crate::host::host().ok_or(())?)
            })).unwrap_or_else(|_| {
                tracing::warn!("overlay: drawing panicked");
                Ok(None)
            });
            if let Some(slot) = place.slot().as_mut() {
                slot.finish(job, result);
            }
        }
    }
}

pub fn show_settings(view: SettingsView) {
    Place::Middle.show(Scene::Settings(view));
}

/// a drag can retain the transform from its press even as F10 resizes.
#[derive(Clone, Copy)]
pub struct SettingsTransform {
    size: (u32, u32),
    fit: fit::Fit,
}

impl SettingsTransform {
    pub fn point(self, cursor: [f32; 2]) -> Point {
        self.fit.point(self.size, cursor)
    }
}

pub fn settings_transform() -> Option<SettingsTransform> {
    let output = Place::Middle.slot().as_ref()?.presented.as_ref()?.output;
    Some(SettingsTransform { size: output.size, fit: fit::settings(output.size, output.percent)? })
}

pub fn settings_point(cursor: [f32; 2]) -> Option<Point> {
    Some(settings_transform()?.point(cursor))
}

/// whether the latest view has the same control at `point` as the picture on
/// screen, so a replacement cannot receive a click meant for the old one.
pub fn settings_point_is_current(point: Point) -> bool {
    let (presented, latest) = {
        let guard = Place::Middle.slot();
        let Some(slot) = guard.as_ref() else { return false };
        let Some(presented) = slot.presented.clone() else { return false };
        (presented, slot.scene.clone())
    };
    if Arc::ptr_eq(&presented.scene, &latest) {
        return true;
    }
    let (Scene::Settings(old), Scene::Settings(new)) = (&*presented.scene, &*latest) else { return false };
    same_target(old, new, point)
}

fn same_target(old: &SettingsView, new: &SettingsView, point: Point) -> bool {
    if old.tab != new.tab {
        return false;
    }
    let target = old.target(point);
    if target != new.target(point) {
        return false;
    }
    // a setting can appear or disappear without changing the number of
    // rows. reset can also move to another selection at the same position.
    let row = match target {
        Some(Target::Reset) if old.selected == new.selected => old.selected,
        Some(Target::Reset) => return false,
        Some(Target::Row(i) | Target::Previous(i) | Target::Next(i) | Target::Switch(i)
            | Target::Slider(i, _) | Target::Press(i)) => i,
        _ => return true,
    };
    matches!((old.rows.get(row), new.rows.get(row)),
        (Some(Row::Setting(a)), Some(Row::Setting(b))) if a.label == b.label)
}

pub fn hide() {
    Place::Middle.hide();
}

pub(crate) fn show_perf(view: PerfView) {
    Place::Corner.show(Scene::Perf(view));
}

pub(crate) fn hide_corner() {
    Place::Corner.hide();
}

pub(crate) fn show_progress(notice: Notice) {
    Place::Top.show(Scene::Notice(notice));
}

pub(crate) fn hide_top() {
    Place::Top.hide();
}

pub(crate) fn show_notice(notice: Notice) {
    Place::Alert.show(Scene::Notice(notice));
}

pub(crate) fn hide_alert() {
    Place::Alert.hide();
}

/// the progress card is at the top of the picture.
pub(crate) fn top_shown() -> bool {
    SHOWN.load(Ordering::Acquire) & (1 << Place::Top as u32) != 0
}

pub(crate) fn menu_shown() -> bool {
    SHOWN.load(Ordering::Acquire) & (1 << Place::Middle as u32) != 0
}

pub(crate) fn shown() -> bool {
    SHOWN.load(Ordering::Acquire) != 0
}

pub(super) fn show_signature() {
    Place::Signature.show(Scene::Signature);
}

// the static credit never needs to start the card utilization sampler.
pub(crate) fn panels_shown() -> bool {
    SHOWN.load(Ordering::Acquire) & !(1 << Place::Signature as u32) != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::PanelPosition;

    #[test]
    fn points_follow_the_last_recorded_picture_and_notice_replaced_controls() {
        use morfin_host_overlay::settings::{Control, Setting};
        let mut view = SettingsView {
            version: String::new(), tabs: vec!["Graphics".into(), "Display".into()], tab: 0,
            limiter: None, fps: None, vram: None, selected: 0, scroll: 0.0,
            rows: vec![Row::Setting(Setting {
                label: "Shadows".into(), control: Control::Switch(false), changed: false, tag: None,
            })],
            info: Default::default(), status: None, hints: vec![], hover: None,
        };
        let output = Output {
            size: (1901, 1067), percent: 85, opacity: 80, position: PanelPosition::TopLeft,
        };
        let fit = fit::settings(output.size, output.percent).unwrap();
        let cursor = |p: Point| [
            (fit.x as f32 + p.x * fit.scale) / output.size.0 as f32,
            (fit.y as f32 + p.y * fit.scale) / output.size.1 as f32,
        ];
        let at = (0..640).map(|y| Point::new(100.0, y as f32 + 0.5))
            .find(|&p| view.target(p) == Some(Target::Row(0))).unwrap();
        show_settings(view.clone());
        assert!(settings_point(cursor(at)).is_none());
        {
            let mut guard = Place::Middle.slot();
            let slot = guard.as_mut().unwrap();
            slot.presented = slot.request(output, Room::default());
        }
        let press = settings_transform().unwrap();
        let p = settings_point(cursor(at)).unwrap();
        assert_eq!(view.target(p), Some(Target::Row(0)));
        view.hover = Some(Target::Row(0));
        show_settings(view.clone());
        assert!(settings_point_is_current(p));
        let Row::Setting(row) = &mut view.rows[0] else { unreachable!() };
        row.label = "Reflections".into();
        show_settings(view);
        assert!(!settings_point_is_current(p));
        assert_eq!(settings_point(cursor(at)), Some(p), "a drag or the wheel goes on");
        let resized = {
            let mut guard = Place::Middle.slot();
            let slot = guard.as_mut().unwrap();
            slot.pending = None;
            slot.request(Output { percent: 115, ..output }, Room::default()).unwrap()
        };
        assert_eq!(settings_point(cursor(at)), Some(p));
        resized.presented();
        assert_ne!(settings_point(cursor(at)), Some(p));
        assert_eq!(press.point(cursor(at)), p, "the original track stays captured");
        hide();
        assert!(settings_point(cursor(at)).is_none());
        assert!(!settings_point_is_current(p));
    }

    #[test]
    fn unfit_views_stay_cached_until_scene_output_or_room_changes() {
        let scene = || Arc::new(Scene::Perf(PerfView::default()));
        let mut slot = Slot {
            scene: scene(), pool: Arc::default(), pending: None, drawn: None, presented: None,
        };
        let small = Output {
            size: (160, 90), percent: 100, opacity: 80, position: PanelPosition::TopLeft,
        };
        let room = Room::default();
        let first = slot.request(small, room).unwrap();
        assert!(slot.request(small, room).is_none());
        slot.finish(first, Ok(None));
        assert!(slot.request(small, room).is_none());
        slot.scene = scene();
        let stale = slot.request(small, room).unwrap();
        let large = Output { size: (1920, 1080), ..small };
        let next = slot.request(large, room).unwrap();
        assert!(!slot.finish(stale, Ok(None)));
        assert!(slot.drawn.is_none());
        assert!(slot.request(large, room).is_none());
        slot.finish(next, Ok(None));
        let changed = Room { top_bottom: 200, ..room };
        let retry = slot.request(large, changed).unwrap();
        slot.finish(retry, Err(()));
        assert!(slot.request(large, changed).is_some());
    }

    #[test]
    fn redraws_coalesce_live_edits_without_starving_the_worker() {
        let mut slot = Slot {
            scene: Arc::new(Scene::Perf(PerfView::default())), pool: Arc::default(),
            pending: None, drawn: None, presented: None,
        };
        let room = Room::default();
        let base = Output { size: (1920, 1080), percent: 100, opacity: 80, position: PanelPosition::TopLeft };
        for output in [base, Output { percent: 75, ..base }, Output { opacity: 40, ..base },
            Output { position: PanelPosition::TopRight, ..base }]
        {
            let job = slot.request(output, room).unwrap();
            assert!(slot.request(Output { percent: 115, ..output }, room).is_none());
            assert!(slot.finish(job, Ok(None)));
            assert!(slot.request(output, room).is_none());
        }
    }
}

#[path = "../../../../../../x64/vk/src/hud/sight.rs"]
mod sight;

fn sight_mode_store() -> &'static std::sync::atomic::AtomicU8 {
    static MODE: OnceLock<std::sync::atomic::AtomicU8> = OnceLock::new();
    MODE.get_or_init(|| {
        let saved = dot_file().and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|s| s.trim().parse::<u8>().ok()).filter(|v| *v<=sight::AIM_FIRE);
        let mode = match std::env::var("MORFIN_DOT").as_deref() {
            Ok("off" | "0") => sight::OFF,
            Ok("aim" | "1") => sight::AIM,
            Ok("fire" | "2") => sight::AIM_FIRE,
            _ => saved.unwrap_or(sight::AIM_FIRE)
        };
        std::sync::atomic::AtomicU8::new(mode)
    })
}

fn dot_file() -> Option<std::path::PathBuf> {
    std::env::var_os("MORFIN_DATA_DIR").map(|d| std::path::PathBuf::from(d).join("morfin-dot.txt"))
}
pub fn sight_mode() -> u8 {
    sight_mode_store().load(Ordering::Relaxed)
}
pub fn set_sight_mode(mode: u8) {
    if mode>sight::AIM_FIRE {return;}
    sight_mode_store().store(mode, Ordering::Relaxed);
    if let Some(path) = dot_file() {
        if let Err(error) = std::fs::write(path,mode.to_string()) {
            tracing::warn!(%error, "Cannot persist Morfin sight option");
        }
    }
}

pub fn update_sight(in_game: impl FnOnce() -> bool, aim: bool, fire: bool) {
    static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    thread_local! { static STATE: std::cell::RefCell<sight::Visibility> = Default::default(); }
    if !(aim || fire || HELD.load(Ordering::Relaxed)) { return; }
    let active = STATE.with_borrow_mut(|v|v.visible(sight_mode(), in_game(), aim, fire, std::time::Instant::now()));
    if HELD.swap(active, Ordering::Relaxed) == active { return; }
    if active { Place::Sight.show(Scene::Sight) } else { Place::Sight.hide() }
}
