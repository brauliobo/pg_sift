use crate::common::call_eb;
use crate::consts::{MJ_SRC_ATTR, MJ_SRC_KDIM, MJ_SRC_LDIM};
use crate::leaf::pg::{sift_f2as_pg_agg_dyn_preds, sift_f2as_pg_pgexpr_eval, sift_f2as_pg_scan_set_dyn_preds};
use crate::map::abi::CMapPreagg;
use sift_abi::HostRel;
use sift_pg_agg_exec::{CSiftVec, abi::vec::CSiftBatchSel, shared::sys::crt_expr_eval::CSiftAggPgExpr};
pub(crate) unsafe fn sift_r3_rs_agg_scan_set_dyn(
    scan: &sift_abi::HostIndexScan,
    spec: &sift_abi::handles::SiftAggSpec,
    index: &HostRel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut ndyn = 0;
        let dyn_p = sift_f2as_pg_agg_dyn_preds(spec, index.as_ptr().cast(), &mut ndyn)?;
        if ndyn > 0 {
            call_eb(|eb| sift_f2as_pg_scan_set_dyn_preds(scan.as_ptr(), dyn_p, ndyn, eb))?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_r3_rs_map_dim_eval_resid(
    state: &mut CMapPreagg<'_>,
    batch: &mut CSiftBatchSel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let em_out = (*state.run.raw()).em.out;
        let dc = &raw mut state.dim_ctx;
        let n_raw = batch.n_raw;
        let nw = (n_raw as usize).div_ceil(64);
        for j in 0..(*dc).nresid.max(0) as usize {
            if batch.n_active == 0 {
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
            crate::common::call_eb(|eb| sift_f2as_pg_pgexpr_eval(pg, &mut inv, core::ptr::from_mut(batch).cast(), eb))?;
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
