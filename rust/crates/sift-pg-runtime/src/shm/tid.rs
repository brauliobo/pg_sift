pub(crate) use crate::abi::consts::SIFT_SHM_TID_LEASES;
use crate::abi::consts::{
    SIFT_SHM_MANIFEST_SLOTS, SIFT_SHM_TID_UNLEASED, SIFT_TID_DYN_MAX_CHUNKS, SIFT_TID_DYN_SHARDS,
    SIFT_TID_LEASE_CLAIMING,
};
pub(crate) use crate::crt::host::shm::{
    sift_shm_host_interrupts_pending, sift_shm_host_loc_hash, sift_shm_host_my_procno,
    sift_shm_host_tid_dyn_area, sift_shm_host_tid_dyn_note_bytes, sift_shm_host_tid_dyn_ready,
    sift_shm_host_tid_dyn_shard_view, sift_shm_host_tid_idx_view, sift_shm_host_tid_table_view,
    sift_shm_host_usleep_10,
};
use crate::pg::externs::{
    sift_shm_host_backoff_no_cfi, sift_shm_host_dsa_addr, sift_shm_host_dsa_alloc_zero_nooom,
    sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel,
};
use crate::shm::lease::sift_lease_vblock_cursor;
use crate::shm::quar_qset::INVALID_DSA_POINTER;
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_shm::RelFileLocator;
const SIFT_TID_LEASE_IDLE: u32 = 1u32 << 30;
const SIFT_TID_SHARDS: usize = 128;
const SIFT_TID_PER_SHARD: usize = SIFT_SHM_TID_LEASES / SIFT_TID_SHARDS;
const SIFT_UNLEASED_CAP: usize = 1024;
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
#[derive(Copy, Clone, Debug, Default)]
pub struct CTidTableView {
    pub vm_changes: *mut AtomicU64,
    pub vm_changes_stride: usize,
    pub unleased: *mut AtomicU32,
    pub lease: *mut CShmTidLease,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
#[derive(Copy, Clone, Debug, Default)]
pub struct CTidDynShardView {
    pub grow_lock: *mut c_void,
    pub nchunks: *mut AtomicU32,
    pub chunk_dp: *mut AtomicU64,
}
sift_pg_base::pg_backend_local! {
    static DYN_TEST_DISABLED: Cell<bool> = const { Cell::new(false) };
}
#[cfg(feature = "testing")]
pub fn sift_tid_dyn_test_disable(disable: bool) {
    DYN_TEST_DISABLED.with(|c| c.set(disable));
}
#[inline]
const fn slot_is_idle(owner: u32) -> bool {
    owner != SIFT_TID_LEASE_CLAIMING && (owner & SIFT_TID_LEASE_IDLE) != 0
}
#[inline]
unsafe fn load_loc_relaxed(p: *const RelFileLocator) -> RelFileLocator {
    let a_ptr: *const AtomicU32 = p.cast();
    let a = unsafe { opt_slice(a_ptr, 3) };
    RelFileLocator {
        spc_oid: a[0].load(Ordering::Relaxed),
        db_oid: a[1].load(Ordering::Relaxed),
        rel_number: a[2].load(Ordering::Relaxed),
    }
}
#[inline]
unsafe fn store_loc_relaxed(p: *mut RelFileLocator, loc: RelFileLocator) {
    let a_ptr: *const AtomicU32 = p.cast();
    let a = unsafe { opt_slice(a_ptr, 3) };
    a[0].store(loc.spc_oid, Ordering::Relaxed);
    a[1].store(loc.db_oid, Ordering::Relaxed);
    a[2].store(loc.rel_number, Ordering::Relaxed);
}
#[inline]
fn slot_reserve(l: &CShmTidLease, expected: u32) -> bool {
    l.owner.load(Ordering::Relaxed) == expected
        && l.owner
            .compare_exchange(
                expected,
                SIFT_TID_LEASE_CLAIMING,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_ok()
}
#[inline]
unsafe fn slot_publish(l: &mut CShmTidLease, loc: &RelFileLocator, seq: &mut u64) {
    unsafe {
        let next_seq = l.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        *seq = next_seq;
        store_loc_relaxed(&raw mut l.locator, *loc);
        l.lo.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        l.owner.store(
            (sift_shm_host_my_procno() as u32).wrapping_add(1),
            Ordering::Relaxed,
        );
    }
}
#[inline]
fn slot_retire(l: &CShmTidLease) {
    fence(Ordering::Release);
    l.owner.store(0, Ordering::Relaxed);
}
#[derive(Eq, PartialEq)]
enum SlotObs {
    Done,
    Retry,
    IdleClaimed,
}
unsafe fn slot_observe(l: &CShmTidLease, loc: RelFileLocator, floor: &mut u64) -> SlotObs {
    unsafe {
        let seq = l.seq.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let owner = l.owner.load(Ordering::Relaxed);
        if owner == 0 {
            return SlotObs::Done;
        }
        fence(Ordering::Acquire);
        let mine = load_loc_relaxed(&raw const l.locator) == loc;
        let lo = l.lo.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if owner == SIFT_TID_LEASE_CLAIMING || l.seq.load(Ordering::Relaxed) != seq {
            return SlotObs::Retry;
        }
        if mine && slot_is_idle(owner) {
            if l.owner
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
unsafe fn dyn_chunk_ptr(a: *mut sift_abi::PgDsaArea, dp: u64) -> *mut CShmTidLease {
    let addr = unsafe { sift_shm_host_dsa_addr(a.cast(), dp) } as usize;
    ((addr + 127) & !127) as *mut CShmTidLease
}
unsafe fn dyn_probe_chunk(
    chunk: *mut CShmTidLease,
    sh: u32,
    k: u32,
    off: u32,
    loc: &RelFileLocator,
    seq: &mut u64,
) -> i32 {
    unsafe {
        let slots = opt_slice_mut(chunk, SIFT_TID_DYN_CHUNK_SLOTS);
        for i in 0..(SIFT_TID_DYN_CHUNK_SLOTS as u32) {
            let idx = (off + i) & ((SIFT_TID_DYN_CHUNK_SLOTS as u32) - 1);
            let l = &mut slots[idx as usize];
            let owner = l.owner.load(Ordering::Relaxed);
            if (owner == 0 || slot_is_idle(owner)) && slot_reserve(l, owner) {
                slot_publish(l, loc, seq);
                return dyn_slot_handle(sh, k, idx);
            }
        }
        -1
    }
}
fn dyn_shard_view(sh: u32) -> CTidDynShardView {
    let mut sv = CTidDynShardView::default();
    unsafe {
        sift_shm_host_tid_dyn_shard_view(sh, &raw mut sv);
        sv
    }
}
pub(crate) unsafe fn sift_tid_dyn_acquire(
    sh: u32,
    loc: *const RelFileLocator,
    seq: *mut u64,
) -> i32 {
    if DYN_TEST_DISABLED.with(Cell::get) || (sh as usize) >= SIFT_TID_DYN_SHARDS {
        return -1;
    }
    unsafe {
        let a = sift_shm_host_tid_dyn_area(true);
        if a.is_null() {
            return -1;
        }
        let (loc_ref, seq_ref) = (&*loc, &mut *seq);
        let sv = dyn_shard_view(sh);
        let off = ((sift_shm_host_my_procno() as u32).wrapping_mul(7))
            & ((SIFT_TID_DYN_CHUNK_SLOTS as u32) - 1);
        let nchunks = &*sv.nchunks;
        let chunk_dps = opt_slice(sv.chunk_dp, SIFT_TID_DYN_MAX_CHUNKS);
        let nc = nchunks.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        for (k, dp_atom) in chunk_dps.iter().take(nc as usize).enumerate() {
            let dp = dp_atom.load(Ordering::Relaxed);
            if dp == INVALID_DSA_POINTER {
                continue;
            }
            let slot = dyn_probe_chunk(
                dyn_chunk_ptr(a.cast(), dp),
                sh,
                k as u32,
                off,
                loc_ref,
                seq_ref,
            );
            if slot >= 0 {
                return slot;
            }
        }
        sift_shm_host_lwlock_acq(sv.grow_lock.cast(), true);
        let nc2 = nchunks.load(Ordering::Relaxed);
        if nc2 > 0 {
            let dp = chunk_dps[(nc2 - 1) as usize].load(Ordering::Relaxed);
            if dp != INVALID_DSA_POINTER {
                let slot = dyn_probe_chunk(
                    dyn_chunk_ptr(a.cast(), dp),
                    sh,
                    nc2 - 1,
                    off,
                    loc_ref,
                    seq_ref,
                );
                if slot >= 0 {
                    sift_shm_host_lwlock_rel(sv.grow_lock.cast());
                    return slot;
                }
            }
        }
        if (nc2 as usize) < SIFT_TID_DYN_MAX_CHUNKS {
            let bytes = SIFT_TID_DYN_CHUNK_SLOTS * size_of::<CShmTidLease>() + 128;
            let dp = sift_shm_host_dsa_alloc_zero_nooom(a.cast(), bytes);
            if dp != INVALID_DSA_POINTER {
                let chunk_ptr = dyn_chunk_ptr(a.cast(), dp);
                let chunk = opt_slice_mut(chunk_ptr, SIFT_TID_DYN_CHUNK_SLOTS);
                for l in chunk.iter() {
                    l.owner.store(0, Ordering::Relaxed);
                    l.lo.store(0, Ordering::Relaxed);
                    l.seq.store(0, Ordering::Relaxed);
                }
                chunk[0].locator = *loc_ref;
                chunk[0].seq.store(1, Ordering::Relaxed);
                chunk[0].owner.store(
                    (sift_shm_host_my_procno() as u32).wrapping_add(1),
                    Ordering::Relaxed,
                );
                *seq_ref = 1;
                chunk_dps[nc2 as usize].store(dp, Ordering::Relaxed);
                fence(Ordering::Release);
                nchunks.store(nc2 + 1, Ordering::Relaxed);
                sift_shm_host_lwlock_rel(sv.grow_lock.cast());
                sift_shm_host_tid_dyn_note_bytes(a);
                return dyn_slot_handle(sh, nc2, 0);
            }
        }
        sift_shm_host_lwlock_rel(sv.grow_lock.cast());
        -1
    }
}
pub(crate) fn sift_tid_dyn_slot(slot: i32) -> *mut CShmTidLease {
    if (slot as usize) < SIFT_SHM_TID_LEASES {
        return ptr::null_mut();
    }
    unsafe {
        let a = sift_shm_host_tid_dyn_area(false);
        if a.is_null() {
            return ptr::null_mut();
        }
        let mut rel = (slot as usize) - SIFT_SHM_TID_LEASES;
        let idx = rel % SIFT_TID_DYN_CHUNK_SLOTS;
        rel /= SIFT_TID_DYN_CHUNK_SLOTS;
        let (chunk, sh) = (rel % SIFT_TID_DYN_MAX_CHUNKS, rel / SIFT_TID_DYN_MAX_CHUNKS);
        if sh >= SIFT_TID_DYN_SHARDS {
            return ptr::null_mut();
        }
        let sv = dyn_shard_view(sh as u32);
        let chunk_dps = opt_slice(sv.chunk_dp, SIFT_TID_DYN_MAX_CHUNKS);
        let dp = chunk_dps[chunk].load(Ordering::Relaxed);
        if dp == INVALID_DSA_POINTER {
            return ptr::null_mut();
        }
        dyn_chunk_ptr(a.cast(), dp).add(idx)
    }
}
pub unsafe fn sift_tid_dyn_scan_floor(sh: u32, loc: *const RelFileLocator, floor: &mut u64) {
    unsafe {
        if !sift_shm_host_tid_dyn_ready() || (sh as usize) >= SIFT_TID_DYN_SHARDS {
            *floor = 0;
            return;
        }
        let sv = dyn_shard_view(sh);
        let nc = (&*sv.nchunks).load(Ordering::Relaxed);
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
        let chunk_dps = opt_slice(sv.chunk_dp, SIFT_TID_DYN_MAX_CHUNKS);
        for dp_atom in chunk_dps.iter().take(nc as usize) {
            let dp = dp_atom.load(Ordering::Relaxed);
            if dp == INVALID_DSA_POINTER {
                *floor = 0;
                return;
            }
            let chunk_ptr = dyn_chunk_ptr(a.cast(), dp);
            let chunk = opt_slice(chunk_ptr, SIFT_TID_DYN_CHUNK_SLOTS);
            for l in chunk {
                let mut spins = 0u32;
                loop {
                    match slot_observe(l, target, floor) {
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
fn tid_table_view() -> Option<CTidTableView> {
    let mut tv = CTidTableView::default();
    unsafe {
        if sift_shm_host_tid_table_view(&raw mut tv) {
            Some(tv)
        } else {
            None
        }
    }
}
fn tid_idx_view() -> Option<CTidIdxView> {
    let mut iv = CTidIdxView::default();
    unsafe {
        if sift_shm_host_tid_idx_view(&raw mut iv) {
            Some(iv)
        } else {
            None
        }
    }
}
fn tid_clear_overflow_locked(iv: Option<&CTidIdxView>, slot: usize) {
    if let Some(idx) = iv {
        unsafe {
            let home_shards = opt_slice(idx.home_shard, SIFT_SHM_TID_LEASES);
            let old_home = home_shards[slot].swap(0, Ordering::AcqRel);
            if old_home > 0 {
                let overflows = opt_slice(idx.overflow, SIFT_TID_SHARDS);
                overflows[(old_home - 1) as usize].fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}
unsafe fn lease_claim(
    tv: &CTidTableView,
    iv: Option<&CTidIdxView>,
    at: usize,
    expected: u32,
    loc: &RelFileLocator,
    home_tag: u32,
    seq: &mut u64,
) -> bool {
    unsafe {
        let leases = opt_slice_mut(tv.lease, SIFT_SHM_TID_LEASES);
        let l = &mut leases[at];
        if !slot_reserve(l, expected) {
            return false;
        }
        tid_clear_overflow_locked(iv, at);
        if let Some(idx) = iv
            && home_tag > 0
        {
            opt_slice(idx.home_shard, SIFT_SHM_TID_LEASES)[at].store(home_tag, Ordering::Relaxed);
        }
        slot_publish(l, loc, seq);
        true
    }
}
pub unsafe fn sift_shm_tid_lease_acquire(locator: *const RelFileLocator, seq: *mut u64) -> i32 {
    unsafe {
        let Some(tv) = tid_table_view() else {
            return -1;
        };
        let iv = tid_idx_view();
        let (loc_ref, seq_ref) = (&*locator, &mut *seq);
        let sh = (sift_shm_host_loc_hash(locator) as usize) & (SIFT_TID_SHARDS - 1);
        let base = sh * SIFT_TID_PER_SHARD;
        let off = ((sift_shm_host_my_procno() as usize).wrapping_mul(7)) & (SIFT_TID_PER_SHARD - 1);
        let leases = opt_slice(tv.lease, SIFT_SHM_TID_LEASES);
        for i in 0..SIFT_TID_PER_SHARD {
            let at = base + ((off + i) & (SIFT_TID_PER_SHARD - 1));
            let owner = leases[at].owner.load(Ordering::Relaxed);
            if (owner == 0 || slot_is_idle(owner))
                && lease_claim(&tv, iv.as_ref(), at, owner, loc_ref, 0, seq_ref)
            {
                return at as i32;
            }
        }
        let dyn_slot = sift_tid_dyn_acquire(sh as u32, locator, seq);
        if dyn_slot >= 0 {
            return dyn_slot;
        }
        if let Some(ref idx) = iv {
            opt_slice(idx.overflow, SIFT_TID_SHARDS)[sh].fetch_add(1, Ordering::Relaxed);
        }
        for i in SIFT_TID_PER_SHARD..SIFT_SHM_TID_LEASES {
            let at = (base + off + i) & (SIFT_SHM_TID_LEASES - 1);
            let owner = leases[at].owner.load(Ordering::Relaxed);
            let in_home = (at / SIFT_TID_PER_SHARD) == sh;
            let tag = if in_home { 0 } else { (sh + 1) as u32 };
            if (owner == 0 || slot_is_idle(owner))
                && lease_claim(&tv, iv.as_ref(), at, owner, loc_ref, tag, seq_ref)
            {
                if in_home && let Some(ref idx) = iv {
                    opt_slice(idx.overflow, SIFT_TID_SHARDS)[sh].fetch_sub(1, Ordering::Relaxed);
                }
                return at as i32;
            }
        }
        if let Some(ref idx) = iv {
            opt_slice(idx.overflow, SIFT_TID_SHARDS)[sh].fetch_sub(1, Ordering::Relaxed);
        }
        -1
    }
}
fn tid_lease_ptr(slot: i32) -> *mut CShmTidLease {
    if slot < 0 {
        return ptr::null_mut();
    }
    if (slot as usize) < SIFT_SHM_TID_LEASES {
        unsafe { tid_table_view().map_or(ptr::null_mut(), |tv| tv.lease.add(slot as usize)) }
    } else {
        sift_tid_dyn_slot(slot)
    }
}
pub(crate) fn sift_shm_tid_lease_set(slot: i32, lo: u64) {
    unsafe {
        let l = tid_lease_ptr(slot);
        if !l.is_null() {
            (&*l).lo.store(lo, Ordering::Relaxed);
        }
    }
}
pub(crate) fn sift_shm_tid_lease_idle(slot: i32) {
    unsafe {
        let l = tid_lease_ptr(slot);
        if !l.is_null() {
            let owner = ((sift_shm_host_my_procno() as u32).wrapping_add(1)) | SIFT_TID_LEASE_IDLE;
            (&*l).owner.store(owner, Ordering::Relaxed);
        }
    }
}
pub(crate) fn sift_shm_tid_lease_wake(slot: i32, seq: u64) -> bool {
    unsafe {
        let l_ptr = tid_lease_ptr(slot);
        if l_ptr.is_null() {
            return false;
        }
        let l = &*l_ptr;
        if l.seq.load(Ordering::Relaxed) != seq {
            return false;
        }
        let active = (sift_shm_host_my_procno() as u32).wrapping_add(1);
        let idle = active | SIFT_TID_LEASE_IDLE;
        l.owner
            .compare_exchange(idle, active, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    }
}
pub fn sift_shm_tid_lease_release(slot: i32, seq: u64) {
    unsafe {
        let l_ptr = tid_lease_ptr(slot);
        if l_ptr.is_null() {
            return;
        }
        let l = &*l_ptr;
        if l.seq.load(Ordering::Relaxed) != seq {
            return;
        }
        let active = (sift_shm_host_my_procno() as u32).wrapping_add(1);
        let idle = active | SIFT_TID_LEASE_IDLE;
        if l.owner
            .compare_exchange(
                active,
                SIFT_TID_LEASE_CLAIMING,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_err()
            && l.owner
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
    (unsafe { sift_shm_host_loc_hash(loc) } as usize) & (SIFT_UNLEASED_CAP - 1)
}
unsafe fn unleased_delete_at(entries: &mut [CUnleasedEntry], mut empty: usize) {
    let mask = SIFT_UNLEASED_CAP - 1;
    let mut cur = (empty + 1) & mask;
    unsafe {
        for _ in 0..mask {
            if entries[cur].count == 0 {
                break;
            }
            let home = unleased_slot(&raw const entries[cur].locator);
            if ((cur.wrapping_sub(home)) & mask) >= ((cur.wrapping_sub(empty)) & mask) {
                entries[empty] = entries[cur];
                entries[cur].count = 0;
                empty = cur;
            }
            cur = (cur + 1) & mask;
        }
        entries[empty] = CUnleasedEntry::default();
    }
}
unsafe fn unleased_probe(entries: &[CUnleasedEntry], loc: &RelFileLocator) -> (bool, usize) {
    let mask = SIFT_UNLEASED_CAP - 1;
    let target = *loc;
    let mut p = unsafe { unleased_slot(loc) };
    for _ in 0..SIFT_UNLEASED_CAP {
        let e = &entries[p];
        if e.count == 0 || e.locator == target {
            return (e.count != 0, p);
        }
        p = (p + 1) & mask;
    }
    (false, SIFT_UNLEASED_CAP)
}
pub(crate) fn sift_shm_tid_unleased(locator: &RelFileLocator, delta: i32) -> bool {
    unsafe {
        let Some(tv) = tid_table_view() else {
            return false;
        };
        let Some(iv) = tid_idx_view() else {
            let b = (sift_shm_host_loc_hash(locator) as usize) % SIFT_SHM_TID_UNLEASED;
            opt_slice(tv.unleased, SIFT_SHM_TID_UNLEASED)[b]
                .fetch_add(delta as u32, Ordering::Relaxed);
            return true;
        };
        sift_shm_host_lwlock_acq(iv.unleased_lock.cast(), true);
        let entries = opt_slice_mut(iv.unleased, SIFT_UNLEASED_CAP);
        let (found, p) = unleased_probe(entries, locator);
        if delta > 0 {
            let add = delta as u32;
            if found
                || (p < SIFT_UNLEASED_CAP && (*iv.unleased_used as usize) < SIFT_UNLEASED_CAP - 1)
            {
                if !found {
                    *iv.unleased_used += 1;
                }
                entries[p].locator = *locator;
                entries[p].count += add;
            } else {
                (&*iv.unleased_overflow).fetch_add(add, Ordering::Relaxed);
            }
            (&*iv.unleased_total).fetch_add(add, Ordering::Relaxed);
        } else if delta < 0 {
            let sub = delta.unsigned_abs();
            if found {
                entries[p].count = entries[p].count.saturating_sub(sub);
                if entries[p].count == 0 {
                    unleased_delete_at(entries, p);
                    *iv.unleased_used -= 1;
                }
            } else if (&*iv.unleased_overflow).load(Ordering::Relaxed) >= sub {
                (&*iv.unleased_overflow).fetch_sub(sub, Ordering::Relaxed);
            }
            (&*iv.unleased_total).fetch_sub(sub, Ordering::Relaxed);
        }
        sift_shm_host_lwlock_rel(iv.unleased_lock.cast());
        true
    }
}
unsafe fn unleased_has_exact(iv: &CTidIdxView, locator: &RelFileLocator) -> bool {
    unsafe {
        if (&*iv.unleased_total).load(Ordering::Relaxed) == 0 {
            return false;
        }
        if (&*iv.unleased_overflow).load(Ordering::Relaxed) > 0 {
            return true;
        }
        sift_shm_host_lwlock_acq(iv.unleased_lock.cast(), false);
        let entries = opt_slice(iv.unleased, SIFT_UNLEASED_CAP);
        let (hit, _) = unleased_probe(entries, locator);
        sift_shm_host_lwlock_rel(iv.unleased_lock.cast());
        hit
    }
}
fn tid_floor_scan_slot(
    tv: &CTidTableView,
    iv: Option<&CTidIdxView>,
    i: usize,
    loc: RelFileLocator,
    floor: &mut u64,
    interrupted: &mut bool,
) {
    unsafe {
        let leases = opt_slice(tv.lease, SIFT_SHM_TID_LEASES);
        let l = &leases[i];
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
pub unsafe fn sift_rs_shm_tid_lease_floor(
    locator: *const RelFileLocator,
    next_vblock: u64,
    floor: *mut u64,
    interrupted_out: *mut bool,
) -> bool {
    unsafe {
        *interrupted_out = false;
        let Some(tv) = tid_table_view() else {
            return false;
        };
        let iv = tid_idx_view();
        let loc_ref = &*locator;
        let mut fl = next_vblock.min(sift_lease_vblock_cursor(locator));
        fence(Ordering::Acquire);
        let unl_b = (sift_shm_host_loc_hash(locator) as usize) % SIFT_SHM_TID_UNLEASED;
        if iv.is_none()
            || opt_slice(tv.unleased, SIFT_SHM_TID_UNLEASED)[unl_b].load(Ordering::Relaxed) > 0
            || iv
                .as_ref()
                .is_some_and(|idx| unleased_has_exact(idx, loc_ref))
        {
            fl = 0;
        }
        let target = *loc_ref;
        let sh = (sift_shm_host_loc_hash(locator) as usize) & (SIFT_TID_SHARDS - 1);
        let home = sh * SIFT_TID_PER_SHARD;
        let spilled = iv.as_ref().is_none_or(|idx| {
            opt_slice(idx.overflow, SIFT_TID_SHARDS)[sh].load(Ordering::Relaxed) != 0
        });
        let mut intr = false;
        for i in home..(home + SIFT_TID_PER_SHARD) {
            tid_floor_scan_slot(&tv, iv.as_ref(), i, target, &mut fl, &mut intr);
            if intr {
                *interrupted_out = true;
                return false;
            }
        }
        if spilled {
            let home_shards = iv
                .as_ref()
                .map(|idx| opt_slice(idx.home_shard, SIFT_SHM_TID_LEASES));
            for i in 0..SIFT_SHM_TID_LEASES {
                if (i / SIFT_TID_PER_SHARD) != sh
                    && home_shards.is_none_or(|hs| hs[i].load(Ordering::Relaxed) == (sh + 1) as u32)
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
                && opt_slice(tv.lease, SIFT_SHM_TID_LEASES)[last]
                    .owner
                    .load(Ordering::Relaxed)
                    == SIFT_TID_LEASE_CLAIMING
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
pub unsafe fn sift_shm_tid_vm_changes(
    locator: *const RelFileLocator,
    stripe: u32,
    record: bool,
) -> u64 {
    unsafe {
        let Some(tv) = tid_table_view() else {
            return u64::MAX;
        };
        let slot = (sift_shm_host_loc_hash(locator).wrapping_add(stripe) as usize)
            % SIFT_SHM_MANIFEST_SLOTS;
        let counter = &*tv.vm_changes.byte_add(slot * tv.vm_changes_stride);
        if record {
            counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
        } else {
            counter.load(Ordering::Relaxed)
        }
    }
}
