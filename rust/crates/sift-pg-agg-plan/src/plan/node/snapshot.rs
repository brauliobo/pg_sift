use super::{CoreAArgs, ca_op};
use core::ffi::c_void;
use sift_host::SiftError;

type Ptr = *mut c_void;

macro_rules! snapshot {
    ($name:ident, $view:ident, $op:literal, $kind:literal, $mode:literal,
        ($($arg:ident: $ty:ty => $input:ident[$idx:literal]),*),
        {$($field:ident: $ret:ty => $output:ident[$slot:literal]),*}) => {
        #[derive(Clone, Copy)]
        pub(crate) struct $view {
            $(pub(crate) $field: $ret,)*
        }
        pub(crate) fn $name($($arg: $ty),*) -> Result<$view, SiftError> {
            let mut args = CoreAArgs::default();
            args.w[0] = $kind;
            args.s[0] = $mode;
            $(args.$input[$idx] = $arg;)*
            ca_op($op, &mut args)?;
            Ok($view { $($field: args.$output[$slot],)* })
        }
    };
}

snapshot!(plan_state, PlanState, 23, 0, 0, (state: Ptr => p[0], scan: bool => b[3]), {
    snapshot: Ptr => p[1], outer: Ptr => p[2], inner: Ptr => p[3], plan: Ptr => p[4], statement: Ptr => p[5],
    quals: Ptr => p[6], relation: Ptr => p[7], tag: i32 => s[0], rows: f64 => f[0], cache_enabled: bool => b[0],
    has_subplans: bool => b[1], plain_gather: bool => b[2], scan_ok: bool => b[4]
});

snapshot!(scan_state, ScanState, 23, 1, 0, (state: Ptr => p[0], keys: Ptr => p[6]), {
    child_or_index: Ptr => p[1], relation: Ptr => p[2], inputs: Ptr => p[3], index_quals: Ptr => p[4],
    identity: Ptr => p[5], kind: u32 => w[1], bitmap_kind: u32 => w[2], children: i32 => s[0],
    simple: bool => b[0], returns_set: bool => b[1], recheck_or_backward: bool => b[2], parallel: bool => b[3]
});

snapshot!(plan_tree, PlanTree, 24, 0, 0, (plan: Ptr => p[0], statement: Ptr => p[1]), {
    external_params: Ptr => p[1], left: Ptr => p[2], right: Ptr => p[3], targets: Ptr => p[4], quals: Ptr => p[5],
    init_plans: Ptr => p[6], pruning_or_params: Ptr => p[7], has_external_params: bool => b[0],
    quiet_targets: bool => b[1], has_pruning: bool => b[2], sort_or_gather: bool => b[3]
});

snapshot!(plan_details, PlanDetails, 24, 1, 0, (plan: Ptr => p[0]), {
    expressions: Ptr => p[2], secondary: Ptr => p[3], keys: Ptr => p[4], ordering: Ptr => p[5],
    chain_or_operators: Ptr => p[6], index_id: u32 => w[1], scan_rel: u32 => w[2], kind: u32 => w[3],
    subtype: u32 => w[4], option: i32 => s[1], requires_check: bool => b[0], volatile: bool => b[1],
    aggregate: bool => b[2], two_level: bool => b[3], first: bool => b[4]
});

snapshot!(sort_keys, SortKeys, 24, 2, 0, (plan: Ptr => p[0], ordering: bool => b[0]), {
    columns: Ptr => p[1], operators: Ptr => p[2], collations: Ptr => p[3], count: i32 => s[0]
});

snapshot!(subplan, Subplan, 24, 4, 0, (statement: Ptr => p[0], subplan: Ptr => p[1], relation: u32 => w[1]), {
    subplans: Ptr => p[2], append_relations: Ptr => p[3], args: Ptr => p[4], test: Ptr => p[5], id: i32 => s[0],
    requires_check: bool => b[0], hashed: bool => b[1]
});

snapshot!(expression, Expression, 22, 5, 0, (node: Ptr => p[0]), {
    clause: Ptr => p[1], value: u64 => u[0], case_or_array: bool => b[1], case_when: bool => b[2]
});

snapshot!(scan_node, ScanNode, 35, 0, 0, (state: Ptr => p[0]), {
    plan: Ptr => p[1], estate: Ptr => p[2], slot: Ptr => p[3], context: Ptr => p[4], children: Ptr => p[5],
    outside_probe: bool => b[0]
});

snapshot!(aggregate, Aggregate, 35, 9, 0, (state: Ptr => p[0]), {
    spec: Ptr => p[1], fallback: Ptr => p[2], parallel: Ptr => p[3], budget: Ptr => p[4], star: Ptr => p[5],
    sweep: Ptr => p[6], pg_fallback: Ptr => p[7], sources: i32 => s[0], flags: i32 => s[1],
    path_avgs: i32 => s[2], ran: bool => b[0], deferred: bool => b[1], detached: bool => b[2],
    parallel_aware: bool => b[3], owned: bool => b[4]
});

snapshot!(run_state, RunState, 35, 9, 1, (state: Ptr => p[0]), {
    parallel: Ptr => p[1], topk: Ptr => p[2], rows: Ptr => p[3], order: Ptr => p[4], batch: Ptr => p[5],
    group: Ptr => p[6], sources: i32 => s[1]
});

snapshot!(take_contexts, TakeContexts, 35, 9, 2, (state: Ptr => p[0]), {
    group: Ptr => p[1], run: Ptr => p[2]
});

snapshot!(runtime_keys, RuntimeKeys, 35, 9, 3, (state: Ptr => p[0]), {
    spec: Ptr => p[1], context: Ptr => p[2], query_context: Ptr => p[3], sources: i32 => s[1]
});

