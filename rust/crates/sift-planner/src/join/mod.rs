//! Fact + up to 16 dimension star-join decomposition, key pushdown, non-fanout
//! & uniqueness proofs, ASOF / Grace / period / series / batch-agg join planning,
//! and raising-eval-order preservation (`src/agg/join/*`, `src/agg/star/*`).

pub mod asof_exec;
pub mod batch_agg;
pub mod empty_reads;
pub mod exec;
pub mod order_plan;
pub mod pair_period;
pub mod shape_cost;
pub mod shape_plan;
pub mod shared_dim;
use sift_cost::{
    CostInputs, SIFT_OPEN_OPS, STAR_MAX_DIMS, StarColClass, StarDimCostInput, StarJoinMode,
    StarShape, choose_workers, cold_share, lookup_keys_guess, star_dense_est, star_pass_cost,
    star_table_est,
};
use sift_plan_ir::{
    AsofCmp, AsofJoinDecision, AsofShape, CmpOp, CustomPathSpec, ExprId, ExprKind, ExprProps,
    GraceJoinDecision, JoinAggPathDecision, JoinShape, JoinType, PathCost, PlanAction,
    PlanDecision, QualId, QueryFlags, QueryIr, RefusalRecord, RefusalSlug, RelId, RteKind,
    StarDimPlan, StoreCatalogSnapshot, check_asof_shape, check_join_shape, expr_has_prop, pg_oid,
    shape_build_bytes, strip_relabel,
};

use crate::PlannerConfig;
use crate::jsonb_safety::{JsonbSafetyVerdict, check_jsonb_safety};

