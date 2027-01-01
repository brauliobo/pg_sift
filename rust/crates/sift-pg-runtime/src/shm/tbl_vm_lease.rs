use crate::crt::dispatch::sift_xact_touch;
use crate::shm::tid::{
    SIFT_SHM_TID_LEASES, sift_shm_tid_lease_acquire, sift_shm_tid_lease_idle, sift_shm_tid_lease_release,
    sift_shm_tid_lease_set, sift_shm_tid_lease_wake, sift_shm_tid_unleased,
};
use crate::table::common::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE, tbl_pg_void};
use crate::table::leaf::vm::{
    vml_cx_drop as sift_pg_vml_cx_drop, vml_ensure_hooks_try as sift_pg_vml_ensure_hooks_try,
    vml_inval_hits as sift_pg_vml_inval_hits, vml_is_active as sift_pg_vml_is_active,
    vml_is_temp_or_recovery as sift_pg_vml_is_temp_or_recovery, vml_meta_counts_try as sift_pg_vml_meta_counts_try,
    vml_rel_gone_try as sift_pg_vml_rel_gone_try, vml_rel_info as sift_pg_vml_rel_info,
    vml_reset_run as sift_pg_vml_reset_run, vml_run_left as sift_pg_vml_run_left,
    vml_store_clear_pool as sift_pg_vml_store_clear_pool, vml_store_next_vblock as sift_pg_vml_store_next_vblock,
};
use core::cell::RefCell;
use core::ffi::c_int;
use core::sync::atomic::Ordering;
pub use sift_pg_table::types::SIFT_TBL_VM_IDLE_LEASES;
use sift_shm::RelFileLocator;
use std::collections::{HashMap, VecDeque};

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
    map: HashMap<RelFileLocator, VmLease>,
    lru: VecDeque<RelFileLocator>,
    idle_queue: VecDeque<RelFileLocator>,
    stale: VecDeque<RelFileLocator>,
    idle_count: i32,
    xact_epoch: u64,
    woken_epoch: u64,
    woken: RelFileLocator,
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
            woken: RelFileLocator::default(),
        }
    }

    fn remove_deque(q: &mut VecDeque<RelFileLocator>, k: RelFileLocator) {
        if let Some(pos) = q.iter().position(|&x| x == k) {
            q.remove(pos);
        }
    }

    fn set_idle(&mut self, k: RelFileLocator, idle: bool) {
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

    fn drop_entry(&mut self, k: RelFileLocator) -> Option<VmLease> {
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

sift_pg_base::pg_backend_local! {
    static VM_LEASES: RefCell<VmLeaseState> = RefCell::new(VmLeaseState::new());
}

#[inline]
fn sync_idle() {
    let n = VM_LEASES.with(|cell| cell.borrow().idle_count);
    SIFT_TBL_VM_IDLE_LEASES.store(n, Ordering::Relaxed);
}

fn release_shm(l: &VmLease) {
    if l.slot >= 0 {
        sift_shm_tid_lease_release((l.slot, l.seq));
    }
    if l.counted {
        let _ = sift_shm_tid_unleased(&l.loc, -1);
    }
}

fn drain_lease_queue(use_idle: bool) -> Vec<VmLease> {
    VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        let keys: Vec<RelFileLocator> =
            if use_idle { st.idle_queue.iter().copied().collect() } else { st.lru.iter().copied().collect() };
        keys.into_iter().filter_map(|k| st.drop_entry(k)).collect()
    })
}

pub fn sift_rs_vm_fractions(
    nblocks: u32,
    total_vblocks: u64,
    visible_vblocks: u32,
    frozen_vblocks: u32,
    allvisible: &mut u32,
    allfrozen: &mut u32,
    allvisfrac: &mut f64,
) {
    *allvisible = 0;
    *allfrozen = 0;
    *allvisfrac = 0.0;
    if total_vblocks == 0 {
        return;
    }
    let (total, vis, frz) = (total_vblocks as f64, f64::from(visible_vblocks), f64::from(frozen_vblocks));
    let frac = (vis / total).min(1.0);
    *allvisfrac = frac;
    *allvisible = (f64::from(nblocks) * frac).round_ties_even() as u32;
    *allfrozen = (f64::from(nblocks) * (frz / total).min(frac)).round_ties_even() as u32;
}

