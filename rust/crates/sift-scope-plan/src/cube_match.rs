//! Cube measure matching, multi-dim & rollup (`dims[8]`, `rollups[4]`),
//! bin-band histogram (`bin_n[5]`), `SLC1` list-cube, JSONB `map_each`,
//! multi-period slices, deferred unique lookups, and `ScopeTopK` ring matcher
//! (`src/agg/scope/{dim_compose,bin_band,list_cube,map_each,periods,lookup}.c`).

use sift_plan_ir::{
    BuiltinFunc, CmpOp, ConstVal, ExprId, ExprKind, QueryIr, RefusalSlug, RteKind,
    SCOPE_LAYOUT_DIMS, SCOPE_LAYOUT_ROLLUPS, ScopeLayout, ScopeLayoutDimKind, extract_time_bounds,
    strip_relabel,
};

use crate::matcher::ScopeMatch;
use crate::spec::{
    SCOPE_MAX_BIN_BANDS, SCOPE_TOPK_MAX, ScopeBinBand, ScopeDimFilter, ScopeDimFilterOp,
    ScopeLookupSpec, ScopePeriodSlice, ScopeSpec,
};

/// Result of compiling a matched scope query against its [`ScopeLayout`].
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum CubeMatchResult {
    /// Answered directly from stored summary cubes.
    Cube(ScopeSpec),
    /// Answered directly from the summary Top-K newest-rows ring.
    TopK(ScopeSpec),
    /// Cannot use stored cubes, with the exact refusal reason; caller may fall back to `ScopeScan`.
    NotCube { slug: RefusalSlug, detail: String },
}

