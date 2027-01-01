//! Sub-selects that list the members of a scope key through a second relation.

use super::{
    Expr, Query, difference, exprs, is_column, join_clause, not_null, only_relation, plain_rel_rte, plain_select,
    range_entry_at, split_conditions, sys,
};
use crate::pg::planner_node;
use crate::plan::abi::scope::{CSiftScopeLeg, ScopePlan};
use crate::plan::scope::match_driver::match_two_paths;
use crate::plan::scope::periods::cover::table_col_is_unique;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{bms_free, bms_is_member, raw};
use sift_host::SiftError;
use sift_pg_base::pg::{borrow::PgRef, planner};

/// Bits of the first word of [`scope_pg::range_entry`].
const ENTRY_CTE: u64 = 3;
const ENTRY_SELF_REFERENCE: u64 = 64;

/// The relations and conditions of a join tree of inner joins and at most one semi join.
#[derive(Debug, Default)]
pub(super) struct JoinTree<'p> {
    pub(super) rels: Vec<i32>,
    pub(super) quals: Vec<Expr<'p>>,
    semi: Option<i32>,
}

impl<'p> JoinTree<'p> {
    pub(super) fn read(query: Query<'p>, allow_semi: bool) -> Option<Self> {
        let mut tree = Self::default();
        tree.add(query.jointree()?.node(), allow_semi).then_some(tree)
    }

    fn add(&mut self, node: Expr<'p>, allow_semi: bool) -> bool {
        if let Some(reference) = node.cast::<sys::RangeTblRef>() {
            self.rels.push(reference.rtindex());
            return true;
        }
        if let Some(from) = node.cast::<sys::FromExpr>() {
            self.quals.extend(from.quals().into_iter().flat_map(exprs::implicit_ands));
            return from.fromlist().iter().all(|entry| entry.is_some_and(|e| self.add(e, allow_semi)));
        }
        let Some(join) = node.cast::<sys::JoinExpr>() else { return false };
        let semi = join.jointype() == sys::JoinType::JOIN_SEMI && allow_semi && self.semi.is_none();
        if join.alias().is_some() || (!semi && join.jointype() != sys::JoinType::JOIN_INNER) {
            return false;
        }
        self.quals.extend(join.quals().into_iter().flat_map(exprs::implicit_ands));
        let allow_semi = allow_semi && !semi;
        if !join.larg().is_some_and(|left| self.add(left, allow_semi)) {
            return false;
        }
        let outer = self.rels.len();
        if !join.rarg().is_some_and(|right| self.add(right, allow_semi)) {
            return false;
        }
        if semi {
            let [inner] = self.rels[outer..] else { return false };
            self.semi = Some(inner);
        }
        true
    }
}

fn only_output(query: Query<'_>) -> Option<Expr<'_>> {
    let outputs = query.target_list();
    if outputs.len() != 1 {
        return None;
    }
    outputs.get(0)?.cast::<sys::TargetEntry>()?.expr()
}

fn single_column(query: Query<'_>, table: u32, att: i16) -> Result<Option<(i32, Vec<Expr<'_>>)>, SiftError> {
    if !plain_select(query, false, false) {
        return Ok(None);
    }
    let (Some(output), Some(tree)) = (only_output(query), JoinTree::read(query, false)) else { return Ok(None) };
    let [rel] = tree.rels[..] else { return Ok(None) };
    Ok((plain_rel_rte(query, rel, table)? && is_column(output, rel, att)).then_some((rel, tree.quals)))
}

#[derive(Debug, Default)]
struct Arm<'p> {
    via: i32,
    group: i32,
    on_via: Vec<Expr<'p>>,
    on_group: Vec<Expr<'p>>,
}

fn joined_arm<'p>(
    query: Query<'p>,
    tree: &JoinTree<'p>,
    group: i32,
    leg: &CSiftScopeLeg,
) -> Result<Option<Arm<'p>>, SiftError> {
    let [first, second] = tree.rels[..] else { return Ok(None) };
    let via = if first == group { second } else { first };
    if !plain_rel_rte(query, group, leg.rel)? {
        return Ok(None);
    }
    let mut arm = Arm { via, group, ..Arm::default() };
    let mut joined = false;
    for &q in &tree.quals {
        if q.cast::<sys::SubLink>().is_some() || planner::has_subplans(Some(q))? {
            return Ok(None);
        }
        if join_clause(q, group, leg.member, via, leg.via_join)? {
            joined = true
        } else if not_null(q, group, leg.member) || not_null(q, via, leg.via_join) || not_null(q, via, leg.via_member) {
            continue;
        } else if only_relation(q, via)? {
            arm.on_via.push(q)
        } else if only_relation(q, group)? {
            arm.on_group.push(q)
        } else {
            return Ok(None);
        }
    }
    Ok(joined.then_some(arm))
}

