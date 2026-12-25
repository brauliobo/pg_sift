//! Safe-Rust AST rewriter for fact-side shared reduction (`src/agg/plan/shared_reduce_build.c`).

use super::host::*;
use super::shared_reduce::{SR_EXT_APPLY_C, SharedAggKind, SharedReducePlan};

/// Sub-ops for `SR_EXT_APPLY_C` (shared_reduce_build.c).
pub const SRB_OP_BUILD_STATES_RTE: i32 = 1;
pub const SRB_OP_BUILD_DIM_SUBQ: i32 = 2;
pub const SRB_OP_BUILD_REWRITTEN_ARM: i32 = 3;
pub const SRB_OP_MUL_COPIES: i32 = 4;
pub const SRB_OP_AVG_OUTER: i32 = 5;
pub const SRB_OP_INSTALL_CTE: i32 = 6;
pub const SRB_OP_UPDATE_SETOP_COLS: i32 = 7;

fn remap_setop_to_fact<H: PlanTailHost>(
    h: &H,
    sr: &SharedReducePlan,
    n: u64,
) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    if h.tag(n)? == PT_TAG_VAR {
        let v = h.var_info(n)?;
        if v.varlevelsup == 0
            && v.varno == sr.setop_rti
            && v.varattno >= 1
            && (v.varattno as usize) <= sr.ncols
            && sr.is_fact_col[(v.varattno - 1) as usize]
        {
            let tm = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_VAR2)?[0] as i64 as i32;
            let fatt = sr.fact_att_of[(v.varattno - 1) as usize];
            return h.make_var(1, fatt, v.vartype, tm, v.varcollid);
        }
    }
    mutate_kids(h, n, 0, |k| remap_setop_to_fact(h, sr, k))
}

fn build_states_query<H: PlanTailHost>(h: &H, sr: &mut SharedReducePlan) -> Result<u64, H::Error> {
    let base = h.ext(
        SR_EXT_APPLY_C,
        sr.fact_cte,
        0,
        0,
        SRB_OP_BUILD_STATES_RTE,
        &[],
        &sr.fact_gcols,
    )?;
    let sq = base[0];
    if sq == 0 {
        return Ok(0);
    }
    let mut resno = base[1] as i32;
    let mut tlist = h.query_info(sq)?.target_list;
    for idx in 0..sr.aggs.len() {
        let orig = sr.aggs[idx].orig;
        let kind = sr.aggs[idx].kind;
        if kind == SharedAggKind::DistKey {
            continue;
        }
        let a1 = h.pg(PT_OP_NODE_GET, orig, 0, 0, PT_NG_AGGREF)?;
        let filter = remap_setop_to_fact(h, sr, h.copy_obj(a1[3])?)?;
        if kind == SharedAggKind::Avg {
            let arg0 = h.tle_info(h.list_nth(a1[2], 0)?)?.expr;
            let arg = remap_setop_to_fact(h, sr, h.copy_obj(arg0)?)?;
            let a2 = h.pg(PT_OP_NODE_GET, orig, 0, 0, PT_NG_AGGREF2)?;
            let argtype = h.list_nth_oid(a2[0], 0)?;
            let sagg = h.pg(PT_OP_BUILD, arg, argtype, filter, PT_BLD_SUM_OF_EXPR)?[0];
            let arg_c = h.copy_obj(arg)?;
            let filt_c = h.copy_obj(filter)?;
            let cagg = h.pg(PT_OP_BUILD, arg_c, argtype, filt_c, PT_BLD_SIMPLE_AGG)?[0];
            resno += 1;
            sr.aggs[idx].state_col = resno;
            let tle1 = h.pg(PT_OP_BUILD, sagg, resno as u64, 1, PT_BLD_TLE)?[0];
            tlist = h.lappend(tlist, tle1)?;
            sr.state_aggs.push(sagg);
            resno += 1;
            sr.aggs[idx].state_col2 = resno;
            let tle2 = h.pg(PT_OP_BUILD, cagg, resno as u64, 1, PT_BLD_TLE)?[0];
            tlist = h.lappend(tlist, tle2)?;
            sr.state_aggs.push(cagg);
        } else {
            let sagg = remap_setop_to_fact(h, sr, h.copy_obj(orig)?)?;
            let _ = h.pg(PT_OP_SET, sagg, 0, 1, PT_SET_AGG_ARGS)?;
            resno += 1;
            sr.aggs[idx].state_col = resno;
            let tle = h.pg(PT_OP_BUILD, sagg, resno as u64, 1, PT_BLD_TLE)?[0];
            tlist = h.lappend(tlist, tle)?;
            sr.state_aggs.push(sagg);
        }
    }
    let _ = h.pg(PT_OP_SET, sq, tlist, 0, PT_SET_Q_TLIST)?;
    let _ = h.pg(
        PT_OP_SET,
        sq,
        PT_QF_HAS_AGGS,
        u64::from(!sr.state_aggs.is_empty()),
        PT_SET_Q_FLAGS,
    )?;
    Ok(sq)
}

