//! C-ABI FFI exports for `sift-maint` scheduler core structures, 4 intrusive binary heaps
//! (`sched_index.c`), and tail/clean stamp rings (`sched_tail.c`).

use core::cell::RefCell;
use core::slice;
pub use sift_abi::format::SIFT_BOUND_BYTES;

pub use crate::abi::consts::SIFT_MAINT_REL_HOLDS;
use sift_maint::sched::heaps::{
    HeapKind, HeapSlot, heap_cmp_slot, heap_push_slice, heap_remove_slice,
};
use sift_maint::types::{
    CleanStamp, MAINT_CLEAN_SLOTS_CAP, MAINT_SLOTS, MAINT_TAIL_CURSORS_CAP, MAX_WORKERS, MaintKind,
    PacerTier,
};
use sift_shm::fmix64;

pub const SIFT_MAINT_REL_BUCKETS: usize = 16384;
pub const SIFT_MAINT_DB_DIR_CAP: usize = 2048;
pub const SIFT_MAINT_DB_DIR_HASH: usize = 2 * SIFT_MAINT_DB_DIR_CAP;
pub const SIFT_MAINT_DB_DIR_WORDS: usize = SIFT_MAINT_DB_DIR_CAP / 64;
pub const SIFT_MAINT_DBSTATE: usize = 1024;
pub const SIFT_MAINT_DBSTATE_HASH: usize = 2 * SIFT_MAINT_DBSTATE;
pub const SIFT_MAINT_NO_POS: u16 = u16::MAX;
pub const SIFT_HEAP_IN_DELAY: u8 = 0x02;
pub const SIFT_HEAP_COLD: u8 = 0x04;
pub const SIFT_REFRESH_BUILDING_FAST: u8 = 0x01;
pub const SIFT_REFRESH_BUILDING_SCOPE: u8 = 0x02;
const CLEAN_LOCAL_SLOTS: usize = 32;

// ============================================================================
// 1. Exact C-ABI Mirrors of `SiftMaintShmem` Element Structs (`sched.h`)
// ============================================================================

/// Exact 128-byte mirror of `SiftMaintSlot` in `src/core/maint/sched.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintSlot {
    pub db: u32,
    pub rel: u32,
    pub kind: u8,
    pub tier: u8,
    pub state: u8,
    pub rerun: u8,
    pub score: u32,
    pub part_id: u64,
    pub enqueued_at: i64,
    pub not_before: i64,
    pub claimed_at: i64,
    pub pid: i32,
    pub generation: u32,
    pub failures: u32,
    pub crashes: u32,
    pub phase: u8,
    pub quanta: u8,
    pub active_pos: u16,
    pub last_sqlstate: u32,
    pub done: u64,
    pub total: u64,
    pub bytes_written: u64,
    pub inherited_failures: u32,
    pub rel_prev: i32,
    pub rel_next: i32,
    pub db_prev: i32,
    pub db_next: i32,
    pub evict_pos: u16,
    pub ready_pos: u16,
    pub age_pos: u16,
    pub db_dir_idx: u16,
    pub heap_flags: u8,
    pub last_skip: u8,
    pub backoff_hits: u8,
    pub backed_off: bool,
}

/// Exact 24-byte mirror of `SiftMaintWorkerSlot`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintWorkerSlot {
    pub state: u8,
    pub pool: u8,
    pub generation: u16,
    pub pid: i32,
    pub procno: i32,
    pub db: u32,
    pub lease_until: i64,
}

/// Exact 32-byte mirror of `SiftMaintDbDir`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintDbDir {
    pub db: u32,
    pub count: u32,
    pub cold_count: u32,
    pub tier_count: [u32; PacerTier::COUNT],
    pub head: i32,
}

/// Exact 24-byte mirror of `SiftMaintDbState`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintDbState {
    pub db: u32,
    pub backoff_us: u32,
    pub until: i64,
    pub holds: u32,
    pub rescan_needed: bool,
    pub tail_deferred: bool,
    pub _pad: [u8; 2],
}

