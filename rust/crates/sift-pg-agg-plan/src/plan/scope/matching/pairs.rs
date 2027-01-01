use super::*;
use crate::guard;
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::host::scope::summary;
use crate::plan::pb::sys_ref;
use crate::plan::pb::typed;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::PG_LOCK_ACCESS_SHARE;
use crate::plan::scope::pg_leaf::raw;
use core::ffi::c_void;
use sift_abi::{HostPlannerInfo, PgNode};
use sift_pg_base::pg::OpenRel;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
pub fn paths_exclusive(legs: &[CSiftScopeLeg; 2]) -> Result<bool, SiftError> {
    let rel = OpenRel::<sift_abi::HostRel>::open(legs[0].rel, PG_LOCK_ACCESS_SHARE)?.locked_to_commit();
    let rel = rel.as_ptr().cast::<PgNode>();
    let mut both = 0u64;
    for leg in legs {
        let att = cat::tail::attribute_layout(u64::from(legs[0].rel), leg.member as u64)?;
        let v = cat::make_var(1, att.0, att.1, att.2, leg.member as u64)?;
        let nt = cat::nulltest_arg_fields(v)?;
        both = lappend(both, (nt) as usize as u64)?;
    }
    let checks = cat::tail::check_constraints(rel)?;
    let excl = nodes::refuted(crate::pg::node_ptr(both), checks)? != 0;
    Ok(excl)
}
pub fn match_left_paths<'p>(q: Query<'p>, legs: &[CSiftScopeLeg; 2]) -> Result<Option<Query<'p>>, SiftError> {
    let Some(from) = q.jointree() else { return Ok(None) };
    if from.fromlist().len() != 1
        || q.target_list().len() != 1
        || q.distinct_clause().len() != 1
        || !plain_select(q, false, true)
        || legs[0].rel != legs[1].rel
        || legs[0].key != legs[1].key
    {
        return Ok(None);
    }
    let Some(join) = from.fromlist().get(0).and_then(PgRef::cast::<sys::JoinExpr>) else { return Ok(None) };
    let Some(co) = q
        .target_list()
        .get(0)
        .and_then(PgRef::cast::<sys::TargetEntry>)
        .and_then(|te| te.expr())
        .and_then(PgRef::cast::<sys::CoalesceExpr>)
    else {
        return Ok(None);
    };
    let (Some(g), Some(m)) =
        (join.larg().and_then(PgRef::cast::<sys::RangeTblRef>), join.rarg().and_then(PgRef::cast::<sys::RangeTblRef>))
    else {
        return Ok(None);
    };
    let (g, m) = (g.rtindex(), m.rtindex());
    if join.jointype() != sys::JoinType::JOIN_LEFT
        || co.args().len() != 2
        || !plain_rel_rte(q, g, legs[0].rel)?
        || !plain_rel_rte(q, m, legs[1].via_rel)?
        || !co.args().get(0).is_some_and(|e| is_column(e, g, legs[0].member))
        || !co.args().get(1).is_some_and(|e| is_column(e, m, legs[1].via_member))
    {
        return Ok(None);
    }
    let mut filters = Vec::new();
    for x in from.quals().into_iter().flat_map(exprs::implicit_ands) {
        if let Some(test) = x.cast::<sys::NullTest>()
            && test.nulltesttype() == sys::NullTestType::IS_NOT_NULL
            && !test.argisrow()
            && exprs::equal(test.arg(), Some(co.node()))?
        {
            continue;
        }
        filters.push(x);
    }
    let mut on_via = Vec::new();
    let mut joined = false;
    for x in join.quals().into_iter().flat_map(exprs::implicit_ands) {
        if join_clause(x, g, legs[1].member, m, legs[1].via_join)? {
            joined = true
        } else if only_relation(x, m)? {
            on_via.push(x)
        } else {
            return Ok(None);
        }
    }
    let Some(c) = split_conditions(&filters, g, legs[0].key, 0)? else { return Ok(None) };
    if !joined
        || difference(legs[1].via_predicates(), &on_via, m, 0, 0)?.is_some()
        || c.key.is_none()
        || difference(legs[0].predicates(), &c.rest, g, 0, 0)?.is_some()
        || difference(legs[1].predicates(), &c.rest, g, 0, 0)?.is_some()
        || !paths_exclusive(legs)?
    {
        return Ok(None);
    }
    let att = cat::tail::attribute_layout(u64::from(legs[0].rel), legs[0].member as u64)?;
    let quals = c.clause.into_iter().chain(c.rest).collect::<Vec<_>>();
    let quals = exprs::list_of(&quals)?;
    let copied = copy_obj(u64_p(quals.as_ptr()))?;
    cat::change_vars(copied, g as u64, 1)?;
    let Some(rte) = range_entry_at(q, g) else { return Ok(None) };
    let rte_cp = exprs::copy(rte.node())?.as_ptr().cast();
    let v = cat::make_var(1, att.0, att.1, att.2, legs[0].member as u64)?;
    let te = cat::target_entry(v, 1)?;
    let query = cat::single_rel_query(rte_cp, nodes::ands_explicit(copied)?, list_make1(te as usize as u64)?)?;
    // SAFETY: PostgreSQL built this query in the planner context.
    Ok(unsafe { PgRef::from_raw(query.cast()) })
}
pub fn member_equality(ec: u64, typid: u32) -> Result<bool, SiftError> {
    let e0 = scope_pg::equivalence(ec, 0)?;
    let e1 = scope_pg::equivalence(ec, 1)?;
    let coll = e0[3] as u32;
    let opf = cat::tail::type_operators(u64::from(typid), 0x200)?.0 as u32;
    Ok((e0[0] & 1) == 0 && (coll == 0 || nodes::deterministic(u64::from(coll))? != 0) && list_member_oid(e1[0], opf)?)
}
pub fn joined_by_member(pl: &ScopePlan<'_>, fk: i16) -> Result<bool, SiftError> {
    let p_relids = scope_pg::relation_shape(pl.pairs).1;
    let f_relids = scope_pg::relation_shape(Some(pl.fact)).1;
    let f_id = scope_pg::relation_base(Some(pl.fact)).0;
    let allowed = if pl.folded != 0 { bms_add(bms_copy(p_relids)?, pl.folded as i32)? } else { p_relids };
    let ecs = scope_pg::planner_join_info(Some(pl.root)).0;
    let mut found = false;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        let mems = e0[1];
        let mut extra = 0i32;
        let mems_iter = crate::plan::scope::pg_leaf::list_ptrs(mems);
        let nmems = mems_iter.len() as i32;
        for mem in mems_iter {
            let em_relids = scope_pg::equivalence(mem, 3)?[2];
            if pl.folded != 0 && bms_is_member(pl.folded as i32, em_relids)? {
                extra += 1;
            } else {
                for lr in &pl.lookup_rels {
                    let lr_id = lr.rel.relid() as i32;
                    if bms_is_member(lr_id, em_relids)? {
                        extra += 1;
                        break;
                    }
                }
            }
        }
        if (e0[0] & (2 | 4)) == 0 && (pl.route || nmems - extra == 2) {
            let (mut has_fact, mut is_vars, mut has_folded, mut pairs_ty) =
                (false, true, pl.folded_member_att == 0, 0u32);
            for mem in crate::plan::scope::pg_leaf::list_ptrs(mems) {
                let em_expr = crate::pg::node_ptr(scope_pg::equivalence(mem, 2)?[0]);
                let v = nodes::plain_var(em_expr)?;
                if v == 0 || !bms_is_empty(scope_pg::variable(v, 0)?[3])? {
                    is_vars = false;
                    break;
                }
                let v0 = scope_pg::variable(v, 0)?;
                has_fact |= v0[0] == f_id && v0[1] as i16 == fk;
                if pl.folded != 0
                    && pl.folded_member_att != 0
                    && v0[0] == u64::from(pl.folded)
                    && v0[1] as i16 == pl.folded_member_att
                {
                    has_folded = true;
                }
                if unsafe { PgRef::from_raw(u2p(v)) }.map_or(0, |column| pairs_attno(pl, column)) == pl.leg.member {
                    pairs_ty = scope_pg::variable(v, 1)?[0] as u32;
                }
            }
            if is_vars && has_fact && has_folded && pairs_ty != 0 && member_equality(ec, pairs_ty)? {
                found = true;
                continue;
            }
        }
        if !pl.route
            && !((e0[0] & 2) != 0 && (e0[0] & 1) == 0)
            && bms_overlap(e0[2], p_relids)?
            && (bms_overlap(e0[2], f_relids)? || (pl.key_path.is_none() && !bms_is_subset(e0[2], allowed)?))
        {
            return Ok(false);
        }
    }
    Ok(found)
}
pub fn plain_table(rte: Option<PgRef<'_, sys::RangeTblEntry>>) -> bool {
    rte.is_some_and(|rte| {
        rte.rtekind() == sys::RTEKind::RTE_RELATION
            && rte.relkind() as u8 == b'r'
            && !rte.inh()
            && rte.tablesample().is_none()
            && rte.security_quals().is_empty()
    })
}
pub fn plain_relation(root: PlanRootOpt<'_>, rel: NodeOpt<'_>) -> bool {
    let Some(root) = sys_ref(root) else { return false };
    typed::<sys::RelOptInfo>(rel)
        .is_some_and(|rel| rel.joininfo().is_empty() && crate::plan::scope::plan_path::fact_ok(root, rel))
}
fn single_table_query(q: Query<'_>) -> Result<bool, SiftError> {
    if !plain_select(q, false, false) || q.rtable().len() != 1 {
        return Ok(false);
    }
    let Some(from) = q.jointree().map(|f| f.fromlist()) else { return Ok(false) };
    if from.len() != 1 || from.get(0).and_then(PgRef::cast::<sys::RangeTblRef>).is_none() {
        return Ok(false);
    }
    let Some(entry) = range_entry_at(q, 1) else { return Ok(false) };
    Ok(ordinary_table(entry, 0)?
        && q.target_list().of::<sys::TargetEntry>().all(|target| {
            target.expr().is_some_and(|e| {
                e.cast::<sys::Var>().is_some_and(|v| v.varno() == 1)
                    || e.cast::<sys::Const>().is_some_and(|c| c.constisnull())
            })
        }))
}
pub fn cte_query(root: *mut HostPlannerInfo, rte: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let r0 = scope_pg::range_entry(planner_node(&rte));
        if (r0.0 & 0xF) != 3 || (r0.0 & 64) != 0 {
            return Ok(core::ptr::null_mut());
        }
        let mut cur = root.cast::<c_void>();
        let mut up = r0.2;
        while up > 0 && !cur.is_null() {
            cur = scope_pg::planner_query(planner_node(&cur.cast())).3.as_ptr().cast::<sift_abi::PgNode>().cast();
            up -= 1;
        }
        if cur.is_null() {
            return Ok(core::ptr::null_mut());
        }
        let parse = scope_pg::planner_query(planner_node(&cur.cast())).0.as_ptr().cast::<sift_abi::PgNode>();
        if parse.is_null() {
            return Ok(core::ptr::null_mut());
        }
        let rname = guard::cstr_or_empty(u2p::<c_char>(scope_pg::range_details(planner_node(&rte)).2));
        let ctes = scope_pg::query_clauses(planner_node(&parse)).1.as_ptr() as u64;
        for item in crate::plan::scope::pg_leaf::list_ptrs(ctes) {
            let ci = nodes::commontableexpr_ctename_fields(item)?;
            let cname = guard::cstr_or_empty(u2p::<c_char>(ci.0));
            if cname == rname {
                return Ok(if nodes::vars_at_level(crate::pg::planner_node(&crate::pg::node_ptr(ci.2)))? != 0 {
                    core::ptr::null_mut()
                } else {
                    crate::pg::node_ptr(ci.2)
                });
            }
        }
        Ok(core::ptr::null_mut())
    }
}
pub fn written_semi(n: u64, pairs_relid: u32) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 33 {
        let fl = nodes::from_list(n);
        for item in crate::plan::scope::pg_leaf::list_ptrs(fl) {
            if written_semi(item, pairs_relid)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if t != 32 {
        return Ok(false);
    }
    let j = nodes::joinexpr_jointype_fields(n);
    let jt = j.0 & 0xFF;
    let rtidx = (j.0 >> 16) as u32;
    if (jt == 4 || (jt == 0 && rtidx == 0))
        && bms_is_member(pairs_relid as i32, (nodes::jointree_relids(crate::pg::node_ptr(j.2))?) as usize as u64)?
    {
        return Ok(true);
    }
    Ok(written_semi(j.1, pairs_relid)? || written_semi(j.2, pairs_relid)?)
}
pub fn semi_joins(root: NodeOpt<'_>, pairs_relid: u32) -> Result<bool, SiftError> {
    let jinfo = scope_pg::planner_join_info(typed(root)).1;
    let sgl = bms_singleton(pairs_relid as i32)?;
    let mut hit = false;
    for item in crate::plan::scope::pg_leaf::list_ptrs(jinfo) {
        let sj = nodes::specialjoininfo_jointype_fields(item)?;
        if sj.0 == 4 && bms_equal(sj.1, sgl.cast())? {
            hit = true;
            break;
        }
    }
    bms_free(sgl as usize as u64)?;
    Ok(hit)
}
/// Finds out how the pairs relation is joined to the summarized table, and stores it in the plan.
pub fn join_pairs(plan: &mut ScopePlan<'_>) -> Result<(), SiftError> {
    let root = plan.root.as_ptr().cast();
    let (pool, joins) = pack_special_joins(plan.root);
    let fact = scope_pg::relation_base(Some(plan.fact)).0 as u32;
    let pairs = scope_pg::relation_base(plan.pairs).0 as u32;
    (plan.semi, plan.outer) = classify_pairs_sjs(&pool, fact, pairs, plan.folded, &joins);
    let join_tree = scope_pg::query_shape(scope_pg::planner_query(planner_node(&root)).0)[2];
    plan.written_once = written_semi(join_tree, pairs)? || plan.semi;
    plan.once = plan.written_once;
    Ok(())
}
/// The pairs relation is readable and joined to the summarized table.
pub fn joined_pairs(plan: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    let readable = readable_pairs(plan)?;
    if readable {
        join_pairs(plan)?;
    }
    Ok(readable)
}
pub fn ec_column(ec: u64, rel: u32) -> Result<i16, SiftError> {
    let mut att = 0i16;
    let mems = scope_pg::equivalence(ec, 0)?[1];
    for item in crate::plan::scope::pg_leaf::list_ptrs(mems) {
        let em = scope_pg::equivalence(item, 3)?;
        if !bms_is_member(rel as i32, em[2])? {
            continue;
        }
        let (vt, v) = strip_relabel(em[0])?;
        if att != 0 || vt != 1 {
            return Ok(0);
        }
        let v0 = scope_pg::variable(v, 0)?;
        if v0[0] as u32 != rel || v0[2] != 0 {
            return Ok(0);
        }
        att = v0[1] as i16;
    }
    Ok(att)
}
pub fn match_covers(root: PgRef<'_, sys::PlannerInfo>, a: *mut PgNode, b: *mut PgNode) -> Result<bool, SiftError> {
    let a0 = scope_pg::relation_base(planner_node(&a));
    let b0 = scope_pg::relation_base(planner_node(&b));
    let b3 = scope_pg::relation_shape(planner_node(&b));
    let Some(rte_a) = root.rte(a0.0 as u32) else { return Ok(false) };
    let Some(rte_b) = root.rte(b0.0 as u32) else { return Ok(false) };
    if (b3.0 & 1) == 0
        || !plain_table(Some(rte_b))
        || rte_a.relid() != rte_b.relid()
        || nodes::volatile(crate::pg::node_ptr(a0.1))? != 0
    {
        return Ok(false);
    }
    for item in crate::plan::scope::pg_leaf::list_ptrs(a0.1) {
        let c = copy_obj(nodes::restrict_info_fields(item)?.0)?;
        let _ = cat::change_vars(c, a0.0, b0.0)?;
        let mut found = false;
        for bitem in crate::plan::scope::pg_leaf::list_ptrs(b0.1) {
            let rb = crate::pg::node_ptr(nodes::restrict_info_fields(bitem)?.0);
            if expr_eq(crate::pg::node_ptr(c), rb)? {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    let b_nn = scope_pg::relation_paths(planner_node(&b)).2;
    let ecs = scope_pg::planner_join_info(Some(root)).0;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        if !bms_is_member(a0.0 as i32, e0[2])? {
            continue;
        }
        let acol = ec_column(ec, a0.0 as u32)?;
        let bcol = ec_column(ec, b0.0 as u32)?;
        if (e0[0] & (1 | 4)) != 0 || acol <= 0 || acol != bcol || !bms_is_member(i32::from(bcol), b_nn)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn match_folded_semi_target(root: PlanRootOpt<'_>, rels: NodeOpt<'_>) -> Result<(*mut PgNode, i32), SiftError> {
    let jinfo = scope_pg::planner_join_info(crate::plan::pb::sys_ref(root)).1;
    if list_len(jinfo)? != 1 {
        return Ok((core::ptr::null_mut(), 0));
    }
    let sj = nodes::specialjoininfo_jointype_fields(list_first(jinfo)?)?;
    if sj.0 != 4 || bms_count(sj.2)? != 1 {
        return Ok((core::ptr::null_mut(), 0));
    }
    let m = bms_singleton_member(sj.2)?;
    if !bms_is_member(m, (rels.as_ptr()) as usize as u64)? {
        return Ok((core::ptr::null_mut(), 0));
    }
    let semi = opt_abi(sys_ref(root).and_then(|root| root.rel(m as u32))).as_ptr();
    if !semi.is_null()
        && plain_relation(root, opt_abi(sys_ref(root).and_then(|root| root.rel(m as u32))))
        && nodes::rel_security_ok(crate::pg::planner_node(&root.as_ptr().cast()), crate::pg::planner_node(&semi))? != 0
    {
        Ok((semi, m))
    } else {
        Ok((core::ptr::null_mut(), m))
    }
}
pub fn match_is_semi_or_written(root: NodeOpt<'_>, rti: u32) -> Result<bool, SiftError> {
    let jt = scope_pg::query_shape(scope_pg::planner_query(typed(root)).0)[2];
    Ok(semi_joins(root, rti)? || written_semi(jt, rti)?)
}
fn barrier_view_ok(root: PgRef<'_, sys::PlannerInfo>, rel: *mut PgNode) -> Result<bool, SiftError> {
    let r0 = scope_pg::relation_base(planner_node(&rel));
    let rte = raw(root.rte(r0.0 as u32));
    let re0 = scope_pg::range_entry(planner_node(&rte));
    let q = if (re0.0 & 0xF) == 2 { crate::pg::node_ptr(re0.1) } else { core::ptr::null_mut() };
    let qsec = scope_pg::planner_limits(Some(root)).0 as u32;
    if q.is_null()
        || (re0.0 & 256) == 0
        || (re0.0 & 32) != 0
        || qsec > 0
        || nodes::query_reads_rls(crate::pg::planner_node(&q))? != 0
    {
        return Ok(false);
    }
    for item in crate::plan::scope::pg_leaf::list_ptrs(r0.1) {
        if nodes::restrict_info_fields(item)?.3 > 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
/// The pairs relation is a table, or a subquery or CTE that gives the pairs: the plan then keeps its query.
pub fn readable_pairs(plan: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    let (root, rel) = (plan.root.as_ptr().cast::<HostPlannerInfo>(), raw(plan.pairs));
    if plan.pairs.is_none() {
        return Ok(false);
    }
    let (rti, _, lateral, _) = scope_pg::relation_base(planner_node(&rel));
    if scope_pg::relation_shape(planner_node(&rel)).0 & 1 == 0
        || lateral != 0
        || !(nodes::rel_security_ok(crate::pg::planner_node(&root.cast()), crate::pg::planner_node(&rel))? != 0
            || barrier_view_ok(plan.root, rel)?)
    {
        return Ok(false);
    }
    let rte = plan.root.rte(rti as u32);
    if plain_table(rte) {
        return Ok(true);
    }
    let rte = raw(rte);
    let (flags, subquery, _) = scope_pg::range_entry(planner_node(&rte));
    let planned = match scope_pg::relation_size(planner_node(&rel))[3] {
        0 => None,
        subroot => Some(
            scope_pg::planner_query(planner_node(&crate::pg::node_ptr(subroot))).0.as_ptr().cast::<sift_abi::PgNode>(),
        ),
    };
    let query = if flags & 0xF == 2 { planned.unwrap_or(crate::pg::node_ptr(subquery)) } else { cte_query(root, rte)? };

    // SAFETY: both queries are live parts of the statement.
    let [matched, written] = [query, planned.unwrap_or(query)].map(|query| unsafe { PgRef::from_raw(query.cast()) });
    let single = match matched {
        Some(q) => single_table_query(q)?,
        None => true,
    };
    plan.pairs_query = matched.filter(|_| single);
    plan.pairs_raw = written.filter(|_| !single);
    Ok(!query.is_null())
}
pub fn match_planned<'p>(pl: &mut ScopePlan<'p>, legs: &[CSiftScopeLeg; 2]) -> Result<Option<Query<'p>>, SiftError> {
    let Some(pid) = pl.pairs.map(|rel| rel.relid()) else { return Ok(None) };
    let written = pl.root.rte(pid).and_then(|entry| entry.subquery());
    let Some(query) = pl.pairs_raw else { return Ok(None) };
    let (q, mut why) = match match_two_paths(query, legs, pl.once)? {
        Ok(q) => (Some(q), None),
        Err(why) => (None, why),
    };
    let rel0 = legs[0].rel;
    if q.is_none()
        && let Some(written) = written
        && written != query
        && written.set_operations().is_some()
        && match_two_paths(written, legs, pl.once)?.is_ok()
    {
        let key =
            summary::scope_union_key_col(written.as_ptr().cast(), ptr::from_ref(legs).cast_mut().cast())? as i64 as i16;
        why = None;
        let quals = pl.root.parse().and_then(|q| q.jointree()).and_then(|jt| jt.quals());
        for c in quals.into_iter().flat_map(exprs::implicit_ands) {
            if planner::varnos(Some(pl.root), c)?.iter().eq([pid]) && key_clause(c, pid as i32, key)?.is_none() {
                let txt = cat::deparse_planning(pl.root, Some(c), true)?;
                why = Some(format!("the union of the two paths of the scope has another condition: {txt}").into());
                break;
            }
        }
    }
    if pl.why.is_none()
        && let Some(why) = why
        && reads_rel(pl.pairs_raw, rel0)?
    {
        pl.why = Some(why.into_owned());
    }
    Ok(q)
}
pub fn match_pairs_table_oid(p: &ScopePlan<'_>) -> Result<u32, SiftError> {
    let rte = if p.pairs_query.is_some() {
        crate::pg::node_ptr(list_first(scope_pg::query_shape(p.pairs_query)[1])?)
    } else {
        let pid = scope_pg::relation_base(p.pairs).0 as u32;
        opt_abi(p.root.rte(pid)).as_ptr()
    };
    Ok(scope_pg::range_relation(planner_node(&rte)).0 as u32)
}
pub fn match_refuse_flags(pl: &ScopePlan<'_>, leg0_rel: u32) -> Result<(bool, bool), SiftError> {
    let pid = scope_pg::relation_base(pl.pairs).0 as u32;
    let rte = opt_abi(pl.root.rte(pid)).as_ptr();
    let written = crate::pg::node_ptr(scope_pg::range_entry(planner_node(&rte)).1);
    let pairs_eq = scope_pg::range_relation(planner_node(&rte)).0 as u32 == leg0_rel;
    let mut only_bad = false;
    if pl.pairs_raw.is_some() && !written.is_null() {
        let rtab = scope_pg::query_shape(planner_node(&written))[1];
        if list_len(rtab)? == 1 {
            let only = crate::pg::node_ptr(list_first(rtab)?);
            let r0 = scope_pg::range_entry(planner_node(&only));
            let r1 = scope_pg::range_relation(planner_node(&only));
            let r2 = scope_pg::range_details(planner_node(&only));
            if (r0.0 & 0xF) == 5 && r1.0 as u32 == leg0_rel {
                only_bad = ((r2.0 & 1) != 0 && cat::tail::has_subclass(u64::from(leg0_rel))? != 0) || (r2.0 & 2) != 0;
            }
        }
    }
    Ok((pairs_eq, only_bad))
}
pub fn match_set_join_why(pl: &mut ScopePlan<'_>, fk: i16) -> Result<(), SiftError> {
    if pl.why.is_none() {
        let fid = scope_pg::relation_base(Some(pl.fact)).0 as u32;
        let f_oid = pl.root.rte(fid).map_or(0, |rte| u64::from(rte.relid()));
        let s1 = cat::tail::attribute_name(u64::from(pl.leg.rel), pl.leg.member)?;
        let s2 = cat::tail::attribute_name(f_oid, fk)?;
        pl.why = Some(format!(
            "the join is not by the declared member column {s1} and the declared column {s2} of the scanned table"
        ));
    }
    Ok(())
}
