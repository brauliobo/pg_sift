//! Pure-Rust scope pairs matching, two-path UNION / LEFT JOIN validation,
//! role checking, and refusal reason selection (`src/agg/scope/match.c`).

use crate::plan_core::is_int_oid;

/// Standard refusal messages matching `src/agg/scope/match.c`.
pub const WHY_COLUMNS: &str =
    "the union projects other columns than the member and the key of the pairs";
pub const WHY_JOIN: &str = "the select of the joined path does not join its groups to the relation of their member by the group column";
pub const WHY_NOT_PLAIN_ARM: &str = "an arm of the union is not a plain select: it has DISTINCT, GROUP BY, LIMIT, an aggregate, a sub-select or a join that is not an inner join";
pub const WHY_NOT_TWO_PATHS: &str = "the union is not the two paths of a scope: one select reads only the pairs relation, the other its joined relation and the relation that lists the member of each group";
pub const WHY_NOT_UNION_TWO: &str = "the sub-select is not a union of two selects";
pub const WHY_UNION_ALL_TWICE: &str = "a join to a UNION ALL of the two paths of the scope counts a member that both paths reach twice: the pairs are the distinct rows of a UNION";
pub const WHY_ARM_NO_KEY: &str = "an arm of the union does not bind the scope key";
pub const WHY_ARMS_DIFF_KEYS: &str = "the arms of the union bind different keys";
pub const WHY_KEY_UNBOUND: &str =
    "the scope key is not bound by an equality or an IN list of constants or parameters";
pub const WHY_ARM_KEY_TWICE: &str = "an arm of the union binds the scope key twice";
pub const WHY_ONE_OF_TWO: &str = "the pairs of the scope are the union of two paths: a join to one of its relations is not the pair set";
pub const WHY_VIEW_CHILD_SAMPLE: &str = "the view over the scope relation reads its child tables or a sample of it: their rows are rows of the join, not pairs";
pub const WHY_NOT_INNER_OR_SEMI: &str =
    "the scope relation is not joined by an inner or semi join (IN, EXISTS)";

#[derive(Debug)]
pub struct PlainSelectFlagsOkArgs {
    pub is_select: bool,
    pub has_resjunk: bool,
    pub has_aggs: bool,
    pub has_win: bool,
    pub has_sublinks: bool,
    pub allow_sublinks: bool,
    pub has_srfs: bool,
    pub has_rls: bool,
    pub has_group: bool,
    pub has_sort: bool,
    pub has_limit: bool,
    pub has_offset: bool,
    pub has_cte: bool,
    pub has_row_marks: bool,
    pub has_having: bool,
    pub has_distinct: bool,
    pub allow_distinct: bool,
    pub has_setops: bool,
}
/// Validates `scope_plain_select` query flags (`match.c`).
#[inline]
pub const fn plain_select_flags_ok(
    PlainSelectFlagsOkArgs {
        is_select,
        has_resjunk,
        has_aggs,
        has_win,
        has_sublinks,
        allow_sublinks,
        has_srfs,
        has_rls,
        has_group,
        has_sort,
        has_limit,
        has_offset,
        has_cte,
        has_row_marks,
        has_having,
        has_distinct,
        allow_distinct,
        has_setops,
    }: PlainSelectFlagsOkArgs,
) -> bool {
    is_select
        && !has_resjunk
        && !has_aggs
        && !has_win
        && (allow_sublinks || !has_sublinks)
        && !has_srfs
        && !has_rls
        && !has_group
        && !has_sort
        && !has_limit
        && !has_offset
        && !has_cte
        && !has_row_marks
        && !has_having
        && (allow_distinct || !has_distinct)
        && !has_setops
}

/// Validates key operand type compatibility (`match.c::key_operand`).
#[inline]
pub const fn key_operand_ok(
    key_type: u32,
    operand_elem_type: u32,
    is_const: bool,
    const_is_null: bool,
    expr_is_stable: bool,
) -> bool {
    let type_ok = if is_int_oid(key_type) {
        is_int_oid(operand_elem_type)
    } else {
        operand_elem_type == key_type
    };
    if !type_ok {
        return false;
    }
    if is_const {
        !const_is_null
    } else {
        expr_is_stable
    }
}

/// Validates btree equality for scope key comparison (`match.c::key_equality`).
#[inline]
pub const fn key_equality_ok(
    collatable: bool,
    coll_valid: bool,
    coll_det: bool,
    opfamily_valid: bool,
    strat: i32,
) -> bool {
    if collatable && coll_valid && !coll_det {
        return false;
    }
    opfamily_valid && strat == 3
}

/// Packed union arm column roles (`match.c::Roles`).
///
/// Encodes `0 = invalid`, `1 = ['m']`, `2 = ['m', 'k']`, `3 = ['k', 'm']`.
pub const fn classify_arm_roles(
    ncols: usize,
    m0: bool,
    k0: bool,
    j0: bool,
    m1: bool,
    k1: bool,
    j1: bool,
) -> u8 {
    if ncols == 1 {
        if !j0 && m0 { 1 } else { 0 }
    } else if ncols == 2 {
        if j0 || j1 {
            return 0;
        }
        let r0 = if m0 {
            1u8
        } else if k0 {
            2u8
        } else {
            return 0;
        };
        let r1 = if m1 {
            1u8
        } else if k1 {
            2u8
        } else {
            return 0;
        };
        if r0 == r1 {
            0
        } else if r0 == 1 {
            2
        } else {
            3
        }
    } else {
        0
    }
}

