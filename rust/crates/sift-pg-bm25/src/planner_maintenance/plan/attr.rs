//! BM25 planner INCLUDE attribute tests, semi-join pushdown tests, and bitmap
//! filter pushdown costing (migrated from `src/host_pg/bm25_plan_attr.c`).

use crate::planner_maintenance::hook_dispatch;
use crate::planner_maintenance::host;
use crate::planner_maintenance::planner;
use crate::planner_maintenance::planner_costs;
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

use crate::dispatch::pg_pfree;
use crate::guard::opt_slice;
use crate::planner_maintenance::plan::ast::BOOLOID;
use crate::planner_maintenance::plan::ast::BTEQUAL_STRAT;
use crate::planner_maintenance::plan::ast::BTGREATER_STRAT;
use crate::planner_maintenance::plan::ast::BTGREATEREQUAL_STRAT;
use crate::planner_maintenance::plan::ast::BTLESS_STRAT;
use crate::planner_maintenance::plan::ast::BTLESSEQUAL_STRAT;
use crate::planner_maintenance::plan::ast::BTREE_AM_OID;
use crate::planner_maintenance::plan::ast::NT_BITMAPAND;
use crate::planner_maintenance::plan::ast::NT_BITMAPANDPATH;
use crate::planner_maintenance::plan::ast::NT_BITMAPHEAPPATH;
use crate::planner_maintenance::plan::ast::NT_BITMAPINDEXSCAN;
use crate::planner_maintenance::plan::ast::NT_BITMAPOR;
use crate::planner_maintenance::plan::ast::NT_BITMAPORPATH;
use crate::planner_maintenance::plan::ast::NT_BOOLEXPR;
use crate::planner_maintenance::plan::ast::NT_CONST;
use crate::planner_maintenance::plan::ast::NT_INDEXPATH;
use crate::planner_maintenance::plan::ast::NT_NULLTEST;
use crate::planner_maintenance::plan::ast::NT_OPEXPR;
use crate::planner_maintenance::plan::ast::NT_PARAM;
use crate::planner_maintenance::plan::ast::NT_SAOP;
use crate::planner_maintenance::plan::ast::NT_VAR;
use crate::planner_maintenance::plan::ast::SIFT_AT_EQ;
use crate::planner_maintenance::plan::ast::SIFT_AT_ISNULL;
use crate::planner_maintenance::plan::ast::SIFT_AT_NE;
use crate::planner_maintenance::plan::ast::SIFT_AT_NOT_IN;
use crate::planner_maintenance::plan::ast::SIFT_AT_NOTNULL;
use crate::planner_maintenance::plan::ast::SIFT_ATTR_MAXCOLS;
use crate::planner_maintenance::plan::ast::SIFT_PUSHDOWN_OFF;
use crate::planner_maintenance::plan::ast::bms_add_member;
use crate::planner_maintenance::plan::ast::bms_is_member;
use crate::planner_maintenance::plan::ast::bms_is_singleton;
use crate::planner_maintenance::plan::ast::bms_next_member;
use crate::planner_maintenance::plan::ast::bms_singleton_member;
use crate::planner_maintenance::plan::ast::copy_object;
use crate::planner_maintenance::plan::ast::index_clause_info;
use crate::planner_maintenance::plan::ast::list_append;
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;
use crate::planner_maintenance::plan::ast::list_nth_oid;
use crate::planner_maintenance::plan::ast::list_truncate;
use crate::planner_maintenance::plan::ast::make_int8_blob_const;
use crate::planner_maintenance::plan::ast::make_int8_const;
use crate::planner_maintenance::plan::ast::make_oid_const;
use crate::planner_maintenance::plan::ast::node_inspect;
use crate::planner_maintenance::plan::ast::planner_globals;
use crate::planner_maintenance::plan::ast::root_info;
use crate::planner_maintenance::plan::ast::strip_implicit;
use crate::planner_maintenance::plan::ast::strip_relabel;
use crate::planner_maintenance::plan_match::rinfo_pushable;

use sift_pg_base::abi::consts::RELKIND_RELATION;
use sift_pg_base::abi::engine::plan::IS_NULL;
const PG_BLCKSZ: u32 = sift_abi::pg::BLCKSZ as u32;
use sift_abi::pg::NOT_EXPR;
const WHOLE_HEAP: PushdownSpan = PushdownSpan { lo: 0.0, hi: 1.0 };

