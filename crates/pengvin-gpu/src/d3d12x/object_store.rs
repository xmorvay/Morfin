use std::fs::File;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

mod budget;
pub(super) mod catalog;
pub(super) mod family;
pub(super) mod translation;

const FILE_MAGIC: &[u8; 8] = b"PVSHOBJ\0";
const FORMAT_VERSION: u32 = 1;
const CHECKSUM_LEN: usize = 16;
/// magic + format version + payload length + first bytes of blake3(payload)
const HEADER_LEN: usize = 8 + 4 + 8 + CHECKSUM_LEN;
const ENTRY_EXT: &str = "sobj";
const LOAD_SLOW_US: u64 = 2_000;

struct ObjectIoStats {
    disk_reads: AtomicU64,
    disk_us: AtomicU64,
    disk_max_us: AtomicU64,
    disk_slow_2ms: AtomicU64,
    title_reads: AtomicU64,
    title_us: AtomicU64,
    title_max_us: AtomicU64,
    title_slow_2ms: AtomicU64,
}

static OBJECT_IO: ObjectIoStats = ObjectIoStats::new();

impl ObjectIoStats {
    const fn new() -> Self {
        Self {
            disk_reads: AtomicU64::new(0),
            disk_us: AtomicU64::new(0),
            disk_max_us: AtomicU64::new(0),
            disk_slow_2ms: AtomicU64::new(0),
            title_reads: AtomicU64::new(0),
            title_us: AtomicU64::new(0),
            title_max_us: AtomicU64::new(0),
            title_slow_2ms: AtomicU64::new(0),
        }
    }

