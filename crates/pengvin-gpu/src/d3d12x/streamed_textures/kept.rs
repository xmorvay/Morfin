use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

pub const GOING_FRAMES: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub name_hash: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Name {
    pub content: Content,
    pub first: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Room {
    pub used: u64,
    pub target: u64,
    pub reserve: u64,
    pub heaps: u64,
    pub taken: u64,
    /// True when the card has room for another texture-heap block under the spill headroom.
    pub card_block_fits: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Card(u64),
    Spilled(u64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub kept: u64,
    pub kept_bytes: u64,
    pub kept_spilled: u64,
    pub kept_spilled_bytes: u64,
    pub limit: u64,
    pub from_kept: u64,
    pub from_kept_spilled: u64,
    pub from_shown: u64,
    pub not_found: u64,
    pub shown_not_shared: u64,
    pub other_desc: u64,
    pub unwritten: u64,
    pub unsubmitted: u64,
    pub entered: u64,
    pub superseded: u64,
    pub not_indexed: u64,
    pub kept_entered: u64,
    pub dropped: u64,
    pub dropped_bytes: u64,
    pub no_budget: u64,
}

struct Stored<T> {
    texture: Arc<T>,
    desc: [u32; 14],
    users: u32,
    since: u64,
    bytes: u64,
    spilled: bool,
    reused: bool,
}

pub struct Store<T> {
    by_name: HashMap<Name, Stored<T>>,
    kept: BTreeMap<u64, Name>,
    kept_spilled: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    kept_spilled_bytes: u64,
    going: VecDeque<(u64, u64)>,
    looks: u64,
    cap: u64,
    limit: u64,
    bytes_of: fn(&T) -> Option<Keep>,
    given: fn(&T) -> bool,
    share_shown: bool,
    stats: Stats,
}

impl<T> Store<T> {
    pub fn new(cap: u64, bytes_of: fn(&T) -> Option<Keep>, given: fn(&T) -> bool) -> Self {
        Self {
            by_name: HashMap::new(),
            kept: BTreeMap::new(),
            kept_spilled: BTreeMap::new(),
            tick: 0,
            kept_bytes: 0,
            kept_spilled_bytes: 0,
            going: VecDeque::new(),
            looks: 0,
            cap,
            limit: 0,
            bytes_of,
            given,
            share_shown: true,
            stats: Stats::default(),
        }
    }

    pub fn share_shown(&mut self, share: bool) {
        self.share_shown = share;
    }

    pub fn stats(&self) -> Stats {
        Stats {
            kept: self.kept.len() as u64,
            kept_bytes: self.kept_bytes,
            kept_spilled: self.kept_spilled.len() as u64,
            kept_spilled_bytes: self.kept_spilled_bytes,
            limit: self.limit,
            ..self.stats
        }
    }

    pub fn find(&mut self, name: Name, desc: &[u32; 14], gone: &mut Vec<Arc<T>>) -> Option<Arc<T>> {
        let Some(s) = self.by_name.get_mut(&name) else {
            self.stats.not_found += 1;
            return None;
        };
        if s.desc != *desc {
            self.stats.other_desc += 1;
            self.stats.not_found += 1;
            return None;
        }
        if (self.bytes_of)(&s.texture).is_none() {
            self.stats.unwritten += 1;
            self.stats.not_found += 1;
            if s.users == 0 {
                if s.spilled {
                    self.kept_spilled.remove(&s.since);
                    self.kept_spilled_bytes = self.kept_spilled_bytes.saturating_sub(s.bytes);
                } else {
                    self.kept.remove(&s.since);
                    self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
                    self.going.push_back((self.looks, s.bytes));
                }
                if let Some(s) = self.by_name.remove(&name) {
                    gone.push(s.texture);
                }
            }
            return None;
        }
        if !(self.given)(&s.texture) {
            self.stats.unsubmitted += 1;
            self.stats.not_found += 1;
            return None;
        }
        if s.users > 0 && !self.share_shown {
            self.stats.shown_not_shared += 1;
            self.stats.not_found += 1;
            return None;
        }
        if s.users == 0 {
            if s.spilled {
                self.kept_spilled.remove(&s.since);
                self.kept_spilled_bytes = self.kept_spilled_bytes.saturating_sub(s.bytes);
                self.stats.from_kept_spilled += 1;
            } else {
                self.kept.remove(&s.since);
                self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
                s.reused = true;
            }
            self.stats.from_kept += 1;
        } else {
            self.stats.from_shown += 1;
        }
        s.users += 1;
        Some(s.texture.clone())
    }

    pub fn enter(
        &mut self,
        name: Name,
        desc: [u32; 14],
        texture: &Arc<T>,
        gone: &mut Vec<Arc<T>>,
    ) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                self.stats.not_indexed += 1;
                return false;
            }
            if s.spilled {
                self.kept_spilled.remove(&s.since);
                self.kept_spilled_bytes = self.kept_spilled_bytes.saturating_sub(s.bytes);
            } else {
                self.kept.remove(&s.since);
                self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            }
            self.stats.superseded += 1;
            if let Some(old) = self.by_name.remove(&name) {
                gone.push(old.texture);
            }
        }
        self.by_name.insert(
            name,
            Stored {
                texture: texture.clone(),
                desc,
                users: 1,
                since: 0,
                bytes: 0,
                spilled: false,
                reused: false,
            },
        );
        self.stats.entered += 1;
        true
    }

    pub fn release(&mut self, name: Name, texture: &Arc<T>, gone: &mut Vec<Arc<T>>) {
        let Some(s) = self
            .by_name
            .get_mut(&name)
            .filter(|s| Arc::ptr_eq(&s.texture, texture))
        else {
            return;
        };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let kept = (self.bytes_of)(&s.texture).filter(|_| self.limit > 0);
        let Some(kept) = kept else {
            if let Some(s) = self.by_name.remove(&name) {
                gone.push(s.texture);
            }
            return;
        };
        self.tick += 1;
        match kept {
            Keep::Card(bytes) => {
                (s.since, s.bytes, s.spilled) = (self.tick, bytes, false);
                self.kept.insert(self.tick, name);
                self.kept_bytes += bytes;
            }
            Keep::Spilled(bytes) => {
                (s.since, s.bytes, s.spilled) = (self.tick, bytes, true);
                self.kept_spilled.insert(self.tick, name);
                self.kept_spilled_bytes += bytes;
            }
        }
        self.stats.kept_entered += 1;
        self.trim_to_limit(gone);
    }

    pub fn look(&mut self, room: Option<Room>, gone: &mut Vec<Arc<T>>) {
        self.looks += 1;
        let now = self.looks;
        self.going.retain(|&(at, _)| now < at + GOING_FRAMES);
        let Some(room) = room else {
            self.stats.no_budget += 1;
            self.limit = 0;
            self.trim_to_limit(gone);
            return;
        };
        self.limit = self.cap;
        self.trim_to_limit(gone);
        let asked = room
            .used
            .saturating_add(room.reserve)
            .saturating_sub(room.target);
        if asked == 0 {
            if room.card_block_fits {
                while self.drop_oldest_spilled(gone).is_some() {}
            }
            return;
        }
        let going: u64 = self.going.iter().map(|g| g.1).sum();
        let mut free = room.heaps.saturating_sub(room.taken) + going;
        while free < asked {
            let Some(bytes) = self.drop_oldest(gone) else {
                break;
            };
            free += bytes;
        }
    }

    fn spare_reused(&mut self) {
        if self.limit == 0 || self.kept.len() < 2 {
            return;
        }
        let Some((&at, &name)) = self.kept.first_key_value() else {
            return;
        };
        let Some(s) = self.by_name.get_mut(&name) else {
            return;
        };
        if !s.reused || s.bytes > self.limit {
            return;
        }
        s.reused = false;
        self.tick += 1;
        s.since = self.tick;
        self.kept.remove(&at);
        self.kept.insert(s.since, name);
    }

    fn trim_to_limit(&mut self, gone: &mut Vec<Arc<T>>) {
        while self.kept_bytes > self.limit || (self.limit == 0 && !self.kept.is_empty()) {
            self.spare_reused();
            if self.drop_oldest(gone).is_none() {
                break;
            }
        }
        while self.kept_spilled_bytes > self.limit
            || (self.limit == 0 && !self.kept_spilled.is_empty())
        {
            if self.drop_oldest_spilled(gone).is_none() {
                break;
            }
        }
    }

    fn drop_oldest(&mut self, gone: &mut Vec<Arc<T>>) -> Option<u64> {
        let (_, name) = self.kept.pop_first()?;
        let s = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        self.going.push_back((self.looks, s.bytes));
        self.stats.dropped += 1;
        self.stats.dropped_bytes += s.bytes;
        gone.push(s.texture);
        Some(s.bytes)
    }

    fn drop_oldest_spilled(&mut self, gone: &mut Vec<Arc<T>>) -> Option<u64> {
        let (_, name) = self.kept_spilled.pop_first()?;
        let s = self.by_name.remove(&name)?;
        self.kept_spilled_bytes = self.kept_spilled_bytes.saturating_sub(s.bytes);
        self.stats.dropped += 1;
        self.stats.dropped_bytes += s.bytes;
        gone.push(s.texture);
        Some(s.bytes)
    }
}

