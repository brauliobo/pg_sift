//! Hybrid Col <-> BM25 scan planning, Top-N rows planning, and Window Rank/Cut
//! planning (`src/agg/hybrid/plan.c`, `src/agg/order/{rank_plan,cut,latest}.c`,
//! `src/agg/plan/topn_rows.c`).

use sift_cost::{
    HybridDir, HybridEst, HybridHost, SIFT_HYB_HEAP_ROW, SIFT_HYB_TABLE_ROW, SIFT_OPEN_OPS,
    hybrid_both_apply, hybrid_choose, topk_offset_cost,
};
use sift_plan_ir::{
    CustomPathSpec, ExprKind, HybridDirection, HybridPathDecision, PathCost, PlanAction,
    PlanDecision, QueryFlags, QueryIr, RankSortDirective, RefusalRecord, RefusalSlug, RelId,
    StoreCatalogSnapshot, TopNRowsDecision, WindowFirstDecision, strip_relabel,
};

use crate::PlannerConfig;

/// Plans a Col <-> BM25 hybrid scan (`src/agg/hybrid/plan.c`).
pub(crate) fn plan_hybrid_scan(
    ir: &QueryIr,
    catalog: &StoreCatalogSnapshot,
    decision: &mut PlanDecision,
    trace: &mut sift_plan_ir::RefusalTrace,
) {
    for (idx, rel) in ir.rels.iter().enumerate() {
        let Some(src) = &rel.sift_source else {
            continue;
        };
        let Some(bm25) = rel.bm25_indexes.first() else {
            continue;
        };
        let Some(&col_index_id) = src.index_ids.first() else {
            continue;
        };
        let Some(store) = catalog.get(col_index_id) else {
            continue;
        };
        if !store.caps.supports_hybrid {
            continue;
        }

        let live_rows = store.stats.live_rows.max(rel.pg_tuples).max(1.0);
        let sel_col = (rel.pg_rows / live_rows).clamp(1e-6, 1.0);
        let has_col_quals = ir
            .quals
            .iter()
            .any(|q| !q.is_join_clause && q.required_relids.contains(rel.rti));
        let limit = ir.const_limit();
        let ranked = !ir.sort_clause.is_empty();
        let agg_mode = ir.flags.contains(QueryFlags::HAS_AGGS) || !ir.group_clause.is_empty();

        let est = HybridEst {
            host: if store.is_table {
                HybridHost::Table
            } else {
                HybridHost::Col
            },
            rows: live_rows,
            granules: store.stats.total_granules.max(1) as f64,
            col_granules: ((store.stats.total_granules.max(1) as f64) * sel_col.sqrt()).max(1.0),
            heap_fetch: SIFT_HYB_HEAP_ROW,
            row_fetch: if store.is_table {
                SIFT_HYB_TABLE_ROW
            } else {
                SIFT_HYB_HEAP_ROW
            },
            sel_col,
            sel_bm25: bm25.sel_bm25.clamp(1e-6, 1.0),
            postings: bm25.postings_est.max(1.0),
            limit: limit.map_or(0.0, |l| l.max(0) as f64),
            hit_budget: (ir.cost_params.work_mem_bytes / 2) as f64,
            ranked,
            has_col_quals,
            covered: true,
            sel_acl: 1.0,
            has_residual: false,
            agg_mode,
            reads_score: ranked,
            probeable: false,
            probe_rows: 0.0,
            bm25_dict_cost: bm25.dict_cost,
            allvisfrac: rel.allvis_frac.clamp(0.0, 1.0),
            heap_blocks: bm25.heap_blocks.max(1.0),
            wide_scan: false,
        };

        let chosen = hybrid_choose(&est);
        let dir = if ir.flags.contains(QueryFlags::HAS_BOUND_PARAMS) && hybrid_both_apply(&est) {
            HybridDirection::Adaptive
        } else {
            match chosen.dir {
                HybridDir::ColToBm25 => HybridDirection::ColToBm25,
                HybridDir::Bm25ToCol => HybridDirection::Bm25ToCol,
                HybridDir::Or => HybridDirection::OrUnion,
                HybridDir::Adaptive => HybridDirection::Adaptive,
                HybridDir::None => {
                    trace.record(
                        RefusalRecord::new(
                            "hybrid",
                            RefusalSlug::Cost,
                            "standard BM25 plan cheaper than hybrid bridge",
                        )
                        .with_costs(
                            chosen.costs.col_to_bm25.min(chosen.costs.bm25_to_col),
                            chosen.costs.standard,
                        ),
                    );
                    continue;
                }
            }
        };

        let hyb_cost = match dir {
            HybridDirection::ColToBm25 => chosen.costs.col_to_bm25,
            HybridDirection::Bm25ToCol => chosen.costs.bm25_to_col,
            HybridDirection::Adaptive | HybridDirection::OrUnion => {
                chosen.costs.col_to_bm25.min(chosen.costs.bm25_to_col)
            }
        };

        trace.mark_used("hybrid");
        decision.push_action(PlanAction::AddCustomPath(CustomPathSpec::HybridScan(
            HybridPathDecision {
                rel: RelId(idx as u32),
                col_index_id,
                bm25_index_oid: bm25.index_oid,
                direction: dir,
                agg_mode,
                ranked,
                limit,
                hybrid_cost: hyb_cost,
                standard_cost: chosen.costs.standard,
                cost: PathCost::new(hyb_cost * 0.2, hyb_cost),
            },
        )));
    }
}

