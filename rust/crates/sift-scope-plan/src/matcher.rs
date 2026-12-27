//! Structural scope matcher: proves that a join, semi-join, CTE, or 2-leg UNION
//! in `QueryIr` equals the declared pairs of a scope, and plans member-cover /
//! subset runtime proofs (`src/agg/scope/{match,keys,cover,union_semi_probe}.c`).

use sift_plan_ir::{
    CmpOp, ConstVal, ExprKind, IndexId, JoinType, QueryIr, RelId, RteKind, ScopeLayout, SetOpKind,
    StoreCatalogSnapshot, strip_relabel,
};

use crate::legs::{ScopeLeg, canonicalize_legs};

/// How the query binds the scope relation to the fact table.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub(crate) enum ScopeMatchKind {
    /// Direct 1-hop join `fact.fk = pairs.member AND pairs.key = const/ANY(...)`.
    OneHopJoin,
    /// Semi-join (`IN`/`EXISTS`) counting each matching fact once.
    OneHopSemi,
    /// 2-hop join through `via` relation (`fact.fk = via.member AND via.via = pairs.via`).
    TwoHopJoin,
    /// Materialized CTE supplying member keys for a runtime cover/subset proof.
    CteMemberCover,
    /// 2-leg `UNION` covering semi-join (`union_semi_probe`).
    TwoLegUnionSemi,
}

/// Runtime member cover / subset proof requirement (`agg/scope/cover.c`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub(crate) struct CoverProof {
    pub has_member_cover: bool,
    pub has_member_rel: bool,
    pub has_member_subset: bool,
    pub has_cover_probe: bool,
    pub cover_key: Option<i64>,
}

/// Successful structural match of a `QueryIr` to one declared scope.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct ScopeMatch {
    pub fact_rel: RelId,
    pub pairs_rel: Option<RelId>,
    pub via_rel: Option<RelId>,
    pub index_id: IndexId,
    pub scope_ord: u32,
    pub kind: ScopeMatchKind,
    pub bound_keys: Vec<i64>,
    pub key_array: bool,
    pub once: bool,
    pub by_key: bool,
    pub cover: CoverProof,
}

/// Finds a structural match between `ir` and any scope in `catalog`.
pub(crate) fn match_scope(ir: &QueryIr, catalog: &StoreCatalogSnapshot) -> Option<ScopeMatch> {
    for (rel_idx, fact) in ir.rels.iter().enumerate() {
        let fact_id = RelId(rel_idx as u32);
        let Some(src) = &fact.sift_source else {
            continue;
        };
        for &index_id in &src.index_ids {
            let Some(idx) = catalog.get(index_id) else {
                continue;
            };
            for layout in &idx.scopes {
                let legs = canonicalize_legs(layout);
                if let Some(m) = try_match_layout(ir, fact_id, index_id, layout, &legs) {
                    return Some(m);
                }
            }
        }
    }
    None
}

fn try_match_layout(
    ir: &QueryIr,
    fact_id: RelId,
    index_id: IndexId,
    layout: &ScopeLayout,
    legs: &[ScopeLeg],
) -> Option<ScopeMatch> {
    let fact = ir.rel(fact_id)?;
    let fact_member_att = layout.member_col as i16;

    // 1. Check 2-leg UNION covering semi-join first (CTE or SetOp with 2 UNION arms).
    if let Some(m) = match_two_leg_union(ir, fact_id, fact.rti, fact_member_att, index_id, layout) {
        return Some(m);
    }

    // 2. Check 2-hop join (`fact.fk = via.member AND via.via = pairs.via AND pairs.key = K`).
    if let Some(leg2) = legs.iter().find(|l| l.is_joined())
        && let Some(m) = match_two_hop(
            ir,
            fact_id,
            fact.rti,
            fact_member_att,
            index_id,
            layout,
            leg2,
        )
    {
        return Some(m);
    }

    // 3. Check 1-hop join or semi-join (`fact.fk = pairs.member AND pairs.key = K`).
    if let Some(leg1) = legs.first()
        && let Some(m) = match_one_hop(
            ir,
            fact_id,
            fact.rti,
            fact_member_att,
            index_id,
            layout,
            leg1,
        )
    {
        return Some(m);
    }

    // 4. Check materialized CTE member cover (`fact.fk = cte.member`).
    match_cte_cover(ir, fact_id, fact.rti, fact_member_att, index_id, layout)
}

