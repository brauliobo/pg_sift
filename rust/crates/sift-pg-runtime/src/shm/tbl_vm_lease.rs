use crate::crt::dispatch::sift_xact_touch;
use crate::shm::tid::{
    SIFT_SHM_TID_LEASES, sift_shm_tid_lease_acquire, sift_shm_tid_lease_idle,
    sift_shm_tid_lease_release, sift_shm_tid_lease_set, sift_shm_tid_lease_wake,
    sift_shm_tid_unleased,
};
use crate::table::common::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE, tbl_pg_void};
use core::cell::RefCell;
use core::ffi::c_int;
use core::sync::atomic::Ordering;
pub use sift_pg_table::types::SIFT_TBL_VM_IDLE_LEASES;
use sift_shm::RelFileLocator;
use std::collections::{HashMap, VecDeque};
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct LeaseLocKey {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
}
impl From<RelFileLocator> for LeaseLocKey {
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
    map: HashMap<LeaseLocKey, VmLease>,
    lru: VecDeque<LeaseLocKey>,
    idle_queue: VecDeque<LeaseLocKey>,
    stale: VecDeque<LeaseLocKey>,
    idle_count: i32,
    xact_epoch: u64,
    woken_epoch: u64,
    woken: LeaseLocKey,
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
            woken: LeaseLocKey {
                spc_oid: 0,
                db_oid: 0,
                rel_number: 0,
            },
        }
    }
    fn remove_deque(q: &mut VecDeque<LeaseLocKey>, k: LeaseLocKey) {
        if let Some(pos) = q.iter().position(|&x| x == k) {
            q.remove(pos);
        }
    }
    fn set_idle(&mut self, k: LeaseLocKey, idle: bool) {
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
    fn drop_entry(&mut self, k: LeaseLocKey) -> Option<VmLease> {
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
use crate::table::leaf::vm::{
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
    SIFT_TBL_VM_IDLE_LEASES.store(n, Ordering::Relaxed);
}
fn release_shm(l: &VmLease) {
    if l.slot >= 0 {
        sift_shm_tid_lease_release(l.slot, l.seq);
    }
    if l.counted {
        let _ = sift_shm_tid_unleased(&l.loc, -1);
    }
}
fn drain_lease_queue(use_idle: bool) -> Vec<VmLease> {
    VM_LEASES.with(|cell| {
        let mut st = cell.borrow_mut();
        let keys: Vec<LeaseLocKey> = if use_idle {
            st.idle_queue.iter().copied().collect()
        } else {
            st.lru.iter().copied().collect()
        };
        keys.into_iter().filter_map(|k| st.drop_entry(k)).collect()
    })
}
pub unsafe fn sift_rs_vm_fractions(
    nblocks: u32,
    total_vblocks: u64,
    visible_vblocks: u32,
    frozen_vblocks: u32,
    allvisible: *mut u32,
    allfrozen: *mut u32,
    allvisfrac: *mut f64,
) {
    unsafe {
        *allvisible = 0;
        *allfrozen = 0;
        *allvisfrac = 0.0;
        if total_vblocks == 0 {
            return;
        }
        let (total, vis) = (total_vblocks as f64, f64::from(visible_vblocks));
        let frz = f64::from(frozen_vblocks);
        let frac = (vis / total).min(1.0);
        *allvisfrac = frac;
        *allvisible = (f64::from(nblocks) * frac).round_ties_even() as u32;
        *allfrozen = (f64::from(nblocks) * (frz / total).min(frac)).round_ties_even() as u32;
    }
}
pub unsafe fn sift_tbl_vm_active(rel: *mut sift_abi::HostRel) -> bool {
    sift_pg_vml_is_active(rel)
}
pub fn sift_tbl_vm_lease_exit_cb() {
    for l in &drain_lease_queue(false) {
        release_shm(l);
    }
    unsafe { sift_pg_vml_cx_drop() };
    sync_idle();
}
pub fn sift_tbl_vm_lease_xact_cb(ev: c_int) {
    unsafe {
        if ev != XACT_EVENT_COMMIT && ev != XACT_EVENT_ABORT && ev != XACT_EVENT_PREPARE {
            return;
        }
        let active_list: Vec<(LeaseLocKey, u32, RelFileLocator, i32)> = VM_LEASES.with(|cell| {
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
                sift_pg_vml_reset_run(relid, &loc);
                if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(k)) {
                    release_shm(&l);
                }
            } else {
                let left = sift_pg_vml_run_left(relid, &loc);
                if !left {
                    if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(k)) {
                        release_shm(&l);
                    }
                } else {
                    sift_shm_tid_lease_idle(slot);
                    VM_LEASES.with(|c| c.borrow_mut().set_idle(k, true));
                }
            }
        }
        sync_idle();
    }
}
pub extern "C" fn sift_tbl_vm_lease_inval_cb(hashvalue: u32) {
    let candidates: Vec<(LeaseLocKey, u32)> = VM_LEASES.with(|cell| {
        let st = cell.borrow();
        st.lru
            .iter()
            .filter_map(|&k| {
                let l = st.map.get(&k)?;
                (!l.stale).then_some((k, l.relhash))
            })
            .collect()
    });
    let hit_keys: Vec<LeaseLocKey> = candidates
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
    unsafe {
        for l in &drain_lease_queue(true) {
            sift_pg_vml_reset_run(l.relid, &l.loc);
            release_shm(l);
        }
        sift_pg_vml_cx_drop();
        sync_idle();
    }
}
pub unsafe fn sift_tbl_vm_lease_wake(
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
) {
    unsafe {
        let mut loc = RelFileLocator::default();
        let (mut relid, mut relhash) = (0u32, 0u32);
        let next_vblock = {
            sift_pg_vml_rel_info(rel, &mut loc, &mut relid, &mut relhash);
            sift_pg_vml_store_next_vblock(&*store)
        };
        let k = LeaseLocKey::from(loc);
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
            let (slot, seq) = (l.slot, l.seq);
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
                    release_shm(&l);
                }
                sift_pg_vml_store_clear_pool(&*store);
            }
        }
        sync_idle();
    }
}
pub unsafe fn sift_tbl_vm_lease_open(rel: *mut sift_abi::HostRel) {
    unsafe {
        tbl_pg_void(rel, || {
            sift_xact_touch();
            if sift_pg_vml_is_temp_or_recovery(rel) {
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
                if gone {
                    if let Some(l) =
                        VM_LEASES.with(|c| c.borrow_mut().drop_entry(LeaseLocKey::from(s_loc)))
                    {
                        release_shm(&l);
                    }
                }
            }
            let mut loc = RelFileLocator::default();
            let (mut relid, mut relhash) = (0u32, 0u32);
            sift_pg_vml_rel_info(rel, &mut loc, &mut relid, &mut relhash);
            let k = LeaseLocKey::from(loc);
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
pub unsafe fn sift_tbl_vm_lease_set(rel: *mut sift_abi::HostRel, lo: u64) {
    let mut loc = RelFileLocator::default();
    let (mut relid, mut relhash) = (0u32, 0u32);
    unsafe { sift_pg_vml_rel_info(rel, &mut loc, &mut relid, &mut relhash) };
    let k = LeaseLocKey::from(loc);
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
pub unsafe fn sift_tbl_vm_lease_release(rel: *mut sift_abi::HostRel) {
    let mut loc = RelFileLocator::default();
    let (mut relid, mut relhash) = (0u32, 0u32);
    unsafe { sift_pg_vml_rel_info(rel, &mut loc, &mut relid, &mut relhash) };
    if let Some(l) = VM_LEASES.with(|c| c.borrow_mut().drop_entry(LeaseLocKey::from(loc))) {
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
    unsafe {
        tbl_pg_void(rel, || {
            *allvisible = 0;
            *allfrozen = 0;
            *allvisfrac = 0.0;
            let (mut active, mut total, mut vis, mut frz) = (false, 0u64, 0u32, 0u32);
            { sift_pg_vml_meta_counts_try(rel, &mut active, &mut total, &mut vis, &mut frz) }?;
            if active {
                sift_rs_vm_fractions(nblocks, total, vis, frz, allvisible, allfrozen, allvisfrac);
            }
            Ok(())
        });
    }
}
