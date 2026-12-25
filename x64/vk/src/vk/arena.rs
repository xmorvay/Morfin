
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use morfin_probe::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::context::VkQueueHandle;
use super::changes::Change;
use super::ffi::*;
use super::policy::{ArenaFacts, ArenaMissing};

#[cfg(windows)]
const ADDRESS_RANGE: std::ops::Range<usize> = (4 << 20)..(1 << 37);
pub const SPAN: u64 = ADDRESS_RANGE.end as u64;

pub const IDLE: Duration = Duration::from_secs(2);

pub const CHUNK: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub memory: VkDeviceMemory,
    pub offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bind {
    pub at: u64,
    pub size: u64,
    pub piece: Option<Piece>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Copy {
    pub at: u64,
    pub size: u64,
    pub to: Piece,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PoolPage {
    pub pool: u64,
    pub offset: u64,
}

struct Held {
    piece: Piece,
    pool: Option<PoolPage>,
    stale: Option<Instant>,
    copy_on_renew: bool,
}

struct Shared {
    piece: Piece,
    pages: BTreeSet<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FreshPage {
    page: u64,
    piece: Piece,
    pool: Option<PoolPage>,
    copied: bool,
    allocated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DemotedPage {
    page: u64,
    old_pool: PoolPage,
}

#[derive(Debug, Default)]
pub(super) struct Plan {
    fresh: Vec<FreshPage>,
    reclaimed: Vec<u64>,
    demoted: Vec<DemotedPage>,
    promoted: Vec<(u64, PoolPage)>,
    /// `(at, from, len)` in bytes, one for each other holder of the piece `at` is bound to: a
    /// holder that hid a slice, or left in this bind, still has the shadow of what was sent there.
    joined: Vec<(u64, u64, u64)>,
    cleared: Vec<u64>,
    pub behind_lanes: bool,
}

impl Plan {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        !self.needs_bind()
            && self.reclaimed.is_empty()
            && self.demoted.is_empty()
            && self.promoted.is_empty()
            && self.joined.is_empty()
    }

    pub fn needs_bind(&self) -> bool {
        !self.fresh.is_empty() || !self.cleared.is_empty()
    }

    /// every `Fresh` comes before every `Joined`, so a page bound anew forgets what it showed
    /// before and only then takes its holders' shadows.
    fn changes(&self, page: u64) -> impl Iterator<Item = Change> + '_ {
        let fresh = self
            .fresh
            .iter()
            .filter(|f| !f.copied)
            .map(move |f| Change::Fresh(f.page * page, page));
        let joined = self
            .joined
            .iter()
            .map(|&(at, from, len)| Change::Joined { at, from, len });
        let taken = self
            .cleared
            .iter()
            .map(move |&at| Change::Taken(at * page, page));
        fresh.chain(joined).chain(taken)
    }

    pub fn copies(&self, page: u64) -> Vec<Copy> {
        self.fresh
            .iter()
            .filter(|f| f.copied)
            .map(|f| Copy {
                at: f.page * page,
                size: page,
                to: f.piece,
            })
            .collect()
    }

    pub fn binds(&self, page: u64) -> Vec<Bind> {
        let mut pages: Vec<(u64, Option<Piece>)> = self
            .fresh
            .iter()
            .map(|f| (f.page, Some(f.piece)))
            .collect();
        pages.extend(self.cleared.iter().map(|&at| (at, None)));
        pages.sort_unstable_by_key(|&(at, _)| at);
        let mut binds: Vec<Bind> = Vec::new();
        for (index, piece) in pages {
            let at = index * page;
            if let Some(last) = binds.last_mut()
                && last.at + last.size == at
                && match (last.piece, piece) {
                    (None, None) => true,
                    (Some(a), Some(b)) => a.memory == b.memory && a.offset + last.size == b.offset,
                    _ => false,
                }
            {
                last.size += page;
            } else {
                binds.push(Bind {
                    at,
                    size: page,
                    piece,
                });
            }
        }
        binds
    }
}

/// the arena's pieces (64 KiB each) by list. `held` has one `(title address, stale)` for each held
/// piece: a piece shared by pool pages is told once, at its lowest address; `stale` means the
/// title unmapped it and it waits out the idle window.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    pub chunks: u64,
    pub free: u64,
    pub leaving: u64,
    pub pooled: u64,
    pub held: Vec<(u64, bool)>,
    pub wait: Duration,
    pub copy: Duration,
}

impl Footprint {
    pub fn in_no_list(&self) -> u64 {
        self.chunks.saturating_sub(self.held.len() as u64 + self.free + self.leaving)
    }

    /// `[held, stale]` for each of `buckets` buckets of title addresses.
    pub fn by_bucket(&self, buckets: usize, bucket: impl Fn(u64) -> usize) -> Vec<[u64; 2]> {
        let mut rows = vec![[0; 2]; buckets];
        for &(at, stale) in &self.held {
            let row = &mut rows[bucket(at).min(buckets.saturating_sub(1))];
            row[0] += 1;
            row[1] += u64::from(stale);
        }
        rows
    }
}

/// what `Table::footprint` copies under the lock: each held page as `(title address, pool page,
/// stale)`, in address order. `split` groups the pool-backed ones outside it.
pub struct Counted {
    chunks: u64,
    free: u64,
    leaving: u64,
    pooled: u64,
    pages: Vec<(u64, Option<PoolPage>, bool)>,
}

impl Counted {
    pub fn split(self) -> Footprint {
        let mut held = Vec::with_capacity(self.pages.len());
        let mut shared: HashMap<PoolPage, (u64, bool)> = HashMap::new();
        for (at, pool, stale) in self.pages {
            match pool {
                None => held.push((at, stale)),
                Some(pool) => {
                    let piece = shared.entry(pool).or_insert((at, true));
                    piece.1 &= stale;
                }
            }
        }
        held.extend(shared.into_values());
        Footprint {
            chunks: self.chunks,
            free: self.free,
            leaving: self.leaving,
            pooled: self.pooled,
            held,
            wait: Duration::ZERO,
            copy: Duration::ZERO,
        }
    }
}

pub(super) struct Table {
    span: u64,
    page: u64,
    idle: Duration,
    mapped: BTreeMap<u64, u64>,
    held: BTreeMap<u64, Held>,
    shared: HashMap<PoolPage, Shared>,
    unmapped: VecDeque<(Instant, u64)>,
    free: Vec<Piece>,
    leaving: VecDeque<(u64, Piece)>,
    chunks: HashMap<VkDeviceMemory, usize>,
}

pub(super) struct BatchUndo {
    mapped: Vec<(u64, u64, Vec<(u64, u64)>)>,
    held: Vec<(u64, Option<Instant>, bool)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum BatchOp {
    Unmap(u64, u64),
    Replaced(u64, u64),
    Map(u64, u64),
}

impl Table {
    pub fn new(span: u64, page: u64, idle: Duration) -> Self {
        Self {
            span,
            page,
            idle,
            mapped: BTreeMap::new(),
            held: BTreeMap::new(),
            shared: HashMap::new(),
            unmapped: VecDeque::new(),
            free: Vec::new(),
            leaving: VecDeque::new(),
            chunks: HashMap::new(),
        }
    }

    pub fn page(&self) -> u64 {
        self.page
    }

    pub fn footprint(&self) -> Counted {
        let pages = self
            .held
            .iter()
            .map(|(page, held)| (page * self.page, held.pool, held.stale.is_some()))
            .collect();
        Counted {
            chunks: self.chunks.values().sum::<usize>() as u64,
            free: self.free.len() as u64,
            leaving: self.leaving.len() as u64,
            pooled: self.shared.len() as u64,
            pages,
        }
    }

    fn pages(&self, at: u64, len: u64) -> std::ops::Range<u64> {
        let end = at.saturating_add(len).min(self.span);
        if len == 0 || at >= end {
            return 0..0;
        }
        at / self.page..end.div_ceil(self.page)
    }

    fn covered(&self, page: u64) -> bool {
        let (start, end) = (page * self.page, (page + 1) * self.page);
        self.mapped
            .range(..end)
            .next_back()
            .is_some_and(|(_, &to)| to > start)
    }

    pub fn map(&mut self, at: u64, len: u64) {
        let (mut start, mut end) = (at, at.saturating_add(len).min(self.span));
        if start >= end {
            return;
        }
        let touching: Vec<u64> = self
            .mapped
            .range(..=end)
            .rev()
            .take_while(|&(_, &to)| to >= start)
            .map(|(&from, _)| from)
            .collect();
        for from in touching {
            let to = self.mapped.remove(&from).unwrap_or(from);
            start = start.min(from);
            end = end.max(to);
        }
        self.mapped.insert(start, end);
    }

    pub fn unmap(&mut self, at: u64, len: u64, now: Instant) {
        let (start, end) = (at, at.saturating_add(len).min(self.span));
        if start >= end {
            return;
        }
        let over: Vec<(u64, u64)> = self
            .mapped
            .range(..end)
            .rev()
            .take_while(|&(_, &to)| to > start)
            .map(|(&from, &to)| (from, to))
            .collect();
        for (from, to) in over {
            self.mapped.remove(&from);
            if from < start {
                self.mapped.insert(from, start);
            }
            if to > end {
                self.mapped.insert(end, to);
            }
        }
        for page in self.pages(start, end - start) {
            if !self.covered(page) {
                self.leave(page, now, false);
            }
        }
    }

    pub fn replaced(&mut self, at: u64, len: u64, now: Instant) {
        for page in self.pages(at, len) {
            self.leave(page, now, true);
        }
    }

    fn leave(&mut self, page: u64, now: Instant, copy_on_renew: bool) {
        if let Some(held) = self.held.get_mut(&page) {
            if held.stale.is_none() {
                held.stale = Some(now);
                self.unmapped.push_back((now, page));
            }
            held.copy_on_renew = copy_on_renew;
        }
    }

    pub fn stock(&mut self, memory: VkDeviceMemory, bytes: u64) {
        let count = (bytes / self.page) as usize;
        *self.chunks.entry(memory).or_insert(0) += count;
        let pieces = (0..bytes / self.page).rev();
        self.free.extend(pieces.map(|k| Piece {
            memory,
            offset: k * self.page,
        }));
    }

    pub fn oldest_leaving(&self) -> Option<u64> {
        self.leaving.front().map(|&(value, _)| value)
    }

    pub fn reclaim_chunks(&mut self, keep_spare: usize) -> Vec<VkDeviceMemory> {
        if self.chunks.len() <= keep_spare {
            return Vec::new();
        }
        let mut counts: HashMap<VkDeviceMemory, usize> = HashMap::new();
        for piece in &self.free {
            *counts.entry(piece.memory).or_insert(0) += 1;
        }
        let mut empty: Vec<VkDeviceMemory> = self
            .chunks
            .iter()
            .filter_map(|(&mem, &total)| {
                (total > 0 && counts.get(&mem).copied() == Some(total)).then_some(mem)
            })
            .collect();
        if empty.len() <= keep_spare {
            return Vec::new();
        }
        empty.sort_unstable();
        let drop_count = empty.len() - keep_spare;
        let freed: Vec<VkDeviceMemory> = empty.into_iter().take(drop_count).collect();
        for &mem in &freed {
            self.chunks.remove(&mem);
        }
        self.free.retain(|piece| !freed.contains(&piece.memory));
        freed
    }

    pub fn apply_batch(&mut self, ops: &[BatchOp], now: Option<Instant>) -> BatchUndo {
        let mut undo = BatchUndo {
            mapped: Vec::new(),
            held: Vec::new(),
        };
        let mut seen_held: HashMap<u64, ()> = HashMap::new();
        let record_held = |table: &Table,
                           page: u64,
                           seen: &mut HashMap<u64, ()>,
                           saved: &mut Vec<(u64, Option<Instant>, bool)>| {
            if seen.contains_key(&page) {
                return;
            }
            if let Some(held) = table.held.get(&page) {
                seen.insert(page, ());
                saved.push((page, held.stale, held.copy_on_renew));
            }
        };
        for &op in ops {
            match op {
                BatchOp::Unmap(at, len) => {
                    let (start, end) = (at, at.saturating_add(len).min(self.span));
                    if start >= end {
                        continue;
                    }
                    let prev: Vec<(u64, u64)> = self
                        .mapped
                        .range(..end)
                        .rev()
                        .take_while(|&(_, &to)| to > start)
                        .map(|(&from, &to)| (from.max(start), to.min(end)))
                        .collect();
                    undo.mapped.push((start, end, prev));
                    for page in self.pages(start, end - start) {
                        record_held(self, page, &mut seen_held, &mut undo.held);
                    }
                    self.unmap(at, len, now.expect("unmap needs time"));
                }
                BatchOp::Replaced(at, len) => {
                    for page in self.pages(at, len) {
                        record_held(self, page, &mut seen_held, &mut undo.held);
                    }
                    self.replaced(at, len, now.expect("replaced needs time"));
                }
                BatchOp::Map(at, len) => {
                    let (start, end) = (at, at.saturating_add(len).min(self.span));
                    if start >= end {
                        continue;
                    }
                    let prev: Vec<(u64, u64)> = self
                        .mapped
                        .range(..end)
                        .rev()
                        .take_while(|&(_, &to)| to > start)
                        .map(|(&from, &to)| (from.max(start), to.min(end)))
                        .collect();
                    undo.mapped.push((start, end, prev));
                    self.map(at, len);
                }
            }
        }
        undo
    }

    pub fn rollback_batch(&mut self, undo: BatchUndo) {
        for (start, end, prev) in undo.mapped.into_iter().rev() {
            let over: Vec<(u64, u64)> = self
                .mapped
                .range(..end)
                .rev()
                .take_while(|&(_, &to)| to > start)
                .map(|(&from, &to)| (from, to))
                .collect();
            for (from, to) in over {
                self.mapped.remove(&from);
                if from < start {
                    self.mapped.insert(from, start);
                }
                if to > end {
                    self.mapped.insert(end, to);
                }
            }
            for (from, to) in prev {
                self.map(from, to - from);
            }
        }
        for (page, stale, copy_on_renew) in undo.held {
            if let Some(held) = self.held.get_mut(&page) {
                held.stale = stale;
                held.copy_on_renew = copy_on_renew;
            }
        }
        while let Some(&(since, page)) = self.unmapped.front() {
            if self
                .held
                .get(&page)
                .is_some_and(|held| held.stale == Some(since))
            {
                break;
            }
            self.unmapped.pop_front();
        }
    }

    pub fn settle(&mut self, reached: u64) {
        while let Some(&(value, piece)) = self.leaving.front() {
            if value > reached {
                break;
            }
            self.leaving.pop_front();
            self.free.push(piece);
        }
    }

    pub fn plan_with_card(
        &mut self,
        give: &[(u64, u64)],
        pools: &HashMap<u64, PoolPage>,
        now: Instant,
        card: &mut impl Card,
    ) -> Result<Plan, VkResult> {
        let mut plan = Plan::default();
        let mut wanted: Vec<(u64, Option<PoolPage>, bool)> = Vec::new();
        let mut reclaimed: Vec<(u64, PoolPage)> = Vec::new();
        let mut demoting: Vec<(u64, PoolPage)> = Vec::new();
        let mut promoting: Vec<(u64, PoolPage)> = Vec::new();
        let mut renewed: HashSet<PoolPage> = HashSet::new();
        let has_other_holder = |table: &Table, pool: PoolPage, page: u64| -> bool {
            table
                .shared
                .get(&pool)
                .is_some_and(|s| s.pages.iter().any(|&p| p != page))
        };
        for &(at, len) in give {
            for page in self.pages(at, len) {
                if !self.covered(page) {
                    continue;
                }
                let wanted_pool = pools.get(&page).copied();
                match self.held.get(&page) {
                    Some(held) if held.stale.is_none() && held.pool == wanted_pool => {
                        if let Some(shared) = wanted_pool.and_then(|pool| self.shared.get(&pool)) {
                            let from = at.max(page * self.page);
                            let end = at.saturating_add(len).min((page + 1) * self.page);
                            let shift = from - page * self.page;
                            for &other in shared.pages.iter().filter(|&&p| p != page) {
                                plan.joined
                                    .push((from, other * self.page + shift, end - from));
                            }
                        }
                    }
                    Some(held) if held.stale.is_none() && held.pool.is_none() => {
                        if let Some(pool) = wanted_pool {
                            promoting.push((page, pool));
                        }
                    }
                    Some(held)
                        if held.stale.is_none()
                            && wanted_pool.is_none()
                            && held
                                .pool
                                .is_some_and(|p| !has_other_holder(self, p, page)) =>
                    {
                        if let Some(old_pool) = held.pool {
                            demoting.push((page, old_pool));
                        }
                    }
                    Some(held)
                        if held.pool.is_some()
                            && held.pool == wanted_pool
                            && held
                                .pool
                                .is_some_and(|p| has_other_holder(self, p, page)) =>
                    {
                        if let Some(pool) = wanted_pool {
                            reclaimed.push((page, pool));
                        }
                    }
                    Some(held) => {
                        plan.behind_lanes = true;
                        let copy_if_new =
                            held.copy_on_renew || (held.stale.is_none() && wanted_pool.is_none());
                        if let Some(pool) = held.pool.filter(|&p| Some(p) == wanted_pool) {
                            renewed.insert(pool);
                        }
                        wanted.push((page, wanted_pool, copy_if_new));
                    }
                    None => wanted.push((page, wanted_pool, false)),
                }
            }
        }
        let asked: HashSet<PoolPage> = wanted.iter().filter_map(|&(_, pool, _)| pool).collect();
        demoting.sort_unstable_by_key(|&(page, _)| page);
        demoting.dedup_by_key(|&mut (page, _)| page);
        for (page, old_pool) in demoting {
            if asked.contains(&old_pool) {
                // another address takes the piece, so this one copies out of it.
                plan.behind_lanes = true;
                wanted.push((page, None, true));
            } else {
                plan.demoted.push(DemotedPage { page, old_pool });
            }
        }

        // each pool page asked for in this batch: its piece (`None` until one is allocated) and
        // the pages whose shadows every other address bound to it takes. a new piece's is the
        // page whose bytes are copied into it, if any.
        let mut decided: HashMap<PoolPage, (Option<Piece>, Vec<u64>)> = HashMap::new();
        promoting.sort_unstable_by_key(|&(page, _)| page);
        promoting.dedup_by_key(|&mut (page, _)| page);
        for (page, pool) in promoting {
            let kept = self.shared.contains_key(&pool) && !renewed.contains(&pool);
            // rebinding a private page to a piece the pool page already has would drop what the
            // card wrote through it, so it stays private.
            if kept || decided.contains_key(&pool) {
                continue;
            }
            decided.insert(pool, (Some(self.held[&page].piece), vec![page]));
            plan.promoted.push((page, pool));
        }
        wanted.sort_unstable_by_key(|&(page, _, _)| page);
        wanted.dedup_by_key(|&mut (page, _, _)| page);
        reclaimed.sort_unstable_by_key(|&(page, _)| page);
        reclaimed.dedup_by_key(|&mut (page, _)| page);

        for &(page, pool) in &reclaimed {
            plan.reclaimed.push(page);
            if let Some(shared) = self.shared.get(&pool) {
                for &other in shared.pages.iter().filter(|&&p| p != page) {
                    plan.joined
                        .push((page * self.page, other * self.page, self.page));
                }
            }
        }

        let mut copying: HashSet<PoolPage> = HashSet::new();
        for &(page, pool, copy_if_new) in &wanted {
            let Some(pool) = pool else { continue };
            let kept = self.shared.get(&pool).filter(|_| !renewed.contains(&pool));
            let decision = decided.entry(pool).or_insert_with(|| match kept {
                Some(shared) => (Some(shared.piece), shared.pages.iter().copied().collect()),
                None => (None, Vec::new()),
            });
            // only the first page copied into a new shared piece keeps what the card wrote
            // through it: keeping every one would take a copy per range.
            if copy_if_new && decision.0.is_none() && copying.insert(pool) {
                decision.1 = vec![page];
            }
        }
        for &(page, pool, copy_if_new) in &wanted {
            let own = [page];
            let (known, sources) = match pool.and_then(|pool| decided.get(&pool)) {
                Some((known, sources)) => (*known, sources.as_slice()),
                None => (None, &own[..]),
            };
            let copied = copy_if_new && sources == own;
            for &from in sources.iter().filter(|&&from| from != page) {
                plan.joined
                    .push((page * self.page, from * self.page, self.page));
            }
            let (piece, allocated) = match known {
                Some(piece) => (piece, false),
                None => match self.piece(card) {
                    Ok(piece) => (piece, true),
                    Err(result) => {
                        self.undo(plan);
                        return Err(result);
                    }
                },
            };
            if let Some(decision) = pool.and_then(|pool| decided.get_mut(&pool)) {
                decision.0 = Some(piece);
            }
            plan.fresh.push(FreshPage {
                page,
                piece,
                pool,
                copied,
                allocated,
            });
        }
        for &(since, page) in &self.unmapped {
            if now.saturating_duration_since(since) < self.idle {
                break;
            }
            let idle = self
                .held
                .get(&page)
                .is_some_and(|held| held.stale == Some(since));
            if idle
                && wanted.binary_search_by_key(&page, |&(p, _, _)| p).is_err()
                && reclaimed.binary_search_by_key(&page, |&(p, _)| p).is_err()
            {
                plan.behind_lanes = true;
                plan.cleared.push(page);
            }
        }
        plan.cleared.sort_unstable();
        plan.cleared.dedup();
        Ok(plan)
    }

    fn piece(&mut self, card: &mut impl Card) -> Result<Piece, VkResult> {
        if self.free.is_empty() {
            let bytes = CHUNK.div_ceil(self.page) * self.page;
            match card.memory(bytes) {
                Ok(memory) => self.stock(memory, bytes),
                Err(VK_ERROR_DEVICE_LOST) => return Err(VK_ERROR_DEVICE_LOST),
                Err(result) => {
                    while self.free.is_empty() {
                        let leaving_at = self.oldest_leaving().ok_or(result)?;
                        let reached = card.wait_for(leaving_at)?;
                        self.settle(reached);
                    }
                }
            }
        }
        self.free.pop().ok_or(VK_ERROR_OUT_OF_DEVICE_MEMORY)
    }

    fn release(&mut self, page: u64, old: Held, value: u64, left: &mut Vec<PoolPage>) {
        match old.pool {
            Some(pool) => {
                if let Some(shared) = self.shared.get_mut(&pool) {
                    shared.pages.remove(&page);
                }
                left.push(pool);
            }
            None => self.leaving.push_back((value, old.piece)),
        }
    }

    fn attach(&mut self, pool: PoolPage, page: u64, piece: Piece, value: u64) {
        match self.shared.entry(pool) {
            Entry::Occupied(mut entry) if entry.get().piece == piece => {
                entry.get_mut().pages.insert(page);
            }
            Entry::Occupied(mut entry) => {
                debug_assert!(entry.get().pages.is_empty());
                let shared = Shared {
                    piece,
                    pages: BTreeSet::from([page]),
                };
                let old = std::mem::replace(entry.get_mut(), shared);
                self.leaving.push_back((value, old.piece));
            }
            Entry::Vacant(entry) => {
                entry.insert(Shared {
                    piece,
                    pages: BTreeSet::from([page]),
                });
            }
        }
    }

    #[cfg(test)]
    pub fn plan(
        &mut self,
        give: &[(u64, u64)],
        now: Instant,
        more: &mut dyn FnMut(u64) -> Result<VkDeviceMemory, VkResult>,
    ) -> Result<Plan, VkResult> {
        self.plan_aliased(give, &HashMap::new(), now, more)
    }

    #[cfg(test)]
    pub fn plan_aliased(
        &mut self,
        give: &[(u64, u64)],
        pools: &HashMap<u64, PoolPage>,
        now: Instant,
        more: &mut dyn FnMut(u64) -> Result<VkDeviceMemory, VkResult>,
    ) -> Result<Plan, VkResult> {
        struct More<'a>(&'a mut dyn FnMut(u64) -> Result<VkDeviceMemory, VkResult>);
        impl Card for More<'_> {
            fn memory(&mut self, bytes: u64) -> Result<VkDeviceMemory, VkResult> {
                (self.0)(bytes)
            }
            fn copy(&mut self, _: &[Copy], _: &[(VkSemaphore, u64)], _: u64) -> Result<(), VkResult> {
                unreachable!()
            }
            fn bind(&mut self, _: &[Bind], _: &[(VkSemaphore, u64)], _: u64) -> Result<(), VkResult> {
                unreachable!()
            }
            fn reached(&self) -> Result<u64, VkResult> {
                unreachable!()
            }
            fn now(&self) -> Instant {
                unreachable!()
            }
        }
        self.plan_with_card(give, pools, now, &mut More(more))
    }

    /// `plan` was bound by the bind with `value` on the arena's clock. every page lets go of what
    /// it held before any takes its new piece, so a shared piece retires only once no page of
    /// the batch holds it.
    pub fn done(&mut self, plan: Plan, value: u64) {
        let mut left = Vec::new();
        for f in &plan.fresh {
            let next = Held {
                piece: f.piece,
                pool: f.pool,
                stale: None,
                copy_on_renew: false,
            };
            if let Some(old) = self.held.insert(f.page, next) {
                self.release(f.page, old, value, &mut left);
            }
        }
        for &page in &plan.cleared {
            if let Some(old) = self.held.remove(&page) {
                self.release(page, old, value, &mut left);
            }
        }
        for f in &plan.fresh {
            if let Some(pool) = f.pool {
                self.attach(pool, f.page, f.piece, value);
            }
        }
        for &(page, pool) in &plan.promoted {
            if let Some(held) = self.held.get_mut(&page) {
                held.pool = Some(pool);
                let piece = held.piece;
                self.attach(pool, page, piece, value);
            }
        }
        for page in plan.reclaimed {
            if let Some(held) = self.held.get_mut(&page) {
                held.stale = None;
                held.copy_on_renew = false;
            }
        }
        for d in plan.demoted {
            if let Some(held) = self.held.get_mut(&d.page) {
                held.pool = None;
            }
            if let Some(shared) = self.shared.get_mut(&d.old_pool) {
                shared.pages.remove(&d.page);
                if shared.pages.is_empty() {
                    self.shared.remove(&d.old_pool);
                }
            }
        }
        for pool in left {
            if let Entry::Occupied(entry) = self.shared.entry(pool)
                && entry.get().pages.is_empty()
            {
                self.leaving.push_back((value, entry.remove().piece));
            }
        }
        while let Some(&(since, page)) = self.unmapped.front() {
            if self
                .held
                .get(&page)
                .is_some_and(|held| held.stale == Some(since))
            {
                break;
            }
            self.unmapped.pop_front();
        }
        debug_assert_eq!(self.pieces(), self.in_use());
    }

    pub fn undo(&mut self, plan: Plan) {
        self.free.extend(
            plan.fresh
                .into_iter()
                .rev()
                .filter(|f| f.allocated)
                .map(|f| f.piece),
        );
    }

    pub fn undo_at(&mut self, plan: Plan, value: u64) {
        for f in plan.fresh {
            if f.allocated {
                self.leaving.push_back((value, f.piece));
            }
        }
    }

    #[cfg(test)]
    pub fn bound(&self, at: u64) -> Option<Piece> {
        self.held.get(&(at / self.page)).map(|held| held.piece)
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        (self.held.len(), self.free.len(), self.leaving.len())
    }

    pub fn pieces(&self) -> usize {
        let private = self.held.values().filter(|h| h.pool.is_none()).count();
        private + self.shared.len()
    }

    fn in_use(&self) -> usize {
        self.chunks.values().sum::<usize>() - self.free.len() - self.leaving.len()
    }
}

