use crate::leaf::preaggregate;
use crate::preagg::cells::{CCellsAggInfo, CSiftPreaggMeasure};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostPreaggBlock;
use sift_abi::acc::Acc;
use sift_abi::handles::SiftAggPreagg;
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf::primitives;
use sift_pg_f2_storage::storage::leaf::{pg_chunk_cx, pg_mcxt_alloc, pg_pfree};
pub(crate) fn sift_f2e_pg_cells_f64_sum_acc(hi: f64, lo: f64, n: i64, out: &mut Acc) {
    unsafe { preaggregate::GroupAccOfF64Sum::new(hi, lo, n, ptr::from_mut(out).cast()).query() };
}
pub(crate) fn sift_f2e_pg_cells_agg_info(pa: &SiftAggPreagg, pb: &HostPreaggBlock, j: c_int, out: &mut CCellsAggInfo) {
    let a = unsafe { preaggregate::AggClass::new(3, j, pa.as_ptr().cast(), pb.as_ptr().cast()).query() };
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
pub(crate) fn sift_f2e_pg_cells_line_acc(
    pb: &HostPreaggBlock,
    j: c_int,
    pm: &CSiftPreaggMeasure,
    out: &mut Acc,
) -> bool {
    unsafe {
        preaggregate::AggLinearFits::new(
            j,
            pb.as_ptr().cast(),
            ptr::from_ref(pm).cast_mut().cast(),
            ptr::from_mut(out).cast(),
        )
        .query()
    }
    .flag0
}
pub(crate) fn sift_f2e_pg_cells_cond_lookup(
    pb: &HostPreaggBlock,
    granule: u32,
    cell_idx: u32,
    sidx: u16,
    rc: &mut u64,
    meas: &mut CSiftPreaggMeasure,
) -> bool {
    let a = unsafe {
        preaggregate::PreaggCondLookup::new(
            granule,
            cell_idx,
            u32::from(sidx),
            pb.as_ptr().cast(),
            ptr::from_mut(meas).cast(),
        )
        .query()
    };
    if a.flag0 {
        *rc = a.value0;
    }
    a.flag0
}
pub(crate) fn sift_f2e_pg_cells_kb_bin_key(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    i: c_int,
    vec: &mut CSiftVec,
) -> Result<(), SiftError> {
    let mut a = preaggregate::AggKeyBin::new(i, pa.as_ptr().cast(), pb.as_ptr().cast(), ptr::from_mut(vec).cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_f2e_pg_cells_ensure_fold_bufs(
    pa: &SiftAggPreagg,
    need: u32,
    naggs: c_int,
    cells_out: &mut *mut c_int,
    acc_out: &mut *mut Acc,
) -> Result<(), SiftError> {
    let pa = pa.as_ptr().cast();
    unsafe {
        let mut a0 = preaggregate::Spec { arg0: pa, ..Default::default() };
        pg_try(|eb| a0.call(eb))?;
        let mut a2 = preaggregate::Vec::new(pa);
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
            let mut fc = preaggregate::FoldCells::new(pa.cast(), nc.cast(), na.cast(), ncap);
            pg_try(|eb| fc.call(eb))?;
            primitives::Lengthof::new(6, 1).query();
        }
        *cells_out = fold_cells;
        *acc_out = fold_acc;
        Ok(())
    }
}
pub(crate) fn sift_f2e_pg_cells_scope_mult_scale<G>(
    _pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    cd: &CSiftPreaggCubeDesc,
    grp: &G,
    mult_out: &mut u32,
) -> bool {
    let a = unsafe {
        preaggregate::AggPreaggScopeCellMult::new(
            pb.as_ptr().cast(),
            ptr::from_ref(cd).cast_mut().cast(),
            ptr::from_ref(grp).cast_mut().cast(),
        )
        .query()
    };
    *mult_out = a.value0 as u32;
    true
}
pub(crate) fn sift_f2e_pg_cells_scope_scale(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    acc: &mut Acc,
    mult: u32,
) -> bool {
    unsafe {
        preaggregate::AggPreaggScopeScaleCell::new(
            mult,
            pb.as_ptr().cast(),
            pa.as_ptr().cast(),
            ptr::from_mut(acc).cast(),
        )
        .query()
    }
    .flag0
}
pub(crate) fn sift_f2e_pg_cells_star_open(
    pa: &SiftAggPreagg,
    dims_out: &mut [*const c_void],
    ndims_out: &mut c_int,
) -> bool {
    unsafe {
        let a0 = preaggregate::Spec { arg0: pa.as_ptr().cast(), ..Default::default() }.query();
        let nd = a0.index2;
        *ndims_out = nd;
        let star = a0.arg3;
        if star.is_null() {
            return false;
        }
        let op = preaggregate::AggStarOnePass::new(star).query();
        if !op.flag0 {
            return false;
        }
        for (d, slot) in dims_out[..nd.max(0) as usize].iter_mut().enumerate() {
            let dt = preaggregate::AggStarDimTry::new(d as c_int, star.cast()).query();
            if dt.arg0.is_null() {
                return false;
            }
            *slot = dt.arg0;
        }
        true
    }
}
pub(crate) fn sift_f2e_pg_cells_star_dim_info(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    d: c_int,
    mode: &mut u32,
    nk: &mut c_int,
    kd: &mut [c_int],
) {
    unsafe {
        let a = preaggregate::StarKeyDim::new(8, d, pa.as_ptr().cast(), pb.as_ptr().cast()).query();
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
        preaggregate::StarCursorInit::new(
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