pub(crate) fn scan_include_col(
    ii: *mut sift_abi::HostIndexOptInfo,
    expr: *mut sift_abi::PgNode,
) -> Result<(i32, u32), SiftError> {
    let base = strip_relabel(expr)?;
    let vi = node_inspect(base);
    if vi.tag != NT_VAR {
        return Ok((-1, 0));
    }
    let varno = vi.kind as u32;
    let varattno = vi.number as i32;
    let vartype = vi.oid as u32;
    let varlevelsup = vi.level;
    if varlevelsup != 0 || !attr_is_int_type(vartype) {
        return Ok((-1, 0));
    }
    let idx = crate::planner_maintenance::plan::ast::idx_info(ii);
    let relid = idx.relid as u32;
    if varno != relid {
        return Ok((-1, 0));
    }
    let nkey = idx.nkeys as usize;
    let ncols = idx.columns as usize;
    let keys = unsafe { opt_slice(idx.keys.cast::<i32>(), ncols) };
    let end = ncols.min(nkey + SIFT_ATTR_MAXCOLS);
    for (j, &k) in keys[nkey..end].iter().enumerate() {
        if k == varattno {
            return Ok((j as i32, vartype));
        }
    }
    Ok((-1, 0))
}

fn cmp_op(opno: u32, coltype: u32) -> Result<i32, SiftError> {
    let r = planner::strategy(u64::from(opno), u64::from(coltype))?;
    if !r.valid {
        return Ok(-1);
    }
    let strat = r.strategy as i32;
    if strat == 0 && r.negated {
        return Ok(SIFT_AT_NE);
    }
    Ok(attr_op_from_btree_strat(strat))
}

fn add_test(
    mut tests: *mut sift_abi::PgList,
    col: i32,
    op: i32,
    v: i64,
    set: &[i64],
    param_idx: i32,
) -> Result<*mut sift_abi::PgList, SiftError> {
    tests = list_append(tests, make_int8_const(i64::from(col))?)?;
    tests = list_append(tests, make_int8_const(i64::from(op))?)?;
    tests = list_append(tests, make_int8_const(v)?)?;
    tests = list_append(tests, make_int8_blob_const(set)?)?;
    tests = list_append(tests, make_int8_const(i64::from(param_idx))?)?;
    Ok(tests)
}

