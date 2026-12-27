//! Full safe-Rust engine for `src/agg/plan/cte_read_left.c` built directly on
//! the shared generic [`PgAstHost`] (`#![forbid(unsafe_code)]`).

use std::collections::BTreeSet;

use crate::cte_plan::QF_DISTINCT;
use crate::cte_plan::QF_FROM_ONE_REF;
use crate::cte_plan::QF_GROUP;
use crate::cte_plan::QF_GSETS;
use crate::cte_plan::QF_HAS_AGGS;
use crate::cte_plan::QF_HAS_JT;
use crate::cte_plan::QF_HAVING;
use crate::cte_plan::QF_JT_QUALS;
use crate::cte_plan::QF_LIMIT;
use crate::cte_plan::QF_OFFSET;
use crate::cte_plan::QF_ROWMARKS;
use crate::cte_plan::QF_SELECT;
use crate::cte_plan::QF_SETOP;
use crate::cte_plan::QF_SUBLINKS;
use crate::cte_plan::QF_TARGET_SRFS;
use crate::cte_plan::QF_WINDOW;
use crate::cte_plan::left_spine::SPINE_ACT_CONTINUE;
use crate::cte_plan::left_spine::SPINE_ACT_SERIES;
use crate::cte_plan::left_spine::SPINE_ACT_TARGET_SERIES;
use crate::cte_plan::left_spine::SPINE_PROOF_DISTINCT;
use crate::cte_plan::left_spine::SPINE_PROOF_NONEMPTY;
use crate::cte_plan::left_spine::const_pair_matches;
use crate::cte_plan::left_spine::spine_hop_query_step;
use crate::cte_plan::pg::EX_ANDS_IMPLICIT;
use crate::cte_plan::pg::EX_CONTAIN_VAR;
use crate::cte_plan::pg::EX_EQUAL;
use crate::cte_plan::pg::EX_GET_TLE;
use crate::cte_plan::pg::EX_MAY_RAISE;
use crate::cte_plan::pg::EX_OUTER_REF;
use crate::cte_plan::pg::EX_PULL_VARNOS;
use crate::cte_plan::pg::EX_PULL_VARS;
use crate::cte_plan::pg::EX_RELIDS_JT;
use crate::cte_plan::pg::EX_REPLACES;
use crate::cte_plan::pg::EX_UNNULLABLE;
use crate::cte_plan::pg::EX_VOLATILE;
use crate::cte_plan::pg::PG_CTE;
use crate::cte_plan::pg::PG_FIELDS;
use crate::cte_plan::pg::PG_TAG;
use crate::cte_plan::pg::PgAstExt;
use crate::cte_plan::pg::PgAstHost;
use crate::cte_plan::pg::RF_HAS_SEC;
use crate::cte_plan::pg::RF_LATERAL;
use crate::cte_plan::pg::RF_SELF_REF;
use crate::cte_plan::pg::RF_VALUES_NONEMPTY;
use crate::cte_plan::pg::RK_CTE;
use crate::cte_plan::pg::RK_GROUP;
use crate::cte_plan::pg::RK_SUBQUERY;
use crate::cte_plan::pg::RK_VALUES;
use crate::cte_plan::pg::TAG_CONST;
use crate::cte_plan::pg::TAG_DISTINCT;
use crate::cte_plan::pg::TAG_NOT;
use crate::cte_plan::pg::TAG_OP;
use crate::cte_plan::pg::TAG_REF;
use crate::cte_plan::pg::TAG_SETOP;
use crate::cte_plan::pg::TAG_VAR;

pub use crate::cte_plan::left_lat_engine::run_from_contains_rti;
pub use crate::cte_plan::left_lat_engine::run_lat_fn_after_body;
pub use crate::cte_plan::left_lat_engine::run_lat_join_after_uncond;
pub use crate::cte_plan::left_lat_engine::run_lat_subq_after_body;
pub use crate::cte_plan::left_lat_engine::run_quals_ec_safe;

