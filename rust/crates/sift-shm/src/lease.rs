//! Type-safe [`MetaLeaseTable`] with compile-time lock-ordered eviction & draining.
//!
//! # Eliminating the `f3d10e71c0` Drain-vs-Retire Race by Construction
//! In C (`src/core/shm/lease.c`), `sift_lease_page_drain()` originally popped pages
//! without acquiring `claim[shard].lock`, racing with `slot_take()`/`retire_pool()`
//! which cleared `pool.word` before publishing those blocks into `retired`.
//!
//! Here:
//! - Every claim shard owns a `ShmLock<ShardEpochMarker, LEVEL_CLAIM_SHARD>`.
//! - Both `retire_pool_into` and `pop_all_for_locator` are private methods whose
//!   type signatures REQUIRE `&LeaseClaimShardGuard<'_>`.
//! - Lock acquisition follows the strict compile-time order:
//!   `LEVEL_CLAIM_SHARD (10) < LEVEL_LEASE_SLOT (20) < LEVEL_RETIRED (30)`.

use core::fmt;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use crate::lock::{
    LEVEL_CLAIM_SHARD, LEVEL_LEASE_SLOT, LEVEL_NONE, LockToken, ShmLock, ShmWriteGuard,
};
use crate::retired::RetiredPools;
use crate::{BlockNumber, Oid, RelFileLocator};

pub const LEASE_SLOTS: usize = 4096;
pub const LEASE_SCALE_CAP: u32 = 32_768;
pub const LEASE_PROBES: usize = 32;
pub const LEASE_GEN_CHUNK: u64 = 1024;
pub const LEASE_VBLOCK_CHUNK: u64 = 4096;
pub const LEASE_PAGES: usize = 32;
pub const LEASE_CLAIM_SHARDS: usize = 64;

const LEASE_EVICTING: u32 = u32::MAX;

/// Scalable metadata lease slot count (power of two `>= LEASE_SLOTS`, capped at `LEASE_SCALE_CAP`).
pub const fn lease_slot_count(max_backends: u32) -> u32 {
    if max_backends <= 256 {
        return LEASE_SLOTS as u32;
    }
    let scaled = max_backends.saturating_mul(16);
    let capped = if scaled > LEASE_SCALE_CAP {
        LEASE_SCALE_CAP
    } else {
        scaled
    };
    capped.next_power_of_two()
}

/// Which monotonic counter chunk is leased from Block 0.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LeaseKind {
    Gen,
    VBlock,
}

#[inline]
const fn pool_mask(word: u64) -> u32 {
    word as u32
}

#[inline]
const fn pool_claim(word: u64) -> u16 {
    (word >> 48) as u16
}

#[inline]
const fn pool_fills(word: u64) -> u16 {
    (word >> 32) as u16
}

#[inline]
const fn pool_fills_next(word: u64) -> u16 {
    let f = pool_fills(word);
    if f == u16::MAX { 1 } else { f + 1 }
}

#[inline]
const fn pool_word(claim: u16, fills: u16, mask: u32) -> u64 {
    ((claim as u64) << 48) | ((fills as u64) << 32) | (mask as u64)
}

#[inline]
const fn seq_claim(seq: u64) -> u16 {
    (seq >> 1) as u16
}

/// Marker payload owned by each claim shard lock (`LEVEL_CLAIM_SHARD`).
#[derive(Copy, Clone, Debug, Default)]
pub struct ShardEpochMarker {
    pub evictions: u64,
    pub drains: u64,
}

/// Exclusive proof that the caller holds a claim shard's lock (`LEVEL_CLAIM_SHARD`).
pub type LeaseClaimShardGuard<'a> = ShmWriteGuard<'a, ShardEpochMarker, LEVEL_CLAIM_SHARD>;

/// One of 64 cache-line-aligned claim shards.
#[repr(C, align(64))]
#[derive(Debug)]
pub struct LeaseClaimShard {
    claim_gate: ShmLock<ShardEpochMarker, LEVEL_CLAIM_SHARD>,
}

