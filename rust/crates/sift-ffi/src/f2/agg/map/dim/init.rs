//! Dimension initialization, lookup validation, joined expressions, and teardown
//! replacing `src/col/f2/agg/map_preagg_dim.c`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_pg_map_base_type, sift_pg_map_close_owned_pgexpr, sift_pg_map_host_schema,
    sift_pg_map_list_nth, sift_pg_map_month_expr_derive, sift_pg_map_month_expr_jexpr,
    sift_pg_map_month_invariant_derive, sift_pg_map_notnull_elem_var, sift_pg_map_on_const_true,
    sift_pg_map_pgexpr_of, sift_pg_map_pgexpr_vars, sift_pg_map_var_attno,
};
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::{
    SAGG_AVG, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM, SVEC_DATUM,
    SVEC_I64,
};
use sift_abi::pg::{DATEOID, TEXTOID, VARCHAROID};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_vec::{VEC_LEN, VEC_WORDS};

use super::jexpr::{add_attr_slot_ex, init_jexpr};
use super::{map_add_req_leaf_rs, map_select_in_pred_rs};
use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg2_planner_ffi::star_abi::{CSiftStarDim, SSC_INT, SSC_STR};
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::map_abi::{
    CMapDimCtx, CMapPreagg, CMapUnRun, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_PAY,
};
use crate::f2e_f2agg_ffi::map_helpers::map_key_bin;
use crate::f2e_f2agg_ffi::map_kmap_ffi::{
    kdim_attr_type_ok_rs, sift_agg_kmap_dim_keys_unique, sift_agg_map_dim_kmap_keys_ok,
    sift_agg_map_ldim_distinct_ok,
};
use crate::f2e_f2agg_ffi::preagg_dist::verify::sift_agg_preagg_dim_filter_ok;
use crate::guard::opt_slice;
use crate::plan_pg_ffi::agg2_qual::sift_agg_cells_month_key_ok;
use crate::r3_aex_ffi::agg_abi::{CSiftAggSpec, CSiftAggXDim};
use crate::r3_aex_ffi::agg_tail_ffi::sift_agg_rdim_shift_interval;
use crate::r3_aex_ffi::unnest_leaf_ffi::{sift_agg_month_unit_stride, sift_agg_shift_interval_ok};
use crate::r3_f2as_ffi::err_failed;

use crate::abi::SAGG_J_INNER_EQUI;
use crate::abi::SAGG_J_LEFT_EQUI;
use crate::abi::SAGG_SRC_ATTR;
#[allow(unused_imports)]
use crate::abi::consts::SAGG_J_RANGE_SMALL;
use crate::f2::agg::consts::SAGG_J_SEMI_EQUI;
use crate::f2::agg::consts::SAGG_SRC_DIM;
use crate::f2::agg::consts::SAGG_SRC_ELEM;
use crate::f2::agg::consts::SIFT_AGG_JOINED_DIM;
use crate::f2::storage::abi::consts::SIFT_VEC_ALIGN;
use crate::f2::storage::abi::consts::SIFT_VEC_PAD;

#[inline]
unsafe fn list_free(list: *mut c_void) {
    unsafe { crate::f2::storage::compact::exec_core::f2cv_vac_op::list_free(list) };
}

#[inline]
unsafe fn sift_agg_cells_attr_input_ok(col: *const CSiftAggCol) -> bool {
    unsafe { crate::unnest_pg::cells::sift_agg_cells_attr_input_ok(col) }
}

#[inline]
unsafe fn sift_agg_pgexpr_exec(node: *const c_void) -> bool {
    unsafe { crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_exec(node) }
}

#[inline]
pub(crate) unsafe fn sift_pg_map_cells_attr_input_ok(col: *const CSiftAggCol) -> bool {
    // SAFETY: non-throwing C helper.
    unsafe { sift_agg_cells_attr_input_ok(col) }
}

#[inline]
pub(crate) unsafe fn sift_pg_map_cells_month_key_ok(spec: *const CSiftAggSpec, idx: c_int) -> bool {
    // SAFETY: non-throwing C helper.
    unsafe { sift_agg_cells_month_key_ok(spec, idx) }
}

