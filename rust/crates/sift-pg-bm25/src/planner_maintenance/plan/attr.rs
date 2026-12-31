use super::{hook_dispatch, host, planner, planner_costs};
use crate::planner_maintenance::plan::ast::{
    BOOLOID, BTEQUAL_STRAT, BTGREATER_STRAT, BTGREATEREQUAL_STRAT, BTLESS_STRAT, BTLESSEQUAL_STRAT, BTREE_AM_OID,
    NT_BITMAPAND, NT_BITMAPANDPATH, NT_BITMAPHEAPPATH, NT_BITMAPINDEXSCAN, NT_BITMAPOR, NT_BITMAPORPATH, NT_BOOLEXPR,
    NT_CONST, NT_INDEXPATH, NT_NULLTEST, NT_OPEXPR, NT_PARAM, NT_SAOP, NT_VAR, PlanIndex, PlanList, PlanNode, PlanRel,
    PlanRoot, PlanSet, SIFT_AT_EQ, SIFT_AT_ISNULL, SIFT_AT_NE, SIFT_AT_NOT_IN, SIFT_AT_NOTNULL, SIFT_ATTR_MAXCOLS,
    SIFT_PUSHDOWN_OFF, bms_add_member, bms_is_member, bms_is_singleton, bms_singleton_member, copy_object, idx_info,
    index_clause_info, list_append, list_iter, list_len, list_oid_first, list_pair, list_ptr_at, list_truncate,
    make_int8_blob_const, make_int8_const, make_oid_const, node_inspect, opt_node_ptr, planner_globals, root_info,
    strip_implicit, strip_relabel,
};
use crate::planner_maintenance::plan_match::rinfo_pushable;
use core::ptr;
use sift_bm25::planner_math::{
    PushdownSpan, attr_commute_op, attr_op_from_btree_strat, btree_descent_cost, filter_estimate_finish,
    span_correlate, span_intersect, span_union,
};
use sift_bm25::planner_math::{saop_descents as rs_saop_descents, saop_saving_cost as rs_saop_saving};
use sift_bm25::planner_rules::{
    attr_is_int_type, attr_saop_op, attr_semi_sj_safe, attr_semi_worthwhile, attr_type_compat,
};
use sift_host::SiftError;
use sift_pg_base::abi::consts::RELKIND_RELATION;
use sift_pg_base::abi::engine::plan::IS_NULL;
use sift_pg_base::sys::pg_layout;
const PG_BLCKSZ: u32 = sift_abi::pg::BLCKSZ as u32;
use sift_abi::pg::NOT_EXPR;
const WHOLE_HEAP: PushdownSpan = PushdownSpan { lo: 0.0, hi: 1.0 };
pub(crate) fn scan_include_col(ii: PlanIndex<'_>, expr: Option<PlanNode<'_>>) -> Result<(i32, u32), SiftError> {
    let base = strip_relabel(opt_node_ptr(expr))?;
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
    let idx = idx_info(ii.as_ptr().cast());
    let relid = idx.relid as u32;
    if varno != relid {
        return Ok((-1, 0));
    }
    let nkey = idx.nkeys as usize;
    let keys = idx.keys();
    let end = keys.len().min(nkey + SIFT_ATTR_MAXCOLS);
    for (j, &k) in keys.get(nkey..end).unwrap_or_default().iter().enumerate() {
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
fn add_test<'a>(
    tests: PlanList<'a>,
    col: i32,
    op: i32,
    v: i64,
    set: &[i64],
    param_idx: i32,
) -> Result<PlanList<'a>, SiftError> {
    let mut tests = tests.as_ptr().cast();
    tests = list_append(tests, make_int8_const(i64::from(col))?)?;
    tests = list_append(tests, make_int8_const(i64::from(op))?)?;
    tests = list_append(tests, make_int8_const(v)?)?;
    tests = list_append(tests, make_int8_blob_const(set)?)?;
    tests = list_append(tests, make_int8_const(i64::from(param_idx))?)?;
    // SAFETY: `tests` is a live planner list.
    Ok(unsafe { PlanList::from_raw(tests.cast()) })
}
fn attr_param_node<'a>(n: Option<PlanNode<'a>>, coltype: u32, array: bool) -> Result<Option<PlanNode<'a>>, SiftError> {
    let base = strip_relabel(opt_node_ptr(n))?;
    let pi = node_inspect(base);
    if pi.tag != NT_PARAM {
        return Ok(None);
    }
    if pi.kind != i64::from(pg_layout().param_extern) && pi.kind != i64::from(pg_layout().param_exec) {
        return Ok(None);
    }
    let ptype = pi.oid as u32;
    let t = if array { planner::element_type(u64::from(ptype))? as u32 } else { ptype };
    // SAFETY: `base` is null or a live `Param` node.
    Ok(if attr_type_compat(coltype, t) { unsafe { PlanNode::from_raw(base.cast()) } } else { None })
}
fn qual_test<'a>(
    ii: PlanIndex<'a>,
    clause: PlanNode<'a>,
    tests: &mut PlanList<'a>,
    params: &mut PlanList<'a>,
) -> Result<bool, SiftError> {
    let ci = node_inspect(clause.as_ptr().cast());
    match ci.tag {
        NT_VAR => {
            let (col, ty) = scan_include_col(ii, Some(clause))?;
            if col >= 0 && ty == BOOLOID {
                *tests = add_test(*tests, col, SIFT_AT_EQ, 1, &[], -1)?;
                return Ok(true);
            }
        }
        NT_BOOLEXPR if ci.kind == NOT_EXPR => {
            let arg = list_ptr_at(ci.child.cast(), 0);
            if node_inspect(arg).tag == NT_VAR {
                // SAFETY: `arg` is a live `Var` node inside `BoolExpr`.
                let (col, ty) = scan_include_col(ii, unsafe { PlanNode::from_raw(arg.cast()) })?;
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
            // SAFETY: `ci.child` is null or a live expression inside `NullTest`.
            let (col, _) = scan_include_col(ii, unsafe { PlanNode::from_raw(ci.child.cast()) })?;
            if col >= 0 {
                let op = if ci.kind == IS_NULL as i64 { SIFT_AT_ISNULL } else { SIFT_AT_NOTNULL };
                *tests = add_test(*tests, col, op, 0, &[], -1)?;
                return Ok(true);
            }
        }
        NT_OPEXPR if list_len(ci.child.cast()) == 2 => {
            let (l, r) = list_pair(ci.child.cast());
            // SAFETY: `l` and `r` are live operand nodes of `OpExpr`.
            let (l_ref, r_ref) = unsafe { (PlanNode::from_raw(l.cast()), PlanNode::from_raw(r.cast())) };
            let opno = ci.oid as u32;
            let (col, ty, val, code) = {
                let (lc, lt) = scan_include_col(ii, l_ref)?;
                if lc >= 0 {
                    (lc, lt, r_ref, cmp_op(opno, lt)?)
                } else {
                    let (rc, rt) = scan_include_col(ii, r_ref)?;
                    if rc >= 0 {
                        (rc, rt, l_ref, attr_commute_op(cmp_op(opno, rt)?))
                    } else {
                        return Ok(false);
                    }
                }
            };
            if code < 0 {
                return Ok(false);
            }
            let vi = node_inspect(opt_node_ptr(val));
            if vi.tag == NT_CONST {
                let ctype = vi.oid as u32;
                if vi.is_null || !attr_type_compat(ty, ctype) {
                    return Ok(false);
                }
                let dv = planner::attr_value(u64::from(ctype), vi.value)?;
                *tests = add_test(*tests, col, code, dv, &[], -1)?;
                return Ok(true);
            }
            let Some(p) = attr_param_node(val, ty, false)? else {
                return Ok(false);
            };
            let pidx = params.len() as i32;
            *tests = add_test(*tests, col, code, 0, &[], pidx)?;
            let next_params = list_append(params.as_ptr().cast(), copy_object(p.as_ptr().cast())?)?;
            // SAFETY: `next_params` is a live planner list.
            *params = unsafe { PlanList::from_raw(next_params.cast()) };
            return Ok(true);
        }
        NT_SAOP if list_len(ci.child.cast()) == 2 => {
            let (lhs, rhs) = list_pair(ci.child.cast());
            // SAFETY: `lhs` and `rhs` are live operand nodes of `ScalarArrayOpExpr`.
            let (lhs_ref, rhs_ref) = unsafe { (PlanNode::from_raw(lhs.cast()), PlanNode::from_raw(rhs.cast())) };
            let (col, ty) = scan_include_col(ii, lhs_ref)?;
            if col < 0 {
                return Ok(false);
            }
            let op = attr_saop_op(ci.use_or, cmp_op(ci.oid as u32, ty)?);
            if op < 0 {
                return Ok(false);
            }
            let ri = node_inspect(rhs);
            if ri.tag == NT_CONST {
                if ri.is_null {
                    return Ok(false);
                }
                let elem_ty = planner::element_type(ri.oid)? as u32;
                if !attr_type_compat(ty, elem_ty) {
                    return Ok(false);
                }
                let Some(arr) = planner::attr_set(ri.value)? else {
                    return Ok(false);
                };
                if op == SIFT_AT_NOT_IN && arr.has_null {
                    *tests = add_test(*tests, col, SIFT_AT_NOT_IN, 0, &[], -1)?;
                    return Ok(true);
                }
                if arr.values.is_empty() {
                    return Ok(false);
                }
                *tests = add_test(*tests, col, op, 0, &arr.values, -1)?;
                return Ok(true);
            }
            let Some(p) = attr_param_node(rhs_ref, ty, true)? else {
                return Ok(false);
            };
            let pidx = params.len() as i32;
            *tests = add_test(*tests, col, op, 0, &[], pidx)?;
            let next_params = list_append(params.as_ptr().cast(), copy_object(p.as_ptr().cast())?)?;
            // SAFETY: `next_params` is a live planner list.
            *params = unsafe { PlanList::from_raw(next_params.cast()) };
            return Ok(true);
        }
        _ => {}
    }
    Ok(false)
}
pub(crate) fn scan_attr_tests<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
    ii: PlanIndex<'a>,
    residual: PlanList<'a>,
) -> Result<(PlanList<'a>, PlanList<'a>, f64, bool), SiftError> {
    let idx = idx_info(ii.as_ptr().cast());
    if idx.columns <= idx.nkeys {
        return Ok((PlanList::NIL, PlanList::NIL, 1.0, false));
    }
    let mut tests = PlanList::NIL;
    let mut params = PlanList::NIL;
    let mut tested = ptr::null_mut();
    let nres = residual.len();
    for rinfo in residual.iter().flatten() {
        let clause = node_inspect(rinfo.as_ptr().cast()).child;
        let before = tests;
        let pbefore = params.len();
        // SAFETY: `clause` is the live expression of `rinfo`.
        let clause_ref = unsafe { PlanNode::from_raw(clause.cast()) };
        let volatile = planner::volatile(clause_ref)?;
        let matched = if volatile {
            false
        } else if let Some(c) = clause_ref {
            qual_test(ii, c, &mut tests, &mut params)?
        } else {
            false
        };
        if !matched {
            tests = before;
            // SAFETY: `list_truncate` returns NIL or a live planner list.
            params = unsafe { PlanList::from_raw(list_truncate(params.as_ptr().cast(), pbefore)?.cast()) };
        } else {
            tested = list_append(tested, rinfo.as_ptr().cast())?;
        }
    }
    let relid = host::rel_info(rel.as_ptr().cast()).relid as u32;
    let sel = if !tested.is_null() {
        // SAFETY: `tested` is a live planner list.
        planner::selectivity(root, unsafe { PlanList::from_raw(tested.cast()) }, u64::from(relid))?
    } else {
        1.0
    };
    let all = !tested.is_null() && list_len(tested) == nres;
    Ok((tests, params, sel, all))
}
#[allow(clippy::too_many_arguments)]
fn add_semi<'a>(
    root: PlanRoot<'a>,
    relid: u32,
    ii: PlanIndex<'a>,
    docs_side: PlanNode<'a>,
    key_side: PlanNode<'a>,
    opno: u32,
    semi: &mut PlanList<'a>,
    rels: &mut PlanSet<'a>,
    sel: &mut f64,
) -> Result<bool, SiftError> {
    let (col, ty) = scan_include_col(ii, Some(docs_side))?;
    if col < 0 || cmp_op(opno, ty)? != SIFT_AT_EQ {
        return Ok(false);
    }
    let kv = node_inspect(key_side.as_ptr().cast());
    if kv.tag != NT_VAR {
        return Ok(false);
    }
    let (kvarno, kvarattno, kvartype) = (kv.kind as u32, kv.number, kv.oid as u32);
    if kv.level != 0
        || kvarno == relid
        || !attr_type_compat(ty, kvartype)
        || bms_is_member(kvarno as i32, rels.as_ptr().cast())?
    {
        return Ok(false);
    }
    let dim_info = host::range_info(root.as_ptr().cast(), u64::from(kvarno));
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
    for ri in list_iter(dim_info.restricts) {
        let clause = node_inspect(ri).child;
        let bad = host::semi_bad(clause)?;
        // SAFETY: each element of `dim_info.restricts` is a live `RestrictInfo`.
        let pushable = match unsafe { PlanNode::from_raw(ri.cast()) } {
            Some(r) => rinfo_pushable(r)?,
            None => false,
        };
        if bad || !pushable {
            return Ok(false);
        }
        quals = list_append(quals, copy_object(clause)?)?;
    }
    let mut semi_p = semi.as_ptr().cast();
    semi_p = list_append(semi_p, make_oid_const(dim_info.oid as u32)?)?;
    semi_p = list_append(semi_p, make_int8_const(i64::from(col))?)?;
    semi_p = list_append(semi_p, make_int8_const(kvarattno)?)?;
    semi_p = list_append(semi_p, quals.cast())?;
    let next_rels = bms_add_member(rels.as_ptr().cast(), kvarno as i32)?;
    // SAFETY: `semi_p` and `next_rels` are live planner objects.
    unsafe {
        *semi = PlanList::from_raw(semi_p.cast());
        *rels = PlanSet::from_raw(next_rels.cast());
    }
    *sel *= (dim_info.rows / dim_info.tuples).min(1.0);
    Ok(true)
}
fn semi_var_pair<'a>(
    a: Option<PlanNode<'a>>,
    b: Option<PlanNode<'a>>,
    relid: u32,
    dim_relid: u32,
) -> Result<Option<(PlanNode<'a>, PlanNode<'a>, bool)>, SiftError> {
    let a = strip_implicit(opt_node_ptr(a))?;
    let b = strip_implicit(opt_node_ptr(b))?;
    let va = node_inspect(a);
    let vb = node_inspect(b);
    if va.tag != NT_VAR || vb.tag != NT_VAR || !va.child.is_null() || !vb.child.is_null() {
        return Ok(None);
    }
    // SAFETY: `va.tag == NT_VAR` and `vb.tag == NT_VAR` guarantee non-null live `Var` nodes.
    let (Some(a_ref), Some(b_ref)) = (unsafe { PlanNode::from_raw(a.cast()) }, unsafe { PlanNode::from_raw(b.cast()) })
    else {
        return Ok(None);
    };
    let ano = va.kind as u32;
    let bno = vb.kind as u32;
    if ano == relid && (dim_relid == 0 || bno == dim_relid) && bno != relid {
        return Ok(Some((a_ref, b_ref, false)));
    }
    if bno == relid && (dim_relid == 0 || ano == dim_relid) && ano != relid {
        return Ok(Some((b_ref, a_ref, true)));
    }
    Ok(None)
}
fn semi_pair_safe(root: PlanRoot<'_>, relid: u32, dim_relid: u32) -> Result<bool, SiftError> {
    for join in list_iter(root_info(root.as_ptr().cast()).joins) {
        let sj = host::join_info(join);
        let dim_only = bms_is_singleton(sj.min_right)? && bms_singleton_member(sj.min_right)? as u32 == dim_relid;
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
pub(crate) fn scan_semi_tests<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
    ii: PlanIndex<'a>,
) -> Result<(PlanList<'a>, PlanSet<'a>, f64), SiftError> {
    let ri = root_info(root.as_ptr().cast());
    if bms_is_singleton(ri.baserels)? {
        return Ok((PlanList::NIL, PlanSet::EMPTY, 1.0));
    }
    let rel_info = host::rel_info(rel.as_ptr().cast());
    let relid = rel_info.relid as u32;
    let mut semi = PlanList::NIL;
    let mut rels = PlanSet::EMPTY;
    let mut sel = 1.0f64;
    for idx in unsafe { sift_pg_base::pg::ast::bms_iter(rel_info.eclasses.cast()) } {
        let ec = list_ptr_at(ri.classes, idx as usize);
        let eci = host::class_info(ec);
        if eci.has_const || eci.broken || list_len(eci.members) != 2 {
            continue;
        }
        let (m1, m2) = list_pair(eci.members);
        let em1 = host::member_info(m1);
        let em2 = host::member_info(m2);
        if em1.child || em2.child {
            continue;
        }
        // SAFETY: `em1.expr` and `em2.expr` are live member expressions.
        let (e1, e2) = unsafe { (PlanNode::from_raw(em1.expr.cast()), PlanNode::from_raw(em2.expr.cast())) };
        let Some((mine, other, _)) = semi_var_pair(e1, e2, relid, 0)? else {
            continue;
        };
        let ovar = node_inspect(other.as_ptr().cast());
        let mvar = node_inspect(mine.as_ptr().cast());
        if !semi_pair_safe(root, relid, ovar.kind as u32)? {
            continue;
        }
        let opfam = list_oid_first(eci.families);
        let opno = planner::family_member(u64::from(opfam), mvar.oid, ovar.oid, i64::from(BTEQUAL_STRAT))? as u32;
        if opno != 0 {
            add_semi(root, relid, ii, mine, other, opno, &mut semi, &mut rels, &mut sel)?;
        }
    }
    for join in list_iter(ri.joins) {
        let sj = host::join_info(join);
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
        for rinfo in list_iter(rel_info.joins) {
            let rni = node_inspect(rinfo);
            if rni.detail.is_null() {
                continue;
            }
            let op = node_inspect(rni.child);
            if op.tag != NT_OPEXPR || list_len(op.child.cast()) != 2 {
                continue;
            }
            let (op0, op1) = list_pair(op.child.cast());
            // SAFETY: `op0` and `op1` are live operand nodes of `OpExpr`.
            let (o0, o1) = unsafe { (PlanNode::from_raw(op0.cast()), PlanNode::from_raw(op1.cast())) };
            let Some((mine, other, swapped)) = semi_var_pair(o0, o1, relid, dim_relid)? else {
                continue;
            };
            let opno = if swapped { planner::commutator(op.oid)? as u32 } else { op.oid as u32 };
            let mvar = node_inspect(mine.as_ptr().cast());
            let ovar = node_inspect(other.as_ptr().cast());
            let eq_opno = planner::family_member(
                u64::from(list_oid_first(rni.detail.cast())),
                mvar.oid,
                ovar.oid,
                i64::from(BTEQUAL_STRAT),
            )? as u32;
            if opno != 0 && opno == eq_opno {
                add_semi(root, relid, ii, mine, other, opno, &mut semi, &mut rels, &mut sel)?;
            }
        }
    }
    Ok((semi, rels, sel))
}
/* ---- Bitmap filter pushdown (`bm25_plan_attr.c` lines 420-841) ---- */
pub(crate) fn filter_bitmap_path<'a>(root: PlanRoot<'a>, rel: PlanRel<'a>) -> Result<Option<PlanNode<'a>>, SiftError> {
    let g = planner_globals();
    if g.filter_pushdown == SIFT_PUSHDOWN_OFF || !g.enable_bitmapscan {
        return Ok(None);
    }
    let rel_info = host::rel_info(rel.as_ptr().cast());
    if !rel_info.lateral.is_null() {
        return Ok(None);
    }
    let cat = crate::planner_maintenance::plan::ast::catalog_oids()?;
    let mut usable = ptr::null_mut();
    for ii in list_iter(rel_info.indexes) {
        let info = idx_info(ii.cast());
        if info.am as u32 != cat.am && info.bitmap {
            usable = list_append(usable, ii)?;
        }
    }
    if usable.is_null() {
        return Ok(None);
    }
    let paths = host::index_paths(root.as_ptr().cast(), rel.as_ptr().cast(), usable)?;
    let mut best: Option<PlanNode<'a>> = None;
    let mut best_cost = f64::INFINITY;
    for p in list_iter(paths) {
        let pi = node_inspect(p);
        if pi.tag == NT_BITMAPHEAPPATH && pi.detail.is_null() && (best.is_none() || pi.startup < best_cost) {
            // SAFETY: each entry of `paths` is a live `Path` node.
            best = unsafe { PlanNode::from_raw(p.cast()) };
            best_cost = pi.startup;
        }
    }
    Ok(best)
}
fn index_correlation(root: PlanRoot<'_>, rel: PlanRel<'_>, ii: PlanIndex<'_>) -> Result<f64, SiftError> {
    Ok(hook_dispatch::index_correlation(root, rel, ii)?)
}
fn qual_span(
    root: PlanRoot<'_>,
    rel: PlanRel<'_>,
    ii: PlanIndex<'_>,
    qual: PlanNode<'_>,
) -> Result<PushdownSpan, SiftError> {
    let qb = hook_dispatch::qual_range(ii, qual)?;
    if !qb.valid {
        return Ok(WHOLE_HEAP);
    }
    let (strat, valtype, min_v) = (qb.strategy as i32, qb.datatype as u32, qb.min);
    let (max_v, mut span) = (qb.max, WHOLE_HEAP);
    if strat == BTEQUAL_STRAT || strat == BTGREATER_STRAT || strat == BTGREATEREQUAL_STRAT {
        span.lo = planner_costs::opclause_sel(root, rel, ii, u64::from(valtype), min_v, i64::from(BTLESS_STRAT))?;
    }
    if strat == BTEQUAL_STRAT || strat == BTLESS_STRAT || strat == BTLESSEQUAL_STRAT {
        span.hi =
            1.0 - planner_costs::opclause_sel(root, rel, ii, u64::from(valtype), max_v, i64::from(BTGREATER_STRAT))?;
    }
    Ok(span)
}
fn path_span(root: PlanRoot<'_>, rel: PlanRel<'_>, path: PlanNode<'_>) -> Result<PushdownSpan, SiftError> {
    let pi = node_inspect(path.as_ptr().cast());
    match pi.tag {
        NT_BITMAPANDPATH => {
            let mut span = WHOLE_HEAP;
            for child in list_iter(pi.child.cast()) {
                // SAFETY: each child of `BitmapAndPath` is a live `Path`.
                if let Some(c) = unsafe { PlanNode::from_raw(child.cast()) } {
                    span = span_intersect(span, path_span(root, rel, c)?);
                }
            }
            Ok(span)
        }
        NT_BITMAPORPATH => {
            let mut span = PushdownSpan { lo: 1.0, hi: 0.0 };
            for child in list_iter(pi.child.cast()) {
                // SAFETY: each child of `BitmapOrPath` is a live `Path`.
                if let Some(c) = unsafe { PlanNode::from_raw(child.cast()) } {
                    span = span_union(span, path_span(root, rel, c)?);
                }
            }
            Ok(span)
        }
        NT_INDEXPATH => {
            // SAFETY: `IndexPath.indexinfo` is a live `IndexOptInfo`.
            let Some(ii_ref) = (unsafe { PlanIndex::from_raw(pi.child.cast()) }) else {
                return Ok(WHOLE_HEAP);
            };
            let idx = idx_info(ii_ref.as_ptr().cast());
            let key0 = idx.key0();
            if idx.am as u32 != BTREE_AM_OID || key0 == 0 {
                return Ok(WHOLE_HEAP);
            }
            let rho = index_correlation(root, rel, ii_ref)?;
            let mut span = WHOLE_HEAP;
            for item in list_iter(pi.detail.cast()) {
                let ic = index_clause_info(item);
                if ic.column == 0 {
                    for q in list_iter(ic.quals) {
                        // SAFETY: `child` of `RestrictInfo` is a live clause node.
                        if let Some(clause) = unsafe { PlanNode::from_raw(node_inspect(q).child.cast()) } {
                            span = span_intersect(span, qual_span(root, rel, ii_ref, clause)?);
                        }
                    }
                }
            }
            Ok(span_correlate(span, rho))
        }
        _ => Ok(WHOLE_HEAP),
    }
}
fn saop_saving_calc(root: PlanRoot<'_>, rel: PlanRel<'_>, path: PlanNode<'_>) -> Result<f64, SiftError> {
    let pi = node_inspect(path.as_ptr().cast());
    if pi.tag == NT_BITMAPANDPATH || pi.tag == NT_BITMAPORPATH {
        let mut sum = 0.0;
        for child in list_iter(pi.child.cast()) {
            // SAFETY: each child is a live `Path`.
            if let Some(c) = unsafe { PlanNode::from_raw(child.cast()) } {
                sum += saop_saving_calc(root, rel, c)?;
            }
        }
        return Ok(sum);
    }
    if pi.tag != NT_INDEXPATH {
        return Ok(0.0);
    }
    // SAFETY: `IndexPath.indexinfo` is a live `IndexOptInfo`.
    let Some(ii_ref) = (unsafe { PlanIndex::from_raw(pi.child.cast()) }) else {
        return Ok(0.0);
    };
    let idx = idx_info(ii_ref.as_ptr().cast());
    if idx.am as u32 != BTREE_AM_OID {
        return Ok(0.0);
    }
    let key0 = idx.key0();
    let mut scans = 1.0f64;
    let mut range = 1.0f64;
    for item in list_iter(pi.detail.cast()) {
        let ic = index_clause_info(item);
        for q in list_iter(ic.quals) {
            let clause = node_inspect(q).child;
            let ci = node_inspect(clause);
            if ci.tag == NT_SAOP {
                // SAFETY: second argument of `ScalarArrayOpExpr` is its array expression.
                scans *=
                    planner::array_length(root, unsafe { PlanNode::from_raw(list_ptr_at(ci.child.cast(), 1).cast()) })?;
                // SAFETY: `clause` is a live `ScalarArrayOpExpr`.
                if ic.column == 0
                    && key0 != 0
                    && let Some(c_ref) = unsafe { PlanNode::from_raw(clause.cast()) }
                {
                    let vals = qual_span(root, rel, ii_ref, c_ref)?;
                    range = range.min((vals.hi - vals.lo).max(0.0));
                }
            }
        }
    }
    if scans <= 1.0 {
        return Ok(0.0);
    }
    let est = host::index_cost(root.as_ptr().cast(), path.as_ptr().cast())?;
    let g = planner_globals();
    let descents = rs_saop_descents(idx.pages as f64, range, scans);
    let dcost = btree_descent_cost(idx.tuples, idx.height as i32, g.cpu_operator_cost);
    Ok(rs_saop_saving(pi.rows, est.total, est.pages, descents, dcost, g.random_page_cost, g.seq_page_cost))
}
#[derive(Copy, Clone, Default)]
pub(crate) struct FilterEst {
    pub cost: f64,
    pub sel: f64,
    pub start: f64,
    pub span: f64,
}
pub(crate) fn filter_estimate(root: PlanRoot<'_>, rel: PlanRel<'_>, bp: PlanNode<'_>) -> Result<FilterEst, SiftError> {
    let bm = hook_dispatch::bitmap_cost(root, rel, bp)?;
    let (pages, mut index_cost) = (bm.pages, bm.cost);
    let (bitmap_sel, tuples) = (bm.selectivity, bm.rows);
    let (rel_tuples, rel_pages) = (bm.tuples as f64, bm.rel_pages as f64);
    let maxentries = bm.entries as f64;
    let (corr, span) = if let Some(bq) = bm.qual {
        index_cost -= saop_saving_calc(root, rel, bq)?;
        let bqi = node_inspect(bq.as_ptr().cast());
        let corr = if bqi.tag == NT_INDEXPATH
            && let Some(ii) = unsafe { PlanIndex::from_raw(bqi.child.cast()) }
        {
            index_correlation(root, rel, ii)?
        } else {
            0.0
        };
        (corr, path_span(root, rel, bq)?)
    } else {
        (0.0, WHOLE_HEAP)
    };
    let g = planner_globals();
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
    Ok(FilterEst { cost, sel, start, span: sp })
}
pub(crate) fn filter_plan_deps(root: PlanRoot<'_>, bitmap: Option<PlanNode<'_>>) -> Result<(), SiftError> {
    let Some(bitmap) = bitmap else {
        return Ok(());
    };
    let bi = node_inspect(bitmap.as_ptr().cast());
    match bi.tag {
        NT_BITMAPINDEXSCAN => {
            host::depend_on(root.as_ptr().cast(), bi.oid)?;
        }
        NT_BITMAPAND | NT_BITMAPOR => {
            for child in list_iter(bi.child.cast()) {
                // SAFETY: each child of `BitmapAnd`/`BitmapOr` is a live plan node.
                filter_plan_deps(root, unsafe { PlanNode::from_raw(child.cast()) })?;
            }
        }
        _ => {}
    }
    Ok(())
}
