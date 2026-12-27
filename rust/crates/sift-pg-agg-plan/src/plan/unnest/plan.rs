//! Rust port of `src/host_pg/agg_plan_unnest_plan.c`.
//!
//! Unnest scan compilation, WHERE ordering safety, cost estimation, native-map
//! comparison, relation row narrowing, and upper-path registration.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_DATUM, SAGG_C_NONE, SVEC_NUM64};
use sift_abi::pg::{BPCHAROID, FLOAT8OID, NUMERICOID};
use sift_host::SiftError;

use crate::hooks::{
    sift_rs_un_col_pred, sift_rs_un_computes_only_months, sift_rs_un_match_type,
    sift_rs_un_matches_native, sift_rs_un_rows_from_heap,
};
use crate::plan::abi::unnest::{
    AGG_REFUSE_NONE, CSiftAggInCol, CSiftAggPgItem, JOIN_LEFT, PVC_RECURSE_PLACEHOLDERS,
    SAGG_SRC_ATTR, SIFT_AGG_MAX_COLS, SVD_PG_EXPR, col_class, col_is_flag, spec_nvec, unnest_class,
    vatt_col, vatt_is_json, xdim_key_is_col,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{AGG_REFUSE_WHERE, SAGG_E_EACH};
use crate::plan::expr::lower::sift_agg_vec_type;
use crate::plan::host::unnest::ops::{ast_op, cat_op};
use crate::plan::host::unnest::plan_exec::{exec_op, plan_op};
use crate::plan::node::pipe::exports::sift_agg_vec_col;
use crate::plan::unnest::elements_quals::unnest_elem_quals_inner;
use crate::plan::unnest::exists::plan::unnest_test_ri_inner;
use crate::plan::unnest::host::{
    SiftUnPgReq, UNNEST_TAG_VAR as TAG_VAR, bms_equal, bms_make_singleton, expr_type,
    get_base_type, lappend, list_free, list_insert_nth, list_len, list_make2, list_nth,
    make_null_const, mcxt_current, node_inspect, pg_copy, pull_var_clause, pull_varnos,
};
use crate::plan::unnest::host_plan::{agg_plan_view, pgexpr_item, safety_flag, xdim_key_col};
use crate::plan::unnest::late::{late_joined_inner, late_probe_plan_inner};
use sift_pg_agg_abi::agg::{SIFT_AGG_RESID_COLS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

pub use crate::plan::unnest::plan_cost::unnest_read_share_inner;
pub const UNNEST_FLOOR_ROWS: f64 = 100.0;
pub use crate::plan::consts::SIFT_COL_ARRLEN_LANES_BYTE as SIFT_COL_ARRLEN_LANES;

pub fn join_kind(
    root: *mut sift_abi::HostPlannerInfo,
    elem_rti: i32,
) -> Result<(bool, bool), SiftError> {
    let mut pr = SiftUnPgReq::default();
    pr.p[0] = root.cast();
    let ji = plan_op(3, pr)?.p[5];
    let mut left = false;
    for i in 0..list_len(ji)? {
        let sj = node_inspect(list_nth(ji, i)?)?;
        if sj.i32s[0] != JOIN_LEFT || !bms_equal(sj.ptrs[0], bms_make_singleton(elem_rti)?)? || left
        {
            return Ok((false, false));
        }
        left = true;
    }
    Ok((true, left))
}

pub fn quals_in_order_inner(
    root: *mut sift_abi::HostPlannerInfo,
    infos: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut ordered = ptr::null_mut();
    for i in 0..list_len(infos)? {
        let ri = list_nth(infos, i)?;
        let rin = node_inspect(ri)?;
        let mut cr = SiftUnPgReq::default();
        cr.p[0] = rin.ptrs[0];
        cr.p[1] = root.cast();
        let c_pt = cat_op(31, cr)?.f64s[1];
        let olen = list_len(ordered)?;
        let mut at = 0;
        while at < olen {
            let ori = node_inspect(list_nth(ordered, at)?)?;
            let mut or = SiftUnPgReq::default();
            or.p[0] = ori.ptrs[0];
            or.p[1] = root.cast();
            if c_pt < cat_op(31, or)?.f64s[1] {
                break;
            }
            at += 1;
        }
        ordered = list_insert_nth(ordered, at, ri)?;
    }
    Ok(ordered)
}

/// Exported C-ABI replacement for `sift_agg_quals_in_order`.
///
/// # Safety
/// `root` and `infos` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_quals_in_order(
    root: *mut sift_abi::HostPlannerInfo,
    infos: *mut c_void,
) -> *mut c_void {
    pg_call_ret(ptr::null_mut(), || quals_in_order_inner(root, infos))
}

fn table_datum(c: &CSiftAggCol) -> bool {
    // SAFETY: `c` is valid.
    unsafe { sift_rs_un_col_pred(0, c, col_class(c), false) }
}

unsafe fn table_rows_ok(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.spec` is valid.
    unsafe {
        let s = &*pv.spec;
        if s.nbins > 0 && !pv.jb_exact_values() {
            return Ok(false);
        }
        for i in 0..s.nkeys as usize {
            if table_datum(&*s.key.add(i)) {
                return Ok(false);
            }
        }
        for v in 0..spec_nvec(s) {
            let vc = sift_agg_vec_col(pv.spec, v);
            if !vc.is_null() && table_datum(&*vc) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

unsafe fn any_col(
    p: *mut c_void,
    test: fn(&crate::plan::unnest::host_plan::AggPlanView, &CSiftAggCol) -> bool,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    let read_passes = |c: &CSiftAggCol| c.derive == 0 && test(&pv, c);
    // SAFETY: `pv.spec` is valid.
    unsafe {
        let s = &*pv.spec;
        for i in 0..s.nkeys as usize {
            if read_passes(&*s.key.add(i)) {
                return Ok(true);
            }
        }
        for v in 0..spec_nvec(s) {
            let vc = sift_agg_vec_col(pv.spec, v);
            if !vc.is_null() && read_passes(&*vc) {
                return Ok(true);
            }
        }
        for i in 0..s.nfcols as usize {
            if read_passes(&s.fcol[i]) {
                return Ok(true);
            }
        }
        if !s.ext.is_null() {
            let x = &*s.ext;
            for i in 0..x.nrcol as usize {
                if read_passes(&x.rcol[i]) {
                    return Ok(true);
                }
            }
            for d in 0..x.ndims as usize {
                for k in 0..x.dim[d].nkeys as usize {
                    if !xdim_key_is_col(&x.dim[d], k) {
                        continue;
                    }
                    let key = xdim_key_col(&x.dim[d], k as i32)?;
                    if test(&pv, &key) {
                        return Ok(true);
                    }
                }
            }
        }
        for k in 0..s.nderive as usize {
            let d = &s.derive[k];
            if d.kind != SVD_PG_EXPR {
                if test(&pv, &d.src) {
                    return Ok(true);
                }
                for c in 0..d.ncond as usize {
                    if test(&pv, &d.cond[c]) {
                        return Ok(true);
                    }
                }
                continue;
            }
            let mut it = CSiftAggPgItem {
                expr: ptr::null_mut(),
                restype: 0,
                nin: 0,
                col: [CSiftAggCol::zeroed(); SIFT_AGG_MAX_COLS],
            };
            pgexpr_item(pv.spec, d, &mut it)?;
            for c in 0..it.nin as usize {
                if test(&pv, &it.col[c]) {
                    return Ok(true);
                }
            }
        }
        if !s.ext.is_null() {
            let tqs = (*s.ext).test_quals;
            for ti in 0..list_len(tqs)? {
                let tq = list_nth(tqs, ti)?;
                if list_len(tq)? <= 3 {
                    continue;
                }
                let fourth = list_nth(tq, 3)?;
                let ccols = node_inspect(list_nth(fourth, 1)?)?;
                let mut dr = SiftUnPgReq::default();
                dr.i32s[0] = 5;
                dr.u64s[0] = ccols.u64s[0];
                let det = exec_op(3, dr)?;
                let bptr = det.p[0].cast::<u8>();
                let n = (det.u32s[0] as usize) / size_of::<CSiftAggCol>();
                for i in 0..n {
                    let mut col = CSiftAggCol::zeroed();
                    ptr::copy_nonoverlapping(
                        bptr.add(i * size_of::<CSiftAggCol>()).cast::<CSiftAggCol>(),
                        &raw mut col,
                        1,
                    );
                    if read_passes(&col) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}

fn is_type_tag(pv: &crate::plan::unnest::host_plan::AggPlanView, c: &CSiftAggCol) -> bool {
    let ex = pv.jb_unnest_keys() && pv.jb_exact_values();
    // SAFETY: `c` is valid.
    unsafe { sift_rs_un_col_pred(1, c, 0, ex) }
}

fn is_untyped(pv: &crate::plan::unnest::host_plan::AggPlanView, col: &CSiftAggCol) -> bool {
    if col.src != SAGG_SRC_ATTR || col.derive != 0 || col_is_flag(col) {
        return false;
    }
    let c = if vatt_is_json(col.attno) {
        vatt_col(col.attno, col.attno, col.typid, col.scale)
    } else {
        *col
    };
    let ex = pv.jb_unnest_keys() && pv.jb_exact_values();
    // SAFETY: `&c` is valid.
    unsafe { sift_rs_un_col_pred(2, &c, col_class(&c), ex) }
}

fn is_non_native(_pv: &crate::plan::unnest::host_plan::AggPlanView, c: &CSiftAggCol) -> bool {
    // SAFETY: `c` is valid.
    unsafe { sift_rs_un_col_pred(3, c, 0, false) }
}

fn is_non_native_qual(_pv: &crate::plan::unnest::host_plan::AggPlanView, c: &CSiftAggCol) -> bool {
    // SAFETY: `c` is valid.
    unsafe { sift_rs_un_col_pred(4, c, 0, false) }
}

unsafe fn store_reads_cols(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `p` is valid.
    unsafe {
        Ok(pv.has_jsonb()
            && !any_col(p, is_non_native)?
            && (pv.jb_exact_values() || !any_col(p, is_untyped)?))
    }
}

unsafe fn agg_refuse_where(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.why` is valid.
    unsafe {
        if *pv.why == AGG_REFUSE_NONE {
            *pv.why = AGG_REFUSE_WHERE;
            *pv.why_at = ptr::null_mut();
            let mut r = SiftUnPgReq::default();
            r.i32s[0] = 2;
            r.p[0] = p;
            plan_op(55, r)?;
        }
        Ok(false)
    }
}

pub unsafe fn where_order_unsafe_inner(
    p: *mut c_void,
    rinfos: *mut c_void,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    let raise_rows = pv.jb_unnest_raise_rows();
    let mut where_test = false;
    let mut nontest_raises = false;
    let mut late_nontest = false;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        if !(*pv.tests).is_null() {
            let ordered = quals_in_order_inner((*pv.root).cast(), rinfos)?;
            for i in 0..list_len(ordered)? {
                let ri_ptr = list_nth(ordered, i)?;
                let ri = node_inspect(ri_ptr)?;
                if ri.i32s[0] != 0 {
                    continue;
                }
                if unnest_test_ri_inner(p, ri_ptr)? {
                    where_test = true;
                } else {
                    let mut sr = SiftUnPgReq::default();
                    sr.p[0] = p;
                    sr.p[1] = ri.ptrs[0];
                    let stripped = plan_op(45, sr)?.p[0];
                    if safety_flag(6, *pv.root, stripped, 0)? {
                        nontest_raises = true;
                        late_nontest |= where_test;
                    }
                }
            }
        }
    }
    Ok(where_test
        && if raise_rows {
            late_nontest
        } else {
            nontest_raises
        })
}

