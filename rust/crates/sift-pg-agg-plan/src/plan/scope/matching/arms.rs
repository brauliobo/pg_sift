//! Sub-selects that list the members of a scope key through a second relation.

use super::{
    has_subplans, is_volatile, only_varno, plain_rel_rte, plain_select, pred_exact, range_entry_at, scope_quals,
    split_conditions,
};
use crate::plan::abi::scope::{CSiftScopeLeg, ScopePlan};
use crate::plan::consts::JOIN_INNER;
use crate::plan::scope::match_driver::match_two_paths;
use crate::plan::scope::periods::cover::table_col_is_unique;
use crate::plan::scope::periods::{is_int_eq_op, is_not_null, is_var_att};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    bms_free, bms_is_member, lappend, list_first, list_len, list_nth, list_ptrs, raw, rte_fetch, strip_relabel, tag,
};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_host::pg_consts::JOIN_SEMI;
use sift_vec::scope_plan::{ST_FROMEXPR, ST_JOINEXPR, ST_OPEXPR, ST_PARAM, ST_RTREF, ST_SUBLINK, ST_VAR};

const JOIN_HAS_ALIAS: u64 = 256;
const OF_ANY: u64 = sift_pg_sys::pg::SubLinkType::ANY_SUBLINK.0 as u64;
const FROM_SUBLINK: u64 = sift_pg_sys::pg::ParamKind::PARAM_SUBLINK.0 as u64;
/// Bits of the first word of [`scope_pg::range_entry`].
const ENTRY_CTE: u64 = 3;
const ENTRY_SELF_REFERENCE: u64 = 64;

/// The relations and conditions of a join tree of inner joins and at most one semi join.
#[derive(Debug, Default)]
struct JoinTree {
    rels: Vec<i32>,
    quals: Vec<u64>,
    semi: Option<i32>,
}

impl JoinTree {
    fn read(query: *mut PgNode, allow_semi: bool) -> Result<Option<Self>, SiftError> {
        let mut tree = Self::default();
        Ok(tree.add(scope_pg::query_shape(query)?[2], allow_semi)?.then_some(tree))
    }