/// Decision for `match.c::union_arms`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct UnionArmsDecision {
    pub ok: bool,
    pub swapped: bool,
    pub nested: bool,
    pub why: Option<&'static str>,
}

/// Decides arm pairing/swap/nesting and refusal reason for a 2-path UNION (`match.c::union_arms`).
pub const fn decide_union_arms(
    pa: bool,
    pb: bool,
    a_first: bool,
    b_first: bool,
    a_second: bool,
    b_second: bool,
) -> UnionArmsDecision {
    if !pa && !pb {
        return UnionArmsDecision {
            ok: false,
            swapped: false,
            nested: false,
            why: Some(WHY_NOT_PLAIN_ARM),
        };
    }
    let swapped = !(pa && a_first);
    let (p1, f1, p2, s2) = if swapped {
        (pb, b_first, pa, a_second)
    } else {
        (pa, a_first, pb, b_second)
    };
    if !p1 || !f1 {
        let why = if !p1 || !p2 {
            WHY_NOT_PLAIN_ARM
        } else {
            WHY_NOT_TWO_PATHS
        };
        return UnionArmsDecision {
            ok: false,
            swapped,
            nested: false,
            why: Some(why),
        };
    }
    if !p2 {
        return UnionArmsDecision {
            ok: true,
            swapped,
            nested: true,
            why: None,
        };
    }
    if !s2 {
        return UnionArmsDecision {
            ok: false,
            swapped,
            nested: false,
            why: Some(WHY_NOT_TWO_PATHS),
        };
    }
    UnionArmsDecision {
        ok: true,
        swapped,
        nested: false,
        why: None,
    }
}

/// Validates UNION header flags (`match.c::match_union`).
#[inline]
pub const fn check_union_header_why(
    is_setop_union: bool,
    both_rtref: bool,
    no_extra_clauses: bool,
    is_all: bool,
    once: bool,
) -> Option<&'static str> {
    if !is_setop_union || !both_rtref || !no_extra_clauses {
        Some(WHY_NOT_UNION_TWO)
    } else if is_all && !once {
        Some(WHY_UNION_ALL_TWICE)
    } else {
        None
    }
}

/// Validates post-arm role and key-binding consistency (`match.c::match_union`).
#[inline]
pub const fn check_union_arms_why(
    role_a: u8,
    role_b: u8,
    has_ka: bool,
    has_kb: bool,
    keys_equal: bool,
) -> Option<&'static str> {
    if role_a == 0 || role_a != role_b {
        Some(WHY_COLUMNS)
    } else if has_ka != has_kb {
        Some(WHY_ARM_NO_KEY)
    } else if has_ka && !keys_equal {
        Some(WHY_ARMS_DIFF_KEYS)
    } else if !has_ka && role_a == 1 {
        Some(WHY_KEY_UNBOUND)
    } else {
        None
    }
}

/// Returns refusal code for `match.c::refuse_form`:
/// `0 = none`, `1 = WHY_ONE_OF_TWO`, `2 = WHY_VIEW_CHILD_SAMPLE`, `3 = sift_agg_scope_why_subselect`.
#[inline]
pub const fn classify_refuse_form(
    has_raw: bool,
    nlegs: i32,
    pairs_rel_eq_leg0: bool,
    only_inh_or_sample: bool,
    raw_reads_rel: bool,
) -> u8 {
    if !has_raw && nlegs == 2 && pairs_rel_eq_leg0 {
        1
    } else if only_inh_or_sample {
        2
    } else if has_raw && raw_reads_rel {
        3
    } else {
        0
    }
}

#[derive(Debug)]
pub struct CheckScopeMatchesShapeArgs {
    pub nlegs: i32,
    pub has_raw: bool,
    pub has_query: bool,
    pub has_member_rel: bool,
    pub leg0_eq_pairs: bool,
    pub outer: bool,
    pub raw_tlist_len: i32,
    pub written_once: bool,
}
/// Checks `sift_agg_scope_matches` leg-count and outer-join checks (`match.c`).
///
/// Returns `(ok, once_out, is_outer_refusal)`.
#[inline]
pub const fn check_scope_matches_shape(
    CheckScopeMatchesShapeArgs {
        nlegs,
        has_raw,
        has_query,
        has_member_rel,
        leg0_eq_pairs,
        outer,
        raw_tlist_len,
        written_once,
    }: CheckScopeMatchesShapeArgs,
) -> (bool, bool, bool) {
    let once = written_once || (has_query && has_raw && raw_tlist_len == 1);
    let expected_legs = if has_raw { 2 } else { 1 };
    if (nlegs != expected_legs && !has_member_rel) || (has_raw && !has_query) || !leg0_eq_pairs {
        return (false, once, false);
    }
    if outer {
        return (false, once, true);
    }
    (true, once, false)
}
