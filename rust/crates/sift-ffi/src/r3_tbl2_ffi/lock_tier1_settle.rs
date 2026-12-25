//! Live C-ABI cutover for `src/table/f2/lock/lock.c`, backed by `sift-table-f2::lock`.

pub(crate) use crate::flip4_table_f2::lock_mxid::{
    sift_ask_committed, sift_ask_gone, sift_ask_must, sift_mx_has,
};
pub(crate) use crate::flip4_table_f2::lock_spec::{
    sift_rowlock_range_bounds, sift_rowlock_stage_range, sift_spec_end, sift_spec_flushed,
    sift_spec_stage,
};
pub(crate) use crate::flip4_table_f2::lock_spill::sift_rowlock_spill_has_runs;
pub(crate) use crate::flip4_table_f2::lock_touched::{
    sift_touched_at, sift_touched_count, sift_touched_forget, sift_touched_promote,
    sift_touched_remove, sift_touched_reset, sift_touched_staged_count, sift_touched_sub_close,
    sift_touched_sub_first, sift_touched_sub_of, sift_touched_trim,
};
pub(crate) use crate::r3_core_ffi::dispatch::sift_xact_touch;
pub(crate) use crate::r3_tbl2_ffi::lock_esc::{
    sift_esc_drop_db, sift_esc_drop_rel, sift_esc_note_tier1_acquire, sift_esc_note_tier1_release,
    sift_esc_rel_is_escalated, sift_esc_subxact_event, sift_lock_shm_attach, sift_lock_shm_find,
};
pub(crate) use crate::r3_tbl2_ffi::lock_esc_ops::{sift_esc_prepared, sift_esc_xact_end};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{
    RowLockEntry, RowLockKey, SIFT_ROWLOCK_COL_DELTA, SIFT_ROWLOCK_COMMITTED_UPD,
    SIFT_ROWLOCK_DELETED, SIFT_ROWLOCK_LAST_LOCKER, SIFT_ROWLOCK_PREPARE_HELD,
    SIFT_ROWLOCK_PROTECT_ON_ESC, SIFT_ROWLOCK_UPDATE_CHAIN,
};

use crate::c_host::sift_host_check_interrupts;
use crate::flip4_table_f2::{CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk};
use crate::r3_tbl2_ffi::lock_ovf::{
    SIFT_ROWLOCK_BUCKETS, sift_rowlock_add, sift_rowlock_area_map, sift_rowlock_find_tagged,
    sift_rowlock_free_emptied, sift_rowlock_has_room, sift_rowlock_has_spare, sift_rowlock_keep,
    sift_rowlock_remove_tagged, sift_rowlock_reset, sift_rowlock_spare_take,
    sift_rowlock_stripe_acquire, sift_rowlock_stripe_at_cap, sift_rowlock_sweep,
};

pub(super) const SIFT_ROWLOCK_PARTITIONS: usize = 256;
const SIFT_ROWLOCK_ENDING_FLAGS: u16 =
    SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_DELETED | SIFT_ROWLOCK_COL_DELTA;
use crate::r3_tbl2_ffi::SIFT_PD_TID_MASK;
pub(crate) use sift_table_f2::row::SIFT_MOVED_PARTITIONS_TID;
pub(crate) const SIFT_ROWLOCK_STAGED_CAP: u32 = 4096;
pub(crate) const SETTLE_WINDOW: usize = 4096;

pub(crate) const LW_EXCLUSIVE: c_int = 0;
pub(super) const XACT_EVENT_PRE_PREPARE: c_int = 7;

thread_local! {
    pub(crate) static ROWS_TBL: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}

#[repr(C)]
pub(crate) struct Outside {
    pub(crate) horizon: u64,
    pub(crate) ask: *mut CSiftXidAsk,
    pub(crate) seen: CSiftMxMembers,
    pub(crate) wants_mx: u32,
    pub(crate) swept: u32,
    pub(crate) wants_horizon: bool,
    pub(crate) wants_chunk: bool,
    pub(crate) wants_answers: bool,
    pub(crate) no_memory: bool,
}

