//! BM25 planner INCLUDE attribute tests, semi-join pushdown tests, and bitmap
//! filter pushdown costing (migrated from `src/host_pg/bm25_plan_attr.c`).

use core::ffi::c_void;
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_bm25::planner_math::{
    PushdownSpan, attr_commute_op, attr_op_from_btree_strat, btree_descent_cost,
    filter_estimate_finish, saop_descents as rs_saop_descents, saop_saving_cost as rs_saop_saving,
    span_correlate, span_intersect, span_union,
};
use sift_bm25::planner_rules::{
    attr_is_int_type, attr_saop_op, attr_semi_sj_safe, attr_semi_worthwhile, attr_type_compat,
};
use sift_host::SiftError;

use super::plan_ast::{
    BOOLOID, BTEQUAL_STRAT, BTGREATER_STRAT, BTGREATEREQUAL_STRAT, BTLESS_STRAT, BTLESSEQUAL_STRAT,
    BTREE_AM_OID, NT_BITMAPAND, NT_BITMAPANDPATH, NT_BITMAPHEAPPATH, NT_BITMAPINDEXSCAN,
    NT_BITMAPOR, NT_BITMAPORPATH, NT_BOOLEXPR, NT_CONST, NT_INDEXPATH, NT_NULLTEST, NT_OPEXPR,
    NT_PARAM, NT_SAOP, NT_VAR, SIFT_AT_EQ, SIFT_AT_ISNULL, SIFT_AT_NE, SIFT_AT_NOT_IN,
    SIFT_AT_NOTNULL, SIFT_ATTR_MAXCOLS, SIFT_PUSHDOWN_OFF, bms_add_member, bms_is_member,
    bms_is_singleton, bms_next_member, bms_singleton_member, copy_object, index_clause_info,
    list_append, list_len, list_nth, list_nth_oid, list_truncate, make_int8_blob_const,
    make_int8_const, make_oid_const, node_inspect, planner_globals, root_info, strip_implicit,
    strip_relabel,
};
use super::plan_match::rinfo_pushable;
use super::{Bm25PgCall, pg_op};
use crate::guard::opt_slice;
use crate::host_ops::r3_host_pfree;

use sift_pg_base::abi::consts::RELKIND_RELATION;
use sift_pg_base::abi::engine::plan::IS_NULL;
const PG_BLCKSZ: u32 = sift_abi::pg::BLCKSZ as u32;
use sift_abi::pg::NOT_EXPR;
const WHOLE_HEAP: PushdownSpan = PushdownSpan { lo: 0.0, hi: 1.0 };

pub(crate) fn scan_include_col(
    ii: *mut c_void,
    expr: *mut c_void,
) -> Result<(i32, u32), SiftError> {
    let base = strip_relabel(expr)?;
    let vi = node_inspect(base)?;
    if vi.i[1] != NT_VAR {
        return Ok((-1, 0));
    }
    let varno = vi.i[2] as u32;
    let varattno = vi.i[3] as i32;
    let vartype = vi.u[0] as u32;
    let varlevelsup = vi.i[4];
    if varlevelsup != 0 || !attr_is_int_type(vartype) {
        return Ok((-1, 0));
    }
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = ii;
    })?;
    let relid = idx.u[1] as u32;
    if varno != relid {
        return Ok((-1, 0));
    }
    let nkey = idx.i[2] as usize;
    let ncols = idx.i[3] as usize;
    let keys = unsafe { opt_slice(idx.p[1].cast::<i32>(), ncols) };
    let end = ncols.min(nkey + SIFT_ATTR_MAXCOLS);
    for (j, &k) in keys[nkey..end].iter().enumerate() {
        if k == varattno {
            return Ok((j as i32, vartype));
        }
    }
    Ok((-1, 0))
}

fn cmp_op(opno: u32, coltype: u32) -> Result<i32, SiftError> {
    let r = pg_op(20, 4, |c| {
        c.i[1] = 3;
        c.u[0] = u64::from(opno);
        c.u[1] = u64::from(coltype);
    })?;
    if !r.b[0] {
        return Ok(-1);
    }
    let strat = r.i[2] as i32;
    if strat == 0 && r.b[1] {
        return Ok(SIFT_AT_NE);
    }
    Ok(attr_op_from_btree_strat(strat))
}

