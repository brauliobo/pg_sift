//! Safe CTE LEFT-JOIN spine, grouped barrier, tautological join qual, EC-safe
//! qual, and lateral-after-body evaluators (`src/agg/plan/cte_read_left.c`).

use std::collections::BTreeSet;

use super::{
    FN_HAS_QUALS, FN_TRUE_QUALS, FROM_KIND_FROM, FROM_KIND_JOIN, FROM_KIND_REF, FlatFromNode,
    JOIN_KIND_INNER, JOIN_KIND_LEFT, QF_CTES, QF_DISTINCT, QF_FROM_ONE, QF_FROM_ONE_FN,
    QF_FROM_ONE_JOIN, QF_FROM_ONE_REF, QF_GROUP, QF_GSETS, QF_HAS_AGGS, QF_HAS_JT, QF_HAVING,
    QF_JT_QUALS, QF_LIMIT, QF_MOD_CTE, QF_OFFSET, QF_RLS, QF_ROWMARKS, QF_SELECT, QF_SETOP,
    QF_SUBLINKS, QF_TARGET_SRFS, QF_WINDOW,
};

/// Spine proof modes matching `SiftCteSpineProof`.
pub const SPINE_PROOF_NONEMPTY: u8 = 0;
pub const SPINE_PROOF_DISTINCT: u8 = 1;
pub const SPINE_PROOF_NONCONSTANT: u8 = 2;

/// Action returned by [`spine_hop_query_step`].
pub const SPINE_ACT_STOP_FAIL: u8 = 0;
pub const SPINE_ACT_TARGET_SERIES: u8 = 1;
pub const SPINE_ACT_SERIES: u8 = 2;
pub const SPINE_ACT_CONTINUE: u8 = 3;

/// Action returned by [`grouped_barrier_step`].
pub const GBAR_FAIL: u8 = 0;
pub const GBAR_SETOP: u8 = 1;
pub const GBAR_OK: u8 = 2;
pub const GBAR_PASSTHROUGH: u8 = 3;

/// Action returned by [`left_spine_eval_quals`].
pub const LSPINE_FAIL: u8 = 0;
pub const LSPINE_NONEMPTY: u8 = 1;
pub const LSPINE_DISTINCT: u8 = 2;

/// EC qual safety flags matching `cte_read_int.h`.
pub const EC_ALLOW_EXPR_EQ: u8 = 1;
pub const EC_LEVEL0_ONLY: u8 = 2;
pub const EC_ALLOW_IS_NULL: u8 = 4;
pub const EC_ALLOW_NON_HASH_OP: u8 = 8;

/// EC conjunct node kinds.
pub const EC_KIND_OTHER: u8 = 0;
pub const EC_KIND_CONST: u8 = 1;
pub const EC_KIND_NULLTEST: u8 = 2;
pub const EC_KIND_OPEXPR: u8 = 3;

/// EC conjunct packed entry stride (`4` `u32` words per conjunct).
pub const EC_CONJ_STRIDE: usize = 4;

/// EC conjunct boolean flags in `w0 >> 8`.
pub const ECF_CONST_NULL: u32 = 1 << 0;
pub const ECF_CONST_TRUE: u32 = 1 << 1;
pub const ECF_HAS_LEVEL0: u32 = 1 << 2;
pub const ECF_NT_IS_NOT_NULL: u32 = 1 << 3;
pub const ECF_NT_IS_NULL: u32 = 1 << 4;
pub const ECF_NT_ARGISROW: u32 = 1 << 5;
pub const ECF_LHS_PRESENT: u32 = 1 << 6;
pub const ECF_LHS_IS_VAR: u32 = 1 << 7;
pub const ECF_LHS_HAS_VAR: u32 = 1 << 8;
pub const ECF_OP_NARGS_2: u32 = 1 << 9;
pub const ECF_OP_BUILTIN: u32 = 1 << 10;
pub const ECF_OP_HASHJOINABLE: u32 = 1 << 11;
pub const ECF_OP_MAY_RAISE: u32 = 1 << 12;
pub const ECF_CONST_ARG_NULL: u32 = 1 << 13;