fn match_one_hop(
    ir: &QueryIr,
    fact_id: RelId,
    fact_rti: u32,
    fact_member_att: i16,
    index_id: IndexId,
    layout: &ScopeLayout,
    leg: &ScopeLeg,
) -> Option<ScopeMatch> {
    for (p_idx, pairs_rel) in ir.rels.iter().enumerate() {
        if pairs_rel.rti == fact_rti || pairs_rel.rel_oid != leg.rel_oid {
            continue;
        }
        if !has_var_eq_var(ir, fact_rti, fact_member_att, pairs_rel.rti, leg.member_att) {
            continue;
        }
        let (bound_keys, key_array) = extract_bound_keys(ir, pairs_rel.rti, leg.key_att);
        let by_key = groups_by_var(ir, pairs_rel.rti, leg.key_att);
        if bound_keys.is_empty() && !by_key {
            continue;
        }
        let is_semi = is_semi_joined(ir, pairs_rel.rti);
        let once = is_semi || (!layout.pairs_multiset && bound_keys.len() <= 1);
        return Some(ScopeMatch {
            fact_rel: fact_id,
            pairs_rel: Some(RelId(p_idx as u32)),
            via_rel: None,
            index_id,
            scope_ord: layout.ord,
            kind: if is_semi {
                ScopeMatchKind::OneHopSemi
            } else {
                ScopeMatchKind::OneHopJoin
            },
            bound_keys,
            key_array,
            once,
            by_key,
            cover: CoverProof::default(),
        });
    }
    None
}

fn match_two_hop(
    ir: &QueryIr,
    fact_id: RelId,
    fact_rti: u32,
    fact_member_att: i16,
    index_id: IndexId,
    layout: &ScopeLayout,
    leg: &ScopeLeg,
) -> Option<ScopeMatch> {
    let via_oid = leg.via_rel_oid?;
    for (v_idx, via_rel) in ir.rels.iter().enumerate() {
        if via_rel.rti == fact_rti || via_rel.rel_oid != via_oid {
            continue;
        }
        if !has_var_eq_var(
            ir,
            fact_rti,
            fact_member_att,
            via_rel.rti,
            leg.via_member_att,
        ) {
            continue;
        }
        for (p_idx, pairs_rel) in ir.rels.iter().enumerate() {
            if pairs_rel.rti == fact_rti
                || pairs_rel.rti == via_rel.rti
                || pairs_rel.rel_oid != leg.rel_oid
            {
                continue;
            }
            if !has_var_eq_var(
                ir,
                via_rel.rti,
                leg.via_join_att,
                pairs_rel.rti,
                leg.member_att,
            ) {
                continue;
            }
            let (bound_keys, key_array) = extract_bound_keys(ir, pairs_rel.rti, leg.key_att);
            let by_key = groups_by_var(ir, pairs_rel.rti, leg.key_att);
            if bound_keys.is_empty() && !by_key {
                continue;
            }
            let once = is_semi_joined(ir, pairs_rel.rti) || is_semi_joined(ir, via_rel.rti);
            return Some(ScopeMatch {
                fact_rel: fact_id,
                pairs_rel: Some(RelId(p_idx as u32)),
                via_rel: Some(RelId(v_idx as u32)),
                index_id,
                scope_ord: layout.ord,
                kind: ScopeMatchKind::TwoHopJoin,
                bound_keys,
                key_array,
                once,
                by_key,
                cover: CoverProof::default(),
            });
        }
    }
    None
}