    fn note_disk(&self, title: bool, took_us: u64) {
        self.disk_reads.fetch_add(1, Ordering::Relaxed);
        self.disk_us.fetch_add(took_us, Ordering::Relaxed);
        self.disk_max_us.fetch_max(took_us, Ordering::Relaxed);
        if took_us >= LOAD_SLOW_US {
            self.disk_slow_2ms.fetch_add(1, Ordering::Relaxed);
        }
        if title {
            self.title_reads.fetch_add(1, Ordering::Relaxed);
            self.title_us.fetch_add(took_us, Ordering::Relaxed);
            self.title_max_us.fetch_max(took_us, Ordering::Relaxed);
            if took_us >= LOAD_SLOW_US {
                self.title_slow_2ms.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn any(&self) -> bool {
        self.disk_reads.load(Ordering::Relaxed) > 0
    }

    fn line(&self) -> String {
        format!(
            "obj_disk_reads={} obj_disk_us={} obj_disk_max_us={} obj_disk_slow_2ms={} \
             obj_title_reads={} obj_title_us={} obj_title_max_us={} obj_title_slow_2ms={}",
            self.disk_reads.load(Ordering::Relaxed),
            self.disk_us.load(Ordering::Relaxed),
            self.disk_max_us.load(Ordering::Relaxed),
            self.disk_slow_2ms.load(Ordering::Relaxed),
            self.title_reads.load(Ordering::Relaxed),
            self.title_us.load(Ordering::Relaxed),
            self.title_max_us.load(Ordering::Relaxed),
            self.title_slow_2ms.load(Ordering::Relaxed),
        )
    }
}

pub(crate) fn io_stats() -> Option<String> {
    OBJECT_IO.any().then(|| OBJECT_IO.line())
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

static SET_ASIDE: AtomicBool = AtomicBool::new(false);
static KEEPING_STOPPED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ObjectStoreIdentity {
    // A single RADV build can report the same shader binary UUID on incompatible GPUs.
    pub device: (u32, u32),
    pub shader_binary_uuid: [u8; 16],
    pub shader_binary_version: u32,
    pub translator: [u8; 32],
    pub layout: [u8; 32],
}

impl ObjectStoreIdentity {
    pub(crate) fn of(
        device: (u32, u32),
        shader_binary_uuid: [u8; 16],
        shader_binary_version: u32,
        layout: &[u8],
    ) -> Self {
        Self {
            device,
            shader_binary_uuid,
            shader_binary_version,
            translator: *blake3::hash(pengvin_shader::SOURCE_HASH.as_bytes()).as_bytes(),
            layout: *blake3::hash(layout).as_bytes(),
        }
    }

    pub(super) fn hash_device(&self, h: &mut blake3::Hasher) {
        let (vendor, device) = self.device;
        h.update(&vendor.to_le_bytes());
        h.update(&device.to_le_bytes());
        h.update(&self.shader_binary_uuid);
        h.update(&self.shader_binary_version.to_le_bytes());
    }

    pub(crate) fn dir_name(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(b"pengvin-shader-objects-v2");
        self.hash_device(&mut h);
        h.update(&self.translator);
        h.update(&self.layout);
        let digest = h.finalize();
        let hex: String = digest.as_bytes()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("v2-{hex}")
    }

    pub(crate) fn spirv_dir_name(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(b"pengvin-shader-objects-spirv-v1");
        self.hash_device(&mut h);
        h.update(&self.layout);
        let digest = h.finalize();
        let hex: String = digest.as_bytes()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("spirv-v1-{hex}")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ObjectStoreStats {
    pub loads: u64,
    pub hits: u64,
    pub delta_hits: u64,
    pub misses: u64,
    pub corrupt: u64,
    pub bytes_loaded: u64,
    pub saves: u64,
    pub bytes_saved: u64,
}

impl ObjectStoreStats {
    pub(crate) fn summary(&self) -> String {
        if self.delta_hits == 0 {
            format!(
                "shader objects: {} loads ({} hits, {} misses, {} corrupt, {} bytes), {} saves ({} bytes)",
                self.loads,
                self.hits,
                self.misses,
                self.corrupt,
                self.bytes_loaded,
                self.saves,
                self.bytes_saved
            )
        } else {
            format!(
                "shader objects: {} loads ({} hits, {} misses, of which {} delta, {} corrupt, {} bytes), {} saves ({} bytes)",
                self.loads,
                self.hits,
                self.misses,
                self.delta_hits,
                self.corrupt,
                self.bytes_loaded,
                self.saves,
                self.bytes_saved
            )
        }
    }
}

use pengvin_core::bench_stats::ShaderObjectCache;

static CACHE_OPENED: std::sync::OnceLock<fn(ShaderObjectCache)> = std::sync::OnceLock::new();

pub(super) fn on_cache_opened(report: fn(ShaderObjectCache)) {
    let _ = CACHE_OPENED.set(report);
}

fn report_cache_opened(root: &Path, listed: impl FnOnce() -> usize) {
    if let Some(report) = CACHE_OPENED.get()
        && let Some(cache) = cache_observation(root, listed())
    {
        report(cache);
    }
}

fn cache_observation(root: &Path, listed: usize) -> Option<ShaderObjectCache> {
    Some(ShaderObjectCache {
        key: root.file_name()?.to_str()?.to_owned(),
        listed,
    })
}

pub(crate) struct ObjectStore {
    root: PathBuf,
    spirv_root: PathBuf,
    merged_root: PathBuf,
    leases: [Option<File>; 3],
    pub(super) catalog: Option<catalog::Catalog>,
    peers: [Vec<catalog::Peer>; 2],
    pub(super) identity: ObjectStoreIdentity,
    hits: AtomicU64,
    delta_hits: AtomicU64,
    misses: AtomicU64,
    corrupt: AtomicU64,
    bytes_loaded: AtomicU64,
    saves: AtomicU64,
    bytes_saved: AtomicU64,
}

impl ObjectStore {
    pub(crate) fn open(base_dir: PathBuf, identity: ObjectStoreIdentity) -> Self {
        let root = base_dir.join(identity.dir_name());
        let spirv_root = base_dir.join(identity.spirv_dir_name());
        let merged_root = base_dir.join(format!("{}-merged", identity.dir_name()));
        let leases = [&root, &spirv_root, &merged_root].map(|dir| match hold_directory(dir) {
            Ok(file) => Some(file),
            Err(err) => {
                tracing::warn!(%err, path = %dir.display(), "could not protect shader cache from pruning");
                None
            }
        });
        if read_ahead::on() {
            read_ahead::start(&root);
        } else {
            report_cache_opened(&root, || read_ahead::listed_count(&root));
        }
        let catalog = catalog::Catalog::open(&base_dir, identity)
            .inspect_err(|why| {
                tracing::warn!(%why, "shader catalog not opened; using individual entries");
            })
            .ok();
        let peers = [false, true].map(|spirv| catalog.as_ref().map(|c| c.peers(spirv)).unwrap_or_default());
        Self {
            catalog,
            peers,
            identity,
            root,
            spirv_root,
            merged_root,
            leases,
            hits: AtomicU64::new(0),
            delta_hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            corrupt: AtomicU64::new(0),
            bytes_loaded: AtomicU64::new(0),
            saves: AtomicU64::new(0),
            bytes_saved: AtomicU64::new(0),
        }
    }

    /// Removes, on a thread of its own, the directories other identities left beside this store's.
    pub(crate) fn prune_other_identities(&self) {
        if self.leases.iter().any(Option::is_none) {
            return;
        }
        let Some(base) = self.root.parent().map(Path::to_path_buf) else {
            return;
        };
        let open = self.dir_names();
        let budget = crate::settings::settings().shader_cache_bytes;
        let pruned = std::thread::Builder::new()
            .name("shader-objects-prune".into())
            .spawn(move || budget::maintain(&base, &open, budget));
        if let Err(err) = pruned {
            tracing::warn!(%err, "shader objects of other identities left on disk");
        }
    }

    /// The names of this store's own directories under the store base.
    fn dir_names(&self) -> Vec<String> {
        [&self.root, &self.spirv_root, &self.merged_root]
            .iter()
            .filter_map(|dir| dir.file_name()?.to_str().map(str::to_owned))
            .collect()
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn cache_observation(&self) -> Option<ShaderObjectCache> {
        cache_observation(&self.root, read_ahead::listed_count(&self.root))
    }

    fn entry_path_in(dir: &Path, key: &[u8; 32]) -> PathBuf {
        let hex = hex_32(key);
        dir.join(&hex[..2]).join(format!("{hex}.{ENTRY_EXT}"))
    }

    fn entry_path(&self, key: &[u8; 32]) -> PathBuf {
        Self::entry_path_in(&self.root, key)
    }

    pub(crate) fn load_spirv(&self, spirv_key: &[u8; 32]) -> Option<Vec<u8>> {
        let _timer = pengvin_core::measurement::instruments::sum_ns("shader.lookup_ns");
        if SET_ASIDE.load(Ordering::Relaxed) {
            return None;
        }
        let path = Self::entry_path_in(&self.spirv_root, spirv_key);
        let start = pengvin_probe::ON.then(std::time::Instant::now);
        let mut raw = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => {
                self.corrupt.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(path = %path.display(), %err, "failed to read spirv-keyed shader object entry");
                return None;
            }
        };
        let checked = check_entry(&raw);
        if let Some(start) = start {
            OBJECT_IO.note_disk(!super::compiler::on_worker(), start.elapsed().as_micros() as u64);
        }
        if let Err(why) = checked {
            self.corrupt.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(path = %path.display(), %why, "ignoring corrupt spirv-keyed shader object entry");
            return None;
        }
        raw.drain(..HEADER_LEN);
        self.bytes_loaded
            .fetch_add(raw.len() as u64, Ordering::Relaxed);
        Some(raw)
    }

    pub(super) fn recover(
        &self,
        vk: &super::backend::VkBackend,
        input: &super::objects::StageInput,
        spirv: Option<&[u8; 32]>,
    ) -> Option<crate::vk::ffi::VkShaderEXT> {
        use super::backend::{ShaderCode, ShaderError};
        if !Self::keeps() {
            return None;
        }
        let catalog = self.catalog.as_ref()?;
        let object = input.key();
        for peer in &self.peers[usize::from(spirv.is_some())] {
            let dir = &peer.path;
            let Ok(raw) = std::fs::read(Self::entry_path_in(dir, spirv.unwrap_or(&object))) else {
                continue;
            };
            let Ok(digest) = check_entry(&raw) else { continue };
            if catalog.rejected(digest.as_bytes()) {
                continue;
            }
            let slots = if peer.check_slots {
                let Some(bytes) = catalog.bindings(dir, &object) else {
                    continue;
                };
                let (records, tail) = bytes.as_chunks::<21>();
                if !tail.is_empty()
                    || !records.iter().all(|record| {
                        let word = |i: usize| u32::from_le_bytes(record[4 * i..4 * i + 4].try_into().unwrap());
                        record[20] <= 1
                            && vk
                                .descriptors
                                .literal_sampler_slot(std::array::from_fn(word), record[20] != 0)
                                == Some(word(4))
                    })
                {
                    continue;
                }
                Some(bytes)
            } else {
                None
            };
            match vk.create_shader_object(&input.desc(ShaderCode::Binary(&raw[HEADER_LEN..]))) {
                Ok(shader) => {
                    if let Ok(binary) = vk.shader_object_binary(shader) {
                        if self.save_with_spirv(&object, spirv, true, &binary).is_ok()
                            && let Some(slots) = slots.or_else(|| catalog.bindings(dir, &object))
                        {
                            catalog.bind(&object, &slots);
                        }
                    }
                    catalog::recovered();
                    catalog.recovered.fetch_add(1, Ordering::Relaxed);
                    return Some(shader);
                }
                Err(ShaderError::Driver(crate::vk::ffi::VK_INCOMPATIBLE_SHADER_BINARY_EXT)) => {
                    catalog.reject(digest.as_bytes())
                }
                Err(_) => break,
            }
        }
        None
    }

    pub(crate) fn record_delta_hit(&self) {
        catalog::recovered();
        self.delta_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn contains_spirv(&self, spirv_key: &[u8; 32]) -> bool {
        !SET_ASIDE.load(Ordering::Relaxed) && Self::entry_path_in(&self.spirv_root, spirv_key).is_file()
    }

    pub(crate) fn save_spirv(&self, spirv_key: &[u8; 32], binary: &[u8]) -> std::io::Result<usize> {
        self.save_in(&self.spirv_root, spirv_key, binary)
    }

    /// Records that the object `key` is the merged object of translation `merged` run as
    /// program `variant` ([`pengvin_shader::merge`]).
    pub(crate) fn save_merged(&self, key: &[u8; 32], merged: &[u8; 32], variant: u32) -> std::io::Result<usize> {
        let mut record = merged.to_vec();
        record.extend_from_slice(&variant.to_le_bytes());
        self.save_in(&self.merged_root, key, &record)
    }

    /// The merged translation and the variant the object `key` runs as, when one was recorded.
    pub(crate) fn load_merged(&self, key: &[u8; 32]) -> Option<([u8; 32], u32)> {
        if SET_ASIDE.load(Ordering::Relaxed) {
            return None;
        }
        let raw = std::fs::read(Self::entry_path_in(&self.merged_root, key)).ok()?;
        check_entry(&raw).ok()?;
        let record = raw.get(HEADER_LEN..).filter(|r| r.len() == 36)?;
        let merged: [u8; 32] = record[..32].try_into().ok()?;
        let variant = u32::from_le_bytes(record[32..].try_into().ok()?);
        (variant < pengvin_shader::merge::MAX_PROGRAMS as u32).then_some((merged, variant))
    }

    pub(crate) fn load(&self, key: &[u8; 32]) -> Option<Vec<u8>> {
        self.load_binary(key, pengvin_probe::ON && !super::compiler::on_worker())
    }

    pub(super) fn load_binary(&self, key: &[u8; 32], title_read: bool) -> Option<Vec<u8>> {
        let _timer = pengvin_core::measurement::instruments::sum_ns("shader.lookup_ns");
        if SET_ASIDE.load(Ordering::Relaxed) {
            return None;
        }
        let path = self.entry_path(key);
        let start = pengvin_probe::ON.then(std::time::Instant::now);
        let mut raw = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            Err(err) => {
                self.corrupt.fetch_add(1, Ordering::Relaxed);
                self.misses.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(path = %path.display(), %err, "failed to read shader object entry");
                return None;
            }
        };
        let checked = check_entry(&raw);
        if let Some(start) = start {
            OBJECT_IO.note_disk(title_read, start.elapsed().as_micros() as u64);
        }
        if let Err(why) = checked {
            self.corrupt.fetch_add(1, Ordering::Relaxed);
            self.misses.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(path = %path.display(), %why, "ignoring corrupt shader object entry");
            return None;
        }
        raw.drain(..HEADER_LEN);
        self.hits.fetch_add(1, Ordering::Relaxed);
        self.bytes_loaded
            .fetch_add(raw.len() as u64, Ordering::Relaxed);
        Some(raw)
    }

    pub(crate) fn contains(&self, key: &[u8; 32]) -> bool {
        !SET_ASIDE.load(Ordering::Relaxed) && self.entry_path(key).is_file()
    }

    pub(crate) fn keeps() -> bool {
        !SET_ASIDE.load(Ordering::Relaxed) && !KEEPING_STOPPED.load(Ordering::Relaxed)
    }

    pub(crate) fn save(&self, key: &[u8; 32], binary: &[u8]) -> std::io::Result<usize> {
        self.save_in(&self.root, key, binary)
    }

    fn save_in(&self, dir: &Path, key: &[u8; 32], binary: &[u8]) -> std::io::Result<usize> {
        Self::check_storable(binary)?;
        self.store_plain(dir, key, &entry_header(binary), binary)
    }

    /// The refusals that apply to every save: the store is not kept, or there is nothing to keep.
    fn check_storable(binary: &[u8]) -> std::io::Result<()> {
        if SET_ASIDE.load(Ordering::Relaxed) || KEEPING_STOPPED.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "the shader object store is not kept in this run",
            ));
        }
        if binary.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "empty shader object binary",
            ));
        }
        Ok(())
    }