/// Verifies `values_multi_nonempty`: every tracked column must have at least
/// two distinct non-null values (marked `has_diff[col] == 1`).
pub fn values_multi_nonempty_ok(
    has_tracked: bool,
    nrows: i32,
    bad_exprs: bool,
    col_multi: &[u8],
) -> bool {
    if !has_tracked || nrows < 2 || bad_exprs || col_multi.is_empty() {
        return false;
    }
    col_multi.iter().all(|&m| m != 0)
}

/// Evaluates one hop of `left_nonempty_walk` after resolving the subquery/CTE `q`.
pub fn spine_hop_query_step(q_flags: u64, proof: u8) -> u8 {
    let need_multi = proof != SPINE_PROOF_NONEMPTY;
    let base_ok = (q_flags & QF_SELECT) != 0
        && (q_flags & (QF_SETOP | QF_LIMIT | QF_OFFSET | QF_HAVING | QF_JT_QUALS)) == 0
        && (q_flags & QF_HAS_JT) != 0;
    if !base_ok {
        return SPINE_ACT_STOP_FAIL;
    }
    if need_multi
        && (q_flags
            & (QF_HAS_AGGS
                | QF_GROUP
                | QF_GSETS
                | QF_WINDOW
                | QF_DISTINCT
                | QF_SUBLINKS
                | QF_ROWMARKS))
            != 0
    {
        return SPINE_ACT_STOP_FAIL;
    }
    if (q_flags & QF_TARGET_SRFS) != 0 {
        return SPINE_ACT_TARGET_SERIES;
    }
    if (q_flags & QF_FROM_ONE) == 0 || (q_flags & (QF_FROM_ONE_JOIN | QF_FROM_ONE_FN)) != 0 {
        return SPINE_ACT_SERIES;
    }
    SPINE_ACT_CONTINUE
}

/// Remaps tracked output attnos through one subquery's targetList Var edges.
///
/// `entry_ok[i]` is 1 if tracked entry `i` folded and had `>= 1` Var;
/// `edge_offsets[i..=i+1]` slices `edge_triples` `(varlevelsup, varno, varattno)`.
/// Returns the sorted deduplicated inner `varattno`s, or `None` on failure.
pub fn spine_remap_tracked_vars(
    inner_is_ref: bool,
    inner_rti: i32,
    entry_ok: &[u8],
    edge_offsets: &[u32],
    edge_triples: &[i32],
) -> Option<Vec<i32>> {
    if !inner_is_ref || entry_ok.is_empty() || edge_offsets.len() != entry_ok.len() + 1 {
        return None;
    }
    let mut next = BTreeSet::new();
    for (i, &ok) in entry_ok.iter().enumerate() {
        if ok == 0 {
            return None;
        }
        let lo = edge_offsets[i] as usize;
        let hi = edge_offsets[i + 1] as usize;
        if lo >= hi || hi * 3 > edge_triples.len() {
            return None;
        }
        for k in lo..hi {
            let level = edge_triples[k * 3];
            let varno = edge_triples[k * 3 + 1];
            let attno = edge_triples[k * 3 + 2];
            if level != 0 || varno != inner_rti || attno <= 0 {
                return None;
            }
            next.insert(attno);
        }
    }
    if next.is_empty() {
        return None;
    }
    Some(next.into_iter().collect())
}

