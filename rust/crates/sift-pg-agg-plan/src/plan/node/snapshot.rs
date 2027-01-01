use crate::plan::node::ca::{self, Request};
use crate::plan::node::direct;
use sift_abi::handles::{SiftAggBudget, SiftAggFuseCohort, SiftAggState};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;

type Ptr = *mut sift_abi::PgNode;

pub(crate) fn plan_state(state: Ptr, scan: bool) -> Result<ca::Planstate, SiftError> {
    ca::Planstate { state, scan, ..Default::default() }.run()
}
pub(crate) fn scan_state(state: Ptr, keys: Ptr) -> Result<ca::Children, SiftError> {
    ca::Children { oid0: 1, state, keys, ..Default::default() }.run()
}
pub(crate) fn plan_tree(plan: Ptr, statement: Ptr) -> Result<ca::Plan, SiftError> {
    ca::Plan { plan, external_params: statement, ..Default::default() }.run()
}
pub(crate) fn plan_details(plan: Ptr) -> Result<ca::Join, SiftError> {
    ca::Join { oid0: 1, plan, ..Default::default() }.run()
}
pub(crate) fn sort_keys(plan: Ptr, ordering: bool) -> Result<ca::Ordering, SiftError> {
    ca::Ordering { plan, ordering, ..Default::default() }.run()
}
pub(crate) fn subplan(statement: Ptr, subplan: Ptr, relation: u32) -> Result<ca::Statement, SiftError> {
    ca::Statement { statement, subplan, relation, ..Default::default() }.run()
}
pub(crate) fn expression(node: Ptr) -> Result<ca::Restriction, SiftError> {
    ca::Restriction { node, ..Default::default() }.run()
}
pub(crate) fn scan_node(state: Ptr) -> Result<ca::State, SiftError> {
    ca::State { state, ..Default::default() }.run()
}
pub(crate) fn star_budget_one_pass(
    state: &SiftAggState,
    budget: Option<PgRef<'_, SiftAggBudget>>,
) -> Result<bool, SiftError> {
    direct::star_set_budget_one_pass(state.as_ptr().cast(), budget.map_or(core::ptr::null_mut(), |b| b.as_ptr().cast()))
}
pub(crate) fn parallel_attached(state: &SiftAggState) -> Result<bool, SiftError> {
    direct::par_attached(state.as_ptr().cast())
}
pub(crate) fn parts_signature(state: &SiftAggState) -> Result<u64, SiftError> {
    direct::fuse_parts_sig(state.as_ptr().cast())
}
pub(crate) fn next_row(state: &SiftAggState) -> Result<bool, SiftError> {
    Ok(direct::rows_next(state.as_ptr().cast())?.is_some())
}
pub(crate) struct CohortState {
    pub(crate) budget: *mut SiftAggBudget,
    pub(crate) arms: i32,
    pub(crate) unnest: bool,
}
pub(crate) fn cohort_state(state: &SiftAggState, cohort: &SiftAggFuseCohort) -> Result<CohortState, SiftError> {
    let (budget, arms, unnest) = direct::cohort_info(state.as_ptr().cast(), cohort.as_ptr().cast());
    Ok(CohortState { budget: budget.cast(), arms, unnest })
}
pub(crate) fn star_counts(state: &SiftAggState) -> Result<(u32, u32), SiftError> {
    direct::star_cache(state.as_ptr().cast())
}
pub(crate) fn custom_scan(state: &sift_abi::PgCustomScanState) -> Result<(Ptr, Ptr, Ptr), SiftError> {
    let (_, rewritten, targets, children) = ca::custom_op(ca::CustomOp::Inspect(state))?;
    Ok((rewritten.cast(), targets.cast(), children.cast()))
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
pub(crate) fn parallel_summary(state: &SiftAggState, summary: Ptr) -> Result<(), SiftError> {
    direct::par_summary(state.as_ptr().cast(), summary)
}
pub(crate) fn end_gpu(state: &SiftAggState) -> Result<(), SiftError> {
    direct::gpu_end(state.as_ptr().cast())
}
pub(crate) fn mark_cohort_run(cohort: &SiftAggFuseCohort) -> Result<(), SiftError> {
    direct::cohort_mark_ran(cohort.as_ptr().cast());
    Ok(())
}
