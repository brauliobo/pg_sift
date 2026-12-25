//! Safe lateral inlining, mapping association, dimension-unnest placement, and
//! unused-lateral pruning logic (`src/agg/plan/lateral_inline.c`).

use super::{
    FN_IS_FN_ROWS, FN_IS_LAT_FN, FN_IS_REL, FN_NO_ALIAS_USING, FROM_KIND_JOIN, FROM_KIND_REF,
    FlatFromNode, JOIN_KIND_INNER, JOIN_KIND_LEFT, QF_CTES, QF_DISTINCT, QF_FROM_EMPTY,
    QF_FROM_ONE, QF_FROM_ONE_FN, QF_FROM_ONE_JOIN, QF_GROUP, QF_GSETS, QF_HAS_AGGS, QF_HAVING,
    QF_JT_QUALS, QF_LIMIT, QF_LIMIT_OPT_COUNT, QF_MOD_CTE, QF_OFFSET, QF_RLS, QF_ROWMARKS,
    QF_RTABLE_EMPTY, QF_RTABLE_ONE, QF_RTABLE_THREE, QF_SELECT, QF_SETOP, QF_SORT, QF_SUBLINKS,
    QF_TARGET_SRFS, QF_WINDOW, bitset_has, bitset_is_subset, bitset_overlap, bitset_set,
};

/// Structural shape check for `sift_agg_one_row_query` (before `eval_const_expressions`).
pub fn is_one_row_shape(q_flags: u64, has_volatile: bool) -> bool {
    (q_flags & (QF_SELECT | QF_LIMIT_OPT_COUNT | QF_LIMIT))
        == (QF_SELECT | QF_LIMIT_OPT_COUNT | QF_LIMIT)
        && (q_flags & (QF_ROWMARKS | QF_MOD_CTE)) == 0
        && !has_volatile
}

/// Structural shape check for `fromless_row`.
pub fn is_fromless_row(
    is_subquery: bool,
    one_row: bool,
    s_flags: u64,
    quals_may_raise: bool,
) -> bool {
    is_subquery
        && one_row
        && (s_flags & (QF_RTABLE_EMPTY | QF_FROM_EMPTY)) == (QF_RTABLE_EMPTY | QF_FROM_EMPTY)
        && (s_flags
            & (QF_HAS_AGGS
                | QF_WINDOW
                | QF_TARGET_SRFS
                | QF_SUBLINKS
                | QF_GROUP
                | QF_HAVING
                | QF_DISTINCT
                | QF_OFFSET
                | QF_SETOP
                | QF_CTES))
            == 0
        && !quals_may_raise
}

/// Structural shape check for `function_rows`.
pub fn is_function_rows(is_function: bool, is_subquery: bool, s_flags: u64) -> bool {
    if is_function {
        return true;
    }
    is_subquery
        && (s_flags & (QF_RTABLE_ONE | QF_FROM_ONE | QF_FROM_ONE_FN))
            == (QF_RTABLE_ONE | QF_FROM_ONE | QF_FROM_ONE_FN)
        && (s_flags
            & (QF_JT_QUALS
                | QF_HAS_AGGS
                | QF_WINDOW
                | QF_TARGET_SRFS
                | QF_SUBLINKS
                | QF_GROUP
                | QF_HAVING
                | QF_DISTINCT
                | QF_SORT
                | QF_LIMIT
                | QF_OFFSET
                | QF_SETOP
                | QF_CTES))
            == 0
}

/// Structural shape check for `raising_lookup` (before checking targetList).
pub fn is_raising_lookup_shape(is_subquery: bool, one_row: bool, s_flags: u64) -> bool {
    is_subquery
        && one_row
        && (s_flags & QF_FROM_EMPTY) == 0
        && (s_flags
            & (QF_HAS_AGGS
                | QF_WINDOW
                | QF_TARGET_SRFS
                | QF_SUBLINKS
                | QF_GROUP
                | QF_SETOP
                | QF_DISTINCT
                | QF_OFFSET))
            == 0
}

/// Structural shape check for `joined_rows`.
pub fn is_joined_rows(q_flags: u64) -> bool {
    (q_flags & QF_SELECT) != 0
        && (q_flags
            & (QF_WINDOW
                | QF_TARGET_SRFS
                | QF_RLS
                | QF_ROWMARKS
                | QF_SETOP
                | QF_DISTINCT
                | QF_SORT
                | QF_OFFSET
                | QF_LIMIT))
            == 0
}

/// Structural shape check for `plain_rows`.
pub fn is_plain_rows(q_flags: u64) -> bool {
    is_joined_rows(q_flags)
        && (q_flags & (QF_HAS_AGGS | QF_GROUP | QF_HAVING | QF_SUBLINKS | QF_GSETS | QF_CTES)) == 0
}

/// Evaluates `table_rows(q, n, &items)` over a flattened FROM/JOIN tree.
///
/// Returns `Some(items_bitset)` when `n` is a base relation left-joined only to
/// `function_rows` entries, or `None` otherwise.
pub fn table_rows_eval(nodes: &[u32], idx: usize) -> Option<Vec<u64>> {
    let mut items = Vec::new();
    let mut cur = idx;
    loop {
        let n = FlatFromNode::get(nodes, cur)?;
        if n.kind == FROM_KIND_REF {
            return if n.has(FN_IS_REL) { Some(items) } else { None };
        }
        if n.kind != FROM_KIND_JOIN || n.join_kind != JOIN_KIND_LEFT {
            return None;
        }
        let r = FlatFromNode::get(nodes, n.child_b as usize)?;
        if r.kind != FROM_KIND_REF || !r.has(FN_IS_FN_ROWS) {
            return None;
        }
        bitset_set(&mut items, r.rti);
        if n.rti != 0 {
            bitset_set(&mut items, n.rti);
        }
        cur = n.child_a as usize;
    }
}

