//! Safe-Rust CTE lineage stripping engine for `src/agg/plan/lineage.c`.

use super::host::*;

const OID_UUID: u64 = 2950;
const QTW_EXAMINE_RTES_BEFORE: u64 = 1;

#[inline]
fn exact_key_type(typid: u64) -> bool {
    matches!(typid, PT_OID_INT2 | PT_OID_INT4 | PT_OID_INT8 | OID_UUID)
}

fn outer_var_walker<H: PlanTailHost>(h: &H, n: u64, depth: u32) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    h.check_interrupts()?;
    match h.tag(n)? {
        PT_TAG_VAR => Ok(h.var_info(n)?.varlevelsup > depth),
        PT_TAG_QUERY => {
            for k in h.walk_children(n, 2, 0)? {
                if outer_var_walker(h, k, depth + 1)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => {
            for k in h.walk_children(n, 0, 1)? {
                if outer_var_walker(h, k, depth)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

fn cte_ref_walker<H: PlanTailHost>(h: &H, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    h.check_interrupts()?;
    match h.tag(n)? {
        PT_TAG_RTE => Ok(h.rte_info(n)?.kind() == PT_RK_CTE),
        PT_TAG_QUERY => {
            for k in h.walk_children(n, 2, QTW_EXAMINE_RTES_BEFORE)? {
                if cte_ref_walker(h, k)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => {
            for k in h.walk_children(n, 0, 1)? {
                if cte_ref_walker(h, k)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

fn plain_filter<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    let qi = h.query_info(q)?;
    let forbid = PT_QF_HAS_SETOP
        | PT_QF_HAS_CTES
        | PT_QF_HAS_AGGS
        | PT_QF_HAS_WINFUNCS
        | PT_QF_HAS_SRFS
        | PT_QF_HAS_DISTINCT_ON
        | PT_QF_HAS_GROUP
        | PT_QF_HAS_GSETS
        | PT_QF_HAS_LIMIT
        | PT_QF_HAS_OFFSET
        | PT_QF_HAS_ROWMARKS;
    Ok((qi.flags & PT_QF_SELECT) != 0 && (qi.flags & forbid) == 0 && qi.jointree != 0)
}

struct KeyWalk {
    key: u64,
    key_varno: u32,
    key_attno: i32,
    ok: bool,
}

fn key_mutator<H: PlanTailHost>(h: &H, n: u64, w: &mut KeyWalk) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    match h.tag(n)? {
        PT_TAG_VAR => {
            let v = h.var_info(n)?;
            let ph = h.copy_obj(n)?;
            if v.varlevelsup != 0
                || (w.key != 0 && (v.varno != w.key_varno || v.varattno != w.key_attno))
            {
                w.ok = false;
            } else if w.key == 0 {
                w.key = n;
                w.key_varno = v.varno;
                w.key_attno = v.varattno;
            }
            let _ = h.pg(PT_OP_SET, ph, 1, 1, PT_SET_VAR_NO_ATT)?;
            Ok(ph)
        }
        PT_TAG_QUERY => {
            let mut has_outer = false;
            for k in h.walk_children(n, 2, 0)? {
                if outer_var_walker(h, k, 0)? {
                    has_outer = true;
                    break;
                }
            }
            if has_outer || cte_ref_walker(h, n)? {
                w.ok = false;
            }
            Ok(n)
        }
        _ => {
            let kids = h.walk_children(n, 1, 0)?;
            let mut out = Vec::with_capacity(kids.len());
            for k in kids {
                out.push(key_mutator(h, k, w)?);
            }
            h.mutate_children(n, &out)
        }
    }
}

fn key_condition<H: PlanTailHost>(
    h: &H,
    cond: u64,
    init_key: u64,
) -> Result<Option<(u64, u64)>, H::Error> {
    if h.is_volatile(cond)? {
        return Ok(None);
    }
    let (kv, ka) = if init_key != 0 {
        let vi = h.var_info(init_key)?;
        (vi.varno, vi.varattno)
    } else {
        (0, 0)
    };
    let mut w = KeyWalk {
        key: init_key,
        key_varno: kv,
        key_attno: ka,
        ok: true,
    };
    let norm = key_mutator(h, cond, &mut w)?;
    if !w.ok || w.key == 0 {
        return Ok(None);
    }
    Ok(Some((norm, w.key)))
}

fn inner_quals<H: PlanTailHost>(h: &H, jt: u64, quals: &mut Vec<u64>) -> Result<bool, H::Error> {
    match h.tag(jt)? {
        PT_TAG_RTREF => Ok(true),
        PT_TAG_FROM => {
            let f = h.pg(PT_OP_NODE_GET, jt, 0, 0, PT_NG_FROM)?;
            for item in h.list_collect(f[0])? {
                if !inner_quals(h, item, quals)? {
                    return Ok(false);
                }
            }
            if f[1] != 0 {
                quals.extend(h.list_collect(h.ands_implicit(f[1])?)?);
            }
            Ok(true)
        }
        PT_TAG_JOIN => {
            let j = h.pg(PT_OP_NODE_GET, jt, 0, 0, PT_NG_JOIN)?;
            if j[0] != PT_JOIN_INNER
                || !inner_quals(h, j[1], quals)?
                || !inner_quals(h, j[2], quals)?
            {
                return Ok(false);
            }
            if j[3] != 0 {
                quals.extend(h.list_collect(h.ands_implicit(j[3])?)?);
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn equal_columns<H: PlanTailHost>(
    h: &H,
    same: &mut Vec<u64>,
    quals: &[u64],
) -> Result<(), H::Error> {
    let mut grown = true;
    while grown {
        grown = false;
        for &qual in quals {
            if h.tag(qual)? != PT_TAG_OP {
                continue;
            }
            let op = h.op_info(qual)?;
            if h.list_len(op.args)? != 2 || op.opno >= PT_OID_FIRST_NORMAL {
                continue;
            }
            let a = h.list_nth(op.args, 0)?;
            let b = h.list_nth(op.args, 1)?;
            let (at, _, _) = h.expr_type_info(a)?;
            if h.pg(PT_OP_EXPR, op.opno, at, 0, PT_EX_OP_PROPS)?[2] == 0 {
                continue;
            }
            if h.tag(a)? != PT_TAG_VAR || h.tag(b)? != PT_TAG_VAR {
                continue;
            }
            let va = h.var_info(a)?;
            let vb = h.var_info(b)?;
            if va.varlevelsup != 0
                || vb.varlevelsup != 0
                || !exact_key_type(va.vartype)
                || !exact_key_type(vb.vartype)
            {
                continue;
            }
            let mut has_a = false;
            let mut has_b = false;
            for &s in same.iter() {
                if !has_a && h.equal(s, a)? {
                    has_a = true;
                }
                if !has_b && h.equal(s, b)? {
                    has_b = true;
                }
            }
            if has_a != has_b {
                same.push(if has_a { b } else { a });
                grown = true;
            }
        }
    }
    Ok(())
}

fn rte_filtered<H: PlanTailHost>(
    h: &H,
    ctes: &[u64],
    rte: u64,
    level: i32,
    col: i32,
    want: u64,
    depth: i32,
) -> Result<bool, H::Error> {
    let ri = h.rte_info(rte)?;
    let rp = h.rte_part(rte, 1)?;
    if ri.kind() == PT_RK_SUBQUERY {
        return key_filtered(h, ctes, rp[0], level + 1, col, want, depth);
    }
    if ri.kind() != PT_RK_CTE || ri.ctelevelsup as i32 != level {
        return Ok(false);
    }
    for (pos, &cte) in ctes.iter().enumerate() {
        let ci = h.pg(PT_OP_NODE_GET, cte, 0, 0, PT_NG_CTE)?;
        if h.pg(PT_OP_EXPR, ci[0], rp[1], 0, PT_EX_STR_EQ)?[0] != 0 {
            if h.tag(ci[1])? != PT_TAG_QUERY {
                return Ok(false);
            }
            return key_filtered(h, &ctes[..pos], ci[1], 1, col, want, depth);
        }
    }
    Ok(false)
}

fn key_filtered<H: PlanTailHost>(
    h: &H,
    ctes: &[u64],
    q: u64,
    level: i32,
    col: i32,
    want: u64,
    depth: i32,
) -> Result<bool, H::Error> {
    if depth <= 0 || !plain_filter(h, q)? {
        return Ok(false);
    }
    let qi = h.query_info(q)?;
    if col <= 0 || (col as usize) > h.list_len(qi.target_list)? {
        return Ok(false);
    }
    let mut quals = Vec::new();
    if !inner_quals(h, qi.jointree, &mut quals)? {
        return Ok(false);
    }
    let tle = h.list_nth(qi.target_list, (col - 1) as usize)?;
    let ti = h.tle_info(tle)?;
    if ti.resjunk || h.tag(ti.expr)? != PT_TAG_VAR || h.var_info(ti.expr)?.varlevelsup != 0 {
        return Ok(false);
    }
    let mut same = vec![ti.expr];
    equal_columns(h, &mut same, &quals)?;
    for &v in &same {
        for &qual in &quals {
            if let Some((have, _)) = key_condition(h, qual, v)?
                && h.equal(have, want)?
            {
                return Ok(true);
            }
        }
        let vi = h.var_info(v)?;
        let rte = h.rt_fetch(vi.varno, qi.rtable)?;
        if rte_filtered(h, ctes, rte, level, vi.varattno, want, depth - 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Entrypoint for `sift_agg_cte_drop_restated_at`.
pub fn run_cte_drop_restated_at<H: PlanTailHost>(
    h: &H,
    sl: u64,
    ctes_list: u64,
    level: i32,
) -> Result<bool, H::Error> {
    let ctes = h.list_collect(ctes_list)?;
    drop_restated_slice(h, sl, &ctes, level)
}

fn drop_restated_slice<H: PlanTailHost>(
    h: &H,
    sl: u64,
    ctes: &[u64],
    level: i32,
) -> Result<bool, H::Error> {
    let s = h.pg(PT_OP_NODE_GET, sl, 0, 0, PT_NG_SUBLINK)?;
    if (s[0] != PT_SL_ANY && s[0] != PT_SL_EXISTS) || h.tag(s[2])? != PT_TAG_QUERY {
        return Ok(false);
    }
    let sub = s[2];
    if !plain_filter(h, sub)? {
        return Ok(false);
    }
    let qi = h.query_info(sub)?;
    let f = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?;
    if h.list_len(f[0])? != 1 {
        return Ok(false);
    }
    let r0 = h.list_nth(f[0], 0)?;
    if h.tag(r0)? != PT_TAG_RTREF {
        return Ok(false);
    }
    let rti = h.pg(PT_OP_NODE_GET, r0, 0, 0, PT_NG_RTREF)?[0] as u32;
    let rte = h.rt_fetch(rti, qi.rtable)?;
    let mut keep = 0u64;
    let mut dropped = false;
    if f[1] != 0 {
        for cond in h.list_collect(h.ands_implicit(f[1])?)? {
            if let Some((want, key)) = key_condition(h, cond, 0)? {
                let kv = h.var_info(key)?;
                if kv.varno == rti && rte_filtered(h, ctes, rte, level, kv.varattno, want, 4)? {
                    dropped = true;
                    continue;
                }
            }
            keep = h.lappend(keep, cond)?;
        }
    }
    if dropped {
        let nq = if keep == 0 { 0 } else { h.ands_explicit(keep)? };
        let _ = h.pg(PT_OP_SET, sub, nq, 0, PT_SET_Q_QUALS)?;
    }
    Ok(dropped)
}

fn lineage_walk<H: PlanTailHost>(
    h: &H,
    node: u64,
    ctes: &[u64],
    level: i32,
    changed: &mut bool,
) -> Result<(), H::Error> {
    if node == 0 {
        return Ok(());
    }
    h.check_interrupts()?;
    match h.tag(node)? {
        PT_TAG_RTE => Ok(()),
        PT_TAG_SUBLINK => {
            if !ctes.is_empty() {
                *changed |= drop_restated_slice(h, node, ctes, level + 1)?;
            }
            for k in h.walk_children(node, 0, 1)? {
                lineage_walk(h, k, ctes, level, changed)?;
            }
            Ok(())
        }
        PT_TAG_QUERY => {
            let q_ctes = h.list_collect(h.query_part(node, 3)?[0])?;
            let (inner_ctes, inner_level): (&[u64], i32) = if !q_ctes.is_empty() {
                for (i, &cte) in q_ctes.iter().enumerate() {
                    if i > 0 {
                        let cq = h.pg(PT_OP_NODE_GET, cte, 0, 0, PT_NG_CTE)?[1];
                        if h.tag(cq)? == PT_TAG_QUERY {
                            for k in h.walk_children(cq, 2, QTW_EXAMINE_RTES_BEFORE)? {
                                lineage_walk(h, k, &q_ctes[..i], 1, changed)?;
                            }
                        }
                    }
                }
                (&q_ctes, 0)
            } else {
                (ctes, level + 1)
            };
            for k in h.walk_children(node, 2, QTW_EXAMINE_RTES_BEFORE)? {
                lineage_walk(h, k, inner_ctes, inner_level, changed)?;
            }
            Ok(())
        }
        _ => {
            for k in h.walk_children(node, 0, 1)? {
                lineage_walk(h, k, ctes, level, changed)?;
            }
            Ok(())
        }
    }
}

/// Entrypoint for `sift_agg_cte_lineage_rewrite`.
pub fn run_cte_lineage_rewrite<H: PlanTailHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    if q == 0 {
        return Ok(false);
    }
    let mut changed = false;
    lineage_walk(h, q, &[], 0, &mut changed)?;
    Ok(changed)
}