pub trait Card {
    fn memory(&mut self, bytes: u64) -> Result<VkDeviceMemory, VkResult>;

    fn free_memory(&mut self, _memory: VkDeviceMemory) {}

    fn wait_for(&mut self, _value: u64) -> Result<u64, VkResult> {
        Err(VK_ERROR_OUT_OF_DEVICE_MEMORY)
    }

    fn copy(
        &mut self,
        copies: &[Copy],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult>;

    fn bind(
        &mut self,
        binds: &[Bind],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult>;

    fn reached(&self) -> Result<u64, VkResult>;

    fn now(&self) -> Instant;
}

pub type Stopped<'a> = &'a dyn Fn(&mut dyn FnMut(&[(VkSemaphore, u64)])) -> Result<(), VkResult>;

struct Inner<C> {
    table: Table,
    card: C,
    value: u64,
}

#[derive(Default)]
pub struct FeedState {
    changes: Vec<Change>,
    generation: u64,
    fed_through: u64,
}

impl FeedState {
    /// none means a successful scan already covered this submission.
    pub fn begin(&self, given: Option<u64>) -> Option<u64> {
        if given.is_some_and(|n| n != 0 && n <= self.fed_through) {
            return None;
        }
        Some(self.generation)
    }

    pub fn ready(&mut self, generation: u64, covered: u64) {
        // other lanes can finish out of order or race a mapping change during the scan.
        if generation == self.generation {
            self.fed_through = self.fed_through.max(covered);
        }
    }

    pub fn invalidate(&mut self) {
        self.generation += 1;
        self.fed_through = 0;
    }
}

pub struct Arena<C: Card = VkCard> {
    base: u64,
    origin: u64,
    span: u64,
    page: u64,
    clock: VkSemaphore,
    last: AtomicU64,
    inner: Mutex<Inner<C>>,
    /// pending binds and the last queued issue covered by a scan. a generation change
    /// invalidates completed and in-flight scans. taken after inner, never with it by the feed.
    pub feed: Mutex<FeedState>,
    pub(super) copies: Option<super::changes::Point>,
}

impl<C: Card> Arena<C> {
    fn with(
        card: C,
        clock: VkSemaphore,
        base: u64,
        origin: u64,
        span: u64,
        page: u64,
        idle: Duration,
    ) -> Self {
        Self {
            base,
            origin,
            span,
            page,
            clock,
            last: AtomicU64::new(0),
            inner: Mutex::new(Inner {
                table: Table::new(span, page, idle),
                card,
                value: 0,
            }),
            feed: Mutex::new(FeedState::default()),
            copies: None,
        }
    }

    fn inner(&self) -> morfin_probe::MutexGuard<'_, Inner<C>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn origin(&self) -> u64 {
        self.origin
    }

    pub fn identity(&self) -> bool {
        self.base == 0
    }

    pub fn span(&self) -> u64 {
        self.span
    }

    pub fn holds(&self, at: u64, len: u64) -> bool {
        at.checked_add(len).is_some_and(|end| end <= self.span)
    }

    fn feed_state(&self) -> morfin_probe::MutexGuard<'_, FeedState> {
        self.feed.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn invalidate_feed(&self) {
        self.feed_state().invalidate();
    }

    pub fn changes(&self) -> Vec<Change> {
        std::mem::take(&mut self.feed_state().changes)
    }

    /// `table` keeps `plan`, and `shown` publishes the bind's views with the bytes of pieces it
    /// leaves bound. the bind's value `last` is stored before the feed is told of the bind, so a
    /// flush that takes its changes waits for it.
    #[allow(clippy::too_many_arguments)]
    fn committed(
        &self,
        table: &mut Table,
        plan: Plan,
        value: u64,
        last: Option<u64>,
        extra: &[Change],
        give: &[(u64, u64)],
        shown: impl FnOnce(u64),
    ) {
        let told: Vec<Change> = extra
            .iter()
            .copied()
            .chain(plan.changes(self.page))
            .chain(give.iter().map(|&(at, len)| Change::Given(at, len)))
            .collect();
        table.done(plan, value);
        shown(table.in_use() as u64 * table.page());
        let mut feed = self.feed_state();
        feed.invalidate();
        if let Some(last) = last {
            self.last.store(last, Ordering::Release);
        }
        feed.changes.extend(told);
    }

    pub fn wait(&self) -> Option<(VkSemaphore, u64)> {
        match self.last.load(Ordering::Acquire) {
            0 => None,
            value => Some((self.clock, value)),
        }
    }

    pub fn map(&self, at: u64, len: u64) {
        self.inner().table.map(at, len);
    }

    pub fn unmap(&self, at: u64, len: u64) {
        let mut inner = self.inner();
        let now = inner.card.now();
        inner.table.unmap(at, len, now);
        self.invalidate(Change::Taken(at, len));
    }

    pub(super) fn invalidate(&self, change: Change) {
        let mut feed = self.feed_state();
        feed.invalidate();
        feed.changes.push(change);
    }

    pub fn replaced(&self, at: u64, len: u64) {
        let mut inner = self.inner();
        let now = inner.card.now();
        inner.table.replaced(at, len, now);
    }

    pub fn page(&self) -> u64 {
        self.page
    }

    pub(super) fn apply_batch(&self, ops: &[BatchOp]) -> BatchUndo {
        let mut inner = self.inner();
        let needs_time = ops
            .iter()
            .any(|op| matches!(op, BatchOp::Unmap(..) | BatchOp::Replaced(..)));
        let now = needs_time.then(|| inner.card.now());
        inner.table.apply_batch(ops, now)
    }

    pub(super) fn rollback_batch(&self, undo: BatchUndo) {
        self.inner().table.rollback_batch(undo);
    }

    #[cfg(test)]
    pub fn flush(&self, give: &[(u64, u64)], stopped: Stopped<'_>) -> Result<u64, VkResult> {
        self.flush_with_commit(give, &HashMap::new(), &[], stopped, |_, _| {})
    }

    /// `pools` names each arena page index covered whole by a single view from a page-aligned
    /// pool offset. `on_commit` is given what the bind bound and the bytes of pieces bound
    /// after it, before the feed is told of it.
    pub(super) fn flush_with_commit(
        &self,
        give: &[(u64, u64)],
        pools: &HashMap<u64, PoolPage>,
        extra: &[Change],
        stopped: Stopped<'_>,
        mut on_commit: impl FnMut(&[Bind], u64),
    ) -> Result<u64, VkResult> {
        let mut inner = self.inner();
        let Inner { table, card, value } = &mut *inner;
        table.settle(card.reached()?);
        for chunk in table.reclaim_chunks(1) {
            card.free_memory(chunk);
        }
        let now = card.now();
        let plan = table.plan_with_card(give, pools, now, card)?;
        if !plan.needs_bind() {
            self.committed(table, plan, *value, None, extra, give, |pieces| {
                on_commit(&[], pieces)
            });
            return Ok(*value);
        }
        let page = self.page;
        let copies = plan.copies(page);
        let binds = plan.binds(page);
        let behind_lanes = plan.behind_lanes;
        let copy_val = (!copies.is_empty()).then_some(*value + 1);
        let bind_val = copy_val.unwrap_or(*value) + 1;
        let mut waits = Vec::new();
        if *value != 0 {
            waits.push((self.clock, *value));
        }
        let mut copied_at = None;
        let mut sent = None;
        let mut plan = Some(plan);
        let mut send = |lanes: &[(VkSemaphore, u64)]| {
            waits.extend_from_slice(lanes);
            waits.extend(self.copies.as_ref().and_then(super::changes::Point::wait));
            let bound = if let Some(copy_val) = copy_val {
                match card.copy(&copies, &waits, copy_val) {
                    Ok(()) => {
                        copied_at = Some(copy_val);
                        card.bind(&binds, &[(self.clock, copy_val)], bind_val)
                    }
                    Err(result) => Err(result),
                }
            } else {
                card.bind(&binds, &waits, bind_val)
            };
            if bound.is_ok() {
                let plan = plan.take().expect("a bind is sent once");
                self.committed(
                    table,
                    plan,
                    bind_val,
                    Some(bind_val),
                    extra,
                    give,
                    |pieces| on_commit(&binds, pieces),
                );
            }
            sent = Some(bound);
        };
        let stop = if behind_lanes {
            stopped(&mut send)
        } else {
            send(&[]);
            Ok(())
        };
        let unsent = stop.err().unwrap_or(VK_ERROR_INITIALIZATION_FAILED);
        match sent.unwrap_or(Err(unsent)) {
            Ok(()) => {
                *value = bind_val;
                Ok(bind_val)
            }
            Err(result) => {
                let plan = plan.expect("a refused bind keeps its plan");
                if let Some(copy_val) = copied_at {
                    table.undo_at(plan, copy_val);
                    *value = copy_val;
                } else {
                    table.undo(plan);
                }
                Err(result)
            }
        }
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        self.inner().table.counts()
    }

    pub fn footprint(&self) -> Footprint {
        let asked = Instant::now();
        let (counted, wait, copy) = {
            let inner = self.inner();
            let locked = Instant::now();
            (inner.table.footprint(), locked - asked, locked.elapsed())
        };
        Footprint { wait, copy, ..counted.split() }
    }

    #[cfg(test)]
    pub fn piece_bytes(&self) -> u64 {
        let table = &self.inner().table;
        table.in_use() as u64 * table.page()
    }

    #[cfg(test)]
    pub fn pieces(&self) -> usize {
        self.inner().table.pieces()
    }

    #[cfg(test)]
    pub fn bound(&self, at: u64) -> Option<Piece> {
        self.inner().table.bound(at)
    }
}

const fn usage(acceleration_structure: bool) -> VkFlags {
    if acceleration_structure {
        USAGE | VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_BIT_KHR
    } else {
        USAGE
    }
}

const USAGE: VkFlags = VK_BUFFER_USAGE_TRANSFER_SRC_BIT
    | VK_BUFFER_USAGE_TRANSFER_DST_BIT
    | VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT
    | VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT
    | VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT
    | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
    | VK_BUFFER_USAGE_INDEX_BUFFER_BIT
    | VK_BUFFER_USAGE_VERTEX_BUFFER_BIT
    | VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT
    | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT;

const PAGE: u64 = 64 << 10;

pub struct VkCard {
    origin: u64,
    device: VkDevice,
    queue: VkQueueHandle,
    copy_queue: VkQueueHandle,
    buffer: VkBuffer,
    clock: VkSemaphore,
    memory_type: u32,
    chunks: HashMap<VkDeviceMemory, VkBuffer>,
    copy_pool: VkCommandPool,
    copy_running: VecDeque<(u64, VkCommandBuffer)>,
    copy_spare: Vec<VkCommandBuffer>,
    create_buffer: PFN_vkCreateBuffer,
    get_buffer_memory_requirements: PFN_vkGetBufferMemoryRequirements,
    bind_buffer_memory: PFN_vkBindBufferMemory,
    allocate_memory: PFN_vkAllocateMemory,
    free_memory: PFN_vkFreeMemory,
    queue_bind_sparse: PFN_vkQueueBindSparse,
    get_semaphore_counter_value: PFN_vkGetSemaphoreCounterValue,
    wait_semaphores: PFN_vkWaitSemaphores,
    destroy_buffer: PFN_vkDestroyBuffer,
    destroy_semaphore: PFN_vkDestroySemaphore,
    destroy_command_pool: PFN_vkDestroyCommandPool,
    allocate_command_buffers: PFN_vkAllocateCommandBuffers,
    reset_command_buffer: PFN_vkResetCommandBuffer,
    begin_command_buffer: PFN_vkBeginCommandBuffer,
    end_command_buffer: PFN_vkEndCommandBuffer,
    cmd_copy_buffer: PFN_vkCmdCopyBuffer,
    queue_submit2: PFN_vkQueueSubmit2,
}

impl VkCard {
    fn offset(&self, at: u64) -> Result<u64, VkResult> {
        at.checked_sub(self.origin)
            .ok_or(VK_ERROR_INITIALIZATION_FAILED)
    }

