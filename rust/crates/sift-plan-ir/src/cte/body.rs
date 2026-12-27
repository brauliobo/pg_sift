//! Calendar endpoint bounds, CTE-ref reading search, and FROM/setop helpers
//! split from `cte_body_driver` to keep each module concise (`src/agg/plan/cte_read_body.c`).

use std::collections::HashSet;

use crate::cte::body_driver::CAL_END_DAY;
use crate::cte::body_driver::CAL_MIN_DAY;
use crate::cte::body_driver::CAL_USECS_PER_DAY;
use crate::cte::body_driver::CteBodyHost;
use crate::pg_ast::{
    PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI,
    PG_NODE_FROM_EXPR, PG_NODE_JOIN_EXPR, PG_NODE_QUERY, PG_NODE_RANGE_TBL_REF, PG_NODE_SETOP,
    PG_NODE_VAR, PG_RTE_CTE, PG_RTE_SELF_REF, PG_RTE_SUBQUERY, PgPtr, RT_LOCAL_UNCOND_W, RT_UNCOND,
    find_cte_by_name, list_ptrs,
};

/// Public entry for `sift_cte_calendar_endpoint`.
pub fn run_calendar_endpoint<H: CteBodyHost>(
    h: &mut H,
    n: PgPtr,
) -> Result<Option<(i64, i64)>, H::Error> {
    h.check_stack_and_int()?;
    let step = h.cal_endpoint_step(n)?;
    let (lo, hi) = match step.kind {
        1 => (step.val, step.val),
        2 => {
            let ts = step.val;
            let q = ts / CAL_USECS_PER_DAY;
            let r = ts % CAL_USECS_PER_DAY;
            (q - i64::from(r < 0), q + i64::from(r > 0))
        }
        3 => {
            let Some((clo, chi)) = run_calendar_endpoint(h, step.child)? else {
                return Ok(None);
            };
            (clo + step.val, chi + step.val2)
        }
        4 => {
            let Some((clo, chi)) = run_calendar_endpoint(h, step.child)? else {
                return Ok(None);
            };
            (clo - 366 - step.val, chi + step.val)
        }
        5 => {
            let Some((clo, chi)) = run_calendar_endpoint(h, step.child)? else {
                return Ok(None);
            };
            (clo - step.val, chi + step.val)
        }
        _ => return Ok(None),
    };
    Ok((lo >= CAL_MIN_DAY && hi < CAL_END_DAY).then_some((lo, hi)))
}

