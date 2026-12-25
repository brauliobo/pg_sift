//! Live C-ABI cutover for `src/table/f2/vm/lease.c` and `lease_host.c`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicI32, Ordering};
use std::collections::{HashMap, VecDeque};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;

use crate::guard::host_try;
use crate::r3_core_ffi::dispatch::sift_xact_touch;
use crate::r3_tbl2_ffi::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE, tbl_pg_void};
use crate::tbc_rest_ffi::shm_tid::{
    SIFT_SHM_TID_LEASES, sift_shm_tid_lease_acquire, sift_shm_tid_lease_idle,
    sift_shm_tid_lease_release, sift_shm_tid_lease_set, sift_shm_tid_lease_wake,
    sift_shm_tid_unleased,
};

#[unsafe(no_mangle)]
pub static sift_tbl_vm_idle_leases: AtomicI32 = AtomicI32::new(0);

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct LocKey {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
}

impl From<RelFileLocator> for LocKey {
    fn from(l: RelFileLocator) -> Self {
        Self {
            spc_oid: l.spc_oid,
            db_oid: l.db_oid,
            rel_number: l.rel_number,
        }
    }
}

struct VmLease {
    loc: RelFileLocator,
    relid: u32,
    relhash: u32,
    slot: i32,
    seq: u64,
    idle: bool,
    counted: bool,
    stale: bool,
    lo: u64,
}

struct VmLeaseState {
    map: HashMap<LocKey, VmLease>,
    lru: VecDeque<LocKey>,
    idle_queue: VecDeque<LocKey>,
    stale: VecDeque<LocKey>,
    idle_count: i32,
    xact_epoch: u64,
    woken_epoch: u64,
    woken: LocKey,
}

impl VmLeaseState {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            lru: VecDeque::new(),
            idle_queue: VecDeque::new(),
            stale: VecDeque::new(),
            idle_count: 0,
            xact_epoch: 1,
            woken_epoch: 0,
            woken: LocKey {
                spc_oid: 0,
                db_oid: 0,
                rel_number: 0,
            },
        }
    }

    fn remove_deque(q: &mut VecDeque<LocKey>, k: LocKey) {
        if let Some(pos) = q.iter().position(|&x| x == k) {
            q.remove(pos);
        }
    }

    fn set_idle(&mut self, k: LocKey, idle: bool) {
        let Some(l) = self.map.get_mut(&k) else {
            return;
        };
        if l.idle == idle {
            return;
        }
        l.idle = idle;
        if idle {
            self.idle_count += 1;
            self.idle_queue.push_back(k);
        } else {
            self.idle_count -= 1;
            Self::remove_deque(&mut self.idle_queue, k);
        }
    }

    fn drop_entry(&mut self, k: LocKey) -> Option<VmLease> {
        let l = self.map.remove(&k)?;
        if l.idle {
            self.idle_count -= 1;
            Self::remove_deque(&mut self.idle_queue, k);
        }
        if l.stale {
            Self::remove_deque(&mut self.stale, k);
        }
        Self::remove_deque(&mut self.lru, k);
        Some(l)
    }
}

thread_local! {
    static VM_LEASES: RefCell<VmLeaseState> = RefCell::new(VmLeaseState::new());
}

use crate::r3_tbl2_ffi::pg_leaf::vm::{
    vml_cx_drop as sift_pg_vml_cx_drop, vml_ensure_hooks_try as sift_pg_vml_ensure_hooks_try,
    vml_inval_hits as sift_pg_vml_inval_hits, vml_is_active as sift_pg_vml_is_active,
    vml_is_temp_or_recovery as sift_pg_vml_is_temp_or_recovery,
    vml_meta_counts_try as sift_pg_vml_meta_counts_try,
    vml_rel_gone_try as sift_pg_vml_rel_gone_try, vml_rel_info as sift_pg_vml_rel_info,
    vml_reset_run as sift_pg_vml_reset_run, vml_run_left as sift_pg_vml_run_left,
    vml_store_clear_pool as sift_pg_vml_store_clear_pool,
    vml_store_next_vblock as sift_pg_vml_store_next_vblock,
};

#[inline]
fn sync_idle() {
    let n = VM_LEASES.with(|cell| cell.borrow().idle_count);
    sift_tbl_vm_idle_leases.store(n, Ordering::Relaxed);
}

unsafe fn release_shm(l: &VmLease) {
    // SAFETY: releases shared TID lease slot and unleased count.
    unsafe {
        if l.slot >= 0 {
            sift_shm_tid_lease_release(l.slot, l.seq);
        }
        if l.counted {
            let _ = sift_shm_tid_unleased(&l.loc, -1);
        }
    }
}

fn drain_lease_queue(use_idle: bool) -> Vec<VmLease> {
    VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        let keys: Vec<LocKey> = if use_idle {
            st.idle_queue.iter().copied().collect()
        } else {
            st.lru.iter().copied().collect()
        };
        keys.into_iter().filter_map(|k| st.drop_entry(k)).collect()
    })
}

