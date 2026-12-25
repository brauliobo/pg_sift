//! Direct C-ABI entrypoints for `core/maint/maint.h` and `core/quarantine/quarantine.h`
//! via `pg_rs_call`, eliminating 23 `SIFT_RS_CALL` trampolines from `maint_core_pg.c`
//! and `core_quarantine_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::r3_ajsp_ffi::maint_orch::{
    CSiftMaintInputs, sift_rs_maint_inputs, sift_rs_mops_after_seal, sift_rs_mops_make_room,
    sift_rs_mops_merge_step, sift_rs_mops_of, sift_rs_mops_promote, sift_rs_mops_promote_locked,
    sift_rs_mops_rewrite_ex,
};
use crate::r3_ajsp_ffi::maint_orch_ext::sift_rs_mops_f1_step;
use crate::r3_ajsp_ffi::quar_orch::{
    sift_rs_quar_orch_cost, sift_rs_quar_orch_for_crash, sift_rs_quar_orch_is_quarantined,
    sift_rs_quar_orch_mark, sift_rs_quar_orch_needs_mark, sift_rs_quar_orch_reason,
    sift_rs_quar_orch_should_skip_run, sift_rs_quar_orch_skip,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_ct_ffi::CSiftSegEntry;

#[repr(C, align(8))]
struct ErrCtxScratch([u8; 256]);

/* ---- Maintenance orchestration entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_of(index: *mut c_void) -> *const c_void {
    let mut ops = ptr::null();
    unsafe { pg_rs_call(index, |eb| sift_rs_mops_of(index, &mut ops, eb)) };
    ops
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_inputs(
    index: *mut c_void,
    segs: *const CSiftSegEntry,
    n: c_int,
) -> CSiftMaintInputs {
    let mut mi = unsafe { core::mem::zeroed::<CSiftMaintInputs>() };
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_maint_inputs(index, segs, n, &mut mi, eb)
        })
    };
    mi
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn promote_locked(
    ops: *const c_void,
    index: *mut c_void,
    seal_active: bool,
    propagate: bool,
) -> c_int {
    let mut n = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_mops_promote_locked(ops, index, seal_active, propagate, &mut n, eb)
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_promote(
    ops: *const c_void,
    index: *mut c_void,
    wait: bool,
    limit: c_int,
) -> c_int {
    let mut ctx = ErrCtxScratch([0u8; 256]);
    let mut n = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_mops_promote(ops, index, wait, limit, (&raw mut ctx).cast(), &mut n, eb)
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_make_room(ops: *const c_void, index: *mut c_void) -> bool {
    let mut ctx = ErrCtxScratch([0u8; 256]);
    let mut room = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_mops_make_room(ops, index, (&raw mut ctx).cast(), &mut room, eb)
        })
    };
    room
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_merge_step(
    ops: *const c_void,
    index: *mut c_void,
    wait: bool,
) -> bool {
    let mut ctx = ErrCtxScratch([0u8; 256]);
    let mut merged = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_mops_merge_step(ops, index, wait, (&raw mut ctx).cast(), &mut merged, eb)
        })
    };
    merged
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_after_seal(
    ops: *const c_void,
    index: *mut c_void,
    allow_self_promote: bool,
) {
    let mut ctx = ErrCtxScratch([0u8; 256]);
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_mops_after_seal(
                ops,
                index,
                true,
                allow_self_promote,
                (&raw mut ctx).cast(),
                eb,
            )
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_self_promote(ops: *const c_void, index: *mut c_void) {
    let mut ctx = ErrCtxScratch([0u8; 256]);
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_mops_after_seal(ops, index, false, true, (&raw mut ctx).cast(), eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_rewrite_ex(
    ops: *const c_void,
    index: *mut c_void,
    promoted: *mut c_int,
) -> c_int {
    let mut ctx = ErrCtxScratch([0u8; 256]);
    let mut n = -1;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_mops_rewrite_ex(ops, index, (&raw mut ctx).cast(), promoted, &mut n, eb)
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_rewrite(ops: *const c_void, index: *mut c_void) -> c_int {
    unsafe { sift_mops_rewrite_ex(ops, index, ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mops_f1_step(ops: *const c_void, index: *mut c_void) -> u32 {
    let mut ctx = ErrCtxScratch([0u8; 256]);
    let mut res = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_mops_f1_step(ops, index, (&raw mut ctx).cast(), &mut res, eb)
        })
    };
    res as u32
}

/* ---- Quarantine orchestration entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_needs_mark(index: *mut c_void) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_quar_orch_needs_mark(index, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_quarantined(index: *mut c_void) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_quar_orch_is_quarantined(index, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_quarantine_cost(
    index: *mut c_void,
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
pub unsafe extern "C" fn sift_quarantine_reason(index: *mut c_void) -> *mut c_char {
    let mut out = ptr::null_mut();
    unsafe { pg_rs_call(index, |eb| sift_rs_quar_orch_reason(index, &mut out, eb)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_mark(index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_quar_orch_mark(index, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_for_crash(index: *mut c_void, reason: *const c_char) {
    unsafe { pg_rs_call(index, |eb| sift_rs_quar_orch_for_crash(index, reason, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_stopped(index: *mut c_void, kind: u32) {
    unsafe { pg_rs_call(index, |eb| sift_rs_quar_orch_skip(index, kind, true, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_skips(index: *mut c_void, kind: u32) -> bool {
    if !unsafe { sift_index_quarantined(index) } {
        return false;
    }
    unsafe { sift_quarantine_stopped(index, kind) };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quarantine_run(
    index: *mut c_void,
    kind: u32,
    fn_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> bool {
    let mut skip = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_quar_orch_should_skip_run(index, kind, &mut skip, eb)
        })
    };
    if skip {
        unsafe { sift_quarantine_stopped(index, kind) };
        return false;
    }
    unsafe { fn_cb(arg) };
    true
}
