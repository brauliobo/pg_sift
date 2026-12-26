//! Direct Rust C-ABI entrypoints for F2 lock touched-row tracking, spill runs,
//! MultiXact helpers, and lock-hold helpers (formerly wrappers in `table_f2_pg.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{RowLockEntry, RowLockKey};

use crate::r3_tbl2_ffi::{rs_out, rs_void};
use crate::table_core::common::CSiftHoldOutside;
use crate::table_core::common::CSiftMxMembers;
use crate::table_core::common::CSiftRowLockPeek;
use crate::table_core::common::CSiftTouched;
use crate::table_core::common::CSiftXidAsk;
use crate::table_core::lock::mxid::{
    sift_rs_ask_running, sift_rs_hold_add, sift_rs_hold_ask, sift_rs_hold_conflict,
    sift_rs_hold_drop_ended, sift_rs_hold_held_mode, sift_rs_hold_overflow_live,
    sift_rs_mx_held_mode, sift_rs_mx_live,
};
use crate::table_core::lock::spill::{
    sift_rowlock_spill_can_write, sift_rs_esc_eff_caps, sift_rs_rowlock_spill_consume_batches,
    sift_rs_rowlock_spill_merge_batches, sift_rs_rowlock_spill_reset,
    sift_rs_rowlock_spill_write_run,
};
use crate::table_core::lock::touched::sift_rs_touched_add_by;

use crate::r3_tbl2_ffi::pg_leaf::lock::{
    esc_backend_cache_kb as sift_r3_esc_backend_cache_kb,
    esc_temp_file_limit as sift_r3_esc_temp_file_limit,
    fi_xid_in_progress as sift_fi_host_xid_in_progress,
    lock_2pc_acquire_try as sift_pg_lock_2pc_acquire_try,
    lock_dirty_snap_apply as sift_pg_lock_dirty_snap_apply,
    lock_stage_rows_among_try as sift_pg_lock_stage_rows_among_try, mx_free as sift_mx_free,
    mx_read_try as sift_r3_t1_mx_read_try, spill_host_ops as sift_pg_spill_host_ops,
    t1_rel_loc as sift_r3_t1_rel_loc, t1_spec_range_key as sift_r3_t1_spec_range_key,
    t1_stripe_empty as sift_r3_t1_stripe_empty, t1_stripe_of as sift_r3_t1_stripe_of,
};

use crate::r3_tbl2_ffi::lock_tier1_settle::{GetCurrentTransactionId, sift_pg_mxid_precedes};

unsafe extern "C" fn touched_spill_cb(
    recs: *const CSiftTouched,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to spill run writer using static PG `CSpillHostOps`.
    unsafe { sift_rs_rowlock_spill_write_run(recs, n, sift_pg_spill_host_ops(), err) }
}

