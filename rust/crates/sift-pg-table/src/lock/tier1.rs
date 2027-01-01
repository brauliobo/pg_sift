use crate::common::{
    CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk, TM_BEING_MODIFIED, TM_DELETED, TM_OK,
    TM_SELF_MODIFIED, TM_UPDATED, tbl_pg_val, tbl_pg_void,
};
use crate::leaf::lock::{rowlock_chunks_release, rowlock_table, rowlock_table_attach, stripe_of};
use crate::lock::held::ExclusiveEntry;
use crate::lock::row::CSiftRowLockResult;
use crate::lock::tier1_settle::{
    GetCurrentSubTransactionId, Outside, SETTLE_WINDOW, SIFT_MOVED_PARTITIONS_TID, SIFT_ROWLOCK_STAGED_CAP,
    TransactionIdIsCurrentTransactionId, is_idle, key_of, provide_outside, reap_prepared, resolve_updater,
    settle_batch, settle_one, sift_ask_committed, sift_ask_gone, sift_ask_must, sift_ask_running, sift_esc_drop_db,
    sift_esc_drop_rel, sift_esc_note_tier1_acquire, sift_esc_note_tier1_release, sift_esc_rel_is_escalated,
    sift_hold_add, sift_hold_ask, sift_hold_asks, sift_hold_conflict, sift_hold_drop, sift_hold_held_mode,
    sift_hold_mode, sift_hold_set_mode, sift_mx_free, sift_mx_has, sift_mx_held_mode, sift_r3_t1_cur_fxid,
    sift_r3_t1_hold_do_try, sift_r3_t1_mx_read_try, sift_r3_t1_rel_loc, sift_r3_t1_spec_range_key,
    sift_r3_t1_spin_backoff, sift_r3_t1_top_fxid_at, sift_rowlock_range_bounds, sift_rowlock_spill_consume_batches,
    sift_rowlock_spill_has_runs, sift_touched_add, sift_touched_add_by, sift_touched_at, sift_touched_forget,
    sift_touched_remove, sift_touched_staged_count, sift_touched_sub_of, sift_touched_trim, sift_xact_touch,
    slot_for_write, unheld, updater_of,
};
use crate::lock::tier1_xact::sweep_all;
use core::ffi::c_int;
use core::ptr;
use sift_pg_base::c::limit_of;
use sift_pg_base::pg::shmem::ShmGuard;
use sift_pg_sys::pg::GetCurrentTransactionId;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{
    Rehash, RowLockEntry, RowLockKey, SIFT_ROWLOCK_COL_DELTA, SIFT_ROWLOCK_COMMITTED_UPD, SIFT_ROWLOCK_DELETED,
    SIFT_ROWLOCK_LAST_LOCKER, SIFT_ROWLOCK_STAGED_INSERT, SIFT_ROWLOCK_UPDATE_CHAIN, rowlock_stage_range, spec_flushed,
    spec_stage,
};
pub unsafe fn tbl_rowlock_acquire_impl(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    part_id: u64,
    mode: c_int,
) -> Result<CSiftRowLockResult, sift_host::SiftError> {
    unsafe {
        let loc = sift_r3_t1_rel_loc(&*rel);
        let k = key_of(loc, tid);
        let si = stripe_of(&k);
        sift_xact_touch();
        let Some(rows) = rowlock_table_attach(true)? else {
            return Err(sift_host::SiftError::invariant("a row lock without the shared table of the row locks"));
        };
        let _ = GetCurrentTransactionId();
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
            seen: CSiftMxMembers { mx: 0, members: ptr::null_mut(), running: ptr::null_mut(), n: 0 },
            grown: 0,
            grown_from: 0,
            grown_first: 0,
            read: 0,
            grow: false,
            answer: false,
            base: 0,
            first: 0,
            first_mode: 0,
        };
        let mut outside = crate::lock::tier1_settle::Outside::new();
        let mut spins = 0u32;
        struct CleanupGuard<'a> {
            o: &'a mut CSiftHoldOutside,
            outside: &'a mut Outside,
            /// Held from the first look at the holders past the room of the entry until their number is in it.
            growing: Option<ShmGuard<'static, ()>>,
        }
        impl Drop for CleanupGuard<'_> {
            fn drop(&mut self) {
                rowlock_chunks_release();
                unsafe {
                    sift_mx_free(&mut self.o.seen);
                    sift_mx_free(&mut self.outside.seen);
                }
            }
        }
        let final_r: CSiftRowLockResult;
        {
            let mut guard = CleanupGuard { o: &mut o, outside: &mut outside, growing: None };
            loop {
                let r = {
                    let mut held = rows.write(si);
                    let mut stripe = held.stripe();
                    let mut r = CSiftRowLockResult { result: TM_OK, prev_mode: mode, ..Default::default() };
                    let mut at = stripe.view().find(&k);
                    let mut bail = false;
                    if let Some(at) = at {
                        let entry = stripe.view().entry(at);
                        if entry.overflow_mxid != 0 && !sift_mx_has(&guard.o.seen, entry.overflow_mxid) {
                            guard.o.read = entry.overflow_mxid;
                            bail = true;
                        }
                        if !bail {
                            if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 {
                                let _ = sift_ask_gone(&mut guard.o.ask, entry.updater_fxid);
                            } else if updater_of(entry) != 0 {
                                let _ = sift_ask_running(&mut guard.o.ask, updater_of(entry));
                            }
                            sift_hold_ask(entry, mode, &mut guard.o.ask);
                        }
                    }
                    if !bail {
                        guard.o.answer = sift_ask_must(&guard.o.ask);
                        if guard.o.answer {
                            bail = true;
                        }
                    }
                    if !bail {
                        if let Some(slot) = at {
                            let entry = stripe.entry_mut(slot);
                            reap_prepared(entry, &guard.o.seen, &mut guard.o.ask);
                            let gone = (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
                                && unheld(entry)
                                && sift_ask_gone(&mut guard.o.ask, entry.updater_fxid);
                            if gone {
                                stripe.remove(slot, Rehash::Now);
                                at = None;
                            }
                        }
                        if let Some(slot) = at {
                            let entry = stripe.entry_mut(slot);
                            let updater = updater_of(entry);
                            if (entry.flags & (SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_DELETED)) != 0 {
                                r.xid = updater;
                                r.cid = entry.updater_cid;
                                r.updated_tid = entry.updated_tid;
                                if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 {
                                    r.result = TM_UPDATED;
                                } else if TransactionIdIsCurrentTransactionId(updater) {
                                    r.result = TM_SELF_MODIFIED;
                                } else if sift_ask_running(&mut guard.o.ask, updater) {
                                    r.result = TM_BEING_MODIFIED;
                                } else {
                                    r.result = if !sift_ask_committed(&guard.o.ask, updater) {
                                        TM_OK
                                    } else if (entry.flags & SIFT_ROWLOCK_UPDATE_CHAIN) != 0 {
                                        TM_UPDATED
                                    } else {
                                        TM_DELETED
                                    };
                                    resolve_updater(entry, r.result != TM_OK);
                                }
                            }
                            if r.result == TM_OK {
                                r.xid = sift_hold_conflict(entry, mode, &guard.o.seen, &mut guard.o.ask);
                                if r.xid != 0 {
                                    r.result = TM_BEING_MODIFIED;
                                }
                            }
                        }
                        if r.result == TM_OK && at.is_none() {
                            at = slot_for_write(&mut stripe, &k, guard.outside, &mut guard.o.ask, true);
                        }
                        r.stripe_full = r.result == TM_OK && at.is_none();
                        if r.result == TM_OK
                            && let Some(at) = at
                        {
                            let entry = stripe.entry_mut(at);
                            let my_xid = GetCurrentTransactionId();
                            let mut om = -1;
                            for i in 0..c_int::from(entry.nholders) {
                                if entry.holders[i as usize].xid == my_xid {
                                    om = sift_hold_mode(entry, i);
                                    break;
                                }
                            }
                            if om < 0 && entry.overflow_mxid != 0 && sift_mx_has(&guard.o.seen, entry.overflow_mxid) {
                                om = sift_mx_held_mode(&guard.o.seen);
                            }
                            r.prev_mode = om;
                            if sift_hold_add(entry, mode, guard.o) {
                                r.added = if r.prev_mode >= 0 && GetCurrentSubTransactionId() == 1 {
                                    false
                                } else {
                                    sift_touched_add(&k, part_id)
                                };
                                sift_esc_note_tier1_acquire(&loc, part_id, mode, r.added);
                            }
                        }
                    }
                    r
                };
                if guard.outside.wants_horizon
                    || guard.outside.wants_chunk
                    || guard.outside.wants_answers
                    || guard.outside.wants_mx != 0
                {
                    let res_p = provide_outside(rows, guard.outside, &mut guard.o.ask);
                    res_p?;
                } else {
                    if !sift_hold_asks(guard.o) {
                        final_r = r;
                        break;
                    }
                    sift_r3_t1_hold_do_try(guard.o, mode, rows.grow_lock(si), &mut guard.growing)?;
                }
                if spins > 0 {
                    sift_r3_t1_spin_backoff(&mut spins)?;
                } else {
                    sift_pg_base::pg::check_interrupts()?;
                    spins += 1;
                }
            }
        }
        Ok(final_r)
    }
}
pub unsafe fn sift_tbl_rowlock_lower(rel: *mut sift_abi::HostRel, tid: u64, prev_mode: c_int) {
    let xid = unsafe { GetCurrentTransactionId() };
    let key = key_of(sift_r3_t1_rel_loc(unsafe { &*rel }), tid);
    if let Some(mut entry) = rowlock_table().and_then(|rows| ExclusiveEntry::find(rows, &key))
        && let Some(i) = (0..c_int::from(entry.nholders)).find(|&i| entry.holders[i as usize].xid == xid)
    {
        if prev_mode < 0 {
            sift_hold_drop(&mut entry, i);
        } else {
            sift_hold_set_mode(&mut entry, i, prev_mode);
        }
    }
}
fn held_entry(k: &RowLockKey) -> Result<Option<ExclusiveEntry>, sift_host::SiftError> {
    unsafe {
        let Some(rows) = rowlock_table_attach(true)? else {
            return Ok(None);
        };
        let mut seen = CSiftMxMembers { mx: 0, members: ptr::null_mut(), running: ptr::null_mut(), n: 0 };
        struct MxGuard<'a>(&'a mut CSiftMxMembers);
        impl Drop for MxGuard<'_> {
            fn drop(&mut self) {
                unsafe { sift_mx_free(self.0) };
            }
        }
        let g = MxGuard(&mut seen);
        loop {
            let mut unread = 0u32;
            if let Some(mut entry) = ExclusiveEntry::find(rows, k) {
                if ((entry.flags & SIFT_ROWLOCK_STAGED_INSERT) == 0
                    || !TransactionIdIsCurrentTransactionId(entry.updater_fxid as u32))
                    && (sift_hold_held_mode(&*entry) >= 0
                        || (sift_mx_has(g.0, entry.overflow_mxid) && sift_mx_held_mode(g.0) >= 0))
                {
                    spec_flushed(&mut entry);
                    return Ok(Some(entry));
                }
                if entry.overflow_mxid != 0 && !sift_mx_has(g.0, entry.overflow_mxid) {
                    unread = entry.overflow_mxid;
                }
            }
            if unread == 0 {
                return Ok(None);
            }
            sift_pg_base::pg::check_interrupts()?;
            sift_r3_t1_mx_read_try(g.0, unread)?;
        }
    }
}
fn with_held_entry(
    rel: &sift_abi::HostRel,
    tid: u64,
    f: impl FnOnce(&mut RowLockEntry),
) -> Result<(), sift_host::SiftError> {
    if let Some(mut entry) = held_entry(&key_of(sift_r3_t1_rel_loc(rel), tid))? {
        f(&mut entry);
    }
    Ok(())
}
pub unsafe fn tbl_rowlock_mark_updated_impl(
    rel: *mut sift_abi::HostRel,
    old_tid: u64,
    new_tid: u64,
    xid: u32,
    cid: u32,
    deleted: bool,
    moved_partition: bool,
) -> Result<(), sift_host::SiftError> {
    with_held_entry(unsafe { &*rel }, old_tid, |e| {
        e.flags = (e.flags & !(SIFT_ROWLOCK_COMMITTED_UPD | SIFT_ROWLOCK_COL_DELTA))
            | if deleted && !moved_partition { SIFT_ROWLOCK_DELETED } else { SIFT_ROWLOCK_UPDATE_CHAIN };
        e.updated_tid = if moved_partition { SIFT_MOVED_PARTITIONS_TID } else { new_tid };
        e.updater_fxid = sift_r3_t1_top_fxid_at(xid);
        e.updater_cid = cid;
    })
}
pub unsafe fn sift_tbl_rowlock_mark_col_delta(rel: *mut sift_abi::HostRel, tid: u64, cid: u32) {
    unsafe {
        tbl_pg_void(rel, || {
            with_held_entry(&*rel, tid, |e| {
                e.flags = (e.flags & !SIFT_ROWLOCK_COMMITTED_UPD) | SIFT_ROWLOCK_COL_DELTA;
                e.delta_ver = e.delta_ver.wrapping_add(1);
                e.updater_fxid = sift_r3_t1_cur_fxid();
                e.updater_cid = cid;
            })
        });
    }
}
fn set_staged_impl(
    rel: &sift_abi::HostRel,
    tid: u64,
    token: u32,
    bounds: u64,
    xid: u64,
    sub: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some(rows) = rowlock_table_attach(true)? else {
            return Ok(false);
        };
        let k = key_of(sift_r3_t1_rel_loc(rel), tid);
        let mut ask = CSiftXidAsk {
            rel: rel.as_ptr(),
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
        let mut out = crate::lock::tier1_settle::Outside::new();
        struct StagedGuard<'a>(&'a mut CSiftMxMembers);
        impl Drop for StagedGuard<'_> {
            fn drop(&mut self) {
                rowlock_chunks_release();
                unsafe { sift_mx_free(self.0) };
            }
        }
        let cap = limit_of(c"rowlock_staged", i64::from(SIFT_ROWLOCK_STAGED_CAP)) as u32;
        let mut placed;
        loop {
            let mut held = rows.write(stripe_of(&k));
            let mut stripe = held.stripe();
            let mut at = stripe.view().find(&k);
            if at.is_none() && sift_touched_staged_count() < cap {
                at = slot_for_write(&mut stripe, &k, &mut out, &mut ask, bounds != 0);
            }
            placed = false;
            if let Some(entry) = at.map(|at| stripe.into_entry(at))
                && (bounds == 0 || rowlock_stage_range(entry, xid, bounds))
            {
                sift_xact_touch();
                spec_stage(entry, xid, token);
                let _ = sift_touched_add_by(&k, 0, xid as u32, sub);
                placed = true;
            }
            drop(held);
            if !out.needs() {
                break;
            }
            let res = provide_outside(rows, &mut out, &mut ask);
            if res.is_err() {
                let _g = StagedGuard(&mut out.seen);
                res?;
            }
        }
        let _g = StagedGuard(&mut out.seen);
        Ok(placed)
    }
}
pub unsafe fn sift_tbl_rowlock_set_staged(rel: *mut sift_abi::HostRel, tid: u64, token: u32) -> bool {
    unsafe {
        tbl_pg_val(rel, || {
            let (fxid, sub) = (sift_r3_t1_cur_fxid(), GetCurrentSubTransactionId());
            set_staged_impl(&*rel, tid, token, 0, fxid, sub)
        })
    }
}
pub unsafe fn sift_tbl_rowlock_set_staged_range(
    rel: *mut sift_abi::HostRel,
    lo: u64,
    hi: u64,
    xid: u32,
    sub: u32,
) -> bool {
    unsafe {
        tbl_pg_val(rel, || {
            let (rk, bounds, fxid) =
                (sift_r3_t1_spec_range_key(lo), sift_rowlock_range_bounds(lo, hi), sift_r3_t1_top_fxid_at(xid));
            set_staged_impl(&*rel, rk, 0, bounds, fxid, sub)
        })
    }
}
pub unsafe fn sift_tbl_rowlock_clear_lockers(rel: *mut sift_abi::HostRel) {
    let loc = sift_r3_t1_rel_loc(unsafe { &*rel });
    let clear = || {
        rowlock_table_attach(false)?;
        sweep_all(&mut |entry| {
            (entry.flags & SIFT_ROWLOCK_LAST_LOCKER) != 0 && is_idle(entry) && entry.key.locator == loc
        });
        Ok(())
    };
    unsafe { crate::common::tbl_pg_void(rel, clear) };
}
pub fn sift_tbl_rowlock_is_escalated(rel: &sift_abi::HostRel) -> bool {
    let loc = sift_r3_t1_rel_loc(rel);
    sift_esc_rel_is_escalated(&loc)
}
pub fn sift_tbl_rowlock_forget_rel(loc: &RelFileLocator) -> Result<(), sift_host::SiftError> {
    if rowlock_table_attach(false)?.is_some() {
        sift_esc_drop_rel(loc);
        sweep_all(&mut |entry| entry.key.locator == *loc);
    }
    Ok(())
}
fn forget_db(db: u32) -> Result<(), sift_host::SiftError> {
    if rowlock_table_attach(false)?.is_some() {
        sift_esc_drop_db(db);
        sweep_all(&mut |entry| entry.key.locator.db_oid == db);
    }
    Ok(())
}
/// The drop is committed and cannot fail any more.
fn warn_if_kept(forgot: Result<(), sift_host::SiftError>) {
    if let Err(e) = forgot {
        crate::leaf::lock::log_warning(format!("sift_table keeps the row locks of a dropped table: {e}"));
    }
}
pub unsafe extern "C" fn sift_tbl_rowlock_drop_rel(loc: *const RelFileLocator) {
    warn_if_kept(sift_tbl_rowlock_forget_rel(unsafe { &*loc }));
}
pub extern "C" fn sift_tbl_rowlock_drop_db(db: u32) {
    warn_if_kept(forget_db(db));
}
pub fn sift_tbl_rowlock_clear_overflow(k: &RowLockKey, mx: u32) {
    let Some(rows) = rowlock_table() else {
        return;
    };
    let mut held = rows.write(stripe_of(k));
    let mut stripe = held.stripe();
    if let Some(at) = stripe.view().find(k) {
        let entry = stripe.entry_mut(at);
        if entry.overflow_mxid == mx {
            entry.overflow_mxid = 0;
            if is_idle(entry) {
                stripe.remove(at, Rehash::Now);
            }
        }
    }
}
pub unsafe fn sift_rowlock_release_new(rel: *mut sift_abi::HostRel, tid: u64, part_id: u64) {
    unsafe {
        let loc = sift_r3_t1_rel_loc(&*rel);
        let (cur_xid, cur_sub) = (GetCurrentTransactionId(), GetCurrentSubTransactionId());
        let t = CSiftTouched { key: key_of(loc, tid), part_id, xid: cur_xid, subxid: cur_sub };
        if let Some(rows) = rowlock_table() {
            settle_one(rows, &t, false, false);
        }
        sift_touched_forget(&t.key, t.xid);
        sift_esc_note_tier1_release(loc, part_id, 1);
    }
}
pub fn sift_rowlock_release_tier1(loc: RelFileLocator, part_id: u64, subxid: u32) {
    let rows = rowlock_table();
    let mut settled = vec![false; SETTLE_WINDOW];
    for window in sift_touched_sub_of(loc, part_id, subxid).chunks(SETTLE_WINDOW) {
        let recs: Vec<CSiftTouched> = window.iter().map(|&pos| sift_touched_at(pos)).collect();
        settled.fill(false);
        if let Some(rows) = rows {
            settle_batch(rows, &recs, false, true, Some(&mut settled[..recs.len()]), None);
        }
        for (&pos, _) in window.iter().zip(&settled).filter(|(_, settled)| **settled) {
            sift_esc_note_tier1_release(loc, sift_touched_at(pos).part_id, 1);
            let _ = sift_touched_remove(pos);
        }
    }
    if sift_rowlock_spill_has_runs() {
        let mut settle = |recs: &[CSiftTouched]| {
            if let Some(rows) = rows {
                settle_batch(rows, recs, false, true, None, Some(loc));
            }
        };
        sift_rowlock_spill_consume_batches(Some(loc), part_id, subxid, &mut settle);
    }
    sift_touched_trim();
}