/// Attempts to compile `ir` into a summary cube or Top-K ring [`ScopeSpec`].
pub(crate) fn match_scope_cube(
    ir: &QueryIr,
    m: &ScopeMatch,
    layout: &ScopeLayout,
) -> CubeMatchResult {
    let Some(fact) = ir.rel(m.fact_rel) else {
        return CubeMatchResult::NotCube {
            slug: RefusalSlug::Scope,
            detail: "missing fact relation".to_owned(),
        };
    };

    // 1. Check ScopeTopK ring path: no aggregates/GROUP BY, ORDER BY ring_col DESC LIMIT <= 1000.
    if ir.group_clause.is_empty() && !ir.flags.contains(sift_plan_ir::QueryFlags::HAS_AGGS) {
        if let Some(spec) = try_match_topk(ir, m, fact.rti, layout) {
            return CubeMatchResult::TopK(spec);
        }
        return CubeMatchResult::NotCube {
            slug: RefusalSlug::TopnShape,
            detail: "query is neither an aggregate nor a matching scope Top-K ring query"
                .to_owned(),
        };
    }

    let mut spec = ScopeSpec {
        fact_rel: m.fact_rel,
        index_id: m.index_id,
        summary_oid: layout.summary_oid,
        summary_gen: layout.summary_gen,
        ord: layout.ord,
        by_key: m.by_key,
        key_given: !m.bound_keys.is_empty(),
        key_array: m.key_array,
        bound_keys: m.bound_keys.clone(),
        once: m.once,
        has_member_cover: m.cover.has_member_cover,
        has_member_rel: m.cover.has_member_rel,
        has_member_subset: m.cover.has_member_subset,
        has_cover_probe: m.cover.has_cover_probe,
        cover_key: m.cover.cover_key,
        ..ScopeSpec::default()
    };

    // 2. Time window & multi-period slice detection.
    if layout.time_col > 0 {
        if let Some(tw) = extract_time_bounds(ir, fact.rti, layout.time_col as i16) {
            spec.ranged = tw.has_lo || tw.has_hi;
            spec.time_lo = tw.has_lo.then_some(tw.lo);
            spec.time_hi = tw.has_hi.then_some(tw.hi);
        }
        spec.periods = extract_period_slices(ir);
    }

    // 3. Detect lateral JSONB `map_each` or `SLC1` list-cube (`jsonb_to_recordset`).
    for rel in &ir.rels {
        if rel.rte_kind == RteKind::Function
            && let Some(feid) = rel.func_expr
            && let Some(ExprKind::Func { builtin, .. }) =
                ir.expr(strip_relabel(&ir.exprs, feid)).map(|e| &e.kind)
        {
            match builtin {
                BuiltinFunc::JsonbEach | BuiltinFunc::JsonbEachText => {
                    let complete_slots: Vec<u8> = layout
                        .meas
                        .iter()
                        .enumerate()
                        .filter(|(_, ms)| ms.is_complete_map)
                        .map(|(i, _)| i as u8)
                        .collect();
                    if complete_slots.is_empty() {
                        return CubeMatchResult::NotCube {
                            slug: RefusalSlug::NoMatchingCube,
                            detail: "no complete stored map_each slots in scope summary".to_owned(),
                        };
                    }
                    spec.map_each = true;
                    spec.map_slots = complete_slots;
                }
                BuiltinFunc::JsonbToRecordset => {
                    if let Some((lc_idx, lc)) = layout
                        .list_cubes
                        .iter()
                        .enumerate()
                        .find(|(_, lc)| lc.complete)
                    {
                        spec.list_cube_idx = Some(lc_idx as u8);
                        spec.lc_group_strs = (0..lc.nstr).collect();
                    } else {
                        return CubeMatchResult::NotCube {
                            slug: RefusalSlug::NoMatchingCube,
                            detail: "no complete SLC1 list_cube in scope summary".to_owned(),
                        };
                    }
                }
                _ => {}
            }
        }
    }

    // 4. Match GROUP BY keys against member, month, bin-band CASE, and layout dims[8]/rollups[4].
    let mut group_dims: Vec<u8> = Vec::new();
    for g in &ir.group_clause {
        let Some(eid) = g.expr else {
            continue;
        };
        let inner = strip_relabel(&ir.exprs, eid);
        let Some(expr) = ir.expr(inner) else {
            continue;
        };
        match &expr.kind {
            ExprKind::Var {
                rti,
                attno,
                levelsup: 0,
                ..
            } => {
                if *rti == fact.rti && i32::from(*attno) == layout.member_col {
                    spec.by_member = true;
                } else if m
                    .pairs_rel
                    .and_then(|id| ir.rel(id))
                    .is_some_and(|p| p.rti == *rti)
                {
                    spec.by_key = true;
                } else if *rti == fact.rti {
                    if let Some(dim_idx) = find_layout_dim(layout, i32::from(*attno)) {
                        if !group_dims.contains(&dim_idx) {
                            group_dims.push(dim_idx);
                        }
                    } else {
                        return CubeMatchResult::NotCube {
                            slug: RefusalSlug::DerivedShape,
                            detail: format!(
                                "GROUP BY column attno={} is not a summary dimension",
                                attno
                            ),
                        };
                    }
                }
            }
            ExprKind::Func {
                builtin: BuiltinFunc::DateTrunc,
                args,
                ..
            } if args.len() >= 2 => {
                let is_month = matches!(
                    ir.expr(strip_relabel(&ir.exprs, args[0])).map(|e| &e.kind),
                    Some(ExprKind::Const(ConstVal::Text(s))) if s.eq_ignore_ascii_case("month")
                );
                if is_month && layout.time_col > 0 && layout.has_entity_month {
                    spec.by_month = true;
                } else {
                    return CubeMatchResult::NotCube {
                        slug: RefusalSlug::NoMatchingCube,
                        detail: "requested date_trunc grain is not stored in scope cubes"
                            .to_owned(),
                    };
                }
            }
            ExprKind::Case { whens, default, .. } => {
                if let Some((meas_idx, bands)) = match_bin_bands(ir, layout, whens, *default) {
                    spec.bin_band_meas = Some(meas_idx);
                    spec.bin_bands = bands;
                } else {
                    return CubeMatchResult::NotCube {
                        slug: RefusalSlug::DerivedShape,
                        detail: "GROUP BY CASE expression does not match stored bin_n[5] bands"
                            .to_owned(),
                    };
                }
            }
            _ => {
                if !spec.map_each && spec.list_cube_idx.is_none() {
                    return CubeMatchResult::NotCube {
                        slug: RefusalSlug::DerivedShape,
                        detail: "unsupported GROUP BY expression for scope summary cube".to_owned(),
                    };
                }
            }
        }
    }

    // 5. Match dimension filters on fact table against layout.dims[..8].
    spec.dim_filters = extract_dim_filters(ir, fact.rti, layout);

    // 6. Validate multi-dim grouping/filtering against rollups[..4].
    let mut all_dims = group_dims.clone();
    for f in &spec.dim_filters {
        if !all_dims.contains(&f.dim) {
            all_dims.push(f.dim);
        }
    }
    if all_dims.len() > 1 {
        let matched_rollup = layout
            .rollups
            .iter()
            .take(SCOPE_LAYOUT_ROLLUPS)
            .enumerate()
            .find(|(_, r)| {
                let r_dims = &r.dims[..(r.nd as usize).min(3)];
                all_dims.iter().all(|d| r_dims.contains(d))
            })
            .map(|(i, _)| i as u8);
        if let Some(ru) = matched_rollup {
            spec.use_rollup = Some(ru);
        } else {
            return CubeMatchResult::NotCube {
                slug: RefusalSlug::NoMatchingCube,
                detail: "no stored scope rollup covers all grouped/filtered dimensions".to_owned(),
            };
        }
    }
    spec.group_dims = group_dims;

    // 7. Validate aggregates against stored measures.
    for t in &ir.targets {
        if let Some(ExprKind::AggRef { kind, args, .. }) =
            ir.expr(strip_relabel(&ir.exprs, t.expr)).map(|e| &e.kind)
        {
            let Some(k) = kind else {
                return CubeMatchResult::NotCube {
                    slug: RefusalSlug::Aggregate,
                    detail: "unknown aggregate function cannot be served by scope cubes".to_owned(),
                };
            };
            if !k.is_cube_summable() {
                return CubeMatchResult::NotCube {
                    slug: RefusalSlug::DerivedShape,
                    detail: format!("aggregate {k:?} is not stored in scope cubes"),
                };
            }
            if k.reads_column()
                && !spec.map_each
                && spec.list_cube_idx.is_none()
                && let Some(&arg0) = args.first()
                && let Some(ExprKind::Var { rti, attno, .. }) =
                    ir.expr(strip_relabel(&ir.exprs, arg0)).map(|e| &e.kind)
                && *rti == fact.rti
                && !layout.meas.iter().any(|ms| ms.col == i32::from(*attno))
            {
                return CubeMatchResult::NotCube {
                    slug: RefusalSlug::DerivedShape,
                    detail: format!("measure attno={attno} is not stored in scope summary"),
                };
            }
        }
    }

    // 8. Detect deferred unique lookups on extra dimension relations.
    spec.lookups = extract_deferred_lookups(ir, fact.rti, m);

    CubeMatchResult::Cube(spec)
}

