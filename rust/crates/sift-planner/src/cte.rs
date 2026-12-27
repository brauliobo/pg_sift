//! Sans-IO multi-variant CTE planning state machine (`CteTrialDriver`),
//! mirroring `src/agg/plan/cte/{planner,inline,alternatives,int}.c`.
//!
//! Zero direct calls to PostgreSQL `standard_planner`: `host_pg` calls
//! `begin(ir)` -> receives `DriverStep::PlanVariant(op)` -> runs PG's planner
//! in an isolated `MemoryContext` -> feeds back a compact `PlannedStmtSummary`
//! via `feed(summary)` until `DriverStep::Done(winner)`.

use sift_cost::{CTE_COST_FUZZ, PlanCostSummary, plan_no_costlier, plan_no_costlier_plain};
use sift_plan_ir::{
    CteMaterialize, PathCost, QueryFlags, QueryIr, QueryRewriteDirective, RewriteVariantKind,
    StoreCatalogSnapshot,
};

use crate::PlannerConfig;

/// Distinct CTE/rewrite variant IDs evaluated by [`CteTrialDriver`].
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum CteVariantId {
    Original,
    DimInlined,
    KeptDimensions,
    CteInlined,
    LateralShared,
    UnionBuckets,
}

impl CteVariantId {
    pub(crate) const fn to_rewrite_kind(self) -> RewriteVariantKind {
        match self {
            Self::Original => RewriteVariantKind::Original,
            Self::DimInlined => RewriteVariantKind::DimInlined,
            Self::KeptDimensions => RewriteVariantKind::KeptDimensions,
            Self::CteInlined => RewriteVariantKind::CteInlined,
            Self::LateralShared => RewriteVariantKind::LateralShared,
            Self::UnionBuckets => RewriteVariantKind::UnionBuckets,
        }
    }
}

/// Rewrite instruction returned to `host_pg` for one trial variant.
#[derive(Clone, PartialEq, Debug)]
pub struct CteRewriteOp {
    pub variant: CteVariantId,
    pub inline_ctes: Vec<String>,
    pub keep_ctes: Vec<String>,
    pub pin_join_origins: bool,
    pub drop_redundant_lineage_quals: bool,
    pub scope_only_inline: bool,
    pub lateral_share: bool,
    pub union_buckets: bool,
}

impl CteRewriteOp {
    pub(crate) fn into_directive(self) -> QueryRewriteDirective {
        QueryRewriteDirective {
            variant: self.variant.to_rewrite_kind(),
            inline_ctes: self.inline_ctes,
            keep_ctes: self.keep_ctes,
            adaptive_threshold: None,
            collapse_union_arms: matches!(
                self.variant,
                CteVariantId::DimInlined | CteVariantId::KeptDimensions
            ),
            drop_redundant_quals: Vec::new(),
        }
    }
}

/// Compact summary extracted from PG's `PlannedStmt` and fed back into [`CteTrialDriver`].
#[derive(Clone, Default, PartialEq, Debug)]
pub struct PlannedStmtSummary {
    pub variant: Option<CteVariantId>,
    pub cost: PathCost,
    pub equiv_plain_cost: Option<f64>,
    pub runs_agg_scan: bool,
    pub has_scope: bool,
    pub has_parallel_append: bool,
    pub repeated_lateral_work: bool,
    pub union_scans_safe: bool,
    pub full_join_order_needed: bool,
}

/// Winning variant selected when [`CteTrialDriver`] finishes.
#[derive(Clone, PartialEq, Debug)]
pub struct CteWinner {
    pub variant: CteVariantId,
    pub cost: PathCost,
    pub runs_agg_scan: bool,
    pub variants_evaluated: u32,
}

