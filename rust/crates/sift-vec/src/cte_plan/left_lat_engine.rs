//! EC-safe quals and lateral-after-body walkers split from `left_engine`.

use crate::cte_plan::JOIN_KIND_INNER;
use crate::cte_plan::JOIN_KIND_LEFT;
use crate::cte_plan::QF_FROM_ONE_REF1_FN;
use crate::cte_plan::left_engine::LEXT_FOLDED_Q;
use crate::cte_plan::left_engine::LEXT_LAT_FN_OK;
use crate::cte_plan::left_spine::ec_conjunct_step;
use crate::cte_plan::left_spine::lat_inner_subquery_ok;
use crate::cte_plan::left_spine::lat_outer_query_ok;
use crate::cte_plan::pg::PgAstExt;
use crate::cte_plan::pg::RF_HAS_SEC;
use crate::cte_plan::pg::RF_LATERAL;
use crate::cte_plan::pg::RK_FUNCTION;
use crate::cte_plan::pg::RK_SUBQUERY;
use crate::cte_plan::pg::TAG_CONST;
use crate::cte_plan::pg::TAG_FROM;
use crate::cte_plan::pg::TAG_FUNC;
use crate::cte_plan::pg::TAG_JOIN;
use crate::cte_plan::pg::TAG_LIST;
use crate::cte_plan::pg::TAG_NULLTEST;
use crate::cte_plan::pg::TAG_OP;
use crate::cte_plan::pg::TAG_REF;
use crate::cte_plan::pg::TAG_VAR;
use crate::cte_plan::pg::{CteRead, PgAstHost};

