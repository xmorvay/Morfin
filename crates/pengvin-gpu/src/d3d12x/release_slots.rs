use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use pengvin_probe::Mutex;

type Tsharp = [u32; 8];

const VIEW_SHARDS: usize = 64;

#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        let (chunks, rest) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            let w = u64::from_ne_bytes(chunk);
            h = (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        for &b in rest {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

#[repr(align(128))]
struct PaddedViewShard(RwLock<ViewShard>);

#[derive(Default)]
struct ViewShard {
    views: FastMap<Tsharp, (u64, u32, u64)>,
    /// The same records keyed by the T#'s first four words (the words that name the image): the title stores other data over words 4-7 of slots holding our T#s and copies such slots.
    halves: FastMap<[u32; 4], (u64, u32, u64)>,
}

enum ImageTsharps {
    One(Tsharp),
    Many(Vec<Tsharp>),
}

impl ImageTsharps {
    #[inline]
    fn push(&mut self, words: Tsharp) {
        match self {
            Self::One(first) => {
                let first = *first;
                *self = Self::Many(vec![first, words]);
            }
            Self::Many(list) => list.push(words),
        }
    }
}

#[repr(align(128))]
struct PaddedByImageShard(Mutex<FastMap<u64, ImageTsharps>>);

static VIEW_TABLE: OnceLock<Box<[PaddedViewShard; VIEW_SHARDS]>> = OnceLock::new();
static BY_IMAGE_TABLE: OnceLock<Box<[PaddedByImageShard; VIEW_SHARDS]>> = OnceLock::new();
static BY_HALF: AtomicU64 = AtomicU64::new(0);
const HALF_LOGGED: u64 = 16;
/// Bumped when an existing `views`/`halves` mapping is overwritten or removed; keeps thread-local `Some(Slot)` caches valid across unrelated inserts.
static VIEW_GEN: AtomicU64 = AtomicU64::new(1);
/// Bumped on any `views`/`halves` mutation, so thread-local `None` caches invalidate when a new T# is published.
static VIEW_ANY_GEN: AtomicU64 = AtomicU64::new(1);

#[inline]
pub(crate) fn view_gens() -> (u64, u64) {
    (
        VIEW_GEN.load(Ordering::Acquire),
        VIEW_ANY_GEN.load(Ordering::Acquire),
    )
}

fn view_shards() -> &'static [PaddedViewShard; VIEW_SHARDS] {
    VIEW_TABLE.get_or_init(|| {
        Box::new(std::array::from_fn(|_| {
            PaddedViewShard(RwLock::new(ViewShard {
                views: FastMap::with_capacity_and_hasher(256, BuildHasherDefault::default()),
                halves: FastMap::with_capacity_and_hasher(256, BuildHasherDefault::default()),
            }))
        }))
    })
}

fn by_image_shards() -> &'static [PaddedByImageShard; VIEW_SHARDS] {
    BY_IMAGE_TABLE.get_or_init(|| {
        Box::new(std::array::from_fn(|_| {
            PaddedByImageShard(Mutex::new(FastMap::with_capacity_and_hasher(
                256,
                BuildHasherDefault::default(),
            )))
        }))
    })
}

#[inline]
fn image_shard_index(image: u64) -> usize {
    ((image.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58) as usize) & (VIEW_SHARDS - 1)
}

#[inline]
fn view_shard_index(h: &[u32; 4]) -> usize {
    let x = u64::from(h[0])
        ^ (u64::from(h[1]) << 32)
        ^ u64::from(h[2]).wrapping_mul(0x9e37_79b9)
        ^ (u64::from(h[3]).wrapping_mul(0x85eb_ca6b) << 17);
    ((x.wrapping_mul(0x517c_c1b7_2722_0a95) >> 58) as usize) & (VIEW_SHARDS - 1)
}

fn half(words: &Tsharp) -> [u32; 4] {
    [words[0], words[1], words[2], words[3]]
}

fn count_half(words: &Tsharp, v: (u64, u32, u64)) {
    let n = BY_HALF.fetch_add(1, Ordering::Relaxed);
    if n < HALF_LOGGED {
        tracing::warn!(
            words = format_args!("{words:08x?}"),
            image = format_args!("{:#x}", v.2),
            texture = format_args!("{:#x}", v.0),
            "slot map: a T# whose first four words are a view of ours and whose words 4-7 are not counts toward that image"
        );
    }
}

pub(crate) fn resolved_by_half() -> u64 {
    BY_HALF.load(Ordering::Relaxed)
}

static HEAPS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

pub(crate) fn view_of(words: &Tsharp) -> Option<(u64, u32, u64)> {
    let h = half(words);
    let shard = view_shards()[view_shard_index(&h)]
        .0
        .read()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(&v) = shard.views.get(words) {
        return Some(v);
    }
    let v = shard.halves.get(&h).copied()?;
    drop(shard);
    count_half(words, v);
    Some(v)
}

