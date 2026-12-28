use crate::common::{
    CSiftHoldOutside, CSiftMxMembers, CSiftRowLockPeek, CSiftTouched, CSiftXidAsk,
};
use crate::leaf::lock::{
    fi_xid_in_progress as sift_fi_host_xid_in_progress, lock_2pc_acquire_try,
    lock_dirty_snap_apply, mx_free as sift_mx_free, mx_read_try as sift_r3_t1_mx_read_try,
    spill_host_ops, t1_rel_loc as sift_r3_t1_rel_loc,
    t1_spec_range_key as sift_r3_t1_spec_range_key, t1_stripe_empty as sift_r3_t1_stripe_empty,
    t1_stripe_of as sift_r3_t1_stripe_of,
};
use crate::lock::mxid::{
    sift_rs_ask_running, sift_rs_hold_add, sift_rs_hold_ask, sift_rs_hold_conflict,
    sift_rs_hold_drop_ended, sift_rs_hold_held_mode, sift_rs_hold_overflow_live,
    sift_rs_mx_held_mode, sift_rs_mx_live,
};
use crate::lock::spill::{
    SiftRsRowlockSpillMergeBatchesArgs, sift_rowlock_spill_can_write,
    sift_rs_rowlock_spill_consume_batches, sift_rs_rowlock_spill_merge_batches,
    sift_rs_rowlock_spill_reset, sift_rs_rowlock_spill_write_run,
};
use crate::lock::tier1_settle::{GetCurrentTransactionId, sift_pg_mxid_precedes};
use crate::lock::touched::sift_rs_touched_add_by;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{RowLockEntry, RowLockKey};
unsafe fn touched_spill_cb(recs: *const CSiftTouched, n: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_rowlock_spill_write_run(recs, n, spill_host_ops())
        })
    }
}
pub unsafe fn sift_touched_add_by(k: *const RowLockKey, part_id: u64, xid: u32, sub: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |added| {
            sift_rs_touched_add_by(
                k,
                part_id,
                xid,
                sub,
                sift_rowlock_spill_can_write(),
                Some(touched_spill_cb),
                added,
            )
        })
    }
}
pub unsafe fn sift_touched_add(k: &RowLockKey, part_id: u64) -> bool {
    unsafe {
        sift_touched_add_by(
            k,
            part_id,
            GetCurrentTransactionId(),
            GetCurrentSubTransactionId(),
        )
    }
}
pub unsafe fn sift_rowlock_spill_merge_batches(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
    aborting: bool,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), true, |ok| {
            sift_rs_rowlock_spill_merge_batches(SiftRsRowlockSpillMergeBatchesArgs {
                loc,
                part_id,
                subxid,
                aborting,
                fn_ptr,
                arg,
                ops: spill_host_ops(),
                ok_out: ok,
            })
        })
    }
}
pub unsafe fn sift_rowlock_spill_consume_batches(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            sift_rs_rowlock_spill_consume_batches(
                loc,
                part_id,
                subxid,
                fn_ptr,
                arg,
                spill_host_ops(),
            )
        });
    }
}
pub extern "C" fn sift_rowlock_spill_reset() {
    unsafe { sift_rs_rowlock_spill_reset(spill_host_ops()) };
}
pub unsafe fn sift_mx_live(s: &CSiftMxMembers, ignore_own: bool) -> bool {
    unsafe { sift_rs_mx_live(s, ignore_own, TransactionIdIsCurrentTransactionId) }
}
pub unsafe fn sift_mx_held_mode(s: *const CSiftMxMembers) -> c_int {
    unsafe { sift_rs_mx_held_mode(s, TransactionIdIsCurrentTransactionId) }
}
pub unsafe fn sift_ask_running(a: *mut CSiftXidAsk, xid: u32) -> bool {
    unsafe { sift_rs_ask_running(a, xid, TransactionIdIsCurrentTransactionId) }
}
pub unsafe fn sift_hold_overflow_live(e: *const RowLockEntry, seen: *const CSiftMxMembers) -> bool {
    unsafe { sift_rs_hold_overflow_live(e, seen, TransactionIdIsCurrentTransactionId) }
}
pub unsafe fn sift_hold_drop_ended(e: *mut RowLockEntry, a: *mut CSiftXidAsk) {
    unsafe { sift_rs_hold_drop_ended(e, a, TransactionIdIsCurrentTransactionId) };
}
pub unsafe fn sift_hold_ask(e: *const RowLockEntry, mode: c_int, a: &mut CSiftXidAsk) {
    unsafe { sift_rs_hold_ask(e, mode, a, TransactionIdIsCurrentTransactionId) };
}
pub unsafe fn sift_hold_conflict(
    e: *const RowLockEntry,
    mode: c_int,
    seen: &CSiftMxMembers,
    a: &mut CSiftXidAsk,
) -> u32 {
    unsafe {
        sift_rs_hold_conflict(
            e.cast_mut(),
            mode,
            seen,
            a,
            TransactionIdIsCurrentTransactionId,
        )
    }
}
pub unsafe fn sift_hold_add(e: *mut RowLockEntry, mode: c_int, o: *mut CSiftHoldOutside) -> bool {
    unsafe {
        sift_rs_hold_add(
            e,
            mode,
            GetCurrentTransactionId(),
            GetCurrentSubTransactionId(),
            o,
            TransactionIdIsCurrentTransactionId,
        )
    }
}
pub unsafe fn sift_hold_held_mode(e: *const RowLockEntry) -> c_int {
    unsafe { sift_rs_hold_held_mode(e, TransactionIdIsCurrentTransactionId) }
}
use crate::common::{LW_EXCLUSIVE, LW_SHARED, tbl_pg_val, tbl_pg_void};
use crate::lock::esc::{sift_esc_find_conflicting_xid, sift_esc_prepared_ids};
use crate::lock::mxid::sift_rs_lock_2pc_mode;
use crate::lock::ovf::{
    sift_rowlock_find, sift_rowlock_find_tagged, sift_rowlock_stripe_acquire, sift_rowlock_sweep,
};
use crate::lock::spec::{
    sift_rs_rowlock_dirty_probe_entry, sift_rs_rowlock_peek_entry, sift_rs_rowlock_staged_collect,
    sift_spec_aborted, sift_spec_flushed, sift_spec_probe, sift_spec_succeeded,
};
use crate::lock::tier1::{
    sift_tbl_rowlock_clear_overflow, sift_tbl_rowlock_drop_idle, sift_tbl_rowlock_find_locked,
    sift_tbl_rowlock_map, sift_tbl_rowlock_unlock,
};
use crate::lock::touched::{
    sift_touched_count, sift_touched_key, sift_touched_staged_count, sift_touched_trim,
};
use sift_abi::xid::xid_is_normal;
use sift_pg_base::abi::consts::{SIFT_ESC_PART_ALL, SIFT_SPEC_NONE};
use sift_pg_base::pg::externs::{GetCurrentSubTransactionId, TransactionIdIsCurrentTransactionId};
use sift_table_f2::lock::{
    SIFT_ROWLOCK_PARTITIONS, SIFT_ROWLOCK_PREPARE_HELD, SIFT_ROWLOCK_SPECULATIVE,
    SIFT_ROWLOCK_STAGED_INSERT,
};
pub unsafe fn sift_tbl_rowlock_spec_done(rel: *mut HostRel, tid: u64, succeeded: bool) -> bool {
    let mut si: c_int = 0;
    let mut tag = ptr::null_mut();
    unsafe {
        let e = sift_tbl_rowlock_find_locked(rel, tid, LW_EXCLUSIVE, &mut si, &mut tag);
        if e.is_null() {
            return false;
        }
        let need_flush = if succeeded {
            sift_spec_succeeded(e)
        } else {
            let inserter = (*e).updater_fxid as u32;
            sift_spec_aborted(e);
            sift_tbl_rowlock_drop_idle(si, e, tag, inserter);
            false
        };
        sift_tbl_rowlock_unlock(si);
        need_flush
    }
}
pub unsafe fn sift_tbl_rowlock_staged_flushed(rel: *mut HostRel, tid: u64) {
    let mut si: c_int = 0;
    unsafe {
        let e = sift_tbl_rowlock_find_locked(rel, tid, LW_EXCLUSIVE, &mut si, ptr::null_mut());
        if e.is_null() {
            return;
        }
        sift_spec_flushed(e);
        sift_tbl_rowlock_unlock(si);
    }
}
pub unsafe fn sift_tbl_rowlock_peek(rel: *mut HostRel, tid: u64) -> CSiftRowLockPeek {
    let mut si: c_int = 0;
    unsafe {
        let e = sift_tbl_rowlock_find_locked(rel, tid, LW_SHARED, &mut si, ptr::null_mut());
        let p = sift_rs_rowlock_peek_entry(e);
        if !e.is_null() {
            sift_tbl_rowlock_unlock(si);
        }
        p
    }
}
pub unsafe fn sift_tbl_rowlock_dirty_probe(
    rel: *mut HostRel,
    tid: u64,
    entry: *const c_void,
    snap: *mut sift_abi::HostSnap,
) {
    let mut si: c_int = 0;
    let (mut tok, mut updater) = (0u32, 0u32);
    unsafe {
        let e = sift_tbl_rowlock_find_locked(rel, tid, LW_SHARED, &mut si, ptr::null_mut());
        if !e.is_null() {
            sift_rs_rowlock_dirty_probe_entry(e, &mut tok, &mut updater);
            sift_tbl_rowlock_unlock(si);
        }
        let mut part_id = SIFT_ESC_PART_ALL;
        lock_dirty_snap_apply(snap, tok, 0, entry.cast(), &mut part_id, false);
        if updater == 0 {
            let loc = sift_r3_t1_rel_loc(rel);
            updater = sift_esc_find_conflicting_xid(&loc, part_id, 0);
        }
        let apply = xid_is_normal(updater) && !TransactionIdIsCurrentTransactionId(updater);
        lock_dirty_snap_apply(snap, tok, updater, entry.cast(), &mut part_id, apply);
    }
}
pub unsafe extern "C" fn sift_tbl_rowlock_staged_written(rel: *mut HostRel) {
    let ntouched = sift_touched_count();
    if sift_touched_staged_count() == 0 || ntouched == 0 {
        return;
    }
    unsafe {
        tbl_pg_void(rel, || {
            let loc = sift_r3_t1_rel_loc(rel);
            let mut tids = vec![0u64; ntouched as usize];
            let n = sift_rs_rowlock_staged_collect(
                &loc,
                opt_slice_mut(tids.as_mut_ptr(), ntouched as usize),
            ) as usize;
            if n == 0 {
                return Ok(());
            }
            let table = sift_tbl_rowlock_map();
            let mut held = vec![false; n];
            {
                crate::host::sift_r3_stage_rows_among(
                    rel,
                    tids.as_ptr(),
                    n as i32,
                    held.as_mut_ptr(),
                )
            }?;
            let mut buckets: [Vec<u64>; SIFT_ROWLOCK_PARTITIONS] =
                core::array::from_fn(|_| Vec::new());
            for i in 0..n {
                if !held[i] {
                    let k = RowLockKey {
                        locator: loc,
                        pad: 0,
                        tid: tids[i],
                    };
                    let si = sift_r3_t1_stripe_of(&k) as usize;
                    buckets[si].push(tids[i]);
                }
            }
            for (si, list) in buckets.iter().enumerate() {
                if list.is_empty() {
                    continue;
                }
                sift_rowlock_stripe_acquire(table, si as i32, LW_EXCLUSIVE);
                for &tid in list {
                    let k = RowLockKey {
                        locator: loc,
                        pad: 0,
                        tid,
                    };
                    let mut tag = ptr::null_mut();
                    let e = sift_rowlock_find_tagged(table, si as i32, &k, &mut tag);
                    if !e.is_null()
                        && ((*e).flags & (SIFT_ROWLOCK_STAGED_INSERT | SIFT_ROWLOCK_SPECULATIVE))
                            == SIFT_ROWLOCK_STAGED_INSERT
                        && TransactionIdIsCurrentTransactionId((*e).updater_fxid as u32)
                    {
                        let inserter = (*e).updater_fxid as u32;
                        sift_spec_flushed(e);
                        sift_tbl_rowlock_drop_idle(si as i32, e, tag, inserter);
                    }
                }
                sift_tbl_rowlock_unlock(si as i32);
            }
            sift_touched_trim();
            Ok(())
        });
    }
}
fn probe_staged_key_rs(
    rel: *mut HostRel,
    key: u64,
    off: u16,
    xmin: &mut u32,
    token: &mut u32,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let loc = sift_r3_t1_rel_loc(rel);
        let k = RowLockKey {
            locator: loc,
            pad: 0,
            tid: key,
        };
        let si = sift_r3_t1_stripe_of(&k);
        let table = sift_tbl_rowlock_map();
        if table.is_null() || sift_r3_t1_stripe_empty(table.cast(), si) {
            return Ok(SIFT_SPEC_NONE);
        }
        let (mut inserter, mut running) = (0u64, false);
        let e = loop {
            sift_rowlock_stripe_acquire(table, si, if running { LW_EXCLUSIVE } else { LW_SHARED });
            let mut ent = sift_rowlock_find(table, si, &k);
            if !ent.is_null() && off != 0 {
                let lo = ((*ent).updated_tid >> 16) as u16;
                let hi = ((*ent).updated_tid & 0xFFFF) as u16;
                if off < lo || off > hi {
                    ent = ptr::null_mut();
                }
            }
            let now = if !ent.is_null() && ((*ent).flags & SIFT_ROWLOCK_STAGED_INSERT) != 0 {
                (*ent).updater_fxid
            } else {
                0
            };
            if now == inserter {
                break ent;
            }
            sift_tbl_rowlock_unlock(si);
            sift_pg_base::pg::check_interrupts()?;
            inserter = now;
            running = inserter != 0 && sift_fi_host_xid_in_progress(inserter as u32);
        };
        let r = if !e.is_null() {
            sift_spec_probe(e, running, xmin, token)
        } else {
            SIFT_SPEC_NONE
        };
        sift_tbl_rowlock_unlock(si);
        Ok(r)
    }
}
pub unsafe fn sift_tbl_rowlock_probe_staged(
    rel: *mut HostRel,
    tid: u64,
    xmin: &mut u32,
    token: &mut u32,
) -> c_int {
    unsafe {
        tbl_pg_val(rel, || {
            let r = probe_staged_key_rs(rel, tid, 0, xmin, token)?;
            if r != SIFT_SPEC_NONE {
                return Ok(r);
            }
            probe_staged_key_rs(
                rel,
                sift_r3_t1_spec_range_key(tid),
                (tid & 0xFFFF) as u16,
                xmin,
                token,
            )
        })
    }
}
struct VacMxCollect {
    loc: RelFileLocator,
    refs: Vec<(RowLockKey, u32)>,
}
unsafe extern "C" fn vac_collect_ovf_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    unsafe {
        let c = &mut *arg.cast::<VacMxCollect>();
        let mx = (*e).overflow_mxid;
        if mx != 0 && (*e).key.locator == c.loc {
            c.refs.push(((*e).key, mx));
        }
        false
    }
}
pub unsafe fn sift_tbl_rowlock_vacuum_mxid(rel: *mut HostRel, oldest_mxact: u32) -> u32 {
    unsafe {
        tbl_pg_val(rel, || {
            let mut floor = oldest_mxact;
            let rows = sift_tbl_rowlock_map();
            if rows.is_null() {
                return Ok(floor);
            }
            let mut col = VacMxCollect {
                loc: sift_r3_t1_rel_loc(rel),
                refs: Vec::new(),
            };
            for si in 0..SIFT_ROWLOCK_PARTITIONS as i32 {
                sift_pg_base::pg::check_interrupts()?;
                col.refs.clear();
                if sift_r3_t1_stripe_empty(rows.cast(), si) {
                    continue;
                }
                sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
                sift_rowlock_sweep(rows, si, vac_collect_ovf_cb, (&raw mut col).cast());
                sift_tbl_rowlock_unlock(si);
                for &(key, mx) in &col.refs {
                    let mut members = CSiftMxMembers {
                        mx: 0,
                        n: 0,
                        members: ptr::null_mut(),
                        running: ptr::null_mut(),
                    };
                    let r = sift_r3_t1_mx_read_try(&mut members, mx);
                    if r.is_ok() {
                        if !sift_mx_live(&members, false) {
                            sift_tbl_rowlock_clear_overflow(&key, mx);
                        } else if sift_pg_mxid_precedes(mx, floor) {
                            floor = mx;
                        }
                    }
                    sift_mx_free(&mut members);
                    r?;
                }
            }
            Ok(floor)
        })
    }
}
pub unsafe fn sift_lock_2pc_prepare_row(t: *const CSiftTouched) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let rows = sift_tbl_rowlock_map();
            let k = (*t).key;
            let si = sift_r3_t1_stripe_of(&k);
            sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
            let e = sift_rowlock_find(rows, si, &k);
            let (mut mode, overflow) = if !e.is_null() {
                (sift_hold_held_mode(e), (*e).overflow_mxid)
            } else {
                (-1, 0)
            };
            sift_tbl_rowlock_unlock(si);
            if overflow != 0 {
                let mut members = CSiftMxMembers {
                    mx: 0,
                    n: 0,
                    members: ptr::null_mut(),
                    running: ptr::null_mut(),
                };
                let r = sift_r3_t1_mx_read_try(&mut members, overflow);
                if r.is_ok() {
                    mode = mode.max(sift_mx_held_mode(&members));
                }
                sift_mx_free(&mut members);
                r?;
            }
            let (mut dbid, mut relid, mut first) = (0u32, 0u32, false);
            if mode >= 0 && sift_esc_prepared_ids(&k.locator, &mut dbid, &mut relid, &mut first) {
                lock_2pc_acquire_try(dbid, relid, k.tid, sift_rs_lock_2pc_mode(mode), first)?;
            }
            Ok(())
        });
    }
}
pub fn sift_lock_2pc_mark_prepared() {
    unsafe {
        let rows = sift_tbl_rowlock_map();
        let n = sift_touched_count();
        for i in 0..n {
            let k = sift_touched_key(i);
            let si = sift_r3_t1_stripe_of(&k);
            sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
            let e = sift_rowlock_find(rows, si, &k);
            if !e.is_null() {
                (*e).flags |= SIFT_ROWLOCK_PREPARE_HELD;
            }
            sift_tbl_rowlock_unlock(si);
        }
    }
}
