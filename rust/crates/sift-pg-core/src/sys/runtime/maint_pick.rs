//! C-ABI FFI exports for the 4-tier maintenance scheduler picker & admission evaluator
//! (`src/core/maint/sched_pick.c` -> `sift-maint::sched`).

use core::slice;

use sift_maint::sched::heaps::{HeapKind, frontier_sift_down_by};
use sift_maint::types::{
    MAINT_DEFER_STARVE_US, MAINT_DERIVED_INCR_BYTES, MAINT_SLOTS, MAX_WORKERS, MaintKind,
    MaintPhase, MaintPool, PacerTier, STARVED_NAPS, SlotState, pool_of_tier,
};
use sift_shm::{fmix32, fmix64, fold64};

use crate::abi::consts::{PICK_BEST, PICK_FAIR, PICK_STARVED, PICK_UNSERVED};
use crate::sys::runtime::maint_sched::{
    CMaintShmemView, CMaintSlot, SIFT_MAINT_DB_DIR_CAP, SIFT_MAINT_DB_DIR_HASH, SIFT_MAINT_DBSTATE,
    SIFT_MAINT_DBSTATE_HASH, SIFT_MAINT_REL_HOLDS, SIFT_REFRESH_BUILDING_FAST,
    SIFT_REFRESH_BUILDING_SCOPE, heap_cmp_slots, sift_maint_rel_bucket, slot_part_parallel,
};

pub(crate) const CLAIM_SLOTS: usize = 4 * MAX_WORKERS;
pub(crate) const DB_SLOTS: usize = 2 * SIFT_MAINT_DBSTATE;
const CLAIM_RELATION: u32 = 0x8000_0000;
const CLAIM_HEAVY: u32 = 0x4000_0000;
const CLAIM_INDEX_MASK: u32 = CLAIM_HEAVY - 1;
const PICK_FRONTIER_CAP: usize = 512;
const DEFER_DBS_MAX: usize = 64;

/// Exact 352-byte mirror of `SiftMaintDeferDbs` in `src/core/maint/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDeferDbs {
    pub db: [u32; DEFER_DBS_MAX],
    pub n: i32,
    pub overflow: bool,
    pub cold_exhausted: bool,
    pub _pad: [u8; 2],
    pub overflow_probes: u32,
    pub overflow_bloom: [u64; 8],
    pub skip: u32,
    pub _pad2: u32,
    pub ready_by: i64,
}

impl CDeferDbs {
    pub fn has(&self, db: u32) -> bool {
        let count = (self.n.max(0) as usize).min(DEFER_DBS_MAX);
        if self.db[..count].contains(&db) {
            return true;
        }
        if self.cold_exhausted {
            return true;
        }
        if self.overflow {
            let h1 = (fmix32(db) & 511) as usize;
            let h2 = (fmix32(db ^ 0x9e37_79b9) & 511) as usize;
            return ((self.overflow_bloom[h1 >> 6] >> (h1 & 63)) & 1) != 0
                && ((self.overflow_bloom[h2 >> 6] >> (h2 & 63)) & 1) != 0;
        }
        false
    }
}

/// Exact 4112-byte mirror of `SiftMaintAdmission` in `src/core/maint/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAdmission {
    pub claims: [u32; CLAIM_SLOTS],
    pub mask: u32,
    pub derived_avail: i32,
    pub now: i64,
}

#[inline]
pub fn defer_starved(first_due: i64, now: i64) -> bool {
    now.saturating_sub(first_due) >= MAINT_DEFER_STARVE_US
}

#[inline]
pub(crate) fn slot_runnable(s: &CMaintSlot, db: u32, allow_cold: bool, now: i64) -> bool {
    s.state == SlotState::Queued as u8
        && s.not_before <= now
        && (db == 0 || s.db == db)
        && (allow_cold || s.tier <= PacerTier::P1 as u8)
}

#[inline]
fn part_key(s: &CMaintSlot) -> u64 {
    if slot_part_parallel(s.kind, s.part_id) {
        s.part_id
    } else {
        0
    }
}

#[inline]
fn tier_from_u8(t: u8) -> PacerTier {
    match t {
        0 => PacerTier::P0,
        1 => PacerTier::P1,
        2 => PacerTier::P2,
        _ => PacerTier::P3,
    }
}

