//! Top-level scope plan selector (`Cube` vs `ScopeScan` vs `ScopeTopK` vs
//! `UnionSemiProbe` vs `Fallback`) and granule router binding
//! (`src/agg/scope/{plan,route,union_semi_probe}.c`).

use sift_cost::{SIFT_OPEN_OPS, SIFT_SCOPE_PAGE_OPS};
use sift_plan_ir::{
    CustomPathSpec, PathCost, PlanAction, QueryFlags, QueryIr, RefusalRecord, RefusalSlug,
    ScopeCubeDecision, ScopeReadiness, ScopeScanDecision, ScopeTopKDecision, StoreCatalogSnapshot,
    UnionSemiProbeSpec,
};

use crate::cube_match::{CubeMatchResult, match_scope_cube};
use crate::legs::{ScopeCounts, scope_entity_price, scope_units_price};
use crate::matcher::{ScopeMatch, ScopeMatchKind, match_scope};
use crate::spec::ScopeRouteBinding;

/// High-level outcome of scope planning.
#[derive(Clone, PartialEq, Debug)]
pub enum ScopePlanChoice {
    Cube(ScopeCubeDecision),
    ScopeScan {
        scan: ScopeScanDecision,
        route: ScopeRouteBinding,
    },
    ScopeTopK(ScopeTopKDecision),
    UnionSemiProbe(UnionSemiProbeSpec),
    Fallback(RefusalRecord),
}

impl ScopePlanChoice {
    /// Converts this choice into a [`PlanAction`] if a scope plan won.
    pub fn into_action(self) -> Result<PlanAction, Box<RefusalRecord>> {
        match self {
            Self::Cube(c) => Ok(PlanAction::AddCustomPath(CustomPathSpec::ScopeCube(c))),
            Self::ScopeScan { scan, .. } => {
                Ok(PlanAction::AddCustomPath(CustomPathSpec::ScopeScan(scan)))
            }
            Self::ScopeTopK(t) => Ok(PlanAction::AddCustomPath(CustomPathSpec::ScopeTopK(t))),
            Self::UnionSemiProbe(u) => Ok(PlanAction::AddUnionSemiProbe(u)),
            Self::Fallback(r) => Err(Box::new(r)),
        }
    }
}

/// Maps [`ScopeReadiness`] to a refusal slug when a summary cannot be read.
pub const fn readiness_refusal(readiness: ScopeReadiness) -> Option<RefusalSlug> {
    match readiness {
        ScopeReadiness::Ready => None,
        ScopeReadiness::Stale => Some(RefusalSlug::Stale),
        ScopeReadiness::Serializable => Some(RefusalSlug::Serializable),
        ScopeReadiness::TrackingUnsealed => Some(RefusalSlug::TrackingUnsealed),
        ScopeReadiness::Snapshot => Some(RefusalSlug::Snapshot),
        ScopeReadiness::Staged => Some(RefusalSlug::Staged),
        ScopeReadiness::Unlinked => Some(RefusalSlug::Unlinked),
        ScopeReadiness::Detached => Some(RefusalSlug::Detached),
    }
}