fn lhs_in_seen<H: PgAstHost>(h: &H, seen: u64, lhs: u64) -> Result<bool, H::Error> {
    if lhs == 0 {
        return Ok(false);
    }
    let sl = h.list_len(seen)?;
    for k in 0..sl {
        if h.ast().equal(lhs, h.list_nth(seen, k)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Safe-Rust implementation of `sift_cte_quals_ec_safe_seen`.
pub fn run_quals_ec_safe<H: PgAstHost>(
    h: &mut H,
    quals: u64,
    flags: u8,
    mut seen: u64,
) -> Result<(bool, u64), H::Error> {
    let conjs = h.ast().ands_implicit(quals)?;
    let n = h.list_len(conjs)?;
    for i in 0..n {
        let c = h.list_nth(conjs, i)?;
        let t = h.tag(c)?;
        if t == TAG_CONST {
            let cf = h.ast().const_fields(c)?;
            let f = u32::from(cf[0] != 0) | (u32::from(cf[3] != 0) << 1);
            if !ec_conjunct_step(flags, 1, f, 0, 0, false).0 {
                return Ok((false, seen));
            }
            continue;
        }
        let lvl0 = h.ast().contain_lvl0(c)?;
        let (kind, f, lhs, lvl, att) = if t == TAG_NULLTEST {
            let nf = h.ast().null_fields(c)?;
            let (at, arg) = h.unwrap_relabel(nf[0])?;
            let f = (u32::from(lvl0) << 2)
                | ((nf[1] as u32 & 1) << 3)
                | (((nf[1] as u32 >> 1) & 1) << 4)
                | (((nf[1] as u32 >> 2) & 1) << 5)
                | (u32::from(at == TAG_VAR) << 7);
            let (lvl, att) = if at == TAG_VAR {
                let vf = h.ast().var_fields(arg)?;
                (vf[2] as i32, vf[1] as i32)
            } else {
                (0, 0)
            };
            (2u8, f, arg, lvl, att)
        } else if t == TAG_OP {
            let of = h.ast().operator_fields(c)?;
            let n2 = h.list_len(of[0])? == 2;
            let (at, a) = if n2 {
                h.unwrap_relabel(h.list_nth(of[0], 0)?)?
            } else {
                (0, 0)
            };
            let (bt, b) = if n2 {
                h.unwrap_relabel(h.list_nth(of[0], 1)?)?
            } else {
                (0, 0)
            };
            let (lht, lhs, kc) = if n2 && bt == TAG_CONST {
                (at, a, b)
            } else if n2 && at == TAG_CONST {
                (bt, b, a)
            } else {
                (0, 0, 0)
            };
            let k_null = kc != 0 && h.ast().const_fields(kc)?[0] != 0;
            let lhs_has_var = lhs != 0 && lht != TAG_VAR && h.ast().contain_var(lhs)?;
            let f = (u32::from(lvl0) << 2)
                | (u32::from(lhs != 0) << 6)
                | (u32::from(lht == TAG_VAR) << 7)
                | (u32::from(lhs_has_var) << 8)
                | (u32::from(n2) << 9)
                | (u32::from(of[2] != 0) << 10)
                | (u32::from(of[3] != 0) << 11)
                | (u32::from(h.ast().may_raise(c)?) << 12)
                | (u32::from(k_null) << 13);
            let (lvl, att) = if lht == TAG_VAR {
                let vf = h.ast().var_fields(lhs)?;
                (vf[2] as i32, vf[1] as i32)
            } else {
                (0, 0)
            };
            (3u8, f, lhs, lvl, att)
        } else {
            return Ok((false, seen));
        };
        let dup = lhs_in_seen(h, seen, lhs)?;
        let (ok, app) = ec_conjunct_step(flags, kind, f, lvl, att, dup);
        if !ok {
            return Ok((false, seen));
        }
        if app && lhs != 0 {
            seen = h.list_append(seen, lhs)?;
        }
    }
    Ok((true, seen))
}

/// Safe-Rust implementation of `lat_from_contains_rti`.
pub fn run_from_contains_rti<H: PgAstHost>(h: &mut H, n: u64, rti: u32) -> Result<bool, H::Error> {
    let t = h.tag(n)?;
    if t == TAG_REF {
        return Ok(h.ast().range_ref(n)? as u32 == rti);
    }
    if t == TAG_FROM {
        let fl = h.ast().from_fields(n)?[0];
        let len = h.list_len(fl)?;
        for i in 0..len {
            if run_from_contains_rti(h, h.list_nth(fl, i)?, rti)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if t == TAG_JOIN {
        let jf = h.ast().join_fields(n)?;
        return Ok(run_from_contains_rti(h, jf[1], rti)? || run_from_contains_rti(h, jf[2], rti)?);
    }
    Ok(false)
}

/// Safe-Rust implementation of `lat_join_after_uncond_ok`.
pub fn run_lat_join_after_uncond<H: PgAstHost>(
    h: &mut H,
    n: u64,
    rti: u32,
    allow_where: bool,
) -> Result<bool, H::Error> {
    let t = h.tag(n)?;
    if t == TAG_REF {
        return Ok(h.ast().range_ref(n)? as u32 == rti);
    }
    if t == TAG_FROM {
        let ff = h.ast().from_fields(n)?;
        if !allow_where && ff[1] != 0 {
            return Ok(false);
        }
        let len = h.list_len(ff[0])?;
        for i in 0..len {
            let item = h.list_nth(ff[0], i)?;
            if run_from_contains_rti(h, item, rti)? {
                return run_lat_join_after_uncond(h, item, rti, allow_where);
            }
        }
        return Ok(false);
    }
    if t == TAG_JOIN {
        let jf = h.ast().join_fields(n)?;
        let jk = jf[0] as u32;
        let tq = jf[3] == 0 || (h.tag(jf[3])? == TAG_CONST && h.ast().const_fields(jf[3])?[3] != 0);
        if run_from_contains_rti(h, jf[1], rti)? {
            return Ok((jk == JOIN_KIND_LEFT || (jk == JOIN_KIND_INNER && tq))
                && run_lat_join_after_uncond(h, jf[1], rti, allow_where)?);
        }
        if run_from_contains_rti(h, jf[2], rti)? {
            return Ok((jk == JOIN_KIND_INNER || jk == JOIN_KIND_LEFT)
                && tq
                && run_lat_join_after_uncond(h, jf[2], rti, allow_where)?);
        }
    }
    Ok(false)
}

/// Safe-Rust implementation of `lat_sub_left_spine_ok`.
pub(crate) fn run_lat_sub_left_spine<H: PgAstHost>(
    h: &mut H,
    mut n: u64,
    sub: u64,
) -> Result<Option<i32>, H::Error> {
    while h.tag(n)? == TAG_JOIN {
        let jf = h.ast().join_fields(n)?;
        if jf[0] as u32 != JOIN_KIND_LEFT || h.tag(jf[2])? != TAG_REF {
            return Ok(None);
        }
        if jf[3] != 0 && h.ast().qual_raise(jf[3], sub)? {
            return Ok(None);
        }
        let rti = h.ast().range_ref(jf[2])?;
        let Some(ri) = h.rt_fetch(sub, rti)? else {
            return Ok(None);
        };
        if (ri[0] & 0xF) != RK_SUBQUERY
            || ri[1] == 0
            || (ri[0] & RF_HAS_SEC) != 0
            || h.ast().cte_raise(ri[1])?
        {
            return Ok(None);
        }
        n = jf[1];
    }
    if h.tag(n)? != TAG_REF {
        return Ok(None);
    }
    let rti = h.ast().range_ref(n)?;
    let nr = h.list_len(h.qinfo(sub)?[1])?;
    Ok((rti >= 1 && rti <= nr).then_some(rti))
}

fn run_lat_fn_rte_ok<H: PgAstHost>(
    h: &mut H,
    fn_rte: u64,
    expr_q: u64,
    var_depth: i32,
) -> Result<bool, H::Error> {
    let ri = h.ast().rte_fields(fn_rte)?;
    if (ri[0] & 0xF) != RK_FUNCTION || (ri[0] & RF_HAS_SEC) != 0 || h.list_len(ri[1])? != 1 {
        return Ok(false);
    }
    let fr = h.ast().fold_constants(ri[1], var_depth)?;
    if fr[0] == 0 || h.tag(fr[1])? != TAG_LIST || h.list_len(fr[1])? != 1 {
        return Ok(false);
    }
    let rtf = h.list_nth(fr[1], 0)?;
    let fe = h.ast().range_function(rtf)?;
    if h.tag(fe)? != TAG_FUNC {
        return Ok(false);
    }
    let ff = h.ast().function_fields(fe)?;
    if ff[2] == 0 || h.ast().expr_raise(ff[0], expr_q)? {
        return Ok(false);
    }
    Ok(h.ext(LEXT_LAT_FN_OK, fe, fn_rte, var_depth, &[], &[], &mut [])?[0] != 0)
}

/// Safe-Rust implementation of `sift_cte_lateral_subq_after_body_ok`.
pub fn run_lat_subq_after_body<H: PgAstHost>(
    h: &mut H,
    q: u64,
    lat_rti: i32,
    uncond_nonempty: bool,
) -> Result<bool, H::Error> {
    let qi = h.qinfo(q)?;
    let nr = h.list_len(qi[1])?;
    if !lat_outer_query_ok(qi[0], uncond_nonempty, lat_rti, nr) {
        return Ok(false);
    }
    let jt_quals = h.ast().from_fields(qi[2])?[1];
    if jt_quals != 0 && h.ast().qual_raise(jt_quals, q)? {
        return Ok(false);
    }
    if !run_lat_join_after_uncond(h, qi[2], lat_rti as u32, true)? {
        return Ok(false);
    }
    let mut cur_q = q;
    let mut cur_rti = lat_rti;
    for var_depth in 1i32..=128 {
        let Some(ri) = h.rt_fetch(cur_q, cur_rti)? else {
            return Ok(false);
        };
        let rf = ri[0];
        if (rf & 0xF) != RK_SUBQUERY
            || (rf & RF_LATERAL) == 0
            || (rf & RF_HAS_SEC) != 0
            || ri[1] == 0
        {
            return Ok(false);
        }
        let sub = h.ext(LEXT_FOLDED_Q, ri[1], 0, 0, &[], &[], &mut [])?[0];
        if sub == 0 {
            return Ok(false);
        }
        let sqi = h.qinfo(sub)?;
        if !lat_inner_subquery_ok(sqi[0])
            || h.ast().volatile(sub)?
            || h.ast().replaces(sub)?
            || h.ast().sorts_raise(sub)?
            || h.ast().expr_raise(sqi[3], sub)?
        {
            return Ok(false);
        }
        let sjt = h.ast().from_fields(sqi[2])?;
        if h.ast().qual_raise(sjt[1], sub)? {
            return Ok(false);
        }
        if (sqi[0] & QF_FROM_ONE_REF1_FN) != 0 {
            let fn_rte = h.list_nth(sqi[1], 0)?;
            return run_lat_fn_rte_ok(h, fn_rte, sub, var_depth);
        }
        let Some(larg_rti) = run_lat_sub_left_spine(h, h.list_nth(sjt[0], 0)?, sub)? else {
            return Ok(false);
        };
        cur_q = sub;
        cur_rti = larg_rti;
    }
    Ok(false)
}

/// Safe-Rust implementation of `sift_cte_lateral_fn_after_body_ok`.
pub fn run_lat_fn_after_body<H: PgAstHost>(
    h: &mut H,
    q: u64,
    rte: u64,
    uncond_nonempty: bool,
) -> Result<bool, H::Error> {
    if q == 0 || rte == 0 || (h.ast().rte_fields(rte)?[0] & RF_LATERAL) == 0 {
        return Ok(false);
    }
    let qi = h.qinfo(q)?;
    let nr = h.list_len(qi[1])?;
    let mut lat_rti = 0i32;
    for i in 0..nr {
        if h.list_nth(qi[1], i)? == rte {
            lat_rti = i + 1;
            break;
        }
    }
    if !lat_outer_query_ok(qi[0], uncond_nonempty, lat_rti, nr)
        || !run_lat_join_after_uncond(h, qi[2], lat_rti as u32, true)?
    {
        return Ok(false);
    }
    run_lat_fn_rte_ok(h, rte, q, 0)
}
