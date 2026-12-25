//! Safe-Rust mark-join and correlated COUNT unnesting engine for `src/agg/plan/mark_join.c`.

use super::host::*;

/// Extension op in `mark_join.c`: `unnest_sublink_left_join`.
pub const MJ_EXT_UNNEST_LJ: u32 = 1;

fn is_count_agg<H: PlanTailHost>(h: &H, a: u64) -> Result<bool, H::Error> {
    let a1 = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF)?;
    let a2 = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF2)?;
    let fnoid = a1[0] & 0xFFFF_FFFF;
    let lvl = a2[3] & 0xFFFF;
    let kind = (a2[3] >> 16) & 0xFF;
    let fnk = h.pg(PT_OP_EXPR, fnoid, 0, 0, PT_EX_FUNC_NAME_KIND)?;
    Ok(fnk[0] == PT_FN_COUNT
        && fnk[1] == PT_OID_PG_CATALOG
        && lvl == 0
        && kind == 0
        && !h.vars_of_level(a, 1)?)
}

fn can_group_eq<H: PlanTailHost>(
    h: &H,
    typid: u64,
    opno: u64,
    opcoll: u64,
    inner_coll: u64,
) -> Result<bool, H::Error> {
    let tc = h.pg(PT_OP_EXPR, typid, 0, 0, PT_EX_TYPECACHE)?;
    if tc[0] == PT_OID_INVALID || tc[1] == PT_OID_INVALID {
        return Ok(false);
    }
    if opcoll != PT_OID_INVALID && opcoll != inner_coll {
        return Ok(false);
    }
    Ok(h.pg(PT_OP_EXPR, opno, tc[0], 0, PT_EX_EQ_COMPAT)?[0] != 0)
}

fn ties_groupable<H: PlanTailHost>(h: &H, eqs: u64) -> Result<bool, H::Error> {
    for eq in h.list_collect(eqs)? {
        let ke = h.pg(PT_OP_EXPR, eq, 0, 0, PT_EX_KEY_EQUALITY)?;
        let op = h.op_info(eq)?;
        let a0 = h.list_nth(op.args, 0)?;
        let a1 = h.list_nth(op.args, 1)?;
        let inner_left = h.strip_relabel(a0, 4)?.1 == ke[1];
        let inner = if inner_left { a0 } else { a1 };
        let (it, _, ic) = h.expr_type_info(inner)?;
        if !can_group_eq(h, it, op.opno, op.inputcollid, ic)? {
            return Ok(false);
        }
    }
    Ok(true)
}

struct MarkCtx {
    q: u64,
    apply: bool,
    changed: bool,
    in_where: bool,
    top_conj: bool,
    pos_bool: bool,
    negated: bool,
    done: Vec<(u64, u64)>,
}

struct MarkInMatch {
    eqs: u64,
    rest: u64,
    in_expr: u64,
    out_expr: u64,
    opno: u64,
    coll: u64,
}