impl LeaseClaimShard {
    const fn new(tranche: u32) -> Self {
        Self {
            claim_gate: ShmLock::new(
                ShardEpochMarker {
                    evictions: 0,
                    drains: 0,
                },
                tranche,
            ),
        }
    }
}

/// Inner state of a [`LeaseSlot`] serialized by `LEVEL_LEASE_SLOT`.
#[derive(Copy, Clone, Debug, Default)]
pub struct SlotLockState {
    pub last_grow_ts: u64,
}

/// Lock-free page pool embedded inside each [`LeaseSlot`].
#[repr(C, align(64))]
#[derive(Debug)]
struct MetaPagePool {
    word: AtomicU64,
    filling: AtomicU32,
    pages: [AtomicU32; LEASE_PAGES],
}

impl MetaPagePool {
    fn new() -> Self {
        Self {
            word: AtomicU64::new(0),
            filling: AtomicU32::new(0),
            pages: core::array::from_fn(|_| AtomicU32::new(0)),
        }
    }
}

/// Metadata lease slot for one relation file.
#[repr(C, align(64))]
#[derive(Debug)]
pub struct LeaseSlot {
    /// Even = published for `(spc, db, rel_number)` when `live != 0`; odd = claiming/resetting.
    seq: AtomicU64,
    spc_oid: AtomicU32,
    db_oid: AtomicU32,
    rel_number: AtomicU32,
    live: AtomicU32,
    lock: ShmLock<SlotLockState, LEVEL_LEASE_SLOT>,
    gen_cur: AtomicU64,
    gen_end: AtomicU64,
    vb_cur: AtomicU64,
    vb_end: AtomicU64,
    pool: MetaPagePool,
    tick: AtomicU64,
}

impl LeaseSlot {
    fn new(tranche: u32) -> Self {
        Self {
            seq: AtomicU64::new(0),
            spc_oid: AtomicU32::new(0),
            db_oid: AtomicU32::new(0),
            rel_number: AtomicU32::new(0),
            live: AtomicU32::new(0),
            lock: ShmLock::new(SlotLockState::default(), tranche),
            gen_cur: AtomicU64::new(0),
            gen_end: AtomicU64::new(0),
            vb_cur: AtomicU64::new(0),
            vb_end: AtomicU64::new(0),
            pool: MetaPagePool::new(),
            tick: AtomicU64::new(0),
        }
    }

    #[inline]
    fn load_locator_relaxed(&self) -> RelFileLocator {
        RelFileLocator {
            spc_oid: self.spc_oid.load(Ordering::Relaxed),
            db_oid: self.db_oid.load(Ordering::Relaxed),
            rel_number: self.rel_number.load(Ordering::Relaxed),
        }
    }

    #[inline]
    fn store_locator_relaxed(&self, loc: RelFileLocator) {
        self.spc_oid.store(loc.spc_oid, Ordering::Relaxed);
        self.db_oid.store(loc.db_oid, Ordering::Relaxed);
        self.rel_number.store(loc.rel_number, Ordering::Relaxed);
    }

    #[inline]
    fn reset_under_lock(
        &self,
        _slot_guard: &mut ShmWriteGuard<'_, SlotLockState, LEVEL_LEASE_SLOT>,
        loc: RelFileLocator,
        odd_seq: u64,
        now_us: u64,
        live: bool,
    ) {
        self.store_locator_relaxed(loc);
        self.live.store(u32::from(live), Ordering::Relaxed);
        self.tick.store(now_us, Ordering::Relaxed);
        self.gen_cur.store(0, Ordering::Relaxed);
        self.gen_end.store(0, Ordering::Relaxed);
        self.vb_cur.store(0, Ordering::Relaxed);
        self.vb_end.store(0, Ordering::Relaxed);
        self.pool.filling.store(0, Ordering::Relaxed);
        self.pool.word.store(
            pool_word(seq_claim(odd_seq.wrapping_add(1)), 0, 0),
            Ordering::Relaxed,
        );
    }

