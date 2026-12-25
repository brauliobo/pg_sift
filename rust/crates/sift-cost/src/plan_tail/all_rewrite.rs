//! Safe-Rust rewrite engine for `src/agg/plan/all_rewrite.c`:
//! - `x <> ALL (SELECT y FROM ...)` -> correlated anti-join `NOT EXISTS` or uncorrelated `NOT (x = ANY (...))`
//! - `HAVING` <-> `WHERE` sublink movement (`sift_agg_having_to_where`).

use super::host::*;

/// Extension op in `all_rewrite.c`: `rel_att_notnull(rte, att)`.
pub const AR_EXT_REL_ATT_NOTNULL: u32 = 1;

const FIRST_LOW_INVALID_HEAP_ATTR: i32 = -7;

fn may_be_nulled_in_tree<H: PlanTailHost>(
    h: &H,
    jt: u64,
    rti: u32,
    under_nulling: bool,
) -> Result<bool, H::Error> {
    if jt == 0 {
        return Ok(false);
    }
    match h.tag(jt)? {
        PT_TAG_RTREF => {
            let r = h.pg(PT_OP_NODE_GET, jt, 0, 0, PT_NG_RTREF)?[0] as u32;
            Ok(under_nulling && r == rti)
        }
        PT_TAG_FROM => {
            let fl = h.pg(PT_OP_NODE_GET, jt, 0, 0, PT_NG_FROM)?[0];
            for item in h.list_collect(fl)? {
                if may_be_nulled_in_tree(h, item, rti, under_nulling)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        PT_TAG_JOIN => {
            let j = h.pg(PT_OP_NODE_GET, jt, 0, 0, PT_NG_JOIN)?;
            let (jtype, larg, rarg) = (j[0], j[1], j[2]);
            match jtype {
                PT_JOIN_FULL | PT_JOIN_RIGHT => Ok(may_be_nulled_in_tree(h, larg, rti, true)?
                    || may_be_nulled_in_tree(h, rarg, rti, true)?),
                PT_JOIN_LEFT => Ok(may_be_nulled_in_tree(h, larg, rti, under_nulling)?
                    || may_be_nulled_in_tree(h, rarg, rti, true)?),
                PT_JOIN_INNER => Ok(may_be_nulled_in_tree(h, larg, rti, under_nulling)?
                    || may_be_nulled_in_tree(h, rarg, rti, under_nulling)?),
                _ => Ok(true),
            }
        }
        _ => Ok(true),
    }
}

fn expr_proven_notnull<H: PlanTailHost>(h: &H, q: u64, e_in: u64) -> Result<bool, H::Error> {
    let (tag, e) = h.strip_relabel(e_in, 1)?;
    if e == 0 {
        return Ok(false);
    }
    if tag == PT_TAG_CONST {
        return Ok(!h.const_info(e)?.isnull);
    }
    if tag != PT_TAG_VAR {
        return Ok(false);
    }
    let v = h.var_info(e)?;
    let qi = h.query_info(q)?;
    let rlen = h.list_len(qi.rtable)? as u32;
    if v.varlevelsup != 0 || v.has_nulling || v.varno < 1 || v.varno > rlen {
        return Ok(false);
    }
    if may_be_nulled_in_tree(h, qi.jointree, v.varno, false)? {
        return Ok(false);
    }
    let rte = h.rt_fetch(v.varno, qi.rtable)?;
    if h.rte_info(rte)?.kind() == PT_RK_RELATION
        && h.ext(
            AR_EXT_REL_ATT_NOTNULL,
            rte,
            v.varattno as i64 as u64,
            0,
            0,
            &[],
            &[],
        )?[0]
            != 0
    {
        return Ok(true);
    }
    if qi.jointree == 0 {
        return Ok(false);
    }
    let quals = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?[1];
    if quals == 0 {
        return Ok(false);
    }
    let nn = h.pg(PT_OP_EXPR, quals, 0, 0, PT_EX_NONNULLABLE)?[0];
    if (v.varno as usize) >= h.list_len(nn)? {
        return Ok(false);
    }
    let bms = h.list_nth(nn, v.varno as usize)?;
    let bit = (v.varattno - FIRST_LOW_INVALID_HEAP_ATTR) as i64 as u64;
    Ok(h.pg(PT_OP_EXPR, bms, bit, 3, PT_EX_BMS)?[0] != 0)
}

fn single_output<H: PlanTailHost>(h: &H, q: u64) -> Result<u64, H::Error> {
    let tl = h.query_info(q)?.target_list;
    let mut out = 0u64;
    for te in h.list_collect(tl)? {
        if h.tle_info(te)?.resjunk {
            continue;
        }
        if out != 0 {
            return Ok(0);
        }
        out = te;
    }
    Ok(out)
}

fn plain_anti_sub<H: PlanTailHost>(h: &H, sub: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(sub)?;
    let bad_mask = PT_QF_HAS_SETOP
        | PT_QF_HAS_AGGS
        | PT_QF_HAS_GROUP
        | PT_QF_HAS_GSETS
        | PT_QF_HAS_HAVING
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_DISTINCT
        | PT_QF_HAS_LIMIT
        | PT_QF_HAS_OFFSET
        | PT_QF_HAS_CTES
        | PT_QF_HAS_ROWMARKS;
    if (qi.flags & PT_QF_SELECT) == 0 || (qi.flags & bad_mask) != 0 || qi.jointree == 0 {
        return Ok(false);
    }
    let fl = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?[0];
    if h.list_len(fl)? < 1 {
        return Ok(false);
    }
    Ok(!h.is_volatile(sub)? && !h.may_raise(sub)?)
}

fn all_eq_op<H: PlanTailHost>(h: &H, sl: u64) -> Result<Option<(u64, u64)>, H::Error> {
    let s = h.pg(PT_OP_NODE_GET, sl, 0, 0, PT_NG_SUBLINK)?;
    let (sl_type, testexpr, subselect) = (s[0], s[1], s[2]);
    if sl_type != PT_SL_ALL || h.tag(testexpr)? != PT_TAG_OP || h.tag(subselect)? != PT_TAG_QUERY {
        return Ok(None);
    }
    let op = h.op_info(testexpr)?;
    if h.list_len(op.args)? != 2 || op.opno >= PT_OID_FIRST_NORMAL {
        return Ok(None);
    }
    let a0 = h.list_nth(op.args, 0)?;
    let a1 = h.list_nth(op.args, 1)?;
    if h.tag(a1)? != PT_TAG_PARAM {
        return Ok(None);
    }
    let p = h.pg(PT_OP_NODE_GET, a1, 0, 0, PT_NG_PARAM)?;
    if p[0] != PT_PARAM_SUBLINK || p[1] != 1 {
        return Ok(None);
    }
    let eq = h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[0];
    if eq == PT_OID_INVALID || eq >= PT_OID_FIRST_NORMAL {
        return Ok(None);
    }
    let (a0_type, _, _) = h.expr_type_info(a0)?;
    let op_p = h.pg(PT_OP_EXPR, op.opno, a0_type, 0, PT_EX_OP_PROPS)?;
    let eq_p = h.pg(PT_OP_EXPR, eq, a0_type, 0, PT_EX_OP_PROPS)?;
    if op_p[0] == 0 || eq_p[0] == 0 || eq_p[1] == 0 {
        return Ok(None);
    }
    if h.is_volatile(sl)? || h.may_raise(testexpr)? {
        return Ok(None);
    }
    Ok(Some((testexpr, eq)))
}

fn rewrite_correlated_anti<H: PlanTailHost>(
    h: &H,
    outer_q: u64,
    sl: u64,
    op_node: u64,
    eq_op: u64,
) -> Result<u64, H::Error> {
    let s = h.pg(PT_OP_NODE_GET, sl, 0, 0, PT_NG_SUBLINK)?;
    let (sub, loc) = (s[2], s[3]);
    let op = h.op_info(op_node)?;
    let lhs = h.list_nth(op.args, 0)?;
    if !plain_anti_sub(h, sub)? {
        return Ok(0);
    }
    let te = single_output(h, sub)?;
    if te == 0 {
        return Ok(0);
    }
    let te_expr = h.tle_info(te)?.expr;
    if h.may_raise(te_expr)?
        || h.vars_of_level(lhs, 1)?
        || h.is_volatile(lhs)?
        || h.aggs_of_level(lhs, 0)?
        || h.pg(PT_OP_EXPR, lhs, 0, 0, PT_EX_HAS_WINFUNC)?[0] != 0
        || h.has_sublink(lhs)?
        || h.may_raise(lhs)?
        || !expr_proven_notnull(h, outer_q, lhs)?
        || !expr_proven_notnull(h, sub, te_expr)?
    {
        return Ok(0);
    }
    let nsub = h.copy_obj(sub)?;
    let lhs_sub = h.copy_obj(lhs)?;
    let _ = h.pg(PT_OP_EXPR, lhs_sub, 1, 0, PT_EX_INC_VARLEVELS)?;
    let rhs_copy = h.copy_obj(te_expr)?;
    let eq = h.pg(
        PT_OP_BUILD,
        (eq_op & 0xFFFF_FFFF) | ((op.inputcollid & 0xFFFF_FFFF) << 32),
        lhs_sub,
        rhs_copy,
        PT_BLD_OPCLAUSE,
    )?[0];
    let nsub_jt = h.query_info(nsub)?.jointree;
    let cur_q = h.pg(PT_OP_NODE_GET, nsub_jt, 0, 0, PT_NG_FROM)?[1];
    let new_q = if cur_q == 0 {
        eq
    } else {
        h.and_qual(cur_q, eq)?
    };
    let _ = h.pg(PT_OP_SET, nsub, new_q, 0, PT_SET_Q_QUALS)?;
    let one = h.pg(PT_OP_BUILD, 1, 0, 0, PT_BLD_CONST_INT4)?[0];
    let tle = h.pg(PT_OP_BUILD, one, 1, 0, PT_BLD_TLE)?[0];
    let tl = h.list_make1(tle)?;
    let _ = h.pg(PT_OP_SET, nsub, tl, 0, PT_SET_Q_TLIST)?;
    let ex = h.pg(PT_OP_BUILD, PT_SL_EXISTS, 0, nsub, PT_BLD_SUBLINK)?[0];
    let _ = h.pg(PT_OP_SET, ex, PT_SL_EXISTS, loc, PT_SET_SL_FIELDS)?;
    Ok(h.pg(PT_OP_EXPR, ex, 0, 0, PT_EX_NOT_CLAUSE)?[0])
}

fn rewrite_uncorrelated_any<H: PlanTailHost>(
    h: &H,
    sl: u64,
    op_node: u64,
    eq_op: u64,
) -> Result<u64, H::Error> {
    let sub = h.pg(PT_OP_NODE_GET, sl, 0, 0, PT_NG_SUBLINK)?[2];
    if h.vars_of_level(sub, 1)? || h.may_raise(sub)? {
        return Ok(0);
    }
    let op = h.op_info(op_node)?;
    let a0 = h.copy_obj(h.list_nth(op.args, 0)?)?;
    let a1 = h.copy_obj(h.list_nth(op.args, 1)?)?;
    let eq = h.pg(
        PT_OP_BUILD,
        (eq_op & 0xFFFF_FFFF) | ((op.inputcollid & 0xFFFF_FFFF) << 32),
        a0,
        a1,
        PT_BLD_OPCLAUSE,
    )?[0];
    let any = h.copy_obj(sl)?;
    let _ = h.pg(PT_OP_SET, any, PT_SL_ANY | (1 << 32), eq, PT_SET_SL_FIELDS)?;
    Ok(h.pg(PT_OP_EXPR, any, 0, 0, PT_EX_NOT_CLAUSE)?[0])
}

struct AllWalk {
    q: u64,
    found: bool,
    in_where_conj: bool,
}

fn walk_all_expr<H: PlanTailHost>(h: &H, n: u64, w: &mut AllWalk) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    let saved_conj = w.in_where_conj;
    match h.tag(n)? {
        PT_TAG_QUERY => {
            let saved_q = w.q;
            w.q = n;
            w.in_where_conj = false;
            let qi = h.query_info(n)?;
            let is_plain_sel =
                (qi.flags & PT_QF_SELECT) != 0 && (qi.flags & PT_QF_HAS_ROWMARKS) == 0;
            if is_plain_sel && (qi.flags & PT_QF_HAS_SUBLINKS) != 0 && qi.jointree != 0 {
                let qn = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?[1];
                if qn != 0 {
                    let mut quals = 0u64;
                    let imp = h.ands_implicit(qn)?;
                    for c in h.list_collect(imp)? {
                        w.in_where_conj = true;
                        let nc = walk_all_expr(h, c, w)?;
                        quals = h.lappend(quals, nc)?;
                    }
                    w.in_where_conj = false;
                    let exp = h.ands_explicit(quals)?;
                    let _ = h.pg(PT_OP_SET, n, exp, 0, PT_SET_Q_QUALS)?;
                }
            }
            if is_plain_sel {
                let new_tl = walk_all_expr(h, qi.target_list, w)?;
                let _ = h.pg(PT_OP_SET, n, new_tl, 0, PT_SET_Q_TLIST)?;
                let qp1 = h.query_part(n, 1)?;
                let new_hav = walk_all_expr(h, qp1[2], w)?;
                let _ = h.pg(PT_OP_SET, n, new_hav, 0, PT_SET_Q_HAVING)?;
                let ctes = h.query_part(n, 3)?[0];
                for cte in h.list_collect(ctes)? {
                    let cq = h.pg(PT_OP_NODE_GET, cte, 0, 0, PT_NG_CTE)?[1];
                    let ncq = walk_all_expr(h, cq, w)?;
                    let _ = h.pg(PT_OP_SET, cte, ncq, 0, PT_SET_CTE_QUERY)?;
                }
                for rte in h.list_collect(qi.rtable)? {
                    let ri = h.rte_info(rte)?;
                    if ri.kind() == PT_RK_SUBQUERY && !ri.flag(PT_RF_SEC_BARRIER) {
                        let sq = h.rte_part(rte, 1)?[0];
                        let nsq = walk_all_expr(h, sq, w)?;
                        let _ = h.pg(PT_OP_SET, rte, nsq, 0, PT_SET_RTE_SUBQ)?;
                    } else if ri.kind() == PT_RK_GROUP {
                        let ge = h.rte_part(rte, 2)?[2];
                        let nge = walk_all_expr(h, ge, w)?;
                        let _ = h.pg(PT_OP_SET, rte, nge, 0, PT_SET_RTE_GROUPEXPRS)?;
                    }
                }
                let setop = h.query_part(n, 1)?[3];
                if setop != 0 {
                    let nso = walk_all_expr(h, setop, w)?;
                    let _ = h.pg(PT_OP_SET, n, nso, 0, PT_SET_Q_SETOP)?;
                }
            }
            w.q = saved_q;
            w.in_where_conj = saved_conj;
            Ok(n)
        }
        PT_TAG_SUBLINK => {
            w.in_where_conj = false;
            let mut rep = 0u64;
            if let Some((op, eq_op)) = all_eq_op(h, n)? {
                let sub = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_SUBLINK)?[2];
                if h.vars_of_level(sub, 1)? {
                    if saved_conj && w.q != 0 {
                        rep = rewrite_correlated_anti(h, w.q, n, op, eq_op)?;
                    }
                } else {
                    rep = rewrite_uncorrelated_any(h, n, op, eq_op)?;
                }
            }
            if rep != 0 {
                w.found = true;
                return walk_all_expr(h, rep, w);
            }
            let s = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_SUBLINK)?;
            let nsub = walk_all_expr(h, s[2], w)?;
            let ntest = walk_all_expr(h, s[1], w)?;
            let _ = h.pg(PT_OP_SET, n, nsub, ntest, PT_SET_SL_FIELDS)?;
            w.in_where_conj = saved_conj;
            Ok(n)
        }
        _ => {
            w.in_where_conj = false;
            let kids = h.walk_children(n, 1, 1)?;
            let mut new_kids = Vec::with_capacity(kids.len());
            for k in kids {
                new_kids.push(walk_all_expr(h, k, w)?);
            }
            let out = h.mutate_children(n, &new_kids)?;
            w.in_where_conj = saved_conj;
            Ok(out)
        }
    }
}

