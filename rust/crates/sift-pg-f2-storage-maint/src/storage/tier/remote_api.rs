use crate::f2::storage::abi::sift_tier_phase_visit;
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::curl_policy::{
    CSiftCurl, CSiftCurlReq, SiftRsCurlMultiPopArgs, SiftRsCurlPerformOnceArgs,
    sift_curl_c_free_err, sift_curl_c_rethrow, sift_curl_c_wait_nap, sift_rs_curl_multi_cancel,
    sift_rs_curl_multi_pop, sift_rs_curl_multi_step, sift_rs_curl_multi_submit,
    sift_rs_curl_perform_batch, sift_rs_curl_perform_once,
};
use crate::f2::storage::tier::io::{CTierBackend, CTierListing};
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::f2::storage::tier::prefetch::{
    CTierVia, RustTierPrefetch, SiftRsTierPfTableStepArgs, sift_rs_tier_pf_read,
    sift_rs_tier_pf_table_step,
};
use crate::f2::storage::tier::remote::{sift_rs_tier_remote_open, sift_rs_tier_remote_read};
use crate::f2::storage::tier::remote_batch::sift_rs_tier_remote_read_ranges;
use crate::f2::storage::tier::sweep::{
    CTierSweepGate, CTierSweepTally, SiftRsTierSweepKeyArgs, sift_rs_tier_mark_exists,
    sift_rs_tier_sweep_key,
};
use crate::f2::storage::tier::upload::{
    CTierRemote, SiftRsTierUploadOptsArgs, sift_rs_tier_check_object, sift_rs_tier_upload_opts,
};
use core::ffi::{c_char, c_int, c_long, c_void};
use core::ptr;
use sift_abi::ffi::CByteRange;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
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
    dst: *mut u8,
    handled: *mut bool,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_pf_read(pf, off, len, dst, handled, err, rc)
        })
    }
}
pub struct SiftTierPfTableStepArgs {
    pub rel: *mut HostRel,
    pub pin: *mut c_void,
    pub g: u32,
    pub owner_cx: *mut sift_abi::HostMemCtx,
    pub pf_slot: *mut *mut RustTierPrefetch,
    pub next_g: *mut u32,
    pub cb_armed: *mut bool,
    pub wanted: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
    pub wanted_arg: *mut c_void,
}
impl core::fmt::Debug for SiftTierPfTableStepArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftTierPfTableStepArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_tier_pf_table_step(
    SiftTierPfTableStepArgs {
        rel,
        pin,
        g,
        owner_cx,
        pf_slot,
        next_g,
        cb_armed,
        wanted,
        wanted_arg,
    }: SiftTierPfTableStepArgs,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_tier_pf_table_step(SiftRsTierPfTableStepArgs {
                rel,
                pin,
                g,
                owner_cx,
                pf_slot,
                next_g,
                cb_armed,
                wanted,
                wanted_arg,
            })
        });
    }
}
pub(crate) struct SiftTierUploadOptsArgs<'a0> {
    pub(crate) be: *mut CTierBackend,
    pub(crate) key: *const c_char,
    pub(crate) part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) policy_id: u32,
    pub(crate) now: i64,
    pub(crate) v2: bool,
    pub(crate) rref: *mut SiftTierPartRefC,
    pub(crate) err: &'a0 mut SiftTierErrC,
}
pub(crate) unsafe fn sift_tier_upload_opts(
    SiftTierUploadOptsArgs {
        be,
        key,
        part,
        policy_id,
        now,
        v2,
        rref,
        err,
    }: SiftTierUploadOptsArgs<'_>,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_upload_opts(SiftRsTierUploadOptsArgs {
                be,
                key,
                part,
                policy_id,
                now,
                v2,
                rref,
                tier_err: err,
                rc_out: rc,
            })
        })
    }
}
pub unsafe extern "C" fn sift_tier_check_object(
    be: *mut CTierBackend,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_check_object(be, key, rref, err, rc)
        })
    }
}
pub unsafe extern "C" fn sift_tier_remote_open(
    via: *const CTierVia,
    key: *const c_char,
    rref: *const SiftTierPartRefC,
    out: *mut *mut CTierRemote,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_remote_open(via, key, rref, out, err, rc)
        })
    }
}
pub unsafe extern "C" fn sift_tier_remote_read(
    via: *const CTierVia,
    r: *mut CTierRemote,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_remote_read(&*via, &mut *r, off, len, dst, err, rc)
        })
    }
}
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
        pg_global::result_out(SIFT_TIER_OK, |rc| {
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
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_mark_exists(be, scope, key, probe, err, rc)
        })
    }
}
pub(crate) struct SiftTierSweepKeyArgs<'a0, 'a1> {
    pub(crate) be: *mut CTierBackend,
    pub(crate) scope: u64,
    pub(crate) key: *const c_char,
    pub(crate) refs: *const SiftTierPartRefC,
    pub(crate) n: c_int,
    pub(crate) gate: &'a0 CTierSweepGate,
    pub(crate) tally: &'a1 mut CTierSweepTally,
    pub(crate) err: *mut SiftTierErrC,
}
pub(crate) unsafe fn sift_tier_sweep_key(
    SiftTierSweepKeyArgs {
        be,
        scope,
        key,
        refs,
        n,
        gate,
        tally,
        err,
    }: SiftTierSweepKeyArgs<'_, '_>,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            sift_rs_tier_sweep_key(SiftRsTierSweepKeyArgs {
                be,
                scope,
                key,
                refs,
                n,
                gate,
                tally: &mut *tally,
                tier_err: err,
                rc_out: rc,
            })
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
        pg_global::result_out(SIFT_TIER_OK, |rc| {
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
        pg_global::call_out(SIFT_TIER_OK, |rc, eb| {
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
        let found = pg_global::result_out(false, |f_out| {
            sift_rs_curl_multi_pop(SiftRsCurlMultiPopArgs {
                c: c.cast(),
                owner,
                req_out: req_out.cast(),
                ud_out,
                status_out,
                held_out: &mut held,
                found_out: f_out,
                tier_err: err,
            })
        });
        if !held.is_null() {
            sift_curl_c_rethrow(held);
        }
        found
    }
}
pub(crate) unsafe fn sift_curl_multi_cancel(c: *mut c_void, target: *mut sift_abi::PgNode) {
    unsafe {
        pg_global::result(|| sift_rs_curl_multi_cancel(c.cast(), target));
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
                sift_rs_curl_perform_once(SiftRsCurlPerformOnceArgs {
                    c,
                    r,
                    tier_err,
                    again_out: &mut again,
                    retry_after_out: &mut retry_after_s,
                    aborted_out: &mut aborted,
                    held_out: &mut held,
                    rc_out: &mut tier_rc,
                })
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
            let rc = pg_global::result_out(SIFT_TIER_OK, |st_out| {
                sift_rs_curl_perform_once(SiftRsCurlPerformOnceArgs {
                    c,
                    r,
                    tier_err: err,
                    again_out: &mut again,
                    retry_after_out: &mut retry_after_s,
                    aborted_out: &mut aborted,
                    held_out: &mut held,
                    rc_out: st_out,
                })
            });
            if !held.is_null() {
                sift_curl_c_rethrow(held);
            }
            if aborted {
                pg_global::call(|eb| {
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
