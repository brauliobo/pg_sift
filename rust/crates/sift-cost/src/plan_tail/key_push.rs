//! Safe-Rust semi-join / array key pushdown engine for `src/agg/plan/key_push.c`.

use super::host::*;

/// Extension ops in `key_push.c`.
pub const KP_EXT_KEY_SUBLINK: u32 = 1;
pub const KP_EXT_ARRAY_SAOP: u32 = 2;

pub(crate) const BMS_SINGLETON: u64 = 1;

fn inner_items<H: PlanTailHost>(
    h: &H,
    n: u64,
    rtis: &mut Vec<u32>,
    quals: &mut Vec<u64>,
) -> Result<(), H::Error> {
    match h.tag(n)? {
        PT_TAG_RTREF => {
            rtis.push(h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_RTREF)?[0] as u32);
        }
        PT_TAG_FROM => {
            let f = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_FROM)?;
            if f[1] != 0 {
                quals.extend(h.list_collect(h.ands_implicit(f[1])?)?);
            }
            for item in h.list_collect(f[0])? {
                inner_items(h, item, rtis, quals)?;
            }
        }
        PT_TAG_JOIN => {
            let j = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_JOIN)?;
            if j[0] == PT_JOIN_INNER {
                if j[3] != 0 {
                    quals.extend(h.list_collect(h.ands_implicit(j[3])?)?);
                }
                inner_items(h, j[1], rtis, quals)?;
                inner_items(h, j[2], rtis, quals)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn groups_only<H: PlanTailHost>(h: &H, sub: u64) -> Result<bool, H::Error> {
    let f = h.query_info(sub)?.flags;
    let need = PT_QF_SELECT | PT_QF_HAS_GROUP;
    let forbid = PT_QF_HAS_SETOP
        | PT_QF_HAS_GSETS
        | PT_QF_HAS_SUBLINKS
        | PT_QF_HAS_LIMIT
        | PT_QF_HAS_OFFSET
        | PT_QF_HAS_DISTINCT
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_ROWMARKS;
    Ok((f & need) == need && (f & forbid) == 0)
}

fn window_sub_quiet<H: PlanTailHost>(h: &H, sub: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(sub)?;
    let hav = h.query_part(sub, 1)?[2];
    if h.is_volatile(qi.target_list)? || h.is_volatile(hav)? {
        return Ok(false);
    }
    if qi.jointree != 0
        && (h.is_volatile(qi.jointree)?
            || h.pg(PT_OP_EXPR, sub, qi.jointree, 0, PT_EX_QUERY_RAISES)?[0] != 0)
    {
        return Ok(false);
    }
    if h.pg(PT_OP_EXPR, sub, 0, 0, PT_EX_QUERY_RAISES)?[2] != 0
        || h.pg(PT_OP_EXPR, sub, qi.target_list, 0, PT_EX_QUERY_RAISES)?[1] != 0
        || (hav != 0 && h.pg(PT_OP_EXPR, sub, hav, 0, PT_EX_QUERY_RAISES)?[1] != 0)
    {
        return Ok(false);
    }
    let wcs = h.query_part(sub, 3)?[1];
    for wc in h.list_collect(wcs)? {
        let wi = h.pg(PT_OP_NODE_GET, wc, 0, 0, PT_NG_WINCLAUSE)?;
        if wi[3] != 0 {
            let so = h.pg(PT_OP_NODE_GET, wc, 1, 0, PT_NG_WINCLAUSE)?;
            if h.is_volatile(so[0])? || h.is_volatile(so[1])? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn group_key_of<H: PlanTailHost>(h: &H, sub: u64, attno: i32) -> Result<u64, H::Error> {
    let qi = h.query_info(sub)?;
    if attno < 1 || (attno as usize) > h.list_len(qi.target_list)? {
        return Ok(0);
    }
    let te = h.list_nth(qi.target_list, (attno - 1) as usize)?;
    let ti = h.tle_info(te)?;
    let e = h.pg(PT_OP_EXPR, sub, ti.expr, 0, PT_EX_UNGROUP)?[0];
    if ti.resjunk || ti.ressortgroupref == 0 || h.is_volatile(e)? {
        return Ok(0);
    }
    let gc = h.query_part(sub, 1)?[0];
    for sgc in h.list_collect(gc)? {
        let sref = h.pg(PT_OP_NODE_GET, sgc, 0, 0, PT_NG_SGC)?[0] as u32;
        if sref == ti.ressortgroupref {
            if (qi.flags & PT_QF_HAS_WINFUNCS) != 0
                && (h.pg(PT_OP_EXPR, sub, sref as u64, e, PT_EX_WIN_ISOLATES_KEY)?[0] == 0
                    || !window_sub_quiet(h, sub)?)
            {
                return Ok(0);
            }
            return Ok(e);
        }
    }
    Ok(0)
}

fn join_equality<H: PlanTailHost>(
    h: &H,
    c: u64,
    d: u32,
    a: u32,
) -> Result<Option<(u64, u64)>, H::Error> {
    if h.tag(c)? != PT_TAG_OP {
        return Ok(None);
    }
    let op = h.op_info(c)?;
    if h.list_len(op.args)? != 2 {
        return Ok(None);
    }
    let (lt, l0) = h.strip_relabel(h.list_nth(op.args, 0)?, 4)?;
    let (rt, r0) = h.strip_relabel(h.list_nth(op.args, 1)?, 4)?;
    if lt != PT_TAG_VAR || rt != PT_TAG_VAR {
        return Ok(None);
    }
    let mut l = l0;
    let mut r = r0;
    let mut lv = h.var_info(l)?;
    let mut rv = h.var_info(r)?;
    if lv.varno == a {
        core::mem::swap(&mut l, &mut r);
        core::mem::swap(&mut lv, &mut rv);
    }
    if lv.varno != d
        || rv.varno != a
        || lv.varlevelsup != 0
        || rv.varlevelsup != 0
        || lv.varattno <= 0
        || rv.varattno <= 0
        || lv.vartype != rv.vartype
    {
        return Ok(None);
    }
    let eq_opr = h.pg(PT_OP_EXPR, lv.vartype, 0, 0, PT_EX_TYPECACHE)?[0];
    if eq_opr != op.opno {
        return Ok(None);
    }
    Ok(Some((l, r)))
}

fn fixed_operand<H: PlanTailHost>(h: &H, n_in: u64) -> Result<bool, H::Error> {
    let (t, n) = h.strip_relabel(n_in, 4)?;
    match t {
        PT_TAG_ARRAY => {
            let elems = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_ARGS)?[0];
            for e in h.list_collect(elems)? {
                if !fixed_operand(h, e)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        PT_TAG_CONST => Ok(true),
        PT_TAG_PARAM => Ok(h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_PARAM)?[0] == PT_PARAM_EXTERN),
        _ => Ok(false),
    }
}

fn picks_rows<H: PlanTailHost>(h: &H, mut c: u64) -> Result<bool, H::Error> {
    if h.tag(c)? == PT_TAG_BOOL {
        let b = h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_BOOL)?;
        if b[0] == PT_BOOL_NOT {
            c = h.list_nth(b[1], 0)?;
        }
    }
    let tag = h.tag(c)?;
    if tag == PT_TAG_NULLTEST {
        let nt = h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_NULLTEST)?;
        return Ok(nt[2] == 0 && h.strip_relabel(nt[1], 4)?.0 == PT_TAG_VAR);
    }
    if tag == PT_TAG_VAR {
        return Ok(h.var_info(c)?.vartype == PT_OID_BOOL);
    }
    let args = if tag == PT_TAG_OP {
        h.op_info(c)?.args
    } else if tag == PT_TAG_SAOP {
        h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_DIST_SAOP)?[2]
    } else {
        0
    };
    if h.list_len(args)? != 2 {
        return Ok(false);
    }
    let a0 = h.list_nth(args, 0)?;
    let a1 = h.list_nth(args, 1)?;
    Ok(
        (h.strip_relabel(a0, 4)?.0 == PT_TAG_VAR && fixed_operand(h, a1)?)
            || (h.strip_relabel(a1, 4)?.0 == PT_TAG_VAR && fixed_operand(h, a0)?),
    )
}

fn alone_conds<H: PlanTailHost>(h: &H, quals: &[u64], d: u32, join: u64) -> Result<u64, H::Error> {
    let mut r = 0u64;
    let mut picks = false;
    for &c in quals {
        if c == join || h.has_sublink(c)? || h.is_volatile(c)? || h.vars_of_level(c, 1)? {
            continue;
        }
        let rels = h.pg(PT_OP_EXPR, 0, c, 0, PT_EX_PULL_VARNOS)?[0];
        if h.pg(PT_OP_EXPR, rels, 0, 1, PT_EX_BMS)?[0] != BMS_SINGLETON
            || h.pg(PT_OP_EXPR, rels, d as u64, 3, PT_EX_BMS)?[0] == 0
        {
            continue;
        }
        r = h.lappend(r, c)?;
        picks |= picks_rows(h, c)?;
    }
    Ok(if picks { r } else { 0 })
}

fn key_coll_ok<H: PlanTailHost>(h: &H, key: u64, op_coll: u64) -> Result<bool, H::Error> {
    let kc = h.expr_type_info(key)?.2;
    if op_coll == kc {
        return Ok(true);
    }
    Ok(h.pg(PT_OP_EXPR, kc, 0, 0, PT_EX_COLL_DET)?[0] != 0 && op_coll != PT_OID_INVALID)
}

fn keys_of<H: PlanTailHost>(
    h: &H,
    q: u64,
    rtable: u64,
    quals: &[u64],
    a: u32,
    d: u32,
) -> Result<u64, H::Error> {
    if d == a {
        return Ok(0);
    }
    let drte = h.rt_fetch(d, rtable)?;
    let dri = h.rte_info(drte)?;
    if dri.kind() != PT_RK_RELATION
        || (dri.relkind() != PT_RELKIND_RELATION && dri.relkind() != PT_RELKIND_PARTITIONED)
        || dri.flag(PT_RF_TABLESAMPLE | PT_RF_SEC_QUALS)
        || h.pg(PT_OP_EXPR, q, drte, 0, PT_EX_RLS_PROPS)?[0] != 0
    {
        return Ok(0);
    }
    let sub = h.rte_part(h.rt_fetch(a, rtable)?, 1)?[0];
    let has_win = (h.query_info(sub)?.flags & PT_QF_HAS_WINFUNCS) != 0;
    for &c in quals {
        let Some((dv, av)) = join_equality(h, c, d, a)? else {
            continue;
        };
        let key = group_key_of(h, sub, h.var_info(av)?.varattno)?;
        if key == 0 {
            continue;
        }
        let op = h.op_info(c)?;
        if !key_coll_ok(h, key, op.inputcollid)? {
            continue;
        }
        let dconds = alone_conds(h, quals, d, c)?;
        if dconds == 0 {
            return Ok(0);
        }
        if has_win {
            if h.pg(PT_OP_EXPR, q, dconds, 0, PT_EX_QUERY_RAISES)?[0] != 0 {
                return Ok(0);
            }
            let a0 = h.strip_relabel(h.list_nth(op.args, 0)?, 4)?.1;
            let opno = if h.var_info(a0)?.varno == d {
                let cm = h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[1];
                if cm == PT_OID_INVALID {
                    return Ok(0);
                }
                cm
            } else {
                op.opno
            };
            return Ok(h.ext(
                KP_EXT_ARRAY_SAOP,
                q,
                drte,
                d as u64,
                0,
                &[dv, key, opno, op.inputcollid, dconds],
                &[],
            )?[0]);
        }
        return Ok(h.ext(
            KP_EXT_KEY_SUBLINK,
            q,
            drte,
            d as u64,
            0,
            &[dv, key, c, dconds],
            &[],
        )?[0]);
    }
    Ok(0)
}

fn sublink_keys_of<H: PlanTailHost>(h: &H, sub: u64, a: u32, sl: u64) -> Result<u64, H::Error> {
    let s = h.pg(PT_OP_NODE_GET, sl, 0, 0, PT_NG_SUBLINK)?;
    let (sl_type, testexpr, sq) = (s[0], s[1], s[2]);
    if (sl_type != PT_SL_ANY && sl_type != PT_SL_EXISTS) || h.tag(sq)? != PT_TAG_QUERY {
        return Ok(0);
    }
    let sqi = h.query_info(sq)?;
    let forbid = PT_QF_HAS_SETOP
        | PT_QF_HAS_GROUP
        | PT_QF_HAS_GSETS
        | PT_QF_HAS_HAVING
        | PT_QF_HAS_AGGS
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SUBLINKS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_LIMIT
        | PT_QF_HAS_OFFSET
        | PT_QF_HAS_DISTINCT
        | PT_QF_HAS_ROWMARKS
        | PT_QF_HAS_CTES;
    if (sqi.flags & PT_QF_SELECT) == 0 || (sqi.flags & forbid) != 0 || sqi.jointree == 0 {
        return Ok(0);
    }
    let f = h.pg(PT_OP_NODE_GET, sqi.jointree, 0, 0, PT_NG_FROM)?;
    if h.list_len(f[0])? != 1 || h.list_len(sqi.rtable)? != 1 {
        return Ok(0);
    }
    let r0 = h.list_nth(f[0], 0)?;
    if h.tag(r0)? != PT_TAG_RTREF || h.pg(PT_OP_NODE_GET, r0, 0, 0, PT_NG_RTREF)?[0] != 1 {
        return Ok(0);
    }
    let drte = h.list_nth(sqi.rtable, 0)?;
    let dri = h.rte_info(drte)?;
    if dri.kind() != PT_RK_RELATION
        || (dri.relkind() != PT_RELKIND_RELATION && dri.relkind() != PT_RELKIND_PARTITIONED)
        || dri.flag(PT_RF_TABLESAMPLE | PT_RF_SEC_QUALS)
        || h.pg(PT_OP_EXPR, sq, drte, 0, PT_EX_RLS_PROPS)?[0] != 0
    {
        return Ok(0);
    }
    let (dv, av, eq_coll, opno, dconds) = if sl_type == PT_SL_ANY {
        if h.tag(testexpr)? != PT_TAG_OP {
            return Ok(0);
        }
        let op = h.op_info(testexpr)?;
        if h.list_len(op.args)? != 2 {
            return Ok(0);
        }
        let (lt, l) = h.strip_relabel(h.list_nth(op.args, 0)?, 4)?;
        let (rt, r) = h.strip_relabel(h.list_nth(op.args, 1)?, 4)?;
        let (av, opno) = if lt == PT_TAG_VAR && rt == PT_TAG_PARAM {
            let p = h.pg(PT_OP_NODE_GET, r, 0, 0, PT_NG_PARAM)?;
            if p[0] != PT_PARAM_SUBLINK || p[1] != 1 {
                return Ok(0);
            }
            (l, op.opno)
        } else if rt == PT_TAG_VAR && lt == PT_TAG_PARAM {
            let p = h.pg(PT_OP_NODE_GET, l, 0, 0, PT_NG_PARAM)?;
            if p[0] != PT_PARAM_SUBLINK || p[1] != 1 {
                return Ok(0);
            }
            (r, h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[1])
        } else {
            return Ok(0);
        };
        let mut tle = 0u64;
        for te in h.list_collect(sqi.target_list)? {
            if h.tle_info(te)?.resjunk {
                continue;
            }
            if tle != 0 {
                return Ok(0);
            }
            tle = te;
        }
        if tle == 0 {
            return Ok(0);
        }
        let (dt, dv) = h.strip_relabel(h.tle_info(tle)?.expr, 4)?;
        if dt != PT_TAG_VAR {
            return Ok(0);
        }
        let dvi = h.var_info(dv)?;
        let avi = h.var_info(av)?;
        if dvi.varno != 1
            || dvi.varlevelsup != 0
            || dvi.varattno <= 0
            || avi.varno != a
            || avi.varlevelsup != 0
            || avi.varattno <= 0
            || dvi.vartype != avi.vartype
            || opno == PT_OID_INVALID
            || h.pg(PT_OP_EXPR, dvi.vartype, 0, 0, PT_EX_TYPECACHE)?[0] != opno
        {
            return Ok(0);
        }
        let dconds = if f[1] != 0 {
            let sq_quals = h.list_collect(h.ands_implicit(f[1])?)?;
            alone_conds(h, &sq_quals, 1, 0)?
        } else {
            0
        };
        (dv, av, op.inputcollid, opno, dconds)
    } else {
        if f[1] == 0 {
            return Ok(0);
        }
        let mut dv = 0u64;
        let mut av = 0u64;
        let mut eq = 0u64;
        let mut eq_coll = 0u64;
        let mut opno = PT_OID_INVALID;
        let mut dconds = 0u64;
        let mut picks = false;
        for c in h.list_collect(h.ands_implicit(f[1])?)? {
            if eq == 0 && h.tag(c)? == PT_TAG_OP {
                let op = h.op_info(c)?;
                if h.list_len(op.args)? == 2 {
                    let (lt, l) = h.strip_relabel(h.list_nth(op.args, 0)?, 4)?;
                    let (rt, r) = h.strip_relabel(h.list_nth(op.args, 1)?, 4)?;
                    if lt == PT_TAG_VAR && rt == PT_TAG_VAR {
                        let lv = h.var_info(l)?;
                        let rv = h.var_info(r)?;
                        if lv.varno == 1
                            && lv.varlevelsup == 0
                            && rv.varno == a
                            && rv.varlevelsup == 1
                        {
                            dv = l;
                            av = r;
                            eq = c;
                            eq_coll = op.inputcollid;
                            opno = h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[1];
                            continue;
                        }
                        if rv.varno == 1
                            && rv.varlevelsup == 0
                            && lv.varno == a
                            && lv.varlevelsup == 1
                        {
                            dv = r;
                            av = l;
                            eq = c;
                            eq_coll = op.inputcollid;
                            opno = op.opno;
                            continue;
                        }
                    }
                }
            }
            if h.has_sublink(c)? || h.is_volatile(c)? || h.vars_of_level(c, 1)? {
                return Ok(0);
            }
            dconds = h.lappend(dconds, c)?;
            picks |= picks_rows(h, c)?;
        }
        if eq == 0 || !picks {
            return Ok(0);
        }
        let dvi = h.var_info(dv)?;
        let avi = h.var_info(av)?;
        if dvi.varattno <= 0
            || avi.varattno <= 0
            || dvi.vartype != avi.vartype
            || opno == PT_OID_INVALID
            || h.pg(PT_OP_EXPR, dvi.vartype, 0, 0, PT_EX_TYPECACHE)?[0] != opno
        {
            return Ok(0);
        }
        (dv, av, eq_coll, opno, dconds)
    };
    if dconds == 0 {
        return Ok(0);
    }
    let key = group_key_of(h, sub, h.var_info(av)?.varattno)?;
    if key == 0 || !key_coll_ok(h, key, eq_coll)? {
        return Ok(0);
    }
    if h.pg(PT_OP_EXPR, sq, dconds, 0, PT_EX_QUERY_RAISES)?[0] != 0 {
        return Ok(0);
    }
    Ok(h.ext(
        KP_EXT_ARRAY_SAOP,
        sq,
        drte,
        1,
        1,
        &[dv, key, opno, eq_coll, dconds],
        &[],
    )?[0])
}

fn attach_pred<H: PlanTailHost>(h: &H, sub: u64, pred: u64) -> Result<(), H::Error> {
    let jt = h.query_info(sub)?.jointree;
    let cur = h.pg(PT_OP_NODE_GET, jt, 0, 0, PT_NG_FROM)?[1];
    let nq = if cur == 0 {
        pred
    } else {
        let pair = h.list_make2(cur, pred)?;
        h.pg(PT_OP_BUILD, PT_BOOL_AND, pair, 0, PT_BLD_BOOL)?[0]
    };
    let _ = h.pg(PT_OP_SET, sub, nq, 0, PT_SET_Q_QUALS)?;
    let _ = h.pg(PT_OP_SET, sub, PT_QF_HAS_SUBLINKS, 1, PT_SET_Q_FLAGS)?;
    Ok(())
}

/// Entrypoint for `sift_agg_key_push`.
pub fn run_key_push<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    if (qi.flags & PT_QF_SELECT) == 0 || (qi.flags & PT_QF_HAS_ROWMARKS) != 0 || qi.jointree == 0 {
        return Ok(false);
    }
    let mut rtis = Vec::new();
    let mut quals = Vec::new();
    inner_items(h, qi.jointree, &mut rtis, &mut quals)?;
    let mut changed = false;
    for &a in &rtis {
        let arte = h.rt_fetch(a, qi.rtable)?;
        let ari = h.rte_info(arte)?;
        if ari.kind() != PT_RK_SUBQUERY || ari.flag(PT_RF_LATERAL | PT_RF_SEC_BARRIER) {
            continue;
        }
        let sub = h.rte_part(arte, 1)?[0];
        if !groups_only(h, sub)? {
            continue;
        }
        for &d in &rtis {
            let pred = keys_of(h, q, qi.rtable, &quals, a, d)?;
            if pred != 0 {
                changed = true;
                attach_pred(h, sub, pred)?;
            }
        }
        let sf = h.query_info(sub)?.flags;
        if (sf & PT_QF_HAS_WINFUNCS) != 0 && (sf & PT_QF_HAS_SUBLINKS) == 0 {
            for &c in &quals {
                if h.tag(c)? != PT_TAG_SUBLINK {
                    continue;
                }
                let pred = sublink_keys_of(h, sub, a, c)?;
                if pred != 0 {
                    changed = true;
                    attach_pred(h, sub, pred)?;
                    break;
                }
            }
        }
    }
    Ok(changed)
}