    /// A new temporary name in the shard directory of `final_path`, which is created.
    fn tmp_beside(final_path: &Path, key: &[u8; 32]) -> std::io::Result<PathBuf> {
        let parent = final_path
            .parent()
            .expect("entry path always has shard parent");
        std::fs::create_dir_all(parent)?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        Ok(parent.join(format!(
            "{}.{}.{seq}.tmp",
            hex_32(key),
            std::process::id()
        )))
    }

    /// Makes the temporary name `tmp_path` with `make`, which fails with `AlreadyExists` when the
    /// name is taken. A process that was killed leaves its temporary names behind, and one of them
    /// can be a second name of a stored entry: it is unlinked, never opened, because a write
    /// through it would change that entry in place. The name is then made once more.
    fn make_tmp<T>(tmp_path: &Path, make: impl Fn() -> std::io::Result<T>) -> std::io::Result<T> {
        match make() {
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(tmp_path);
                make()
            }
            made => made,
        }
    }

    /// Writes the entry (`header`, then `binary`) to the new file `tmp_path`; on an error it is gone.
    fn write_tmp(tmp_path: &Path, header: &[u8; HEADER_LEN], binary: &[u8]) -> std::io::Result<()> {
        let _timer = pengvin_core::measurement::instruments::sum_ns("shader.write_ns");
        let write_res = (|| -> std::io::Result<()> {
            let mut f = Self::make_tmp(tmp_path, || {
                std::fs::OpenOptions::new().write(true).create_new(true).open(tmp_path)
            })?;
            f.write_all(header)?;
            f.write_all(binary)?;
            Ok(())
        })();
        if write_res.is_err() {
            let _ = std::fs::remove_file(tmp_path);
        }
        write_res
    }

    /// Renames `tmp_path` onto `final_path`; the temporary name is gone again on an error.
    fn rename_tmp(tmp_path: &Path, final_path: &Path) -> std::io::Result<()> {
        let renamed = std::fs::rename(tmp_path, final_path);
        if renamed.is_err() {
            let _ = std::fs::remove_file(tmp_path);
        }
        renamed
    }

    /// Counts `names` stored names and the `bytes` really written to disk for them.
    fn count_saved(&self, names: u64, bytes: u64) {
        self.saves.fetch_add(names, Ordering::Relaxed);
        self.bytes_saved.fetch_add(bytes, Ordering::Relaxed);
    }

    /// One entry written whole under its own name: a new file, renamed onto the name. No writer
    /// may change an entry's file in place, because another name can be a link to that file.
    fn store_plain(
        &self,
        dir: &Path,
        key: &[u8; 32],
        header: &[u8; HEADER_LEN],
        binary: &[u8],
    ) -> std::io::Result<usize> {
        let final_path = Self::entry_path_in(dir, key);
        let tmp_path = Self::tmp_beside(&final_path, key)?;
        Self::write_tmp(&tmp_path, header, binary)?;
        Self::rename_tmp(&tmp_path, &final_path)?;
        let written = HEADER_LEN + binary.len();
        self.count_saved(1, written as u64);
        Ok(written)
    }

    /// Stores `binary` under the object `key`, and under the SPIR-V key too when that entry is
    /// missing or `replace_spirv` asks for it.
    pub(crate) fn save_with_spirv(
        &self,
        key: &[u8; 32],
        spirv_key: Option<&[u8; 32]>,
        replace_spirv: bool,
        binary: &[u8],
    ) -> std::io::Result<()> {
        self.save_with_spirv_by(key, spirv_key, replace_spirv, binary, &|from, to| {
            std::fs::hard_link(from, to)
        })?;
        if let Some(catalog) = &self.catalog {
            let digest = *blake3::hash(binary).as_bytes();
            if let Some(existing) = catalog.identical(&digest)
                && existing != self.entry_path(key)
                && Self::holds_entry(&existing, &entry_header(binary), binary)
            {
                let _ = self.link_identical(&existing, &self.entry_path(key), key, &digest);
                if let Some(spirv) = spirv_key {
                    let path = Self::entry_path_in(&self.spirv_root, spirv);
                    if Self::holds_entry(&path, &entry_header(binary), binary) {
                        let _ = self.link_identical(&existing, &path, spirv, &digest);
                    }
                }
            }
            catalog.binary(key, &digest, 0);
        }
        Ok(())
    }

    fn link_identical(&self, source: &Path, dest: &Path, key: &[u8; 32], digest: &[u8; 32]) -> std::io::Result<()> {
        let tmp = Self::tmp_beside(dest, key)?;
        std::fs::hard_link(source, &tmp)?;
        if std::fs::read(&tmp).is_ok_and(|raw| check_entry(&raw).is_ok_and(|hash| hash.as_bytes() == digest)) {
            Self::rename_tmp(&tmp, dest)?;
        }
        let _ = std::fs::remove_file(tmp);
        Ok(())
    }

    /// [`Self::save_with_spirv`] with the link operation as a parameter.
    ///
    /// A name that holds the same bytes as another is a hard link to it: the bytes are written
    /// once. Entries are never written in place, so a link cannot change under its other name;
    /// every replacement is a rename of a new name. A link that is refused for any reason is
    /// replaced by a plain write of the name.
    fn save_with_spirv_by(
        &self,
        key: &[u8; 32],
        spirv_key: Option<&[u8; 32]>,
        replace_spirv: bool,
        binary: &[u8],
        link: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let Some(spirv_key) = spirv_key else {
            return self.save(key, binary).map(drop);
        };
        Self::check_storable(binary)?;
        let header = entry_header(binary);
        let spirv_path = Self::entry_path_in(&self.spirv_root, spirv_key);
        if Self::holds_entry(&spirv_path, &header, binary) {
            return self.adopt_spirv_entry(key, &spirv_path, &header, binary, link);
        }
        if replace_spirv || !self.contains_spirv(spirv_key) {
            return self.store_pair(key, spirv_key, &header, binary, link);
        }
        self.store_plain(&self.root, key, &header, binary).map(drop)
    }

    /// Whether the file at `path` is exactly the entry of `binary`, every byte.
    fn holds_entry(path: &Path, header: &[u8; HEADER_LEN], binary: &[u8]) -> bool {
        std::fs::read(path).is_ok_and(|raw| {
            raw.len() == HEADER_LEN + binary.len()
                && raw[..HEADER_LEN] == header[..]
                && raw[HEADER_LEN..] == *binary
        })
    }

    /// Stores the object name as a link to the equal SPIR-V entry, which stays as it is.
    ///
    /// If the SPIR-V entry is replaced between the compare and the link, the object name links
    /// to another whole entry of the same SPIR-V key, which is valid content.
    fn adopt_spirv_entry(
        &self,
        key: &[u8; 32],
        spirv_path: &Path,
        header: &[u8; HEADER_LEN],
        binary: &[u8],
        link: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let object_path = self.entry_path(key);
        let tmp_path = Self::tmp_beside(&object_path, key)?;
        if Self::make_tmp(&tmp_path, || link(spirv_path, &tmp_path)).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            return self.store_plain(&self.root, key, header, binary).map(drop);
        }
        Self::rename_tmp(&tmp_path, &object_path)?;
        // Renaming a name onto another name of the same file does nothing and keeps both.
        let _ = std::fs::remove_file(&tmp_path);
        self.count_saved(1, 0);
        Ok(())
    }

    /// Writes the entry once under the object name and links the SPIR-V name to the same file.
    fn store_pair(
        &self,
        key: &[u8; 32],
        spirv_key: &[u8; 32],
        header: &[u8; HEADER_LEN],
        binary: &[u8],
        link: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let object_path = self.entry_path(key);
        let spirv_path = Self::entry_path_in(&self.spirv_root, spirv_key);
        let object_tmp = Self::tmp_beside(&object_path, key)?;
        Self::write_tmp(&object_tmp, header, binary)?;
        let spirv_tmp = match Self::tmp_beside(&spirv_path, spirv_key) {
            // The SPIR-V shard cannot be made: no link.
            Err(_) => None,
            Ok(tmp) => match Self::make_tmp(&tmp, || link(&object_tmp, &tmp)) {
                // The link is refused: the half-made name is removed, no link.
                Err(_) => {
                    let _ = std::fs::remove_file(&tmp);
                    None
                }
                Ok(()) => Some(tmp),
            },
        };
        if let Err(err) = Self::rename_tmp(&object_tmp, &object_path) {
            if let Some(tmp) = &spirv_tmp {
                let _ = std::fs::remove_file(tmp);
            }
            return Err(err);
        }
        self.count_saved(1, (HEADER_LEN + binary.len()) as u64);
        match spirv_tmp {
            Some(tmp) => {
                if Self::rename_tmp(&tmp, &spirv_path).is_ok() {
                    self.count_saved(1, 0);
                }
            }
            None => {
                let _ = self.save_spirv(spirv_key, binary);
            }
        }
        Ok(())
    }

    pub(crate) fn entry_count(&self) -> usize {
        let Ok(shards) = std::fs::read_dir(&self.root) else {
            return 0;
        };
        shards
            .flatten()
            .filter_map(|shard| std::fs::read_dir(shard.path()).ok())
            .flat_map(|entries| entries.flatten())
            .filter(|entry| {
                Path::new(&entry.file_name())
                    .extension()
                    .is_some_and(|ext| ext == ENTRY_EXT)
            })
            .count()
    }

    pub(crate) fn stats(&self) -> ObjectStoreStats {
        let hits = self.hits.load(Ordering::Relaxed);
        let misses = self.misses.load(Ordering::Relaxed);
        ObjectStoreStats {
            loads: hits + misses,
            hits,
            delta_hits: self.delta_hits.load(Ordering::Relaxed),
            misses,
            corrupt: self.corrupt.load(Ordering::Relaxed),
            bytes_loaded: self.bytes_loaded.load(Ordering::Relaxed),
            saves: self.saves.load(Ordering::Relaxed),
            bytes_saved: self.bytes_saved.load(Ordering::Relaxed),
        }
    }
}