    /// Retire all unused pages in this slot's pool into `retired`.
    ///
    /// **Compile-time safety:** requires BOTH `&mut LeaseClaimShardGuard` (proving the
    /// shard claim lock is held) AND `&mut ShmWriteGuard<SlotLockState, LEVEL_LEASE_SLOT>`
    /// plus `&mut LockToken<LEVEL_LEASE_SLOT>` (which statically permits `LEVEL_RETIRED = 30`).
    fn retire_pool_into(
        &self,
        retired: &RetiredPools,
        _shard_guard: &mut LeaseClaimShardGuard<'_>,
        _slot_guard: &mut ShmWriteGuard<'_, SlotLockState, LEVEL_LEASE_SLOT>,
        tok: &mut LockToken<LEVEL_LEASE_SLOT>,
    ) -> (Option<RelFileLocator>, usize) {
        let cur_word = self.pool.word.load(Ordering::Acquire);
        if pool_fills(cur_word) == 0 {
            return (None, 0);
        }
        let cleared = pool_word(pool_claim(cur_word), pool_fills(cur_word), 0);
        let old = self.pool.word.swap(cleared, Ordering::AcqRel);
        let mut pages = [0u32; LEASE_PAGES];
        let mut n = 0usize;
        let mut mask = pool_mask(old);
        while mask != 0 && n < LEASE_PAGES {
            let idx = mask.trailing_zeros() as usize;
            pages[n] = self.pool.pages[idx].load(Ordering::Acquire);
            n += 1;
            mask &= mask - 1;
        }
        let loc = self.load_locator_relaxed();
        let discarded = retired.put(loc, &pages[..n], tok);
        (discarded, n)
    }
}

/// Token proving this caller currently holds the `filling` right on one lease slot.
///
/// Dropping a `PageFillTicket` without calling [`MetaLeaseTable::page_fill`] safely
/// clears the `filling` flag so the pool is never stuck (mirroring `fill_exit`).
pub struct PageFillTicket<'a> {
    table: &'a MetaLeaseTable,
    slot_idx: usize,
    seq: u64,
    lost: bool,
    completed: bool,
}

impl PageFillTicket<'_> {
    /// True when the pool had never been filled since this slot was claimed.
    #[inline]
    pub const fn lost(&self) -> bool {
        self.lost
    }

    /// Mark an empty pool as recovered after an orphan sweep.
    pub fn mark_recovered(&self) {
        let s = &self.table.slots[self.slot_idx];
        let w = s.pool.word.load(Ordering::Acquire);
        if pool_mask(w) == 0 && pool_fills(w) == 0 {
            s.pool
                .word
                .store(pool_word(pool_claim(w), 1, 0), Ordering::Release);
        }
    }
}

impl Drop for PageFillTicket<'_> {
    fn drop(&mut self) {
        if !self.completed {
            let s = &self.table.slots[self.slot_idx];
            let flag = (u32::from(seq_claim(self.seq)) << 1) | 1;
            let _ = s
                .pool
                .filling
                .compare_exchange(flag, 0, Ordering::AcqRel, Ordering::Relaxed);
        }
    }
}

impl fmt::Debug for PageFillTicket<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PageFillTicket")
            .field("slot_idx", &self.slot_idx)
            .field("seq", &self.seq)
            .field("lost", &self.lost)
            .finish()
    }
}

/// 64-shard metadata & page-pool lease table.
#[derive(Debug)]
pub struct MetaLeaseTable {
    nslots: usize,
    claims: Vec<LeaseClaimShard>,
    slots: Vec<LeaseSlot>,
    retired: RetiredPools,
}

impl MetaLeaseTable {
    /// Construct a lease table with the default `LEASE_SLOTS` (4096) slots.
    pub fn new() -> Self {
        Self::with_slots(LEASE_SLOTS)
    }

