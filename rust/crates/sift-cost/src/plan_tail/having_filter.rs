//! Safe-Rust rewrite engine for `src/agg/plan/having_filter.c`:
//! pushes a HAVING-implied shared aggregate FILTER predicate into WHERE.

use super::host::*;

fn has_group_rte_var<H: PlanTailHost>(
    h: &H,
    n: u64,
    rtable: u64,
    rlen: u32,
) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    h.check_interrupts()?;
    if h.tag(n)? == PT_TAG_VAR {
        let v = h.var_info(n)?;
        if v.varlevelsup == 0 && v.varno >= 1 && v.varno <= rlen {
            let rte = h.rt_fetch(v.varno, rtable)?;
            return Ok(h.rte_info(rte)?.kind() == PT_RK_GROUP);
        }
        return Ok(false);
    }
    for k in h.walk_children(n, 0, 0)? {
        if has_group_rte_var(h, k, rtable, rlen)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn filter_expr_safe<H: PlanTailHost>(
    h: &H,
    rtable: u64,
    rlen: u32,
    filter: u64,
) -> Result<bool, H::Error> {
    if filter == 0 {
        return Ok(false);
    }
    Ok(!h.is_volatile(filter)?
        && !h.may_raise(filter)?
        && h.pg(PT_OP_EXPR, filter, 0, 0, PT_EX_RET_SET)?[0] == 0
        && !h.aggs_of_level(filter, 0)?
        && !h.has_sublink(filter)?
        && !has_group_rte_var(h, filter, rtable, rlen)?)
}

fn collect_aggs<H: PlanTailHost>(
    h: &H,
    n: u64,
    rtable: u64,
    rlen: u32,
    aggs: &mut Vec<u64>,
    bad: &mut bool,
) -> Result<(), H::Error> {
    if n == 0 || *bad {
        return Ok(());
    }
    h.check_interrupts()?;
    if h.tag(n)? == PT_TAG_AGGREF {
        let a1 = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_AGGREF)?;
        let a2 = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_AGGREF2)?;
        let lvl = a2[3] & 0xFFFF;
        let kind = (a2[3] >> 16) & 0xFF;
        if lvl != 0 || kind != 0 || !filter_expr_safe(h, rtable, rlen, a1[3])? {
            *bad = true;
            return Ok(());
        }
        aggs.push(n);
        return Ok(());
    }
    for k in h.walk_children(n, 0, 1)? {
        collect_aggs(h, k, rtable, rlen, aggs, bad)?;
        if *bad {
            return Ok(());
        }
    }
    Ok(())
}

fn agg_null_on_empty<H: PlanTailHost>(h: &H, a: u64) -> Result<bool, H::Error> {
    let a1 = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF)?;
    let a2 = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF2)?;
    let fnoid = a1[0] & 0xFFFF_FFFF;
    let lvl = a2[3] & 0xFFFF;
    let kind = (a2[3] >> 16) & 0xFF;
    if lvl != 0 || kind != 0 || fnoid >= PT_OID_FIRST_NORMAL {
        return Ok(false);
    }
    let fnk = h.pg(PT_OP_EXPR, fnoid, 0, 0, PT_EX_FUNC_NAME_KIND)?;
    Ok(fnk[1] == PT_OID_PG_CATALOG
        && matches!(fnk[0], PT_FN_SUM | PT_FN_AVG | PT_FN_MIN | PT_FN_MAX))
}

fn expr_null_on_empty<H: PlanTailHost>(h: &H, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    h.check_interrupts()?;
    match h.tag(n)? {
        PT_TAG_AGGREF => agg_null_on_empty(h, n),
        PT_TAG_RELABEL => {
            let arg = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_RELABEL)?[0];
            expr_null_on_empty(h, arg)
        }
        PT_TAG_OP => {
            let op = h.op_info(n)?;
            if h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_PROPS)?[0] == 0 {
                return Ok(false);
            }
            for arg in h.list_collect(op.args)? {
                if expr_null_on_empty(h, arg)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        PT_TAG_FUNC => {
            let f = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_FUNC)?;
            if h.pg(PT_OP_EXPR, 0, 0, f[0], PT_EX_OP_PROPS)?[3] == 0 {
                return Ok(false);
            }
            for arg in h.list_collect(f[3])? {
                if expr_null_on_empty(h, arg)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        PT_TAG_SAOP => {
            let s = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_DIST_SAOP)?;
            if s[3] == 0
                || h.pg(PT_OP_EXPR, s[0], 0, 0, PT_EX_OP_PROPS)?[0] == 0
                || h.list_len(s[2])? != 2
            {
                return Ok(false);
            }
            expr_null_on_empty(h, h.list_nth(s[2], 0)?)
        }
        PT_TAG_BOOL => {
            let b = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_BOOL)?;
            if b[0] != PT_BOOL_NOT || h.list_len(b[1])? != 1 {
                return Ok(false);
            }
            expr_null_on_empty(h, h.list_nth(b[1], 0)?)
        }
        _ => Ok(false),
    }
}

