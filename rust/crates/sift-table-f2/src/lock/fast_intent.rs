//! The intents of the backends to lock rows of a table or a partition. A backend writes only its own intents, without a
//! lock; who takes a lock on the whole announces that first and then reads all of them.

use super::esc::{SIFT_ESC_PART_ALL, SIFT_ESC_STRIPES, SIFT_FAST_SHARDS};
use super::esc_state::SIFT_LOCK_PART_ESC_SLOTS;
use core::mem::size_of;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_shm::RelFileLocator;
use sift_shm::slot_math::fast_intent_lock_key;

pub const FAST_WORDS: usize = 2;
/// The intents that a backend can have at a time.
pub const FAST_PER_PROC: usize = 64 * FAST_WORDS;
const PROCS_PER_BATCH: usize = 64 * SIFT_FAST_SHARDS;

/// One intent. `seq` is odd while the owner writes what it locks.
#[repr(C)]
#[derive(Debug, Default)]
pub struct FastIntent {
    loc: [AtomicU32; 3],
    xid: AtomicU32,
    part_id: AtomicU64,
    /// The lock mode plus one, or 0 for a free slot.
    mode: AtomicU32,
    seq: AtomicU32,
}

#[repr(C, align(128))]
#[derive(Debug)]
pub struct FastProc {
    slot: [FastIntent; FAST_PER_PROC],
    used: [AtomicU64; FAST_WORDS],
}

impl Default for FastProc {
    fn default() -> Self {
        Self { slot: core::array::from_fn(|_| FastIntent::default()), used: Default::default() }
    }
}

/// How many intents the backends of a shard have in each stripe.
#[repr(C, align(128))]
#[derive(Debug, Default)]
pub struct FastCounts {
    active: [AtomicU32; SIFT_ESC_STRIPES],
}

/// Which backends of a batch of a shard have intents, on a cache line of its own.
#[repr(C, align(128))]
#[derive(Debug, Default)]
pub struct FastBitmap {
    bits: AtomicU64,
}

const _: () = {
    assert!(size_of::<FastBitmap>() == 128);
    assert!(size_of::<FastIntent>() == 32);
    assert!(size_of::<FastProc>() == 4224);
    assert!(size_of::<FastCounts>() == 128);
};

/// The words that tell which of `nprocs` backends have intents.
pub const fn active_words(nprocs: usize) -> usize {
    nprocs.div_ceil(PROCS_PER_BATCH) * SIFT_FAST_SHARDS
}

/// The intents as the backend number `me` sees them.
#[derive(Copy, Clone, Debug)]
pub struct FastIntents<'a> {
    pub procs: &'a [FastProc],
    pub active: &'a [FastBitmap],
    pub counts: &'a [FastCounts; SIFT_FAST_SHARDS],
    pub me: usize,
    /// The stripe of a table and a lock key.
    pub stripe_of: fn(&RelFileLocator, u64) -> usize,
}

const fn lock_key(part_id: u64) -> u64 {
    fast_intent_lock_key(part_id, SIFT_ESC_PART_ALL, SIFT_LOCK_PART_ESC_SLOTS)
}

impl FastIntent {
    fn loc(&self) -> RelFileLocator {
        let [spc_oid, db_oid, rel_number] = [0, 1, 2].map(|i| self.loc[i].load(Ordering::Relaxed));
        RelFileLocator { spc_oid, db_oid, rel_number }
    }

    fn name(&self, loc: &RelFileLocator, part_id: u64, xid: u32) {
        self.seq.fetch_add(1, Ordering::AcqRel);
        for (part, value) in self.loc.iter().zip([loc.spc_oid, loc.db_oid, loc.rel_number]) {
            part.store(value, Ordering::Relaxed);
        }
        self.part_id.store(part_id, Ordering::Relaxed);
        self.xid.store(xid, Ordering::Relaxed);
        self.seq.fetch_add(1, Ordering::AcqRel);
    }

    /// The table, partition, transaction and mode, all from one state of the intent.
    fn read(&self, wait: &mut impl FnMut()) -> (RelFileLocator, u64, u32, u32) {
        loop {
            let seq = self.seq.load(Ordering::SeqCst);
            if seq & 1 == 0 {
                let (loc, part_id) = (self.loc(), self.part_id.load(Ordering::Relaxed));
                let (xid, mode) = (self.xid.load(Ordering::Relaxed), self.mode.load(Ordering::Relaxed));
                fence(Ordering::Acquire);
                if self.seq.load(Ordering::Relaxed) == seq {
                    return (loc, part_id, xid, mode);
                }
            }
            wait();
        }
    }
}

fn bits(mut word: u64) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let bit = (word != 0).then(|| word.trailing_zeros() as usize);
        word &= word.wrapping_sub(1);
        bit
    })
}

impl FastProc {
    fn is_active(&self) -> bool {
        self.used.iter().any(|word| word.load(Ordering::Relaxed) != 0)
    }

