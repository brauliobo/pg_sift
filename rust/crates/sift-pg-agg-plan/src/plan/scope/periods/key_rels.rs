//! A summarized table whose scope key is joined to other tables on their unique columns.

use crate::pg::PlanRootOpt;
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::pb::sys_ref;
use crate::plan::scope::dim_compose::dimension_groups::expr_hashable_det;
use crate::plan::scope::dim_compose::{scope_ec_equality, scope_unique_col};
use crate::plan::scope::keys_cube::counts::key_count_ok;
use crate::plan::scope::keys_cube::given_keys::pairs_col;
use crate::plan::scope::matching::pairs::{joined_pairs, plain_relation};
use crate::plan::scope::periods::is_int_type;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_copy, bms_count, bms_del, bms_intersect, bms_is_member, bms_is_subset, bms_members, bms_overlap,
    bms_union, copy_obj, lappend, list_member, list_ptrs, p2u, tag, u2p,
};
use crate::plan::scope::plan_driver::compile_summary;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::fact_ok;
use core::slice;
use sift_abi::{HostPlannerInfo, HostRelOptInfo};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::planner;
use sift_scope_plan::join_graph::{KeyEdge, is_key_tree};
use sift_vec::scope_plan::{ST_AGGREF, ST_LIST};

const HAS_CONSTANT: u64 = 1 << 1;
const HAS_VOLATILE: u64 = 1 << 2;

/// The tables joined to the scope key.
struct KeySide {
    rels: u64,
    pairs_column: i16,
    key: u64,
    groups: u64,
}

struct KeyColumn {
    var: u64,
    rel: i32,
    att: i16,
}