fn match_cte_cover(
    ir: &QueryIr,
    fact_id: RelId,
    fact_rti: u32,
    fact_member_att: i16,
    index_id: IndexId,
    layout: &ScopeLayout,
) -> Option<ScopeMatch> {
    for (c_idx, cte_rel) in ir.rels.iter().enumerate() {
        if cte_rel.rte_kind != RteKind::Cte || cte_rel.rti == fact_rti {
            continue;
        }
        let Some(cte_name) = &cte_rel.cte_name else {
            continue;
        };
        let Some(cte_ir) = ir
            .ctes
            .iter()
            .find(|c| &c.name == cte_name && c.is_scope_pairs)
        else {
            continue;
        };
        if !has_var_eq_var(ir, fact_rti, fact_member_att, cte_rel.rti, 1) {
            continue;
        }
        let bound_keys = cte_ir
            .body
            .as_deref()
            .map(|b| extract_any_const_keys(b, layout.pairs_key_att))
            .unwrap_or_default();
        let is_semi = is_semi_joined(ir, cte_rel.rti);
        return Some(ScopeMatch {
            fact_rel: fact_id,
            pairs_rel: Some(RelId(c_idx as u32)),
            via_rel: None,
            index_id,
            scope_ord: layout.ord,
            kind: ScopeMatchKind::CteMemberCover,
            bound_keys,
            key_array: false,
            once: is_semi,
            by_key: false,
            cover: CoverProof {
                has_member_cover: false,
                has_member_rel: true,
                has_member_subset: is_semi,
                has_cover_probe: false,
                cover_key: None,
            },
        });
    }
    None
}

fn match_two_leg_union(
    ir: &QueryIr,
    fact_id: RelId,
    fact_rti: u32,
    fact_member_att: i16,
    index_id: IndexId,
    layout: &ScopeLayout,
) -> Option<ScopeMatch> {
    layout.via_rel_oid?;
    for (c_idx, cte_rel) in ir.rels.iter().enumerate() {
        if cte_rel.rte_kind != RteKind::Cte || cte_rel.rti == fact_rti {
            continue;
        }
        if !is_semi_joined(ir, cte_rel.rti) {
            continue;
        }
        if !has_var_eq_var(ir, fact_rti, fact_member_att, cte_rel.rti, 1) {
            continue;
        }
        let Some(cte_name) = &cte_rel.cte_name else {
            continue;
        };
        let Some(cte_ir) = ir.ctes.iter().find(|c| &c.name == cte_name) else {
            continue;
        };
        let Some(body) = cte_ir.body.as_deref() else {
            continue;
        };
        let Some(set_op) = body.set_op.as_deref() else {
            continue;
        };
        if matches!(set_op.kind, SetOpKind::Union | SetOpKind::UnionAll) && set_op.arms.len() == 2 {
            let keys0 = extract_any_const_keys(&set_op.arms[0], layout.pairs_key_att);
            let keys1 = extract_any_const_keys(&set_op.arms[1], layout.pairs_key_att);
            let common_key = keys0.first().copied().filter(|k| keys1.contains(k));
            let bound = common_key.into_iter().collect::<Vec<_>>();
            return Some(ScopeMatch {
                fact_rel: fact_id,
                pairs_rel: Some(RelId(c_idx as u32)),
                via_rel: None,
                index_id,
                scope_ord: layout.ord,
                kind: ScopeMatchKind::TwoLegUnionSemi,
                bound_keys: bound,
                key_array: false,
                once: true,
                by_key: false,
                cover: CoverProof {
                    has_member_cover: false,
                    has_member_rel: false,
                    has_member_subset: true,
                    has_cover_probe: true,
                    cover_key: common_key,
                },
            });
        }
    }
    None
}

fn is_semi_joined(ir: &QueryIr, rti: u32) -> bool {
    ir.joins
        .iter()
        .any(|j| j.join_type == JoinType::Semi && j.min_righthand.contains(rti))
}

