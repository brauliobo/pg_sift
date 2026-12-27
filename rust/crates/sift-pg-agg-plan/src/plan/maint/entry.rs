//! Direct C-ABI entrypoints for `core/maint/maint.h` and `core/quarantine/ffi.h`
//! via `pg_rs_call`, eliminating 23 `SIFT_RS_CALL` trampolines from `maint_core_pg.c`
//! and `core_quarantine_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;

use crate::plan::maint::orch::{
    CSiftMaintInputs, sift_rs_maint_inputs, sift_rs_mops_after_seal, sift_rs_mops_make_room,
    sift_rs_mops_merge_step, sift_rs_mops_of, sift_rs_mops_promote, sift_rs_mops_promote_locked,
    sift_rs_mops_rewrite_ex,
};
use crate::plan::maint::scheduler::sift_rs_mops_f1_step;
use crate::plan::quarantine::orch::{
    sift_rs_quar_orch_cost, sift_rs_quar_orch_for_crash, sift_rs_quar_orch_is_quarantined,
    sift_rs_quar_orch_mark, sift_rs_quar_orch_needs_mark, sift_rs_quar_orch_reason,
    sift_rs_quar_orch_should_skip_run, sift_rs_quar_orch_skip,
};
use sift_pg_base::abi::engine::CSiftSegEntry;
use sift_pg_base::pg::frame::pg_rs_call;

#[repr(C, align(8))]
struct MaintenanceErrorContext([u8; 256]);

/* ---- Maintenance orchestration entrypoints ---- */

pub unsafe extern "C" fn sift_mops_of(index: *mut sift_abi::HostRel) -> *const c_void {
    let mut ops = ptr::null();
    unsafe { pg_result(index, || sift_rs_mops_of(index, &mut ops)) };
    ops
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_inputs(
    index: *mut sift_abi::HostRel,
    segs: *const CSiftSegEntry,
    n: c_int,
) -> CSiftMaintInputs {
    let mut mi = unsafe { core::mem::zeroed::<CSiftMaintInputs>() };
    unsafe { pg_result(index, || sift_rs_maint_inputs(index, segs, n, &mut mi)) };
    mi
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn promote_locked(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    seal_active: bool,
    propagate: bool,
) -> c_int {
    let mut n = 0;
    unsafe {
        pg_result(index, || {
            sift_rs_mops_promote_locked(ops, index, seal_active, propagate, &mut n)
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_promote(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
    limit: c_int,
) -> c_int {
    let mut ctx = MaintenanceErrorContext([0u8; 256]);
    let mut n = 0;
    unsafe {
        pg_result(index, || {
            sift_rs_mops_promote(ops, index, wait, limit, (&raw mut ctx).cast(), &mut n)
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_make_room(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
) -> bool {
    let mut ctx = MaintenanceErrorContext([0u8; 256]);
    let mut room = false;
    unsafe {
        pg_result(index, || {
            sift_rs_mops_make_room(ops, index, (&raw mut ctx).cast(), &mut room)
        })
    };
    room
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_merge_step(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    wait: bool,
) -> bool {
    let mut ctx = MaintenanceErrorContext([0u8; 256]);
    let mut merged = false;
    unsafe {
        pg_result(index, || {
            sift_rs_mops_merge_step(ops, index, wait, (&raw mut ctx).cast(), &mut merged)
        })
    };
    merged
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_after_seal(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    allow_self_promote: bool,
) {
    let mut ctx = MaintenanceErrorContext([0u8; 256]);
    unsafe {
        pg_result(index, || {
            sift_rs_mops_after_seal(ops, index, true, allow_self_promote, (&raw mut ctx).cast())
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_self_promote(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
) {
    let mut ctx = MaintenanceErrorContext([0u8; 256]);
    unsafe {
        pg_result(index, || {
            sift_rs_mops_after_seal(ops, index, false, true, (&raw mut ctx).cast())
        })
    };
}

pub unsafe extern "C" fn sift_mops_rewrite_ex(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
    promoted: *mut c_int,
) -> c_int {
    let mut ctx = MaintenanceErrorContext([0u8; 256]);
    let mut n = -1;
    unsafe {
        pg_result(index, || {
            sift_rs_mops_rewrite_ex(ops, index, (&raw mut ctx).cast(), promoted, &mut n)
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_rewrite(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
) -> c_int {
    unsafe { sift_mops_rewrite_ex(ops, index, ptr::null_mut()) }
}

pub unsafe fn sift_mops_f1_step(
    ops: *const sift_abi::HostMaintOps,
    index: *mut sift_abi::HostRel,
) -> u32 {
    let mut ctx = MaintenanceErrorContext([0u8; 256]);
    let mut res = 0;
    unsafe {
        pg_result(index, || {
            sift_rs_mops_f1_step(ops, index, (&raw mut ctx).cast(), &mut res)
        })
    };
    res as u32
}

/* ---- Quarantine orchestration entrypoints ---- */

pub unsafe fn sift_quarantine_needs_mark(index: *mut sift_abi::HostRel) -> bool {
    let mut out = false;
    unsafe { pg_result(index, || sift_rs_quar_orch_needs_mark(index, &mut out)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_quarantined(index: *mut sift_abi::HostRel) -> bool {
    let mut out = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            sift_rs_quar_orch_is_quarantined(index, &mut out)
        })
    };
    out
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
        pg_rs_call(index, |eb| {
            sift_rs_quar_orch_cost(
                index,
                index_pages,
                startup,
                total,
                selectivity,
                correlation,
                pages,
                &mut out,
                eb,
            )
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_reason(index: *mut sift_abi::HostRel) -> *mut c_char {
    let mut out = ptr::null_mut();
    unsafe { pg_result(index, || sift_rs_quar_orch_reason(index, &mut out)) };
    out
}

pub unsafe fn sift_quarantine_mark(index: *mut sift_abi::HostRel) {
    unsafe { pg_result(index, || sift_rs_quar_orch_mark(index)) };
}

pub unsafe fn sift_quarantine_for_crash(index: *mut sift_abi::HostRel, reason: *const c_char) {
    unsafe { pg_result(index, || sift_rs_quar_orch_for_crash(index, reason)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_stopped(index: *mut sift_abi::HostRel, kind: u32) {
    unsafe { pg_result(index, || sift_rs_quar_orch_skip(index, kind, true)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_skips(index: *mut sift_abi::HostRel, kind: u32) -> bool {
    if !unsafe { sift_index_quarantined(index) } {
        return false;
    }
    unsafe { sift_quarantine_stopped(index, kind) };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_run(
    index: *mut sift_abi::HostRel,
    kind: u32,
    fn_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> bool {
    let mut skip = false;
    unsafe {
        pg_result(index, || {
            sift_rs_quar_orch_should_skip_run(index, kind, &mut skip)
        })
    };
    if skip {
        unsafe { sift_quarantine_stopped(index, kind) };
        return false;
    }
    unsafe { fn_cb(arg) };
    true
}
