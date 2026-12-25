//! Visibility Map bitmaps, WAL record codec, metadata fractions, and atomic
//! writer leases (`src/table/f2/vm/{vm,meta,clear,lease}.c`).

use sift_abi::bytes::put_u32_at;
use sift_abi::bytes::u32_at;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_f2_l0::INVALID_XID;
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

/// Bit 0 of a 2-bit vblock VM slot: all tuples on this vblock are visible to all snapshots.
pub const SIFT_VM_ALL_VISIBLE: u8 = 1 << 0;
/// Bit 1 of a 2-bit vblock VM slot: all tuples on this vblock are frozen.
pub const SIFT_VM_ALL_FROZEN: u8 = 1 << 1;
/// Even-bit mask selecting all-visible bits across a 64-bit VM word (`SIFT_VM_EVEN_BITS`).
pub const SIFT_VM_EVEN_BITS: u64 = 0x5555_5555_5555_5555;
/// Magic word for serialized `VmWalRecord` payloads (`"SVMW"`).
pub const SIFT_VM_WAL_MAGIC: u32 = 0x5356_4D57;

/// Inclusive virtual-block range (`SiftVmClearRange`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct VmClearRange {
    pub lo: u32,
    pub hi: u32,
}

impl VmClearRange {
    #[inline]
    pub const fn new(lo: u32, hi: u32) -> Self {
        Self { lo, hi }
    }

    #[inline]
    pub const fn contains(self, vblock: u32) -> bool {
        vblock >= self.lo && vblock <= self.hi
    }
}

/// 2-bit-per-vblock Visibility Map (`SIFT_VM_ALL_VISIBLE` / `SIFT_VM_ALL_FROZEN`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VmBitmap {
    /// 32 vblocks per `u64` word (2 bits per vblock).
    words: Vec<u64>,
    pub all_visible_count: u64,
    pub all_frozen_count: u64,
}

