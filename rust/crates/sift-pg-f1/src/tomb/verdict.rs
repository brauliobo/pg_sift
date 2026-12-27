//! Live C-ABI cutover for tombstone visibility verdicts and deleted-block/offset scans.

use crate::tomb::tomb::CSiftTomb;
use core::ffi::c_int;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::INVALID_XID;
use sift_abi::xid::xid_is_normal;

use sift_abi::HostRel;
use sift_host::SiftError;
use sift_maint::tomb::SIFT_TOMB_MEMO;
use sift_maint::tomb::SNAPSHOT_ANY;
use sift_maint::tomb::SNAPSHOT_DIRTY;
use sift_maint::tomb::SNAPSHOT_MVCC;
use sift_maint::tomb::SNAPSHOT_NON_VACUUMABLE;
use sift_maint::tomb::SNAPSHOT_SELF;
use sift_maint::tomb::VERDICT_DELETES;
use sift_maint::tomb::VERDICT_KEEPS;
use sift_maint::tomb::XID_ABORTED;
use sift_maint::tomb::XID_COMMITTED;
use sift_maint::tomb::XID_OPEN;
use sift_maint::tomb::XID_UNKNOWN;
use sift_maint::tomb::classify_mvcc_verdict;
use sift_maint::tomb::has_deleted_in;
use sift_maint::tomb::mark_deleted_blocks;
use sift_maint::tomb::mark_deleted_offsets;
use sift_maint::tomb_alg::tomb_range_span;

use crate::common::invariant_err;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::tomb::runtime::{
    CSiftTombLog, CSiftTombMemo, sift_f1lt_clog_committed_try, sift_f1lt_has_top_xid,
    sift_f1lt_ring_slot, sift_f1lt_snap_info, sift_f1lt_snap_set_xmax, sift_f1lt_vis_removable_try,
    sift_f1lt_xid_did_commit_try, sift_f1lt_xid_in_mvcc_snap, sift_f1lt_xid_in_progress_try,
    sift_f1lt_xid_is_current, spilled_range_inner, tomb_corrupt,
};
use crate::tomb::tomb::as_tomb_slice;

unsafe fn eval_tomb_verdict(
    snap: *const sift_abi::HostSnap,
    e: &CSiftTomb,
) -> Result<c_int, SiftError> {
    let (mut snap_ty, mut curcid) = (0, 0u32);
    // SAFETY: reads snapshot type and curcid.
    unsafe { sift_f1lt_snap_info(snap, &mut snap_ty, &mut curcid) };
    let is_cur = sift_f1lt_xid_is_current(e.xid);
    if is_cur {
        return Ok(classify_mvcc_verdict(
            true, e.cid, curcid, false, false, false,
        ));
    }
    if sift_f1lt_xid_in_mvcc_snap(e.xid, snap) {
        return Ok(VERDICT_KEEPS);
    }
    let (mut known, mut committed) = (false, false);
    sift_f1lt_clog_committed_try(e.xid, &mut known, &mut committed)?;
    Ok(classify_mvcc_verdict(
        false, e.cid, curcid, false, committed, known,
    ))
}

fn xid_did_commit(xid: u32) -> Result<bool, SiftError> {
    // SAFETY: checks `TransactionIdDidCommit`.
    sift_pg_base::guard::result_out(false, |output| unsafe {
        sift_f1lt_xid_did_commit_try(xid, output)
    })
}

