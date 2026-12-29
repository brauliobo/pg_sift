use super::{
    CMapCubeCoverage, CMapEnumBindCtx, MapEnumBindRsArgs, MapPlanMatchCubesRsArgs,
    map_enum_bind_rs, map_plan_match_cubes_rs,
};
use crate::common::{err_failed, finish_out};
use crate::consts::{
    SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JOINED_DIM, SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH,
    SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_WEEK, SIFT_DATEBIN_YEAR, SVD_PG_EXPR,
};
pub(crate) use crate::leaf::ops::{
    sift_pg_map_elem_cells_ok_f2, sift_pg_map_elem_eval_open, sift_pg_map_family_meta_read,
    sift_pg_map_quals_cal_aligned, sift_pg_map_quals_varattnos,
};
use crate::map::abi::{
    CMapBind, CMapBindLayout, CMapFamilyMeta, CMapPreagg, CMapPreaggCubeStats, CMapPreaggIndexSpec,
    CMapPreaggStored, SIFT_PREAGG_MAX_CUBES,
};
use crate::map::dim::init::{
    SiftPgMapMonthExprJexprArgs, map_notnull_col_rs, sift_pg_map_cells_attr_input_ok,
    sift_pg_map_cells_month_key_ok, sift_pg_map_host_schema, sift_pg_map_list_free,
    sift_pg_map_list_nth, sift_pg_map_month_expr_derive, sift_pg_map_month_expr_jexpr,
    sift_pg_map_month_invariant_derive, sift_pg_map_pgexpr_vars, sift_pg_map_var_attno,
};
use crate::map::emit::part::sift_pg_map_list_len;
use crate::map::kmap::{CSiftAggPgItem, sift_agg_pgexpr_item};
use crate::map_helpers::{
    map_any_month_dim, map_key_bin, map_vatt_is_json, map_vatt_leaf, preagg_day_dim_for_col,
    preagg_is_month_dim_for_col,
};
use crate::preagg::dist::sift_agg_preagg_find_dim_kind;
use crate::preagg::elem::dicts::{
    sift_agg_preagg_find_dim, sift_agg_preagg_find_meas, sift_agg_preagg_fn_map,
    sift_agg_preagg_fn_ok,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_C_TEXT, SAGG_COUNT_DISTINCT, SVEC_STRVIEW};
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::contract_emit::{
    PlanMapAgg, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, agg_class_for_oid,
};
use sift_f2_agg::preagg::source_rank::{
    SingleKeyMapAgg, SingleKeyMapRef, classify_single_key_map_query,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::filter_eval::CSiftClause;
use sift_pg_base::abi::consts::{SAGG_J_RANGE_SMALL, SPO_IS_NULL, SPO_NOT_NULL};
use sift_pg_base::abi::{SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::consts::{
    SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, SIFT_PREAGG_RAW_ROW_ELEMS,
};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
const SIFT_DATEBIN_HOUR: i64 = 3_600_000_000;
const SIFT_DATEBIN_MINUTE: i64 = 60_000_000;
#[inline]
unsafe fn sift_agg_elem_filter_only(
    spec: *const CSiftAggSpec,
    eev: *const sift_abi::handles::SiftAggElemEval,
) -> u64 {
    unsafe { sift_pg_agg_plan::plan::unnest::cells::vqual::sift_agg_elem_filter_only(spec, eev) }
}
#[inline]
unsafe fn sift_agg_dist_notnull_elem(spec: *const CSiftAggSpec, fclause: c_int) -> c_int {
    unsafe { sift_pg_agg_plan::plan::unnest::cells::sift_agg_dist_notnull_elem(spec, fclause) }
}
#[inline]
pub(crate) unsafe fn sift_pg_map_elem_filter_only(
    spec: *const CSiftAggSpec,
    eev: *const sift_abi::handles::SiftAggElemEval,
) -> u64 {
    unsafe { sift_agg_elem_filter_only(spec, eev) }
}
#[inline]
pub(crate) unsafe fn sift_pg_map_dist_notnull_elem(
    spec: *const CSiftAggSpec,
    fclause: c_int,
) -> c_int {
    unsafe { sift_agg_dist_notnull_elem(spec, fclause) }
}
#[inline]
pub(crate) fn map_physical_cost(
    cube_bytes: f64,
    est_cells: f64,
    uncovered_rows: f64,
    fallback_work: f64,
    cell_size: u32,
    ndims: u8,
) -> f64 {
    let (io_work, base_work) = (cube_bytes / 144.0, uncovered_rows + fallback_work);
    let tie_break = f64::from(ndims) * 0.01 + f64::from(cell_size) * 0.0001;
    let empty_pen = if cube_bytes <= 0.0 && est_cells <= 0.0 {
        1e12
    } else {
        0.0
    };
    empty_pen + base_work + io_work + est_cells + tie_break
}
#[inline]
pub(crate) fn map_fallback_work(
    uncovered_nf_preds: c_int,
    elem_only: bool,
    extra_checks: c_int,
    gran_rows: f64,
) -> f64 {
    f64::from(uncovered_nf_preds) * (gran_rows * 0.25)
        + if elem_only { gran_rows * 0.5 } else { 0.0 }
        + f64::from(extra_checks) * (gran_rows * 0.02)
}
pub(crate) unsafe fn map_cube_time_grain(
    cd: &CSiftPreaggCubeDesc,
    schema: *const CSiftColSchema,
) -> u8 {
    unsafe {
        let mut finest = 0u8;
        for d in 0..(cd.ndims as usize) {
            let kind = cd.dim_kind[d];
            let g = if kind == 4 {
                3
            } else if kind == SIFT_PDIM_INT64 && !schema.is_null() {
                let sr = &*schema;
                if c_int::from(cd.dim_leaf[d]) < sr.ncols {
                    let ct = (*sr.cols.cast::<SiftColDef>().add(cd.dim_leaf[d] as usize)).col_type;
                    if ct == SIFT_COLT_DATE {
                        5
                    } else if ct == SIFT_COLT_TIMESTAMP || ct == SIFT_COLT_TIMESTAMPTZ {
                        8
                    } else {
                        0
                    }
                } else {
                    0
                }
            } else {
                match crate::common::preagg_trunc_stride(kind) {
                    SIFT_DATEBIN_YEAR => 1,
                    SIFT_DATEBIN_QUARTER => 2,
                    SIFT_DATEBIN_MONTH => 3,
                    SIFT_DATEBIN_WEEK => 4,
                    SIFT_DATEBIN_DAY => 5,
                    SIFT_DATEBIN_HOUR => 6,
                    SIFT_DATEBIN_MINUTE => 7,
                    _ => 0,
                }
            };
            if g > finest {
                finest = g;
            }
        }
        finest
    }
}
pub(crate) unsafe fn map_preagg_spec_ok_rs(
    spec: *const CSiftAggSpec,
    eev: *const sift_abi::handles::SiftAggElemEval,
    dims_out: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    if spec.is_null() {
        return false;
    }
    unsafe {
        let sr = &*spec;
        if sr.ext.is_null() || !(*sr.ext).unnest {
            return false;
        }
        let el = &(*sr.ext).elem;
        if el.group_leaf < 0 || el.image != 0 || !sift_agg_preagg_fn_ok(el.r#fn) {
            return false;
        }
        let mut dims = 0u64;
        if !sift_pg_map_elem_cells_ok_f2(spec, eev, &mut dims, err) || err_failed(err) {
            return false;
        }
        sift_pg_base::guard::write_opt(dims_out, dims);
        true
    }
}
unsafe fn spec_col_leaf(
    spec: &CSiftAggSpec,
    schema: &CSiftColSchema,
    first: *const c_int,
    c: &CSiftAggCol,
) -> c_int {
    unsafe {
        if c.src == SAGG_SRC_ELEM {
            let el = &(*spec.ext).elem;
            return if c.slot >= 0 && c.slot < el.ncols {
                el.col_leaf[c.slot as usize]
            } else {
                -1
            };
        }
        if c.src != SAGG_SRC_ATTR || c.derive > 0 || c.jmember > 0 || c.jtype {
            return -1;
        }
        if map_vatt_is_json(c.attno) {
            return map_vatt_leaf(c.attno);
        }
        if c.jleaf > 0 {
            return c.jleaf - 1;
        }
        if c.attno > 0 && !first.is_null() {
            let leaf = *first.add(c.attno as usize);
            if leaf >= 0 && leaf < schema.ncols {
                return leaf;
            }
        }
        -1
    }
}
unsafe fn attno_leaf(schema: &CSiftColSchema, first: *const c_int, attno: c_int) -> c_int {
    if map_vatt_is_json(attno) {
        return map_vatt_leaf(attno);
    }
    if attno > 0 && !first.is_null() {
        let leaf = unsafe { *first.add(attno as usize) };
        if leaf >= 0 && leaf < schema.ncols {
            return leaf;
        }
    }
    -1
}
unsafe fn schema_zone_const_col_ok(schema: *const CSiftColSchema, leaf: c_int) -> bool {
    if schema.is_null() || leaf < 0 {
        return false;
    }
    unsafe {
        let sr = &*schema;
        if leaf >= sr.ncols {
            return false;
        }
        let d = &*sr.cols.cast::<SiftColDef>().add(leaf as usize);
        d.parent < 0
            && d.lane == 0
            && d.lanes <= 1
            && (d.flags & SIFT_COLD_LOSSY) == 0
            && (d.path.is_null() || *d.path == 0)
            && d.store == SIFT_COLS_INT
    }
}
fn cube_has_day_or_month_dim(
    cd: &CSiftPreaggCubeDesc,
    schema: &CSiftColSchema,
    leaf: c_int,
    day_ok: bool,
    month_ok: bool,
) -> bool {
    let ct = unsafe { (*schema.cols.cast::<SiftColDef>().add(leaf as usize)).col_type };
    let day_kind = if day_ok {
        preagg_day_dim_for_col(ct) as u8
    } else {
        0
    };
    for d in 0..(cd.ndims as usize) {
        if c_int::from(cd.dim_leaf[d]) != leaf {
            continue;
        }
        let k = cd.dim_kind[d];
        if (day_kind != 0 && k == day_kind) || (month_ok && preagg_is_month_dim_for_col(k, ct)) {
            return true;
        }
    }
    false
}
unsafe fn cube_req_leaf_ok(
    cd: *const CSiftPreaggCubeDesc,
    schema: *const CSiftColSchema,
    leaf: c_int,
    is_str: bool,
    month_inv: bool,
    direct_out: *mut bool,
) -> bool {
    let want = if is_str {
        u32::from(SIFT_PDIM_DICT32)
    } else {
        u32::from(SIFT_PDIM_INT64)
    };
    if leaf < 0 || schema.is_null() {
        return false;
    }
    unsafe {
        let sr = &*schema;
        if leaf >= sr.ncols {
            return false;
        }
        if sift_agg_preagg_find_dim_kind(cd, leaf, want) >= 0 {
            return true;
        }
        if (!is_str || month_inv) && cube_has_day_or_month_dim(&*cd, sr, leaf, !is_str, month_inv) {
            return true;
        }
        if !is_str && schema_zone_const_col_ok(schema, leaf) {
            sift_pg_base::guard::write_opt(direct_out, false);
            return true;
        }
        false
    }
}
unsafe fn rcol_expr_req_dims_ok(
    spec: &CSiftAggSpec,
    schema: &CSiftColSchema,
    first: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    e: *const c_void,
    direct: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut vars = ptr::null_mut();
    unsafe {
        if !sift_pg_map_pgexpr_vars(e.cast(), &mut vars, err) || err_failed(err) {
            return !err_failed(err);
        }
        let nvars = sift_pg_map_list_len(vars.cast());
        let x = &*spec.ext;
        for i in 0..nvars {
            let v = sift_pg_map_list_nth(vars.cast(), i);
            let ridx = sift_pg_map_var_attno(v) - 1;
            if ridx >= 0 && ridx < x.nrcol {
                let rc = &x.rcol[ridx as usize];
                if sift_pg_map_cells_attr_input_ok(rc) {
                    let leaf = spec_col_leaf(spec, schema, first, rc);
                    let is_str = agg_class_for_oid(rc.typid) == SAGG_C_TEXT;
                    if !cube_req_leaf_ok(cd, schema, leaf, is_str, false, direct) {
                        sift_pg_map_list_free(vars.cast());
                        return false;
                    }
                }
            }
        }
        sift_pg_map_list_free(vars.cast());
        true
    }
}
pub(crate) unsafe fn map_cube_req_dims_ok_rs(
    spec: *const CSiftAggSpec,
    schema: *const CSiftColSchema,
    first: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    dim_direct_out: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut direct = true;
    unsafe {
        sift_pg_base::guard::write_opt(dim_direct_out, true);
        if spec.is_null() || schema.is_null() || cd.is_null() {
            return true;
        }
        let (sr, sch) = (&*spec, &*schema);
        let mut range_dim: c_int = -1;
        let mut shift_derive: c_int = -1;
        let mut shift_jexpr: c_int = -1;
        if !sr.ext.is_null() {
            let x = &*sr.ext;
            let ndims = x.ndims.max(0) as usize;
            for d in 0..ndims {
                if x.dim[d].mode == SAGG_J_RANGE_SMALL {
                    range_dim = d as c_int;
                    break;
                }
            }
            for d in 0..ndims {
                let xd = &x.dim[d];
                if xd.mode == SAGG_J_LEFT_EQUI && xd.npay > 0 && !xd.first_row && !xd.probed {
                    for k in 0..(xd.nkeys.max(0) as usize) {
                        if xd.fsrc[k] == SAGG_SRC_ATTR {
                            let leaf = attno_leaf(sch, first, xd.fatt[k]);
                            let is_str = agg_class_for_oid(xd.ftype[k]) == SAGG_C_TEXT;
                            if !cube_req_leaf_ok(cd, schema, leaf, is_str, false, &mut direct) {
                                return false;
                            }
                        }
                    }
                }
            }
        }
        let nkeys = sr.nkeys.max(0) as usize;
        for (i, k) in sift_pg_base::guard::opt_slice(sr.key, nkeys)
            .iter()
            .enumerate()
        {
            if !map_key_bin(&*spec, i as c_int).is_null() {
                break;
            }
            let (mut unit, mut iv_pay) = (0u32, -1);
            let mut civ = [0u8; 16];
            if k.derive > 0 {
                let ok = sift_pg_map_month_expr_derive(
                    spec,
                    k.derive - 1,
                    range_dim,
                    &mut unit,
                    &mut iv_pay,
                    civ.as_mut_ptr(),
                    err,
                );
                return_on_error!(err, false);
                if ok {
                    shift_derive = k.derive - 1;
                    break;
                }
            }
            if k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == SIFT_AGG_JOINED_DIM {
                let mut date_rcol = -1;
                let ok = sift_pg_map_month_expr_jexpr(SiftPgMapMonthExprJexprArgs {
                    spec,
                    jslot: k.slot,
                    rdim: range_dim,
                    u: &mut unit,
                    rc: &mut date_rcol,
                    ivp: &mut iv_pay,
                    civ: civ.as_mut_ptr(),
                    err,
                });
                return_on_error!(err, false);
                if ok {
                    shift_jexpr = k.slot;
                    break;
                }
            }
        }
        for (i, k) in sift_pg_base::guard::opt_slice(sr.key, nkeys)
            .iter()
            .enumerate()
        {
            if k.derive == 0
                && k.src == SAGG_SRC_ATTR
                && !sift_pg_map_cells_month_key_ok(spec, i as c_int)
            {
                let leaf = spec_col_leaf(sr, sch, first, k);
                let is_str = agg_class_for_oid(k.typid) == SAGG_C_TEXT;
                if !cube_req_leaf_ok(cd, schema, leaf, is_str, false, &mut direct) {
                    return false;
                }
            }
        }
        if !sr.ext.is_null() {
            let x = &*sr.ext;
            let nj = sift_pg_map_list_len(x.jexpr.cast());
            for ji in 0..nj {
                if ji == shift_jexpr {
                    continue;
                }
                let je = sift_pg_map_list_nth(x.jexpr.cast(), ji);
                if !rcol_expr_req_dims_ok(sr, sch, first, cd, je, &mut direct, err)
                    || err_failed(err)
                {
                    return false;
                }
            }
            let nr = sift_pg_map_list_len(x.resid.cast());
            for ri in 0..nr {
                let re = sift_pg_map_list_nth(x.resid.cast(), ri);
                if !rcol_expr_req_dims_ok(sr, sch, first, cd, re, &mut direct, err)
                    || err_failed(err)
                {
                    return false;
                }
            }
        }
        for k in 0..(sr.nderive.clamp(0, 64) as usize) {
            if sr.derive[k].kind != SVD_PG_EXPR || k as c_int == shift_derive {
                continue;
            }
            let mut it: CSiftAggPgItem = core::mem::zeroed();
            sift_agg_pgexpr_item(spec, &sr.derive[k], &mut it);
            let minv = sift_pg_map_month_invariant_derive(spec, k as c_int, err);
            return_on_error!(err, false);
            for c in 0..(it.nin.clamp(0, 256) as usize) {
                if sift_pg_map_cells_attr_input_ok(&it.col[c]) {
                    let leaf = spec_col_leaf(sr, sch, first, &it.col[c]);
                    let is_str = agg_class_for_oid(it.col[c].typid) == SAGG_C_TEXT;
                    let is_cal = matches!(it.col[c].typid, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID);
                    if !cube_req_leaf_ok(cd, schema, leaf, is_str, minv && is_cal, &mut direct) {
                        return false;
                    }
                }
            }
        }
        sift_pg_base::guard::write_opt(dim_direct_out, direct);
        true
    }
}
pub(crate) unsafe fn map_layout_req_dims_ok_rs(
    spec: *const CSiftAggSpec,
    base: *mut u8,
    schema: *const CSiftColSchema,
    layout: &CMapBindLayout,
    err: *mut SiftErrBuf,
) -> bool {
    if spec.is_null() || schema.is_null() {
        return true;
    }
    unsafe {
        let lr = &*layout;
        if lr.ncubes <= 0 {
            return true;
        }
        let mut first = ptr::null();
        let _ = sift_pg_map_host_schema(base.cast(), (*spec).is_table, false, &mut first, err);
        return_on_error!(err, false);
        for c in 0..(lr.ncubes.min(48) as usize) {
            if map_cube_req_dims_ok_rs(spec, schema, first, &lr.cube[c], ptr::null_mut(), err) {
                return true;
            }
            return_on_error!(err, false);
        }
        false
    }
}
unsafe fn leaf_cal_aligned(
    schema: &CSiftColSchema,
    first: *const c_int,
    quals: *const sift_abi::PgList,
    cd: *const CSiftPreaggCubeDesc,
    leaf: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    if leaf < 0 || leaf >= schema.ncols {
        return true;
    }
    unsafe {
        let ct = (*schema.cols.cast::<SiftColDef>().add(leaf as usize)).col_type;
        if ct != SIFT_COLT_DATE {
            return true;
        }
        if sift_agg_preagg_find_dim_kind(cd, leaf, preagg_day_dim_for_col(ct)) >= 0
            || sift_agg_preagg_find_dim_kind(cd, leaf, u32::from(SIFT_PDIM_INT64)) >= 0
        {
            return true;
        }
        sift_pg_map_quals_cal_aligned(quals, first, leaf, err)
    }
}
unsafe fn plan_cube_cal_aligned(
    spec: &CSiftAggSpec,
    schema: &CSiftColSchema,
    first: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    err: *mut SiftErrBuf,
) -> bool {
    if spec.ext.is_null() {
        return true;
    }
    unsafe {
        let x = &*spec.ext;
        let mut range_leaf = -1;
        for d in 0..(x.ndims.max(0) as usize) {
            let xd = &x.dim[d];
            if xd.mode == SAGG_J_RANGE_SMALL && xd.nkeys > 0 && xd.fsrc[0] == SAGG_SRC_ATTR {
                range_leaf = attno_leaf(schema, first, xd.fatt[0]);
                break;
            }
        }
        let quals = if !spec.fact_quals.is_null() {
            spec.fact_quals
        } else {
            spec.indexqual
        };
        let cdr = &*cd;
        if range_leaf >= 0 {
            for i in 0..(cdr.ndims as usize) {
                if c_int::from(cdr.dim_leaf[i]) == range_leaf && map_any_month_dim(cdr.dim_kind[i])
                {
                    return leaf_cal_aligned(schema, first, quals.cast(), cd, range_leaf, err);
                }
            }
            return true;
        }
        for i in 0..(cdr.ndims as usize) {
            if map_any_month_dim(cdr.dim_kind[i])
                && !leaf_cal_aligned(
                    schema,
                    first,
                    quals.cast(),
                    cd,
                    c_int::from(cdr.dim_leaf[i]),
                    err,
                )
            {
                return false;
            }
            return_on_error!(err, false);
        }
        true
    }
}
unsafe fn plan_cube_covers_map_quals(
    spec: &CSiftAggSpec,
    base: *mut u8,
    schema: &CSiftColSchema,
    first: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let lists = [
            spec.fact_quals.cast_const(),
            spec.indexqual.cast_const(),
            spec.vqual.cast_const(),
            if !spec.ext.is_null() {
                (*spec.ext).r#where.cast_const().cast()
            } else {
                ptr::null()
            },
        ];
        let mut attnos = [0i32; 256];
        for (p, &lst) in lists.iter().enumerate() {
            if lst.is_null() {
                continue;
            }
            let is_fact_idx = p == 0 && !spec.is_table && !base.is_null();
            let n = sift_pg_map_quals_varattnos(
                lst,
                is_fact_idx,
                base.cast(),
                attnos.as_mut_ptr(),
                attnos.len() as c_int,
                err,
            );
            if err_failed(err) || n < 0 {
                return false;
            }
            for &attno in &attnos[..n as usize] {
                if attno > 0 {
                    let leaf = attno_leaf(schema, first, attno);
                    if leaf >= 0 && sift_agg_preagg_find_dim(cd, leaf) < 0 {
                        return false;
                    }
                }
            }
        }
        true
    }
}
pub(crate) struct PlanAstCtx {
    pub(super) spec: *const CSiftAggSpec,
    pub(super) base: *mut u8,
    pub(super) schema: *const CSiftColSchema,
    pub(super) first: *const c_int,
    pub(super) cube_stats: *const CMapPreaggCubeStats,
}
pub(super) unsafe fn plan_cube_ast_ok_rs(
    c: &PlanAstCtx,
    cd: *const CSiftPreaggCubeDesc,
    is_map: bool,
    dim_direct_out: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if !map_cube_req_dims_ok_rs(c.spec, c.schema, c.first, cd, dim_direct_out, err)
            || err_failed(err)
        {
            return false;
        }
        if !is_map {
            return true;
        }
        plan_cube_cal_aligned(&*c.spec, &*c.schema, c.first, cd, err)
            && !err_failed(err)
            && plan_cube_covers_map_quals(&*c.spec, c.base, &*c.schema, c.first, cd, err)
            && !err_failed(err)
    }
}
pub(super) fn plan_cube_score_rs(c: &PlanAstCtx, k: usize, cd: &CSiftPreaggCubeDesc) -> (u8, f64) {
    unsafe {
        let grain = map_cube_time_grain(cd, c.schema);
        let cost = if !c.cube_stats.is_null() {
            let cs = &*c.cube_stats.add(k);
            map_physical_cost(
                cs.bytes as f64,
                cs.est_cells,
                0.0,
                0.0,
                cs.cell_size,
                cs.ndims,
            )
        } else {
            f64::from(cd.ndims)
        };
        (grain, cost)
    }
}
pub(crate) struct SiftRsMapPreaggPlanMatchArgs<'a0> {
    pub(crate) spec: *const CSiftAggSpec,
    pub(crate) base: *mut u8,
    pub(crate) definition: *const CMapPreaggIndexSpec,
    pub(crate) cube_stats: *const CMapPreaggCubeStats,
    pub(crate) matched_cube: *mut c_int,
    pub(crate) cov_out: *mut CMapCubeCoverage,
    pub(crate) out: &'a0 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) struct SingleKeyMapSpec {
    pub(crate) group_leaf: c_int,
    pub(crate) key_leaf: c_int,
    pub(crate) value_leaf: c_int,
    pub(crate) jmember: c_int,
}

