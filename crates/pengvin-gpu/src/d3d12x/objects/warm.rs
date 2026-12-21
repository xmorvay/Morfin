//! The stage objects a run of the title makes are listed beside their stored binaries, and the
//! next run makes the listed ones from those binaries on worker threads while the title starts.
//! The title's first ask for each then finds it in the registry instead of waiting on the driver
//! in its frame. Nothing is compiled here: an input whose binary is not stored is passed over,
//! and the title makes it as it would have.

mod pacing;
pub use pacing::frontend;
pub(in crate::d3d12x) use pacing::{back_off, background, keep_binary, present, yield_to_title};

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use pengvin_probe::Mutex;

use super::{Asker, Link, Maker, Registry, StageInput, StageObject, stage_in};
use super::backend::{self, StageSubgroups};

const FILE: &str = "made.inputs";
const RECORD: usize = 32 + 5 * 4;
/// The newest inputs kept from one run to the next: a run asks for about 2,000.
pub(crate) const MAX_INPUTS: usize = 65_536;
const MAX_WARMED: usize = 4_096;

pub(in crate::d3d12x) fn available() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| super::super::precompile::status_bytes(&s, "MemAvailable:"))
        .unwrap_or(4 << 30)
}

pub(in crate::d3d12x) fn memory_budget() -> usize {
    static BUDGET: AtomicUsize = AtomicUsize::new(0);
    static CHECK: AtomicUsize = AtomicUsize::new(0);
    if CHECK.fetch_add(1, Ordering::Relaxed).is_multiple_of(256) {
        BUDGET.store(
            (available() as usize / 64).clamp(16 << 20, 256 << 20),
            Ordering::Relaxed,
        );
    }
    BUDGET.load(Ordering::Relaxed).max(16 << 20)
}

fn object_limit() -> usize {
    ((available() as usize / 64) / (64 << 10)).clamp(256, MAX_WARMED)
}