/// Step returned by `begin()` and `feed()`.
#[derive(Clone, PartialEq, Debug)]
pub enum DriverStep {
    PlanVariant(CteRewriteOp),
    Done(CteWinner),
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum DriverPhase {
    Init,
    AwaitingVariant(CteVariantId),
    Finished,
}

/// Read-property & eligibility analysis across CTEs in a query (`cte_read_props`).
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub(crate) struct CteEligibility {
    pub has_cte: bool,
    pub scannable: bool,
    pub dim_ctes: Vec<String>,
    pub scope_ctes: Vec<String>,
    pub inline_ctes: Vec<String>,
    pub raising_ctes: Vec<String>,
    pub lateral_share_eligible: bool,
    pub union_buckets_eligible: bool,
    pub pin_join_origins: bool,
}

/// Inspects `ir` to classify CTEs into dimension, scope, inlinable, raising,
/// lateral-share, and union-bucket candidates.
pub(crate) fn analyze_cte_eligibility(
    ir: &QueryIr,
    _catalog: &StoreCatalogSnapshot,
) -> CteEligibility {
    let mut el = CteEligibility {
        has_cte: !ir.ctes.is_empty(),
        scannable: ir.rels.iter().any(|r| r.sift_source.is_some())
            || ir.ctes.iter().any(|c| c.has_sift_scan),
        ..CteEligibility::default()
    };

    for cte in &ir.ctes {
        if cte.recursive {
            continue;
        }
        if cte.has_raising_expr {
            el.raising_ctes.push(cte.name.clone());
        }
        if cte.is_scope_pairs {
            el.scope_ctes.push(cte.name.clone());
        } else if cte.is_dimension_like {
            el.dim_ctes.push(cte.name.clone());
        }
        if !cte.has_raising_expr
            && (cte.has_sift_scan || cte.ref_count > 1 || cte.materialize == CteMaterialize::Always)
        {
            el.inline_ctes.push(cte.name.clone());
        }
        if cte.has_lateral_ref {
            el.lateral_share_eligible = true;
        }
    }

    el.pin_join_origins = el.has_cte && !el.inline_ctes.is_empty();
    el.union_buckets_eligible = ir.set_op.as_deref().is_some_and(|so| {
        so.arms.len() >= 2
            && so
                .arms
                .iter()
                .all(|a| a.flags.contains(QueryFlags::HAS_AGGS) || !a.group_clause.is_empty())
    });
    el
}

/// Sans-IO multi-variant CTE planning driver.
#[derive(Clone, Debug)]
pub struct CteTrialDriver {
    cfg: PlannerConfig,
    phase: DriverPhase,
    eligibility: CteEligibility,
    queue: Vec<CteRewriteOp>,
    plain: Option<PlannedStmtSummary>,
    best: Option<(CteVariantId, PlannedStmtSummary)>,
    evaluated: u32,
    force_agg: bool,
    tried_lateral: bool,
}

impl CteTrialDriver {
    pub fn new(cfg: PlannerConfig) -> Self {
        Self {
            cfg,
            phase: DriverPhase::Init,
            eligibility: CteEligibility::default(),
            queue: Vec::new(),
            plain: None,
            best: None,
            evaluated: 0,
            force_agg: cfg.force_agg,
            tried_lateral: false,
        }
    }

    /// Starts the state machine on `ir` and returns the first variant to plan
    /// or `DriverStep::Done` immediately when no rewrite applies.
    pub fn begin(&mut self, ir: &QueryIr, catalog: &StoreCatalogSnapshot) -> DriverStep {
        self.force_agg = self.cfg.force_agg || ir.flags.contains(QueryFlags::FORCE_AGG);
        self.eligibility = analyze_cte_eligibility(ir, catalog);

        if !self.cfg.enable_agg
            || !self.cfg.enable_cte_rewrite
            || !self.eligibility.scannable
            || ir.flags.contains(QueryFlags::HAS_RLS)
            || ir.flags.contains(QueryFlags::HAS_ROW_MARKS)
            || ir.flags.contains(QueryFlags::HAS_MODIFYING_CTE)
        {
            self.phase = DriverPhase::Finished;
            return DriverStep::Done(CteWinner {
                variant: CteVariantId::Original,
                cost: PathCost::default(),
                runs_agg_scan: false,
                variants_evaluated: 0,
            });
        }

        // Build ordered trial queue:
        // 1. Original (baseline plain plan to beat)
        // 2. UnionBuckets (when multi-arm aggregate union applies)
        // 3. DimInlined (when dimension or scope CTEs exist)
        // 4. CteInlined (when non-raising scannable/shared CTEs can be inlined)
        // (5. LateralShared is conditionally scheduled after `best` reports `repeated_lateral_work`.)
        self.queue.clear();
        self.queue.push(CteRewriteOp {
            variant: CteVariantId::Original,
            inline_ctes: Vec::new(),
            keep_ctes: self.eligibility.inline_ctes.clone(),
            pin_join_origins: false,
            drop_redundant_lineage_quals: false,
            scope_only_inline: false,
            lateral_share: false,
            union_buckets: false,
        });

        if self.eligibility.union_buckets_eligible {
            self.queue.push(CteRewriteOp {
                variant: CteVariantId::UnionBuckets,
                inline_ctes: Vec::new(),
                keep_ctes: Vec::new(),
                pin_join_origins: self.eligibility.pin_join_origins,
                drop_redundant_lineage_quals: true,
                scope_only_inline: false,
                lateral_share: false,
                union_buckets: true,
            });
        }

        if !self.eligibility.dim_ctes.is_empty() || !self.eligibility.scope_ctes.is_empty() {
            let mut dim_list = self.eligibility.dim_ctes.clone();
            dim_list.extend(self.eligibility.scope_ctes.iter().cloned());
            self.queue.push(CteRewriteOp {
                variant: CteVariantId::DimInlined,
                inline_ctes: dim_list,
                keep_ctes: Vec::new(),
                pin_join_origins: self.eligibility.pin_join_origins,
                drop_redundant_lineage_quals: true,
                scope_only_inline: !self.eligibility.scope_ctes.is_empty()
                    && self.eligibility.dim_ctes.is_empty(),
                lateral_share: false,
                union_buckets: false,
            });
        }

        if !self.eligibility.inline_ctes.is_empty() {
            self.queue.push(CteRewriteOp {
                variant: CteVariantId::CteInlined,
                inline_ctes: self.eligibility.inline_ctes.clone(),
                keep_ctes: self.eligibility.raising_ctes.clone(),
                pin_join_origins: self.eligibility.pin_join_origins,
                drop_redundant_lineage_quals: true,
                scope_only_inline: false,
                lateral_share: false,
                union_buckets: false,
            });
        }

        self.next_step()
    }