unsafe fn jmember_single_key(spec: *const CSiftAggSpec, jmember: c_int) -> Option<Vec<u8>> {
    if jmember <= 0 {
        return None;
    }
    unsafe {
        let mp = sift_pg_f2_storage::storage::leaf::preaggregate::AggMemberPath::new(
            jmember,
            spec.cast_mut().cast(),
        )
        .query();
        let path = mp.arg0;
        if path.is_null() {
            return None;
        }
        let plen = sift_pg_map_list_len(path.cast());
        let out = if plen == 1 {
            let elem = sift_pg_map_list_nth(path.cast(), 0);
            let sv =
                sift_pg_f2_storage::storage::leaf::primitives::StrVal::new(elem.cast()).query();
            if sv.arg0.is_null() {
                None
            } else {
                let bytes = core::ffi::CStr::from_ptr(sv.arg0.cast()).to_bytes();
                (!bytes.is_empty()).then(|| bytes.to_vec())
            }
        } else {
            None
        };
        sift_pg_map_list_free(path.cast());
        out
    }
}

unsafe fn find_map_key_leaf(schema: &CSiftColSchema, parent: c_int) -> c_int {
    let ncols = schema.ncols.max(0) as usize;
    let cols = unsafe { sift_pg_base::guard::opt_slice(schema.cols.cast::<SiftColDef>(), ncols) };
    for (c, d) in cols.iter().enumerate() {
        if i32::from(d.parent) == parent && !d.path.is_null() {
            let bytes = unsafe { core::ffi::CStr::from_ptr(d.path).to_bytes() };
            if bytes.len() > 4 && bytes.ends_with(b"#key") {
                return c as c_int;
            }
        }
    }
    -1
}