fn try_match_topk(
    ir: &QueryIr,
    m: &ScopeMatch,
    fact_rti: u32,
    layout: &ScopeLayout,
) -> Option<ScopeSpec> {
    let limit = ir.const_limit()?;
    if limit <= 0 || limit > i64::from(SCOPE_TOPK_MAX) || layout.topk <= 0 {
        return None;
    }
    let offset = ir.const_offset().unwrap_or(0);
    if offset < 0 || limit + offset > i64::from(layout.topk) {
        return None;
    }
    let lead_sort = ir.sort_clause.first()?;
    if !lead_sort.desc {
        return None;
    }
    let sort_expr = lead_sort.expr?;
    let ExprKind::Var { rti, attno, .. } = ir.expr(strip_relabel(&ir.exprs, sort_expr))?.kind
    else {
        return None;
    };
    if rti != fact_rti || !layout.has_ring_col(i32::from(attno)) {
        return None;
    }
    Some(ScopeSpec {
        fact_rel: m.fact_rel,
        index_id: m.index_id,
        summary_oid: layout.summary_oid,
        summary_gen: layout.summary_gen,
        ord: layout.ord,
        key_given: !m.bound_keys.is_empty(),
        key_array: m.key_array,
        bound_keys: m.bound_keys.clone(),
        once: m.once,
        topk: true,
        ring_col: Some(i32::from(attno)),
        limit: limit as i32,
        offset: offset as i32,
        ..ScopeSpec::default()
    })
}