/// Entrypoint for `sift_agg_all_sublink_rewrite`.
pub fn run_all_sublink_rewrite<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    if (qi.flags & PT_QF_SELECT) == 0 || (qi.flags & PT_QF_HAS_ROWMARKS) != 0 {
        return Ok(false);
    }
    let mut w = AllWalk {
        q,
        found: false,
        in_where_conj: false,
    };
    let _ = walk_all_expr(h, q, &mut w)?;
    Ok(w.found)
}

fn semi_subselect<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let f = h.query_info(q)?.flags;
    let bad = PT_QF_HAS_AGGS
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_GROUP
        | PT_QF_HAS_HAVING
        | PT_QF_HAS_LIMIT
        | PT_QF_HAS_OFFSET
        | PT_QF_HAS_SETOP
        | PT_QF_HAS_CTES;
    Ok((f & bad) == 0)
}

fn key_clause<H: PlanTailHost>(h: &H, q: u64, v: &VarInfo) -> Result<u64, H::Error> {
    let tl = h.query_info(q)?.target_list;
    let gc = h.query_part(q, 1)?[0];
    for sgc in h.list_collect(gc)? {
        let raw = h.pg(PT_OP_EXPR, sgc, tl, 0, PT_EX_SGC_EXPR)?[0];
        let ug = h.pg(PT_OP_EXPR, q, raw, 0, PT_EX_UNGROUP)?[0];
        let (t, e) = h.strip_relabel(ug, 3)?;
        if t == PT_TAG_VAR {
            let ev = h.var_info(e)?;
            if ev.varno == v.varno && ev.varattno == v.varattno {
                return Ok(sgc);
            }
        }
    }
    Ok(0)
}