unsafe fn clause_implies_val_notnull(
    spec: *const CSiftAggSpec,
    fidx: c_int,
    val_jleaf: c_int,
    target_jmember: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let sr = &*spec;
        if fidx < 0 || fidx >= sr.nfilters {
            return false;
        }
        let mut cl: CSiftClause = FromZeros::new_zeroed();
        crate::leaf::ops::sift_pg_map_bind_filter_clause(spec.cast(), fidx, &mut cl, err);
        if err_failed(err) {
            return false;
        }
        let np = cl.npred.max(0) as usize;
        let nfcols = sr.nfcols.max(0) as usize;
        let mut p = 0usize;
        while p < np {
            let grp = cl.pred[p].group;
            let mut group_implies = true;
            loop {
                let v = cl.pred[p].vec as usize;
                let pred_ok = if v < nfcols {
                    let fc = &sr.fcol[v];
                    let is_val = fc.src == SAGG_SRC_ATTR
                        && fc.derive == 0
                        && !fc.jtype
                        && fc.jleaf == val_jleaf
                        && fc.jmember == target_jmember;
                    is_val && cl.pred[p].op != SPO_IS_NULL && cl.pred[p].op <= SPO_NOT_NULL
                } else {
                    false
                };
                group_implies &= pred_ok;
                p += 1;
                if grp == 0 || p >= np || cl.pred[p].group != grp {
                    break;
                }
            }
            if group_implies {
                return true;
            }
        }
        false
    }
}

