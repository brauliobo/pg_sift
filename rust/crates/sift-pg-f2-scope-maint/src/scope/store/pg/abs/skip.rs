use crate::scope::store::members_scan_rt::CColVal;
use crate::scope::store::pg::abs::*;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_part_dict_load;
use crate::scope::store::slot_abi::CSiftZone;
use crate::shared::CColPred;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub(crate) struct SiftPgMcGranSpansArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *mut sift_pg_col::host::types::CSiftPart,
    pub(crate) f: *const c_void,
    pub(crate) keys: *const c_void,
    pub(crate) plan: *const sift_abi::handles::Plan,
    pub(crate) sp_buf: *mut c_void,
    pub(crate) items_out: &'a0 mut *const [u32; 2],
    pub(crate) n_out: &'a1 mut i32,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_mc_gran_spans(
    SiftPgMcGranSpansArgs {
        rel,
        part,
        f,
        keys,
        plan,
        sp_buf,
        items_out,
        n_out,
        err,
    }: SiftPgMcGranSpansArgs<'_, '_, '_>,
) -> SiftStatus {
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
}
pub(crate) struct SiftPgMcSkipOpenArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *mut sift_pg_col::host::types::CSiftPart,
    pub(crate) def: *const c_void,
    pub(crate) has_mem: bool,
    pub(crate) lf: i32,
    pub(crate) vals: *const CColVal,
    pub(crate) n: u32,
    pub(crate) ps_cx: *mut HostMemCtx,
    pub(crate) sk_out: &'a0 mut *mut c_void,
    pub(crate) q_out: &'a1 mut *mut c_void,
    pub(crate) skip_all_out: &'a2 mut bool,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_mc_skip_open(
    SiftPgMcSkipOpenArgs {
        rel,
        part,
        def,
        has_mem,
        lf,
        vals,
        n,
        ps_cx,
        sk_out,
        q_out,
        skip_all_out,
        err,
    }: SiftPgMcSkipOpenArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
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
            crate::try_status!(sift_pg_part_dict_load(rel, part, lf, &mut dt, err));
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
    }
}
pub(crate) unsafe fn sift_pg_mc_skip_probe(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    sk: *mut c_void,
    q: *mut c_void,
    g: u32,
    prune_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *prune_out =
                crate::host::sift_skip_probe(rel, part, sk.cast(), q.cast(), g, false) == 0; // SIFT_SKIP_PRUNE
        })
    }
}
pub(crate) struct SiftPgMcZoneVerdictArgs<'a0, 'a1> {
    pub(crate) def: *const c_void,
    pub(crate) lf: i32,
    pub(crate) vals: *const CColVal,
    pub(crate) n: u32,
    pub(crate) mz: *const CSiftZone,
    pub(crate) nrows: u16,
    pub(crate) ps_cx: *mut HostMemCtx,
    pub(crate) none_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_mc_zone_verdict(
    SiftPgMcZoneVerdictArgs {
        def,
        lf,
        vals,
        n,
        mz,
        nrows,
        ps_cx,
        none_out,
        err,
    }: SiftPgMcZoneVerdictArgs<'_, '_>,
) -> SiftStatus {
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
}
