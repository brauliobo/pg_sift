//! Lateral unnest aggregate planning: `unnest(array)`, `jsonb_each`,
//! `jsonb_each_text`, `jsonb_to_recordset`, and `EXISTS`-over-array compilation
//! (`src/agg/unnest/*`, `src/agg/exists_*`).

use sift_cost::{SIFT_OPEN_MAP_OPS, SIFT_OPEN_OPS};
use sift_plan_ir::{
    BuiltinFunc, CustomPathSpec, ExprId, ExprKind, PathCost, PlanAction, PlanDecision, QualId,
    QueryIr, RefusalRecord, RefusalSlug, RelId, RteKind, StoreCatalogSnapshot, SubLinkType,
    UnnestKind, UnnestPathDecision, strip_relabel,
};

use crate::PlannerConfig;
use crate::jsonb_safety::{JsonbSafetyVerdict, check_jsonb_safety};

/// Plans lateral array / JSONB / recordset unnest or `EXISTS`-over-array aggregates.
pub(crate) fn plan_unnest_agg(
    ir: &QueryIr,
    catalog: &StoreCatalogSnapshot,
    cfg: &PlannerConfig,
    decision: &mut PlanDecision,
    trace: &mut sift_plan_ir::RefusalTrace,
) {
    // 1. Check lateral function RTE (`unnest`, `jsonb_each`, `jsonb_each_text`, `jsonb_to_recordset`).
    if let Some((u_idx, unnest_rel)) = ir
        .rels
        .iter()
        .enumerate()
        .find(|(_, r)| r.rte_kind == RteKind::Function && !r.lateral_relids.is_empty())
    {
        let Some(fact_rti) = unnest_rel.lateral_relids.iter().next() else {
            return;
        };
        let Some((fact_id, _)) = ir.rel_by_rti(fact_rti) else {
            return;
        };
        let Some(feid) = unnest_rel.func_expr else {
            return;
        };
        let Some((kind, source_att)) = classify_unnest_func(ir, feid, fact_rti) else {
            return;
        };
        emit_unnest_plan(EmitUnnestPlanArgs {
            ir,
            catalog,
            cfg,
            fact_id,
            unnest_id: RelId(u_idx as u32),
            kind,
            source_att,
            decision,
            trace,
        });
        return;
    }

    // 2. Check `EXISTS (SELECT 1 FROM unnest(fact.arr) ...)` SubLink in WHERE.
    for q in &ir.quals {
        if let Some(ExprKind::SubLink {
            sublink_type: SubLinkType::Exists,
            testexpr: Some(te),
            ..
        }) = ir.expr(strip_relabel(&ir.exprs, q.expr)).map(|e| &e.kind)
            && let Some((fact_id, fact)) = ir
                .rels
                .iter()
                .enumerate()
                .find(|(_, r)| r.sift_source.is_some())
                .map(|(i, r)| (RelId(i as u32), r))
            && let Some((_, source_att)) = classify_unnest_func(ir, *te, fact.rti)
        {
            emit_unnest_plan(EmitUnnestPlanArgs {
                ir,
                catalog,
                cfg,
                fact_id,
                unnest_id: fact_id,
                kind: UnnestKind::ExistsArray,
                source_att,
                decision,
                trace,
            });
            return;
        }
    }
}

