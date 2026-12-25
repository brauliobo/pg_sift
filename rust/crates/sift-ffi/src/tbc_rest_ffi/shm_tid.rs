//! Live C-ABI cutover for TID vblock leases (`src/core/shm/lease.c` + `src/core/shm/tid_dyn.c`, deleted).

pub(crate) use crate::r3_core_ffi::crt::shm_host::{
    sift_shm_host_interrupts_pending, sift_shm_host_loc_hash, sift_shm_host_my_procno,
    sift_shm_host_tid_dyn_area, sift_shm_host_tid_dyn_note_bytes, sift_shm_host_tid_dyn_ready,
    sift_shm_host_tid_dyn_shard_view, sift_shm_host_tid_idx_view, sift_shm_host_tid_table_view,
    sift_shm_host_usleep_10,
};
use crate::tbc_rest_ffi::quar_qset::INVALID_DSA_POINTER;
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sift_shm::RelFileLocator;

use super::shm_lease::sift_lease_vblock_cursor;

const SIFT_SHM_MANIFEST_SLOTS: usize = 8192;
pub(crate) const SIFT_SHM_TID_LEASES: usize = 4096;
const SIFT_SHM_TID_UNLEASED: usize = 4096;
const SIFT_TID_LEASE_CLAIMING: u32 = u32::MAX;
const SIFT_TID_LEASE_IDLE: u32 = 1u32 << 30;
const SIFT_TID_SHARDS: usize = 128;
const SIFT_TID_PER_SHARD: usize = SIFT_SHM_TID_LEASES / SIFT_TID_SHARDS;
const SIFT_UNLEASED_CAP: usize = 1024;
const SIFT_TID_DYN_SHARDS: usize = 128;
const SIFT_TID_DYN_MAX_CHUNKS: usize = 32;
const SIFT_TID_DYN_CHUNK_SLOTS: usize = 64;

#[repr(C, align(128))]
#[derive(Debug)]
pub struct CShmTidLease {
    pub owner: AtomicU32,
    pub locator: RelFileLocator,
    pub lo: AtomicU64,
    pub seq: AtomicU64,
}

const _: () = assert!(size_of::<CShmTidLease>() == 128);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnleasedEntry {
    pub locator: RelFileLocator,
    pub count: u32,
}