#[inline]
unsafe fn is_derived_rebuild(v: &CMaintShmemView, s: &CMaintSlot) -> bool {
    if s.kind != MaintKind::DerivedRefresh as u8 {
        return false;
    }
    if s.quanta > 0 {
        return true;
    }
    if s.state != SlotState::Claimed as u8 {
        return false;
    }
    // SAFETY: `v.live` holds `MAX_WORKERS` entries.
    let lv = unsafe { &*v.live.add((s.active_pos as usize) % MAX_WORKERS) };
    s.phase == MaintPhase::ScopeRefresh as u8
        || s.total > 1
        || lv.total > 1
        || s.bytes_written.saturating_add(lv.bytes_written) >= MAINT_DERIVED_INCR_BYTES
}

#[inline]
pub(crate) unsafe fn is_derived_incr(v: &CMaintShmemView, s: &CMaintSlot) -> bool {
    // SAFETY: forwarded to `is_derived_rebuild`.
    s.kind == MaintKind::DerivedRefresh as u8 && !(unsafe { is_derived_rebuild(v, s) })
}

pub(crate) unsafe fn db_dir_find_raw(v: &CMaintShmemView, db: u32) -> i32 {
    let mask = SIFT_MAINT_DB_DIR_HASH - 1;
    let mut p = (fmix32(db) as usize) & mask;
    // SAFETY: `v.db_dir_hash` and `v.db_dir` are valid arrays inside `SiftMaintShmem`.
    unsafe {
        let hash = slice::from_raw_parts(v.db_dir_hash, SIFT_MAINT_DB_DIR_HASH);
        let dirs = slice::from_raw_parts(v.db_dir, SIFT_MAINT_DB_DIR_CAP);
        for _ in 0..SIFT_MAINT_DB_DIR_HASH {
            let idx = hash[p];
            if idx < 0 || dirs[idx as usize].db == db {
                return i32::from(idx);
            }
            p = (p + 1) & mask;
        }
    }
    -1
}

pub(crate) unsafe fn db_held_raw(v: &CMaintShmemView, db: u32, now: i64) -> bool {
    // SAFETY: `v.dbstate_active`, `v.dbstate_hash`, `v.dbstate` are valid.
    unsafe {
        if *v.dbstate_active == 0 || db == 0 {
            return false;
        }
        let mask = SIFT_MAINT_DBSTATE_HASH - 1;
        let mut p = (fmix32(db) as usize) & mask;
        let hash = slice::from_raw_parts(v.dbstate_hash, SIFT_MAINT_DBSTATE_HASH);
        let states = slice::from_raw_parts(v.dbstate, SIFT_MAINT_DBSTATE);
        while hash[p] >= 0 {
            let idx = hash[p] as usize;
            if states[idx].db == db {
                return states[idx].holds > 0 || states[idx].until > now;
            }
            p = (p + 1) & mask;
        }
        false
    }
}

pub(crate) unsafe fn rel_held_raw(v: &CMaintShmemView, db: u32, rel: u32) -> bool {
    // SAFETY: `v.rel_holds_active` and `v.rel_holds` are valid.
    unsafe {
        if *v.rel_holds_active == 0 {
            return false;
        }
        let holds = slice::from_raw_parts(v.rel_holds, SIFT_MAINT_REL_HOLDS);
        holds
            .iter()
            .any(|h| h.count > 0 && h.db == db && h.rel == rel)
    }
}

pub(crate) unsafe fn db_worker_count_raw(v: &CMaintShmemView, db: u32) -> i32 {
    // SAFETY: `v.worker` holds `MAX_WORKERS` entries.
    let workers = unsafe { slice::from_raw_parts(v.worker, MAX_WORKERS) };
    workers
        .iter()
        .filter(|w| w.state != 0 && w.db == db)
        .count() as i32
}

#[derive(Debug)]
pub(crate) struct HeapFrontier<'a> {
    slots: &'a [CMaintSlot],
    h: &'a [u16],
    kind: HeapKind,
    len: usize,
    pub overflowed: bool,
    pos: [usize; PICK_FRONTIER_CAP],
}

impl<'a> HeapFrontier<'a> {
    pub fn new(slots: &'a [CMaintSlot], h: &'a [u16], kind: HeapKind) -> Self {
        let mut f = Self {
            slots,
            h,
            kind,
            len: 0,
            overflowed: false,
            pos: [0; PICK_FRONTIER_CAP],
        };
        if !h.is_empty() {
            f.push(0);
        }
        f
    }