/// Module-local extension ops for `cte_read_left.c` (`op >= 100`).
pub(crate) const LEXT_SERIES: u32 = 100;
pub(crate) const LEXT_FOLDED_Q: u32 = 101;
pub(crate) const LEXT_LAT_FN_OK: u32 = 102;
pub(crate) const LEXT_PROJ_SOURCE_SUB: u32 = 103;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ConstInfo {
    pub ptr: u64,
    pub is_null: bool,
    pub typid: u32,
}

fn read_const<H: PgAstHost>(h: &mut H, ptr: u64) -> Result<ConstInfo, H::Error> {
    let f = h.pg(PG_FIELDS, ptr, 0, 6)?;
    Ok(ConstInfo {
        ptr,
        is_null: f[0] != 0,
        typid: f[1] as u32,
    })
}

fn consts_equal<H: PgAstHost>(
    h: &mut H,
    allow_null_eq: bool,
    a: ConstInfo,
    b: ConstInfo,
) -> Result<bool, H::Error> {
    if a.is_null || b.is_null {
        return Ok(const_pair_matches(
            allow_null_eq,
            a.is_null,
            a.typid,
            b.is_null,
            b.typid,
            false,
        ));
    }
    let eq = h.expr_bool(EX_EQUAL, a.ptr, b.ptr)?;
    Ok(const_pair_matches(
        allow_null_eq,
        false,
        a.typid,
        false,
        b.typid,
        eq,
    ))
}