fn entry_header(payload: &[u8]) -> [u8; HEADER_LEN] {
    let mut header = [0u8; HEADER_LEN];
    header[..8].copy_from_slice(FILE_MAGIC);
    header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    header[12..20].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    header[20..].copy_from_slice(&blake3::hash(payload).as_bytes()[..CHECKSUM_LEN]);
    header
}

fn check_entry(raw: &[u8]) -> Result<blake3::Hash, &'static str> {
    if raw.len() < HEADER_LEN {
        return Err("truncated header");
    }
    if &raw[..8] != FILE_MAGIC {
        return Err("bad magic");
    }
    if raw[8..12] != FORMAT_VERSION.to_le_bytes() {
        return Err("unknown format version");
    }
    let payload = &raw[HEADER_LEN..];
    let stated = u64::from_le_bytes(raw[12..20].try_into().unwrap());
    if stated == 0 {
        return Err("empty payload");
    }
    if stated != payload.len() as u64 {
        return Err("payload length mismatch");
    }
    let digest = blake3::hash(payload);
    if digest.as_bytes()[..CHECKSUM_LEN] != raw[20..HEADER_LEN] {
        return Err("checksum mismatch");
    }
    Ok(digest)
}

fn hold_directory(path: &Path) -> std::io::Result<File> {
    loop {
        std::fs::create_dir_all(path)?;
        let file = match File::open(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        file.lock_shared()?;
        if file.metadata()?.nlink() != 0 {
            return Ok(file);
        }
    }
}

fn idle_directory(dir: &Path) -> Option<File> {
    let file = File::open(dir).ok()?;
    file.try_lock().ok()?;
    (file.metadata().ok()?.nlink() != 0).then_some(file)
}

pub(crate) fn resolve_object_store_dir() -> PathBuf {
    objects_in(&crate::settings::settings().cache)
}

pub(super) fn objects_in(cache: &Path) -> PathBuf {
    cache.join("shader-objects")
}

pub(crate) fn shaders_dir() -> PathBuf {
    shaders_in(&crate::settings::settings().cache)
}

pub(crate) fn shaders_in(cache: &Path) -> PathBuf {
    cache.join("shaders")
}

pub(crate) fn new_sampler_generation() -> bool {
    let root = resolve_object_store_dir();
    if !root.exists() {
        return true;
    }
    let begin = || -> std::io::Result<()> {
        use std::io::Read;
        let mut generation = [0u8; 32];
        File::open("/dev/urandom")?.read_exact(&mut generation)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&root)?;
        tmp.write_all(&generation)?;
        tmp.as_file().sync_data()?;
        tmp.persist(root.join("literal-generation"))?;
        Ok(())
    };
    if let Err(why) = begin() {
        tracing::warn!(%why,"cannot isolate missing sampler positions");
        forget_here();
        return false;
    }
    true
}