fn add_test(
    mut tests: *mut c_void,
    col: i32,
    op: i32,
    v: i64,
    set: &[i64],
    param_idx: i32,
) -> Result<*mut c_void, SiftError> {
    tests = list_append(tests, make_int8_const(i64::from(col))?)?;
    tests = list_append(tests, make_int8_const(i64::from(op))?)?;
    tests = list_append(tests, make_int8_const(v)?)?;
    tests = list_append(tests, make_int8_blob_const(set)?)?;
    tests = list_append(tests, make_int8_const(i64::from(param_idx))?)?;
    Ok(tests)
}

fn attr_param_node(n: *mut c_void, coltype: u32, array: bool) -> Result<*mut c_void, SiftError> {
    let base = strip_relabel(n)?;
    let pi = node_inspect(base)?;
    if pi.i[1] != NT_PARAM {
        return Ok(ptr::null_mut());
    }
    if pi.i[2] != i64::from(pg_layout().param_extern)
        && pi.i[2] != i64::from(pg_layout().param_exec)
    {
        return Ok(ptr::null_mut());
    }
    let ptype = pi.u[0] as u32;
    let t = if array {
        pg_op(20, 4, |c| {
            c.i[1] = 4;
            c.u[0] = u64::from(ptype);
        })?
        .u[1] as u32
    } else {
        ptype
    };
    Ok(if attr_type_compat(coltype, t) {
        base
    } else {
        ptr::null_mut()
    })
}

fn qual_test(
    ii: *mut c_void,
    clause: *mut c_void,
    tests: &mut *mut c_void,
    params: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let ci = node_inspect(clause)?;
    match ci.i[1] {
        NT_VAR => {
            let (col, ty) = scan_include_col(ii, clause)?;
            if col >= 0 && ty == BOOLOID {
                *tests = add_test(*tests, col, SIFT_AT_EQ, 1, &[], -1)?;
                return Ok(true);
            }
        }
        NT_BOOLEXPR if ci.i[2] == NOT_EXPR => {
            let arg = list_nth(ci.p[1], 0)?;
            if node_inspect(arg)?.i[1] == NT_VAR {
                let (col, ty) = scan_include_col(ii, arg)?;
                if col >= 0 && ty == BOOLOID {
                    *tests = add_test(*tests, col, SIFT_AT_EQ, 0, &[], -1)?;
                    return Ok(true);
                }
            }
        }
        NT_NULLTEST => {
            if ci.b[0] {
                return Ok(false);
            }
            let (col, _) = scan_include_col(ii, ci.p[1])?;
            if col >= 0 {
                let op = if ci.i[2] == IS_NULL as i64 {
                    SIFT_AT_ISNULL
                } else {
                    SIFT_AT_NOTNULL
                };
                *tests = add_test(*tests, col, op, 0, &[], -1)?;
                return Ok(true);
            }
        }
        NT_OPEXPR if list_len(ci.p[1])? == 2 => {
            let l = list_nth(ci.p[1], 0)?;
            let r = list_nth(ci.p[1], 1)?;
            let opno = ci.u[0] as u32;
            let (col, ty, val, code) = {
                let (lc, lt) = scan_include_col(ii, l)?;
                if lc >= 0 {
                    (lc, lt, r, cmp_op(opno, lt)?)
                } else {
                    let (rc, rt) = scan_include_col(ii, r)?;
                    if rc >= 0 {
                        (rc, rt, l, attr_commute_op(cmp_op(opno, rt)?))
                    } else {
                        return Ok(false);
                    }
                }
            };
            if code < 0 {
                return Ok(false);
            }
            let vi = node_inspect(val)?;
            if vi.i[1] == NT_CONST {
                let ctype = vi.u[0] as u32;
                if vi.b[0] || !attr_type_compat(ty, ctype) {
                    return Ok(false);
                }
                let dv = pg_op(20, 4, |c| {
                    c.i[1] = 5;
                    c.u[0] = u64::from(ctype);
                    c.u[1] = vi.u[1];
                })?
                .i[2];
                *tests = add_test(*tests, col, code, dv, &[], -1)?;
                return Ok(true);
            }
            let p = attr_param_node(val, ty, false)?;
            if p.is_null() {
                return Ok(false);
            }
            let pidx = list_len(*params)? as i32;
            *tests = add_test(*tests, col, code, 0, &[], pidx)?;
            *params = list_append(*params, copy_object(p)?)?;
            return Ok(true);
        }
        NT_SAOP if list_len(ci.p[1])? == 2 => {
            let (col, ty) = scan_include_col(ii, list_nth(ci.p[1], 0)?)?;
            if col < 0 {
                return Ok(false);
            }
            let op = attr_saop_op(ci.b[0], cmp_op(ci.u[0] as u32, ty)?);
            if op < 0 {
                return Ok(false);
            }
            let rhs = list_nth(ci.p[1], 1)?;
            let ri = node_inspect(rhs)?;
            if ri.i[1] == NT_CONST {
                if ri.b[0] {
                    return Ok(false);
                }
                let elem_ty = pg_op(20, 4, |c| {
                    c.i[1] = 4;
                    c.u[0] = ri.u[0];
                })?
                .u[1] as u32;
                if !attr_type_compat(ty, elem_ty) {
                    return Ok(false);
                }
                let arr = pg_op(20, 4, |c| {
                    c.i[1] = 6;
                    c.u[0] = ri.u[1];
                })?;
                let m = arr.i[2] as i32;
                let set_ptr = arr.p[0].cast::<i64>();
                let any_null = arr.b[0];
                if m < 0 {
                    return Ok(false);
                }
                if op == SIFT_AT_NOT_IN && any_null {
                    if !set_ptr.is_null() {
                        unsafe { r3_host_pfree(set_ptr.cast()) };
                    }
                    *tests = add_test(*tests, col, SIFT_AT_NOT_IN, 0, &[], -1)?;
                    return Ok(true);
                }
                if m == 0 {
                    return Ok(false);
                }
                let slice = unsafe { opt_slice(set_ptr, m as usize) };
                let res = add_test(*tests, col, op, 0, slice, -1);
                unsafe { r3_host_pfree(set_ptr.cast()) };
                *tests = res?;
                return Ok(true);
            }
            let p = attr_param_node(rhs, ty, true)?;
            if p.is_null() {
                return Ok(false);
            }
            let pidx = list_len(*params)? as i32;
            *tests = add_test(*tests, col, op, 0, &[], pidx)?;
            *params = list_append(*params, copy_object(p)?)?;
            return Ok(true);
        }
        _ => {}
    }
    Ok(false)
}

