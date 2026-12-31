//! Shared pure-Rust join-graph, equivalence-class, and unique-index validators
//! serving `dim_compose`, `lookup`, `map_each`, `plan_ext`, and `match`
//! (`src/agg/scope/{dim_compose,lookup,map_each,plan_ext,match}.c`).

pub use crate::union_probe::JT_INNER;
pub const JT_LEFT: i32 = 1;
pub const JT_SEMI: i32 = 4;

/// Compact slice span `(off, len)` into a flat `u32` RTI pool.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct RtiSpan {
    pub off: u32,
    pub len: u32,
}

/// Flat snapshot of one PG `SpecialJoinInfo`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct SpecialJoinDesc {
    pub jointype: i32,
    pub ojrelid: u32,
    pub min_lh: RtiSpan,
    pub syn_lh: RtiSpan,
    pub min_rh: RtiSpan,
    pub syn_rh: RtiSpan,
}

/// Returns the subslice of `pool` addressed by `span`.
#[inline]
pub(crate) fn span_slice(pool: &[u32], span: RtiSpan) -> &[u32] {
    let start = span.off as usize;
    let end = start.saturating_add(span.len as usize).min(pool.len());
    if start >= end { &[] } else { &pool[start..end] }
}

/// True when `pool[span]` contains `rti`.
#[inline]
pub(crate) fn span_contains(pool: &[u32], span: RtiSpan, rti: u32) -> bool {
    span_slice(pool, span).contains(&rti)
}

/// True when every element of `sub` is in `sup`.
#[inline]
pub(crate) fn span_is_subset(pool: &[u32], sub: RtiSpan, sup: &[u32]) -> bool {
    span_slice(pool, sub).iter().all(|x| sup.contains(x))
}

/// True when `pool[a]` and `pool[b]` have the exact same set of RTIs (ignoring order).
#[inline]
pub(crate) fn spans_equal_set(pool: &[u32], a: RtiSpan, b: RtiSpan) -> bool {
    let sa = span_slice(pool, a);
    let sb = span_slice(pool, b);
    sa.len() == sb.len() && sa.iter().all(|x| sb.contains(x))
}

/// Validates `fact->joininfo` against `dim_relids` (`plan_ext.c::sift_agg_scope_facts_joininfo_ok`).
///
/// Each item in `fact_ji_base` is a span of base RTIs in `ri->required_relids` (including `fact_rti`);
/// `fact_ji_full` is the full `ri->required_relids` (including outer-join `ojrelid`s).
pub fn facts_joininfo_ok(
    pool: &[u32],
    fact_rti: u32,
    dim_relids: &[u32],
    fact_ji_full: &[RtiSpan],
    sjs: &[SpecialJoinDesc],
) -> bool {
    for &req_span in fact_ji_full {
        let req = span_slice(pool, req_span);
        let mut other_rti: Option<u32> = None;
        let mut other_count = 0usize;
        for &r in req {
            if r == fact_rti {
                continue;
            }
            if !dim_relids.contains(&r) {
                // Could be an ojrelid or another rel: non-dim relid makes it fail unless checked below.
                // C does: other = bms_del_member(ri->required_relids, fact->relid);
                // requires bms_num_members(other) == 1 && bms_is_subset(other, dim_relids).
                return false;
            }
            other_rti = Some(r);
            other_count += 1;
        }
        let Some(drti) = other_rti else {
            return false;
        };
        if other_count != 1 {
            return false;
        }
        let matched = sjs.iter().any(|sj| {
            sj.jointype == JT_LEFT
                && span_contains(pool, sj.min_rh, drti)
                && spans_equal_set(pool, sj.syn_rh, sj.min_rh)
                && span_slice(pool, sj.min_rh).len() == 1
                && !req.contains(&sj.ojrelid)
        });
        if !matched {
            return false;
        }
    }
    true
}

/// Classification of a relation's `SpecialJoinInfo` placement.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum RelLeftJoin {
    Inner,
    Left(u32),
    Invalid,
}