/// Detects whether a non-unnest `CSiftAggSpec` extracts a single JSONB map key (e.g.
/// `ratings ->> 'overall'`) soundly eligible for a matching `unnest = 'ratings.*'` preagg.
pub(crate) unsafe fn detect_single_key_map_spec(
    spec: *const CSiftAggSpec,
    schema: *const CSiftColSchema,
    err: *mut SiftErrBuf,
) -> Option<SingleKeyMapSpec> {
    if spec.is_null() || schema.is_null() {
        return None;
    }
    unsafe {
        let sr = &*spec;
        if sr.jmembers.is_null() || sr.naggs <= 0 || (!sr.ext.is_null() && (*sr.ext).unnest) {
            return None;
        }
        let sch = &*schema;
        let ncols = sch.ncols.max(0) as usize;
        let cols = sift_pg_base::guard::opt_slice(sch.cols.cast::<SiftColDef>(), ncols);
        let mut raw_refs: Vec<(i32, i32, i32, Vec<u8>)> = Vec::new();
        let mut collect_col = |c: &CSiftAggCol| -> bool {
            if c.jleaf <= 0 && c.jmember <= 0 {
                return true;
            }
            if c.src != SAGG_SRC_ATTR || c.derive != 0 || c.jtype || c.jleaf <= 0 || c.jmember <= 0
            {
                return false;
            }
            let vl = c.jleaf - 1;
            if vl < 0 || (vl as usize) >= ncols {
                return false;
            }
            let parent = i32::from(cols[vl as usize].parent);
            if parent < 0 {
                return false;
            }
            let Some(kbytes) = jmember_single_key(spec, c.jmember) else {
                return false;
            };
            raw_refs.push((parent, vl, c.jmember, kbytes));
            true
        };
        for a in sift_pg_base::guard::opt_slice(sr.agg, sr.naggs as usize) {
            if !collect_col(&a.arg) {
                return None;
            }
        }
        for fc in &sr.fcol[..(sr.nfcols.max(0) as usize).min(sr.fcol.len())] {
            if !collect_col(fc) {
                return None;
            }
        }
        for k in sift_pg_base::guard::opt_slice(sr.key, sr.nkeys.max(0) as usize) {
            if !collect_col(k) {
                return None;
            }
        }
        let &(parent, val_leaf, target_jmember, _) = raw_refs.first()?;
        let key_leaf = find_map_key_leaf(sch, parent);
        if key_leaf < 0 {
            return None;
        }
        let refs: Vec<SingleKeyMapRef<'_>> = raw_refs
            .iter()
            .map(|(p, vl, _, kb)| SingleKeyMapRef {
                parent_group_leaf: *p,
                value_leaf: *vl,
                member_key: kb.as_slice(),
            })
            .collect();
        let mut aggs = Vec::with_capacity(sr.naggs as usize);
        for a in sift_pg_base::guard::opt_slice(sr.agg, sr.naggs as usize) {
            let uses_extracted_val = a.arg.src == SAGG_SRC_ATTR
                && a.arg.derive == 0
                && !a.arg.jtype
                && a.arg.jleaf == val_leaf + 1
                && a.arg.jmember == target_jmember;
            let filter_implies_val_notnull = if a.fclause > 0 {
                let ok = clause_implies_val_notnull(
                    spec,
                    a.fclause - 1,
                    val_leaf + 1,
                    target_jmember,
                    err,
                );
                if err_failed(err) {
                    return None;
                }
                ok
            } else {
                false
            };
            aggs.push(SingleKeyMapAgg {
                kind: a.kind,
                uses_extracted_val,
                filter_implies_val_notnull,
            });
        }
        let matched = classify_single_key_map_query(&refs, &aggs, false)?;
        Some(SingleKeyMapSpec {
            group_leaf: matched.group_leaf,
            key_leaf,
            value_leaf: matched.value_leaf,
            jmember: target_jmember,
        })
    }
}