impl VmBitmap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the 2-bit VM flags for `vblock`.
    #[inline]
    pub fn get(&self, vblock: u32) -> u8 {
        let word = (vblock / 32) as usize;
        let shift = (vblock % 32) * 2;
        self.words
            .get(word)
            .map_or(0, |&w| ((w >> shift) & 0x3) as u8)
    }

    #[inline]
    pub fn is_all_visible(&self, vblock: u32) -> bool {
        (self.get(vblock) & SIFT_VM_ALL_VISIBLE) != 0
    }

    #[inline]
    pub fn is_all_frozen(&self, vblock: u32) -> bool {
        (self.get(vblock) & SIFT_VM_ALL_FROZEN) != 0
    }

    /// Sets `bits` (`ALL_VISIBLE` / `ALL_FROZEN`) on `vblock`, enforcing that
    /// `ALL_FROZEN` always implies `ALL_VISIBLE`.
    pub fn set(&mut self, vblock: u32, mut bits: u8) -> bool {
        if (bits & SIFT_VM_ALL_FROZEN) != 0 {
            bits |= SIFT_VM_ALL_VISIBLE;
        }
        bits &= 0x3;
        let word = (vblock / 32) as usize;
        let shift = (vblock % 32) * 2;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let old = ((self.words[word] >> shift) & 0x3) as u8;
        let new = old | bits;
        if new == old {
            return false;
        }
        self.words[word] |= u64::from(new) << shift;
        if (old & SIFT_VM_ALL_VISIBLE) == 0 && (new & SIFT_VM_ALL_VISIBLE) != 0 {
            self.all_visible_count += 1;
        }
        if (old & SIFT_VM_ALL_FROZEN) == 0 && (new & SIFT_VM_ALL_FROZEN) != 0 {
            self.all_frozen_count += 1;
        }
        true
    }

    /// Clears both `ALL_VISIBLE` and `ALL_FROZEN` on `vblock` (`sift_tbl_vm_clear`).
    /// Must be called before a delete or update is staged on `vblock`.
    pub fn clear(&mut self, vblock: u32) -> bool {
        let word = (vblock / 32) as usize;
        let shift = (vblock % 32) * 2;
        let Some(slot) = self.words.get_mut(word) else {
            return false;
        };
        let old = ((*slot >> shift) & 0x3) as u8;
        if old == 0 {
            return false;
        }
        *slot &= !(3u64 << shift);
        if (old & SIFT_VM_ALL_VISIBLE) != 0 {
            self.all_visible_count = self.all_visible_count.saturating_sub(1);
        }
        if (old & SIFT_VM_ALL_FROZEN) != 0 {
            self.all_frozen_count = self.all_frozen_count.saturating_sub(1);
        }
        true
    }

    /// Clears all vblocks covered by `ranges` (`sift_tbl_vm_clear_ranges`).
    pub fn clear_ranges(&mut self, ranges: &[VmClearRange]) -> usize {
        let mut cleared = 0usize;
        for r in ranges {
            for vb in r.lo..=r.hi {
                if self.clear(vb) {
                    cleared += 1;
                }
            }
        }
        cleared
    }

    /// Marks every vblock in `[lo, hi]` with `bits`.
    pub fn set_range(&mut self, lo: u32, hi: u32, bits: u8) -> usize {
        let mut changed = 0usize;
        for vb in lo..=hi {
            if self.set(vb, bits) {
                changed += 1;
            }
        }
        changed
    }

    /// Computes scaled visibility fractions for `pg_class` (`sift_tbl_vm_fractions`).
    pub fn fractions(&self, total_vblocks: u64, nblocks: u32) -> VmFractions {
        if total_vblocks == 0 {
            return VmFractions::default();
        }
        let allvisfrac = (self.all_visible_count as f64 / total_vblocks as f64).clamp(0.0, 1.0);
        let allfrozfrac = (self.all_frozen_count as f64 / total_vblocks as f64).clamp(0.0, 1.0);
        VmFractions {
            all_visible_blocks: ((nblocks as f64) * allvisfrac).round() as u32,
            all_frozen_blocks: ((nblocks as f64) * allfrozfrac).round() as u32,
            allvisfrac,
        }
    }

    pub fn truncate(&mut self) {
        self.words.clear();
        self.all_visible_count = 0;
        self.all_frozen_count = 0;
    }
}

/// Planner/catalog visibility fractions (`sift_tbl_vm_fractions`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct VmFractions {
    pub all_visible_blocks: u32,
    pub all_frozen_blocks: u32,
    pub allvisfrac: f64,
}

/// Relation-level VM metadata flags (`table/f2/vm/meta.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VmMeta {
    pub active: bool,
    pub may_have_orphans: bool,
    pub all_visible: u64,
    pub all_frozen: u64,
    pub total_vblocks: u64,
}

/// Computes the 32-bit standby conflict horizon XID (`sift_vm_horizon_xid`).
#[inline]
pub const fn vm_horizon_xid(fx: u64, next_fx: u64) -> u32 {
    if fx == 0 || fx >= next_fx {
        INVALID_XID
    } else {
        (fx & 0xFFFF_FFFF) as u32
    }
}

/// Compact WAL record kind emitted for `SIFT_RMGR_ID` VM updates.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VmWalKind {
    SetRange = 1,
    ClearRange = 2,
    Truncate = 3,
}

/// Compact `SiftVmRecord` payload logged via `XLogInsert(SIFT_RMGR_ID, ...)`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VmWalRecord {
    pub kind: VmWalKind,
    pub bits: u8,
    pub lo: u32,
    pub hi: u32,
    pub horizon_xid: u32,
}