fn count_zero_value<H: PlanTailHost>(h: &H, n: u64) -> Result<Option<u64>, H::Error> {
    match h.tag(n)? {
        PT_TAG_RELABEL => {
            let arg = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_RELABEL)?[0];
            count_zero_value(h, arg)
        }
        PT_TAG_AGGREF => {
            let r = h.pg(PT_OP_EXPR, n, 0, 0, PT_EX_AGGS_COUNT_ZERO)?;
            if r[0] != 0 { Ok(Some(r[1])) } else { Ok(None) }
        }
        PT_TAG_FUNC => {
            let f = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_FUNC)?;
            let (funcid, collid, args) = (f[0], f[2], f[3]);
            if h.list_len(args)? != 1 || funcid >= PT_OID_FIRST_NORMAL {
                return Ok(None);
            }
            let strict = h.pg(PT_OP_EXPR, 0, 0, funcid, PT_EX_OP_PROPS)?[3] != 0;
            let fvol = h.pg(PT_OP_EXPR, funcid, 0, 0, PT_EX_FUNC_PROPS)?[0];
            if !strict || fvol != 1 || h.may_raise(n)? {
                return Ok(None);
            }
            let Some(inner) = count_zero_value(h, h.list_nth(args, 0)?)? else {
                return Ok(None);
            };
            let out = h.pg(
                PT_OP_EXPR,
                (funcid & 0xFFFF_FFFF) | ((collid & 0xFFFF_FFFF) << 32),
                inner,
                0,
                PT_EX_CALL1_DATUM,
            )?[0];
            Ok(Some(out))
        }
        _ => Ok(None),
    }
}

fn count_op_rejects_zero<H: PlanTailHost>(h: &H, op_node: u64) -> Result<bool, H::Error> {
    let op = h.op_info(op_node)?;
    if h.list_len(op.args)? != 2
        || op.opno >= PT_OID_FIRST_NORMAL
        || op.resulttype != PT_OID_BOOL
        || h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_PROPS)?[0] == 0
    {
        return Ok(false);
    }
    let a0 = h.list_nth(op.args, 0)?;
    let a1 = h.list_nth(op.args, 1)?;
    let (c_node, zero, lhs_count) = if h.tag(a1)? == PT_TAG_CONST {
        if let Some(z) = count_zero_value(h, a0)? {
            (a1, z, true)
        } else {
            return Ok(false);
        }
    } else if h.tag(a0)? == PT_TAG_CONST {
        if let Some(z) = count_zero_value(h, a1)? {
            (a0, z, false)
        } else {
            return Ok(false);
        }
    } else {
        return Ok(false);
    };
    let ci = h.const_info(c_node)?;
    if ci.isnull {
        return Ok(true);
    }
    let opfuncid = h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[2];
    if opfuncid == PT_OID_INVALID
        || h.pg(PT_OP_EXPR, opfuncid, 0, 0, PT_EX_FUNC_PROPS)?[0] != 1
        || h.may_raise(op_node)?
    {
        return Ok(false);
    }
    let (lhs_d, rhs_d) = if lhs_count {
        (zero, ci.value)
    } else {
        (ci.value, zero)
    };
    let res = h.pg(
        PT_OP_EXPR,
        (opfuncid & 0xFFFF_FFFF) | ((op.inputcollid & 0xFFFF_FFFF) << 32),
        lhs_d,
        rhs_d,
        PT_EX_CALL2_BOOL,
    )?[0];
    Ok(res == 0)
}

fn clause_rejects_empty<H: PlanTailHost>(h: &H, clause: u64) -> Result<bool, H::Error> {
    if clause == 0 {
        return Ok(false);
    }
    match h.tag(clause)? {
        PT_TAG_BOOLTEST => {
            let bt = h.pg(PT_OP_NODE_GET, clause, 0, 0, PT_NG_BOOLTEST)?;
            if bt[0] == PT_BT_IS_TRUE {
                return clause_rejects_empty(h, bt[1]);
            }
            if bt[0] == PT_BT_IS_FALSE {
                return expr_null_on_empty(h, bt[1]);
            }
            Ok(false)
        }
        PT_TAG_NULLTEST => {
            let nt = h.pg(PT_OP_NODE_GET, clause, 0, 0, PT_NG_NULLTEST)?;
            Ok(nt[0] == PT_NT_IS_NOT_NULL && nt[2] == 0 && expr_null_on_empty(h, nt[1])?)
        }
        tag => {
            if expr_null_on_empty(h, clause)? {
                return Ok(true);
            }
            if tag == PT_TAG_OP {
                return count_op_rejects_zero(h, clause);
            }
            Ok(false)
        }
    }
}

