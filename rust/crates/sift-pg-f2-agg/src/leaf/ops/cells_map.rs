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
    *out = super::preagg_direct::group_acc_of_f64_sum(hi, lo, n);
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
        let pb = &*pb.as_ptr().cast::<crate::preagg::core::abi::CPartBind>();
        out.n = pm.count_nonnull as i64;
        if pm.count_nonnull == 0 {
            return true;
        }
        let lin = &opt_slice(pb.agg, j as usize + 1)[j as usize].lin;
        let i_u = pm.u.i;
        if !sift_pg_agg_exec::group::cube_approx::sift_agg_linear_fits(ptr::from_ref(lin).cast(), i_u.min_i, i_u.max_i)
        {
            return false;
        }
        let mut sum = sift_pg_agg_exec::abi::vec::CSiftI128 { lo: 0, hi: 0 };
        let raw_sum = sift_pg_agg_exec::abi::vec::CSiftI128 { lo: i_u.sum_lo as u64, hi: i_u.sum_hi };
        if !sift_pg_agg_exec::group::cube_approx::sift_agg_linear_sum(
            ptr::from_ref(lin).cast(),
            raw_sum,
            pm.count_nonnull as i64,
            &raw mut sum,
        ) {
            return false;
        }
        out.v0 = sum.lo;
        out.v1 = sum.hi;
        true
    }
}
pub(crate) fn sift_f2e_pg_cells_cond_lookup(
    pb: &HostPreaggBlock,
    granule: u32,
    cell_idx: u32,
    sidx: u16,
    rc: &mut u64,
    meas: &mut CSiftPreaggMeasure,
) -> bool {
    unsafe {
        let pb = &*pb.as_ptr().cast::<crate::preagg::core::abi::CPartBind>();
        let hit = sift_pg_f2_scope::preagg::cond_io::sift_preagg_cond_lookup(
            pb.cond.cast::<sift_pg_f2_scope::preagg::cond_io::SiftPreaggCondPart>().as_ref(),
            pb.cube as u16,
            granule,
            cell_idx,
            sidx,
        );
        if let Some(entry) = hit.as_ref() {
            *rc = entry.row_count;
            *meas = ptr::read((&raw const entry.meas).cast::<CSiftPreaggMeasure>());
            true
        } else {
            false
        }
    }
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
    unsafe {
        let pb = &*pb.as_ptr().cast::<crate::preagg::core::abi::CPartBind>();
        *mult_out = crate::preagg::scope::sift_agg_preagg_scope_cell_mult(
            Some(&pb.scope),
            Some(cd),
            Some(&pb.dict),
            Some(&*ptr::from_ref(grp).cast::<crate::preagg::scope::CSiftPreaggGroupHdr>()),
        );
    }
    true
}
pub(crate) fn sift_f2e_pg_cells_scope_scale(
    pa: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    acc: &mut Acc,
    mult: u32,
) -> bool {
    unsafe {
        let pb = &*pb.as_ptr().cast::<crate::preagg::core::abi::CPartBind>();
        let pa = &*pa.as_ptr().cast::<crate::preagg::core::abi::CSiftAggPreagg>();
        crate::preagg::scope::sift_agg_preagg_scope_scale_cell(
            Some(&pb.scope),
            &*ptr::from_ref(super::preagg_direct::agg_preagg_spec(pa)).cast(),
            acc,
            mult,
        )
    }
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
        if !sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_one_pass(star.cast()) {
            return false;
        }
        for (d, slot) in dims_out[..nd.max(0) as usize].iter_mut().enumerate() {
            let dt = sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_dim_try(star.cast(), d as c_int);
            if dt.is_null() {
                return false;
            }
            *slot = dt.cast();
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
    unsafe {
        let mut pr: sift_pg_agg_plan::plan::abi::star::CSiftStarProbe = sift_pg_base::zero::FromZeros::new_zeroed();
        pr.n = n;
        pr.active = active;
        for k in 0..(nkeys.max(0) as usize) {
            pr.key[k] = core::ptr::from_ref(&opt_slice(kvecs, k + 1)[k]).cast();
        }
        let mut cur: sift_pg_agg_plan::plan::abi::star::CSiftStarCursor = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut fi = [0u16; sift_abi::agg::SIFT_VEC_LEN];
        let mut mr = [0u32; sift_abi::agg::SIFT_VEC_LEN];
        let dim_ref = dim.cast::<sift_pg_agg_abi::plan_star::CSiftStarDim>().as_ref();
        sift_pg_agg_plan::plan::star::probe_batch::sift_star_cursor_init(dim_ref, Some(&mut cur));
        loop {
            let nm = sift_pg_agg_plan::plan::star::probe_batch::sift_star_expand(
                dim_ref,
                Some(&pr),
                ptr::null(),
                Some(&mut cur),
                fi.as_mut_ptr(),
                mr.as_mut_ptr(),
                sift_abi::agg::SIFT_VEC_LEN as u32,
            );
            if nm == 0 {
                break;
            }
            cb(cb_arg, nm, fi.as_ptr(), mr.as_ptr());
        }
        sift_pg_agg_plan::plan::star::probe_batch::sift_star_cursor_free(Some(&mut cur));
    }
}