/// Exact 24-byte mirror of `SiftMaintRelHold`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRelHold {
    pub db: u32,
    pub rel: u32,
    pub pid: i32,
    pub procno: i32,
    pub count: u32,
    pub pad: u32,
}

/// Exact 48-byte mirror of `SiftMaintLive`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintLive {
    pub wal_bytes: u64,
    pub object_bytes: u64,
    pub done: u64,
    pub total: u64,
    pub bytes_written: u64,
    pub pool: u8,
    pub _pad: [u8; 3],
    pub aux_workers: i32,
}

/// Exact 40-byte mirror of `SiftMaintPartKey` (`refresh.base` at offset 20).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CMaintPartKey {
    pub raw: [u8; SIFT_BOUND_BYTES],
}

impl CMaintPartKey {
    #[inline]
    pub fn refresh_base(&self) -> u32 {
        u32::from_ne_bytes([self.raw[20], self.raw[21], self.raw[22], self.raw[23]])
    }

    #[inline]
    pub fn refresh_flags(&self) -> u8 {
        self.raw[24]
    }
}

/// Zero-copy pointer view into `SiftMaintShmem` (immune to `LWLock` / `SIFT_TESTING` offsets).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintShmemView {
    pub slot: *mut CMaintSlot,
    pub queued: *mut u16,
    pub claimed: *mut u16,
    pub live: *mut CMaintLive,
    pub worker: *mut CMaintWorkerSlot,
    pub dbstate: *mut CMaintDbState,
    pub db_dir: *mut CMaintDbDir,
    pub rel_holds: *mut CMaintRelHold,
    pub rel_head: *mut i32,
    pub db_dir_hash: *mut i16,
    pub db_dir_free: *mut u64,
    pub dbstate_hash: *mut i16,
    pub evict_heap: *mut u16,
    pub ready_max_hot: *mut u16,
    pub ready_max_cold: *mut u16,
    pub ready_age_hot: *mut u16,
    pub ready_age_cold: *mut u16,
    pub delay_heap: *mut u16,
    pub first_due: *mut i64,
    pub part_key: *const CMaintPartKey,
    pub queued_tier: *mut u32,
    pub nevict: *mut u32,
    pub ndelay: *mut u32,
    pub nready_max: *mut u32,
    pub nready_age: *mut u32,
    pub db_dir_overflow: *mut u32,
    pub dbstate_active: *mut u32,
    pub nqueued: *mut u32,
    pub nclaimed: *mut u32,
    pub nqueued_building_fast: *const u32,
    pub rel_holds_active: *mut u32,
    pub naptime_ms: u32,
    pub max_workers: i32,
    pub max_derived_workers: i32,
}

#[inline]
pub const fn maint_kind_from_u8(kind: u8) -> MaintKind {
    match kind {
        0 => MaintKind::QuarantineMark,
        1 => MaintKind::SlabFlush,
        2 => MaintKind::PendDelFold,
        3 => MaintKind::CompactPart,
        4 => MaintKind::ScopeRefresh,
        5 => MaintKind::Bm25Merge,
        6 => MaintKind::SplitPart,
        7 => MaintKind::MergePart,
        8 => MaintKind::TailShrink,
        9 => MaintKind::TrackSeal,
        10 => MaintKind::DerivedRefresh,
        11 => MaintKind::CompactL2,
        12 => MaintKind::TrackProbe,
        _ => MaintKind::L0Settle,
    }
}

#[inline]
pub const fn slot_part_parallel(kind: u8, part_id: u64) -> bool {
    maint_kind_from_u8(kind).is_part_parallel(part_id)
}

impl HeapSlot for CMaintSlot {
    #[inline]
    fn heap_key(&self) -> (u32, i64, i64) {
        (self.score, self.enqueued_at, self.not_before)
    }