/// Exported C-ABI replacement for `sift_agg_unnest_where_order_unsafe`.
///
/// # Safety
/// `p` and `rinfos` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_where_order_unsafe(
    p: *mut c_void,
    rinfos: *mut c_void,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe { where_order_unsafe_inner(p, rinfos) }
    })
}

pub unsafe fn unnest_where_inner(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let spec = &mut *pv.spec;
        if *pv.heap_rows {
            sift_rs_un_rows_from_heap(spec.ext);
        }
        let mut rr = SiftUnPgReq::default();
        rr.p[0] = *pv.rel;
        let br = plan_op(5, rr)?.p[3];
        let ordered = quals_in_order_inner((*pv.root).cast(), br)?;
        for i in 0..list_len(ordered)? {
            let ri_ptr = list_nth(ordered, i)?;
            if !unnest_test_ri_inner(p, ri_ptr)? {
                let cl = node_inspect(ri_ptr)?.ptrs[0];
                (*spec.ext).heap_where = lappend((*spec.ext).heap_where, pg_copy(cl)?)?;
            }
        }
        if where_order_unsafe_inner(p, br)? {
            return agg_refuse_where(p);
        }
        (*spec.ext).late_joined = late_joined_inner(spec.ext)?;
        let mut late_ok = true;
        (*spec.ext).late_probe = late_probe_plan_inner(p, &mut late_ok)?;
        if !late_ok {
            return agg_refuse_where(p);
        }
        let test_dims_vqual_raises = !(*pv.test_dims).is_null()
            && !spec.vqual.is_null()
            && safety_flag(8, *pv.root, spec.vqual, 0)?;
        if spec.indexqual.is_null() {
            return if test_dims_vqual_raises {
                agg_refuse_where(p)
            } else {
                Ok(true)
            };
        }
        let mut clause =
            core::mem::MaybeUninit::<sift_pg_agg_abi::core_filter_eval::CSiftClause>::zeroed()
                .assume_init();
        let mut cr = SiftUnPgReq::default();
        cr.i32s[0] = 2;
        cr.p[0] = mcxt_current()?;
        cr.p[1] = spec.indexqual;
        cr.p[2] = pv.spec.cast();
        cr.p[3] = (&raw mut clause).cast();
        if exec_op(7, cr)?.u64s[0] == 0 {
            return agg_refuse_where(p);
        }
        (*spec.ext).r#where = spec.indexqual;
        spec.indexqual = ptr::null_mut();
        if any_col(p, is_non_native_qual)? || test_dims_vqual_raises {
            return agg_refuse_where(p);
        }
        Ok(true)
    }
}

