//! Live C-ABI cutover for tombstone visibility verdicts and deleted-block/offset scans.

use crate::r3_f1_ct_ffi::core_tomb::CSiftTomb;
use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::INVALID_XID;
use sift_abi::xid::xid_is_normal;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_maint::tomb_alg::tomb_range_span;
use sift_maint::tomb_ops::{
    SIFT_TOMB_MEMO, SNAPSHOT_ANY, SNAPSHOT_DIRTY, SNAPSHOT_MVCC, SNAPSHOT_NON_VACUUMABLE,
    SNAPSHOT_SELF, VERDICT_DELETES, VERDICT_KEEPS, XID_ABORTED, XID_COMMITTED, XID_OPEN,
    XID_UNKNOWN, classify_mvcc_verdict, has_deleted_in, mark_deleted_blocks, mark_deleted_offsets,
};

use super::core_tomb::as_tomb_slice;
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice, opt_slice_mut};
use crate::r3_f1_ct_ffi::core_tomb_runtime::{
    CSiftTombLog, CSiftTombMemo, sift_f1lt_clog_committed_try, sift_f1lt_has_top_xid,
    sift_f1lt_ring_slot, sift_f1lt_snap_info, sift_f1lt_snap_set_xmax, sift_f1lt_vis_removable_try,
    sift_f1lt_xid_did_commit_try, sift_f1lt_xid_in_mvcc_snap, sift_f1lt_xid_in_progress_try,
    sift_f1lt_xid_is_current, spilled_range_inner, tomb_corrupt,
};
use crate::r3_f1_ct_ffi::invariant_err;

unsafe fn eval_tomb_verdict(snap: *const c_void, e: &CSiftTomb) -> Result<c_int, SiftError> {
    let (mut snap_ty, mut curcid) = (0, 0u32);
    // SAFETY: reads snapshot type and curcid.
    unsafe { sift_f1lt_snap_info(snap, &mut snap_ty, &mut curcid) };
    // SAFETY: checks current transaction membership.
    let is_cur = unsafe { sift_f1lt_xid_is_current(e.xid) };
    if is_cur {
        return Ok(classify_mvcc_verdict(
            true, e.cid, curcid, false, false, false,
        ));
    }
    // SAFETY: checks MVCC snapshot.
    if unsafe { sift_f1lt_xid_in_mvcc_snap(e.xid, snap) } {
        return Ok(VERDICT_KEEPS);
    }
    let (mut known, mut committed) = (false, false);
    host_try(|eb| {
        // SAFETY: queries CLOG safely.
        unsafe { sift_f1lt_clog_committed_try(e.xid, &mut known, &mut committed, eb) }
    })?;
    Ok(classify_mvcc_verdict(
        false, e.cid, curcid, false, committed, known,
    ))
}

unsafe fn xid_did_commit(xid: u32) -> Result<bool, SiftError> {
    let mut committed = false;
    host_try(|eb| {
        // SAFETY: checks `TransactionIdDidCommit`.
        unsafe { sift_f1lt_xid_did_commit_try(xid, &mut committed, eb) }
    })?;
    Ok(committed)
}