    #[inline]
    fn set_heap_pos(&mut self, kind: HeapKind, pos: u16) {
        match kind {
            HeapKind::Evict => self.evict_pos = pos,
            HeapKind::ReadyAge => self.age_pos = pos,
            HeapKind::ReadyMax | HeapKind::Delay => self.ready_pos = pos,
        }
    }
}

#[inline]
pub fn heap_cmp_slots(slots: &[CMaintSlot], kind: HeapKind, a: u16, b: u16) -> bool {
    heap_cmp_slot(slots, kind, a, b)
}

#[inline]
fn ready_heap_ptrs(view: &CMaintShmemView, cold: usize) -> (*mut u16, *mut u16) {
    if cold == 0 {
        (view.ready_max_hot, view.ready_age_hot)
    } else {
        (view.ready_max_cold, view.ready_age_cold)
    }
}

// ============================================================================
// 2. 4-Heap Index FFI (`src/core/maint/sched_index.c`)
// ============================================================================

pub extern "C" fn sift_maint_rel_bucket(db: u32, rel: u32) -> u32 {
    let k = (u64::from(db) << 32) | u64::from(rel);
    (fmix64(k) & ((SIFT_MAINT_REL_BUCKETS as u64) - 1)) as u32
}

/// Initialize all 4 heaps, hash bucket heads, and per-db directory metadata.
///
/// # Safety
/// `v` must point to a valid `CMaintShmemView` over locked `SiftMaintShmem`.
pub unsafe fn sift_rs_maint_idx_init(v: *const CMaintShmemView) {
    if v.is_null() {
        return;
    }
    // SAFETY: caller holds lock and `v` points to valid `SiftMaintShmem` arrays.
    unsafe {
        let view = &*v;
        *view.nevict = 0;
        *view.ndelay = 0;
        *view.nready_max = 0;
        *view.nready_max.add(1) = 0;
        *view.nready_age = 0;
        *view.nready_age.add(1) = 0;
        *view.db_dir_overflow = 0;
        *view.dbstate_active = 0;
        slice::from_raw_parts_mut(view.rel_head, SIFT_MAINT_REL_BUCKETS).fill(-1);
        slice::from_raw_parts_mut(view.db_dir_hash, SIFT_MAINT_DB_DIR_HASH).fill(-1);
        slice::from_raw_parts_mut(view.db_dir_free, SIFT_MAINT_DB_DIR_WORDS).fill(u64::MAX);
        slice::from_raw_parts_mut(view.dbstate_hash, SIFT_MAINT_DBSTATE_HASH).fill(-1);
        for d in slice::from_raw_parts_mut(view.db_dir, SIFT_MAINT_DB_DIR_CAP) {
            d.head = -1;
        }
    }
}

