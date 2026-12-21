use super::catalog::{Catalog, Key};
use pengvin_shader::{LiteralSamplerSlot, dependencies};
use rusqlite::params;
use std::sync::atomic::Ordering;
use std::time::Instant;

const MAX_MODULE: usize = 128 << 20;

pub(in crate::d3d12x) struct Module {
    pub words: Vec<u32>,
    pub literal_samplers: Vec<LiteralSamplerSlot>,
}

fn signature(paths: u64) -> Key {
    let mut h = blake3::Hasher::new();
    h.update(b"pengvin-unpatched-v1");
    h.update(&paths.to_le_bytes());
    for word in dependencies::COMMON {
        h.update(&word.to_le_bytes());
    }
    for (index, pair) in dependencies::PATHS.iter().enumerate() {
        if paths & (1 << index) != 0 {
            for word in pair {
                h.update(&word.to_le_bytes());
            }
        }
    }
    *h.finalize().as_bytes()
}

impl Module {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(4 + self.words.len() * 4 + self.literal_samplers.len() * 21);
        bytes.extend_from_slice(&(self.words.len() as u32).to_le_bytes());
        for word in &self.words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        for slot in &self.literal_samplers {
            for word in slot.ssharp {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            bytes.extend_from_slice(&(slot.word_offset as u32).to_le_bytes());
            bytes.push(u8::from(slot.compare));
        }
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let (len, bytes) = bytes.split_first_chunk::<4>()?;
        let (words, slots) = bytes.split_at_checked(u32::from_le_bytes(*len) as usize * 4)?;
        let words: Vec<_> = words
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        let (slots, tail) = slots.as_chunks::<21>();
        if words.len() < 5 || words[0] != 0x07230203 || !tail.is_empty() || slots.len() > words.len() {
            return None;
        }
        let mut literal_samplers = Vec::with_capacity(slots.len());
        for record in slots {
            let word = |i: usize| u32::from_le_bytes(record[4 * i..4 * i + 4].try_into().unwrap());
            let word_offset = word(4) as usize;
            if word_offset >= words.len() || record[20] > 1 {
                return None;
            }
            literal_samplers.push(LiteralSamplerSlot {
                ssharp: std::array::from_fn(word),
                compare: record[20] != 0,
                word_offset,
            });
        }
        Some(Self {
            words,
            literal_samplers,
        })
    }

    pub(in crate::d3d12x) fn translate(
        catalog: Option<&Catalog>,
        recipe: &Key,
        run: impl FnOnce() -> Result<pengvin_shader::CompiledShader, String>,
    ) -> Result<Self, String> {
        let _claim = catalog.and_then(|c| c.claim("translation", recipe));
        if let Some(hit) = catalog.and_then(|c| c.read_translation(recipe)) {
            return Ok(hit);
        }
        let start = Instant::now();
        let (result, paths) = dependencies::trace(run);
        let compiled = result?;
        let module = Self {
            words: compiled.words,
            literal_samplers: compiled.literal_samplers,
        };
        if let Some(c) = catalog {
            c.translated.fetch_add(1, Ordering::Relaxed);
            let cost = start.elapsed().as_micros() as u64;
            if let Err(why) = c.write_translation(recipe, paths, &module, cost) {
                tracing::debug!(%why,"translation not retained");
            }
        }
        Ok(module)
    }
}

impl Catalog {
    fn read_translation(&self, recipe: &Key) -> Option<Module> {
        let (digest, cost, sig): (Key, u64, Key) = self.access(|db| {
            let mut query = db.prepare_cached(
                "SELECT paths,signature,digest,cost FROM translations WHERE recipe=? ORDER BY used DESC",
            )?;
            let mut rows = query.query([recipe])?;
            while let Some(row) = rows.next()? {
                let sig = signature(row.get::<_, i64>(0)? as u64);
                if row.get::<_, Key>(1)? == sig {
                    return Ok(Some((row.get(2)?, row.get::<_, i64>(3)? as u64, sig)));
                }
            }
            Ok(None)
        })??;
        let path = self.module_path(&digest);
        if path.metadata().ok()?.len() > MAX_MODULE as u64 {
            return None;
        }
        let compressed = std::fs::read(path).ok()?;
        let size = usize::try_from(zstd::zstd_safe::get_frame_content_size(&compressed).ok()??).ok()?;
        if size > MAX_MODULE {
            return None;
        }
        let bytes = zstd::bulk::decompress(&compressed, size).ok()?;
        if blake3::hash(&bytes).as_bytes() != &digest {
            return None;
        }
        let module = Module::decode(&bytes)?;
        self.restored.fetch_add(1, Ordering::Relaxed);
        self.saved_us.fetch_add(cost, Ordering::Relaxed);
        self.access(|db| {
            db.prepare_cached("UPDATE translations SET uses=uses+1,used=unixepoch() WHERE recipe=? AND signature=?")?
                .execute(params![recipe, sig])
        });
        Some(module)
    }

    fn write_translation(&self, recipe: &Key, paths: u64, module: &Module, cost: u64) -> std::io::Result<()> {
        use std::io::Write;
        let bytes = module.encode();
        if bytes.len() > MAX_MODULE {
            return Ok(());
        }
        let digest = *blake3::hash(&bytes).as_bytes();
        let path = self.module_path(&digest);
        let dir = path.parent().unwrap();
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&zstd::bulk::compress(&bytes, 1)?)?;
        file.persist(path)?;
        self.access(|db| {
            db.prepare_cached(
                "INSERT OR REPLACE INTO translations(recipe,paths,signature,digest,cost,used)
                 VALUES (?,?,?,?,?,unixepoch())",
            )?
            .execute(params![recipe, paths as i64, signature(paths), digest, cost as i64])
        });
        Ok(())
    }
}