    fn free_slot(&self) -> Option<usize> {
        let free = |(w, word): (usize, &AtomicU64)| bits(!word.load(Ordering::Relaxed)).next().map(|bit| w * 64 + bit);
        self.used.iter().enumerate().find_map(free)
    }

    fn used_slots(&self) -> impl Iterator<Item = usize> + '_ {
        let slots = |(w, word): (usize, &AtomicU64)| bits(word.load(Ordering::Relaxed)).map(move |bit| w * 64 + bit);
        self.used.iter().enumerate().flat_map(slots)
    }
}

impl FastIntents<'_> {
    pub fn stripe(&self, loc: &RelFileLocator, part_id: u64) -> usize {
        (self.stripe_of)(loc, lock_key(part_id))
    }

    fn write(&self, mine: &FastProc, slot: usize, mode: u32) {
        let (intent, used) = (&mine.slot[slot], &mine.used[slot / 64]);
        let (shard, bit) = (self.me % SIFT_FAST_SHARDS, 1u64 << (slot % 64));
        let active = &self.active[self.me / PROCS_PER_BATCH * SIFT_FAST_SHARDS + shard].bits;
        let proc_bit = 1u64 << (self.me / SIFT_FAST_SHARDS % 64);
        let before = intent.mode.load(Ordering::Relaxed);
        let stripe = self.stripe(&intent.loc(), intent.part_id.load(Ordering::Relaxed));
        let count = &self.counts[shard].active[stripe];
        if before == 0 && mode != 0 {
            if !mine.is_active() {
                active.fetch_or(proc_bit, Ordering::AcqRel);
            }
            count.fetch_add(1, Ordering::AcqRel);
            used.store(used.load(Ordering::Relaxed) | bit, Ordering::Relaxed);
        }
        intent.mode.store(mode, Ordering::SeqCst);
        if before != 0 && mode == 0 {
            used.store(used.load(Ordering::Relaxed) & !bit, Ordering::Relaxed);
            count.fetch_sub(1, Ordering::AcqRel);
            if !mine.is_active() {
                active.fetch_and(!proc_bit, Ordering::AcqRel);
            }
        }
    }

    /// Writes an intent in `slot`, or a free one, and keeps it when `is_clear` then finds nobody that locks the whole.
    /// `None`: the caller has to ask the lock manager.
    pub fn set(
        &self,
        (loc, part_id): (&RelFileLocator, u64),
        slot: Option<usize>,
        mode: u32,
        xid: u32,
        is_clear: impl FnOnce(usize) -> bool,
    ) -> Option<usize> {
        let mine = self.procs.get(self.me)?;
        let slot = slot.or_else(|| mine.free_slot())?;
        let before = mine.slot[slot].mode.load(Ordering::Relaxed);
        if before == 0 {
            mine.slot[slot].name(loc, part_id, xid);
        }
        self.write(mine, slot, mode + 1);
        if is_clear(self.stripe(loc, part_id)) {
            return Some(slot);
        }
        self.write(mine, slot, before);
        None
    }

    /// Gives the intent the mode it had before; `None` frees the slot.
    pub fn restore(&self, slot: usize, mode: Option<u32>) {
        if let Some(mine) = self.procs.get(self.me) {
            self.write(mine, slot, mode.map_or(0, |mode| mode + 1));
        }
    }

    pub fn release_all(&self) {
        if let Some(mine) = self.procs.get(self.me) {
            mine.used_slots().for_each(|slot| self.write(mine, slot, 0));
        }
    }

    /// The first transaction with an intent on the same lock for which `blocks` says so.
    pub fn conflict(
        &self,
        loc: &RelFileLocator,
        part_id: u64,
        blocks: impl Fn(u32, u32) -> bool,
        mut wait: impl FnMut(),
    ) -> Option<u32> {
        let stripe = self.stripe(loc, part_id);
        fence(Ordering::SeqCst);
        if self.counts.iter().all(|shard| shard.active[stripe].load(Ordering::Relaxed) == 0) {
            return None;
        }
        fence(Ordering::SeqCst);
        for (w, word) in self.active.iter().enumerate() {
            let first = w / SIFT_FAST_SHARDS * PROCS_PER_BATCH + w % SIFT_FAST_SHARDS;
            for bit in bits(word.bits.load(Ordering::Relaxed)) {
                let Some(other) = self.procs.get(first + bit * SIFT_FAST_SHARDS) else {
                    continue;
                };
                for slot in other.used_slots() {
                    let (its_loc, its_part, xid, mode) = other.slot[slot].read(&mut wait);
                    let same = its_loc == *loc && lock_key(its_part) == lock_key(part_id);
                    if mode != 0 && same && blocks(xid, mode - 1) {
                        return Some(xid);
                    }
                }
            }
        }
        None
    }
}