impl VmWalRecord {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
        let mut buf = [0u8; Self::WIRE_SIZE];
        put_u32_at(&mut buf, 0, SIFT_VM_WAL_MAGIC);
        buf[4] = self.kind as u8;
        buf[5] = self.bits;
        put_u32_at(&mut buf, 8, self.lo);
        put_u32_at(&mut buf, 12, self.hi);
        put_u32_at(&mut buf, 16, self.horizon_xid);
        let crc = crc32c(&buf[..20]);
        put_u32_at(&mut buf, 20, crc);
        buf
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < Self::WIRE_SIZE {
            return Err(crate::corrupt_data("VmWalRecord truncated"));
        }
        if u32_at(buf, 0) != SIFT_VM_WAL_MAGIC {
            return Err(crate::corrupt_data("VmWalRecord magic mismatch"));
        }
        if crc32c(&buf[..20]) != u32_at(buf, 20) {
            return Err(crate::corrupt_data("VmWalRecord CRC32C mismatch"));
        }
        let kind = match buf[4] {
            1 => VmWalKind::SetRange,
            2 => VmWalKind::ClearRange,
            3 => VmWalKind::Truncate,
            k => return Err(crate::corrupt_data(format!("VmWalRecord unknown kind {k}"))),
        };
        Ok(Self {
            kind,
            bits: buf[5],
            lo: u32_at(buf, 8),
            hi: u32_at(buf, 12),
            horizon_xid: u32_at(buf, 16),
        })
    }

    pub fn replay(&self, vm: &mut VmBitmap) {
        match self.kind {
            VmWalKind::SetRange => {
                let _ = vm.set_range(self.lo, self.hi, self.bits);
            }
            VmWalKind::ClearRange => {
                let _ = vm.clear_ranges(&[VmClearRange::new(self.lo, self.hi)]);
            }
            VmWalKind::Truncate => vm.truncate(),
        }
    }
}

// ---------------------------------------------------------------------------
// Writer Leases (`table/f2/vm/lease.c`)
// ---------------------------------------------------------------------------

const LEASE_STATE_FREE: u64 = 0;
const LEASE_STATE_IDLE_BIT: u64 = 1u64 << 63;
const LEASE_VBLOCK_MASK: u64 = !LEASE_STATE_IDLE_BIT;

/// Fixed-layout atomic writer lease slot (`table/f2/vm/lease.c`).
#[derive(Debug)]
pub struct VmLeaseSlot {
    /// Owner backend ID (`0` == unowned).
    owner: AtomicU64,
    /// `0` == unpublished; bit 63 set == idle between transactions; low 63 bits == `lo + 1`.
    lo_state: AtomicU64,
}

impl Default for VmLeaseSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl VmLeaseSlot {
    pub const fn new() -> Self {
        Self {
            owner: AtomicU64::new(0),
            lo_state: AtomicU64::new(LEASE_STATE_FREE),
        }
    }
}

/// Shared atomic writer-lease registry enforcing V1 (no active writer may still
/// allocate into a vblock `>= min_lease`).
#[derive(Debug)]
pub struct VmLeaseTable {
    slots: Vec<VmLeaseSlot>,
    unslotted_writers: AtomicU64,
}

impl Default for VmLeaseTable {
    fn default() -> Self {
        Self::new(64)
    }
}

impl VmLeaseTable {
    pub fn new(nslots: usize) -> Self {
        let mut slots = Vec::with_capacity(nslots.max(1));
        for _ in 0..nslots.max(1) {
            slots.push(VmLeaseSlot::new());
        }
        Self {
            slots,
            unslotted_writers: AtomicU64::new(0),
        }
    }