fn encode(input: &StageInput) -> [u8; RECORD] {
    let mut out = [0u8; RECORD];
    out[..32].copy_from_slice(&input.translation);
    let words = [
        input.stage,
        input.link.next_stage,
        input.link.flags,
        input.subgroups.flags,
        input.subgroups.required_size.unwrap_or(0),
    ];
    for (i, word) in words.iter().enumerate() {
        out[32 + 4 * i..36 + 4 * i].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn decode(record: &[u8]) -> StageInput {
    let word = |i: usize| u32::from_le_bytes(record[32 + 4 * i..36 + 4 * i].try_into().expect("4 bytes"));
    StageInput {
        translation: record[..32].try_into().expect("32 bytes"),
        stage: word(0),
        link: Link { next_stage: word(1), flags: word(2) },
        subgroups: StageSubgroups { flags: word(3), required_size: Some(word(4)).filter(|&size| size != 0) },
    }
}

/// The inputs listed in `bytes`, each once at its last place, the newest `max` of them. The bool
/// says whether that differs from `bytes`, so the file is to be written again.
fn compacted(bytes: &[u8], max: usize) -> (Vec<StageInput>, bool) {
    let (records, _) = bytes.as_chunks::<RECORD>();
    let mut seen = HashSet::new();
    let mut kept: Vec<StageInput> = Vec::new();
    for record in records.iter().rev() {
        if kept.len() == max {
            break;
        }
        let input = decode(record);
        if seen.insert(input.key()) {
            kept.push(input);
        }
    }
    kept.reverse();
    let changed = kept.len() * RECORD != bytes.len();
    (kept, changed)
}

/// What this run made and has not yet appended to the list: kept in memory so the title's thread
/// only queues 52 bytes, and so what it makes before the device names the store's folder is
/// listed too.
#[derive(Default)]
struct Noted {
    keys: HashSet<[u8; 32]>,
    unwritten: Vec<u8>,
    seen: HashSet<[u8; 32]>,
}

impl Noted {
    /// Each run lists what it asked for again, once, so the file keeps the order of last use and
    /// its compaction drops the oldest.
    fn push(&mut self, input: &StageInput) {
        if self.keys.insert(input.key()) {
            self.unwritten.extend_from_slice(&encode(input));
        }
    }
}

/// `Some` from the start of the title's process: nothing is listed in any other.
static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

pub(in crate::d3d12x) fn observe(key: [u8; 32]) -> Option<(u8, usize)> {
    let mut guard = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = guard.as_mut()?;
    noted.seen.insert(key).then(|| (pacing::phase(), noted.seen.len()))
}

pub(crate) fn listing() -> bool {
    NOTED.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// A title's ask got `object`: its input is listed again, and the warm-up's hold on the object, if
/// it made it, goes to the title.
pub(crate) fn asked(input: &StageInput, object: &Arc<StageObject>) {
    if background() {
        return;
    }
    if let Some(noted) = NOTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        noted.push(input);
    }
    if WARMING.load(Ordering::Relaxed) {
        drop(HELD.hand_over(object.key()));
    }
}

/// Set once, before the title's first ask, in a process whose warm-up is on: elsewhere (the
/// precompile, or `warm_objects` off) nothing is held, so no ask is kept track of either.
static WARMING: AtomicBool = AtomicBool::new(false);

/// The objects the warm-up made that the title has not asked for yet: the registry holds them
/// only weakly. Once the title asks for a key, the title holds its object, so the warm-up never
/// holds that key again, whichever of the two got to it first.
struct Held(Mutex<Option<HeldState>>);

#[derive(Default)]
struct HeldState {
    objects: HashMap<[u8; 32], Arc<StageObject>>,
    asked: HashSet<[u8; 32]>,
}

impl Held {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn with<T>(&self, then: impl FnOnce(&mut HeldState) -> T) -> T {
        then(self.0.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HeldState::default))
    }

    /// Holds `object` unless the title has asked for it already. What is not held is returned, to
    /// be dropped outside the lock.
    fn keep(&self, object: Arc<StageObject>) -> Option<Arc<StageObject>> {
        self.with(|held| {
            if held.asked.contains(object.key()) {
                return Some(object);
            }
            held.objects.insert(*object.key(), object)
        })
    }

    fn hand_over(&self, key: &[u8; 32]) -> Option<Arc<StageObject>> {
        self.with(|held| {
            held.asked.insert(*key);
            held.objects.remove(key)
        })
    }

    fn asked(&self, key: &[u8; 32]) -> bool {
        self.with(|held| held.asked.contains(key))
    }

    fn trim(&self, limit: usize, history: &HashMap<[u8; 32], super::super::object_store::catalog::History>) {
        if self.len() <= limit {
            return;
        }
        let phase = pacing::phase();
        let mut keys = self.with(|held| held.objects.keys().copied().collect::<Vec<_>>());
        keys.sort_by_cached_key(|key| {
            history
                .get(key)
                .map_or((false, 0), |h| (h.phase >= phase, h.priority(0)))
        });
        let n = keys.len().saturating_sub(limit);
        for batch in keys[..n].chunks(64) {
            drop(self.with(|held| {
                batch
                    .iter()
                    .filter_map(|key| held.objects.remove(key))
                    .collect::<Vec<_>>()
            }));
        }
    }

    fn len(&self) -> usize {
        self.with(|held| held.objects.len())
    }
}

static HELD: Held = Held::new();

/// Reading ahead needs just the keys. Only the title's listing thread rewrites the file.
pub(crate) fn listed_keys(root: &Path) -> Option<Vec<[u8; 32]>> {
    let bytes = std::fs::read(root.join(FILE)).ok()?;
    let (listed, _) = compacted(&bytes, MAX_INPUTS);
    Some(listed.iter().map(StageInput::key).collect())
}

/// The list at `path`, compacted, written again only when compaction changed it.
fn compact(path: &Path) -> Vec<StageInput> {
    let (listed, changed) = std::fs::read(path).map(|bytes| compacted(&bytes, MAX_INPUTS)).unwrap_or_default();
    if changed {
        let bytes: Vec<u8> = listed.iter().flat_map(encode).collect();
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&tmp, &bytes).is_err() || std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    listed
}

/// Appends whole records: the store's folder is made if no object has been saved in it yet, and
/// a write that fails part way is cut back, so the file never holds part of a record.
fn append(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    // A crash or failed rollback can leave a partial record. Never append behind it.
    let len = file.metadata()?.len();
    let before = len - len % RECORD as u64;
    if before != len {
        file.set_len(before)?;
    }
    file.write_all(bytes).inspect_err(|_| {
        let _ = file.set_len(before);
    })
}

/// What could not be written stays queued, ahead of what is noted since, for the next tick.
fn write_noted(path: &Path, queue: &Mutex<Option<Noted>>) {
    let bytes = match queue.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        Some(noted) => std::mem::take(&mut noted.unwritten),
        None => return,
    };
    if let Err(why) = append(path, &bytes) {
        if let Some(noted) = queue.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let later = std::mem::replace(&mut noted.unwritten, bytes);
            noted.unwritten.extend_from_slice(&later);
        }
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(%why, "shader objects: the made ones could not be listed yet; tried again at the next write"));
    }
}