pub unsafe fn sift_tbl_vm_active(rel: *mut sift_abi::HostRel) -> bool {
    sift_pg_vml_is_active(unsafe { &*rel })
}

pub fn sift_tbl_vm_lease_exit_cb() {
    for l in &drain_lease_queue(false) {
        release_shm(l);
    }
    // SAFETY: called on backend exit after draining all local leases.
    unsafe { sift_pg_vml_cx_drop() };
    sync_idle();
}

pub fn sift_tbl_vm_lease_xact_cb(ev: c_int) {
    if ev != XACT_EVENT_COMMIT && ev != XACT_EVENT_ABORT && ev != XACT_EVENT_PREPARE {
        return;
    }
    let active_list: Vec<(RelFileLocator, u32, i32)> = VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        st.xact_epoch += 1;
        st.map.iter().filter(|(_, l)| !l.idle).map(|(&loc, l)| (loc, l.relid, l.slot)).collect()
    });
    for (loc, relid, slot) in active_list {
        if slot < 0 {
            // SAFETY: backend thread, `loc` is valid for the call.
            unsafe { sift_pg_vml_reset_run(relid, &loc) };
            if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(loc)) {
                release_shm(&l);
            }
        } else {
            // SAFETY: backend thread, `loc` is valid for the call.
            let left = unsafe { sift_pg_vml_run_left(relid, &loc) };
            if !left {
                if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(loc)) {
                    release_shm(&l);
                }
            } else {
                sift_shm_tid_lease_idle(slot);
                VM_LEASES.with(|c| c.borrow_mut().set_idle(loc, true));
            }
        }
    }
    sync_idle();
}

pub extern "C" fn sift_tbl_vm_lease_inval_cb(hashvalue: u32) {
    let candidates: Vec<(RelFileLocator, u32)> = VM_LEASES.with(|cell| {
        let st = cell.borrow();
        st.lru
            .iter()
            .filter_map(|&k| {
                let l = st.map.get(&k)?;
                (!l.stale).then_some((k, l.relhash))
            })
            .collect()
    });
    let hit_keys: Vec<RelFileLocator> = candidates
        .into_iter()
        .filter(|&(_, relhash)| sift_pg_vml_inval_hits(relhash, hashvalue))
        .map(|(k, _)| k)
        .collect();
    if hit_keys.is_empty() {
        return;
    }
    VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        for k in hit_keys {
            if let Some(l) = st.map.get_mut(&k)
                && !l.stale
            {
                l.stale = true;
                st.stale.push_back(k);
            }
        }
    });
}

pub fn sift_tbl_vm_lease_evict_cb() {
    for l in &drain_lease_queue(true) {
        // SAFETY: backend thread, `l.loc` is valid for the call.
        unsafe { sift_pg_vml_reset_run(l.relid, &l.loc) };
        release_shm(l);
    }
    // SAFETY: backend thread, drops the lease scratch context.
    unsafe { sift_pg_vml_cx_drop() };
    sync_idle();
}

pub unsafe fn sift_tbl_vm_lease_wake(rel: *mut sift_abi::HostRel, store: *mut sift_pg_table::types::CSiftF2Store) {
    let mut loc = RelFileLocator::default();
    let (mut relid, mut relhash) = (0u32, 0u32);
    // SAFETY: caller passes an open relation and live store.
    let next_vblock = unsafe {
        sift_pg_vml_rel_info(&*rel, &mut loc, &mut relid, &mut relhash);
        sift_pg_vml_store_next_vblock(&*store)
    };
    let wake_info = VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.woken_epoch == st.xact_epoch && st.woken == loc {
            return None;
        }
        st.woken = loc;
        st.woken_epoch = st.xact_epoch;
        let l = st.map.get(&loc)?;
        if !l.idle {
            return None;
        }
        let (slot, seq) = (l.slot, l.seq);
        st.set_idle(loc, false);
        Some((slot, seq))
    });
    if let Some((slot, seq)) = wake_info {
        sift_xact_touch();
        if sift_shm_tid_lease_wake((slot, seq)) {
            VM_LEASES.with(|cell| {
                let mut st = cell.borrow_mut();
                if let Some(l) = st.map.get_mut(&loc) {
                    l.lo = next_vblock;
                }
                VmLeaseState::remove_deque(&mut st.lru, loc);
                st.lru.push_back(loc);
            });
            sift_shm_tid_lease_set(slot, next_vblock);
        } else {
            if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(loc)) {
                release_shm(&l);
            }
            // SAFETY: caller passes a live store.
            unsafe { sift_pg_vml_store_clear_pool(&*store) };
        }
    }
    sync_idle();
}