#[allow(clippy::too_many_arguments)]
fn cte_ref_search_query<H: CteBodyHost>(
    h: &mut H,
    root_q: PgPtr,
    q: PgPtr,
    name: &str,
    visited: &mut HashSet<PgPtr>,
    depth: i32,
    hop: i32,
) -> Result<bool, H::Error> {
    if q.is_null() || h.node_kind(q) != PG_NODE_QUERY {
        return Ok(false);
    }
    h.check_stack_and_int()?;
    let cur_depth = depth + 1;
    let qi = h.query_info(q);
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_CTE
            && (ri.flags & PG_RTE_SELF_REF) == 0
            && ri.ctelevelsup as i32 == cur_depth
        {
            if ri.ctename == name || hop >= 16 {
                return Ok(true);
            }
            if let Some((cte, ci)) = find_cte_by_name(h, root_q, &ri.ctename)
                && h.node_kind(ci.ctequery) == PG_NODE_QUERY
                && visited.insert(cte)
                && cte_ref_search_query(h, root_q, ci.ctequery, name, visited, 0, hop + 1)?
            {
                return Ok(true);
            }
        }
        if ri.kind == PG_RTE_SUBQUERY
            && cte_ref_search_query(h, root_q, ri.subquery, name, visited, cur_depth, hop)?
        {
            return Ok(true);
        }
    }
    for cte in list_ptrs(h, qi.ctes) {
        if cte_ref_search_query(
            h,
            root_q,
            h.cte_info(cte).ctequery,
            name,
            visited,
            cur_depth,
            hop,
        )? {
            return Ok(true);
        }
    }
    for sub in h.collect_sublink_queries(q)? {
        if cte_ref_search_query(h, root_q, sub, name, visited, cur_depth, hop)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Public entry for `sift_cte_ref_in_reading`.
pub fn run_ref_in_reading<H: CteBodyHost>(
    h: &mut H,
    q: PgPtr,
    name: &str,
    read_rtis: PgPtr,
    read_ctes: PgPtr,
) -> Result<bool, H::Error> {
    let qi = h.query_info(q);
    let mut visited = HashSet::new();
    for (idx, rte) in list_ptrs(h, qi.rtable).into_iter().enumerate() {
        let rti = (idx + 1) as i32;
        let ri = h.rte_info(rte);
        if h.bms_member(read_rtis, rti)
            && ri.kind == PG_RTE_SUBQUERY
            && !ri.subquery.is_null()
            && cte_ref_search_query(h, q, ri.subquery, name, &mut visited, 0, 0)?
        {
            return Ok(true);
        }
    }
    for cte in list_ptrs(h, read_ctes) {
        if cte_ref_search_query(h, q, h.cte_info(cte).ctequery, name, &mut visited, 0, 0)? {
            return Ok(true);
        }
    }
    for sub in h.collect_sublink_queries(q)? {
        if cte_ref_search_query(h, q, sub, name, &mut visited, 0, 0)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Public entry for `sift_cte_lhs_rels`.
pub fn run_lhs_rels<H: CteBodyHost>(h: &H, n: PgPtr) -> Option<u32> {
    if n.is_null() {
        return None;
    }
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF && ji.rti > 0 {
        return Some(ji.rti as u32);
    }
    if ji.kind == PG_NODE_FROM_EXPR && ji.quals.is_null() && h.list_len(ji.a) == 1 {
        return run_lhs_rels(h, h.list_nth(ji.a, 0));
    }
    if ji.kind == PG_NODE_JOIN_EXPR {
        return match ji.jtype {
            PG_JOIN_LEFT => run_lhs_rels(h, ji.a),
            PG_JOIN_RIGHT => run_lhs_rels(h, ji.b),
            _ => None,
        };
    }
    None
}

/// Public entry for `sift_cte_sub_quals_ok`.
pub fn run_sub_quals_ok<H: CteBodyHost>(h: &mut H, quals: PgPtr) -> Result<bool, H::Error> {
    if quals.is_null() {
        return Ok(true);
    }
    for c in h.and_clauses(quals)? {
        let (is_true_const, is_not_null_nonrow, arg) = h.sub_qual_clause_info(c);
        if is_true_const {
            continue;
        }
        if !is_not_null_nonrow || arg.is_null() || h.node_kind(arg) != PG_NODE_VAR {
            return Ok(false);
        }
        let v = h.var_info(arg);
        if v.levelsup != 0 || v.varattno <= 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Public entry for `sift_cte_from_covers_uncond`.
pub fn run_from_covers_uncond<H: CteBodyHost>(h: &H, n: PgPtr, uncond_rtis: PgPtr) -> bool {
    if n.is_null() {
        return false;
    }
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF {
        return h.bms_member(uncond_rtis, ji.rti);
    }
    if ji.kind == PG_NODE_FROM_EXPR {
        let len = h.list_len(ji.a);
        if len == 0 {
            return false;
        }
        return (0..len).all(|i| run_from_covers_uncond(h, h.list_nth(ji.a, i), uncond_rtis));
    }
    if ji.kind == PG_NODE_JOIN_EXPR {
        return match ji.jtype {
            PG_JOIN_INNER => {
                run_from_covers_uncond(h, ji.a, uncond_rtis)
                    && run_from_covers_uncond(h, ji.b, uncond_rtis)
            }
            PG_JOIN_LEFT | PG_JOIN_SEMI | PG_JOIN_ANTI => {
                run_from_covers_uncond(h, ji.a, uncond_rtis)
            }
            PG_JOIN_RIGHT => run_from_covers_uncond(h, ji.b, uncond_rtis),
            PG_JOIN_FULL => {
                run_from_covers_uncond(h, ji.a, uncond_rtis)
                    || run_from_covers_uncond(h, ji.b, uncond_rtis)
            }
            _ => false,
        };
    }
    false
}

/// Public entry for `sift_cte_setop_props`.
pub fn run_setop_props<H: CteBodyHost>(
    h: &H,
    n: PgPtr,
    flags: u8,
    rt_flags: &mut [u8],
    setop_is_union: &impl Fn(PgPtr) -> bool,
) {
    if n.is_null() {
        return;
    }
    let ji = h.join_info(n);
    if ji.kind == PG_NODE_RANGE_TBL_REF && ji.rti >= 1 {
        if let Some(slot) = rt_flags.get_mut(ji.rti as usize) {
            *slot = flags;
        }
    } else if ji.kind == PG_NODE_SETOP {
        let u = if setop_is_union(n) {
            flags
        } else {
            flags & !(RT_UNCOND | RT_LOCAL_UNCOND_W)
        };
        run_setop_props(h, ji.a, u, rt_flags, setop_is_union);
        run_setop_props(h, ji.b, u, rt_flags, setop_is_union);
    }
}