#[inline]
pub(crate) unsafe fn sift_pg_map_list_free(list: *mut c_void) {
    // SAFETY: non-throwing PG list free.
    unsafe { list_free(list) };
}

#[inline]
pub(super) unsafe fn sift_pg_map_pgexpr_exec(node: *const c_void) -> bool {
    // SAFETY: non-throwing C helper.
    unsafe { sift_agg_pgexpr_exec(node) }
}

/// Pure Rust equivalent of `sift_agg_map_notnull_col`.
///
/// # Safety
/// `spec` must be a valid `CSiftAggSpec` pointer.
pub(crate) unsafe fn map_notnull_col_rs(spec: *const CSiftAggSpec) -> c_int {
    // SAFETY: `spec` and `spec.ext` are valid.
    unsafe {
        let sr = &*spec;
        let x = &*sr.ext;
        let col = sift_pg_map_notnull_elem_var(x.elem_where);
        if col < 0 || col >= x.elem.ncols || x.elem.col_leaf[col as usize] < 0 {
            return -1;
        }
        for j in 0..(sr.naggs.max(0) as usize) {
            let a = &*sr.agg.add(j);
            if a.kind == SAGG_COUNT_STAR {
                continue;
            }
            if a.arg.src == SAGG_SRC_ELEM
                && a.arg.derive == 0
                && a.arg.slot == col
                && matches!(
                    a.kind,
                    SAGG_COUNT | SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX
                )
            {
                continue;
            }
            return -1;
        }
        col
    }
}

unsafe fn kdim_key_ok(
    u: &CMapUnRun,
    xd: &CSiftAggXDim,
    dim: &CSiftStarDim,
    d: usize,
    k: usize,
    is_elem_out: &mut bool,
) -> bool {
    if xd.kx[k] != 0 {
        return false;
    }
    // SAFETY: `u.pipe`, `u.cols`, and PG `getBaseType` calls are valid.
    unsafe {
        if xd.fsrc[k] == SAGG_SRC_ELEM {
            *is_elem_out = true;
            let ft = sift_pg_map_base_type(xd.ftype[k]);
            let kt = sift_pg_map_base_type(xd.ktype[k]);
            return xd.fslot[k] == 0
                && ft == TEXTOID
                && (kt == TEXTOID || kt == VARCHAROID)
                && dim.shape.kcls[k] == SSC_STR;
        }
        if xd.fsrc[k] == SAGG_SRC_ATTR
            && xd.fatt[k] > 0
            && kdim_attr_type_ok_rs(sift_pg_map_base_type(xd.ftype[k]))
            && kdim_attr_type_ok_rs(sift_pg_map_base_type(xd.ktype[k]))
        {
            let slot = (*u.pipe).fslot[d][k];
            let is_str = agg_class_for_oid(xd.ftype[k]) == SAGG_C_TEXT;
            *is_elem_out = false;
            if slot < 0 || slot >= u.ncols {
                return false;
            }
            let uc = &*u.cols.add(slot as usize);
            return uc.mask == 0
                && !uc.member
                && !uc.json
                && !uc.month
                && dim.shape.kcls[k] == if is_str { SSC_STR } else { SSC_INT };
        }
        false
    }
}

unsafe fn dim_kdim_ok(u: &CMapUnRun, d: usize, kdim_out: &mut c_int) -> bool {
    // SAFETY: `u.pipe` and `u.x` are valid.
    unsafe {
        let dim = &*(*u.pipe).dim[d].cast::<CSiftStarDim>();
        let xd = &(*u.x).dim[d];
        let mut e0 = false;
        let mut e1 = false;
        if *kdim_out >= 0
            || dim.dense
            || dim.shape.mode != SAGG_J_LEFT_EQUI
            || xd.nkeys != dim.shape.nkeys
            || (xd.nkeys != 1 && xd.nkeys != 2)
        {
            return false;
        }
        if !kdim_key_ok(u, xd, dim, d, 0, &mut e0) {
            return false;
        }
        if xd.nkeys == 1 {
            if !e0 {
                return false;
            }
        } else if !kdim_key_ok(u, xd, dim, d, 1, &mut e1) || e0 == e1 {
            return false;
        }
        *kdim_out = d as c_int;
        true
    }
}