    /// Acquires a lease slot for `backend_id` (reclaiming an idle slot if full).
    /// Returns `Some(slot_idx)` or `None` if all slots are active (unslotted fallback).
    pub fn open(&self, backend_id: u64) -> Option<usize> {
        // Reuse existing slot if backend already owns one.
        for (i, s) in self.slots.iter().enumerate() {
            if s.owner.load(Ordering::Acquire) == backend_id {
                let st = s.lo_state.load(Ordering::Acquire);
                s.lo_state.store(st & LEASE_VBLOCK_MASK, Ordering::Release);
                return Some(i);
            }
        }
        // Try a free slot.
        for (i, s) in self.slots.iter().enumerate() {
            if s.owner
                .compare_exchange(0, backend_id, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                s.lo_state.store(0, Ordering::Release);
                return Some(i);
            }
        }
        // Revoke an idle slot from another backend.
        for (i, s) in self.slots.iter().enumerate() {
            let st = s.lo_state.load(Ordering::Acquire);
            if (st & LEASE_STATE_IDLE_BIT) != 0 {
                let old_owner = s.owner.load(Ordering::Acquire);
                if old_owner != 0
                    && s.owner
                        .compare_exchange(
                            old_owner,
                            backend_id,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                {
                    s.lo_state.store(0, Ordering::Release);
                    return Some(i);
                }
            }
        }
        self.unslotted_writers.fetch_add(1, Ordering::AcqRel);
        None
    }

    /// Publishes the backend's lowest reserved vblock (`sift_tbl_vm_lease_set`).
    pub fn set_lo(&self, slot_idx: usize, backend_id: u64, lo_vblock: u64) -> bool {
        let Some(slot) = self.slots.get(slot_idx) else {
            return false;
        };
        if slot.owner.load(Ordering::Acquire) != backend_id {
            return false;
        }
        slot.lo_state
            .store((lo_vblock + 1) & LEASE_VBLOCK_MASK, Ordering::Release);
        true
    }

    /// Marks the backend's lease idle at transaction end (revocable between txns).
    pub fn mark_idle(&self, slot_idx: usize, backend_id: u64) {
        if let Some(slot) = self.slots.get(slot_idx)
            && slot.owner.load(Ordering::Acquire) == backend_id
        {
            let cur = slot.lo_state.load(Ordering::Acquire);
            slot.lo_state
                .store(cur | LEASE_STATE_IDLE_BIT, Ordering::Release);
        }
    }

    /// Wakes an idle lease (`sift_tbl_vm_lease_wake`). Returns `false` if the slot
    /// was revoked while idle — caller MUST drop its `TidPool` run immediately!
    pub fn wake(&self, slot_idx: usize, backend_id: u64) -> bool {
        let Some(slot) = self.slots.get(slot_idx) else {
            return false;
        };
        if slot.owner.load(Ordering::Acquire) != backend_id {
            return false;
        }
        let cur = slot.lo_state.load(Ordering::Acquire);
        slot.lo_state
            .store(cur & LEASE_VBLOCK_MASK, Ordering::Release);
        slot.owner.load(Ordering::Acquire) == backend_id
    }

    /// Releases a lease slot or unslotted writer count.
    pub fn release(&self, slot_idx: Option<usize>, backend_id: u64) {
        match slot_idx {
            Some(i) => {
                if let Some(slot) = self.slots.get(i)
                    && slot.owner.load(Ordering::Acquire) == backend_id
                {
                    slot.lo_state.store(LEASE_STATE_FREE, Ordering::Release);
                    slot.owner.store(0, Ordering::Release);
                }
            }
            None => {
                let mut cur = self.unslotted_writers.load(Ordering::Acquire);
                while let Some(next) = cur.checked_sub(1) {
                    match self.unslotted_writers.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => break,
                        Err(actual) => cur = actual,
                    }
                }
            }
        }
    }

    /// Returns the exclusive upper bound on closed vblocks (`min_active_lease`, or
    /// `0` if an unslotted writer exists, or `reserved_vblocks` if no active writer).
    pub fn closed_limit(&self, reserved_vblocks: u64) -> u64 {
        if self.unslotted_writers.load(Ordering::Acquire) > 0 {
            return 0;
        }
        let mut limit = reserved_vblocks;
        for s in &self.slots {
            if s.owner.load(Ordering::Acquire) == 0 {
                continue;
            }
            let st = s.lo_state.load(Ordering::Acquire);
            let encoded = st & LEASE_VBLOCK_MASK;
            if encoded == 0 {
                // Active writer opened lease before publishing its first vblock.
                if (st & LEASE_STATE_IDLE_BIT) == 0 {
                    return 0;
                }
            } else {
                let lo = encoded - 1;
                limit = limit.min(lo);
            }
        }
        limit
    }
}