/// Insert slot `i` into `(db, rel)` dlist, `db_dir[d]` dlist (where `d` was acquired by C or `-1`),
/// eviction min-heap, and ready/delay heaps.
///
/// # Safety
/// `v` must be valid; `0 <= i < MAINT_SLOTS`; caller holds `m->lock` exclusively.
pub unsafe fn sift_rs_maint_idx_insert(v: *const CMaintShmemView, i: i32, db_dir_idx: i32) {
    if v.is_null() || i < 0 || (i as usize) >= MAINT_SLOTS {
        return;
    }
    let idx = i as usize;
    // SAFETY: caller holds `m->lock` exclusively and all view slices are valid.
    unsafe {
        let view = &*v;
        let slots = slice::from_raw_parts_mut(view.slot, MAINT_SLOTS);
        let db = slots[idx].db;
        let rel = slots[idx].rel;
        let tier = usize::from(slots[idx].tier).min(PacerTier::COUNT - 1);
        let cold = usize::from(tier > PacerTier::P1.index());
        let not_before = slots[idx].not_before;

        // Link into (db, rel) bucket dlist.
        let rb = sift_maint_rel_bucket(db, rel) as usize;
        let rel_head = slice::from_raw_parts_mut(view.rel_head, SIFT_MAINT_REL_BUCKETS);
        let old_head = rel_head[rb];
        slots[idx].rel_prev = -1;
        slots[idx].rel_next = old_head;
        if old_head >= 0 {
            slots[old_head as usize].rel_prev = i;
        }
        rel_head[rb] = i;

        // Link into per-db directory dlist.
        if db_dir_idx >= 0 && (db_dir_idx as usize) < SIFT_MAINT_DB_DIR_CAP {
            let dir = &mut *view.db_dir.add(db_dir_idx as usize);
            slots[idx].db_dir_idx = db_dir_idx as u16;
            slots[idx].db_prev = -1;
            slots[idx].db_next = dir.head;
            if dir.head >= 0 {
                slots[dir.head as usize].db_prev = i;
            }
            dir.head = i;
            dir.count += 1;
            if cold != 0 {
                dir.cold_count += 1;
            }
            dir.tier_count[tier] += 1;
        } else {
            slots[idx].db_dir_idx = SIFT_MAINT_NO_POS;
            slots[idx].db_prev = -1;
            slots[idx].db_next = -1;
            *view.db_dir_overflow += 1;
        }

        // Insert into eviction min-heap and ready/delay heaps.
        slots[idx].heap_flags = if cold != 0 { SIFT_HEAP_COLD } else { 0 };
        let evict_h = slice::from_raw_parts_mut(view.evict_heap, MAINT_SLOTS);
        heap_push_slice(slots, HeapKind::Evict, evict_h, &mut *view.nevict, i as u16);

        if not_before > 0 {
            slots[idx].heap_flags |= SIFT_HEAP_IN_DELAY;
            let delay_h = slice::from_raw_parts_mut(view.delay_heap, MAINT_SLOTS);
            heap_push_slice(slots, HeapKind::Delay, delay_h, &mut *view.ndelay, i as u16);
        } else {
            let (rmax_ptr, rage_ptr) = ready_heap_ptrs(view, cold);
            let rmax_h = slice::from_raw_parts_mut(rmax_ptr, MAINT_SLOTS);
            let rage_h = slice::from_raw_parts_mut(rage_ptr, MAINT_SLOTS);
            heap_push_slice(
                slots,
                HeapKind::ReadyMax,
                rmax_h,
                &mut *view.nready_max.add(cold),
                i as u16,
            );
            heap_push_slice(
                slots,
                HeapKind::ReadyAge,
                rage_h,
                &mut *view.nready_age.add(cold),
                i as u16,
            );
        }
    }
}