unsafe fn eval_tomb_deletes(
    snap: *mut sift_abi::HostSnap,
    e: &CSiftTomb,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (mut snap_ty, mut curcid) = (0, 0u32);
        sift_f1lt_snap_info(snap, &mut snap_ty, &mut curcid);
        let is_cur = sift_f1lt_xid_is_current(e.xid);
        match snap_ty {
            SNAPSHOT_ANY => Ok(false),
            SNAPSHOT_MVCC => {
                if is_cur {
                    return Ok(e.cid < curcid);
                }
                if sift_f1lt_xid_in_mvcc_snap(e.xid, snap) {
                    return Ok(false);
                }
                xid_did_commit(e.xid)
            }
            SNAPSHOT_SELF => {
                if is_cur {
                    Ok(true)
                } else {
                    xid_did_commit(e.xid)
                }
            }
            SNAPSHOT_DIRTY => {
                if is_cur || xid_did_commit(e.xid)? {
                    return Ok(true);
                }
                let in_prog = sift_pg_base::guard::result_out(false, |output| {
                    sift_f1lt_xid_in_progress_try(e.xid, output)
                })?;
                if in_prog {
                    sift_f1lt_snap_set_xmax(snap, e.xid);
                }
                Ok(false)
            }
            SNAPSHOT_NON_VACUUMABLE => {
                if !xid_did_commit(e.xid)? {
                    return Ok(false);
                }
                if !xid_is_normal(e.xid) {
                    return Ok(true);
                }
                sift_pg_base::guard::result_out(false, |output| {
                    sift_f1lt_vis_removable_try(snap, e.xid, output)
                })
            }
            other => Err(invariant_err(format!("unsupported snapshot type {other}"))),
        }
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
    unsafe fn new(snap: *const sift_abi::HostSnap) -> Self {
        let (mut snap_ty, mut _curcid) = (0, 0u32);
        // SAFETY: reads snapshot type.
        unsafe { sift_f1lt_snap_info(snap, &mut snap_ty, &mut _curcid) };
        let own = sift_f1lt_has_top_xid();
        Self {
            own,
            xid: INVALID_XID,
            verdict: VERDICT_KEEPS,
            snap_ty,
            err: None,
        }
    }

    unsafe fn next(
        &mut self,
        snap: *mut sift_abi::HostSnap,
        e: &CSiftTomb,
        memo: *mut CSiftTombMemo,
    ) -> c_int {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            if self.err.is_some() {
                return VERDICT_KEEPS;
            }
            if e.xid == self.xid && self.xid != INVALID_XID {
                return self.verdict;
            }
            if self.snap_ty != SNAPSHOT_MVCC {
                return match eval_tomb_deletes(snap, e) {
                    Ok(true) => VERDICT_DELETES,
                    Ok(false) => VERDICT_KEEPS,
                    Err(err) => {
                        self.err = Some(err);
                        VERDICT_KEEPS
                    }
                };
            }
            if memo.is_null() || (self.own && sift_f1lt_xid_is_current(e.xid)) {
                return match eval_tomb_verdict(snap, e) {
                    Ok(v) => v,
                    Err(err) => {
                        self.err = Some(err);
                        VERDICT_KEEPS
                    }
                };
            }
            let m = &mut *memo;
            for i in 0..SIFT_TOMB_MEMO {
                if m.xid[i] == e.xid {
                    self.xid = e.xid;
                    self.verdict = c_int::from(m.verdict[i]);
                    return self.verdict;
                }
            }
            let r = match eval_tomb_verdict(snap, e) {
                Ok(v) => v,
                Err(err) => {
                    self.err = Some(err);
                    return VERDICT_KEEPS;
                }
            };
            let slot = (sift_f1lt_ring_slot(&mut m.ring) as usize) % SIFT_TOMB_MEMO;
            m.xid[slot] = e.xid;
            m.verdict[slot] = r as u8;
            self.xid = e.xid;
            self.verdict = r;
            r
        }
    }
}

/// # Safety
/// `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_xid_state(xid: u32, out: *mut c_int) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut res = XID_ABORTED;
        for p in 0..2 {
            let (mut known, mut committed) = (false, false);
            sift_f1lt_clog_committed_try(xid, &mut known, &mut committed)?;
            if committed {
                res = XID_COMMITTED;
                break;
            }
            if !known {
                res = XID_UNKNOWN;
                break;
            }
            if p == 0 {
                let in_prog = sift_pg_base::guard::result_out(false, |output| {
                    sift_f1lt_xid_in_progress_try(xid, output)
                })?;
                if in_prog {
                    res = XID_OPEN;
                    break;
                }
            }
        }
        if let Some(o) = out.as_mut() {
            *o = res;
        }
        Ok(())
    }
}

/// # Safety
/// `snap`, `e`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_verdict(
    snap: *const sift_abi::HostSnap,
    e: *const CSiftTomb,
    out: *mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ent = e.as_ref().ok_or_else(|| invariant_err("null tomb"))?;
        let v = eval_tomb_verdict(snap, ent)?;
        if let Some(o) = out.as_mut() {
            *o = v;
        }
        Ok(())
    }
}

