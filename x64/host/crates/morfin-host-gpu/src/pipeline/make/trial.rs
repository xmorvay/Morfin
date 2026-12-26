//! live shader trials, `MORFIN_SHADER_TRIAL=<dir>`: the replacements in the folder
//! (`<hash>.<stage>.dxil` and its declarations, as in `crate::shader_replace`) are built
//! beside the pipelines in use, again whenever a file changes, and take their place in every
//! other report. both arms then run in one session at one place, and each frame line and
//! `MORFIN_CARD_TIMES` list covers one arm. `arm.txt` in the folder with `package` or `trial`
//! holds that arm, for pictures. with `check` every draw a trial changes is drawn twice more
//! before it, with the package's code and the trial's, on the same data and writing nothing:
//! the pixels each covers are counted, and draws where they differ are reported. `self` counts
//! the package's code twice, which has to differ nowhere. with a `patched.txt` in the folder
//! its files are the translator's own output with changes to the code only, and keep the
//! translation's bindings.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, SystemTime};

use super::super::{CompileState, Shader};
use super::{HostPipeline, Pending, SHARED};
use crate::host::HostList;
use crate::query::Answers;

const ALTERNATE: u8 = 0;
const PACKAGE: u8 = 1;
const TRIAL: u8 = 2;
const CHECK: u8 = 3;
const SELF: u8 = 4;

/// words of a comparison's answers: the package's pixels, the trial's, and that the list has run.
const DONE: usize = 2;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ARM: AtomicU8 = AtomicU8::new(ALTERNATE);
static PIPELINES: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static COUNTING: Cell<Option<usize>> = const { Cell::new(None) };
}

struct Compared {
    pipeline: String,
    answers: Arc<Answers>,
}

static COMPARED: Mutex<Vec<Compared>> = Mutex::new(Vec::new());

type Program = (String, &'static str);

#[inline(always)]
pub(super) fn of(p: &Pending) -> Option<&HostPipeline> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let made = match ARM.load(Ordering::Relaxed) {
        CHECK | SELF => &p.counting[COUNTING.get()?],
        _ => &p.trial,
    };
    // SAFETY: only `build` stores here, and what it stores is never freed.
    unsafe { made.load(Ordering::Acquire).as_ref() }
}

/// whether this thread is drawing to count pixels.
pub(crate) fn counting() -> bool {
    COUNTING.get().is_some()
}

#[inline(always)]
pub(crate) fn comparing() -> bool {
    ACTIVE.load(Ordering::Relaxed) && matches!(ARM.load(Ordering::Relaxed), CHECK | SELF) && !counting()
}

/// draws `p`'s draw with both of its counting pipelines, if it has them.
pub(crate) fn compare(p: &Pending, list: &HostList, mut draw: impl FnMut()) {
    if p.counting.iter().any(|made| made.load(Ordering::Acquire).is_null()) || list.queries().open() {
        return;
    }
    let trial = usize::from(ARM.load(Ordering::Relaxed) == CHECK);
    let answers = Answers::new(DONE + 1);
    for (index, arm) in [(0, 0), (1, trial)] {
        crate::query::counted(list, &answers, index, || {
            COUNTING.set(Some(arm));
            draw();
            COUNTING.set(None);
        });
    }
    crate::query::mark(list, &answers, DONE as u32, 1);
    let mut compared = COMPARED.lock().unwrap_or_else(|e| e.into_inner());
    compared.push(Compared { pipeline: p.key.clone(), answers });
}

#[derive(Default)]
struct Tally {
    draws: u64,
    package: u64,
    trial: u64,
    differ: u64,
    lost: [u64; 2],
    grown: [u64; 2],
}

/// pixels at edges move with the rounding of the two codes.
fn differs([package, trial]: [u64; 2]) -> bool {
    package.abs_diff(trial) > 64 + package.max(trial) / 20
}

fn compared() {
    let mut tallies: HashMap<String, Tally> = HashMap::new();
    COMPARED.lock().unwrap_or_else(|e| e.into_inner()).retain(|c| {
        if c.answers.value(DONE) == 0 {
            // a list the title never sends drops its hold on the answers.
            return Arc::strong_count(&c.answers) > 1;
        }
        let pixels = [0, 1].map(|arm| c.answers.value(arm));
        let t = tallies.entry(c.pipeline.clone()).or_default();
        t.draws += 1;
        t.package += pixels[0];
        t.trial += pixels[1];
        t.differ += u64::from(differs(pixels));
        let worst = if pixels[0] > pixels[1] { &mut t.lost } else { &mut t.grown };
        if pixels[0].abs_diff(pixels[1]) > worst[0].abs_diff(worst[1]) {
            *worst = pixels;
        }
        false
    });
    for (pipeline, t) in tallies {
        tracing::info!(
            pipeline,
            draws = t.draws,
            differ = t.differ,
            package = t.package,
            trial = t.trial,
            lost = ?t.lost,
            grown = ?t.grown,
            "shader trial: pixels compared"
        );
    }
}

/// behind the frame line: names the arm the line covered and turns to the other.
pub(crate) fn report() {
    static START: Once = Once::new();
    START.call_once(|| {
        if let Some(dir) = std::env::var_os("MORFIN_SHADER_TRIAL").filter(|dir| !dir.is_empty()) {
            let dir = PathBuf::from(dir);
            let _ = std::thread::Builder::new().name("shader trial".to_owned()).spawn(move || watch(&dir));
        }
    });
    let pipelines = PIPELINES.load(Ordering::Relaxed);
    if pipelines == 0 {
        return;
    }
    let trial = match ARM.load(Ordering::Relaxed) {
        CHECK | SELF => return compared(),
        ALTERNATE => ACTIVE.fetch_xor(true, Ordering::Relaxed),
        arm => ACTIVE.swap(arm == TRIAL, Ordering::Relaxed),
    };
    tracing::info!(arm = if trial { "trial" } else { "package" }, pipelines, "shader trial: reported");
}

