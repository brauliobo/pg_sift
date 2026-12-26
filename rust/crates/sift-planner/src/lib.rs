#![forbid(unsafe_code)]

//! Pure-Rust multi-stage analytical query planner (`sift-planner`).
//!
//! Operates strictly on `QueryIr` + `StoreCatalogSnapshot` and emits a typed
//! `PlanDecision` (plus a sans-IO `CteTrialDriver` state machine) with zero
//! PostgreSQL headers or direct `standard_planner` calls.

pub mod agg2_core;
pub mod analytical_plan;
pub mod cte;
pub mod cte_grouping_sets;
pub mod cte_join_order;
pub mod distinct_du64g;
pub mod distinct_tiered;
pub mod distinct_u64;
pub mod exists_rel_plan;
pub mod fallible_sort;
pub mod fuse;
pub mod fusion_safety;
pub mod hybrid_rank;
pub mod hybrid_scan;
pub mod join;
pub mod join_asof_exec;
pub mod join_batch_agg;
pub mod join_empty_reads;
pub mod join_exec;
pub mod join_order_plan;
pub mod join_pair_period;
pub mod join_shape_cost;
pub mod join_shape_plan;
pub mod join_shared_dim;
pub mod jsonb_safety;
pub mod plan_rewrites;
pub mod plan_tail_ops;
pub mod rewrite_rules;
pub mod runtime_layout;
pub mod single;
pub mod sort_layout;
pub mod star_run_plan;
pub mod tourn_sched;
pub mod transforms;
pub mod unnest;
pub mod unnest_exec;

pub use cte::*;
pub use cte_grouping_sets::*;
pub use fuse::*;
pub use hybrid_rank::*;
pub use join::*;
pub use jsonb_safety::*;
pub use rewrite_rules::*;
pub use single::*;
pub use transforms::*;
pub use unnest::*;

use sift_plan_ir::{
    HookStage, PlanAction, PlanDecision, QueryFlags, QueryIr, RefusalTrace, StoreCatalogSnapshot,
    UpperKind,
};
use sift_scope_plan::{ScopePlanChoice, plan_scope};

/// Planner feature toggles mirroring Sift GUCs.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct PlannerConfig {
    pub enable_agg: bool,
    pub enable_scope: bool,
    pub enable_star: bool,
    pub enable_unnest: bool,
    pub enable_hybrid: bool,
    pub enable_fuse: bool,
    pub enable_cte_rewrite: bool,
    pub enable_adaptive_keys: bool,
    pub force_agg: bool,
}

impl Default for PlannerConfig {
    fn default() -> Self {
        Self {
            enable_agg: true,
            enable_scope: true,
            enable_star: true,
            enable_unnest: true,
            enable_hybrid: true,
            enable_fuse: true,
            enable_cte_rewrite: true,
            enable_adaptive_keys: true,
            force_agg: false,
        }
    }
}

/// Top-level pure-Rust planner entrypoint (`QueryIr -> PlanDecision`).
pub fn plan_query(
    ir: &QueryIr,
    catalog: &StoreCatalogSnapshot,
    cfg: &PlannerConfig,
) -> PlanDecision {
    let mut decision = PlanDecision::empty();
    let mut trace = RefusalTrace::new();

    if !cfg.enable_agg
        || ir.flags.contains(QueryFlags::IS_UTILITY)
        || ir.flags.contains(QueryFlags::HAS_ROW_MARKS)
        || ir.flags.contains(QueryFlags::HAS_MODIFYING_CTE)
        || ir.flags.contains(QueryFlags::HAS_RLS)
    {
        return decision;
    }

    match ir.hook_stage {
        HookStage::PlannerTop => {
            if cfg.enable_cte_rewrite {
                let mut driver = CteTrialDriver::new(*cfg);
                if let DriverStep::PlanVariant(op) = driver.begin(ir, catalog) {
                    decision.diagnostics.cte_variants_tried += 1;
                    decision.push_action(PlanAction::TryQueryVariant(op.into_directive()));
                }
            }
            if let Some(dir) = plan_union_collapse(ir) {
                decision.push_action(PlanAction::TryQueryVariant(dir));
            }
            if cfg.enable_adaptive_keys
                && let Some(dir) = plan_adaptive_keys(ir, catalog, None)
            {
                decision.push_action(PlanAction::TryQueryVariant(dir));
            }
        }
        HookStage::RelPaths => {
            if cfg.enable_hybrid {
                plan_hybrid_scan(ir, catalog, &mut decision, &mut trace);
            }
            plan_topn_rows(ir, catalog, cfg, &mut decision, &mut trace);
        }
        HookStage::JoinPaths => {
            if cfg.enable_scope {
                decision.diagnostics.scope_checks += 1;
                if let ScopePlanChoice::UnionSemiProbe(spec) = plan_scope(ir, catalog) {
                    trace.mark_used("union_semi_probe");
                    decision.push_action(PlanAction::AddUnionSemiProbe(spec));
                }
            }
            plan_asof_join(ir, &mut decision, &mut trace);
            plan_grace_join(ir, &mut decision, &mut trace);
        }
        HookStage::UpperPaths(kind) => match kind {
            UpperKind::GroupAgg | UpperKind::Distinct => {
                // 1. Scope summary / routed scan first when scope matches.
                if cfg.enable_scope && ir.rels.len() >= 2 {
                    decision.diagnostics.scope_checks += 1;
                    match plan_scope(ir, catalog) {
                        ScopePlanChoice::Fallback(refusal) => {
                            trace.record(refusal);
                        }
                        choice => {
                            if let Ok(action) = choice.into_action() {
                                trace.mark_used("scope");
                                decision.push_action(action);
                            }
                        }
                    }
                }
                // 2. Lateral unnest aggregate (array / jsonb_each / jsonb_to_recordset / EXISTS).
                if cfg.enable_unnest {
                    plan_unnest_agg(ir, catalog, cfg, &mut decision, &mut trace);
                }
                // 3. Fact + dim star-join aggregate (up to 16 dims).
                if cfg.enable_star && ir.rels.len() >= 2 {
                    plan_star_join_agg(ir, catalog, cfg, &mut decision, &mut trace);
                }
                // 4. Single-relation aggregate (including GROUPING SETS, partitions, ordered/Top-N).
                if ir.rels.len() == 1 || ir.rels.iter().any(|r| r.is_partitioned) {
                    plan_single_agg(ir, catalog, cfg, &mut decision, &mut trace);
                }
            }
            UpperKind::Window => {
                plan_window_first(ir, catalog, cfg, &mut decision, &mut trace);
            }
            UpperKind::Order | UpperKind::Limit | UpperKind::Final => {
                if cfg.enable_scope && ir.rels.len() >= 2 {
                    decision.diagnostics.scope_checks += 1;
                    if let ScopePlanChoice::ScopeTopK(topk) = plan_scope(ir, catalog) {
                        trace.mark_used("scope_topk");
                        decision.push_action(PlanAction::AddCustomPath(
                            sift_plan_ir::CustomPathSpec::ScopeTopK(topk),
                        ));
                    }
                }
                plan_topn_rows(ir, catalog, cfg, &mut decision, &mut trace);
                plan_window_first(ir, catalog, cfg, &mut decision, &mut trace);
            }
        },
    }

    trace.reconcile();
    decision.refusals = trace.records().to_vec();
    decision
}

pub use analytical_plan as r3_plan_core;
pub use fallible_sort as r3_sort_alg;
pub use fusion_safety as r3_fuse;
pub use hybrid_scan as r3_hybrid;
pub use runtime_layout as r3_runtime;
pub use sort_layout as r3_order;