/// Remove slot `i` from `(db, rel)` dlist, `db_dir` dlist, and heaps.
/// Returns the `db_dir` index to release if its count dropped to 0, else `-1`.
///
/// # Safety
/// `v` must be valid; `0 <= i < MAINT_SLOTS`; caller holds `m->lock` exclusively.
pub unsafe fn sift_rs_maint_idx_remove(v: *const CMaintShmemView, i: i32) -> i32 {
    if v.is_null() || i < 0 || (i as usize) >= MAINT_SLOTS {
        return -1;
    }
    let idx = i as usize;
    // SAFETY: caller holds `m->lock` exclusively and all view slices are valid.
    unsafe {
        let view = &*v;
        let slots = slice::from_raw_parts_mut(view.slot, MAINT_SLOTS);
        let db = slots[idx].db;
        let rel = slots[idx].rel;
        let tier = usize::from(slots[idx].tier).min(PacerTier::COUNT - 1);
        let flags = slots[idx].heap_flags;
        let cold = usize::from((flags & SIFT_HEAP_COLD) != 0);

        // Unlink from (db, rel) bucket dlist.
        let rb = sift_maint_rel_bucket(db, rel) as usize;
        let rel_prev = slots[idx].rel_prev;
        let rel_next = slots[idx].rel_next;
        if rel_prev >= 0 {
            slots[rel_prev as usize].rel_next = rel_next;
        } else {
            *view.rel_head.add(rb) = rel_next;
        }
        if rel_next >= 0 {
            slots[rel_next as usize].rel_prev = rel_prev;
        }
        slots[idx].rel_prev = -1;
        slots[idx].rel_next = -1;

        // Unlink from per-db directory dlist.
        let mut release_dir = -1i32;
        let d_u16 = slots[idx].db_dir_idx;
        if d_u16 != SIFT_MAINT_NO_POS {
            let d = usize::from(d_u16);
            let dir = &mut *view.db_dir.add(d);
            let db_prev = slots[idx].db_prev;
            let db_next = slots[idx].db_next;
            if db_prev >= 0 {
                slots[db_prev as usize].db_next = db_next;
            } else {
                dir.head = db_next;
            }
            if db_next >= 0 {
                slots[db_next as usize].db_prev = db_prev;
            }
            dir.count = dir.count.saturating_sub(1);
            if cold != 0 {
                dir.cold_count = dir.cold_count.saturating_sub(1);
            }
            dir.tier_count[tier] = dir.tier_count[tier].saturating_sub(1);
            if dir.count == 0 {
                release_dir = d as i32;
            }
            slots[idx].db_dir_idx = SIFT_MAINT_NO_POS;
            slots[idx].db_prev = -1;
            slots[idx].db_next = -1;
        } else if *view.db_dir_overflow > 0 {
            *view.db_dir_overflow -= 1;
        }

        // Remove from eviction heap and ready/delay heaps.
        let evict_pos = usize::from(slots[idx].evict_pos);
        let ready_pos = usize::from(slots[idx].ready_pos);
        let age_pos = usize::from(slots[idx].age_pos);
        let evict_h = slice::from_raw_parts_mut(view.evict_heap, MAINT_SLOTS);
        heap_remove_slice(
            slots,
            HeapKind::Evict,
            evict_h,
            &mut *view.nevict,
            evict_pos,
        );

        if (flags & SIFT_HEAP_IN_DELAY) != 0 {
            let delay_h = slice::from_raw_parts_mut(view.delay_heap, MAINT_SLOTS);
            heap_remove_slice(
                slots,
                HeapKind::Delay,
                delay_h,
                &mut *view.ndelay,
                ready_pos,
            );
        } else {
            let (rmax_ptr, rage_ptr) = ready_heap_ptrs(view, cold);
            let rmax_h = slice::from_raw_parts_mut(rmax_ptr, MAINT_SLOTS);
            let rage_h = slice::from_raw_parts_mut(rage_ptr, MAINT_SLOTS);
            heap_remove_slice(
                slots,
                HeapKind::ReadyMax,
                rmax_h,
                &mut *view.nready_max.add(cold),
                ready_pos,
            );
            heap_remove_slice(
                slots,
                HeapKind::ReadyAge,
                rage_h,
                &mut *view.nready_age.add(cold),
                age_pos,
            );
        }
        slots[idx].heap_flags = 0;
        release_dir
    }
}

/// Return lowest-priority evictable victim strictly below `score` (`QuarantineMark` never evicted).
///
/// # Safety
/// `v` must be valid; caller holds `m->lock`.
pub unsafe fn sift_rs_maint_evict_victim(v: *const CMaintShmemView, score: u32) -> i32 {
    if v.is_null() {
        return -1;
    }
    // SAFETY: caller holds `m->lock` and `v` is valid.
    unsafe {
        let view = &*v;
        if *view.nevict == 0 {
            return -1;
        }
        let victim = *view.evict_heap as usize;
        let s = &*view.slot.add(victim);
        if s.kind == MaintKind::QuarantineMark as u8 {
            return -1;
        }
        if s.score < score { victim as i32 } else { -1 }
    }
}