/// Plans a fact + up to 16 dimension star-join aggregate (`src/agg/join/plan.c`,
/// `src/agg/star/plan.c`).
pub(crate) fn plan_star_join_agg(
    ir: &QueryIr,
    catalog: &StoreCatalogSnapshot,
    cfg: &PlannerConfig,
    decision: &mut PlanDecision,
    trace: &mut sift_plan_ir::RefusalTrace,
) {
    // Identify the fact relation (largest Sift-backed base relation).
    let Some((fact_id, fact)) = ir
        .rels
        .iter()
        .enumerate()
        .filter(|(_, r)| r.rte_kind == RteKind::Relation && r.sift_source.is_some())
        .max_by(|(_, a), (_, b)| a.pg_tuples.total_cmp(&b.pg_tuples))
        .map(|(i, r)| (RelId(i as u32), r))
    else {
        return;
    };

    let Some((index_id, store)) = crate::hybrid_rank::first_rel_store(fact, catalog) else {
        return;
    };

    // Skip if any relation is a lateral unnest (handled by `unnest.rs`).
    if ir
        .rels
        .iter()
        .any(|r| r.rte_kind == RteKind::Function && !r.lateral_relids.is_empty())
    {
        return;
    }

    // Collect candidate dimension relations.
    let dim_rels: Vec<(RelId, &sift_plan_ir::RelIr)> = ir
        .rels
        .iter()
        .enumerate()
        .filter(|(i, _)| *i as u32 != fact_id.0)
        .map(|(i, r)| (RelId(i as u32), r))
        .collect();
    if dim_rels.is_empty() {
        return;
    }
    if dim_rels.len() > STAR_MAX_DIMS {
        trace.record(
            RefusalRecord::new(
                "join",
                RefusalSlug::Join,
                format!(
                    "query joins {} dimensions, exceeding max {STAR_MAX_DIMS}",
                    dim_rels.len()
                ),
            )
            .with_rows(fact.pg_rows),
        );
        return;
    }

    // JSONB cast raise-ordering safety proof.
    if let JsonbSafetyVerdict::Unsafe(refusal) = check_jsonb_safety(ir, fact.rti, store) {
        trace.record((*refusal).with_rows(fact.pg_rows));
        return;
    }

    // Check raising-eval-order preservation across join quals (`raise_order.c`).
    if let Err(refusal) = check_join_raise_order(ir, fact.rti) {
        trace.record((*refusal).with_rows(fact.pg_rows));
        return;
    }

    let budget_per_dim =
        (ir.cost_params.hash_memory_limit() / (dim_rels.len().max(1) as f64)).max(65_536.0) as u64;

    let mut dim_plans = Vec::with_capacity(dim_rels.len());
    let mut dim_cost_inputs = Vec::with_capacity(dim_rels.len());
    let mut residual_pair_quals = Vec::new();
    let mut key_share = 1.0f64;

    for &(dim_id, dim) in &dim_rels {
        let join_type = join_type_for_dim(ir, dim.rti);
        if matches!(
            join_type,
            JoinType::Full | JoinType::Right | JoinType::Other
        ) {
            trace.record(
                RefusalRecord::new(
                    "join",
                    RefusalSlug::Join,
                    format!(
                        "unsupported join type {join_type:?} for star dimension '{}'",
                        dim.name
                    ),
                )
                .with_rows(fact.pg_rows),
            );
            return;
        }

        let (fact_keys, dim_keys, pair_residuals) = extract_join_keys(ir, fact.rti, dim.rti);
        let has_residual = !pair_residuals.is_empty();
        residual_pair_quals.extend(pair_residuals);
        if fact_keys.is_empty() {
            trace.record(
                RefusalRecord::new(
                    "join",
                    RefusalSlug::Join,
                    format!("dimension '{}' has no equi-join key to fact", dim.name),
                )
                .with_rows(fact.pg_rows),
            );
            return;
        }

        // Non-fanout / uniqueness proof (`dim_guard.c`): PK/UNIQUE enforced constraint on dim_keys.
        let non_fanout = dim.has_unique_key(&dim_keys)
            || matches!(join_type, JoinType::Semi | JoinType::Anti)
            || fact.fk_constraints.iter().any(|fk| {
                fk.enforced
                    && fk.ref_rel_oid == dim.rel_oid
                    && fk.fk_attnums == fact_keys
                    && fk.ref_attnums == dim_keys
            });

        // Key pushdown share when joining on fact's leading sort column.
        if fact_keys.contains(&store.schema.lead_att) && store.schema.lead_att > 0 {
            let lead_stat = fact.col_stat(store.schema.lead_att);
            let guess = lookup_keys_guess(
                lead_stat,
                dim.pg_rows,
                dim.rte_kind == RteKind::Relation,
                None,
            );
            let est_keys = (dim.pg_rows.max(1.0) * guess).max(1.0);
            let ndv = lead_stat.map_or(fact.pg_tuples.max(1.0), |s| s.ndistinct.max(1.0));
            key_share = key_share.min((est_keys / ndv).clamp(0.001, 1.0));
        }

        // Dense vs hash probe table sizing.
        let key_classes: Vec<StarColClass> = dim_keys
            .iter()
            .map(|&a| {
                let is_int = fact
                    .col_stat(a)
                    .is_some_and(|s| s.hist_min.is_some() && s.hist_max.is_some())
                    || store
                        .schema
                        .att(a)
                        .is_some_and(|sa| pg_oid::is_int_leaf_type(sa.typid));
                if is_int {
                    StarColClass::Int
                } else {
                    StarColClass::Str
                }
            })
            .collect();

        let span = if dim_keys.len() == 1 {
            dim.col_stat(dim_keys[0])
                .and_then(|s| match (s.hist_min, s.hist_max) {
                    (Some(lo), Some(hi)) if hi >= lo => {
                        Some(((hi as f64) - (lo as f64) + 1.0).max(1.0))
                    }
                    _ => None,
                })
        } else {
            None
        };

        let star_mode = match join_type {
            JoinType::Left => StarJoinMode::Left,
            JoinType::Semi => StarJoinMode::Semi,
            JoinType::Anti => StarJoinMode::Anti,
            _ => StarJoinMode::Inner,
        };
        let shape = StarShape {
            mode: star_mode,
            key_classes,
            pay_classes: vec![StarColClass::Int],
            pay_widths: vec![8],
            budget_bytes: budget_per_dim,
            has_residual_on: has_residual,
        };
        let strs = shape.str_bytes_per_row(f64::from(dim.reltarget_width.max(8)));
        let dense_bytes = span.and_then(|sp| star_dense_est(&shape, dim.pg_rows, sp, strs));
        let est_bytes = dense_bytes.unwrap_or_else(|| star_table_est(&shape, dim.pg_rows, strs));

        dim_plans.push(StarDimPlan {
            dim_rel: dim_id,
            join_type,
            fact_key_atts: fact_keys,
            dim_key_atts: dim_keys,
            payload_atts: Vec::new(),
            non_fanout_proven: non_fanout,
            use_dense_table: dense_bytes.is_some(),
            est_rows: dim.pg_rows,
            est_bytes,
            passes: 1,
        });
        dim_cost_inputs.push(StarDimCostInput {
            shape,
            rows: dim.pg_rows,
            width: f64::from(dim.reltarget_width.max(8)),
            span,
            child_cost: dim.cheapest_cost.total,
        });
    }

    // Price fact scan + star probe/load/spill passes.
    let g_rows = f64::from(ir.cost_params.granule_rows.max(1));
    let live_rows = store.stats.live_rows.max(fact.pg_tuples).max(1.0);
    let g_total = store.stats.total_granules.max(1) as f64;
    let g_eff = (g_total * key_share).max(1.0);
    let sel = (fact.pg_rows / live_rows).clamp(1e-6, 1.0);
    let b_dec = g_eff * g_rows * 24.0;
    let b_io = (store.stats.stored_bytes as f64).max(b_dec * 0.5) * (g_eff / g_total);
    let open = SIFT_OPEN_OPS * ir.cost_params.cpu_operator_cost;
    let est_groups = (fact.pg_rows * 0.05).max(1.0);
    let inputs = CostInputs {
        g_eff,
        b_dec,
        b_io,
        n_groups: est_groups,
        f_join: 1.0,
        f_cold: cold_share(fact.pg_pages * (g_eff / g_total), &ir.cost_params),
        ..CostInputs::default()
    };
    let fact_choice = choose_workers(
        &inputs,
        &ir.cost_params,
        sel,
        false,
        false,
        open,
        if store.caps.supports_parallel {
            ir.cost_params.max_parallel_workers_per_gather
        } else {
            0
        },
    );

    let Some(pass_res) = star_pass_cost(
        &dim_cost_inputs,
        fact.pg_rows,
        fact_choice.total,
        &ir.cost_params,
    ) else {
        trace.record(
            RefusalRecord::new(
                "join",
                RefusalSlug::Join,
                "multiple dimensions require radix-spill passes simultaneously",
            )
            .with_rows(fact.pg_rows),
        );
        return;
    };

    let dim_children_cost: f64 = dim_cost_inputs.iter().map(|d| d.child_cost).sum();
    let total = fact_choice.total
        + dim_children_cost
        + pass_res.extra_cost
        + pass_res.load_cost
        + pass_res.probe_cost;
    let startup = fact_choice.startup + dim_children_cost + pass_res.load_cost;

    if !check_cost_against_normal(
        ir,
        cfg,
        total,
        fact.pg_rows,
        "join",
        "normal join plan cheaper",
        trace,
    ) {
        return;
    }

    let (group_keys, agg_exprs) = collect_group_and_agg_exprs(ir);

    trace.mark_used("join");
    decision.push_action(PlanAction::AddCustomPath(CustomPathSpec::JoinStarAgg(
        JoinAggPathDecision {
            fact_rel: fact_id,
            index_id,
            dims: dim_plans,
            residual_pair_quals,
            group_keys,
            agg_exprs,
            pushed_key_share: key_share,
            workers: fact_choice.workers,
            est_groups,
            cost: PathCost::new(startup, total),
        },
    )));
}