    fn copy_command(&mut self) -> Result<VkCommandBuffer, VkResult> {
        let reached = self.reached()?;
        while self
            .copy_running
            .front()
            .is_some_and(|&(value, _)| value <= reached)
        {
            if let Some((_, cmd)) = self.copy_running.pop_front() {
                self.copy_spare.push(cmd);
            }
        }
        if let Some(cmd) = self.copy_spare.pop() {
            let reset = unsafe { (self.reset_command_buffer)(cmd, 0) };
            return if reset == VK_SUCCESS {
                Ok(cmd)
            } else {
                self.copy_spare.push(cmd);
                Err(reset)
            };
        }
        let info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: self.copy_pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        let made = unsafe { (self.allocate_command_buffers)(self.device, &info, &mut cmd) };
        if made == VK_SUCCESS {
            Ok(cmd)
        } else {
            Err(made)
        }
    }

    fn record_copies(&self, cmd: VkCommandBuffer, copies: &[Copy]) -> Result<(), VkResult> {
        let begin = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        let begun = unsafe { (self.begin_command_buffer)(cmd, &begin) };
        if begun != VK_SUCCESS {
            return Err(begun);
        }
        for copy in copies {
            let Some(&dst) = self.chunks.get(&copy.to.memory) else {
                return Err(VK_ERROR_MEMORY_MAP_FAILED);
            };
            let region = VkBufferCopy {
                srcOffset: self.offset(copy.at)?,
                dstOffset: copy.to.offset,
                size: copy.size,
            };
            unsafe { (self.cmd_copy_buffer)(cmd, self.buffer, dst, 1, &region) };
        }
        let ended = unsafe { (self.end_command_buffer)(cmd) };
        if ended == VK_SUCCESS {
            Ok(())
        } else {
            Err(ended)
        }
    }

