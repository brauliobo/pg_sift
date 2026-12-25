//! Direct C-ABI entrypoints replacing trampolines in former
//! `f2_tier_pg_bridge.c` and `f2_tier_pg_remote.c`.

use core::ffi::{c_char, c_int, c_long, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_storage::tier::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2_storage::tier_obj::SiftTierPartRefC;
use crate::r3_f2_pc_ffi::tier_curl_policy_ffi::{
    CSiftCurl, CSiftCurlReq, sift_curl_c_free_err, sift_curl_c_rethrow, sift_curl_c_wait_nap,
    sift_rs_curl_multi_cancel, sift_rs_curl_multi_pop, sift_rs_curl_multi_step,
    sift_rs_curl_multi_submit, sift_rs_curl_perform_batch, sift_rs_curl_perform_once,
};
use crate::r3_f2_pc_ffi::tier_io::{CTierBackend, CTierListing, CTierOpen, sift_rs_tier_open};
use crate::r3_f2_pc_ffi::tier_prefetch::{
    CTierVia, RustTierPrefetch, sift_rs_tier_pf_read, sift_rs_tier_pf_table_step,
};
use crate::r3_f2_pc_ffi::tier_remote::{sift_rs_tier_remote_open, sift_rs_tier_remote_read};
use crate::r3_f2_pc_ffi::tier_remote_batch::sift_rs_tier_remote_read_ranges;
use crate::r3_f2_pc_ffi::tier_sweep::{
    CTierSweepGate, CTierSweepTally, sift_rs_tier_mark_exists, sift_rs_tier_sweep_key,
};
use crate::r3_f2_pc_ffi::tier_upload::{
    CTierRemote, sift_rs_tier_check_object, sift_rs_tier_upload_opts,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};
use sift_abi::ffi::CByteRange;

unsafe extern "C" {
    fn sift_tier_phase_visit(which: c_int);
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_open(
    o: *const CTierOpen,
    err: *mut SiftTierErrC,
) -> *mut CTierBackend {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |be, eb| {
            sift_rs_tier_open(o, err, be, eb)
        })
    }
}