/// Evaluates `raising_inline_ok` pre-walk checks (query shape + `table_rows` +
/// varno disjointness against `items`, `rti`, and `jrti`).
#[allow(clippy::too_many_arguments)]
pub fn raising_inline_pre_ok(
    q_flags: u64,
    from_is_j: bool,
    quals_has_sublink: bool,
    jquals_has_sublink: bool,
    nodes: &[u32],
    larg_idx: usize,
    qvars: &[u64],
    jvars: &[u64],
    rti: u32,
    jrti: u32,
) -> bool {
    if !from_is_j
        || (q_flags & (QF_HAS_AGGS | QF_GROUP)) == 0
        || (q_flags & (QF_WINDOW | QF_TARGET_SRFS | QF_GSETS)) != 0
        || quals_has_sublink
        || jquals_has_sublink
    {
        return false;
    }
    let Some(items) = table_rows_eval(nodes, larg_idx) else {
        return false;
    };
    if bitset_overlap(qvars, &items)
        || bitset_overlap(jvars, &items)
        || bitset_has(qvars, rti)
        || bitset_has(jvars, rti)
        || (jrti != 0 && (bitset_has(qvars, jrti) || bitset_has(jvars, jrti)))
    {
        return false;
    }
    true
}

/// Finds `RangeTblRef(rti)` inside an unaliased/no-USING INNER join tree
/// (`inner_member`), returning its node index or `-1`.
pub fn inner_member_find(nodes: &[u32], idx: usize, rti: u32) -> i32 {
    let Some(n) = FlatFromNode::get(nodes, idx) else {
        return -1;
    };
    if n.kind == FROM_KIND_REF {
        return if n.rti == rti { idx as i32 } else { -1 };
    }
    if n.kind != FROM_KIND_JOIN || n.join_kind != JOIN_KIND_INNER || !n.has(FN_NO_ALIAS_USING) {
        return -1;
    }
    let l = inner_member_find(nodes, n.child_a as usize, rti);
    if l >= 0 {
        l
    } else {
        inner_member_find(nodes, n.child_b as usize, rti)
    }
}

/// Evaluates `only_dim_and_laterals` over a flattened FROM/JOIN tree.
pub fn only_dim_and_laterals_eval(nodes: &[u32], idx: usize, dim_rti: u32) -> bool {
    let Some(n) = FlatFromNode::get(nodes, idx) else {
        return false;
    };
    if n.kind == FROM_KIND_REF {
        return n.rti == dim_rti || n.has(FN_IS_LAT_FN);
    }
    if n.kind != FROM_KIND_JOIN {
        return false;
    }
    only_dim_and_laterals_eval(nodes, n.child_a as usize, dim_rti)
        && only_dim_and_laterals_eval(nodes, n.child_b as usize, dim_rti)
}

/// Evaluates `dim_target_member` over a flattened FROM/JOIN tree.
///
/// Returns `(node_idx, crossed_left_join_rtis)` where `node_idx == -1` if not found.
pub fn dim_target_member_eval(nodes: &[u32], idx: usize, dim_rti: u32) -> (i32, Vec<u64>) {
    let mut crossed = Vec::new();
    let found = dim_target_member_rec(nodes, idx, dim_rti, &mut crossed);
    (found, crossed)
}

fn dim_target_member_rec(nodes: &[u32], idx: usize, dim_rti: u32, crossed: &mut Vec<u64>) -> i32 {
    let Some(n) = FlatFromNode::get(nodes, idx) else {
        return -1;
    };
    if n.kind == FROM_KIND_REF {
        return if n.rti == dim_rti { idx as i32 } else { -1 };
    }
    if n.kind != FROM_KIND_JOIN
        || (n.join_kind != JOIN_KIND_INNER && n.join_kind != JOIN_KIND_LEFT)
        || !n.has(FN_NO_ALIAS_USING)
    {
        return -1;
    }
    let l = dim_target_member_rec(nodes, n.child_a as usize, dim_rti, crossed);
    if l >= 0 {
        return l;
    }
    let r = dim_target_member_rec(nodes, n.child_b as usize, dim_rti, crossed);
    if r >= 0 && n.join_kind == JOIN_KIND_LEFT && n.rti != 0 {
        bitset_set(crossed, n.rti);
    }
    r
}

/// Full eligibility check for `place_dimension_unnest` over the `larg` join tree.
///
/// Returns `(target_node_idx, crossed_rtis)` when eligible (`target_node_idx >= 0`),
/// or `(-1, empty)` when ineligible.
pub fn place_dim_unnest_check(
    nodes: &[u32],
    larg_idx: usize,
    dim_rti: u32,
    array_nullingrels: &[u64],
) -> (i32, Vec<u64>) {
    if only_dim_and_laterals_eval(nodes, larg_idx, dim_rti) {
        return (-1, Vec::new());
    }
    let (member, crossed) = dim_target_member_eval(nodes, larg_idx, dim_rti);
    if member < 0 || !bitset_is_subset(array_nullingrels, &crossed) {
        return (-1, Vec::new());
    }
    (member, crossed)
}

/// Structural check for the inner mapping subquery `s` in `inline_mapping_at`.
pub fn mapping_subquery_shape_ok(s_flags: u64) -> bool {
    is_plain_rows(s_flags)
        && (s_flags & (QF_RTABLE_THREE | QF_FROM_ONE | QF_FROM_ONE_JOIN))
            == (QF_RTABLE_THREE | QF_FROM_ONE | QF_FROM_ONE_JOIN)
        && (s_flags & QF_JT_QUALS) == 0
}