    fn push(&mut self, hpos: usize) {
        if hpos >= self.h.len() {
            return;
        }
        if self.len >= PICK_FRONTIER_CAP {
            self.overflowed = true;
            return;
        }
        let mut k = self.len;
        self.len += 1;
        while k > 0 {
            let p = (k - 1) >> 1;
            if !heap_cmp_slots(self.slots, self.kind, self.h[hpos], self.h[self.pos[p]]) {
                break;
            }
            self.pos[k] = self.pos[p];
            k = p;
        }
        self.pos[k] = hpos;
    }

    pub fn pop(&mut self) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let top = self.pos[0];
        self.len -= 1;
        let last = self.pos[self.len];
        if self.len > 0 {
            let slots = self.slots;
            let h = self.h;
            let kind = self.kind;
            frontier_sift_down_by(&mut self.pos, self.len, last, |a, b| {
                heap_cmp_slots(slots, kind, h[a], h[b])
            });
        }
        self.push((top << 1) + 1);
        self.push((top << 1) + 2);
        Some(self.h[top] as usize)
    }
}

fn claim_index(
    slots: &[CMaintSlot],
    claims: &[u32],
    mask: usize,
    s: &CMaintSlot,
    part: u64,
    flags: u32,
) -> usize {
    let rel = (u64::from(s.db) << 32) | u64::from(s.rel);
    let mut i = (fmix64(fold64(rel, part) ^ u64::from(flags)) as usize) & mask;
    while claims[i] != 0 {
        let entry = claims[i];
        let c = &slots[((entry & CLAIM_INDEX_MASK) - 1) as usize];
        if c.db == s.db
            && c.rel == s.rel
            && (entry & !CLAIM_INDEX_MASK) == flags
            && (flags != 0 || part_key(c) == part)
        {
            break;
        }
        i = (i + 1) & mask;
    }
    i
}

pub(crate) unsafe fn index_claims(
    v: &CMaintShmemView,
    claims: Option<&mut [u32; CLAIM_SLOTS]>,
    derived_avail: &mut i32,
) -> u32 {
    // SAFETY: caller holds `m->lock` and view slices are valid.
    unsafe {
        let nclaimed = (*v.nclaimed as usize).min(MAX_WORKERS);
        let size = (4 * nclaimed).max(1).next_power_of_two().min(CLAIM_SLOTS);
        let mask = size - 1;
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        let claimed = slice::from_raw_parts(v.claimed, nclaimed);
        let live = slice::from_raw_parts(v.live, MAX_WORKERS);

        *derived_avail = v.max_derived_workers;
        if let Some(c_arr) = claims {
            c_arr[..size].fill(0);
            for (k, &slot_idx_u16) in claimed.iter().enumerate() {
                let i = usize::from(slot_idx_u16);
                let s = &slots[i];
                if s.kind == MaintKind::DerivedRefresh as u8 {
                    *derived_avail -= 1;
                }
                let p0 = claim_index(slots, c_arr, mask, s, part_key(s), 0);
                c_arr[p0] = (i + 1) as u32;
                let p1 = claim_index(slots, c_arr, mask, s, 0, CLAIM_RELATION);
                c_arr[p1] = ((i + 1) as u32) | CLAIM_RELATION;
                if live[k].pool == MaintPool::Heavy as u8 {
                    let p2 = claim_index(slots, c_arr, mask, s, 0, CLAIM_HEAVY);
                    c_arr[p2] = ((i + 1) as u32) | CLAIM_HEAVY;
                }
            }
        } else {
            for &slot_idx_u16 in claimed {
                if slots[usize::from(slot_idx_u16)].kind == MaintKind::DerivedRefresh as u8 {
                    *derived_avail -= 1;
                }
            }
        }
        mask as u32
    }
}

pub fn stepped(slots: &[CMaintSlot], claims: &[u32], mask: u32, s: &CMaintSlot) -> bool {
    if mask == 0 {
        return false;
    }
    let m = mask as usize;
    let part = part_key(s);
    if pool_of_tier(tier_from_u8(s.tier)) == MaintPool::Heavy
        && claims[claim_index(slots, claims, m, s, 0, CLAIM_HEAVY)] != 0
    {
        return true;
    }
    if part == 0 {
        return claims[claim_index(slots, claims, m, s, 0, CLAIM_RELATION)] != 0;
    }
    claims[claim_index(slots, claims, m, s, 0, 0)] != 0
        || claims[claim_index(slots, claims, m, s, part, 0)] != 0
}