fn build_outer_agg<H: PlanTailHost>(
    h: &H,
    sr: &SharedReducePlan,
    it_idx: usize,
) -> Result<u64, H::Error> {
    let it = &sr.aggs[it_idx];
    let ndim = sr.dim_gcols.len() as i32;
    let copies = h.make_var(sr.setop_rti, sr.copies_col, PT_OID_INT8, -1, PT_OID_INVALID)?;
    let att = ndim + it.state_col;
    match it.kind {
        SharedAggKind::DistKey => {
            let c = h.copy_obj(it.orig)?;
            let te0 = h.list_nth(h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_AGGREF)?[2], 0)?;
            let (t, m, coll) = h.expr_type_info(h.tle_info(te0)?.expr)?;
            let kv = h.make_var(sr.setop_rti, ndim + 1, t, m, coll)?;
            let _ = h.pg(PT_OP_SET, te0, kv, 0, PT_SET_TLE_EXPR)?;
            Ok(c)
        }
        SharedAggKind::DistUnique => {
            let dv = h.make_var(sr.setop_rti, att, PT_OID_INT8, -1, PT_OID_INVALID)?;
            let s = h.pg(PT_OP_BUILD, dv, PT_OID_INT8, 0, PT_BLD_SUM_OF_EXPR)?[0];
            Ok(h.pg(PT_OP_BUILD, 1, PT_OID_INT8, s, PT_BLD_FUNC1)?[0])
        }
        SharedAggKind::MinMax => {
            let c = h.copy_obj(it.orig)?;
            let a1 = h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_AGGREF)?;
            let mv = h.make_var(sr.setop_rti, att, a1[0] >> 32, -1, a1[1] & 0xFFFF_FFFF)?;
            let _ = h.pg(PT_OP_SET, c, mv, 0, PT_SET_AGG_ARGS)?;
            let _ = h.pg(PT_OP_SET, c, 0, 0, PT_SET_AGG_FILTER)?;
            Ok(c)
        }
        SharedAggKind::Count => {
            let cv = h.make_var(sr.setop_rti, att, PT_OID_INT8, -1, PT_OID_INVALID)?;
            let mul = h.ext(
                SR_EXT_APPLY_C,
                cv,
                PT_OID_INT8,
                copies,
                SRB_OP_MUL_COPIES,
                &[],
                &[],
            )?[0];
            let s = h.pg(PT_OP_BUILD, mul, PT_OID_INT8, 0, PT_BLD_SUM_OF_EXPR)?[0];
            Ok(h.pg(PT_OP_BUILD, 1, PT_OID_INT8, s, PT_BLD_FUNC1)?[0])
        }
        SharedAggKind::Sum => {
            let st = h.pg(PT_OP_NODE_GET, it.orig, 0, 0, PT_NG_AGGREF)?[0] >> 32;
            let sv = h.make_var(sr.setop_rti, att, st, -1, PT_OID_INVALID)?;
            let mul = h.ext(SR_EXT_APPLY_C, sv, st, copies, SRB_OP_MUL_COPIES, &[], &[])?[0];
            let s = h.pg(PT_OP_BUILD, mul, st, 0, PT_BLD_SUM_OF_EXPR)?[0];
            let s_type = h.pg(PT_OP_NODE_GET, s, 0, 0, PT_NG_AGGREF)?[0] >> 32;
            Ok(h.pg(PT_OP_BUILD, s, s_type, st, PT_BLD_COERCE)?[0])
        }
        SharedAggKind::Avg => {
            let sidx = (it.state_col - sr.fact_gcols.len() as i32 - 1) as usize;
            let sagg = sr.state_aggs[sidx];
            let st = h.pg(PT_OP_NODE_GET, sagg, 0, 0, PT_NG_AGGREF)?[0] >> 32;
            let out_t = h.pg(PT_OP_NODE_GET, it.orig, 0, 0, PT_NG_AGGREF)?[0] >> 32;
            Ok(h.ext(
                SR_EXT_APPLY_C,
                sr.setop_rti as u64,
                copies,
                (st & 0xFFFF_FFFF) | ((out_t & 0xFFFF_FFFF) << 32),
                SRB_OP_AVG_OUTER,
                &[],
                &[ndim + it.state_col, ndim + it.state_col2],
            )?[0])
        }
        SharedAggKind::None => Ok(it.orig),
    }
}

