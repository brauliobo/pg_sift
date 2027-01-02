use crate::scope::store::members_scan_rt::CColVal;
use crate::scope::store::pg::abs::*;
use crate::scope::store::pg::part_manifest::sift_pg_part_dict_load;
use crate::scope::store::slot_abi::CSiftZone;
use crate::shared::CColPred;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
pub(crate) fn sift_pg_mc_gran_spans(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    f: &[u64; 39],
    keys: &[u64],
    plan: &[u64],
    sp_buf: &mut [u64],
    items_out: &mut *const [u32; 2],
) -> Result<i32, sift_host::SiftError> {
    let mut nspans = 0;
    let mcxt = unsafe { sift_pg_base::pg::mcxt::mcxt_current() };
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            nspans = crate::host::sift_f2_granule_spans(
                rel,
                part,
                f.as_ptr().cast(),
                keys.as_ptr().cast(),
                plan.as_ptr().cast(),
                sp_buf.as_mut_ptr().cast(),
                mcxt,
            );
            *items_out = *(sp_buf.as_ptr().cast::<*const [u32; 2]>());
        })
    }?;
    Ok(nspans)
}
pub(crate) fn sift_pg_mc_skip_open<D>(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    def: &D,
    has_mem: bool,
    lf: i32,
    vals: &[CColVal],
    ps_cx: &HostMemCtx,
    sk_out: &mut *mut c_void,
    q_out: &mut *mut c_void,
    skip_all_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *sk_out = ptr::null_mut();
        *q_out = ptr::null_mut();
        *skip_all_out = false;
        let pr = CColPred {
            col: lf,
            op: COL_CMP_IN,
            nvals: vals.len() as i32,
            vals: vals.as_ptr().cast(),
            ..Default::default()
        };
        let mut dt = ptr::null();
        if has_mem {
            sift_pg_part_dict_load(Some(rel), part, lf, &mut dt)?;
        }
        let mut dc: *mut c_void = ptr::null_mut();
        if !dt.is_null() {
            let mut da_p2 = core::ptr::null_mut();
            let mut da_u1: u64 = 0;
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::storage::sift_f2s_pg_dict_pred_prepare(
                    (&raw const pr).cast(),
                    dt.cast(),
                    &raw mut da_p2,
                    &raw mut da_u1,
                    err,
                )
            })?;
            dc = da_p2.cast();
            if !dc.is_null() && da_u1 == 0 {
                *skip_all_out = true;
                return Ok(());
            }
        }
        crate::scope::store::pg::pg_try_copy(|| {
            let mut ps: crate::shared::CSiftPredSet = sift_pg_base::zero::FromZeros::new_zeroed();
            ps.cx = ps_cx.as_ptr();
            let sk = crate::host::sift_skip_open(rel, part);
            *sk_out = sk.cast();
            *q_out = crate::host::sift_skip_query(sk, ptr::from_ref(def).cast(), &pr, dc.cast(), (&raw mut ps).cast())
                .cast();
        })
    }
}
pub(crate) fn sift_pg_mc_skip_probe(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    sk: &mut c_void,
    q: &mut c_void,
    g: u32,
    prune_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            *prune_out =
                crate::host::sift_skip_probe(rel, part, ptr::from_mut(sk).cast(), ptr::from_mut(q).cast(), g, false)
                    == 0; // SIFT_SKIP_PRUNE
        })
    }
}
pub(crate) fn sift_pg_mc_zone_verdict<D>(
    def: &D,
    lf: i32,
    vals: &[CColVal],
    mz: &CSiftZone,
    nrows: u16,
    ps_cx: &HostMemCtx,
) -> Result<bool, sift_host::SiftError> {
    let mut none = false;
    let pr = CColPred {
        col: lf,
        op: COL_CMP_IN,
        nvals: vals.len() as i32,
        vals: vals.as_ptr().cast(),
        ..Default::default()
    };
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let mut ps: crate::shared::CSiftPredSet = sift_pg_base::zero::FromZeros::new_zeroed();
            ps.cx = ps_cx.as_ptr();
            none = matches!(
                crate::host::sift_f2_zone_verdict(
                    ptr::from_ref(def).cast(),
                    (&raw const pr).cast(),
                    ptr::from_ref(mz).cast(),
                    u32::from(nrows),
                    false,
                    (&raw mut ps).cast(),
                ),
                crate::shared::ZoneVerdict::ZNone
            );
        })
    }?;
    Ok(none)
}
