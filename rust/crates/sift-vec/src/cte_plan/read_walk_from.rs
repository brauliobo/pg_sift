//! FROM/JOIN tree flag propagation and reader-shape helpers split from
//! `cte_plan_ops::read_walk`.

use crate::cte_plan::QF_CTES;
use crate::cte_plan::QF_DISTINCT;
use crate::cte_plan::QF_FROM_EMPTY;
use crate::cte_plan::QF_FROM_ONE_REF;
use crate::cte_plan::QF_GROUP;
use crate::cte_plan::QF_GSETS;
use crate::cte_plan::QF_HAS_AGGS;
use crate::cte_plan::QF_HAS_JT;
use crate::cte_plan::QF_HAVING;
use crate::cte_plan::QF_JT_QUALS;
use crate::cte_plan::QF_LIMIT;
use crate::cte_plan::QF_OFFSET;
use crate::cte_plan::QF_QUALS_CONST;
use crate::cte_plan::QF_ROWMARKS;
use crate::cte_plan::QF_SELECT;
use crate::cte_plan::QF_SETOP;
use crate::cte_plan::QF_SORT;
use crate::cte_plan::QF_SUBLINKS;
use crate::cte_plan::QF_TARGET_SRFS;
use crate::cte_plan::QF_WINDOW;
use crate::cte_plan::read_walk::RT_LOCAL_UNCOND_W;
use crate::cte_plan::read_walk::RT_UNCOND;
use crate::cte_plan::read_walk::RT_UNCOND_W;
use crate::cte_plan::read_walk::RT_WHOLE;

/// Computes `q_flags` (`RT_WHOLE | RT_UNCOND | RT_UNCOND_W | RT_LOCAL_UNCOND_W`).
#[allow(clippy::too_many_arguments)]
pub fn compute_q_flags(
    whole: bool,
    uncond: bool,
    no_where_conds: bool,
    has_limit_offset: bool,
    grouped_bounds: bool,
    has_rowmarks: bool,
    has_setop: bool,
    tlist_replaces: bool,
) -> u8 {
    let local_base = no_where_conds && (!has_limit_offset || grouped_bounds);
    let local_uncond_w = local_base && !has_rowmarks && !has_setop && !tlist_replaces;
    let mut out = 0u8;
    if whole && local_base {
        out |= RT_WHOLE;
    }
    if uncond && local_base {
        out |= RT_UNCOND;
        if local_uncond_w {
            out |= RT_UNCOND_W;
        }
    }
    if local_uncond_w {
        out |= RT_LOCAL_UNCOND_W;
    }
    out
}

/// Validates structural query shape for `lateral_nonempty_rarg` subquery hop.
pub fn lateral_rarg_subquery_step(
    depth: i32,
    sub_flags: u64,
    sub_volatile: bool,
    sub_quals_ok: bool,
) -> u8 {
    if (sub_flags & QF_SELECT) == 0
        || (sub_flags
            & (QF_LIMIT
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
            != 0
        || sub_volatile
        || (sub_flags & QF_HAS_JT) == 0
        || !sub_quals_ok
    {
        return 0;
    }
    if (sub_flags & QF_FROM_EMPTY) != 0 {
        let quals_ok = (sub_flags & QF_JT_QUALS) == 0 || (sub_flags & QF_QUALS_CONST) != 0;
        return u8::from(depth == 0 && quals_ok);
    }
    if (sub_flags & QF_FROM_ONE_REF) != 0 {
        2
    } else {
        0
    }
}

/// Evaluates `post_srf_whole_reader` pre-checks.
#[allow(clippy::too_many_arguments)]
pub fn post_srf_reader_shape_ok(
    whole: bool,
    rest_raises: bool,
    where_raises: bool,
    has_raising: bool,
    has_rconds: bool,
    having_replaces: bool,
    grouped_bounds: bool,
    q_flags: u64,
    f_flags: u64,
    from_rti: i32,
    rti: i32,
    body_flags: u64,
) -> bool {
    whole
        && rest_raises
        && !where_raises
        && !has_raising
        && (f_flags & QF_HAS_JT) != 0
        && has_rconds
        && !having_replaces
        && ((q_flags & (QF_LIMIT | QF_OFFSET)) == 0 || grouped_bounds)
        && (f_flags & QF_FROM_ONE_REF) != 0
        && from_rti == rti
        && (body_flags
            & (QF_HAVING | QF_SORT | QF_LIMIT | QF_OFFSET | QF_HAS_AGGS | QF_GROUP | QF_SETOP))
            == 0
}
