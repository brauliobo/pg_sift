//! Pure PostgreSQL-independent classification, OID tables, and decision engines
//! for `src/agg/plan/cte_read_eval.c`.

use std::collections::BTreeSet;

use crate::pg_ast::{
    PG_CTE_MAT_DEFAULT, PG_CTE_MAT_NEVER, PG_Q_HAS_AGGS, PG_Q_HAS_DISTINCT, PG_Q_HAS_GROUP_CLAUSE,
    PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT, PG_Q_HAS_OFFSET, PG_Q_HAS_ROWMARKS,
    PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW,
};

/// PostgreSQL `fmgroids.h` OIDs for float arithmetic / widening casts safe under float-agg folding.
pub const fn is_float_arith_oid(fid: u32) -> bool {
    matches!(
        fid,
        202 | 204
            | 205
            | 216
            | 218
            | 219
            | 235
            | 236
            | 279
            | 281
            | 282
            | 283
            | 285
            | 286
            | 311
            | 316
            | 318
            | 482
            | 652
    )
}

/// PostgreSQL `fmgroids.h` OIDs for `sum(float4/8)` and `avg(float4/8)`.
pub const fn is_float_sum_avg_agg_oid(aggfnoid: u32) -> bool {
    matches!(aggfnoid, 2104 | 2105 | 2110 | 2111)
}

/// PostgreSQL `fmgroids.h` OIDs for `jsonb_to_record` / `jsonb_to_recordset`.
pub(crate) const fn is_jsonb_record_srf_oid(funcid: u32) -> bool {
    matches!(funcid, 3490 | 3491)
}

/// Evaluates `sift_cte_is_jsonb_srf_oid`.
pub const fn is_jsonb_srf_oid(funcid: u32, has_want_type: bool) -> bool {
    has_want_type || is_jsonb_record_srf_oid(funcid)
}

/// Evaluates `sift_cte_float_agg_ok`.
pub const fn float_agg_ok(
    is_normal_kind: bool,
    order_raises: bool,
    distinct_raises: bool,
    aggfnoid: u32,
    args_ok: bool,
) -> bool {
    is_normal_kind
        && !order_raises
        && !distinct_raises
        && is_float_sum_avg_agg_oid(aggfnoid)
        && args_ok
}

/// Evaluates `sift_cte_inlined`.
pub const fn cte_inlined_ok(
    mat: u8,
    refcount: i32,
    recursive: bool,
    writes_or_locks: bool,
    outer_selfref: bool,
    volatile: bool,
) -> bool {
    let mat_ok = mat == PG_CTE_MAT_NEVER || (mat == PG_CTE_MAT_DEFAULT && refcount == 1);
    mat_ok && !recursive && !writes_or_locks && (refcount <= 1 || !outer_selfref) && !volatile
}

/// Evaluates `sift_cte_body_filters`.
pub const fn cte_body_filters(
    q_flags: u32,
    has_jointree: bool,
    jt_has_quals: bool,
    jt_single_rtr: bool,
    single_rel_rte: bool,
) -> bool {
    let filter_flags = PG_Q_HAS_SUBLINKS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_DISTINCT
        | PG_Q_HAS_WINDOW;
    (q_flags & filter_flags) != 0
        || (has_jointree && (jt_has_quals || !jt_single_rtr))
        || !single_rel_rte
}

/// Evaluates whether `sift_cte_record_lat_fence` needs to fence `uncond_reach_rtis`.
pub const fn lat_fence_needed(
    q_flags: u32,
    has_any_sublink_in_where: bool,
    has_jointree: bool,
    jt_single_rtr: bool,
    single_rel_rte: bool,
) -> bool {
    let hard_flags = PG_Q_HAS_HAVING
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_DISTINCT
        | PG_Q_HAS_WINDOW;
    let semi = (q_flags & PG_Q_HAS_SUBLINKS) != 0 && has_any_sublink_in_where;
    let hard = semi || (q_flags & hard_flags) != 0;
    (q_flags & PG_Q_HAS_SUBLINKS) != 0
        || hard
        || (has_jointree && !jt_single_rtr)
        || !single_rel_rte
}

/// Evaluates `passthrough_wrapper_query`.
pub const fn is_passthrough_wrapper(
    q_flags: u32,
    has_jointree: bool,
    jt_has_quals: bool,
    jt_single_rtr: bool,
) -> bool {
    let disqual = PG_Q_HAS_SETOPS
        | PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_DISTINCT
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET;
    (q_flags & disqual) == 0 && has_jointree && !jt_has_quals && jt_single_rtr
}

#[derive(Debug)]
pub struct QueryKeepsRowsArgs {
    pub q_flags: u32,
    pub grouped_bounds_ok: bool,
    pub has_jointree: bool,
    pub jt_has_quals: bool,
    pub jt_from_len: usize,
    pub jt_first_is_rtr: bool,
    pub having_folded_ok: bool,
    pub having_has_non_agg_clause: bool,
}
/// Evaluates `keeps_rows` (part of `sift_cte_drops_rows`).
pub const fn query_keeps_rows(
    QueryKeepsRowsArgs {
        q_flags,
        grouped_bounds_ok,
        has_jointree,
        jt_has_quals,
        jt_from_len,
        jt_first_is_rtr,
        having_folded_ok,
        having_has_non_agg_clause,
    }: QueryKeepsRowsArgs,
) -> bool {
    let has_bounds = (q_flags & (PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET)) != 0;
    if has_bounds && !grouped_bounds_ok {
        return false;
    }
    if has_jointree && (jt_has_quals || jt_from_len > 1 || (jt_from_len == 1 && !jt_first_is_rtr)) {
        return false;
    }
    having_folded_ok && !having_has_non_agg_clause
}