snapshot!(source_keys, SourceKeys, 35, 9, 4, (state: Ptr => p[0], index: i32 => s[1]), {
    spec: Ptr => p[1], count: i32 => s[2]
});

snapshot!(fetch_state, FetchState, 35, 9, 14, (state: Ptr => p[0]), {
    group: Ptr => p[1], spec: Ptr => p[2], context: Ptr => p[3], skipped: u64 => u[0], fetch: bool => b[0]
});

snapshot!(result_slot, ResultSlot, 35, 9, 17, (state: Ptr => p[0], slot: Ptr => p[1]), {
    values: Ptr => p[2], nulls: Ptr => p[3], group: Ptr => p[4], totals: Ptr => p[5], totals_null: Ptr => p[6]
});

snapshot!(run_stats, RunStats, 35, 9, 19, (state: Ptr => p[0]), {
    stats: Ptr => p[1], ran: bool => b[0]
});

snapshot!(walk_state, WalkState, 21, 6, 0, (state: Ptr => p[0], mode: u32 => w[1]), {
    states: Ptr => p[2], result: u64 => u[0]
});

snapshot!(calendar, Calendar, 21, 5, 0, (expression: Ptr => p[0]), {
    var: Ptr => p[1], label: Ptr => p[2], step: i64 => i[0]
});

snapshot!(lookup_reads, LookupReads, 21, 8, 0, (state: Ptr => p[0]), {
    read: u64 => u[0], loaded: u64 => u[1], index_scans: u64 => u[2], probes: u64 => u[3]
});

macro_rules! action {
    ($name:ident($first:ident $(, $second:ident)?), $op:literal, $kind:literal, $mode:literal) => {
        pub(crate) fn $name($first: Ptr $(, $second: Ptr)?) -> Result<(), SiftError> {
            let mut args = CoreAArgs::default();
            args.w[0] = $kind;
            args.s[0] = $mode;
            args.p[0] = $first;
            $(args.p[1] = $second;)?
            ca_op($op, &mut args)
        }
    };
}
action!(clear_store(store), 31, 1, 2);
action!(end_store(store), 31, 1, 3);
action!(reset_expr_cache(expression), 31, 4, 2);
action!(reset_key(expression), 31, 4, 3);
action!(hold_pairs(aggregate, held), 31, 8, 3);
action!(enter_sources(state, estate), 35, 6, 0);
action!(new_rows(state), 35, 6, 9);
action!(new_batch(state, estate), 35, 6, 10);
action!(clear_star(state), 35, 7, 1);
action!(scan(state, estate), 35, 7, 2);
action!(order_sweep(state, estate), 35, 7, 3);
action!(end_batch(state), 35, 7, 9);
action!(parallel_summary(state, summary), 35, 8, 1);
action!(end_gpu(state), 35, 8, 7);
action!(set_keys_context(state, context), 35, 9, 5);
action!(mark_entered(state), 35, 9, 7);
action!(reset_run(state), 35, 9, 16);
action!(clear_deferred(state), 35, 9, 18);
action!(mark_cohort_run(state, cohort), 35, 10, 3);
snapshot!(star_budget, StarBudget, 35, 8, 3, (state: Ptr => p[0], budget: Ptr => p[1]), {
    one_pass: bool => b[0]
});
snapshot!(parallel_attached, ParallelAttached, 35, 8, 0, (state: Ptr => p[0]), {
    attached: bool => b[0]
});
snapshot!(path_avgs, PathAvgs, 35, 6, 6, (state: Ptr => p[0], estate: Ptr => p[1]), {
    valid: bool => b[0]
});
snapshot!(next_batch, NextBatch, 35, 7, 5, (state: Ptr => p[0], slot: Ptr => p[1]), {
    found: bool => b[0]
});
snapshot!(next_ordered, NextOrdered, 35, 7, 6, (state: Ptr => p[0], slot: Ptr => p[1]), {
    found: bool => b[0]
});
snapshot!(fallback_slot, FallbackSlot, 35, 7, 7, (state: Ptr => p[0]), {
    slot: Ptr => p[2]
});
snapshot!(parallel_estimate, ParallelEstimate, 35, 7, 4, (state: Ptr => p[0], context: Ptr => p[1]), {
    bytes: u64 => u[0]
});
snapshot!(fuse_lead, FuseLead, 35, 6, 7, (state: Ptr => p[0], estate: Ptr => p[1]), {
    lead: Ptr => p[2]
});
snapshot!(row_limits, RowLimits, 35, 6, 8, (state: Ptr => p[0]), {
    count: u32 => w[1], offset: i64 => i[0]
});
snapshot!(parts_signature, PartsSignature, 35, 8, 5, (state: Ptr => p[0]), {
    signature: u64 => u[0]
});
snapshot!(next_row, NextRow, 35, 8, 9, (state: Ptr => p[0]), {
    found: bool => b[0]
});
snapshot!(cohort_state, CohortState, 35, 10, 0, (state: Ptr => p[0], cohort: Ptr => p[1]), {
    budget: Ptr => p[2], arms: i32 => s[1], unnest: bool => b[0]
});
snapshot!(star_counts, StarCounts, 35, 8, 4, (state: Ptr => p[0]), {
    passes: u32 => w[1], shared: u32 => w[2]
});
snapshot!(fuse_check, FuseCheck, 35, 6, 4, (state: Ptr => p[0]), {
    valid: bool => b[0], mask: u32 => w[1]
});
snapshot!(custom_scan, CustomScan, 25, 4, 0, (state: Ptr => p[0]), {
    rewritten: Ptr => p[1], targets: Ptr => p[2], children: Ptr => p[3]
});