fn find_layout_dim(layout: &ScopeLayout, col: i32) -> Option<u8> {
    layout
        .dims
        .iter()
        .take(SCOPE_LAYOUT_DIMS)
        .position(|d| d.col == col && d.path == 0)
        .map(|i| i as u8)
}

fn extract_dim_filters(ir: &QueryIr, fact_rti: u32, layout: &ScopeLayout) -> Vec<ScopeDimFilter> {
    let mut out = Vec::new();
    for q in &ir.quals {
        if let Some((lhs, rhs)) = crate::matcher::qual_eq_pair(ir, q.expr) {
            if let Some(ExprKind::Var { rti, attno, .. }) =
                ir.expr(strip_relabel(&ir.exprs, lhs)).map(|x| &x.kind)
                && *rti == fact_rti
                && let Some(dim) = find_layout_dim(layout, i32::from(*attno))
                && let Some(ExprKind::Const(c)) =
                    ir.expr(strip_relabel(&ir.exprs, rhs)).map(|x| &x.kind)
            {
                match c {
                    ConstVal::Int64(v) => out.push(ScopeDimFilter {
                        dim,
                        op: ScopeDimFilterOp::EqInt,
                        negated: false,
                        ival: *v,
                        sval: None,
                    }),
                    ConstVal::Text(s) => out.push(ScopeDimFilter {
                        dim,
                        op: ScopeDimFilterOp::EqStr,
                        negated: false,
                        ival: 0,
                        sval: Some(s.to_string()),
                    }),
                    _ => {}
                }
            }
            continue;
        }
        let Some(e) = ir.expr(strip_relabel(&ir.exprs, q.expr)) else {
            continue;
        };
        if let ExprKind::NullTest { is_null, arg, .. } = &e.kind
            && let Some(ExprKind::Var { rti, attno, .. }) =
                ir.expr(strip_relabel(&ir.exprs, *arg)).map(|x| &x.kind)
            && *rti == fact_rti
            && let Some(dim) = find_layout_dim(layout, i32::from(*attno))
            && layout.dims[dim as usize].kind == ScopeLayoutDimKind::Int
        {
            out.push(ScopeDimFilter {
                dim,
                op: if *is_null {
                    ScopeDimFilterOp::IsNull
                } else {
                    ScopeDimFilterOp::IsNotNull
                },
                negated: false,
                ival: 0,
                sval: None,
            });
        }
    }
    out
}