/// Checks raising-evaluation-order preservation for join expressions (`raise_order.c`).
pub(crate) fn check_join_raise_order(
    ir: &QueryIr,
    fact_rti: u32,
) -> Result<(), Box<RefusalRecord>> {
    let mut has_non_raising_join_filter = false;
    for q in &ir.quals {
        if !q.is_join_clause {
            continue;
        }
        let may_raise = expr_has_prop(&ir.exprs, q.expr, ExprProps::MAY_RAISE);
        let short_circ = expr_has_prop(&ir.exprs, q.expr, ExprProps::SHORT_CIRCUITS);
        if !may_raise {
            has_non_raising_join_filter = true;
            continue;
        }
        if short_circ && q.required_relids.contains(fact_rti) && has_non_raising_join_filter {
            return Err(Box::new(RefusalRecord::new(
                "join",
                RefusalSlug::Join,
                "raising join expression cannot be reordered ahead of non-raising join filter",
            )));
        }
    }
    Ok(())
}

/// Plans a lateral ASOF join (`fact LEFT|INNER JOIN LATERAL (SELECT .. LIMIT 1) ON true`).
pub(crate) fn plan_asof_join(
    ir: &QueryIr,
    decision: &mut PlanDecision,
    trace: &mut sift_plan_ir::RefusalTrace,
) {
    let Some((dim_idx, dim)) = ir.rels.iter().enumerate().find(|(_, r)| {
        r.rte_kind == RteKind::Subquery
            && !r.lateral_relids.is_empty()
            && r.subquery_limit == Some(1)
    }) else {
        return;
    };
    let Some(fact_rti) = dim.lateral_relids.iter().next() else {
        return;
    };
    let Some((fact_id, fact)) = ir.rel_by_rti(fact_rti) else {
        return;
    };

    let join_type = join_type_for_dim(ir, dim.rti);
    let mut nkey_eq = 0u32;
    let mut nts_cmp = 0u32;
    let mut ts_cmp = AsofCmp::Le;
    let mut nother = 0u32;

    for q in &ir.quals {
        if !q.required_relids.contains(dim.rti) {
            continue;
        }
        match ir.expr(strip_relabel(&ir.exprs, q.expr)).map(|e| &e.kind) {
            Some(ExprKind::Op {
                cmp: Some(CmpOp::Eq),
                ..
            }) => nkey_eq += 1,
            Some(ExprKind::Op { cmp: Some(c), .. }) => {
                nts_cmp += 1;
                ts_cmp = match c {
                    CmpOp::Lt => AsofCmp::Lt,
                    CmpOp::Le => AsofCmp::Le,
                    CmpOp::Gt => AsofCmp::Gt,
                    CmpOp::Ge => AsofCmp::Ge,
                    _ => {
                        nother += 1;
                        AsofCmp::Le
                    }
                };
            }
            _ => nother += 1,
        }
    }

    let sort_desc = matches!(ts_cmp, AsofCmp::Le | AsofCmp::Lt);
    let shape = AsofShape {
        join_type,
        on_true: true,
        single_table: true,
        limit_one: dim.subquery_limit == Some(1),
        has_offset: false,
        nsort: 1,
        sort_on_ts: true,
        sort_desc,
        nkey_eq,
        nts_cmp,
        ts_cmp,
        nother,
        types_ok: true,
    };

    match check_asof_shape(&shape) {
        Ok(spec) => {
            let cost_val = (fact.pg_rows + dim.pg_rows) * ir.cost_params.cpu_operator_cost * 2.0
                + fact.cheapest_cost.total
                + dim.cheapest_cost.total;
            trace.mark_used("asof");
            decision.push_action(PlanAction::AddCustomPath(CustomPathSpec::AsofJoin(
                AsofJoinDecision {
                    fact_rel: fact_id,
                    dim_rel: RelId(dim_idx as u32),
                    join_type,
                    spec,
                    cost: PathCost::new(dim.cheapest_cost.total, cost_val),
                    rows: fact.pg_rows,
                },
            )));
        }
        Err(_) => {
            trace.record(RefusalRecord::new(
                "asof",
                RefusalSlug::Join,
                "lateral join does not satisfy ASOF shape requirements",
            ));
        }
    }
}