/// Direct C-ABI entrypoint `sift_touched_add_by`.
///
/// # Safety
/// `k` must be a valid `RowLockKey`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_touched_add_by(
    k: *const RowLockKey,
    part_id: u64,
    xid: u32,
    sub: u32,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), false, |added, eb| {
            sift_rs_touched_add_by(
                k,
                part_id,
                xid,
                sub,
                sift_rowlock_spill_can_write(),
                Some(touched_spill_cb),
                added,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_touched_add`.
///
/// # Safety
/// `k` must be a valid `RowLockKey`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_touched_add(k: *const RowLockKey, part_id: u64) -> bool {
    // SAFETY: reads current xid/subxid and forwards to `sift_touched_add_by`.
    unsafe {
        sift_touched_add_by(
            k,
            part_id,
            GetCurrentTransactionId(),
            GetCurrentSubTransactionId(),
        )
    }
}

/// Direct C-ABI entrypoint `sift_esc_eff_caps`.
///
/// # Safety
/// `part_cap` and `rel_cap` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_eff_caps(
    base_rel_cap: u32,
    mode: c_int,
    part_cap: *mut u32,
    rel_cap: *mut u32,
) {
    // SAFETY: reads GUC values and delegates to `sift_rs_esc_eff_caps`.
    unsafe {
        sift_rs_esc_eff_caps(
            base_rel_cap,
            mode,
            sift_r3_esc_backend_cache_kb(),
            sift_r3_esc_temp_file_limit(),
            part_cap,
            rel_cap,
        );
    }
}

/// Direct C-ABI entrypoint `sift_rowlock_spill_merge_batches`.
///
/// # Safety
/// `loc` must be valid; `fn_ptr` must be a valid `SiftSpillBatchFn`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowlock_spill_merge_batches(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
    aborting: bool,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust spill merge inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), true, |ok, eb| {
            sift_rs_rowlock_spill_merge_batches(
                loc,
                part_id,
                subxid,
                aborting,
                fn_ptr,
                arg,
                sift_pg_spill_host_ops(),
                ok,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_rowlock_spill_consume_batches`.
///
/// # Safety
/// `loc` must be valid; `fn_ptr` must be a valid `SiftSpillBatchFn`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowlock_spill_consume_batches(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
) {
    // SAFETY: invokes fallible Rust spill consume inside `SiftFfiFrame`.
    unsafe {
        rs_void(ptr::null_mut(), |eb| {
            sift_rs_rowlock_spill_consume_batches(
                loc,
                part_id,
                subxid,
                fn_ptr,
                arg,
                sift_pg_spill_host_ops(),
                eb,
            )
        });
    }
}

/// Direct C-ABI entrypoint `sift_rowlock_spill_reset`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rowlock_spill_reset() {
    // SAFETY: resets spill state via static PG `CSpillHostOps`.
    unsafe { sift_rs_rowlock_spill_reset(sift_pg_spill_host_ops()) };
}

/// Direct C-ABI entrypoint `sift_mx_live`.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mx_live(s: *const CSiftMxMembers, ignore_own: bool) -> bool {
    // SAFETY: forwards to `sift_rs_mx_live`.
    unsafe { sift_rs_mx_live(s, ignore_own, TransactionIdIsCurrentTransactionId) }
}

/// Direct C-ABI entrypoint `sift_mx_held_mode`.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mx_held_mode(s: *const CSiftMxMembers) -> c_int {
    // SAFETY: forwards to `sift_rs_mx_held_mode`.
    unsafe { sift_rs_mx_held_mode(s, TransactionIdIsCurrentTransactionId) }
}

/// Direct C-ABI entrypoint `sift_ask_running`.
///
/// # Safety
/// `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ask_running(a: *mut CSiftXidAsk, xid: u32) -> bool {
    // SAFETY: forwards to `sift_rs_ask_running`.
    unsafe { sift_rs_ask_running(a, xid, TransactionIdIsCurrentTransactionId) }
}

/// Direct C-ABI entrypoint `sift_hold_overflow_live`.
///
/// # Safety
/// `e` and `seen` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hold_overflow_live(
    e: *const RowLockEntry,
    seen: *const CSiftMxMembers,
) -> bool {
    // SAFETY: forwards to `sift_rs_hold_overflow_live`.
    unsafe { sift_rs_hold_overflow_live(e, seen, TransactionIdIsCurrentTransactionId) }
}

/// Direct C-ABI entrypoint `sift_hold_drop_ended`.
///
/// # Safety
/// `e` and `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hold_drop_ended(e: *mut RowLockEntry, a: *mut CSiftXidAsk) {
    // SAFETY: forwards to `sift_rs_hold_drop_ended`.
    unsafe { sift_rs_hold_drop_ended(e, a, TransactionIdIsCurrentTransactionId) };
}