const _: () = assert!(size_of::<CUnleasedEntry>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTidTableView {
    pub vm_changes: *mut AtomicU64,
    pub vm_changes_stride: usize,
    pub unleased: *mut AtomicU32,
    pub lease: *mut CShmTidLease,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTidIdxView {
    pub overflow: *mut AtomicU32,
    pub home_shard: *mut AtomicU32,
    pub unleased_lock: *mut c_void,
    pub unleased_total: *mut AtomicU32,
    pub unleased_overflow: *mut AtomicU32,
    pub unleased_used: *mut u32,
    pub unleased: *mut CUnleasedEntry,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTidDynShardView {
    pub grow_lock: *mut c_void,
    pub nchunks: *mut AtomicU32,
    pub chunk_dp: *mut AtomicU64,
}

thread_local! {
    static DYN_TEST_DISABLED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_tid_dyn_test_disable(disable: bool) {
    DYN_TEST_DISABLED.with(|c| c.set(disable));
}

#[inline]
fn loc_eq(a: RelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

#[inline]
const fn slot_is_idle(owner: u32) -> bool {
    owner != SIFT_TID_LEASE_CLAIMING && (owner & SIFT_TID_LEASE_IDLE) != 0
}

#[inline]
unsafe fn load_loc_relaxed(p: *const RelFileLocator) -> RelFileLocator {
    // SAFETY: `RelFileLocator` is 3 aligned `u32`s.
    unsafe {
        let a = p.cast::<AtomicU32>();
        RelFileLocator {
            spc_oid: (*a).load(Ordering::Relaxed),
            db_oid: (*a.add(1)).load(Ordering::Relaxed),
            rel_number: (*a.add(2)).load(Ordering::Relaxed),
        }
    }
}

#[inline]
unsafe fn store_loc_relaxed(p: *mut RelFileLocator, loc: RelFileLocator) {
    // SAFETY: `RelFileLocator` is 3 aligned `u32`s.
    unsafe {
        let a = p.cast::<AtomicU32>();
        (*a).store(loc.spc_oid, Ordering::Relaxed);
        (*a.add(1)).store(loc.db_oid, Ordering::Relaxed);
        (*a.add(2)).store(loc.rel_number, Ordering::Relaxed);
    }
}

#[inline]
unsafe fn slot_reserve(l: *mut CShmTidLease, expected: u32) -> bool {
    // SAFETY: CAS claims `l->owner` from `expected` to `CLAIMING`.
    unsafe {
        (*l).owner.load(Ordering::Relaxed) == expected
            && (*l)
                .owner
                .compare_exchange(
                    expected,
                    SIFT_TID_LEASE_CLAIMING,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
    }
}

#[inline]
unsafe fn slot_publish(l: *mut CShmTidLease, loc: *const RelFileLocator, seq: *mut u64) {
    // SAFETY: caller exclusively owns `l` (`owner == CLAIMING`).
    unsafe {
        let next_seq = (*l).seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        *seq = next_seq;
        store_loc_relaxed(&mut (*l).locator, *loc);
        (*l).lo.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        (*l).owner.store(
            (sift_shm_host_my_procno() as u32).wrapping_add(1),
            Ordering::Relaxed,
        );
    }
}

#[inline]
unsafe fn slot_retire(l: *mut CShmTidLease) {
    // SAFETY: caller exclusively owns `l` (`owner == CLAIMING`).
    unsafe {
        fence(Ordering::Release);
        (*l).owner.store(0, Ordering::Relaxed);
    }
}

#[derive(Eq, PartialEq)]
enum SlotObs {
    Done,
    Retry,
    IdleClaimed,
}

unsafe fn slot_observe(l: *mut CShmTidLease, loc: RelFileLocator, floor: &mut u64) -> SlotObs {
    // SAFETY: lock-free seqlock observation of a `SiftShmTidLease` slot.
    unsafe {
        let seq = (*l).seq.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let owner = (*l).owner.load(Ordering::Relaxed);
        if owner == 0 {
            return SlotObs::Done;
        }
        fence(Ordering::Acquire);
        let mine = loc_eq(load_loc_relaxed(&(*l).locator), loc);
        let lo = (*l).lo.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if owner == SIFT_TID_LEASE_CLAIMING || (*l).seq.load(Ordering::Relaxed) != seq {
            return SlotObs::Retry;
        }
        if mine && slot_is_idle(owner) {
            if (*l)
                .owner
                .compare_exchange(
                    owner,
                    SIFT_TID_LEASE_CLAIMING,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_err()
            {
                return SlotObs::Retry;
            }
            return SlotObs::IdleClaimed;
        }
        if mine {
            *floor = (*floor).min(lo);
        }
        SlotObs::Done
    }
}

#[inline]
fn dyn_slot_handle(sh: u32, chunk: u32, idx: u32) -> i32 {
    (SIFT_SHM_TID_LEASES as u32
        + (sh * (SIFT_TID_DYN_MAX_CHUNKS as u32) + chunk) * (SIFT_TID_DYN_CHUNK_SLOTS as u32)
        + idx) as i32
}

#[inline]
unsafe fn dyn_chunk_ptr(a: *mut c_void, dp: u64) -> *mut CShmTidLease {
    // SAFETY: DSA chunk allocation is sized with `+ 128` bytes for 128-byte alignment.
    let addr = unsafe { sift_shm_host_dsa_addr(a, dp) } as usize;
    ((addr + 127) & !127) as *mut CShmTidLease
}

unsafe fn dyn_probe_chunk(
    chunk: *mut CShmTidLease,
    sh: u32,
    k: u32,
    off: u32,
    loc: *const RelFileLocator,
    seq: *mut u64,
) -> i32 {
    // SAFETY: `chunk` holds `SIFT_TID_DYN_CHUNK_SLOTS` initialized leases.
    unsafe {
        for i in 0..(SIFT_TID_DYN_CHUNK_SLOTS as u32) {
            let idx = (off + i) & ((SIFT_TID_DYN_CHUNK_SLOTS as u32) - 1);
            let l = chunk.add(idx as usize);
            let owner = (*l).owner.load(Ordering::Relaxed);
            if (owner == 0 || slot_is_idle(owner)) && slot_reserve(l, owner) {
                slot_publish(l, loc, seq);
                return dyn_slot_handle(sh, k, idx);
            }
        }
        -1
    }
}

unsafe fn dyn_shard_view(sh: u32) -> CTidDynShardView {
    let mut sv = core::mem::MaybeUninit::<CTidDynShardView>::zeroed();
    // SAFETY: `sh < SIFT_TID_DYN_SHARDS`.
    unsafe {
        sift_shm_host_tid_dyn_shard_view(sh, sv.as_mut_ptr());
        sv.assume_init()
    }
}

/// # Safety
/// `loc` and `seq` must be valid.
pub(crate) unsafe fn sift_tid_dyn_acquire(
    sh: u32,
    loc: *const RelFileLocator,
    seq: *mut u64,
) -> i32 {
    if DYN_TEST_DISABLED.with(Cell::get) || (sh as usize) >= SIFT_TID_DYN_SHARDS {
        return -1;
    }
    // SAFETY: attaches dynamic TID DSA area and probes/grows shard `sh`.
    unsafe {
        let a = sift_shm_host_tid_dyn_area(true);
        if a.is_null() {
            return -1;
        }
        let sv = dyn_shard_view(sh);
        let off = ((sift_shm_host_my_procno() as u32).wrapping_mul(7))
            & ((SIFT_TID_DYN_CHUNK_SLOTS as u32) - 1);

        let nc = (*sv.nchunks).load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        for k in 0..nc {
            let dp = (*sv.chunk_dp.add(k as usize)).load(Ordering::Relaxed);
            if dp == INVALID_DSA_POINTER {
                continue;
            }
            let slot = dyn_probe_chunk(dyn_chunk_ptr(a, dp), sh, k, off, loc, seq);
            if slot >= 0 {
                return slot;
            }
        }

        sift_shm_host_lwlock_acq(sv.grow_lock, true);
        let nc2 = (*sv.nchunks).load(Ordering::Relaxed);
        if nc2 > 0 {
            let dp = (*sv.chunk_dp.add((nc2 - 1) as usize)).load(Ordering::Relaxed);
            if dp != INVALID_DSA_POINTER {
                let slot = dyn_probe_chunk(dyn_chunk_ptr(a, dp), sh, nc2 - 1, off, loc, seq);
                if slot >= 0 {
                    sift_shm_host_lwlock_rel(sv.grow_lock);
                    return slot;
                }
            }
        }
        if (nc2 as usize) < SIFT_TID_DYN_MAX_CHUNKS {
            let bytes = SIFT_TID_DYN_CHUNK_SLOTS * size_of::<CShmTidLease>() + 128;
            let dp = sift_shm_host_dsa_alloc_zero_nooom(a, bytes);
            if dp != INVALID_DSA_POINTER {
                let chunk = dyn_chunk_ptr(a, dp);
                for i in 0..SIFT_TID_DYN_CHUNK_SLOTS {
                    let l = chunk.add(i);
                    (*l).owner.store(0, Ordering::Relaxed);
                    (*l).lo.store(0, Ordering::Relaxed);
                    (*l).seq.store(0, Ordering::Relaxed);
                }
                (*chunk).locator = *loc;
                (*chunk).seq.store(1, Ordering::Relaxed);
                (*chunk).owner.store(
                    (sift_shm_host_my_procno() as u32).wrapping_add(1),
                    Ordering::Relaxed,
                );
                *seq = 1;
                (*sv.chunk_dp.add(nc2 as usize)).store(dp, Ordering::Relaxed);
                fence(Ordering::Release);
                (*sv.nchunks).store(nc2 + 1, Ordering::Relaxed);
                sift_shm_host_lwlock_rel(sv.grow_lock);
                sift_shm_host_tid_dyn_note_bytes(a);
                return dyn_slot_handle(sh, nc2, 0);
            }
        }
        sift_shm_host_lwlock_rel(sv.grow_lock);
        -1
    }
}

pub(crate) fn sift_tid_dyn_slot(slot: i32) -> *mut CShmTidLease {
    if (slot as usize) < SIFT_SHM_TID_LEASES {
        return ptr::null_mut();
    }
    // SAFETY: decodes dynamic slot index and resolves DSA address.
    unsafe {
        let a = sift_shm_host_tid_dyn_area(false);
        if a.is_null() {
            return ptr::null_mut();
        }
        let mut rel = (slot as usize) - SIFT_SHM_TID_LEASES;
        let idx = rel % SIFT_TID_DYN_CHUNK_SLOTS;
        rel /= SIFT_TID_DYN_CHUNK_SLOTS;
        let chunk = rel % SIFT_TID_DYN_MAX_CHUNKS;
        let sh = rel / SIFT_TID_DYN_MAX_CHUNKS;
        if sh >= SIFT_TID_DYN_SHARDS {
            return ptr::null_mut();
        }
        let sv = dyn_shard_view(sh as u32);
        let dp = (*sv.chunk_dp.add(chunk)).load(Ordering::Relaxed);
        if dp == INVALID_DSA_POINTER {
            return ptr::null_mut();
        }
        dyn_chunk_ptr(a, dp).add(idx)
    }
}

/// # Safety
/// `loc` and `floor` must be valid.
pub unsafe extern "C" fn sift_tid_dyn_scan_floor(
    sh: u32,
    loc: *const RelFileLocator,
    floor: *mut u64,
) {
    // SAFETY: scans dynamic chunks of shard `sh`, failing closed (`*floor = 0`) if unavailable.
    unsafe {
        if !sift_shm_host_tid_dyn_ready() || (sh as usize) >= SIFT_TID_DYN_SHARDS {
            *floor = 0;
            return;
        }
        let sv = dyn_shard_view(sh);
        let nc = (*sv.nchunks).load(Ordering::Relaxed);
        if nc == 0 {
            return;
        }
        if (nc as usize) > SIFT_TID_DYN_MAX_CHUNKS {
            *floor = 0;
            return;
        }
        fence(Ordering::Acquire);
        let a = sift_shm_host_tid_dyn_area(false);
        if a.is_null() {
            *floor = 0;
            return;
        }
        let target = *loc;
        for k in 0..(nc as usize) {
            let dp = (*sv.chunk_dp.add(k)).load(Ordering::Relaxed);
            if dp == INVALID_DSA_POINTER {
                *floor = 0;
                return;
            }
            let chunk = dyn_chunk_ptr(a, dp);
            for i in 0..SIFT_TID_DYN_CHUNK_SLOTS {
                let l = chunk.add(i);
                let mut spins = 0u32;
                loop {
                    match slot_observe(l, target, &mut *floor) {
                        SlotObs::Retry => {
                            sift_shm_host_backoff_no_cfi(&mut spins);
                        }
                        SlotObs::IdleClaimed => {
                            slot_retire(l);
                            break;
                        }
                        SlotObs::Done => break,
                    }
                }
            }
        }
    }
}

// ============================================================================
// Inline TID vblock leases + Unleased table + VM change counters
// ============================================================================

unsafe fn tid_table_view() -> Option<CTidTableView> {
    let mut tv = core::mem::MaybeUninit::<CTidTableView>::zeroed();
    // SAFETY: returns false if `sift_shm_registry()` is NULL.
    unsafe {
        if sift_shm_host_tid_table_view(tv.as_mut_ptr()) {
            Some(tv.assume_init())
        } else {
            None
        }
    }
}

unsafe fn tid_idx_view() -> Option<CTidIdxView> {
    let mut iv = core::mem::MaybeUninit::<CTidIdxView>::zeroed();
    // SAFETY: returns false if `lease_registry()` is NULL.
    unsafe {
        if sift_shm_host_tid_idx_view(iv.as_mut_ptr()) {
            Some(iv.assume_init())
        } else {
            None
        }
    }
}

unsafe fn tid_clear_overflow_locked(iv: Option<&CTidIdxView>, slot: usize) {
    if let Some(idx) = iv {
        // SAFETY: `slot < SIFT_SHM_TID_LEASES`.
        unsafe {
            let old_home = (*idx.home_shard.add(slot)).swap(0, Ordering::AcqRel);
            if old_home > 0 {
                (*idx.overflow.add((old_home - 1) as usize)).fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

unsafe fn lease_claim(
    tv: &CTidTableView,
    iv: Option<&CTidIdxView>,
    at: usize,
    expected: u32,
    loc: *const RelFileLocator,
    home_tag: u32,
    seq: *mut u64,
) -> bool {
    // SAFETY: `at < SIFT_SHM_TID_LEASES`.
    unsafe {
        let l = tv.lease.add(at);
        if !slot_reserve(l, expected) {
            return false;
        }
        tid_clear_overflow_locked(iv, at);
        if let Some(idx) = iv
            && home_tag > 0
        {
            (*idx.home_shard.add(at)).store(home_tag, Ordering::Relaxed);
        }
        slot_publish(l, loc, seq);
        true
    }
}

/// # Safety
/// `locator` and `seq` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_tid_lease_acquire(
    locator: *const RelFileLocator,
    seq: *mut u64,
) -> i32 {
    // SAFETY: probes home shard inline slots, then dynamic DSA chunks, then cross-shard spill.
    unsafe {
        let Some(tv) = tid_table_view() else {
            return -1;
        };
        let iv = tid_idx_view();
        let sh = (sift_shm_host_loc_hash(locator) as usize) & (SIFT_TID_SHARDS - 1);
        let base = sh * SIFT_TID_PER_SHARD;
        let off = ((sift_shm_host_my_procno() as usize).wrapping_mul(7)) & (SIFT_TID_PER_SHARD - 1);
        for i in 0..SIFT_TID_PER_SHARD {
            let at = base + ((off + i) & (SIFT_TID_PER_SHARD - 1));
            let owner = (*tv.lease.add(at)).owner.load(Ordering::Relaxed);
            if (owner == 0 || slot_is_idle(owner))
                && lease_claim(&tv, iv.as_ref(), at, owner, locator, 0, seq)
            {
                return at as i32;
            }
        }
        let dyn_slot = sift_tid_dyn_acquire(sh as u32, locator, seq);
        if dyn_slot >= 0 {
            return dyn_slot;
        }
        if let Some(ref idx) = iv {
            (*idx.overflow.add(sh)).fetch_add(1, Ordering::Relaxed);
        }
        for i in SIFT_TID_PER_SHARD..SIFT_SHM_TID_LEASES {
            let at = (base + off + i) & (SIFT_SHM_TID_LEASES - 1);
            let owner = (*tv.lease.add(at)).owner.load(Ordering::Relaxed);
            let in_home = (at / SIFT_TID_PER_SHARD) == sh;
            let tag = if in_home { 0 } else { (sh + 1) as u32 };
            if (owner == 0 || slot_is_idle(owner))
                && lease_claim(&tv, iv.as_ref(), at, owner, locator, tag, seq)
            {
                if in_home && let Some(ref idx) = iv {
                    (*idx.overflow.add(sh)).fetch_sub(1, Ordering::Relaxed);
                }
                return at as i32;
            }
        }
        if let Some(ref idx) = iv {
            (*idx.overflow.add(sh)).fetch_sub(1, Ordering::Relaxed);
        }
        -1
    }
}

unsafe fn tid_lease_ptr(slot: i32) -> *mut CShmTidLease {
    if slot < 0 {
        return ptr::null_mut();
    }
    if (slot as usize) < SIFT_SHM_TID_LEASES {
        // SAFETY: `slot < SIFT_SHM_TID_LEASES`.
        unsafe { tid_table_view().map_or(ptr::null_mut(), |tv| tv.lease.add(slot as usize)) }
    } else {
        sift_tid_dyn_slot(slot)
    }
}

pub(crate) fn sift_shm_tid_lease_set(slot: i32, lo: u64) {
    // SAFETY: updates atomic `lo` on slot if valid.
    unsafe {
        let l = tid_lease_ptr(slot);
        if !l.is_null() {
            (*l).lo.store(lo, Ordering::Relaxed);
        }
    }
}

pub(crate) fn sift_shm_tid_lease_idle(slot: i32) {
    // SAFETY: marks owned slot idle.
    unsafe {
        let l = tid_lease_ptr(slot);
        if !l.is_null() {
            let owner = ((sift_shm_host_my_procno() as u32).wrapping_add(1)) | SIFT_TID_LEASE_IDLE;
            (*l).owner.store(owner, Ordering::Relaxed);
        }
    }
}

pub(crate) fn sift_shm_tid_lease_wake(slot: i32, seq: u64) -> bool {
    // SAFETY: CAS wakes idle slot if `seq` still matches.
    unsafe {
        let l = tid_lease_ptr(slot);
        if l.is_null() || (*l).seq.load(Ordering::Relaxed) != seq {
            return false;
        }
        let active = (sift_shm_host_my_procno() as u32).wrapping_add(1);
        let idle = active | SIFT_TID_LEASE_IDLE;
        (*l).owner
            .compare_exchange(idle, active, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_shm_tid_lease_release(slot: i32, seq: u64) {
    // SAFETY: transitions owned active or idle slot to `CLAIMING` then retires it.
    unsafe {
        let l = tid_lease_ptr(slot);
        if l.is_null() || (*l).seq.load(Ordering::Relaxed) != seq {
            return;
        }
        let active = (sift_shm_host_my_procno() as u32).wrapping_add(1);
        let idle = active | SIFT_TID_LEASE_IDLE;
        if (*l)
            .owner
            .compare_exchange(
                active,
                SIFT_TID_LEASE_CLAIMING,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_err()
            && (*l)
                .owner
                .compare_exchange(
                    idle,
                    SIFT_TID_LEASE_CLAIMING,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_err()
        {
            return;
        }
        if (slot as usize) < SIFT_SHM_TID_LEASES {
            let iv = tid_idx_view();
            tid_clear_overflow_locked(iv.as_ref(), slot as usize);
        }
        slot_retire(l);
    }
}

unsafe fn unleased_slot(loc: *const RelFileLocator) -> usize {
    // SAFETY: `loc` is valid.
    (unsafe { sift_shm_host_loc_hash(loc) } as usize) & (SIFT_UNLEASED_CAP - 1)
}

unsafe fn unleased_delete_at(entries: *mut CUnleasedEntry, mut empty: usize) {
    let mask = SIFT_UNLEASED_CAP - 1;
    let mut cur = (empty + 1) & mask;
    // SAFETY: caller holds `unleased_lock` exclusively.
    unsafe {
        for _ in 0..mask {
            if (*entries.add(cur)).count == 0 {
                break;
            }
            let home = unleased_slot(&(*entries.add(cur)).locator);
            if ((cur.wrapping_sub(home)) & mask) >= ((cur.wrapping_sub(empty)) & mask) {
                *entries.add(empty) = *entries.add(cur);
                (*entries.add(cur)).count = 0;
                empty = cur;
            }
            cur = (cur + 1) & mask;
        }
        *entries.add(empty) = CUnleasedEntry::default();
    }
}

unsafe fn unleased_probe(
    entries: *const CUnleasedEntry,
    loc: *const RelFileLocator,
    pos: &mut usize,
) -> bool {
    let mask = SIFT_UNLEASED_CAP - 1;
    // SAFETY: caller holds `unleased_lock`.
    unsafe {
        let target = *loc;
        let mut p = unleased_slot(loc);
        for _ in 0..SIFT_UNLEASED_CAP {
            let e = &*entries.add(p);
            if e.count == 0 || loc_eq(e.locator, target) {
                *pos = p;
                return e.count != 0;
            }
            p = (p + 1) & mask;
        }
        *pos = SIFT_UNLEASED_CAP;
        false
    }
}

/// # Safety
/// `locator` must point to a valid `RelFileLocator`.
pub(crate) unsafe fn sift_shm_tid_unleased(locator: *const RelFileLocator, delta: i32) -> bool {
    // SAFETY: updates exact per-relation unleased counter under `unleased_lock`.
    unsafe {
        let Some(tv) = tid_table_view() else {
            return false;
        };
        let Some(iv) = tid_idx_view() else {
            let b = (sift_shm_host_loc_hash(locator) as usize) % SIFT_SHM_TID_UNLEASED;
            (*tv.unleased.add(b)).fetch_add(delta as u32, Ordering::Relaxed);
            return true;
        };
        sift_shm_host_lwlock_acq(iv.unleased_lock, true);
        let mut p = 0usize;
        let found = unleased_probe(iv.unleased, locator, &mut p);
        if delta > 0 {
            let add = delta as u32;
            if found
                || (p < SIFT_UNLEASED_CAP && (*iv.unleased_used as usize) < SIFT_UNLEASED_CAP - 1)
            {
                if !found {
                    *iv.unleased_used += 1;
                }
                (*iv.unleased.add(p)).locator = *locator;
                (*iv.unleased.add(p)).count += add;
            } else {
                (*iv.unleased_overflow).fetch_add(add, Ordering::Relaxed);
            }
            (*iv.unleased_total).fetch_add(add, Ordering::Relaxed);
        } else if delta < 0 {
            let sub = delta.unsigned_abs();
            if found {
                let e = &mut *iv.unleased.add(p);
                e.count = e.count.saturating_sub(sub);
                if e.count == 0 {
                    unleased_delete_at(iv.unleased, p);
                    *iv.unleased_used -= 1;
                }
            } else if (*iv.unleased_overflow).load(Ordering::Relaxed) >= sub {
                (*iv.unleased_overflow).fetch_sub(sub, Ordering::Relaxed);
            }
            (*iv.unleased_total).fetch_sub(sub, Ordering::Relaxed);
        }
        sift_shm_host_lwlock_rel(iv.unleased_lock);
        true
    }
}

unsafe fn unleased_has_exact(iv: &CTidIdxView, locator: *const RelFileLocator) -> bool {
    // SAFETY: checks fast atomic counters then probes under shared `unleased_lock`.
    unsafe {
        if (*iv.unleased_total).load(Ordering::Relaxed) == 0 {
            return false;
        }
        if (*iv.unleased_overflow).load(Ordering::Relaxed) > 0 {
            return true;
        }
        sift_shm_host_lwlock_acq(iv.unleased_lock, false);
        let mut p = 0usize;
        let hit = unleased_probe(iv.unleased, locator, &mut p);
        sift_shm_host_lwlock_rel(iv.unleased_lock);
        hit
    }
}

unsafe fn tid_floor_scan_slot(
    tv: &CTidTableView,
    iv: Option<&CTidIdxView>,
    i: usize,
    loc: RelFileLocator,
    floor: &mut u64,
    interrupted: &mut bool,
) {
    // SAFETY: `i < SIFT_SHM_TID_LEASES`.
    unsafe {
        let l = tv.lease.add(i);
        let mut spins = 0u32;
        loop {
            match slot_observe(l, loc, floor) {
                SlotObs::Retry => {
                    if sift_shm_host_interrupts_pending() {
                        *interrupted = true;
                        return;
                    }
                    sift_shm_host_backoff_no_cfi(&mut spins);
                    if spins >= 10 {
                        sift_shm_host_usleep_10();
                    }
                }
                SlotObs::IdleClaimed => {
                    tid_clear_overflow_locked(iv, i);
                    slot_retire(l);
                    break;
                }
                SlotObs::Done => break,
            }
        }
    }
}

/// # Safety
/// `locator`, `floor`, and `interrupted_out` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_shm_tid_lease_floor(
    locator: *const RelFileLocator,
    next_vblock: u64,
    floor: *mut u64,
    interrupted_out: *mut bool,
) -> bool {
    // SAFETY: scans home shard, spilled inline slots, and dynamic DSA chunks for `locator`.
    unsafe {
        *interrupted_out = false;
        let Some(tv) = tid_table_view() else {
            return false;
        };
        let iv = tid_idx_view();
        let mut fl = next_vblock.min(sift_lease_vblock_cursor(locator));
        fence(Ordering::Acquire);
        let unl_b = (sift_shm_host_loc_hash(locator) as usize) % SIFT_SHM_TID_UNLEASED;
        if iv.is_none()
            || (*tv.unleased.add(unl_b)).load(Ordering::Relaxed) > 0
            || iv
                .as_ref()
                .is_some_and(|idx| unleased_has_exact(idx, locator))
        {
            fl = 0;
        }
        let target = *locator;
        let sh = (sift_shm_host_loc_hash(locator) as usize) & (SIFT_TID_SHARDS - 1);
        let home = sh * SIFT_TID_PER_SHARD;
        let spilled = iv
            .as_ref()
            .is_none_or(|idx| (*idx.overflow.add(sh)).load(Ordering::Relaxed) != 0);
        let mut intr = false;
        for i in home..(home + SIFT_TID_PER_SHARD) {
            tid_floor_scan_slot(&tv, iv.as_ref(), i, target, &mut fl, &mut intr);
            if intr {
                *interrupted_out = true;
                return false;
            }
        }
        if spilled {
            for i in 0..SIFT_SHM_TID_LEASES {
                if (i / SIFT_TID_PER_SHARD) != sh
                    && iv.as_ref().is_none_or(|idx| {
                        (*idx.home_shard.add(i)).load(Ordering::Relaxed) == (sh + 1) as u32
                    })
                {
                    tid_floor_scan_slot(&tv, iv.as_ref(), i, target, &mut fl, &mut intr);
                    if intr {
                        *interrupted_out = true;
                        return false;
                    }
                }
            }
        }
        sift_tid_dyn_scan_floor(sh as u32, locator, &mut fl);
        #[cfg(feature = "testing")]
        {
            let last = SIFT_SHM_TID_LEASES - 1;
            if (last / SIFT_TID_PER_SHARD) != sh
                && (*tv.lease.add(last)).owner.load(Ordering::Relaxed) == SIFT_TID_LEASE_CLAIMING
            {
                tid_floor_scan_slot(&tv, iv.as_ref(), last, target, &mut fl, &mut intr);
                if intr {
                    *interrupted_out = true;
                    return false;
                }
            }
        }
        *floor = fl;
        true
    }
}

/// # Safety
/// `locator` must point to a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shm_tid_vm_changes(
    locator: *const RelFileLocator,
    stripe: u32,
    record: bool,
) -> u64 {
    // SAFETY: reads or increments per-stripe VM change counter.
    unsafe {
        let Some(tv) = tid_table_view() else {
            return u64::MAX;
        };
        let slot = (sift_shm_host_loc_hash(locator).wrapping_add(stripe) as usize)
            % SIFT_SHM_MANIFEST_SLOTS;
        let ptr = tv
            .vm_changes
            .cast::<u8>()
            .add(slot * tv.vm_changes_stride)
            .cast::<AtomicU64>();
        if record {
            (*ptr).fetch_add(1, Ordering::Relaxed).wrapping_add(1)
        } else {
            (*ptr).load(Ordering::Relaxed)
        }
    }
}

unsafe extern "C" {
    fn sift_shm_host_lwlock_acq(lock: *mut c_void, exclusive: bool);
    fn sift_shm_host_lwlock_rel(lock: *mut c_void);
    fn sift_shm_host_dsa_alloc_zero_nooom(area: *mut c_void, bytes: usize) -> u64;
    fn sift_shm_host_dsa_addr(area: *mut c_void, dp: u64) -> *mut c_void;
    fn sift_shm_host_backoff_no_cfi(spins: *mut u32);
}