fn can_mark_in<H: PlanTailHost>(
    h: &H,
    mc: &MarkCtx,
    sl: u64,
) -> Result<Option<MarkInMatch>, H::Error> {
    let s = h.pg(PT_OP_NODE_GET, sl, 0, 0, PT_NG_SUBLINK)?;
    let (sl_type, op_node, sub) = (s[0], s[1], s[2]);
    if sl_type != PT_SL_ANY || mc.top_conj || !mc.in_where || !mc.pos_bool || mc.negated {
        return Ok(None);
    }
    if h.tag(op_node)? != PT_TAG_OP {
        return Ok(None);
    }
    let op = h.op_info(op_node)?;
    if h.list_len(op.args)? != 2 || h.tag(h.list_nth(op.args, 1)?)? != PT_TAG_PARAM {
        return Ok(None);
    }
    if h.pg(PT_OP_EXPR, sub, 0, 0, PT_EX_ONE_TABLE_TIES)?[0] == 0 {
        return Ok(None);
    }
    let sqi = h.query_info(sub)?;
    if (sqi.flags & (PT_QF_HAS_GROUP | PT_QF_HAS_AGGS)) != 0 || h.list_len(sqi.target_list)? != 1 {
        return Ok(None);
    }
    let te = h.tle_info(h.list_nth(sqi.target_list, 0)?)?;
    if te.resjunk
        || h.vars_of_level(te.expr, 1)?
        || h.is_volatile(te.expr)?
        || h.may_raise(te.expr)?
    {
        return Ok(None);
    }
    let lhs = h.list_nth(op.args, 0)?;
    let rhs = te.expr;
    if h.is_volatile(lhs)?
        || h.has_sublink(lhs)?
        || !h.vars_of_level(lhs, 0)?
        || h.may_raise(lhs)?
    {
        return Ok(None);
    }
    let (lt, _, _) = h.expr_type_info(lhs)?;
    let (rt, _, rc) = h.expr_type_info(rhs)?;
    let props = h.pg(PT_OP_EXPR, op.opno, lt, 0, PT_EX_OP_PROPS)?;
    if props[1] == 0 || props[0] == 0 || !can_group_eq(h, rt, op.opno, op.inputcollid, rc)? {
        return Ok(None);
    }
    let jq = h.pg(PT_OP_NODE_GET, sqi.jointree, 0, 0, PT_NG_FROM)?[1];
    let (eqs, rest) = if h.vars_of_level(jq, 1)? {
        let sp = h.pg(PT_OP_EXPR, sub, 1, 0, PT_EX_ONE_TABLE_TIES)?;
        if sp[0] == 0 || !ties_groupable(h, sp[1])? {
            return Ok(None);
        }
        (sp[1], sp[2])
    } else {
        (0, if jq != 0 { h.ands_implicit(jq)? } else { 0 })
    };
    Ok(Some(MarkInMatch {
        eqs,
        rest,
        in_expr: rhs,
        out_expr: lhs,
        opno: op.opno,
        coll: op.inputcollid,
    }))
}

fn apply_unnest<H: PlanTailHost>(
    h: &H,
    mc: &mut MarkCtx,
    n: u64,
    is_count: u64,
    params: [u64; 6],
) -> Result<u64, H::Error> {
    if !mc.apply {
        mc.changed = true;
        return Ok(n);
    }
    let orig = h.copy_obj(n)?;
    let r = h.ext(MJ_EXT_UNNEST_LJ, mc.q, n, is_count, 0, &params, &[])?;
    if r[1] != 0 {
        mc.changed = true;
    }
    mc.done.push((orig, r[0]));
    Ok(r[0])
}

fn mark_mutator<H: PlanTailHost>(h: &H, n: u64, mc: &mut MarkCtx) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    match h.tag(n)? {
        PT_TAG_QUERY => Ok(n),
        PT_TAG_LIST => mutate_kids(h, n, 0, |k| mark_mutator(h, k, mc)),
        PT_TAG_BOOL => {
            let b = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_BOOL)?;
            let (st, sp, sn) = (mc.top_conj, mc.pos_bool, mc.negated);
            if b[0] == PT_BOOL_NOT {
                mc.negated = !sn;
                mc.pos_bool = false;
            } else if b[0] == PT_BOOL_OR {
                mc.top_conj = false;
            }
            let r = mutate_kids(h, n, 0, |k| mark_mutator(h, k, mc))?;
            mc.top_conj = st;
            mc.pos_bool = sp;
            mc.negated = sn;
            Ok(r)
        }
        PT_TAG_SUBLINK => {
            let s = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_SUBLINK)?;
            let (sl_type, sub) = (s[0], s[2]);
            if sl_type != PT_SL_ANY || (mc.in_where && !mc.top_conj && mc.pos_bool && !mc.negated) {
                for &(orig, repl) in &mc.done {
                    if h.equal(n, orig)? {
                        return h.copy_obj(repl);
                    }
                }
            }
            if sl_type == PT_SL_EXISTS && mc.in_where && !mc.top_conj {
                let sqi = h.query_info(sub)?;
                if h.pg(PT_OP_EXPR, sub, 0, 0, PT_EX_ONE_TABLE_TIES)?[0] != 0
                    && (sqi.flags & (PT_QF_HAS_GROUP | PT_QF_HAS_AGGS)) == 0
                {
                    let sp = h.pg(PT_OP_EXPR, sub, 1, 0, PT_EX_ONE_TABLE_TIES)?;
                    if sp[0] != 0 && ties_groupable(h, sp[1])? {
                        return apply_unnest(h, mc, n, 0, [sp[1], sp[2], 0, 0, 0, 0]);
                    }
                }
            }
            if let Some(m) = can_mark_in(h, mc, n)? {
                return apply_unnest(
                    h,
                    mc,
                    n,
                    0,
                    [m.eqs, m.rest, m.in_expr, m.out_expr, m.opno, m.coll],
                );
            }
            if sl_type == PT_SL_EXPR && h.pg(PT_OP_EXPR, sub, 0, 0, PT_EX_ONE_TABLE_TIES)?[0] != 0 {
                let sqi = h.query_info(sub)?;
                if (sqi.flags & PT_QF_HAS_GROUP) == 0
                    && (sqi.flags & PT_QF_HAS_AGGS) != 0
                    && h.list_len(sqi.target_list)? == 1
                {
                    let expr = h.tle_info(h.list_nth(sqi.target_list, 0)?)?.expr;
                    if h.tag(expr)? == PT_TAG_AGGREF
                        && is_count_agg(h, expr)?
                        && !h.may_raise(sqi.target_list)?
                    {
                        let sp = h.pg(PT_OP_EXPR, sub, 1, 0, PT_EX_ONE_TABLE_TIES)?;
                        if sp[0] != 0 && ties_groupable(h, sp[1])? {
                            return apply_unnest(h, mc, n, 1, [sp[1], sp[2], 0, 0, 0, 0]);
                        }
                    }
                }
            }
            Ok(n)
        }
        _ => {
            let (st, sp) = (mc.top_conj, mc.pos_bool);
            mc.top_conj = false;
            mc.pos_bool = false;
            let r = mutate_kids(h, n, 0, |k| mark_mutator(h, k, mc))?;
            mc.top_conj = st;
            mc.pos_bool = sp;
            Ok(r)
        }
    }
}

