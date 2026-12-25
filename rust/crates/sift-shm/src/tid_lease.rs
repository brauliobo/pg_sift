//! Sharded `TidLeaseTable` with dynamic overflow chunks (`src/core/shm/lease.c` & `tid_dyn.c`).
//!
//! Tracks the lowest virtual block (`lo`) each active backend may still insert into
//! so VACUUM can safely compute `tid_lease_floor` without blocking writers.
//! When a shard's 32 inline slots are full, lazily allocates up to `32 × 64 = 2048`
//! dynamic overflow slots per shard (`262,144` cluster-wide) eliminating the `floor = 0` stall.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::sync::Mutex;

use crate::RelFileLocator;
use crate::lock::{LEVEL_NONE, LEVEL_UNLEASED, LockToken, ShmLock};

pub const SIFT_SHM_TID_LEASES: usize = 4096;
pub const SIFT_TID_SHARDS: usize = 128;
pub const SIFT_TID_PER_SHARD: usize = SIFT_SHM_TID_LEASES / SIFT_TID_SHARDS;
pub const SIFT_UNLEASED_CAP: usize = 1024;

pub const SIFT_TID_DYN_MAX_CHUNKS: usize = 32;
pub const SIFT_TID_DYN_CHUNK_SLOTS: usize = 64;

const TID_LEASE_CLAIMING: u32 = u32::MAX;
const TID_LEASE_IDLE: u32 = 1u32 << 30;

const _: () = assert!(SIFT_SHM_TID_LEASES == SIFT_TID_SHARDS * SIFT_TID_PER_SHARD);

#[inline]
const fn is_idle(owner: u32) -> bool {
    owner != TID_LEASE_CLAIMING && (owner & TID_LEASE_IDLE) != 0
}

#[repr(C, align(64))]
#[derive(Debug)]
struct TidLeaseSlot {
    owner: AtomicU32,
    spc_oid: AtomicU32,
    db_oid: AtomicU32,
    rel_number: AtomicU32,
    lo: AtomicU64,
    seq: AtomicU64,
}

impl TidLeaseSlot {
    fn new() -> Self {
        Self {
            owner: AtomicU32::new(0),
            spc_oid: AtomicU32::new(0),
            db_oid: AtomicU32::new(0),
            rel_number: AtomicU32::new(0),
            lo: AtomicU64::new(0),
            seq: AtomicU64::new(0),
        }
    }

    #[inline]
    fn reserve(&self, expected: u32) -> bool {
        self.owner.load(Ordering::Acquire) == expected
            && self
                .owner
                .compare_exchange(
                    expected,
                    TID_LEASE_CLAIMING,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
    }

    #[inline]
    fn publish(&self, procno: u32, loc: RelFileLocator) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.spc_oid.store(loc.spc_oid, Ordering::Relaxed);
        self.db_oid.store(loc.db_oid, Ordering::Relaxed);
        self.rel_number.store(loc.rel_number, Ordering::Relaxed);
        self.lo.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        self.owner.store(procno.wrapping_add(1), Ordering::Release);
        seq
    }

    #[inline]
    fn retire(&self) {
        fence(Ordering::Release);
        self.owner.store(0, Ordering::Release);
    }

    #[inline]
    fn load_locator(&self) -> RelFileLocator {
        RelFileLocator {
            spc_oid: self.spc_oid.load(Ordering::Relaxed),
            db_oid: self.db_oid.load(Ordering::Relaxed),
            rel_number: self.rel_number.load(Ordering::Relaxed),
        }
    }

