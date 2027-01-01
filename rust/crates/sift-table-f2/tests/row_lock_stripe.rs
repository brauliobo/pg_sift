use core::any::{Any, TypeId};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_shm::RelFileLocator;
use sift_table_f2::lock::ovf::{OVF_ROOT_INLINE_CHUNKS, find_tagged_index, slot_pack, slot_unpack};
use sift_table_f2::lock::{
    OvfChunkDir, OvfHashPage, OvfRoot, PageKind, Pages, Rehash, RowLockChunk, RowLockEntry, RowLockKey,
    SIFT_ROWLOCK_BUCKETS, SIFT_ROWLOCK_CHUNK_ENTRIES, SIFT_ROWLOCK_COMMITTED_UPD, StripeMut,
};
use std::collections::HashMap;

const DIRT: u8 = 0xA5;
const DIRT_WORD: u32 = u32::from_ne_bytes([DIRT; 4]);
const DIRT_LONG: u64 = u64::from_ne_bytes([DIRT; 8]);

/// Pages with a separate value for each type, so a page that is used after it was given back is missing.
#[derive(Debug, Default)]
struct TestPages {
    made: HashMap<(u64, TypeId), Box<dyn Any>>,
    live: Vec<u64>,
    last: u64,
    spare: Option<u64>,
    unmapped: bool,
}

impl TestPages {
    fn provide(&mut self) {
        self.last += 1;
        let at = self.last;
        let entries =
            [RowLockEntry { flags: 0xA5A5, nholders: 7, ..RowLockEntry::default() }; SIFT_ROWLOCK_CHUNK_ENTRIES];
        self.make(at, RowLockChunk { next: DIRT_LONG, n: DIRT_WORD, tags: [DIRT; 64], pad: [DIRT; 52], entries });
        self.make(at, OvfHashPage { slots: [DIRT_WORD; 2048] });
        self.make(at, OvfChunkDir { chunks: [DIRT_LONG; 1024] });
        self.make(
            at,
            OvfRoot {
                next: DIRT_LONG,
                magic: DIRT_WORD,
                nchunks: DIRT_WORD,
                nentries: DIRT_WORD,
                nhash_pages: DIRT_WORD,
                nalloc_hash: DIRT_WORD,
                nused: DIRT_WORD,
                ntomb: DIRT_WORD,
                ndir_pages: DIRT_WORD,
                pad: [DIRT_WORD; 6],
                hash_pages: [DIRT_LONG; 512],
                chunks: [DIRT_LONG; 256],
                chunk_dirs: [DIRT_LONG; 248],
            },
        );
        self.live.push(at);
        assert!(self.spare.replace(at).is_none());
    }

    fn make<T: PageKind>(&mut self, at: u64, value: T) {
        self.made.insert((at, TypeId::of::<T>()), Box::new(value));
    }
}

impl Pages for TestPages {
    fn is_mapped(&self) -> bool {
        !self.unmapped
    }

    fn page<T: PageKind>(&self, at: u64) -> &T {
        self.made[&(at, TypeId::of::<T>())].downcast_ref().unwrap()
    }

    fn page_mut<T: PageKind>(&mut self, at: u64) -> &mut T {
        self.made.get_mut(&(at, TypeId::of::<T>())).unwrap().downcast_mut().unwrap()
    }

    fn take_spare(&mut self) -> u64 {
        self.spare.take().unwrap()
    }

    fn give_back(&mut self, at: u64) {
        let nth = self.live.iter().position(|&live| live == at).expect("a page is given back once");
        self.live.swap_remove(nth);
        self.made.retain(|&(made, _), _| made != at);
    }
}

#[derive(Debug)]
struct Memory {
    entries: Box<[RowLockEntry; SIFT_ROWLOCK_BUCKETS]>,
    tags: [u8; SIFT_ROWLOCK_BUCKETS],
    table_n: u16,
    overflow: u64,
    total_n: AtomicU32,
    kept: AtomicU64,
    pages: TestPages,
}

