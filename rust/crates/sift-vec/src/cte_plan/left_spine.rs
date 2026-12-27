//! Safe CTE LEFT-JOIN spine, grouped barrier, tautological join qual, EC-safe
//! qual, and lateral-after-body evaluators (`src/agg/plan/cte_read_left.c`).

use crate::cte_plan::QF_CTES;
use crate::cte_plan::QF_DISTINCT;
use crate::cte_plan::QF_FROM_ONE;
use crate::cte_plan::QF_FROM_ONE_FN;
use crate::cte_plan::QF_FROM_ONE_JOIN;
use crate::cte_plan::QF_GROUP;
use crate::cte_plan::QF_GSETS;
use crate::cte_plan::QF_HAS_AGGS;
use crate::cte_plan::QF_HAS_JT;
use crate::cte_plan::QF_HAVING;
use crate::cte_plan::QF_JT_QUALS;
use crate::cte_plan::QF_LIMIT;
use crate::cte_plan::QF_MOD_CTE;
use crate::cte_plan::QF_OFFSET;
use crate::cte_plan::QF_RLS;
use crate::cte_plan::QF_ROWMARKS;
use crate::cte_plan::QF_SELECT;
use crate::cte_plan::QF_SETOP;
use crate::cte_plan::QF_SUBLINKS;
use crate::cte_plan::QF_TARGET_SRFS;
use crate::cte_plan::QF_WINDOW;

/// Spine proof modes matching `SiftCteSpineProof`.
pub const SPINE_PROOF_NONEMPTY: u8 = 0;
pub const SPINE_PROOF_DISTINCT: u8 = 1;

/// Action returned by [`spine_hop_query_step`].
pub const SPINE_ACT_HALT_FAIL: u8 = 0;
pub const SPINE_ACT_TARGET_SERIES: u8 = 1;
pub const SPINE_ACT_SERIES: u8 = 2;
pub const SPINE_ACT_CONTINUE: u8 = 3;

/// EC qual safety flags matching `cte_read_int.h`.
pub const EC_ALLOW_EXPR_EQ: u8 = 1;
pub const EC_LEVEL0_ONLY: u8 = 2;
pub const EC_ALLOW_IS_NULL: u8 = 4;
pub const EC_ALLOW_NON_HASH_OP: u8 = 8;

pub const EC_KIND_CONST: u8 = 1;
pub const EC_KIND_NULLTEST: u8 = 2;
pub const EC_KIND_OPEXPR: u8 = 3;

/// EC conjunct boolean flags in `w0 >> 8`.
pub const ECF_CONST_NULL: u32 = 1 << 0;
pub const ECF_CONST_TRUE: u32 = 1 << 1;
pub const ECF_HAS_LEVEL0: u32 = 1 << 2;
pub(crate) const ECF_NT_IS_NOT_NULL: u32 = 1 << 3;
pub const ECF_NT_IS_NULL: u32 = 1 << 4;
pub(crate) const ECF_NT_ARGISROW: u32 = 1 << 5;
pub const ECF_LHS_PRESENT: u32 = 1 << 6;
pub const ECF_LHS_IS_VAR: u32 = 1 << 7;
pub const ECF_LHS_HAS_VAR: u32 = 1 << 8;
pub const ECF_KIND_NARGS_2: u32 = 1 << 9;
pub const ECF_KIND_BUILTIN: u32 = 1 << 10;
pub const ECF_KIND_HASHJOINABLE: u32 = 1 << 11;
pub(crate) const ECF_KIND_MAY_RAISE: u32 = 1 << 12;
pub(crate) const ECF_CONST_ARG_NULL: u32 = 1 << 13;

/// Evaluates one hop of `left_nonempty_walk` after resolving the subquery/CTE `q`.
pub fn spine_hop_query_step(q_flags: u64, proof: u8) -> u8 {
    let need_multi = proof != SPINE_PROOF_NONEMPTY;
    let base_ok = (q_flags & QF_SELECT) != 0
        && (q_flags & (QF_SETOP | QF_LIMIT | QF_OFFSET | QF_HAVING | QF_JT_QUALS)) == 0
        && (q_flags & QF_HAS_JT) != 0;
    if !base_ok {
        return SPINE_ACT_HALT_FAIL;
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
        return SPINE_ACT_HALT_FAIL;
    }
    if (q_flags & QF_TARGET_SRFS) != 0 {
        return SPINE_ACT_TARGET_SERIES;
    }
    if (q_flags & QF_FROM_ONE) == 0 || (q_flags & (QF_FROM_ONE_JOIN | QF_FROM_ONE_FN)) != 0 {
        return SPINE_ACT_SERIES;
    }
    SPINE_ACT_CONTINUE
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
        if (f & ECF_KIND_NARGS_2) == 0
            || (f & ECF_KIND_BUILTIN) == 0
            || (!allow_non_hash_op && (f & ECF_KIND_HASHJOINABLE) == 0)
            || (f & ECF_KIND_MAY_RAISE) != 0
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
