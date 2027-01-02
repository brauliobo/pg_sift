use crate::f2::storage::abi::sift_tier_phase_visit;
use crate::f2::storage::compact::runner::pg_try::pg_try_void;
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::curl_policy::{
    CSiftCurl, CSiftCurlReq, sift_curl_c_free_err, sift_curl_c_rethrow, sift_curl_c_wait_nap,
    sift_rs_curl_multi_cancel, sift_rs_curl_multi_pop, sift_rs_curl_multi_step, sift_rs_curl_multi_submit,
    sift_rs_curl_perform_batch, sift_rs_curl_perform_once,
};
use crate::f2::storage::tier::io::CTierBackend;
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::f2::storage::tier::prefetch::{CTierVia, RustTierPrefetch, sift_rs_tier_pf_table_step};
use crate::f2::storage::tier::remote::{remote_read_impl, sift_rs_tier_remote_open};
use crate::f2::storage::tier::remote_batch::sift_rs_tier_remote_read_ranges;
use crate::f2::storage::tier::store::Store;
use crate::f2::storage::tier::upload::{CTierRemote, sift_rs_tier_check_object};
use core::ffi::{c_char, c_int, c_long};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CByteRange;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
#[derive(Debug)]
pub struct SiftTierPfTableStepArgs<'a> {
    pub rel: &'a HostRel,
    pub pin: &'a sift_pg_col::host::types::CSiftF2PartPin,
    pub g: u32,
    pub owner_cx: &'a sift_abi::HostMemCtx,
    pub pf_slot: *mut *mut RustTierPrefetch,
    pub next_g: &'a mut u32,
    pub cb_armed: &'a mut bool,
}
pub fn sift_tier_pf_table_step(args: SiftTierPfTableStepArgs<'_>, wanted: impl Fn(u32) -> bool) {
    unsafe {
        pg_result(args.rel.as_ptr(), || sift_rs_tier_pf_table_step(args, wanted));
    }
}