    /// Construct a lease table with `nslots` slots (rounded up to a power of two,
    /// minimum `LEASE_CLAIM_SHARDS = 64` so each shard owns at least one slot).
    pub fn with_slots(nslots: usize) -> Self {
        let count = nslots.max(LEASE_CLAIM_SHARDS).next_power_of_two();
        let mut claims = Vec::with_capacity(LEASE_CLAIM_SHARDS);
        for i in 0..LEASE_CLAIM_SHARDS {
            claims.push(LeaseClaimShard::new(i as u32));
        }
        let mut slots = Vec::with_capacity(count);
        for i in 0..count {
            slots.push(LeaseSlot::new(i as u32));
        }
        Self {
            nslots: count,
            claims,
            slots,
            retired: RetiredPools::new(),
        }
    }

    #[inline]
    pub const fn nslots(&self) -> usize {
        self.nslots
    }

    #[inline]
    pub fn retired(&self) -> &RetiredPools {
        &self.retired
    }

    #[inline]
    fn claim_shard_idx(loc: RelFileLocator) -> usize {
        (loc.hash32() as usize) & (LEASE_CLAIM_SHARDS - 1)
    }

    #[inline]
    fn probe_slot_idx(&self, loc: RelFileLocator, p: usize) -> usize {
        let h = loc.hash32() as usize;
        let sh = h & (LEASE_CLAIM_SHARDS - 1);
        let per_shard = self.nslots / LEASE_CLAIM_SHARDS;
        let off = ((h >> 6) + p) & (per_shard - 1);
        sh * per_shard + off
    }

    #[inline]
    fn probes_for_shard(&self) -> usize {
        LEASE_PROBES.min(self.nslots / LEASE_CLAIM_SHARDS)
    }

    /// Lock-free lookup of a relation's slot and its observed even sequence number.
    fn slot_find(&self, loc: RelFileLocator) -> Option<(usize, u64)> {
        let probes = self.probes_for_shard();
        for p in 0..probes {
            let idx = self.probe_slot_idx(loc, p);
            let s = &self.slots[idx];
            let q = s.seq.load(Ordering::Acquire);
            if (q & 1) != 0 {
                continue;
            }
            let mine = s.live.load(Ordering::Relaxed) != 0 && s.load_locator_relaxed() == loc;
            fence(Ordering::Acquire);
            if mine && s.seq.load(Ordering::Relaxed) == q {
                return Some((idx, q));
            }
        }
        None
    }