/// Safe-Rust implementation of `values_multi_nonempty`.
pub(crate) fn run_values_multi<H: PgAstHost>(
    h: &mut H,
    rte: u64,
    tracked: &[i32],
) -> Result<bool, H::Error> {
    if tracked.is_empty() || rte == 0 {
        return Ok(false);
    }
    let ri = h.pg(crate::cte_plan::pg::PG_RTE, rte, 0, 0)?;
    let vlists = ri[1];
    let nrows = h.list_len(vlists)?;
    if nrows < 2
        || h.expr_bool(EX_VOLATILE, vlists, 0)?
        || h.expr_bool(EX_REPLACES, vlists, 0)?
        || h.expr_bool(EX_OUTER_REF, vlists, 0)?
    {
        return Ok(false);
    }
    for &att in tracked {
        let col = att - 1;
        let mut first = 0u64;
        let mut col_multi = false;
        for r in 0..nrows {
            let row = h.list_nth(vlists, r)?;
            let rlen = h.list_len(row)?;
            if col < 0 || col >= rlen {
                continue;
            }
            let cell = h.list_nth(row, col)?;
            let Some(folded) = h.fold_spine(cell)? else {
                continue;
            };
            if h.tag(folded)? != TAG_CONST {
                continue;
            }
            if h.pg(PG_FIELDS, folded, 0, 6)?[0] != 0 {
                continue;
            }
            if first == 0 {
                first = folded;
            } else if !h.expr_bool(EX_EQUAL, first, folded)? {
                col_multi = true;
                break;
            }
        }
        if !col_multi {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Safe-Rust implementation of `sift_cte_rte_subquery`.
pub fn run_rte_subquery<H: PgAstHost>(
    h: &mut H,
    q: u64,
    stack: &[u64],
    rti: i32,
    inline_only: bool,
) -> Result<Option<(u64, Vec<u64>)>, H::Error> {
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(None);
    };
    let f = ri[0];
    if (f & (RF_LATERAL | RF_HAS_SEC)) != 0 {
        return Ok(None);
    }
    let kind = f & 0xF;
    if kind == RK_SUBQUERY && ri[1] != 0 {
        let mut next = Vec::with_capacity(stack.len() + 1);
        next.push(ri[1]);
        next.extend_from_slice(stack);
        return Ok(Some((ri[1], next)));
    }
    if kind == RK_CTE && (f & RF_SELF_REF) == 0 {
        let lvl = ri[2] as usize;
        if lvl < stack.len() {
            let owner = stack[lvl];
            let ctes = h.qinfo2(owner)?[1];
            let n = h.list_len(ctes)?;
            for i in 0..n {
                let cte = h.list_nth(ctes, i)?;
                let ci = h.pg(PG_CTE, cte, ri[3], 0)?;
                let cf = ci[0];
                if (cf & 8) != 0
                    && (cf & 1) != 0
                    && (cf & 2) != 0
                    && (!inline_only || h.cte_inlined(cte)?)
                {
                    let sub = ci[1];
                    let mut next = Vec::with_capacity(stack.len() - lvl + 1);
                    next.push(sub);
                    next.extend_from_slice(&stack[lvl..]);
                    return Ok(Some((sub, next)));
                }
            }
        }
    }
    Ok(None)
}

/// Safe-Rust implementation of `left_nonempty_walk`.
pub fn run_left_nonempty_walk<H: PgAstHost>(
    h: &mut H,
    mut q: u64,
    stack: &[u64],
    mut node: u64,
    proof: u8,
    init_tracked: &[i32],
) -> Result<bool, H::Error> {
    let mut cur_stack = stack.to_vec();
    let mut tracked: BTreeSet<i32> = init_tracked.iter().copied().collect();
    let need_multi = proof != SPINE_PROOF_NONEMPTY;

    for _ in 0..64 {
        if node == 0 || q == 0 || h.tag(node)? != TAG_REF {
            break;
        }
        let rti = h.pg(PG_FIELDS, node, 0, 0)?[0] as i32;
        let Some(ri) = h.rt_fetch(q, rti)? else {
            break;
        };
        let rf = ri[0];
        if (rf & (RF_LATERAL | RF_HAS_SEC)) != 0 {
            break;
        }
        if (rf & 0xF) == RK_VALUES {
            if !need_multi {
                return Ok((rf & RF_VALUES_NONEMPTY) != 0);
            }
            let tr: Vec<i32> = tracked.iter().copied().collect();
            return run_values_multi(h, ri[3], &tr);
        }
        let Some((sub, next_stack)) = run_rte_subquery(h, q, &cur_stack, rti, false)? else {
            break;
        };
        q = sub;
        cur_stack = next_stack;
        let qi = h.qinfo(q)?;
        let act = spine_hop_query_step(qi[0], proof);
        if act == SPINE_ACT_TARGET_SERIES || act == SPINE_ACT_SERIES {
            let tr: Vec<i32> = tracked.iter().copied().collect();
            let outer = if cur_stack.len() > 1 {
                &cur_stack[1..]
            } else {
                &[]
            };
            let r = h.ext(
                LEXT_SERIES,
                q,
                u64::from(proof),
                i32::from(act == SPINE_ACT_TARGET_SERIES),
                outer,
                &tr,
                &mut [],
            )?;
            return Ok(r[0] != 0);
        }
        if act != SPINE_ACT_CONTINUE {
            break;
        }
        let fl = h.pg(PG_FIELDS, qi[2], 0, 1)?[0];
        node = h.list_nth(fl, 0)?;
        if need_multi {
            if h.tag(node)? != TAG_REF || tracked.is_empty() {
                break;
            }
            let inner_rti = h.pg(PG_FIELDS, node, 0, 0)?[0] as i32;
            let mut next_tracked = BTreeSet::new();
            let mut map_ok = true;
            for &att in &tracked {
                let te = h.expr_u64(EX_GET_TLE, qi[3], att as u64)?;
                if te == 0 {
                    map_ok = false;
                    break;
                }
                let tf = h.pg(PG_FIELDS, te, 0, 4)?;
                if tf[2] != 0 {
                    map_ok = false;
                    break;
                }
                let Some(folded) = h.fold_spine(tf[0])? else {
                    map_ok = false;
                    break;
                };
                let vars = h.expr_u64(EX_PULL_VARS, folded, 0)?;
                let nv = h.list_len(vars)?;
                if nv == 0 {
                    map_ok = false;
                }
                for i in 0..nv {
                    let v = h.list_nth(vars, i)?;
                    let vf = h.pg(PG_FIELDS, v, 0, 5)?;
                    if vf[2] != 0 || vf[0] as i32 != inner_rti || (vf[1] as i32) <= 0 {
                        map_ok = false;
                        break;
                    }
                    next_tracked.insert(vf[1] as i32);
                }
                h.list_free(vars)?;
                if !map_ok {
                    break;
                }
            }
            tracked = next_tracked;
            if !map_ok || tracked.is_empty() {
                break;
            }
        }
    }
    Ok(false)
}

/// Safe-Rust implementation of `grouped_setop_ok`.
pub fn run_grouped_setop<H: PgAstHost>(
    h: &mut H,
    parent: u64,
    stack: &[u64],
    node: u64,
    depth: i32,
) -> Result<bool, H::Error> {
    let t = h.tag(node)?;
    if t == TAG_REF {
        let rti = h.pg(PG_FIELDS, node, 0, 0)?[0] as i32;
        let Some((sub, sub_stack)) = run_rte_subquery(h, parent, stack, rti, true)? else {
            return Ok(false);
        };
        return run_grouped_barrier(h, sub, &sub_stack, depth + 1);
    }
    if t == TAG_SETOP {
        let sf = h.pg(PG_FIELDS, node, 0, 3)?;
        return Ok(sf[0] != 0
            && run_grouped_setop(h, parent, stack, sf[1], depth)?
            && run_grouped_setop(h, parent, stack, sf[2], depth)?);
    }
    Ok(false)
}

/// Safe-Rust implementation of `grouped_barrier_query`.
pub fn run_grouped_barrier<H: PgAstHost>(
    h: &mut H,
    sub: u64,
    stack: &[u64],
    depth: i32,
) -> Result<bool, H::Error> {
    if depth > 16 || sub == 0 {
        return Ok(false);
    }
    let qi = h.qinfo(sub)?;
    let qf = qi[0];
    if (qf & QF_SELECT) == 0
        || (qf & (QF_TARGET_SRFS | QF_WINDOW | QF_LIMIT | QF_OFFSET | QF_ROWMARKS)) != 0
    {
        return Ok(false);
    }
    if (qf & QF_SETOP) != 0 {
        let setop = h.qinfo2(sub)?[0];
        return Ok((qf & QF_GSETS) == 0 && run_grouped_setop(h, sub, stack, setop, depth)?);
    }
    if (qf & (QF_HAS_AGGS | QF_GROUP | QF_GSETS)) != 0 {
        return Ok(true);
    }
    if (qf & (QF_HAVING | QF_DISTINCT | QF_SUBLINKS | QF_JT_QUALS)) != 0
        || (qf & (QF_HAS_JT | QF_FROM_ONE_REF)) != (QF_HAS_JT | QF_FROM_ONE_REF)
    {
        return Ok(false);
    }
    let fl = h.pg(PG_FIELDS, qi[2], 0, 1)?[0];
    let inner_rti = h.pg(PG_FIELDS, h.list_nth(fl, 0)?, 0, 0)?[0] as i32;
    let ntl = h.list_len(qi[3])?;
    let mut seen = BTreeSet::new();
    for i in 0..ntl {
        let te = h.list_nth(qi[3], i)?;
        let tf = h.pg(PG_FIELDS, te, 0, 4)?;
        if tf[2] != 0 {
            continue;
        }
        let (et, eu) = h.unwrap_relabel(tf[0])?;
        if et != TAG_VAR {
            return Ok(false);
        }
        let vf = h.pg(PG_FIELDS, eu, 0, 5)?;
        let att = vf[1] as i32;
        if vf[2] != 0 || vf[0] as i32 != inner_rti || att <= 0 || !seen.insert(att) {
            return Ok(false);
        }
    }
    if seen.is_empty() {
        return Ok(false);
    }
    let Some((inner, sub_stack)) = run_rte_subquery(h, sub, stack, inner_rti, true)? else {
        return Ok(false);
    };
    run_grouped_barrier(h, inner, &sub_stack, depth + 1)
}

/// Safe-Rust implementation of `sift_cte_projection_source`.
pub fn run_projection_source<H: PgAstHost>(
    h: &mut H,
    q: u64,
    stack: &[u64],
    rti: i32,
    cross: bool,
) -> Result<bool, H::Error> {
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(false);
    };
    let rf = ri[0];
    if (rf & 0xF) == RK_VALUES {
        if !cross || (rf & (RF_HAS_SEC | RF_LATERAL)) != 0 {
            return Ok(false);
        }
        let Some(folded) = h.fold_spine(ri[1])? else {
            return Ok(false);
        };
        return Ok(!h.expr_bool(EX_MAY_RAISE, folded, 0)?);
    }
    let Some((sub, sub_stack)) = run_rte_subquery(h, q, stack, rti, false)? else {
        return Ok(false);
    };
    let outer = if sub_stack.len() > 1 {
        &sub_stack[1..]
    } else {
        &[]
    };
    let r = h.ext(
        LEXT_PROJ_SOURCE_SUB,
        sub,
        u64::from(cross),
        0,
        outer,
        &[],
        &mut [],
    )?;
    Ok(r[0] != 0)
}

/// Safe-Rust implementation of `resolve_const_setop`.
pub(crate) fn run_resolve_const_setop<H: PgAstHost>(
    h: &mut H,
    parent: u64,
    stack: &[u64],
    node: u64,
    attno: i32,
    depth: i32,
) -> Result<Option<ConstInfo>, H::Error> {
    if node == 0 || depth > 16 {
        return Ok(None);
    }
    let t = h.tag(node)?;
    if t == TAG_REF {
        let rti = h.pg(PG_FIELDS, node, 0, 0)?[0] as i32;
        let Some(ri) = h.rt_fetch(parent, rti)? else {
            return Ok(None);
        };
        if (ri[0] & 0xF) != RK_SUBQUERY {
            return Ok(None);
        }
        let Some((sub, sub_stack)) = run_rte_subquery(h, parent, stack, rti, false)? else {
            return Ok(None);
        };
        return run_resolve_const_col(h, sub, &sub_stack, attno, depth + 1);
    }
    if t == TAG_SETOP {
        let sf = h.pg(PG_FIELDS, node, 0, 3)?;
        if sf[0] == 0 {
            return Ok(None);
        }
        let Some(lc) = run_resolve_const_setop(h, parent, stack, sf[1], attno, depth)? else {
            return Ok(None);
        };
        let Some(rc) = run_resolve_const_setop(h, parent, stack, sf[2], attno, depth)? else {
            return Ok(None);
        };
        if consts_equal(h, true, lc, rc)? {
            return Ok(Some(lc));
        }
    }
    Ok(None)
}

/// Safe-Rust implementation of `resolve_const_var`.
pub(crate) fn run_resolve_const_var<H: PgAstHost>(
    h: &mut H,
    q: u64,
    stack: &[u64],
    v: u64,
    depth: i32,
) -> Result<Option<ConstInfo>, H::Error> {
    if depth > 16 || q == 0 || v == 0 {
        return Ok(None);
    }
    let vf = h.pg(PG_FIELDS, v, 0, 5)?;
    let varno = vf[0] as i32;
    let attno = vf[1] as i32;
    if vf[2] != 0 || attno < 1 {
        return Ok(None);
    }
    let Some(ri) = h.rt_fetch(q, varno)? else {
        return Ok(None);
    };
    let rf = ri[0];
    if (rf & (RF_LATERAL | RF_HAS_SEC)) != 0 {
        return Ok(None);
    }
    if (rf & 0xF) == RK_VALUES {
        let vlists = ri[1];
        let nrows = h.list_len(vlists)?;
        if nrows == 0 {
            return Ok(None);
        }
        let mut first: Option<ConstInfo> = None;
        for r in 0..nrows {
            let row = h.list_nth(vlists, r)?;
            if attno > h.list_len(row)? {
                return Ok(None);
            }
            let Some(folded) = h.fold_spine(h.list_nth(row, attno - 1)?)? else {
                return Ok(None);
            };
            if h.tag(folded)? != TAG_CONST {
                return Ok(None);
            }
            let c = read_const(h, folded)?;
            if let Some(f) = first {
                if !consts_equal(h, true, f, c)? {
                    return Ok(None);
                }
            } else {
                first = Some(c);
            }
        }
        return Ok(first);
    }
    let Some((sub, sub_stack)) = run_rte_subquery(h, q, stack, varno, false)? else {
        return Ok(None);
    };
    run_resolve_const_col(h, sub, &sub_stack, attno, depth + 1)
}

/// Safe-Rust implementation of `resolve_const_expr`.
pub(crate) fn run_resolve_const_expr<H: PgAstHost>(
    h: &mut H,
    q: u64,
    stack: &[u64],
    e: u64,
    depth: i32,
) -> Result<Option<ConstInfo>, H::Error> {
    if e == 0 || depth > 16 {
        return Ok(None);
    }
    let (ut, u) = h.unwrap_relabel(e)?;
    if ut == TAG_CONST {
        return Ok(Some(read_const(h, u)?));
    }
    if !h.expr_bool(EX_CONTAIN_VAR, u, 0)?
        && let Some(folded) = h.fold_spine(u)?
        && h.tag(folded)? == TAG_CONST
    {
        return Ok(Some(read_const(h, folded)?));
    }
    if ut == TAG_VAR {
        let vf = h.pg(PG_FIELDS, u, 0, 5)?;
        let varno = vf[0] as i32;
        let attno = vf[1] as i32;
        if vf[2] == 0
            && let Some(ri) = h.rt_fetch(q, varno)?
            && (ri[0] & 0xF) == RK_GROUP
            && attno >= 1
            && attno <= h.list_len(ri[1])?
        {
            let gexpr = h.list_nth(ri[1], attno - 1)?;
            return run_resolve_const_expr(h, q, stack, gexpr, depth + 1);
        }
        let jt = h.qinfo(q)?[2];
        if h.expr_bool(EX_UNNULLABLE, jt, varno as u64)? {
            return run_resolve_const_var(h, q, stack, u, depth);
        }
    }
    Ok(None)
}

/// Safe-Rust implementation of `resolve_const_col`.
pub(crate) fn run_resolve_const_col<H: PgAstHost>(
    h: &mut H,
    q: u64,
    stack: &[u64],
    attno: i32,
    depth: i32,
) -> Result<Option<ConstInfo>, H::Error> {
    if depth > 16 || q == 0 {
        return Ok(None);
    }
    let qi = h.qinfo(q)?;
    if (qi[0] & QF_SELECT) == 0 {
        return Ok(None);
    }
    if (qi[0] & QF_SETOP) != 0 {
        if (qi[0] & QF_GSETS) != 0 {
            return Ok(None);
        }
        let setop = h.qinfo2(q)?[0];
        return run_resolve_const_setop(h, q, stack, setop, attno, depth);
    }
    let te = h.expr_u64(EX_GET_TLE, qi[3], attno as u64)?;
    if te == 0 {
        return Ok(None);
    }
    let tf = h.pg(PG_FIELDS, te, 0, 4)?;
    if tf[2] != 0 {
        return Ok(None);
    }
    let Some(c) = run_resolve_const_expr(h, q, stack, tf[0], depth)? else {
        return Ok(None);
    };
    if (qi[0] & QF_GSETS) == 0 || c.is_null {
        Ok(Some(c))
    } else {
        Ok(None)
    }
}

/// Safe-Rust implementation of `conjunct_is_tautology`.
pub(crate) fn run_conjunct_tautology<H: PgAstHost>(
    h: &mut H,
    q: u64,
    stack: &[u64],
    lrels: u64,
    rrels: u64,
    c: u64,
) -> Result<bool, H::Error> {
    let tg = h.pg(PG_TAG, c, 0, 0)?;
    let (ns, op) = if tg[0] == TAG_NOT && tg[1] != 0 && h.tag(tg[1])? == TAG_DISTINCT {
        (true, tg[1])
    } else if tg[0] == TAG_OP {
        (false, c)
    } else {
        return Ok(false);
    };
    let of = h.pg(PG_FIELDS, op, 0, 7)?;
    if of[2] == 0 || of[3] == 0 {
        return Ok(false);
    }
    let (at, a) = h.unwrap_relabel(h.list_nth(of[0], 0)?)?;
    let (bt, b) = h.unwrap_relabel(h.list_nth(of[0], 1)?)?;
    if at != TAG_VAR || bt != TAG_VAR {
        return Ok(false);
    }
    let va = h.pg(PG_FIELDS, a, 0, 5)?;
    let vb = h.pg(PG_FIELDS, b, 0, 5)?;
    let sides = (h.bms_has(lrels, va[0] as i32)? && h.bms_has(rrels, vb[0] as i32)?)
        || (h.bms_has(lrels, vb[0] as i32)? && h.bms_has(rrels, va[0] as i32)?);
    if va[2] != 0 || vb[2] != 0 || !sides {
        return Ok(false);
    }
    let Some(ca) = run_resolve_const_var(h, q, stack, a, 0)? else {
        return Ok(false);
    };
    let Some(cb) = run_resolve_const_var(h, q, stack, b, 0)? else {
        return Ok(false);
    };
    consts_equal(h, ns, ca, cb)
}

/// Safe-Rust implementation of `sift_cte_left_spine_ok`.
pub fn run_left_spine_ok<H: PgAstHost>(
    h: &mut H,
    q: u64,
    stack: &[u64],
    j: u64,
) -> Result<bool, H::Error> {
    if j == 0 {
        return Ok(false);
    }
    let jf = h.pg(PG_FIELDS, j, 0, 2)?;
    let (larg, rarg, quals) = (jf[1], jf[2], jf[3]);
    if quals == 0 || larg == 0 || h.tag(larg)? != TAG_REF {
        return Ok(false);
    }
    let Some(fq) = h.fold_spine(quals)? else {
        return Ok(false);
    };
    if h.expr_bool(EX_OUTER_REF, fq, 0)?
        || h.expr_bool(EX_REPLACES, fq, 0)?
        || h.expr_bool(EX_VOLATILE, fq, 0)?
        || h.expr_bool(EX_MAY_RAISE, fq, 0)?
    {
        return Ok(false);
    }
    // Check right grouped barrier
    if rarg == 0 || h.tag(rarg)? != TAG_REF {
        return Ok(false);
    }
    let rrti = h.pg(PG_FIELDS, rarg, 0, 0)?[0] as i32;
    let Some((rsub, rstack)) = run_rte_subquery(h, q, stack, rrti, true)? else {
        return Ok(false);
    };
    if !run_grouped_barrier(h, rsub, &rstack, 0)? {
        return Ok(false);
    }
    let l_rti = h.pg(PG_FIELDS, larg, 0, 0)?[0] as i32;
    let lrels = h.expr_u64(EX_RELIDS_JT, larg, 0)?;
    let rrels = h.expr_u64(EX_RELIDS_JT, rarg, 0)?;
    let conjs = h.expr_u64(EX_ANDS_IMPLICIT, fq, 0)?;
    let nconj = h.list_len(conjs)?;
    let mut tracked = BTreeSet::new();
    let mut ok = true;
    for i in 0..nconj {
        let c = h.list_nth(conjs, i)?;
        let vnos = h.expr_u64(EX_PULL_VARNOS, c, 0)?;
        let both = h.bms_overlap(vnos, lrels)? && h.bms_overlap(vnos, rrels)?;
        h.bms_free(vnos)?;
        if !both {
            ok = false;
            break;
        }
        if run_conjunct_tautology(h, q, stack, lrels, rrels, c)? {
            continue;
        }
        let qvars = h.expr_u64(EX_PULL_VARS, c, 0)?;
        let nv = h.list_len(qvars)?;
        let mut has_lvar = false;
        for k in 0..nv {
            let v = h.list_nth(qvars, k)?;
            let vf = h.pg(PG_FIELDS, v, 0, 5)?;
            if vf[2] == 0 && vf[0] as i32 == l_rti {
                if (vf[1] as i32) <= 0 {
                    ok = false;
                    break;
                }
                tracked.insert(vf[1] as i32);
                has_lvar = true;
            }
        }
        h.list_free(qvars)?;
        if !ok || !has_lvar {
            ok = false;
            break;
        }
    }
    h.bms_free(lrels)?;
    h.bms_free(rrels)?;
    if !ok {
        return Ok(false);
    }
    if tracked.is_empty() {
        run_left_nonempty_walk(h, q, stack, larg, SPINE_PROOF_NONEMPTY, &[])
    } else {
        let tr: Vec<i32> = tracked.into_iter().collect();
        run_left_nonempty_walk(h, q, stack, larg, SPINE_PROOF_DISTINCT, &tr)
    }
}
