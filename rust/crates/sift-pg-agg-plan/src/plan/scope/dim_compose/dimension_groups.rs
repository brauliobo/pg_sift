use super::*;
use crate::guard;
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::pg::{NodeOpt, PlanRootOpt, p2u};
use crate::plan::host::client::read;
use crate::plan::pb::cost;
use crate::plan::pb::sys_ref;
use crate::plan::pb::typed;
use crate::plan::scope::columns::DocumentLeaf;
use crate::plan::scope::matching::{Query, range_entry_at};
use crate::plan::scope::periods::walk_union_all_rtrefs;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::GroupExtra;
use crate::plan::scope::pg_leaf::PG_LOCK_ACCESS_SHARE;
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::OpenRel;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::exprs;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::{CoerceViaIO, FuncExpr, Node};
/* ---- plan_ext (`agg_plan_scope_plan_ext.c`) ---- */
/// The leaf that holds what `arg` reads of a document, also when the cast of `arg` is one that the leaf answers as
/// another type.
pub fn json_measure<'p>(plan: &ScopePlan<'p>, arg: PgRef<'_, Node>) -> Result<Option<DocumentLeaf<'p>>, SiftError> {
    let leaf_of = |expr: PgRef<'_, Node>| plan.document_leaf(crate::pg::opt_abi(Some(expr)), true);
    if let Some(leaf) = leaf_of(arg)? {
        return Ok(Some(leaf));
    }
    let Some(bare) = exprs::unrelabeled(arg) else {
        return Ok(None);
    };
    let retried = if let Some(cast) = bare.cast::<CoerceViaIO>() {
        let Some((typid, _)) = measure_json_retry_cast(true, cast.resulttype(), 0) else {
            return Ok(None);
        };
        let copy: *mut CoerceViaIO = exprs::copy(bare)?.as_ptr().cast();
        // SAFETY: only this function has the copy, which has the type of `cast`.
        unsafe { (*copy).resulttype = typid };
        Some((copy.cast::<Node>(), cast.resulttype()))
    } else if let Some(call) = bare.cast::<FuncExpr>().filter(|call| call.args().len() == 1) {
        let Some((typid, function)) = measure_json_retry_cast(false, 0, call.funcid()) else {
            return Ok(None);
        };
        let copy: *mut FuncExpr = exprs::copy(bare)?.as_ptr().cast();
        // SAFETY: only this function has the copy, which has the type of `call`.
        unsafe { ((*copy).funcresulttype, (*copy).funcid) = (typid, function) };
        Some((copy.cast(), call.funcresulttype()))
    } else {
        None
    };
    let Some((copy, typid)) = retried else {
        return Ok(None);
    };
    Ok(plan
        .document_leaf(crate::pg::opt_abi(crate::pg::planner_node::<Node>(&copy.cast())), true)?
        .map(|leaf| DocumentLeaf { typid, ..leaf }))
}
pub fn strip_nullingrels(expr: Option<PgRef<'_, Node>>) -> Result<Option<PgRef<'_, Node>>, SiftError> {
    expr.map(|expr| cat::Rewrite::StripNullingRels.apply(expr)).transpose()
}
pub fn null_expr(relid: u32, e: NodeOpt<'_>) -> Result<PgRef<'_, sift_pg_sys::Node>, SiftError> {
    let expr = unsafe { sift_pg_base::pg::planner::live(e.as_ptr())? };
    let out = cat::Rewrite::NullRelation(relid).apply(expr)?;
    nodes::fix_ops(p2u(out.as_ptr()))?;
    Ok(out)
}
pub fn expr_hashable_det(g: crate::pg::NodeOpt<'_>) -> Result<bool, SiftError> {
    let g = g.as_ptr();
    let (bt, bare) = strip_relabel((g) as usize as u64)?;
    let (ty, _, coll) = expr_type_mod_coll((g) as usize as u64)?;
    if nodes::collation_deterministic(u64::from(coll))? == 0 {
        return Ok(false);
    }
    if bt == 1 && nodes::collation_deterministic(scope_pg::variable(bare, 1)?[2])? == 0 {
        return Ok(false);
    }
    let tc = tail::type_operators(u64::from(ty), 0x11)?;
    let eq_opr = tc.1 as u32;
    let hash_proc = (tc.1 >> 32) as u32;
    Ok(eq_opr != 0 && hash_proc != 0)
}
pub fn expr_only_rel(root: NodeOpt<'_>, n: u64, relid: u32) -> Result<bool, SiftError> {
    let vnos = nodes::base_expression_relids(crate::plan::pb::typed(root), n)?;
    let ok = bms_count(vnos)? == 1 && bms_is_member(relid as i32, vnos)?;
    bms_free(vnos)?;
    Ok(ok)
}
pub fn collect_rel_atts_bad(n: u64, relid: u32, grp_atts: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if tag(n)? == 1 {
        let v0 = scope_pg::variable(n, 0)?;
        let att = v0[1] as i16 as i32;
        return Ok(v0[0] as u32 == relid && (v0[2] != 0 || att <= 0 || !bms_is_member(att, grp_atts)?));
    }
    let kids = cat::walk_expr_children(n)?;
    for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
        if collect_rel_atts_bad(item, relid, grp_atts)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn dim_out_walk(
    root: NodeOpt<'_>,
    relid: u32,
    grp_exprs: u64,
    grp_atts: u64,
    pk_in_group: bool,
    seen: &mut bool,
    n: u64,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    let np = crate::pg::node_ptr(n);
    if t == 21 {
        let ar = nodes::aggref_args_fields(unsafe { PgRef::from_raw(np) })?;
        if bms_is_member(relid as i32, nodes::varnos(None, ar.0)?)? {
            return Ok(true);
        }
        if (ar.3 & 3) != 0 {
            let kids = cat::walk_expr_children(n)?;
            for ch in crate::plan::scope::pg_leaf::list_ptrs(kids) {
                if ch != ar.1 && bms_is_member(relid as i32, nodes::varnos(None, ch)?)? {
                    return Ok(true);
                }
            }
        }
        if ar.1 != 0
            && bms_is_member(relid as i32, nodes::varnos(None, ar.1)?)?
            && (!expr_only_rel(root, ar.1, relid)? || nodes::node_quiet(ar.1)? == 0)
        {
            return Ok(true);
        }
        return Ok(false);
    }
    if expr_only_rel(root, n, relid)? && t != 28 && t != 29 && t != 49 {
        if !expr_quiet_or_lookup_subplan(typed(root), planner_node(&np))?
            || nodes::collation_deterministic(u64::from(expr_type_mod_coll(n)?.2))? == 0
        {
            return Ok(true);
        }
        *seen = true;
        if list_member(grp_exprs, n)? || pk_in_group {
            return Ok(false);
        }
        return collect_rel_atts_bad(n, relid, grp_atts);
    }
    if t == 1 && scope_pg::variable(n, 0)?[0] as u32 == relid {
        return Ok(true);
    }
    let kids = cat::walk_expr_children(n)?;
    for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
        if dim_out_walk(root, relid, grp_exprs, grp_atts, pk_in_group, seen, item)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn check_dim_output_usage(
    root: NodeOpt<'_>,
    relid: u32,
    out: NodeOpt<'_>,
    extra: GroupExtra<'_>,
    pk_att: i16,
    used_out: &mut bool,
) -> Result<bool, SiftError> {
    *used_out = false;
    let r6 = scope_pg::planner_query(typed(root));
    let gc = (r6.2.as_ptr().cast::<sift_abi::PgNode>()) as usize as u64;
    let mut grp_exprs = 0u64;
    let mut grp_atts = 0u64;
    let mut pk_in_group = false;
    for item in crate::plan::scope::pg_leaf::list_ptrs(gc) {
        let g = p2u(cat::sort_expression(item, r6.0)?.as_ptr());
        let vnos = nodes::base_expression_relids(crate::plan::pb::typed(root), g)?;
        let is_mem = bms_is_member(relid as i32, vnos)?;
        let cnt = bms_count(vnos)?;
        bms_free(vnos)?;
        if !is_mem {
            continue;
        }
        let gp = crate::pg::node_ptr(g);
        if cnt != 1
            || !expr_quiet_or_lookup_subplan(typed(root), planner_node(&gp))?
            || !expr_hashable_det(crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::Node>(&gp)))?
        {
            return Ok(false);
        }
        grp_exprs = lappend(grp_exprs, g)?;
        let (bt, bare) = strip_relabel(g)?;
        if bt == 1 {
            let v0 = scope_pg::variable(bare, 0)?;
            if v0[2] == 0 {
                let att = v0[1] as i16;
                if att == pk_att {
                    pk_in_group = true;
                }
                if att > 0 {
                    grp_atts = bms_add(grp_atts, i32::from(att))?;
                }
            }
        }
    }
    let mut seen = false;
    let out_exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(typed(out)).0)?;
    if dim_out_walk(root, relid, grp_exprs, grp_atts, pk_in_group, &mut seen, out_exprs)? {
        return Ok(false);
    }
    let hv = if extra.is_some() { nodes::grouppathextradata_havingqual(extra)? } else { 0 };
    if hv != 0 && dim_out_walk(root, relid, grp_exprs, grp_atts, pk_in_group, &mut seen, hv)? {
        return Ok(false);
    }
    for item in crate::plan::scope::pg_leaf::list_ptrs(grp_exprs) {
        if dim_out_walk(root, relid, grp_exprs, grp_atts, pk_in_group, &mut seen, item)? {
            return Ok(false);
        }
    }
    if !seen && grp_exprs == 0 {
        return Ok(true);
    }
    *used_out = true;
    Ok(grp_exprs != 0)
}
fn union_input_ok(q: Query<'_>) -> Result<bool, SiftError> {
    let raw = q.as_ptr().cast();
    Ok(q.command_type() == sys::CmdType::CMD_SELECT
        && q.row_marks().is_empty()
        && !q.has_modifying_cte()
        && nodes::query_reads_rls(crate::pg::planner_node(&raw))? == 0
        && nodes::volatile(raw)? == 0
        && nodes::vars_at_level(crate::pg::planner_node(&raw))? == 0)
}

fn union_all_branches(q: Query<'_>) -> Result<bool, SiftError> {
    walk_union_all_rtrefs(q.set_operations(), &mut |rti| {
        let Some(rte) = range_entry_at(q, rti) else { return Ok(false) };
        if rte.rtekind() != sys::RTEKind::RTE_SUBQUERY || rte.security_barrier() || !rte.security_quals().is_empty() {
            return Ok(false);
        }
        let Some(sub) = rte.subquery() else { return Ok(false) };
        if !union_input_ok(sub)? {
            return Ok(false);
        }
        if sub.set_operations().is_some() {
            union_all_branches(sub)
        } else {
            Ok(nodes::query_raises(opt_abi(Some(sub)))? == 0)
        }
    })
}

fn union_all_query_ok(q: Query<'_>) -> Result<bool, SiftError> {
    Ok(q.set_operations().is_some()
        && !q.has_aggs()
        && !q.has_window_funcs()
        && !q.has_target_srfs()
        && !q.has_row_security()
        && q.sort_clause().is_empty()
        && q.limit_count().is_none()
        && q.limit_offset().is_none()
        && q.distinct_clause().is_empty()
        && union_input_ok(q)?
        && union_all_branches(q)?)
}
pub fn dim_rel_source_ok(
    root: PlanRootOpt<'_>,
    drel: NodeOpt<'_>,
    is_union_all_out: &mut bool,
) -> Result<bool, SiftError> {
    *is_union_all_out = false;
    let dr_id = scope_pg::relation_base(typed(drel)).0 as u32;
    let rte = sys_ref(root).and_then(|root| root.rte(dr_id));
    if plain_table(rte) {
        return Ok(true);
    }
    let rte = opt_abi(rte).as_ptr();
    let r0 = scope_pg::range_entry(planner_node(&rte.cast()));
    let r2 = scope_pg::range_details(planner_node(&rte.cast()));
    if (r0.0 & 0xF) == 2 && r0.1 != 0 && (r0.0 & (256 | 32)) == 0 {
        let query = unsafe { sift_pg_base::pg::planner::live(crate::pg::node_ptr(r0.1))? };
        if !union_all_query_ok(query)? {
            return Ok(false);
        }
        let subroot = crate::pg::node_ptr(scope_pg::relation_size(typed(drel))[3]);
        if !subroot.is_null() {
            let subp = scope_pg::planner_query(planner_node(&subroot)).0.as_ptr().cast::<sift_abi::PgNode>();
            if nodes::planned_query_may_raise(crate::pg::planner_node(&subroot))? != 0 || nodes::volatile(subp)? != 0 {
                return Ok(false);
            }
        } else if (r2.0 & 1) != 0 {
            let r8 = scope_pg::planner_limits(crate::plan::pb::sys_ref(root));
            let arr_sz = (r8.0 >> 33) as u32;
            let apps = r8.3;
            for item in crate::plan::scope::pg_leaf::list_ptrs(apps) {
                let app =
                    nodes::appendrelinfo_parent_relid_fields(unsafe { PgRef::from_raw(crate::pg::node_ptr(item)) })?;
                if app.0 as u32 != dr_id {
                    continue;
                }
                let child = if (app.1 as u32) < arr_sz {
                    opt_abi(sys_ref(root).and_then(|root| root.rel(app.1 as u32))).as_ptr()
                } else {
                    core::ptr::null_mut()
                };
                if child.is_null() {
                    continue;
                }
                let cbr = crate::pg::node_ptr(scope_pg::relation_base(planner_node(&child)).1);
                let cex =
                    crate::pg::node_ptr(nodes::pathtarget_exprs(scope_pg::relation_paths(planner_node(&child)).0)?);
                let csr = crate::pg::node_ptr(scope_pg::relation_size(planner_node(&child))[3]);
                if nodes::rel_security_ok(
                    crate::pg::planner_node(&root.as_ptr().cast()),
                    crate::pg::planner_node(&child),
                )? == 0
                    || nodes::planned_rinfos_may_raise(opt_abi(root), crate::pg::planner_list(&cbr))? != 0
                    || nodes::volatile(cbr)? != 0
                    || nodes::subplans(cbr)? != 0
                    || nodes::volatile(cex)? != 0
                    || nodes::subplans(cex)? != 0
                    || nodes::planned_dim_may_raise(
                        crate::pg::planner_node(&root.as_ptr().cast()),
                        (cex) as usize as u64,
                    )? != 0
                {
                    return Ok(false);
                }
                if !csr.is_null() {
                    let csrp = scope_pg::planner_query(planner_node(&csr)).0.as_ptr().cast::<sift_abi::PgNode>();
                    if nodes::planned_query_may_raise(crate::pg::planner_node(&csr))? != 0
                        || nodes::query_reads_rls(crate::pg::planner_node(&csrp))? != 0
                        || nodes::volatile(csrp)? != 0
                    {
                        return Ok(false);
                    }
                }
            }
        } else {
            return Ok(false);
        }
        *is_union_all_out = true;
        return Ok(true);
    }
    if (r0.0 & 0xF) == 3 && (r0.0 & 64) == 0 && r0.2 == 0 {
        // SAFETY: the planner state and its range table entry are live.
        let body = unsafe { cost::cte_root_rs(PgRef::from_raw(root.as_ptr().cast()), PgRef::from_raw(rte.cast())) };
        let rname = unsafe { guard::cstr_or_empty(u2p::<c_char>(r2.2)) };
        let ctes = scope_pg::query_clauses(scope_pg::planner_query(crate::plan::pb::sys_ref(root)).0).1.as_ptr() as u64;
        let mut cte_q = core::ptr::null_mut::<PgNode>();
        let mut cte_rec = false;
        for item in crate::plan::scope::pg_leaf::list_ptrs(ctes) {
            let ci = nodes::commontableexpr_ctename_fields(item)?;
            let cname = unsafe { guard::cstr_or_empty(u2p::<c_char>(ci.0)) };
            if cname == rname {
                cte_q = crate::pg::node_ptr(ci.2).cast();
                cte_rec = ci.1 != 0;
            }
        }
        let Some(cte_q) = (unsafe { PgRef::<sys::Query>::from_raw(cte_q.cast()) }) else { return Ok(false) };
        if cte_rec
            || body.is_none()
            || !union_all_query_ok(cte_q)?
            || nodes::planned_query_may_raise(crate::pg::planner_node(&body.as_ptr().cast()))? != 0
            || nodes::volatile(read::planner_parse(crate::plan::pb::sys_ref(body)).cast())? != 0
        {
            return Ok(false);
        }
        *is_union_all_out = true;
        return Ok(true);
    }
    Ok(false)
}
fn has_enforced_fk(
    root: PgRef<'_, sys::PlannerInfo>,
    fact: u32,
    fk_att: i16,
    dim: u32,
    pk_att: i16,
) -> Result<bool, SiftError> {
    let (Some(f), Some(d)) = (root.rte(fact), root.rte(dim)) else { return Ok(false) };
    let (f_oid, d_oid) = (f.relid(), d.relid());
    let f_rel = OpenRel::<sift_abi::HostRel>::open(f_oid, PG_LOCK_ACCESS_SHARE)?.locked_to_commit();
    let f_rel = f_rel.as_ptr().cast::<PgNode>();
    let fks = tail::foreign_keys(unsafe { PgRef::from_raw(f_rel) })?;
    let mut found = false;
    for item in crate::plan::scope::pg_leaf::list_ptrs(fks) {
        let fk = crate::pg::node_ptr(item).cast::<sift_pg_sys::ForeignKeyCacheInfo>();
        let oid = unsafe {
            if sift_pg_sys::pg_fkey_relation(fk) != f_oid
                || sift_pg_sys::pg_fkey_target(fk) != d_oid
                || sift_pg_sys::pg_fkey_count(fk) != 1
                || sift_pg_sys::pg_fkey_column(fk) != fk_att
                || sift_pg_sys::pg_fkey_target_column(fk) != pk_att
            {
                continue;
            }
            sift_pg_sys::pg_fkey_oid(fk)
        };
        if tail::foreign_key_enforced(oid.into())? != 0 {
            found = true;
            break;
        }
    }
    Ok(found)
}
pub fn scope_facts_joininfo_ok(plan: &ScopePlan<'_>, period: Option<PgRef<'_, sys::RelOptInfo>>) -> bool {
    let (mut pool, sjs) = pack_special_joins(plan.root);
    let fact = plan.fact;
    let jis: Vec<_> =
        fact.joininfo().of::<sys::RestrictInfo>().map(|info| join_span(&mut pool, info.required_relids())).collect();
    let dims: Vec<_> = plan.dim_rels.iter().map(|dim| dim.rel.relid()).chain(period.map(|rel| rel.relid())).collect();
    facts_joininfo_ok(&pool, fact.relid(), &dims, &jis, &sjs)
}
pub fn dim_join_edge<'p>(
    planner: PgRef<'_, sys::PlannerInfo>,
    relation: PgRef<'_, sys::RelOptInfo>,
    rel: PgRef<'p, sys::RelOptInfo>,
    check_unique: bool,
    need_fk: bool,
) -> Result<Option<crate::plan::abi::scope::ScopeDimension<'p>>, SiftError> {
    use crate::plan::abi::scope::ScopeDimension;
    let drel = crate::pg::opt_abi(Some(rel));
    let d_id = rel.relid();
    let f_id = relation.relid();
    let root = planner.as_ptr().cast();
    let fact = relation.as_ptr().cast();
    let r1 = scope_pg::planner_join_info(planner_node(&root));
    let (pool, sjs) = pack_special_joins(planner);
    if nodes::rel_has_placeholder(crate::pg::planner_node(&root), u64::from(d_id))? != 0 {
        return Ok(None);
    }
    let (is_left, ojrelid) = match classify_rel_left_join(&pool, d_id, f_id, false, &sjs) {
        RelLeftJoin::Inner => (false, 0),
        RelLeftJoin::Left(oj) => (true, oj),
        RelLeftJoin::Invalid => return Ok(None),
    };
    let d_ji = scope_pg::relation_shape(typed(drel)).2;
    if is_left {
        let all_base = scope_pg::planner_query(planner_node(&root)).1;
        for ec in crate::plan::scope::pg_leaf::list_ptrs(r1.0) {
            let e0 = scope_pg::equivalence(ec, 0)?;
            let e1 = scope_pg::equivalence(ec, 1)?;
            let ec_base = bms_intersect(e0[2], all_base)?;
            let multi = bms_count(ec_base)? > 1;
            bms_free(ec_base)?;
            if bms_is_member(d_id as i32, e0[2])? && (multi || list_len(e1[1])? > 1) {
                return Ok(None);
            }
        }
        if list_len(d_ji)? != 1 {
            return Ok(None);
        }
        let ri = nodes::restrict_info_fields(list_first(d_ji)?)?;
        if bms_is_member(ojrelid as i32, ri.2)? || nodes::volatile(crate::pg::node_ptr(ri.0))? != 0 || tag(ri.0)? != 3 {
            return Ok(None);
        }
        let Some((op, a, b, a0, b0)) = extract_plain_var_op2(ri.0)? else {
            return Ok(None);
        };
        let (dv, fv) = if a0[0] as u32 == d_id && b0[0] as u32 == f_id {
            (a, b)
        } else if b0[0] as u32 == d_id && a0[0] as u32 == f_id {
            (b, a)
        } else {
            return Ok(None);
        };
        let d_ty = scope_pg::variable(dv, 1)?[0] as u32;
        let f_ty = scope_pg::variable(fv, 1)?[0] as u32;
        if !is_int_type(d_ty)
            || !is_int_type(f_ty)
            || nodes::operator_strategy(op[1], INTEGER_BTREE_FAM_OID)? != 3
            || nodes::collation_deterministic((op[3] >> 32) as u32 as u64)? == 0
        {
            return Ok(None);
        }
        let pk_att = scope_pg::variable(dv, 0)?[1] as i16;
        let fk_att = scope_pg::variable(fv, 0)?[1] as i16;
        let pk_index = if check_unique { scope_unique_op_index(drel, pk_att, op[1] as u32)? } else { 0 };
        return Ok((!check_unique || pk_index != 0).then_some(ScopeDimension {
            rel,
            pk_att,
            fk_att,
            pk_type: d_ty,
            pk_index,
            left: true,
            check_dup: !check_unique,
        }));
    }
    if d_ji != 0 {
        return Ok(None);
    }
    let mut matched = None;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(r1.0) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        if !bms_is_member(d_id as i32, e0[2])? || bms_count(e0[2])? == 1 {
            continue;
        }
        if (e0[0] & 4) != 0 {
            return Ok(None);
        }
        let mems = scope_pg::equivalence(ec, 1)?[1];
        let (mut dv, mut fv, mut touches_d, mut bad) = (0u64, 0u64, false, false);
        for mem in crate::plan::scope::pg_leaf::list_ptrs(mems) {
            let em = scope_pg::equivalence(mem, 3)?;
            if (em[1] & 3) != 0 {
                continue;
            }
            let (vt, v) = strip_relabel(em[0])?;
            if vt != 1 || scope_pg::variable(v, 0)?[2] != 0 {
                bad = true;
                break;
            }
            let vno = scope_pg::variable(v, 0)?[0] as u32;
            if vno == d_id {
                touches_d = true;
                bad |= dv != 0;
                dv = v;
            } else if vno == f_id {
                bad |= fv != 0;
                fv = v;
            } else {
                bad = true;
            }
        }
        if !touches_d {
            continue;
        }
        if bad || dv == 0 || fv == 0 {
            return Ok(None);
        }
        let d_ty = scope_pg::variable(dv, 1)?[0] as u32;
        let f_ty = scope_pg::variable(fv, 1)?[0] as u32;
        if !is_int_type(d_ty) || !is_int_type(f_ty) {
            return Ok(None);
        }
        if matched.is_some() {
            return Ok(None);
        }
        matched = Some((ec, scope_pg::variable(dv, 0)?[1] as i16, scope_pg::variable(fv, 0)?[1] as i16, d_ty));
    }
    let Some((hit, pk_att, fk_att, pk_type)) = matched else { return Ok(None) };
    if !scope_ec_equality(hit, pk_type)? {
        return Ok(None);
    }
    let pk_index = if check_unique { scope_unique_col_oid(drel, pk_att, hit)? } else { 0 };
    if check_unique && pk_index == 0 {
        return Ok(None);
    }
    if need_fk {
        let d_br = scope_pg::relation_base(typed(drel)).1;
        let f_nn = scope_pg::relation_paths(planner_node(&fact)).2;
        if d_br != 0
            || !bms_is_member(i32::from(fk_att), f_nn)?
            || !has_enforced_fk(planner, f_id, fk_att, d_id, pk_att)?
        {
            return Ok(None);
        }
    }
    Ok(Some(ScopeDimension { rel, pk_att, fk_att, pk_type, pk_index, left: false, check_dup: !check_unique }))
}
pub fn register_dim_out_expr(
    pl: &mut ScopePlan<'_>,
    k: i32,
    d: i32,
    e: NodeOpt<'_>,
    is_group_key: bool,
) -> Result<i32, SiftError> {
    unsafe {
        for (i, dg) in pl.spec.dim_groups().iter().enumerate() {
            if expr_eq(PgRef::from_raw(dg.expr.cast()), crate::pg::tagged(e))? {
                return Ok(i as i32);
            }
        }
        let (is_left, drel) = {
            let dr = &pl.dim_rels[k as usize];
            (dr.left, dr.rel)
        };
        let nout_list = {
            let dj = &mut crate::guard::opt_slice_mut(pl.spec.dim_joins, pl.dim_rels.len())[k as usize];
            let nl = lappend((dj.out_exprs) as usize as u64, p2u(e.as_ptr()))?;
            dj.out_exprs = u2p(nl);
            list_len(nl)?
        };
        if is_left {
            let dr_id = drel.relid();
            let ne = null_expr(dr_id, e)?;
            crate::plan::scope::pg_leaf::append_expr(&mut pl.dim_null_exprs, crate::pg::opt_abi(Some(ne)))?;
        }
        let slot = sift_agg_scope_add_dim_group(pl)?;
        if is_group_key {
            pl.spec.ngroup_key_dims += 1;
        }
        let (ty, _, coll) = expr_type_mod_coll(p2u(e.as_ptr()))?;
        crate::guard::opt_slice_mut(pl.spec.dim_groups, pl.spec.ngroup_dims as usize)[slot as usize] =
            CScopeDimGroup { expr: e.as_ptr().cast(), dim: d, r#type: ty, coll, join: k, attr: 1 + nout_list };
        pl.spec.dim_mask |= 1u32 << (d as u32);
        if slot == 0 {
            pl.spec.group_dim = d;
            pl.spec.group_dim_type = ty;
        }
        Ok(slot)
    }
}
pub fn dim_rel_layout_dim(p: &ScopePlan<'_>, k: i32) -> Result<i32, SiftError> {
    let col = p.fact_column(p.dim_rels[k as usize].fk_att)?;
    Ok(if col > 0 { sift_agg_scope_find_layout_dim(p, col, 0, SIFT_SLDIM_INT) } else { -1 })
}
pub fn pext_expr_single_rel(
    root: PlanRootOpt<'_>,
    n: NodeOpt<'_>,
    require_bool: bool,
    require_hashable: bool,
) -> Result<Option<u32>, SiftError> {
    if require_bool && expr_type_mod_coll((n.as_ptr()) as usize as u64)?.0 != OID_BOOL {
        return Ok(None);
    }
    let vnos =
        nodes::base_expression_relids(crate::pg::planner_node(&root.as_ptr().cast()), (n.as_ptr()) as usize as u64)?;
    let ok = bms_count(vnos)? == 1
        && nodes::node_quiet((n.as_ptr()) as usize as u64)? != 0
        && (!require_hashable || expr_hashable_det(n)?);
    let rid = if ok { Some(bms_singleton_member(vnos)? as u32) } else { None };
    bms_free(vnos)?;
    Ok(rid)
}
pub fn pext_topk_dim_rel_ok(root: PlanRootOpt<'_>, drel: NodeOpt<'_>) -> Result<bool, SiftError> {
    if drel.is_none() {
        return Ok(false);
    }
    let d0 = scope_pg::relation_base(typed(drel));
    let d3 = scope_pg::relation_shape(typed(drel));
    if (d3.0 & 1) == 0
        || d0.2 != 0
        || !plain_table(sys_ref(root).and_then(|root| root.rte(d0.0 as u32)))
        || nodes::rel_security_ok(crate::pg::planner_node(&root.as_ptr().cast()), crate::plan::pb::typed(drel))? == 0
    {
        return Ok(false);
    }
    for item in crate::plan::scope::pg_leaf::list_ptrs(d0.1) {
        let cl = nodes::restrict_info_fields(item)?.0;
        if nodes::node_alone(cl)? == 0
            || nodes::planned_dim_may_raise(crate::pg::planner_node(&root.as_ptr().cast()), cl)? != 0
        {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn add_dim_out_walk(pl: &mut ScopePlan<'_>, n: u64, ok: &mut bool) -> Result<(), SiftError> {
    if n == 0 || !*ok || tag(n)? == 21 {
        return Ok(());
    }
    for dg in pl.spec.dim_groups() {
        if expr_eq(planner_node(&dg.expr.cast()), planner_node(&crate::pg::node_ptr(n)))? {
            return Ok(());
        }
    }
    let vnos = nodes::base_expression_relids(Some(pl.root), n)?;
    let t = tag(n)?;
    if bms_count(vnos)? == 1 && t != 28 && t != 29 && t != 49 {
        let rid = bms_singleton_member(vnos)? as u32;
        for (k, dr) in pl.dim_rels.iter().enumerate() {
            let k = k as i32;
            let dr_id = dr.rel.relid();
            if dr_id == rid {
                let d = dim_rel_layout_dim(pl, k)?;
                bms_free(vnos)?;
                let node = crate::pg::node_ptr(n);
                let np = planner_node::<Node>(&node);
                if d < 0
                    || !expr_quiet_or_lookup_subplan(Some(pl.root), np)?
                    || register_dim_out_expr(pl, k, d, opt_abi(np), false)? < 0
                {
                    *ok = false;
                }
                return Ok(());
            }
        }
    }
    bms_free(vnos)?;
    let kids = cat::walk_expr_children(n)?;
    for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
        add_dim_out_walk(pl, item, ok)?;
    }
    Ok(())
}
pub fn pext_walk_dim_outs(p: &mut ScopePlan<'_>, out: NodeOpt<'_>, extra: GroupExtra<'_>) -> Result<bool, SiftError> {
    let mut ok = true;
    crate::plan::scope::lookup_map::walk_output_expressions(out, extra, |expr| add_dim_out_walk(p, expr, &mut ok))?;
    Ok(ok)
}
pub fn topk_dim_expr(p: &mut ScopePlan<'_>, e: u64, dim_needed: &mut [bool]) -> Result<i32, SiftError> {
    let pl = &mut *p;
    if pl.dim_rels.is_empty() || e == 0 {
        return Ok(-1);
    }
    let vnos = nodes::base_expression_relids(Some(pl.root), e)?;
    if bms_count(vnos)? != 1 {
        bms_free(vnos)?;
        return Ok(-1);
    }
    let rid = bms_singleton_member(vnos)? as u32;
    bms_free(vnos)?;
    if nodes::volatile(crate::pg::node_ptr(e))? != 0
        || nodes::subplans(crate::pg::node_ptr(e))? != 0
        || nodes::planned_dim_may_raise(Some(pl.root), e)? != 0
    {
        return Ok(-1);
    }
    let dim_rels_len = pl.dim_rels.len();
    for k in 0..dim_rels_len {
        let dr_id = pl.dim_rels[k].rel.relid();
        if dr_id == rid {
            let rew = p2u(strip_nullingrels(planner_node(&crate::pg::node_ptr(e)))?.as_ptr());
            let idx = list_len((pl.spec.topk_dim_exprs) as usize as u64)?;
            let _ = cat::change_vars(rew, u64::from(rid), 1)?;
            let _ = nodes::fix_ops(rew)?;
            dim_needed[k] = true;
            let pair = lappend(list_make1(cat::make_integer(k as u64)?)?, rew)?;
            pl.spec.topk_dim_exprs = u2p(lappend((pl.spec.topk_dim_exprs) as usize as u64, pair)?);
            return Ok(-6 - 2 - idx * 8);
        }
    }
    Ok(-1)
}
pub fn pext_collect_topk_quals(p: &mut ScopePlan<'_>, k: i32) -> Result<(), SiftError> {
    let dr = p.dim_rels[k as usize].rel;
    let d0 = scope_pg::relation_base(Some(dr));
    let mut quals = 0u64;
    for item in crate::plan::scope::pg_leaf::list_ptrs(d0.1) {
        let q = copy_obj(nodes::restrict_info_fields(item)?.0)?;
        let _ = cat::change_vars(q, d0.0, 1)?;
        let _ = nodes::fix_ops(q)?;
        quals = lappend(quals, q)?;
    }
    unsafe {
        let spec = &p.spec;
        crate::guard::opt_slice_mut(spec.topk_dims, spec.ntopk_dims as usize)[k as usize].quals = u2p(quals);
    }
    Ok(())
}
/// C-ABI mirror of `ScopeTopkDim` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeTopkDim {
    pub left: bool,
    pub pk_index: u32,
    pub fk_col: c_int,
    pub fk_att: i16,
    pub fk_type: u32,
    pub quals: *mut c_void,
}
#[inline]
pub fn pext_ref_pair(ref_list: NodeOpt<'_>) -> Result<(i32, i32), SiftError> {
    Ok((list_nth_int((ref_list.as_ptr()) as usize as u64, 0)?, list_nth_int((ref_list.as_ptr()) as usize as u64, 1)?))
}
#[inline]
pub fn pext_append_map_meas(pl: &mut ScopePlan<'_>, m: i32) -> Result<(), SiftError> {
    let t0 = cat::make_integer(m as i64 as u64)?;
    let t1 = cat::make_integer(pl.layout.meas_path[m as usize] as i64 as u64)?;
    let t2 = cat::make_string(pl.layout.measure_key(m as usize))?;
    let triple = lappend(lappend(list_make1(t0)?, t1)?, t2)?;
    pl.spec.map_meas = u2p(lappend((pl.spec.map_meas) as usize as u64, triple)?);
    Ok(())
}
