//! Full safe-Rust engine for `src/agg/plan/lateral_inline.c` built on
//! [`PgAstHost`] (`#![forbid(unsafe_code)]`).

use std::collections::BTreeSet;

use crate::cte_plan::JOIN_KIND_INNER;
use crate::cte_plan::JOIN_KIND_LEFT;
use crate::cte_plan::QF_GROUP;
use crate::cte_plan::QF_GSETS;
use crate::cte_plan::QF_HAS_AGGS;
use crate::cte_plan::QF_ROWMARKS;
use crate::cte_plan::QF_SELECT;
use crate::cte_plan::QF_SETOP;
use crate::cte_plan::QF_SUBLINKS;
use crate::cte_plan::QF_TARGET_SRFS;
use crate::cte_plan::QF_WINDOW;
use crate::cte_plan::lateral::is_fromless_row;
use crate::cte_plan::lateral::is_function_rows;
use crate::cte_plan::lateral::is_joined_rows;
use crate::cte_plan::lateral::is_one_row_shape;
use crate::cte_plan::lateral::is_plain_rows;
use crate::cte_plan::lateral::is_raising_lookup_shape;
use crate::cte_plan::lateral::mapping_subquery_shape_ok;
use crate::cte_plan::left_engine::run_rte_subquery;
use crate::cte_plan::pg::EX_ANDS_IMPLICIT;
use crate::cte_plan::pg::EX_HAS_SUBLINK;
use crate::cte_plan::pg::EX_MAY_RAISE;
use crate::cte_plan::pg::EX_NONSTRICT;
use crate::cte_plan::pg::EX_PULL_VARNOS;
use crate::cte_plan::pg::EX_VARS_LVL;
use crate::cte_plan::pg::EX_VOLATILE;
use crate::cte_plan::pg::PG_BMS;
use crate::cte_plan::pg::PG_CTE;
use crate::cte_plan::pg::PG_FIELDS;
use crate::cte_plan::pg::PG_RTE;
use crate::cte_plan::pg::PgAstExt;
use crate::cte_plan::pg::PgAstHost;
use crate::cte_plan::pg::RF_LATERAL;
use crate::cte_plan::pg::RF_SEC_BARRIER;
use crate::cte_plan::pg::RK_CTE;
use crate::cte_plan::pg::RK_FUNCTION;
use crate::cte_plan::pg::RK_RELATION;
use crate::cte_plan::pg::RK_SUBQUERY;
use crate::cte_plan::pg::TAG_CONST;
use crate::cte_plan::pg::TAG_FROM;
use crate::cte_plan::pg::TAG_FUNC;
use crate::cte_plan::pg::TAG_JOIN;
use crate::cte_plan::pg::TAG_REF;
use crate::cte_plan::pg::TAG_VAR;

/// Module-local extension ops for `lateral_inline.c` (`op >= 400`).
pub(crate) const LATC_SLOT: u32 = 400;
pub(crate) const LATC_ONE_ROW_LIMIT: u32 = 401;
pub(crate) const LATC_RAISING_WALK: u32 = 402;
pub(crate) const LATC_APPLY_INLINE: u32 = 403;
pub(crate) const LATC_MAPPING_CHECK: u32 = 404;
pub(crate) const LATC_APPLY_MAPPING: u32 = 405;
pub(crate) const LATC_UNNEST_FN: u32 = 406;
pub(crate) const LATC_APPLY_PLACE_DIM: u32 = 407;
pub(crate) const LATC_PRUNE_CHECK: u32 = 408;
pub(crate) const LATC_SET_JOIN_INNER: u32 = 409;
pub(crate) const LATC_COLLECT_SUBLINKS: u32 = 410;
pub(crate) const LATC_COLS_WHOLE: u32 = 411;

fn slot_read<H: PgAstHost>(h: &mut H, at: u64) -> Result<u64, H::Error> {
    Ok(h.ext(LATC_SLOT, at, 0, 0, &[], &[], &mut [])?[0])
}

fn join_child_slots<H: PgAstHost>(h: &mut H, j: u64) -> Result<(u64, u64), H::Error> {
    let r = h.ext(LATC_SLOT, j, 0, 1, &[], &[], &mut [])?;
    Ok((r[0], r[1]))
}

fn from_elem_slot<H: PgAstHost>(h: &mut H, fl: u64, idx: i32) -> Result<u64, H::Error> {
    Ok(h.ext(LATC_SLOT, fl, 0, idx + 2, &[], &[], &mut [])?[0])
}

fn slot_write<H: PgAstHost>(h: &mut H, at: u64, val: u64) -> Result<(), H::Error> {
    let _ = h.ext(LATC_SLOT, at, val, -1, &[], &[], &mut [])?;
    Ok(())
}