pub(crate) fn scan_attr_tests(
    root: *mut c_void,
    rel: *mut c_void,
    ii: *mut c_void,
    residual: *mut c_void,
) -> Result<(*mut c_void, *mut c_void, f64, bool), SiftError> {
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = ii;
    })?;
    if idx.i[3] <= idx.i[2] {
        return Ok((ptr::null_mut(), ptr::null_mut(), 1.0, false));
    }
    let mut tests = ptr::null_mut();
    let mut params = ptr::null_mut();
    let mut tested = ptr::null_mut();
    let nres = list_len(residual)?;
    for i in 0..nres {
        let rinfo = list_nth(residual, i)?;
        let clause = node_inspect(rinfo)?.p[1];
        let before = tests;
        let pbefore = list_len(params)?;
        let volatile = pg_op(20, 4, |c| {
            c.i[1] = 7;
            c.p[0] = clause;
        })?
        .b[0];
        if volatile || !qual_test(ii, clause, &mut tests, &mut params)? {
            tests = before;
            params = list_truncate(params, pbefore)?;
        } else {
            tested = list_append(tested, rinfo)?;
        }
    }
    let relid = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?
    .u[0] as u32;
    let sel = if !tested.is_null() {
        pg_op(21, 2, |c| {
            c.i[1] = 0;
            c.p[0] = root;
            c.p[1] = tested;
            c.u[0] = u64::from(relid);
        })?
        .f[0]
    } else {
        1.0
    };
    let all = !tested.is_null() && list_len(tested)? == nres;
    Ok((tests, params, sel, all))
}

