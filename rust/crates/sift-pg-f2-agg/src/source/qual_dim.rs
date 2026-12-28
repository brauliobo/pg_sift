use crate::common::{err_failed, err_status, finish_out};
use crate::consts::{MJ_SRC_ATTR, MJ_SRC_KDIM, MJ_SRC_LDIM};
use crate::leaf::pg::{
    sift_f2as_pg_agg_dyn_preds, sift_f2as_pg_map_dim_cell, sift_f2as_pg_pgexpr_eval,
    sift_f2as_pg_scan_set_dyn_preds,
};
use crate::map::abi::CMapPreagg;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::{dyn_int_range, range_bound_limits};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::{abi::vec::CSiftBatchSel, shared::sys::crt_expr_eval::CSiftAggPgExpr};
pub(crate) fn sift_r3_rs_range_bound_limits(
    v: i64,
    upper: bool,
    strategy: c_int,
    lo_out: &mut i64,
    hi_out: &mut i64,
    lo_strict_out: &mut bool,
    hi_strict_out: &mut bool,
) -> bool {
    if let Some((lo, hi, ls, hs)) = range_bound_limits(v, upper, strategy) {
        *lo_out = lo;
        *hi_out = hi;
        *lo_strict_out = ls;
        *hi_strict_out = hs;
        true
    } else {
        false
    }
}
pub(crate) fn sift_r3_rs_dyn_int_range(
    strategy: c_int,
    v: i64,
    is_eq_out: &mut bool,
    lo_out: &mut i64,
    hi_out: &mut i64,
) -> bool {
    if let Some((is_eq, lo, hi)) = dyn_int_range(strategy, v) {
        *is_eq_out = is_eq;
        *lo_out = lo;
        *hi_out = hi;
        true
    } else {
        false
    }
}
pub unsafe fn sift_r3_rs_agg_dyn_preds(
    spec: *const sift_abi::handles::SiftAggSpec,
    host: *mut c_void,
    n: &mut c_int,
    out: *mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res = sift_f2as_pg_agg_dyn_preds(spec, host, n, err);
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_set_dyn(
    scan: *mut sift_abi::HostIndexScan,
    spec: *const sift_abi::handles::SiftAggSpec,
    index: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ndyn = 0;
        let dyn_p = sift_f2as_pg_agg_dyn_preds(spec, index.cast(), &mut ndyn, err);
        if !err_failed(err) && ndyn > 0 {
            sift_f2as_pg_scan_set_dyn_preds(scan, dyn_p, ndyn, err);
        }
        err_status(err)
    }
}
pub unsafe fn sift_r3_rs_map_dim_cell(
    m: *mut c_void,
    grp: *const c_void,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2as_pg_map_dim_cell(m, grp.cast(), n, err) };
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_map_dim_eval_resid(
    m: *mut c_void,
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let state = m.cast::<CMapPreagg>();
        let dc = &raw mut (*state).dim_ctx;
        let batch = bs.cast::<CSiftBatchSel>();
        let n_raw = (*batch).n_raw;
        let nw = (n_raw as usize).div_ceil(64);
        let em_out = crate::leaf::pg::sift_f2as_pg_map_em_out(m);
        for j in 0..(*dc).nresid.max(0) as usize {
            if (*batch).n_active == 0 {
                break;
            }
            let mr = &raw const (*dc).resid[j];
            let pg = (*mr).pg;
            let mut inv = [core::ptr::null::<CSiftVec>(); 256];
            for (c, v) in inv.iter_mut().enumerate().take((*mr).nin.max(0) as usize) {
                let p = (*mr).pay[c] as usize;
                *v = match (*mr).src_kind[c] {
                    MJ_SRC_ATTR => *em_out.add(p),
                    MJ_SRC_LDIM => &raw const (*dc).lvec[p],
                    MJ_SRC_KDIM => &raw const (*dc).kvec[p],
                    _ => &raw const (*state).ev[0],
                };
            }
            sift_f2as_pg_pgexpr_eval(pg, inv.as_ptr(), bs, err);
            if err_failed(err) {
                break;
            }
            let expr = pg.cast::<CSiftAggPgExpr>();
            let mut active = 0u16;
            for w in 0..nw {
                let mut keep = (*batch).mask[w];
                let mut bits = keep;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let r = w * 64 + bit;
                    if (*expr).isnull[r] || (*expr).vals[r] == 0 {
                        keep &= !(1u64 << bit);
                    }
                }
                (*batch).mask[w] = keep;
                active += keep.count_ones() as u16;
            }
            (*batch).n_active = active;
            (*batch).all_active = active == n_raw;
        }
    }
    err_status(err)
}
use crate::proj::qual_store::{
    SiftR3PgAggTimeBoundZonesArgs, SiftR3PgMapDimOpenPgexprArgs, sift_r3_pg_agg_range_test,
    sift_r3_pg_agg_time_bound_zones, sift_r3_pg_map_dim_init_resid, sift_r3_pg_map_dim_open_pgexpr,
    sift_r3_pg_preagg_stored_implied_preds,
};
pub unsafe fn sift_r3_rs_agg_range_test(
    in_p: *const c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    first: *const c_int,
    q: *const c_void,
    out: *mut c_void,
    ret_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = sift_r3_pg_agg_range_test(in_p, schema, first, q, out, err);
        crate::common::finish_out(ret_out, err, res)
    }
}
#[derive(Debug)]
pub struct SiftR3RsAggTimeBoundZonesArgs<'a0> {
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub in_p: *const c_void,
    pub schema: *const c_void,
    pub first: *const c_int,
    pub params: *mut c_void,
    pub zones: *mut c_void,
    pub n: *mut c_int,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_rs_agg_time_bound_zones(
    SiftR3RsAggTimeBoundZonesArgs {
        spec,
        in_p,
        schema,
        first,
        params,
        zones,
        n,
        err,
    }: SiftR3RsAggTimeBoundZonesArgs<'_>,
) -> SiftStatus {
    unsafe {
        sift_r3_pg_agg_time_bound_zones(SiftR3PgAggTimeBoundZonesArgs {
            spec: spec.cast(),
            in_p,
            schema: schema.cast(),
            first,
            params,
            zones,
            n_io: n,
            err,
        })
    };
    err_status(err)
}
pub unsafe fn sift_r3_rs_map_dim_init_resid(
    m: *mut c_void,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = sift_r3_pg_map_dim_init_resid(m, err);
        crate::common::finish_out(out, err, res)
    }
}
#[derive(Debug)]
pub struct SiftR3RsMapDimOpenPgexprArgs<'a0> {
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub e: *mut c_void,
    pub vars: *mut c_void,
    pub nin: c_int,
    pub pin: *const c_void,
    pub cache_slot: *mut *mut *mut c_void,
    pub ncache: c_int,
    pub idx: c_int,
    pub owned_out: *mut bool,
    pub out: &'a0 mut *mut c_void,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_rs_map_dim_open_pgexpr(
    SiftR3RsMapDimOpenPgexprArgs {
        spec,
        e,
        vars,
        nin,
        pin,
        cache_slot,
        ncache,
        idx,
        owned_out,
        out,
        err,
    }: SiftR3RsMapDimOpenPgexprArgs<'_>,
) -> SiftStatus {
    unsafe {
        let res = sift_r3_pg_map_dim_open_pgexpr(SiftR3PgMapDimOpenPgexprArgs {
            spec,
            e,
            vars,
            nin,
            pin,
            cache_slot,
            ncache,
            idx,
            owned_out,
            err,
        });
        crate::common::finish_out(out, err, res)
    }
}
pub unsafe fn sift_r3_rs_preagg_stored_implied_preds(
    stored: *const c_void,
    base: *mut c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    pred: *const c_void,
    npred: c_int,
    out: &mut *mut sift_abi::PgBitmapset,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe {
        sift_r3_pg_preagg_stored_implied_preds(stored, base.cast(), schema.cast(), pred, npred, err)
    };
    unsafe { crate::common::finish_out(out, err, res) }
}
