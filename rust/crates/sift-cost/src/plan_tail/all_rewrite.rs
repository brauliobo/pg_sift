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
            let r = h.read_rtref(jt)?[0] as u32;
            Ok(under_nulling && r == rti)
        }
        PT_TAG_FROM => {
            let fl = h.read_from(jt)?[0];
            for item in h.list_collect(fl)? {
                if may_be_nulled_in_tree(h, item, rti, under_nulling)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        PT_TAG_JOIN => {
            let j = h.read_join(jt)?;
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
    let quals = h.read_from(qi.jointree)?[1];
    if quals == 0 {
        return Ok(false);
    }
    let nn = h.expr_nonnullable(quals)?;
    if (v.varno as usize) >= h.list_len(nn)? {
        return Ok(false);
    }
    let bms = h.list_nth(nn, v.varno as usize)?;
    let bit = (v.varattno - FIRST_LOW_INVALID_HEAP_ATTR) as i64 as u64;
    Ok(h.bitmap_contains(bms, bit as i32)?)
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
    let fl = h.read_from(qi.jointree)?[0];
    if h.list_len(fl)? < 1 {
        return Ok(false);
    }
    Ok(!h.is_volatile(sub)? && !h.may_raise(sub)?)
}

fn all_eq_op<H: PlanTailHost>(h: &H, sl: u64) -> Result<Option<(u64, u64)>, H::Error> {
    let s = h.read_sublink(sl)?;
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
    let p = h.read_param(a1)?;
    if p[0] != PT_PARAM_SUBLINK || p[1] != 1 {
        return Ok(None);
    }
    let eq = h.expr_op_meta(op.opno)?[0];
    if eq == PT_OID_INVALID || eq >= PT_OID_FIRST_NORMAL {
        return Ok(None);
    }
    let (a0_type, _, _) = h.expr_type_info(a0)?;
    let op_p = h.expr_op_props(op.opno, a0_type, 0)?;
    let eq_p = h.expr_op_props(eq, a0_type, 0)?;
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
    let s = h.read_sublink(sl)?;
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
        || h.expr_has_winfunc(lhs)? != 0
        || h.has_sublink(lhs)?
        || h.may_raise(lhs)?
        || !expr_proven_notnull(h, outer_q, lhs)?
        || !expr_proven_notnull(h, sub, te_expr)?
    {
        return Ok(0);
    }
    let nsub = h.copy_obj(sub)?;
    let lhs_sub = h.copy_obj(lhs)?;
    let _ = h.expr_inc_varlevels(lhs_sub, 1, 0)?;
    let rhs_copy = h.copy_obj(te_expr)?;
    let eq = h.build_opclause(
        (eq_op & 0xFFFF_FFFF) | ((op.inputcollid & 0xFFFF_FFFF) << 32),
        lhs_sub,
        rhs_copy,
    )?;
    let nsub_jt = h.query_info(nsub)?.jointree;
    let cur_q = h.read_from(nsub_jt)?[1];
    let new_q = if cur_q == 0 {
        eq
    } else {
        h.and_qual(cur_q, eq)?
    };
    h.set_q_quals(nsub, new_q)?;
    let one = h.build_const_int4(1)?;
    let tle = h.build_tle(one, 1, 0)?;
    let tl = h.list_make1(tle)?;
    h.set_q_tlist(nsub, tl)?;
    let ex = h.build_sublink(PT_SL_EXISTS, 0, nsub)?;
    h.set_sl_fields(ex, PT_SL_EXISTS, loc)?;
    Ok(h.expr_not_clause(ex)?)
}

fn rewrite_uncorrelated_any<H: PlanTailHost>(
    h: &H,
    sl: u64,
    op_node: u64,
    eq_op: u64,
) -> Result<u64, H::Error> {
    let sub = h.read_sublink(sl)?[2];
    if h.vars_of_level(sub, 1)? || h.may_raise(sub)? {
        return Ok(0);
    }
    let op = h.op_info(op_node)?;
    let a0 = h.copy_obj(h.list_nth(op.args, 0)?)?;
    let a1 = h.copy_obj(h.list_nth(op.args, 1)?)?;
    let eq = h.build_opclause(
        (eq_op & 0xFFFF_FFFF) | ((op.inputcollid & 0xFFFF_FFFF) << 32),
        a0,
        a1,
    )?;
    let any = h.copy_obj(sl)?;
    h.set_sl_fields(any, PT_SL_ANY | (1 << 32), eq)?;
    Ok(h.expr_not_clause(any)?)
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
                let qn = h.read_from(qi.jointree)?[1];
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
                    h.set_q_quals(n, exp)?;
                }
            }
            if is_plain_sel {
                let new_tl = walk_all_expr(h, qi.target_list, w)?;
                h.set_q_tlist(n, new_tl)?;
                let qp1 = h.query_part(n, 1)?;
                let new_hav = walk_all_expr(h, qp1[2], w)?;
                h.set_q_having(n, new_hav)?;
                let ctes = h.query_part(n, 3)?[0];
                for cte in h.list_collect(ctes)? {
                    let cq = h.read_cte(cte)?[1];
                    let ncq = walk_all_expr(h, cq, w)?;
                    h.set_cte_query(cte, ncq)?;
                }
                for rte in h.list_collect(qi.rtable)? {
                    let ri = h.rte_info(rte)?;
                    if ri.kind() == PT_RK_SUBQUERY && !ri.flag(PT_RF_SEC_BARRIER) {
                        let sq = h.rte_part(rte, 1)?[0];
                        let nsq = walk_all_expr(h, sq, w)?;
                        h.set_rte_subq(rte, nsq)?;
                    } else if ri.kind() == PT_RK_GROUP {
                        let ge = h.rte_part(rte, 2)?[2];
                        let nge = walk_all_expr(h, ge, w)?;
                        h.set_rte_groupexprs(rte, nge)?;
                    }
                }
                let setop = h.query_part(n, 1)?[3];
                if setop != 0 {
                    let nso = walk_all_expr(h, setop, w)?;
                    h.set_q_setop(n, nso)?;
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
                let sub = h.read_sublink(n)?[2];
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
            let s = h.read_sublink(n)?;
            let nsub = walk_all_expr(h, s[2], w)?;
            let ntest = walk_all_expr(h, s[1], w)?;
            h.set_sl_fields(n, nsub, ntest)?;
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
        let raw = h.expr_sgc_expr(sgc, tl)?;
        let ug = h.expr_ungroup(q, raw)?;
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
    let eqop = h.read_sgc(sgc)?[1];
    Ok(op.inputcollid == v.varcollid && h.expr_eq_compat(op.opno, eqop)? != 0)
}

fn image_key<H: PlanTailHost>(h: &H, q: u64, v: &VarInfo) -> Result<bool, H::Error> {
    Ok(key_clause(h, q, v)? != 0 && h.expr_type_eq_image(v.vartype, v.varcollid)?[0] != 0)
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
    let s = h.read_sublink(c)?;
    let (sl_type, testexpr, subselect) = (s[0], s[1], s[2]);
    if sl_type == PT_SL_EXISTS {
        let ug = h.expr_ungroup(q, c)?;
        return Ok(semi_subselect(h, subselect)? && !reads_beyond_keys(h, q, ug, 0)?);
    }
    if sl_type != PT_SL_ANY || h.tag(testexpr)? != PT_TAG_OP || h.vars_of_level(subselect, 1)? {
        return Ok(false);
    }
    let a0 = h.list_nth(h.op_info(testexpr)?.args, 0)?;
    let ug = h.expr_ungroup(q, a0)?;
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
    src_set: fn(&H, u64, u64) -> Result<(), H::Error>,
    dst_set: fn(&H, u64, u64) -> Result<(), H::Error>,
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
    src_set(h, q, new_src)?;
    let cur_dst = h.ands_implicit(dst_qual)?;
    let merged = h.ands_explicit(h.list_concat(cur_dst, moved)?)?;
    dst_set(h, q, merged)?;
    Ok(true)
}

fn having_to_where<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    let need = PT_QF_SELECT | PT_QF_HAS_HAVING | PT_QF_HAS_SUBLINKS | PT_QF_HAS_GROUP;
    if (qi.flags & need) != need || (qi.flags & PT_QF_HAS_GSETS) != 0 {
        return Ok(false);
    }
    let hav = h.query_part(q, 1)?[2];
    let cur_q = h.read_from(qi.jointree)?[1];
    move_conjuncts(h, q, hav, cur_q, H::set_q_having, H::set_q_quals, |c| {
        if row_condition(h, q, c)? {
            Ok(Some(h.expr_ungroup(q, c)?))
        } else {
            Ok(None)
        }
    })
}

fn group_condition<H: PlanTailHost>(h: &H, q: u64, c: u64) -> Result<bool, H::Error> {
    let isn = h.expr_is_not(c)?;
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
    let quals = h.read_from(qi.jointree)?[1];
    if quals == 0 {
        return Ok(false);
    }
    let hav = h.query_part(q, 1)?[2];
    if h.may_raise(h.list_make2(qi.target_list, hav)?)? {
        return Ok(false);
    }
    move_conjuncts(h, q, quals, hav, H::set_q_quals, H::set_q_having, |c| {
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
