//! Pure PostgreSQL-independent classification and eligibility rules for
//! `src/agg/plan/flat_rewrite.c` (subselect & LATERAL decorrelation).

use crate::pg_ast::{
    PG_Q_HAS_AGGS, PG_Q_HAS_CTES, PG_Q_HAS_DISTINCT, PG_Q_HAS_DISTINCT_ON, PG_Q_HAS_GROUP_CLAUSE,
    PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT, PG_Q_HAS_OFFSET, PG_Q_HAS_ROWMARKS,
    PG_Q_HAS_SETOPS, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW, PG_Q_SELECT,
};
pub use crate::union_collapse::OID_INT8;
use sift_abi::pg::INT2OID;

pub const OID_INT4: u32 = 23;

/// Empty-input behavior of a `pg_catalog` normal aggregate.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AggEmptyKind {
    /// Returns `NULL` over 0 rows (`sum`, `avg`, `min`, `max`, `bool_and`, `bool_or`,
    /// `string_agg`, `array_agg`).
    NullOnEmpty,
    /// Returns `0::int8` over 0 rows (`count`).
    CountZero,
    /// Anything else (cannot be rewritten safely as a LEFT JOIN column).
    Other,
}

/// Classifies an `Aggref`'s behavior over 0 rows (`null_on_empty` / `count_agg`).
pub fn classify_agg_empty(
    name: &str,
    is_pg_catalog: bool,
    levelsup: u32,
    is_normal_kind: bool,
    has_level1_vars: bool,
) -> AggEmptyKind {
    if levelsup != 0 || !is_normal_kind || !is_pg_catalog || has_level1_vars {
        return AggEmptyKind::Other;
    }
    match name {
        "sum" | "avg" | "min" | "max" | "bool_and" | "bool_or" | "string_agg" | "array_agg" => {
            AggEmptyKind::NullOnEmpty
        }
        "count" => AggEmptyKind::CountZero,
        _ => AggEmptyKind::Other,
    }
}

/// Extracted fields of a candidate `OpExpr` for `sift_agg_key_equality`.
#[derive(Copy, Clone, Debug, Default)]
pub struct KeyEqInput {
    pub is_op_2args: bool,
    pub l_is_var: bool,
    pub r_is_var: bool,
    pub l_levelsup: u32,
    pub l_varno: u32,
    pub l_attno: i16,
    pub l_collid: u32,
    pub r_levelsup: u32,
    pub r_varno: u32,
    pub r_attno: i16,
    pub r_collid: u32,
    pub opno: u32,
    pub inputcollid: u32,
    pub op_strict: bool,
    pub l_type: u32,
    pub r_type: u32,
    pub lt_opr_valid: bool,
    pub eq_opr: u32,
    pub cross_eq_opr: u32,
}

/// Validates `sift_agg_key_equality`, returning `Some(inner_is_left)` on match.
pub const fn check_key_equality(k: &KeyEqInput) -> Option<bool> {
    if !k.is_op_2args || !k.l_is_var || !k.r_is_var {
        return None;
    }
    let inner_is_left = k.l_levelsup == 0;
    let (in_lvl, in_no, in_att, in_coll, out_lvl, out_att) = if inner_is_left {
        (
            k.l_levelsup,
            k.l_varno,
            k.l_attno,
            k.l_collid,
            k.r_levelsup,
            k.r_attno,
        )
    } else {
        (
            k.r_levelsup,
            k.r_varno,
            k.r_attno,
            k.r_collid,
            k.l_levelsup,
            k.l_attno,
        )
    };
    if in_lvl != 0
        || in_no != 1
        || in_att <= 0
        || out_lvl != 1
        || out_att <= 0
        || k.inputcollid != in_coll
        || !k.op_strict
        || !k.lt_opr_valid
    {
        return None;
    }
    let op_ok = if k.l_type == k.r_type {
        k.eq_opr == k.opno
    } else {
        ((k.l_type == OID_INT4 && k.r_type == OID_INT8)
            || (k.l_type == OID_INT8 && k.r_type == OID_INT4))
            && k.cross_eq_opr == k.opno
    };
    if op_ok { Some(inner_is_left) } else { None }
}

/// Checks whether a key tie's inner column type is eligible for grouped top-K decorrelation.
pub const fn is_topk_tie_type(typid: u32) -> bool {
    matches!(typid, INT2OID | OID_INT4 | OID_INT8)
}

