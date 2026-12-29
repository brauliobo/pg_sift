use crate::scope::store::members_scan_rt::CColVal;
use crate::scope::store::pg::abs::*;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_part_dict_load;
use crate::scope::store::slot_abi::CSiftZone;
use crate::shared::CColPred;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftStatus};
pub(crate) unsafe fn sift_pg_mc_gran_spans(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    f: *const c_void,
    keys: *const c_void,
    plan: *const sift_abi::handles::Plan,
    sp_buf: *mut c_void,
    items_out: &mut *const [u32; 2],
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mcxt = unsafe { sift_pg_base::pg::mcxt::mcxt_current() };
        unsafe {
            host_try_copy(err, || {
                *n_out = crate::host::sift_f2_granule_spans(
                    rel,
                    part,
                    f.cast(),
                    keys.cast(),
                    plan.cast(),
                    sp_buf.cast(),
                    mcxt,
                );
                *items_out = *(sp_buf.cast::<*const [u32; 2]>());
            })
        }
    })
}
pub(crate) unsafe fn sift_pg_mc_skip_open(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    def: *const c_void,
    has_mem: bool,
    lf: i32,
    vals: *const CColVal,
    n: u32,
    ps_cx: *mut HostMemCtx,
    sk_out: &mut *mut c_void,
    q_out: &mut *mut c_void,
    skip_all_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *sk_out = ptr::null_mut();
        *q_out = ptr::null_mut();
        *skip_all_out = false;
        let mut pr = CColPred::default();
        pr.col = lf;
        pr.op = COL_CMP_IN;
        pr.nvals = n as i32;
        pr.vals = vals.cast();
        let mut dt = ptr::null();
        if has_mem {
            crate::try_status!(crate::status_of(
                err,
                sift_pg_part_dict_load(rel, part, lf, &mut dt)
            ));
        }
        let mut dc: *mut c_void = ptr::null_mut();
        if !dt.is_null() {
            let mut da_p2 = core::ptr::null_mut();
            let mut da_u1: u64 = 0;
            crate::try_status!(
                crate::scope::store::pg::storage::sift_f2s_pg_dict_pred_prepare(
                    (&raw const pr).cast_mut().cast(),
                    dt.cast_mut().cast(),
                    &raw mut da_p2,
                    &raw mut da_u1,
                    err,
                )
            );
            dc = da_p2.cast();
            if !dc.is_null() && da_u1 == 0 {
                *skip_all_out = true;
                return SiftStatus::Ok;
            }
        }
        host_try_copy(err, || {
            let mut ps: crate::shared::CSiftPredSet = core::mem::zeroed();
            ps.cx = ps_cx;
            let sk = crate::host::sift_skip_open(rel, part);
            *sk_out = sk.cast();
            *q_out =
                crate::host::sift_skip_query(sk, def.cast(), &pr, dc.cast(), (&raw mut ps).cast())
                    .cast();
        })
    })
}
pub(crate) unsafe fn sift_pg_mc_skip_probe(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    sk: *mut c_void,
    q: *mut c_void,
    g: u32,
    prune_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        unsafe {
            host_try_copy(err, || {
                *prune_out =
                    crate::host::sift_skip_probe(rel, part, sk.cast(), q.cast(), g, false) == 0; // SIFT_SKIP_PRUNE
            })
        }
    })
}
pub(crate) unsafe fn sift_pg_mc_zone_verdict(
    def: *const c_void,
    lf: i32,
    vals: *const CColVal,
    n: u32,
    mz: *const CSiftZone,
    nrows: u16,
    ps_cx: *mut HostMemCtx,
    none_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut pr = CColPred::default();
        pr.col = lf;
        pr.op = COL_CMP_IN;
        pr.nvals = n as i32;
        pr.vals = vals.cast();
        unsafe {
            host_try_copy(err, || {
                let mut ps: crate::shared::CSiftPredSet = core::mem::zeroed();
                ps.cx = ps_cx;
                *none_out = matches!(
                    crate::host::sift_f2_zone_verdict(
                        def.cast(),
                        (&raw const pr).cast(),
                        mz.cast(),
                        u32::from(nrows),
                        false,
                        (&raw mut ps).cast(),
                    ),
                    crate::shared::ZoneVerdict::ZNone
                );
            })
        }
    })
}