impl ObjectStoreIdentity {
    pub(super) fn with_samplers(mut self, root: &Path) -> Self {
        match std::fs::read(root.join("literal-generation")) {
            Ok(bytes) if bytes.len() == 32 => {
                self.translator = *blake3::keyed_hash(&self.translator, &bytes).as_bytes()
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => forget_here(),
        }
        self
    }
}

pub(crate) fn forget_here() {
    SET_ASIDE.store(true, Ordering::Relaxed);
}

/// Writes no binary to the store from now on: a program may read a literal sampler slot that is
/// not kept past this run.
pub(crate) fn stop_keeping() {
    tracing::warn!("shader objects no longer kept");
    KEEPING_STOPPED.store(true, Ordering::Relaxed);
}

fn hex_32(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Reads the listed objects once at the start, so that a load finds its file in the kernel's page cache rather than on
/// the disk. Nothing is kept here: that memory is the kernel's to take back.
mod read_ahead {
    use std::collections::HashSet;
    use std::io::Read as _;
    use std::path::Path;
    use std::sync::OnceLock;
    use super::super::objects::warm;

    const CAP_BYTES: u64 = 1024 << 20;

    static STARTED: OnceLock<()> = OnceLock::new();

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n == "pengvin")).unwrap_or(false)
        })
    }

    pub(super) fn start(root: &Path) {
        if STARTED.set(()).is_err() {
            return;
        }
        let of = root.to_path_buf();
        let run = move || {
            let listed = listed_keys(&of);
            super::report_cache_opened(&of, || listed.len());
            let started = std::time::Instant::now();
            let (read, bytes) = read(&of, &listed, CAP_BYTES);
            tracing::info!(listed = listed.len(), read, mb = bytes >> 20, ms = started.elapsed().as_millis() as u64, "shader objects: read ahead");
        };
        if let Err(why) = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "pengvin-objects-ahead", 0, run) {
            tracing::warn!(%why, "shader objects: no thread to read ahead with");
            super::report_cache_opened(root, || listed_count(root));
        }
    }

    fn listed_keys(root: &Path) -> Vec<[u8; 32]> {
        if let Some(keys) = warm::listed_keys(root) {
            return keys;
        }
        // Older stores have only keys, until the first run records full inputs in this namespace.
        let bytes = std::fs::read(root.join("used.keys")).unwrap_or_default();
        let mut seen = HashSet::new();
        let mut keys: Vec<_> = bytes.as_chunks::<32>().0.iter().rev().copied()
            .filter(|key| seen.insert(*key)).take(warm::MAX_INPUTS).collect();
        keys.reverse();
        keys
    }

    pub(super) fn listed_count(root: &Path) -> usize {
        listed_keys(root).len()
    }

    /// Reads the objects of `keys`, the last used first, until `cap` bytes; returns how many there were, and their bytes.
    pub(super) fn read(root: &Path, keys: &[[u8; 32]], cap: u64) -> (u64, u64) {
        let (mut read, mut bytes) = (0u64, 0u64);
        let mut buf = Vec::new();
        for key in keys.iter().rev() {
            if bytes >= cap {
                break;
            }
            buf.clear();
            let path = super::ObjectStore::entry_path_in(root, key);
            if let Ok(len) = std::fs::File::open(path).and_then(|mut file| file.read_to_end(&mut buf)) {
                read += 1;
                bytes += len as u64;
            }
        }
        (read, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_identity() -> ObjectStoreIdentity {
        ObjectStoreIdentity {
            device: (0x1002, 0x7550),
            shader_binary_uuid: [0x11; 16],
            shader_binary_version: 3,
            translator: [0x22; 32],
            layout: [0x33; 32],
        }
    }

    fn key(first: u8, rest: u8) -> [u8; 32] {
        let mut k = [rest; 32];
        k[0] = first;
        k
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "pengvin-sobj-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn store(&self) -> ObjectStore {
            ObjectStore::open(self.0.clone(), test_identity())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn load_after(label: &str, damage: impl FnOnce(&mut Vec<u8>)) -> (Option<Vec<u8>>, ObjectStoreStats) {
        let scratch = Scratch::new(label);
        let k = key(0x5a, 0x01);
        let writer = scratch.store();
        writer.save(&k, b"radv-shader-binary-bytes").expect("save");
        let path = writer.entry_path(&k);
        let mut raw = std::fs::read(&path).expect("entry file");
        damage(&mut raw);
        std::fs::write(&path, &raw).expect("rewrite");
        let reader = scratch.store();
        let loaded = reader.load(&k);
        (loaded, reader.stats())
    }

    #[test]
    fn pruning_keeps_all_current_formats_within_budget_and_protects_active_stores() {
        let scratch = Scratch::new("prune");
        let hours_ago = |hours: u64| std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
        let age = |dir: &Path, hours: u64| std::fs::File::open(dir).unwrap().set_modified(hours_ago(hours)).unwrap();
        let store = scratch.store();
        let (k, merged) = (key(0x5a, 0x01), key(0x77, 0x01));
        store.save(&k, b"radv-shader-binary-bytes").unwrap();
        store.save_spirv(&k, b"spirv-bytes").unwrap();
        store.save_merged(&k, &merged, 3).unwrap();
        let open = store.dir_names();
        for name in &open {
            age(&scratch.0.join(name), 5);
        }
        // An identity's `-merged` directory goes with its store, and its most recent use counts for both.
        let others = [
            ("v2-aaaaaaaaaaaaaaaa", 1, true),
            ("v2-aaaaaaaaaaaaaaaa-merged", 6, true),
            ("spirv-v1-aaaaaaaaaaaaaaaa", 1, true),
            ("v2-bbbbbbbbbbbbbbbb", 2, true),
            ("v2-bbbbbbbbbbbbbbbb-merged", 2, true),
            ("spirv-v1-bbbbbbbbbbbbbbbb", 2, true),
            ("v1-cccccccccccccccc", 0, false),
            ("unrelated", 9, true),
        ];
        for (name, hours, _) in others {
            let dir = scratch.0.join(name);
            std::fs::create_dir_all(dir.join("ab")).unwrap();
            std::fs::write(dir.join("ab").join("entry.sobj"), b"x").unwrap();
            age(&dir, hours);
        }
        std::fs::write(scratch.0.join("v2-a-file"), b"x").unwrap();

        budget::prune(&scratch.0, &open, 1 << 20);

        for name in &open {
            assert!(scratch.0.join(name).is_dir(), "the open store's {name}");
        }
        assert_eq!(store.load_merged(&k), Some((merged, 3)));
        for (name, _, kept) in others {
            assert_eq!(scratch.0.join(name).is_dir(), kept, "{name}");
        }
        budget::prune(&scratch.0, &open, 0);
        assert!(!scratch.0.join("v2-bbbbbbbbbbbbbbbb").exists());
        assert!(store.contains(&k));
        assert!(scratch.0.join("v2-a-file").is_file());
        let open_used = std::fs::metadata(store.root()).unwrap().modified().unwrap();
        assert!(open_used > hours_ago(1), "the open store is marked used, so another identity's run keeps it");
    }

    #[test]
    fn benchmark_lists_distinct_keys_for_the_active_store_only() {
        let scratch = Scratch::new("benchmark-cache");
        let store = scratch.store();
        let other_identity = ObjectStoreIdentity { shader_binary_version: 99, ..test_identity() };
        let other = ObjectStore::open(scratch.0.clone(), other_identity);
        std::fs::create_dir_all(other.root()).unwrap();
        std::fs::write(other.root().join("used.keys"), [1; 32]).unwrap();

        let cold = store.cache_observation().unwrap();
        assert_eq!(cold.key, test_identity().dir_name());
        assert_eq!(cold.listed, 0);

        std::fs::create_dir_all(store.root()).unwrap();
        std::fs::write(store.root().join("used.keys"), [[1; 32], [2; 32], [1; 32]].concat()).unwrap();
        let warm = store.cache_observation().unwrap();
        assert_eq!(warm.key, cold.key);
        assert_eq!(warm.listed, 2);

        // A full input history replaces the old key-only list, even for registry hits.
        std::fs::write(store.root().join("made.inputs"), [3; 52]).unwrap();
        assert_eq!(store.cache_observation().unwrap().listed, 1);
    }

    #[test]
    fn reading_ahead_takes_the_last_used_first_and_stops_at_its_cap() {
        let scratch = Scratch::new("read-ahead");
        let store = scratch.store();
        let (old, new, gone) = (key(1, 1), key(2, 2), key(3, 3));
        store.save(&old, &[1; 1000]).unwrap();
        store.save(&new, &[2; 10]).unwrap();
        let one = (HEADER_LEN + 10) as u64;
        assert_eq!(read_ahead::read(store.root(), &[old, gone, new], 1), (1, one), "the cap is met by the newest");
        assert_eq!(read_ahead::read(store.root(), &[old, gone, new], 1 << 20), (2, one + (HEADER_LEN + 1000) as u64));
    }

    #[test]
    fn a_merged_record_loads_only_as_it_was_saved() {
        let scratch = Scratch::new("merged");
        let store = scratch.store();
        let merged = key(0x77, 0x01);
        type Case<'a> = (&'a str, u32, Option<&'a [u8]>, Option<([u8; 32], u32)>);
        let cases: [Case; 3] = [
            ("a record as saved", 3, None, Some((merged, 3))),
            ("a variant past the last program", pengvin_shader::merge::MAX_PROGRAMS as u32, None, None),
            ("a record with a word more", 3, Some(&[0, 0, 0, 0]), None),
        ];
        for (k, (what, variant, extra, want)) in cases.into_iter().enumerate() {
            // Arrange
            let member = key(0x10, k as u8);
            match extra {
                None => store.save_merged(&member, &merged, variant).map(drop),
                Some(extra) => store.save_in(&store.merged_root, &member, &[merged.as_slice(), &variant.to_le_bytes(), extra].concat()).map(drop),
            }
            .expect("saved");

            // Act
            let got = store.load_merged(&member);

            // Assert
            assert_eq!(got, want, "{what}");
        }
    }

    #[test]
    fn another_identity_does_not_see_the_entries() {
        let scratch = Scratch::new("identity");
        let k = key(0x01, 0x02);
        scratch.store().save(&k, b"driver-a").expect("save");

        let mut uuid = test_identity();
        uuid.shader_binary_uuid[15] ^= 1;
        let mut version = test_identity();
        version.shader_binary_version += 1;
        let mut translator = test_identity();
        translator.translator[0] ^= 1;
        let mut layout = test_identity();
        layout.layout[0] ^= 1;
        for other in [uuid, version, translator, layout] {
            let store = ObjectStore::open(scratch.0.clone(), other);
            assert_ne!(store.root(), scratch.store().root());
            assert!(!store.contains(&k));
            assert_eq!(store.load(&k), None);
            assert_eq!(store.entry_count(), 0);
            assert_eq!(store.stats().corrupt, 0);
        }
        assert_eq!(scratch.store().load(&k).as_deref(), Some(b"driver-a".as_slice()));
    }

    #[test]
    fn a_damaged_entry_file_is_one_corrupt_miss() {
        type Damage = fn(&mut Vec<u8>);
        let cases: [(&str, Damage); 7] = [
            ("truncated", |raw| raw.truncate(raw.len() - 5)),
            ("truncated-header", |raw| raw.truncate(HEADER_LEN - 1)),
            ("flipped", |raw| raw[HEADER_LEN + 4] ^= 0x01),
            ("magic", |raw| raw[0] = b'X'),
            ("version", |raw| raw[8] = 2),
            ("empty", |raw| raw.clear()),
            ("trailing", |raw| raw.push(0)),
        ];
        for (name, damage) in cases {
            let (loaded, stats) = load_after(name, damage);
            assert_eq!(loaded, None, "case {name}");
            assert_eq!(stats, ObjectStoreStats { loads: 1, misses: 1, corrupt: 1, ..Default::default() }, "case {name}");
        }
    }

    #[test]
    fn concurrent_saves_of_one_key_leave_one_whole_entry() {
        let scratch = Scratch::new("same-key");
        let store = scratch.store();
        let k = key(0xdd, 0x01);
        let binary = vec![0x5a; 4096];
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..8 {
                        store.save(&k, &binary).expect("save");
                    }
                });
            }
        });
        assert_eq!(store.load(&k), Some(binary));
        assert_eq!(store.entry_count(), 1);
        let shard = store.entry_path(&k).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(shard).unwrap().count(), 1, "no temp file left behind");
    }

    #[test]
    fn spirv_delta_store_reuses_binary_across_translator_builds_and_isolates_driver_or_layout() {
        let scratch = Scratch::new("spirv-delta");
        let id_a = ObjectStoreIdentity {
            device: (0x1002, 0x7550),
            shader_binary_uuid: [0x22; 16],
            shader_binary_version: 1,
            translator: [0xAA; 32],
            layout: [0x11; 32],
        };
        let id_b = ObjectStoreIdentity { translator: [0xBB; 32], ..id_a };
        let id_other_driver = ObjectStoreIdentity { shader_binary_uuid: [0x33; 16], ..id_a };
        let id_other_layout = ObjectStoreIdentity { layout: [0x44; 32], ..id_a };

        assert_ne!(id_a.dir_name(), id_b.dir_name());
        assert_eq!(id_a.spirv_dir_name(), id_b.spirv_dir_name());
        assert_ne!(id_a.spirv_dir_name(), id_other_driver.spirv_dir_name());
        assert_ne!(id_a.spirv_dir_name(), id_other_layout.spirv_dir_name());

        let store_a = ObjectStore::open(scratch.0.clone(), id_a);
        let key = [0x01; 32];
        let spirv_key = [0x99; 32];
        let binary = b"compiled-driver-binary".to_vec();
        store_a.save(&key, &binary).unwrap();
        store_a.save_spirv(&spirv_key, &binary).unwrap();

        let other_gpu = ObjectStoreIdentity { device: (0x1002, 0x73df), ..id_a };
        let other = ObjectStore::open(scratch.0.clone(), other_gpu);
        assert_eq!(other.load(&key), None);
        assert_eq!(other.load_spirv(&spirv_key), None);

        let store_b = ObjectStore::open(scratch.0.clone(), id_b);
        assert_eq!(store_b.load(&key), None);
        assert_eq!(store_b.load_spirv(&spirv_key), Some(binary));
        assert_eq!(store_b.stats().delta_hits, 0);
        store_b.record_delta_hit();
        assert_eq!(store_b.stats().delta_hits, 1);

        let store_other = ObjectStore::open(scratch.0.clone(), id_other_driver);
        assert_eq!(store_other.load_spirv(&spirv_key), None);
        let store_layout = ObjectStore::open(scratch.0.clone(), id_other_layout);
        assert_eq!(store_layout.load_spirv(&spirv_key), None);
    }

    fn spirv_entry_path(store: &ObjectStore, spirv_key: &[u8; 32]) -> PathBuf {
        ObjectStore::entry_path_in(&store.spirv_root, spirv_key)
    }

    fn inode(path: &Path) -> u64 {
        std::fs::metadata(path).expect("entry file").ino()
    }

    fn links(path: &Path) -> u64 {
        std::fs::metadata(path).expect("entry file").nlink()
    }

    /// Every temporary file in the shard directories of the object and the SPIR-V root.
    fn leftover_tmp_files(store: &ObjectStore) -> Vec<PathBuf> {
        [&store.root, &store.spirv_root]
            .into_iter()
            .filter_map(|root| std::fs::read_dir(root).ok())
            .flat_map(|shards| shards.flatten())
            .filter_map(|shard| std::fs::read_dir(shard.path()).ok())
            .flat_map(|files| files.flatten())
            .map(|file| file.path())
            .filter(|file| file.extension().is_some_and(|ext| ext == "tmp"))
            .collect()
    }

    fn entry_len(binary: &[u8]) -> u64 {
        (HEADER_LEN + binary.len()) as u64
    }

    /// A link that fails, after leaving an empty file under the new name as a broken one may.
    fn refuse(kind: std::io::ErrorKind) -> impl Fn(&Path, &Path) -> std::io::Result<()> {
        move |_, to| {
            let _ = std::fs::write(to, b"");
            Err(kind.into())
        }
    }

    /// Flips one bit of the byte at offset `at` of the entry file, in place.
    fn damage_in_place(path: &Path, at: usize) {
        let mut raw = std::fs::read(path).expect("entry file");
        raw[at] ^= 0x01;
        std::fs::write(path, &raw).expect("damaged in place");
    }

    #[test]
    fn a_saved_pair_is_one_inode_under_both_keys() {
        // Arrange
        let scratch = Scratch::new("pair-link");
        let store = scratch.store();
        let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
        let binary = vec![0x5a; 256];

        // Act
        store.save_with_spirv(&k, Some(&sk), true, &binary).expect("pair save");

        // Assert
        assert_eq!(store.load(&k).as_ref(), Some(&binary));
        assert_eq!(store.load_spirv(&sk).as_ref(), Some(&binary));
        let (object, spirv) = (store.entry_path(&k), spirv_entry_path(&store, &sk));
        assert_eq!(inode(&object), inode(&spirv), "one inode under both names");
        assert_eq!(links(&object), 2);
        assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new());
        let stats = store.stats();
        assert_eq!(stats.saves, 2, "both names are stored");
        assert_eq!(stats.bytes_saved, entry_len(&binary), "the bytes are written once");
    }

    #[test]
    fn a_refused_link_leaves_two_whole_entries() {
        use std::io::ErrorKind::*;
        let kinds = [PermissionDenied, Unsupported, CrossesDevices, NotFound, AlreadyExists, Other];
        for kind in kinds {
            // Arrange
            let scratch = Scratch::new("pair-refused");
            let store = scratch.store();
            let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
            let binary = vec![0x5a; 256];

            // Act
            store
                .save_with_spirv_by(&k, Some(&sk), true, &binary, &refuse(kind))
                .expect("pair save");

            // Assert
            let (object, spirv) = (store.entry_path(&k), spirv_entry_path(&store, &sk));
            assert_ne!(inode(&object), inode(&spirv), "{kind:?}");
            assert_eq!(store.load(&k).as_ref(), Some(&binary), "{kind:?}");
            assert_eq!(store.load_spirv(&sk).as_ref(), Some(&binary), "{kind:?}");
            assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new(), "{kind:?}");
            let stats = store.stats();
            assert_eq!(stats.saves, 2, "{kind:?}");
            assert_eq!(stats.bytes_saved, 2 * entry_len(&binary), "{kind:?}");
        }
    }

    #[test]
    fn rewriting_one_name_of_a_pair_leaves_the_other_whole() {
        #[derive(Clone, Copy)]
        enum Rewrite {
            ObjectAlone,
            SpirvAlone,
            ObjectInAPairSave,
            SpirvInAPairSave,
            ObjectAdoptingAnotherSpirvEntry,
        }
        use Rewrite::*;
        let (old, new) = (vec![0x5a; 64], vec![0xa5; 80]);
        // (case, how the name is rewritten, the rewritten name is the object name). Saving `k` under
        // a second SPIR-V key does not happen in a run; here it is the way to rewrite an object name
        // that is still a link to another name's file.
        let cases = [
            ("object name saved alone", ObjectAlone, true),
            ("spirv name saved alone", SpirvAlone, false),
            ("object name replaced by a pair save", ObjectInAPairSave, true),
            ("spirv name replaced by a pair save", SpirvInAPairSave, false),
            ("object name linked to another spirv entry", ObjectAdoptingAnotherSpirvEntry, true),
        ];
        for (case, how, rewrite_object) in cases {
            // Arrange
            let scratch = Scratch::new("pair-rewrite");
            let store = scratch.store();
            let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
            let (other_k, other_sk) = (key(0xa3, 0x03), key(0xb4, 0x04));
            store.save_with_spirv(&k, Some(&sk), true, &old).expect("pair save");
            if matches!(how, ObjectAdoptingAnotherSpirvEntry) {
                store.save_spirv(&other_sk, &new).expect("another spirv entry");
            }

            // Act
            match how {
                ObjectAlone => store.save(&k, &new).map(drop),
                SpirvAlone => store.save_spirv(&sk, &new).map(drop),
                ObjectInAPairSave => store.save_with_spirv(&k, Some(&other_sk), true, &new),
                SpirvInAPairSave => store.save_with_spirv(&other_k, Some(&sk), true, &new),
                ObjectAdoptingAnotherSpirvEntry => {
                    store.save_with_spirv(&k, Some(&other_sk), false, &new)
                }
            }
            .expect("rewrite");

            // Assert
            let (kept, rewritten) = if rewrite_object {
                (store.load_spirv(&sk), store.load(&k))
            } else {
                (store.load(&k), store.load_spirv(&sk))
            };
            assert_eq!(kept.as_ref(), Some(&old), "{case}: the other name");
            assert_eq!(rewritten.as_ref(), Some(&new), "{case}: the rewritten name");
            let also_new = match how {
                ObjectInAPairSave | ObjectAdoptingAnotherSpirvEntry => Some(store.load_spirv(&other_sk)),
                SpirvInAPairSave => Some(store.load(&other_k)),
                ObjectAlone | SpirvAlone => None,
            };
            if let Some(loaded) = also_new {
                assert_eq!(loaded.as_ref(), Some(&new), "{case}: the second name of the save");
            }
            let (object, spirv) = (store.entry_path(&k), spirv_entry_path(&store, &sk));
            assert_ne!(inode(&object), inode(&spirv), "{case}");
            assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new(), "{case}");
        }
    }

    #[test]
    fn a_replacing_pair_save_replaces_both_names() {
        let (old, new) = (vec![0x5a; 64], vec![0xa5; 80]);
        // (case, replace_spirv, binary saved, bytes the spirv entry holds after, spirv inode kept,
        // object name on the spirv entry's inode)
        let cases = [
            ("replace with new bytes", true, &new, &new, false, true),
            ("keep other bytes", false, &new, &old, true, false),
            ("replace with equal bytes", true, &old, &old, true, true),
        ];
        for (case, replace, binary, want_spirv, keeps_inode, shared) in cases {
            // Arrange
            let scratch = Scratch::new("pair-replace");
            let store = scratch.store();
            let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
            store.save_spirv(&sk, &old).expect("spirv entry");
            let spirv = spirv_entry_path(&store, &sk);
            let before = inode(&spirv);

            // Act
            store.save_with_spirv(&k, Some(&sk), replace, binary).expect("pair save");

            // Assert
            assert_eq!(store.load(&k).as_ref(), Some(binary), "{case}");
            assert_eq!(store.load_spirv(&sk).as_ref(), Some(want_spirv), "{case}");
            assert_eq!(inode(&spirv) == before, keeps_inode, "{case}: spirv inode");
            assert_eq!(inode(&store.entry_path(&k)) == inode(&spirv), shared, "{case}: one inode");
            assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new(), "{case}");
        }
    }

    #[test]
    fn a_damaged_linked_entry_is_repaired_for_both_names() {
        // Arrange
        let scratch = Scratch::new("pair-damaged");
        let store = scratch.store();
        let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
        let binary = vec![0x5a; 256];
        store.save_with_spirv(&k, Some(&sk), true, &binary).expect("pair save");
        damage_in_place(&store.entry_path(&k), HEADER_LEN + 2);
        assert_eq!(store.load(&k), None, "the damage is seen through the object name");
        assert_eq!(store.load_spirv(&sk), None, "and through the SPIR-V name");

        // Act
        store.save_with_spirv(&k, Some(&sk), true, &binary).expect("repairing save");

        // Assert
        assert_eq!(store.load(&k).as_ref(), Some(&binary));
        assert_eq!(store.load_spirv(&sk).as_ref(), Some(&binary));
        assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new());
    }

    #[test]
    fn removing_one_name_keeps_the_other() {
        for remove_object_side in [true, false] {
            // Arrange
            let scratch = Scratch::new("pair-remove");
            let store = scratch.store();
            let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
            let binary = vec![0x5a; 256];
            store.save_with_spirv(&k, Some(&sk), true, &binary).expect("pair save");

            // Act
            let gone = if remove_object_side { &store.root } else { &store.spirv_root };
            std::fs::remove_dir_all(gone).expect("remove one identity directory");

            // Assert
            let kept = if remove_object_side { store.load_spirv(&sk) } else { store.load(&k) };
            assert_eq!(kept.as_ref(), Some(&binary), "object side removed: {remove_object_side}");
        }
    }

    #[test]
    fn concurrent_saves_of_one_pair_leave_whole_entries_and_no_tmp() {
        // Arrange
        let scratch = Scratch::new("pair-same-key");
        let store = scratch.store();
        let (k, sk) = (key(0xdd, 0x01), key(0xee, 0x02));
        let binary = vec![0x5a; 4096];

        // Act
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..8 {
                        store.save_with_spirv(&k, Some(&sk), true, &binary).expect("pair save");
                    }
                });
            }
        });

        // Assert
        assert_eq!(store.load(&k).as_ref(), Some(&binary));
        assert_eq!(store.load_spirv(&sk).as_ref(), Some(&binary));
        assert_eq!(store.entry_count(), 1);
        assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_spirv_name_that_cannot_be_replaced_leaves_the_object_entry_whole() {
        // Arrange
        let scratch = Scratch::new("pair-spirv-blocked");
        let store = scratch.store();
        let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
        let binary = vec![0x5a; 256];
        std::fs::create_dir_all(spirv_entry_path(&store, &sk)).expect("a directory in the way");

        // Act
        let saved = store.save_with_spirv(&k, Some(&sk), true, &binary);

        // Assert
        saved.expect("the failed SPIR-V name is not an error");
        assert_eq!(store.load(&k).as_ref(), Some(&binary));
        assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new());
        let stats = store.stats();
        assert_eq!(stats.saves, 1, "only the object name is stored");
        assert_eq!(stats.bytes_saved, entry_len(&binary));
    }

    #[test]
    fn an_object_name_that_cannot_be_replaced_leaves_no_spirv_name_and_no_tmp() {
        // Arrange
        let scratch = Scratch::new("pair-object-blocked");
        let store = scratch.store();
        let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
        let binary = vec![0x5a; 256];
        std::fs::create_dir_all(store.entry_path(&k)).expect("a directory in the way");

        // Act
        let saved = store.save_with_spirv(&k, Some(&sk), true, &binary);

        // Assert
        assert!(saved.is_err(), "the object name is not stored");
        assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new());
        assert_eq!(store.load_spirv(&sk), None);
        let stats = store.stats();
        assert_eq!(stats.saves, 0);
        assert_eq!(stats.bytes_saved, 0);
    }

    #[test]
    fn an_existing_spirv_entry_is_adopted_only_when_equal() {
        #[derive(Clone, Copy)]
        enum Spirv {
            Equal,
            Other,
            // One bit of the byte at this offset of the entry file is flipped.
            Damaged(usize),
            Linked,
        }
        use Spirv::*;
        let binary = vec![0x5a; 128];
        // (case, the spirv entry, the link works, the object shares the spirv entry's inode)
        let cases = [
            ("equal bytes", Equal, true, true),
            ("different bytes", Other, true, false),
            ("damaged in the header", Damaged(HEADER_LEN - 1), true, false),
            ("damaged in the first payload byte", Damaged(HEADER_LEN), true, false),
            ("damaged in the third payload byte", Damaged(HEADER_LEN + 2), true, false),
            ("damaged in the last payload byte", Damaged(HEADER_LEN + binary.len() - 1), true, false),
            ("refused link", Equal, false, false),
            ("the same pair again", Linked, true, true),
        ];
        for (case, spirv_entry, link_works, adopted) in cases {
            // Arrange
            let scratch = Scratch::new("adopt");
            let store = scratch.store();
            let (k, sk) = (key(0xa1, 0x01), key(0xb2, 0x02));
            let other = vec![0xa5; 128];
            if matches!(spirv_entry, Linked) {
                store.save_with_spirv(&k, Some(&sk), true, &binary).expect("pair");
            } else {
                let held = if matches!(spirv_entry, Other) { &other } else { &binary };
                store.save_spirv(&sk, held).expect("spirv entry");
            }
            let spirv = spirv_entry_path(&store, &sk);
            if let Damaged(at) = spirv_entry {
                damage_in_place(&spirv, at);
            }
            let (spirv_before, spirv_inode) = (std::fs::read(&spirv).unwrap(), inode(&spirv));
            let before = store.stats();

            // Act
            let real = |from: &Path, to: &Path| std::fs::hard_link(from, to);
            let refused = refuse(std::io::ErrorKind::PermissionDenied);
            let link: &dyn Fn(&Path, &Path) -> std::io::Result<()> =
                if link_works { &real } else { &refused };
            store.save_with_spirv_by(&k, Some(&sk), false, &binary, link).expect("save");

            // Assert
            assert_eq!(store.load(&k).as_ref(), Some(&binary), "{case}");
            let spirv_now = std::fs::read(&spirv).unwrap();
            assert_eq!(spirv_now, spirv_before, "{case}: spirv entry untouched");
            assert_eq!(inode(&spirv), spirv_inode, "{case}");
            assert_eq!(inode(&store.entry_path(&k)) == spirv_inode, adopted, "{case}");
            let stats = store.stats();
            assert_eq!(stats.saves, before.saves + 1, "{case}");
            let written = if adopted { 0 } else { entry_len(&binary) };
            assert_eq!(stats.bytes_saved, before.bytes_saved + written, "{case}");
            assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new(), "{case}");
        }
    }

    /// A link that first leaves a second name of the entry at `stale` where the temporary name is
    /// about to be made, as a killed process does, then links for real. `calls` counts its calls.
    fn link_over_leftover<'a>(
        stale: &'a Path,
        calls: &'a std::cell::Cell<u32>,
    ) -> impl Fn(&Path, &Path) -> std::io::Result<()> + 'a {
        move |from, to| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                std::fs::hard_link(stale, to).expect("the leftover");
            }
            std::fs::hard_link(from, to)
        }
    }

    #[test]
    fn a_leftover_temporary_name_that_links_a_stored_entry_is_replaced_not_written_through() {
        // Arrange
        let scratch = Scratch::new("tmp-leftover");
        let store = scratch.store();
        let (k, other) = (key(0xa1, 0x01), key(0xa2, 0x02));
        store.save(&k, &[0x5a; 64]).expect("stored entry");
        let entry = store.entry_path(&k);
        let (held, held_inode) = (std::fs::read(&entry).unwrap(), inode(&entry));
        let tmp = ObjectStore::tmp_beside(&entry, &other).expect("temporary name");
        std::fs::hard_link(&entry, &tmp).expect("the leftover is a second name of the entry");
        let binary = vec![0xa5; 48];

        // Act
        ObjectStore::write_tmp(&tmp, &entry_header(&binary), &binary).expect("write");

        // Assert
        assert_eq!(std::fs::read(&entry).unwrap(), held, "the stored entry keeps every byte");
        assert_eq!(links(&entry), 1, "the leftover name is unlinked from it");
        assert_ne!(inode(&tmp), held_inode, "the temporary name is another file");
        let raw = std::fs::read(&tmp).unwrap();
        assert_eq!((raw.len() as u64, &raw[HEADER_LEN..]), (entry_len(&binary), &binary[..]));
    }

    #[test]
    fn a_temporary_name_that_cannot_be_unlinked_is_the_error_and_stays_as_it_was() {
        // Arrange
        let scratch = Scratch::new("tmp-blocked");
        let store = scratch.store();
        let (k, other) = (key(0xa1, 0x01), key(0xa2, 0x02));
        store.save(&k, &[0x5a; 64]).expect("stored entry");
        let entry = store.entry_path(&k);
        let held = std::fs::read(&entry).unwrap();
        let tmp = ObjectStore::tmp_beside(&entry, &other).expect("temporary name");
        std::fs::create_dir(&tmp).expect("a directory in the way");
        std::fs::write(tmp.join("inside"), b"x").expect("so that it is not empty");
        let binary = vec![0xa5; 48];

        // Act
        let written = ObjectStore::write_tmp(&tmp, &entry_header(&binary), &binary);

        // Assert
        let err = written.expect_err("the second try fails as well");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(tmp.join("inside")).unwrap(), b"x", "the directory is untouched");
        assert_eq!(std::fs::read(&entry).unwrap(), held);
        assert_eq!(std::fs::read_dir(entry.parent().unwrap()).unwrap().count(), 2, "entry and directory");
    }

    #[test]
    fn a_temporary_name_is_made_again_once_and_only_when_it_was_taken() {
        use std::io::ErrorKind::*;
        // (case, kind of the first failure, the second try works, calls, stale name still there)
        let cases = [
            ("taken, then free", AlreadyExists, true, 2, false),
            ("taken twice", AlreadyExists, false, 2, false),
            ("another error", PermissionDenied, true, 1, true),
            ("a name that is not there", NotFound, true, 1, true),
        ];
        for (case, kind, second_works, want_calls, stale_stays) in cases {
            let made_ok = second_works && want_calls == 2;
            // Arrange
            let scratch = Scratch::new("tmp-again");
            std::fs::create_dir_all(&scratch.0).unwrap();
            let tmp = scratch.0.join("x.tmp");
            std::fs::write(&tmp, b"stale").unwrap();
            let calls = std::cell::Cell::new(0);

            // Act
            let made = ObjectStore::make_tmp(&tmp, || {
                calls.set(calls.get() + 1);
                if calls.get() == 2 && second_works { Ok(()) } else { Err(kind.into()) }
            });

            // Assert
            assert_eq!(made.as_ref().map_err(|err| err.kind()), if made_ok { Ok(&()) } else { Err(kind) }, "{case}");
            assert_eq!(calls.get(), want_calls, "{case}: calls");
            assert_eq!(tmp.exists(), stale_stays, "{case}: the stale name");
        }
    }

    #[test]
    fn an_adopting_save_replaces_a_leftover_link_name_and_leaves_its_entry_whole() {
        // Arrange
        let scratch = Scratch::new("adopt-leftover");
        let store = scratch.store();
        let (k, sk, other_k, bystander) = (key(0xa1, 0x01), key(0xb2, 0x02), key(0xa3, 0x03), key(0xa4, 0x04));
        let binary = vec![0x5a; 64];
        store.save_with_spirv(&k, Some(&sk), true, &binary).expect("pair save");
        store.save(&bystander, &[0xa5; 32]).expect("the entry the leftover links to");
        let (entry, spirv) = (store.entry_path(&bystander), spirv_entry_path(&store, &sk));
        let (held, held_inode) = (std::fs::read(&entry).unwrap(), inode(&entry));
        let calls = std::cell::Cell::new(0);

        // Act
        let link = link_over_leftover(&entry, &calls);
        store.save_with_spirv_by(&other_k, Some(&sk), false, &binary, &link).expect("adopting save");

        // Assert
        assert_eq!(calls.get(), 2, "the link was made again");
        assert_eq!(inode(&store.entry_path(&other_k)), inode(&spirv), "linked, not written");
        assert_eq!(links(&spirv), 3);
        assert_eq!((std::fs::read(&entry).unwrap(), inode(&entry), links(&entry)), (held, held_inode, 1));
        assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_pair_save_replaces_a_leftover_link_name_and_leaves_its_entry_whole() {
        // Arrange
        let scratch = Scratch::new("pair-leftover");
        let store = scratch.store();
        let (k, sk, bystander) = (key(0xa1, 0x01), key(0xb2, 0x02), key(0xa4, 0x04));
        store.save(&bystander, &[0xa5; 32]).expect("the entry the leftover links to");
        let entry = store.entry_path(&bystander);
        let (held, held_inode) = (std::fs::read(&entry).unwrap(), inode(&entry));
        let binary = vec![0x5a; 64];
        let calls = std::cell::Cell::new(0);

        // Act
        let link = link_over_leftover(&entry, &calls);
        store.save_with_spirv_by(&k, Some(&sk), true, &binary, &link).expect("pair save");

        // Assert
        let (object, spirv) = (store.entry_path(&k), spirv_entry_path(&store, &sk));
        assert_eq!(calls.get(), 2, "the link was made again");
        assert_eq!((inode(&object), links(&object)), (inode(&spirv), 2), "one inode under both names");
        assert_eq!((std::fs::read(&entry).unwrap(), inode(&entry), links(&entry)), (held, held_inode, 1));
        assert_eq!(leftover_tmp_files(&store), Vec::<PathBuf>::new());
    }
}
