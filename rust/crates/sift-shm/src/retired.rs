//! Sharded retired metadata page pools (`src/core/shm/lease_retired.c`).
//!
//! When a [`crate::MetaLeaseTable`] slot is evicted while still holding unused
//! metadata pages, those pages are published into [`RetiredPools`] under
//! `LEVEL_RETIRED` (strictly greater than `LEVEL_CLAIM_SHARD` and `LEVEL_LEASE_SLOT`).

use core::sync::atomic::{AtomicU32, Ordering};
use std::collections::VecDeque;

use crate::lease::LEASE_PAGES;
use crate::lock::{LEVEL_RETIRED, LockToken, ShmLock};
use crate::{BlockNumber, Oid, RelFileLocator};

pub const RETIRED_SLOTS: usize = 1024;
pub const RETIRED_SHARDS: usize = 16;
pub const RETIRED_PER_SHARD: usize = RETIRED_SLOTS / RETIRED_SHARDS;
pub const RETIRED_PROBES: usize = 32;

const _: () = assert!(RETIRED_SLOTS == RETIRED_SHARDS * RETIRED_PER_SHARD);

#[derive(Clone, Debug)]
struct RetiredPoolSlot {
    locator: RelFileLocator,
    /// `None` = empty, `Some(n)` = live (`0..=LEASE_PAGES`).
    len: Option<usize>,
    stamp: u32,
    pages: [BlockNumber; LEASE_PAGES],
}

impl Default for RetiredPoolSlot {
    fn default() -> Self {
        Self {
            locator: RelFileLocator::default(),
            len: None,
            stamp: 0,
            pages: [0; LEASE_PAGES],
        }
    }
}

#[derive(Debug)]
struct RetiredShardInner {
    seq: u32,
    slots: Vec<RetiredPoolSlot>,
    overflow: VecDeque<RetiredPoolSlot>,
    overflow_cap: Option<usize>,
}

impl RetiredShardInner {
    fn new(per_shard: usize, overflow_cap: Option<usize>) -> Self {
        Self {
            seq: 0,
            slots: vec![RetiredPoolSlot::default(); per_shard],
            overflow: VecDeque::new(),
            overflow_cap,
        }
    }
}

/// 16-shard retired metadata page pool table with overflow support.
#[derive(Debug)]
pub struct RetiredPools {
    shards: Vec<ShmLock<RetiredShardInner, LEVEL_RETIRED>>,
    count: AtomicU32,
    overflow_count: AtomicU32,
}

impl RetiredPools {
    /// Create a retired pools table with the default 16 shards × 64 inline slots
    /// and unbounded dynamic overflow (mirroring DSA overflow).
    pub fn new() -> Self {
        Self::with_capacity(RETIRED_PER_SHARD, None)
    }

    /// Create a retired pools table with custom per-shard inline slots and
    /// optional overflow cap (for deterministic eviction testing).
    pub fn with_capacity(per_shard: usize, overflow_cap: Option<usize>) -> Self {
        let per = per_shard.max(1);
        let mut shards = Vec::with_capacity(RETIRED_SHARDS);
        for i in 0..RETIRED_SHARDS {
            shards.push(ShmLock::new(
                RetiredShardInner::new(per, overflow_cap),
                i as u32,
            ));
        }
        Self {
            shards,
            count: AtomicU32::new(0),
            overflow_count: AtomicU32::new(0),
        }
    }

    #[inline]
    fn shard_idx(loc: RelFileLocator) -> usize {
        (loc.hash32() as usize) & (RETIRED_SHARDS - 1)
    }

    /// Total number of live retired batches currently stored (inline + overflow).
    #[inline]
    pub fn count(&self) -> u32 {
        self.count.load(Ordering::Acquire)
    }

    /// Number of retired batches stored in dynamic overflow.
    #[inline]
    pub fn overflow_count(&self) -> u32 {
        self.overflow_count.load(Ordering::Acquire)
    }