/// Direct C-ABI entrypoint `sift_hold_ask`.
///
/// # Safety
/// `e` and `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hold_ask(e: *const RowLockEntry, mode: c_int, a: *mut CSiftXidAsk) {
    // SAFETY: forwards to `sift_rs_hold_ask`.
    unsafe { sift_rs_hold_ask(e, mode, a, TransactionIdIsCurrentTransactionId) };
}

/// Direct C-ABI entrypoint `sift_hold_conflict`.
///
/// # Safety
/// `e`, `seen`, and `a` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hold_conflict(
    e: *const RowLockEntry,
    mode: c_int,
    seen: *const CSiftMxMembers,
    a: *mut CSiftXidAsk,
) -> u32 {
    // SAFETY: forwards to `sift_rs_hold_conflict`.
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

/// Direct C-ABI entrypoint `sift_hold_add`.
///
/// # Safety
/// `e` and `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hold_add(
    e: *mut RowLockEntry,
    mode: c_int,
    o: *mut CSiftHoldOutside,
) -> bool {
    // SAFETY: reads current xid/subxid and forwards to `sift_rs_hold_add`.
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

/// Direct C-ABI entrypoint `sift_hold_held_mode`.
///
/// # Safety
/// `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hold_held_mode(e: *const RowLockEntry) -> c_int {
    // SAFETY: forwards to `sift_rs_hold_held_mode`.
    unsafe { sift_rs_hold_held_mode(e, TransactionIdIsCurrentTransactionId) }
}

use sift_abi::xid::xid_is_normal;
use sift_table_f2::lock::{
    SIFT_ROWLOCK_PARTITIONS, SIFT_ROWLOCK_PREPARE_HELD, SIFT_ROWLOCK_SPECULATIVE,
    SIFT_ROWLOCK_STAGED_INSERT,
};

use crate::abi::consts::{SIFT_ESC_PART_ALL, SIFT_SPEC_NONE};
use crate::c_host::sift_host_check_interrupts;
use crate::guard::host_try;
use crate::pg::externs::{GetCurrentSubTransactionId, TransactionIdIsCurrentTransactionId};
use crate::r3_tbl2_ffi::lock_esc::{sift_esc_find_conflicting_xid, sift_esc_prepared_ids};
use crate::r3_tbl2_ffi::lock_ovf::{
    sift_rowlock_find, sift_rowlock_find_tagged, sift_rowlock_stripe_acquire, sift_rowlock_sweep,
};
use crate::r3_tbl2_ffi::lock_tier1::{
    sift_tbl_rowlock_clear_overflow, sift_tbl_rowlock_drop_idle, sift_tbl_rowlock_find_locked,
    sift_tbl_rowlock_map, sift_tbl_rowlock_unlock,
};
use crate::r3_tbl2_ffi::{tbl_pg_val, tbl_pg_void};
use crate::table_core::lock::mxid::sift_rs_lock_2pc_mode;
use crate::table_core::lock::spec::{
    sift_rs_rowlock_dirty_probe_entry, sift_rs_rowlock_peek_entry, sift_rs_rowlock_staged_collect,
    sift_spec_aborted, sift_spec_flushed, sift_spec_probe, sift_spec_succeeded,
};
use crate::table_core::lock::touched::{
    sift_touched_count, sift_touched_key, sift_touched_staged_count, sift_touched_trim,
};

const LW_EXCLUSIVE: c_int = 0;
const LW_SHARED: c_int = 1;

