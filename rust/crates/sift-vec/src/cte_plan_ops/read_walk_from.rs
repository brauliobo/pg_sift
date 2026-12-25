//! FROM/JOIN tree flag propagation and reader-shape helpers split from
//! `cte_plan_ops::read_walk`.

use super::read_walk::{RT_LOCAL_UNCOND_W, RT_UNCOND, RT_UNCOND_W, RT_WHOLE};
use super::{
    FN_HAS_QUALS, FN_LAT_NONEMPTY, FN_LEFT_SPINE_OK, FN_TRUE_QUALS, FROM_KIND_FROM, FROM_KIND_JOIN,
    FROM_KIND_REF, FlatFromNode, JOIN_KIND_FULL, JOIN_KIND_INNER, JOIN_KIND_LEFT, JOIN_KIND_RIGHT,
    QF_CTES, QF_DISTINCT, QF_FROM_EMPTY, QF_FROM_ONE_REF, QF_GROUP, QF_GSETS, QF_HAS_AGGS,
    QF_HAS_JT, QF_HAVING, QF_JT_QUALS, QF_LIMIT, QF_OFFSET, QF_QUALS_CONST, QF_ROWMARKS, QF_SELECT,
    QF_SETOP, QF_SORT, QF_SUBLINKS, QF_TARGET_SRFS, QF_WINDOW,
};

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

/// Propagates `rt_flags` down a flattened FROM/JOIN tree (replaces `from_props`).
pub fn propagate_from_props(
    nodes: &[u32],
    children: &[u32],
    idx: usize,
    flags: u8,
    rt_flags: &mut [u8],
) {
    let Some(n) = FlatFromNode::get(nodes, idx) else {
        return;
    };
    match n.kind {
        FROM_KIND_REF => {
            let rti = n.rti as usize;
            if rti >= 1 && rti < rt_flags.len() {
                rt_flags[rti] = flags;
            }
        }
        FROM_KIND_FROM => {
            if !n.has(FN_HAS_QUALS) && n.child_b == 1 {
                let lo = n.child_a as usize;
                if let Some(&child) = children.get(lo) {
                    propagate_from_props(nodes, children, child as usize, flags, rt_flags);
                }
            }
        }
        FROM_KIND_JOIN => {
            let l = n.child_a as usize;
            let r = n.child_b as usize;
            match n.join_kind {
                JOIN_KIND_FULL => {
                    propagate_from_props(nodes, children, l, flags, rt_flags);
                    propagate_from_props(nodes, children, r, flags, rt_flags);
                }
                JOIN_KIND_LEFT => {
                    propagate_from_props(nodes, children, l, flags, rt_flags);
                    if (flags & RT_UNCOND) != 0 && n.has(FN_LEFT_SPINE_OK) {
                        propagate_from_props(nodes, children, r, flags, rt_flags);
                    }
                }
                JOIN_KIND_RIGHT => {
                    propagate_from_props(nodes, children, r, flags, rt_flags);
                }
                JOIN_KIND_INNER
                    if n.has(FN_TRUE_QUALS)
                        && (flags & (RT_UNCOND_W | RT_LOCAL_UNCOND_W)) != 0
                        && n.has(FN_LAT_NONEMPTY) =>
                {
                    propagate_from_props(
                        nodes,
                        children,
                        l,
                        flags & (RT_UNCOND_W | RT_LOCAL_UNCOND_W),
                        rt_flags,
                    );
                }
                _ => {}
            }
        }
        _ => {}
    }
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