impl Outside {
    pub(crate) fn new(ask: *mut CSiftXidAsk) -> Self {
        Self {
            horizon: 0,
            ask,
            seen: CSiftMxMembers {
                mx: 0,
                members: ptr::null_mut(),
                running: ptr::null_mut(),
                n: 0,
            },
            wants_mx: 0,
            swept: 0,
            wants_horizon: false,
            wants_chunk: false,
            wants_answers: false,
            no_memory: false,
        }
    }

    #[inline]
    pub(crate) fn needs(&self) -> bool {
        self.wants_horizon || self.wants_chunk || self.wants_answers || self.wants_mx != 0
    }
}

pub(crate) use crate::flip4_table_f2::lock_api::{
    sift_ask_running, sift_hold_add, sift_hold_ask, sift_hold_conflict, sift_hold_drop_ended,
    sift_hold_held_mode, sift_hold_overflow_live, sift_lock_2pc_mark_prepared,
    sift_lock_2pc_prepare_row, sift_mx_held_mode, sift_mx_live, sift_rowlock_spill_consume_batches,
    sift_rowlock_spill_merge_batches, sift_rowlock_spill_reset, sift_touched_add,
    sift_touched_add_by,
};

pub(crate) use crate::r3_tbl2_ffi::pg_leaf::lock::{
    ask_answer_try as sift_r3_t1_ask_answer_try, hold_do_try as sift_r3_t1_hold_do_try,
    hold_done as sift_hold_done, mx_free as sift_mx_free, mx_read_try as sift_r3_t1_mx_read_try,
    t1_cur_fxid as sift_r3_t1_cur_fxid, t1_grow_lock as sift_r3_t1_grow_lock,
    t1_oldest_needed as sift_r3_t1_oldest_needed,
    t1_point_prepare_rows as sift_r3_t1_point_prepare_rows, t1_rel_loc as sift_r3_t1_rel_loc,
    t1_spec_range_key as sift_r3_t1_spec_range_key, t1_spin_backoff as sift_r3_t1_spin_backoff,
    t1_stripe_cond_acquire as sift_r3_t1_stripe_cond_acquire,
    t1_stripe_empty as sift_r3_t1_stripe_empty, t1_stripe_entries as sift_r3_t1_stripe_entries,
    t1_stripe_of as sift_r3_t1_stripe_of, t1_stripe_unlock as sift_r3_t1_stripe_unlock,
    t1_top_fxid_at as sift_r3_t1_top_fxid_at, t1_xact_xmin as sift_r3_t1_xact_xmin,
};

unsafe extern "C" {
    pub(crate) fn sift_pg_xid_precedes(a: u32, b: u32) -> bool;
    pub(crate) fn sift_pg_mxid_precedes(a: u32, b: u32) -> bool;
    pub(crate) fn TransactionIdIsCurrentTransactionId(xid: u32) -> bool;
    pub(crate) fn GetCurrentTransactionId() -> u32;
    pub(crate) fn GetCurrentSubTransactionId() -> u32;
}

#[inline]
pub(crate) unsafe fn sift_hold_mode(e: *const RowLockEntry, idx: c_int) -> c_int {
    // SAFETY: caller passes a valid `RowLockEntry *` and `idx < SIFT_ROWLOCK_INLINE_MAX`.
    (((unsafe { (*e).holder_modes }) >> (2 * (idx as u32))) & 3) as c_int
}

#[inline]
pub(crate) unsafe fn sift_hold_set_mode(e: *mut RowLockEntry, idx: c_int, m: c_int) {
    let shift = 2 * (idx as u32);
    // SAFETY: caller holds exclusive stripe lock on `e`.
    unsafe {
        (*e).holder_modes = ((*e).holder_modes & !(3u32 << shift)) | ((m as u32) << shift);
    }
}

#[inline]
pub(crate) unsafe fn sift_hold_drop(e: *mut RowLockEntry, idx: c_int) {
    // SAFETY: caller holds exclusive stripe lock on `e` and `idx < nholders`.
    unsafe {
        (*e).nholders -= 1;
        let last = usize::from((*e).nholders);
        (*e).holders[idx as usize] = (*e).holders[last];
        let m = sift_hold_mode(e, last as c_int);
        sift_hold_set_mode(e, idx, m);
    }
}

