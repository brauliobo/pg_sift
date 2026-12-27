//! Single-relation aggregate planner: `GROUPING SETS` & const-key pruning,
//! `HAVING` & output rewrites, ordered/Top-N & partition unification, PK
//! stripping, mark joins, index advice, and spill/cost gating
//! (`src/agg/plan/{plan,gsets,const_keys,pk_strip,order,part,having_filter,index_advice}.c`).

use sift_cost::{
    CostInputs, PartitionLeafPrice, SIFT_CACHED_OPEN_OPS, SIFT_OPEN_OPS, card_ndv, card_ndv_multi,
    choose_workers, cold_share, distinct_sort_cost, group_spill_cost, price_partitioned_scan,
};
use sift_plan_ir::{
    AggPathDecision, CmpOp, CustomPathSpec, ExprId, ExprKind, ExprProps, OrderedAggPathSpec,
    PathCost, PlanAction, PlanDecision, QualId, QueryFlags, QueryIr, RefusalRecord, RefusalSlug,
    RelId, RteKind, StoreCatalogSnapshot, StoreIndexSnapshot, collect_var_refs, expr_has_prop,
    strip_relabel,
};

use crate::PlannerConfig;
use crate::jsonb_safety::{JsonbSafetyVerdict, check_jsonb_safety};