unsafe fn dim_ok(
    m: *mut CMapPreagg,
    u: &CMapUnRun,
    d: usize,
    ldim_out: &mut c_int,
    kdim_out: &mut c_int,
    mdim_out: &mut c_int,
) -> bool {
    // SAFETY: `u.pipe`, `u.x`, `u.cols` are valid.
    unsafe {
        let p = &*u.pipe;
        let dim_p = p.dim[d];
        let xd = &(*u.x).dim[d];
        let slot = p.fslot[d][0];
        if dim_p.is_null()
            || !p.found[d].is_null()
            || p.nparts[d] > 1
            || !sift_pg_map_on_const_true((*u.x).on[d])
        {
            return false;
        }
        let dim = &*dim_p.cast::<CSiftStarDim>();
        if dim.shape.null_safe != 0
            || dim.shape.date_to_ts_mask != 0
            || dim.shape.dim_date_to_ts_mask != 0
        {
            return false;
        }
        if !(*m).list_ext.is_null()
            && d as c_int == (*(*m).list_ext).mapping_entity_dim
            && xd.mode == SAGG_J_INNER_EQUI
            && dim.shape.nkeys == 0
            && dim.nrows == 1
        {
            return true;
        }
        if xd.mode == SAGG_J_LEFT_EQUI && xd.npay > 0 && !xd.first_row && !xd.probed {
            return dim_kdim_ok(u, d, kdim_out);
        }
        if slot < 0 || slot >= u.ncols {
            return false;
        }
        let uc = &*u.cols.add(slot as usize);
        let special = uc.mask > 0 || uc.member || uc.json || uc.month;
        if !crate::f2e_f2agg_ffi::map_helpers::dim_keys_plain_slot_ok(
            dim_p,
            p.fslot[d].as_ptr(),
            slot,
            u.ncols,
            special,
        ) {
            return false;
        }
        if dim.shape.mode == SAGG_J_RANGE_SMALL {
            return true;
        }
        if xd.mode == SAGG_J_INNER_EQUI && (xd.npay > 0 || !dim.unique_keys) {
            if *ldim_out >= 0 {
                return false;
            }
            *ldim_out = d as c_int;
            return true;
        }
        if xd.npay != 0 || !(dim.unique_keys || dim.shape.mode == SAGG_J_SEMI_EQUI) {
            return false;
        }
        if !sift_agg_preagg_dim_filter_ok(
            dim_p,
            p.fslot[d].as_ptr(),
            slot,
            uc.leaf,
            u.ps.pred,
            u.ps.npred,
            false,
            (*m).fdims.as_mut_ptr().cast(),
            &mut (*m).nfdims,
        ) {
            return false;
        }
        if *mdim_out < 0 {
            *mdim_out = d as c_int;
        }
        true
    }
}

unsafe fn rdim_intervals_finite(dim: *const CSiftStarDim, iv_pay: c_int) -> bool {
    // SAFETY: `dim` is a valid `CSiftStarDim`.
    unsafe {
        let nr = (*dim).nrows;
        for r in 0..nr {
            let mut iv = [0u8; 16];
            if !sift_agg_rdim_shift_interval(dim.cast(), iv_pay, r, iv.as_mut_ptr().cast()) {
                continue;
            }
            if !sift_agg_shift_interval_ok(iv.as_ptr().cast()) {
                return false;
            }
        }
        true
    }
}