    /// Feeds the planned summary of the most recently requested variant and
    /// advances the state machine.
    pub fn feed(&mut self, summary: PlannedStmtSummary) -> DriverStep {
        let DriverPhase::AwaitingVariant(current_id) = self.phase else {
            return self.finish();
        };
        self.evaluated += 1;

        if current_id == CteVariantId::Original {
            self.plain = Some(summary.clone());
            self.best = Some((CteVariantId::Original, summary));
        } else {
            let accept = self.should_accept_candidate(current_id, &summary);
            if accept {
                self.best = Some((current_id, summary));
            }
        }

        // If queue is drained and best has repeated lateral work, schedule LateralShared once.
        if self.queue.is_empty()
            && !self.tried_lateral
            && self.eligibility.lateral_share_eligible
            && !self.force_agg
            && self
                .best
                .as_ref()
                .is_some_and(|(_, s)| s.repeated_lateral_work)
        {
            self.tried_lateral = true;
            self.queue.push(CteRewriteOp {
                variant: CteVariantId::LateralShared,
                inline_ctes: Vec::new(),
                keep_ctes: self.eligibility.raising_ctes.clone(),
                pin_join_origins: self.eligibility.pin_join_origins,
                drop_redundant_lineage_quals: false,
                scope_only_inline: false,
                lateral_share: true,
                union_buckets: false,
            });
        }

        self.next_step()
    }

    fn should_accept_candidate(&self, variant: CteVariantId, cand: &PlannedStmtSummary) -> bool {
        // A non-lateral rewrite must actually run a Sift aggregate scan (or scope plan)
        // to justify replacing the original plan, unless it is LateralShared.
        if variant != CteVariantId::LateralShared && !cand.runs_agg_scan && !cand.has_scope {
            return false;
        }
        // Reject unsafe union rewrites when raising relations cannot be safely scanned.
        if !self.eligibility.raising_ctes.is_empty() && !cand.union_scans_safe {
            return false;
        }
        if self.force_agg && cand.runs_agg_scan {
            return match &self.best {
                Some((_, cur)) if !cur.runs_agg_scan => true,
                Some((_, cur)) => plan_no_costlier(cand.cost, cur.cost, CTE_COST_FUZZ),
                None => true,
            };
        }

        // Compare against plain baseline using `plan_no_costlier_plain` (`CTE_COST_FUZZ = 1.01`).
        if let Some(plain) = &self.plain {
            let plain_summary = PlanCostSummary {
                cost: plain.cost,
                equiv_total: cand.equiv_plain_cost.or(plain.equiv_plain_cost),
            };
            let (beats_plain, _) = plan_no_costlier_plain(cand.cost, plain_summary, CTE_COST_FUZZ);
            if !beats_plain {
                return false;
            }
        }

        match &self.best {
            Some((_, cur)) => {
                if cand.cost.disabled_nodes != cur.cost.disabled_nodes {
                    cand.cost.disabled_nodes < cur.cost.disabled_nodes
                } else {
                    cand.cost.total < cur.cost.total
                        || (cand.runs_agg_scan
                            && !cur.runs_agg_scan
                            && plan_no_costlier(cand.cost, cur.cost, CTE_COST_FUZZ))
                }
            }
            None => true,
        }
    }

    fn next_step(&mut self) -> DriverStep {
        if !self.queue.is_empty() {
            let op = self.queue.remove(0);
            self.phase = DriverPhase::AwaitingVariant(op.variant);
            DriverStep::PlanVariant(op)
        } else {
            self.finish()
        }
    }

    fn finish(&mut self) -> DriverStep {
        self.phase = DriverPhase::Finished;
        let (variant, summary) = self
            .best
            .clone()
            .unwrap_or((CteVariantId::Original, PlannedStmtSummary::default()));
        DriverStep::Done(CteWinner {
            variant,
            cost: summary.cost,
            runs_agg_scan: summary.runs_agg_scan,
            variants_evaluated: self.evaluated,
        })
    }
}