pub(crate) fn view_written(words: &Tsharp, address: u64, first: u32, image: u64) {
    if address == 0 || words.iter().all(|&w| w == 0) {
        return;
    }
    let h = half(words);
    let record = (address, first, image);
    let shard_lock = &view_shards()[view_shard_index(&h)].0;
    {
        let shard = shard_lock.read().unwrap_or_else(|e| e.into_inner());
        if shard.views.get(words) == Some(&record) && shard.halves.get(&h) == Some(&record) {
            return;
        }
    }
    let (whole, partial) = {
        let mut shard = shard_lock.write().unwrap_or_else(|e| e.into_inner());
        let whole = shard.views.insert(*words, record);
        let partial = shard.halves.insert(h, record);
        if whole != Some(record) || partial != Some(record) {
            VIEW_ANY_GEN.fetch_add(1, Ordering::Release);
            if whole.is_some_and(|old| old != record) || partial.is_some_and(|old| old != record) {
                VIEW_GEN.fetch_add(1, Ordering::Release);
            }
        }
        (whole, partial)
    };
    if whole.is_none_or(|old| old.2 != image) {
        let mut shard = by_image_shards()[image_shard_index(image)]
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match shard.entry(image) {
            Entry::Vacant(v) => {
                v.insert(ImageTsharps::One(*words));
            }
            Entry::Occupied(mut o) => o.get_mut().push(*words),
        }
    }
    for (_, _, other) in [whole, partial].into_iter().flatten() {
        if other != image {
            crate::d3d12x::slot_map::shared_descriptor(image, other);
        }
    }
}

pub(crate) fn unrecord(words: &Tsharp) {
    let h = half(words);
    let shard_lock = &view_shards()[view_shard_index(&h)].0;
    {
        let shard = shard_lock.read().unwrap_or_else(|e| e.into_inner());
        if !shard.views.contains_key(words) && !shard.halves.contains_key(&h) {
            return;
        }
    }
    let removed = {
        let mut shard = shard_lock.write().unwrap_or_else(|e| e.into_inner());
        let whole = shard.views.remove(words).is_some();
        shard.halves.remove(&h).is_some() || whole
    };
    if removed {
        VIEW_GEN.fetch_add(1, Ordering::Release);
        VIEW_ANY_GEN.fetch_add(1, Ordering::Release);
    }
}

#[inline]
fn remove_tsharp(shards: &[PaddedViewShard; VIEW_SHARDS], id: u64, words: Tsharp) -> bool {
    let h = half(&words);
    let mut shard = shards[view_shard_index(&h)]
        .0
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let mut removed = false;
    if let Entry::Occupied(e) = shard.views.entry(words)
        && e.get().2 == id
    {
        e.remove();
        removed = true;
    }
    if let Entry::Occupied(e) = shard.halves.entry(h)
        && e.get().2 == id
    {
        e.remove();
        removed = true;
    }
    removed
}

pub(crate) fn forget(ids: &[u64]) {
    if ids.is_empty() {
        return;
    }
    let Some(by_image) = BY_IMAGE_TABLE.get() else {
        return;
    };
    let shards = view_shards();
    let mut removed = false;
    if let &[id] = ids {
        let found = by_image[image_shard_index(id)]
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        if let Some(list) = found {
            match list {
                ImageTsharps::One(words) => removed |= remove_tsharp(shards, id, words),
                ImageTsharps::Many(words_list) => {
                    for words in words_list {
                        removed |= remove_tsharp(shards, id, words);
                    }
                }
            }
        }
    } else {
        let mut to_remove: Vec<(u64, ImageTsharps)> = Vec::with_capacity(ids.len());
        for &id in ids {
            if let Some(list) = by_image[image_shard_index(id)]
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id)
            {
                to_remove.push((id, list));
            }
        }
        for (id, list) in to_remove {
            match list {
                ImageTsharps::One(words) => removed |= remove_tsharp(shards, id, words),
                ImageTsharps::Many(words_list) => {
                    for words in words_list {
                        removed |= remove_tsharp(shards, id, words);
                    }
                }
            }
        }
    }
    if removed {
        VIEW_GEN.fetch_add(1, Ordering::Release);
        VIEW_ANY_GEN.fetch_add(1, Ordering::Release);
    }
}

pub(crate) fn heap_made(kind: u32, start: u64, bytes: u64) {
    if kind != 0 || bytes == 0 {
        return;
    }
    HEAPS.lock().unwrap_or_else(|e| e.into_inner()).push((start, bytes));
}

pub(crate) fn heap_gone(kind: u32, start: u64) {
    if kind != 0 {
        return;
    }
    let mut heaps = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = heaps.iter().position(|&(at, _)| at == start) {
        heaps.swap_remove(k);
    }
}

pub(crate) fn heaps_now() -> (usize, u64, usize) {
    let heaps = HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    let views: usize = view_shards()
        .iter()
        .map(|s| s.0.read().unwrap_or_else(|e| e.into_inner()).views.len())
        .sum();
    (
        heaps.len(),
        heaps.iter().map(|&(_, bytes)| bytes).sum(),
        views,
    )
}