    /// Claim or evict a victim slot within the locked claim shard.
    ///
    /// Requires `&mut LeaseClaimShardGuard` and `&mut LockToken<LEVEL_CLAIM_SHARD>`.
    fn slot_take(
        &self,
        loc: RelFileLocator,
        now_us: u64,
        shard_guard: &mut LeaseClaimShardGuard<'_>,
        tok1: &mut LockToken<LEVEL_CLAIM_SHARD>,
    ) -> Option<(usize, u64, Option<RelFileLocator>)> {
        let probes = self.probes_for_shard();
        let mut best_idx: Option<usize> = None;
        let mut oldest = u64::MAX;

        // First select victim candidate, checking lock & filling flag without blocking.
        for p in 0..probes {
            let idx = self.probe_slot_idx(loc, p);
            let s = &self.slots[idx];
            let live = s.live.load(Ordering::Relaxed) != 0;
            let tick = if live {
                s.tick.load(Ordering::Relaxed)
            } else {
                0
            };
            if tick >= oldest {
                continue;
            }
            let Some((mut slot_guard, mut tok2)) = s.lock.try_write(tok1) else {
                continue;
            };
            if s.pool
                .filling
                .compare_exchange(0, LEASE_EVICTING, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                drop(slot_guard);
                continue;
            }
            if !live {
                // Immediately claim unused slot!
                let q = s.seq.load(Ordering::Acquire);
                let (discarded, _) =
                    s.retire_pool_into(&self.retired, shard_guard, &mut slot_guard, &mut tok2);
                s.seq.store(q.wrapping_add(1), Ordering::SeqCst);
                s.reset_under_lock(&mut slot_guard, loc, q.wrapping_add(1), now_us, true);
                s.seq.store(q.wrapping_add(2), Ordering::Release);
                return Some((idx, q.wrapping_add(2), discarded));
            }
            // Release reservation and record candidate; we re-lock the chosen victim below.
            s.pool.filling.store(0, Ordering::Release);
            drop(slot_guard);
            best_idx = Some(idx);
            oldest = tick;
        }

        // Acquire the chosen oldest victim under `LEVEL_LEASE_SLOT`.
        let idx = best_idx?;
        let s = &self.slots[idx];
        let (mut slot_guard, mut tok2) = s.lock.write(tok1);
        if s.pool
            .filling
            .compare_exchange(0, LEASE_EVICTING, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return None;
        }
        let q = s.seq.load(Ordering::Acquire);
        let (discarded, _) =
            s.retire_pool_into(&self.retired, shard_guard, &mut slot_guard, &mut tok2);
        s.seq.store(q.wrapping_add(1), Ordering::SeqCst);
        s.reset_under_lock(&mut slot_guard, loc, q.wrapping_add(1), now_us, true);
        s.seq.store(q.wrapping_add(2), Ordering::Release);
        shard_guard.evictions = shard_guard.evictions.wrapping_add(1);
        Some((idx, q.wrapping_add(2), discarded))
    }