/// Makes each of `inputs` from its stored binary on `threads` threads and gives each object made
/// to `held`. An input with no stored binary, or one the driver refuses, is counted in `passed`
/// and left to the title.
fn make(
    registry: &Arc<Registry>,
    maker: &(dyn Maker + Sync),
    inputs: &[StageInput],
    stored: &(dyn Fn(&[u8; 32]) -> Option<Vec<u8>> + Sync),
    threads: usize,
    held: &Held,
    passed: &AtomicUsize,
) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads.clamp(1, inputs.len().max(1)) {
            scope.spawn(|| {
                while let Some(input) = inputs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if held.asked(&input.key()) {
                        continue;
                    }
                    let none = |_: &[u8; 32]| None;
                    let untranslated = || Arc::new(Err(String::new()));
                    match stage_in(registry, maker, input, stored, &none, &untranslated, Asker::WarmUp) {
                        Ok((object, _)) => drop(held.keep(object)),
                        Err(_) => {
                            passed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
}

/// Starts listing the objects the title makes, and with `warm` makes the ones earlier runs listed
/// once the device is up. Called once, by the title's process only: the precompile makes its
/// objects through the same path and must not list them.
pub fn start(warm: bool, smart: Option<std::path::PathBuf>) {
    WARMING.store(warm, Ordering::Relaxed);
    *NOTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Noted::default());
    let threads = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 8));
    let spawned = pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Background,
        "pengvin-objects-list",
        0,
        move || {
            let vk = loop {
                if let Some(vk) = backend::initialized() {
                    break vk;
                }
                std::thread::park_timeout(std::time::Duration::from_millis(50));
            };
            let path = vk.object_store_root().join(FILE);
            let mut listed = compact(&path);
            if let Some(game) = smart {
                let launched = pengvin_linux::thread::spawn(
                    pengvin_linux::thread::Class::Background,
                    "shader-idle",
                    0,
                    move || {
                        pacing::BACKGROUND.set(true);
                        pengvin_linux::thread::lower_current(15);
                        if let Err(why) = super::super::precompile::smart::continue_when_idle(&game) {
                            tracing::warn!(%why,"background shaders left to the title");
                        }
                    },
                );
                if let Err(why) = launched {
                    tracing::warn!(%why,"no background shader worker");
                }
            }
            if warm && !listed.is_empty() {
                let spawned = pengvin_linux::thread::spawn(
                    pengvin_linux::thread::Class::Background,
                    "pengvin-objects-warm",
                    0,
                    move || {
                        use crate::d3d12x::accounts::{heap_usage, mb, process_rss};
                        // Startup runs concurrently. These are process snapshots, not per-object costs.
                        let rss_before = process_rss().total.map(mb);
                        let heaps_before = heap_usage();
                        let started = std::time::Instant::now();
                        let passed = AtomicUsize::new(0);
                        let history = vk
                            .object_store
                            .catalog
                            .as_ref()
                            .map(|c| c.history())
                            .unwrap_or_default();
                        listed.reverse();
                        listed.sort_by_cached_key(|input| {
                            history
                                .get(&input.key())
                                .map_or((u8::MAX, usize::MAX, std::cmp::Reverse(0)), |h| {
                                    (h.phase, h.position / 128, std::cmp::Reverse(h.priority(0)))
                                })
                        });
                        let startup = object_limit().min(listed.len());
                        make(
                            Registry::global(),
                            vk,
                            &listed[..startup],
                            &|key| vk.warm_object_binary(key),
                            threads,
                            &HELD,
                            &passed,
                        );
                        let elapsed = started.elapsed();
                        let heaps_after = heap_usage();
                        tracing::info!(
                            rss_before_mib = rss_before,
                            rss_after_mib = process_rss().total.map(mb),
                            device_heap_before_mib = heaps_before.map(|(device, _)| mb(device)),
                            device_heap_after_mib = heaps_after.map(|(device, _)| mb(device)),
                            host_heap_before_mib = heaps_before.map(|(_, host)| mb(host)),
                            host_heap_after_mib = heaps_after.map(|(_, host)| mb(host)),
                            listed = listed.len(),
                            warmed = startup,
                            held = HELD.len(),
                            passed = passed.load(Ordering::Relaxed),
                            threads,
                            ms = elapsed.as_millis() as u64,
                            "shader objects: the ones the title made on its last runs are made from their stored binaries"
                        );
                        for batch in listed[startup..].chunks(64) {
                            while HELD.len() + batch.len() > object_limit() {
                                std::thread::park_timeout(std::time::Duration::from_secs(1));
                            }
                            yield_to_title();
                            make(
                                Registry::global(),
                                vk,
                                batch,
                                &|key| vk.warm_object_binary(key),
                                1,
                                &HELD,
                                &passed,
                            );
                        }
                    },
                );
                if let Err(why) = spawned {
                    tracing::warn!(%why, "shader objects: no thread to make the listed ones with");
                }
            }
            vk.warm_families(warm);
            loop {
                if warm && HELD.len() > 256 {
                    let cap = object_limit();
                    if HELD.len() > cap
                        && let Some(catalog) = &vk.object_store.catalog
                    {
                        HELD.trim(cap, &catalog.history());
                    }
                }
                write_noted(&path, &NOTED);
                std::thread::park_timeout(std::time::Duration::from_secs(2));
            }
        },
    );
    if let Err(why) = spawned {
        tracing::warn!(%why, "shader objects: no thread to list the made ones with");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::backend::{ShaderCode, ShaderObjectDesc, VK_SHADER_STAGE_COMPUTE_BIT, VK_SHADER_STAGE_FRAGMENT_BIT, VK_SHADER_STAGE_VERTEX_BIT};
    use crate::vk::ffi::VkShaderEXT;

    fn input(translation: u8, stage: u32, required_size: Option<u32>) -> StageInput {
        StageInput {
            translation: [translation; 32],
            stage,
            link: Link { next_stage: VK_SHADER_STAGE_FRAGMENT_BIT, flags: 0x10 },
            subgroups: StageSubgroups { flags: 0x2, required_size },
        }
    }

    #[test]
    fn a_listed_input_reads_back_as_the_same_object_key() {
        for one in [input(1, VK_SHADER_STAGE_VERTEX_BIT, None), input(2, VK_SHADER_STAGE_COMPUTE_BIT, Some(32))] {
            let back = decode(&encode(&one));
            assert_eq!(back, one);
            assert_eq!(back.key(), one.key());
        }
    }

    #[test]
    fn compaction_keeps_each_input_at_its_last_place_and_the_newest_up_to_the_cap() {
        let (a, b, c) = (input(1, 1, None), input(2, 1, None), input(3, 1, None));
        let bytes: Vec<u8> = [a, b, a, c].iter().flat_map(encode).collect();
        assert_eq!(compacted(&bytes, 8), (vec![b, a, c], true));
        assert_eq!(compacted(&bytes, 2), (vec![a, c], true));
        let clean: Vec<u8> = [b, a, c].iter().flat_map(encode).collect();
        assert_eq!(compacted(&clean, 8), (vec![b, a, c], false));
    }

    #[test]
    fn a_list_written_before_the_stores_folder_exists_makes_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v2-new").join(FILE);
        let (a, b) = (input(1, 1, None), input(2, 1, None));
        let mut noted = Noted::default();
        [a, b].iter().for_each(|one| noted.push(one));
        append(&path, &noted.unwritten).unwrap();
        assert_eq!(compact(&path), [a, b]);
    }

    #[test]
    fn a_failed_batch_precedes_later_asks_and_repairs_a_torn_tail() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        let path = root.join(FILE);
        let [a, b, c] = [1, 2, 3].map(|n| input(n, 1, None));
        let mut noted = Noted::default();
        noted.push(&b);
        let queue = Mutex::new(Some(noted));
        std::fs::write(&root, []).unwrap();

        write_noted(&path, &queue);
        queue.lock().unwrap().as_mut().unwrap().push(&c);
        std::fs::remove_file(&root).unwrap();
        std::fs::create_dir(&root).unwrap();
        let mut torn = encode(&a).to_vec();
        torn.extend_from_slice(&encode(&b)[..7]);
        std::fs::write(&path, torn).unwrap();
        write_noted(&path, &queue);
        write_noted(&path, &queue);

        assert_eq!(std::fs::read(&path).unwrap(), [encode(&a), encode(&b), encode(&c)].concat());
        assert_eq!(listed_keys(&root).unwrap(), [a.key(), b.key(), c.key()]);
    }

    #[test]
    fn two_runs_lists_read_back_in_the_order_of_last_use() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let (a, b, c) = (input(1, 1, None), input(2, 1, None), input(3, 1, None));
        for run in [[a, b, a], [c, a, c]] {
            let mut noted = Noted::default();
            run.iter().for_each(|one| noted.push(one));
            append(&path, &noted.unwritten).unwrap();
        }
        let listed = compact(&path);
        let after = std::fs::read(&path).unwrap();
        assert_eq!(listed, [b, c, a]);
        assert_eq!(after.len(), 3 * RECORD, "the compacted list was not written back");
    }

    #[derive(Default)]
    struct Driver {
        binaries: AtomicUsize,
        compiles: AtomicUsize,
    }

    impl Maker for Driver {
        fn create(&self, desc: &ShaderObjectDesc) -> Result<VkShaderEXT, String> {
            match desc.code {
                ShaderCode::Binary(_) => Ok(1 + self.binaries.fetch_add(1, Ordering::SeqCst) as u64),
                ShaderCode::Spirv(_) => {
                    self.compiles.fetch_add(1, Ordering::SeqCst);
                    Ok(1000)
                }
            }
        }
    }

    #[test]
    fn the_warm_up_makes_stored_inputs_and_compiles_nothing() {
        let registry = Registry::new(Box::new(|_| {}));
        let driver = Driver::default();
        let inputs: Vec<StageInput> = (0..40).map(|i| input(i, VK_SHADER_STAGE_FRAGMENT_BIT, None)).collect();
        let stored_keys: HashSet<[u8; 32]> = inputs.iter().step_by(2).map(StageInput::key).collect();
        let stored = |key: &[u8; 32]| stored_keys.contains(key).then(|| vec![7u8; 16]);
        let (held, passed) = (Held::new(), AtomicUsize::new(0));

        make(&registry, &driver, &inputs, &stored, 4, &held, &passed);

        assert_eq!(held.len(), 20);
        assert_eq!(passed.load(Ordering::SeqCst), 20);
        assert_eq!(driver.compiles.load(Ordering::SeqCst), 0, "the warm-up compiled");
    }

    #[test]
    fn a_title_ask_for_a_warmed_object_lists_it_again_and_takes_the_hold() {
        let registry = Registry::new(Box::new(|_| {}));
        let driver = Driver::default();
        let warmed = input(1, VK_SHADER_STAGE_FRAGMENT_BIT, None);
        let stored = |_: &[u8; 32]| Some(vec![7u8; 16]);
        let (held, passed) = (Held::new(), AtomicUsize::new(0));
        make(&registry, &driver, &[warmed], &stored, 1, &held, &passed);
        let noted = Mutex::new(Noted::default());
        let none = |_: &[u8; 32]| None;
        let compile = || Arc::new(Ok(vec![0x0723_0203]));

        let (object, how) = super::super::staged(&registry, &driver, &warmed, &none, &none, &compile, &|asked, object| {
            noted.lock().unwrap_or_else(|e| e.into_inner()).push(asked);
            drop(held.hand_over(object.key()));
        })
        .unwrap();

        assert_eq!(how, super::super::Made::Registry, "the title's ask did not find the warmed object");
        assert_eq!(noted.into_inner().unwrap_or_else(|e| e.into_inner()).unwritten, encode(&warmed), "a warmed object the title asked for was not listed again");
        assert_eq!(held.len(), 0, "the warm-up still holds what the title asked for");
        assert_eq!(Arc::strong_count(&object), 1, "the title's is not the only hold");
    }

    #[test]
    fn an_object_the_title_asked_for_first_is_not_held_by_the_warm_up() {
        let registry = Registry::new(Box::new(|_| {}));
        let driver = Driver::default();
        let (early, raced) = (input(1, VK_SHADER_STAGE_FRAGMENT_BIT, None), input(2, VK_SHADER_STAGE_FRAGMENT_BIT, None));
        let stored = |_: &[u8; 32]| Some(vec![7u8; 16]);
        let none = |_: &[u8; 32]| None;
        let compile = || Arc::new(Ok(vec![0x0723_0203]));
        let held = Held::new();
        let hand_over = |_: &StageInput, object: &Arc<StageObject>| drop(held.hand_over(object.key()));

        // The title asks before the warm-up reaches the key.
        let (title_early, _) = super::super::staged(&registry, &driver, &early, &stored, &none, &compile, &hand_over).unwrap();
        make(&registry, &driver, &[early], &stored, 1, &held, &AtomicUsize::new(0));
        // The title's hand-over runs between the warm-up's make and its keep.
        let (title_raced, _) = super::super::staged(&registry, &driver, &raced, &stored, &none, &compile, &hand_over).unwrap();
        drop(held.keep(title_raced.clone()));

        assert_eq!(held.len(), 0, "the warm-up holds an object the title asked for first");
        assert_eq!(Arc::strong_count(&title_early), 1);
        assert_eq!(Arc::strong_count(&title_raced), 1);
    }
}