/// Evaluates `grouped_barrier_query` structural rules and passthrough tlist uniqueness.
///
/// `tlist_entries` has 4 `i32`s per non-junk target entry:
/// `(is_var, varlevelsup, varno, varattno)`.
pub fn grouped_barrier_eval(depth: i32, q_flags: u64, inner_rti: i32, tlist_entries: &[i32]) -> u8 {
    if depth > 16
        || (q_flags & QF_SELECT) == 0
        || (q_flags & (QF_TARGET_SRFS | QF_WINDOW | QF_LIMIT | QF_OFFSET | QF_ROWMARKS)) != 0
    {
        return GBAR_FAIL;
    }
    if (q_flags & QF_SETOP) != 0 {
        return if (q_flags & QF_GSETS) == 0 {
            GBAR_SETOP
        } else {
            GBAR_FAIL
        };
    }
    if (q_flags & (QF_HAS_AGGS | QF_GROUP | QF_GSETS)) != 0 {
        return GBAR_OK;
    }
    let passthrough_shape = (q_flags & (QF_HAVING | QF_DISTINCT | QF_SUBLINKS | QF_JT_QUALS)) == 0
        && (q_flags & (QF_HAS_JT | QF_FROM_ONE_REF)) == (QF_HAS_JT | QF_FROM_ONE_REF);
    if !passthrough_shape {
        return GBAR_FAIL;
    }
    let n = tlist_entries.len() / 4;
    let mut seen = BTreeSet::new();
    for i in 0..n {
        let is_var = tlist_entries[i * 4];
        let level = tlist_entries[i * 4 + 1];
        let varno = tlist_entries[i * 4 + 2];
        let attno = tlist_entries[i * 4 + 3];
        if is_var == 0 || level != 0 || varno != inner_rti || attno <= 0 || !seen.insert(attno) {
            return GBAR_FAIL;
        }
    }
    if seen.is_empty() {
        GBAR_FAIL
    } else {
        GBAR_PASSTHROUGH
    }
}

/// Constant equality rule shared by `resolve_const_setop` and `conjunct_is_tautology`.
#[inline]
pub fn const_pair_matches(
    allow_null_eq: bool,
    a_null: bool,
    a_type: u32,
    b_null: bool,
    b_type: u32,
    equal_nonnull: bool,
) -> bool {
    if allow_null_eq && a_null && b_null && a_type == b_type {
        return true;
    }
    !a_null && !b_null && equal_nonnull
}

/// Evaluates `conjunct_is_tautology` from extracted operator/var/const properties.
#[allow(clippy::too_many_arguments)]
pub fn conjunct_tautology_ok(
    ns: bool,
    op_ok: bool,
    vars_level0: bool,
    sides_cross: bool,
    both_resolved: bool,
    a_null: bool,
    a_type: u32,
    b_null: bool,
    b_type: u32,
    equal_nonnull: bool,
) -> bool {
    if !op_ok || !vars_level0 || !sides_cross || !both_resolved {
        return false;
    }
    const_pair_matches(ns, a_null, a_type, b_null, b_type, equal_nonnull)
}

/// Evaluates `sift_cte_left_spine_ok` over the implicit AND conjuncts.
///
/// For each conjunct `i`:
/// - `conj_flags[i]`: bit 0 = `is_tautology`, bit 1 = `overlaps_both_sides`
/// - `var_offsets[i..=i+1]` slices `var_triples` `(varlevelsup, varno, varattno)`.
///
/// Returns `(action, tracked_attnos)`.
pub fn left_spine_eval_quals(
    l_rti: i32,
    conj_flags: &[u8],
    var_offsets: &[u32],
    var_triples: &[i32],
) -> (u8, Vec<i32>) {
    if var_offsets.len() != conj_flags.len() + 1 {
        return (LSPINE_FAIL, Vec::new());
    }
    let mut tracked = BTreeSet::new();
    for (i, &cf) in conj_flags.iter().enumerate() {
        if (cf & 2) == 0 {
            return (LSPINE_FAIL, Vec::new());
        }
        if (cf & 1) != 0 {
            continue;
        }
        let lo = var_offsets[i] as usize;
        let hi = var_offsets[i + 1] as usize;
        if lo > hi || hi * 3 > var_triples.len() {
            return (LSPINE_FAIL, Vec::new());
        }
        let mut has_lvar = false;
        for k in lo..hi {
            let level = var_triples[k * 3];
            let varno = var_triples[k * 3 + 1];
            let attno = var_triples[k * 3 + 2];
            if level == 0 && varno == l_rti {
                if attno <= 0 {
                    return (LSPINE_FAIL, Vec::new());
                }
                tracked.insert(attno);
                has_lvar = true;
            }
        }
        if !has_lvar {
            return (LSPINE_FAIL, Vec::new());
        }
    }
    if tracked.is_empty() {
        (LSPINE_NONEMPTY, Vec::new())
    } else {
        (LSPINE_DISTINCT, tracked.into_iter().collect())
    }
}