unsafe fn eval_tomb_deletes(snap: *mut c_void, e: &CSiftTomb) -> Result<bool, SiftError> {
    let (mut snap_ty, mut curcid) = (0, 0u32);
    // SAFETY: reads snapshot metadata.
    unsafe { sift_f1lt_snap_info(snap, &mut snap_ty, &mut curcid) };
    // SAFETY: checks current transaction membership.
    let is_cur = unsafe { sift_f1lt_xid_is_current(e.xid) };
    match snap_ty {
        SNAPSHOT_ANY => Ok(false),
        SNAPSHOT_MVCC => {
            if is_cur {
                return Ok(e.cid < curcid);
            }
            // SAFETY: checks MVCC snapshot.
            if unsafe { sift_f1lt_xid_in_mvcc_snap(e.xid, snap) } {
                return Ok(false);
            }
            // SAFETY: checks commit log.
            unsafe { xid_did_commit(e.xid) }
        }
        SNAPSHOT_SELF => {
            if is_cur {
                Ok(true)
            } else {
                // SAFETY: checks commit log.
                unsafe { xid_did_commit(e.xid) }
            }
        }
        SNAPSHOT_DIRTY => {
            // SAFETY: checks commit log when not current transaction.
            if is_cur || unsafe { xid_did_commit(e.xid)? } {
                return Ok(true);
            }
            let mut in_prog = false;
            host_try(|eb| {
                // SAFETY: checks TransactionIdIsInProgress.
                unsafe { sift_f1lt_xid_in_progress_try(e.xid, &mut in_prog, eb) }
            })?;
            if in_prog {
                // SAFETY: records dirty snapshot xmax.
                unsafe { sift_f1lt_snap_set_xmax(snap, e.xid) };
            }
            Ok(false)
        }
        SNAPSHOT_NON_VACUUMABLE => {
            // SAFETY: checks commit log.
            if !unsafe { xid_did_commit(e.xid)? } {
                return Ok(false);
            }
            if !xid_is_normal(e.xid) {
                return Ok(true);
            }
            let mut removable = false;
            host_try(|eb| {
                // SAFETY: checks GlobalVisTestIsRemovableXid.
                unsafe { sift_f1lt_vis_removable_try(snap, e.xid, &mut removable, eb) }
            })?;
            Ok(removable)
        }
        other => Err(invariant_err(format!("unsupported snapshot type {other}"))),
    }
}

struct VerdictRunState {
    own: bool,
    xid: u32,
    verdict: c_int,
    snap_ty: c_int,
    err: Option<SiftError>,
}

impl VerdictRunState {
    unsafe fn new(snap: *const c_void) -> Self {
        let (mut snap_ty, mut _curcid) = (0, 0u32);
        // SAFETY: reads snapshot type.
        unsafe { sift_f1lt_snap_info(snap, &mut snap_ty, &mut _curcid) };
        // SAFETY: checks if backend has an active top XID.
        let own = unsafe { sift_f1lt_has_top_xid() };
        Self {
            own,
            xid: INVALID_XID,
            verdict: VERDICT_KEEPS,
            snap_ty,
            err: None,
        }
    }

    unsafe fn next(&mut self, snap: *mut c_void, e: &CSiftTomb, memo: *mut CSiftTombMemo) -> c_int {
        if self.err.is_some() {
            return VERDICT_KEEPS;
        }
        if e.xid == self.xid && self.xid != INVALID_XID {
            return self.verdict;
        }
        if self.snap_ty != SNAPSHOT_MVCC {
            // SAFETY: evaluates non-MVCC snapshot.
            return match unsafe { eval_tomb_deletes(snap, e) } {
                Ok(true) => VERDICT_DELETES,
                Ok(false) => VERDICT_KEEPS,
                Err(err) => {
                    self.err = Some(err);
                    VERDICT_KEEPS
                }
            };
        }
        // SAFETY: checks own-xid bypass and memo cache.
        if memo.is_null() || (self.own && unsafe { sift_f1lt_xid_is_current(e.xid) }) {
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            return match unsafe { eval_tomb_verdict(snap, e) } {
                Ok(v) => v,
                Err(err) => {
                    self.err = Some(err);
                    VERDICT_KEEPS
                }
            };
        }
        // SAFETY: `memo` is non-null and valid.
        let m = unsafe { &mut *memo };
        for i in 0..SIFT_TOMB_MEMO {
            if m.xid[i] == e.xid {
                self.xid = e.xid;
                self.verdict = c_int::from(m.verdict[i]);
                return self.verdict;
            }
        }
        // SAFETY: evaluates MVCC verdict.
        let r = match unsafe { eval_tomb_verdict(snap, e) } {
            Ok(v) => v,
            Err(err) => {
                self.err = Some(err);
                return VERDICT_KEEPS;
            }
        };
        // SAFETY: advances ring counter (preserving SIFT_TESTING ring tracking).
        let slot = (unsafe { sift_f1lt_ring_slot(&mut m.ring) } as usize) % SIFT_TOMB_MEMO;
        m.xid[slot] = e.xid;
        m.verdict[slot] = r as u8;
        self.xid = e.xid;
        self.verdict = r;
        r
    }
}

