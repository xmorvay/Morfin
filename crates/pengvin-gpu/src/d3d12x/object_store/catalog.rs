use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use super::super::pipeline::{Built, Refusal, Why};
use super::{ObjectStore, ObjectStoreIdentity, hex_32};

pub(super) type Key = [u8; 32];
const DATABASE: &str = "catalog-v1.sqlite3";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS stores(
    root TEXT PRIMARY KEY, vendor INTEGER, device INTEGER, uuid BLOB, version INTEGER,
    translator BLOB, layout BLOB, used INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS generators(
    root TEXT PRIMARY KEY, source BLOB
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS bindings(
    root TEXT, key BLOB, slots BLOB, digest BLOB, PRIMARY KEY(root,key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS binaries(
    root TEXT, key BLOB, digest BLOB, cost INTEGER DEFAULT 0, uses INTEGER DEFAULT 0,
    used INTEGER, PRIMARY KEY(root,key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS identical ON binaries(digest);
CREATE TABLE IF NOT EXISTS rejected(
    target TEXT, digest BLOB, PRIMARY KEY(target,digest)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS translations(
    recipe BLOB, paths INTEGER, signature BLOB, digest BLOB, cost INTEGER, uses INTEGER DEFAULT 0,
    used INTEGER, PRIMARY KEY(recipe,signature)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS modules ON translations(digest);
CREATE TABLE IF NOT EXISTS plans(
    kind TEXT, seed BLOB, root TEXT, indexed INTEGER, shards BLOB, journal BLOB, PRIMARY KEY(kind,seed)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS members(
    kind TEXT, seed BLOB, shard INTEGER, keys BLOB, PRIMARY KEY(kind,seed,shard)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS jobs(
    root TEXT, key BLOB, objects BLOB, cost INTEGER, used INTEGER, status INTEGER, PRIMARY KEY(root,key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sequence(
    root TEXT, key BLOB, phase INTEGER, position INTEGER, waits INTEGER, runs INTEGER, used INTEGER,
    PRIMARY KEY(root,key)
) WITHOUT ROWID;
";

fn connect(base: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(base.join(DATABASE))?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA trusted_schema=OFF;")?;
    db.execute_batch(SCHEMA)?;
    Ok(db)
}

fn corrupt(why: &rusqlite::Error) -> bool {
    matches!(
        why.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    )
}

fn invalid_header(base: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = File::open(base.join(DATABASE)) else {
        return false;
    };
    let Ok(meta) = file.metadata() else { return false };
    if meta.len() == 0 {
        return false;
    }
    let mut header = [0; 16];
    !meta.len().is_multiple_of(512) || (file.read_exact(&mut header).is_ok() && &header != b"SQLite format 3\0")
}

fn recover_database(base: &Path, guard: &File) -> Result<Connection, Box<dyn std::error::Error>> {
    let suspect = base.join("catalog.suspect");
    let checked = || -> rusqlite::Result<Option<Connection>> {
        if invalid_header(base) {
            return Ok(None);
        }
        let db = connect(base)?;
        if suspect.exists() {
            let integrity = db.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))?;
            if integrity != "ok" {
                return Ok(None);
            }
            let _ = std::fs::remove_file(&suspect);
        }
        Ok(Some(db))
    };
    let open = || match checked() {
        Err(why) if corrupt(&why) => Ok(None),
        result => result,
    };
    if let Some(db) = open()? {
        return Ok(db);
    }
    guard.try_lock()?;
    if let Some(db) = open()? {
        return Ok(db);
    }
    for suffix in ["-wal", "-shm", "-journal", ""] {
        let name = format!("{DATABASE}{suffix}");
        match std::fs::rename(base.join(&name), base.join(format!("{name}.damaged"))) {
            Ok(()) => {}
            Err(why) if why.kind() == std::io::ErrorKind::NotFound && !suffix.is_empty() => {}
            Err(why) => return Err(why.into()),
        }
    }
    let _ = std::fs::remove_file(suspect);
    tracing::warn!("rebuilding the shader catalog from retained objects");
    Ok(connect(base)?)
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
pub(in crate::d3d12x) enum Outcome {
    Ready = 0,
    Translation = 1,
    Driver = 2,
    Retry = 3,
    Quarantined = 4,
    Pending = 5,
}

impl Outcome {
    pub(in crate::d3d12x) fn of(result: Built, refusal: Option<&Refusal>) -> Self {
        match refusal.map(|r| &r.why) {
            Some(Why::Translation(_)) => Self::Translation,
            Some(Why::Driver(_)) => Self::Driver,
            _ if result == Built::Failed => Self::Retry,
            _ => Self::Ready,
        }
    }
}

pub(in crate::d3d12x) struct Catalog {
    db: Mutex<Connection>,
    _guard: File,
    root: String,
    base: PathBuf,
    identity: ObjectStoreIdentity,
    pub restored: AtomicU64,
    pub translated: AtomicU64,
    pub recovered: AtomicU64,
    pub saved_us: AtomicU64,
}

impl Catalog {
    pub(super) fn open(base: &Path, id: ObjectStoreIdentity) -> Result<Self, Box<dyn std::error::Error>> {
        let guard = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(base.join("catalog.lock"))?;
        guard.lock_shared()?;
        let db = recover_database(base, &guard)?;
        guard.lock_shared()?;
        let root = id.dir_name();
        db.execute(
            "INSERT OR REPLACE INTO stores VALUES (?,?,?,?,?,?,?,unixepoch())",
            params![
                root,
                id.device.0,
                id.device.1,
                id.shader_binary_uuid,
                id.shader_binary_version,
                id.translator,
                id.layout
            ],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO generators VALUES (?,?)",
            params![root, pengvin_shader::SOURCE_HASH],
        )?;
        Ok(Self {
            db: Mutex::new(db),
            _guard: guard,
            base: base.to_owned(),
            root,
            identity: id,
            restored: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            recovered: AtomicU64::new(0),
            saved_us: AtomicU64::new(0),
        })
    }

    pub(super) fn access<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Option<T> {
        f(&mut self.db.lock().unwrap_or_else(|e| e.into_inner()))
            .inspect_err(|why| {
                if corrupt(why) {
                    let _ = File::create(self.base.join("catalog.suspect"));
                }
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| tracing::warn!(%why, "shader catalog unavailable; using individual entries"));
            })
            .ok()
    }

    pub(super) fn module_path(&self, digest: &Key) -> PathBuf {
        let hex = hex_32(digest);
        self.base
            .join("translations-v1")
            .join(&hex[..2])
            .join(format!("{hex}.zst"))
    }

    pub(in crate::d3d12x) fn claim(&self, kind: &str, key: &Key) -> Option<File> {
        let dir = self.base.join("locks").join(kind);
        std::fs::create_dir_all(&dir).ok()?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(&hex_32(key)[..3]))
            .ok()?;
        file.lock().ok()?;
        Some(file)
    }

    pub(super) fn peers(&self, spirv: bool) -> Vec<Peer> {
        let id = self.identity;
        self.access(|db| {
            let mut query = db.prepare(
                "SELECT root,uuid,version,translator FROM stores
                WHERE vendor=?1 AND device=?2 AND layout=?3 AND root<>?4
                AND (?5 OR translator=?6 OR root IN (SELECT root FROM generators WHERE source=?9))
                AND (uuid=?7 OR ?1=4318)
                ORDER BY (uuid=?7 AND version<=?8) DESC, (uuid=?7) DESC, used DESC",
            )?;
            let mut seen = std::collections::HashSet::new();
            let mut peers = Vec::new();
            let mut rows = query.query(params![
                id.device.0,
                id.device.1,
                id.layout,
                self.root,
                spirv,
                id.translator,
                id.shader_binary_uuid,
                id.shader_binary_version,
                pengvin_shader::SOURCE_HASH,
            ])?;
            while let Some(row) = rows.next()? {
                let peer = ObjectStoreIdentity {
                    shader_binary_uuid: row.get(1)?,
                    shader_binary_version: row.get(2)?,
                    translator: row.get(3)?,
                    ..id
                };
                if row.get::<_, String>(0)? != peer.dir_name() {
                    continue;
                }
                let name = if spirv { peer.spirv_dir_name() } else { peer.dir_name() };
                if name != id.spirv_dir_name() && seen.insert(name.clone()) && self.base.join(&name).is_dir() {
                    peers.push(Peer {
                        path: self.base.join(name),
                        check_slots: !spirv && id.translator != peer.translator,
                    });
                }
            }
            Ok(peers)
        })
        .unwrap_or_default()
    }

    pub(super) fn rejected(&self, digest: &Key) -> bool {
        self.access(|db| {
            db.prepare_cached("SELECT EXISTS(SELECT 1 FROM rejected WHERE target=? AND digest=?)")?
                .query_row(params![self.root, digest], |row| row.get(0))
        })
        .unwrap_or(false)
    }

    pub(super) fn reject(&self, digest: &Key) {
        self.access(|db| {
            db.execute(
                "INSERT OR IGNORE INTO rejected VALUES (?,?)",
                params![self.root, digest],
            )
        });
    }

    pub(super) fn identical(&self, digest: &Key) -> Option<PathBuf> {
        let (root, key): (String, Key) = self.access(|db| {
            db.prepare_cached("SELECT root,key FROM binaries WHERE digest=? LIMIT 1")?
                .query_row([digest], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()
        })??;
        valid_root(&root).then(|| ObjectStore::entry_path_in(&self.base.join(root), &key))
    }

    pub(in crate::d3d12x) fn binary(&self, key: &Key, digest: &Key, cost: u64) {
        self.access(|db| {
            db.prepare_cached(
                "INSERT INTO binaries(root,key,digest,cost,used) VALUES (?,?,?,?,unixepoch())
            ON CONFLICT(root,key) DO UPDATE SET digest=excluded.digest,cost=max(cost,excluded.cost),used=unixepoch()",
            )?
            .execute(params![self.root, key, digest, cost as i64])
        });
    }

    pub(in crate::d3d12x) fn job(&self, key: &Key, objects: &[Key], cost: u64, status: Outcome) {
        let files = job_files(&self.base.join(&self.root), objects).unwrap_or_default();
        self.access(|db| {
            db.prepare_cached(
                "INSERT INTO jobs VALUES (?,?,?,?,unixepoch(),?) ON CONFLICT(root,key) DO UPDATE SET
            objects=excluded.objects, cost=max(cost,excluded.cost), used=unixepoch(), status=excluded.status",
            )?
            .execute(params![self.root, key, files, cost as i64, status as u8])
        });
    }

    pub(in crate::d3d12x) fn costs(&self) -> HashMap<Key, u64> {
        self.access(|db| {
            db.prepare("SELECT key,cost FROM jobs WHERE root=? AND cost>0")?
                .query_map([&self.root], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64)))?
                .collect()
        })
        .unwrap_or_default()
    }

    pub(in crate::d3d12x) fn reason(&self, kind: &str, seed: &Key) -> &'static str {
        let id = self.identity;
        self.access(|db| {
            let exists = |sql: &str, args: &[&dyn rusqlite::ToSql]| {
                db.query_row(sql, args, |_| Ok(())).optional().map(|v| v.is_some())
            };
            if exists("SELECT 1 FROM plans WHERE kind=? AND seed=?", &[&kind, seed])? {
                return Ok("first uses or stored objects changed");
            }
            if exists("SELECT 1 FROM plans WHERE kind=? AND root=?", &[&kind, &self.root])? {
                return Ok("preparation inputs changed");
            }
            if exists("SELECT 1 FROM plans WHERE root=?", &[&self.root])? {
                return Ok("new preparation mode");
            }
            let same_device = "SELECT 1 FROM plans JOIN stores USING(root)
                WHERE vendor=? AND device=? AND uuid=? AND version=? AND layout=?";
            if exists(
                same_device,
                &[
                    &id.device.0,
                    &id.device.1,
                    &id.shader_binary_uuid,
                    &id.shader_binary_version,
                    &id.layout,
                ],
            )? {
                return Ok("translator or sampler assignments changed");
            }
            if exists("SELECT 1 FROM plans", &[])? {
                return Ok("new device, driver or layout");
            }
            Ok("no completed plan in the catalog")
        })
        .unwrap_or("catalog unavailable")
    }

    pub(in crate::d3d12x) fn report(&self) -> String {
        let [restored, translated, recovered, saved_us] =
            [&self.restored, &self.translated, &self.recovered, &self.saved_us].map(|n| n.load(Ordering::Relaxed));
        let mut line = format!(
            "shader reuse: {recovered} binaries from other environments, {restored} SPIR-V hits, {translated} translations, {:.2}s of recorded work reused",
            saved_us as f64 / 1e6
        );
        if let Some(bytes) = super::budget::last_size(&self.base) {
            line.push_str(&format!(", {} MiB on disk at last check", bytes >> 20));
        }
        line
    }
}

fn valid_root(root: &str) -> bool {
    root.strip_prefix("v2-")
        .is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

thread_local! {
    static RECOVERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static OUTPUTS: std::cell::RefCell<Option<Vec<Key>>> = const { std::cell::RefCell::new(None) };
}

pub(in crate::d3d12x) fn recovered() {
    RECOVERED.set(true);
}

pub(in crate::d3d12x) fn observe(key: Key) {
    OUTPUTS.with_borrow_mut(|list| {
        if let Some(list) = list {
            list.push(key);
        }
    });
}

pub(in crate::d3d12x) fn recording<T>(run: impl FnOnce() -> T) -> (T, Vec<Key>, bool) {
    RECOVERED.set(false);
    OUTPUTS.set(Some(Vec::new()));
    let result = run();
    (result, OUTPUTS.take().unwrap_or_default(), RECOVERED.get())
}

fn fingerprint(path: &Path) -> Option<[u8; 24]> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.is_symlink() {
        return None;
    }
    let mut out = [0; 24];
    out[..8].copy_from_slice(&meta.ino().to_le_bytes());
    out[8..16].copy_from_slice(&meta.mtime().to_le_bytes());
    out[16..].copy_from_slice(&meta.mtime_nsec().to_le_bytes());
    Some(out)
}

fn job_files(dir: &Path, objects: &[Key]) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(objects.len() * 56);
    for key in objects {
        bytes.extend_from_slice(key);
        bytes.extend_from_slice(&fingerprint(&ObjectStore::entry_path_in(dir, key))?);
    }
    Some(bytes)
}

fn intact(dir: &Path, files: &[u8]) -> bool {
    let (records, tail) = files.as_chunks::<56>();
    !records.is_empty()
        && tail.is_empty()
        && records.iter().all(|row| {
            let path = ObjectStore::entry_path_in(dir, row[..32].try_into().unwrap());
            fingerprint(&path).is_some_and(|id| id == row[32..])
        })
}

impl Catalog {
    pub(in crate::d3d12x) fn covered(&self, key: &Key) -> bool {
        let cost = self.access(|db| completed(db, &self.root, &self.base, key)).flatten();
        if let Some(cost) = cost {
            self.saved_us.fetch_add(cost, Ordering::Relaxed);
        }
        cost.is_some()
    }
}

fn completed(db: &Connection, root: &str, base: &Path, key: &Key) -> rusqlite::Result<Option<u64>> {
    let job: Option<(Vec<u8>, i64)> = db
        .prepare_cached("SELECT objects,cost FROM jobs WHERE root=? AND key=? AND status=0")?
        .query_row(params![root, key], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    Ok(job.and_then(|(files, cost)| intact(&base.join(root), &files).then_some(cost.max(0) as u64)))
}

fn shards(dir: &Path) -> Option<Vec<u8>> {
    if !dir.is_dir() {
        return None;
    }
    let mut proof = Vec::new();
    for n in 0..256 {
        let shard = dir.join(format!("{n:02x}"));
        if !shard.try_exists().ok()? {
            continue;
        }
        proof.push(n as u8);
        proof.extend_from_slice(&fingerprint(&shard)?);
    }
    Some(proof)
}

fn members(dir: &Path, index: u8) -> std::io::Result<Vec<u8>> {
    let mut files = Vec::new();
    for file in dir.join(format!("{index:02x}")).read_dir()? {
        let file = file?;
        let name = file.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".sobj")) else {
            continue;
        };
        let Ok(key) = blake3::Hash::from_hex(stem) else {
            continue;
        };
        files.extend_from_slice(key.as_bytes());
    }
    Ok(files)
}

pub(in crate::d3d12x) fn keep(
    cache: &Path,
    kind: &str,
    seed: &Key,
    indexed: bool,
    journal: &[u8],
) -> std::io::Result<()> {
    let base = super::objects_in(cache);
    std::fs::create_dir_all(&base)?;
    let root = super::super::backend::initialized()
        .map(|vk| vk.object_store_root())
        .filter(|r| r.parent() == Some(base.as_path()))
        .and_then(|r| r.file_name()?.to_str())
        .unwrap_or("");
    let dir = base.join(root);
    let proof = shards(&dir).ok_or_else(|| std::io::Error::other("object store unavailable"))?;
    let mut lists = Vec::new();
    for shard in proof.chunks_exact(25) {
        lists.push((shard[0], members(&dir, shard[0])?));
    }
    let save = || -> rusqlite::Result<()> {
        let mut db = connect(&base)?;
        let tx = db.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO plans VALUES (?,?,?,?,?,?)",
            params![kind, seed, root, indexed, proof, journal],
        )?;
        tx.execute("DELETE FROM members WHERE kind=? AND seed=?", params![kind, seed])?;
        for (index, keys) in lists {
            tx.prepare_cached("INSERT INTO members VALUES (?,?,?,?)")?
                .execute(params![kind, seed, index, keys])?;
        }
        tx.commit()
    };
    save().map_err(std::io::Error::other)
}

pub(in crate::d3d12x) fn matches(
    cache: &Path,
    kind: &str,
    seed: &Key,
    additions: impl FnOnce(&[u8]) -> Option<Vec<Key>>,
) -> bool {
    let base = super::objects_in(cache);
    let check = || -> Option<bool> {
        if invalid_header(&base) || base.join("catalog.suspect").exists() {
            return None;
        }
        let db = Connection::open_with_flags(base.join(DATABASE), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        db.busy_timeout(Duration::from_millis(25)).ok()?;
        db.execute_batch("PRAGMA trusted_schema=OFF;").ok()?;
        let (root, indexed, mut proof, journal): (String, bool, Vec<u8>, Vec<u8>) = db
            .query_row(
                "SELECT root,indexed,shards,journal FROM plans WHERE kind=? AND seed=?",
                params![kind, seed],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok()?;
        if (!root.is_empty() && !valid_root(&root)) || !proof.len().is_multiple_of(25) {
            return None;
        }
        if indexed && !super::super::descriptors::indexed::literals_intact(&super::shaders_in(cache)) {
            return None;
        }
        let dir = base.join(&root);
        if !dir.is_dir() {
            return None;
        }
        let mut changed = false;
        for shard in proof.chunks_exact_mut(25) {
            let current = fingerprint(&dir.join(format!("{:02x}", shard[0])))?;
            if current == shard[1..] {
                continue;
            }
            let keys: Vec<u8> = db
                .prepare_cached("SELECT keys FROM members WHERE kind=? AND seed=? AND shard=?")
                .ok()?
                .query_row(params![kind, seed, shard[0]], |r| r.get(0))
                .ok()?;
            let (keys, tail) = keys.as_chunks::<32>();
            if !tail.is_empty() || !keys.iter().all(|k| ObjectStore::entry_path_in(&dir, k).is_file()) {
                return None;
            }
            shard[1..].copy_from_slice(&current);
            changed = true;
        }
        if changed
            && let Ok(write) =
                Connection::open_with_flags(base.join(DATABASE), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        {
            let _ = write.busy_timeout(Duration::ZERO);
            let _ = write.execute(
                "UPDATE plans SET shards=? WHERE kind=? AND seed=? AND root=? AND journal=?",
                params![proof, kind, seed, root, journal],
            );
        }
        for key in additions(&journal)? {
            completed(&db, &root, &base, &key).ok()??;
        }
        Some(true)
    };
    check().unwrap_or(false)
}

pub(super) fn priorities(base: &Path) -> HashMap<Key, (u64, u64, u64)> {
    let read = || -> rusqlite::Result<HashMap<Key, (u64, u64, u64)>> {
        let db = connect(base)?;
        let mut stmt = db.prepare(
            "SELECT key,max(used),max(cost),sum(uses) FROM (
            SELECT key,used,cost,uses FROM binaries UNION ALL SELECT digest,used,cost,uses FROM translations
            UNION ALL SELECT key,used,waits,runs FROM sequence) GROUP BY key",
        )?;
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                (
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)? as u64,
                ),
            ))
        })?
        .collect()
    };
    read().unwrap_or_default()
}

pub(super) fn discard_missing(base: &Path, removed: &std::collections::HashSet<Key>) {
    let discard = || -> rusqlite::Result<()> {
        let mut db = connect(base)?;
        let tx = db.transaction()?;
        for key in removed {
            let roots: Vec<String> = tx
                .prepare_cached("SELECT root FROM binaries WHERE key=?")?
                .query_map([key], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for root in roots {
                if valid_root(&root) && !ObjectStore::entry_path_in(&base.join(&root), key).exists() {
                    tx.prepare_cached("DELETE FROM binaries WHERE root=? AND key=?")?
                        .execute(params![root, key])?;
                }
            }
            let hex = hex_32(key);
            if !base
                .join("translations-v1")
                .join(&hex[..2])
                .join(format!("{hex}.zst"))
                .exists()
            {
                tx.prepare_cached("DELETE FROM translations WHERE digest=?")?
                    .execute([key])?;
            }
        }
        tx.commit()
    };
    let _ = discard();
}

#[derive(Clone, Copy, Default)]
pub(in crate::d3d12x) struct History {
    pub phase: u8,
    pub position: usize,
    pub waits: u64,
    pub runs: u64,
}

impl History {
    pub(in crate::d3d12x) fn priority(self, cost: u64) -> u64 {
        (cost.max(self.waits).min(120_000_000) + 1000).saturating_mul(self.runs.min(100) + 1)
    }
}

impl Catalog {
    pub(in crate::d3d12x) fn history(&self) -> HashMap<Key, History> {
        self.access(|db| {
            db.prepare("SELECT key,phase,position,waits,runs FROM sequence WHERE root=?")?
                .query_map([&self.root], |r| {
                    Ok((
                        r.get(0)?,
                        History {
                            phase: r.get(1)?,
                            position: r.get::<_, i64>(2)? as usize,
                            waits: r.get::<_, i64>(3)? as u64,
                            runs: r.get::<_, i64>(4)? as u64,
                        },
                    ))
                })?
                .collect()
        })
        .unwrap_or_default()
    }

    pub(in crate::d3d12x) fn learn(&self, phase: u8, position: usize, samples: &[(Key, u64)]) {
        self.access(|db| {
            let tx = db.transaction()?;
            {
                let mut history = tx.prepare_cached(
                    "INSERT INTO sequence VALUES (?,?,?,?,?,1,unixepoch())
                     ON CONFLICT(root,key) DO UPDATE SET phase=excluded.phase,
                     position=(position+excluded.position*3)/4, waits=max(waits*7/8,excluded.waits),
                     runs=runs+1,used=unixepoch()",
                )?;
                let mut touch =
                    tx.prepare_cached("UPDATE binaries SET uses=uses+1,used=unixepoch() WHERE root=? AND key=?")?;
                for (key, wait) in samples {
                    history.execute(params![self.root, key, phase, position as i64, *wait as i64])?;
                    touch.execute(params![self.root, key])?;
                }
            }
            tx.commit()
        });
    }

    pub(in crate::d3d12x) fn blocked(&self) -> HashMap<Key, Outcome> {
        self.access(|db| {
            db.prepare("SELECT key,status FROM jobs WHERE root=? AND status IN (?,?,?)")?
                .query_map(
                    params![
                        self.root,
                        Outcome::Translation as u8,
                        Outcome::Quarantined as u8,
                        Outcome::Pending as u8
                    ],
                    |row| {
                        let status = row.get::<_, u8>(1)?;
                        let outcome = if status == Outcome::Translation as u8 {
                            Outcome::Translation
                        } else if status == Outcome::Pending as u8 {
                            Outcome::Pending
                        } else {
                            Outcome::Quarantined
                        };
                        Ok((row.get(0)?, outcome))
                    },
                )?
                .collect()
        })
        .unwrap_or_default()
    }

    pub(in crate::d3d12x) fn pending(&self, key: &Key) -> bool {
        self.access(|db| {
            db.prepare_cached(
                "INSERT INTO jobs VALUES (?,?,x'',0,unixepoch(),?)
            ON CONFLICT(root,key) DO UPDATE SET status=excluded.status,used=unixepoch() WHERE status NOT IN (?,?,?)",
            )?
            .execute(params![
                self.root,
                key,
                Outcome::Pending as u8,
                Outcome::Pending as u8,
                Outcome::Quarantined as u8,
                Outcome::Translation as u8
            ])
        })
        .is_some_and(|n| n > 0)
    }
}

pub(super) struct Peer {
    pub path: PathBuf,
    pub check_slots: bool,
}

impl Catalog {
    pub(in crate::d3d12x) fn bind(&self, object: &Key, slots: &[u8]) {
        let digest = blake3::keyed_hash(object, slots);
        self.access(|db| {
            db.prepare_cached("INSERT OR REPLACE INTO bindings VALUES (?,?,?,?)")?
                .execute(params![self.root, object, slots, digest.as_bytes()])
        });
    }

    pub(super) fn bindings(&self, dir: &Path, object: &Key) -> Option<Vec<u8>> {
        let root = dir.file_name()?.to_str()?;
        let (slots, digest): (Vec<u8>, Key) = self.access(|db| {
            db.prepare_cached("SELECT slots,digest FROM bindings WHERE root=? AND key=?")?
                .query_row(params![root, object], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
        })??;
        (blake3::keyed_hash(object, &slots).as_bytes() == &digest).then_some(slots)
    }
}