    /// Find or claim a slot for `loc`.
    fn slot_get(
        &self,
        loc: RelFileLocator,
        now_us: u64,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> Option<(usize, u64, Option<RelFileLocator>)> {
        if let Some((idx, seq)) = self.slot_find(loc) {
            return Some((idx, seq, None));
        }
        let shard = &self.claims[Self::claim_shard_idx(loc)];
        let (mut shard_guard, mut tok1) = shard.claim_gate.write(tok);
        if let Some((idx, seq)) = self.slot_find(loc) {
            return Some((idx, seq, None));
        }
        self.slot_take(loc, now_us, &mut shard_guard, &mut tok1)
    }

    /// Explicitly evict `loc`'s slot (if present) and atomically publish its unused pages
    /// into [`RetiredPools`] while holding `LEVEL_CLAIM_SHARD -> LEVEL_LEASE_SLOT -> LEVEL_RETIRED`.
    ///
    /// Returns `Some((retired_pages_count, discarded_locator))` if `loc` was found and evicted.
    pub fn evict_and_retire(
        &self,
        loc: RelFileLocator,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> Option<(usize, Option<RelFileLocator>)> {
        let shard = &self.claims[Self::claim_shard_idx(loc)];
        let (mut shard_guard, mut tok1) = shard.claim_gate.write(tok);
        let (idx, seq) = self.slot_find(loc)?;
        let s = &self.slots[idx];
        let (mut slot_guard, mut tok2) = s.lock.write(&mut tok1);
        if s.seq.load(Ordering::Acquire) != seq {
            return None;
        }
        if s.pool
            .filling
            .compare_exchange(0, LEASE_EVICTING, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return None;
        }
        let (discarded, retired_n) =
            s.retire_pool_into(&self.retired, &mut shard_guard, &mut slot_guard, &mut tok2);
        s.seq.store(seq.wrapping_add(1), Ordering::SeqCst);
        s.reset_under_lock(&mut slot_guard, loc, seq.wrapping_add(1), 0, false);
        s.seq.store(seq.wrapping_add(2), Ordering::Release);
        shard_guard.evictions = shard_guard.evictions.wrapping_add(1);
        Some((retired_n, discarded))
    }

    /// Private helper that pops all pages from `loc`'s pool; **requires** `&LeaseClaimShardGuard`
    /// by type signature so no caller can drain without holding the shard claim lock!
    fn pop_all_for_locator(
        &self,
        loc: RelFileLocator,
        out: &mut [BlockNumber; LEASE_PAGES],
        _shard_guard: &LeaseClaimShardGuard<'_>,
    ) -> usize {
        let mut n = 0;
        while n < LEASE_PAGES {
            let mut blk = 0;
            if !self.page_take(loc, core::slice::from_mut(&mut blk)) {
                break;
            }
            out[n] = blk;
            n += 1;
        }
        n
    }

    /// Drain all leased pages of `loc` before an orphan sweep.
    ///
    /// Serialized with `slot_take()`/`evict_and_retire()` via `claim_gate.write(tok)`,
    /// making the `f3d10e71c0` race unrepresentable at compile time.
    pub fn drain_leased_pages(
        &self,
        loc: RelFileLocator,
        out: &mut [BlockNumber; LEASE_PAGES],
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> usize {
        let shard = &self.claims[Self::claim_shard_idx(loc)];
        let (mut shard_guard, _tok1) = shard.claim_gate.write(tok);
        let n = self.pop_all_for_locator(loc, out, &shard_guard);
        shard_guard.drains = shard_guard.drains.wrapping_add(1);
        n
    }

    /// Drain one batch of retired pages for `loc` from [`RetiredPools`].
    pub fn drain_retired_pages(
        &self,
        loc: RelFileLocator,
        out: &mut [BlockNumber; LEASE_PAGES],
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> Option<usize> {
        self.retired.take(loc, out, tok)
    }

    /// Lock-free CAS pop of `blks.len()` pages from `loc`'s metadata page pool.
    /// Returns `true` if all requested pages were popped, `false` otherwise.
    pub fn page_take(&self, loc: RelFileLocator, blks: &mut [BlockNumber]) -> bool {
        let n = blks.len();
        if n == 0 {
            return true;
        }
        if n > LEASE_PAGES {
            return false;
        }
        let Some((idx, seq)) = self.slot_find(loc) else {
            return false;
        };
        let s = &self.slots[idx];
        let mut w = s.pool.word.load(Ordering::Acquire);
        loop {
            let mask = pool_mask(w);
            if (mask.count_ones() as usize) < n || pool_claim(w) != seq_claim(seq) {
                return false;
            }
            fence(Ordering::Acquire);
            let mut left = mask;
            for dst in blks.iter_mut() {
                let bit = left.trailing_zeros() as usize;
                *dst = s.pool.pages[bit].load(Ordering::Relaxed);
                left &= left - 1;
            }
            let next_w = (w & !u64::from(u32::MAX)) | u64::from(left);
            match s
                .pool
                .word
                .compare_exchange_weak(w, next_w, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(actual) => w = actual,
            }
        }
    }

    /// Pop a single page from `loc`'s metadata page pool.
    #[inline]
    pub fn page_pop(&self, loc: RelFileLocator) -> Option<BlockNumber> {
        let mut blk = 0;
        if self.page_take(loc, core::slice::from_mut(&mut blk)) {
            Some(blk)
        } else {
            None
        }
    }

    /// Claim the right to refill an empty page pool for `loc`.
    pub fn page_room(
        &self,
        loc: RelFileLocator,
        now_us: u64,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> Option<PageFillTicket<'_>> {
        let (idx, seq, _) = self.slot_get(loc, now_us, tok)?;
        let s = &self.slots[idx];
        let flag = (u32::from(seq_claim(seq)) << 1) | 1;
        if pool_mask(s.pool.word.load(Ordering::Acquire)) != 0 {
            return None;
        }
        if s.pool
            .filling
            .compare_exchange(0, flag, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return None;
        }
        let w = s.pool.word.load(Ordering::Acquire);
        if pool_mask(w) != 0 || s.seq.load(Ordering::Acquire) != seq {
            let _ = s
                .pool
                .filling
                .compare_exchange(flag, 0, Ordering::AcqRel, Ordering::Relaxed);
            return None;
        }
        Some(PageFillTicket {
            table: self,
            slot_idx: idx,
            seq,
            lost: pool_fills(w) == 0,
            completed: false,
        })
    }

    /// Publish up to `blks.len()` newly allocated metadata pages into the pool and release
    /// the fill ticket. Returns the number of pages stored in the pool.
    pub fn page_fill(
        &self,
        mut ticket: PageFillTicket<'_>,
        blks: &[BlockNumber],
        now_us: u64,
        tok: &mut LockToken<LEVEL_NONE>,
    ) -> usize {
        ticket.completed = true;
        let s = &self.slots[ticket.slot_idx];
        let flag = (u32::from(seq_claim(ticket.seq)) << 1) | 1;
        let mut kept = 0usize;

        let (_slot_guard, _tok2) = s.lock.write(tok);
        if !blks.is_empty() && s.seq.load(Ordering::Acquire) == ticket.seq {
            let mut w = s.pool.word.load(Ordering::Acquire);
            let mut free = !pool_mask(w);
            let mut fresh: u32 = 0;
            while kept < blks.len() && free != 0 {
                let bit = free.trailing_zeros() as usize;
                s.pool.pages[bit].store(blks[kept], Ordering::Release);
                kept += 1;
                fresh |= 1u32 << bit;
                free &= free - 1;
            }
            if fresh != 0 {
                loop {
                    let next_w = pool_word(pool_claim(w), pool_fills_next(w), pool_mask(w) | fresh);
                    match s.pool.word.compare_exchange_weak(
                        w,
                        next_w,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => break,
                        Err(actual) => w = actual,
                    }
                }
            }
            s.tick.store(now_us, Ordering::Relaxed);
        }
        let _ = s
            .pool
            .filling
            .compare_exchange(flag, 0, Ordering::AcqRel, Ordering::Relaxed);
        kept
    }

    /// Take a run of `n` (or at least `min`) monotonic numbers of `kind` for `loc`,
    /// invoking `grow(want) -> (first, got)` when the leased chunk is exhausted.
    pub fn take_numbers<F>(
        &self,
        kind: LeaseKind,
        loc: RelFileLocator,
        n: u64,
        min: u64,
        now_us: u64,
        tok: &mut LockToken<LEVEL_NONE>,
        mut grow: F,
    ) -> (u64, u64)
    where
        F: FnMut(u64) -> (u64, u64),
    {
        let chunk = match kind {
            LeaseKind::Gen => LEASE_GEN_CHUNK,
            LeaseKind::VBlock => LEASE_VBLOCK_CHUNK,
        };
        for _ in 0..1024 {
            let Some((idx, seq, _)) = self.slot_get(loc, now_us, tok) else {
                return grow(n);
            };
            let s = &self.slots[idx];
            let (cur, end) = match kind {
                LeaseKind::Gen => (&s.gen_cur, &s.gen_end),
                LeaseKind::VBlock => (&s.vb_cur, &s.vb_end),
            };
            if let Some((first, got)) = Self::chunk_take(cur, end, n, min)
                && s.seq.load(Ordering::Acquire) == seq
            {
                return (first, got);
            }
            // Grow under slot lock (`LEVEL_LEASE_SLOT`).
            let (_slot_guard, _tok2) = s.lock.write(tok);
            if s.seq.load(Ordering::Acquire) != seq {
                continue;
            }
            let e = end.load(Ordering::Acquire);
            let c = cur.load(Ordering::Acquire).min(e);
            if e - c >= min {
                continue;
            }
            let (first, got) = grow(chunk.max(n));
            debug_assert!(got > 0);
            if got < min {
                cur.store(first + got, Ordering::Relaxed);
                end.store(first + got, Ordering::Release);
                s.tick.store(now_us, Ordering::Relaxed);
                return (first, got);
            }
            cur.store(first, Ordering::Relaxed);
            end.store(first + got, Ordering::Release);
            s.tick.store(now_us, Ordering::Relaxed);
        }
        grow(n)
    }

    /// Non-growing fast-path attempt to take exactly `n` numbers from an existing chunk.
    pub fn take_try(&self, kind: LeaseKind, loc: RelFileLocator, n: u64) -> Option<u64> {
        let (idx, seq) = self.slot_find(loc)?;
        let s = &self.slots[idx];
        let (cur, end) = match kind {
            LeaseKind::Gen => (&s.gen_cur, &s.gen_end),
            LeaseKind::VBlock => (&s.vb_cur, &s.vb_end),
        };
        let (first, _) = Self::chunk_take(cur, end, n, n)?;
        if s.seq.load(Ordering::Acquire) == seq {
            Some(first)
        } else {
            None
        }
    }

    /// Current cursor of `kind` for `loc`, or `u64::MAX` if no chunk is active.
    pub fn cursor(&self, kind: LeaseKind, loc: RelFileLocator) -> u64 {
        let Some((idx, seq)) = self.slot_find(loc) else {
            return u64::MAX;
        };
        let s = &self.slots[idx];
        let (cur, end) = match kind {
            LeaseKind::Gen => (&s.gen_cur, &s.gen_end),
            LeaseKind::VBlock => (&s.vb_cur, &s.vb_end),
        };
        let e = end.load(Ordering::Acquire);
        let c = if e == 0 {
            u64::MAX
        } else {
            cur.load(Ordering::Acquire)
        };
        fence(Ordering::Acquire);
        if s.seq.load(Ordering::Relaxed) == seq {
            c
        } else {
            u64::MAX
        }
    }

    fn chunk_take(cur: &AtomicU64, end: &AtomicU64, n: u64, min: u64) -> Option<(u64, u64)> {
        loop {
            let e = end.load(Ordering::Acquire);
            let c = cur.load(Ordering::Acquire);
            if c >= e || e - c < min {
                return None;
            }
            let k = n.min(e - c);
            if cur
                .compare_exchange_weak(c, c + k, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Some((c, k));
            }
        }
    }

    fn slot_forget(&self, idx: usize, seq: u64, tok: &mut LockToken<LEVEL_NONE>) {
        let s = &self.slots[idx];
        let (mut slot_guard, _tok2) = s.lock.write(tok);
        if s.seq.load(Ordering::Acquire) == seq {
            let loc = s.load_locator_relaxed();
            s.seq.store(seq.wrapping_add(1), Ordering::SeqCst);
            s.reset_under_lock(&mut slot_guard, loc, seq.wrapping_add(1), 0, false);
            s.seq.store(seq.wrapping_add(2), Ordering::Release);
        }
    }

    /// Invalidate a dropped/truncated/rewritten relation's lease slot and retired pools.
    pub fn invalidate(&self, loc: RelFileLocator, tok: &mut LockToken<LEVEL_NONE>) {
        let found = {
            let shard = &self.claims[Self::claim_shard_idx(loc)];
            let (_shard_guard, _tok1) = shard.claim_gate.write(tok);
            self.slot_find(loc)
        };
        if let Some((idx, seq)) = found {
            self.slot_forget(idx, seq, tok);
        }
        self.retired.forget(loc, tok);
    }

    /// Invalidate every lease slot and retired pool belonging to database `db`.
    pub fn invalidate_db(&self, db: Oid, tok: &mut LockToken<LEVEL_NONE>) {
        for idx in 0..self.nslots {
            let s = &self.slots[idx];
            let seq = s.seq.load(Ordering::Acquire);
            let ours = (seq & 1) == 0
                && s.live.load(Ordering::Relaxed) != 0
                && s.load_locator_relaxed().db_oid == db;
            fence(Ordering::Acquire);
            if ours && s.seq.load(Ordering::Relaxed) == seq {
                self.slot_forget(idx, seq, tok);
            }
        }
        self.retired.forget_db(db, tok);
    }
}

impl Default for MetaLeaseTable {
    fn default() -> Self {
        Self::new()
    }
}