fn filtered_arm<'p>(tree: &JoinTree<'p>, leg: &CSiftScopeLeg) -> Result<Option<Arm<'p>>, SiftError> {
    let [via] = tree.rels[..] else { return Ok(None) };
    let mut on_via = Vec::new();
    let mut sublink = None;
    for &q in &tree.quals {
        if let Some(link) = q.cast::<sys::SubLink>() {
            if sublink.replace(link).is_some() {
                return Ok(None);
            }
        } else if not_null(q, via, leg.via_join) || not_null(q, via, leg.via_member) {
            continue;
        } else if only_relation(q, via)? && !planner::has_subplans(Some(q))? {
            on_via.push(q)
        } else {
            return Ok(None);
        }
    }
    let Some(link) = sublink else { return Ok(None) };
    let Some(lhs) = crate::plan::scope::keys_cube::keys::any_sublink_lhs(link)? else { return Ok(None) };
    if !is_column(lhs, via, leg.via_join) {
        return Ok(None);
    }
    let Some(select) = link.subselect().and_then(PgRef::cast::<sys::Query>) else { return Ok(None) };
    if nodes::vars_at_level(crate::pg::planner_node(&select.as_ptr().cast()))? != 0 {
        return Ok(None);
    }
    let Some((group, on_group)) = single_column(select, leg.rel, leg.member)? else { return Ok(None) };
    Ok(Some(Arm { group, on_group, via, on_via }))
}

pub(super) fn nested_arm<'p>(query: Query<'p>, leg: &CSiftScopeLeg) -> Result<Option<Expr<'p>>, SiftError> {
    if !plain_select(query, true, false) {
        return Ok(None);
    }
    let (Some(output), Some(tree)) = (only_output(query), JoinTree::read(query, true)) else { return Ok(None) };
    let arm = match tree.semi {
        Some(group) => joined_arm(query, &tree, group, leg)?,
        None => filtered_arm(&tree, leg)?,
    };
    let Some(arm) = arm else { return Ok(None) };
    if !plain_rel_rte(query, arm.via, leg.via_rel)? || !is_column(output, arm.via, leg.via_member) {
        return Ok(None);
    }
    let Some(on_group) = split_conditions(&arm.on_group, arm.group, leg.key, leg.member)? else { return Ok(None) };
    let exact = difference(leg.predicates(), &on_group.rest, arm.group, leg.member, 0)?.is_none()
        && difference(leg.via_predicates(), &arm.on_via, arm.via, leg.via_join, leg.via_member)?.is_none();
    Ok(on_group.key.filter(|_| exact))
}

/// The pairs relation of `plan` when it reads a CTE without a filter of its own.
fn unfiltered_cte(plan: &ScopePlan<'_>) -> Result<bool, SiftError> {
    if plan.route || plan.spec.topk || plan.spec.scan || plan.outer || plan.pairs.is_none() || plan.pairs_raw.is_none()
    {
        return Ok(false);
    }
    let pairs = raw(plan.pairs);
    let (rti, filter, ..) = scope_pg::relation_base(planner_node(&pairs));
    let rte = scope_pg::range_entry(plan.root.rte(rti as u32)).0;
    Ok(filter == 0
        && scope_pg::relation_shape(planner_node(&pairs)).3 != 0
        && rte & 0xF == ENTRY_CTE
        && rte & ENTRY_SELF_REFERENCE == 0
        && nodes::rel_security_ok(Some(plan.root), crate::pg::planner_node(&pairs))? != 0)
}

