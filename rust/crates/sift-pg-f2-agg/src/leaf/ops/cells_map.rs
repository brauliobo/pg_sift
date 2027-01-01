use crate::preagg::cells::{CCellsAggInfo, CSiftPreaggMeasure};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;

use sift_abi::acc::Acc;
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_chunk_cx, pg_mcxt_alloc, pg_pfree};
pub(crate) unsafe fn sift_f2e_pg_cells_f64_sum_acc(hi: f64, lo: f64, n: i64, out: *mut Acc) {
    let _a = unsafe { leaf::preaggregate::GroupAccOfF64Sum::new(hi, lo, n, out.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_cells_agg_info(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    j: c_int,
    out: *mut CCellsAggInfo,
) {
    unsafe {
        let pb_m = pb.cast_mut();
        let a = leaf::preaggregate::AggClass::new(3, j, pa.cast_mut(), pb_m.cast()).query();

        *out = CCellsAggInfo {
            src: a.oid1,
            idx: a.index3,
            dist_kind: a.oid4 as u8,
            linear: a.flag0,
            agg_kind: a.oid0,
            arg_typid: a.oid2,
            arg_scale: a.value1 as c_int,
            arg_class: a.oid3,
        };
    }
}
pub(crate) unsafe fn sift_f2e_pg_cells_line_acc(
    pb: *const sift_abi::HostPreaggBlock,
    j: c_int,
    pm: *const CSiftPreaggMeasure,
    out: *mut Acc,
) -> bool {
    let (pb_m, pm_m) = (pb.cast_mut(), pm.cast_mut());
    let a = unsafe { leaf::preaggregate::AggLinearFits::new(j, pb_m.cast(), pm_m.cast(), out.cast()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_f2e_pg_cells_cond_lookup(
    pb: *const sift_abi::HostPreaggBlock,
    granule: u32,
    cell_idx: u32,
    sidx: u16,
    rc: &mut u64,
    meas: *mut CSiftPreaggMeasure,
) -> bool {
    let pb_m = pb.cast_mut();
    let a = unsafe {
        leaf::preaggregate::PreaggCondLookup::new(granule, cell_idx, u32::from(sidx), pb_m.cast(), meas.cast()).query()
    };
    if a.flag0 {
        *rc = a.value0;
    }
    a.flag0
}
pub(crate) unsafe fn sift_f2e_pg_cells_kb_bin_key(
    pa: *mut c_void,
    pb: *const sift_abi::HostPreaggBlock,
    i: c_int,
    vec: *mut CSiftVec,
) -> Result<(), SiftError> {
    let pb_m = pb.cast_mut();
    let mut a = leaf::preaggregate::AggKeyBin::new(i, pa.cast(), pb_m.cast(), vec.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_f2e_pg_cells_ensure_fold_bufs(
    pa: *mut c_void,
    need: u32,
    naggs: c_int,
    cells_out: &mut *mut c_int,
    acc_out: &mut *mut Acc,
) -> Result<(), SiftError> {
    unsafe {
        let mut a0 = leaf::preaggregate::Spec { arg0: pa, ..Default::default() };
        pg_try(|eb| a0.call(eb))?;
        let mut a2 = leaf::preaggregate::Vec::new(pa);
        pg_try(|eb| a2.call(eb))?;
        let fold_cap = a0.index3 as u32;
        let mut fold_cells: *mut c_int = a2.arg6.cast();
        let mut fold_acc: *mut Acc = a2.arg7.cast();
        if need > fold_cap {
            let owner = pg_chunk_cx(pa.cast());
            let ncap = need.max(fold_cap.saturating_mul(2));
            let alloc = |bytes: usize| {
                pg_mcxt_alloc(owner.as_ref(), bytes, 0, false).map(|data| data.into_raw().cast::<core::ffi::c_void>())
            };
            let nc = alloc((ncap as usize) * size_of::<c_int>())?;
            let na = alloc((ncap as usize) * (naggs.max(1) as usize) * size_of::<Acc>())?;
            pg_pfree(fold_cells);
            pg_pfree(fold_acc);
            fold_cells = nc.cast();
            fold_acc = na.cast();
            let mut fc = leaf::preaggregate::FoldCells::new(pa.cast(), nc.cast(), na.cast(), ncap);
            pg_try(|eb| fc.call(eb))?;
            leaf::primitives::Lengthof::new(6, 1).query();
        }
        *cells_out = fold_cells;
        *acc_out = fold_acc;
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2e_pg_cells_scope_mult_scale<G>(
    _pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const G,
    mult_out: &mut u32,
) -> bool {
    let (pb_m, cd_m, grp_m) = (pb.cast_mut(), cd.cast_mut(), grp.cast_mut());
    let a = unsafe { leaf::preaggregate::AggPreaggScopeCellMult::new(pb_m.cast(), cd_m.cast(), grp_m.cast()).query() };
    *mult_out = a.value0 as u32;
    true
}
pub(crate) unsafe fn sift_f2e_pg_cells_scope_scale(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    acc: *mut Acc,
    mult: u32,
) -> bool {
    let (pb_m, pa_m) = (pb.cast_mut(), pa.cast_mut());
    let a =
        unsafe { leaf::preaggregate::AggPreaggScopeScaleCell::new(mult, pb_m.cast(), pa_m.cast(), acc.cast()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_f2e_pg_cells_star_open(
    pa: *const c_void,
    dims_out: *mut *const c_void,
    ndims_out: &mut c_int,
) -> bool {
    unsafe {
        let a0 = leaf::preaggregate::Spec { arg0: pa.cast_mut(), ..Default::default() }.query();
        let nd = a0.index2;
        *ndims_out = nd;
        let star = a0.arg3;
        if star.is_null() {
            return false;
        }
        let op = leaf::preaggregate::AggStarOnePass::new(star).query();
        if !op.flag0 {
            return false;
        }
        let out_sl = opt_slice_mut(dims_out, nd.max(0) as usize);
        for (d, slot) in out_sl.iter_mut().enumerate() {
            let dt = leaf::preaggregate::AggStarDimTry::new(d as c_int, star.cast()).query();
            if dt.arg0.is_null() {
                return false;
            }
            *slot = dt.arg0;
        }
        true
    }
}
pub(crate) unsafe fn sift_f2e_pg_cells_star_dim_info(
    pa: *const c_void,
    pb: *const sift_abi::HostPreaggBlock,
    d: c_int,
    mode: &mut u32,
    nk: &mut c_int,
    kd: &mut [c_int],
) {
    unsafe {
        let pb_m = pb.cast_mut();
        let a = leaf::preaggregate::StarKeyDim::new(8, d, pa.cast_mut(), pb_m.cast()).query();
        *mode = a.oid0;
        *nk = a.index0;
        let n = a.index0.max(0) as usize;
        let src: *const c_int = a.arg0.cast();
        kd[..n].copy_from_slice(opt_slice(src, n));
    }
}
pub(crate) unsafe fn sift_f2e_pg_cells_star_expand_all(
    dim: *const c_void,
    n: u16,
    active: *const u64,
    nkeys: c_int,
    kvecs: *const CSiftVec,
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u16, *const u32),
    cb_arg: *mut c_void,
) {
    let (dim_m, act_m, kv_m) = (dim.cast_mut(), active.cast_mut(), kvecs.cast_mut());
    let _a = unsafe {
        leaf::preaggregate::StarCursorInit::new(
            u32::from(n),
            nkeys,
            dim_m.cast(),
            act_m.cast(),
            kv_m.cast(),
            core::ptr::with_exposed_provenance_mut(cb as usize),
            cb_arg,
        )
        .query()
    };
}