fn on_true<H: PgAstHost>(h: &mut H, quals: u64) -> Result<bool, H::Error> {
    Ok(quals == 0 || (h.tag(quals)? == TAG_CONST && h.pg(PG_FIELDS, quals, 0, 6)?[3] != 0))
}

fn on_every_row<H: PgAstHost>(h: &mut H, jk: u32, quals: u64) -> Result<bool, H::Error> {
    Ok(jk != JOIN_KIND_LEFT || on_true(h, quals)?)
}

fn one_row_query<H: PgAstHost>(h: &mut H, sq: u64) -> Result<bool, H::Error> {
    if sq == 0 {
        return Ok(false);
    }
    let qi = h.qinfo(sq)?;
    let vol = h.expr_bool(EX_VOLATILE, sq, 0)?;
    if !is_one_row_shape(qi[0], vol) {
        return Ok(false);
    }
    Ok(h.ext(LATC_ONE_ROW_LIMIT, sq, 0, 0, &[], &[], &mut [])?[0] != 0)
}

fn fromless_row<H: PgAstHost>(h: &mut H, rte: u64) -> Result<bool, H::Error> {
    let ri = h.pg(PG_RTE, rte, 0, 0)?;
    if (ri[0] & 0xF) != RK_SUBQUERY || ri[1] == 0 {
        return Ok(false);
    }
    let s = ri[1];
    let sqi = h.qinfo(s)?;
    let sjq = if sqi[2] != 0 {
        h.pg(PG_FIELDS, sqi[2], 0, 1)?[1]
    } else {
        0
    };
    if !is_fromless_row(true, true, sqi[0], false) {
        return Ok(false);
    }
    let orow = one_row_query(h, s)?;
    let qraise = sjq != 0 && h.expr_bool(EX_MAY_RAISE, sjq, 0)?;
    Ok(is_fromless_row(true, orow, sqi[0], qraise))
}

fn function_rows<H: PgAstHost>(h: &mut H, rte: u64) -> Result<bool, H::Error> {
    let ri = h.pg(PG_RTE, rte, 0, 0)?;
    let k = ri[0] & 0xF;
    if k == RK_FUNCTION {
        return Ok(true);
    }
    if k != RK_SUBQUERY || ri[1] == 0 {
        return Ok(false);
    }
    let sqi = h.qinfo(ri[1])?;
    Ok(is_function_rows(false, true, sqi[0]))
}

fn table_rows<H: PgAstHost>(
    h: &mut H,
    q: u64,
    mut n: u64,
    items: &mut BTreeSet<i32>,
) -> Result<bool, H::Error> {
    loop {
        let t = h.tag(n)?;
        if t == TAG_REF {
            let rti = h.pg(PG_FIELDS, n, 0, 0)?[0] as i32;
            let Some(ri) = h.rt_fetch(q, rti)? else {
                return Ok(false);
            };
            return Ok((ri[0] & 0xF) == RK_RELATION);
        }
        if t != TAG_JOIN {
            return Ok(false);
        }
        let jf = h.pg(PG_FIELDS, n, 0, 2)?;
        if jf[0] as u32 != JOIN_KIND_LEFT || h.tag(jf[2])? != TAG_REF {
            return Ok(false);
        }
        let rrti = h.pg(PG_FIELDS, jf[2], 0, 0)?[0] as i32;
        let Some(ri) = h.rt_fetch(q, rrti)? else {
            return Ok(false);
        };
        if !function_rows(h, ri[3])? {
            return Ok(false);
        }
        items.insert(rrti);
        let jrti = h.pg(PG_FIELDS, n, 1, 2)?[0] as i32;
        if jrti != 0 {
            items.insert(jrti);
        }
        n = jf[1];
    }
}