#[repr(C)]
struct CTierOpsClosePrefix {
    _head: [*const c_void; 5],
    close: unsafe extern "C" fn(*mut CTierBackend),
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_close`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_close(be: *mut CTierBackend) {
    if !be.is_null() {
        // SAFETY: `be->ops->close` is slot 5 of `SiftTierBackendOps`.
        unsafe {
            let close_fn = (*(*be).ops.cast::<CTierOpsClosePrefix>()).close;
            close_fn(be);
        }
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_pf_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_pf_read(
    pf: *mut RustTierPrefetch,
    off: u64,
    len: u64,
    dst: *mut c_void,
    handled: *mut bool,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_pf_read(pf, off, len, dst, handled, err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_pf_table_step`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_pf_table_step(
    rel: *mut c_void,
    pin: *mut c_void,
    g: u32,
    owner_cx: *mut c_void,
    pf_slot: *mut *mut RustTierPrefetch,
    next_g: *mut u32,
    cb_armed: *mut bool,
    wanted: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
    wanted_arg: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_tier_pf_table_step(
                rel, pin, g, owner_cx, pf_slot, next_g, cb_armed, wanted, wanted_arg, eb,
            )
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_upload_opts`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_upload_opts(
    be: *mut CTierBackend,
    key: *const c_char,
    part: *const c_void,
    policy_id: u32,
    now: i64,
    v2: bool,
    rref: *mut SiftTierPartRefC,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_upload_opts(be, key, part, policy_id, now, v2, rref, err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_check_object`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_check_object(
    be: *mut CTierBackend,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_check_object(be, key, rref, err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_remote_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_remote_open(
    via: *const CTierVia,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    out: *mut *mut CTierRemote,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_remote_open(via, key, rref, out, err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_remote_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_remote_read(
    via: *const CTierVia,
    r: *mut CTierRemote,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_remote_read(via, r, off, len, dst, err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_remote_read_ranges`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_remote_read_ranges(
    via: *const CTierVia,
    r: *mut CTierRemote,
    reqs: *const CByteRange,
    nreqs: c_int,
    dst: *mut c_char,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: records phase visit and calls `sift_rs_tier_remote_read_ranges`.
    unsafe {
        sift_tier_phase_visit(6);
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_remote_read_ranges(via, r, reqs, nreqs, dst, err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_mark_exists`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_mark_exists(
    be: *mut CTierBackend,
    scope: u64,
    key: *const c_char,
    probe: *mut CTierListing,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: records phase visit and calls `sift_rs_tier_mark_exists`.
    unsafe {
        sift_tier_phase_visit(7);
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_mark_exists(be, scope, key, probe, err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_sweep_key`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_sweep_key(
    be: *mut CTierBackend,
    scope: u64,
    key: *const c_char,
    refs: *const SiftTierPartRefC,
    n: c_int,
    gate: *const CTierSweepGate,
    tally: *mut CTierSweepTally,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_tier_sweep_key(be, scope, key, refs, n, gate, tally, err, rc, eb)
        })
    }
}

const CURL_RETRY_ATTEMPTS: c_int = 4;

/// # Safety
/// Caller upholds `sift_curl_multi_submit` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_multi_submit(
    c: *mut c_void,
    owner: *mut c_void,
    r: *mut c_void,
    ud: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_curl_multi_submit(c.cast(), owner, r.cast(), ud, out.cast(), err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds `sift_curl_multi_step` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_multi_step(
    c: *mut c_void,
    owner: *mut c_void,
    wait_ms: c_int,
    owner_inflight: *mut c_int,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_curl_multi_step(c.cast(), owner, wait_ms, owner_inflight, err, rc, eb)
        })
    }
}

/// # Safety
/// Caller upholds `sift_curl_multi_pop` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_multi_pop(
    c: *mut c_void,
    owner: *mut c_void,
    req_out: *mut *mut c_void,
    ud_out: *mut *mut c_void,
    status_out: *mut c_int,
    err: *mut SiftTierErrC,
) -> bool {
    let mut held: *mut c_void = ptr::null_mut();
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    let found = unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |f_out, eb| {
            sift_rs_curl_multi_pop(
                c.cast(),
                owner,
                req_out.cast(),
                ud_out,
                status_out,
                &mut held,
                f_out,
                err,
                eb,
            )
        })
    };
    if !held.is_null() {
        // SAFETY: zero live `Drop` locals; rethrows PG `ErrorData`.
        unsafe { sift_curl_c_rethrow(held) };
    }
    found
}

/// # Safety
/// Caller upholds `sift_curl_multi_cancel` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_multi_cancel(c: *mut c_void, target: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_curl_multi_cancel(c.cast(), target.cast(), eb)
        });
    }
}

pub(crate) unsafe fn curl_perform_batch_status(
    c: *mut CSiftCurl,
    requests: *mut CSiftCurlReq,
    n: c_int,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut held: *mut c_void = ptr::null_mut();
    // SAFETY: runs batch transfer in Rust without PG longjmp.
    let st =
        unsafe { sift_rs_curl_perform_batch(c, requests, n, tier_err, &mut held, rc_out, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !held.is_null() {
        // SAFETY: frees `ErrorData` on non-longjmp path.
        unsafe { sift_curl_c_free_err(held) };
        return SiftStatus::ErrInvalidParam;
    }
    // SAFETY: checks PG interrupts under `SIFT_HOST_TRY`.
    unsafe { crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try(err) }
}

pub(crate) unsafe fn curl_perform_status(
    c: *mut CSiftCurl,
    r: *mut CSiftCurlReq,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut attempt: c_int = 1;
    loop {
        let mut again = false;
        let mut aborted = false;
        let mut retry_after_s: c_long = 0;
        let mut held: *mut c_void = ptr::null_mut();
        let mut tier_rc = SIFT_TIER_OK;
        // SAFETY: runs single transfer attempt in Rust.
        let st = unsafe {
            sift_rs_curl_perform_once(
                c,
                r,
                tier_err,
                &mut again,
                &mut retry_after_s,
                &mut aborted,
                &mut held,
                &mut tier_rc,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if !held.is_null() {
            // SAFETY: frees `ErrorData` on non-longjmp path.
            unsafe { sift_curl_c_free_err(held) };
            return SiftStatus::ErrInvalidParam;
        }
        if aborted {
            // SAFETY: checks PG interrupts under `SIFT_HOST_TRY`.
            let ist =
                unsafe { crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try(err) };
            if ist != SiftStatus::Ok {
                return ist;
            }
        }
        let cleanup = unsafe { (*r).cleanup };
        if !again || attempt == CURL_RETRY_ATTEMPTS || cleanup {
            unsafe { rc_out.write(tier_rc) };
            return SiftStatus::Ok;
        }
        let ms = c_long::try_from(sift_f2_tier::fc_shm::curl_backoff_ms(
            attempt,
            retry_after_s,
        ))
        .unwrap_or(0);
        unsafe { sift_curl_c_wait_nap(ms) };
        attempt += 1;
    }
}

/// # Safety
/// Caller upholds `sift_curl_perform_batch` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_perform_batch(
    c: *mut CSiftCurl,
    requests: *mut CSiftCurlReq,
    n: c_int,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut held: *mut c_void = ptr::null_mut();
    let rc = unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |st_out, eb| {
            sift_rs_curl_perform_batch(c, requests, n, err, &mut held, st_out, eb)
        })
    };
    if !held.is_null() {
        unsafe { sift_curl_c_rethrow(held) };
    }
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try(eb)
        });
    }
    rc
}

/// # Safety
/// Caller upholds `sift_curl_perform` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_perform(
    c: *mut CSiftCurl,
    r: *mut CSiftCurlReq,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut attempt: c_int = 1;
    loop {
        let mut again = false;
        let mut aborted = false;
        let mut retry_after_s: c_long = 0;
        let mut held: *mut c_void = ptr::null_mut();
        let rc = unsafe {
            pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |st_out, eb| {
                sift_rs_curl_perform_once(
                    c,
                    r,
                    err,
                    &mut again,
                    &mut retry_after_s,
                    &mut aborted,
                    &mut held,
                    st_out,
                    eb,
                )
            })
        };
        if !held.is_null() {
            unsafe { sift_curl_c_rethrow(held) };
        }
        if aborted {
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try(eb)
                });
            }
        }
        let cleanup = unsafe { (*r).cleanup };
        if !again || attempt == CURL_RETRY_ATTEMPTS || cleanup {
            return rc;
        }
        let ms = c_long::try_from(sift_f2_tier::fc_shm::curl_backoff_ms(
            attempt,
            retry_after_s,
        ))
        .unwrap_or(0);
        unsafe { sift_curl_c_wait_nap(ms) };
        attempt += 1;
    }
}
