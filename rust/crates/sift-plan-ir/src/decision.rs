//! Complete `PlanDecision` / `PlanAction` / `CustomPathSpec` output union
//! returned by `sift-planner` and `sift-scope-plan` to `host_pg/plan_emit.c`.

use crate::refusal::RefusalRecord;
use crate::shape::{AsofSpec, GraceJoinType};
use crate::types::{ExprId, IndexId, JoinType, PathCost, PgNodeId, QualId, RelId};

/// Planner work counters backing `sift_test_plan_work()` / warm-latency assertions.
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct PlanWorkCounters {
    pub card_estimates: u32,
    pub scope_checks: u32,
    pub cte_variants_tried: u32,
    pub paths_emitted: u32,
}

/// Complete output of a planner invocation.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct PlanDecision {
    pub actions: Vec<PlanAction>,
    pub refusals: Vec<RefusalRecord>,
    pub diagnostics: PlanWorkCounters,
}

impl PlanDecision {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn push_action(&mut self, action: PlanAction) {
        if matches!(
            action,
            PlanAction::AddCustomPath(_)
                | PlanAction::AddOrderedAggPath(_)
                | PlanAction::AddUnionSemiProbe(_)
        ) {
            self.diagnostics.paths_emitted += 1;
        }
        self.actions.push(action);
    }

    pub fn has_custom_path(&self) -> bool {
        self.actions
            .iter()
            .any(|a| matches!(a, PlanAction::AddCustomPath(_)))
    }
}

/// Top-level action materialized by `host_pg/plan_emit.c`.
#[derive(Clone, PartialEq, Debug)]
pub enum PlanAction {
    TryQueryVariant(QueryRewriteDirective),
    AddCustomPath(CustomPathSpec),
    AddOrderedAggPath(OrderedAggPathSpec),
    SetRelRows {
        rel: RelId,
        rows: f64,
    },
    PriceDistinctSorts {
        output_rel: PgNodeId,
        extra_cost: f64,
    },
    AddUnionSemiProbe(UnionSemiProbeSpec),
    ApplyRankSorts(RankSortDirective),
}

/// Query-level rewrite variant kinds.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum RewriteVariantKind {
    Original,
    DimInlined,
    KeptDimensions,
    CteInlined,
    LateralShared,
    UnionBuckets,
    UnionCollapsed,
    SharedFactReduce,
    AdaptiveKeyRoute,
    FlatRewrite,
}

/// Top-level `planner_hook` rewrite instruction.
#[derive(Clone, PartialEq, Debug)]
pub struct QueryRewriteDirective {
    pub variant: RewriteVariantKind,
    pub inline_ctes: Vec<String>,
    pub keep_ctes: Vec<String>,
    pub adaptive_threshold: Option<u32>,
    pub collapse_union_arms: bool,
    pub drop_redundant_quals: Vec<QualId>,
}

/// Sorted copy of an already-added serial aggregate custom path.
#[derive(Clone, PartialEq, Debug)]
pub struct OrderedAggPathSpec {
    pub target_rel: RelId,
    pub sort_keys: Vec<ExprId>,
    pub sort_desc: Vec<bool>,
    pub cost: PathCost,
    pub rows: f64,
}

/// Parameterized 2-leg `UNION` covering semi-join probe path.
#[derive(Clone, PartialEq, Debug)]
pub struct UnionSemiProbeSpec {
    pub fact_rel: RelId,
    pub index_id: IndexId,
    pub scope_ord: u32,
    pub bound_key: Option<i64>,
    pub uses_semi_unique_path: bool,
    pub cost: PathCost,
    pub rows: f64,
}

/// Post-plan rank sort rewrite directive.
#[derive(Clone, PartialEq, Debug)]
pub struct RankSortDirective {
    pub winref: u32,
    pub limit_k: i64,
    pub partition_atts: Vec<i16>,
    pub order_atts: Vec<i16>,
    pub order_desc: Vec<bool>,
}

