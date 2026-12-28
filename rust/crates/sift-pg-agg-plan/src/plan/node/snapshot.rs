use crate::plan::node::ca::{self, Request};
use sift_host::SiftError;
type Ptr = *mut sift_abi::PgNode;
pub(crate) fn plan_state(state: Ptr, scan: bool) -> Result<ca::Planstate, SiftError> {
    sift_pg_base::req!(ca::Planstate; state, scan).run()
}
pub(crate) fn scan_state(state: Ptr, keys: Ptr) -> Result<ca::Children, SiftError> {
    sift_pg_base::req!(ca::Children; oid0: 1, state, keys).run()
}
pub(crate) fn plan_tree(plan: Ptr, statement: Ptr) -> Result<ca::Plan, SiftError> {
    sift_pg_base::req!(ca::Plan; plan, external_params: statement).run()
}
pub(crate) fn plan_details(plan: Ptr) -> Result<ca::Join, SiftError> {
    sift_pg_base::req!(ca::Join; oid0: 1, plan).run()
}
pub(crate) fn sort_keys(plan: Ptr, ordering: bool) -> Result<ca::Ordering, SiftError> {
    sift_pg_base::req!(ca::Ordering; plan, ordering).run()
}
pub(crate) fn subplan(
    statement: Ptr,
    subplan: Ptr,
    relation: u32,
) -> Result<ca::Statement, SiftError> {
    sift_pg_base::req!(ca::Statement; statement, subplan, relation).run()
}
pub(crate) fn expression(node: Ptr) -> Result<ca::Restriction, SiftError> {
    sift_pg_base::req!(ca::Restriction; node).run()
}
pub(crate) fn scan_node(state: Ptr) -> Result<ca::State, SiftError> {
    sift_pg_base::req!(ca::State; state).run()
}
pub(crate) fn aggregate(state: Ptr) -> Result<ca::Execution, SiftError> {
    sift_pg_base::req!(ca::Execution; state).run()
}
pub(crate) fn run_state(state: Ptr) -> Result<ca::Outputs, SiftError> {
    sift_pg_base::req!(ca::Outputs; index0: 1, state).run()
}
pub(crate) fn take_contexts(state: Ptr) -> Result<ca::Release, SiftError> {
    sift_pg_base::req!(ca::Release; state).run()
}
pub(crate) fn runtime_keys(state: Ptr) -> Result<ca::Keys, SiftError> {
    sift_pg_base::req!(ca::Keys; index0: 3, state).run()
}
pub(crate) fn source_keys(state: Ptr, index: i32) -> Result<ca::SourceInfo, SiftError> {
    sift_pg_base::req!(ca::SourceInfo; index0: 4, state, index).run()
}
pub(crate) fn fetch_state(state: Ptr) -> Result<ca::Skipped, SiftError> {
    sift_pg_base::req!(ca::Skipped; state).run()
}
pub(crate) fn result_slot(state: Ptr, slot: Ptr) -> Result<ca::Values, SiftError> {
    sift_pg_base::req!(ca::Values; state, slot).run()
}
pub(crate) fn run_stats(state: Ptr) -> Result<ca::Done, SiftError> {
    sift_pg_base::req!(ca::Done; state).run()
}
pub(crate) fn walk_state(state: Ptr, mode: u32) -> Result<ca::Walk, SiftError> {
    sift_pg_base::req!(ca::Walk; state, mode).run()
}
pub(crate) fn calendar(expression: Ptr) -> Result<ca::Step, SiftError> {
    sift_pg_base::req!(ca::Step; expression).run()
}
pub(crate) fn lookup_reads(state: Ptr) -> Result<ca::Reads, SiftError> {
    sift_pg_base::req!(ca::Reads; state).run()
}
pub(crate) struct StarBudget {
    pub(crate) one_pass: bool,
}
pub(crate) fn star_budget(state: Ptr, budget: Ptr) -> Result<StarBudget, SiftError> {
    let result =
        sift_pg_base::req!(ca::Parallel; oid0: 8, index0: 3, arg0: state, arg1: budget).run()?;
    Ok(StarBudget {
        one_pass: result.flag0,
    })
}
pub(crate) struct ParallelAttached {
    pub(crate) attached: bool,
}
pub(crate) fn parallel_attached(state: Ptr) -> Result<ParallelAttached, SiftError> {
    let result = sift_pg_base::req!(ca::Parallel; oid0: 8, arg0: state).run()?;
    Ok(ParallelAttached {
        attached: result.flag0,
    })
}
pub(crate) fn path_avgs(state: Ptr, estate: Ptr) -> Result<ca::Retain, SiftError> {
    sift_pg_base::req!(ca::Retain; state, estate).run()
}
pub(crate) fn next_batch(state: Ptr, slot: Ptr) -> Result<ca::Next, SiftError> {
    sift_pg_base::req!(ca::Next; state, slot).run()
}
pub(crate) fn next_ordered(state: Ptr, slot: Ptr) -> Result<ca::Order, SiftError> {
    sift_pg_base::req!(ca::Order; state, slot).run()
}
pub(crate) fn fallback_slot(state: Ptr) -> Result<ca::Fallback, SiftError> {
    sift_pg_base::req!(ca::Fallback; state).run()
}
pub(crate) fn parallel_estimate(state: Ptr, context: Ptr) -> Result<ca::Estimate, SiftError> {
    sift_pg_base::req!(ca::Estimate; state, context).run()
}
pub(crate) fn fuse_lead(state: Ptr, estate: Ptr) -> Result<ca::Lead, SiftError> {
    sift_pg_base::req!(ca::Lead; state, estate).run()
}
pub(crate) fn row_limits(state: Ptr) -> Result<ca::Bounds, SiftError> {
    sift_pg_base::req!(ca::Bounds; state).run()
}
pub(crate) struct PartsSignature {
    pub(crate) signature: u64,
}
pub(crate) fn parts_signature(state: Ptr) -> Result<PartsSignature, SiftError> {
    let result = sift_pg_base::req!(ca::Parallel; oid0: 8, index0: 5, arg0: state).run()?;
    Ok(PartsSignature {
        signature: result.value0,
    })
}
pub(crate) struct RowAvailability {
    pub(crate) found: bool,
}
pub(crate) fn next_row(state: Ptr) -> Result<RowAvailability, SiftError> {
    let result = sift_pg_base::req!(ca::Parallel; oid0: 8, index0: 9, arg0: state).run()?;
    Ok(RowAvailability {
        found: result.flag0,
    })
}
pub(crate) struct CohortState {
    pub(crate) budget: Ptr,
    pub(crate) arms: i32,
    pub(crate) unnest: bool,
}
pub(crate) fn cohort_state(state: Ptr, cohort: Ptr) -> Result<CohortState, SiftError> {
    let result = sift_pg_base::req!(ca::Parallel; oid0: 10, arg0: state, arg1: cohort).run()?;
    Ok(CohortState {
        budget: result.arg2,
        arms: result.index1,
        unnest: result.flag0,
    })
}
pub(crate) struct StarCounts {
    pub(crate) passes: u32,
    pub(crate) shared: u32,
}
pub(crate) fn star_counts(state: Ptr) -> Result<StarCounts, SiftError> {
    let result = sift_pg_base::req!(ca::Parallel; oid0: 8, index0: 4, arg0: state).run()?;
    Ok(StarCounts {
        passes: result.oid1,
        shared: result.oid2,
    })
}
pub(crate) fn fuse_check(state: Ptr) -> Result<ca::Allowed, SiftError> {
    sift_pg_base::req!(ca::Allowed; state).run()
}
pub(crate) fn custom_scan(state: Ptr) -> Result<ca::Custom, SiftError> {
    sift_pg_base::req!(ca::Custom; state).run()
}
pub(crate) fn clear_store(store: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::TupleStore; oid0: 1, index0: 2, arg0: store).execute()
}
pub(crate) fn end_store(store: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::TupleStore; oid0: 1, index0: 3, arg0: store).execute()
}
pub(crate) fn reset_expr_cache(expression: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::TupleStore; oid0: 4, index0: 2, arg0: expression).execute()
}
pub(crate) fn reset_key(expression: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::TupleStore; oid0: 4, index0: 3, arg0: expression).execute()
}
pub(crate) fn hold_pairs(aggregate: Ptr, held: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::GenInfo; oid0: 8, index0: 3, arg0: aggregate, arg1: held).execute()
}
pub(crate) fn enter_sources(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Enter; arg0: state, arg1: estate).execute()
}
pub(crate) fn new_rows(state: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Rows; arg0: state).execute()
}
pub(crate) fn new_batch(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::RowBatch; arg0: state, arg1: estate).execute()
}
pub(crate) fn clear_star(state: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::BindStar; arg0: state).execute()
}
pub(crate) fn scan(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Finish; arg0: state, arg1: estate).execute()
}
pub(crate) fn order_sweep(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Topk; arg0: state, arg1: estate).execute()
}
pub(crate) fn end_batch(state: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::End; arg0: state).execute()
}
pub(crate) fn parallel_summary(state: Ptr, summary: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Parallel; oid0: 8, index0: 1, arg0: state, arg1: summary).execute()
}
pub(crate) fn end_gpu(state: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Parallel; oid0: 8, index0: 7, arg0: state).execute()
}
pub(crate) fn set_keys_context(state: Ptr, context: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::SetKeys; arg0: state, arg1: context).execute()
}
pub(crate) fn mark_entered(state: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Entered; arg0: state).execute()
}
pub(crate) fn reset_run(state: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Clear; arg0: state).execute()
}
pub(crate) fn clear_deferred(state: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Deferred; arg0: state).execute()
}
pub(crate) fn mark_cohort_run(state: Ptr, cohort: Ptr) -> Result<(), SiftError> {
    sift_pg_base::req!(ca::Parallel; oid0: 10, index0: 3, arg0: state, arg1: cohort).execute()
}