unsafe fn init_dim_vecs(
    u: &CMapUnRun,
    dim_idx: c_int,
    pay_used: u32,
    vecs: &mut [CSiftVec; SIFT_STAR_MAX_PAY],
    valids: &mut [*mut u64; SIFT_STAR_MAX_PAY],
) {
    // SAFETY: `u.x`, `u.pipe` valid; allocations use `host_alloc_in`.
    unsafe {
        let x = &*u.x;
        let npay = x.dim[dim_idx as usize]
            .npay
            .clamp(0, SIFT_STAR_MAX_PAY as c_int) as usize;
        for p in 0..npay {
            if ((pay_used >> p) & 1) == 0 {
                continue;
            }
            let ps = crate::r3_apv_ffi::pipe_ffi::exports::sift_agg_pipe_dim_slot(
                u.pipe.cast(),
                dim_idx,
                p as c_int,
            ) as usize;
            let vt = *(*u.pipe).r#type.add(ps);
            let width = crate::flip5_agg_exec::gather::sift_gather_width(vt);
            valids[p] =
                host_alloc_in(ptr::null_mut::<HostMemCtx>(), VEC_WORDS * 8, 8, true).cast::<u64>();
            let data = host_alloc_in(
                ptr::null_mut::<HostMemCtx>(),
                VEC_LEN * width + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            );
            let mut v = crate::f2e_f2agg_ffi::make_sift_vec(
                data,
                valids[p],
                0,
                false,
                true,
                vt,
                ptr::null(),
            );
            if vt == SVEC_DATUM {
                v.typid = x.dim[dim_idx as usize].ptype[p];
                v.typlen = *(*u.pipe).typlen.add(ps);
                v.typbyval = *(*u.pipe).typbyval.add(ps);
            }
            vecs[p] = v;
        }
    }
}

fn set_map_shifted_month(
    mr: &mut CMapPreagg,
    key_idx: c_int,
    leaf: c_int,
    iv_pay: c_int,
    const_iv: [u8; 16],
) {
    mr.month_key_idx = key_idx;
    mr.month_leaf = leaf;
    mr.cal_stride = sift_agg_month_unit_stride(mr.dim_ctx.month_unit);
    mr.cal_typid = DATEOID;
    mr.cal_date_source = true;
    mr.dim_ctx.month_shifted = true;
    mr.dim_ctx.month_iv_pay = iv_pay;
    mr.dim_ctx.month_const_iv = const_iv;
}

unsafe fn sort_in_vals(dc: &mut CMapDimCtx, p: &SiftColPred) {
    let nv = p.nvals.max(0) as usize;
    if nv == 0 {
        return;
    }
    // SAFETY: allocates in CurrentMemoryContext via `host_alloc_in` and reads `p.vals[..nv]`.
    unsafe {
        let mut tmp: Vec<i64> = opt_slice(p.vals, nv).iter().map(|v| v.v.i).collect();
        tmp.sort_unstable();
        tmp.dedup();
        let vals = host_alloc_in(ptr::null_mut::<HostMemCtx>(), nv * 8, 8, false).cast::<i64>();
        if vals.is_null() {
            return;
        }
        ptr::copy_nonoverlapping(tmp.as_ptr(), vals, tmp.len());
        dc.mem_in_nvals = tmp.len() as u32;
        dc.mem_in_vals = vals;
        dc.mem_nkeys = tmp.len() as u32;
        if !tmp.is_empty() {
            dc.mem_min = tmp[0];
            dc.mem_max = tmp[tmp.len() - 1];
        }
    }
}