#[inline]
pub(crate) fn db_index(dbs: &[u32; DB_SLOTS], db: u32) -> usize {
    let mask = DB_SLOTS - 1;
    let mut i = (fmix32(db) as usize) & mask;
    while dbs[i] != 0 && dbs[i] != db {
        i = (i + 1) & mask;
    }
    i
}

pub(crate) unsafe fn index_databases(v: &CMaintShmemView, dbs: &mut [u32; DB_SLOTS], now: i64) {
    dbs.fill(0);
    // SAFETY: `v.worker` and `v.dbstate` are valid slices inside `SiftMaintShmem`.
    unsafe {
        for w in slice::from_raw_parts(v.worker, MAX_WORKERS) {
            if w.state != 0 {
                let idx = db_index(dbs, w.db);
                dbs[idx] = w.db;
            }
        }
        if *v.dbstate_active > 0 {
            for st in slice::from_raw_parts(v.dbstate, SIFT_MAINT_DBSTATE) {
                if st.db != 0 && (st.holds > 0 || st.until > now) {
                    let idx = db_index(dbs, st.db);
                    dbs[idx] = st.db;
                }
            }
        }
    }
}

#[inline]
pub fn older(slots: &[CMaintSlot], i: usize, best: i32) -> bool {
    best < 0
        || slots[i].enqueued_at < slots[best as usize].enqueued_at
        || (slots[i].enqueued_at == slots[best as usize].enqueued_at && (i as i32) < best)
}

#[inline]
unsafe fn derived_rebuild_rank(v: &CMaintShmemView, slots: &[CMaintSlot], i: usize) -> i32 {
    if slots[i].kind != MaintKind::DerivedRefresh as u8 {
        return 0;
    }
    // SAFETY: `v.part_key` holds `MAINT_SLOTS` entries and `i < MAINT_SLOTS`.
    let flags = unsafe { (*v.part_key.add(i)).refresh_flags() };
    if (flags & SIFT_REFRESH_BUILDING_FAST) != 0 {
        return 1;
    }
    if (flags & SIFT_REFRESH_BUILDING_SCOPE) != 0 {
        return -1;
    }
    0
}

#[inline]
unsafe fn serves_before(v: &CMaintShmemView, slots: &[CMaintSlot], i: usize, best: i32) -> bool {
    let a = &slots[i];
    let a_p0 = a.tier == PacerTier::P0 as u8;
    if best < 0 || a_p0 != (slots[best as usize].tier == PacerTier::P0 as u8) {
        return best < 0 || a_p0;
    }
    if a_p0 && a.score != slots[best as usize].score {
        return a.score > slots[best as usize].score;
    }
    if a.kind == MaintKind::DerivedRefresh as u8
        && slots[best as usize].kind == MaintKind::DerivedRefresh as u8
    {
        // SAFETY: `v.part_key` holds `MAINT_SLOTS` entries; `i` and `best` are valid slot indices.
        let ra = unsafe { derived_rebuild_rank(v, slots, i) };
        // SAFETY: `best >= 0` was checked above and points to a valid slot.
        let rb = unsafe { derived_rebuild_rank(v, slots, best as usize) };
        if ra != rb {
            return ra > rb;
        }
    }
    older(slots, i, best)
}

#[inline]
fn is_settle_of(s: &CMaintSlot, db: u32, base: u32) -> bool {
    s.db == db && s.rel == base && s.kind == MaintKind::L0Settle as u8
}

unsafe fn base_settling(v: &CMaintShmemView, slots: &[CMaintSlot], idx: usize, now: i64) -> bool {
    let s = &slots[idx];
    if s.kind != MaintKind::DerivedRefresh as u8 {
        return false;
    }
    // SAFETY: `v.part_key`, `v.claimed`, `v.rel_head` are valid.
    unsafe {
        let base = (*v.part_key.add(idx)).refresh_base();
        if base == 0 {
            return false;
        }
        let nclaimed = (*v.nclaimed as usize).min(MAINT_SLOTS);
        for &c_idx in slice::from_raw_parts(v.claimed, nclaimed) {
            if is_settle_of(&slots[usize::from(c_idx)], s.db, base) {
                return true;
            }
        }
        let rb = sift_maint_rel_bucket(s.db, base) as usize;
        let mut cur = *v.rel_head.add(rb);
        while cur >= 0 {
            let cs = &slots[cur as usize];
            if is_settle_of(cs, s.db, base) && slot_runnable(cs, 0, true, now) {
                return true;
            }
            cur = cs.rel_next;
        }
        false
    }
}