struct EmitUnnestPlanArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    ir: &'a0 QueryIr,
    catalog: &'a1 StoreCatalogSnapshot,
    cfg: &'a2 PlannerConfig,
    fact_id: RelId,
    unnest_id: RelId,
    kind: UnnestKind,
    source_att: i16,
    decision: &'a3 mut PlanDecision,
    trace: &'a4 mut sift_plan_ir::RefusalTrace,
}
fn emit_unnest_plan(
    EmitUnnestPlanArgs {
        ir,
        catalog,
        cfg,
        fact_id,
        unnest_id,
        kind,
        source_att,
        decision,
        trace,
    }: EmitUnnestPlanArgs<'_, '_, '_, '_, '_>,
) {
    let Some(fact) = ir.rel(fact_id) else {
        return;
    };
    let Some(src) = &fact.sift_source else {
        trace.record(
            RefusalRecord::new(
                "unnest",
                RefusalSlug::NoSource,
                "no Sift store on fact relation",
            )
            .with_rows(fact.pg_rows),
        );
        return;
    };
    let Some(&index_id) = src.index_ids.first() else {
        return;
    };
    let Some(store) = catalog.get(index_id) else {
        return;
    };
    if !store.schema.covers_att(source_att) {
        trace.record(
            RefusalRecord::new(
                "unnest",
                RefusalSlug::Where,
                format!("unnest source column attno={source_att} not covered by store"),
            )
            .with_rows(fact.pg_rows),
        );
        return;
    }

    if let JsonbSafetyVerdict::Unsafe(refusal) = check_jsonb_safety(ir, fact.rti, store) {
        trace.record((*refusal).with_rows(fact.pg_rows));
        return;
    }

    let unnest_rti = ir.rel(unnest_id).map_or(fact.rti, |r| r.rti);
    let elem_quals: Vec<QualId> = ir
        .quals
        .iter()
        .enumerate()
        .filter(|(_, q)| q.required_relids.contains(unnest_rti))
        .map(|(i, _)| QualId(i as u32))
        .collect();

    // Late materialization applies when element quals selectively prune before payload decode.
    let late_materialize = !elem_quals.is_empty() && kind != UnnestKind::ExistsArray;
    let avg_fanout = ir
        .rel(unnest_id)
        .filter(|_| unnest_id != fact_id)
        .map_or(4.0, |r| r.pg_rows.max(1.0));
    let est_rows = (fact.pg_rows * avg_fanout).max(1.0);

    let open_ops = if matches!(kind, UnnestKind::JsonbEach | UnnestKind::JsonbEachText)
        && store.caps.supports_jsonb_shred
    {
        SIFT_OPEN_MAP_OPS
    } else {
        SIFT_OPEN_OPS
    };
    let open = open_ops * ir.cost_params.cpu_operator_cost;
    let total = open + est_rows * ir.cost_params.cpu_operator_cost * 1.5;

    if !crate::join::check_cost_against_normal(
        ir,
        cfg,
        total,
        fact.pg_rows,
        "unnest",
        "normal unnest plan cheaper",
        trace,
    ) {
        return;
    }

    let (group_keys, agg_exprs) = crate::join::collect_group_and_agg_exprs(ir);

    trace.mark_used("unnest");
    decision.push_action(PlanAction::AddCustomPath(CustomPathSpec::UnnestAgg(
        UnnestPathDecision {
            fact_rel: fact_id,
            unnest_rel: unnest_id,
            index_id,
            kind,
            source_att,
            late_materialize,
            elem_quals,
            group_keys,
            agg_exprs,
            est_rows,
            cost: PathCost::new(total, total),
        },
    )));
}

fn classify_unnest_func(ir: &QueryIr, feid: ExprId, fact_rti: u32) -> Option<(UnnestKind, i16)> {
    let e = ir.expr(strip_relabel(&ir.exprs, feid))?;
    let ExprKind::Func { builtin, args, .. } = &e.kind else {
        return None;
    };
    let kind = match builtin {
        BuiltinFunc::Unnest => UnnestKind::ArrayUnnest,
        BuiltinFunc::JsonbEach => UnnestKind::JsonbEach,
        BuiltinFunc::JsonbEachText => UnnestKind::JsonbEachText,
        BuiltinFunc::JsonbToRecordset => UnnestKind::JsonbToRecordset,
        _ => return None,
    };
    let &arg0 = args.first()?;
    let ExprKind::Var { rti, attno, .. } = ir.expr(strip_relabel(&ir.exprs, arg0))?.kind else {
        return None;
    };
    if rti != fact_rti || attno <= 0 {
        return None;
    }
    Some((kind, attno))
}