pub extern "C" fn sift_tier_check_object(
    be: Option<PgRef<'_, CTierBackend>>,
    key: Option<PgRef<'_, c_char>>,
    rref: Option<&SiftTierPartRefC>,
    err: &mut SiftTierErrC,
) -> c_int {
    let Some(rref) = rref else { return sift_f2_wire::tier_core_wire_types::SIFT_TIER_E_ARG };
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            if let Some(mut store) = Store::borrow(be) {
                *rc =
                    sift_rs_tier_check_object(&mut store, sift_pg_base::guard::cstr_or_empty(key.as_ptr()), rref, err)?;
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_tier_remote_open(
    via: Option<&CTierVia>,
    key: Option<PgRef<'_, c_char>>,
    rref: Option<&SiftTierPartRefC>,
    out: Option<&mut *mut CTierRemote>,
    err: &mut SiftTierErrC,
) -> c_int {
    let (Some(via), Some(rref), Some(out)) = (via, rref, out) else {
        return sift_f2_wire::tier_core_wire_types::SIFT_TIER_E_ARG;
    };
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            *out = ptr::null_mut();
            match sift_rs_tier_remote_open(via, sift_pg_base::guard::cstr_or_empty(key.as_ptr()), rref, err)? {
                Ok(remote) => *out = remote.into_raw(),
                Err(status) => *rc = status,
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_tier_remote_read(
    via: Option<&CTierVia>,
    r: Option<&mut CTierRemote>,
    off: u64,
    len: u64,
    dst: Option<PgRef<'_, u8>>,
    err: &mut SiftTierErrC,
) -> c_int {
    let (Some(via), Some(r)) = (via, r) else { return sift_f2_wire::tier_core_wire_types::SIFT_TIER_E_ARG };
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            *rc = remote_read_impl(via, r, off, opt_slice_mut(dst.as_ptr(), len as usize), err)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_tier_remote_read_ranges(
    via: Option<&CTierVia>,
    r: Option<&mut CTierRemote>,
    reqs: Option<PgRef<'_, CByteRange>>,
    nreqs: c_int,
    dst: Option<PgRef<'_, c_char>>,
    err: &mut SiftTierErrC,
) -> c_int {
    let (Some(via), Some(r)) = (via, r) else { return sift_f2_wire::tier_core_wire_types::SIFT_TIER_E_ARG };
    unsafe {
        sift_tier_phase_visit(6);
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            let ranges = sift_pg_base::guard::opt_slice(reqs.as_ptr(), nreqs.max(0) as usize);
            let size = ranges.iter().map(super::remote_batch::slot_of).map(|s| s.end).max().unwrap_or(0);
            *rc = sift_rs_tier_remote_read_ranges(via, r, ranges, opt_slice_mut(dst.as_ptr().cast(), size), err)?;
            Ok(())
        })
    }
}

const CURL_RETRY_ATTEMPTS: c_int = 4;
pub(crate) fn sift_curl_multi_submit(
    c: &CSiftCurl,
    owner: usize,
    r: &mut CSiftCurlReq,
    ud: usize,
    err: &mut SiftTierErrC,
) -> Result<u64, c_int> {
    unsafe {
        pg_global::result_out(Err(SIFT_TIER_OK), |out| {
            *out = sift_rs_curl_multi_submit(c, owner, r, ud, err)?;
            Ok(())
        })
    }
}
pub(crate) fn sift_curl_multi_step(
    c: &CSiftCurl,
    owner: usize,
    wait_ms: c_int,
    owner_inflight: &mut c_int,
    err: &mut SiftTierErrC,
) -> c_int {
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            *rc = sift_rs_curl_multi_step(c, owner, wait_ms, owner_inflight, err)?;
            Ok(())
        })
    }
}
pub(crate) fn sift_curl_multi_pop(c: &CSiftCurl, owner: usize, err: &mut SiftTierErrC) -> Option<(usize, c_int)> {
    unsafe {
        let mut held = None;
        let found = pg_global::result_out(None, |f_out| {
            if let Some(pop) = sift_rs_curl_multi_pop(c, owner, err)? {
                held = pop.held;
                if held.is_none() {
                    *f_out = Some((pop.ud, pop.status));
                }
            }
            Ok(())
        });
        if let Some(held) = held {
            sift_curl_c_rethrow(held);
        }
        found
    }
}
pub(crate) fn sift_curl_multi_cancel(c: &CSiftCurl, target: u64) {
    unsafe {
        pg_global::result(|| sift_rs_curl_multi_cancel(c, target));
    }
}
pub(crate) fn curl_perform_batch(
    c: &CSiftCurl,
    requests: &mut [CSiftCurlReq],
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let (rc, held) = sift_rs_curl_perform_batch(c, requests, tier_err)?;
    if let Some(held) = held {
        sift_curl_c_free_err(held);
        return Err(SiftError::invalid("curl batch callback failed"));
    }
    crate::f2::storage::col_delta::check_interrupts()?;
    Ok(rc)
}
pub(crate) fn curl_perform(
    c: &CSiftCurl,
    r: &mut CSiftCurlReq,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let mut attempt: c_int = 1;
    loop {
        let res = sift_rs_curl_perform_once(c, r, tier_err)?;
        if let Some(held) = res.held {
            sift_curl_c_free_err(held);
            return Err(SiftError::invalid("curl callback failed"));
        }
        if res.aborted {
            crate::f2::storage::col_delta::check_interrupts()?;
        }
        if !res.again || attempt == CURL_RETRY_ATTEMPTS || r.cleanup {
            return Ok(res.rc);
        }
        let ms = c_long::try_from(sift_f2_tier::fc_shm::curl_backoff_ms(attempt, res.retry_after_s)).unwrap_or(0);
        pg_try_void(move || sift_curl_c_wait_nap(ms))?;
        attempt += 1;
    }
}
pub extern "C" fn sift_curl_perform(
    c: Option<&mut CSiftCurl>,
    r: Option<&mut CSiftCurlReq>,
    err: &mut SiftTierErrC,
) -> c_int {
    let (Some(c), Some(r)) = (c, r) else { return sift_f2_wire::tier_core_wire_types::SIFT_TIER_E_ARG };
    unsafe {
        let mut attempt: c_int = 1;
        loop {
            let (mut again, mut aborted) = (false, false);
            let mut retry_after_s: c_long = 0;
            let mut held = None;
            let rc = pg_global::result_out(SIFT_TIER_OK, |st_out| {
                let res = sift_rs_curl_perform_once(c, r, err)?;
                again = res.again;
                aborted = res.aborted;
                retry_after_s = res.retry_after_s;
                held = res.held;
                *st_out = res.rc;
                Ok(())
            });
            if let Some(held) = held {
                sift_curl_c_rethrow(held);
            }
            if aborted {
                pg_global::call(|eb| crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try(eb));
            }
            if !again || attempt == CURL_RETRY_ATTEMPTS || (&*r).cleanup {
                return rc;
            }
            let ms = c_long::try_from(sift_f2_tier::fc_shm::curl_backoff_ms(attempt, retry_after_s)).unwrap_or(0);
            sift_curl_c_wait_nap(ms);
            attempt += 1;
        }
    }
}