    /// Store a batch of retired pages for `loc`.
    ///
    /// Requires a `LockToken<HELD>` with `HELD < LEVEL_RETIRED` (compile-time checked).
    /// Returns `Some(discarded_locator)` only if both inline slots and a bounded
    /// overflow were full and the oldest entry had to be evicted.
    pub fn put<const HELD: u8>(
        &self,
        loc: RelFileLocator,
        pages: &[BlockNumber],
        tok: &mut LockToken<HELD>,
    ) -> Option<RelFileLocator> {
        let take_n = pages.len().min(LEASE_PAGES);
        let mut entry = RetiredPoolSlot {
            locator: loc,
            len: Some(take_n),
            stamp: 0,
            pages: [0; LEASE_PAGES],
        };
        entry.pages[..take_n].copy_from_slice(&pages[..take_n]);

        let shard = &self.shards[Self::shard_idx(loc)];
        let (mut guard, _tok_next) = shard.write(tok);
        guard.seq = guard.seq.wrapping_add(1);
        entry.stamp = guard.seq;

        let nslots = guard.slots.len();
        let start = ((loc.hash32() >> 4) as usize) % nslots;
        let probes = RETIRED_PROBES.min(nslots);

        // Try empty inline slot first.
        for p in 0..probes {
            let idx = (start + p) % nslots;
            if guard.slots[idx].len.is_none() {
                guard.slots[idx] = entry;
                self.count.fetch_add(1, Ordering::Release);
                return None;
            }
        }

        // Spill to dynamic overflow if allowed.
        let can_overflow = guard
            .overflow_cap
            .is_none_or(|cap| guard.overflow.len() < cap);
        if can_overflow {
            guard.overflow.push_back(entry);
            self.overflow_count.fetch_add(1, Ordering::Release);
            self.count.fetch_add(1, Ordering::Release);
            return None;
        }

        // Bounded overflow is full: evict oldest inline slot in probe window.
        let mut victim = start;
        let mut oldest = guard.slots[start].stamp;
        for p in 1..probes {
            let idx = (start + p) % nslots;
            if guard.slots[idx].stamp < oldest {
                oldest = guard.slots[idx].stamp;
                victim = idx;
            }
        }
        let discarded = guard.slots[victim].locator;
        guard.slots[victim] = entry;
        Some(discarded)
    }

    /// Drain one retired batch for `loc` into `out`.
    ///
    /// Returns `Some(n)` with `n` pages copied (possibly 0 if an empty marker was retired),
    /// or `None` when no retired batch exists for `loc`.
    pub fn take<const HELD: u8>(
        &self,
        loc: RelFileLocator,
        out: &mut [BlockNumber; LEASE_PAGES],
        tok: &mut LockToken<HELD>,
    ) -> Option<usize> {
        if self.count.load(Ordering::Acquire) == 0 {
            return None;
        }
        let shard = &self.shards[Self::shard_idx(loc)];
        let (mut guard, _tok_next) = shard.write(tok);

        let nslots = guard.slots.len();
        let start = ((loc.hash32() >> 4) as usize) % nslots;
        let probes = RETIRED_PROBES.min(nslots);
        for p in 0..probes {
            let idx = (start + p) % nslots;
            if let Some(n) = guard.slots[idx].len
                && guard.slots[idx].locator == loc
            {
                out[..n].copy_from_slice(&guard.slots[idx].pages[..n]);
                guard.slots[idx].len = None;
                self.count.fetch_sub(1, Ordering::Release);
                return Some(n);
            }
        }

        if let Some(pos) = guard
            .overflow
            .iter()
            .position(|e| e.len.is_some() && e.locator == loc)
            && let Some(entry) = guard.overflow.remove(pos)
            && let Some(n) = entry.len
        {
            out[..n].copy_from_slice(&entry.pages[..n]);
            self.overflow_count.fetch_sub(1, Ordering::Release);
            self.count.fetch_sub(1, Ordering::Release);
            return Some(n);
        }
        None
    }

    /// Forget all retired batches belonging to `loc` (on DROP / TRUNCATE / REINDEX).
    pub fn forget<const HELD: u8>(&self, loc: RelFileLocator, tok: &mut LockToken<HELD>) {
        if self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        let shard = &self.shards[Self::shard_idx(loc)];
        let (mut guard, _tok_next) = shard.write(tok);
        let mut removed: u32 = 0;
        for slot in &mut guard.slots {
            if slot.len.is_some() && slot.locator == loc {
                slot.len = None;
                removed += 1;
            }
        }
        let before = guard.overflow.len();
        guard.overflow.retain(|e| e.locator != loc);
        let ov_removed = (before - guard.overflow.len()) as u32;
        if ov_removed > 0 {
            self.overflow_count.fetch_sub(ov_removed, Ordering::Release);
        }
        if removed + ov_removed > 0 {
            self.count
                .fetch_sub(removed + ov_removed, Ordering::Release);
        }
    }

    /// Forget all retired batches belonging to database `db` across all 16 shards.
    pub fn forget_db<const HELD: u8>(&self, db: Oid, tok: &mut LockToken<HELD>) {
        if self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        for shard in &self.shards {
            let (mut guard, _tok_next) = shard.write(tok);
            let mut removed: u32 = 0;
            for slot in &mut guard.slots {
                if slot.len.is_some() && slot.locator.db_oid == db {
                    slot.len = None;
                    removed += 1;
                }
            }
            let before = guard.overflow.len();
            guard.overflow.retain(|e| e.locator.db_oid != db);
            let ov_removed = (before - guard.overflow.len()) as u32;
            if ov_removed > 0 {
                self.overflow_count.fetch_sub(ov_removed, Ordering::Release);
            }
            if removed + ov_removed > 0 {
                self.count
                    .fetch_sub(removed + ov_removed, Ordering::Release);
            }
        }
    }
}

impl Default for RetiredPools {
    fn default() -> Self {
        Self::new()
    }
}