fn raising_inline_ok<H: PgAstHost>(
    h: &mut H,
    q: u64,
    rti: i32,
    jrti: i32,
    raising: &[i32],
    j: u64,
) -> Result<bool, H::Error> {
    if raising.is_empty() {
        return Ok(true);
    }
    let qi = h.qinfo(q)?;
    let jt = h.pg(PG_FIELDS, qi[2], 0, 1)?;
    let jf = h.pg(PG_FIELDS, j, 0, 2)?;
    if h.list_len(jt[0])? != 1
        || h.list_nth(jt[0], 0)? != j
        || (qi[0] & (QF_HAS_AGGS | QF_GROUP)) == 0
        || (qi[0] & (QF_WINDOW | QF_TARGET_SRFS | QF_GSETS)) != 0
        || h.expr_bool(EX_HAS_SUBLINK, jt[1], 0)?
        || h.expr_bool(EX_HAS_SUBLINK, jf[3], 0)?
    {
        return Ok(false);
    }
    let mut items = BTreeSet::new();
    if !table_rows(h, q, jf[1], &mut items)? {
        return Ok(false);
    }
    let qvars = h.expr_u64(EX_PULL_VARNOS, jt[1], 0)?;
    let jvars = h.expr_u64(EX_PULL_VARNOS, jf[3], 0)?;
    let mut conflict = h.bms_has(qvars, rti)?
        || h.bms_has(jvars, rti)?
        || (jrti != 0 && (h.bms_has(qvars, jrti)? || h.bms_has(jvars, jrti)?));
    if !conflict {
        for &it in &items {
            if h.bms_has(qvars, it)? || h.bms_has(jvars, it)? {
                conflict = true;
                break;
            }
        }
    }
    h.bms_free(qvars)?;
    h.bms_free(jvars)?;
    if conflict {
        return Ok(false);
    }
    Ok(h.ext(
        LATC_RAISING_WALK,
        q,
        jrti as u64,
        rti,
        &[],
        raising,
        &mut [],
    )?[0]
        != 0)
}

/// Safe-Rust implementation of `sift_agg_lateral_raising_ok`.
pub fn run_lateral_raising_ok<H: PgAstHost>(
    h: &mut H,
    q: u64,
    rti: i32,
    raising: &[i32],
) -> Result<bool, H::Error> {
    if raising.is_empty() {
        return Ok(true);
    }
    let qi = h.qinfo(q)?;
    let fl = h.pg(PG_FIELDS, qi[2], 0, 1)?[0];
    if h.list_len(fl)? != 1 {
        return Ok(false);
    }
    let j = h.list_nth(fl, 0)?;
    if h.tag(j)? != TAG_JOIN {
        return Ok(false);
    }
    let jf = h.pg(PG_FIELDS, j, 0, 2)?;
    let jk = jf[0] as u32;
    if (jk != JOIN_KIND_INNER && jk != JOIN_KIND_LEFT)
        || !on_every_row(h, jk, jf[3])?
        || h.tag(jf[2])? != TAG_REF
        || h.pg(PG_FIELDS, jf[2], 0, 0)?[0] as i32 != rti
    {
        return Ok(false);
    }
    let jrti = h.pg(PG_FIELDS, j, 1, 2)?[0] as i32;
    raising_inline_ok(h, q, rti, jrti, raising, j)
}

fn raising_lookup<H: PgAstHost>(h: &mut H, rte: u64) -> Result<Option<Vec<i32>>, H::Error> {
    let ri = h.pg(PG_RTE, rte, 0, 0)?;
    if (ri[0] & 0xF) != RK_SUBQUERY || ri[1] == 0 {
        return Ok(None);
    }
    let s = ri[1];
    let sqi = h.qinfo(s)?;
    if !is_raising_lookup_shape(true, true, sqi[0]) || !one_row_query(h, s)? {
        return Ok(None);
    }
    let ntl = h.list_len(sqi[3])?;
    let mut raising = Vec::new();
    for i in 0..ntl {
        let te = h.list_nth(sqi[3], i)?;
        let tf = h.pg(PG_FIELDS, te, 0, 4)?;
        if tf[2] == 0 && h.expr_bool(EX_MAY_RAISE, tf[0], 0)? {
            if tf[3] != 0 {
                return Ok(None);
            }
            raising.push(tf[1] as i32);
        }
    }
    Ok((!raising.is_empty()).then_some(raising))
}

