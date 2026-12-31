use core::cell::Cell;
use core::mem::size_of;

use sift_abi::HostRel;
use sift_abi::handles::SiftSpool;
use sift_host::SiftError;
use sift_host::engine_abi_types::CSiftSpoolPool;
use sift_pg_base::pg::{PgMcxtGuard, guard};
use sift_pg_core::sys::runtime::spool::{
    sift_spool_close, sift_spool_pool, sift_spool_read, sift_spool_rewind, sift_spool_write,
};
use sift_pg_sys::pg;
use sift_pg_table::types::CTxnStage;

use super::rb_alloc_typed;
use crate::f2::storage::col_delta::host_fb::sift_cdi_restore_updates;
use crate::f2::storage::common::scope_free;
use crate::f2::storage::l0::ops::pg::calls::work_mem_bytes;
use crate::f2::storage::l0::ops::{CStageBy, SIFT_BOUND_TID_MAX, sift_r3_l0_phase_visit};

const UPDATE_UNCHANGED: u64 = SIFT_BOUND_TID_MAX + 1;

sift_pg_base::pg_backend_local! {
    static POOL: Cell<CSiftSpoolPool> = const { Cell::new(CSiftSpoolPool { budget: 0, used: 0 }) };
}

/// Forgets the memory of the queues, which end with their transaction.
pub(super) fn reset_pool() {
    POOL.with(|pool| pool.set(CSiftSpoolPool::default()));
}

/// A file for the addresses of a queue. All queues share a quarter of `work_mem`.
fn new_spool() -> Result<*mut SiftSpool, SiftError> {
    let pool = POOL.with(Cell::as_ptr);
    // SAFETY: the pool lives as long as the backend.
    Ok(guard(|| unsafe {
        (*pool).budget = (work_mem_bytes() / 4) as usize;
        sift_spool_pool(pool)
    })?)
}

/// Adds an address. The file belongs to the transaction, not to the subtransaction that runs.
///
/// # Safety
/// `rows` is an open spool.
unsafe fn write_tid(rows: *mut SiftSpool, tid: u64) -> Result<(), SiftError> {
    let owner = &raw mut pg::CurrentResourceOwner;
    // SAFETY: only this thread uses the current owner, which is as before afterwards, also after an error.
    unsafe {
        let before = owner.replace((&raw const pg::TopTransactionResourceOwner).read());
        let written = guard(|| sift_spool_write(rows, (&raw const tid).cast(), size_of::<u64>()));
        owner.write(before);
        Ok(written?)
    }
}

#[repr(C)]
struct UpdateQueue {
    next: *mut UpdateQueue,
    by: CStageBy,
    rows: *mut SiftSpool,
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
            sift_spool_close(queue.rows);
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
                guard(|| sift_spool_rewind(q.rows))?;
            }
            guard(|| sift_spool_read(q.rows, (&raw mut q.first).cast(), size_of::<u64>()))?;
        }
        Ok(Some((tid, by)))
    }
}

pub unsafe fn sift_r3_stage_queue_update(st: *mut CTxnStage, mut tid: u64, by: CStageBy) -> Result<(), SiftError> {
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
                q.rows = new_spool()?;
            }
            write_tid(q.rows, tid)?;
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
pub unsafe fn sift_r3_stage_drain_updates(rel: *mut HostRel, st: *mut CTxnStage) -> Result<(), SiftError> {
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
            guard(|| sift_cdi_restore_updates(rel, st))?;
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
