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

use crate::f2::storage::col_delta::host_fb::sift_cdi_restore_updates;
use crate::f2::storage::l0::ops::pg::calls::work_mem_bytes;
use crate::f2::storage::l0::ops::{CStageBy, SIFT_BOUND_TID_MAX, sift_r3_l0_phase_visit};
use core::ptr;
use sift_pg_table::types::StageUpdates;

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

/// Ends the queue that is read first.
unsafe fn drop_last(updates: &mut Vec<StageUpdates>) {
    if let Some(queue) = updates.pop().filter(|queue| !queue.spool.is_null()) {
        unsafe { sift_spool_close(queue.spool) };
    }
}

/// Takes the next update from the queue, or nothing when it is not the one at `want`.
pub unsafe fn take_update(st: &mut CTxnStage, want: Option<u64>) -> Result<Option<(u64, CStageBy)>, SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(4);
        let updates = &mut st.updates;
        let Some(q) = updates.last_mut() else {
            return Ok(None);
        };
        let tid = q.first & SIFT_BOUND_TID_MAX;
        if want.is_some_and(|want| want != tid) {
            return Ok(None);
        }
        let by = CStageBy { unchanged: q.first & UPDATE_UNCHANGED != 0, ..q.by };
        q.taken += 1;
        if q.taken == q.count {
            drop_last(updates);
        } else {
            if q.taken == 1 {
                guard(|| sift_spool_rewind(q.spool))?;
            }
            guard(|| sift_spool_read(q.spool, (&raw mut q.first).cast(), size_of::<u64>()))?;
        }
        Ok(Some((tid, by)))
    }
}

pub unsafe fn sift_r3_stage_queue_update(st: &mut CTxnStage, tid: u64, by: CStageBy) -> Result<(), SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(3);

        let tid = tid | if by.unchanged { UPDATE_UNCHANGED } else { 0 };
        let _mcxt = PgMcxtGuard::switch(st.cx);
        let is_same = |q: &&mut StageUpdates| q.by.cid == by.cid && q.by.sub == by.sub && q.taken == 0;
        if let Some(q) = st.updates.last_mut().filter(is_same) {
            if q.spool.is_null() {
                q.spool = new_spool()?;
            }
            write_tid(q.spool, tid)?;
            q.count += 1;
        } else {
            let by = CStageBy { provisional: false, ..by };
            st.updates.push(StageUpdates { by, spool: ptr::null_mut(), first: tid, count: 1, taken: 0 });
            st.sub_max = st.sub_max.max(by.sub);
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_drain_updates(
    rel: Option<&HostRel>,
    st: &mut CTxnStage,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_l0_phase_visit(5);
        if let Some(rel) = rel {
            if !st.updates.is_empty() {
                guard(|| sift_cdi_restore_updates(rel.as_ptr(), st))?;
            }
        } else {
            while !st.updates.is_empty() {
                drop_last(&mut st.updates);
            }
        }
        Ok(())
    }
}
/// Gives the queued updates of a subtransaction to its parent, or drops them when it has none left.
pub unsafe fn sift_stage_updates_end_sub(updates: &mut Vec<StageUpdates>, sub: u32, parent: Option<u32>) {
    sift_r3_l0_phase_visit(6);
    let Some(parent) = parent else {
        while updates.last().is_some_and(|q| q.by.sub == sub) {
            unsafe { drop_last(updates) };
        }
        return;
    };
    updates.iter_mut().rev().take_while(|q| q.by.sub == sub).for_each(|q| q.by.sub = parent);
}
