use crate::plan::maint::orch::{
    CSiftMaintInputs, sift_rs_maint_inputs, sift_rs_mops_after_seal, sift_rs_mops_make_room, sift_rs_mops_merge_step,
    sift_rs_mops_of, sift_rs_mops_promote, sift_rs_mops_promote_locked, sift_rs_mops_rewrite_ex,
};
use crate::plan::quarantine::orch::{
    sift_rs_quar_orch_cost, sift_rs_quar_orch_for_crash, sift_rs_quar_orch_is_quarantined, sift_rs_quar_orch_mark,
    sift_rs_quar_orch_needs_mark, sift_rs_quar_orch_reason, sift_rs_quar_orch_should_skip_run, sift_rs_quar_orch_skip,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMaintOps, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftSegEntry;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::pg_entry;
use sift_pg_base::zero::FromZeros;
/* ---- Maintenance orchestration entrypoints ---- */
pub fn sift_mops_of(index: &HostRel) -> Option<&'static HostMaintOps> {
    let mut ops = None;
    // SAFETY: a server error leaves no state of this frame half done.
    unsafe {
        pg_result(index.as_ptr(), || {
            ops = sift_rs_mops_of(index)?;
            Ok(())
        });
    }
    ops
}
pub unsafe extern "C" fn sift_maint_inputs(
    index: *mut sift_abi::HostRel,
    segs: *const CSiftSegEntry,
    n: c_int,
) -> CSiftMaintInputs {
    // SAFETY: `index` is an open relation and `segs` has `n.max(0)` initialized entries.
    unsafe {
        let mut mi = <CSiftMaintInputs as FromZeros>::new_zeroed();
        pg_result(index, || {
            mi = sift_rs_maint_inputs(&*index, opt_slice(segs, n.max(0) as usize))?;
            Ok(())
        });
        mi
    }
}
pub unsafe extern "C" fn promote_locked(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    seal_active: bool,
    propagate: bool,
) -> c_int {
    let mut n = 0;
    // SAFETY: `ops` and `index` are valid references for this entry call.
    unsafe {
        pg_result(index, || {
            n = sift_rs_mops_promote_locked(&*ops, &*index, seal_active, propagate)?;
            Ok(())
        });
    }
    n
}
#[pg_entry(relation = index)]
pub fn sift_mops_promote(ops: &HostMaintOps, index: &HostRel, wait: bool, limit: c_int) -> Result<c_int, SiftError> {
    sift_rs_mops_promote(ops, index, wait, limit)
}
#[pg_entry(relation = index)]
pub fn sift_mops_make_room(ops: &HostMaintOps, index: &HostRel) -> Result<bool, SiftError> {
    sift_rs_mops_make_room(ops, index)
}
#[pg_entry(relation = index)]
pub fn sift_mops_merge_step(ops: &HostMaintOps, index: &HostRel, wait: bool) -> Result<bool, SiftError> {
    sift_rs_mops_merge_step(ops, index, wait)
}
#[pg_entry(relation = index)]
pub fn sift_mops_after_seal(ops: &HostMaintOps, index: &HostRel, allow_self_promote: bool) -> Result<(), SiftError> {
    sift_rs_mops_after_seal(ops, index, true, allow_self_promote)
}
#[pg_entry(relation = index)]
pub fn sift_mops_self_promote(ops: &HostMaintOps, index: &HostRel) -> Result<(), SiftError> {
    sift_rs_mops_after_seal(ops, index, false, true)
}
/// Rewrites the index; `promoted` gets the rows of a seal that the rewrite made.
pub fn sift_mops_rewrite_ex(ops: &HostMaintOps, index: &HostRel, promoted: &mut c_int) -> c_int {
    let mut n = -1;
    // SAFETY: a server error leaves no state of this frame half done.
    unsafe {
        pg_result(index.as_ptr(), || {
            let (rewritten, sealed) = sift_rs_mops_rewrite_ex(ops, index)?;
            if let Some(val) = sealed {
                *promoted = val;
            }
            n = rewritten;
            Ok(())
        });
    }
    n
}
#[pg_entry(relation = index)]
pub fn sift_mops_rewrite(ops: &HostMaintOps, index: &HostRel) -> Result<c_int, SiftError> {
    sift_rs_mops_rewrite_ex(ops, index).map(|(n, _)| n)
}
/* ---- Quarantine orchestration entrypoints ---- */
pub fn sift_quarantine_needs_mark(index: &HostRel) -> bool {
    let mut out = false;
    // SAFETY: a server error leaves no state of this frame half done.
    unsafe {
        pg_result(index.as_ptr(), || {
            out = sift_rs_quar_orch_needs_mark(index)?;
            Ok(())
        });
    }
    out
}
pub(crate) fn index_quarantined(index: &HostRel) -> bool {
    let mut out = false;
    // SAFETY: a server error leaves no state of this frame half done.
    unsafe {
        pg_result(index.as_ptr(), || {
            out = sift_rs_quar_orch_is_quarantined(index)?;
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_index_quarantined(index: *mut sift_abi::HostRel) -> bool {
    // SAFETY: C passes an open relation.
    index_quarantined(unsafe { &*index })
}
pub unsafe extern "C" fn sift_quarantine_cost(
    index: *mut sift_abi::HostRel,
    index_pages: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
) -> bool {
    let mut out = false;
    // SAFETY: C passes an open relation and five writable slots.
    unsafe {
        pg_result(index, || {
            if let Some(cost) = sift_rs_quar_orch_cost(&*index, index_pages)? {
                (*startup, *total, *selectivity, *correlation, *pages) = cost;
                out = true;
            }
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_quarantine_reason(index: *mut sift_abi::HostRel) -> *mut c_char {
    let mut out = ptr::null_mut();
    // SAFETY: C passes an open relation.
    unsafe {
        pg_result(index, || {
            out = sift_rs_quar_orch_reason(&*index)?;
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_quarantine_stopped(index: *mut sift_abi::HostRel, kind: u32) {
    // SAFETY: C passes an open relation.
    unsafe { pg_result(index, || sift_rs_quar_orch_skip(&*index, kind, true)) };
}
pub unsafe extern "C" fn sift_quarantine_skips(index: *mut sift_abi::HostRel, kind: u32) -> bool {
    unsafe {
        if !sift_index_quarantined(index) {
            return false;
        }
        sift_quarantine_stopped(index, kind);
        true
    }
}
pub unsafe extern "C" fn sift_quarantine_run(
    index: *mut sift_abi::HostRel,
    kind: u32,
    fn_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> bool {
    // SAFETY: C passes an open relation and a callback with its argument.
    unsafe {
        let mut skip = false;
        pg_result(index, || {
            skip = sift_rs_quar_orch_should_skip_run(&*index, kind)?;
            Ok(())
        });
        if skip {
            sift_quarantine_stopped(index, kind);
            return false;
        }
        fn_cb(arg);
        true
    }
}
pub fn sift_quarantine_mark(index: &HostRel) {
    // SAFETY: a server error leaves no state of this frame half done.
    unsafe { pg_result(index.as_ptr(), || sift_rs_quar_orch_mark(index)) };
}
pub fn sift_quarantine_for_crash(index: &HostRel, reason: &CStr) {
    // SAFETY: a server error leaves no state of this frame half done.
    unsafe { pg_result(index.as_ptr(), || sift_rs_quar_orch_for_crash(index, reason)) };
}