#[inline]
pub(crate) fn sift_hold_asks(o: &CSiftHoldOutside) -> bool {
    o.read != 0 || o.grow || o.answer
}

fn tier1_attach(create: bool) -> *mut c_void {
    let mut r = ROWS_TBL.get();
    if r.is_null() {
        let layout = if create {
            sift_lock_shm_attach()
        } else {
            sift_lock_shm_find()
        };
        if !layout.is_null() {
            r = layout;
            ROWS_TBL.set(r);
        }
    }
    if !r.is_null() {
        // SAFETY: maps overflow DSA area if present.
        unsafe { sift_rowlock_area_map(r) };
    }
    r
}

pub(crate) fn tier1_ready() -> *mut c_void {
    tier1_attach(true)
}

pub(crate) fn tier1_if_exists() -> *mut c_void {
    tier1_attach(false)
}

#[inline]
pub(crate) fn stripe_unlock(rows: *mut c_void, si: c_int) {
    // SAFETY: releases stripe LWLock and frees any emptied chunks.
    unsafe {
        sift_r3_t1_stripe_unlock(rows, si);
        sift_rowlock_free_emptied();
    }
}

#[inline]
pub(crate) fn key_of(loc: RelFileLocator, tid: u64) -> RowLockKey {
    RowLockKey {
        locator: loc,
        pad: 0,
        tid: tid & SIFT_PD_TID_MASK,
    }
}

#[inline]
pub(crate) const fn updater_of(e: &RowLockEntry) -> u32 {
    if (e.flags & SIFT_ROWLOCK_ENDING_FLAGS) != 0 {
        e.updater_fxid as u32
    } else {
        0
    }
}

#[inline]
pub(crate) const fn unheld(e: &RowLockEntry) -> bool {
    e.nholders == 0 && e.overflow_mxid == 0
}

#[inline]
pub(crate) const fn is_idle(e: &RowLockEntry) -> bool {
    (e.flags & !SIFT_ROWLOCK_LAST_LOCKER) == 0 && unheld(e)
}

#[inline]
fn clear_updater(e: &mut RowLockEntry) {
    e.flags &= !(SIFT_ROWLOCK_ENDING_FLAGS | SIFT_ROWLOCK_COMMITTED_UPD);
    e.updated_tid = 0;
    e.updater_fxid = 0;
    e.updater_cid = 0;
}

#[inline]
pub(crate) fn resolve_updater(e: &mut RowLockEntry, committed: bool) {
    if committed && (e.flags & (SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_COL_DELTA)) != 0 {
        e.flags |= SIFT_ROWLOCK_COMMITTED_UPD;
    } else {
        clear_updater(e);
    }
}

pub(crate) unsafe fn reap_prepared(
    e: &mut RowLockEntry,
    seen: *const CSiftMxMembers,
    a: *mut CSiftXidAsk,
) {
    let updater = updater_of(e);
    // SAFETY: queries `sift_ask_running` / `sift_hold_*` on valid entry.
    unsafe {
        if (e.flags & SIFT_ROWLOCK_PREPARE_HELD) == 0
            || (updater != 0 && sift_ask_running(a, updater))
        {
            return;
        }
        sift_hold_drop_ended(e, a);
        if e.nholders > 0 || sift_hold_overflow_live(e, seen) {
            return;
        }
        e.overflow_mxid = 0;
        if updater != 0 && (e.flags & SIFT_ROWLOCK_COMMITTED_UPD) == 0 {
            resolve_updater(e, sift_ask_committed(a, updater));
        }
        e.flags &= !SIFT_ROWLOCK_PREPARE_HELD;
    }
}

unsafe fn in_table(rows: *mut c_void, si: c_int, e: *const RowLockEntry) -> bool {
    let mut n = 0u16;
    // SAFETY: gets base pointer of inline table for stripe `si`.
    let base = unsafe { sift_r3_t1_stripe_entries(rows, si, &mut n) } as usize;
    let p = e as usize;
    p >= base && p < base + SIFT_ROWLOCK_BUCKETS * core::mem::size_of::<RowLockEntry>()
}