unsafe fn vquals_native(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.spec` is valid.
    unsafe {
        let vars = pull_var_clause((*pv.spec).vqual, PVC_RECURSE_PLACEHOLDERS)?;
        let mut ok = true;
        for i in 0..list_len(vars)? {
            let vn = node_inspect(list_nth(vars, i)?)?;
            if vatt_is_json(vn.i32s[1]) {
                continue;
            }
            let cls = unnest_class(vn.u32s[0]);
            let num64 = if vn.u32s[0] == NUMERICOID {
                let mut col = CSiftAggInCol {
                    attno: 0,
                    typid: 0,
                    r#type: 0,
                    scale: 0,
                    prec: 0,
                    path: ptr::null(),
                    numeric_match: ptr::null(),
                    jsonb_cast: false,
                    jint: false,
                };
                sift_agg_vec_type(vn.u32s[0], vn.i32s[3], (&raw mut col).cast())
                    && col.r#type == SVEC_NUM64
            } else {
                true
            };
            ok = cls != SAGG_C_DATUM
                && cls != SAGG_C_NONE
                && num64
                && (vn.u32s[0] != BPCHAROID || pv.jb_exact_values());
            if !ok {
                break;
            }
        }
        list_free(vars)?;
        Ok(ok)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_match_type`.
pub unsafe extern "C" fn sift_agg_unnest_match_type(typid: u32) -> bool {
    pg_call_ret(false, || {
        Ok(sift_rs_un_match_type(typid, get_base_type(typid)?))
    })
}

pub unsafe fn unnest_matches_native_inner(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.spec` is valid.
    unsafe {
        let x = &*(*pv.spec).ext;
        let mut br = [0u32; SIFT_AGG_RESID_COLS];
        let mut bd = [0u32; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
        for i in 0..x.nrcol as usize {
            if x.rcol[i].src == SAGG_SRC_ATTR {
                br[i] = get_base_type(x.rcol[i].typid)?;
            }
        }
        for d in 0..x.ndims as usize {
            for k in 0..x.dim[d].nkeys as usize {
                if xdim_key_is_col(&x.dim[d], k) && x.dim[d].fsrc[k] == SAGG_SRC_ATTR {
                    bd[d * SIFT_STAR_MAX_KEYS + k] = get_base_type(x.dim[d].ftype[k])?;
                }
            }
        }
        Ok(sift_rs_un_matches_native(x, br.as_ptr(), bd.as_ptr()))
    }
}

unsafe fn unnest_computes(p: *mut c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        Ok((!*pv.is_table || table_rows_ok(p)?)
            && sift_rs_un_computes_only_months(pv.spec)
            && (*pv.spec).jsonqual.is_null()
            && store_reads_cols(p)?
            && vquals_native(p)?)
    }
}

pub unsafe fn unnest_compile_inner(
    p: *mut c_void,
    extra: *mut c_void,
    group_exprs: *mut c_void,
) -> Result<bool, SiftError> {
    let mut r = SiftUnPgReq::default();
    r.p[0] = p;
    r.p[1] = extra;
    r.p[2] = group_exprs;
    // SAFETY: `p` is valid.
    Ok(plan_op(18, r)?.u64s[0] != 0 && unsafe { unnest_computes(p)? })
}

pub unsafe fn unnest_ready_inner(p: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: `p` is valid.
    unsafe {
        Ok(unnest_computes(p)?
            && !any_col(p, is_type_tag)?
            && unnest_elem_quals_inner(p)?
            && unnest_where_inner(p)?
            && unnest_matches_native_inner(p)?)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_ready`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_ready(p: *mut c_void) -> bool {
    pg_call_ret(false, || {
        // SAFETY: `p` is valid.
        unsafe { unnest_ready_inner(p) }
    })
}

/// Exported C-ABI replacement for `sift_agg_unnest_filter_as_case`.
///
/// # Safety
/// `p` and `a` must be valid.
pub unsafe extern "C" fn sift_agg_unnest_filter_as_case(
    p: *const c_void,
    a: *mut c_void,
) -> *mut c_void {
    pg_call_ret(a, || {
        let pv = agg_plan_view(p.cast_mut())?;
        // SAFETY: `pv` points to valid `AggPlan` fields.
        unsafe {
            if (*pv.elem_rel).is_null()
                || (!(*pv.xseed).is_null() && (*(*pv.xseed)).elem.r#fn >= SAGG_E_EACH)
            {
                return Ok(a);
            }
            let an = node_inspect(a)?;
            if an.ptrs[1].is_null()
                || list_len(an.ptrs[0])? != 1
                || !an.ptrs[3].is_null()
                || !an.ptrs[2].is_null()
            {
                return Ok(a);
            }
            let te = node_inspect(list_nth(an.ptrs[0], 0)?)?;
            let expr = te.ptrs[0];
            let mut er = SiftUnPgReq::default();
            er.p[0] = *pv.elem_rel;
            let elem_id = plan_op(5, er)?.i32s[0];
            if node_inspect(expr)?.tag == TAG_VAR
                || expr_type(expr)? != FLOAT8OID
                || !bms_equal(
                    pull_varnos((*pv.root).cast(), list_make2(an.ptrs[1], expr)?)?,
                    bms_make_singleton(elem_id)?,
                )?
            {
                return Ok(a);
            }
            let mut cr = SiftUnPgReq::default();
            cr.i32s[0] = 3;
            cr.u32s[0] = FLOAT8OID;
            cr.p[0] = an.ptrs[1];
            cr.p[1] = expr;
            cr.p[2] = make_null_const(FLOAT8OID, -1, 0)?;
            let case_expr = ast_op(35, cr)?.p[0];
            let plain = pg_copy(a)?;
            let mut sr = SiftUnPgReq::default();
            sr.i32s[0] = 7;
            sr.p[0] = plain;
            sr.p[1] = ptr::null_mut();
            sr.p[2] = case_expr;
            ast_op(36, sr)?;
            Ok(plain)
        }
    })
}
