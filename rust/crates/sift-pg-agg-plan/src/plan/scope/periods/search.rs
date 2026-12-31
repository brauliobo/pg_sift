//! A summarized table joined with its members and a list of periods.

use crate::plan::scope::matching::pairs::joined_pairs;
use crate::plan::scope::periods::rows::PlannedRel;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_add, bms_is_subset, bms_singleton, init_aux_scope_plan, list_ptrs, p2u, raw, rel_at, relids,
};
use crate::plan::scope::plan_driver::compile_summary;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::fact_ok;
use core::slice;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;

/// Adds the paths of a summary that answers a join of three relations, one of them a list of periods.
pub fn try_periods(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    let semi = tc.semi;
    let [joins, outer, ..] = scope_pg::join_summary(tc.query.root().as_ptr().cast())?;
    let rels: Vec<i32> = relids(semi.rels.cast()).collect();
    if rels.len() != 3 || joins > 1 + u64::from(semi.folded != 0) || outer != 0 {
        return Ok(false);
    }
    let mut period_rel = None;
    for (at, &rti) in rels.iter().enumerate() {
        let rel =
            PlannedRel { root: tc.query.root().as_ptr().cast(), rel: rel_at(tc.query.root().as_ptr().cast(), rti)? };
        if !rel.rel.is_null() && rel.values_rows()?.is_some() {
            period_rel = Some((at, rel));
            break;
        }
    }
    let Some((at, period_rel)) = period_rel else {
        return Ok(false);
    };
    if !period_rel.is_unfiltered()? {
        return Ok(false);
    }
    let (a, b) = (rels[usize::from(at == 0)], rels[if at == 2 { 1 } else { 2 }]);
    Ok(try_pair(tc, period_rel, a, b)? || try_pair(tc, period_rel, b, a)?)
}

fn try_pair(tc: &TryAuxCtx<'_>, period_rel: PlannedRel, fact: i32, pairs: i32) -> Result<bool, SiftError> {
    let Some(mut plan) = init_aux_scope_plan(tc, fact, pairs, false) else {
        return Ok(false);
    };
    // SAFETY: the relation is one of the query of `tc`.
    plan.period_rel = unsafe { PgRef::from_raw(period_rel.rel.cast()) };
    if !fact_ok(tc.query.root().as_ptr().cast(), plan.fact.as_ptr().cast())? {
        return Ok(false);
    }
    let conditions = scope_pg::relation_shape(plan.fact.as_ptr().cast())?.2;
    if conditions == 0 || scope_pg::relation_shape(raw(plan.pairs))?.2 != 0 {
        return Ok(false);
    }
    if !joined_pairs(&mut plan)? || plan.outer {
        return Ok(false);
    }
    let period = scope_pg::relation_base(period_rel.rel)?.0 as i32;
    let joined = bms_add(p2u(bms_singleton(period)?), fact)?;
    for rinfo in list_ptrs(conditions) {
        if !bms_is_subset(nodes::restrict_info_fields(rinfo)?.2, joined)? {
            return Ok(false);
        }
    }
    if !compile_summary(&mut plan, tc.extra, tc.out)? {
        return Ok(false);
    }
    add_path_parts(slice::from_mut(&mut *plan), tc.input_rel.as_ptr().cast(), tc.out, tc.extra)?;
    Ok(true)
}