/// # Safety
/// `snap`, `e`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_deletes(
    snap: *mut sift_abi::HostSnap,
    e: *const CSiftTomb,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ent = e.as_ref().ok_or_else(|| invariant_err("null tomb"))?;
        let del = eval_tomb_deletes(snap, ent)?;
        if let Some(o) = out.as_mut() {
            *o = del;
        }
        Ok(())
    }
}

fn collect_range_slices(
    log: &mut CSiftTombLog,
    lo: u64,
    hi: u64,
) -> Result<[&[CSiftTomb]; 3], SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sp, ns) = spilled_range_inner(log, lo, hi)?;
        let (m_all, r_all, s_sl) = (
            opt_slice(log.ents, log.nents as usize),
            opt_slice(log.recent, log.nrecent as usize),
            opt_slice(sp, ns as usize),
        );
        let (mf, mc) = tomb_range_span(as_tomb_slice(m_all), lo, hi);
        let (rf, rc) = tomb_range_span(as_tomb_slice(r_all), lo, hi);
        Ok([&m_all[mf..mf + mc], &r_all[rf..rf + rc], s_sl])
    }
}

/// # Safety
/// `t`, `snap`, `out` must be valid; `mask` and `memo` may be null.
pub(crate) unsafe fn sift_rs_f1_tomb_deleted_blocks(
    t: *const CSiftTombLog,
    snap: *mut sift_abi::HostSnap,
    first: u32,
    nblocks: u32,
    mask: *mut u64,
    memo: *mut CSiftTombMemo,
    out: *mut bool,
) -> Result<(), SiftError> {
    {
        // SAFETY: `t` is valid.
        let log = unsafe { t.cast_mut().as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let lo = u64::from(first) << 16;
        let hi = (u64::from(first) + u64::from(nblocks))
            .saturating_mul(65536)
            .saturating_sub(1);
        let slices = collect_range_slices(log, lo, hi)?;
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
    }
}

/// # Safety
/// `t`, `snap`, `pages`, `out` must be valid; `memo` may be null.
pub(crate) unsafe fn sift_rs_f1_tomb_deleted_in(
    t: *const CSiftTombLog,
    snap: *mut sift_abi::HostSnap,
    first: u32,
    nblocks: u32,
    pages: *const u64,
    memo: *mut CSiftTombMemo,
    out: *mut bool,
) -> Result<(), SiftError> {
    {
        // SAFETY: `t` is valid.
        let log = unsafe { t.cast_mut().as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let lo = u64::from(first) << 16;
        let hi = (u64::from(first) + u64::from(nblocks))
            .saturating_mul(65536)
            .saturating_sub(1);
        let slices = collect_range_slices(log, lo, hi)?;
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
    }
}

/// # Safety
/// `rel`, `t`, `snap`, `mask`, `out` must be valid; `memo` may be null.
pub(crate) unsafe fn sift_rs_f1_tomb_deleted_offsets(
    rel: *mut HostRel,
    t: *const CSiftTombLog,
    snap: *mut sift_abi::HostSnap,
    block: u32,
    budget: u32,
    mask: *mut u64,
    memo: *mut CSiftTombMemo,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let log = t
                .cast_mut()
                .as_mut()
                .ok_or_else(|| invariant_err("null tomb log"))?;
            let lo = u64::from(block) << 16;
            let hi = lo | 0xFFFF;
            let slices = collect_range_slices(log, lo, hi)?;
            let total = slices[0].len() + slices[1].len() + slices[2].len();
            if total > (budget as usize) {
                if let Some(o) = out.as_mut() {
                    *o = false;
                }
                return Ok(());
            }
            let mask_sl = opt_slice_mut(mask, SIFT_OFFMASK_WORDS);
            let mut run = VerdictRunState::new(snap);
            let mut ok = true;
            for slice in slices {
                let step = mark_deleted_offsets(as_tomb_slice(slice), mask_sl, |e| {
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
            if let Some(o) = out.as_mut() {
                *o = ok;
            }
            Ok(())
        }
    }
}