impl Memory {
    fn new() -> Self {
        Self {
            entries: Box::new([RowLockEntry::default(); SIFT_ROWLOCK_BUCKETS]),
            tags: [0; SIFT_ROWLOCK_BUCKETS],
            table_n: 0,
            overflow: 0,
            total_n: AtomicU32::new(0),
            kept: AtomicU64::new(0),
            pages: TestPages::default(),
        }
    }

    fn stripe(&mut self) -> StripeMut<'_, TestPages> {
        StripeMut {
            entries: &mut self.entries,
            tags: &mut self.tags,
            table_n: &mut self.table_n,
            overflow: &mut self.overflow,
            total_n: &self.total_n,
            kept: &self.kept,
            pages: &mut self.pages,
        }
    }
}

/// The stripe next to a plain map that has to hold the same entries.
struct Twin {
    memory: Memory,
    model: HashMap<RowLockKey, RowLockEntry>,
    keys: Vec<RowLockKey>,
    random: u64,
    last_key: u64,
}

impl Twin {
    fn new(seed: u64) -> Self {
        Self { memory: Memory::new(), model: HashMap::new(), keys: Vec::new(), random: seed, last_key: 0 }
    }

    fn below(&mut self, n: usize) -> usize {
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mixed = (self.random ^ (self.random >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        ((mixed ^ (mixed >> 27)) % n as u64) as usize
    }

    fn new_key(&mut self) -> RowLockKey {
        self.last_key += 1;
        let rel_number = 100 + self.below(3) as u32;
        RowLockKey::new(RelFileLocator { spc_oid: 1, db_oid: 2, rel_number }, self.last_key << 16 | 1)
    }

    fn fill(&mut self, entry_key: RowLockKey) {
        let updater = self.below(1_000_000) as u64 + 1;
        let flags = if self.below(4) == 0 { SIFT_ROWLOCK_COMMITTED_UPD } else { 0 };
        let mut stripe = self.memory.stripe();
        let at = stripe.view().find(&entry_key).unwrap();
        let entry = stripe.entry_mut(at);
        assert_eq!(*entry, RowLockEntry::for_key(entry_key), "a new entry has only its key");
        (entry.updater_fxid, entry.flags) = (updater, flags);
        self.model.insert(entry_key, *entry);
        self.keys.push(entry_key);
    }

    fn add(&mut self) {
        let key = self.new_key();
        let view = self.memory.stripe();
        assert_eq!(view.view().find(&key), None);
        if !view.view().has_room() && self.memory.pages.spare.is_none() {
            self.memory.pages.provide();
        }
        let at = self.memory.stripe().add(&key);
        assert_eq!(self.memory.stripe().view().find(&key), at);
        self.fill(key);
    }

    fn take_key(&mut self) -> RowLockKey {
        let nth = self.below(self.keys.len());
        self.keys.swap_remove(nth)
    }

    fn remove(&mut self, rehash: Rehash) {
        let key = self.take_key();
        let mut stripe = self.memory.stripe();
        let at = stripe.view().find(&key).unwrap();
        assert_eq!(Some(*stripe.view().entry(at)), self.model.remove(&key));
        stripe.remove(at, rehash);
        assert_eq!(stripe.view().find(&key), None);
    }

    fn reset(&mut self) {
        let (old, new) = (self.take_key(), self.new_key());
        let mut stripe = self.memory.stripe();
        let at = stripe.view().find(&old).unwrap();
        stripe.reset(at, &new);
        assert_eq!((stripe.view().find(&old), stripe.view().find(&new)), (None, Some(at)));
        self.model.remove(&old);
        self.fill(new);
    }

    fn sweep(&mut self, one_in: usize) {
        let kind = self.below(one_in) as u64;
        let goes = |entry: &RowLockEntry| entry.updater_fxid % one_in as u64 == kind;
        let mut seen = HashMap::new();
        self.memory.stripe().sweep(&mut |entry| {
            *seen.entry(entry.key).or_insert(0) += 1;
            entry.updater_cid += 1;
            goes(entry)
        });
        assert_eq!(seen.len(), self.model.len(), "a sweep sees every entry");
        assert!(seen.values().all(|&times| times == 1), "a sweep sees an entry once");
        self.model.retain(|_, entry| !goes(entry));
        self.model.values_mut().for_each(|entry| entry.updater_cid += 1);
        self.keys.retain(|key| self.model.contains_key(key));
        let committed = self.model.values().filter(|entry| entry.flags & SIFT_ROWLOCK_COMMITTED_UPD != 0);
        let oldest = committed.map(|entry| entry.updater_fxid).min().unwrap_or(0);
        let kept = if self.memory.overflow == 0 { 0 } else { oldest };
        assert_eq!(self.memory.kept.load(Ordering::Relaxed), kept);
    }

    fn check(&mut self) {
        let n = self.model.len() as u64;
        let stripe = self.memory.stripe();
        let view = stripe.view();
        for (key, entry) in &self.model {
            assert_eq!(view.find(key).map(|at| view.entry(at)), Some(entry));
        }
        let count = view.count();
        assert_eq!(count.in_table, n.min(SIFT_ROWLOCK_BUCKETS as u64));
        assert_eq!(count.in_table + count.in_chunks, n);
        assert_eq!(u64::from(self.memory.total_n.load(Ordering::Relaxed)), n);
        if n <= SIFT_ROWLOCK_BUCKETS as u64 {
            let spare = usize::from(self.memory.pages.spare.is_some());
            assert_eq!(self.memory.pages.live.len(), spare, "an empty chunk is given back");
        }
    }

    fn change(&mut self, growing: bool) {
        let grow = if growing { 70 } else { 25 };
        match self.below(100) {
            _ if self.keys.is_empty() => self.add(),
            dice if dice < grow => self.add(),
            dice if dice < 92 => self.remove(if dice % 2 == 0 { Rehash::Now } else { Rehash::Later }),
            _ => self.reset(),
        }
    }
}

#[test]
fn a_stripe_holds_what_a_map_holds() {
    for seed in 0..6 {
        let mut twin = Twin::new(seed);
        for (growing, target) in
            [(true, 60), (true, 66), (false, 0), (true, 130), (false, 62), (true, 3000), (false, 0)]
        {
            let mut changes = 0;
            while (growing && twin.model.len() < target) || (!growing && twin.model.len() > target) {
                twin.change(growing);
                changes += 1;
                if twin.model.len() < 200 || changes % 256 == 0 {
                    twin.check();
                }
                if changes % 700 == 0 {
                    twin.sweep(9);
                    twin.check();
                }
            }
            twin.check();
        }
        assert_eq!(twin.memory.overflow, 0);
    }
}

#[test]
fn a_stripe_grows_past_the_chunks_of_its_root_and_shrinks_again() {
    let mut twin = Twin::new(77);
    let past_root = (OVF_ROOT_INLINE_CHUNKS + 20) * SIFT_ROWLOCK_CHUNK_ENTRIES;
    (0..past_root).for_each(|_| twin.add());
    twin.check();
    assert!(twin.memory.stripe().view().count().chunks > OVF_ROOT_INLINE_CHUNKS as u64);
    for one_in in [2, 3, 2, 2, 2] {
        twin.sweep(one_in);
        twin.check();
    }
    (0..past_root / 2).for_each(|_| twin.add());
    twin.check();
    twin.sweep(1);
    twin.check();
}

#[test]
fn a_stripe_whose_pages_are_not_mapped_shows_only_its_table() {
    let mut twin = Twin::new(5);
    (0..90).for_each(|_| twin.add());
    twin.memory.pages.unmapped = true;
    let stripe = twin.memory.stripe();
    let view = stripe.view();
    assert_eq!(twin.model.keys().filter(|key| view.find(key).is_some()).count(), SIFT_ROWLOCK_BUCKETS);
    assert!(!view.has_room() && !view.at_cap());
    assert_eq!(view.count().chunks, 0);
}

#[test]
fn a_tag_and_a_hash_slot_find_their_entry() {
    assert_eq!(slot_unpack(slot_pack(12, 0xC3, 37)), (12, 0xC3, 37));
    let mut tags = [0u8; 64];
    (tags[19], tags[41]) = (0xC3, 0xC3);
    assert_eq!(find_tagged_index(&tags, 50, 0xC3, |i| i == 41), Some(41));
    assert_eq!(find_tagged_index(&tags, 30, 0xC3, |i| i == 41), None);
}
