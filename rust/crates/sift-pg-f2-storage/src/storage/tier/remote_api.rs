use crate::f2::storage::abi::sift_tier_phase_visit;
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::curl_policy::{
    CSiftCurl, CSiftCurlReq, sift_curl_c_free_err, sift_curl_c_rethrow, sift_curl_c_wait_nap,
    sift_rs_curl_multi_cancel, sift_rs_curl_multi_pop, sift_rs_curl_multi_step,
    sift_rs_curl_multi_submit, sift_rs_curl_perform_batch, sift_rs_curl_perform_once,
};
use crate::f2::storage::tier::io::{CTierBackend, CTierListing};
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::f2::storage::tier::prefetch::{
    CTierVia, RustTierPrefetch, sift_rs_tier_pf_read, sift_rs_tier_pf_table_step,
};
use crate::f2::storage::tier::remote::{sift_rs_tier_remote_open, sift_rs_tier_remote_read};
use crate::f2::storage::tier::remote_batch::sift_rs_tier_remote_read_ranges;
use crate::f2::storage::tier::sweep::{
    CTierSweepGate, CTierSweepTally, sift_rs_tier_mark_exists, sift_rs_tier_sweep_key,
};
use crate::f2::storage::tier::upload::{
    CTierRemote, sift_rs_tier_check_object, sift_rs_tier_upload_opts,
};
use core::ffi::{c_char, c_int, c_long, c_void};
use core::ptr;
use sift_abi::ffi::CByteRange;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
#[repr(C)]
struct CTierOpsClosePrefix {
    _head: [*const c_void; 5],
    close: unsafe extern "C" fn(*mut CTierBackend),
}
pub(crate) unsafe fn sift_tier_close(be: *mut CTierBackend) {
    if !be.is_null() {
        unsafe {
            let close_fn = (*(*be).ops.cast::<CTierOpsClosePrefix>()).close;
            close_fn(be);
        }
    }
}
pub(crate) unsafe fn sift_tier_pf_read(
    pf: *mut RustTierPrefetch,
    off: u64,
    len: u64,
    dst: *mut c_void,
    handled: *mut bool,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_tier_pf_read(pf, off, len, dst, handled, err, rc)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_tier_pf_table_step(
    rel: *mut HostRel,
    pin: *mut c_void,
    g: u32,
    owner_cx: *mut sift_abi::HostMemCtx,
    pf_slot: *mut *mut RustTierPrefetch,
    next_g: *mut u32,
    cb_armed: *mut bool,
    wanted: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
    wanted_arg: *mut c_void,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_tier_pf_table_step(
                rel, pin, g, owner_cx, pf_slot, next_g, cb_armed, wanted, wanted_arg,
            )
        });
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_tier_upload_opts(
    be: *mut CTierBackend,
    key: *const c_char,
    part: *const sift_pg_col::host::types::CSiftPart,
    policy_id: u32,
    now: i64,
    v2: bool,
    rref: *mut SiftTierPartRefC,
    err: &mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_tier_upload_opts(be, key, part, policy_id, now, v2, rref, err, rc)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_check_object(
    be: *mut CTierBackend,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_tier_check_object(be, key, rref, err, rc)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_remote_open(
    via: *const CTierVia,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    out: *mut *mut CTierRemote,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_tier_remote_open(via, key, rref, out, err, rc)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_remote_read(
    via: *const CTierVia,
    r: *mut CTierRemote,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_tier_remote_read(via, r, off, len, dst, err, rc)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_remote_read_ranges(
    via: *const CTierVia,
    r: *mut CTierRemote,
    reqs: *const CByteRange,
    nreqs: c_int,
    dst: *mut c_char,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        sift_tier_phase_visit(6);
        pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_tier_remote_read_ranges(via, r, reqs, nreqs, dst, err, rc)
        })
    }
}
pub(crate) unsafe fn sift_tier_mark_exists(
    be: *mut CTierBackend,
    scope: u64,
    key: *const c_char,
    probe: &mut CTierListing,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        sift_tier_phase_visit(7);
        pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_tier_mark_exists(be, scope, key, probe, err, rc)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_tier_sweep_key(
    be: *mut CTierBackend,
    scope: u64,
    key: *const c_char,
    refs: *const SiftTierPartRefC,
    n: c_int,
    gate: &CTierSweepGate,
    tally: *mut CTierSweepTally,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_tier_sweep_key(be, scope, key, refs, n, gate, tally, err, rc)
        })
    }
}
const CURL_RETRY_ATTEMPTS: c_int = 4;
pub(crate) unsafe fn sift_curl_multi_submit(
    c: *mut c_void,
    owner: *mut c_void,
    r: *mut c_void,
    ud: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |rc| {
            sift_rs_curl_multi_submit(c.cast(), owner, r.cast(), ud, out, err, rc)
        })
    }
}
pub(crate) unsafe fn sift_curl_multi_step(
    c: *mut c_void,
    owner: *mut c_void,
    wait_ms: c_int,
    owner_inflight: *mut c_int,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), SIFT_TIER_OK, |rc, eb| {
            sift_rs_curl_multi_step(c.cast(), owner, wait_ms, owner_inflight, err, rc, eb)
        })
    }
}
pub(crate) unsafe fn sift_curl_multi_pop(
    c: *mut c_void,
    owner: *mut c_void,
    req_out: *mut *mut c_void,
    ud_out: &mut *mut c_void,
    status_out: &mut c_int,
    err: &mut SiftTierErrC,
) -> bool {
    unsafe {
        let mut held = ptr::null_mut();
        let found = sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), false, |f_out| {
            sift_rs_curl_multi_pop(
                c.cast(),
                owner,
                req_out.cast(),
                ud_out,
                status_out,
                &mut held,
                f_out,
                err,
            )
        });
        if !held.is_null() {
            sift_curl_c_rethrow(held);
        }
        found
    }
}
pub(crate) unsafe fn sift_curl_multi_cancel(c: *mut c_void, target: *mut c_void) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_curl_multi_cancel(c.cast(), target)
        });
    }
}
pub(crate) unsafe fn curl_perform_batch_status(
    c: *mut CSiftCurl,
    requests: *mut CSiftCurlReq,
    n: c_int,
    tier_err: *mut SiftTierErrC,
    rc_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut held = ptr::null_mut();
        sift_pg_base::try_status!(crate::guard::run_ffi(err, || {
            sift_rs_curl_perform_batch(c, requests, n, tier_err, &mut held, rc_out)
        }));
        if !held.is_null() {
            sift_curl_c_free_err(held);
            return SiftStatus::ErrInvalidParam;
        }
        crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try(err)
    }
}
pub(crate) unsafe fn curl_perform_status(
    c: *mut CSiftCurl,
    r: *mut CSiftCurlReq,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut attempt: c_int = 1;
        loop {
            let (mut again, mut aborted) = (false, false);
            let mut retry_after_s: c_long = 0;
            let (mut held, mut tier_rc) = (ptr::null_mut(), SIFT_TIER_OK);
            let st = crate::guard::run_ffi(err, || {
                sift_rs_curl_perform_once(
                    c,
                    r,
                    tier_err,
                    &mut again,
                    &mut retry_after_s,
                    &mut aborted,
                    &mut held,
                    &mut tier_rc,
                )
            });
            sift_pg_base::try_status!(st);
            if !held.is_null() {
                sift_curl_c_free_err(held);
                return SiftStatus::ErrInvalidParam;
            }
            if aborted {
                sift_pg_base::try_status!(
                    crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try(err)
                );
            }
            let cleanup = (*r).cleanup;
            if !again || attempt == CURL_RETRY_ATTEMPTS || cleanup {
                rc_out.write(tier_rc);
                return SiftStatus::Ok;
            }
            let ms = c_long::try_from(sift_f2_tier::fc_shm::curl_backoff_ms(
                attempt,
                retry_after_s,
            ))
            .unwrap_or(0);
            sift_curl_c_wait_nap(ms);
            attempt += 1;
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_perform(
    c: *mut CSiftCurl,
    r: *mut CSiftCurlReq,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        let mut attempt: c_int = 1;
        loop {
            let (mut again, mut aborted) = (false, false);
            let mut retry_after_s: c_long = 0;
            let mut held = ptr::null_mut();
            let rc =
                sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), SIFT_TIER_OK, |st_out| {
                    sift_rs_curl_perform_once(
                        c,
                        r,
                        err,
                        &mut again,
                        &mut retry_after_s,
                        &mut aborted,
                        &mut held,
                        st_out,
                    )
                });
            if !held.is_null() {
                sift_curl_c_rethrow(held);
            }
            if aborted {
                pg_rs_call(ptr::null_mut(), |eb| {
                    crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try(eb)
                });
            }
            let cleanup = (*r).cleanup;
            if !again || attempt == CURL_RETRY_ATTEMPTS || cleanup {
                return rc;
            }
            let ms = c_long::try_from(sift_f2_tier::fc_shm::curl_backoff_ms(
                attempt,
                retry_after_s,
            ))
            .unwrap_or(0);
            sift_curl_c_wait_nap(ms);
            attempt += 1;
        }
    }
}