// ---------------------------------------------------------------------------
// VM Clear Batch / Stripe Lock Tracker & Metapage Helpers (`clear.c`, `meta.c`)
// ---------------------------------------------------------------------------

pub const SIFT_VM_BLOCKS_PER_WORD: u32 = 32;

/// Sorts and merges overlapping or adjacent `VmClearRange` entries in place,
/// returning the merged length.
pub fn vm_merge_ranges(ranges: &mut [VmClearRange]) -> usize {
    if ranges.is_empty() {
        return 0;
    }
    ranges.sort_unstable_by_key(|r| r.lo);
    let mut merged = 1usize;
    for i in 1..ranges.len() {
        if u64::from(ranges[i].lo) <= u64::from(ranges[merged - 1].hi) + 1 {
            ranges[merged - 1].hi = ranges[merged - 1].hi.max(ranges[i].hi);
        } else {
            ranges[merged] = ranges[i];
            merged += 1;
        }
    }
    merged
}

#[derive(Copy, Clone, Debug, Default)]
struct VmClearBatch {
    locator: sift_shm::RelFileLocator,
    xid: u64,
    base: u32,
    cleared: u32,
}

/// Per-backend VM stripe lock and 32-vblock clear-batch tracker (`vm/clear.c`).
#[derive(Default, Debug)]
pub struct VmClearTracker {
    batch: VmClearBatch,
    locked: Vec<(sift_shm::RelFileLocator, u32)>,
}

impl VmClearTracker {
    pub fn record_locked(&mut self, loc: sift_shm::RelFileLocator, stripe: u32) -> bool {
        let bit = 1u32 << (stripe & 31);
        for (l, mask) in &mut self.locked {
            if *l == loc {
                if (*mask & bit) != 0 {
                    return false;
                }
                *mask |= bit;
                return true;
            }
        }
        self.locked.push((loc, bit));
        true
    }

    pub fn invalidate_batch(&mut self) {
        self.batch.cleared = 0;
    }

    pub fn batch_hit(&mut self, loc: sift_shm::RelFileLocator, xid: u64, vblock: u32) -> bool {
        let base = vblock - (vblock % SIFT_VM_BLOCKS_PER_WORD);
        let bit = 1u32 << (vblock - base);
        if self.batch.xid != xid || self.batch.locator != loc || self.batch.base != base {
            self.batch = VmClearBatch {
                locator: loc,
                xid,
                base,
                cleared: 0,
            };
        }
        (self.batch.cleared & bit) != 0
    }

    pub fn batch_mark(&mut self, vblock: u32) {
        let base = vblock - (vblock % SIFT_VM_BLOCKS_PER_WORD);
        let bit = 1u32 << (vblock - base);
        self.batch.cleared |= bit;
    }

    pub fn take_release_snapshot(
        &mut self,
        is_top_level: bool,
    ) -> Vec<(sift_shm::RelFileLocator, u32)> {
        self.batch.cleared = 0;
        if is_top_level {
            core::mem::take(&mut self.locked)
        } else {
            self.locked.clone()
        }
    }
}

/// Computes the 64-bit hash key for the VM orphan counter table (`orphan_count.c`).
#[inline]
pub const fn vm_orphan_hash(db: u32, rel: u32) -> u64 {
    sift_shm::fmix64(((db as u64) << 32) | (rel as u64))
}

/// Returns true if the metapage already stores the requested VM flags and counts (`meta.c`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn vm_counts_stored(
    ro_compat_flags: u64,
    rocompat_table_vm: u64,
    state_flags: u32,
    cur_all_vis: u32,
    cur_all_frz: u32,
    cur_total: u64,
    enable_vm: bool,
    counts: bool,
    all_visible: u32,
    all_frozen: u32,
    total: u64,
    set_flags: u32,
    clear_flags: u32,
) -> bool {
    (!enable_vm || (ro_compat_flags & rocompat_table_vm) != 0)
        && (state_flags & set_flags) == set_flags
        && (state_flags & clear_flags) == 0
        && (!counts
            || (cur_all_vis == all_visible && cur_all_frz == all_frozen && cur_total == total))
}
