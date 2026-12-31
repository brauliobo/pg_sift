use crate::plan::maint::orch::{
    CSiftMaintInputs, sift_rs_maint_inputs, sift_rs_mops_after_seal, sift_rs_mops_make_room, sift_rs_mops_merge_step,
    sift_rs_mops_of, sift_rs_mops_promote, sift_rs_mops_promote_locked, sift_rs_mops_rewrite_ex,
};
use crate::plan::maint::scheduler::sift_rs_mops_f1_step;
use crate::plan::quarantine::orch::{
    sift_rs_quar_orch_cost, sift_rs_quar_orch_for_crash, sift_rs_quar_orch_is_quarantined, sift_rs_quar_orch_mark,
    sift_rs_quar_orch_needs_mark, sift_rs_quar_orch_reason, sift_rs_quar_orch_should_skip_run, sift_rs_quar_orch_skip,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::abi::engine::CSiftSegEntry;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
/* ---- Maintenance orchestration entrypoints ---- */
pub unsafe fn sift_mops_of(index: *mut sift_abi::HostRel) -> *const core::ffi::c_void {
    let mut ops: Option<&'static sift_abi::HostMaintOps> = None;
    // SAFETY: `index` is an open relation for the duration of this entry call.
    unsafe {
        pg_result(index, || {
            ops = sift_rs_mops_of(&*index)?;
            Ok(())
        });
    }
    ops.map_or(ptr::null(), |p| core::ptr::from_ref(p).cast())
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
pub unsafe extern "C" fn sift_mops_promote(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
    limit: c_int,
) -> c_int {
    let mut n = 0;
    // SAFETY: `ops` and `index` are valid references for this entry call.
    unsafe {
        pg_result(index, || {
            n = sift_rs_mops_promote(&*ops, &*index, wait, limit)?;
            Ok(())
        });
    }
    n
}
pub unsafe extern "C" fn sift_mops_make_room(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
) -> bool {
    let mut room = false;
    // SAFETY: `ops` and `index` are valid references for this entry call.
    unsafe {
        pg_result(index, || {
            room = sift_rs_mops_make_room(&*ops, &*index)?;
            Ok(())
        });
    }
    room
}
pub unsafe extern "C" fn sift_mops_merge_step(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
) -> bool {
    let mut merged = false;
    // SAFETY: `ops` and `index` are valid references for this entry call.
    unsafe {
        pg_result(index, || {
            merged = sift_rs_mops_merge_step(&*ops, &*index, wait)?;
            Ok(())
        });
    }
    merged
}
pub unsafe extern "C" fn sift_mops_after_seal(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    allow_self_promote: bool,
) {
    // SAFETY: `ops` and `index` are valid references for this entry call.
    unsafe { pg_result(index, || sift_rs_mops_after_seal(&*ops, &*index, true, allow_self_promote)) };
}
pub unsafe extern "C" fn sift_mops_self_promote(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel) {
    // SAFETY: `ops` and `index` are valid references for this entry call.
    unsafe { pg_result(index, || sift_rs_mops_after_seal(&*ops, &*index, false, true)) };
}
pub unsafe fn sift_mops_rewrite_ex(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    promoted: *mut c_int,
) -> c_int {
    let mut n = -1;
    // SAFETY: `ops`, `index`, and optional `promoted` are valid for this entry call.
    unsafe {
        pg_result(index, || {
            let (rewritten, sealed) = sift_rs_mops_rewrite_ex(&*ops, &*index)?;
            if let (Some(po), Some(val)) = (promoted.as_mut(), sealed) {
                *po = val;
            }
            n = rewritten;
            Ok(())
        });
    }
    n
}
pub unsafe extern "C" fn sift_mops_rewrite(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel) -> c_int {
    // SAFETY: `ops` and `index` are valid references for this entry call.
    unsafe { sift_mops_rewrite_ex(ops, index, ptr::null_mut()) }
}
pub unsafe fn sift_mops_f1_step(ops: *const sift_abi::HostMaintOps, index: *mut sift_abi::HostRel) -> u32 {
    let mut res = 0;
    // SAFETY: `ops` and `index` are valid references for this entry call.
    unsafe {
        pg_result(index, || {
            res = sift_rs_mops_f1_step(&*ops, &*index)?;
            Ok(())
        });
    }
    res as u32
}
/* ---- Quarantine orchestration entrypoints ---- */
pub unsafe fn sift_quarantine_needs_mark(index: *mut sift_abi::HostRel) -> bool {
    let mut out = false;
    unsafe { pg_result(index, || sift_rs_quar_orch_needs_mark(index, &mut out)) };
    out
}
pub unsafe extern "C" fn sift_index_quarantined(index: *mut sift_abi::HostRel) -> bool {
    let mut out = false;
    unsafe { sift_pg_base::pg::frame::pg_result(index, || sift_rs_quar_orch_is_quarantined(index, &mut out)) };
    out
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
    unsafe {
        pg_result(index, || {
            out = sift_rs_quar_orch_cost(index, index_pages, startup, total, selectivity, correlation, pages)?;
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_quarantine_reason(index: *mut sift_abi::HostRel) -> *mut c_char {
    let mut out = ptr::null_mut();
    unsafe { pg_result(index, || sift_rs_quar_orch_reason(index, &mut out)) };
    out
}
pub unsafe extern "C" fn sift_quarantine_stopped(index: *mut sift_abi::HostRel, kind: u32) {
    unsafe { pg_result(index, || sift_rs_quar_orch_skip(index, kind, true)) };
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
    unsafe {
        let mut skip = false;
        pg_result(index, || sift_rs_quar_orch_should_skip_run(index, kind, &mut skip));
        if skip {
            sift_quarantine_stopped(index, kind);
            return false;
        }
        fn_cb(arg);
        true
    }
}
pub unsafe fn sift_quarantine_mark(index: *mut sift_abi::HostRel) {
    unsafe { pg_result(index, || sift_rs_quar_orch_mark(index)) };
}
pub unsafe fn sift_quarantine_for_crash(index: *mut sift_abi::HostRel, reason: *const c_char) {
    unsafe { pg_result(index, || sift_rs_quar_orch_for_crash(index, reason)) };
}