fn inline_in<H: PgAstHost>(h: &mut H, q: u64, at: u64) -> Result<bool, H::Error> {
    let node = slot_read(h, at)?;
    if h.tag(node)? != TAG_JOIN {
        return Ok(false);
    }
    let jf = h.pg(PG_FIELDS, node, 0, 2)?;
    let jk = jf[0] as u32;
    if jk != JOIN_KIND_INNER && jk != JOIN_KIND_LEFT {
        return Ok(false);
    }
    let (lslot, rslot) = join_child_slots(h, node)?;
    if inline_in(h, q, lslot)? || (jk == JOIN_KIND_INNER && inline_in(h, q, rslot)?) {
        return Ok(true);
    }
    if h.tag(jf[2])? != TAG_REF {
        return Ok(false);
    }
    let rti = h.pg(PG_FIELDS, jf[2], 0, 0)?[0] as i32;
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(false);
    };
    let jrti = h.pg(PG_FIELDS, node, 1, 2)?[0] as i32;
    let is_fromless = fromless_row(h, ri[3])?;
    let mut raising = Vec::new();
    if !is_fromless {
        let Some(r) = raising_lookup(h, ri[3])? else {
            return Ok(false);
        };
        raising = r;
    }
    if !on_every_row(h, jk, jf[3])? {
        return Ok(false);
    }
    if is_fromless {
        let stl = h.qinfo(ri[1])?[3];
        let ntl = h.list_len(stl)?;
        for i in 0..ntl {
            let te = h.list_nth(stl, i)?;
            let tf = h.pg(PG_FIELDS, te, 0, 4)?;
            if h.expr_bool(EX_MAY_RAISE, tf[0], 0)? {
                raising.push(tf[1] as i32);
            }
        }
    }
    if h.ext(LATC_COLS_WHOLE, q, jrti as u64, rti, &[], &[], &mut [])?[0] != 0 {
        return Ok(false);
    }
    if !raising_inline_ok(h, q, rti, jrti, &raising, node)? {
        return Ok(false);
    }
    let _ = h.ext(
        LATC_APPLY_INLINE,
        q,
        at,
        rti,
        &[node, ri[3], u64::from(is_fromless)],
        &raising,
        &mut [],
    )?;
    Ok(true)
}

fn repeat_from_slots<H: PgAstHost>(
    h: &mut H,
    jt: u64,
    mut step: impl FnMut(&mut H, u64) -> Result<bool, H::Error>,
) -> Result<bool, H::Error> {
    let fl = h.pg(PG_FIELDS, jt, 0, 1)?[0];
    let n = h.list_len(fl)?;
    let mut found = false;
    for i in 0..n {
        let slot = from_elem_slot(h, fl, i)?;
        while step(h, slot)? {
            found = true;
        }
    }
    Ok(found)
}

fn find_join_member<H: PgAstHost>(
    h: &mut H,
    at: u64,
    rti: i32,
    allow_left: bool,
    mut crossed: Option<&mut BTreeSet<i32>>,
) -> Result<u64, H::Error> {
    let node = slot_read(h, at)?;
    let t = h.tag(node)?;
    if t == TAG_REF {
        return Ok(if h.pg(PG_FIELDS, node, 0, 0)?[0] as i32 == rti {
            at
        } else {
            0
        });
    }
    if t != TAG_JOIN {
        return Ok(0);
    }
    let jf = h.pg(PG_FIELDS, node, 0, 2)?;
    let jf2 = h.pg(PG_FIELDS, node, 1, 2)?;
    let jk = jf[0] as u32;
    let jk_ok = jk == JOIN_KIND_INNER || (allow_left && jk == JOIN_KIND_LEFT);
    if !jk_ok || jf2[1] == 0 {
        return Ok(0);
    }
    let (ls, rs) = join_child_slots(h, node)?;
    let lm = find_join_member(h, ls, rti, allow_left, crossed.as_deref_mut())?;
    if lm != 0 {
        return Ok(lm);
    }
    let rm = find_join_member(h, rs, rti, allow_left, crossed.as_deref_mut())?;
    if rm != 0
        && allow_left
        && jk == JOIN_KIND_LEFT
        && jf2[0] != 0
        && let Some(cr) = crossed
    {
        cr.insert(jf2[0] as i32);
    }
    Ok(rm)
}

/// Safe-Rust implementation of `sift_agg_inline_laterals`.
pub fn run_inline_laterals<H: PgAstHost>(h: &mut H, q: u64) -> Result<bool, H::Error> {
    let qi = h.qinfo(q)?;
    if (qi[0] & QF_SELECT) == 0 || (qi[0] & (QF_ROWMARKS | QF_SETOP)) != 0 {
        return Ok(false);
    }
    repeat_from_slots(h, qi[2], |h, slot| inline_in(h, q, slot))
}

fn inner_member<H: PgAstHost>(h: &mut H, at: u64, rti: i32) -> Result<u64, H::Error> {
    find_join_member(h, at, rti, false, None)
}

fn reads_table_column<H: PgAstHost>(h: &mut H, stack: &[u64], v: u64) -> Result<bool, H::Error> {
    let q = stack[0];
    let vf = h.pg(PG_FIELDS, v, 0, 5)?;
    let varno = vf[0] as i32;
    let attno = vf[1] as i32;
    let Some(ri) = h.rt_fetch(q, varno)? else {
        return Ok(false);
    };
    let k = ri[0] & 0xF;
    if k == RK_RELATION {
        return Ok(true);
    }
    if k != RK_CTE {
        return Ok(false);
    }
    let Some((body, sub_stack)) = run_rte_subquery(h, q, stack, varno, true)? else {
        return Ok(false);
    };
    let bqi = h.qinfo(body)?;
    if !is_plain_rows(bqi[0]) || attno <= 0 {
        return Ok(false);
    }
    let te = h.expr_u64(crate::cte_plan::pg::EX_GET_TLE, bqi[3], attno as u64)?;
    if te == 0 {
        return Ok(false);
    }
    let expr = h.pg(PG_FIELDS, te, 0, 4)?[0];
    if h.tag(expr)? != TAG_VAR || h.pg(PG_FIELDS, expr, 0, 5)?[2] != 0 {
        return Ok(false);
    }
    reads_table_column(h, &sub_stack, expr)
}