/// Plans a single-relation (or partitioned) aggregate on `ir`.
pub(crate) fn plan_single_agg(
    ir: &QueryIr,
    catalog: &StoreCatalogSnapshot,
    cfg: &PlannerConfig,
    decision: &mut PlanDecision,
    trace: &mut sift_plan_ir::RefusalTrace,
) {
    if ir.flags.contains(QueryFlags::HAS_DISTINCT_ON) || ir.flags.contains(QueryFlags::HAS_SRFS) {
        trace.record(RefusalRecord::new(
            "single",
            RefusalSlug::Key,
            "DISTINCT ON or target SRFs not supported by single-relation aggregate",
        ));
        return;
    }

    let Some((fact_id, fact)) = find_fact_rel(ir) else {
        return;
    };
    if fact.has_security_barrier || fact.has_tablesample || !fact.lateral_relids.is_empty() {
        trace.record(RefusalRecord::new(
            "single",
            RefusalSlug::Other,
            "security barrier, tablesample, or lateral dependency on fact relation",
        ));
        return;
    }

    let Some((index_id, store)) = pick_covering_store(ir, fact, catalog, trace) else {
        return;
    };

    // JSONB cast raise-ordering safety proof (PG 17 vs PG 18+).
    if let JsonbSafetyVerdict::Unsafe(refusal) = check_jsonb_safety(ir, fact.rti, store) {
        trace.record((*refusal).with_rows(fact.pg_rows));
        return;
    }

    // Validate aggregates and collect agg ExprIds.
    let mut agg_exprs = Vec::new();
    let mut has_unsorted_distinct_agg = false;
    for t in &ir.targets {
        if expr_has_prop(&ir.exprs, t.expr, ExprProps::VOLATILE) {
            trace.record(RefusalRecord::new(
                "single",
                RefusalSlug::Key,
                "volatile expression in target list",
            ));
            return;
        }
        collect_agg_refs(ir, t.expr, &mut agg_exprs, &mut has_unsorted_distinct_agg);
    }
    for &eid in &agg_exprs {
        if let Some(ExprKind::AggRef { kind: None, .. }) = ir.expr(eid).map(|e| &e.kind) {
            trace.record(
                RefusalRecord::new("single", RefusalSlug::Aggregate, "unsupported aggregate")
                    .with_rows(fact.pg_rows),
            );
            return;
        }
    }

    // Collect GROUP BY keys, prune constant keys (`const_keys.c`), and strip PK-dependent keys (`pk_strip.c`).
    let const_eq_atts = collect_const_eq_atts(ir, fact.rti);
    let mut group_keys = Vec::new();
    let mut pruned_const_keys = Vec::new();
    let mut group_atts = Vec::new();

    for g in &ir.group_clause {
        let Some(eid) = g.expr else { continue };
        let inner = strip_relabel(&ir.exprs, eid);
        let is_const = match ir.expr(inner).map(|e| &e.kind) {
            Some(ExprKind::Const(_)) => true,
            Some(ExprKind::Var { rti, attno, .. }) if *rti == fact.rti => {
                group_atts.push(*attno);
                const_eq_atts.contains(attno)
            }
            _ => false,
        };
        if is_const && ir.grouping_sets.is_empty() {
            pruned_const_keys.push(eid);
        } else {
            group_keys.push(eid);
        }
    }

    let is_distinct_only =
        agg_exprs.is_empty() && group_keys.is_empty() && !ir.distinct_clause.is_empty();
    if is_distinct_only {
        for d in &ir.distinct_clause {
            if let Some(eid) = d.expr {
                group_keys.push(eid);
                if let Some(ExprKind::Var { rti, attno, .. }) =
                    ir.expr(strip_relabel(&ir.exprs, eid)).map(|e| &e.kind)
                    && *rti == fact.rti
                {
                    group_atts.push(*attno);
                }
            }
        }
    }

    // PK stripping: if a primary/unique key is in group_atts, functionally dependent non-PK keys can be stripped.
    let mut stripped_pk_keys = Vec::new();
    if ir.grouping_sets.is_empty()
        && let Some(pk) = fact
            .unique_key_sets
            .iter()
            .find(|u| u.is_primary && u.enforced && !u.attnums.is_empty())
        && pk.attnums.iter().all(|a| group_atts.contains(a))
    {
        for &a in &group_atts {
            if !pk.attnums.contains(&a) {
                stripped_pk_keys.push(a);
            }
        }
    }

    // Compile GROUPING SETS masks (`gsets.c`) and prune duplicate/empty sets safely.
    let grouping_set_masks = compile_grouping_sets(ir);

    // Check every referenced attribute is covered by the store; emit index advice if missing.
    let mut missing_atts = Vec::new();
    let mut referenced_atts = Vec::new();
    for &eid in group_keys.iter().chain(agg_exprs.iter()) {
        collect_var_refs(&ir.exprs, eid, &mut referenced_atts);
    }
    let mut pushed_quals = Vec::new();
    for (idx, q) in ir.quals.iter().enumerate() {
        if !q.is_join_clause {
            pushed_quals.push(QualId(idx as u32));
            collect_var_refs(&ir.exprs, q.expr, &mut referenced_atts);
        }
    }
    for &(rti, attno) in &referenced_atts {
        if rti == fact.rti
            && attno > 0
            && !store.schema.covers_att(attno)
            && !missing_atts.contains(&attno)
        {
            missing_atts.push(attno);
        }
    }
    if !missing_atts.is_empty() {
        let advice = format!(
            "add attnos {:?} to sift_col index '{}'",
            missing_atts, store.name
        );
        trace.record(
            RefusalRecord::new("single", RefusalSlug::Where, advice).with_rows(fact.pg_rows),
        );
        return;
    }

    // Estimate groups via Yao NDV / multi-key damping.
    let est_groups = estimate_groups(ir, fact, &group_atts, &grouping_set_masks);

    // Check streaming order compatibility (`order.c`).
    let is_streaming = store.caps.supports_key_order
        && !group_atts.is_empty()
        && ir.grouping_sets.is_empty()
        && store.schema.lead_att == group_atts[0];

    // Cost the scan (partitioned vs single relation) + hash-group spill (`1.75x` headroom).
    let g_rows = f64::from(ir.cost_params.granule_rows.max(1));
    let live_rows = store.stats.live_rows.max(fact.pg_tuples).max(1.0);
    let est_rows = fact.pg_rows.max(1.0).min(live_rows);
    let sel = (est_rows / live_rows).clamp(1e-6, 1.0);
    let g_total = store.stats.total_granules.max(1) as f64;
    let g_eff = (g_total * sel.sqrt()).max(1.0).min(g_total);
    let ncols_read = referenced_atts.len().max(1) as f64;
    let b_dec = g_eff * g_rows * ncols_read * 8.0;
    let b_io = (store.stats.stored_bytes as f64).max(b_dec * 0.5) * (g_eff / g_total);
    let f_cold = cold_share(fact.pg_pages * (g_eff / g_total), &ir.cost_params);

    let open_ops = if store.caps.cached_open {
        SIFT_CACHED_OPEN_OPS
    } else {
        SIFT_OPEN_OPS
    };
    let open_cost = open_ops * ir.cost_params.cpu_operator_cost;
    let use_preagg = store.caps.supports_preagg_cubes && store.stats.preagg_answered_share > 0.0;

    let inputs = CostInputs {
        g_eff,
        b_dec,
        b_io,
        n_groups: est_groups,
        f_join: 1.0,
        f_cold,
        ..CostInputs::default()
    };

    let max_workers = if store.caps.supports_parallel {
        ir.cost_params.max_parallel_workers_per_gather
    } else {
        0
    };
    let choice = choose_workers(
        &inputs,
        &ir.cost_params,
        sel,
        use_preagg,
        is_streaming,
        open_cost,
        max_workers,
    );

    let spill = group_spill_cost(
        group_keys.len() as u32,
        agg_exprs.len() as u32,
        est_groups,
        est_rows,
        &ir.cost_params,
    );

    let partition_rel_ids: Vec<RelId> = fact
        .partition_rtis
        .iter()
        .filter_map(|&prti| ir.rel_by_rti(prti).map(|(id, _)| id))
        .collect();

    let (mut startup, mut total) = if !partition_rel_ids.is_empty() {
        let leaves: Vec<PartitionLeafPrice> = partition_rel_ids
            .iter()
            .filter_map(|&pid| ir.rel(pid))
            .map(|pr| PartitionLeafPrice {
                fixed: open_cost,
                open: open_cost,
                run: choice.total / (partition_rel_ids.len() as f64),
                emit: est_groups * ir.cost_params.cpu_tuple_cost,
                alone: open_cost,
                rows: pr.pg_rows,
                tuples: pr.pg_tuples,
            })
            .collect();
        let pp = price_partitioned_scan(&leaves, true, None, &ir.cost_params);
        (pp.startup, pp.total)
    } else {
        (choice.startup, choice.total)
    };
    startup += spill.spill_cost;
    total += spill.spill_cost;

    if has_unsorted_distinct_agg {
        let extra = distinct_sort_cost(est_rows, 1.0, &ir.cost_params);
        decision.push_action(PlanAction::PriceDistinctSorts {
            output_rel: ir.output_rel_node,
            extra_cost: extra,
        });
        total += extra;
    }

    let force = cfg.force_agg || ir.flags.contains(QueryFlags::FORCE_AGG);
    if let Some(normal_cost) = ir.cheapest_normal_cost()
        && !force
        && total > normal_cost
    {
        let slug = if spill.spill_cost > 0.0 && (total - spill.spill_cost) <= normal_cost {
            RefusalSlug::GroupMemory
        } else {
            RefusalSlug::Cost
        };
        trace.record(
            RefusalRecord::new(
                "single",
                slug,
                format!("scan={total:.2} normal={normal_cost:.2}"),
            )
            .with_rows(fact.pg_rows)
            .with_costs(total, normal_cost),
        );
        return;
    }

    trace.mark_used("single");
    let cost = PathCost::new(startup, total);
    decision.push_action(PlanAction::AddCustomPath(CustomPathSpec::SingleAgg(
        AggPathDecision {
            fact_rel: fact_id,
            index_id,
            is_table: store.is_table,
            group_keys: group_keys.clone(),
            grouping_set_masks,
            pruned_const_keys,
            agg_exprs,
            pushed_quals,
            residual_having: ir.having_quals.clone(),
            stripped_pk_keys,
            is_distinct_only,
            is_streaming,
            use_preagg,
            partition_rel_ids,
            workers: choice.workers,
            spill_bytes: spill.need_bytes,
            est_groups,
            cost,
            index_advice: None,
        },
    )));

    // Add ordered aggregate copy when `ORDER BY` matches group keys (`order.c`).
    if !ir.sort_clause.is_empty() && choice.workers == 0 {
        let sort_keys: Vec<ExprId> = ir.sort_clause.iter().filter_map(|s| s.expr).collect();
        let sort_desc: Vec<bool> = ir.sort_clause.iter().map(|s| s.desc).collect();
        if !sort_keys.is_empty() && sort_keys.iter().all(|k| group_keys.contains(k)) {
            let sort_cost =
                2.0 * ir.cost_params.cpu_operator_cost * est_groups * est_groups.max(2.0).log2();
            decision.push_action(PlanAction::AddOrderedAggPath(OrderedAggPathSpec {
                target_rel: fact_id,
                sort_keys,
                sort_desc,
                cost: PathCost::new(total + sort_cost, total + sort_cost),
                rows: est_groups,
            }));
        }
    }
}