    fn submit_copies(
        &self,
        cmd: VkCommandBuffer,
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult> {
        let point = |semaphore, value| VkSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            pNext: std::ptr::null(),
            semaphore,
            value,
            stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            deviceIndex: 0,
        };
        let wait_infos: Vec<VkSemaphoreSubmitInfo> = waits
            .iter()
            .map(|&(semaphore, value)| point(semaphore, value))
            .collect();
        let signal_info = point(self.clock, signal);
        let cmd_info = VkCommandBufferSubmitInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            pNext: std::ptr::null(),
            commandBuffer: cmd,
            deviceMask: 0,
        };
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: wait_infos.len() as u32,
            pWaitSemaphoreInfos: if wait_infos.is_empty() {
                std::ptr::null()
            } else {
                wait_infos.as_ptr()
            },
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd_info,
            signalSemaphoreInfoCount: 1,
            pSignalSemaphoreInfos: &signal_info,
        };
        let queue = self.copy_queue.lock();
        let sent = unsafe { (self.queue_submit2)(*queue, 1, &submit, VK_NULL_HANDLE) };
        drop(queue);
        if sent == VK_SUCCESS {
            Ok(())
        } else {
            Err(sent)
        }
    }
}

impl Card for VkCard {
    fn memory(&mut self, bytes: u64) -> Result<VkDeviceMemory, VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let buf_info = VkBufferCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            size: bytes,
            usage: VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            sharingMode: VK_SHARING_MODE_EXCLUSIVE,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
        };
        let mut chunk_buf = VK_NULL_HANDLE;
        let made = unsafe {
            (self.create_buffer)(self.device, &buf_info, std::ptr::null(), &mut chunk_buf)
        };
        if made != VK_SUCCESS {
            return Err(made);
        }
        let mut needs = VkMemoryRequirements::default();
        unsafe { (self.get_buffer_memory_requirements)(self.device, chunk_buf, &mut needs) };
        if needs.memoryTypeBits & (1 << self.memory_type) == 0 || needs.size > bytes {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            return Err(VK_ERROR_FEATURE_NOT_PRESENT);
        }
        let flags = VkMemoryAllocateFlagsInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO,
            pNext: std::ptr::null(),
            flags: VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT,
            deviceMask: 0,
        };
        let info = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: (&raw const flags).cast(),
            allocationSize: bytes,
            memoryTypeIndex: self.memory_type,
        };
        let mut memory = VK_NULL_HANDLE;
        let made =
            unsafe { (self.allocate_memory)(self.device, &info, std::ptr::null(), &mut memory) };
        if made != VK_SUCCESS {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            return Err(made);
        }
        let bound = unsafe { (self.bind_buffer_memory)(self.device, chunk_buf, memory, 0) };
        if bound != VK_SUCCESS {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            unsafe { (self.free_memory)(self.device, memory, std::ptr::null()) };
            return Err(bound);
        }
        self.chunks.insert(memory, chunk_buf);
        Ok(memory)
    }

    fn free_memory(&mut self, memory: VkDeviceMemory) {
        if let Some(chunk_buf) = self.chunks.remove(&memory) {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            unsafe { (self.free_memory)(self.device, memory, std::ptr::null()) };
        }
    }

    fn wait_for(&mut self, value: u64) -> Result<u64, VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let info = VkSemaphoreWaitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            semaphoreCount: 1,
            pSemaphores: &self.clock,
            pValues: &value,
        };
        let waited = super::context::wait_gpu(u64::MAX, "VK_ERROR_DEVICE_LOST waiting for the arena", |ns| {
            unsafe { (self.wait_semaphores)(self.device, &info, ns) }
        });
        if waited != VK_SUCCESS {
            return Err(waited);
        }
        self.reached()
    }

    fn copy(
        &mut self,
        copies: &[Copy],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let cmd = self.copy_command()?;
        let sent = self
            .record_copies(cmd, copies)
            .and_then(|()| self.submit_copies(cmd, waits, signal));
        match sent {
            Ok(()) => {
                self.copy_running.push_back((signal, cmd));
                Ok(())
            }
            Err(result) => {
                self.copy_spare.push(cmd);
                Err(result)
            }
        }
    }

    fn bind(
        &mut self,
        binds: &[Bind],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let pages = binds
            .iter()
            .map(|bind| {
                Ok(VkSparseMemoryBind {
                    resourceOffset: self.offset(bind.at)?,
                    size: bind.size,
                    memory: bind.piece.map_or(VK_NULL_HANDLE, |piece| piece.memory),
                    memoryOffset: bind.piece.map_or(0, |piece| piece.offset),
                    flags: 0,
                })
            })
            .collect::<Result<Vec<_>, VkResult>>()?;
        let buffer = VkSparseBufferMemoryBindInfo {
            buffer: self.buffer,
            bindCount: pages.len() as u32,
            pBinds: pages.as_ptr(),
        };
        let wait_semaphores: Vec<VkSemaphore> = waits.iter().map(|&(sem, _)| sem).collect();
        let wait_values: Vec<u64> = waits.iter().map(|&(_, value)| value).collect();
        let values = VkTimelineSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO,
            pNext: std::ptr::null(),
            waitSemaphoreValueCount: wait_values.len() as u32,
            pWaitSemaphoreValues: wait_values.as_ptr(),
            signalSemaphoreValueCount: 1,
            pSignalSemaphoreValues: &signal,
        };
        let info = VkBindSparseInfo {
            sType: VK_STRUCTURE_TYPE_BIND_SPARSE_INFO,
            pNext: (&raw const values).cast(),
            waitSemaphoreCount: wait_semaphores.len() as u32,
            pWaitSemaphores: wait_semaphores.as_ptr(),
            bufferBindCount: 1,
            pBufferBinds: &buffer,
            imageOpaqueBindCount: 0,
            pImageOpaqueBinds: std::ptr::null(),
            imageBindCount: 0,
            pImageBinds: std::ptr::null(),
            signalSemaphoreCount: 1,
            pSignalSemaphores: &self.clock,
        };
        let queue = self.queue.lock();
        let sent = unsafe { (self.queue_bind_sparse)(*queue, 1, &info, VK_NULL_HANDLE) };
        drop(queue);
        if sent == VK_SUCCESS {
            Ok(())
        } else {
            Err(sent)
        }
    }

    fn reached(&self) -> Result<u64, VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let mut value = 0;
        let read =
            unsafe { (self.get_semaphore_counter_value)(self.device, self.clock, &mut value) };
        if read == VK_SUCCESS {
            Ok(value)
        } else {
            Err(read)
        }
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