/// FFI entrypoint for `sift_xid_state`.
///
/// # Safety
/// `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_xid_state(
    xid: u32,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut res = XID_ABORTED;
        for p in 0..2 {
            let (mut known, mut committed) = (false, false);
            host_try(|eb| {
                // SAFETY: checks CLOG safely.
                unsafe { sift_f1lt_clog_committed_try(xid, &mut known, &mut committed, eb) }
            })?;
            if committed {
                res = XID_COMMITTED;
                break;
            }
            if !known {
                res = XID_UNKNOWN;
                break;
            }
            if p == 0 {
                let mut in_prog = false;
                host_try(|eb| {
                    // SAFETY: checks TransactionIdIsInProgress.
                    unsafe { sift_f1lt_xid_in_progress_try(xid, &mut in_prog, eb) }
                })?;
                if in_prog {
                    res = XID_OPEN;
                    break;
                }
            }
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = res;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_verdict`.
///
/// # Safety
/// `snap`, `e`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_verdict(
    snap: *const c_void,
    e: *const CSiftTomb,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `e` is valid.
        let ent = unsafe { e.as_ref() }.ok_or_else(|| invariant_err("null tomb"))?;
        // SAFETY: evaluates MVCC verdict.
        let v = unsafe { eval_tomb_verdict(snap, ent)? };
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = v;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_deletes`.
///
/// # Safety
/// `snap`, `e`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_deletes(
    snap: *mut c_void,
    e: *const CSiftTomb,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `e` is valid.
        let ent = unsafe { e.as_ref() }.ok_or_else(|| invariant_err("null tomb"))?;
        // SAFETY: evaluates deletes predicate.
        let del = unsafe { eval_tomb_deletes(snap, ent)? };
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = del;
        }
        Ok(())
    })
}

unsafe fn collect_range_slices(
    log: &mut CSiftTombLog,
    lo: u64,
    hi: u64,
) -> Result<[&[CSiftTomb]; 3], SiftError> {
    // SAFETY: queries spilled runs and in-memory ranges.
    let (sp, ns) = unsafe { spilled_range_inner(log, lo, hi)? };
    // SAFETY: `ents`, `recent`, and `sp` point to valid tombstone slices.
    let (m_all, r_all, s_sl) = unsafe {
        (
            opt_slice(log.ents, log.nents as usize),
            opt_slice(log.recent, log.nrecent as usize),
            opt_slice(sp, ns as usize),
        )
    };
    let (mf, mc) = tomb_range_span(as_tomb_slice(m_all), lo, hi);
    let (rf, rc) = tomb_range_span(as_tomb_slice(r_all), lo, hi);
    Ok([&m_all[mf..mf + mc], &r_all[rf..rf + rc], s_sl])
}