/// Computes `sift_tbl_vm_fractions` math without touching PG meta.
///
/// # Safety
/// `allvisible`, `allfrozen`, and `allvisfrac` must be valid.
pub unsafe fn sift_rs_vm_fractions(
    nblocks: u32,
    total_vblocks: u64,
    visible_vblocks: u32,
    frozen_vblocks: u32,
    allvisible: *mut u32,
    allfrozen: *mut u32,
    allvisfrac: *mut f64,
) {
    // SAFETY: caller passes valid output pointers.
    unsafe {
        *allvisible = 0;
        *allfrozen = 0;
        *allvisfrac = 0.0;
        if total_vblocks == 0 {
            return;
        }
        let total = total_vblocks as f64;
        let vis = f64::from(visible_vblocks);
        let frz = f64::from(frozen_vblocks);
        let frac = (vis / total).min(1.0);
        *allvisfrac = frac;
        *allvisible = (f64::from(nblocks) * frac).round_ties_even() as u32;
        *allfrozen = (f64::from(nblocks) * (frz / total).min(frac)).round_ties_even() as u32;
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_active`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_active(rel: *mut c_void) -> bool {
    // SAFETY: reads `sift_vm_rmgr_active`, persistence, and recovery state.
    unsafe { sift_pg_vml_is_active(rel) }
}

/// Exit hook callback for VM leases.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_lease_exit_cb() {
    for l in &drain_lease_queue(false) {
        // SAFETY: releases SHM slots on backend exit.
        unsafe { release_shm(l) };
    }
    // SAFETY: drops VM lease memory context if allocated.
    unsafe { sift_pg_vml_cx_drop() };
    sync_idle();
}

/// XactCallback entrypoint for VM leases.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_lease_xact_cb(ev: c_int) {
    if ev != XACT_EVENT_COMMIT && ev != XACT_EVENT_ABORT && ev != XACT_EVENT_PREPARE {
        return;
    }
    let active_list: Vec<(LocKey, u32, RelFileLocator, i32)> = VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        st.xact_epoch += 1;
        st.map
            .iter()
            .filter(|(_, l)| !l.idle)
            .map(|(&k, l)| (k, l.relid, l.loc, l.slot))
            .collect()
    });
    for (k, relid, loc, slot) in active_list {
        if slot < 0 {
            // SAFETY: resets cached store run and drops lease.
            unsafe { sift_pg_vml_reset_run(relid, &loc) };
            if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(k)) {
                // SAFETY: releases SHM unleased counter.
                unsafe { release_shm(&l) };
            }
        } else {
            // SAFETY: checks whether cached store still has unused vblocks.
            let left = unsafe { sift_pg_vml_run_left(relid, &loc) };
            if !left {
                if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(k)) {
                    // SAFETY: releases SHM slot.
                    unsafe { release_shm(&l) };
                }
            } else {
                sift_shm_tid_lease_idle(slot);
                VM_LEASES.with(|c| c.borrow_mut().set_idle(k, true));
            }
        }
    }
    sync_idle();
}

/// Relcache invalidation callback for VM leases.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_lease_inval_cb(hashvalue: u32) {
    VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        let keys: Vec<LocKey> = st.lru.iter().copied().collect();
        for k in keys {
            let mark = st.map.get(&k).is_some_and(|l| {
                // SAFETY: pure relhash comparison.
                !l.stale && unsafe { sift_pg_vml_inval_hits(l.relhash, hashvalue) }
            });
            if mark {
                if let Some(l) = st.map.get_mut(&k) {
                    l.stale = true;
                }
                st.stale.push_back(k);
            }
        }
    });
}

/// Cache eviction callback for VM leases.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_lease_evict_cb() {
    for l in &drain_lease_queue(true) {
        // SAFETY: resets store pool and releases SHM slot.
        unsafe {
            sift_pg_vml_reset_run(l.relid, &l.loc);
            release_shm(l);
        }
    }
    // SAFETY: drops VM lease memory context if allocated.
    unsafe { sift_pg_vml_cx_drop() };
    sync_idle();
}

/// Direct C-ABI entrypoint `sift_tbl_vm_lease_wake`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_lease_wake(rel: *mut c_void, store: *mut c_void) {
    let mut loc = RelFileLocator::default();
    let mut relid = 0u32;
    let mut relhash = 0u32;
    // SAFETY: reads relation locator and store next_vblock.
    let next_vblock = unsafe {
        sift_pg_vml_rel_info(rel, &mut loc, &mut relid, &mut relhash);
        sift_pg_vml_store_next_vblock(store)
    };
    let k = LocKey::from(loc);
    let wake_info = VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.woken_epoch == st.xact_epoch && st.woken == k {
            return None;
        }
        st.woken = k;
        st.woken_epoch = st.xact_epoch;
        let l = st.map.get(&k)?;
        if !l.idle {
            return None;
        }
        let slot = l.slot;
        let seq = l.seq;
        st.set_idle(k, false);
        Some((slot, seq))
    });
    if let Some((slot, seq)) = wake_info {
        sift_xact_touch();
        if sift_shm_tid_lease_wake(slot, seq) {
            VM_LEASES.with(|cell| {
                let mut st = cell.borrow_mut();
                if let Some(l) = st.map.get_mut(&k) {
                    l.lo = next_vblock;
                }
                VmLeaseState::remove_deque(&mut st.lru, k);
                st.lru.push_back(k);
            });
            sift_shm_tid_lease_set(slot, next_vblock);
        } else {
            if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(k)) {
                // SAFETY: releases SHM state.
                unsafe { release_shm(&l) };
            }
            // SAFETY: resets TID pool on `store`.
            unsafe { sift_pg_vml_store_clear_pool(store) };
        }
    }
    sync_idle();
}

/// Direct C-ABI entrypoint `sift_tbl_vm_lease_open`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_lease_open(rel: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            sift_xact_touch();
            if sift_pg_vml_is_temp_or_recovery(rel) {
                return Ok(());
            }
            host_try(|eb| sift_pg_vml_ensure_hooks_try(eb))?;
            loop {
                let stale = VM_LEASES.with(|cell| {
                    let mut st = cell.borrow_mut();
                    while let Some(k) = st.stale.pop_front() {
                        if let Some(l) = st.map.get_mut(&k) {
                            l.stale = false;
                            return Some((l.relid, l.loc));
                        }
                    }
                    None
                });
                let Some((s_relid, s_loc)) = stale else {
                    break;
                };
                let mut gone = false;
                host_try(|eb| sift_pg_vml_rel_gone_try(s_relid, s_loc.rel_number, &mut gone, eb))?;
                if gone {
                    if let Some(l) =
                        VM_LEASES.with(|c| c.borrow_mut().drop_entry(LocKey::from(s_loc)))
                    {
                        release_shm(&l);
                    }
                }
            }
            let mut loc = RelFileLocator::default();
            let mut relid = 0u32;
            let mut relhash = 0u32;
            sift_pg_vml_rel_info(rel, &mut loc, &mut relid, &mut relhash);
            let k = LocKey::from(loc);
            let evicted = VM_LEASES.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.map.contains_key(&k) {
                    return (true, None);
                }
                let ev = if st.map.len() >= SIFT_SHM_TID_LEASES {
                    st.idle_queue
                        .front()
                        .copied()
                        .and_then(|ik| st.drop_entry(ik))
                } else {
                    None
                };
                (false, ev)
            });
            if !evicted.0 {
                if let Some(ev) = evicted.1 {
                    sift_pg_vml_reset_run(ev.relid, &ev.loc);
                    release_shm(&ev);
                }
                let mut seq = 0u64;
                let slot = sift_shm_tid_lease_acquire(&loc, &mut seq);
                let counted = if slot < 0 {
                    sift_shm_tid_unleased(&loc, 1)
                } else {
                    false
                };
                VM_LEASES.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.map.insert(
                        k,
                        VmLease {
                            loc,
                            relid,
                            relhash,
                            slot,
                            seq,
                            idle: false,
                            counted,
                            stale: false,
                            lo: u64::MAX,
                        },
                    );
                    st.lru.push_back(k);
                });
            }
            sync_idle();
            Ok(())
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_lease_set`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_lease_set(rel: *mut c_void, lo: u64) {
    let mut loc = RelFileLocator::default();
    let mut relid = 0u32;
    let mut relhash = 0u32;
    // SAFETY: reads relation locator.
    unsafe { sift_pg_vml_rel_info(rel, &mut loc, &mut relid, &mut relhash) };
    let k = LocKey::from(loc);
    let slot = VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        let l = st.map.get_mut(&k)?;
        if l.lo == u64::MAX || lo < l.lo {
            l.lo = lo;
            Some(l.slot)
        } else {
            None
        }
    });
    if let Some(s) = slot
        && s >= 0
    {
        sift_shm_tid_lease_set(s, lo);
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_lease_release`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_lease_release(rel: *mut c_void) {
    let mut loc = RelFileLocator::default();
    let mut relid = 0u32;
    let mut relhash = 0u32;
    // SAFETY: reads relation locator.
    unsafe { sift_pg_vml_rel_info(rel, &mut loc, &mut relid, &mut relhash) };
    if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(LocKey::from(loc))) {
        // SAFETY: releases SHM state.
        unsafe { release_shm(&l) };
    }
    sync_idle();
}

/// Direct C-ABI entrypoint `sift_tbl_vm_fractions`.
///
/// # Safety
/// `rel` and output pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_fractions(
    rel: *mut c_void,
    nblocks: u32,
    allvisible: *mut u32,
    allfrozen: *mut u32,
    allvisfrac: *mut f64,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            *allvisible = 0;
            *allfrozen = 0;
            *allvisfrac = 0.0;
            let mut active = false;
            let mut total = 0u64;
            let mut vis = 0u32;
            let mut frz = 0u32;
            host_try(|eb| {
                sift_pg_vml_meta_counts_try(rel, &mut active, &mut total, &mut vis, &mut frz, eb)
            })?;
            if active {
                sift_rs_vm_fractions(nblocks, total, vis, frz, allvisible, allfrozen, allvisfrac);
            }
            Ok(())
        });
    }
}