/// Plans an out-of-core Grace hash join when the build side exceeds half of hash memory.
pub(crate) fn plan_grace_join(
    ir: &QueryIr,
    decision: &mut PlanDecision,
    trace: &mut sift_plan_ir::RefusalTrace,
) {
    if ir.rels.len() != 2 {
        return;
    }
    let (r0, r1) = (&ir.rels[0], &ir.rels[1]);
    let (outer_id, inner_id, outer, inner) = if r0.pg_rows >= r1.pg_rows {
        (RelId(0), RelId(1), r0, r1)
    } else {
        (RelId(1), RelId(0), r1, r0)
    };

    let join_type = join_type_for_dim(ir, inner.rti);
    let mut equi_quals = Vec::new();
    let mut residual_quals = Vec::new();
    let mut nunhashable = 0u32;

    for (idx, q) in ir.quals.iter().enumerate() {
        if !q.is_join_clause {
            continue;
        }
        match ir.expr(strip_relabel(&ir.exprs, q.expr)).map(|e| &e.kind) {
            Some(ExprKind::Op {
                cmp: Some(CmpOp::Eq),
                hashable,
                ..
            }) => {
                if *hashable {
                    equi_quals.push(QualId(idx as u32));
                } else {
                    nunhashable += 1;
                }
            }
            _ => residual_quals.push(QualId(idx as u32)),
        }
    }

    let hash_mem = ir.cost_params.hash_memory_limit() as u64;
    let shape = JoinShape {
        join_type,
        nequi: equi_quals.len() as u32,
        nother: residual_quals.len() as u32,
        nunhashable,
        build_rows: inner.pg_rows,
        build_width: f64::from(inner.reltarget_width.max(16)),
        hash_mem_bytes: hash_mem,
    };

    if let Ok(grace_type) = check_join_shape(&shape) {
        let build_bytes = shape_build_bytes(shape.build_rows, shape.build_width);
        let spill_pages = (build_bytes as f64) / 8192.0;
        let cost_val = outer.cheapest_cost.total
            + inner.cheapest_cost.total
            + spill_pages * 2.0 * ir.cost_params.seq_page_cost;
        trace.mark_used("grace");
        decision.push_action(PlanAction::AddCustomPath(CustomPathSpec::GraceHashJoin(
            GraceJoinDecision {
                outer_rel: outer_id,
                inner_rel: inner_id,
                join_type: grace_type,
                equi_quals,
                residual_quals,
                build_bytes,
                cost: PathCost::new(inner.cheapest_cost.total, cost_val),
                rows: outer.pg_rows.max(1.0),
            },
        )));
    }
}