/// Pure Rust equivalent of `sift_agg_map_dim_init` (`map_preagg_dim.c`).
///
/// # Safety
/// `m` and `err` must be valid pointers.
pub(crate) unsafe fn map_dim_init_rs(m: *mut CMapPreagg, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `m`, `m.u`, `m.spec` are valid.
    unsafe {
        let mr = &mut *m;
        let u = &*mr.u;
        let spec = &*mr.spec;
        let mut mdim: c_int = -1;
        mr.dim_ctx.ldim = -1;
        mr.dim_ctx.ldim_req = -1;
        mr.dim_ctx.mem_leaf = -1;
        mr.dim_ctx.mem_in_pred = -1;
        mr.dim_ctx.kdim = -1;
        mr.dim_ctx.kdim_elem_key = -1;
        mr.dim_ctx.kdim_attr_key = -1;
        mr.dim_ctx.kdim_req = -1;
        mr.dim_ctx.month_derive_idx = -1;
        mr.dim_ctx.month_jexpr_idx = -1;
        mr.dim_ctx.month_date_slot = -1;
        mr.dim_ctx.month_iv_pay = -1;

        let ndims = (*u.x).ndims.max(0) as usize;
        for d in 0..ndims {
            if !mr.list_ext.is_null() && d as c_int == (*mr.list_ext).dead_left_dim {
                continue;
            }
            let mut ldim = mr.dim_ctx.ldim;
            let mut kdim = mr.dim_ctx.kdim;
            let ok = dim_ok(m, u, d, &mut ldim, &mut kdim, &mut mdim);
            mr.dim_ctx.ldim = ldim;
            mr.dim_ctx.kdim = kdim;
            if !ok {
                return false;
            }
        }
        if mr.dim_ctx.kdim >= 0 {
            let kd = mr.dim_ctx.kdim as usize;
            let xd = &(*u.x).dim[kd];
            let dim = (*u.pipe).dim[kd].cast::<CSiftStarDim>();
            if mr.has_count_rows && !sift_agg_kmap_dim_keys_unique(dim) {
                return false;
            }
            for k in 0..(xd.nkeys.max(0) as usize) {
                if xd.fsrc[k] == SAGG_SRC_ELEM {
                    mr.dim_ctx.kdim_elem_key = k as c_int;
                } else {
                    mr.dim_ctx.kdim_attr_key = k as c_int;
                }
            }
            if mr.dim_ctx.kdim_attr_key >= 0 {
                let ak = mr.dim_ctx.kdim_attr_key as usize;
                let fslot = (*u.pipe).fslot[kd][ak] as usize;
                let is_str = agg_class_for_oid(xd.ftype[ak]) == SAGG_C_TEXT;
                let req =
                    map_add_req_leaf_rs(&mut mr.dim_ctx, (*u.cols.add(fslot)).leaf, is_str, false);
                if req < 0 {
                    return false;
                }
                mr.dim_ctx.kdim_req = req;
            }
        }
        let nkeys = spec.nkeys.clamp(0, SIFT_AGG_MAX_KEYS as c_int) as usize;
        for i in 0..nkeys {
            let k = &*spec.key.add(i);
            let bin = map_key_bin(mr.spec, i as c_int);
            if !bin.is_null() {
                let ks = *(*u.pipe).key_slot.add(i) as usize;
                mr.month_key_idx = i as c_int;
                mr.month_leaf = (*u.cols.add(ks)).leaf;
                mr.cal_stride = (*bin).stride_us;
                mr.cal_typid = k.typid;
                mr.cal_date_source = (*bin).date_source;
                break;
            }
            let mut iv_pay: c_int = -1;
            let mut const_iv = [0u8; 16];
            if k.derive > 0 {
                let didx = k.derive - 1;
                let matched = sift_pg_map_month_expr_derive(
                    mr.spec,
                    didx,
                    mr.range_dim,
                    &mut mr.dim_ctx.month_unit,
                    &mut iv_pay,
                    const_iv.as_mut_ptr(),
                    err,
                );
                if err_failed(err) {
                    return false;
                }
                if matched {
                    let dslot = *(*u.em.pgslot.add(didx as usize)).add(0);
                    if dslot < 0 || dslot >= u.ncols {
                        return false;
                    }
                    set_map_shifted_month(
                        mr,
                        i as c_int,
                        (*u.cols.add(dslot as usize)).leaf,
                        iv_pay,
                        const_iv,
                    );
                    mr.dim_ctx.month_derive_idx = didx;
                    mr.dim_ctx.month_date_slot = dslot;
                    let ds = dslot as usize;
                    **u.em.out.add(ds) = crate::f2e_f2agg_ffi::make_sift_vec(
                        *u.em.out_data.add(ds),
                        *u.em.out_valid.add(ds),
                        0,
                        false,
                        true,
                        SVEC_I64,
                        ptr::null(),
                    );
                    break;
                }
            }
            if k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == SIFT_AGG_JOINED_DIM {
                let mut date_rcol: c_int = -1;
                let matched = sift_pg_map_month_expr_jexpr(
                    mr.spec,
                    k.slot,
                    mr.range_dim,
                    &mut mr.dim_ctx.month_unit,
                    &mut date_rcol,
                    &mut iv_pay,
                    const_iv.as_mut_ptr(),
                    err,
                );
                if err_failed(err) {
                    return false;
                }
                if matched {
                    let dslot = (*u.pipe).rslot[date_rcol as usize];
                    if dslot < 0 || dslot >= u.ncols {
                        return false;
                    }
                    set_map_shifted_month(
                        mr,
                        i as c_int,
                        (*u.cols.add(dslot as usize)).leaf,
                        iv_pay,
                        const_iv,
                    );
                    mr.dim_ctx.month_in_jexpr = true;
                    mr.dim_ctx.month_jexpr_idx = k.slot;
                    break;
                }
            }
        }
        if mr.dim_ctx.month_shifted
            && mr.dim_ctx.month_iv_pay >= 0
            && (mr.range_dim < 0
                || !rdim_intervals_finite(
                    (*u.pipe).dim[mr.range_dim as usize].cast::<CSiftStarDim>(),
                    mr.dim_ctx.month_iv_pay,
                ))
        {
            return false;
        }
        if mr.dim_ctx.month_shifted && mr.dim_ctx.month_in_jexpr {
            mr.dim_ctx.shift_data = host_alloc_in(
                ptr::null_mut::<HostMemCtx>(),
                VEC_LEN * 8 + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            )
            .cast::<i64>();
            mr.dim_ctx.shift_valid =
                host_alloc_in(ptr::null_mut::<HostMemCtx>(), VEC_WORDS * 8, 8, true).cast::<u64>();
            mr.dim_ctx.shift_vec = crate::f2e_f2agg_ffi::make_sift_vec(
                mr.dim_ctx.shift_data.cast(),
                mr.dim_ctx.shift_valid,
                0,
                false,
                true,
                SVEC_I64,
                ptr::null(),
            );
        }
        for i in 0..nkeys {
            let k = &*spec.key.add(i);
            if k.derive == 0
                && k.src == SAGG_SRC_ATTR
                && !sift_pg_map_cells_month_key_ok(mr.spec, i as c_int)
                && !add_attr_slot_ex(m, *(*u.pipe).key_slot.add(i), k.typid, false)
            {
                return false;
            }
        }
        if !init_jexpr(m, err) || err_failed(err) {
            return false;
        }
        let mut resid_ok = false;
        let _ = crate::r3_f2as_ffi::agg_qual_dim::sift_r3_rs_map_dim_init_resid(
            m.cast(),
            &mut resid_ok,
            err,
        );
        if err_failed(err) || !resid_ok {
            return false;
        }
        if mr.dim_ctx.ldim >= 0 {
            let ld = mr.dim_ctx.ldim as usize;
            let fslot = (*u.pipe).fslot[ld][0] as usize;
            let ldim = (*u.pipe).dim[ld].cast::<CSiftStarDim>();
            if !ldim.is_null() && (*ldim).nrows > 0 && (*ldim).hull_min <= (*ldim).hull_max {
                mr.dim_ctx.ldim_has_bounds = true;
                mr.dim_ctx.ldim_min = (*ldim).hull_min;
                mr.dim_ctx.ldim_max = (*ldim).hull_max;
                mr.dim_ctx.ldim_nkeys = if (*ldim).ndistinct > 0 {
                    (*ldim).ndistinct
                } else {
                    (*ldim).nrows
                };
            }
            let lreq =
                map_add_req_leaf_rs(&mut mr.dim_ctx, (*u.cols.add(fslot)).leaf, false, false);
            if lreq < 0 {
                return false;
            }
            mr.dim_ctx.ldim_req = lreq;
            for i in 0..nkeys {
                let k = &*spec.key.add(i);
                if k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == mr.dim_ctx.ldim {
                    mr.dim_ctx.ldim_pay_used |= 1u32 << (k.slot as u32);
                }
            }
            if !sift_agg_map_ldim_distinct_ok(m) {
                return false;
            }
            init_dim_vecs(
                u,
                mr.dim_ctx.ldim,
                mr.dim_ctx.ldim_pay_used,
                &mut mr.dim_ctx.lvec,
                &mut mr.dim_ctx.lvalid,
            );
            mr.dim_ctx.has_mem_filter = true;
            mr.dim_ctx.mem_leaf = mr.dim_ctx.req[lreq as usize].raw_leaf;
            mr.dim_ctx.mem_has_bounds = mr.dim_ctx.ldim_has_bounds;
            mr.dim_ctx.mem_min = mr.dim_ctx.ldim_min;
            mr.dim_ctx.mem_max = mr.dim_ctx.ldim_max;
            mr.dim_ctx.mem_nkeys = mr.dim_ctx.ldim_nkeys;
        } else if mdim >= 0 {
            let md = mdim as usize;
            let fslot = (*u.pipe).fslot[md][0] as usize;
            let dim = (*u.pipe).dim[md].cast::<CSiftStarDim>();
            mr.dim_ctx.has_mem_filter = true;
            mr.dim_ctx.mem_leaf = (*u.cols.add(fslot)).leaf;
            if !dim.is_null() && (*dim).nrows > 0 && (*dim).hull_min <= (*dim).hull_max {
                mr.dim_ctx.mem_has_bounds = true;
                mr.dim_ctx.mem_min = (*dim).hull_min;
                mr.dim_ctx.mem_max = (*dim).hull_max;
                mr.dim_ctx.mem_nkeys = if (*dim).ndistinct > 0 {
                    (*dim).ndistinct
                } else {
                    (*dim).nrows
                };
            }
        } else if !u.host.is_null() {
            let mut first_dummy: *const c_int = ptr::null();
            let schema = sift_pg_map_host_schema(u.host, u.table, false, &mut first_dummy, err);
            if err_failed(err) {
                return false;
            }
            if !schema.is_null()
                && map_select_in_pred_rs(m, (*schema).cols.cast::<SiftColDef>(), (*schema).ncols)
                    >= 0
            {
                let p = &*u.ps.pred.add(mr.dim_ctx.mem_in_pred as usize);
                sort_in_vals(&mut mr.dim_ctx, p);
            }
        }
        if mr.dim_ctx.kdim >= 0 {
            let npay = (*u.x).dim[mr.dim_ctx.kdim as usize].npay;
            for i in 0..nkeys {
                let k = &*spec.key.add(i);
                if k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == mr.dim_ctx.kdim {
                    if k.slot < 0 || k.slot >= SIFT_STAR_MAX_PAY as c_int || k.slot >= npay {
                        return false;
                    }
                    mr.dim_ctx.kdim_pay_used |= 1u32 << (k.slot as u32);
                }
            }
            if mr.has_count_rows && !sift_agg_map_dim_kmap_keys_ok(m) {
                return false;
            }
            init_dim_vecs(
                u,
                mr.dim_ctx.kdim,
                mr.dim_ctx.kdim_pay_used,
                &mut mr.dim_ctx.kvec,
                &mut mr.dim_ctx.kvalid,
            );
        }
        true
    }
}

/// Pure Rust equivalent of `sift_agg_map_dim_close` (`map_preagg_dim.c`).
///
/// # Safety
/// `m` must be a valid `CMapPreagg` pointer.
pub(crate) unsafe fn map_dim_close_rs(m: *mut CMapPreagg) {
    // SAFETY: `m` is valid.
    unsafe {
        let dc = &mut (*m).dim_ctx;
        for j in 0..(dc.njexpr.clamp(0, SIFT_AGG_MAX_KEYS as c_int) as usize) {
            if dc.jexpr[j].owned && !dc.jexpr[j].pg.is_null() {
                sift_pg_map_close_owned_pgexpr(dc.jexpr[j].pg);
                dc.jexpr[j].pg = ptr::null_mut();
            }
        }
        for j in 0..(dc.nresid.clamp(0, SIFT_AGG_MAX_KEYS as c_int) as usize) {
            if dc.resid[j].owned && !dc.resid[j].pg.is_null() {
                sift_pg_map_close_owned_pgexpr(dc.resid[j].pg);
                dc.resid[j].pg = ptr::null_mut();
            }
        }
    }
}