    fn observe(&self, loc: RelFileLocator, floor: &mut u64) -> TidSlotObs {
        let seq = self.seq.load(Ordering::Acquire);
        let owner = self.owner.load(Ordering::Acquire);
        if owner == 0 {
            return TidSlotObs::Done;
        }
        let mine = self.load_locator() == loc;
        let lo = self.lo.load(Ordering::Acquire);
        fence(Ordering::Acquire);
        if owner == TID_LEASE_CLAIMING || self.seq.load(Ordering::Relaxed) != seq {
            return TidSlotObs::Retry;
        }
        if mine && is_idle(owner) {
            if self
                .owner
                .compare_exchange(
                    owner,
                    TID_LEASE_CLAIMING,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_err()
            {
                return TidSlotObs::Retry;
            }
            return TidSlotObs::IdleClaimed;
        }
        if mine && lo < *floor {
            *floor = lo;
        }
        TidSlotObs::Done
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum TidSlotObs {
    Done,
    Retry,
    IdleClaimed,
}

#[derive(Copy, Clone, Debug, Default)]
struct UnleasedEntry {
    locator: RelFileLocator,
    count: u32,
}

#[derive(Debug)]
struct UnleasedTable {
    used: usize,
    entries: Vec<UnleasedEntry>,
}

impl UnleasedTable {
    fn new() -> Self {
        Self {
            used: 0,
            entries: vec![UnleasedEntry::default(); SIFT_UNLEASED_CAP],
        }
    }

    #[inline]
    fn home(loc: RelFileLocator) -> usize {
        (loc.hash32() as usize) & (SIFT_UNLEASED_CAP - 1)
    }

    fn probe(&self, loc: RelFileLocator) -> (bool, usize) {
        let mask = SIFT_UNLEASED_CAP - 1;
        let mut p = Self::home(loc);
        for _ in 0..SIFT_UNLEASED_CAP {
            if self.entries[p].count == 0 {
                return (false, p);
            }
            if self.entries[p].locator == loc {
                return (true, p);
            }
            p = (p + 1) & mask;
        }
        (false, SIFT_UNLEASED_CAP)
    }

    fn delete_at(&mut self, mut empty: usize) {
        let mask = SIFT_UNLEASED_CAP - 1;
        let mut cur = (empty + 1) & mask;
        for _ in 0..mask {
            if self.entries[cur].count == 0 {
                break;
            }
            let home = Self::home(self.entries[cur].locator);
            if cur.wrapping_sub(home) & mask >= cur.wrapping_sub(empty) & mask {
                self.entries[empty] = self.entries[cur];
                self.entries[cur].count = 0;
                empty = cur;
            }
            cur = (cur + 1) & mask;
        }
        self.entries[empty] = UnleasedEntry::default();
    }
}

/// Handle returned by [`TidLeaseTable::acquire`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TidLeaseHandle {
    slot: usize,
    seq: u64,
    procno: u32,
}

impl TidLeaseHandle {
    #[inline]
    pub const fn is_dynamic(self) -> bool {
        self.slot >= SIFT_SHM_TID_LEASES
    }

    #[inline]
    pub const fn slot_index(self) -> usize {
        self.slot
    }

    #[inline]
    pub const fn seq(self) -> u64 {
        self.seq
    }
}

#[derive(Debug)]
struct DynShard {
    chunks: Mutex<Vec<Box<[TidLeaseSlot; SIFT_TID_DYN_CHUNK_SLOTS]>>>,
    nchunks: AtomicU32,
}

impl DynShard {
    fn new() -> Self {
        Self {
            chunks: Mutex::new(Vec::new()),
            nchunks: AtomicU32::new(0),
        }
    }
}

/// Sharded TID vblock lease table with dynamic overflow and exact unleased tracking.
#[derive(Debug)]
pub struct TidLeaseTable {
    inline: Vec<TidLeaseSlot>,
    overflow: Vec<AtomicU32>,
    home_shard: Vec<AtomicU32>,
    dyn_shards: Vec<DynShard>,
    dyn_enabled: AtomicU32,
    unleased: ShmLock<UnleasedTable, LEVEL_UNLEASED>,
    unleased_total: AtomicU32,
    unleased_overflow: AtomicU32,
}

impl TidLeaseTable {
    /// Construct a new `TidLeaseTable` with 128 shards × 32 inline slots + dynamic overflow.
    pub fn new() -> Self {
        let mut inline = Vec::with_capacity(SIFT_SHM_TID_LEASES);
        for _ in 0..SIFT_SHM_TID_LEASES {
            inline.push(TidLeaseSlot::new());
        }
        let mut overflow = Vec::with_capacity(SIFT_TID_SHARDS);
        let mut dyn_shards = Vec::with_capacity(SIFT_TID_SHARDS);
        for _ in 0..SIFT_TID_SHARDS {
            overflow.push(AtomicU32::new(0));
            dyn_shards.push(DynShard::new());
        }
        let mut home_shard = Vec::with_capacity(SIFT_SHM_TID_LEASES);
        for _ in 0..SIFT_SHM_TID_LEASES {
            home_shard.push(AtomicU32::new(0));
        }
        Self {
            inline,
            overflow,
            home_shard,
            dyn_shards,
            dyn_enabled: AtomicU32::new(1),
            unleased: ShmLock::new(UnleasedTable::new(), 0),
            unleased_total: AtomicU32::new(0),
            unleased_overflow: AtomicU32::new(0),
        }
    }

    /// Enable or disable dynamic overflow chunks (for testing cross-shard spill).
    pub fn set_dynamic_enabled(&self, enabled: bool) {
        self.dyn_enabled
            .store(u32::from(enabled), Ordering::Release);
    }

    #[inline]
    fn shard_of(loc: RelFileLocator) -> usize {
        (loc.hash32() as usize) & (SIFT_TID_SHARDS - 1)
    }

    #[inline]
    fn clear_overflow_tag(&self, slot: usize) {
        let old = self.home_shard[slot].swap(0, Ordering::AcqRel);
        if old > 0 {
            self.overflow[(old - 1) as usize].fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn claim_inline(
        &self,
        at: usize,
        expected: u32,
        procno: u32,
        loc: RelFileLocator,
        home_tag: u32,
    ) -> Option<TidLeaseHandle> {
        let l = &self.inline[at];
        if !l.reserve(expected) {
            return None;
        }
        self.clear_overflow_tag(at);
        if home_tag > 0 {
            self.home_shard[at].store(home_tag, Ordering::Release);
        }
        let seq = l.publish(procno, loc);
        Some(TidLeaseHandle {
            slot: at,
            seq,
            procno,
        })
    }

    fn encode_dyn_slot(shard: usize, chunk: usize, pos: usize) -> usize {
        SIFT_SHM_TID_LEASES
            + ((shard * SIFT_TID_DYN_MAX_CHUNKS + chunk) * SIFT_TID_DYN_CHUNK_SLOTS)
            + pos
    }

    fn decode_dyn_slot(slot: usize) -> Option<(usize, usize, usize)> {
        let rel = slot.checked_sub(SIFT_SHM_TID_LEASES)?;
        let pos = rel % SIFT_TID_DYN_CHUNK_SLOTS;
        let rem = rel / SIFT_TID_DYN_CHUNK_SLOTS;
        let chunk = rem % SIFT_TID_DYN_MAX_CHUNKS;
        let shard = rem / SIFT_TID_DYN_MAX_CHUNKS;
        if shard < SIFT_TID_SHARDS {
            Some((shard, chunk, pos))
        } else {
            None
        }
    }

    fn acquire_dyn(&self, sh: usize, procno: u32, loc: RelFileLocator) -> Option<TidLeaseHandle> {
        if self.dyn_enabled.load(Ordering::Acquire) == 0 {
            return None;
        }
        let ds = &self.dyn_shards[sh];
        let mut chunks = ds.chunks.lock().ok()?;
        let off = ((procno as usize) * 7) & (SIFT_TID_DYN_CHUNK_SLOTS - 1);

        // Probe existing chunks first.
        for (ci, chunk) in chunks.iter().enumerate() {
            for i in 0..SIFT_TID_DYN_CHUNK_SLOTS {
                let pos = (off + i) & (SIFT_TID_DYN_CHUNK_SLOTS - 1);
                let l = &chunk[pos];
                let owner = l.owner.load(Ordering::Acquire);
                if (owner == 0 || is_idle(owner)) && l.reserve(owner) {
                    let seq = l.publish(procno, loc);
                    return Some(TidLeaseHandle {
                        slot: Self::encode_dyn_slot(sh, ci, pos),
                        seq,
                        procno,
                    });
                }
            }
        }

        // Lazily allocate a new dynamic chunk up to SIFT_TID_DYN_MAX_CHUNKS.
        if chunks.len() >= SIFT_TID_DYN_MAX_CHUNKS {
            return None;
        }
        let ci = chunks.len();
        let boxed: Box<[TidLeaseSlot; SIFT_TID_DYN_CHUNK_SLOTS]> =
            Box::new(core::array::from_fn(|_| TidLeaseSlot::new()));
        let seq = if boxed[0].reserve(0) {
            boxed[0].publish(procno, loc)
        } else {
            return None;
        };
        chunks.push(boxed);
        ds.nchunks.store(chunks.len() as u32, Ordering::Release);
        Some(TidLeaseHandle {
            slot: Self::encode_dyn_slot(sh, ci, 0),
            seq,
            procno,
        })
    }

    /// Acquire a TID vblock lease slot for `(procno, loc)`.
    pub fn acquire(&self, procno: u32, loc: RelFileLocator) -> Option<TidLeaseHandle> {
        let sh = Self::shard_of(loc);
        let base = sh * SIFT_TID_PER_SHARD;
        let off = ((procno as usize) * 7) & (SIFT_TID_PER_SHARD - 1);

        for i in 0..SIFT_TID_PER_SHARD {
            let at = base + ((off + i) & (SIFT_TID_PER_SHARD - 1));
            let owner = self.inline[at].owner.load(Ordering::Acquire);
            if (owner == 0 || is_idle(owner))
                && let Some(h) = self.claim_inline(at, owner, procno, loc, 0)
            {
                return Some(h);
            }
        }

        if let Some(h) = self.acquire_dyn(sh, procno, loc) {
            return Some(h);
        }

        // Cross-shard inline spill fallback when dynamic overflow is disabled or full.
        self.overflow[sh].fetch_add(1, Ordering::AcqRel);
        for i in SIFT_TID_PER_SHARD..SIFT_SHM_TID_LEASES {
            let at = (base + off + i) & (SIFT_SHM_TID_LEASES - 1);
            let owner = self.inline[at].owner.load(Ordering::Acquire);
            let in_home = (at / SIFT_TID_PER_SHARD) == sh;
            if (owner == 0 || is_idle(owner))
                && let Some(h) = self.claim_inline(
                    at,
                    owner,
                    procno,
                    loc,
                    if in_home { 0 } else { (sh + 1) as u32 },
                )
            {
                if in_home {
                    self.overflow[sh].fetch_sub(1, Ordering::AcqRel);
                }
                return Some(h);
            }
        }
        self.overflow[sh].fetch_sub(1, Ordering::AcqRel);
        None
    }

    fn with_slot<R>(&self, slot: usize, f: impl FnOnce(&TidLeaseSlot) -> R) -> Option<R> {
        if slot < SIFT_SHM_TID_LEASES {
            return Some(f(&self.inline[slot]));
        }
        let (sh, ci, pos) = Self::decode_dyn_slot(slot)?;
        let chunks = self.dyn_shards[sh].chunks.lock().ok()?;
        let chunk = chunks.get(ci)?;
        Some(f(&chunk[pos]))
    }

    /// Update the lowest in-flight virtual block `lo` for this lease.
    pub fn set_lo(&self, handle: TidLeaseHandle, lo: u64) {
        let _ = self.with_slot(handle.slot, |l| l.lo.store(lo, Ordering::Release));
    }

    /// Mark the lease idle so another writer or floor scan can reclaim it if needed.
    pub fn mark_idle(&self, handle: TidLeaseHandle) {
        let _ = self.with_slot(handle.slot, |l| {
            l.owner.store(
                handle.procno.wrapping_add(1) | TID_LEASE_IDLE,
                Ordering::Release,
            );
        });
    }

    /// Re-activate an idle lease if it has not been reclaimed since.
    pub fn wake(&self, handle: TidLeaseHandle) -> bool {
        let idle = handle.procno.wrapping_add(1) | TID_LEASE_IDLE;
        self.with_slot(handle.slot, |l| {
            l.seq.load(Ordering::Acquire) == handle.seq
                && l.owner
                    .compare_exchange(
                        idle,
                        handle.procno.wrapping_add(1),
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    )
                    .is_ok()
        })
        .unwrap_or(false)
    }

    /// Release a previously acquired lease.
    pub fn release(&self, handle: TidLeaseHandle) {
        let active = handle.procno.wrapping_add(1);
        let idle = active | TID_LEASE_IDLE;
        let slot = handle.slot;
        let _ = self.with_slot(slot, |l| {
            if l.seq.load(Ordering::Acquire) != handle.seq {
                return;
            }
            if l.owner
                .compare_exchange(
                    active,
                    TID_LEASE_CLAIMING,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_err()
                && l.owner
                    .compare_exchange(
                        idle,
                        TID_LEASE_CLAIMING,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    )
                    .is_err()
            {
                return;
            }
            if slot < SIFT_SHM_TID_LEASES {
                self.clear_overflow_tag(slot);
            }
            l.retire();
        });
    }

    /// Adjust the exact unleased-writer count for `loc` (`delta > 0` enters, `delta < 0` leaves).
    pub fn unleased_delta(&self, loc: RelFileLocator, delta: i32, tok: &mut LockToken<LEVEL_NONE>) {
        if delta == 0 {
            return;
        }
        let (mut tbl, _tok_next) = self.unleased.write(tok);
        let (found, pos) = tbl.probe(loc);
        if delta > 0 {
            let add = delta as u32;
            if found || (pos < SIFT_UNLEASED_CAP && tbl.used < SIFT_UNLEASED_CAP - 1) {
                if !found {
                    tbl.used += 1;
                }
                tbl.entries[pos].locator = loc;
                tbl.entries[pos].count = tbl.entries[pos].count.saturating_add(add);
            } else {
                self.unleased_overflow.fetch_add(add, Ordering::AcqRel);
            }
            self.unleased_total.fetch_add(add, Ordering::AcqRel);
        } else {
            let sub = delta.unsigned_abs();
            if found {
                tbl.entries[pos].count = tbl.entries[pos].count.saturating_sub(sub);
                if tbl.entries[pos].count == 0 {
                    tbl.delete_at(pos);
                    tbl.used -= 1;
                }
            } else {
                crate::atomic_sub_sat_u32(&self.unleased_overflow, sub);
            }
            crate::atomic_sub_sat_u32(&self.unleased_total, sub);
        }
    }

    fn unleased_has_exact(&self, loc: RelFileLocator, tok: &LockToken<LEVEL_NONE>) -> bool {
        if self.unleased_total.load(Ordering::Acquire) == 0 {
            return false;
        }
        if self.unleased_overflow.load(Ordering::Acquire) > 0 {
            return true;
        }
        let (tbl, _tok_next) = self.unleased.read(tok);
        tbl.probe(loc).0
    }

    fn scan_inline_slot(&self, i: usize, loc: RelFileLocator, floor: &mut u64) {
        let l = &self.inline[i];
        loop {
            match l.observe(loc, floor) {
                TidSlotObs::Done => break,
                TidSlotObs::Retry => core::hint::spin_loop(),
                TidSlotObs::IdleClaimed => {
                    self.clear_overflow_tag(i);
                    l.retire();
                    break;
                }
            }
        }
    }

    /// Compute the lowest active virtual block floor for `loc`, starting from
    /// `next_vblock.min(vblock_cursor)`. Returns `0` if any unleased writer is active.
    pub fn floor(
        &self,
        loc: RelFileLocator,
        next_vblock: u64,
        vblock_cursor: u64,
        tok: &LockToken<LEVEL_NONE>,
    ) -> u64 {
        let mut floor = next_vblock.min(vblock_cursor);
        fence(Ordering::Acquire);
        if self.unleased_has_exact(loc, tok) {
            floor = 0;
        }
        let sh = Self::shard_of(loc);
        let home = sh * SIFT_TID_PER_SHARD;
        for i in home..(home + SIFT_TID_PER_SHARD) {
            self.scan_inline_slot(i, loc, &mut floor);
        }
        if self.overflow[sh].load(Ordering::Acquire) != 0 {
            for i in 0..SIFT_SHM_TID_LEASES {
                if (i / SIFT_TID_PER_SHARD) != sh
                    && self.home_shard[i].load(Ordering::Acquire) == (sh + 1) as u32
                {
                    self.scan_inline_slot(i, loc, &mut floor);
                }
            }
        }
        if self.dyn_shards[sh].nchunks.load(Ordering::Acquire) > 0
            && let Ok(chunks) = self.dyn_shards[sh].chunks.lock()
        {
            for chunk in chunks.iter() {
                for l in chunk.iter() {
                    loop {
                        match l.observe(loc, &mut floor) {
                            TidSlotObs::Done => break,
                            TidSlotObs::Retry => core::hint::spin_loop(),
                            TidSlotObs::IdleClaimed => {
                                l.retire();
                                break;
                            }
                        }
                    }
                }
            }
        }
        floor
    }

    /// Number of dynamic chunks currently allocated across all shards.
    pub fn dynamic_chunk_count(&self) -> u32 {
        self.dyn_shards
            .iter()
            .map(|s| s.nchunks.load(Ordering::Acquire))
            .sum()
    }
}

impl Default for TidLeaseTable {
    fn default() -> Self {
        Self::new()
    }
}