#[cfg(feature = "testing")]
thread_local! {
    static PICK_CANDIDATES: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_test_candidates() -> u64 {
    PICK_CANDIDATES.get()
}

pub(crate) unsafe fn slot_free(
    v: &CMaintShmemView,
    slots: &[CMaintSlot],
    claims: &[u32],
    mask: u32,
    idx: usize,
    db: u32,
    allow_cold: bool,
    now: i64,
) -> bool {
    #[cfg(feature = "testing")]
    PICK_CANDIDATES.set(PICK_CANDIDATES.get() + 1);
    let s = &slots[idx];
    // SAFETY: caller holds `m->lock`.
    unsafe {
        slot_runnable(s, db, allow_cold, now)
            && !rel_held_raw(v, s.db, s.rel)
            && !stepped(slots, claims, mask, s)
            && !base_settling(v, slots, idx, now)
    }
}

struct PickCtx<'a> {
    v: &'a CMaintShmemView,
    slots: &'a [CMaintSlot],
    first_due: &'a [i64],
    claims: &'a [u32; CLAIM_SLOTS],
    dbs: &'a [u32; DB_SLOTS],
    defer: Option<&'a CDeferDbs>,
    mask: u32,
    db: u32,
    allow_cold: bool,
    allow_derived: bool,
    borrow_incr: bool,
    spawn: bool,
    mode: u32,
    now: i64,
    ready_by: i64,
    min_age: i64,
}

