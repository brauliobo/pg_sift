pub(super) use crate::common::SIFT_ROWLOCK_PARTITIONS;
use crate::common::{CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk};
pub use crate::host::sift_xact_touch;
pub use crate::lock::esc::{
    sift_esc_drop_db, sift_esc_drop_rel, sift_esc_note_tier1_acquire, sift_esc_note_tier1_release,
    sift_esc_rel_is_escalated, sift_esc_subxact_event, sift_lock_shm_attach, sift_lock_shm_find,
};
pub use crate::lock::esc_ops::{sift_esc_prepared, sift_esc_xact_end};
pub use crate::lock::mxid::{sift_ask_committed, sift_ask_gone, sift_ask_must, sift_mx_has};
use crate::lock::ovf::{
    SIFT_ROWLOCK_BUCKETS, sift_rowlock_add, sift_rowlock_area_map, sift_rowlock_find_tagged,
    sift_rowlock_finish_deferred, sift_rowlock_free_emptied, sift_rowlock_has_room,
    sift_rowlock_has_spare, sift_rowlock_keep, sift_rowlock_remove_tagged,
    sift_rowlock_remove_tagged_deferred, sift_rowlock_reset, sift_rowlock_spare_take,
    sift_rowlock_stripe_acquire, sift_rowlock_stripe_at_cap, sift_rowlock_sweep,
};
pub use crate::lock::spec::{
    sift_rowlock_range_bounds, sift_rowlock_stage_range, sift_spec_end, sift_spec_flushed,
    sift_spec_stage,
};
pub use crate::lock::spill::sift_rowlock_spill_has_runs;
pub use crate::lock::touched::{
    sift_touched_at, sift_touched_count, sift_touched_forget, sift_touched_promote,
    sift_touched_remove, sift_touched_reset, sift_touched_staged_count, sift_touched_sub_close,
    sift_touched_sub_first, sift_touched_sub_of, sift_touched_trim,
};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
pub use sift_abi::xid::xid_precedes as sift_pg_xid_precedes;
pub use sift_pg_base::pg::externs::{
    GetCurrentSubTransactionId, GetCurrentTransactionId, TransactionIdIsCurrentTransactionId,
};
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{
    RowLockEntry, RowLockKey, SIFT_ROWLOCK_COL_DELTA, SIFT_ROWLOCK_COMMITTED_UPD,
    SIFT_ROWLOCK_DELETED, SIFT_ROWLOCK_LAST_LOCKER, SIFT_ROWLOCK_PREPARE_HELD,
    SIFT_ROWLOCK_PROTECT_ON_ESC, SIFT_ROWLOCK_UPDATE_CHAIN,
};
const SIFT_ROWLOCK_ENDING_FLAGS: u16 =
    SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_DELETED | SIFT_ROWLOCK_COL_DELTA;
