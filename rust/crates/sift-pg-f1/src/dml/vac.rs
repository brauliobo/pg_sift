use crate::dml::c_prims::{ptr_at, rel_off};
use crate::dml::leaf::{t1_xid_did_commit, t1_xid_in_progress, t1_xid_is_current};
use crate::dml::mvcc::{CSiftTblDel, del_of, sift_tbl_xid_aborted};
use crate::table::common::tbl_pg_val;
use crate::tomb::abi::{CSiftTombLog, CSiftTombWalk};
use crate::tomb::iter::{
    sift_rs_f1_tomb_walk_begin, sift_rs_f1_tomb_walk_next, sift_tomb_walk_end,
};
use crate::tomb::runtime::{sift_rs_f1_tomb_find, sift_rs_f1_tomb_hot_pred, sift_rs_f1_tomb_sync};
use core::cell::RefCell;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::ffi::{CItemPointerData, CSiftTomb};
use sift_abi::{HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_table_f1::vac_engine::{
    F1DelLookup, F1MaintRuntime, F1TombView, F1VacBatch, F1VacOracle, FROZEN_XID, TombKeepAction,
    xid_precedes,
};
const _: () = assert!(size_of::<CSiftTblDel>() == 40);
sift_pg_base::pg_backend_local! {
    static F1_MAINT_RT: RefCell<F1MaintRuntime> = RefCell::new(F1MaintRuntime::default());
}
/// Transaction and tombstone lookups of one relation whose state outlives the oracle.
#[derive(Copy, Clone)]
pub(crate) struct VacOracle {
    tomb: *mut CSiftTombLog,
}
impl VacOracle {
    /// # Safety
    /// `st` is the live state of an open relation and stays valid while the oracle or a walk of it exists.
    pub(crate) unsafe fn new(st: *const HostTableState) -> Self {
        // SAFETY: the caller passes a live state, which embeds its tombstone log.
        let tomb = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
        Self { tomb: tomb.cast() }
    }
    pub(crate) fn tomb_log(&self) -> *mut CSiftTombLog {
        self.tomb
    }
    fn hot_pred(&self, key: u64) -> Result<Option<u64>, SiftError> {
        let (mut pred, mut found) = (0, false);
        // SAFETY: `new` requires a live state, so its log is live.
        unsafe { sift_rs_f1_tomb_hot_pred(self.tomb, key, &mut pred, &mut found)? };
        Ok(found.then_some(pred))
    }
    pub(crate) fn chain_root(&self, mut key: u64) -> Result<u64, SiftError> {
        while let Some(pred) = self.hot_pred(key)? {
            key = pred;
        }
        Ok(key)
    }
    pub(crate) fn walk(&self) -> Result<TombWalk, SiftError> {
        let mut walk = TombWalk(CSiftTombWalk::new_zeroed());
        // SAFETY: `new` requires a live state, so its log is live.
        unsafe { sift_rs_f1_tomb_walk_begin(&mut walk.0, self.tomb)? };
        Ok(walk)
    }
}
/// # Safety
/// `rel` is an open relation and `oracle` was made from its state.
pub(crate) unsafe fn sync_all_tombs(
    rel: *mut HostRel,
    oracle: &VacOracle,
) -> Result<(), SiftError> {
    // SAFETY: the caller passes an open relation; its log and the directory slot of the log are live.
    unsafe { sift_rs_f1_tomb_sync(rel, oracle.tomb, (*(*oracle.tomb).dir).cast(), true) }
}
pub(crate) struct TombWalk(CSiftTombWalk);
impl TombWalk {
    pub(crate) fn next_entry(&mut self) -> Result<Option<NonNull<CSiftTomb>>, SiftError> {
        let mut entry = ptr::null_mut();
        // SAFETY: `VacOracle::walk` began this walk over a live log.
        unsafe { sift_rs_f1_tomb_walk_next(&mut self.0, &mut entry)? };
        Ok(NonNull::new(entry))
    }
    pub(crate) fn next_view(&mut self) -> Result<Option<F1TombView>, SiftError> {
        // SAFETY: the walk returns a live entry, which is copied before the walk goes on.
        Ok(self
            .next_entry()?
            .map(|e| tomb_view(unsafe { &*e.as_ptr() })))
    }
}
impl Drop for TombWalk {
    fn drop(&mut self) {
        // SAFETY: the walk owns the cursors that `walk_begin` allocated.
        unsafe { sift_tomb_walk_end(&mut self.0) };
    }
}
impl F1VacOracle for VacOracle {
    fn xid_did_commit(&mut self, xid: u32) -> bool {
        t1_xid_did_commit(xid)
    }
    fn xid_aborted(&mut self, xid: u32) -> bool {
        sift_tbl_xid_aborted(xid)
    }
    fn xid_in_progress(&mut self, xid: u32) -> bool {
        t1_xid_in_progress(xid)
    }
    fn xid_is_current(&mut self, xid: u32) -> bool {
        t1_xid_is_current(xid)
    }
    fn del_state(&mut self, key: u64) -> Result<F1DelLookup, SiftError> {
        let (mut n, mut found) = (0, ptr::null());
        // SAFETY: `new` requires a live state; the entries found stay valid until the next lookup.
        let ents = unsafe {
            sift_rs_f1_tomb_find(self.tomb, key, &mut n, &mut found)?;
            opt_slice(found, n.max(0) as usize)
        };
        let del = del_of(ents);
        Ok(F1DelLookup {
            state: del.state,
            xid: del.xid,
            hot: del.hot,
            succ: del.succ,
        })
    }
    fn hot_member(&mut self, key: u64) -> Result<bool, SiftError> {
        Ok(self.hot_pred(key)?.is_some())
    }
}
#[inline]
fn ip_to_key(ip: CItemPointerData) -> u64 {
    let blk = (u64::from(ip.bi_hi) << 16) | u64::from(ip.bi_lo);
    (blk << 16) | u64::from(ip.ip_posid)
}
#[inline]
fn tomb_view(e: &CSiftTomb) -> F1TombView {
    F1TombView {
        key: e.key,
        xid: e.xid,
        cid: e.cid,
        succ: e.succ,
        kind: e.kind,
        flags: e.flags,
    }
}
pub(crate) unsafe extern "C" fn vac_dead_has(
    ip: *mut CItemPointerData,
    batch: *mut F1VacBatch,
) -> bool {
    // SAFETY: the bulk delete passes a row address and the batch it was started with.
    unsafe { (*batch).dead_has(ip_to_key(*ip)) }
}
pub(crate) unsafe extern "C" fn vac_index_dead_has(
    ip: *mut CItemPointerData,
    batch: *mut F1VacBatch,
) -> bool {
    // SAFETY: the index bulk delete passes a row address and the batch it was started with.
    unsafe { (*batch).index_dead_has(ip_to_key(*ip)) }
}
pub(crate) struct TombKeep<'a> {
    pub batch: &'a mut F1VacBatch,
    pub oracle: VacOracle,
}
impl TombKeep<'_> {
    pub(crate) fn keep(&mut self, e: CSiftTomb) -> Result<Option<CSiftTomb>, SiftError> {
        let action = self
            .batch
            .eval_tomb_keep(&mut self.oracle, &tomb_view(&e))?;
        Ok(match action {
            TombKeepAction::Drop => None,
            TombKeepAction::KeepUnchanged => Some(e),
            TombKeepAction::KeepRewrite { new_succ } => Some(CSiftTomb {
                succ: new_succ,
                xid: FROZEN_XID,
                cid: 0,
                ..e
            }),
        })
    }
}
pub(crate) unsafe extern "C" fn vac_tomb_keep(e: *mut CSiftTomb, keep: *mut TombKeep<'_>) -> bool {
    // SAFETY: the log rewrite passes a live entry and the `TombKeep` it was started with.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let kept = (*keep).keep(*e)?;
            if let Some(kept) = kept {
                *e = kept;
            }
            Ok(kept.is_some())
        })
    }
}
pub(crate) fn sift_rs_f1_maint_set_flag(which: c_int, val_u64: u64) {
    F1_MAINT_RT.with(|c| {
        let mut rt = c.borrow_mut();
        match which {
            1 => rt.maintaining = val_u64 != 0,
            2 => rt.pass_max_active = val_u64 as i32,
            3 => rt.space_cap = val_u64,
            4 => rt.merge_cap = val_u64,
            5 => rt.pass_cleared = val_u64 != 0,
            6 => rt.worker_tombs = val_u64,
            7 => rt.worker_scans = val_u64,
            _ => {}
        }
    });
}
pub(crate) fn sift_rs_f1_maint_get_flag(which: c_int) -> u64 {
    F1_MAINT_RT.with(|c| {
        let rt = c.borrow();
        match which {
            1 => u64::from(rt.maintaining),
            2 => rt.pass_max_active as u64,
            3 => rt.space_cap,
            4 => rt.merge_cap,
            5 => u64::from(rt.merge_capped),
            6 => rt.merge_bytes,
            7 => rt.worker_tombs,
            8 => rt.worker_scans,
            _ => 0,
        }
    })
}
pub(crate) fn sift_rs_f1_maint_merge_done(bytes: u64, cap: u64) {
    F1_MAINT_RT.with(|c| c.borrow_mut().record_merge_finish(bytes, cap));
}
pub(crate) fn sift_rs_f1_maint_pass_worked(
    promoted: c_int,
    merged: c_int,
    blocks_before: u32,
    blocks_after: u32,
) -> bool {
    F1_MAINT_RT.with(|c| {
        c.borrow()
            .pass_found_work(promoted, merged, blocks_before, blocks_after)
    })
}
pub(crate) fn sift_rs_f1_maint_worker_idle(
    initial: bool,
    first_is_space: bool,
    found_work: bool,
    cur_idle: c_int,
) -> c_int {
    F1_MAINT_RT.with(|c| {
        let rt = c.borrow();
        if initial {
            rt.worker_initial_idle(first_is_space, found_work)
        } else {
            rt.worker_next_idle(found_work, cur_idle)
        }
    })
}
pub(crate) fn sift_rs_f1_tomb_is_older(xid: u32, horizon: u32) -> bool {
    xid != FROZEN_XID && xid_precedes(xid, horizon)
}