/// FFI entrypoint for `sift_tomb_deleted_blocks`.
///
/// # Safety
/// `t`, `snap`, `out` must be valid; `mask` and `memo` may be null.
pub(crate) unsafe fn sift_rs_f1_tomb_deleted_blocks(
    t: *const CSiftTombLog,
    snap: *mut c_void,
    first: u32,
    nblocks: u32,
    mask: *mut u64,
    memo: *mut CSiftTombMemo,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` is valid.
        let log = unsafe { t.cast_mut().as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let lo = u64::from(first) << 16;
        let hi = (u64::from(first) + u64::from(nblocks))
            .saturating_mul(65536)
            .saturating_sub(1);
        // SAFETY: gathers range slices across ents, recent, and spilled runs.
        let slices = unsafe { collect_range_slices(log, lo, hi)? };
        let nwords = (nblocks as usize).div_ceil(64);
        // SAFETY: `run` initialized from snapshot.
        let mut run = unsafe { VerdictRunState::new(snap) };
        let mut any = false;
        for slice in slices {
            let m_opt = if mask.is_null() {
                None
            } else {
                // SAFETY: `mask` holds `nwords` writable words.
                Some(unsafe { opt_slice_mut(mask, nwords) })
            };
            // SAFETY: evaluates verdicts for entries in `slice`.
            if mark_deleted_blocks(as_tomb_slice(slice), first, m_opt, |e| unsafe {
                run.next(snap, &e.0, memo)
            }) {
                any = true;
            }
            if let Some(e) = run.err.take() {
                return Err(e);
            }
            if any && mask.is_null() {
                break;
            }
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = any;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_deleted_in`.
///
/// # Safety
/// `t`, `snap`, `pages`, `out` must be valid; `memo` may be null.
pub(crate) unsafe fn sift_rs_f1_tomb_deleted_in(
    t: *const CSiftTombLog,
    snap: *mut c_void,
    first: u32,
    nblocks: u32,
    pages: *const u64,
    memo: *mut CSiftTombMemo,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` is valid.
        let log = unsafe { t.cast_mut().as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let lo = u64::from(first) << 16;
        let hi = (u64::from(first) + u64::from(nblocks))
            .saturating_mul(65536)
            .saturating_sub(1);
        // SAFETY: gathers range slices across ents, recent, and spilled runs.
        let slices = unsafe { collect_range_slices(log, lo, hi)? };
        let nwords = (nblocks as usize).div_ceil(64);
        // SAFETY: `pages` holds `nwords` readable words.
        let pages_sl = unsafe { opt_slice(pages, nwords) };
        // SAFETY: initializes verdict run state.
        let mut run = unsafe { VerdictRunState::new(snap) };
        let mut hit = false;
        for slice in slices {
            // SAFETY: checks entries against `pages_sl`.
            hit = has_deleted_in(as_tomb_slice(slice), first, pages_sl, |e| unsafe {
                run.next(snap, &e.0, memo)
            });
            if let Some(e) = run.err.take() {
                return Err(e);
            }
            if hit {
                break;
            }
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = hit;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_deleted_offsets`.
///
/// # Safety
/// `rel`, `t`, `snap`, `mask`, `out` must be valid; `memo` may be null.
pub(crate) unsafe fn sift_rs_f1_tomb_deleted_offsets(
    rel: *mut c_void,
    t: *const CSiftTombLog,
    snap: *mut c_void,
    block: u32,
    budget: u32,
    mask: *mut u64,
    memo: *mut CSiftTombMemo,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` is valid.
        let log = unsafe { t.cast_mut().as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let lo = u64::from(block) << 16;
        let hi = lo | 0xFFFF;
        // SAFETY: gathers range slices across ents, recent, and spilled runs.
        let slices = unsafe { collect_range_slices(log, lo, hi)? };
        let total = slices[0].len() + slices[1].len() + slices[2].len();
        if total > (budget as usize) {
            // SAFETY: `out` is writable.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = false;
            }
            return Ok(());
        }
        // SAFETY: `mask` holds `SIFT_OFFMASK_WORDS` words.
        let mask_sl = unsafe { opt_slice_mut(mask, SIFT_OFFMASK_WORDS) };
        // SAFETY: initializes verdict run state.
        let mut run = unsafe { VerdictRunState::new(snap) };
        let mut ok = true;
        for slice in slices {
            // SAFETY: marks deleted offsets.
            let step = mark_deleted_offsets(as_tomb_slice(slice), mask_sl, |e| unsafe {
                run.next(snap, &e.0, memo)
            });
            if let Some(e) = run.err.take() {
                return Err(e);
            }
            match step {
                Ok(true) => {}
                Ok(false) => {
                    ok = false;
                    break;
                }
                Err((off, blk)) => {
                    return Err(tomb_corrupt(
                        rel,
                        &format!("The log names the heap offset {off} of block {blk}."),
                    ));
                }
            }
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = ok;
        }
        Ok(())
    })
}
