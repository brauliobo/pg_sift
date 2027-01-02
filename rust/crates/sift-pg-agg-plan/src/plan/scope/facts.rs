//! Reads the query of a scope plan as a scan of its facts, for the periods that no summary answers.
use crate::pg::{NodeOpt, opt_abi};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::cte::cols_api;
use crate::plan::host::inspect;
use crate::plan::ir::extract_grain::sift_agg_compile_fact_source;
use crate::plan::pb::core::group_exprs_of_rs;
use crate::plan::rewrites::partition::table_attnos;
use crate::plan::unnest::exists::plan::{unnest_exists_compile_inner, unnest_exists_seed_inner};
use crate::plan::unnest::plan::unnest_match_type_impl;
use core::ptr;

use sift_host::SiftError;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::abi::agg_types::CSiftAggPart;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;

pub fn compile_facts(
    plan: &mut ScopePlan<'_>,
    extra: crate::plan::scope::pg_leaf::GroupExtra<'_>,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let part = plan.leaf.filter(|_| plan.spec.is_table);
    let columns = part.map(|leaf| table_attnos(plan.root, leaf, plan.fact)).transpose()?.flatten();
    let tab_att = match columns.as_deref() {
        Some(attrs) => sift_pg_base::pg::mem::alloc_slice_current(attrs)?.cast_const(),
        None => ptr::null(),
    };
    let facts: *mut CAggPlan = sift_pg_base::pg::mem::alloc_typed(1, false)?;
    // SAFETY: the new plan is in the memory of the planner, and only this function uses it.
    unsafe {
        let start = || {
            facts.write(CAggPlan::new_zeroed());
            (*facts).root = plan.root.as_ptr().cast();
            (*facts).rel = plan.fact.as_ptr().cast();
            (*facts).out = out.as_ptr().cast();
            (*facts).relid = plan.spec.relid;
            (*facts).index = plan.index.map_or(ptr::null_mut(), |index| index.as_ptr().cast());
            (*facts).tab_att = tab_att;
        };
        start();
        let irel = plan.base_relation()?.as_ptr();
        let mut found = guard(|| sift_agg_compile_fact_source(facts.cast(), extra.as_ptr().cast(), irel.cast()))?;
        let member_type =
            inspect::relation_attr({ sift_pg_base::pg::planner::live(irel)? }, i64::from(plan.spec.member_col)).ty
                as u32;
        if !found && !plan.spec.by_key && unnest_match_type_impl(member_type)? {
            start();
            let bound = if plan.index.is_some() {
                cols_api::plan_index_rs(
                    &mut *facts.cast::<crate::plan::abi::rewrite::CAggPlan>(),
                    &*irel.cast::<sift_abi::HostRel>(),
                )?;
                true
            } else {
                cols_api::plan_table_rs(&mut *facts.cast::<crate::plan::abi::rewrite::CAggPlan>(), plan.spec.relid)?
            };
            let documents = (*facts).ops.cast::<CSiftStoreOps>().as_ref().and_then(|ops| ops.jsonb.as_ref());
            found = bound
                && documents.is_some_and(|documents| documents.unnest_run.is_some())
                && unnest_exists_seed_inner(&mut *facts, opt_abi(extra))?
                && (*facts).spec.ext.as_ref().is_none_or(|ext| ext.test_inits.is_null())
                && {
                    let groups = group_exprs_of_rs(crate::plan::pb::host_ref(Some(plan.root)))?.as_ptr().cast();
                    unnest_exists_compile_inner(&mut *facts, opt_abi(extra), PgRef::from_raw(groups))?
                };
        }
        let spec = &mut (*facts).spec;
        if !found || (part.is_some() && !crate::ile::host_spec::sift_agg_spec_renames(spec)?) {
            return Ok(false);
        }
        plan.fact_tlist = PgListRef::from_raw((*facts).scan_tlist.cast());
        plan.scan_top = *ptr::from_ref(spec).cast();
        plan.scan_spec = plan.scan_top;
        if part.is_some() {
            let part = [CSiftAggPart { relid: plan.spec.relid, is_table: true }];
            let mut mapped = *spec;
            mapped.parts = sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(&part)?.into_raw();
            let atts = columns.as_deref().unwrap_or_default();
            mapped.part_atts = sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(atts)?.into_raw();
            plan.scan_spec = *guard(|| crate::ile::host_spec::sift_agg_spec_of_source(&raw const mapped, 0))?.cast();
            plan.scan_spec.parts = CountedArray::default();
            plan.scan_spec.part_atts = CountedArray::default();
        }
    }
    Ok(true)
}