pub unsafe fn sift_tbl_vm_lease_open(rel: *mut sift_abi::HostRel) {
    // SAFETY: caller passes an open relation on the backend thread.
    unsafe {
        tbl_pg_void(rel, || {
            sift_xact_touch();
            if sift_pg_vml_is_temp_or_recovery(&*rel) {
                return Ok(());
            }
            sift_pg_vml_ensure_hooks_try()?;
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
                let gone = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_pg_vml_rel_gone_try(s_relid, s_loc.rel_number, output, eb)
                })?;
                if gone && let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(s_loc)) {
                    release_shm(&l);
                }
            }
            let mut loc = RelFileLocator::default();
            let (mut relid, mut relhash) = (0u32, 0u32);
            sift_pg_vml_rel_info(&*rel, &mut loc, &mut relid, &mut relhash);
            let evicted = VM_LEASES.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.map.contains_key(&loc) {
                    return (true, None);
                }
                let ev = if st.map.len() >= SIFT_SHM_TID_LEASES {
                    st.idle_queue.front().copied().and_then(|ik| st.drop_entry(ik))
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
                let (slot, seq) = sift_shm_tid_lease_acquire(&loc)?.unwrap_or((-1, 0));
                let counted = if slot < 0 { sift_shm_tid_unleased(&loc, 1) } else { false };
                VM_LEASES.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.map.insert(
                        loc,
                        VmLease { loc, relid, relhash, slot, seq, idle: false, counted, stale: false, lo: u64::MAX },
                    );
                    st.lru.push_back(loc);
                });
            }
            sync_idle();
            Ok(())
        });
    }
}

pub unsafe fn sift_tbl_vm_lease_set(rel: *mut sift_abi::HostRel, lo: u64) {
    let mut loc = RelFileLocator::default();
    let (mut relid, mut relhash) = (0u32, 0u32);
    // SAFETY: caller passes an open relation.
    unsafe { sift_pg_vml_rel_info(&*rel, &mut loc, &mut relid, &mut relhash) };
    let slot = VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        let l = st.map.get_mut(&loc)?;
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

pub unsafe fn sift_tbl_vm_lease_release(rel: *mut sift_abi::HostRel) {
    let mut loc = RelFileLocator::default();
    let (mut relid, mut relhash) = (0u32, 0u32);
    // SAFETY: caller passes an open relation.
    unsafe { sift_pg_vml_rel_info(&*rel, &mut loc, &mut relid, &mut relhash) };
    if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(loc)) {
        release_shm(&l);
    }
    sync_idle();
}

pub unsafe fn sift_tbl_vm_fractions(
    rel: *mut sift_abi::HostRel,
    nblocks: u32,
    allvisible: *mut u32,
    allfrozen: *mut u32,
    allvisfrac: *mut f64,
) {
    // SAFETY: caller passes an open relation and valid writable output pointers.
    unsafe {
        tbl_pg_void(rel, || {
            let (av, af, frac) = (&mut *allvisible, &mut *allfrozen, &mut *allvisfrac);
            *av = 0;
            *af = 0;
            *frac = 0.0;
            let (mut active, mut total, mut vis, mut frz) = (false, 0u64, 0u32, 0u32);
            sift_pg_vml_meta_counts_try(&*rel, &mut active, &mut total, &mut vis, &mut frz)?;
            if active {
                sift_rs_vm_fractions(nblocks, total, vis, frz, av, af, frac);
            }
            Ok(())
        });
    }
}