/// Checks whether a relation `rid` has a valid single `SpecialJoinInfo` placement as a LEFT-join RHS
/// or non-outer relation (`plan_ext.c::sift_agg_scope_dim_join_edge` & `lookup.c::add_lookup_rel`).
pub fn classify_rel_left_join(
    pool: &[u32],
    rid: u32,
    fact_rti: u32,
    allow_lh_only_semi_or_left: bool,
    sjs: &[SpecialJoinDesc],
) -> RelLeftJoin {
    let mut left_oj: Option<u32> = None;
    for sj in sjs {
        if span_contains(pool, sj.min_rh, rid) || span_contains(pool, sj.syn_rh, rid) {
            if sj.jointype != JT_LEFT
                || span_slice(pool, sj.min_rh).len() != 1
                || !spans_equal_set(pool, sj.syn_rh, sj.min_rh)
                || !span_contains(pool, sj.syn_lh, fact_rti)
                || left_oj.is_some()
            {
                return RelLeftJoin::Invalid;
            }
            left_oj = Some(sj.ojrelid);
        } else if allow_lh_only_semi_or_left
            && sj.jointype != JT_SEMI
            && sj.jointype != JT_LEFT
            && (span_contains(pool, sj.min_lh, rid) || span_contains(pool, sj.syn_lh, rid))
        {
            return RelLeftJoin::Invalid;
        }
    }
    match left_oj {
        Some(oj) => RelLeftJoin::Left(oj),
        None => RelLeftJoin::Inner,
    }
}

/// Validates that `rid` does not appear in a forbidden SpecialJoinInfo position
/// (`map_each.c::sift_agg_scope_fn_rel_isolated`, `lookup.c::lookup_map_isolated`,
/// `lookup.c::period_rel_ok_lookup`).
pub fn rel_sjs_isolated(pool: &[u32], rid: u32, sjs: &[SpecialJoinDesc]) -> bool {
    for sj in sjs {
        if span_contains(pool, sj.min_rh, rid) || span_contains(pool, sj.syn_rh, rid) {
            return false;
        }
        if sj.jointype != JT_SEMI
            && sj.jointype != JT_LEFT
            && (span_contains(pool, sj.min_lh, rid) || span_contains(pool, sj.syn_lh, rid))
        {
            return false;
        }
    }
    true
}

/// How the special joins of a query join the pairs relation to the summarized table.
///
/// Returns `(has_semi, has_outer)`.
pub fn classify_pairs_sjs(
    pool: &[u32],
    fact_rti: u32,
    pairs_rti: u32,
    folded_rti: u32,
    sjs: &[SpecialJoinDesc],
) -> (bool, bool) {
    let mut has_semi = false;
    let mut has_outer = false;
    for sj in sjs {
        let min_rh = span_slice(pool, sj.min_rh);
        if sj.jointype == JT_SEMI {
            let is_pairs = min_rh.len() == 1 && min_rh[0] == pairs_rti;
            let is_folded = folded_rti != 0 && min_rh.len() == 1 && min_rh[0] == folded_rti;
            if is_pairs {
                has_semi = true;
            }
            if !is_pairs && !is_folded {
                has_outer = true;
            }
        } else if sj.jointype == JT_LEFT {
            if span_contains(pool, sj.syn_rh, fact_rti)
                || span_contains(pool, sj.syn_rh, pairs_rti)
                || min_rh.len() != 1
                || !spans_equal_set(pool, sj.syn_rh, sj.min_rh)
            {
                has_outer = true;
            }
        } else if sj.jointype != JT_INNER {
            has_outer = true;
        }
    }
    (has_semi, has_outer)
}

/// Validates `fact->joininfo` for `map_each` (`map_each.c::sift_agg_scope_try_map_each`).
pub fn map_each_fact_joininfo_ok(
    pool: &[u32],
    fact_rti: u32,
    pairs_rti: u32,
    period_rti: u32,
    fact_ji_base: &[RtiSpan],
) -> bool {
    let fp = [fact_rti, pairs_rti];
    if period_rti != 0 {
        let two = [fact_rti, period_rti];
        let mut joined = false;
        for &req in fact_ji_base {
            if span_contains(pool, req, period_rti) && span_is_subset(pool, req, &two) {
                joined = true;
            } else if !span_is_subset(pool, req, &fp) {
                return false;
            }
        }
        joined
    } else {
        fact_ji_base.iter().all(|&req| span_is_subset(pool, req, &fp))
    }
}

/// One end of an equality between two tables on the key side of a scope.
#[derive(Clone, Copy, Debug)]
pub struct KeyEdge {
    pub rel: i32,
    /// The compared column has no value twice.
    pub unique: bool,
}

/// `edges` join `rels` tables into a tree under `root`, each on a unique column of the lower table.
pub fn is_key_tree(root: i32, rels: usize, mut edges: Vec<[KeyEdge; 2]>) -> bool {
    let mut reached = vec![root];
    while let Some(at) = edges.iter().position(|edge| edge.iter().any(|end| reached.contains(&end.rel))) {
        let [a, b] = edges.swap_remove(at);
        let child = if reached.contains(&a.rel) { b } else { a };
        if !child.unique || reached.contains(&child.rel) {
            return false;
        }
        reached.push(child.rel);
    }
    edges.is_empty() && reached.len() == rels
}