/// Target-entry raising check descriptor for `tlist_raising_ok`.
#[derive(Copy, Clone, Debug, Default)]
pub struct TlistRaiseEntry {
    pub expr_may_raise: bool,
    pub raw_has_preagg_raise: bool,
    pub refs_reach: bool,
    pub only_jsonb_ok: bool,
    pub orig_has_lvl0_vars: bool,
    pub orig_bad_sublink: bool,
    pub stripped_may_raise: bool,
}

/// Result of `eval_tlist_raising`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TlistRaiseOutcome {
    pub ok: bool,
    pub need_fence: bool,
    pub only_jsonb: bool,
}

/// Pure decision engine for `tlist_raising_ok`.
pub fn eval_tlist_raising(
    entries: &[TlistRaiseEntry],
    has_aggs: bool,
    uncond: bool,
    where_raises: bool,
    filters: bool,
    has_uncond_reach: bool,
) -> TlistRaiseOutcome {
    let mut need_fence = false;
    let mut only_jsonb = true;
    for e in entries {
        if !e.expr_may_raise {
            continue;
        }
        if has_aggs && !e.raw_has_preagg_raise {
            continue;
        }
        if e.refs_reach {
            if !e.only_jsonb_ok {
                only_jsonb = false;
            }
            if (!has_uncond_reach && where_raises) || (!uncond && !filters) {
                return TlistRaiseOutcome {
                    ok: false,
                    need_fence,
                    only_jsonb,
                };
            }
            need_fence = true;
            continue;
        }
        if !has_uncond_reach {
            return TlistRaiseOutcome {
                ok: false,
                need_fence,
                only_jsonb,
            };
        }
        if !has_aggs
            || !uncond
            || e.orig_has_lvl0_vars
            || e.orig_bad_sublink
            || e.stripped_may_raise
        {
            return TlistRaiseOutcome {
                ok: false,
                need_fence,
                only_jsonb,
            };
        }
    }
    TlistRaiseOutcome {
        ok: true,
        need_fence,
        only_jsonb,
    }
}

/// Evaluates `sift_cte_postagg_mat_dep_ok` early query-shape eligibility.
pub const fn postagg_mat_dep_eligible(
    f_flags: u32,
    sorts_raise: bool,
    grouped_bounds_ok: bool,
) -> bool {
    let has_bounds = (f_flags & (PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET)) != 0;
    (f_flags & PG_Q_HAS_AGGS) != 0
        && (f_flags & (PG_Q_HAS_HAVING | PG_Q_HAS_SETOPS | PG_Q_HAS_ROWMARKS)) == 0
        && !sorts_raise
        && (!has_bounds || grouped_bounds_ok)
}

/// Evaluates `sift_cte_quiet_own_raises_ok` early query-shape eligibility.
pub const fn quiet_own_raises_eligible(f_flags: u32, grouped_bounds_ok: bool) -> bool {
    let has_bounds = (f_flags & (PG_Q_HAS_LIMIT | PG_Q_HAS_OFFSET)) != 0;
    (f_flags & (PG_Q_HAS_SETOPS | PG_Q_HAS_ROWMARKS)) == 0 && (!has_bounds || grouped_bounds_ok)
}

/// Evaluates `sift_cte_note_exact_reader` state transition.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ExactReaderUpdate {
    pub set_owner: bool,
    pub set_mixed: bool,
}

pub const fn eval_exact_reader_update(
    readers: i32,
    in_union: bool,
    cur_owner_is_null: bool,
    same_owner: bool,
) -> ExactReaderUpdate {
    if readers == 1 {
        ExactReaderUpdate {
            set_owner: true,
            set_mixed: false,
        }
    } else if in_union != !cur_owner_is_null || (in_union && !same_owner) {
        ExactReaderUpdate {
            set_owner: false,
            set_mixed: true,
        }
    } else {
        ExactReaderUpdate {
            set_owner: false,
            set_mixed: false,
        }
    }
}

/// Evaluates `expr_refs_rtis` set logic on extracted `vnos`, `reach_rtis`, and `jsonb_rtis`.
pub fn eval_expr_refs_rtis(
    vnos: &BTreeSet<u32>,
    reach_rtis: &BTreeSet<u32>,
    jsonb_rtis: &BTreeSet<u32>,
    has_planner_replaces: bool,
    has_outer_vars: bool,
) -> (bool, bool) {
    let refs_reach = !vnos.is_empty() && vnos.iter().any(|v| reach_rtis.contains(v));
    if !refs_reach {
        return (false, true);
    }
    let only_jsonb_ok = !jsonb_rtis.is_empty()
        && vnos.is_subset(jsonb_rtis)
        && !has_planner_replaces
        && !has_outer_vars;
    (true, only_jsonb_ok)
}