impl PickCtx<'_> {
    unsafe fn eligible(&self, i: usize) -> bool {
        let s = &self.slots[i];
        let is_derived = s.kind == MaintKind::DerivedRefresh as u8;
        // SAFETY: `self.v` is valid under lock.
        let is_incr = is_derived && !(unsafe { is_derived_rebuild(self.v, s) });
        let allow_cold = self.allow_cold || (self.borrow_incr && is_incr);
        if is_derived && !self.allow_derived {
            return false;
        }
        let target_db = if self.mode == PICK_STARVED {
            0
        } else {
            self.db
        };
        // SAFETY: caller holds `m->lock`.
        if !(unsafe {
            slot_free(
                self.v,
                self.slots,
                self.claims,
                self.mask,
                i,
                target_db,
                allow_cold,
                self.ready_by,
            )
        }) {
            return false;
        }
        if s.tier > PacerTier::P1 as u8
            && !defer_starved(self.first_due[i], self.now)
            && self.defer.is_some_and(|d| d.has(s.db))
        {
            return false;
        }
        if self.spawn {
            let skip_db = self.defer.map_or(0, |d| d.skip);
            if self.dbs[db_index(self.dbs, s.db)] != 0
                || (self.mode == PICK_STARVED && s.db == self.db)
                || s.db == skip_db
            {
                return false;
            }
        }
        true
    }

    unsafe fn consider(&self, i: usize, best: &mut i32, aged: &mut i32) {
        if (self.mode == PICK_FAIR || self.spawn)
            && self.now.saturating_sub(self.slots[i].enqueued_at) >= self.min_age
            && older(self.slots, i, *aged)
        {
            *aged = i as i32;
        }
        // SAFETY: `self.v` is valid under lock and `i` / `*best` are valid slot indices.
        if self.mode != PICK_STARVED && unsafe { serves_before(self.v, self.slots, i, *best) } {
            *best = i as i32;
        }
    }

    unsafe fn scan_delay(&self, best: &mut i32, aged: &mut i32) -> bool {
        // SAFETY: `delay_heap` has `*ndelay` valid slot indices.
        unsafe {
            let ndelay = *self.v.ndelay as usize;
            if ndelay == 0 || self.slots[*self.v.delay_heap as usize].not_before > self.ready_by {
                return true;
            }
            let dh = slice::from_raw_parts(self.v.delay_heap, ndelay);
            let mut f = HeapFrontier::new(self.slots, dh, HeapKind::Delay);
            while let Some(i) = f.pop() {
                if self.slots[i].not_before > self.ready_by {
                    break;
                }
                if self.eligible(i) {
                    self.consider(i, best, aged);
                }
            }
            !f.overflowed
        }
    }

    unsafe fn bucket_oldest(
        &self,
        b: usize,
        min_age: i64,
        by_rank: bool,
        oldest: &mut i32,
    ) -> bool {
        // SAFETY: `ready_age` heap is valid under lock.
        unsafe {
            let n = *self.v.nready_age.add(b) as usize;
            if n == 0 {
                return true;
            }
            let ptr = if b == 0 {
                self.v.ready_age_hot
            } else {
                self.v.ready_age_cold
            };
            let h = slice::from_raw_parts(ptr, n);
            let mut f = HeapFrontier::new(self.slots, h, HeapKind::ReadyAge);
            while let Some(i) = f.pop() {
                if !by_rank
                    && (self.now.saturating_sub(self.slots[i].enqueued_at) < min_age
                        || !older(self.slots, i, *oldest))
                {
                    break;
                }
                if !self.eligible(i) {
                    continue;
                }
                if !by_rank {
                    *oldest = i as i32;
                    return true;
                }
                if serves_before(self.v, self.slots, i, *oldest) {
                    *oldest = i as i32;
                }
                let rank = derived_rebuild_rank(self.v, self.slots, *oldest as usize);
                if rank > 0 {
                    return true;
                }
                if rank == 0
                    && (b == 0
                        || !self.allow_derived
                        || self.v.nqueued_building_fast.is_null()
                        || *self.v.nqueued_building_fast == 0)
                {
                    return true;
                }
            }
            !f.overflowed
        }
    }

    unsafe fn bucket_best(&self, b: usize, best: &mut i32) -> bool {
        // SAFETY: `ready_max` heap is valid under lock.
        unsafe {
            let n = *self.v.nready_max.add(b) as usize;
            let ptr = if b == 0 {
                self.v.ready_max_hot
            } else {
                self.v.ready_max_cold
            };
            if n > 0 && self.slots[*ptr as usize].tier == PacerTier::P0 as u8 {
                let h = slice::from_raw_parts(ptr, n);
                let mut f = HeapFrontier::new(self.slots, h, HeapKind::ReadyMax);
                while let Some(i) = f.pop() {
                    if self.slots[i].tier != PacerTier::P0 as u8 {
                        break;
                    }
                    if self.eligible(i) {
                        if serves_before(self.v, self.slots, i, *best) {
                            *best = i as i32;
                        }
                        return true;
                    }
                }
                if f.overflowed {
                    return false;
                }
            }
            if *best >= 0 && self.slots[*best as usize].tier == PacerTier::P0 as u8 {
                return true;
            }
            self.bucket_oldest(b, 0, true, best)
        }
    }

    unsafe fn scan_all(&self, dir_idx: i32) -> i32 {
        let mut best = -1i32;
        let mut aged = -1i32;
        // SAFETY: caller holds `m->lock`.
        unsafe {
            if dir_idx >= 0 {
                let mut cur = (*self.v.db_dir.add(dir_idx as usize)).head;
                while cur >= 0 {
                    let i = cur as usize;
                    if self.eligible(i) {
                        self.consider(i, &mut best, &mut aged);
                    }
                    cur = self.slots[i].db_next;
                }
            } else {
                let nq = (*self.v.nqueued as usize).min(MAINT_SLOTS);
                for &slot_u16 in slice::from_raw_parts(self.v.queued, nq) {
                    let i = usize::from(slot_u16);
                    if self.eligible(i) {
                        self.consider(i, &mut best, &mut aged);
                    }
                }
            }
        }
        if aged >= 0 { aged } else { best }
    }
}

// ============================================================================
// Public FFI Exports (`sched_pick.c`)
// ============================================================================

/// # Safety
/// `s` must point to a valid `SiftMaintSlot`.
pub unsafe extern "C" fn sift_maint_runnable(
    s: *const CMaintSlot,
    db: u32,
    allow_cold: bool,
    now: i64,
) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: pointer validated.
    unsafe { slot_runnable(&*s, db, allow_cold, now) }
}

