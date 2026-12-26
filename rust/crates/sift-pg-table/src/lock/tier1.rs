//! Acquire, lower, mark-updated/col-delta, staged-insert, and drop entrypoints
//! for `src/table/f2/lock/lock.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_shm::RelFileLocator;
use sift_table_f2::lock::{
    RowLockEntry, RowLockKey, SIFT_ROWLOCK_COL_DELTA, SIFT_ROWLOCK_COMMITTED_UPD,
    SIFT_ROWLOCK_DELETED, SIFT_ROWLOCK_STAGED_INSERT, SIFT_ROWLOCK_UPDATE_CHAIN,
};

use crate::common::{CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk};
use crate::common::{
    TM_BEING_MODIFIED, TM_DELETED, TM_OK, TM_SELF_MODIFIED, TM_UPDATED, tbl_pg_val, tbl_pg_void,
};
use crate::lock::ovf::{
    sift_rowlock_chunks_release, sift_rowlock_find, sift_rowlock_find_tagged,
    sift_rowlock_remove_tagged, sift_rowlock_stripe_acquire,
};
use crate::lock::row::CSiftRowLockResult;
use crate::lock::tier1_settle::{
    GetCurrentSubTransactionId, GetCurrentTransactionId, LW_EXCLUSIVE, Outside, ROWS_TBL,
    SETTLE_WINDOW, SIFT_MOVED_PARTITIONS_TID, SIFT_ROWLOCK_STAGED_CAP, SpillSettleArg,
    TransactionIdIsCurrentTransactionId, in_database_cb, in_relation_cb, is_idle, key_of,
    last_locker_in_cb, provide_outside, reap_prepared, resolve_updater, settle_batch, settle_one,
    sift_ask_committed, sift_ask_gone, sift_ask_must, sift_ask_running, sift_esc_drop_db,
    sift_esc_drop_rel, sift_esc_note_tier1_acquire, sift_esc_note_tier1_release,
    sift_esc_rel_is_escalated, sift_hold_add, sift_hold_ask, sift_hold_asks, sift_hold_conflict,
    sift_hold_done, sift_hold_drop, sift_hold_held_mode, sift_hold_mode, sift_hold_set_mode,
    sift_mx_free, sift_mx_has, sift_mx_held_mode, sift_r3_t1_cur_fxid, sift_r3_t1_grow_lock,
    sift_r3_t1_hold_do_try, sift_r3_t1_mx_read_try, sift_r3_t1_rel_loc, sift_r3_t1_spec_range_key,
    sift_r3_t1_spin_backoff, sift_r3_t1_stripe_empty, sift_r3_t1_stripe_of, sift_r3_t1_top_fxid_at,
    sift_rowlock_range_bounds, sift_rowlock_spill_consume_batches, sift_rowlock_spill_has_runs,
    sift_rowlock_stage_range, sift_spec_flushed, sift_spec_stage, sift_touched_add,
    sift_touched_add_by, sift_touched_at, sift_touched_forget, sift_touched_remove,
    sift_touched_staged_count, sift_touched_sub_of, sift_touched_trim, sift_xact_touch,
    slot_for_write, spill_settle_cb, stripe_unlock, tier1_if_exists, tier1_ready, unheld,
    updater_of,
};
use crate::lock::tier1_xact::sweep_all;
use sift_pg_base::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};