fn stamps(dir: &Path) -> Vec<(PathBuf, Option<SystemTime>, u64)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name() != "arm.txt")
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            meta.is_file().then(|| (entry.path(), meta.modified().ok(), meta.len()))
        })
        .collect();
    files.sort();
    files
}

fn arm(dir: &Path) -> u8 {
    match std::fs::read_to_string(dir.join("arm.txt")).unwrap_or_default().trim() {
        "package" => PACKAGE,
        "trial" => TRIAL,
        "check" => CHECK,
        "self" => SELF,
        _ => ALTERNATE,
    }
}

fn watch(dir: &Path) {
    let (mut last, mut loaded) = (Vec::new(), Vec::new());
    let mut set: Option<Set> = None;
    loop {
        let arm = arm(dir);
        if ARM.swap(arm, Ordering::Relaxed) != arm && arm != ALTERNATE {
            ACTIVE.store(arm != PACKAGE, Ordering::Relaxed);
        }
        let now = stamps(dir);
        // a file still being written changes between two looks.
        if now == last && now != loaded {
            set = Set::open(dir);
            loaded.clone_from(&now);
        }
        last = now;
        if let Some(set) = &mut set {
            set.build();
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

struct Set {
    files: &'static crate::shader_replace::Trial,
    shaders: HashMap<Program, Arc<Shader>>,
    seen: HashSet<usize>,
}

impl Set {
    fn open(dir: &Path) -> Option<Set> {
        for p in pipelines() {
            for made in p.counting.iter().chain([&p.trial]) {
                made.store(std::ptr::null_mut(), Ordering::Release);
            }
        }
        PIPELINES.store(0, Ordering::Relaxed);
        match crate::shader_replace::trial(dir) {
            // kept for good, as draws may still hold what is made from it.
            Ok(files) => {
                Some(Set { files: Box::leak(Box::new(files)), shaders: HashMap::new(), seen: HashSet::new() })
            }
            Err(why) => {
                tracing::warn!("shader trial: {why}");
                None
            }
        }
    }

    fn build(&mut self) {
        let before = PIPELINES.load(Ordering::Relaxed);
        for p in pipelines() {
            let used = |s: &Arc<Shader>| self.files.has(&s.hash, s.stage);
            if !matches!(p.made.get(), Some(Some(_))) || !p.shaders.iter().any(used) {
                continue;
            }
            if !self.seen.insert(Arc::as_ptr(&p) as usize) {
                continue;
            }
            let shaders: Vec<_> = p.shaders.iter().map(|s| if used(s) { self.shader(s) } else { s.clone() }).collect();
            let made = self.files.with(|| HostPipeline::new(&shaders, p.graphics_state(), p.base.is_some()));
            let replaced = shaders.iter().filter(|s| used(s)).all(|s| s.translated().is_some_and(|t| t.replaced));
            match made.filter(|_| replaced) {
                Some(made) => {
                    p.trial.store(Box::into_raw(Box::new(made)), Ordering::Release);
                    PIPELINES.fetch_add(1, Ordering::Relaxed);
                }
                None => tracing::warn!(?shaders, "shader trial: pipeline not made"),
            }
            self.count(&p, &shaders);
        }
        let now = PIPELINES.load(Ordering::Relaxed);
        if now != before {
            tracing::info!(pipelines = now, "shader trial: ready");
        }
    }

    /// the pair [`compare`] draws with, for a pipeline whose pixels store nothing themselves.
    fn count(&self, p: &Pending, shaders: &[Arc<Shader>]) {
        let Some(state) = p.graphics_state().filter(|_| p.base.is_none()).map(|state| state.counting()) else {
            return;
        };
        if shaders.iter().any(|s| s.translated().is_none_or(|t| t.stores || t.stores_images)) {
            return;
        }
        let package = HostPipeline::new(&p.shaders, Some(&state), false);
        let trial = self.files.with(|| HostPipeline::new(shaders, Some(&state), false));
        if let (Some(package), Some(trial)) = (package, trial) {
            for (place, made) in p.counting.iter().zip([package, trial]) {
                place.store(Box::into_raw(Box::new(made)), Ordering::Release);
            }
        } else {
            tracing::warn!(?shaders, "shader trial: counting pipelines not made");
        }
    }

    /// a second copy of `s`, outside the shared table, that translates to the trial's code.
    fn shader(&mut self, s: &Arc<Shader>) -> Arc<Shader> {
        self.shaders
            .entry((s.hash.clone(), s.stage))
            .or_insert_with(|| {
                Arc::new(Shader {
                    stage: s.stage,
                    hash: s.hash.clone(),
                    cull: s.cull,
                    container: s.container.clone(),
                    builder_spilled: Default::default(),
                    translated: Default::default(),
                    compile_started: CompileState::default(),
                    unreplaced: Default::default(),
                    quad: Default::default(),
                })
            })
            .clone()
    }
}

fn pipelines() -> Vec<Arc<Pending>> {
    let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.iter().flat_map(HashMap::values).cloned().collect()
}