/// Evaluates one conjunct of `sift_cte_quals_ec_safe_seen` given pre-checked
/// duplicate status `is_dup`.
///
/// Returns `(ok, should_append_lhs)`.
pub fn ec_conjunct_step(
    flags: u8,
    kind: u8,
    f: u32,
    varlevelsup: i32,
    varattno: i32,
    is_dup: bool,
) -> (bool, bool) {
    let allow_expr_eq = (flags & EC_ALLOW_EXPR_EQ) != 0;
    let level0_only = (flags & EC_LEVEL0_ONLY) != 0;
    let allow_is_null = (flags & EC_ALLOW_IS_NULL) != 0;
    let allow_non_hash_op = (flags & EC_ALLOW_NON_HASH_OP) != 0;

    if kind == EC_KIND_CONST {
        let ok = (f & ECF_CONST_NULL) == 0 && (f & ECF_CONST_TRUE) != 0;
        return (ok, false);
    }
    if level0_only && (f & ECF_HAS_LEVEL0) == 0 {
        return (false, false);
    }
    if kind == EC_KIND_NULLTEST {
        let nt_ok = (f & ECF_NT_IS_NOT_NULL) != 0 || (allow_is_null && (f & ECF_NT_IS_NULL) != 0);
        if !nt_ok
            || (f & ECF_NT_ARGISROW) != 0
            || (f & ECF_LHS_IS_VAR) == 0
            || varlevelsup != 0
            || varattno <= 0
        {
            return (false, false);
        }
        if allow_is_null {
            return (!is_dup, !is_dup);
        }
        return (true, false);
    }
    if kind == EC_KIND_OPEXPR {
        if (f & ECF_OP_NARGS_2) == 0
            || (f & ECF_OP_BUILTIN) == 0
            || (!allow_non_hash_op && (f & ECF_OP_HASHJOINABLE) == 0)
            || (f & ECF_OP_MAY_RAISE) != 0
            || (f & ECF_LHS_PRESENT) == 0
            || (f & ECF_CONST_ARG_NULL) != 0
        {
            return (false, false);
        }
        let lhs_bad = if (f & ECF_LHS_IS_VAR) != 0 {
            varlevelsup != 0 || varattno <= 0
        } else {
            !allow_expr_eq || (f & ECF_LHS_HAS_VAR) == 0
        };
        if lhs_bad || is_dup {
            return (false, false);
        }
        return (true, true);
    }
    (false, false)
}

/// Evaluates `sift_cte_quals_ec_safe_seen` over packed conjunct descriptors.
///
/// Each conjunct has 4 `u32` words:
/// - `w0`: `kind` (low byte) | `flags << 8`
/// - `w1`: `lhs_varlevelsup` (`u32`, treated as `i32`)
/// - `w2`: `lhs_varattno` (`u32`, treated as `i32`)
/// - `w3`: `lhs_id` (0-based canonical ID across `prev_seen_count` and new LHS nodes)
///
/// Returns `(ok, appended_conj_indices)` preserving exact `seen_lhs` mutation
/// semantics even when a later conjunct fails.
pub fn quals_ec_safe_eval(flags: u8, prev_seen_count: u32, conjuncts: &[u32]) -> (bool, Vec<u32>) {
    let n = conjuncts.len() / EC_CONJ_STRIDE;
    let mut seen: BTreeSet<u32> = (0..prev_seen_count).collect();
    let mut appended = Vec::new();

    for i in 0..n {
        let base = i * EC_CONJ_STRIDE;
        let w0 = conjuncts[base];
        let kind = (w0 & 0xFF) as u8;
        let f = w0 >> 8;
        let varlevelsup = conjuncts[base + 1] as i32;
        let varattno = conjuncts[base + 2] as i32;
        let lhs_id = conjuncts[base + 3];
        let is_dup = seen.contains(&lhs_id);
        let (ok, should_append) = ec_conjunct_step(flags, kind, f, varlevelsup, varattno, is_dup);
        if !ok {
            return (false, appended);
        }
        if should_append {
            seen.insert(lhs_id);
            appended.push(i as u32);
        }
    }
    (true, appended)
}