fn add_semi(
    root: *mut c_void,
    relid: u32,
    ii: *mut c_void,
    docs_side: *mut c_void,
    key_side: *mut c_void,
    opno: u32,
    semi: &mut *mut c_void,
    rels: &mut *mut c_void,
    sel: &mut f64,
) -> Result<bool, SiftError> {
    let (col, ty) = scan_include_col(ii, docs_side)?;
    if col < 0 || key_side.is_null() || cmp_op(opno, ty)? != SIFT_AT_EQ {
        return Ok(false);
    }
    let kv = node_inspect(key_side)?;
    if kv.i[1] != NT_VAR {
        return Ok(false);
    }
    let kvarno = kv.i[2] as u32;
    let kvarattno = kv.i[3];
    let kvartype = kv.u[0] as u32;
    if kv.i[4] != 0
        || kvarno == relid
        || !attr_type_compat(ty, kvartype)
        || bms_is_member(kvarno as i32, *rels)?
    {
        return Ok(false);
    }
    let dim_info = pg_op(21, 1, |c| {
        c.i[1] = 3;
        c.p[0] = root;
        c.u[0] = u64::from(kvarno);
    })?;
    if dim_info.p[1].is_null()
        || dim_info.i[2] != i64::from(pg_layout().relopt_baserel)
        || dim_info.i[3] != i64::from(pg_layout().rte_relation)
        || dim_info.b[0]
        || dim_info.i[4] != i64::from(RELKIND_RELATION)
        || dim_info.p[2].is_null()
    {
        return Ok(false);
    }
    let max_set = dim_info.i[5];
    if !attr_semi_worthwhile(dim_info.f[0], dim_info.u[2] as u32, max_set, PG_BLCKSZ) {
        return Ok(false);
    }
    let mut quals = ptr::null_mut();
    let nri = list_len(dim_info.p[2])?;
    for i in 0..nri {
        let ri = list_nth(dim_info.p[2], i)?;
        let clause = node_inspect(ri)?.p[1];
        let bad = pg_op(20, 4, |c| {
            c.i[1] = 8;
            c.p[0] = clause;
        })?
        .b[0];
        if bad || !rinfo_pushable(ri)? {
            return Ok(false);
        }
        quals = list_append(quals, copy_object(clause)?)?;
    }
    *semi = list_append(*semi, make_oid_const(dim_info.u[1] as u32)?)?;
    *semi = list_append(*semi, make_int8_const(i64::from(col))?)?;
    *semi = list_append(*semi, make_int8_const(kvarattno)?)?;
    *semi = list_append(*semi, quals)?;
    *rels = bms_add_member(*rels, kvarno as i32)?;
    *sel *= (dim_info.f[1] / dim_info.f[0]).min(1.0);
    Ok(true)
}

fn semi_var_pair(
    a: *mut c_void,
    b: *mut c_void,
    relid: u32,
    dim_relid: u32,
) -> Result<Option<(*mut c_void, *mut c_void, bool)>, SiftError> {
    let a = strip_implicit(a)?;
    let b = strip_implicit(b)?;
    let va = node_inspect(a)?;
    let vb = node_inspect(b)?;
    if va.i[1] != NT_VAR || vb.i[1] != NT_VAR || !va.p[1].is_null() || !vb.p[1].is_null() {
        return Ok(None);
    }
    let ano = va.i[2] as u32;
    let bno = vb.i[2] as u32;
    if ano == relid && (dim_relid == 0 || bno == dim_relid) && bno != relid {
        return Ok(Some((a, b, false)));
    }
    if bno == relid && (dim_relid == 0 || ano == dim_relid) && ano != relid {
        return Ok(Some((b, a, true)));
    }
    Ok(None)
}