unsafe fn table_idle_slot(rows: *mut c_void, si: c_int) -> *mut RowLockEntry {
    let mut n = 0u16;
    // SAFETY: gets inline table entries under stripe lock.
    let base = unsafe { sift_r3_t1_stripe_entries(rows, si, &mut n) };
    let mut v: *mut RowLockEntry = ptr::null_mut();
    for i in 0..usize::from(n) {
        // SAFETY: `i < n`.
        let s = unsafe { base.add(i) };
        // SAFETY: `s` is valid.
        let sref = unsafe { &*s };
        if !is_idle(sref) {
            continue;
        }
        let sx = sref.updater_fxid as u32;
        let vx = if !v.is_null() {
            // SAFETY: `v` is valid.
            unsafe { (*v).updater_fxid as u32 }
        } else {
            0
        };
        // SAFETY: pure XID comparison via PG C wrapper.
        if v.is_null() || sx == 0 || (vx != 0 && unsafe { sift_pg_xid_precedes(sx, vx) }) {
            v = s;
        }
    }
    v
}

pub(super) unsafe extern "C" fn reclaimable_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    // SAFETY: `e` and `arg` are valid pointers passed by `slot_for_write` / `reclaim_kept`.
    let (entry, o) = unsafe { (&mut *e, &mut *arg.cast::<Outside>()) };
    if (entry.flags & SIFT_ROWLOCK_PREPARE_HELD) != 0 && entry.overflow_mxid != 0 {
        // SAFETY: pure MultiXactId wrap-around comparisons via PG C wrapper.
        let after_swept =
            o.swept == 0 || unsafe { sift_pg_mxid_precedes(o.swept, entry.overflow_mxid) };
        // SAFETY: pure MultiXactId wrap-around comparisons via PG C wrapper.
        let before_want =
            o.wants_mx == 0 || unsafe { sift_pg_mxid_precedes(entry.overflow_mxid, o.wants_mx) };
        if after_swept && before_want {
            o.wants_mx = entry.overflow_mxid;
        }
    }
    if false {
        o.wants_mx = entry.overflow_mxid;
    }
    // SAFETY: reaps ended prepared holders.
    unsafe { reap_prepared(entry, &o.seen, o.ask) };
    if (entry.flags & SIFT_ROWLOCK_LAST_LOCKER) != 0 {
        return false;
    }
    ((entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
        && unheld(entry)
        && entry.updater_fxid < o.horizon)
        || is_idle(entry)
}

unsafe extern "C" fn track_oldest_committed_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    // SAFETY: `e` and `arg` are valid.
    let (entry, oldest) = unsafe { (&*e, &mut *arg.cast::<*mut RowLockEntry>()) };
    if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 && unheld(entry) {
        let older = if (*oldest).is_null() {
            true
        } else {
            // SAFETY: `*oldest` is a valid non-null entry in the same locked stripe.
            entry.updater_fxid < unsafe { (**oldest).updater_fxid }
        };
        if older {
            *oldest = e;
        }
    }
    if false {
        *oldest = e;
    }
    false
}

pub(crate) unsafe extern "C" fn in_relation_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    // SAFETY: `e` and `arg` are valid.
    let (entry, loc) = unsafe { (&*e, &*arg.cast::<RelFileLocator>()) };
    entry.key.locator == *loc
}

pub(crate) unsafe extern "C" fn in_database_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    // SAFETY: `e` and `arg` are valid.
    unsafe { (*e).key.locator.db_oid == *arg.cast::<u32>() }
}

pub(crate) unsafe extern "C" fn last_locker_in_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    // SAFETY: `e` and `arg` are valid.
    let entry = unsafe { &*e };
    // SAFETY: compares locator.
    (entry.flags & SIFT_ROWLOCK_LAST_LOCKER) != 0
        && is_idle(entry)
        && unsafe { in_relation_cb(e, arg) }
}