/// All 12 `CustomPath` specifications emitted by `sift-planner` / `sift-scope-plan`.
#[derive(Clone, PartialEq, Debug)]
pub enum CustomPathSpec {
    SingleAgg(AggPathDecision),
    JoinStarAgg(JoinAggPathDecision),
    UnnestAgg(UnnestPathDecision),
    ScopeCube(ScopeCubeDecision),
    ScopeScan(ScopeScanDecision),
    ScopeTopK(ScopeTopKDecision),
    HybridScan(HybridPathDecision),
    GraceHashJoin(GraceJoinDecision),
    AsofJoin(AsofJoinDecision),
    TopNRows(TopNRowsDecision),
    WindowFirst(WindowFirstDecision),
    BatchAgg(BatchAggDecision),
}

/// Single-relation Sift Aggregate custom path decision.
#[derive(Clone, PartialEq, Debug)]
pub struct AggPathDecision {
    pub fact_rel: RelId,
    pub index_id: IndexId,
    pub is_table: bool,
    pub group_keys: Vec<ExprId>,
    pub grouping_set_masks: Vec<u32>,
    pub pruned_const_keys: Vec<ExprId>,
    pub agg_exprs: Vec<ExprId>,
    pub pushed_quals: Vec<QualId>,
    pub residual_having: Vec<QualId>,
    pub stripped_pk_keys: Vec<i16>,
    pub is_distinct_only: bool,
    pub is_streaming: bool,
    pub use_preagg: bool,
    pub partition_rel_ids: Vec<RelId>,
    pub workers: i32,
    pub spill_bytes: f64,
    pub est_groups: f64,
    pub cost: PathCost,
    pub index_advice: Option<String>,
}

/// Single dimension lookup plan inside [`JoinAggPathDecision`].
#[derive(Clone, PartialEq, Debug)]
pub struct StarDimPlan {
    pub dim_rel: RelId,
    pub join_type: JoinType,
    pub fact_key_atts: Vec<i16>,
    pub dim_key_atts: Vec<i16>,
    pub payload_atts: Vec<i16>,
    pub non_fanout_proven: bool,
    pub use_dense_table: bool,
    pub est_rows: f64,
    pub est_bytes: f64,
    pub passes: u32,
}

/// Fact + up to 16 dimension star-join aggregate decision.
#[derive(Clone, PartialEq, Debug)]
pub struct JoinAggPathDecision {
    pub fact_rel: RelId,
    pub index_id: IndexId,
    pub dims: Vec<StarDimPlan>,
    pub residual_pair_quals: Vec<QualId>,
    pub group_keys: Vec<ExprId>,
    pub agg_exprs: Vec<ExprId>,
    pub pushed_key_share: f64,
    pub workers: i32,
    pub est_groups: f64,
    pub cost: PathCost,
}

/// Unnest source kind.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum UnnestKind {
    ArrayUnnest,
    JsonbEach,
    JsonbEachText,
    JsonbToRecordset,
    ExistsArray,
}

/// Lateral unnest aggregate decision.
#[derive(Clone, PartialEq, Debug)]
pub struct UnnestPathDecision {
    pub fact_rel: RelId,
    pub unnest_rel: RelId,
    pub index_id: IndexId,
    pub kind: UnnestKind,
    pub source_att: i16,
    pub late_materialize: bool,
    pub elem_quals: Vec<QualId>,
    pub group_keys: Vec<ExprId>,
    pub agg_exprs: Vec<ExprId>,
    pub est_rows: f64,
    pub cost: PathCost,
}