fn semi_pair_safe(root: *mut c_void, relid: u32, dim_relid: u32) -> Result<bool, SiftError> {
    let join_info = root_info(root)?.p[2];
    let n = list_len(join_info)?;
    for i in 0..n {
        let sj = pg_op(21, 1, |c| {
            c.i[1] = 4;
            c.p[0] = list_nth(join_info, i).unwrap_or(ptr::null_mut());
        })?;
        let dim_only =
            bms_is_singleton(sj.p[3])? && bms_singleton_member(sj.p[3])? as u32 == dim_relid;
        let ok = attr_semi_sj_safe(
            sj.i[2] as i32,
            bms_is_member(relid as i32, sj.p[1])?,
            bms_is_member(relid as i32, sj.p[2])?,
            bms_is_member(relid as i32, sj.p[3])?,
            bms_is_member(relid as i32, sj.p[4])?,
            bms_is_member(dim_relid as i32, sj.p[1])?,
            bms_is_member(dim_relid as i32, sj.p[2])?,
            bms_is_member(dim_relid as i32, sj.p[3])?,
            bms_is_member(dim_relid as i32, sj.p[4])?,
            dim_only,
        );
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn scan_semi_tests(
    root: *mut c_void,
    rel: *mut c_void,
    ii: *mut c_void,
) -> Result<(*mut c_void, *mut c_void, f64), SiftError> {
    let ri = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?;
    if bms_is_singleton(ri.p[1])? {
        return Ok((ptr::null_mut(), ptr::null_mut(), 1.0));
    }
    let rel_info = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?;
    let relid = rel_info.u[0] as u32;
    let mut semi = ptr::null_mut();
    let mut rels = ptr::null_mut();
    let mut sel = 1.0f64;
    let mut idx = -1i32;
    loop {
        idx = bms_next_member(rel_info.p[4], idx)?;
        if idx < 0 {
            break;
        }
        let ec = list_nth(ri.p[3], idx as usize)?;
        let eci = pg_op(21, 1, |c| {
            c.i[1] = 5;
            c.p[0] = ec;
        })?;
        if eci.b[0] || eci.b[1] || list_len(eci.p[1])? != 2 {
            continue;
        }
        let em1 = pg_op(21, 1, |c| {
            c.i[1] = 6;
            c.p[0] = list_nth(eci.p[1], 0).unwrap_or(ptr::null_mut());
        })?;
        let em2 = pg_op(21, 1, |c| {
            c.i[1] = 6;
            c.p[0] = list_nth(eci.p[1], 1).unwrap_or(ptr::null_mut());
        })?;
        if em1.b[0] || em2.b[0] {
            continue;
        }
        let Some((mine, other, _)) = semi_var_pair(em1.p[1], em2.p[1], relid, 0)? else {
            continue;
        };
        let ovar = node_inspect(other)?;
        let mvar = node_inspect(mine)?;
        if !semi_pair_safe(root, relid, ovar.i[2] as u32)? {
            continue;
        }
        let opfam = list_nth_oid(eci.p[2], 0)?;
        let opno = pg_op(20, 4, |c| {
            c.i[1] = 9;
            c.u[0] = u64::from(opfam);
            c.u[1] = mvar.u[0];
            c.u[2] = ovar.u[0];
            c.i[2] = i64::from(BTEQUAL_STRAT);
        })?
        .u[3] as u32;
        if opno != 0 {
            let _ = add_semi(
                root, relid, ii, mine, other, opno, &mut semi, &mut rels, &mut sel,
            )?;
        }
    }
    let nj = list_len(ri.p[2])?;
    for i in 0..nj {
        let sj = pg_op(21, 1, |c| {
            c.i[1] = 4;
            c.p[0] = list_nth(ri.p[2], i).unwrap_or(ptr::null_mut());
        })?;
        if sj.i[2] != i64::from(pg_layout().join_semi)
            || !bms_is_singleton(sj.p[3])?
            || !bms_is_member(relid as i32, sj.p[1])?
        {
            continue;
        }
        let dim_relid = bms_singleton_member(sj.p[3])? as u32;
        if !semi_pair_safe(root, relid, dim_relid)? {
            continue;
        }
        let nji = list_len(rel_info.p[3])?;
        for j in 0..nji {
            let rinfo = list_nth(rel_info.p[3], j)?;
            let rni = node_inspect(rinfo)?;
            if rni.p[2].is_null() {
                continue;
            }
            let op = node_inspect(rni.p[1])?;
            if op.i[1] != NT_OPEXPR || list_len(op.p[1])? != 2 {
                continue;
            }
            let Some((mine, other, swapped)) = semi_var_pair(
                list_nth(op.p[1], 0)?,
                list_nth(op.p[1], 1)?,
                relid,
                dim_relid,
            )?
            else {
                continue;
            };
            let opno = if swapped {
                pg_op(20, 4, |c| {
                    c.i[1] = 10;
                    c.u[0] = op.u[0];
                })?
                .u[1] as u32
            } else {
                op.u[0] as u32
            };
            let mvar = node_inspect(mine)?;
            let ovar = node_inspect(other)?;
            let eq_opno = pg_op(20, 4, |c| {
                c.i[1] = 9;
                c.u[0] = u64::from(list_nth_oid(rni.p[2], 0).unwrap_or(0));
                c.u[1] = mvar.u[0];
                c.u[2] = ovar.u[0];
                c.i[2] = i64::from(BTEQUAL_STRAT);
            })?
            .u[3] as u32;
            if opno != 0 && opno == eq_opno {
                let _ = add_semi(
                    root, relid, ii, mine, other, opno, &mut semi, &mut rels, &mut sel,
                )?;
            }
        }
    }
    Ok((semi, rels, sel))
}

/* ---- Bitmap filter pushdown (`bm25_plan_attr.c` lines 420-841) ---- */

pub(crate) fn filter_bitmap_path(
    root: *mut c_void,
    rel: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let g = planner_globals()?;
    if g.filter_pushdown == SIFT_PUSHDOWN_OFF || !g.enable_bitmapscan {
        return Ok(ptr::null_mut());
    }
    let rel_info = pg_op(21, 0, |c| {
        c.i[1] = 0;
        c.p[0] = rel;
    })?;
    if !rel_info.p[6].is_null() {
        return Ok(ptr::null_mut());
    }
    let cat = super::plan_ast::catalog_oids()?;
    let mut usable = ptr::null_mut();
    let ni = list_len(rel_info.p[2])?;
    for i in 0..ni {
        let ii = list_nth(rel_info.p[2], i)?;
        let info = pg_op(21, 1, |c| {
            c.i[1] = 2;
            c.p[0] = ii;
        })?;
        if info.u[2] as u32 != cat.am && info.b[1] {
            usable = list_append(usable, ii)?;
        }
    }
    if usable.is_null() {
        return Ok(ptr::null_mut());
    }
    let paths = pg_op(21, 2, |c| {
        c.i[1] = 1;
        c.p[0] = root;
        c.p[1] = rel;
        c.p[2] = usable;
    })?
    .p[3];
    let mut best: *mut c_void = ptr::null_mut();
    let mut best_cost = f64::INFINITY;
    let np = list_len(paths)?;
    for i in 0..np {
        let p = list_nth(paths, i)?;
        let pi = node_inspect(p)?;
        if pi.i[1] == NT_BITMAPHEAPPATH
            && pi.p[2].is_null()
            && (best.is_null() || pi.f[1] < best_cost)
        {
            best = p;
            best_cost = pi.f[1];
        }
    }
    Ok(best)
}

fn index_correlation(
    root: *mut c_void,
    rel: *mut c_void,
    ii: *mut c_void,
) -> Result<f64, SiftError> {
    Ok(pg_op(21, 2, |c| {
        c.i[1] = 2;
        c.p[0] = root;
        c.p[1] = rel;
        c.p[2] = ii;
    })?
    .f[0])
}

fn qual_span(
    root: *mut c_void,
    rel: *mut c_void,
    ii: *mut c_void,
    qual: *mut c_void,
) -> Result<PushdownSpan, SiftError> {
    let qb = pg_op(21, 2, |c| {
        c.i[1] = 3;
        c.p[0] = ii;
        c.p[1] = qual;
    })?;
    if !qb.b[0] {
        return Ok(WHOLE_HEAP);
    }
    let strat = qb.i[2] as i32;
    let valtype = qb.u[0] as u32;
    let min_v = qb.u[1];
    let max_v = qb.u[2];
    let mut span = WHOLE_HEAP;
    if strat == BTEQUAL_STRAT || strat == BTGREATER_STRAT || strat == BTGREATEREQUAL_STRAT {
        span.lo = pg_op(21, 2, |c| {
            c.i[1] = 4;
            c.p[0] = root;
            c.p[1] = rel;
            c.p[2] = ii;
            c.i[2] = i64::from(BTLESS_STRAT);
            c.u[0] = u64::from(valtype);
            c.u[1] = min_v;
        })?
        .f[0];
    }
    if strat == BTEQUAL_STRAT || strat == BTLESS_STRAT || strat == BTLESSEQUAL_STRAT {
        span.hi = 1.0
            - pg_op(21, 2, |c| {
                c.i[1] = 4;
                c.p[0] = root;
                c.p[1] = rel;
                c.p[2] = ii;
                c.i[2] = i64::from(BTGREATER_STRAT);
                c.u[0] = u64::from(valtype);
                c.u[1] = max_v;
            })?
            .f[0];
    }
    Ok(span)
}

fn path_span(
    root: *mut c_void,
    rel: *mut c_void,
    path: *mut c_void,
) -> Result<PushdownSpan, SiftError> {
    let pi = node_inspect(path)?;
    match pi.i[1] {
        NT_BITMAPANDPATH => {
            let mut span = WHOLE_HEAP;
            let n = list_len(pi.p[1])?;
            for i in 0..n {
                span = span_intersect(span, path_span(root, rel, list_nth(pi.p[1], i)?)?);
            }
            Ok(span)
        }
        NT_BITMAPORPATH => {
            let mut span = PushdownSpan { lo: 1.0, hi: 0.0 };
            let n = list_len(pi.p[1])?;
            for i in 0..n {
                span = span_union(span, path_span(root, rel, list_nth(pi.p[1], i)?)?);
            }
            Ok(span)
        }
        NT_INDEXPATH => {
            let ii = pi.p[1];
            let idx = pg_op(21, 1, |c| {
                c.i[1] = 2;
                c.p[0] = ii;
            })?;
            let key0 = if idx.i[3] > 0 {
                unsafe { *idx.p[1].cast::<i32>() }
            } else {
                0
            };
            if idx.u[2] as u32 != BTREE_AM_OID || key0 == 0 {
                return Ok(WHOLE_HEAP);
            }
            let rho = index_correlation(root, rel, ii)?;
            let mut span = WHOLE_HEAP;
            let nic = list_len(pi.p[2])?;
            for i in 0..nic {
                let ic = pg_op(21, 1, |c| {
                    c.i[1] = 7;
                    c.p[0] = list_nth(pi.p[2], i).unwrap_or(ptr::null_mut());
                })?;
                if ic.i[2] == 0 {
                    let nq = list_len(ic.p[1])?;
                    for j in 0..nq {
                        let clause = node_inspect(list_nth(ic.p[1], j)?)?.p[1];
                        span = span_intersect(span, qual_span(root, rel, ii, clause)?);
                    }
                }
            }
            Ok(span_correlate(span, rho))
        }
        _ => Ok(WHOLE_HEAP),
    }
}

fn saop_saving_calc(
    root: *mut c_void,
    rel: *mut c_void,
    path: *mut c_void,
) -> Result<f64, SiftError> {
    let pi = node_inspect(path)?;
    if pi.i[1] == NT_BITMAPANDPATH || pi.i[1] == NT_BITMAPORPATH {
        let mut sum = 0.0;
        let n = list_len(pi.p[1])?;
        for i in 0..n {
            sum += saop_saving_calc(root, rel, list_nth(pi.p[1], i)?)?;
        }
        return Ok(sum);
    }
    if pi.i[1] != NT_INDEXPATH {
        return Ok(0.0);
    }
    let ii = pi.p[1];
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = ii;
    })?;
    if idx.u[2] as u32 != BTREE_AM_OID {
        return Ok(0.0);
    }
    let key0 = if idx.i[3] > 0 {
        unsafe { *idx.p[1].cast::<i32>() }
    } else {
        0
    };
    let mut scans = 1.0f64;
    let mut range = 1.0f64;
    for i in 0..list_len(pi.p[2])? {
        let ic = index_clause_info(list_nth(pi.p[2], i)?)?;
        for j in 0..list_len(ic.p[1])? {
            let clause = node_inspect(list_nth(ic.p[1], j)?)?.p[1];
            let ci = node_inspect(clause)?;
            if ci.i[1] == NT_SAOP {
                scans *= pg_op(21, 2, |c| {
                    c.i[1] = 5;
                    c.p[0] = root;
                    c.p[1] = list_nth(ci.p[1], 1).unwrap_or(ptr::null_mut());
                })?
                .f[0];
                if ic.i[2] == 0 && key0 != 0 {
                    let vals = qual_span(root, rel, ii, clause)?;
                    range = range.min((vals.hi - vals.lo).max(0.0));
                }
            }
        }
    }
    if scans <= 1.0 {
        return Ok(0.0);
    }
    let est = pg_op(21, 2, |c| {
        c.i[1] = 6;
        c.p[0] = root;
        c.p[1] = path;
    })?;
    let g = planner_globals()?;
    let descents = rs_saop_descents(idx.u[3] as f64, range, scans);
    let dcost = btree_descent_cost(idx.f[0], idx.i[4] as i32, g.cpu_operator_cost);
    Ok(rs_saop_saving(
        pi.f[0],
        est.f[0],
        est.f[1],
        descents,
        dcost,
        g.random_page_cost,
        g.seq_page_cost,
    ))
}