pub(super) unsafe extern "C" fn abort_sweep_cb(e: *mut RowLockEntry, _arg: *mut c_void) -> bool {
    // SAFETY: `e` is valid under exclusive stripe lock.
    let entry = unsafe { &mut *e };
    let mut i = 0;
    while i < c_int::from(entry.nholders) {
        // SAFETY: checks whether holder belongs to current transaction.
        if unsafe { TransactionIdIsCurrentTransactionId(entry.holders[i as usize].xid) } {
            // SAFETY: drops holder at `i`.
            unsafe { sift_hold_drop(entry, i) };
        } else {
            i += 1;
        }
    }
    // SAFETY: checks whether updater belongs to current transaction.
    if unsafe { TransactionIdIsCurrentTransactionId(updater_of(entry)) } {
        resolve_updater(entry, false);
    }
    is_idle(entry)
}

pub(crate) fn provide_outside(
    rows: *mut c_void,
    o: &mut Outside,
) -> Result<(), sift_host::SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: checks PG interrupts inside `SIFT_HOST_TRY`.
        unsafe { sift_host_check_interrupts(eb) }
    })?;
    if o.wants_mx != 0 {
        // SAFETY: frees prior members and reads `wants_mx` inside `SIFT_HOST_TRY`.
        unsafe { sift_mx_free(&mut o.seen) };
        o.swept = o.wants_mx;
        o.wants_mx = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_t1_mx_read_try(&mut o.seen, o.swept, eb) }
        })?;
    } else if o.wants_answers {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_t1_ask_answer_try(o.ask, eb) }
        })?;
    } else if o.wants_horizon {
        // SAFETY: reads oldest non-removable fxid.
        o.horizon = unsafe { sift_r3_t1_oldest_needed() };
    } else {
        // SAFETY: allocates a spare chunk outside stripe locks.
        o.no_memory = !unsafe { sift_rowlock_spare_take(rows) };
    }
    o.wants_horizon = false;
    o.wants_chunk = false;
    o.wants_answers = false;
    Ok(())
}

pub(crate) unsafe fn slot_for_write(
    rows: *mut c_void,
    si: c_int,
    k: &RowLockKey,
    o: &mut Outside,
    allow_chunk: bool,
) -> *mut RowLockEntry {
    // SAFETY: runs under exclusive stripe lock `si`.
    unsafe {
        if !sift_rowlock_has_room(rows, si) {
            if o.horizon == 0 {
                o.wants_horizon = true;
                return ptr::null_mut();
            }
            sift_rowlock_sweep(rows, si, reclaimable_cb, (o as *mut Outside).cast());
        }
        if !sift_rowlock_has_room(rows, si) && o.wants_mx != 0 {
            return ptr::null_mut();
        }
        o.wants_mx = 0;
        if !sift_rowlock_has_room(rows, si) && sift_ask_must(o.ask) {
            o.wants_answers = true;
            return ptr::null_mut();
        }
        let mut oldest: *mut RowLockEntry = ptr::null_mut();
        if !sift_rowlock_has_room(rows, si) {
            oldest = table_idle_slot(rows, si);
            if !oldest.is_null() {
                sift_rowlock_reset(rows, si, oldest, k);
                return oldest;
            }
        }
        if !sift_rowlock_has_room(rows, si) {
            sift_rowlock_sweep(
                rows,
                si,
                track_oldest_committed_cb,
                (&raw mut oldest).cast(),
            );
        }
        if !sift_rowlock_has_room(rows, si) && !oldest.is_null() {
            sift_rowlock_reset(rows, si, oldest, k);
            return oldest;
        }
        if !sift_rowlock_has_room(rows, si) {
            if !allow_chunk || sift_rowlock_stripe_at_cap(rows, si) {
                return ptr::null_mut();
            }
            if !sift_rowlock_has_spare() {
                o.wants_chunk = !o.no_memory;
                return ptr::null_mut();
            }
        }
        sift_rowlock_add(rows, si, k)
    }
}

