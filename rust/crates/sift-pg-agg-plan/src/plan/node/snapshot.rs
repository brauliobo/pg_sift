use crate::plan::node::ca::{self, Request};
use crate::plan::node::direct;
use sift_host::SiftError;
type Ptr = *mut sift_abi::PgNode;
pub(crate) fn plan_state(state: Ptr, scan: bool) -> Result<ca::Planstate, SiftError> {
    ca::Planstate {
        state,
        scan,
        ..Default::default()
    }
    .run()
}
pub(crate) fn scan_state(state: Ptr, keys: Ptr) -> Result<ca::Children, SiftError> {
    ca::Children {
        oid0: 1,
        state,
        keys,
        ..Default::default()
    }
    .run()
}
pub(crate) fn plan_tree(plan: Ptr, statement: Ptr) -> Result<ca::Plan, SiftError> {
    ca::Plan {
        plan,
        external_params: statement,
        ..Default::default()
    }
    .run()
}
pub(crate) fn plan_details(plan: Ptr) -> Result<ca::Join, SiftError> {
    ca::Join {
        oid0: 1,
        plan,
        ..Default::default()
    }
    .run()
}
pub(crate) fn sort_keys(plan: Ptr, ordering: bool) -> Result<ca::Ordering, SiftError> {
    ca::Ordering {
        plan,
        ordering,
        ..Default::default()
    }
    .run()
}
pub(crate) fn subplan(
    statement: Ptr,
    subplan: Ptr,
    relation: u32,
) -> Result<ca::Statement, SiftError> {
    ca::Statement {
        statement,
        subplan,
        relation,
        ..Default::default()
    }
    .run()
}
pub(crate) fn expression(node: Ptr) -> Result<ca::Restriction, SiftError> {
    ca::Restriction {
        node,
        ..Default::default()
    }
    .run()
}
pub(crate) fn scan_node(state: Ptr) -> Result<ca::State, SiftError> {
    ca::State {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn aggregate(state: Ptr) -> Result<ca::Execution, SiftError> {
    ca::Execution {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn run_state(state: Ptr) -> Result<ca::Outputs, SiftError> {
    ca::Outputs {
        index0: 1,
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn take_contexts(state: Ptr) -> Result<(Ptr, Ptr), SiftError> {
    ca::release_contexts(state)
}
pub(crate) fn runtime_keys(state: Ptr) -> Result<ca::Keys, SiftError> {
    ca::Keys {
        index0: 3,
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn source_keys(state: Ptr, index: i32) -> Result<(Ptr, i32), SiftError> {
    ca::source_info(state, index)
}
pub(crate) fn fetch_state(state: Ptr) -> Result<ca::Skipped, SiftError> {
    ca::Skipped {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn result_slot(state: Ptr, slot: Ptr) -> Result<ca::Values, SiftError> {
    ca::Values {
        state,
        slot,
        ..Default::default()
    }
    .run()
}
pub(crate) fn run_stats(state: Ptr) -> Result<(bool, Ptr), SiftError> {
    ca::run_done(state)
}
pub(crate) fn walk_state(state: Ptr, mode: u32) -> Result<(Ptr, u64), SiftError> {
    ca::walk(state, mode)
}
pub(crate) fn calendar(expression: Ptr) -> Result<(i64, Ptr, Ptr), SiftError> {
    ca::step(false, expression)
}
pub(crate) fn lookup_reads(state: Ptr) -> Result<(u64, u64, u64, u64), SiftError> {
    ca::lookup_reads(state)
}
pub(crate) struct StarBudget {
    pub(crate) one_pass: bool,
}
pub(crate) fn star_budget(state: Ptr, budget: Ptr) -> Result<StarBudget, SiftError> {
    Ok(StarBudget {
        one_pass: direct::star_set_budget_one_pass(state, budget)?,
    })
}
pub(crate) struct ParallelAttached {
    pub(crate) attached: bool,
}
pub(crate) fn parallel_attached(state: Ptr) -> Result<ParallelAttached, SiftError> {
    Ok(ParallelAttached {
        attached: direct::par_attached(state)?,
    })
}
pub(crate) fn path_avgs(state: Ptr, estate: Ptr) -> Result<bool, SiftError> {
    ca::retain(false, state, estate, core::ptr::null_mut())
}
pub(crate) fn next_batch(state: Ptr, slot: Ptr) -> Result<bool, SiftError> {
    ca::next_row_op(false, false, state, slot)
}
pub(crate) fn next_ordered(state: Ptr, slot: Ptr) -> Result<bool, SiftError> {
    ca::order_op(false, false, state, slot)
}
pub(crate) fn fallback_slot(state: Ptr) -> Result<Ptr, SiftError> {
    ca::fallback_slot(state)
}
pub(crate) fn parallel_estimate(state: Ptr, context: Ptr) -> Result<u64, SiftError> {
    ca::estimate(state, context)
}
pub(crate) fn fuse_lead(state: Ptr, estate: Ptr) -> Result<Ptr, SiftError> {
    ca::fuse_lead(state, estate)
}
pub(crate) fn row_limits(state: Ptr) -> Result<(i64, u32), SiftError> {
    ca::bounds(state)
}
pub(crate) struct PartsSignature {
    pub(crate) signature: u64,
}
pub(crate) fn parts_signature(state: Ptr) -> Result<PartsSignature, SiftError> {
    Ok(PartsSignature {
        signature: direct::fuse_parts_sig(state)?,
    })
}
pub(crate) struct RowAvailability {
    pub(crate) found: bool,
}
pub(crate) fn next_row(state: Ptr) -> Result<RowAvailability, SiftError> {
    Ok(RowAvailability {
        found: direct::rows_next(state)?.is_some(),
    })
}
pub(crate) struct CohortState {
    pub(crate) budget: Ptr,
    pub(crate) arms: i32,
    pub(crate) unnest: bool,
}
pub(crate) fn cohort_state(state: Ptr, cohort: Ptr) -> Result<CohortState, SiftError> {
    let (budget, arms, unnest) = direct::cohort_info(state, cohort);
    Ok(CohortState {
        budget,
        arms,
        unnest,
    })
}
pub(crate) struct StarCounts {
    pub(crate) passes: u32,
    pub(crate) shared: u32,
}
pub(crate) fn star_counts(state: Ptr) -> Result<StarCounts, SiftError> {
    let (passes, shared) = direct::star_cache(state)?;
    Ok(StarCounts { passes, shared })
}
pub(crate) fn fuse_check(state: Ptr) -> Result<(bool, u32), SiftError> {
    ca::allowed(state)
}
pub(crate) fn custom_scan(state: Ptr) -> Result<(Ptr, Ptr, Ptr), SiftError> {
    let (_, rewritten, targets, children) =
        ca::custom_op(false, false, false, false, state, core::ptr::null_mut())?;
    Ok((rewritten, targets, children))
}
pub(crate) fn clear_store(store: Ptr) -> Result<(), SiftError> {
    direct::tuplestore_clear_store(store)
}
pub(crate) fn end_store(store: Ptr) -> Result<(), SiftError> {
    direct::tuplestore_end_store(store)
}
pub(crate) fn reset_expr_cache(expression: Ptr) -> Result<(), SiftError> {
    direct::pgexpr_reset_cache(expression)
}
pub(crate) fn reset_key(expression: Ptr) -> Result<(), SiftError> {
    direct::key_expr_reset(expression)
}
pub(crate) fn hold_pairs(aggregate: Ptr, held: Ptr) -> Result<(), SiftError> {
    ca::gen_info(false, 3, aggregate, held, 0)?;
    Ok(())
}
pub(crate) fn enter_sources(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    ca::enter_source(false, state, estate)
}
pub(crate) fn new_rows(state: Ptr) -> Result<(), SiftError> {
    ca::rows_op(false, false, state)
}
pub(crate) fn new_batch(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    ca::row_batch(state, estate)
}
pub(crate) fn clear_star(state: Ptr) -> Result<(), SiftError> {
    ca::bind_star(false, state, core::ptr::null_mut())
}
pub(crate) fn scan(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    ca::finish_scan(false, state, estate)
}
pub(crate) fn order_sweep(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    ca::topk_op(false, state, estate)
}
pub(crate) fn end_batch(state: Ptr) -> Result<(), SiftError> {
    ca::end_scan(false, false, state)
}
pub(crate) fn parallel_summary(state: Ptr, summary: Ptr) -> Result<(), SiftError> {
    direct::par_summary(state, summary)
}
pub(crate) fn end_gpu(state: Ptr) -> Result<(), SiftError> {
    direct::gpu_end(state)
}
pub(crate) fn set_keys_context(state: Ptr, context: Ptr) -> Result<(), SiftError> {
    ca::set_keys_ctx(state, context)
}
pub(crate) fn mark_entered(state: Ptr) -> Result<(), SiftError> {
    ca::mark_entered(state)
}
pub(crate) fn reset_run(state: Ptr) -> Result<(), SiftError> {
    ca::clear_state(state)
}
pub(crate) fn clear_deferred(state: Ptr) -> Result<(), SiftError> {
    ca::mark_deferred(state)
}
pub(crate) fn mark_cohort_run(_state: Ptr, cohort: Ptr) -> Result<(), SiftError> {
    direct::cohort_mark_ran(cohort);
    Ok(())
}