#[derive(Copy, Clone, Default)]
pub(crate) struct FilterEst {
    pub cost: f64,
    pub sel: f64,
    pub start: f64,
    pub span: f64,
}

pub(crate) fn filter_estimate(
    root: *mut c_void,
    rel: *mut c_void,
    bp: *mut c_void,
) -> Result<FilterEst, SiftError> {
    let bm = pg_op(21, 2, |c| {
        c.i[1] = 7;
        c.p[0] = root;
        c.p[1] = rel;
        c.p[2] = bp;
    })?;
    let bitmapqual = bm.p[3];
    let pages = bm.f[0];
    let mut index_cost = bm.f[1];
    let bitmap_sel = bm.f[2];
    let tuples = bm.f[3];
    let rel_tuples = bm.u[0] as f64;
    let rel_pages = bm.u[1] as f64;
    let maxentries = bm.u[2] as f64;
    index_cost -= saop_saving_calc(root, rel, bitmapqual)?;
    let corr = if node_inspect(bitmapqual)?.i[1] == NT_INDEXPATH {
        index_correlation(root, rel, node_inspect(bitmapqual)?.p[1])?
    } else {
        0.0
    };
    let g = planner_globals()?;
    let span = path_span(root, rel, bitmapqual)?;
    let (sel, cost, start, sp) = filter_estimate_finish(
        tuples,
        rel_tuples,
        rel_pages,
        pages,
        index_cost,
        corr,
        maxentries,
        2.0 * g.cpu_tuple_cost,
        span,
        bitmap_sel,
    );
    Ok(FilterEst {
        cost,
        sel,
        start,
        span: sp,
    })
}

