use crate::common::CSiftTouched;
use crate::common::{
    SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT,
    XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PRE_COMMIT, XACT_EVENT_PREPARE,
};
use crate::lock::esc_ops::sift_esc_pre_prepare;
use crate::lock::ovf::{
    sift_rowlock_area_map, sift_rowlock_area_mapped, sift_rowlock_chunks_release, sift_rowlock_find,
    sift_rowlock_kept_at_end, sift_rowlock_stripe_acquire, sift_rowlock_sweep,
};
use crate::lock::tier1::sift_rowlock_release_tier1;
use crate::lock::tier1_settle::{
    LW_EXCLUSIVE, ROWS_TBL, SETTLE_WINDOW, SIFT_ROWLOCK_PARTITIONS, SpillSettleArg,
    TransactionIdIsCurrentTransactionId, XACT_EVENT_PRE_PREPARE, abort_sweep, reclaimable, settle_batch, settle_one,
    sift_esc_note_tier1_release, sift_esc_prepared, sift_esc_subxact_event, sift_esc_xact_end, sift_hold_drop,
    sift_hold_mode, sift_hold_set_mode, sift_lock_2pc_mark_prepared, sift_lock_2pc_prepare_row,
    sift_r3_t1_oldest_needed, sift_r3_t1_point_prepare_rows, sift_r3_t1_stripe_cond_acquire, sift_r3_t1_stripe_empty,
    sift_r3_t1_stripe_of, sift_r3_t1_xact_xmin, sift_rowlock_spill_has_runs, sift_rowlock_spill_merge_batches,
    sift_rowlock_spill_reset, sift_touched_at, sift_touched_count, sift_touched_promote, sift_touched_remove,
    sift_touched_reset, sift_touched_sub_close, sift_touched_sub_first, spill_settle_cb, stripe_unlock,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_table_f2::lock::RowLockEntry;
unsafe extern "C" fn spill_prepare_cb(recs: *const CSiftTouched, n: u32, _arg: *mut c_void) {
    unsafe {
        if recs.is_null() || n == 0 {
            return;
        }
        let slice = sift_pg_base::guard::opt_slice(recs, n as usize);
        for r in slice {
            sift_lock_2pc_prepare_row(r);
        }
    }
}
pub fn sweep_all(drop_entry: &mut dyn FnMut(&mut RowLockEntry) -> bool) {
    let rows = ROWS_TBL.get();
    if rows.is_null() {
        return;
    }
    for si in 0..(SIFT_ROWLOCK_PARTITIONS as i32) {
        // SAFETY: a table that is not null stays mapped for the life of the backend.
        unsafe {
            if sift_r3_t1_stripe_empty(rows, si) {
                continue;
            }
            sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
            sift_rowlock_sweep(rows, si, drop_entry);
            stripe_unlock(rows, si);
        }
    }
}
unsafe fn retag_holder_cb(t: *const CSiftTouched, parent: u32) {
    unsafe {
        let rows = ROWS_TBL.get();
        if rows.is_null() || t.is_null() {
            return;
        }
        let tr = &*t;
        let si = sift_r3_t1_stripe_of(&tr.key);
        sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
        let e = sift_rowlock_find(rows, si, &tr.key);
        if !e.is_null() {
            for i in 0..c_int::from((*e).nholders) {
                if (*e).holders[i as usize].xid != tr.xid {
                    continue;
                }
                let mut same = -1;
                for j in 0..c_int::from((*e).nholders) {
                    if j != i
                        && (*e).holders[j as usize].subxid == parent
                        && TransactionIdIsCurrentTransactionId((*e).holders[j as usize].xid)
                    {
                        same = j;
                        break;
                    }
                }
                if same < 0 {
                    (*e).holders[i as usize].subxid = parent;
                } else {
                    let m = sift_hold_mode(&*e, same).max(sift_hold_mode(&*e, i));
                    sift_hold_set_mode(&mut *e, same, m);
                    sift_hold_drop(&mut *e, i);
                }
                break;
            }
        }
        stripe_unlock(rows, si);
    }
}
/// Only an event before the commit may fail the transaction: an error while it ends starts the abort again.
pub unsafe extern "C" fn sift_tbl_rowlock_xact_callback(event: c_int, _arg: *mut c_void) {
    let settle = || unsafe {
        let commit = event == XACT_EVENT_COMMIT || event == XACT_EVENT_PARALLEL_COMMIT;
        let rows = ROWS_TBL.get();
        if event == XACT_EVENT_PRE_COMMIT && !rows.is_null() {
            sift_rowlock_area_map(rows);
        }
        if event == XACT_EVENT_PRE_PREPARE {
            {
                sift_esc_pre_prepare(sift_rowlock_release_tier1);
                sift_r3_t1_point_prepare_rows();
                let n = sift_touched_count();
                for i in 0..n {
                    let t = sift_touched_at(i);
                    sift_lock_2pc_prepare_row(&t);
                }
                if sift_rowlock_spill_has_runs() {
                    let _ =
                        sift_rowlock_spill_merge_batches(ptr::null(), 0, 0, false, spill_prepare_cb, ptr::null_mut());
                }
                sift_esc_prepared();
            }
            return;
        }
        if event != XACT_EVENT_PREPARE && !commit && event != XACT_EVENT_ABORT && event != XACT_EVENT_PARALLEL_ABORT {
            return;
        }
        if event == XACT_EVENT_PREPARE {
            sift_lock_2pc_mark_prepared();
        } else if !rows.is_null() {
            let n = sift_touched_count() as usize;
            if n > 0 {
                let cap = SETTLE_WINDOW.min(n);
                let mut recs = vec![crate::common::CSiftTouched::default(); cap];
                let mut settled = vec![false; cap];
                for base in (0..n).step_by(cap) {
                    let w = cap.min(n - base);
                    for (j, slot) in recs.iter_mut().enumerate().take(w) {
                        *slot = sift_touched_at((base + j) as u32);
                    }
                    settle_batch(rows, &recs[..w], commit, false, Some(&mut settled[..w]), ptr::null());
                }
            }
            if sift_rowlock_spill_has_runs() {
                let mut a = SpillSettleArg { commit, keep_staged: false, esc_loc: ptr::null() };
                if !sift_rowlock_spill_merge_batches(ptr::null(), 0, 0, !commit, spill_settle_cb, (&raw mut a).cast())
                    && !commit
                {
                    sweep_all(&mut abort_sweep);
                }
            }
        }
        sift_rowlock_chunks_release();
        if !rows.is_null() && (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT) {
            let mut o = crate::lock::tier1_settle::Outside::new(ptr::null_mut());
            let touched = sift_touched_count() > 0 || sift_rowlock_spill_has_runs();
            let xmin = sift_r3_t1_xact_xmin();
            if sift_rowlock_area_mapped() {
                for si in 0..(SIFT_ROWLOCK_PARTITIONS as i32) {
                    let kept = sift_rowlock_kept_at_end(rows, si, touched, xmin);
                    if kept == 0 {
                        continue;
                    }
                    if o.horizon == 0 {
                        o.horizon = sift_r3_t1_oldest_needed();
                    }
                    if kept >= o.horizon || !sift_r3_t1_stripe_cond_acquire(rows, si) {
                        continue;
                    }
                    sift_rowlock_sweep(rows, si, &mut |entry| reclaimable(entry, &mut o));
                    stripe_unlock(rows, si);
                }
            }
        }
        sift_rowlock_spill_reset();
        sift_touched_reset();
        sift_esc_xact_end(event);
    };
    if event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE {
        sift_pg_base::ffi_catch_keep!((), settle());
    } else {
        sift_pg_base::ffi_catch_or!((), settle());
    }
}
pub unsafe extern "C" fn sift_tbl_rowlock_subxact_cb(event: c_int, mysubid: u32, parentsubid: u32, _arg: *mut c_void) {
    unsafe {
        if event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB {
            return;
        }
        if event == SUBXACT_EVENT_COMMIT_SUB {
            sift_touched_promote(mysubid, parentsubid, Some(retag_holder_cb));
        } else {
            let rows = ROWS_TBL.get();
            loop {
                let i = sift_touched_sub_first(mysubid);
                if i < 0 {
                    break;
                }
                let t = sift_touched_at(i as u32);
                let _ = sift_touched_remove(i as u32);
                if !rows.is_null() {
                    let _ = settle_one(rows, &t, false, false);
                }
                sift_esc_note_tier1_release(&t.key.locator, t.part_id, 1);
            }
            sift_touched_sub_close(mysubid);
        }
        sift_esc_subxact_event(event, mysubid, parentsubid);
    }
}