/// # Safety
/// `v` must be valid; `defer` may be null; caller holds `m->lock`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_maint_pick(
    v: *const CMaintShmemView,
    db: u32,
    mut allow_cold: bool,
    mut borrow_incr: bool,
    now: i64,
    mode: u32,
    defer: *const CDeferDbs,
) -> i32 {
    if v.is_null() {
        return -1;
    }
    // SAFETY: caller holds `m->lock` and view slices are valid.
    unsafe {
        let view = &*v;
        let slots = slice::from_raw_parts(view.slot, MAINT_SLOTS);
        let first_due = slice::from_raw_parts(view.first_due, MAINT_SLOTS);
        let defer_ref = defer.as_ref();

        if db != 0
            && mode != PICK_STARVED
            && let Some(def) = defer_ref
            && !def.cold_exhausted
            && def.has(db)
        {
            let mut has_starved = false;
            if *view.db_dir_overflow == 0 {
                let d = db_dir_find_raw(view, db);
                let mut cur = if d >= 0 {
                    (*view.db_dir.add(d as usize)).head
                } else {
                    -1
                };
                while cur >= 0 && !has_starved {
                    let i = cur as usize;
                    has_starved =
                        slots[i].tier > PacerTier::P1 as u8 && defer_starved(first_due[i], now);
                    cur = slots[i].db_next;
                }
            } else {
                has_starved = true;
            }
            if !has_starved {
                allow_cold = false;
                borrow_incr = false;
            }
        }
        let mut cold_scan = allow_cold || borrow_incr;
        let nqueued = *view.nqueued;
        let hot_queued = *view.queued_tier + *view.queued_tier.add(1);
        if nqueued == 0 || (!cold_scan && hot_queued == 0) {
            return -1;
        }

        let mut claims = [0u32; CLAIM_SLOTS];
        let mut dbs = [0u32; DB_SLOTS];
        let mut derived_avail = 0i32;
        let mask = index_claims(view, Some(&mut claims), &mut derived_avail);
        let allow_derived = derived_avail > 0;
        let eff_borrow = borrow_incr && allow_derived;
        cold_scan = allow_cold || eff_borrow;
        let spawn = mode == PICK_UNSERVED || mode == PICK_STARVED;
        if spawn {
            index_databases(view, &mut dbs, now);
        }
        let ready_by = defer_ref
            .filter(|d| d.ready_by != 0)
            .map_or(now, |d| d.ready_by);
        let min_age = if spawn {
            i64::from(STARVED_NAPS) * i64::from(view.naptime_ms) * 1000
        } else {
            0
        };

        let ctx = PickCtx {
            v: view,
            slots,
            first_due,
            claims: &claims,
            dbs: &dbs,
            defer: defer_ref,
            mask,
            db,
            allow_cold,
            allow_derived,
            borrow_incr: eff_borrow,
            spawn,
            mode,
            now,
            ready_by,
            min_age,
        };

        if db != 0 && mode != PICK_STARVED && *view.db_dir_overflow == 0 {
            let d = db_dir_find_raw(view, db);
            if d < 0 {
                return -1;
            }
            let dir = &*view.db_dir.add(d as usize);
            if !cold_scan && dir.count == dir.cold_count {
                return -1;
            }
            if dir.count <= 128 || dir.count.saturating_mul(4) < nqueued {
                return ctx.scan_all(d);
            }
        }

        let mut best = -1i32;
        let mut aged = -1i32;
        let mut ok = ctx.scan_delay(&mut best, &mut aged);
        let p0_queued = *view.queued_tier;

        if ok && mode == PICK_UNSERVED && p0_queued > 0 {
            ok = ctx.bucket_best(0, &mut best);
            if ok && best >= 0 && slots[best as usize].tier == PacerTier::P0 as u8 {
                return best;
            }
        }
        if ok && (mode == PICK_FAIR || spawn) {
            ok = ctx.bucket_oldest(0, min_age, false, &mut aged);
            if ok && cold_scan {
                ok = ctx.bucket_oldest(1, min_age, false, &mut aged);
            }
            if ok && (aged >= 0 || mode == PICK_STARVED) {
                return aged;
            }
        }
        if ok && (mode != PICK_UNSERVED || p0_queued == 0) {
            ok = ctx.bucket_best(0, &mut best);
        }
        if ok && cold_scan {
            ok = ctx.bucket_best(1, &mut best);
        }
        if ok {
            return if aged >= 0 { aged } else { best };
        }
        if db != 0 && mode != PICK_STARVED && *view.db_dir_overflow == 0 {
            let d = db_dir_find_raw(view, db);
            return if d < 0 { -1 } else { ctx.scan_all(d) };
        }
        let _ = PICK_BEST;
        ctx.scan_all(-1)
    }
}