/// Checks `sift_agg_one_table` eligibility from extracted query flags and relation checks.
pub const fn is_one_table_query(
    q_flags: u32,
    n_rtable: usize,
    rte1_is_plain_relation: bool,
    fromlist_is_single_rtr: bool,
    has_volatile: bool,
    quals_may_raise: bool,
) -> bool {
    let disqual = PG_Q_HAS_GSETS
        | PG_Q_HAS_HAVING
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_SUBLINKS
        | PG_Q_HAS_DISTINCT
        | PG_Q_HAS_LIMIT
        | PG_Q_HAS_OFFSET
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_CTES
        | PG_Q_HAS_ROWMARKS;
    (q_flags & PG_Q_SELECT) != 0
        && n_rtable == 1
        && rte1_is_plain_relation
        && fromlist_is_single_rtr
        && (q_flags & disqual) == 0
        && !has_volatile
        && !quals_may_raise
}

/// Checks whether a level is flat (`flat_level`).
pub const fn is_flat_level(q_flags: u32, has_fromlist: bool) -> bool {
    let disqual = PG_Q_HAS_AGGS
        | PG_Q_HAS_GROUP_CLAUSE
        | PG_Q_HAS_GSETS
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_SETOPS;
    (q_flags & disqual) == 0 && has_fromlist
}

/// Checks whether `decorrelate_level` may run on a query.
pub const fn decor_level_eligible(q_flags: u32, has_fromlist: bool) -> bool {
    let disqual = PG_Q_HAS_GSETS | PG_Q_HAS_WINDOW | PG_Q_HAS_SRFS | PG_Q_HAS_SETOPS;
    (q_flags & PG_Q_HAS_SUBLINKS) != 0 && has_fromlist && (q_flags & disqual) == 0
}

/// Checks whether `decor_from_level` may run on a query.
pub const fn decor_from_eligible(q_flags: u32, has_fromlist: bool) -> bool {
    let disqual = PG_Q_HAS_ROWMARKS
        | PG_Q_HAS_SETOPS
        | PG_Q_HAS_WINDOW
        | PG_Q_HAS_SRFS
        | PG_Q_HAS_DISTINCT_ON;
    (q_flags & PG_Q_SELECT) != 0 && (q_flags & disqual) == 0 && has_fromlist
}

/// Outcome of classifying a correlated `SubLink` for decorrelation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SubselectDecorKind {
    Reject,
    Topk1,
    Exists,
    UniqueLookup,
    NullOnEmptyAgg,
    CountZeroAgg,
}

#[derive(Debug)]
pub struct ClassifySubselectArgs {
    pub is_expr_sublink: bool,
    pub is_exists_sublink: bool,
    pub topk_limit_1: bool,
    pub n_nonjunk_tlist: usize,
    pub topk_ties_ok: bool,
    pub one_table: bool,
    pub has_group_clause: bool,
    pub has_aggs: bool,
    pub n_tlist: usize,
    pub split_ties_ok: bool,
    pub unique_lookup_ok: bool,
    pub tlist_may_raise: bool,
    pub null_on_empty_tlist: bool,
    pub count_on_empty_tlist: bool,
}
/// Classifies `decor_subselect` from pre-extracted subquery properties.
pub const fn classify_subselect(
    ClassifySubselectArgs {
        is_expr_sublink,
        is_exists_sublink,
        topk_limit_1,
        n_nonjunk_tlist,
        topk_ties_ok,
        one_table,
        has_group_clause,
        has_aggs,
        n_tlist,
        split_ties_ok,
        unique_lookup_ok,
        tlist_may_raise,
        null_on_empty_tlist,
        count_on_empty_tlist,
    }: ClassifySubselectArgs,
) -> SubselectDecorKind {
    if is_expr_sublink && topk_limit_1 && n_nonjunk_tlist == 1 {
        return if topk_ties_ok {
            SubselectDecorKind::Topk1
        } else {
            SubselectDecorKind::Reject
        };
    }
    if !one_table || has_group_clause {
        return SubselectDecorKind::Reject;
    }
    if is_exists_sublink {
        return if !has_aggs && split_ties_ok {
            SubselectDecorKind::Exists
        } else {
            SubselectDecorKind::Reject
        };
    }
    if !is_expr_sublink || n_tlist != 1 || !split_ties_ok {
        return SubselectDecorKind::Reject;
    }
    if unique_lookup_ok {
        return SubselectDecorKind::UniqueLookup;
    }
    if tlist_may_raise {
        return SubselectDecorKind::Reject;
    }
    if null_on_empty_tlist {
        return SubselectDecorKind::NullOnEmptyAgg;
    }
    if count_on_empty_tlist {
        return SubselectDecorKind::CountZeroAgg;
    }
    SubselectDecorKind::Reject
}

/// Decides how an ungrouped LATERAL column reference is wrapped after LEFT JOIN conversion.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LateralWrapKind {
    None,
    Coalesce,
    CaseIsNull,
}

pub const fn choose_lateral_wrap(has_nonnull_default: bool, is_count_agg: bool) -> LateralWrapKind {
    if !has_nonnull_default {
        LateralWrapKind::None
    } else if is_count_agg {
        LateralWrapKind::Coalesce
    } else {
        LateralWrapKind::CaseIsNull
    }
}