fn elem_null_fails_on<H: PgAstHost>(
    h: &mut H,
    quals: u64,
    elem_rti: i32,
) -> Result<bool, H::Error> {
    if quals == 0 {
        return Ok(false);
    }
    let conjs = h.expr_u64(EX_ANDS_IMPLICIT, quals, 0)?;
    let n = h.list_len(conjs)?;
    for i in 0..n {
        let c = h.list_nth(conjs, i)?;
        if !h.expr_bool(EX_NONSTRICT, c, 0)? {
            let vnos = h.expr_u64(EX_PULL_VARNOS, c, 0)?;
            let has = h.bms_has(vnos, elem_rti)?;
            h.bms_free(vnos)?;
            if has {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn expr_null_without_elem<H: PgAstHost>(
    h: &mut H,
    e: u64,
    elem_rti: i32,
    dim_rti: i32,
) -> Result<bool, H::Error> {
    if h.tag(e)? == TAG_VAR {
        let vf = h.pg(PG_FIELDS, e, 0, 5)?;
        let vn = vf[0] as i32;
        return Ok(vf[2] == 0 && (vn == elem_rti || vn == dim_rti));
    }
    if h.expr_bool(EX_NONSTRICT, e, 0)? {
        return Ok(false);
    }
    let rels = h.expr_u64(EX_PULL_VARNOS, e, 0)?;
    let ok = h.bms_has(rels, elem_rti)? || h.bms_has(rels, dim_rti)?;
    h.bms_free(rels)?;
    Ok(ok)
}

fn inline_mapping_at<H: PgAstHost>(h: &mut H, stack: &[u64], at: u64) -> Result<bool, H::Error> {
    let q = stack[0];
    let outer = slot_read(h, at)?;
    if h.tag(outer)? != TAG_JOIN {
        return Ok(false);
    }
    let ojf = h.pg(PG_FIELDS, outer, 0, 2)?;
    let ojk = ojf[0] as u32;
    let (ols, ors) = join_child_slots(h, outer)?;
    if ((ojk == JOIN_KIND_INNER || ojk == JOIN_KIND_LEFT) && inline_mapping_at(h, stack, ols)?)
        || (ojk == JOIN_KIND_INNER && inline_mapping_at(h, stack, ors)?)
    {
        return Ok(true);
    }
    if (ojk != JOIN_KIND_INNER && ojk != JOIN_KIND_LEFT)
        || !on_true(h, ojf[3])?
        || h.tag(ojf[2])? != TAG_REF
    {
        return Ok(false);
    }
    let rti = h.pg(PG_FIELDS, ojf[2], 0, 0)?[0] as i32;
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(false);
    };
    if (ri[0] & 0xF) != RK_SUBQUERY || (ri[0] & RF_LATERAL) == 0 || (ri[0] & RF_SEC_BARRIER) != 0 {
        return Ok(false);
    }
    let s = ri[1];
    let sqi = h.qinfo(s)?;
    if !mapping_subquery_shape_ok(sqi[0]) {
        return Ok(false);
    }
    let sfl = h.pg(PG_FIELDS, sqi[2], 0, 1)?[0];
    let map = h.list_nth(sfl, 0)?;
    let mjf = h.pg(PG_FIELDS, map, 0, 2)?;
    if mjf[0] as u32 != JOIN_KIND_LEFT || h.tag(mjf[1])? != TAG_REF || h.tag(mjf[2])? != TAG_REF {
        return Ok(false);
    }
    let elem_rti = h.pg(PG_FIELDS, mjf[1], 0, 0)?[0] as i32;
    let dim_rti = h.pg(PG_FIELDS, mjf[2], 0, 0)?[0] as i32;
    let (Some(eri), Some(dri)) = (h.rt_fetch(s, elem_rti)?, h.rt_fetch(s, dim_rti)?) else {
        return Ok(false);
    };
    if (eri[0] & 0xF) != RK_FUNCTION || h.list_len(eri[1])? != 1 || (dri[0] & 0xF) != RK_RELATION {
        return Ok(false);
    }
    if ojk == JOIN_KIND_LEFT && !elem_null_fails_on(h, mjf[3], elem_rti)? {
        return Ok(false);
    }
    let rtf = h.list_nth(eri[1], 0)?;
    let fe = h.pg(PG_FIELDS, rtf, 1, 9)?[0];
    if h.tag(fe)? != TAG_FUNC {
        return Ok(false);
    }
    let fargs = h.pg(PG_FIELDS, fe, 0, 9)?[0];
    if h.list_len(fargs)? != 1 {
        return Ok(false);
    }
    let arg0 = h.list_nth(fargs, 0)?;
    let lv0 = h.expr_u64(EX_VARS_LVL, arg0, 0)?;
    let lv1 = h.expr_u64(EX_VARS_LVL, arg0, 1)?;
    let ok_lv = lv0 == 0 && h.list_len(lv1)? == 1;
    let doc = if ok_lv { h.list_nth(lv1, 0)? } else { 0 };
    h.list_free(lv0)?;
    h.list_free(lv1)?;
    if !ok_lv {
        return Ok(false);
    }
    let mc = h.ext(
        LATC_MAPPING_CHECK,
        q,
        s,
        rti,
        &[dri[3], rtf, arg0],
        &[],
        &mut [],
    )?;
    if mc[0] == 0 {
        return Ok(false);
    }
    let is_each = mc[1] != 0;
    if ojk == JOIN_KIND_LEFT && !is_each {
        let ntl = h.list_len(sqi[3])?;
        for i in 0..ntl {
            let te = h.list_nth(sqi[3], i)?;
            let expr = h.pg(PG_FIELDS, te, 0, 4)?[0];
            if !expr_null_without_elem(h, expr, elem_rti, dim_rti)? {
                return Ok(false);
            }
        }
    }
    let doc_varno = h.pg(PG_FIELDS, doc, 0, 5)?[0] as i32;
    if !reads_table_column(h, stack, doc)?
        || inner_member(h, ols, doc_varno)? == 0
        || h.expr_bool(EX_VOLATILE, s, 0)?
        || h.expr_bool(EX_MAY_RAISE, sqi[3], 0)?
    {
        return Ok(false);
    }
    let jrti = h.pg(PG_FIELDS, outer, 1, 2)?[0] as i32;
    if h.ext(LATC_COLS_WHOLE, q, jrti as u64, rti, &[], &[], &mut [])?[0] != 0 {
        return Ok(false);
    }
    let _ = h.ext(
        LATC_APPLY_MAPPING,
        q,
        at,
        rti,
        &[outer, s, jrti as u64],
        &[],
        &mut [],
    )?;
    Ok(true)
}

fn walk_mappings<H: PgAstHost>(h: &mut H, stack: &mut Vec<u64>, q: u64) -> Result<bool, H::Error> {
    let mut found = false;
    stack.insert(0, q);
    let qi = h.qinfo(q)?;
    let qi2 = h.qinfo2(q)?;
    let nctes = h.list_len(qi2[1])?;
    for i in 0..nctes {
        let cte = h.list_nth(qi2[1], i)?;
        let cq = h.pg(PG_CTE, cte, 0, 0)?[1];
        if cq != 0 {
            found |= walk_mappings(h, stack, cq)?;
        }
    }
    let nrt = h.list_len(qi[1])?;
    for i in 0..nrt {
        let rte = h.list_nth(qi[1], i)?;
        let ri = h.pg(PG_RTE, rte, 0, 0)?;
        if (ri[0] & 0xF) == RK_SUBQUERY && ri[1] != 0 {
            found |= walk_mappings(h, stack, ri[1])?;
        }
    }
    let sls = h.ext(LATC_COLLECT_SUBLINKS, q, 0, 0, &[], &[], &mut [])?[0];
    let ns = h.list_len(sls)?;
    for i in 0..ns {
        found |= walk_mappings(h, stack, h.list_nth(sls, i)?)?;
    }
    h.list_free(sls)?;
    if is_joined_rows(qi[0]) && qi[2] != 0 {
        let fl = h.pg(PG_FIELDS, qi[2], 0, 1)?[0];
        if h.list_len(fl)? == 1 {
            let slot = from_elem_slot(h, fl, 0)?;
            found |= inline_mapping_at(h, stack, slot)?;
        }
    }
    stack.remove(0);
    Ok(found)
}

/// Safe-Rust implementation of `sift_agg_inline_mappings`.
pub fn run_inline_mappings<H: PgAstHost>(h: &mut H, q: u64) -> Result<bool, H::Error> {
    let qi = h.qinfo(q)?;
    if (qi[0] & QF_SELECT) == 0 || (qi[0] & QF_ROWMARKS) != 0 {
        return Ok(false);
    }
    let mut stack = Vec::new();
    walk_mappings(h, &mut stack, q)
}

fn only_dim_and_laterals<H: PgAstHost>(
    h: &mut H,
    q: u64,
    n: u64,
    dim_rti: i32,
) -> Result<bool, H::Error> {
    let t = h.tag(n)?;
    if t == TAG_REF {
        let rti = h.pg(PG_FIELDS, n, 0, 0)?[0] as i32;
        if rti == dim_rti {
            return Ok(true);
        }
        let Some(ri) = h.rt_fetch(q, rti)? else {
            return Ok(false);
        };
        return Ok((ri[0] & 0xF) == RK_FUNCTION && (ri[0] & RF_LATERAL) != 0);
    }
    if t != TAG_JOIN {
        return Ok(false);
    }
    let jf = h.pg(PG_FIELDS, n, 0, 2)?;
    Ok(
        only_dim_and_laterals(h, q, jf[1], dim_rti)?
            && only_dim_and_laterals(h, q, jf[2], dim_rti)?,
    )
}

fn dim_target_member<H: PgAstHost>(
    h: &mut H,
    at: u64,
    dim_rti: i32,
    crossed: &mut BTreeSet<i32>,
) -> Result<u64, H::Error> {
    find_join_member(h, at, dim_rti, true, Some(crossed))
}

fn place_dimension_unnest<H: PgAstHost>(h: &mut H, q: u64, at: u64) -> Result<bool, H::Error> {
    let j = slot_read(h, at)?;
    if h.tag(j)? != TAG_JOIN {
        return Ok(false);
    }
    let jf = h.pg(PG_FIELDS, j, 0, 2)?;
    let jk = jf[0] as u32;
    let (ls, rs) = join_child_slots(h, j)?;
    if (jk == JOIN_KIND_INNER || jk == JOIN_KIND_LEFT)
        && (place_dimension_unnest(h, q, ls)?
            || (jk == JOIN_KIND_INNER && place_dimension_unnest(h, q, rs)?))
    {
        return Ok(true);
    }
    let jf2 = h.pg(PG_FIELDS, j, 1, 2)?;
    if jk != JOIN_KIND_LEFT
        || jf2[1] == 0
        || !on_every_row(h, jk, jf[3])?
        || h.tag(jf[1])? != TAG_JOIN
        || h.tag(jf[2])? != TAG_REF
    {
        return Ok(false);
    }
    let urti = h.pg(PG_FIELDS, jf[2], 0, 0)?[0] as i32;
    let Some(ri) = h.rt_fetch(q, urti)? else {
        return Ok(false);
    };
    if (ri[0] & 0xF) != RK_FUNCTION || (ri[0] & RF_LATERAL) == 0 || h.list_len(ri[1])? != 1 {
        return Ok(false);
    }
    let rtf = h.list_nth(ri[1], 0)?;
    let uf = h.ext(LATC_UNNEST_FN, rtf, 0, 0, &[], &[], &mut [])?;
    if uf[0] == 0 {
        return Ok(false);
    }
    let arr = uf[1];
    if h.tag(arr)? != TAG_VAR {
        return Ok(false);
    }
    let vf = h.pg(PG_FIELDS, arr, 0, 5)?;
    let dim_rti = vf[0] as i32;
    if vf[2] != 0 {
        return Ok(false);
    }
    let Some(dri) = h.rt_fetch(q, dim_rti)? else {
        return Ok(false);
    };
    if (dri[0] & 0xF) != RK_RELATION || only_dim_and_laterals(h, q, jf[1], dim_rti)? {
        return Ok(false);
    }
    let mut crossed = BTreeSet::new();
    let member = dim_target_member(h, ls, dim_rti, &mut crossed)?;
    if member == 0 || h.expr_bool(EX_VOLATILE, q, 0)? {
        return Ok(false);
    }
    // Check array->varnullingrels subset of crossed
    let mut x = -1i32;
    if vf[3] != 0 {
        loop {
            let nxt = h.pg(PG_BMS, vf[3], x as u64, 0)?[0] as i32;
            if nxt < 0 {
                break;
            }
            if !crossed.contains(&nxt) {
                return Ok(false);
            }
            x = nxt;
        }
    }
    let cr_vec: Vec<i32> = crossed.into_iter().collect();
    let _ = h.ext(
        LATC_APPLY_PLACE_DIM,
        q,
        at,
        urti,
        &[j, member, arr],
        &cr_vec,
        &mut [],
    )?;
    Ok(true)
}

/// Safe-Rust implementation of `sift_agg_place_dimension_unnests`.
pub fn run_place_dimension_unnests<H: PgAstHost>(h: &mut H, q: u64) -> Result<bool, H::Error> {
    let qi = h.qinfo(q)?;
    if (qi[0] & QF_SELECT) == 0
        || (qi[0] & QF_ROWMARKS) != 0
        || (qi[0] & (QF_HAS_AGGS | QF_GROUP)) == 0
    {
        return Ok(false);
    }
    repeat_from_slots(h, qi[2], |h, slot| place_dimension_unnest(h, q, slot))
}

fn drop_in<H: PgAstHost>(
    h: &mut H,
    q: u64,
    jt: u64,
    around: &BTreeSet<i32>,
) -> Result<u64, H::Error> {
    let t = h.tag(jt)?;
    if t == TAG_FROM {
        let fl = h.pg(PG_FIELDS, jt, 0, 1)?[0];
        let n = h.list_len(fl)?;
        for i in 0..n {
            let slot = from_elem_slot(h, fl, i)?;
            let cur = slot_read(h, slot)?;
            let next = drop_in(h, q, cur, around)?;
            if next != cur {
                slot_write(h, slot, next)?;
            }
        }
        return Ok(jt);
    }
    if t != TAG_JOIN {
        return Ok(jt);
    }
    let jf2 = h.pg(PG_FIELDS, jt, 1, 2)?;
    let jrti = jf2[0] as i32;
    let mut inner = around.clone();
    if jrti != 0 {
        inner.insert(jrti);
    }
    let (ls, rs) = join_child_slots(h, jt)?;
    let lcur = slot_read(h, ls)?;
    let lnew = drop_in(h, q, lcur, &inner)?;
    if lnew != lcur {
        slot_write(h, ls, lnew)?;
    }
    let rcur = slot_read(h, rs)?;
    let rnew = drop_in(h, q, rcur, &inner)?;
    if rnew != rcur {
        slot_write(h, rs, rnew)?;
    }
    let jf = h.pg(PG_FIELDS, jt, 0, 2)?;
    if jf[0] as u32 != JOIN_KIND_LEFT || h.tag(jf[2])? != TAG_REF {
        return Ok(jt);
    }
    let rti = h.pg(PG_FIELDS, jf[2], 0, 0)?[0] as i32;
    let Some(ri) = h.rt_fetch(q, rti)? else {
        return Ok(jt);
    };
    if (ri[0] & 0xF) != RK_SUBQUERY
        || !one_row_query(h, ri[1])?
        || h.expr_bool(EX_VOLATILE, jf[3], 0)?
    {
        return Ok(jt);
    }
    let ar: Vec<i32> = around.iter().copied().collect();
    if h.ext(LATC_PRUNE_CHECK, q, jt, rti, &[jf[3], ri[1]], &ar, &mut [])?[0] != 0 {
        return Ok(jt);
    }
    if jrti != 0 {
        let _ = h.ext(LATC_SET_JOIN_INNER, q, 0, jrti, &[], &[], &mut [])?;
    }
    Ok(jf[1])
}

/// Safe-Rust implementation of `sift_agg_drop_unused_laterals`.
pub fn run_drop_level<H: PgAstHost>(h: &mut H, q: u64) -> Result<(), H::Error> {
    if q == 0 {
        return Ok(());
    }
    let qi = h.qinfo(q)?;
    let qi2 = h.qinfo2(q)?;
    if (qi[0] & QF_SELECT) == 0 || (qi[0] & QF_ROWMARKS) != 0 {
        return Ok(());
    }
    let nctes = h.list_len(qi2[1])?;
    for i in 0..nctes {
        let cq = h.pg(PG_CTE, h.list_nth(qi2[1], i)?, 0, 0)?[1];
        run_drop_level(h, cq)?;
    }
    if qi2[0] == 0 {
        let nrt = h.list_len(qi[1])?;
        for i in 0..nrt {
            let ri = h.pg(PG_RTE, h.list_nth(qi[1], i)?, 0, 0)?;
            if (ri[0] & 0xF) == RK_SUBQUERY && (ri[0] & RF_SEC_BARRIER) == 0 {
                run_drop_level(h, ri[1])?;
            }
        }
    }
    if (qi[0] & QF_SUBLINKS) != 0 {
        let sls = h.ext(LATC_COLLECT_SUBLINKS, q, 0, 1, &[], &[], &mut [])?[0];
        let ns = h.list_len(sls)?;
        for i in 0..ns {
            run_drop_level(h, h.list_nth(sls, i)?)?;
        }
        h.list_free(sls)?;
    }
    let empty = BTreeSet::new();
    let _ = drop_in(h, q, qi[2], &empty)?;
    Ok(())
}