fn group_equality<H: PlanTailHost>(
    h: &H,
    q: u64,
    op_node: u64,
    v: &VarInfo,
) -> Result<bool, H::Error> {
    let sgc = key_clause(h, q, v)?;
    if sgc == 0 {
        return Ok(false);
    }
    let op = h.op_info(op_node)?;
    let eqop = h.pg(PT_OP_NODE_GET, sgc, 0, 0, PT_NG_SGC)?[1];
    Ok(op.inputcollid == v.varcollid
        && h.pg(PT_OP_EXPR, op.opno, eqop, 0, PT_EX_EQ_COMPAT)?[0] != 0)
}

fn image_key<H: PlanTailHost>(h: &H, q: u64, v: &VarInfo) -> Result<bool, H::Error> {
    Ok(key_clause(h, q, v)? != 0
        && h.pg(PT_OP_EXPR, v.vartype, v.varcollid, 0, PT_EX_TYPE_EQ_IMAGE)?[0] != 0)
}

fn reads_beyond_keys<H: PlanTailHost>(h: &H, q: u64, n: u64, depth: u32) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    h.check_interrupts()?;
    match h.tag(n)? {
        PT_TAG_VAR => {
            let v = h.var_info(n)?;
            Ok(v.varlevelsup == depth && !image_key(h, q, &v)?)
        }
        PT_TAG_OP => {
            let args = h.op_info(n)?.args;
            for a in h.list_collect(args)? {
                let (kt, key) = h.strip_relabel(a, 3)?;
                let ok_eq = if kt == PT_TAG_VAR {
                    let kv = h.var_info(key)?;
                    kv.varlevelsup == depth && group_equality(h, q, n, &kv)?
                } else {
                    false
                };
                if !ok_eq && reads_beyond_keys(h, q, a, depth)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        PT_TAG_QUERY => {
            for k in h.walk_children(n, 2, 0)? {
                if reads_beyond_keys(h, q, k, depth + 1)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => {
            for k in h.walk_children(n, 0, 1)? {
                if reads_beyond_keys(h, q, k, depth)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

fn row_condition<H: PlanTailHost>(h: &H, q: u64, c: u64) -> Result<bool, H::Error> {
    if h.tag(c)? != PT_TAG_SUBLINK || h.aggs_of_level(c, 0)? || h.is_volatile(c)? {
        return Ok(false);
    }
    let s = h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_SUBLINK)?;
    let (sl_type, testexpr, subselect) = (s[0], s[1], s[2]);
    if sl_type == PT_SL_EXISTS {
        let ug = h.pg(PT_OP_EXPR, q, c, 0, PT_EX_UNGROUP)?[0];
        return Ok(semi_subselect(h, subselect)? && !reads_beyond_keys(h, q, ug, 0)?);
    }
    if sl_type != PT_SL_ANY || h.tag(testexpr)? != PT_TAG_OP || h.vars_of_level(subselect, 1)? {
        return Ok(false);
    }
    let a0 = h.list_nth(h.op_info(testexpr)?.args, 0)?;
    let ug = h.pg(PT_OP_EXPR, q, a0, 0, PT_EX_UNGROUP)?[0];
    let (kt, key) = h.strip_relabel(ug, 3)?;
    if kt != PT_TAG_VAR {
        return Ok(false);
    }
    let kv = h.var_info(key)?;
    group_equality(h, q, testexpr, &kv)
}

fn move_conjuncts<H: PlanTailHost>(
    h: &H,
    q: u64,
    src_qual: u64,
    dst_qual: u64,
    src_set: i32,
    dst_set: i32,
    mut pick: impl FnMut(u64) -> Result<Option<u64>, H::Error>,
) -> Result<bool, H::Error> {
    let mut keep = 0u64;
    let mut moved = 0u64;
    for c in h.list_collect(h.ands_implicit(src_qual)?)? {
        if let Some(m) = pick(c)? {
            moved = h.lappend(moved, m)?;
        } else {
            keep = h.lappend(keep, c)?;
        }
    }
    if moved == 0 {
        return Ok(false);
    }
    let new_src = if keep == 0 { 0 } else { h.ands_explicit(keep)? };
    let _ = h.pg(PT_OP_SET, q, new_src, 0, src_set)?;
    let cur_dst = h.ands_implicit(dst_qual)?;
    let merged = h.ands_explicit(h.list_concat(cur_dst, moved)?)?;
    let _ = h.pg(PT_OP_SET, q, merged, 0, dst_set)?;
    Ok(true)
}

fn having_to_where<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    let need = PT_QF_SELECT | PT_QF_HAS_HAVING | PT_QF_HAS_SUBLINKS | PT_QF_HAS_GROUP;
    if (qi.flags & need) != need || (qi.flags & PT_QF_HAS_GSETS) != 0 {
        return Ok(false);
    }
    let hav = h.query_part(q, 1)?[2];
    let cur_q = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?[1];
    move_conjuncts(h, q, hav, cur_q, PT_SET_Q_HAVING, PT_SET_Q_QUALS, |c| {
        if row_condition(h, q, c)? {
            Ok(Some(h.pg(PT_OP_EXPR, q, c, 0, PT_EX_UNGROUP)?[0]))
        } else {
            Ok(None)
        }
    })
}

fn group_condition<H: PlanTailHost>(h: &H, q: u64, c: u64) -> Result<bool, H::Error> {
    let isn = h.pg(PT_OP_EXPR, c, 0, 0, PT_EX_IS_NOT)?;
    let test = if isn[0] != 0 { isn[1] } else { c };
    Ok(h.tag(test)? != PT_TAG_SUBLINK
        && h.has_sublink(c)?
        && h.vars_of_level(c, 0)?
        && !h.is_volatile(c)?
        && !reads_beyond_keys(h, q, c, 0)?)
}

fn where_to_having<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    let need = PT_QF_SELECT | PT_QF_HAS_SUBLINKS | PT_QF_HAS_GROUP;
    if (qi.flags & need) != need || (qi.flags & PT_QF_HAS_GSETS) != 0 || qi.jointree == 0 {
        return Ok(false);
    }
    let quals = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?[1];
    if quals == 0 {
        return Ok(false);
    }
    let hav = h.query_part(q, 1)?[2];
    if h.may_raise(h.list_make2(qi.target_list, hav)?)? {
        return Ok(false);
    }
    move_conjuncts(h, q, quals, hav, PT_SET_Q_QUALS, PT_SET_Q_HAVING, |c| {
        Ok(group_condition(h, q, c)?.then_some(c))
    })
}

fn having_walker<H: PlanTailHost>(h: &H, n: u64, found: &mut bool) -> Result<(), H::Error> {
    if n == 0 {
        return Ok(());
    }
    h.check_interrupts()?;
    if h.tag(n)? != PT_TAG_QUERY {
        for k in h.walk_children(n, 0, 1)? {
            having_walker(h, k, found)?;
        }
        return Ok(());
    }
    *found |= having_to_where(h, n)?;
    *found |= where_to_having(h, n)?;
    for k in h.walk_children(n, 2, 0)? {
        having_walker(h, k, found)?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_having_to_where`.
pub fn run_having_to_where<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    let mut found = false;
    if (qi.flags & PT_QF_SELECT) != 0 && (qi.flags & PT_QF_HAS_ROWMARKS) == 0 {
        having_walker(h, q, &mut found)?;
    }
    Ok(found)
}