fn unnest_level<H: PlanTailHost>(h: &H, q: u64, apply: bool) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    let need = PT_QF_SELECT | PT_QF_HAS_SUBLINKS;
    let forbid = PT_QF_HAS_GSETS
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_SETOP
        | PT_QF_HAS_ROWMARKS;
    if (qi.flags & need) != need || (qi.flags & forbid) != 0 || qi.jointree == 0 {
        return Ok(false);
    }
    let f = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?;
    if f[0] == 0 {
        return Ok(false);
    }
    let flat = (qi.flags & (PT_QF_HAS_AGGS | PT_QF_HAS_GROUP)) == 0;
    let mut mc = MarkCtx {
        q,
        apply,
        changed: false,
        in_where: true,
        top_conj: true,
        pos_bool: true,
        negated: false,
        done: Vec::new(),
    };
    let nq = mark_mutator(h, f[1], &mut mc)?;
    let _ = h.pg(PT_OP_SET, q, nq, 0, PT_SET_Q_QUALS)?;
    mc.in_where = false;
    mc.top_conj = false;
    mc.pos_bool = false;
    if flat {
        let ntl = mark_mutator(h, qi.target_list, &mut mc)?;
        let _ = h.pg(PT_OP_SET, q, ntl, 0, PT_SET_Q_TLIST)?;
    }
    Ok(mc.changed)
}

fn mark_query_walker<H: PlanTailHost>(
    h: &H,
    n: u64,
    apply: bool,
    found: &mut bool,
) -> Result<(), H::Error> {
    if n == 0 {
        return Ok(());
    }
    if h.tag(n)? != PT_TAG_QUERY {
        for k in h.walk_children(n, 0, 1)? {
            mark_query_walker(h, k, apply, found)?;
        }
        return Ok(());
    }
    *found |= unnest_level(h, n, apply)?;
    for k in h.walk_children(n, 2, 0)? {
        mark_query_walker(h, k, apply, found)?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_mark_join_unnest`.
pub fn run_mark_join_unnest<H: PlanTailHost>(h: &H, q: u64, apply: bool) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    if (qi.flags & PT_QF_SELECT) == 0
        || (qi.flags & PT_QF_HAS_ROWMARKS) != 0
        || h.pg(PT_OP_EXPR, q, 0, 0, PT_EX_RLS_PROPS)?[1] != 0
    {
        return Ok(false);
    }
    let mut found = false;
    mark_query_walker(h, q, apply, &mut found)?;
    Ok(found)
}
