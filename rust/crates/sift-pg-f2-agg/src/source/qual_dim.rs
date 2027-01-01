use crate::common::{err_failed, err_status};
use crate::consts::{MJ_SRC_ATTR, MJ_SRC_KDIM, MJ_SRC_LDIM};
use crate::leaf::pg::{sift_f2as_pg_agg_dyn_preds, sift_f2as_pg_pgexpr_eval, sift_f2as_pg_scan_set_dyn_preds};
use crate::map::abi::CMapPreagg;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::{CSiftVec, abi::vec::CSiftBatchSel, shared::sys::crt_expr_eval::CSiftAggPgExpr};
pub unsafe fn sift_r3_rs_agg_dyn_preds(
    spec: *const sift_abi::handles::SiftAggSpec,
    host: *mut c_void,
    n: &mut c_int,
    out: *mut *const c_void,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let _res = sift_f2as_pg_agg_dyn_preds(spec, host, n, err);
        crate::common::write_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_set_dyn(
    scan: *mut sift_abi::HostIndexScan,
    spec: *const sift_abi::handles::SiftAggSpec,
    index: *mut HostRel,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut ndyn = 0;
        let dyn_p = sift_f2as_pg_agg_dyn_preds(spec, index.cast(), &mut ndyn, err);
        if !err_failed(err) && ndyn > 0 {
            sift_f2as_pg_scan_set_dyn_preds(scan, dyn_p, ndyn, err);
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_map_dim_eval_resid(
    state: &mut CMapPreagg<'_>,
    batch: *mut CSiftBatchSel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let em_out = (*state.run.raw()).em.out;
        let dc = &raw mut state.dim_ctx;
        let n_raw = (*batch).n_raw;
        let nw = (n_raw as usize).div_ceil(64);
        for j in 0..(*dc).nresid.max(0) as usize {
            if (*batch).n_active == 0 {
                break;
            }
            let mr = &(*dc).resid[j];
            let pg = mr.pg;
            let mut inv = [core::ptr::null::<CSiftVec>(); 256];
            for (c, v) in inv.iter_mut().enumerate().take(mr.nin.max(0) as usize) {
                let p = mr.pay[c] as usize;
                *v = match mr.src_kind[c] {
                    MJ_SRC_ATTR => *em_out.add(p),
                    MJ_SRC_LDIM => &raw const (*dc).lvec[p],
                    MJ_SRC_KDIM => &raw const (*dc).kvec[p],
                    _ => &raw const state.ev[0],
                };
            }
            crate::common::call_eb(|eb| sift_f2as_pg_pgexpr_eval(pg, inv.as_ptr(), batch.cast(), eb))?;
            let batch = &mut *batch;
            let expr = &*pg.cast::<CSiftAggPgExpr>();
            let mut active = 0u16;
            for (w, keep) in batch.mask[..nw].iter_mut().enumerate() {
                let mut bits = *keep;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let r = w * 64 + bit;
                    if expr.isnull[r] || expr.vals[r] == 0 {
                        *keep &= !(1u64 << bit);
                    }
                }
                active += keep.count_ones() as u16;
            }
            batch.n_active = active;
            batch.all_active = active == n_raw;
        }
    }
    Ok(())
}
use crate::proj::qual_store::{
    sift_r3_pg_agg_range_test, sift_r3_pg_agg_time_bound_zones, sift_r3_pg_preagg_stored_implied_preds,
};
pub unsafe fn sift_r3_rs_agg_range_test(
    in_p: *const c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    first: *const c_int,
    q: *const c_void,
    out: *mut c_void,
    ret_out: &mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let res = sift_r3_pg_agg_range_test(in_p, schema, first, q, out, err);
        crate::common::write_out(ret_out, err, res)
    }
}
pub unsafe fn sift_r3_rs_agg_time_bound_zones(
    spec: *const sift_abi::handles::SiftAggSpec,
    in_p: *const c_void,
    schema: *const c_void,
    first: *const c_int,
    params: *mut c_void,
    zones: *mut c_void,
    n: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_agg_time_bound_zones(spec.cast(), in_p, schema.cast(), first, params, zones, n, err) };
    err_status(err)
}
pub unsafe fn sift_r3_rs_preagg_stored_implied_preds(
    stored: *const c_void,
    base: *mut c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    pred: *const c_void,
    npred: c_int,
    out: &mut *mut sift_abi::PgBitmapset,
    err: &mut SiftErrBuf,
) {
    let res = unsafe { sift_r3_pg_preagg_stored_implied_preds(stored, base.cast(), schema.cast(), pred, npred, err) };
    unsafe { crate::common::write_out(out, err, res) }
}