/// Direct C-ABI entrypoint `sift_tbl_rowlock_spec_done`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_spec_done(
    rel: *mut c_void,
    tid: u64,
    succeeded: bool,
) -> bool {
    let mut si: c_int = 0;
    let mut tag: *mut u8 = ptr::null_mut();
    // SAFETY: acquires stripe lock exclusively, updates entry, and unlocks.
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

/// Direct C-ABI entrypoint `sift_tbl_rowlock_staged_flushed`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_staged_flushed(rel: *mut c_void, tid: u64) {
    let mut si: c_int = 0;
    // SAFETY: acquires stripe lock exclusively, clears staged flag, and unlocks.
    unsafe {
        let e = sift_tbl_rowlock_find_locked(rel, tid, LW_EXCLUSIVE, &mut si, ptr::null_mut());
        if e.is_null() {
            return;
        }
        sift_spec_flushed(e);
        sift_tbl_rowlock_unlock(si);
    }
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_peek`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_peek(rel: *mut c_void, tid: u64) -> CSiftRowLockPeek {
    let mut si: c_int = 0;
    // SAFETY: acquires stripe lock shared, peeks entry, and unlocks.
    unsafe {
        let e = sift_tbl_rowlock_find_locked(rel, tid, LW_SHARED, &mut si, ptr::null_mut());
        let p = sift_rs_rowlock_peek_entry(e);
        if !e.is_null() {
            sift_tbl_rowlock_unlock(si);
        }
        p
    }
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_dirty_probe`.
///
/// # Safety
/// `rel` and `snap` must be valid pointers; `entry` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_dirty_probe(
    rel: *mut c_void,
    tid: u64,
    entry: *const c_void,
    snap: *mut c_void,
) {
    let mut si: c_int = 0;
    let mut tok = 0u32;
    let mut updater = 0u32;
    // SAFETY: probes stripe entry and escalation table, then updates dirty snapshot.
    unsafe {
        let e = sift_tbl_rowlock_find_locked(rel, tid, LW_SHARED, &mut si, ptr::null_mut());
        if !e.is_null() {
            sift_rs_rowlock_dirty_probe_entry(e, &mut tok, &mut updater);
            sift_tbl_rowlock_unlock(si);
        }
        let mut part_id = SIFT_ESC_PART_ALL;
        sift_pg_lock_dirty_snap_apply(snap, tok, 0, entry, &mut part_id, false);
        if updater == 0 {
            let loc = sift_r3_t1_rel_loc(rel);
            updater = sift_esc_find_conflicting_xid(&loc, part_id, 0);
        }
        let apply = xid_is_normal(updater) && !TransactionIdIsCurrentTransactionId(updater);
        sift_pg_lock_dirty_snap_apply(snap, tok, updater, entry, &mut part_id, apply);
    }
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_staged_written`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_staged_written(rel: *mut c_void) {
    let ntouched = sift_touched_count();
    if sift_touched_staged_count() == 0 || ntouched == 0 {
        return;
    }
    // SAFETY: collects staged tids in Rust, queries stage via host op, and drops idle entries.
    unsafe {
        tbl_pg_void(rel, || {
            let loc = sift_r3_t1_rel_loc(rel);
            let mut tids = vec![0u64; ntouched as usize];
            let n = sift_rs_rowlock_staged_collect(&loc, tids.as_mut_ptr(), ntouched) as usize;
            if n == 0 {
                return Ok(());
            }
            let table = sift_tbl_rowlock_map();
            let mut held = vec![false; n];
            host_try(|eb| {
                sift_pg_lock_stage_rows_among_try(
                    rel,
                    tids.as_ptr(),
                    n as c_int,
                    held.as_mut_ptr(),
                    eb,
                )
            })?;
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
                sift_rowlock_stripe_acquire(table, si as c_int, LW_EXCLUSIVE);
                for &tid in list {
                    let k = RowLockKey {
                        locator: loc,
                        pad: 0,
                        tid,
                    };
                    let mut tag: *mut u8 = ptr::null_mut();
                    let e = sift_rowlock_find_tagged(table, si as c_int, &k, &mut tag);
                    if !e.is_null()
                        && ((*e).flags & (SIFT_ROWLOCK_STAGED_INSERT | SIFT_ROWLOCK_SPECULATIVE))
                            == SIFT_ROWLOCK_STAGED_INSERT
                        && TransactionIdIsCurrentTransactionId((*e).updater_fxid as u32)
                    {
                        let inserter = (*e).updater_fxid as u32;
                        sift_spec_flushed(e);
                        sift_tbl_rowlock_drop_idle(si as c_int, e, tag, inserter);
                    }
                }
                sift_tbl_rowlock_unlock(si as c_int);
            }
            sift_touched_trim();
            Ok(())
        });
    }
}

fn probe_staged_key_rs(
    rel: *mut c_void,
    key: u64,
    off: u16,
    xmin: *mut u32,
    token: *mut u32,
) -> Result<c_int, sift_host::SiftError> {
    // SAFETY: probes staged lock entry in SHM with retry loop until stable.
    unsafe {
        let loc = sift_r3_t1_rel_loc(rel);
        let k = RowLockKey {
            locator: loc,
            pad: 0,
            tid: key,
        };
        let si = sift_r3_t1_stripe_of(&k);
        let table = sift_tbl_rowlock_map();
        if table.is_null() || sift_r3_t1_stripe_empty(table, si) {
            return Ok(SIFT_SPEC_NONE);
        }
        let mut inserter = 0u64;
        let mut running = false;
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
            host_try(|eb| sift_host_check_interrupts(eb))?;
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

/// Direct C-ABI entrypoint `sift_tbl_rowlock_probe_staged`.
///
/// # Safety
/// `rel`, `xmin`, and `token` must be valid pointers.
pub(crate) unsafe fn sift_tbl_rowlock_probe_staged(
    rel: *mut c_void,
    tid: u64,
    xmin: *mut u32,
    token: *mut u32,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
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
    // SAFETY: `e` and `arg` are valid within `sift_rowlock_sweep`.
    unsafe {
        let c = &mut *arg.cast::<VacMxCollect>();
        let mx = (*e).overflow_mxid;
        if mx != 0 && (*e).key.locator == c.loc {
            c.refs.push(((*e).key, mx));
        }
        false
    }
}

/// Direct C-ABI entrypoint `sift_tbl_rowlock_vacuum_mxid`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rowlock_vacuum_mxid(rel: *mut c_void, oldest_mxact: u32) -> u32 {
    // SAFETY: sweeps rowlock stripes for overflow MultiXactIds and clears dead ones.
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
            for si in 0..SIFT_ROWLOCK_PARTITIONS as c_int {
                host_try(|eb| sift_host_check_interrupts(eb))?;
                col.refs.clear();
                if sift_r3_t1_stripe_empty(rows, si) {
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
                    let r = host_try(|eb| sift_r3_t1_mx_read_try(&mut members, mx, eb));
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

/// Direct C-ABI entrypoint `sift_lock_2pc_prepare_row`.
///
/// # Safety
/// `t` must be a valid `CSiftTouched`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lock_2pc_prepare_row(t: *const CSiftTouched) {
    // SAFETY: inspects row lock entry and acquires PG heavyweight locks for 2PC.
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
                let r = host_try(|eb| sift_r3_t1_mx_read_try(&mut members, overflow, eb));
                if r.is_ok() {
                    mode = mode.max(sift_mx_held_mode(&members));
                }
                sift_mx_free(&mut members);
                r?;
            }
            let (mut dbid, mut relid, mut first) = (0u32, 0u32, false);
            if mode >= 0 && sift_esc_prepared_ids(&k.locator, &mut dbid, &mut relid, &mut first) {
                host_try(|eb| {
                    sift_pg_lock_2pc_acquire_try(
                        dbid,
                        relid,
                        k.tid,
                        sift_rs_lock_2pc_mode(mode),
                        first,
                        eb,
                    )
                })?;
            }
            Ok(())
        });
    }
}

/// Direct C-ABI entrypoint `sift_lock_2pc_mark_prepared`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_lock_2pc_mark_prepared() {
    // SAFETY: marks each touched row lock entry with `SIFT_ROWLOCK_PREPARE_HELD`.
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