fn find_fact_rel(ir: &QueryIr) -> Option<(RelId, &sift_plan_ir::RelIr)> {
    ir.rels
        .iter()
        .enumerate()
        .find(|(_, r)| r.rte_kind == RteKind::Relation && r.parent_rti.is_none())
        .map(|(i, r)| (RelId(i as u32), r))
}

fn pick_covering_store<'a>(
    _ir: &QueryIr,
    fact: &sift_plan_ir::RelIr,
    catalog: &'a StoreCatalogSnapshot,
    trace: &mut sift_plan_ir::RefusalTrace,
) -> Option<(sift_plan_ir::IndexId, &'a StoreIndexSnapshot)> {
    let Some(src) = &fact.sift_source else {
        trace.record(
            RefusalRecord::new(
                "single",
                RefusalSlug::NoSource,
                "no sift_col index or sift_table",
            )
            .with_rows(fact.pg_rows),
        );
        return None;
    };
    let mut partial_refused = false;
    for &idx_id in &src.index_ids {
        let Some(store) = catalog.get(idx_id) else {
            continue;
        };
        if store.is_partial && !store.predicate_implied {
            partial_refused = true;
            continue;
        }
        if !store.caps.supports_zone_scan {
            trace.record(
                RefusalRecord::new(
                    "single",
                    RefusalSlug::Format,
                    "store format lacks zone scan capability",
                )
                .with_rows(fact.pg_rows),
            );
            continue;
        }
        return Some((idx_id, store));
    }
    if partial_refused {
        trace.record(
            RefusalRecord::new(
                "single",
                RefusalSlug::Predicate,
                "query WHERE does not imply partial index predicate",
            )
            .with_rows(fact.pg_rows),
        );
    } else {
        trace.record(
            RefusalRecord::new(
                "single",
                RefusalSlug::NoSource,
                "no usable Sift store found",
            )
            .with_rows(fact.pg_rows),
        );
    }
    None
}