fn has_var_eq_var(ir: &QueryIr, rti_a: u32, att_a: i16, rti_b: u32, att_b: i16) -> bool {
    let check_pair = |x: (u32, i16), y: (u32, i16)| {
        (x == (rti_a, att_a) && y == (rti_b, att_b)) || (x == (rti_b, att_b) && y == (rti_a, att_a))
    };
    for q in &ir.quals {
        let Some(e) = ir.expr(strip_relabel(&ir.exprs, q.expr)) else {
            continue;
        };
        if let ExprKind::Op {
            cmp: Some(CmpOp::Eq),
            args,
            ..
        } = &e.kind
            && args.len() == 2
            && let (Some(va), Some(vb)) = (as_var(ir, args[0]), as_var(ir, args[1]))
            && check_pair(va, vb)
        {
            return true;
        }
    }
    false
}

pub(crate) fn qual_eq_pair(
    ir: &QueryIr,
    expr: sift_plan_ir::ExprId,
) -> Option<(sift_plan_ir::ExprId, sift_plan_ir::ExprId)> {
    let e = ir.expr(strip_relabel(&ir.exprs, expr))?;
    match &e.kind {
        ExprKind::Op {
            cmp: Some(CmpOp::Eq),
            args,
            ..
        } if args.len() == 2 => Some((args[0], args[1])),
        _ => None,
    }
}

fn extract_bound_keys(ir: &QueryIr, rti: u32, att: i16) -> (Vec<i64>, bool) {
    let mut keys = Vec::new();
    let mut is_array = false;
    for q in &ir.quals {
        if let Some((a0, a1)) = qual_eq_pair(ir, q.expr) {
            if as_var(ir, a0) == Some((rti, att))
                && let Some(v) = as_i64_const(ir, a1)
            {
                keys.push(v);
            } else if as_var(ir, a1) == Some((rti, att))
                && let Some(v) = as_i64_const(ir, a0)
            {
                keys.push(v);
            }
            continue;
        }
        let Some(e) = ir.expr(strip_relabel(&ir.exprs, q.expr)) else {
            continue;
        };
        match &e.kind {
            ExprKind::ScalarArrayOp {
                cmp: Some(CmpOp::Eq),
                use_or: true,
                lhs,
                rhs,
                ..
            } if as_var(ir, *lhs) == Some((rti, att)) => {
                if let Some(ExprKind::Const(ConstVal::IntArray(arr))) =
                    ir.expr(strip_relabel(&ir.exprs, *rhs)).map(|x| &x.kind)
                {
                    keys.extend(arr.iter().copied());
                    is_array = true;
                }
            }
            _ => {}
        }
    }
    keys.sort_unstable();
    keys.dedup();
    (keys, is_array)
}

fn extract_any_const_keys(ir: &QueryIr, att: i16) -> Vec<i64> {
    let mut out = Vec::new();
    for r in &ir.rels {
        let (ks, _) = extract_bound_keys(ir, r.rti, att);
        out.extend(ks);
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn groups_by_var(ir: &QueryIr, rti: u32, att: i16) -> bool {
    ir.group_clause.iter().any(|g| {
        g.expr
            .and_then(|eid| as_var(ir, eid))
            .is_some_and(|v| v == (rti, att))
    })
}

fn as_var(ir: &QueryIr, eid: sift_plan_ir::ExprId) -> Option<(u32, i16)> {
    let inner = strip_relabel(&ir.exprs, eid);
    match ir.expr(inner)?.kind {
        ExprKind::Var {
            rti,
            attno,
            levelsup: 0,
            ..
        } => Some((rti, attno)),
        _ => None,
    }
}

fn as_i64_const(ir: &QueryIr, eid: sift_plan_ir::ExprId) -> Option<i64> {
    let inner = strip_relabel(&ir.exprs, eid);
    match &ir.expr(inner)?.kind {
        ExprKind::Const(c) => c.as_i64(),
        _ => None,
    }
}