/// Returns whether a flattened FROM/JOIN tree contains `RangeTblRef(rti)`.
pub fn from_contains_rti(nodes: &[u32], children: &[u32], idx: usize, rti: u32) -> bool {
    let Some(n) = FlatFromNode::get(nodes, idx) else {
        return false;
    };
    match n.kind {
        FROM_KIND_REF => n.rti == rti,
        FROM_KIND_FROM => {
            let lo = n.child_a as usize;
            let hi = lo.saturating_add(n.child_b as usize).min(children.len());
            children[lo..hi]
                .iter()
                .any(|&c| from_contains_rti(nodes, children, c as usize, rti))
        }
        FROM_KIND_JOIN => {
            from_contains_rti(nodes, children, n.child_a as usize, rti)
                || from_contains_rti(nodes, children, n.child_b as usize, rti)
        }
        _ => false,
    }
}

/// Evaluates `lat_join_after_uncond_ok` over a flattened FROM/JOIN tree.
pub fn lat_join_after_uncond_ok(
    nodes: &[u32],
    children: &[u32],
    idx: usize,
    rti: u32,
    allow_where: bool,
) -> bool {
    let Some(n) = FlatFromNode::get(nodes, idx) else {
        return false;
    };
    match n.kind {
        FROM_KIND_REF => n.rti == rti,
        FROM_KIND_FROM => {
            if !allow_where && n.has(FN_HAS_QUALS) {
                return false;
            }
            let lo = n.child_a as usize;
            let hi = lo.saturating_add(n.child_b as usize).min(children.len());
            for &c in &children[lo..hi] {
                if from_contains_rti(nodes, children, c as usize, rti) {
                    return lat_join_after_uncond_ok(nodes, children, c as usize, rti, allow_where);
                }
            }
            false
        }
        FROM_KIND_JOIN => {
            let true_quals = n.has(FN_TRUE_QUALS);
            if from_contains_rti(nodes, children, n.child_a as usize, rti) {
                return (n.join_kind == JOIN_KIND_LEFT
                    || (n.join_kind == JOIN_KIND_INNER && true_quals))
                    && lat_join_after_uncond_ok(
                        nodes,
                        children,
                        n.child_a as usize,
                        rti,
                        allow_where,
                    );
            }
            if from_contains_rti(nodes, children, n.child_b as usize, rti) {
                return (n.join_kind == JOIN_KIND_INNER || n.join_kind == JOIN_KIND_LEFT)
                    && true_quals
                    && lat_join_after_uncond_ok(
                        nodes,
                        children,
                        n.child_b as usize,
                        rti,
                        allow_where,
                    );
            }
            false
        }
        _ => false,
    }
}

/// Query-shape gate for outer query of `sift_cte_lateral_subq_after_body_ok` /
/// `sift_cte_lateral_fn_after_body_ok`.
pub fn lat_outer_query_ok(q_flags: u64, uncond_nonempty: bool, lat_rti: i32, nrtable: i32) -> bool {
    uncond_nonempty
        && (q_flags & QF_SELECT) != 0
        && (q_flags & (QF_SETOP | QF_LIMIT | QF_OFFSET | QF_ROWMARKS)) == 0
        && (q_flags & QF_HAS_JT) != 0
        && lat_rti >= 1
        && lat_rti <= nrtable
}

/// Query-shape gate for inner lateral subquery in `sift_cte_lateral_subq_after_body_ok`.
pub fn lat_inner_subquery_ok(sub_flags: u64) -> bool {
    (sub_flags & QF_SELECT) != 0
        && (sub_flags
            & (QF_MOD_CTE
                | QF_RLS
                | QF_LIMIT
                | QF_OFFSET
                | QF_SETOP
                | QF_CTES
                | QF_ROWMARKS
                | QF_HAS_AGGS
                | QF_WINDOW
                | QF_SUBLINKS
                | QF_TARGET_SRFS
                | QF_GROUP
                | QF_GSETS
                | QF_HAVING
                | QF_DISTINCT))
            == 0
        && (sub_flags & (QF_HAS_JT | QF_FROM_ONE)) == (QF_HAS_JT | QF_FROM_ONE)
}