/// Adds the paths of a summary that reads the scope keys which the other tables of the join give.
pub fn try_key_rels(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    let &TryAuxCtx { out: out_rel, extra, .. } = tc;
    let (root, input_rel): (*mut HostPlannerInfo, *mut HostRelOptInfo) =
        (tc.query.root().as_ptr().cast(), tc.input_rel.as_ptr().cast());
    let rels = bms_intersect(
        scope_pg::relation_shape(planner_node(&input_rel.cast())).1,
        scope_pg::planner_query(planner_node(&root.cast())).1,
    )?;
    if scope_pg::join_summary(planner_node(&root.cast()))[0] != 0 || bms_count(rels)? < 3 {
        return Ok(false);
    }
    let mut outputs: Vec<u64> =
        list_ptrs(nodes::pathtarget_exprs(scope_pg::relation_paths(crate::plan::pb::typed(out_rel)).0)?).collect();
    let having = nodes::grouppathextradata_havingqual(extra)?;
    outputs.extend((having != 0).then_some(having));
    for fact_rti in bms_members(rels) {
        let Some(fact_rel) = tc.query.root().rel(fact_rti as u32) else { continue };
        if !fact_ok(tc.query.root(), fact_rel) || !fact_rel.joininfo().is_empty() {
            continue;
        }
        for pairs_rti in bms_members(rels).filter(|&rti| rti != fact_rti) {
            let Some(pairs_rel) = tc.query.root().rel(pairs_rti as u32) else { continue };
            if !pairs_rel.joininfo().is_empty() {
                continue;
            }
            let mut plan = ScopePlan::new(tc.scope, tc.query.root(), fact_rel);
            plan.pairs = Some(pairs_rel);
            if joined_pairs(&mut plan)?
                && let Some(side) = key_side(
                    unsafe { PgRef::from_raw(root) },
                    others(rels, [fact_rti, pairs_rti])?,
                    pairs_rti,
                    &outputs,
                )?
                && compile(&mut plan, &side, extra, out_rel)?
            {
                add_path_parts(slice::from_mut(&mut plan), tc.input_rel, out_rel, extra)?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// `rels` when they are tables that give each scope key once and `outputs` read nothing else of them.
fn key_side(root: PlanRootOpt<'_>, rels: u64, pairs_rti: i32, outputs: &[u64]) -> Result<Option<KeySide>, SiftError> {
    for rti in bms_members(rels) {
        if !is_quiet_table(root, rti)? {
            return Ok(None);
        }
    }
    let mut edges = Vec::new();
    let mut joined = None;
    for class in list_ptrs(scope_pg::planner_join_info(crate::plan::pb::sys_ref(root)).0) {
        let [flags, members, _, _] = scope_pg::equivalence(class, 0)?;
        let mut exprs = Vec::new();
        let mut read = 0;
        for member in list_ptrs(members) {
            let expr = scope_pg::equivalence(member, 2)?[0];
            read = bms_union(read, nodes::varnos(crate::plan::pb::sys_ref(root), expr)?)?;
            exprs.push(expr);
        }
        if !bms_overlap(read, rels)? {
            continue;
        }
        let [a, b] = match exprs[..] {
            _ if flags & HAS_VOLATILE != 0 => return Ok(None),
            _ if flags & HAS_CONSTANT != 0 && bms_count(read)? == 1 => continue,
            [_] if bms_is_subset(read, rels)? => continue,
            [a, b] if flags & HAS_CONSTANT == 0 => [a, b],
            _ => return Ok(None),
        };
        let (Some(a), Some(b)) = (column(a)?, column(b)?) else {
            return Ok(None);
        };
        if !scope_ec_equality(class, scope_pg::variable(a.var, 1)?[0] as u32)? {
            return Ok(None);
        }
        let edge = |column: &KeyColumn| -> Result<KeyEdge, SiftError> {
            let unique = scope_unique_col(
                opt_abi(sys_ref(root).and_then(|root| root.rel(column.rel as u32))),
                column.att,
                class,
            )?;
            Ok(KeyEdge { rel: column.rel, unique })
        };
        let (a, b) = if a.rel == pairs_rti { (b, a) } else { (a, b) };
        if !bms_is_member(a.rel, rels)? {
            return Ok(None);
        }
        if b.rel == pairs_rti {
            if !edge(&a)?.unique || joined.replace((a, b)).is_some() {
                return Ok(None);
            }
        } else if bms_is_member(b.rel, rels)? {
            edges.push([edge(&a)?, edge(&b)?]);
        } else {
            return Ok(None);
        }
    }
    let Some((key, pairs_column)) = joined else {
        return Ok(None);
    };
    if !is_key_tree(key.rel, bms_count(rels)? as usize, edges) {
        return Ok(None);
    }
    let Some(groups) = key_groups(root, rels)? else {
        return Ok(None);
    };
    for &output in outputs {
        if reads_ungrouped(root, rels, groups, output)? {
            return Ok(None);
        }
    }
    Ok(Some(KeySide { rels, pairs_column: pairs_column.att, key: key.var, groups }))
}

fn others(rels: u64, [a, b]: [i32; 2]) -> Result<u64, SiftError> {
    bms_del(bms_del(bms_copy(rels)?, a)?, b)
}

/// A readable table whose filters have no volatile function and no subplan.
fn is_quiet_table(root: PlanRootOpt<'_>, rti: i32) -> Result<bool, SiftError> {
    let rel = opt_abi(sys_ref(root).and_then(|root| root.rel(rti as u32))).as_ptr();
    if !plain_relation(root, opt_abi(sys_ref(root).and_then(|root| root.rel(rti as u32))))
        || scope_pg::relation_shape(planner_node(&rel)).3 == 0
        || nodes::rel_security_ok(crate::plan::pb::sys_ref(root), crate::pg::planner_node(&rel))? == 0
    {
        return Ok(false);
    }
    for filter in list_ptrs(scope_pg::relation_base(planner_node(&rel)).1) {
        let clause = u2p(nodes::restrict_info_fields(filter)?.0);
        if nodes::volatile(clause)? != 0 || nodes::subplans(clause)? != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn column(expr: u64) -> Result<Option<KeyColumn>, SiftError> {
    let var = nodes::plain_var(u2p(expr))?;
    if var == 0 {
        return Ok(None);
    }
    let [rel, att, _, nulled_by] = scope_pg::variable(var, 0)?;
    Ok((bms_count(nulled_by)? == 0).then_some(KeyColumn { var, rel: rel as i32, att: att as i16 }))
}

/// The `GROUP BY` expressions on `rels`. `None` when one of them cannot be a key of the plan.
fn key_groups(root: PlanRootOpt<'_>, rels: u64) -> Result<Option<u64>, SiftError> {
    let (query, _, clauses, _) = scope_pg::planner_query(crate::plan::pb::sys_ref(root));
    let targets = scope_pg::query_shape(query)[3];
    let mut groups = 0;
    for clause in list_ptrs(p2u(clauses.as_ptr())) {
        let expr = cat::sort_expression(clause, targets)?;
        let read = nodes::varnos(crate::plan::pb::sys_ref(root), p2u(expr))?;
        if !bms_overlap(read, rels)? {
            continue;
        }
        if !bms_is_subset(read, rels)?
            || nodes::node_quiet(p2u(expr))? == 0
            || !expr_hashable_det(crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::Node>(&expr)))?
        {
            return Ok(None);
        }
        if !list_member(groups, p2u(expr))? {
            groups = lappend(groups, p2u(expr))?;
        }
    }
    Ok(Some(groups))
}

/// `expr` reads a column of `rels` outside the expressions of `groups`.
fn reads_ungrouped(root: PlanRootOpt<'_>, rels: u64, groups: u64, expr: u64) -> Result<bool, SiftError> {
    let read = nodes::varnos(crate::plan::pb::sys_ref(root), expr)?;
    if !bms_overlap(read, rels)? {
        return Ok(false);
    }
    let kind = tag(expr)?;
    if kind == ST_AGGREF {
        return Ok(true);
    }
    if kind != ST_LIST && bms_is_subset(read, rels)? {
        return Ok(!list_member(groups, expr)? || nodes::node_quiet(expr)? == 0);
    }
    for part in list_ptrs(cat::walk_expr_children(expr)?) {
        if reads_ungrouped(root, rels, groups, part)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn compile(
    plan: &mut ScopePlan<'_>,
    side: &KeySide,
    extra: crate::plan::scope::pg_leaf::GroupExtra<'_>,
    out_rel: crate::pg::NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let root = plan.root.as_ptr().cast();
    let [rel, att, ..] = scope_pg::variable(side.key, 0)?;
    let [key_type, typmod, collation, _] = scope_pg::variable(side.key, 1)?;
    let key_rel = if bms_count(side.rels)? == 1 {
        plan.root.rel(rel as u32)
    } else {
        unsafe { PgRef::from_raw(cat::join_rel(root, u2p(side.rels))?.cast()) }
    };
    let Some(key_rel) = key_rel.filter(|r| r.cheapest_total_path().is_some()) else {
        return Ok(false);
    };
    let target = planner::empty_target()?;
    planner::add_to_target(target, cat::make_var(rel, key_type, typmod, collation, att)?)?;
    for group in list_ptrs(side.groups) {
        planner::add_to_target(target, unsafe { planner::live(crate::pg::node_ptr(copy_obj(group)?))? })?;
    }
    plan.key_rel_group_exprs = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(u2p(side.groups)) };
    plan.key_path = Some(cat::project_path(plan.root, key_rel, target)?);
    if !compile_summary(plan, extra, out_rel)? {
        return Ok(false);
    }
    let spec = &mut plan.spec;
    let same_type = key_type as u32 == spec.key_type || (is_int_type(key_type as u32) && is_int_type(spec.key_type));
    let one_key_per_month = spec.by_month && !spec.by_key && spec.nkey_rel_groups <= 0;
    let fits = same_type && !(one_key_per_month && spec.key_given && spec.key_array) && !plan.semi && !plan.once;
    plan.spec.key_rel = true;
    Ok(fits && pairs_col(plan, side.pairs_column) == plan.leg.key && key_count_ok(plan, 1)?)
}
