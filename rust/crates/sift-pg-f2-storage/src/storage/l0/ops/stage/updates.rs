use core::ffi::c_void;

use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_table::types::CTxnStage;

use super::rb_alloc_typed;
use crate::f2::storage::common::scope_free;
use crate::f2::storage::l0::ops::{
    CStageBy, SIFT_BOUND_TID_MAX, sift_r3_l0_cdi_restore_updates_try, sift_r3_l0_phase_visit, sift_r3_l0_spool_close,
    sift_r3_l0_spool_pool_try, sift_r3_l0_spool_read_try, sift_r3_l0_spool_rewind_try, sift_r3_l0_spool_write_top_try,
};

const UPDATE_UNCHANGED: u64 = SIFT_BOUND_TID_MAX + 1;

#[repr(C)]
struct UpdateQueue {
    next: *mut UpdateQueue,
    by: CStageBy,
    rows: *mut c_void,
    first: u64,
    n: u64,
    pos: u64,
}

unsafe fn drop_updates(head: *mut *mut UpdateQueue) {
    unsafe {
        let q = *head;
        let queue = &*q;
        *head = queue.next;
        if !queue.rows.is_null() {
            sift_r3_l0_spool_close(queue.rows.cast());
        }
        scope_free(q);
    }
}

/// Takes the next update from the queue, or nothing when it is not the one at `want`.
pub unsafe fn take_update(st: *mut CTxnStage, want: Option<u64>) -> Result<Option<(u64, CStageBy)>, SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(4);
        let head = (&raw mut (*st).updates).cast::<*mut UpdateQueue>();
        let Some(q) = (*head).as_mut() else {
            return Ok(None);
        };
        let tid = q.first & SIFT_BOUND_TID_MAX;
        if want.is_some_and(|want| want != tid) {
            return Ok(None);
        }
        let by = CStageBy { unchanged: q.first & UPDATE_UNCHANGED != 0, ..q.by };
        q.pos += 1;
        if q.pos == q.n {
            drop_updates(head);
        } else {
            if q.pos == 1 {
                sift_r3_l0_spool_rewind_try(q.rows.cast())?;
            }
            sift_r3_l0_spool_read_try(q.rows.cast(), (&raw mut q.first).cast(), 8)?;
        }
        Ok(Some((tid, by)))
    }
}

pub unsafe fn sift_r3_stage_queue_update(
    st: *mut CTxnStage,
    pool: *mut c_void,
    mut tid: u64,
    by: CStageBy,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(3);
        if by.unchanged {
            tid |= UPDATE_UNCHANGED;
        }
        let _mcxt = PgMcxtGuard::switch((*st).cx);
        let head = (&raw mut (*st).updates).cast::<*mut UpdateQueue>();
        let queue = if let Some(q) = (*head).as_mut()
            && q.by.cid == by.cid
            && q.by.sub == by.sub
            && q.pos == 0
        {
            if q.rows.is_null() {
                q.rows = sift_r3_l0_spool_pool_try(pool)?;
            }
            sift_r3_l0_spool_write_top_try(q.rows.cast(), (&raw const tid).cast(), 8)?;
            q
        } else {
            let nq: *mut UpdateQueue = rb_alloc_typed((*st).cx, 1, true)?;
            let q = &mut *nq;
            q.next = *head;
            q.first = tid;
            q.by = by;
            q.by.provisional = false;
            *head = nq;
            (*st).sub_max = (*st).sub_max.max(by.sub);
            q
        };
        queue.n += 1;
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_drain_updates(rel: *mut HostRel, st: *mut CTxnStage) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(5);
        let head = (&raw mut (*st).updates).cast::<*mut UpdateQueue>();
        if rel.is_null() {
            while !(*head).is_null() {
                drop_updates(head);
            }
            return Ok(());
        }
        if !(*head).is_null() {
            sift_r3_l0_cdi_restore_updates_try(rel, st)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_stage_updates_end_sub(st: *mut CTxnStage, sub: u32, parent: u32) {
    unsafe {
        sift_r3_l0_phase_visit(6);
        let head = (&raw mut (*st).updates).cast::<*mut UpdateQueue>();
        while !(*head).is_null() && (**head).by.sub == sub && parent == 0 {
            drop_updates(head);
        }
        let mut q = *head;
        while let Some(queue) = q.as_mut()
            && queue.by.sub == sub
        {
            queue.by.sub = parent;
            q = queue.next;
        }
    }
}
