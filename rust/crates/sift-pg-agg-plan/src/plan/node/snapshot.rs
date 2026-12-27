use crate::plan::node::ca::{self, Request};
use core::ffi::c_void;
use sift_host::SiftError;
type Ptr = *mut c_void;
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
pub(crate) fn take_contexts(state: Ptr) -> Result<ca::Release, SiftError> {
    ca::Release {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn runtime_keys(state: Ptr) -> Result<ca::Keys, SiftError> {
    ca::Keys {
        index0: 3,
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn source_keys(state: Ptr, index: i32) -> Result<ca::SourceInfo, SiftError> {
    ca::SourceInfo {
        index0: 4,
        state,
        index,
        ..Default::default()
    }
    .run()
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
pub(crate) fn run_stats(state: Ptr) -> Result<ca::Done, SiftError> {
    ca::Done {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn walk_state(state: Ptr, mode: u32) -> Result<ca::Walk, SiftError> {
    ca::Walk {
        state,
        mode,
        ..Default::default()
    }
    .run()
}
pub(crate) fn calendar(expression: Ptr) -> Result<ca::Step, SiftError> {
    ca::Step {
        expression,
        ..Default::default()
    }
    .run()
}
pub(crate) fn lookup_reads(state: Ptr) -> Result<ca::Reads, SiftError> {
    ca::Reads {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) struct StarBudget {
    pub(crate) one_pass: bool,
}
pub(crate) fn star_budget(state: Ptr, budget: Ptr) -> Result<StarBudget, SiftError> {
    let result = ca::Parallel {
        oid0: 8,
        index0: 3,
        arg0: state,
        arg1: budget,
        ..Default::default()
    }
    .run()?;
    Ok(StarBudget {
        one_pass: result.flag0,
    })
}
pub(crate) struct ParallelAttached {
    pub(crate) attached: bool,
}
pub(crate) fn parallel_attached(state: Ptr) -> Result<ParallelAttached, SiftError> {
    let result = ca::Parallel {
        oid0: 8,
        arg0: state,
        ..Default::default()
    }
    .run()?;
    Ok(ParallelAttached {
        attached: result.flag0,
    })
}
pub(crate) fn path_avgs(state: Ptr, estate: Ptr) -> Result<ca::Retain, SiftError> {
    ca::Retain {
        state,
        estate,
        ..Default::default()
    }
    .run()
}
pub(crate) fn next_batch(state: Ptr, slot: Ptr) -> Result<ca::Next, SiftError> {
    ca::Next {
        state,
        slot,
        ..Default::default()
    }
    .run()
}
pub(crate) fn next_ordered(state: Ptr, slot: Ptr) -> Result<ca::Order, SiftError> {
    ca::Order {
        state,
        slot,
        ..Default::default()
    }
    .run()
}
pub(crate) fn fallback_slot(state: Ptr) -> Result<ca::Fallback, SiftError> {
    ca::Fallback {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn parallel_estimate(state: Ptr, context: Ptr) -> Result<ca::Estimate, SiftError> {
    ca::Estimate {
        state,
        context,
        ..Default::default()
    }
    .run()
}
pub(crate) fn fuse_lead(state: Ptr, estate: Ptr) -> Result<ca::Lead, SiftError> {
    ca::Lead {
        state,
        estate,
        ..Default::default()
    }
    .run()
}
pub(crate) fn row_limits(state: Ptr) -> Result<ca::Bounds, SiftError> {
    ca::Bounds {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) struct PartsSignature {
    pub(crate) signature: u64,
}
pub(crate) fn parts_signature(state: Ptr) -> Result<PartsSignature, SiftError> {
    let result = ca::Parallel {
        oid0: 8,
        index0: 5,
        arg0: state,
        ..Default::default()
    }
    .run()?;
    Ok(PartsSignature {
        signature: result.value0,
    })
}
pub(crate) struct RowAvailability {
    pub(crate) found: bool,
}
pub(crate) fn next_row(state: Ptr) -> Result<RowAvailability, SiftError> {
    let result = ca::Parallel {
        oid0: 8,
        index0: 9,
        arg0: state,
        ..Default::default()
    }
    .run()?;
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
    let result = ca::Parallel {
        oid0: 10,
        arg0: state,
        arg1: cohort,
        ..Default::default()
    }
    .run()?;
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
    let result = ca::Parallel {
        oid0: 8,
        index0: 4,
        arg0: state,
        ..Default::default()
    }
    .run()?;
    Ok(StarCounts {
        passes: result.oid1,
        shared: result.oid2,
    })
}
pub(crate) fn fuse_check(state: Ptr) -> Result<ca::Allowed, SiftError> {
    ca::Allowed {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn custom_scan(state: Ptr) -> Result<ca::Custom, SiftError> {
    ca::Custom {
        state,
        ..Default::default()
    }
    .run()
}
pub(crate) fn clear_store(store: Ptr) -> Result<(), SiftError> {
    ca::TupleStore {
        oid0: 1,
        index0: 2,
        arg0: store,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn end_store(store: Ptr) -> Result<(), SiftError> {
    ca::TupleStore {
        oid0: 1,
        index0: 3,
        arg0: store,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn reset_expr_cache(expression: Ptr) -> Result<(), SiftError> {
    ca::TupleStore {
        oid0: 4,
        index0: 2,
        arg0: expression,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn reset_key(expression: Ptr) -> Result<(), SiftError> {
    ca::TupleStore {
        oid0: 4,
        index0: 3,
        arg0: expression,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn hold_pairs(aggregate: Ptr, held: Ptr) -> Result<(), SiftError> {
    ca::GenInfo {
        oid0: 8,
        index0: 3,
        arg0: aggregate,
        arg1: held,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn enter_sources(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    ca::Enter {
        arg0: state,
        arg1: estate,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn new_rows(state: Ptr) -> Result<(), SiftError> {
    ca::Rows {
        arg0: state,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn new_batch(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    ca::RowBatch {
        arg0: state,
        arg1: estate,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn clear_star(state: Ptr) -> Result<(), SiftError> {
    ca::BindStar {
        arg0: state,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn scan(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    ca::Finish {
        arg0: state,
        arg1: estate,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn order_sweep(state: Ptr, estate: Ptr) -> Result<(), SiftError> {
    ca::Topk {
        arg0: state,
        arg1: estate,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn end_batch(state: Ptr) -> Result<(), SiftError> {
    ca::End {
        arg0: state,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn parallel_summary(state: Ptr, summary: Ptr) -> Result<(), SiftError> {
    ca::Parallel {
        oid0: 8,
        index0: 1,
        arg0: state,
        arg1: summary,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn end_gpu(state: Ptr) -> Result<(), SiftError> {
    ca::Parallel {
        oid0: 8,
        index0: 7,
        arg0: state,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn set_keys_context(state: Ptr, context: Ptr) -> Result<(), SiftError> {
    ca::SetKeys {
        arg0: state,
        arg1: context,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn mark_entered(state: Ptr) -> Result<(), SiftError> {
    ca::Entered {
        arg0: state,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn reset_run(state: Ptr) -> Result<(), SiftError> {
    ca::Clear {
        arg0: state,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn clear_deferred(state: Ptr) -> Result<(), SiftError> {
    ca::Deferred {
        arg0: state,
        ..Default::default()
    }
    .execute()
}
pub(crate) fn mark_cohort_run(state: Ptr, cohort: Ptr) -> Result<(), SiftError> {
    ca::Parallel {
        oid0: 10,
        index0: 3,
        arg0: state,
        arg1: cohort,
        ..Default::default()
    }
    .execute()
}