    fn add(&mut self, node: u64, allow_semi: bool) -> Result<bool, SiftError> {
        match tag(node)? {
            ST_RTREF => self.rels.push(nodes::rangetblref_rtindex(node)? as i32),
            ST_FROMEXPR => {
                let (from, quals) = nodes::fromexpr_fromlist_fields(node)?;
                self.quals.extend(list_ptrs(scope_quals(quals)?));
                for item in list_ptrs(from) {
                    if !self.add(item, allow_semi)? {
                        return Ok(false);
                    }
                }
            }
            ST_JOINEXPR => return self.add_join(nodes::joinexpr_jointype_fields(node)?, allow_semi),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn add_join(&mut self, join: (u64, u64, u64, *mut PgNode), allow_semi: bool) -> Result<bool, SiftError> {
        let (kind, left, right, quals) = join;
        let semi = kind & 0xFF == JOIN_SEMI && allow_semi && self.semi.is_none();
        if kind & JOIN_HAS_ALIAS != 0 || !(semi || kind & 0xFF == JOIN_INNER) {
            return Ok(false);
        }
        self.quals.extend(list_ptrs(scope_quals(quals)?));
        let allow_semi = allow_semi && !semi;
        if !self.add(left, allow_semi)? {
            return Ok(false);
        }
        let outer = self.rels.len();
        if !self.add(right, allow_semi)? {
            return Ok(false);
        }
        if semi {
            let [inner] = self.rels[outer..] else { return Ok(false) };
            self.semi = Some(inner);
        }
        Ok(true)
    }
}

/// The expression of the only output column of `query`.
fn only_output(query: *mut PgNode) -> Result<Option<u64>, SiftError> {
    let outputs = scope_pg::query_shape(query)?[3];
    Ok(if list_len(outputs)? == 1 { Some(nodes::target_entry_fields(list_first(outputs)?)?.0) } else { None })
}

/// The relation and conditions of a plain select of column `att` of the table `table`.
fn single_column(query: *mut PgNode, table: u32, att: i16) -> Result<Option<(i32, Vec<u64>)>, SiftError> {
    if !plain_select(query, false, false)? {
        return Ok(None);
    }
    let (Some(output), Some(tree)) = (only_output(query)?, JoinTree::read(query, false)?) else {
        return Ok(None);
    };
    let [rel] = tree.rels[..] else { return Ok(None) };
    Ok((plain_rel_rte(query, rel, table)? && is_var_att(output, rel, att)?).then_some((rel, tree.quals)))
}

/// The outer side of `integer = ANY (sub-select)`, 0 when `sublink` is another form.
pub fn any_sublink_lhs(sublink: u64) -> Result<u64, SiftError> {
    let (kind, test, select) = nodes::sublink(sublink);
    if kind != OF_ANY || select.is_null() || tag(test)? != ST_OPEXPR || !is_int_eq_op(test)? {
        return Ok(0);
    }
    let args = nodes::op_expr_fields(test)?.0;
    let (left, right) = (strip_relabel(list_first(args)?)?, strip_relabel(list_nth(args, 1)?)?);
    for (output, outer) in [(right, left), (left, right)] {
        if output.0 == ST_PARAM && nodes::param_kind(output.1) == FROM_SUBLINK {
            return Ok(outer.1);
        }
    }
    Ok(0)
}

/// `clause` is the integer equality of two columns.
fn links(clause: u64, a: (i32, i16), b: (i32, i16)) -> Result<bool, SiftError> {
    if tag(clause)? != ST_OPEXPR || !is_int_eq_op(clause)? {
        return Ok(false);
    }
    let args = nodes::op_expr_fields(clause)?.0;
    let (left, right) = (list_first(args)?, list_nth(args, 1)?);
    let are =
        |a: (i32, i16), b: (i32, i16)| Ok::<_, SiftError>(is_var_att(left, a.0, a.1)? && is_var_att(right, b.0, b.1)?);
    Ok(are(a, b)? || are(b, a)?)
}

/// The two relations of an arm and the conditions on each, as lists.
#[derive(Debug, Default)]
struct Arm {
    via: i32,
    group: i32,
    on_via: u64,
    on_group: u64,
}

fn joined_arm(query: *mut PgNode, tree: &JoinTree, group: i32, leg: &CSiftScopeLeg) -> Result<Option<Arm>, SiftError> {
    let [first, second] = tree.rels[..] else { return Ok(None) };
    let mut arm = Arm { via: if first == group { second } else { first }, group, ..Arm::default() };
    if !plain_rel_rte(query, group, leg.rel)? {
        return Ok(None);
    }
    let mut joined = false;
    for &qual in &tree.quals {
        if tag(qual)? == ST_SUBLINK || has_subplans(qual)? {
            return Ok(None);
        }
        if links(qual, (group, leg.member), (arm.via, leg.via_join))? {
            joined = true;
        } else if is_not_null(qual, group, leg.member)?
            || is_not_null(qual, arm.via, leg.via_join)?
            || is_not_null(qual, arm.via, leg.via_member)?
        {
        } else if only_varno(qual, arm.via)? {
            arm.on_via = lappend(arm.on_via, qual)?;
        } else if only_varno(qual, group)? {
            arm.on_group = lappend(arm.on_group, qual)?;
        } else {
            return Ok(None);
        }
    }
    Ok(joined.then_some(arm))
}

fn filtered_arm(tree: &JoinTree, leg: &CSiftScopeLeg) -> Result<Option<Arm>, SiftError> {
    let [via] = tree.rels[..] else { return Ok(None) };
    let mut arm = Arm { via, ..Arm::default() };
    let mut sublink = None;
    for &qual in &tree.quals {
        if tag(qual)? == ST_SUBLINK {
            if sublink.replace(qual).is_some() {
                return Ok(None);
            }
        } else if is_not_null(qual, via, leg.via_join)? || is_not_null(qual, via, leg.via_member)? {
        } else if only_varno(qual, via)? && !has_subplans(qual)? {
            arm.on_via = lappend(arm.on_via, qual)?;
        } else {
            return Ok(None);
        }
    }
    let Some(sublink) = sublink else { return Ok(None) };
    if !is_var_att(any_sublink_lhs(sublink)?, via, leg.via_join)? {
        return Ok(None);
    }
    let select = nodes::sublink(sublink).2;
    if nodes::vars_at_level(select)? != 0 {
        return Ok(None);
    }
    let Some((group, quals)) = single_column(select, leg.rel, leg.member)? else { return Ok(None) };
    arm.group = group;
    for qual in quals {
        arm.on_group = lappend(arm.on_group, qual)?;
    }
    Ok(Some(arm))
}

/// The scope key of an arm that reads the relation of `leg` through a semi join or an `IN`.
pub fn nested_arm(query: *mut PgNode, leg: &CSiftScopeLeg) -> Result<Option<*mut PgNode>, SiftError> {
    if !plain_select(query, true, false)? {
        return Ok(None);
    }
    let (Some(output), Some(tree)) = (only_output(query)?, JoinTree::read(query, true)?) else {
        return Ok(None);
    };
    let arm = match tree.semi {
        Some(group) => joined_arm(query, &tree, group, leg)?,
        None => filtered_arm(&tree, leg)?,
    };
    let Some(arm) = arm else { return Ok(None) };
    if !plain_rel_rte(query, arm.via, leg.via_rel)? || !is_var_att(output, arm.via, leg.via_member)? {
        return Ok(None);
    }
    let Some(on_group) = split_conditions(arm.on_group, arm.group, leg.key, leg.member)? else { return Ok(None) };
    let exact = pred_exact(leg.pred.cast(), on_group.rest, arm.group, leg.member, 0, None, None)?
        && pred_exact(leg.via_pred.cast(), arm.on_via, arm.via, leg.via_join, leg.via_member, None, None)?;
    Ok(on_group.key.filter(|_| exact))
}

/// The pairs relation of `plan` when it reads a CTE without a filter of its own.
fn unfiltered_cte(plan: &ScopePlan<'_>) -> Result<bool, SiftError> {
    if plan.route || plan.spec.topk || plan.spec.scan || plan.outer || plan.pairs.is_none() || plan.pairs_raw.is_null()
    {
        return Ok(false);
    }
    let pairs = raw(plan.pairs);
    let (rti, filter, ..) = scope_pg::relation_base(pairs)?;
    let rte = scope_pg::range_entry(rte_fetch(plan.root.as_ptr().cast(), rti as u32)?)?.0;
    Ok(filter == 0
        && scope_pg::relation_shape(pairs)?.3 != 0
        && rte & 0xF == ENTRY_CTE
        && rte & ENTRY_SELF_REFERENCE == 0
        && nodes::rel_security_ok(plan.root.as_ptr().cast(), pairs)? != 0)
}

/// Matches a CTE that lists the rows of a table whose unique column is `IN` the members of a scope, and returns the
/// sub-select of the members.
pub fn match_mat_cte(
    plan: &mut ScopePlan<'_>,
    legs: &[CSiftScopeLeg; 2],
    count: i32,
) -> Result<Option<*mut PgNode>, SiftError> {
    if !unfiltered_cte(plan)? {
        return Ok(None);
    }
    let query: *mut PgNode = plan.pairs_raw.cast();
    if !plain_select(query, true, false)? || nodes::query_reads_rls(query)? != 0 {
        return Ok(None);
    }
    let Some(tree) = JoinTree::read(query, false)? else { return Ok(None) };
    let [dim] = tree.rels[..] else { return Ok(None) };
    if !plain_rel_rte(query, dim, 0)? {
        return Ok(None);
    }
    for &qual in &tree.quals {
        if is_volatile(qual)? || (tag(qual)? != ST_SUBLINK && has_subplans(qual)?) {
            return Ok(None);
        }
    }
    let outputs = scope_pg::query_shape(query)?[3];
    let table = scope_pg::range_relation(range_entry_at(query, dim)?)?.0 as u32;
    for (at, &qual) in tree.quals.iter().enumerate() {
        if tag(qual)? != ST_SUBLINK {
            continue;
        }
        let member = any_sublink_lhs(qual)?;
        if tag(member)? != ST_VAR {
            continue;
        }
        let att = scope_pg::variable(member, 0)?[1] as i16;
        if att <= 0 || !is_var_att(member, dim, att)? || !table_col_is_unique(table, att)? {
            continue;
        }
        let Some(column) = output_of(outputs, dim, att)? else { continue };
        let Some(members) = scope_members(nodes::sublink(qual).2, legs, count)? else { continue };
        let mut filtered = false;
        for (other, &filter) in tree.quals.iter().enumerate() {
            filtered |= other != at && !is_not_null(filter, dim, att)?;
        }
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
fn output_of(outputs: u64, rel: i32, att: i16) -> Result<Option<i16>, SiftError> {
    for item in list_ptrs(outputs) {
        if let Some((expr, number)) = nodes::returned_column(item)
            && is_var_att(expr, rel, att)?
        {
            return Ok(Some(number));
        }
    }
    Ok(None)
}

fn scope_members(select: *mut PgNode, legs: &[CSiftScopeLeg; 2], count: i32) -> Result<Option<*mut PgNode>, SiftError> {
    if nodes::vars_at_level(select)? != 0
        || scope_pg::query_features(select)?.0 & 8 != 0
        || nodes::query_reads_rls(select)? != 0
    {
        return Ok(None);
    }
    Ok(match count {
        1 => single_column(select, legs[0].rel, legs[0].member)?.map(|_| select),
        2 => match_two_paths(select, legs, true)?.ok().filter(|matched| !matched.is_null()),
        _ => None,
    })
}

/// Reads the members from the CTE when the query returns none of its columns.
fn cover_with_members(plan: &mut ScopePlan<'_>, member: u64, column: i16) -> Result<(), SiftError> {
    let (root, pairs) = (plan.root.as_ptr().cast(), raw(plan.pairs));
    let rti = scope_pg::relation_base(pairs)?.0;
    let used = nodes::varnos(root, scope_pg::query_shape(scope_pg::planner_query(root)?.0)?[3])?;
    let is_output = bms_is_member(rti as i32, used)?;
    bms_free(used)?;
    if is_output {
        return Ok(());
    }
    let [typid, typmod, collation, _] = scope_pg::variable(member, 1)?;
    let target = cat::empty_target()?;
    cat::add_column(target, cat::make_var(rti, typid, typmod, collation, column as u64)?)?;
    cat::cost_target(root, target)?;
    plan.member_cover_path = cat::project_path(root, pairs, scope_pg::relation_shape(pairs)?.3, target)?.cast();
    plan.spec.has_member_rel = true;
    Ok(())
}