/// Selects the optimal scope plan for `ir` against `catalog`.
pub fn plan_scope(ir: &QueryIr, catalog: &StoreCatalogSnapshot) -> ScopePlanChoice {
    let Some(m) = match_scope(ir, catalog) else {
        return ScopePlanChoice::Fallback(RefusalRecord::new(
            "scope",
            RefusalSlug::Scope,
            "query join does not structurally match any declared scope relation",
        ));
    };

    let Some(idx) = catalog.get(m.index_id) else {
        return ScopePlanChoice::Fallback(RefusalRecord::new(
            "scope",
            RefusalSlug::NoSource,
            "matched scope index not present in catalog snapshot",
        ));
    };
    let Some(layout) = idx.scopes.iter().find(|s| s.ord == m.scope_ord) else {
        return ScopePlanChoice::Fallback(RefusalRecord::new(
            "scope",
            RefusalSlug::Scope,
            "scope ordinal not found in index layout",
        ));
    };

    // Check transaction isolation and readiness.
    if ir.flags.contains(QueryFlags::SERIALIZABLE) {
        return ScopePlanChoice::Fallback(RefusalRecord::new(
            "scope",
            RefusalSlug::Serializable,
            "scope summary disabled under SERIALIZABLE",
        ));
    }
    if let Some(slug) = readiness_refusal(layout.readiness) {
        return ScopePlanChoice::Fallback(RefusalRecord::new(
            "scope",
            slug,
            format!(
                "scope summary '{}' is {:?}",
                layout.key_name, layout.readiness
            ),
        ));
    }

    // 2-leg UNION covering semi-join -> UnionSemiProbe (when non-aggregate join stage or semi-probe wins).
    if m.kind == ScopeMatchKind::TwoLegUnionSemi
        && !ir.flags.contains(QueryFlags::HAS_AGGS)
        && ir.group_clause.is_empty()
    {
        let est_rows = estimate_scope_rows(ir, &m);
        let probe_cost = (SIFT_OPEN_OPS + SIFT_SCOPE_PAGE_OPS * 4.0)
            * ir.cost_params.cpu_operator_cost
            + est_rows * ir.cost_params.cpu_tuple_cost;
        return ScopePlanChoice::UnionSemiProbe(UnionSemiProbeSpec {
            fact_rel: m.fact_rel,
            index_id: m.index_id,
            scope_ord: m.scope_ord,
            bound_key: m.cover.cover_key,
            uses_semi_unique_path: ir.pg_caps.supports_semi_unique_path,
            cost: PathCost::new(probe_cost * 0.25, probe_cost),
            rows: est_rows,
        });
    }

    let normal_cost = ir.cheapest_normal_cost();
    let force_agg = ir.flags.contains(QueryFlags::FORCE_AGG);

    match match_scope_cube(ir, &m, layout) {
        CubeMatchResult::TopK(spec) => {
            let nkeys = spec.bound_keys.len().max(1) as f64;
            let cost_val = (SIFT_SCOPE_PAGE_OPS * nkeys + f64::from(spec.limit) * 2.0)
                * ir.cost_params.cpu_operator_cost;
            if let Some(nc) = normal_cost
                && !force_agg
                && cost_val > nc
            {
                return ScopePlanChoice::Fallback(
                    RefusalRecord::new("scope_topk", RefusalSlug::Cost, "normal plan cheaper")
                        .with_costs(cost_val, nc),
                );
            }
            ScopePlanChoice::ScopeTopK(ScopeTopKDecision {
                fact_rel: spec.fact_rel,
                index_id: spec.index_id,
                summary_oid: spec.summary_oid,
                scope_ord: spec.ord,
                ring_col: spec.ring_col.unwrap_or(0),
                bound_keys: spec.bound_keys,
                limit: spec.limit,
                offset: spec.offset,
                cost: PathCost::new(cost_val * 0.5, cost_val),
            })
        }
        CubeMatchResult::Cube(spec) => {
            let nkeys = spec.bound_keys.len().max(1) as f64;
            let periods = spec.periods.len().max(1) as f64;
            let pages = (nkeys * periods).max(1.0);
            let cube_cost = pages * SIFT_SCOPE_PAGE_OPS * ir.cost_params.cpu_operator_cost
                + nkeys * ir.cost_params.cpu_tuple_cost;
            if let Some(nc) = normal_cost
                && !force_agg
                && cube_cost > nc
            {
                return ScopePlanChoice::Fallback(
                    RefusalRecord::new("scope_cube", RefusalSlug::Cost, "normal plan cheaper")
                        .with_costs(cube_cost, nc),
                );
            }
            ScopePlanChoice::Cube(ScopeCubeDecision {
                fact_rel: spec.fact_rel,
                index_id: spec.index_id,
                summary_oid: spec.summary_oid,
                scope_ord: spec.ord,
                bound_keys: spec.bound_keys,
                by_key: spec.by_key,
                by_month: spec.by_month,
                by_member: spec.by_member,
                once: spec.once,
                use_rollup: spec.use_rollup,
                dim_ordinals: spec.group_dims,
                bin_band_count: spec.bin_bands.len() as u8,
                list_cube_idx: spec.list_cube_idx,
                map_each_slots: spec.map_slots,
                period_count: spec.periods.len() as u16,
                lookup_count: spec.lookups.len() as u16,
                needs_cover_proof: spec.has_member_cover || spec.has_cover_probe,
                needs_subset_proof: spec.has_member_subset,
                cost: PathCost::new(cube_cost, cube_cost),
                rows: nkeys * periods,
            })
        }
        CubeMatchResult::NotCube { slug, detail } => {
            if !idx.caps.supports_scope_router || m.bound_keys.is_empty() {
                return ScopePlanChoice::Fallback(RefusalRecord::new("scope", slug, detail));
            }
            plan_routed_scan(PlanRoutedScanArgs {
                ir,
                m: &m,
                live_rows: idx.stats.live_rows,
                total_granules: idx.stats.total_granules,
                summary_oid: layout.summary_oid,
                normal_cost,
                force_agg,
                cube_refusal: slug,
                cube_detail: detail,
            })
        }
    }
}