pub fn cap_of(megabytes: u64) -> u64 {
    megabytes << 20
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Tex(Option<Keep>);

    fn bytes(t: &Tex) -> Option<Keep> {
        t.0
    }

    fn name(index: u32, first: u32) -> Name {
        Name {
            content: Content {
                name_hash: 0x7_0000_0000 | u64::from(index),
            },
            first,
        }
    }

    const D: [u32; 14] = [1; 14];
    const MB: u64 = 1 << 20;

    fn room(free: u64, past: u64) -> Option<Room> {
        Some(Room {
            used: 10_000 * MB + past,
            target: 10_000 * MB,
            reserve: 0,
            heaps: 1_000 * MB + free,
            taken: 1_000 * MB,
            card_block_fits: false,
        })
    }

    fn store(cap_mb: u64) -> Store<Tex> {
        let mut s = Store::new(cap_mb * MB, bytes, |_| true);
        s.look(room(0, 0), &mut Vec::new());
        s
    }

    #[test]
    fn a_texture_let_go_is_kept_and_found_again_with_no_read() {
        let mut s = store(512);
        let mut gone = Vec::new();
        let t = Arc::new(Tex(Some(Keep::Card(64 * MB))));
        assert!(s.find(name(3, 2), &D, &mut Vec::new()).is_none());
        assert!(s.enter(name(3, 2), D, &t, &mut gone));
        s.release(name(3, 2), &t, &mut gone);
        assert!(gone.is_empty(), "kept, not let go");
        assert_eq!((s.stats().kept, s.stats().kept_bytes), (1, 64 * MB));
        let found = s.find(name(3, 2), &D, &mut Vec::new()).expect("found");
        assert!(Arc::ptr_eq(&found, &t));
        assert_eq!((s.stats().kept, s.stats().from_kept), (0, 1));
        assert!(s.find(name(3, 1), &D, &mut Vec::new()).is_none());
        s.release(name(3, 2), &t, &mut gone);
        assert!(s.find(name(3, 2), &[2; 14], &mut Vec::new()).is_none());
        assert_eq!(s.stats().other_desc, 1);
    }

    struct Marked(std::sync::atomic::AtomicBool);

    fn marked_bytes(t: &Marked) -> Option<Keep> {
        (!t.0.load(std::sync::atomic::Ordering::Relaxed)).then_some(Keep::Card(MB))
    }

    #[test]
    fn a_texture_the_host_left_unwritten_is_not_given_and_leaves_when_nothing_shows_it() {
        let mut s = Store::new(512 * MB, marked_bytes, |_| true);
        s.look(room(0, 0), &mut Vec::new());
        let mut gone = Vec::new();
        let t = Arc::new(Marked(false.into()));
        assert!(s.enter(name(1, 0), D, &t, &mut gone));
        t.0.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(s.find(name(1, 0), &D, &mut gone).is_none());
        assert_eq!((s.stats().unwritten, s.stats().not_found), (1, 1));
        assert!(gone.is_empty(), "its handle still shows it");
        s.release(name(1, 0), &t, &mut gone);
        assert_eq!((s.stats().kept, gone.len()), (0, 1));
        assert!(s.find(name(1, 0), &D, &mut gone).is_none());
        assert_eq!(s.stats().unwritten, 1, "gone: not found, not unwritten");

        let mut gone = Vec::new();
        let k = Arc::new(Marked(false.into()));
        assert!(s.enter(name(2, 0), D, &k, &mut gone));
        s.release(name(2, 0), &k, &mut gone);
        assert_eq!(s.stats().kept, 1);
        k.0.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(s.find(name(2, 0), &D, &mut gone).is_none());
        assert_eq!(
            (s.stats().kept, s.stats().kept_bytes, gone.len()),
            (0, 0, 1)
        );
        assert!(
            s.enter(name(2, 0), D, &Arc::new(Marked(false.into())), &mut gone),
            "read again, it enters"
        );
    }

    struct Pending(std::sync::atomic::AtomicBool);

    fn pending_given(t: &Pending) -> bool {
        t.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[test]
    fn a_texture_whose_writes_are_not_submitted_is_not_given_until_they_are() {
        let mut s = Store::new(512 * MB, |_: &Pending| Some(Keep::Card(MB)), pending_given);
        s.look(room(0, 0), &mut Vec::new());
        let mut gone = Vec::new();
        let t = Arc::new(Pending(false.into()));
        assert!(s.enter(name(1, 0), D, &t, &mut gone));
        assert!(s.find(name(1, 0), &D, &mut gone).is_none());
        assert_eq!((s.stats().unsubmitted, s.stats().not_found), (1, 1));
        s.release(name(1, 0), &t, &mut gone);
        assert!(s.find(name(1, 0), &D, &mut gone).is_none());
        assert_eq!(
            (s.stats().unsubmitted, s.stats().kept, gone.len()),
            (2, 1, 0)
        );
        t.0.store(true, std::sync::atomic::Ordering::Relaxed);
        let found = s
            .find(name(1, 0), &D, &mut gone)
            .expect("given once submitted");
        assert!(Arc::ptr_eq(&found, &t));
        assert_eq!((s.stats().from_kept, s.stats().kept), (1, 0));
    }

    #[test]
    fn a_kept_texture_found_unwritten_leaves_and_its_bytes_count_as_going() {
        let mut s = Store::new(512 * MB, marked_bytes, |_| true);
        s.look(room(0, 0), &mut Vec::new());
        let mut gone = Vec::new();
        let (a, b) = (
            Arc::new(Marked(false.into())),
            Arc::new(Marked(false.into())),
        );
        for (i, t) in [&a, &b].into_iter().enumerate() {
            assert!(s.enter(name(i as u32, 0), D, t, &mut gone));
            s.release(name(i as u32, 0), t, &mut gone);
        }
        assert_eq!(s.stats().kept, 2);
        a.0.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(s.find(name(0, 0), &D, &mut gone).is_none());
        assert_eq!((s.stats().kept, gone.len()), (1, 1));
        s.look(room(0, MB), &mut gone);
        assert_eq!(
            s.stats().kept,
            1,
            "the unwritten texture's bytes count as going"
        );
        for _ in 0..GOING_FRAMES {
            s.look(room(0, MB), &mut gone);
        }
        assert_eq!(
            s.stats().kept,
            0,
            "once they can have gone, the other is dropped"
        );
    }

    #[test]
    fn a_shown_texture_is_shared_and_kept_only_when_its_last_user_goes() {
        let mut s = store(512);
        let mut gone = Vec::new();
        let t = Arc::new(Tex(Some(Keep::Card(MB))));
        s.enter(name(1, 0), D, &t, &mut gone);
        let again = s.find(name(1, 0), &D, &mut Vec::new()).unwrap();
        assert_eq!(s.stats().from_shown, 1);
        let other = Arc::new(Tex(Some(Keep::Card(MB))));
        assert!(!s.enter(name(1, 0), D, &other, &mut gone));
        s.release(name(1, 0), &other, &mut gone);
        s.release(name(1, 0), &t, &mut gone);
        assert_eq!(s.stats().kept, 0, "one user left");
        s.release(name(1, 0), &again, &mut gone);
        assert_eq!(s.stats().kept, 1);
        assert!(s.enter(name(1, 0), D, &other, &mut gone));
        assert_eq!(gone.len(), 1);
        assert!(Arc::ptr_eq(&gone[0], &t));
        assert_eq!((s.stats().kept, s.stats().superseded), (0, 1));
    }

    #[test]
    fn a_spilled_texture_shares_live_reuses_kept_and_stays_bounded_by_cap() {
        let mut s = store(2);
        let mut gone = Vec::new();
        let sp1 = Arc::new(Tex(Some(Keep::Spilled(MB))));
        let sp2 = Arc::new(Tex(Some(Keep::Spilled(MB))));
        let sp3 = Arc::new(Tex(Some(Keep::Spilled(MB))));
        let card = Arc::new(Tex(Some(Keep::Card(2 * MB))));

        s.enter(name(1, 0), D, &sp1, &mut gone);
        // Live sharing must hit without bumping `unwritten`.
        let shared = s
            .find(name(1, 0), &D, &mut gone)
            .expect("live share of spilled");
        assert!(Arc::ptr_eq(&shared, &sp1));
        assert_eq!((s.stats().from_shown, s.stats().unwritten), (1, 0));

        // Releasing spilled textures enters the separate spilled LRU without charging card bytes.
        s.release(name(1, 0), &sp1, &mut gone);
        s.release(name(1, 0), &shared, &mut gone);
        s.enter(name(2, 0), D, &card, &mut gone);
        s.release(name(2, 0), &card, &mut gone);
        assert_eq!(
            (
                s.stats().kept,
                s.stats().kept_bytes,
                s.stats().kept_spilled,
                s.stats().kept_spilled_bytes,
                gone.len()
            ),
            (1, 2 * MB, 1, MB, 0)
        );

        // Kept reuse must return the spilled texture without re-reading from disk.
        let reused = s
            .find(name(1, 0), &D, &mut gone)
            .expect("kept reuse of spilled");
        assert!(Arc::ptr_eq(&reused, &sp1));
        assert_eq!(
            (
                s.stats().from_kept,
                s.stats().from_kept_spilled,
                s.stats().kept_spilled,
                s.stats().unwritten
            ),
            (1, 1, 0, 0)
        );
        s.release(name(1, 0), &reused, &mut gone);

        // Adding more spilled textures past the cap evicts oldest spilled textures without touching card kept.
        s.enter(name(3, 0), D, &sp2, &mut gone);
        s.release(name(3, 0), &sp2, &mut gone);
        assert_eq!(
            (
                s.stats().kept_spilled,
                s.stats().kept_spilled_bytes,
                gone.len()
            ),
            (2, 2 * MB, 0)
        );
        s.enter(name(4, 0), D, &sp3, &mut gone);
        s.release(name(4, 0), &sp3, &mut gone);
        assert_eq!(
            (
                s.stats().kept,
                s.stats().kept_spilled,
                s.stats().kept_spilled_bytes,
                gone.len()
            ),
            (1, 2, 2 * MB, 1)
        );
        assert!(
            Arc::ptr_eq(&gone[0], &sp1),
            "oldest spilled texture evicted at cap"
        );

        // Card VRAM pressure evicts card kept without wasting evictions on spilled textures.
        s.look(room(0, MB), &mut gone);
        assert_eq!(
            (s.stats().kept, s.stats().kept_spilled, gone.len()),
            (0, 2, 2)
        );
        assert!(Arc::ptr_eq(&gone[1], &card));

        // Unknown budget drops all kept spilled textures too.
        s.look(None, &mut gone);
        assert_eq!(
            (
                s.stats().kept_spilled,
                s.stats().kept_spilled_bytes,
                gone.len()
            ),
            (0, 0, 4)
        );
    }

    #[test]
    fn look_drops_kept_spilled_when_card_has_room_so_reuse_reloads_to_card() {
        // Arrange
        let mut s = store(4 * MB);
        let mut gone = Vec::new();
        let tight = Some(Room {
            used: 3 * MB,
            target: 4 * MB,
            reserve: 0,
            heaps: 0,
            taken: 0,
            card_block_fits: false,
        });
        let roomy = Some(Room {
            used: MB,
            target: 4 * MB,
            reserve: 0,
            heaps: 0,
            taken: 0,
            card_block_fits: true,
        });
        s.look(tight, &mut gone);
        let sp = Arc::new(Tex(Some(Keep::Spilled(MB))));
        let card = Arc::new(Tex(Some(Keep::Card(MB))));
        s.enter(name(1, 0), D, &sp, &mut gone);
        s.release(name(1, 0), &sp, &mut gone);
        s.enter(name(2, 0), D, &card, &mut gone);
        s.release(name(2, 0), &card, &mut gone);

        // Act: asked == 0 but no card block fits yet -> keep both card and spilled entries.
        s.look(tight, &mut gone);
        assert_eq!(
            (s.stats().kept, s.stats().kept_spilled, gone.len()),
            (1, 1, 0)
        );

        // Act: card now has room for a new card block -> drop kept_spilled, keep card entry.
        s.look(roomy, &mut gone);

        // Assert
        assert_eq!(
            (
                s.stats().kept,
                s.stats().kept_spilled,
                s.stats().kept_spilled_bytes,
                gone.len()
            ),
            (1, 0, 0, 1)
        );
        assert!(Arc::ptr_eq(&gone[0], &sp));
        assert!(
            s.find(name(1, 0), &D, &mut gone).is_none(),
            "dropped spilled texture must miss so caller reloads into card memory"
        );
        let reused_card = s
            .find(name(2, 0), &D, &mut gone)
            .expect("card kept texture stays available");
        assert!(Arc::ptr_eq(&reused_card, &card));
        assert_eq!((s.stats().from_kept, s.stats().from_kept_spilled), (1, 0));
    }
}
