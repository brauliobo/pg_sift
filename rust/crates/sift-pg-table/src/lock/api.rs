use crate::common::{CSiftHoldOutside, CSiftMxMembers, CSiftRowLockPeek, CSiftTouched, CSiftXidAsk};
use crate::leaf::lock::{
    fi_xid_in_progress as sift_fi_host_xid_in_progress, lock_2pc_acquire_try, lock_dirty_snap_apply,
    mx_free as sift_mx_free, mx_read_try as sift_r3_t1_mx_read_try, t1_rel_loc as sift_r3_t1_rel_loc,
    t1_spec_range_key as sift_r3_t1_spec_range_key,
};
use crate::lock::mxid::{
    sift_rs_ask_running, sift_rs_hold_add, sift_rs_hold_ask, sift_rs_hold_conflict, sift_rs_hold_drop_ended,
    sift_rs_hold_held_mode, sift_rs_hold_overflow_live, sift_rs_mx_held_mode, sift_rs_mx_live,
};
use crate::lock::spill::{
    sift_rowlock_spill_can_write, sift_rs_rowlock_spill_consume_batches, sift_rs_rowlock_spill_merge_batches,
    sift_rs_rowlock_spill_reset, sift_rs_rowlock_spill_write_run,
};
use crate::lock::tier1_settle::sift_pg_mxid_precedes;
use crate::lock::touched::sift_rs_touched_add_by;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_sys::pg::GetCurrentTransactionId;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::{RowLockEntry, RowLockKey};
unsafe fn touched_spill_cb(recs: *const CSiftTouched, n: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || sift_rs_rowlock_spill_write_run(recs, n)) }
}
pub unsafe fn sift_touched_add_by(k: *const RowLockKey, part_id: u64, xid: u32, sub: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |added| {
            sift_rs_touched_add_by(k, part_id, xid, sub, sift_rowlock_spill_can_write(), Some(touched_spill_cb), added)
        })
    }
}
pub unsafe fn sift_touched_add(k: &RowLockKey, part_id: u64) -> bool {
    unsafe { sift_touched_add_by(k, part_id, GetCurrentTransactionId(), GetCurrentSubTransactionId()) }
}
pub fn sift_rowlock_spill_merge_batches(
    loc: Option<RelFileLocator>,
    part_id: u64,
    subxid: u32,
    aborting: bool,
    each: &mut dyn FnMut(&[CSiftTouched]),
) -> bool {
    unsafe {
        crate::common::tbl_pg_val(ptr::null_mut(), || {
            sift_rs_rowlock_spill_merge_batches(loc, part_id, subxid, aborting, each)
        })
    }
}
pub fn sift_rowlock_spill_consume_batches(
    loc: Option<RelFileLocator>,
    part_id: u64,
    subxid: u32,
    each: &mut dyn FnMut(&[CSiftTouched]),
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            sift_rs_rowlock_spill_consume_batches(loc, part_id, subxid, each)
        });
    }
}
pub extern "C" fn sift_rowlock_spill_reset() {
    sift_rs_rowlock_spill_reset();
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
    unsafe { sift_rs_hold_conflict(e.cast_mut(), mode, seen, a, TransactionIdIsCurrentTransactionId) }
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
use crate::common::{tbl_pg_val, tbl_pg_void};
use crate::leaf::lock::{rowlock_table, rowlock_table_attach, stripe_of};
use crate::lock::esc::{sift_esc_find_conflicting_xid, sift_esc_prepared_ids};
use crate::lock::held::{ExclusiveEntry, SharedEntry, drop_idle_at};
use crate::lock::mxid::sift_rs_lock_2pc_mode;
use crate::lock::spec::{row_lock_peek, sift_spec_probe, staged_tids_of};
use crate::lock::tier1::sift_tbl_rowlock_clear_overflow;
use crate::lock::touched::{sift_touched_count, sift_touched_key, sift_touched_staged_count, sift_touched_trim};
use sift_abi::xid::xid_is_normal;
use sift_pg_base::abi::consts::{SIFT_ESC_PART_ALL, SIFT_SPEC_NONE};
use sift_pg_base::pg::externs::{GetCurrentSubTransactionId, TransactionIdIsCurrentTransactionId};
use sift_table_f2::lock::{
    SIFT_ROWLOCK_PARTITIONS, SIFT_ROWLOCK_PREPARE_HELD, SIFT_ROWLOCK_SPECULATIVE, SIFT_ROWLOCK_STAGED_INSERT,
    rowlock_dirty_probe_entry, spec_aborted, spec_flushed, spec_succeeded,
};
pub fn sift_tbl_rowlock_spec_done(rel: &HostRel, tid: u64, succeeded: bool) -> Result<bool, sift_host::SiftError> {
    let Some(mut entry) = ExclusiveEntry::of_row(rel, tid)? else {
        return Ok(false);
    };
    if succeeded {
        return Ok(spec_succeeded(&mut entry));
    }
    let inserter = entry.updater_fxid as u32;
    spec_aborted(&mut entry);
    entry.drop_idle(inserter);
    Ok(false)
}
pub fn sift_tbl_rowlock_staged_flushed(rel: &HostRel, tid: u64) -> Result<(), sift_host::SiftError> {
    if let Some(mut entry) = ExclusiveEntry::of_row(rel, tid)? {
        spec_flushed(&mut entry);
    }
    Ok(())
}
pub fn sift_tbl_rowlock_peek(rel: &HostRel, tid: u64) -> Result<CSiftRowLockPeek, sift_host::SiftError> {
    Ok(SharedEntry::of_row(rel, tid)?.map_or_else(CSiftRowLockPeek::default, |entry| row_lock_peek(&entry)))
}
pub unsafe fn sift_tbl_rowlock_dirty_probe(
    rel: &HostRel,
    tid: u64,
    entry: *const c_void,
    snap: *mut sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    let (tok, mut updater) = SharedEntry::of_row(rel, tid)?.map_or((0, 0), |held| rowlock_dirty_probe_entry(&held));
    unsafe {
        let mut part_id = SIFT_ESC_PART_ALL;
        lock_dirty_snap_apply(&*snap, tok, 0, entry.cast(), &mut part_id, false);
        if updater == 0 {
            let loc = sift_r3_t1_rel_loc(rel);
            updater = sift_esc_find_conflicting_xid(&loc, part_id, 0);
        }
        let apply = xid_is_normal(updater) && !TransactionIdIsCurrentTransactionId(updater);
        lock_dirty_snap_apply(&*snap, tok, updater, entry.cast(), &mut part_id, apply);
    }
    Ok(())
}
pub unsafe extern "C" fn sift_tbl_rowlock_staged_written(rel: *mut HostRel) {
    sift_pg_base::ffi_catch_or!((), {
        let ntouched = sift_touched_count();
        if sift_touched_staged_count() == 0 || ntouched == 0 {
            return;
        }
        unsafe {
            tbl_pg_void(rel, || {
                let loc = sift_r3_t1_rel_loc(&*rel);
                let mut tids = vec![0u64; ntouched as usize];
                let n = staged_tids_of(&loc, opt_slice_mut(tids.as_mut_ptr(), ntouched as usize)) as usize;
                if n == 0 {
                    return Ok(());
                }
                let table = rowlock_table_attach(true)?;
                let mut in_stage = vec![false; n];
                crate::host::sift_r3_stage_rows_among(&*rel, &tids[..n], &mut in_stage)?;
                let mut buckets: [Vec<u64>; SIFT_ROWLOCK_PARTITIONS] = core::array::from_fn(|_| Vec::new());
                for i in 0..n {
                    if !in_stage[i] {
                        let k = RowLockKey { locator: loc, pad: 0, tid: tids[i] };
                        let si = stripe_of(&k);
                        buckets[si].push(tids[i]);
                    }
                }
                for (si, list) in buckets.iter().enumerate().filter(|(_, list)| !list.is_empty()) {
                    let Some(rows) = table else {
                        break;
                    };
                    let mut held = rows.write(si);
                    let mut stripe = held.stripe();
                    for &tid in list {
                        let Some(at) = stripe.view().find(&RowLockKey { locator: loc, pad: 0, tid }) else {
                            continue;
                        };
                        let entry = stripe.entry_mut(at);
                        let inserter = entry.updater_fxid as u32;
                        if (entry.flags & (SIFT_ROWLOCK_STAGED_INSERT | SIFT_ROWLOCK_SPECULATIVE))
                            == SIFT_ROWLOCK_STAGED_INSERT
                            && TransactionIdIsCurrentTransactionId(inserter)
                        {
                            spec_flushed(entry);
                            drop_idle_at(&mut stripe, at, inserter);
                        }
                    }
                }
                sift_touched_trim();
                Ok(())
            });
        }
    })
}
fn probe_staged_key_rs(
    rel: &HostRel,
    key: u64,
    off: u16,
    xmin: &mut u32,
    token: &mut u32,
) -> Result<c_int, sift_host::SiftError> {
    let k = RowLockKey { locator: sift_r3_t1_rel_loc(rel), pad: 0, tid: key };
    let Some(rows) = rowlock_table_attach(true)? else {
        return Ok(SIFT_SPEC_NONE);
    };
    let in_range =
        |entry: &RowLockEntry| off == 0 || ((entry.updated_tid >> 16) as u16..=entry.updated_tid as u16).contains(&off);
    let staged_by = |entry: Option<&RowLockEntry>| {
        entry.filter(|e| in_range(e) && (e.flags & SIFT_ROWLOCK_STAGED_INSERT) != 0).map_or(0, |e| e.updater_fxid)
    };
    let mut inserter = staged_by(SharedEntry::find(rows, &k).as_deref());
    while inserter != 0 {
        sift_pg_base::pg::check_interrupts()?;
        let running = sift_fi_host_xid_in_progress(inserter as u32);
        let mut held = ExclusiveEntry::find(rows, &k);
        let now = staged_by(held.as_deref());
        if now == inserter
            && let Some(entry) = &mut held
        {
            return Ok(sift_spec_probe(entry, running, xmin, token));
        }
        drop(held);
        inserter = now;
    }
    Ok(SIFT_SPEC_NONE)
}
pub unsafe fn sift_tbl_rowlock_probe_staged(rel: *mut HostRel, tid: u64, xmin: &mut u32, token: &mut u32) -> c_int {
    unsafe {
        tbl_pg_val(rel, || {
            let r = probe_staged_key_rs(&*rel, tid, 0, xmin, token)?;
            if r != SIFT_SPEC_NONE {
                return Ok(r);
            }
            probe_staged_key_rs(&*rel, sift_r3_t1_spec_range_key(tid), (tid & 0xFFFF) as u16, xmin, token)
        })
    }
}
pub unsafe fn sift_tbl_rowlock_vacuum_mxid(rel: *mut HostRel, oldest_mxact: u32) -> u32 {
    unsafe {
        tbl_pg_val(rel, || {
            let mut floor = oldest_mxact;
            let Some(rows) = rowlock_table_attach(true)? else {
                return Ok(floor);
            };
            let (loc, mut refs) = (sift_r3_t1_rel_loc(&*rel), Vec::new());
            for si in 0..SIFT_ROWLOCK_PARTITIONS {
                sift_pg_base::pg::check_interrupts()?;
                refs.clear();
                if rows.is_empty(si) {
                    continue;
                }
                rows.write(si).stripe().sweep(&mut |entry| {
                    if entry.overflow_mxid != 0 && entry.key.locator == loc {
                        refs.push((entry.key, entry.overflow_mxid));
                    }
                    false
                });
                for &(key, mx) in &refs {
                    let mut members =
                        CSiftMxMembers { mx: 0, n: 0, members: ptr::null_mut(), running: ptr::null_mut() };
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
            let k = (*t).key;
            let held = rowlock_table_attach(true)?.and_then(|rows| SharedEntry::find(rows, &k));
            let (mut mode, overflow) =
                held.map_or((-1, 0), |entry| (sift_hold_held_mode(&*entry), entry.overflow_mxid));
            if overflow != 0 {
                let mut members = CSiftMxMembers { mx: 0, n: 0, members: ptr::null_mut(), running: ptr::null_mut() };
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
    if let Some(rows) = rowlock_table() {
        for i in 0..sift_touched_count() {
            if let Some(mut entry) = ExclusiveEntry::find(rows, &sift_touched_key(i)) {
                entry.flags |= SIFT_ROWLOCK_PREPARE_HELD;
            }
        }
    }
}
fn table_to_count() -> Option<&'static crate::leaf::lock::CSiftRowLockTable> {
    unsafe { tbl_pg_val(ptr::null_mut(), || rowlock_table_attach(false)) }
}
pub unsafe extern "C" fn sift_tbl_test_rowlock_stats_run(
    out_table: *mut i64,
    out_chunks: *mut i64,
    out_chunks_out: *mut i64,
) {
    let (mut in_table, mut in_chunks, mut chunks_out) = (0, 0, 0);
    if let Some(rows) = table_to_count() {
        for si in 0..SIFT_ROWLOCK_PARTITIONS {
            let count = rows.read(si).view().count();
            in_table += count.in_table as i64;
            in_chunks += count.in_chunks as i64;
        }
        chunks_out = i64::from(rows.chunks_out());
    }
    unsafe { (*out_table, *out_chunks, *out_chunks_out) = (in_table, in_chunks, chunks_out) };
}
pub extern "C" fn sift_tbl_test_rowlock_flag_count(flag: u16) -> i64 {
    let mut n = 0;
    if let Some(rows) = table_to_count() {
        for si in 0..SIFT_ROWLOCK_PARTITIONS {
            rows.write(si).stripe().sweep(&mut |entry| {
                n += i64::from((entry.flags & flag) != 0);
                false
            });
        }
    }
    n
}