fn retire_overflow(k: &RowLockKey, mx: u32) {
    let mut members = CSiftMxMembers {
        mx: 0,
        members: ptr::null_mut(),
        running: ptr::null_mut(),
        n: 0,
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads MultiXactId members outside stripe locks.
    let st = unsafe { sift_r3_t1_mx_read_try(&mut members, mx, &mut eb) };
    if st == SiftStatus::Ok {
        // SAFETY: checks whether any other holder is still live.
        if !unsafe { sift_mx_live(&members, true) } {
            // SAFETY: clears dead overflow_mxid under stripe lock.
            unsafe { crate::r3_tbl2_ffi::lock_tier1::sift_tbl_rowlock_clear_overflow(k, mx) };
        }
    }
    // SAFETY: frees member buffer.
    unsafe { sift_mx_free(&mut members) };
}

unsafe fn settle_locked(
    rows: *mut c_void,
    t: &CSiftTouched,
    si: c_int,
    commit: bool,
    keep_staged: bool,
    overflow_out: &mut u32,
    idle_floor: &mut u32,
) -> bool {
    let mut tag: *mut u8 = ptr::null_mut();
    // SAFETY: runs under exclusive stripe lock `si`.
    unsafe {
        let e = sift_rowlock_find_tagged(rows, si, &t.key, &mut tag);
        let settled =
            e.is_null() || !keep_staged || ((*e).flags & SIFT_ROWLOCK_PROTECT_ON_ESC) == 0;
        if !e.is_null() && settled {
            sift_spec_end(e, t.xid);
            let nholders = (*e).nholders;
            let mut i = 0;
            while i < c_int::from((*e).nholders) {
                if (*e).holders[i as usize].xid == t.xid {
                    sift_hold_drop(e, i);
                } else {
                    i += 1;
                }
            }
            if updater_of(&*e) == t.xid {
                resolve_updater(&mut *e, commit);
            }
            if ((*e).flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 && unheld(&*e) {
                sift_rowlock_keep(rows, si, (*e).updater_fxid);
            }
            if is_idle(&*e) && (*e).nholders < nholders {
                let mut dst = if in_table(rows, si, e) {
                    e
                } else {
                    ptr::null_mut()
                };
                if !in_table(rows, si, e) {
                    let k = t.key;
                    let mut tn = 0u16;
                    let _ = sift_r3_t1_stripe_entries(rows, si, &mut tn);
                    if usize::from(tn) < SIFT_ROWLOCK_BUCKETS {
                        sift_rowlock_remove_tagged(rows, si, e, tag);
                        dst = sift_rowlock_add(rows, si, &k);
                    } else if commit {
                        let cand = if *idle_floor == t.xid {
                            ptr::null_mut()
                        } else {
                            table_idle_slot(rows, si)
                        };
                        let dx = if !cand.is_null() {
                            (*cand).updater_fxid as u32
                        } else {
                            0
                        };
                        if cand.is_null() || (dx != 0 && !sift_pg_xid_precedes(dx, t.xid)) {
                            *idle_floor = t.xid;
                            dst = ptr::null_mut();
                        } else {
                            dst = cand;
                        }
                        sift_rowlock_remove_tagged(rows, si, e, tag);
                        if !dst.is_null() {
                            sift_rowlock_reset(rows, si, dst, &k);
                        }
                    } else {
                        sift_rowlock_remove_tagged(rows, si, e, tag);
                    }
                }
                if !dst.is_null() {
                    (*dst).flags = SIFT_ROWLOCK_LAST_LOCKER;
                    (*dst).updater_fxid = u64::from(t.xid);
                }
            } else if is_idle(&*e) {
                sift_rowlock_remove_tagged(rows, si, e, tag);
            } else if ((*e).flags & !SIFT_ROWLOCK_LAST_LOCKER) == 0 && (*e).nholders == 0 {
                *overflow_out = (*e).overflow_mxid;
            }
        }
        settled
    }
}

pub(crate) fn settle_one(
    rows: *mut c_void,
    t: &CSiftTouched,
    commit: bool,
    keep_staged: bool,
) -> bool {
    // SAFETY: hashes key to stripe index.
    let si = unsafe { sift_r3_t1_stripe_of(&t.key) };
    let mut overflow = 0u32;
    let mut idle_floor = 0u32;
    // SAFETY: acquires stripe lock, settles entry, unlocks.
    let settled = unsafe {
        sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
        let s = settle_locked(
            rows,
            t,
            si,
            commit,
            keep_staged,
            &mut overflow,
            &mut idle_floor,
        );
        stripe_unlock(rows, si);
        s
    };
    if commit && overflow != 0 {
        retire_overflow(&t.key, overflow);
    }
    settled
}

#[repr(C)]
pub(crate) struct SpillSettleArg {
    pub(crate) commit: bool,
    pub(crate) keep_staged: bool,
    pub(crate) esc_loc: *const RelFileLocator,
}

pub(crate) unsafe fn settle_batch(
    rows: *mut c_void,
    recs: &[CSiftTouched],
    commit: bool,
    keep_staged: bool,
    mut settled: Option<&mut [bool]>,
    esc_loc: *const RelFileLocator,
) {
    let n = recs.len();
    if n == 0 {
        return;
    }
    let mut first = [0u16; SIFT_ROWLOCK_PARTITIONS + 1];
    let mut order = [0u16; SETTLE_WINDOW];
    let mut stripe = [0i16; SETTLE_WINDOW];
    let mut overflow = [0u32; SETTLE_WINDOW];

    for r in recs {
        // SAFETY: pure stripe hash.
        let si = unsafe { sift_r3_t1_stripe_of(&r.key) } as usize;
        first[si + 1] += 1;
    }
    for si in 0..SIFT_ROWLOCK_PARTITIONS {
        first[si + 1] += first[si];
    }
    for (i, r) in recs.iter().enumerate() {
        // SAFETY: pure stripe hash.
        let si = unsafe { sift_r3_t1_stripe_of(&r.key) } as usize;
        let pos = usize::from(first[si]);
        first[si] += 1;
        order[pos] = i as u16;
    }
    for j in 0..n {
        // SAFETY: pure stripe hash.
        stripe[j] = unsafe { sift_r3_t1_stripe_of(&recs[usize::from(order[j])].key) } as i16;
    }

    let mut lo = 0usize;
    while lo < n {
        let si = c_int::from(stripe[lo]);
        let mut idle_floor = 0u32;
        // SAFETY: locks stripe `si` once for all entries in this run.
        unsafe { sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE) };
        let mut hi = lo;
        while hi < n && c_int::from(stripe[hi]) == si {
            let idx = usize::from(order[hi]);
            let t = &recs[idx];
            overflow[hi] = 0;
            // SAFETY: settles entry under exclusive stripe lock.
            let done = unsafe {
                settle_locked(
                    rows,
                    t,
                    si,
                    commit,
                    keep_staged,
                    &mut overflow[hi],
                    &mut idle_floor,
                )
            };
            if let Some(ref mut s) = settled {
                s[idx] = done;
            }
            if done && !esc_loc.is_null() {
                // SAFETY: updates per-partition tier1 counter.
                unsafe { sift_esc_note_tier1_release(esc_loc, t.part_id, 1) };
            }
            hi += 1;
        }
        stripe_unlock(rows, si);
        if commit {
            for j in lo..hi {
                if overflow[j] != 0 {
                    retire_overflow(&recs[usize::from(order[j])].key, overflow[j]);
                }
            }
        }
        lo = hi;
    }
}

pub(crate) unsafe extern "C" fn spill_settle_cb(
    recs: *const CSiftTouched,
    n: u32,
    arg: *mut c_void,
) {
    let rows = ROWS_TBL.get();
    if rows.is_null() || recs.is_null() || n == 0 {
        return;
    }
    // SAFETY: `recs` has `n` valid entries and `arg` is `&SpillSettleArg`.
    let (slice, a) = unsafe {
        (
            core::slice::from_raw_parts(recs, n as usize),
            &*arg.cast::<SpillSettleArg>(),
        )
    };
    // SAFETY: settles spilled batch.
    unsafe { settle_batch(rows, slice, a.commit, a.keep_staged, None, a.esc_loc) };
}