pub(crate) fn filter_plan_deps(root: *mut c_void, bitmap: *mut c_void) -> Result<(), SiftError> {
    let bi = node_inspect(bitmap)?;
    match bi.i[1] {
        NT_BITMAPINDEXSCAN => {
            let _ = pg_op(21, 2, |c| {
                c.i[1] = 8;
                c.p[0] = root;
                c.u[0] = bi.u[0];
            })?;
        }
        NT_BITMAPAND | NT_BITMAPOR => {
            let n = list_len(bi.p[1])?;
            for i in 0..n {
                filter_plan_deps(root, list_nth(bi.p[1], i)?)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn dispatch_entry(id: i32, c: &mut Bm25PgCall) -> Result<(), SiftError> {
    match id {
        70 => {
            c.p[2] = filter_bitmap_path(c.p[0], c.p[1])?;
        }
        71 => {
            let est = filter_estimate(c.p[0], c.p[1], c.p[2])?;
            c.f[0] = est.cost;
            c.f[1] = est.sel;
            c.f[2] = est.start;
            c.f[3] = est.span;
        }
        72 => filter_plan_deps(c.p[0], c.p[1])?,
        _ => {
            return Err(SiftError::Invariant {
                msg: format!("unknown plan_attr entry id {id}"),
            });
        }
    }
    Ok(())
}