// ============================================================================
// 3. Tail Shrink Cursors & Clean-Relation Stamps (`src/core/maint/sched_tail.c`)
// ============================================================================

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTailCursor {
    pub key: [u8; SIFT_BOUND_BYTES],
    pub cycle_hw: u32,
    pub stalls: u16,
    pub progress: bool,
    pub _pad: u8,
}

impl Default for CTailCursor {
    fn default() -> Self {
        Self {
            key: [0u8; SIFT_BOUND_BYTES],
            cycle_hw: 0,
            stalls: 0,
            progress: false,
            _pad: 0,
        }
    }
}

impl CTailCursor {
    #[inline]
    fn is_running(&self) -> bool {
        self.key[0] != 0 || self.progress || self.stalls > 0
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintTailSlot {
    pub db: u32,
    pub rel: u32,
    pub cursor: CTailCursor,
}

/// Exact 80-byte mirror of `SiftMaintCleanStamp`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintCleanStamp {
    pub db: u32,
    pub spc: u32,
    pub relnum: u32,
    pub high_water: u32,
    pub manifest_version: u64,
    pub next_gen: u64,
    pub scope_dir_gen: u64,
    pub tier_dir_gen: u64,
    pub reusable_blocks: u64,
    pub hot_cut: i64,
    pub state_flags: u32,
    pub npartitions: u32,
    pub meta_free: u32,
    pub has_hot_parts: bool,
    pub _pad: [u8; 3],
}

/// Lookup tail cursor for `(db, rel)` in SHM `tail[64]`.
///
/// # Safety
/// `slots` holds `MAINT_TAIL_CURSORS_CAP` entries; `out` is writable.
pub unsafe fn sift_rs_maint_tail_get(
    slots: *const CMaintTailSlot,
    db: u32,
    rel: u32,
    out: *mut CTailCursor,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: `out` is writable.
    unsafe { *out = CTailCursor::default() };
    if slots.is_null() {
        return;
    }
    // SAFETY: caller holds `m->lock` and `slots` holds 64 entries.
    let arr = unsafe { slice::from_raw_parts(slots, MAINT_TAIL_CURSORS_CAP) };
    if let Some(found) = arr.iter().find(|s| s.rel == rel && s.db == db) {
        // SAFETY: `out` validated non-null.
        unsafe { *out = found.cursor };
    }
}

/// Store or clear tail cursor for `(db, rel)` in SHM `tail[64]`.
///
/// # Safety
/// `slots` holds `MAINT_TAIL_CURSORS_CAP` entries; `tail_next` and `cursor` are valid.
pub unsafe fn sift_rs_maint_tail_set(
    slots: *mut CMaintTailSlot,
    tail_next: *mut u32,
    db: u32,
    rel: u32,
    cursor: *const CTailCursor,
) {
    if slots.is_null() || tail_next.is_null() || cursor.is_null() {
        return;
    }
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let cur = *cursor;
        let running = cur.is_running();
        let arr = slice::from_raw_parts_mut(slots, MAINT_TAIL_CURSORS_CAP);
        let idx = arr
            .iter()
            .position(|s| s.rel == rel && s.db == db)
            .or_else(|| {
                if !running {
                    return None;
                }
                arr.iter()
                    .position(|s| s.rel == 0 && s.db == 0)
                    .or_else(|| {
                        let next = *tail_next as usize;
                        *tail_next = tail_next.read().wrapping_add(1);
                        Some(next % MAINT_TAIL_CURSORS_CAP)
                    })
            });
        if let Some(i) = idx {
            arr[i] = if running {
                CMaintTailSlot {
                    db,
                    rel,
                    cursor: cur,
                }
            } else {
                CMaintTailSlot::default()
            };
        }
    }
}

struct LocalCleanRing {
    slots: [CMaintCleanStamp; CLEAN_LOCAL_SLOTS],
    next: u32,
}