pub struct On<'a> {
    pub device: VkDevice,
    pub dev: &'a VkDeviceFns,
    pub get_device_proc_addr: PFN_vkGetDeviceProcAddr,
    pub queue: VkQueueHandle,
    pub copy: VkQueueHandle,
    pub families: &'a [u32],
    pub memory: &'a VkPhysicalDeviceMemoryProperties,
    pub acceleration_structure: bool,
    pub capture_replay: bool,
}

impl Arena<VkCard> {
    pub fn new(on: On<'_>, span: u64) -> Result<Self, ArenaMissing> {
        Self::make(on, span, IDLE)
    }

    fn make(on: On<'_>, span: u64, idle: Duration) -> Result<Self, ArenaMissing> {
        let On {
            device,
            dev,
            queue,
            copy,
            families,
            ..
        } = on;
        let failed = |call, result| ArenaMissing::Made { call, result };
        let Some(queue_bind_sparse): Option<PFN_vkQueueBindSparse> =
            (unsafe { load_device_fn(on.get_device_proc_addr, device, c"vkQueueBindSparse") })
        else {
            return Err(failed(
                "vkGetDeviceProcAddr (vkQueueBindSparse)",
                VK_ERROR_INITIALIZATION_FAILED,
            ));
        };
        let kind = VkSemaphoreTypeCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
            pNext: std::ptr::null(),
            semaphoreType: VK_SEMAPHORE_TYPE_TIMELINE,
            initialValue: 0,
        };
        let info = VkSemaphoreCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
            pNext: (&raw const kind).cast(),
            flags: 0,
        };
        let mut clock = VK_NULL_HANDLE;
        let made = unsafe { (dev.create_semaphore)(device, &info, std::ptr::null(), &mut clock) };
        if made != VK_SUCCESS {
            return Err(failed("vkCreateSemaphore", made));
        }
        let sparse = VK_BUFFER_CREATE_SPARSE_BINDING_BIT
            | VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT
            | VK_BUFFER_CREATE_SPARSE_ALIASED_BIT;
        let create = |flags: VkFlags, size: u64, at: *const std::ffi::c_void| {
            let info = VkBufferCreateInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                pNext: at,
                flags,
                size,
                usage: usage(on.acceleration_structure),
                sharingMode: if families.len() > 1 {
                    VK_SHARING_MODE_CONCURRENT
                } else {
                    VK_SHARING_MODE_EXCLUSIVE
                },
                queueFamilyIndexCount: families.len() as u32,
                pQueueFamilyIndices: families.as_ptr(),
            };
            let mut buffer = VK_NULL_HANDLE;
            let made = unsafe { (dev.create_buffer)(device, &info, std::ptr::null(), &mut buffer) };
            (made, buffer)
        };
        let address_of = |buffer| {
            let info = VkBufferDeviceAddressInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
                pNext: std::ptr::null(),
                buffer,
            };
            unsafe { (dev.get_buffer_device_address)(device, &info) }
        };
        let origin_want = ADDRESS_RANGE.start as u64;
        let at = VkBufferOpaqueCaptureAddressCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_OPAQUE_CAPTURE_ADDRESS_CREATE_INFO,
            pNext: std::ptr::null(),
            opaqueCaptureAddress: origin_want,
        };
        let mut origin = 0;
        let mut buffer = VK_NULL_HANDLE;
        if on.capture_replay && span > origin_want {
            let (made, b) = create(
                sparse | VK_BUFFER_CREATE_DEVICE_ADDRESS_CAPTURE_REPLAY_BIT,
                span - origin_want,
                (&raw const at).cast(),
            );
            if made == VK_SUCCESS && address_of(b) == origin_want {
                origin = origin_want;
                buffer = b;
            } else if made == VK_SUCCESS {
                unsafe { (dev.destroy_buffer)(device, b, std::ptr::null()) };
            }
        }
        if buffer == VK_NULL_HANDLE {
            let (made, b) = create(sparse, span, std::ptr::null());
            if made != VK_SUCCESS {
                unsafe { (dev.destroy_semaphore)(device, clock, std::ptr::null()) };
                return Err(failed("vkCreateBuffer", made));
            }
            buffer = b;
        }
        let size = span - origin;
        let give_up = |missing| {
            unsafe { (dev.destroy_buffer)(device, buffer, std::ptr::null()) };
            unsafe { (dev.destroy_semaphore)(device, clock, std::ptr::null()) };
            Err(missing)
        };
        let mut needs = VkMemoryRequirements::default();
        unsafe { (dev.get_buffer_memory_requirements)(device, buffer, &mut needs) };
        let Some(card_memory) = ArenaFacts::card_memory(on.memory, needs.memoryTypeBits) else {
            return give_up(ArenaMissing::CardMemory);
        };
        let page = needs.alignment.max(PAGE);
        if !size.is_multiple_of(page) || !origin.is_multiple_of(page) {
            return give_up(failed(
                "vkGetBufferMemoryRequirements (alignment)",
                VK_ERROR_INITIALIZATION_FAILED,
            ));
        }
        let address = address_of(buffer);
        let base = address.wrapping_sub(origin);
        // out-of-range ray nodes read a uvec4 at the base with Aligned 16.
        // subtracting the page-aligned origin preserves that alignment.
        if address == 0 || !address.is_multiple_of(16) {
            return give_up(failed(
                "vkGetBufferDeviceAddress",
                VK_ERROR_INITIALIZATION_FAILED,
            ));
        }
        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queueFamilyIndex: copy.family(),
        };
        let mut copy_pool = VK_NULL_HANDLE;
        let made = unsafe {
            (dev.create_command_pool)(device, &pool_info, std::ptr::null(), &mut copy_pool)
        };
        if made != VK_SUCCESS {
            return give_up(failed("vkCreateCommandPool", made));
        }
        let card = VkCard {
            origin,
            device,
            queue,
            copy_queue: copy,
            buffer,
            clock,
            memory_type: card_memory,
            chunks: HashMap::new(),
            copy_pool,
            copy_running: VecDeque::new(),
            copy_spare: Vec::new(),
            create_buffer: dev.create_buffer,
            get_buffer_memory_requirements: dev.get_buffer_memory_requirements,
            bind_buffer_memory: dev.bind_buffer_memory,
            allocate_memory: dev.allocate_memory,
            free_memory: dev.free_memory,
            queue_bind_sparse,
            get_semaphore_counter_value: dev.get_semaphore_counter_value,
            wait_semaphores: dev.wait_semaphores,
            destroy_buffer: dev.destroy_buffer,
            destroy_semaphore: dev.destroy_semaphore,
            destroy_command_pool: dev.destroy_command_pool,
            allocate_command_buffers: dev.allocate_command_buffers,
            reset_command_buffer: dev.reset_command_buffer,
            begin_command_buffer: dev.begin_command_buffer,
            end_command_buffer: dev.end_command_buffer,
            cmd_copy_buffer: dev.cmd_copy_buffer,
            queue_submit2: dev.queue_submit2,
        };
        Ok(Self::with(card, clock, base, origin, span, page, idle))
    }

    pub fn buffer(&self) -> VkBuffer {
        self.inner().card.buffer
    }

    pub fn clock(&self) -> VkSemaphore {
        self.clock
    }

    /// # Safety
    ///
    /// the device still exists, has finished all work that names the buffer or the clock, and
    /// is given no more of it.
    pub unsafe fn destroy(&self) {
        let mut inner = self.inner();
        self.last.store(0, Ordering::Release);
        inner.card.destroy_resources();
    }
}

impl VkCard {
    fn destroy_resources(&mut self) {
        if self.buffer == VK_NULL_HANDLE {
            return;
        }
        if self.copy_pool != VK_NULL_HANDLE {
            unsafe { (self.destroy_command_pool)(self.device, self.copy_pool, std::ptr::null()) };
            self.copy_pool = VK_NULL_HANDLE;
        }
        self.copy_running.clear();
        self.copy_spare.clear();
        unsafe { (self.destroy_buffer)(self.device, self.buffer, std::ptr::null()) };
        for (memory, chunk_buf) in self.chunks.drain() {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            unsafe { (self.free_memory)(self.device, memory, std::ptr::null()) };
        }
        unsafe { (self.destroy_semaphore)(self.device, self.clock, std::ptr::null()) };
        self.buffer = VK_NULL_HANDLE;
        self.clock = VK_NULL_HANDLE;
    }
}

impl Drop for VkCard {
    fn drop(&mut self) {
        self.destroy_resources();
    }
}