pub unsafe fn tbl_rowlock_acquire_impl(
    rel: *mut c_void,
    tid: u64,
    part_id: u64,
    mode: c_int,
) -> Result<CSiftRowLockResult, sift_host::SiftError> {
    {
        // SAFETY: touches xact, maps tier1, reads locator and xid.
        let loc = unsafe { sift_r3_t1_rel_loc(rel) };
        let k = key_of(loc, tid);
        // SAFETY: pure stripe hash.
        let si = unsafe { sift_r3_t1_stripe_of(&k) };
        sift_xact_touch();
        let rows = tier1_ready();
        // SAFETY: ensures current transaction has an XID.
        let _ = unsafe { GetCurrentTransactionId() };

        let mut o = CSiftHoldOutside {
            ask: CSiftXidAsk {
                rel,
                n: 0,
                nq: 0,
                rounds: 0,
                xid: [0; 32],
                state: [0; 32],
                q: [0; 32],
                gone_q: 0,
                gone_fxid: 0,
                gone: false,
            },
            seen: CSiftMxMembers {
                mx: 0,
                members: ptr::null_mut(),
                running: ptr::null_mut(),
                n: 0,
            },
            grown: 0,
            grown_from: 0,
            grown_first: 0,
            read: 0,
            grow: false,
            answer: false,
            base: 0,
            first: 0,
            first_mode: 0,
            grow_lock: ptr::null_mut(),
        };
        let mut outside = crate::lock::tier1_settle::Outside::new(&raw mut o.ask);
        let mut spins = 0u32;

        struct CleanupGuard<'a> {
            o: &'a mut CSiftHoldOutside,
            outside: &'a mut Outside,
        }
        impl Drop for CleanupGuard<'_> {
            fn drop(&mut self) {
                sift_rowlock_chunks_release();
                // SAFETY: frees MultiXact member allocations on normal exit or error.
                unsafe {
                    sift_hold_done(self.o);
                    sift_mx_free(&mut self.outside.seen);
                }
            }
        }

        let final_r: CSiftRowLockResult;
        {
            let guard = CleanupGuard {
                o: &mut o,
                outside: &mut outside,
            };
            loop {
                // SAFETY: acquires stripe lock, runs one acquire try, releases lock.
                let r = unsafe {
                    sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
                    let mut r = CSiftRowLockResult {
                        result: TM_OK,
                        prev_mode: mode,
                        ..Default::default()
                    };
                    let mut tag: *mut u8 = ptr::null_mut();
                    let mut e = sift_rowlock_find_tagged(rows, si, &k, &mut tag);
                    let mut bail = false;
                    if !e.is_null()
                        && (*e).overflow_mxid != 0
                        && !sift_mx_has(&guard.o.seen, (*e).overflow_mxid)
                    {
                        guard.o.read = (*e).overflow_mxid;
                        bail = true;
                    }
                    if !bail && !e.is_null() {
                        if ((*e).flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 {
                            let _ = sift_ask_gone(&mut guard.o.ask, (*e).updater_fxid);
                        } else if updater_of(&*e) != 0 {
                            let _ = sift_ask_running(&mut guard.o.ask, updater_of(&*e));
                        }
                        sift_hold_ask(e, mode, &mut guard.o.ask);
                    }
                    if !bail {
                        guard.o.answer = sift_ask_must(&guard.o.ask);
                        if guard.o.answer {
                            bail = true;
                        }
                    }
                    if !bail {
                        if !e.is_null() {
                            reap_prepared(&mut *e, &guard.o.seen, &mut guard.o.ask);
                            if ((*e).flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
                                && unheld(&*e)
                                && sift_ask_gone(&mut guard.o.ask, (*e).updater_fxid)
                            {
                                sift_rowlock_remove_tagged(rows, si, e, tag);
                                e = ptr::null_mut();
                            }
                        }
                        if !e.is_null() {
                            let updater = updater_of(&*e);
                            if ((*e).flags & (SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_DELETED))
                                != 0
                            {
                                r.xid = updater;
                                r.cid = (*e).updater_cid;
                                r.updated_tid = (*e).updated_tid;
                                if ((*e).flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 {
                                    r.result = TM_UPDATED;
                                } else if TransactionIdIsCurrentTransactionId(updater) {
                                    r.result = TM_SELF_MODIFIED;
                                } else if sift_ask_running(&mut guard.o.ask, updater) {
                                    r.result = TM_BEING_MODIFIED;
                                } else {
                                    r.result = if !sift_ask_committed(&guard.o.ask, updater) {
                                        TM_OK
                                    } else if ((*e).flags & SIFT_ROWLOCK_UPDATE_CHAIN) != 0 {
                                        TM_UPDATED
                                    } else {
                                        TM_DELETED
                                    };
                                    resolve_updater(&mut *e, r.result != TM_OK);
                                }
                            }
                            if r.result == TM_OK {
                                r.xid =
                                    sift_hold_conflict(e, mode, &guard.o.seen, &mut guard.o.ask);
                                if r.xid != 0 {
                                    r.result = TM_BEING_MODIFIED;
                                }
                            }
                        }
                        if r.result == TM_OK && e.is_null() {
                            guard.outside.ask = &raw mut guard.o.ask;
                            e = slot_for_write(rows, si, &k, guard.outside, true);
                        }
                        r.stripe_full = r.result == TM_OK && e.is_null();
                        if r.result == TM_OK && !e.is_null() {
                            let my_xid = GetCurrentTransactionId();
                            let mut om = -1;
                            for i in 0..c_int::from((*e).nholders) {
                                if (*e).holders[i as usize].xid == my_xid {
                                    om = sift_hold_mode(e, i);
                                    break;
                                }
                            }
                            if om < 0
                                && (*e).overflow_mxid != 0
                                && sift_mx_has(&guard.o.seen, (*e).overflow_mxid)
                            {
                                om = sift_mx_held_mode(&guard.o.seen);
                            }
                            r.prev_mode = om;
                        }
                        if r.result == TM_OK && !e.is_null() && sift_hold_add(e, mode, guard.o) {
                            r.added = if r.prev_mode >= 0 && GetCurrentSubTransactionId() == 1 {
                                false
                            } else {
                                sift_touched_add(&k, part_id)
                            };
                            sift_esc_note_tier1_acquire(&loc, part_id, mode, r.added);
                        }
                    }
                    stripe_unlock(rows, si);
                    r
                };
                if guard.outside.wants_horizon
                    || guard.outside.wants_chunk
                    || guard.outside.wants_answers
                    || guard.outside.wants_mx != 0
                {
                    guard.outside.ask = &raw mut guard.o.ask;
                    let res_p = provide_outside(rows, guard.outside);
                    res_p?;
                } else {
                    if !sift_hold_asks(guard.o) {
                        final_r = r;
                        break;
                    }
                    crate::guard::host_try(|eb| {
                        // SAFETY: performs MultiXact / ask work outside stripe lock inside `SIFT_HOST_TRY`.
                        unsafe {
                            sift_r3_t1_hold_do_try(
                                guard.o,
                                mode,
                                sift_r3_t1_grow_lock(rows, si),
                                eb,
                            )
                        }
                    })?;
                }
                if spins > 0 {
                    // SAFETY: spin backoff.
                    unsafe { sift_r3_t1_spin_backoff(&mut spins) };
                } else {
                    crate::guard::host_try(|eb| {
                        // SAFETY: checks PG interrupts safely.
                        unsafe { sift_host_check_interrupts(eb) }
                    })?;
                    spins += 1;
                }
            }
        }
        Ok(final_r)
    }
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_acquire`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_acquire(
    rel: *mut c_void,
    tid: u64,
    part_id: u64,
    mode: c_int,
) -> CSiftRowLockResult {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || tbl_rowlock_acquire_impl(rel, tid, part_id, mode)) }
}

/// Lowers or removes the current transaction's holder mode on `(rel, tid)`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_lower(rel: *mut c_void, tid: u64, prev_mode: c_int) {
    let rows = ROWS_TBL.get();
    if rows.is_null() {
        return;
    }
    // SAFETY: reads locator and updates entry under stripe lock.
    unsafe {
        let k = key_of(sift_r3_t1_rel_loc(rel), tid);
        let si = sift_r3_t1_stripe_of(&k);
        let xid = GetCurrentTransactionId();
        sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
        let e = sift_rowlock_find(rows, si, &k);
        if !e.is_null() {
            for i in 0..c_int::from((*e).nholders) {
                if (*e).holders[i as usize].xid == xid {
                    if prev_mode < 0 {
                        sift_hold_drop(e, i);
                    } else {
                        sift_hold_set_mode(e, i, prev_mode);
                    }
                }
            }
        }
        stripe_unlock(rows, si);
    }
}

fn held_entry(
    k: &RowLockKey,
    si_out: &mut c_int,
) -> Result<*mut RowLockEntry, sift_host::SiftError> {
    let rows = tier1_ready();
    if rows.is_null() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: pure stripe hash.
    let si = unsafe { sift_r3_t1_stripe_of(k) };
    *si_out = si;
    let mut seen = CSiftMxMembers {
        mx: 0,
        members: ptr::null_mut(),
        running: ptr::null_mut(),
        n: 0,
    };
    struct MxGuard<'a>(&'a mut CSiftMxMembers);
    impl Drop for MxGuard<'_> {
        fn drop(&mut self) {
            // SAFETY: frees MultiXact members.
            unsafe { sift_mx_free(self.0) };
        }
    }
    let g = MxGuard(&mut seen);
    loop {
        let mut unread = 0u32;
        // SAFETY: locks stripe and inspects entry.
        let e = unsafe {
            sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
            let e = sift_rowlock_find(rows, si, k);
            if !e.is_null()
                && (((*e).flags & SIFT_ROWLOCK_STAGED_INSERT) == 0
                    || !TransactionIdIsCurrentTransactionId((*e).updater_fxid as u32))
                && (sift_hold_held_mode(e) >= 0
                    || (sift_mx_has(g.0, (*e).overflow_mxid) && sift_mx_held_mode(g.0) >= 0))
            {
                sift_spec_flushed(e);
                return Ok(e);
            }
            if !e.is_null() && (*e).overflow_mxid != 0 && !sift_mx_has(g.0, (*e).overflow_mxid) {
                unread = (*e).overflow_mxid;
            }
            stripe_unlock(rows, si);
            ptr::null_mut()
        };
        if unread == 0 {
            return Ok(e);
        }
        crate::guard::host_try(|eb| {
            // SAFETY: checks interrupts and reads overflow mxid outside stripe lock.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_t1_mx_read_try(g.0, unread, eb) }
        })?;
    }
}

unsafe fn with_held_entry(
    rel: *mut c_void,
    tid: u64,
    f: impl FnOnce(*mut RowLockEntry),
) -> Result<(), sift_host::SiftError> {
    // SAFETY: reads relation locator.
    let k = key_of(unsafe { sift_r3_t1_rel_loc(rel) }, tid);
    let mut si = 0;
    let e = held_entry(&k, &mut si)?;
    if e.is_null() {
        return Ok(());
    }
    let rows = ROWS_TBL.get();
    f(e);
    stripe_unlock(rows, si);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn tbl_rowlock_mark_updated_impl(
    rel: *mut c_void,
    old_tid: u64,
    new_tid: u64,
    xid: u32,
    cid: u32,
    deleted: bool,
    moved_partition: bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: updates held entry under exclusive stripe lock.
    unsafe {
        with_held_entry(rel, old_tid, |e| {
            (*e).flags = ((*e).flags & !(SIFT_ROWLOCK_COMMITTED_UPD | SIFT_ROWLOCK_COL_DELTA))
                | if deleted && !moved_partition {
                    SIFT_ROWLOCK_DELETED
                } else {
                    SIFT_ROWLOCK_UPDATE_CHAIN
                };
            (*e).updated_tid = if moved_partition {
                SIFT_MOVED_PARTITIONS_TID
            } else {
                new_tid
            };
            (*e).updater_fxid = sift_r3_t1_top_fxid_at(xid);
            (*e).updater_cid = cid;
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_mark_updated`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_rowlock_mark_updated(
    rel: *mut c_void,
    old_tid: u64,
    new_tid: u64,
    xid: u32,
    cid: u32,
    deleted: bool,
    moved_partition: bool,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            tbl_rowlock_mark_updated_impl(rel, old_tid, new_tid, xid, cid, deleted, moved_partition)
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_mark_col_delta`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_mark_col_delta(rel: *mut c_void, tid: u64, cid: u32) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            with_held_entry(rel, tid, |e| {
                (*e).flags = ((*e).flags & !SIFT_ROWLOCK_COMMITTED_UPD) | SIFT_ROWLOCK_COL_DELTA;
                (*e).delta_ver = (*e).delta_ver.wrapping_add(1);
                (*e).updater_fxid = sift_r3_t1_cur_fxid();
                (*e).updater_cid = cid;
            })
        });
    }
}

fn set_staged_impl(
    rel: *mut c_void,
    tid: u64,
    token: u32,
    bounds: u64,
    xid: u64,
    sub: u32,
) -> Result<bool, sift_host::SiftError> {
    let rows = tier1_ready();
    if rows.is_null() {
        return Ok(false);
    }
    // SAFETY: reads relation locator and computes stripe index.
    let k = key_of(unsafe { sift_r3_t1_rel_loc(rel) }, tid);
    // SAFETY: pure stripe hash.
    let si = unsafe { sift_r3_t1_stripe_of(&k) };
    let mut ask = CSiftXidAsk {
        rel,
        n: 0,
        nq: 0,
        rounds: 0,
        xid: [0; 32],
        state: [0; 32],
        q: [0; 32],
        gone_q: 0,
        gone_fxid: 0,
        gone: false,
    };
    let mut out = crate::lock::tier1_settle::Outside::new(&raw mut ask);
    struct StagedGuard<'a>(&'a mut CSiftMxMembers);
    impl Drop for StagedGuard<'_> {
        fn drop(&mut self) {
            sift_rowlock_chunks_release();
            // SAFETY: frees MultiXact members.
            unsafe { sift_mx_free(self.0) };
        }
    }
    // SAFETY: reads configured staged rowlock cap.
    let cap = unsafe {
        sift_host_limit_get(
            c"rowlock_staged".as_ptr(),
            i64::from(SIFT_ROWLOCK_STAGED_CAP),
        )
    } as u32;
    let mut placed;
    loop {
        // SAFETY: acquires stripe lock, places staged marker if room allows, releases lock.
        unsafe {
            sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
            let mut e = sift_rowlock_find(rows, si, &k);
            if e.is_null() && sift_touched_staged_count() < cap {
                e = slot_for_write(rows, si, &k, &mut out, bounds != 0);
            }
            if !e.is_null() && (bounds == 0 || sift_rowlock_stage_range(e, xid, bounds)) {
                sift_xact_touch();
                sift_spec_stage(e, xid, token);
                let _ = sift_touched_add_by(&k, 0, xid as u32, sub);
                placed = true;
            } else {
                placed = false;
            }
            stripe_unlock(rows, si);
        }
        if !out.needs() {
            break;
        }
        let res = provide_outside(rows, &mut out);
        if res.is_err() {
            let _g = StagedGuard(&mut out.seen);
            res?;
        }
    }
    let _g = StagedGuard(&mut out.seen);
    Ok(placed)
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_set_staged`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_set_staged(
    rel: *mut c_void,
    tid: u64,
    token: u32,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let (fxid, sub) = (sift_r3_t1_cur_fxid(), GetCurrentSubTransactionId());
            set_staged_impl(rel, tid, token, 0, fxid, sub)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_set_staged_range`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_set_staged_range(
    rel: *mut c_void,
    lo: u64,
    hi: u64,
    xid: u32,
    sub: u32,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let (rk, bounds, fxid) = (
                sift_r3_t1_spec_range_key(lo),
                sift_rowlock_range_bounds(lo, hi),
                sift_r3_t1_top_fxid_at(xid),
            );
            set_staged_impl(rel, rk, 0, bounds, fxid, sub)
        })
    }
}

/// Finds `(rel, tid)` with its stripe locked in `mode`, or NULL unlocked.
///
/// # Safety
/// `rel` and `si_out` must be valid; `tag_out` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_find_locked(
    rel: *mut c_void,
    tid: u64,
    mode: c_int,
    si_out: *mut c_int,
    tag_out: *mut *mut u8,
) -> *mut RowLockEntry {
    // SAFETY: reads relation locator and computes stripe.
    let k = key_of(unsafe { sift_r3_t1_rel_loc(rel) }, tid);
    // SAFETY: pure stripe hash.
    let si = unsafe { sift_r3_t1_stripe_of(&k) };
    // SAFETY: caller provides writable `si_out`.
    unsafe { *si_out = si };
    let rows = tier1_ready();
    if rows.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: checks empty fast-path on valid `rows`.
    if unsafe { sift_r3_t1_stripe_empty(rows, si) } {
        return ptr::null_mut();
    }
    // SAFETY: locks stripe and searches.
    unsafe {
        sift_rowlock_stripe_acquire(rows, si, mode);
        let e = sift_rowlock_find_tagged(rows, si, &k, tag_out);
        if e.is_null() {
            stripe_unlock(rows, si);
        }
        e
    }
}

/// Returns the mapped `SiftRowLockTable *`, or NULL.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_rowlock_map() -> *mut c_void {
    tier1_ready()
}

/// Unlocks stripe `si` and frees emptied chunks.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_rowlock_unlock(si: c_int) {
    let rows = ROWS_TBL.get();
    if !rows.is_null() {
        stripe_unlock(rows, si);
    }
}

/// Drops an idle entry `e` and forgets it from this transaction's touched list.
///
/// # Safety
/// `e` and `tag` must be valid under exclusive lock on stripe `si`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_drop_idle(
    si: c_int,
    e: *mut RowLockEntry,
    tag: *mut u8,
    xid: u32,
) {
    let rows = ROWS_TBL.get();
    if rows.is_null() || e.is_null() {
        return;
    }
    // SAFETY: `e` is valid under exclusive stripe lock.
    let entry = unsafe { &*e };
    if !is_idle(entry) {
        return;
    }
    let k = entry.key;
    // SAFETY: removes entry and forgets touched row.
    unsafe {
        sift_rowlock_remove_tagged(rows, si, e, tag);
        sift_touched_forget(&k, xid);
    }
}

/// Clears `LAST_LOCKER` entries for `rel` (VACUUM FREEZE).
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_clear_lockers(rel: *mut c_void) {
    // SAFETY: reads relation locator and sweeps all stripes.
    let mut loc = unsafe { sift_r3_t1_rel_loc(rel) };
    // SAFETY: sweeps all stripes.
    unsafe { sweep_all(last_locker_in_cb, (&raw mut loc).cast()) };
}

/// Reports whether `rel` has escalated to tier-2/3 locks.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_is_escalated(rel: *mut c_void) -> bool {
    // SAFETY: reads relation locator and queries escalation state.
    let loc = unsafe { sift_r3_t1_rel_loc(rel) };
    // SAFETY: checks escalation table.
    unsafe { sift_esc_rel_is_escalated(&loc) }
}

/// Drops all row-lock and escalation entries for `loc`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_drop_rel(loc: *const RelFileLocator) {
    if tier1_if_exists().is_null() {
        return;
    }
    // SAFETY: drops escalation directory entries and sweeps tier 1.
    unsafe {
        sift_esc_drop_rel(loc);
        sweep_all(in_relation_cb, loc.cast_mut().cast());
    }
}

/// Drops all row-lock and escalation entries for database `db`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_rowlock_drop_db(mut db: u32) {
    if tier1_if_exists().is_null() {
        return;
    }
    // SAFETY: drops escalation directory entries and sweeps tier 1.
    unsafe {
        sift_esc_drop_db(db);
        sweep_all(in_database_cb, (&raw mut db).cast());
    }
}

/// Clears a dead overflow MultiXactId on `k`.
///
/// # Safety
/// `k` must be a valid `RowLockKey *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_clear_overflow(k: *const RowLockKey, mx: u32) {
    let rows = ROWS_TBL.get();
    if rows.is_null() || k.is_null() {
        return;
    }
    // SAFETY: locks stripe, clears overflow mxid, removes if idle.
    unsafe {
        let si = sift_r3_t1_stripe_of(k);
        let mut tag: *mut u8 = ptr::null_mut();
        sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
        let e = sift_rowlock_find_tagged(rows, si, k, &mut tag);
        if !e.is_null() && (*e).overflow_mxid == mx {
            (*e).overflow_mxid = 0;
            if is_idle(&*e) {
                sift_rowlock_remove_tagged(rows, si, e, tag);
            }
        }
        stripe_unlock(rows, si);
    }
}

/// Releases a newly added row lock when the lock request is not granted.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowlock_release_new(rel: *mut c_void, tid: u64, part_id: u64) {
    let rows = ROWS_TBL.get();
    // SAFETY: reads relation locator and current xid/subxid.
    let loc = unsafe { sift_r3_t1_rel_loc(rel) };
    // SAFETY: reads current xid and subxid.
    // SAFETY: reads current xid and subxid.
    let (cur_xid, cur_sub) = unsafe { (GetCurrentTransactionId(), GetCurrentSubTransactionId()) };
    let t = CSiftTouched {
        key: key_of(loc, tid),
        part_id,
        xid: cur_xid,
        subxid: cur_sub,
    };
    if !rows.is_null() {
        let _ = settle_one(rows, &t, false, false);
    }
    // SAFETY: forgets touched entry and decrements tier1 counter.
    unsafe {
        sift_touched_forget(&t.key, t.xid);
        sift_esc_note_tier1_release(&loc, part_id, 1);
    }
}

/// Releases tier-1 entries for `(loc, part_id, subxid)` after escalation to tier 2.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowlock_release_tier1(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
) {
    let rows = ROWS_TBL.get();
    let mut n = 0u32;
    // SAFETY: collects touched indices for this subtransaction.
    let at = unsafe { sift_touched_sub_of(loc, part_id, subxid, &mut n) };
    let mut recs = [crate::common::CSiftTouched::default(); SETTLE_WINDOW];
    let mut settled = [false; SETTLE_WINDOW];
    let mut lo = 0usize;
    let total = n as usize;
    while lo < total {
        let w = SETTLE_WINDOW.min(total - lo);
        for (j, slot) in recs.iter_mut().enumerate().take(w) {
            // SAFETY: `lo + j < total`.
            let pos = unsafe { *at.add(lo + j) };
            *slot = sift_touched_at(pos);
        }
        if !rows.is_null() {
            // SAFETY: settles window stripe by stripe.
            unsafe {
                settle_batch(
                    rows,
                    &recs[..w],
                    false,
                    true,
                    Some(&mut settled[..w]),
                    ptr::null(),
                )
            };
        }
        for (j, &was_settled) in settled.iter().enumerate().take(w) {
            if was_settled {
                // SAFETY: `lo + j < total`.
                let pos = unsafe { *at.add(lo + j) };
                // SAFETY: updates escalation count and removes touched entry.
                unsafe {
                    sift_esc_note_tier1_release(loc, sift_touched_at(pos).part_id, 1);
                    let _ = sift_touched_remove(pos);
                }
            }
        }
        lo += w;
    }
    if !at.is_null() {
        // SAFETY: frees palloc'd index array.
        unsafe { sift_host_free(at.cast()) };
    }
    // SAFETY: checks spilled runs and consumes matching batches.
    unsafe {
        if sift_rowlock_spill_has_runs() {
            let mut a = SpillSettleArg {
                commit: false,
                keep_staged: true,
                esc_loc: loc,
            };
            sift_rowlock_spill_consume_batches(
                loc,
                part_id,
                subxid,
                spill_settle_cb,
                (&raw mut a).cast(),
            );
        }
        sift_touched_trim();
    }
}
