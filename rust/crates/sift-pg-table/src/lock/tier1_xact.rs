use crate::common::CSiftTouched;
use crate::common::{
    SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT,
    XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PRE_COMMIT, XACT_EVENT_PREPARE,
};
use crate::leaf::lock::{rowlock_area_mapped, rowlock_chunks_release, rowlock_table};
use crate::lock::esc_ops::sift_esc_pre_prepare;
use crate::lock::held::ExclusiveEntry;
use crate::lock::tier1_settle::{
    SETTLE_WINDOW, SIFT_ROWLOCK_PARTITIONS, TransactionIdIsCurrentTransactionId, XACT_EVENT_PRE_PREPARE, abort_sweep,
    reclaimable, settle_batch, settle_one, sift_esc_note_tier1_release, sift_esc_prepared, sift_esc_subxact_event,
    sift_esc_xact_end, sift_hold_drop, sift_hold_mode, sift_hold_set_mode, sift_lock_2pc_mark_prepared,
    sift_lock_2pc_prepare_row, sift_r3_t1_oldest_needed, sift_r3_t1_point_prepare_rows, sift_r3_t1_xact_xmin,
    sift_rowlock_spill_has_runs, sift_rowlock_spill_merge_batches, sift_rowlock_spill_reset, sift_touched_at,
    sift_touched_count, sift_touched_promote, sift_touched_remove, sift_touched_reset, sift_touched_sub_close,
    sift_touched_sub_first,
};
use core::ffi::{c_int, c_void};
use sift_table_f2::lock::RowLockEntry;
pub fn sweep_all(drop_entry: &mut dyn FnMut(&mut RowLockEntry) -> bool) {
    if let Some(rows) = rowlock_table() {
        for si in (0..SIFT_ROWLOCK_PARTITIONS).filter(|&si| !rows.is_empty(si)) {
            rows.write(si).stripe().sweep(drop_entry);
        }
    }
}
/// The lock of a row that a subtransaction touched goes to its parent.
fn retag_holder(t: &CSiftTouched, parent: u32) {
    let Some(mut entry) = rowlock_table().and_then(|rows| ExclusiveEntry::find(rows, &t.key)) else {
        return;
    };
    let nholders = c_int::from(entry.nholders);
    let Some(i) = (0..nholders).find(|&i| entry.holders[i as usize].xid == t.xid) else {
        return;
    };
    let same = (0..nholders).find(|&j| {
        let holder = entry.holders[j as usize];
        j != i && holder.subxid == parent && TransactionIdIsCurrentTransactionId(holder.xid)
    });
    let Some(same) = same else {
        entry.holders[i as usize].subxid = parent;
        return;
    };
    let mode = sift_hold_mode(&entry, same).max(sift_hold_mode(&entry, i));
    sift_hold_set_mode(&mut entry, same, mode);
    sift_hold_drop(&mut entry, i);
}
/// Only an event before the commit may fail the transaction: an error while it ends starts the abort again.
pub unsafe extern "C" fn sift_tbl_rowlock_xact_callback(event: c_int, _arg: *mut c_void) {
    let settle = || unsafe {
        let commit = event == XACT_EVENT_COMMIT || event == XACT_EVENT_PARALLEL_COMMIT;
        let rows = rowlock_table();
        if event == XACT_EVENT_PRE_COMMIT
            && let Some(rows) = rows
        {
            rows.map_area();
        }
        if event == XACT_EVENT_PRE_PREPARE {
            {
                sift_esc_pre_prepare();
                sift_pg_base::pg::frame::global::result(sift_r3_t1_point_prepare_rows);
                let n = sift_touched_count();
                for i in 0..n {
                    let t = sift_touched_at(i);
                    sift_lock_2pc_prepare_row(&t);
                }
                if sift_rowlock_spill_has_runs() {
                    let _ = sift_rowlock_spill_merge_batches(None, 0, 0, false, &mut |rows| {
                        rows.iter().for_each(|t| sift_lock_2pc_prepare_row(t))
                    });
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
        } else if let Some(rows) = rows {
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
                    settle_batch(rows, &recs[..w], commit, false, Some(&mut settled[..w]), None);
                }
            }
            if sift_rowlock_spill_has_runs() {
                if !sift_rowlock_spill_merge_batches(None, 0, 0, !commit, &mut |recs| {
                    settle_batch(rows, recs, commit, false, None, None)
                }) && !commit
                {
                    sweep_all(&mut abort_sweep);
                }
            }
        }
        rowlock_chunks_release();
        if let Some(rows) = rows
            && (event == XACT_EVENT_COMMIT || event == XACT_EVENT_ABORT)
        {
            let mut o = crate::lock::tier1_settle::Outside::new();
            let touched = sift_touched_count() > 0 || sift_rowlock_spill_has_runs();
            if let Ok(xmin) = sift_r3_t1_xact_xmin()
                && rowlock_area_mapped()
            {
                for si in 0..SIFT_ROWLOCK_PARTITIONS {
                    let kept = rows.kept_at_end(si, touched, xmin);
                    if kept == 0 {
                        continue;
                    }
                    if o.horizon == 0 {
                        let Ok(horizon) = sift_r3_t1_oldest_needed() else {
                            break;
                        };
                        o.horizon = horizon;
                    }
                    if kept < o.horizon
                        && let Some(mut held) = rows.try_write(si)
                    {
                        held.stripe().sweep(&mut |entry| reclaimable(entry, &mut o, None));
                    }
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
    if event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB {
        return;
    }
    if event == SUBXACT_EVENT_COMMIT_SUB {
        sift_touched_promote(mysubid, parentsubid, retag_holder);
    } else {
        loop {
            let i = sift_touched_sub_first(mysubid);
            if i < 0 {
                break;
            }
            let t = sift_touched_at(i as u32);
            let _ = sift_touched_remove(i as u32);
            if let Some(rows) = rowlock_table() {
                settle_one(rows, &t, false, false);
            }
            sift_esc_note_tier1_release(t.key.locator, t.part_id, 1);
        }
        sift_touched_sub_close(mysubid);
    }
    sift_esc_subxact_event(event, mysubid, parentsubid);
}