/// Plans store-backed `ORDER BY .. LIMIT` (`src/agg/plan/topn_rows.c`).
pub(crate) fn plan_topn_rows(
    ir: &QueryIr,
    catalog: &StoreCatalogSnapshot,
    cfg: &PlannerConfig,
    decision: &mut PlanDecision,
    trace: &mut sift_plan_ir::RefusalTrace,
) {
    if ir.rels.len() != 1
        || ir.flags.contains(QueryFlags::HAS_AGGS)
        || !ir.group_clause.is_empty()
        || ir.sort_clause.is_empty()
    {
        return;
    }
    let Some(limit) = ir.const_limit().filter(|&l| l > 0) else {
        return;
    };
    let offset = ir.const_offset().unwrap_or(0).max(0);
    let rel = &ir.rels[0];
    let Some((index_id, store)) = first_rel_store(rel, catalog) else {
        return;
    };

    let Some((order_atts, order_desc)) = collect_covered_order_atts(
        ir,
        rel.rti,
        store,
        &ir.sort_clause,
        "topn",
        RefusalSlug::TopnShape,
        CollectCoveredOrderAttsArgs::new(
            "ORDER BY key missing expression",
            "ORDER BY column not covered by Sift store",
            trace,
        ),
    ) else {
        return;
    };

    let walks_key_order =
        store.caps.supports_topn_walk && order_atts.first().copied() == Some(store.schema.lead_att);
    let k = (limit + offset) as f64;
    let base_open = SIFT_OPEN_OPS * ir.cost_params.cpu_operator_cost;
    let scan_cost = if walks_key_order {
        base_open + k * ir.cost_params.cpu_operator_cost * 4.0
    } else {
        base_open
            + rel.pg_rows * ir.cost_params.cpu_operator_cost * 0.5
            + topk_offset_cost(rel.pg_rows, k, limit as f64, &ir.cost_params)
    };

    let force = cfg.force_agg || ir.flags.contains(QueryFlags::FORCE_AGG);
    if let Some(nc) = ir.cheapest_normal_cost()
        && !force
        && scan_cost > nc
    {
        trace.record(
            RefusalRecord::new("topn", RefusalSlug::Cost, "normal Top-N plan cheaper")
                .with_costs(scan_cost, nc),
        );
        return;
    }

    trace.mark_used("topn");
    decision.push_action(PlanAction::AddCustomPath(CustomPathSpec::TopNRows(
        TopNRowsDecision {
            rel: RelId(0),
            index_id,
            order_atts,
            order_desc,
            limit,
            offset,
            walks_key_order,
            cost: PathCost::new(
                if walks_key_order {
                    base_open
                } else {
                    scan_cost
                },
                scan_cost,
            ),
        },
    )));
}