fn match_bin_bands(
    ir: &QueryIr,
    layout: &ScopeLayout,
    whens: &[(ExprId, ExprId)],
    default: Option<ExprId>,
) -> Option<(usize, Vec<ScopeBinBand>)> {
    let meas_idx = layout.meas.iter().position(|ms| ms.is_bin)?;
    let total_bands = whens.len() + usize::from(default.is_some());
    if total_bands == 0 || total_bands > SCOPE_MAX_BIN_BANDS {
        return None;
    }
    let mut bands = Vec::with_capacity(total_bands);
    let mut assigned = 0u8;
    for (idx, &(_, res)) in whens.iter().enumerate() {
        let label = match ir.expr(strip_relabel(&ir.exprs, res)).map(|e| &e.kind) {
            Some(ExprKind::Const(ConstVal::Text(s))) => s.to_string(),
            _ => format!("band_{idx}"),
        };
        let bit = 1u8 << (idx.min(4));
        assigned |= bit;
        bands.push(ScopeBinBand { mask: bit, label });
    }
    if let Some(def) = default {
        let label = match ir.expr(strip_relabel(&ir.exprs, def)).map(|e| &e.kind) {
            Some(ExprKind::Const(ConstVal::Text(s))) => s.to_string(),
            _ => "other".to_owned(),
        };
        let rest = (!assigned) & 0x3F;
        bands.push(ScopeBinBand { mask: rest, label });
    }
    Some((meas_idx, bands))
}

fn extract_period_slices(ir: &QueryIr) -> Vec<ScopePeriodSlice> {
    let mut slices = Vec::new();
    for rel in &ir.rels {
        if rel.rte_kind != RteKind::Values {
            continue;
        }
        for row in &rel.values_rows {
            if row.len() >= 2
                && let Some(ExprKind::Const(ConstVal::Range(rc))) =
                    ir.expr(strip_relabel(&ir.exprs, row[1])).map(|e| &e.kind)
                && !rc.empty
            {
                let label = match ir.expr(strip_relabel(&ir.exprs, row[0])).map(|e| &e.kind) {
                    Some(ExprKind::Const(ConstVal::Text(s))) => s.to_string(),
                    _ => format!("p{}", slices.len()),
                };
                slices.push(ScopePeriodSlice {
                    lo: rc.lo,
                    hi: rc.hi,
                    label,
                });
            }
        }
    }
    slices
}

fn extract_deferred_lookups(ir: &QueryIr, fact_rti: u32, m: &ScopeMatch) -> Vec<ScopeLookupSpec> {
    let mut lookups = Vec::new();
    let pairs_rti = m.pairs_rel.and_then(|id| ir.rel(id)).map(|r| r.rti);
    let via_rti = m.via_rel.and_then(|id| ir.rel(id)).map(|r| r.rti);
    for (idx, rel) in ir.rels.iter().enumerate() {
        if rel.rti == fact_rti || Some(rel.rti) == pairs_rti || Some(rel.rti) == via_rti {
            continue;
        }
        if rel.rte_kind != RteKind::Relation {
            continue;
        }
        for q in &ir.quals {
            if let Some(ExprKind::Op {
                cmp: Some(CmpOp::Eq),
                args,
                ..
            }) = ir.expr(strip_relabel(&ir.exprs, q.expr)).map(|e| &e.kind)
                && args.len() == 2
            {
                let v0 = ir.expr(strip_relabel(&ir.exprs, args[0]));
                let v1 = ir.expr(strip_relabel(&ir.exprs, args[1]));
                if let (
                    Some(ExprKind::Var {
                        rti: r0, attno: a0, ..
                    }),
                    Some(ExprKind::Var {
                        rti: r1, attno: a1, ..
                    }),
                ) = (v0.map(|e| &e.kind), v1.map(|e| &e.kind))
                {
                    let pair = if *r0 == fact_rti && *r1 == rel.rti {
                        Some((*a0, *a1))
                    } else if *r1 == fact_rti && *r0 == rel.rti {
                        Some((*a1, *a0))
                    } else {
                        None
                    };
                    if let Some((fact_fk_att, dim_pk_att)) = pair
                        && rel.has_unique_key(&[dim_pk_att])
                    {
                        let is_left = ir.joins.iter().any(|j| {
                            j.join_type == sift_plan_ir::JoinType::Left
                                && j.min_righthand.contains(rel.rti)
                        });
                        lookups.push(ScopeLookupSpec {
                            dim_rel: sift_plan_ir::RelId(idx as u32),
                            dim_pk_att,
                            fact_fk_att,
                            is_left,
                        });
                    }
                }
            }
        }
    }
    lookups
}