pub(crate) unsafe fn sift_rs_map_preagg_plan_match(
    SiftRsMapPreaggPlanMatchArgs {
        spec,
        base,
        definition,
        cube_stats,
        matched_cube,
        cov_out,
        out,
        err,
    }: SiftRsMapPreaggPlanMatchArgs<'_>,
) -> SiftStatus {
    let mut ok = false;
    let _ = {
        let _f = || {
            if spec.is_null() || definition.is_null() {
                return Ok(());
            }
            unsafe {
                let sr = &*spec;
                let def = &*definition;
                let is_elem_unnest = !sr.ext.is_null() && (*sr.ext).unnest;
                if !def.lookup_decl.is_null()
                    || (def.granularity != SIFT_PREAGG_GRANULE
                        && def.granularity != SIFT_PREAGG_PART)
                {
                    return Ok(());
                }
                if !is_elem_unnest {
                    let mut first = ptr::null();
                    let schema =
                        sift_pg_map_host_schema(base.cast(), sr.is_table, true, &mut first, err);
                    if err_failed(err) || schema.is_null() {
                        return Ok(());
                    }
                    let Some(sk) = detect_single_key_map_spec(spec, schema, err) else {
                        return Ok(());
                    };
                    if err_failed(err) || def.group_leaf != sk.group_leaf {
                        return Ok(());
                    }
                    let elem_leaves = [sk.key_leaf, sk.value_leaf];
                    let has_val_fcol = sr.fcol
                        [..(sr.nfcols.max(0) as usize).min(sr.fcol.len())]
                        .iter()
                        .any(|fc| {
                            fc.src == SAGG_SRC_ATTR
                                && fc.derive == 0
                                && !fc.jtype
                                && fc.jleaf == sk.value_leaf + 1
                                && fc.jmember == sk.jmember
                        });
                    let val_in_group_key = sift_pg_base::guard::opt_slice(
                        sr.key,
                        sr.nkeys.max(0) as usize,
                    )
                    .iter()
                    .any(|k| {
                        k.src == SAGG_SRC_ATTR
                            && k.derive == 0
                            && !k.jtype
                            && k.jleaf == sk.value_leaf + 1
                            && k.jmember == sk.jmember
                    });
                    let dims = 1u64 | if has_val_fcol || val_in_group_key { 2u64 } else { 0u64 };
                    let fonly = if has_val_fcol && !val_in_group_key { 2u64 } else { 0u64 };
                    let naggs = sr.naggs.max(0) as usize;
                    let mut plan_aggs = Vec::with_capacity(naggs);
                    for a in sift_pg_base::guard::opt_slice(sr.agg, naggs) {
                        let is_val_arg = a.arg.src == SAGG_SRC_ATTR
                            && a.arg.derive == 0
                            && !a.arg.jtype
                            && a.arg.jleaf == sk.value_leaf + 1
                            && a.arg.jmember == sk.jmember;
                        let dist_nn_slot = if a.kind == SAGG_COUNT_DISTINCT && a.fclause > 0 {
                            let imp = clause_implies_val_notnull(
                                spec,
                                a.fclause - 1,
                                sk.value_leaf + 1,
                                sk.jmember,
                                err,
                            );
                            if err_failed(err) {
                                return Ok(());
                            }
                            if imp { 1 } else { -1 }
                        } else {
                            -1
                        };
                        plan_aggs.push(PlanMapAgg {
                            kind: a.kind,
                            arg_src: if is_val_arg { SAGG_SRC_ELEM } else { a.arg.src },
                            arg_slot: if is_val_arg { 1 } else { a.arg.slot },
                            arg_cls: agg_class_for_oid(a.arg.typid),
                            dist_leaf: if a.kind == SAGG_COUNT_DISTINCT {
                                spec_col_leaf(sr, &*schema, first, &a.arg)
                            } else {
                                -1
                            },
                            fclause: a.fclause,
                            dist_nn_slot,
                        });
                    }
                    let actx = PlanAstCtx {
                        spec,
                        base,
                        schema,
                        first,
                        cube_stats,
                    };
                    let nc = (def.plan_ncubes.max(0) as usize).min(def.plan_cube.len());
                    ok = map_plan_match_cubes_rs(MapPlanMatchCubesRsArgs {
                        actx: &actx,
                        cubes: &def.plan_cube[..nc],
                        ncubes: def.plan_ncubes,
                        want_kind: SIFT_PCUBE_ELEMENTS,
                        elem_leaves: &elem_leaves,
                        nelem: 2,
                        dims,
                        fonly,
                        nn_col: -1,
                        plan_aggs: &plan_aggs,
                        matched_cube,
                        cov_out,
                        err,
                    });
                    return Ok(());
                }
                if def.group_leaf != (*sr.ext).elem.group_leaf {
                    return Ok(());
                }
                let nn_col = map_notnull_col_rs(&*spec);
                let mut eev = ptr::null_mut();
                if nn_col < 0 && !(*sr.ext).elem_where.is_null() {
                    eev = sift_pg_map_elem_eval_open((*sr.ext).elem_where.cast(), err);
                    return_on_error!(err, Ok(()));
                }
                let mut dims = 0u64;
                if !map_preagg_spec_ok_rs(spec, eev, &mut dims, err) || err_failed(err) {
                    return Ok(());
                }
                let mut first = ptr::null();
                let schema =
                    sift_pg_map_host_schema(base.cast(), sr.is_table, true, &mut first, err);
                if err_failed(err) || schema.is_null() {
                    return Ok(());
                }
                let naggs = sr.naggs.max(0) as usize;
                let mut plan_aggs = Vec::with_capacity(naggs);
                for a in sift_pg_base::guard::opt_slice(sr.agg, naggs) {
                    plan_aggs.push(PlanMapAgg {
                        kind: a.kind,
                        arg_src: a.arg.src,
                        arg_slot: a.arg.slot,
                        arg_cls: agg_class_for_oid(a.arg.typid),
                        dist_leaf: if a.kind == SAGG_COUNT_DISTINCT {
                            spec_col_leaf(sr, &*schema, first, &a.arg)
                        } else {
                            -1
                        },
                        fclause: a.fclause,
                        dist_nn_slot: if a.kind == SAGG_COUNT_DISTINCT && a.fclause > 0 {
                            sift_pg_map_dist_notnull_elem(spec, a.fclause)
                        } else {
                            -1
                        },
                    });
                }
                let actx = PlanAstCtx {
                    spec,
                    base,
                    schema,
                    first,
                    cube_stats,
                };
                let el = &(*sr.ext).elem;
                let want_kind = if sift_agg_preagg_fn_map(el.r#fn) {
                    SIFT_PCUBE_ELEMENTS
                } else {
                    SIFT_PCUBE_KIND
                };
                let fonly = sift_pg_map_elem_filter_only(spec, eev);
                let nc = (def.plan_ncubes.max(0) as usize).min(def.plan_cube.len());
                let ne = (el.ncols.max(0) as usize).min(el.col_leaf.len());
                ok = map_plan_match_cubes_rs(MapPlanMatchCubesRsArgs {
                    actx: &actx,
                    cubes: &def.plan_cube[..nc],
                    ncubes: def.plan_ncubes,
                    want_kind,
                    elem_leaves: &el.col_leaf[..ne],
                    nelem: el.ncols,
                    dims,
                    fonly,
                    nn_col,
                    plan_aggs: &plan_aggs,
                    matched_cube,
                    cov_out,
                    err,
                });
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    unsafe { finish_out(out, err, ok) }
}
pub(crate) unsafe fn map_row_elems_rs(m: *const CMapPreagg, err: *mut SiftErrBuf) -> f64 {
    unsafe {
        let mr = &*m;
        if mr.member_rows_read > 0 {
            return (mr.members_read as f64) / (mr.member_rows_read as f64);
        }
        let ce = mr.cur_cache;
        if !ce.is_null()
            && !(*ce).stored.is_null()
            && !(*ce).part.is_null()
            && mr.pb.cube >= 0
            && (mr.pb.cube as usize) < SIFT_PREAGG_MAX_CUBES
        {
            if (*ce).row_elems_gen != (*ce).part_gen_cached || (*ce).part_gen_cached == 0 {
                let mut fm: CMapFamilyMeta = core::mem::zeroed();
                (*ce).row_elems_gen = (*ce).part_gen_cached;
                (*ce).row_elems = 0.0;
                let st = &*(*ce).stored.cast::<CMapPreaggStored>();
                if sift_pg_map_family_meta_read(st.index, (*ce).part.cast(), &mut fm, err)
                    && !err_failed(err)
                    && (mr.pb.cube as u16) < fm.ncubes
                {
                    let cm = &fm.cube[mr.pb.cube as usize];
                    let elem_count = u64::from_ne_bytes(cm[56..64].try_into().unwrap_or([0; 8]));
                    let row_count = u64::from_ne_bytes(cm[64..72].try_into().unwrap_or([0; 8]));
                    if elem_count > 0 && row_count > 0 {
                        (*ce).row_elems = (elem_count as f64) / (row_count as f64);
                    }
                }
            }
            if (*ce).row_elems > 0.0 {
                return (*ce).row_elems;
            }
        }
        SIFT_PREAGG_RAW_ROW_ELEMS
    }
}
pub(crate) unsafe fn map_enum_bind_dispatch_rs(
    mode: u8,
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CMapBind,
    col: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mr = &*m;
        let spec = &*mr.spec;
        let na = spec.naggs.max(0) as usize;
        let mut kinds = Vec::with_capacity(na);
        let mut fcl = Vec::with_capacity(na);
        for a in sift_pg_base::guard::opt_slice(spec.agg, na) {
            kinds.push(a.kind);
            fcl.push(a.fclause);
        }
        let nn_meas = if mr.nn_col >= 0 {
            let leaf = (*o).offer_leaf((*spec.ext).elem.col_leaf[mr.nn_col as usize]);
            sift_agg_preagg_find_meas(cd, leaf)
        } else {
            -1
        };
        let ec = CMapEnumBindCtx {
            nn_col: mr.nn_col,
            nn_meas,
            nfilters: spec.nfilters,
            naggs: spec.naggs,
            elem_col_leaf: (*spec.ext).elem.col_leaf.as_ptr(),
            agg_kinds: kinds.as_ptr(),
            agg_fclause: fcl.as_ptr(),
            ev_is_strview: col >= 0 && mr.ev[col as usize].r#type == SVEC_STRVIEW,
            has_eev: !mr.eev.is_null(),
            enum_direct: (*pb).enum_direct,
            enum_group_col: (*pb).enum_group_col,
        };
        map_enum_bind_rs(MapEnumBindRsArgs {
            mode,
            m,
            o,
            cd,
            pb,
            col,
            ectx: &ec,
            err,
        })
    }
}
