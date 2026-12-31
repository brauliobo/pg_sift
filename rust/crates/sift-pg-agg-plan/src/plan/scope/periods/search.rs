//! A summarized table joined with its members and a list of periods.

use crate::plan::scope::matching::pairs::joined_pairs;
use crate::plan::scope::periods::rows::{is_unfiltered, values_rows};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_add, bms_is_subset, bms_members, bms_singleton, init_aux_scope_plan, list_make1, list_ptrs, p2u,
    rel_at,
};
use crate::plan::scope::plan_driver::sift_agg_scope_compile_summary_rel;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::fact_ok;
use sift_abi::PgNode;
use sift_host::SiftError;

/// Adds the paths of a summary that answers a join of three relations, one of them a list of periods.
pub fn try_periods(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    // SAFETY: the caller keeps the join description alive.
    let semi = unsafe { &*tc.semi };
    let [joins, outer, ..] = scope_pg::join_summary(tc.root.cast())?;
    let rels: Vec<i32> = bms_members(p2u(semi.rels)).collect();
    if rels.len() != 3 || joins > 1 + u64::from(semi.folded != 0) || outer != 0 {
        return Ok(false);
    }
    let mut period_rel = None;
    for (at, &rti) in rels.iter().enumerate() {
        let rel = rel_at(tc.root.cast(), rti)?;
        if !rel.is_null() && values_rows(tc.root, rel)?.is_some() {
            period_rel = Some((at, rel));
            break;
        }
    }
    let Some((at, period_rel)) = period_rel else {
        return Ok(false);
    };
    if !is_unfiltered(period_rel)? {
        return Ok(false);
    }
    let (a, b) = (rels[usize::from(at == 0)], rels[if at == 2 { 1 } else { 2 }]);
    Ok(try_pair(tc, period_rel, a, b)? || try_pair(tc, period_rel, b, a)?)
}

fn try_pair(tc: &TryAuxCtx, period_rel: *mut PgNode, fact: i32, pairs: i32) -> Result<bool, SiftError> {
    let mut plan = init_aux_scope_plan(tc, fact, pairs, false)?;
    plan.period_rel = period_rel.cast();
    if plan.fact.is_null() || plan.pairs.is_null() || !fact_ok(tc.root, plan.fact.cast())? {
        return Ok(false);
    }
    let conditions = scope_pg::relation_shape(plan.fact.cast())?.2;
    if conditions == 0 || scope_pg::relation_shape(plan.pairs.cast())?.2 != 0 {
        return Ok(false);
    }
    if !joined_pairs(&mut plan)? || plan.outer {
        return Ok(false);
    }
    let period = scope_pg::relation_base(period_rel)?.0 as i32;
    let joined = bms_add(p2u(bms_singleton(period)?), fact)?;
    for rinfo in list_ptrs(conditions) {
        if !bms_is_subset(nodes::restrict_info_fields(rinfo)?.2, joined)? {
            return Ok(false);
        }
    }
    // SAFETY: the plan has its relations, and the caller keeps the output relation alive.
    if !unsafe { sift_agg_scope_compile_summary_rel(&mut plan, tc.extra, tc.out) } {
        return Ok(false);
    }
    add_path_parts(list_make1(p2u(&raw const plan))?, tc.input_rel, tc.out, tc.extra)?;
    Ok(true)
}