fn rewrite_outer_expr<H: PlanTailHost>(
    h: &H,
    sr: &SharedReducePlan,
    n: u64,
) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    match h.tag(n)? {
        PT_TAG_AGGREF => {
            for idx in 0..sr.aggs.len() {
                if h.equal(sr.aggs[idx].orig, n)? {
                    return build_outer_agg(h, sr, idx);
                }
            }
        }
        PT_TAG_VAR => {
            let v = h.var_info(n)?;
            if v.varlevelsup == 0 && v.varno == sr.setop_rti {
                let ndim = sr.dim_gcols.len() as i32;
                let tm = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_VAR2)?[0] as i64 as i32;
                if sr.is_fact_col[(v.varattno - 1) as usize] {
                    let fatt = sr.fact_att_of[(v.varattno - 1) as usize];
                    for (pos, &g) in sr.fact_gcols.iter().enumerate() {
                        if g == fatt {
                            return Ok(h.pg(
                                PT_OP_BUILD,
                                (sr.setop_rti as u64) | (((ndim + pos as i32 + 1) as u64) << 32),
                                v.vartype | (u64::from(tm as u32) << 32),
                                v.varcollid,
                                PT_BLD_VAR,
                            )?[0]);
                        }
                    }
                } else {
                    for (pos, &d) in sr.dim_gcols.iter().enumerate() {
                        if d == v.varattno {
                            return Ok(h.pg(
                                PT_OP_BUILD,
                                (sr.setop_rti as u64) | (((pos as i32 + 1) as u64) << 32),
                                v.vartype | (u64::from(tm as u32) << 32),
                                v.varcollid,
                                PT_BLD_VAR,
                            )?[0]);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    let kids = h.walk_children(n, 1, 0)?;
    let mut out = Vec::with_capacity(kids.len());
    for k in kids {
        out.push(rewrite_outer_expr(h, sr, k)?);
    }
    h.mutate_children(n, &out)
}

/// Applies the shared reduction rewrite to `sr`.
pub fn apply_shared_reduce<H: PlanTailHost>(
    h: &H,
    sr: &mut SharedReducePlan,
) -> Result<bool, H::Error> {
    let states_q = build_states_query(h, sr)?;
    if states_q == 0 {
        return Ok(false);
    }
    let st_len = h.list_len(h.query_info(states_q)?.target_list)? as i32;
    sr.copies_col = sr.dim_gcols.len() as i32 + st_len + 1;
    let mut new_arms = Vec::with_capacity(sr.arms.len());
    for sa in &sr.arms {
        let mut arm_cols = 0u64;
        for &c in &sa.cols {
            arm_cols = h.lappend(arm_cols, c)?;
        }
        let dq = if sa.has_dim {
            let d = h.ext(
                SR_EXT_APPLY_C,
                sa.orig,
                sa.dim_from,
                sa.dim_quals,
                SRB_OP_BUILD_DIM_SUBQ,
                &[sa.dim_key, arm_cols],
                &{
                    let mut v = vec![sa.fact_rti as i32];
                    v.extend_from_slice(&sr.dim_gcols);
                    v
                },
            )?[0];
            if d == 0 {
                return Ok(false);
            }
            d
        } else {
            0
        };
        let aq = h.ext(
            SR_EXT_APPLY_C,
            states_q,
            dq,
            sa.join_eqop,
            SRB_OP_BUILD_REWRITTEN_ARM,
            &[arm_cols],
            &sr.dim_gcols,
        )?[0];
        if aq == 0 {
            return Ok(false);
        }
        new_arms.push(aq);
    }
    let arm_rtis: Vec<i32> = sr.arms.iter().map(|a| a.ref_rti as i32).collect();
    let _ = h.ext(
        SR_EXT_APPLY_C,
        sr.q,
        sr.fact_cte,
        states_q,
        SRB_OP_INSTALL_CTE,
        &new_arms,
        &{
            let mut v = vec![sr.fact_cte_idx, sr.setop_rti as i32];
            v.extend_from_slice(&arm_rtis);
            v
        },
    )?;
    let _ = h.ext(
        SR_EXT_APPLY_C,
        sr.setop,
        new_arms[0],
        sr.arms[0].ref_rti as u64,
        SRB_OP_UPDATE_SETOP_COLS,
        &[],
        &[],
    )?;
    let qi = h.query_info(sr.q)?;
    for rte in h.list_collect(qi.rtable)? {
        if h.rte_info(rte)?.kind() == PT_RK_GROUP {
            let ge = h.rte_part(rte, 2)?[2];
            let nge = rewrite_outer_expr(h, sr, ge)?;
            let _ = h.pg(PT_OP_SET, rte, nge, 0, PT_SET_RTE_GROUPEXPRS)?;
        }
    }
    for te in h.list_collect(qi.target_list)? {
        let e = h.tle_info(te)?.expr;
        let ne = rewrite_outer_expr(h, sr, e)?;
        let _ = h.pg(PT_OP_SET, te, ne, 0, PT_SET_TLE_EXPR)?;
    }
    let hav = h.query_part(sr.q, 1)?[2];
    let nhav = rewrite_outer_expr(h, sr, hav)?;
    let _ = h.pg(PT_OP_SET, sr.q, nhav, 0, PT_SET_Q_HAVING)?;
    Ok(true)
}