use crate::common::SIFT_PD_TID_MASK;
pub use sift_table_f2::row::SIFT_MOVED_PARTITIONS_TID;
pub const SIFT_ROWLOCK_STAGED_CAP: u32 = 4096;
pub const SETTLE_WINDOW: usize = 4096;
pub use crate::common::LW_EXCLUSIVE;
pub(super) use sift_pg_base::abi::consts::XACT_EVENT_PRE_PREPARE;
sift_pg_base::pg_backend_local! {
    pub static ROWS_TBL: Cell<*mut crate::leaf::lock::CSiftRowLockTable> = const { Cell::new(ptr::null_mut()) };
}
#[repr(C)]
#[derive(Debug)]
pub struct Outside {
    pub horizon: u64,
    pub ask: *mut CSiftXidAsk,
    pub seen: CSiftMxMembers,
    pub wants_mx: u32,
    pub swept: u32,
    pub wants_horizon: bool,
    pub wants_chunk: bool,
    pub wants_answers: bool,
    pub no_memory: bool,
}
impl Outside {
    pub fn new(ask: *mut CSiftXidAsk) -> Self {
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
    pub fn needs(&self) -> bool {
        self.wants_horizon || self.wants_chunk || self.wants_answers || self.wants_mx != 0
    }
}
pub use crate::leaf::lock::ask_answer_try as sift_r3_t1_ask_answer_try;
pub use crate::leaf::lock::hold_do_try as sift_r3_t1_hold_do_try;
pub use crate::leaf::lock::hold_done as sift_hold_done;
pub use crate::leaf::lock::mx_free as sift_mx_free;
pub use crate::leaf::lock::mx_read_try as sift_r3_t1_mx_read_try;
pub use crate::leaf::lock::t1_cur_fxid as sift_r3_t1_cur_fxid;
pub use crate::leaf::lock::t1_grow_lock as sift_r3_t1_grow_lock;
pub use crate::leaf::lock::t1_oldest_needed as sift_r3_t1_oldest_needed;
pub use crate::leaf::lock::t1_point_prepare_rows as sift_r3_t1_point_prepare_rows;
pub use crate::leaf::lock::t1_rel_loc as sift_r3_t1_rel_loc;
pub use crate::leaf::lock::t1_spec_range_key as sift_r3_t1_spec_range_key;
pub use crate::leaf::lock::t1_spin_backoff as sift_r3_t1_spin_backoff;
pub use crate::leaf::lock::t1_stripe_cond_acquire as sift_r3_t1_stripe_cond_acquire;
pub use crate::leaf::lock::t1_stripe_empty as sift_r3_t1_stripe_empty;
pub use crate::leaf::lock::t1_stripe_entries as sift_r3_t1_stripe_entries;
pub use crate::leaf::lock::t1_stripe_of as sift_r3_t1_stripe_of;
pub use crate::leaf::lock::t1_stripe_unlock as sift_r3_t1_stripe_unlock;
pub use crate::leaf::lock::t1_top_fxid_at as sift_r3_t1_top_fxid_at;
pub use crate::leaf::lock::t1_xact_xmin as sift_r3_t1_xact_xmin;
pub use crate::lock::api::{
    sift_ask_running, sift_hold_add, sift_hold_ask, sift_hold_conflict, sift_hold_drop_ended,
    sift_hold_held_mode, sift_hold_overflow_live, sift_lock_2pc_mark_prepared,
    sift_lock_2pc_prepare_row, sift_mx_held_mode, sift_mx_live, sift_rowlock_spill_consume_batches,
    sift_rowlock_spill_merge_batches, sift_rowlock_spill_reset, sift_touched_add,
    sift_touched_add_by,
};
unsafe extern "C" {
    pub fn MultiXactIdPrecedes(a: u32, b: u32) -> bool;
}
#[inline]
pub fn sift_hold_mode(e: &RowLockEntry, idx: c_int) -> c_int {
    (((e.holder_modes) >> (2 * (idx as u32))) & 3) as i32
}
#[inline]
pub fn sift_hold_set_mode(e: &mut RowLockEntry, idx: c_int, m: c_int) {
    let shift = 2 * (idx as u32);

    e.holder_modes = (e.holder_modes & !(3u32 << shift)) | ((m as u32) << shift);
}
#[inline]
pub unsafe fn sift_hold_drop(e: *mut RowLockEntry, idx: c_int) {
    unsafe {
        let entry = &mut *e;
        entry.nholders -= 1;
        let last = usize::from(entry.nholders);
        entry.holders[idx as usize] = entry.holders[last];
        let m = sift_hold_mode(entry, last as i32);
        sift_hold_set_mode(entry, idx, m);
    }
}
#[inline]
pub fn sift_hold_asks(o: &CSiftHoldOutside) -> bool {
    o.read != 0 || o.grow || o.answer
}
fn tier1_attach(create: bool) -> *mut crate::leaf::lock::CSiftRowLockTable {
    let mut r = ROWS_TBL.get();
    if r.is_null() {
        let layout = if create {
            sift_lock_shm_attach()
        } else {
            sift_lock_shm_find()
        };
        if let Some(layout_ref) = unsafe { sift_pg_base::view::opt_mut(layout) } {
            r = &raw mut layout_ref.rows;
            ROWS_TBL.set(r);
        }
    }
    if !r.is_null() {
        unsafe { sift_rowlock_area_map(r) };
    }
    r
}
pub fn tier1_ready() -> *mut crate::leaf::lock::CSiftRowLockTable {
    tier1_attach(true)
}
pub fn tier1_if_exists() -> *mut crate::leaf::lock::CSiftRowLockTable {
    tier1_attach(false)
}
#[inline]
pub fn stripe_unlock(rows: *mut crate::leaf::lock::CSiftRowLockTable, si: c_int) {
    unsafe {
        sift_r3_t1_stripe_unlock(rows, si);
        sift_rowlock_free_emptied();
    }
}
#[inline]
pub fn key_of(loc: RelFileLocator, tid: u64) -> RowLockKey {
    RowLockKey {
        locator: loc,
        pad: 0,
        tid: tid & SIFT_PD_TID_MASK,
    }
}
#[inline]
pub const fn updater_of(e: &RowLockEntry) -> u32 {
    if (e.flags & SIFT_ROWLOCK_ENDING_FLAGS) != 0 {
        e.updater_fxid as u32
    } else {
        0
    }
}
#[inline]
pub const fn unheld(e: &RowLockEntry) -> bool {
    e.nholders == 0 && e.overflow_mxid == 0
}
#[inline]
pub const fn is_idle(e: &RowLockEntry) -> bool {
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
pub fn resolve_updater(e: &mut RowLockEntry, committed: bool) {
    if committed && (e.flags & (SIFT_ROWLOCK_UPDATE_CHAIN | SIFT_ROWLOCK_COL_DELTA)) != 0 {
        e.flags |= SIFT_ROWLOCK_COMMITTED_UPD;
    } else {
        clear_updater(e);
    }
}
pub unsafe fn reap_prepared(e: &mut RowLockEntry, seen: &CSiftMxMembers, a: *mut CSiftXidAsk) {
    let updater = updater_of(e);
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
unsafe fn in_table(
    rows: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    e: *const RowLockEntry,
) -> bool {
    let mut n = 0u16;
    let base = unsafe { sift_r3_t1_stripe_entries(rows, si, &mut n) } as usize;
    let p = e as usize;
    p >= base && p < base + SIFT_ROWLOCK_BUCKETS * core::mem::size_of::<RowLockEntry>()
}
unsafe fn table_idle_slot(
    rows: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
) -> *mut RowLockEntry {
    unsafe {
        let mut n = 0u16;
        let base = sift_r3_t1_stripe_entries(rows, si, &mut n);
        let entries = sift_pg_base::guard::opt_slice_mut(base, usize::from(n));
        let mut v: *mut RowLockEntry = ptr::null_mut();
        let mut vx = 0u32;
        for sref in entries.iter_mut() {
            if !is_idle(sref) {
                continue;
            }
            let sx = sref.updater_fxid as u32;
            if v.is_null() || sx == 0 || (vx != 0 && sift_pg_xid_precedes(sx, vx)) {
                v = ptr::from_mut(sref);
                vx = sx;
            }
        }
        v
    }
}
unsafe extern "C" {
    pub fn sift_pg_mxid_precedes(a: u32, b: u32) -> bool;
}
pub(super) unsafe extern "C" fn reclaimable_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    unsafe {
        let (entry, o) = (&mut *e, &mut *arg.cast::<Outside>());
        if (entry.flags & SIFT_ROWLOCK_PREPARE_HELD) != 0 && entry.overflow_mxid != 0 {
            let after_swept = o.swept == 0 || sift_pg_mxid_precedes(o.swept, entry.overflow_mxid);
            let before_want =
                o.wants_mx == 0 || sift_pg_mxid_precedes(entry.overflow_mxid, o.wants_mx);
            if after_swept && before_want {
                o.wants_mx = entry.overflow_mxid;
            }
        }
        if false {
            o.wants_mx = entry.overflow_mxid;
        }
        reap_prepared(entry, &o.seen, o.ask);
        if (entry.flags & SIFT_ROWLOCK_LAST_LOCKER) != 0 {
            return false;
        }
        ((entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
            && unheld(entry)
            && entry.updater_fxid < o.horizon)
            || is_idle(entry)
    }
}
unsafe extern "C" fn track_oldest_committed_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    unsafe {
        let (entry, oldest) = (&*e, &mut *arg.cast::<*mut RowLockEntry>());
        if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 && unheld(entry) {
            let older = if (*oldest).is_null() {
                true
            } else {
                entry.updater_fxid < (**oldest).updater_fxid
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
}
pub unsafe extern "C" fn in_relation_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    let (entry, loc) = unsafe { (&*e, &*arg.cast::<RelFileLocator>()) };
    entry.key.locator == *loc
}
pub unsafe extern "C" fn in_database_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    let entry = unsafe { &*e };
    entry.key.locator.db_oid == unsafe { arg.cast::<u32>().read_unaligned() }
}
pub unsafe extern "C" fn last_locker_in_cb(e: *mut RowLockEntry, arg: *mut c_void) -> bool {
    unsafe {
        let entry = &*e;
        (entry.flags & SIFT_ROWLOCK_LAST_LOCKER) != 0 && is_idle(entry) && in_relation_cb(e, arg)
    }
}
pub(super) unsafe extern "C" fn abort_sweep_cb(e: *mut RowLockEntry, _arg: *mut c_void) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            let entry = &mut *e;
            for i in (0..c_int::from(entry.nholders)).rev() {
                if TransactionIdIsCurrentTransactionId(entry.holders[i as usize].xid) {
                    sift_hold_drop(entry, i);
                }
            }
            if TransactionIdIsCurrentTransactionId(updater_of(entry)) {
                resolve_updater(entry, false);
            }
            is_idle(entry)
        }
    })
}
pub fn provide_outside(
    rows: *mut crate::leaf::lock::CSiftRowLockTable,
    o: &mut Outside,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::check_interrupts()?;
        if o.wants_mx != 0 {
            sift_mx_free(&mut o.seen);
            o.swept = o.wants_mx;
            o.wants_mx = 0;
            sift_r3_t1_mx_read_try(&mut o.seen, o.swept)?;
        } else if o.wants_answers {
            sift_r3_t1_ask_answer_try(o.ask)?;
        } else if o.wants_horizon {
            o.horizon = sift_r3_t1_oldest_needed();
        } else {
            o.no_memory = !sift_rowlock_spare_take(rows);
        }
        o.wants_horizon = false;
        o.wants_chunk = false;
        o.wants_answers = false;
        Ok(())
    }
}
pub unsafe fn slot_for_write(
    rows: *mut crate::leaf::lock::CSiftRowLockTable,
    si: c_int,
    k: &RowLockKey,
    o: &mut Outside,
    allow_chunk: bool,
) -> *mut RowLockEntry {
    unsafe {
        if !sift_rowlock_has_room(rows, si) {
            if o.horizon == 0 {
                o.wants_horizon = true;
                return ptr::null_mut();
            }
            sift_rowlock_sweep(rows, si, reclaimable_cb, core::ptr::from_mut(o).cast());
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
    unsafe {
        let mut members = CSiftMxMembers {
            mx: 0,
            members: ptr::null_mut(),
            running: ptr::null_mut(),
            n: 0,
        };
        if sift_r3_t1_mx_read_try(&mut members, mx).is_ok() {
            if !sift_mx_live(&members, true) {
                crate::lock::tier1::sift_tbl_rowlock_clear_overflow(k, mx);
            }
        }
        sift_mx_free(&mut members);
    }
}
unsafe fn settle_locked(
    rows: *mut crate::leaf::lock::CSiftRowLockTable,
    t: &CSiftTouched,
    si: c_int,
    commit: bool,
    keep_staged: bool,
    defer_rehash: bool,
    overflow_out: &mut u32,
    idle_floor: &mut u32,
) -> bool {
    let mut tag = ptr::null_mut();
    unsafe {
        let remove = |rows, si, e, tag| {
            if defer_rehash {
                sift_rowlock_remove_tagged_deferred(rows, si, e, tag);
            } else {
                sift_rowlock_remove_tagged(rows, si, e, tag);
            }
        };
        let e = sift_rowlock_find_tagged(rows, si, &t.key, &mut tag);
        let settled = sift_pg_base::view::opt_ref(e)
            .is_none_or(|entry| !keep_staged || (entry.flags & SIFT_ROWLOCK_PROTECT_ON_ESC) == 0);
        if settled && !e.is_null() {
            sift_spec_end(e, t.xid);
            let nholders = (&*e).nholders;
            for i in (0..c_int::from(nholders)).rev() {
                if (&*e).holders[i as usize].xid == t.xid {
                    sift_hold_drop(e, i);
                }
            }
            let entry = &mut *e;
            if updater_of(entry) == t.xid {
                resolve_updater(entry, commit);
            }
            if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0 && unheld(entry) {
                sift_rowlock_keep(rows, si, entry.updater_fxid);
            }
            let entry_idle = is_idle(entry);
            let dropped_holder = entry.nholders < nholders;
            let overflow_only =
                (entry.flags & !SIFT_ROWLOCK_LAST_LOCKER) == 0 && entry.nholders == 0;
            let overflow_mxid = entry.overflow_mxid;
            if entry_idle && dropped_holder {
                let mut dst = if in_table(rows, si, e) {
                    e
                } else {
                    ptr::null_mut()
                };
                if !in_table(rows, si, e) {
                    let (k, mut tn) = (t.key, 0u16);
                    let _ = sift_r3_t1_stripe_entries(rows, si, &mut tn);
                    if usize::from(tn) < SIFT_ROWLOCK_BUCKETS {
                        remove(rows, si, e, tag);
                        dst = sift_rowlock_add(rows, si, &k);
                    } else if commit {
                        let cand = if *idle_floor == t.xid {
                            ptr::null_mut()
                        } else {
                            table_idle_slot(rows, si)
                        };
                        let dx =
                            sift_pg_base::view::opt_ref(cand).map_or(0, |c| c.updater_fxid as u32);
                        if cand.is_null() || (dx != 0 && !sift_pg_xid_precedes(dx, t.xid)) {
                            *idle_floor = t.xid;
                            dst = ptr::null_mut();
                        } else {
                            dst = cand;
                        }
                        remove(rows, si, e, tag);
                        if !dst.is_null() {
                            sift_rowlock_reset(rows, si, dst, &k);
                        }
                    } else {
                        remove(rows, si, e, tag);
                    }
                }
                if let Some(d) = sift_pg_base::view::opt_mut(dst) {
                    d.flags = SIFT_ROWLOCK_LAST_LOCKER;
                    d.updater_fxid = u64::from(t.xid);
                }
            } else if entry_idle {
                remove(rows, si, e, tag);
            } else if overflow_only {
                *overflow_out = overflow_mxid;
            }
        }
        settled
    }
}
pub fn settle_one(
    rows: *mut crate::leaf::lock::CSiftRowLockTable,
    t: &CSiftTouched,
    commit: bool,
    keep_staged: bool,
) -> bool {
    unsafe {
        let si = sift_r3_t1_stripe_of(&t.key);
        let (mut overflow, mut idle_floor) = (0u32, 0u32);
        let settled = {
            sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
            let s = settle_locked(
                rows,
                t,
                si,
                commit,
                keep_staged,
                false,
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
}
#[repr(C)]
#[derive(Debug)]
pub struct SpillSettleArg {
    pub commit: bool,
    pub keep_staged: bool,
    pub esc_loc: *const RelFileLocator,
}
pub unsafe fn settle_batch(
    rows: *mut crate::leaf::lock::CSiftRowLockTable,
    recs: &[CSiftTouched],
    commit: bool,
    keep_staged: bool,
    mut settled: Option<&mut [bool]>,
    esc_loc: *const RelFileLocator,
) {
    unsafe {
        let n = recs.len();
        if n == 0 {
            return;
        }
        let mut stripe_of = vec![0u8; n];
        let mut starts = [0usize; SIFT_ROWLOCK_PARTITIONS + 1];
        for (i, r) in recs.iter().enumerate() {
            let si = sift_r3_t1_stripe_of(&r.key) as usize;
            stripe_of[i] = si as u8;
            starts[si + 1] += 1;
        }
        for si in 0..SIFT_ROWLOCK_PARTITIONS {
            starts[si + 1] += starts[si];
        }
        let mut cursors = [0usize; SIFT_ROWLOCK_PARTITIONS];
        cursors.copy_from_slice(&starts[..SIFT_ROWLOCK_PARTITIONS]);
        let mut order = vec![0u32; n];
        for (i, &si) in stripe_of.iter().enumerate() {
            let pos = cursors[usize::from(si)];
            cursors[usize::from(si)] = pos + 1;
            order[pos] = i as u32;
        }
        let mut overflow = vec![0u32; n];
        let mut rel_counts: Vec<(u64, u32)> = Vec::new();
        for si in 0..SIFT_ROWLOCK_PARTITIONS {
            let (lo, hi) = (starts[si], starts[si + 1]);
            if lo == hi {
                continue;
            }
            let si_i32 = si as c_int;
            let mut idle_floor = 0u32;
            rel_counts.clear();
            sift_rowlock_stripe_acquire(rows, si_i32, LW_EXCLUSIVE);
            for j in lo..hi {
                let idx = order[j] as usize;
                let t = &recs[idx];
                overflow[j] = 0;
                let done = settle_locked(
                    rows,
                    t,
                    si_i32,
                    commit,
                    keep_staged,
                    true,
                    &mut overflow[j],
                    &mut idle_floor,
                );
                if let Some(ref mut s) = settled {
                    s[idx] = done;
                }
                if done && !esc_loc.is_null() {
                    if let Some((_, cnt)) = rel_counts.iter_mut().find(|(p, _)| *p == t.part_id) {
                        *cnt += 1;
                    } else {
                        rel_counts.push((t.part_id, 1));
                    }
                }
            }
            sift_rowlock_finish_deferred(rows, si_i32);
            stripe_unlock(rows, si_i32);
            if !esc_loc.is_null() {
                for &(part_id, cnt) in &rel_counts {
                    sift_esc_note_tier1_release(esc_loc, part_id, cnt);
                }
            }
            if commit {
                for j in lo..hi {
                    if overflow[j] != 0 {
                        retire_overflow(&recs[order[j] as usize].key, overflow[j]);
                    }
                }
            }
        }
    }
}
pub unsafe extern "C" fn spill_settle_cb(recs: *const CSiftTouched, n: u32, arg: *mut c_void) {
    unsafe {
        let rows = ROWS_TBL.get();
        if rows.is_null() || recs.is_null() || n == 0 {
            return;
        }
        let (slice, a) = (
            sift_pg_base::guard::opt_slice(recs, n as usize),
            &*arg.cast::<SpillSettleArg>(),
        );
        settle_batch(rows, slice, a.commit, a.keep_staged, None, a.esc_loc);
    }
}
