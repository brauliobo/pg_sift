//! Reads the query of a scope plan as a scan of its facts, for the periods that no summary answers.
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::cte::cols_api;
use crate::plan::host::inspect;
use crate::plan::ir::extract_grain::sift_agg_compile_fact_source;
use crate::plan::pb::core::group_exprs_of_rs;
use crate::plan::rewrites::partition::table_attnos;
use crate::plan::scope::pg_leaf::pg_alloc_typed;
use crate::plan::unnest::exists::plan::{sift_agg_unnest_exists_seed, unnest_exists_compile_inner};
use crate::plan::unnest::plan::sift_agg_unnest_match_type;
use core::ptr;
use sift_abi::{PgGroupPathExtra, PgNode};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;

pub fn compile_facts(
    plan: &mut ScopePlan<'_>,
    extra: *mut PgGroupPathExtra,
    out: *mut PgNode,
) -> Result<bool, SiftError> {
    let part = plan.leaf.filter(|_| plan.spec.is_table);
    let columns = part.map(|leaf| table_attnos(plan.root, leaf, plan.fact)).transpose()?;
    let facts: *mut CAggPlan = pg_alloc_typed(1, false)?;
    // SAFETY: the new plan is in the memory of the planner, and only this function uses it.
    unsafe {
        let start = || {
            facts.write(CAggPlan::new_zeroed());
            (*facts).root = plan.root.as_ptr().cast();
            (*facts).rel = plan.fact.as_ptr().cast();
            (*facts).out = out.cast();
            (*facts).relid = plan.spec.relid;
            (*facts).index = plan.index.map_or(ptr::null_mut(), |index| index.as_ptr().cast());
            (*facts).tab_att = columns.unwrap_or_default();
        };
        start();
        let irel = plan.irel;
        let mut found = guard(|| sift_agg_compile_fact_source(facts.cast(), extra.cast(), irel.cast()))?;
        let member_type = inspect::relation_attr(irel.cast(), i64::from(plan.spec.member_col)).ty as u32;
        if !found && !plan.spec.by_key && guard(|| sift_agg_unnest_match_type(member_type))? {
            start();
            let bound = if plan.index.is_some() {
                cols_api::plan_index_rs(facts.cast(), irel.cast())?;
                true
            } else {
                cols_api::plan_table_rs(facts.cast(), plan.spec.relid)?
            };
            let documents = (*facts).ops.cast::<CSiftStoreOps>().as_ref().and_then(|ops| ops.jsonb.as_ref());
            found = bound
                && documents.is_some_and(|documents| documents.unnest_run.is_some())
                && guard(|| sift_agg_unnest_exists_seed(facts, extra.cast()))?
                && (*(*facts).spec.ext).test_inits.is_null()
                && {
                    let groups = group_exprs_of_rs(plan.root.as_ptr().cast())?;
                    unnest_exists_compile_inner(&mut *facts, extra.cast(), groups)?
                };
        }
        let spec = &mut (*facts).spec;
        if !found || (columns.is_some() && !crate::ile::host_spec::sift_agg_spec_renames(spec)?) {
            return Ok(false);
        }
        plan.fact_tlist = (*facts).scan_tlist;
        plan.scan_top = *ptr::from_ref(spec).cast();
        plan.scan_spec = plan.scan_top;
        if let Some(columns) = columns {
            let is_table = true;
            spec.nparts = 1;
            spec.part_is_table = (&raw const is_table).cast_mut();
            spec.part_ncols = plan.fact.max_attr().into();
            spec.part_attno = columns.cast_mut();
            let spec = ptr::from_ref(spec);
            plan.scan_spec = *guard(|| crate::ile::host_spec::sift_agg_spec_of_source(spec, 0))?.cast();
            plan.scan_spec.nparts = 0;
        }
    }
    Ok(true)
}