/// Scope summary cube decision.
#[derive(Clone, PartialEq, Debug)]
pub struct ScopeCubeDecision {
    pub fact_rel: RelId,
    pub index_id: IndexId,
    pub summary_oid: u32,
    pub scope_ord: u32,
    pub bound_keys: Vec<i64>,
    pub by_key: bool,
    pub by_month: bool,
    pub by_member: bool,
    pub once: bool,
    pub use_rollup: Option<u8>,
    pub dim_ordinals: Vec<u8>,
    pub bin_band_count: u8,
    pub list_cube_idx: Option<u8>,
    pub map_each_slots: Vec<u8>,
    pub period_count: u16,
    pub lookup_count: u16,
    pub needs_cover_proof: bool,
    pub needs_subset_proof: bool,
    pub cost: PathCost,
    pub rows: f64,
}

/// Scope-routed fact scan decision.
#[derive(Clone, PartialEq, Debug)]
pub struct ScopeScanDecision {
    pub fact_rel: RelId,
    pub index_id: IndexId,
    pub summary_oid: u32,
    pub scope_ord: u32,
    pub bound_keys: Vec<i64>,
    pub once: bool,
    pub route_share: f64,
    pub cost: PathCost,
    pub rows: f64,
}

/// Scope summary Top-K ring decision.
#[derive(Clone, PartialEq, Debug)]
pub struct ScopeTopKDecision {
    pub fact_rel: RelId,
    pub index_id: IndexId,
    pub summary_oid: u32,
    pub scope_ord: u32,
    pub ring_col: i32,
    pub bound_keys: Vec<i64>,
    pub limit: i32,
    pub offset: i32,
    pub cost: PathCost,
}

/// Hybrid scan direction mirror in IR.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum HybridDirection {
    ColToBm25,
    Bm25ToCol,
    Adaptive,
    OrUnion,
}

/// Col <-> BM25 hybrid scan decision.
#[derive(Clone, PartialEq, Debug)]
pub struct HybridPathDecision {
    pub rel: RelId,
    pub col_index_id: IndexId,
    pub bm25_index_oid: u32,
    pub direction: HybridDirection,
    pub agg_mode: bool,
    pub ranked: bool,
    pub limit: Option<i64>,
    pub hybrid_cost: f64,
    pub standard_cost: f64,
    pub cost: PathCost,
}

/// Out-of-core Grace hash join decision.
#[derive(Clone, PartialEq, Debug)]
pub struct GraceJoinDecision {
    pub outer_rel: RelId,
    pub inner_rel: RelId,
    pub join_type: GraceJoinType,
    pub equi_quals: Vec<QualId>,
    pub residual_quals: Vec<QualId>,
    pub build_bytes: u64,
    pub cost: PathCost,
    pub rows: f64,
}

/// Lateral ASOF join decision.
#[derive(Clone, PartialEq, Debug)]
pub struct AsofJoinDecision {
    pub fact_rel: RelId,
    pub dim_rel: RelId,
    pub join_type: JoinType,
    pub spec: AsofSpec,
    pub cost: PathCost,
    pub rows: f64,
}

/// Store-backed `ORDER BY .. LIMIT` decision.
#[derive(Clone, PartialEq, Debug)]
pub struct TopNRowsDecision {
    pub rel: RelId,
    pub index_id: IndexId,
    pub order_atts: Vec<i16>,
    pub order_desc: Vec<bool>,
    pub limit: i64,
    pub offset: i64,
    pub walks_key_order: bool,
    pub cost: PathCost,
}

/// `SiftWinx` / `rn <= K` window-first decision.
#[derive(Clone, PartialEq, Debug)]
pub struct WindowFirstDecision {
    pub rel: RelId,
    pub index_id: IndexId,
    pub winref: u32,
    pub partition_atts: Vec<i16>,
    pub order_atts: Vec<i16>,
    pub order_desc: Vec<bool>,
    pub limit_k: i64,
    pub cost: PathCost,
    pub rows: f64,
}

/// Batch join-aggregate pipe decision.
#[derive(Clone, PartialEq, Debug)]
pub struct BatchAggDecision {
    pub outer_rel: RelId,
    pub inner_rel: RelId,
    pub index_id: IndexId,
    pub batch_size: u32,
    pub cost: PathCost,
    pub rows: f64,
}