struct PlanRoutedScanArgs<'a0, 'a1> {
    ir: &'a0 QueryIr,
    m: &'a1 ScopeMatch,
    live_rows: f64,
    total_granules: u64,
    summary_oid: u32,
    normal_cost: Option<f64>,
    force_agg: bool,
    cube_refusal: RefusalSlug,
    cube_detail: String,
}
fn plan_routed_scan(
    PlanRoutedScanArgs {
        ir,
        m,
        live_rows,
        total_granules,
        summary_oid,
        normal_cost,
        force_agg,
        cube_refusal,
        cube_detail,
    }: PlanRoutedScanArgs<'_, '_>,
) -> ScopePlanChoice {
    let nkeys = m.bound_keys.len().max(1);
    let est_rows = estimate_scope_rows(ir, m);
    let route_share = (est_rows / live_rows.max(1.0)).clamp(0.001, 1.0);
    let units = ((total_granules.max(1) as f64) * route_share)
        .ceil()
        .max(1.0) as u64;

    let counts = ScopeCounts {
        nkeys: nkeys as u32,
        once: m.once,
        units,
        entries: est_rows.max(1.0) as u64,
        pairs: (nkeys as u64) * 50,
        key_pairs: (nkeys as u64) * 50,
        path_units: total_granules.max(1),
        path_rows: live_rows.max(1.0) as u64,
        ..ScopeCounts::default()
    };
    let scope_instr = scope_units_price(&counts);
    let entity_instr = scope_entity_price(&counts);
    let scan_cost = SIFT_OPEN_OPS * ir.cost_params.cpu_operator_cost
        + (scope_instr / 400.0) * ir.cost_params.cpu_operator_cost;

    if !force_agg && scope_instr > entity_instr {
        return ScopePlanChoice::Fallback(
            RefusalRecord::new(
                "scope_scan",
                RefusalSlug::Cost,
                format!("entity path cheaper than scope scan ({cube_detail})"),
            )
            .with_costs(scope_instr, entity_instr),
        );
    }
    if let Some(nc) = normal_cost
        && !force_agg
        && scan_cost > nc
    {
        return ScopePlanChoice::Fallback(
            RefusalRecord::new("scope_scan", cube_refusal, cube_detail).with_costs(scan_cost, nc),
        );
    }

    let route = ScopeRouteBinding {
        index_id: m.index_id,
        summary_oid,
        scope_ord: m.scope_ord,
        bound_keys: m.bound_keys.clone(),
        est_route_share: route_share,
    };
    ScopePlanChoice::ScopeScan {
        scan: ScopeScanDecision {
            fact_rel: m.fact_rel,
            index_id: m.index_id,
            summary_oid,
            scope_ord: m.scope_ord,
            bound_keys: m.bound_keys.clone(),
            once: m.once,
            route_share,
            cost: PathCost::new(scan_cost, scan_cost),
            rows: est_rows,
        },
        route,
    }
}

fn estimate_scope_rows(ir: &QueryIr, m: &ScopeMatch) -> f64 {
    let fact_rows = ir.rel(m.fact_rel).map_or(1000.0, |r| r.pg_rows.max(1.0));
    let nkeys = m.bound_keys.len().max(1) as f64;
    (fact_rows * (nkeys / 100.0).min(1.0)).max(1.0)
}
