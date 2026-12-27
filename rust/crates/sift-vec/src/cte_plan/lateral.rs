//! Safe lateral inlining, mapping association, dimension-unnest placement, and
//! unused-lateral pruning logic (`src/agg/plan/lateral_inline.c`).

use crate::cte_plan::QF_CTES;
use crate::cte_plan::QF_DISTINCT;
use crate::cte_plan::QF_FROM_EMPTY;
use crate::cte_plan::QF_FROM_ONE;
use crate::cte_plan::QF_FROM_ONE_FN;
use crate::cte_plan::QF_FROM_ONE_JOIN;
use crate::cte_plan::QF_GROUP;
use crate::cte_plan::QF_GSETS;
use crate::cte_plan::QF_HAS_AGGS;
use crate::cte_plan::QF_HAVING;
use crate::cte_plan::QF_JT_QUALS;
use crate::cte_plan::QF_LIMIT;
use crate::cte_plan::QF_LIMIT_OPT_COUNT;
use crate::cte_plan::QF_MOD_CTE;
use crate::cte_plan::QF_OFFSET;
use crate::cte_plan::QF_RLS;
use crate::cte_plan::QF_ROWMARKS;
use crate::cte_plan::QF_RTABLE_EMPTY;
use crate::cte_plan::QF_RTABLE_ONE;
use crate::cte_plan::QF_RTABLE_THREE;
use crate::cte_plan::QF_SELECT;
use crate::cte_plan::QF_SETOP;
use crate::cte_plan::QF_SORT;
use crate::cte_plan::QF_SUBLINKS;
use crate::cte_plan::QF_TARGET_SRFS;
use crate::cte_plan::QF_WINDOW;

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

/// Structural check for the inner mapping subquery `s` in `inline_mapping_at`.
pub fn mapping_subquery_shape_ok(s_flags: u64) -> bool {
    is_plain_rows(s_flags)
        && (s_flags & (QF_RTABLE_THREE | QF_FROM_ONE | QF_FROM_ONE_JOIN))
            == (QF_RTABLE_THREE | QF_FROM_ONE | QF_FROM_ONE_JOIN)
        && (s_flags & QF_JT_QUALS) == 0
}