/// Plans `SiftWinx` / `rn <= K` window-first queries and post-plan rank sorts
/// (`src/agg/order/{rank_plan,cut,latest}.c`).
pub(crate) fn plan_window_first(
    ir: &QueryIr,
    catalog: &StoreCatalogSnapshot,
    cfg: &PlannerConfig,
    decision: &mut PlanDecision,
    trace: &mut sift_plan_ir::RefusalTrace,
) {
    if !ir.flags.contains(QueryFlags::HAS_WINDOWS) || ir.window_clauses.len() != 1 {
        return;
    }
    let wc = &ir.window_clauses[0];
    let Some(limit_k) = wc.run_cond_limit.filter(|&k| k > 0) else {
        return;
    };
    let Some((rel_idx, rel)) = ir
        .rels
        .iter()
        .enumerate()
        .find(|(_, r)| r.sift_source.is_some())
    else {
        return;
    };
    let Some((index_id, store)) = first_rel_store(rel, catalog) else {
        return;
    };

    let partition_atts: Vec<i16> = wc
        .partition_by
        .iter()
        .filter_map(|p| {
            let eid = p.expr?;
            match ir.expr(strip_relabel(&ir.exprs, eid)).map(|e| &e.kind) {
                Some(ExprKind::Var { rti, attno, .. }) if *rti == rel.rti => Some(*attno),
                _ => None,
            }
        })
        .collect();
    let Some((order_atts, order_desc)) = collect_covered_order_atts(
        ir,
        rel.rti,
        store,
        &wc.order_by,
        "window_first",
        RefusalSlug::WindowFirst,
        CollectCoveredOrderAttsArgs::new(
            "window ORDER BY expression unsupported",
            "window ORDER BY column not covered by Sift store",
            trace,
        ),
    ) else {
        return;
    };

    let est_rows = (rel.pg_rows.min((limit_k as f64) * 100.0)).max(1.0);
    let cost_val = SIFT_OPEN_OPS * ir.cost_params.cpu_operator_cost
        + rel.pg_rows * ir.cost_params.cpu_operator_cost * 0.8;

    let force = cfg.force_agg || ir.flags.contains(QueryFlags::FORCE_AGG);
    if let Some(nc) = ir.cheapest_normal_cost()
        && !force
        && cost_val > nc
    {
        trace.record(
            RefusalRecord::new(
                "window_first",
                RefusalSlug::Cost,
                "normal window plan cheaper",
            )
            .with_costs(cost_val, nc),
        );
        return;
    }

    trace.mark_used("window_first");
    decision.push_action(PlanAction::AddCustomPath(CustomPathSpec::WindowFirst(
        WindowFirstDecision {
            rel: RelId(rel_idx as u32),
            index_id,
            winref: wc.winref,
            partition_atts: partition_atts.clone(),
            order_atts: order_atts.clone(),
            order_desc: order_desc.clone(),
            limit_k,
            cost: PathCost::new(cost_val, cost_val),
            rows: est_rows,
        },
    )));
    decision.push_action(PlanAction::ApplyRankSorts(RankSortDirective {
        winref: wc.winref,
        limit_k,
        partition_atts,
        order_atts,
        order_desc,
    }));
}

pub(crate) fn first_rel_store<'a>(
    rel: &sift_plan_ir::RelIr,
    catalog: &'a StoreCatalogSnapshot,
) -> Option<(sift_plan_ir::IndexId, &'a sift_plan_ir::StoreIndexSnapshot)> {
    let index_id = *rel.sift_source.as_ref()?.index_ids.first()?;
    let store = catalog.get(index_id)?;
    Some((index_id, store))
}

struct CollectCoveredOrderAttsArgs<'a3> {
    missing_msg: &'static str,
    uncovered_msg: &'static str,
    trace: &'a3 mut sift_plan_ir::RefusalTrace,
}
impl<'a3> CollectCoveredOrderAttsArgs<'a3> {
    #[inline(always)]
    fn new(
        missing_msg: &'static str,
        uncovered_msg: &'static str,
        trace: &'a3 mut sift_plan_ir::RefusalTrace,
    ) -> Self {
        Self {
            missing_msg,
            uncovered_msg,
            trace,
        }
    }
}

fn collect_covered_order_atts(
    ir: &QueryIr,
    rel_rti: u32,
    store: &sift_plan_ir::StoreIndexSnapshot,
    clauses: &[sift_plan_ir::SortGroupIr],
    pass: &'static str,
    slug: RefusalSlug,
    CollectCoveredOrderAttsArgs {
        missing_msg,
        uncovered_msg,
        trace,
    }: CollectCoveredOrderAttsArgs<'_>,
) -> Option<(Vec<i16>, Vec<bool>)> {
    let mut order_atts = Vec::new();
    let mut order_desc = Vec::new();
    for s in clauses {
        let Some(eid) = s.expr else {
            trace.record(RefusalRecord::new(pass, slug, missing_msg));
            return None;
        };
        match ir.expr(strip_relabel(&ir.exprs, eid)).map(|e| &e.kind) {
            Some(ExprKind::Var { rti, attno, .. })
                if *rti == rel_rti && store.schema.covers_att(*attno) =>
            {
                order_atts.push(*attno);
                order_desc.push(s.desc);
            }
            _ => {
                trace.record(RefusalRecord::new(pass, slug, uncovered_msg));
                return None;
            }
        }
    }
    Some((order_atts, order_desc))
}