thread_local! {
    static LOCAL_CLEAN: RefCell<LocalCleanRing> = RefCell::new(LocalCleanRing {
        slots: [CMaintCleanStamp::default(); CLEAN_LOCAL_SLOTS],
        next: 0,
    });
}

/// Lookup clean-relation stamp in SHM `clean[256]` (or backend-local 32-slot ring when `slots == NULL`).
///
/// # Safety
/// When `slots` is non-null, it holds `MAINT_CLEAN_SLOTS_CAP` entries and caller holds `m->lock`.
pub unsafe fn sift_rs_maint_clean_get(
    slots: *const CMaintCleanStamp,
    db: u32,
    spc: u32,
    relnum: u32,
    out: *mut CMaintCleanStamp,
) -> bool {
    if relnum == 0 || out.is_null() {
        return false;
    }
    let _ = (CleanStamp::default(), MAX_WORKERS);
    if slots.is_null() {
        return LOCAL_CLEAN.with(|cell| {
            let ring = cell.borrow();
            if let Some(s) = ring
                .slots
                .iter()
                .find(|s| s.relnum == relnum && s.db == db && s.spc == spc)
            {
                // SAFETY: `out` validated non-null.
                unsafe { *out = *s };
                return true;
            }
            false
        });
    }
    // SAFETY: caller holds `m->lock` and `slots` holds 256 entries.
    let arr = unsafe { slice::from_raw_parts(slots, MAINT_CLEAN_SLOTS_CAP) };
    if let Some(s) = arr
        .iter()
        .find(|s| s.relnum == relnum && s.db == db && s.spc == spc)
    {
        // SAFETY: `out` validated non-null.
        unsafe { *out = *s };
        return true;
    }
    false
}

/// Store clean-relation stamp into SHM `clean[256]` (or backend-local 32-slot ring when `slots == NULL`).
///
/// # Safety
/// When `slots` is non-null, it holds `MAINT_CLEAN_SLOTS_CAP` entries, `clean_next` is valid, and caller holds `m->lock`.
pub unsafe fn sift_rs_maint_clean_set(
    slots: *mut CMaintCleanStamp,
    clean_next: *mut u32,
    stamp: *const CMaintCleanStamp,
) {
    if stamp.is_null() {
        return;
    }
    // SAFETY: `stamp` validated non-null.
    let st = unsafe { *stamp };
    if st.relnum == 0 {
        return;
    }
    if slots.is_null() {
        LOCAL_CLEAN.with(|cell| {
            let mut ring = cell.borrow_mut();
            let idx = ring
                .slots
                .iter()
                .position(|s| s.relnum == st.relnum && s.db == st.db && s.spc == st.spc)
                .or_else(|| {
                    ring.slots
                        .iter()
                        .position(|s| s.relnum == 0 && s.db == 0 && s.spc == 0)
                })
                .unwrap_or_else(|| {
                    let pos = (ring.next as usize) % CLEAN_LOCAL_SLOTS;
                    ring.next = ring.next.wrapping_add(1);
                    pos
                });
            ring.slots[idx] = st;
        });
        return;
    }
    if clean_next.is_null() {
        return;
    }
    // SAFETY: caller holds `m->lock` exclusively and `slots` holds 256 entries.
    unsafe {
        let arr = slice::from_raw_parts_mut(slots, MAINT_CLEAN_SLOTS_CAP);
        let idx = arr
            .iter()
            .position(|s| s.relnum == st.relnum && s.db == st.db && s.spc == st.spc)
            .or_else(|| {
                arr.iter()
                    .position(|s| s.relnum == 0 && s.db == 0 && s.spc == 0)
            })
            .unwrap_or_else(|| {
                let pos = (*clean_next as usize) % MAINT_CLEAN_SLOTS_CAP;
                *clean_next = (*clean_next).wrapping_add(1);
                pos
            });
        arr[idx] = st;
    }
}