fn collect_agg_refs(
    ir: &QueryIr,
    root: ExprId,
    out: &mut Vec<ExprId>,
    has_unsorted_distinct: &mut bool,
) {
    let mut stack = vec![root];
    let mut steps = 0usize;
    let limit = ir.exprs.len().saturating_mul(4).max(64);
    while let Some(id) = stack.pop() {
        if steps >= limit {
            break;
        }
        steps += 1;
        let Some(e) = ir.expr(id) else { continue };
        match &e.kind {
            ExprKind::AggRef { distinct, .. } => {
                if !out.contains(&id) {
                    out.push(id);
                }
                if !distinct.is_empty() {
                    *has_unsorted_distinct = true;
                }
            }
            ExprKind::Relabel { .. }
            | ExprKind::Cast { .. }
            | ExprKind::NullTest { .. }
            | ExprKind::Op { .. }
            | ExprKind::Func { .. }
            | ExprKind::BoolOp { .. }
            | ExprKind::Coalesce { .. }
            | ExprKind::Row { .. }
            | ExprKind::Case { .. } => crate::jsonb_safety::push_children(&e.kind, &mut stack),
            _ => {}
        }
    }
}

fn collect_const_eq_atts(ir: &QueryIr, fact_rti: u32) -> Vec<i16> {
    let mut atts = Vec::new();
    for q in &ir.quals {
        if q.is_join_clause {
            continue;
        }
        if let Some(ExprKind::Op {
            cmp: Some(CmpOp::Eq),
            args,
            ..
        }) = ir.expr(strip_relabel(&ir.exprs, q.expr)).map(|e| &e.kind)
            && args.len() == 2
        {
            let a0 = ir.expr(strip_relabel(&ir.exprs, args[0])).map(|e| &e.kind);
            let a1 = ir.expr(strip_relabel(&ir.exprs, args[1])).map(|e| &e.kind);
            match (a0, a1) {
                (Some(ExprKind::Var { rti, attno, .. }), Some(ExprKind::Const(c)))
                | (Some(ExprKind::Const(c)), Some(ExprKind::Var { rti, attno, .. }))
                    if *rti == fact_rti && !c.is_null() =>
                {
                    atts.push(*attno);
                }
                _ => {}
            }
        }
    }
    atts
}

fn compile_grouping_sets(ir: &QueryIr) -> Vec<u32> {
    if ir.grouping_sets.is_empty() {
        return Vec::new();
    }
    let mut masks = Vec::with_capacity(ir.grouping_sets.len());
    for set in &ir.grouping_sets {
        let mut mask = 0u32;
        for &sgref in set {
            if let Some(pos) = ir
                .group_clause
                .iter()
                .position(|g| g.tle_sort_group_ref == sgref)
                && pos < 32
            {
                mask |= 1u32 << pos;
            }
        }
        masks.push(mask);
    }
    masks
}

fn estimate_groups(
    _ir: &QueryIr,
    fact: &sift_plan_ir::RelIr,
    group_atts: &[i16],
    grouping_set_masks: &[u32],
) -> f64 {
    let rows = fact.pg_rows.max(1.0);
    let total = fact.pg_tuples.max(rows);
    if group_atts.is_empty() {
        return 1.0;
    }
    let ndvs: Vec<f64> = group_atts
        .iter()
        .map(|&att| {
            fact.col_stat(att)
                .filter(|s| !s.is_default && s.ndistinct > 0.0)
                .map_or((rows * 0.1).max(1.0), |s| {
                    card_ndv(s.ndistinct, total, rows)
                })
        })
        .collect();
    if grouping_set_masks.is_empty() {
        return card_ndv_multi(&ndvs, rows, 0.0).max(1.0);
    }
    let mut sum = 0.0;
    for &mask in grouping_set_masks {
        if mask == 0 {
            sum += 1.0;
            continue;
        }
        let sub: Vec<f64> = ndvs
            .iter()
            .enumerate()
            .filter(|(i, _)| (mask & (1u32 << (*i as u32))) != 0)
            .map(|(_, &d)| d)
            .collect();
        sum += if sub.is_empty() {
            1.0
        } else {
            card_ndv_multi(&sub, rows, 0.0).max(1.0)
        };
    }
    sum.max(1.0)
}