fn query_quiet_for_filter_push<H: PlanTailHost>(
    h: &H,
    q: u64,
    qi: &QueryInfo,
    hav: u64,
) -> Result<bool, H::Error> {
    for rte in h.list_collect(qi.rtable)? {
        if h.rte_info(rte)?.flag(PT_RF_SEC_QUALS)
            || h.pg(PT_OP_EXPR, q, rte, 0, PT_EX_RLS_PROPS)?[2] != 0
        {
            return Ok(false);
        }
    }
    if h.is_volatile(qi.target_list)? || h.is_volatile(hav)? || h.is_volatile(qi.jointree)? {
        return Ok(false);
    }
    let qr_jt = h.pg(PT_OP_EXPR, q, qi.jointree, 0, PT_EX_QUERY_RAISES)?;
    if qr_jt[0] != 0 || qr_jt[2] != 0 {
        return Ok(false);
    }
    if h.pg(PT_OP_EXPR, q, qi.target_list, 0, PT_EX_QUERY_RAISES)?[1] != 0
        || h.pg(PT_OP_EXPR, q, hav, 0, PT_EX_QUERY_RAISES)?[1] != 0
    {
        return Ok(false);
    }
    Ok(true)
}

fn push_having_filter<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    let need = PT_QF_SELECT | PT_QF_HAS_AGGS | PT_QF_HAS_HAVING | PT_QF_HAS_GROUP;
    let forbid = PT_QF_HAS_GSETS
        | PT_QF_HAS_SUBLINKS
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_ROWMARKS
        | PT_QF_HAS_SETOP;
    if (qi.flags & need) != need || (qi.flags & forbid) != 0 || qi.jointree == 0 {
        return Ok(false);
    }
    let hav = h.query_part(q, 1)?[2];
    if !query_quiet_for_filter_push(h, q, &qi, hav)? {
        return Ok(false);
    }
    let rlen = h.list_len(qi.rtable)? as u32;
    let mut aggs = Vec::new();
    let mut bad = false;
    collect_aggs(h, qi.target_list, qi.rtable, rlen, &mut aggs, &mut bad)?;
    if !bad {
        collect_aggs(h, hav, qi.rtable, rlen, &mut aggs, &mut bad)?;
    }
    if bad || aggs.is_empty() {
        return Ok(false);
    }
    let f0 = h.pg(PT_OP_NODE_GET, aggs[0], 0, 0, PT_NG_AGGREF)?[3];
    let mut shared = h.list_collect(h.ands_implicit(f0)?)?;
    for &a in &aggs[1..] {
        let af = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF)?[3];
        let cur = h.ands_implicit(af)?;
        let mut next = Vec::with_capacity(shared.len());
        for &e in &shared {
            if h.list_member(cur, e)? {
                next.push(e);
            }
        }
        shared = next;
        if shared.is_empty() {
            return Ok(false);
        }
    }
    let mut rejects = false;
    for c in h.list_collect(h.ands_implicit(hav)?)? {
        if clause_rejects_empty(h, c)? {
            rejects = true;
            break;
        }
    }
    if !rejects {
        return Ok(false);
    }
    let mut shared_list = 0u64;
    for &e in &shared {
        shared_list = h.lappend(shared_list, e)?;
    }
    for &a in &aggs {
        let af = h.pg(PT_OP_NODE_GET, a, 0, 0, PT_NG_AGGREF)?[3];
        let mut keep = 0u64;
        for e in h.list_collect(h.ands_implicit(af)?)? {
            if !h.list_member(shared_list, e)? {
                keep = h.lappend(keep, e)?;
            }
        }
        let nf = if keep == 0 { 0 } else { h.ands_explicit(keep)? };
        let _ = h.pg(PT_OP_SET, a, nf, 0, PT_SET_AGG_FILTER)?;
    }
    let cur_q = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?[1];
    let existing = h.ands_implicit(cur_q)?;
    let mut add = 0u64;
    for &e in &shared {
        if !h.list_member(existing, e)? {
            let cp = h.copy_obj(e)?;
            add = h.lappend(add, cp)?;
        }
    }
    if add != 0 {
        let merged = h.ands_explicit(h.list_concat(existing, add)?)?;
        let _ = h.pg(PT_OP_SET, q, merged, 0, PT_SET_Q_QUALS)?;
    }
    Ok(true)
}

fn walk_having_filters<H: PlanTailHost>(h: &H, n: u64, found: &mut bool) -> Result<(), H::Error> {
    if n == 0 {
        return Ok(());
    }
    h.check_interrupts()?;
    if h.tag(n)? == PT_TAG_QUERY {
        if push_having_filter(h, n)? {
            *found = true;
        }
        for k in h.walk_children(n, 2, 0)? {
            walk_having_filters(h, k, found)?;
        }
        return Ok(());
    }
    for k in h.walk_children(n, 0, 1)? {
        walk_having_filters(h, k, found)?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_having_filter_push`.
pub fn run_having_filter_push<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    let mut found = false;
    if (qi.flags & PT_QF_SELECT) != 0 && (qi.flags & PT_QF_HAS_ROWMARKS) == 0 {
        walk_having_filters(h, q, &mut found)?;
    }
    Ok(found)
}