fn attr_param_node(
    n: *mut sift_abi::PgNode,
    coltype: u32,
    array: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let base = strip_relabel(n)?;
    let pi = node_inspect(base);
    if pi.tag != NT_PARAM {
        return Ok(ptr::null_mut());
    }
    if pi.kind != i64::from(pg_layout().param_extern)
        && pi.kind != i64::from(pg_layout().param_exec)
    {
        return Ok(ptr::null_mut());
    }
    let ptype = pi.oid as u32;
    let t = if array {
        planner::element_type(u64::from(ptype))? as u32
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
    ii: *mut sift_abi::HostIndexOptInfo,
    clause: *mut sift_abi::PgNode,
    tests: &mut *mut sift_abi::PgList,
    params: &mut *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let ci = node_inspect(clause);
    match ci.tag {
        NT_VAR => {
            let (col, ty) = scan_include_col(ii, clause)?;
            if col >= 0 && ty == BOOLOID {
                *tests = add_test(*tests, col, SIFT_AT_EQ, 1, &[], -1)?;
                return Ok(true);
            }
        }
        NT_BOOLEXPR if ci.kind == NOT_EXPR => {
            let arg = list_nth(ci.child.cast(), 0);
            if node_inspect(arg).tag == NT_VAR {
                let (col, ty) = scan_include_col(ii, arg)?;
                if col >= 0 && ty == BOOLOID {
                    *tests = add_test(*tests, col, SIFT_AT_EQ, 0, &[], -1)?;
                    return Ok(true);
                }
            }
        }
        NT_NULLTEST => {
            if ci.row_test {
                return Ok(false);
            }
            let (col, _) = scan_include_col(ii, ci.child)?;
            if col >= 0 {
                let op = if ci.kind == IS_NULL as i64 {
                    SIFT_AT_ISNULL
                } else {
                    SIFT_AT_NOTNULL
                };
                *tests = add_test(*tests, col, op, 0, &[], -1)?;
                return Ok(true);
            }
        }
        NT_OPEXPR if list_len(ci.child.cast()) == 2 => {
            let l = list_nth(ci.child.cast(), 0);
            let r = list_nth(ci.child.cast(), 1);
            let opno = ci.oid as u32;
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
            let vi = node_inspect(val);
            if vi.tag == NT_CONST {
                let ctype = vi.oid as u32;
                if vi.is_null || !attr_type_compat(ty, ctype) {
                    return Ok(false);
                }
                let dv = planner::attr_value(u64::from(ctype), vi.value)?;
                *tests = add_test(*tests, col, code, dv, &[], -1)?;
                return Ok(true);
            }
            let p = attr_param_node(val, ty, false)?;
            if p.is_null() {
                return Ok(false);
            }
            let pidx = list_len(*params) as i32;
            *tests = add_test(*tests, col, code, 0, &[], pidx)?;
            *params = list_append(*params, copy_object(p)?)?;
            return Ok(true);
        }
        NT_SAOP if list_len(ci.child.cast()) == 2 => {
            let (col, ty) = scan_include_col(ii, list_nth(ci.child.cast(), 0))?;
            if col < 0 {
                return Ok(false);
            }
            let op = attr_saop_op(ci.use_or, cmp_op(ci.oid as u32, ty)?);
            if op < 0 {
                return Ok(false);
            }
            let rhs = list_nth(ci.child.cast(), 1);
            let ri = node_inspect(rhs);
            if ri.tag == NT_CONST {
                if ri.is_null {
                    return Ok(false);
                }
                let elem_ty = planner::element_type(ri.oid)? as u32;
                if !attr_type_compat(ty, elem_ty) {
                    return Ok(false);
                }
                let arr = planner::attr_set(ri.value)?;
                let m = arr.count as i32;
                let set_ptr = arr.values.cast::<i64>();
                let any_null = arr.has_null;
                if m < 0 {
                    return Ok(false);
                }
                if op == SIFT_AT_NOT_IN && any_null {
                    if !set_ptr.is_null() {
                        unsafe { pg_pfree(set_ptr) };
                    }
                    *tests = add_test(*tests, col, SIFT_AT_NOT_IN, 0, &[], -1)?;
                    return Ok(true);
                }
                if m == 0 {
                    return Ok(false);
                }
                let slice = unsafe { opt_slice(set_ptr, m as usize) };
                let res = add_test(*tests, col, op, 0, slice, -1);
                unsafe { pg_pfree(set_ptr) };
                *tests = res?;
                return Ok(true);
            }
            let p = attr_param_node(rhs, ty, true)?;
            if p.is_null() {
                return Ok(false);
            }
            let pidx = list_len(*params) as i32;
            *tests = add_test(*tests, col, op, 0, &[], pidx)?;
            *params = list_append(*params, copy_object(p)?)?;
            return Ok(true);
        }
        _ => {}
    }
    Ok(false)
}

pub(crate) fn scan_attr_tests(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ii: *mut sift_abi::HostIndexOptInfo,
    residual: *mut sift_abi::PgList,
) -> Result<(*mut sift_abi::PgList, *mut sift_abi::PgList, f64, bool), SiftError> {
    let idx = crate::planner_maintenance::plan::ast::idx_info(ii);
    if idx.columns <= idx.nkeys {
        return Ok((ptr::null_mut(), ptr::null_mut(), 1.0, false));
    }
    let mut tests = ptr::null_mut();
    let mut params = ptr::null_mut();
    let mut tested = ptr::null_mut();
    let nres = list_len(residual);
    for i in 0..nres {
        let rinfo = list_nth(residual, i);
        let clause = node_inspect(rinfo).child;
        let before = tests;
        let pbefore = list_len(params);
        let volatile = planner::volatile(clause)?;
        if volatile || !qual_test(ii, clause, &mut tests, &mut params)? {
            tests = before;
            params = list_truncate(params, pbefore)?;
        } else {
            tested = list_append(tested, rinfo)?;
        }
    }
    let relid = host::rel_info(rel).relid as u32;
    let sel = if !tested.is_null() {
        planner::selectivity(root, tested, u64::from(relid))?
    } else {
        1.0
    };
    let all = !tested.is_null() && list_len(tested) == nres;
    Ok((tests, params, sel, all))
}

fn add_semi(
    root: *mut sift_abi::HostPlannerInfo,
    relid: u32,
    ii: *mut sift_abi::HostIndexOptInfo,
    docs_side: *mut sift_abi::PgNode,
    key_side: *mut sift_abi::PgNode,
    opno: u32,
    semi: &mut *mut sift_abi::PgList,
    rels: &mut *mut sift_abi::PgBitmapset,
    sel: &mut f64,
) -> Result<bool, SiftError> {
    let (col, ty) = scan_include_col(ii, docs_side)?;
    if col < 0 || key_side.is_null() || cmp_op(opno, ty)? != SIFT_AT_EQ {
        return Ok(false);
    }
    let kv = node_inspect(key_side);
    if kv.tag != NT_VAR {
        return Ok(false);
    }
    let kvarno = kv.kind as u32;
    let kvarattno = kv.number;
    let kvartype = kv.oid as u32;
    if kv.level != 0
        || kvarno == relid
        || !attr_type_compat(ty, kvartype)
        || bms_is_member(kvarno as i32, *rels)?
    {
        return Ok(false);
    }
    let dim_info = host::range_info(root, u64::from(kvarno));
    if dim_info.rel.is_null()
        || dim_info.kind != i64::from(pg_layout().relopt_baserel)
        || dim_info.rtekind != i64::from(pg_layout().rte_relation)
        || dim_info.inherit
        || dim_info.relkind != i64::from(RELKIND_RELATION)
        || dim_info.restricts.is_null()
    {
        return Ok(false);
    }
    let max_set = dim_info.max_set;
    if !attr_semi_worthwhile(dim_info.tuples, dim_info.pages as u32, max_set, PG_BLCKSZ) {
        return Ok(false);
    }
    let mut quals = ptr::null_mut();
    let nri = list_len(dim_info.restricts);
    for i in 0..nri {
        let ri = list_nth(dim_info.restricts, i);
        let clause = node_inspect(ri).child;
        let bad = host::semi_bad(clause)?;
        if bad || !rinfo_pushable(ri)? {
            return Ok(false);
        }
        quals = list_append(quals, copy_object(clause)?)?;
    }
    *semi = list_append(*semi, make_oid_const(dim_info.oid as u32)?)?;
    *semi = list_append(*semi, make_int8_const(i64::from(col))?)?;
    *semi = list_append(*semi, make_int8_const(kvarattno)?)?;
    *semi = list_append(*semi, quals.cast())?;
    *rels = bms_add_member(*rels, kvarno as i32)?;
    *sel *= (dim_info.rows / dim_info.tuples).min(1.0);
    Ok(true)
}

fn semi_var_pair(
    a: *mut sift_abi::PgNode,
    b: *mut c_void,
    relid: u32,
    dim_relid: u32,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, bool)>, SiftError> {
    let a = strip_implicit(a)?;
    let b = strip_implicit(b.cast())?;
    let va = node_inspect(a);
    let vb = node_inspect(b);
    if va.tag != NT_VAR || vb.tag != NT_VAR || !va.child.is_null() || !vb.child.is_null() {
        return Ok(None);
    }
    let ano = va.kind as u32;
    let bno = vb.kind as u32;
    if ano == relid && (dim_relid == 0 || bno == dim_relid) && bno != relid {
        return Ok(Some((a, b, false)));
    }
    if bno == relid && (dim_relid == 0 || ano == dim_relid) && ano != relid {
        return Ok(Some((b, a, true)));
    }
    Ok(None)
}

fn semi_pair_safe(
    root: *mut sift_abi::HostPlannerInfo,
    relid: u32,
    dim_relid: u32,
) -> Result<bool, SiftError> {
    let join_info = root_info(root).joins;
    let n = list_len(join_info);
    for i in 0..n {
        let sj = host::join_info(list_nth(join_info, i));
        let dim_only = bms_is_singleton(sj.min_right)?
            && bms_singleton_member(sj.min_right)? as u32 == dim_relid;
        let ok = attr_semi_sj_safe(
            sj.kind as i32,
            bms_is_member(relid as i32, sj.min_left)?,
            bms_is_member(relid as i32, sj.left)?,
            bms_is_member(relid as i32, sj.min_right)?,
            bms_is_member(relid as i32, sj.right)?,
            bms_is_member(dim_relid as i32, sj.min_left)?,
            bms_is_member(dim_relid as i32, sj.left)?,
            bms_is_member(dim_relid as i32, sj.min_right)?,
            bms_is_member(dim_relid as i32, sj.right)?,
            dim_only,
        );
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn scan_semi_tests(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ii: *mut sift_abi::HostIndexOptInfo,
) -> Result<(*mut sift_abi::PgList, *mut sift_abi::PgBitmapset, f64), SiftError> {
    let ri = crate::planner_maintenance::plan::ast::root_info(root);
    if bms_is_singleton(ri.baserels)? {
        return Ok((ptr::null_mut(), ptr::null_mut(), 1.0));
    }
    let rel_info = host::rel_info(rel);
    let relid = rel_info.relid as u32;
    let mut semi = ptr::null_mut();
    let mut rels = ptr::null_mut();
    let mut sel = 1.0f64;
    let mut idx = -1i32;
    loop {
        idx = bms_next_member(rel_info.eclasses, idx)?;
        if idx < 0 {
            break;
        }
        let ec = list_nth(ri.classes, idx as usize);
        let eci = host::class_info(ec);
        if eci.has_const || eci.broken || list_len(eci.members) != 2 {
            continue;
        }
        let em1 = host::member_info(list_nth(eci.members, 0));
        let em2 = host::member_info(list_nth(eci.members, 1));
        if em1.child || em2.child {
            continue;
        }
        let Some((mine, other, _)) = semi_var_pair(em1.expr, em2.expr.cast(), relid, 0)? else {
            continue;
        };
        let ovar = node_inspect(other);
        let mvar = node_inspect(mine);
        if !semi_pair_safe(root, relid, ovar.kind as u32)? {
            continue;
        }
        let opfam = list_nth_oid(eci.families, 0);
        let opno = planner::family_member(
            u64::from(opfam),
            mvar.oid,
            ovar.oid,
            i64::from(BTEQUAL_STRAT),
        )? as u32;
        if opno != 0 {
            add_semi(
                root, relid, ii, mine, other, opno, &mut semi, &mut rels, &mut sel,
            )?;
        }
    }
    let nj = list_len(ri.joins);
    for i in 0..nj {
        let sj = host::join_info(list_nth(ri.joins, i));
        if sj.kind != i64::from(pg_layout().join_semi)
            || !bms_is_singleton(sj.min_right)?
            || !bms_is_member(relid as i32, sj.min_left)?
        {
            continue;
        }
        let dim_relid = bms_singleton_member(sj.min_right)? as u32;
        if !semi_pair_safe(root, relid, dim_relid)? {
            continue;
        }
        let nji = list_len(rel_info.joins);
        for j in 0..nji {
            let rinfo = list_nth(rel_info.joins, j);
            let rni = node_inspect(rinfo);
            if rni.detail.is_null() {
                continue;
            }
            let op = node_inspect(rni.child);
            if op.tag != NT_OPEXPR || list_len(op.child.cast()) != 2 {
                continue;
            }
            let Some((mine, other, swapped)) = semi_var_pair(
                list_nth(op.child.cast(), 0),
                list_nth(op.child.cast(), 1).cast(),
                relid,
                dim_relid,
            )?
            else {
                continue;
            };
            let opno = if swapped {
                planner::commutator(op.oid)? as u32
            } else {
                op.oid as u32
            };
            let mvar = node_inspect(mine);
            let ovar = node_inspect(other);
            let eq_opno = planner::family_member(
                u64::from(list_nth_oid(rni.detail.cast(), 0)),
                mvar.oid,
                ovar.oid,
                i64::from(BTEQUAL_STRAT),
            )? as u32;
            if opno != 0 && opno == eq_opno {
                add_semi(
                    root, relid, ii, mine, other, opno, &mut semi, &mut rels, &mut sel,
                )?;
            }
        }
    }
    Ok((semi, rels, sel))
}

/* ---- Bitmap filter pushdown (`bm25_plan_attr.c` lines 420-841) ---- */

pub(crate) fn filter_bitmap_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let g = planner_globals();
    if g.filter_pushdown == SIFT_PUSHDOWN_OFF || !g.enable_bitmapscan {
        return Ok(ptr::null_mut());
    }
    let rel_info = host::rel_info(rel);
    if !rel_info.lateral.is_null() {
        return Ok(ptr::null_mut());
    }
    let cat = crate::planner_maintenance::plan::ast::catalog_oids()?;
    let mut usable = ptr::null_mut();
    let ni = list_len(rel_info.indexes);
    for i in 0..ni {
        let ii = list_nth(rel_info.indexes, i);
        let info = crate::planner_maintenance::plan::ast::idx_info(ii.cast());
        if info.am as u32 != cat.am && info.bitmap {
            usable = list_append(usable, ii)?;
        }
    }
    if usable.is_null() {
        return Ok(ptr::null_mut());
    }
    let paths = host::index_paths(root, rel, usable)?;
    let mut best: *mut sift_abi::PgNode = ptr::null_mut();
    let mut best_cost = f64::INFINITY;
    let np = list_len(paths);
    for i in 0..np {
        let p = list_nth(paths, i);
        let pi = node_inspect(p);
        if pi.tag == NT_BITMAPHEAPPATH
            && pi.detail.is_null()
            && (best.is_null() || pi.startup < best_cost)
        {
            best = p;
            best_cost = pi.startup;
        }
    }
    Ok(best)
}

fn index_correlation(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ii: *mut sift_abi::HostIndexOptInfo,
) -> Result<f64, SiftError> {
    Ok(hook_dispatch::index_correlation(root, rel, ii)?)
}

fn qual_span(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ii: *mut sift_abi::HostIndexOptInfo,
    qual: *mut sift_abi::PgNode,
) -> Result<PushdownSpan, SiftError> {
    let qb = hook_dispatch::qual_range(ii, qual)?;
    if !qb.valid {
        return Ok(WHOLE_HEAP);
    }
    let strat = qb.strategy as i32;
    let valtype = qb.datatype as u32;
    let min_v = qb.min;
    let max_v = qb.max;
    let mut span = WHOLE_HEAP;
    if strat == BTEQUAL_STRAT || strat == BTGREATER_STRAT || strat == BTGREATEREQUAL_STRAT {
        span.lo = planner_costs::opclause_sel(
            root,
            rel.cast(),
            ii,
            u64::from(valtype),
            min_v,
            i64::from(BTLESS_STRAT),
        )?;
    }
    if strat == BTEQUAL_STRAT || strat == BTLESS_STRAT || strat == BTLESSEQUAL_STRAT {
        span.hi = 1.0
            - planner_costs::opclause_sel(
                root,
                rel.cast(),
                ii,
                u64::from(valtype),
                max_v,
                i64::from(BTGREATER_STRAT),
            )?;
    }
    Ok(span)
}

fn path_span(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    path: *mut sift_abi::PgNode,
) -> Result<PushdownSpan, SiftError> {
    let pi = node_inspect(path);
    match pi.tag {
        NT_BITMAPANDPATH => {
            let mut span = WHOLE_HEAP;
            let n = list_len(pi.child.cast());
            for i in 0..n {
                span = span_intersect(span, path_span(root, rel, list_nth(pi.child.cast(), i))?);
            }
            Ok(span)
        }
        NT_BITMAPORPATH => {
            let mut span = PushdownSpan { lo: 1.0, hi: 0.0 };
            let n = list_len(pi.child.cast());
            for i in 0..n {
                span = span_union(span, path_span(root, rel, list_nth(pi.child.cast(), i))?);
            }
            Ok(span)
        }
        NT_INDEXPATH => {
            let ii = pi.child;
            let idx = crate::planner_maintenance::plan::ast::idx_info(ii.cast());
            let key0 = if idx.columns > 0 {
                unsafe { *idx.keys.cast::<i32>() }
            } else {
                0
            };
            if idx.am as u32 != BTREE_AM_OID || key0 == 0 {
                return Ok(WHOLE_HEAP);
            }
            let rho = index_correlation(root, rel, ii.cast())?;
            let mut span = WHOLE_HEAP;
            let nic = list_len(pi.detail.cast());
            for i in 0..nic {
                let ic = crate::planner_maintenance::plan::ast::index_clause_info(list_nth(
                    pi.detail.cast(),
                    i,
                ));
                if ic.column == 0 {
                    let nq = list_len(ic.quals);
                    for j in 0..nq {
                        let clause = node_inspect(list_nth(ic.quals, j)).child;
                        span = span_intersect(span, qual_span(root, rel, ii.cast(), clause)?);
                    }
                }
            }
            Ok(span_correlate(span, rho))
        }
        _ => Ok(WHOLE_HEAP),
    }
}

fn saop_saving_calc(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    path: *mut sift_abi::PgNode,
) -> Result<f64, SiftError> {
    let pi = node_inspect(path);
    if pi.tag == NT_BITMAPANDPATH || pi.tag == NT_BITMAPORPATH {
        let mut sum = 0.0;
        let n = list_len(pi.child.cast());
        for i in 0..n {
            sum += saop_saving_calc(root, rel, list_nth(pi.child.cast(), i))?;
        }
        return Ok(sum);
    }
    if pi.tag != NT_INDEXPATH {
        return Ok(0.0);
    }
    let ii = pi.child;
    let idx = crate::planner_maintenance::plan::ast::idx_info(ii.cast());
    if idx.am as u32 != BTREE_AM_OID {
        return Ok(0.0);
    }
    let key0 = if idx.columns > 0 {
        unsafe { *idx.keys.cast::<i32>() }
    } else {
        0
    };
    let mut scans = 1.0f64;
    let mut range = 1.0f64;
    for i in 0..list_len(pi.detail.cast()) {
        let ic = index_clause_info(list_nth(pi.detail.cast(), i));
        for j in 0..list_len(ic.quals) {
            let clause = node_inspect(list_nth(ic.quals, j)).child;
            let ci = node_inspect(clause);
            if ci.tag == NT_SAOP {
                scans *= planner::array_length(root, list_nth(ci.child.cast(), 1))?;
                if ic.column == 0 && key0 != 0 {
                    let vals = qual_span(root, rel, ii.cast(), clause)?;
                    range = range.min((vals.hi - vals.lo).max(0.0));
                }
            }
        }
    }
    if scans <= 1.0 {
        return Ok(0.0);
    }
    let est = host::index_cost(root, path)?;
    let g = planner_globals();
    let descents = rs_saop_descents(idx.pages as f64, range, scans);
    let dcost = btree_descent_cost(idx.tuples, idx.height as i32, g.cpu_operator_cost);
    Ok(rs_saop_saving(
        pi.rows,
        est.total,
        est.pages,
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    bp: *mut sift_abi::PgNode,
) -> Result<FilterEst, SiftError> {
    let bm = hook_dispatch::bitmap_cost(root, rel, bp)?;
    let bitmapqual = bm.qual;
    let pages = bm.pages;
    let mut index_cost = bm.cost;
    let bitmap_sel = bm.selectivity;
    let tuples = bm.rows;
    let rel_tuples = bm.tuples as f64;
    let rel_pages = bm.rel_pages as f64;
    let maxentries = bm.entries as f64;
    index_cost -= saop_saving_calc(root, rel, bitmapqual)?;
    let corr = if node_inspect(bitmapqual).tag == NT_INDEXPATH {
        index_correlation(root, rel, node_inspect(bitmapqual).child.cast())?
    } else {
        0.0
    };
    let g = planner_globals();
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

pub(crate) fn filter_plan_deps(
    root: *mut sift_abi::HostPlannerInfo,
    bitmap: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let bi = node_inspect(bitmap);
    match bi.tag {
        NT_BITMAPINDEXSCAN => {
            host::depend_on(root, bi.oid)?;
        }
        NT_BITMAPAND | NT_BITMAPOR => {
            let n = list_len(bi.child.cast());
            for i in 0..n {
                filter_plan_deps(root, list_nth(bi.child.cast(), i))?;
            }
        }
        _ => {}
    }
    Ok(())
}