fn join_type_for_dim(ir: &QueryIr, dim_rti: u32) -> JoinType {
    ir.joins
        .iter()
        .find(|j| j.min_righthand.contains(dim_rti))
        .map_or(JoinType::Inner, |j| j.join_type)
}

fn extract_join_keys(
    ir: &QueryIr,
    fact_rti: u32,
    dim_rti: u32,
) -> (Vec<i16>, Vec<i16>, Vec<QualId>) {
    let mut fact_keys = Vec::new();
    let mut dim_keys = Vec::new();
    let mut residual = Vec::new();

    for (idx, q) in ir.quals.iter().enumerate() {
        if !q.is_join_clause
            || !q.required_relids.contains(fact_rti)
            || !q.required_relids.contains(dim_rti)
        {
            continue;
        }
        let inner = strip_relabel(&ir.exprs, q.expr);
        if let Some(ExprKind::Op {
            cmp: Some(CmpOp::Eq),
            args,
            ..
        }) = ir.expr(inner).map(|e| &e.kind)
            && args.len() == 2
        {
            let v0 = ir.expr(strip_relabel(&ir.exprs, args[0])).map(|e| &e.kind);
            let v1 = ir.expr(strip_relabel(&ir.exprs, args[1])).map(|e| &e.kind);
            if let (
                Some(ExprKind::Var {
                    rti: r0, attno: a0, ..
                }),
                Some(ExprKind::Var {
                    rti: r1, attno: a1, ..
                }),
            ) = (v0, v1)
            {
                if *r0 == fact_rti && *r1 == dim_rti {
                    fact_keys.push(*a0);
                    dim_keys.push(*a1);
                    continue;
                }
                if *r1 == fact_rti && *r0 == dim_rti {
                    fact_keys.push(*a1);
                    dim_keys.push(*a0);
                    continue;
                }
            }
        }
        residual.push(QualId(idx as u32));
    }

    (fact_keys, dim_keys, residual)
}

pub(crate) fn check_cost_against_normal(
    ir: &QueryIr,
    cfg: &PlannerConfig,
    total: f64,
    fact_rows: f64,
    pass: &'static str,
    msg: &'static str,
    trace: &mut sift_plan_ir::RefusalTrace,
) -> bool {
    let force = cfg.force_agg || ir.flags.contains(QueryFlags::FORCE_AGG);
    if let Some(normal_cost) = ir.cheapest_normal_cost()
        && !force
        && total > normal_cost
    {
        trace.record(
            RefusalRecord::new(pass, RefusalSlug::Cost, msg)
                .with_rows(fact_rows)
                .with_costs(total, normal_cost),
        );
        return false;
    }
    true
}

pub(crate) fn collect_group_and_agg_exprs(ir: &QueryIr) -> (Vec<ExprId>, Vec<ExprId>) {
    let group_keys = ir.group_clause.iter().filter_map(|g| g.expr).collect();
    let agg_exprs = ir
        .targets
        .iter()
        .filter(|t| {
            matches!(
                ir.expr(t.expr).map(|e| &e.kind),
                Some(ExprKind::AggRef { .. })
            )
        })
        .map(|t| t.expr)
        .collect();
    (group_keys, agg_exprs)
}