/// Matches a CTE that lists the rows of a table whose unique column is `IN` the members of a scope, and returns the
/// sub-select of the members.
pub fn match_mat_cte<'p>(
    plan: &mut ScopePlan<'p>,
    legs: &[CSiftScopeLeg; 2],
    count: i32,
) -> Result<Option<Query<'p>>, SiftError> {
    if !unfiltered_cte(plan)? {
        return Ok(None);
    }
    let Some(query) = plan.pairs_raw else { return Ok(None) };
    if !plain_select(query, true, false) || nodes::query_reads_rls(Some(query))? != 0 {
        return Ok(None);
    }
    let Some(tree) = JoinTree::read(query, false) else { return Ok(None) };
    let [dim] = tree.rels[..] else { return Ok(None) };
    if !plain_rel_rte(query, dim, 0)? {
        return Ok(None);
    }
    for &node in &tree.quals {
        if planner::is_volatile(Some(node))?
            || (node.cast::<sys::SubLink>().is_none() && planner::has_subplans(Some(node))?)
        {
            return Ok(None);
        }
    }
    let outputs = query.target_list();
    let Some(table) = range_entry_at(query, dim).map(|r| r.relid()) else { return Ok(None) };
    for (at, &node) in tree.quals.iter().enumerate() {
        let Some(link) = node.cast::<sys::SubLink>() else { continue };
        let Some(member) =
            crate::plan::scope::keys_cube::keys::any_sublink_lhs(link)?.and_then(PgRef::cast::<sys::Var>)
        else {
            continue;
        };
        let att = member.varattno();
        if att <= 0 || !is_column(member.node(), dim, att) || !table_col_is_unique(table, att)? {
            continue;
        }
        let Some(column) = output_of(outputs, dim, att) else { continue };
        let Some(select) = link.subselect().and_then(PgRef::cast::<sys::Query>) else { continue };
        let Some(members) = scope_members(select, legs, count)? else { continue };
        let filtered = tree.quals.iter().enumerate().any(|(other, &filter)| other != at && !not_null(filter, dim, att));
        plan.pairs_member_att = column;
        plan.once = true;
        if !filtered {
            cover_with_members(plan, member, column)?;
        }
        return Ok(Some(members));
    }
    Ok(None)
}

/// The number of the output column that is column `att` of `rel`.
fn output_of(outputs: sift_pg_base::pg::borrow::PgListRef<'_, sys::Node>, rel: i32, att: i16) -> Option<i16> {
    outputs
        .of::<sys::TargetEntry>()
        .find(|entry| !entry.resjunk() && entry.expr().is_some_and(|expr| is_column(expr, rel, att)))
        .map(|entry| entry.resno())
}

fn scope_members<'p>(select: Query<'p>, legs: &[CSiftScopeLeg; 2], count: i32) -> Result<Option<Query<'p>>, SiftError> {
    let raw = select.as_ptr().cast();
    if nodes::vars_at_level(crate::pg::planner_node(&raw))? != 0
        || select.has_row_security()
        || nodes::query_reads_rls(crate::pg::planner_node(&raw))? != 0
    {
        return Ok(None);
    }
    Ok(match count {
        1 => single_column(select, legs[0].rel, legs[0].member)?.map(|_| select),
        2 => match_two_paths(select, legs, true)?.ok(),
        _ => None,
    })
}

/// Reads the members from the CTE when the query returns none of its columns.
fn cover_with_members(plan: &mut ScopePlan<'_>, member: PgRef<'_, sys::Var>, column: i16) -> Result<(), SiftError> {
    let root = plan.root.as_ptr().cast();
    let pairs = plan.pairs.ok_or_else(|| SiftError::invariant("scope member projection lacks its relation"))?;
    let rti = u64::from(pairs.relid());
    let used = nodes::varnos(
        crate::pg::planner_node(&root),
        scope_pg::query_shape(scope_pg::planner_query(planner_node(&root)).0)[3],
    )?;
    let is_output = bms_is_member(rti as i32, used)?;
    bms_free(used)?;
    if is_output {
        return Ok(());
    }
    let (typid, typmod, collation) =
        (u64::from(member.vartype()), member.vartypmod() as u64, u64::from(member.varcollid()));
    let target = planner::empty_target()?;
    planner::add_to_target(target, cat::make_var(rti, typid, typmod, collation, column as u64)?)?;
    plan.member_cover_path = Some(cat::project_path(plan.root, pairs, target)?);
    plan.spec.has_member_rel = true;
    Ok(())
}
