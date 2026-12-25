//! Safe-Rust engine for `src/agg/plan/lateral_union.c`:
//! rewrites lateral `UNION [ALL]` of single-row selects and lateral `unnest(ARRAY[..])`
//! into numbered `VALUES` arm-dispatch subqueries, recognizes arm-dispatch `CASE` nodes,
//! and implements short-circuit-aware expression mutation (`sift_agg_short_mutator`).

use super::{
    BR_MAKE_EXPR, BR_NODE_META, BR_READ_NODE, BR_WALK_COLLECT, INT4_EQ_OP, NT_CONST, NT_DISTINCT,
    NT_LIST, NT_OP, NT_VAR, PlanHost, PlanHostOps, QF_HAS_CTES, QF_HAS_LIMIT, QF_HAS_OFFSET,
    QF_HAS_ROWMARKS, QF_HAS_SETOPS, QF_HAS_SORT, QF_SELECT, RTE_F_LATERAL, RTE_K_FUNCTION,
    RTE_K_SUBQUERY, RTE_K_VALUES,
};
use sift_abi::pg::BOOLOID;
use sift_abi::pg::INT4OID;

/// Virtual attribute base for unnest element columns (`SIFT_AGG_ELEM_VATT`).
pub const SIFT_AGG_ELEM_VATT: i16 = 8192;
/// Default cap on lateral union arms (`SIFT_LATERAL_UNION_MAX_ARMS`).
pub const SIFT_LATERAL_UNION_MAX_ARMS: i64 = 64;
/// Default cap on distinct comparisons (`SIFT_LATERAL_UNION_MAX_DISTINCT`).
pub const SIFT_LATERAL_UNION_MAX_DISTINCT: i64 = 512;

/// Module-local extension opcodes handled by `src/agg/plan/lateral_union.c`.
pub const LU_LIMITS: u32 = 200;
pub const LU_COLLECT_ARMS: u32 = 201;
pub const LU_ARM_COLS: u32 = 203;
pub const LU_BUILD_DISTINCT_KEEP: u32 = 204;
pub const LU_BUILD_NUMBERED: u32 = 205;
pub const LU_UNNEST_ROW: u32 = 206;
pub const LU_RAISING_OK: u32 = 207;
pub const LU_REPLACE_RTE: u32 = 208;
pub const LU_ROOT_RTE_REL: u32 = 212;
pub const LU_EC_HAS_VAR: u32 = 213;
pub const LU_EXPR_KIND_DATA: u32 = 214;
pub const LU_IS_DISTINCT_NE: u32 = 215;
pub const LU_SHORT_INFO: u32 = 216;
pub const LU_MASK_RAISES: u32 = 217;
pub const LU_CALL_FN: u32 = 218;
pub const LU_BUILD_SHORT_NODE: u32 = 219;

pub const SK_SKIP_UNCOND: u64 = 1;
pub const SK_CASE: u64 = 2;
pub const SK_COALESCE: u64 = 3;
pub const SK_MINMAX: u64 = 4;
pub const SK_AND_OR: u64 = 5;
pub const SK_ROWCOMPARE: u64 = 6;
pub const SK_JSON: u64 = 7;
pub const SK_LEAF: u64 = 8;

/// Checks lateral union distinct-matrix and output-cell budgets.
pub fn lateral_union_within_budget(
    narms: i64,
    ncols: i64,
    ngroup: i64,
    is_all: bool,
    max_distinct: i64,
) -> bool {
    if narms <= 0 || ncols <= 0 || max_distinct <= 0 {
        return false;
    }
    if narms.saturating_mul(ncols) > max_distinct {
        return false;
    }
    if !is_all && (narms.saturating_mul(narms - 1) / 2).saturating_mul(ngroup) > max_distinct {
        return false;
    }
    true
}

fn by_arm_case<H: PlanHost>(
    host: &H,
    vals: &[u64],
    typid: u32,
    collid: u32,
) -> Result<u64, H::Error> {
    let n = vals.len();
    let mut payload = Vec::with_capacity(3 + n.saturating_sub(1) * 2);
    payload.push(u64::from(typid));
    payload.push(u64::from(collid));
    payload.push(*vals.last().unwrap_or(&0));
    for (k, &res) in vals[..n.saturating_sub(1)].iter().enumerate() {
        let iv = host.br(
            BR_MAKE_EXPR,
            0,
            0,
            0,
            &[u64::from(INT4OID), 0],
            &[1, 1, -1, 0],
            &mut [],
        )?[0];
        let kc = host.br0(BR_MAKE_EXPR, (k + 1) as u64, 1, 0)?[0];
        let eq = host.br(
            BR_MAKE_EXPR,
            iv,
            3,
            0,
            &[u64::from(INT4_EQ_OP), u64::from(BOOLOID), kc, 0],
            &[],
            &mut [],
        )?[0];
        payload.push(eq);
        payload.push(res);
    }
    Ok(host.br(BR_MAKE_EXPR, 0, 5, 0, &payload, &[], &mut [])?[0])
}

fn build_distinct_keep<H: PlanHost>(
    host: &H,
    cols: &[Vec<u64>],
    top: u64,
) -> Result<u64, H::Error> {
    let ti = host.ext0(LU_BUILD_DISTINCT_KEEP, top, 0, 0)?;
    let (col_colls, gclauses) = (ti[0], ti[1]);
    let ng = host.len_of(gclauses)?;
    let mut eqops = Vec::with_capacity(ng);
    let mut colls = Vec::with_capacity(ng);
    for c in 0..ng {
        let sgc = host.nth_ptr(gclauses, c)?;
        eqops.push(host.ext0(LU_BUILD_DISTINCT_KEEP, sgc, 0, 1)?[0] as u32);
        colls.push(host.nth_oid(col_colls, c)?);
    }
    let mut keep = Vec::with_capacity(cols.len());
    keep.push(host.br0(BR_MAKE_EXPR, 1, 1, 2)?[0]);
    for k in 1..cols.len() {
        let mut all = Vec::with_capacity(k);
        for j in 0..k {
            let mut any = Vec::with_capacity(ng);
            for c in 0..ng {
                let lhs = host.br0(BR_NODE_META, cols[k][c], 1, 0)?[0];
                let rhs = host.br0(BR_NODE_META, cols[j][c], 1, 0)?[0];
                let d = host.br(
                    BR_MAKE_EXPR,
                    lhs,
                    3,
                    1,
                    &[
                        u64::from(eqops[c]),
                        u64::from(BOOLOID),
                        rhs,
                        u64::from(colls[c]),
                    ],
                    &[],
                    &mut [],
                )?[0];
                any.push(d);
            }
            all.push(host.ext(LU_BUILD_DISTINCT_KEEP, 0, 0, 2, &any, &[], &mut [])?[0]);
        }
        keep.push(host.ext(LU_BUILD_DISTINCT_KEEP, 0, 0, 3, &all, &[], &mut [])?[0]);
    }
    by_arm_case(host, &keep, BOOLOID, 0)
}

fn union_of_rows<H: PlanHost>(
    host: &H,
    sub: u64,
    max_arms: i64,
    max_distinct: i64,
) -> Result<u64, H::Error> {
    let sh = host.query_head(sub)?;
    let bad = QF_HAS_SORT | QF_HAS_LIMIT | QF_HAS_OFFSET | QF_HAS_CTES | QF_HAS_ROWMARKS;
    if (sh.flags & QF_HAS_SETOPS) == 0 || (sh.flags & bad) != 0 {
        return Ok(0);
    }
    let top = host.query_tail(sub)?.setops;
    let ar = host.ext0(LU_COLLECT_ARMS, sub, top, max_arms as i32)?;
    if ar[0] == 0 {
        return Ok(0);
    }
    let refs = ar[1];
    let is_all = (ar[2] & 1) != 0;
    let ncols = (ar[2] >> 32) as i64;
    let ngroup = ar[3] as i64;
    let n = host.len_of(refs)?;
    let mut arms = Vec::with_capacity(n);
    let mut arms_list = 0u64;
    for i in 0..n {
        let rti = host.ref_rtindex(host.nth_ptr(refs, i)?)?;
        let Some((_, rte)) = host.fetch_rte(sh.rtable, rti)? else {
            return Ok(0);
        };
        arms.push(rte.payload);
        arms_list = host.push_ptr(arms_list, rte.payload)?;
    }
    if host.br0(BR_NODE_META, arms_list, 6, 1)?[0] == 0 {
        return Ok(0);
    }
    if !lateral_union_within_budget(arms.len() as i64, ncols, ngroup, is_all, max_distinct) {
        return Ok(0);
    }
    let mut cols_vecs: Vec<Vec<u64>> = Vec::with_capacity(arms.len());
    let mut cols_list = 0u64;
    for &arm in &arms {
        let c = host.ext0(LU_ARM_COLS, arm, top, 0)?[0];
        if c == 0 {
            return Ok(0);
        }
        let nc = host.len_of(c)?;
        let mut row = Vec::with_capacity(nc);
        for i in 0..nc {
            row.push(host.nth_ptr(c, i)?);
        }
        cols_vecs.push(row);
        cols_list = host.push_ptr(cols_list, c)?;
    }
    let keep = if !is_all {
        build_distinct_keep(host, &cols_vecs, top)?
    } else {
        0
    };
    let ti = host.ext0(LU_BUILD_DISTINCT_KEEP, top, 0, 4)?;
    let (col_types, col_colls) = (ti[0], ti[1]);
    let mut col_cases = Vec::with_capacity(ncols as usize);
    for col in 0..(ncols as usize) {
        let mut vals = Vec::with_capacity(cols_vecs.len());
        for row in &cols_vecs {
            vals.push(host.br0(BR_NODE_META, row[col], 1, 0)?[0]);
        }
        let ty = host.nth_oid(col_types, col)?;
        let cl = host.nth_oid(col_colls, col)?;
        col_cases.push(by_arm_case(host, &vals, ty, cl)?);
    }
    let mut payload = Vec::with_capacity(2 + col_cases.len());
    payload.push(keep);
    payload.push(cols_vecs.len() as u64);
    payload.extend_from_slice(&col_cases);
    Ok(host.ext(LU_BUILD_NUMBERED, sub, cols_list, 0, &payload, &[], &mut [])?[0])
}

fn raising_resnos<H: PlanHost>(host: &H, arms_q: u64) -> Result<Vec<i32>, H::Error> {
    let qh = host.query_head(arms_q)?;
    let (_, quals) = host.jointree_from_fields(qh.jointree)?;
    let all = host.may_raise(quals)?;
    let n = host.len_of(qh.tlist)?;
    let mut out = Vec::new();
    for i in 0..n {
        let tle = host.tle_head(host.nth_ptr(qh.tlist, i)?)?;
        if all || host.may_raise(tle.expr)? {
            out.push(i32::from(tle.resno));
        }
    }
    Ok(out)
}

fn walk_lateral<H: PlanHost>(
    host: &H,
    q: u64,
    max_arms: i64,
    max_distinct: i64,
) -> Result<bool, H::Error> {
    if q == 0 {
        return Ok(false);
    }
    let mut found = false;
    let qh = host.query_head(q)?;
    let nrte = host.len_of(qh.rtable)?;
    for idx in 0..nrte {
        let rte_ptr = host.nth_ptr(qh.rtable, idx)?;
        let rte = host.rte_head(rte_ptr)?;
        if (rte.flags & RTE_F_LATERAL) == 0 {
            continue;
        }
        let arms = if rte.kind == RTE_K_SUBQUERY {
            union_of_rows(host, rte.payload, max_arms, max_distinct)?
        } else if rte.kind == RTE_K_FUNCTION {
            let ur = host.ext0(LU_UNNEST_ROW, rte_ptr, 0, max_arms as i32)?;
            if ur[0] != 0 {
                let elems = ur[1];
                let ne = host.len_of(elems)?;
                let mut vals = Vec::with_capacity(ne);
                for i in 0..ne {
                    let cp = host.br0(BR_NODE_META, host.nth_ptr(elems, i)?, 1, 0)?[0];
                    let _ = host.br(BR_NODE_META, cp, 3, 1, &[], &[0], &mut [])?;
                    vals.push(cp);
                }
                let ce = by_arm_case(host, &vals, ur[2] as u32, ur[3] as u32)?;
                host.ext(
                    LU_BUILD_NUMBERED,
                    0,
                    rte_ptr,
                    1,
                    &[0, ne as u64, ce],
                    &[],
                    &mut [],
                )?[0]
            } else {
                0
            }
        } else {
            0
        };
        if arms == 0 {
            continue;
        }
        let raising = raising_resnos(host, arms)?;
        let rti = (idx + 1) as i32;
        if host.ext(LU_RAISING_OK, q, 0, rti, &[], &raising, &mut [])?[0] == 0 {
            continue;
        }
        found = true;
        let _ = host.ext0(LU_REPLACE_RTE, rte_ptr, arms, 0)?;
    }
    let children = host.br0(BR_WALK_COLLECT, q, 0, 0)?[0];
    let n = host.len_of(children)?;
    for i in 0..n {
        found |= walk_lateral(host, host.nth_ptr(children, i)?, max_arms, max_distinct)?;
    }
    host.drop_list(children)?;
    Ok(found)
}

/// Top-level safe-Rust entry point for `sift_agg_lateral_union`.
pub fn run_lateral_union<H: PlanHost>(host: &H, q: u64) -> Result<bool, H::Error> {
    if q == 0 || (host.query_head(q)?.flags & QF_SELECT) == 0 {
        return Ok(false);
    }
    let lims = host.ext0(LU_LIMITS, 0, 0, 0)?;
    walk_lateral(host, q, lims[0] as i64, lims[1] as i64)
}

fn arm_eq_var<H: PlanHost>(host: &H, expr: u64) -> Result<Option<(u32, i32)>, H::Error> {
    if host.node_tag(expr)? != NT_OP {
        return Ok(None);
    }
    let op = host.op_fields(expr)?;
    let opno = op[1] as u32;
    let args = op[0];
    if opno != INT4_EQ_OP || host.len_of(args)? != 2 {
        return Ok(None);
    }
    let mut l = host.nth_ptr(args, 0)?;
    let mut r = host.nth_ptr(args, 1)?;
    if host.node_tag(r)? == NT_VAR && host.node_tag(l)? == NT_CONST {
        core::mem::swap(&mut l, &mut r);
    }
    if host.node_tag(l)? != NT_VAR || host.node_tag(r)? != NT_CONST {
        return Ok(None);
    }
    let v = host.var_head(l)?;
    let c = host.const_head(r)?;
    let vtype = host.ext0(LU_EXPR_KIND_DATA, l, 0, 0)?[1] as u32;
    if v.levelsup != 0 || v.attno != 1 || vtype != INT4OID || c.is_null || c.typid != INT4OID {
        return Ok(None);
    }
    Ok(Some((v.varno, c.datum as i32)))
}

fn matches_arms_case<H: PlanHost>(host: &H, cx: u64) -> Result<Option<(u32, usize)>, H::Error> {
    if cx == 0 {
        return Ok(None);
    }
    let ci = host.br0(BR_READ_NODE, cx, 1, 0)?;
    if ci[0] == 0 || ci[1] != 0 || ci[2] == 0 {
        return Ok(None);
    }
    let args = ci[2];
    let n_when = host.len_of(args)?;
    if n_when == 0 {
        return Ok(None);
    }
    let mut rti = 0u32;
    for k in 0..n_when {
        let w = host.nth_ptr(args, k)?;
        let wf = host.br0(BR_READ_NODE, w, 2, 0)?;
        let Some((wrti, arm)) = arm_eq_var(host, wf[0])? else {
            return Ok(None);
        };
        if arm != (k as i32) + 1 {
            return Ok(None);
        }
        if k == 0 {
            rti = wrti;
        } else if wrti != rti {
            return Ok(None);
        }
    }
    Ok(Some((rti, n_when + 1)))
}

fn is_true_const<H: PlanHost>(host: &H, node: u64) -> Result<bool, H::Error> {
    Ok(node != 0 && host.node_tag(node)? == NT_CONST && host.const_head(node)?.is_true)
}

fn expr_matches_vatt<H: PlanHost>(host: &H, orig: u64, cur: u64) -> Result<bool, H::Error> {
    if host.nodes_equal(orig, cur)? {
        return Ok(true);
    }
    if cur == 0 || orig == 0 {
        return Ok(false);
    }
    if host.node_tag(cur)? == NT_VAR {
        let v = host.var_head(cur)?;
        if v.attno >= SIFT_AGG_ELEM_VATT {
            let od = host.ext0(LU_EXPR_KIND_DATA, orig, 0, 0)?;
            let orig_tag = od[0];
            let eligible = orig_tag == 5 || orig_tag == 7 || orig_tag == 1; // Func/CoerceViaIO/Case
            let otype = host.br0(BR_NODE_META, orig, 0, 0)?[0];
            let ctype = host.br0(BR_NODE_META, cur, 0, 0)?[0];
            if !eligible || otype != ctype {
                return Ok(false);
            }
            let rels = host.pull_varnos(orig)?;
            let mem = host.bms_member(rels, v.varno as i32)?;
            host.drop_bms(rels)?;
            return Ok(mem);
        }
    }
    let od = host.ext0(LU_EXPR_KIND_DATA, orig, 0, 0)?;
    let cd = host.ext0(LU_EXPR_KIND_DATA, cur, 0, 0)?;
    if od[0] == 0 || od[0] != cd[0] {
        return Ok(false);
    }
    match od[0] {
        // List
        10 => {
            let na = host.len_of(orig)?;
            if na != host.len_of(cur)? {
                return Ok(false);
            }
            for i in 0..na {
                if !expr_matches_vatt(host, host.nth_ptr(orig, i)?, host.nth_ptr(cur, i)?)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        // CaseExpr: od[1]=casetype, od[2]=arg, od[3]=args; fetch defresult via LU_CASE_INFO
        1 => {
            let ca = host.br0(BR_READ_NODE, orig, 1, 0)?;
            let cb = host.br0(BR_READ_NODE, cur, 1, 0)?;
            Ok(od[1] == cd[1]
                && expr_matches_vatt(host, ca[1], cb[1])?
                && expr_matches_vatt(host, ca[2], cb[2])?
                && expr_matches_vatt(host, ca[3], cb[3])?)
        }
        // CaseWhen: od[2]=expr, od[3]=result
        2 => Ok(expr_matches_vatt(host, od[2], cd[2])? && expr_matches_vatt(host, od[3], cd[3])?),
        // OpExpr, DistinctExpr, FuncExpr, BoolExpr, RelabelType, CoerceViaIO, NullTest:
        // od[1]=discriminant (opno/funcid/boolop/resulttype/nulltesttype), od[2]=child
        3..=9 => Ok(od[1] == cd[1] && expr_matches_vatt(host, od[2], cd[2])?),
        _ => Ok(false),
    }
}

fn distinct_tree_has_expr<H: PlanHost>(
    host: &H,
    n: u64,
    expr: u64,
    found: &mut bool,
) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    let tag = host.node_tag(n)?;
    if tag == NT_DISTINCT {
        let op = host.op_fields(n)?;
        if host.len_of(op[0])? != 2 {
            return Ok(false);
        }
        if expr == 0
            || expr_matches_vatt(host, host.nth_ptr(op[0], 0)?, expr)?
            || expr_matches_vatt(host, host.nth_ptr(op[0], 1)?, expr)?
        {
            *found = true;
        }
        return Ok(true);
    }
    if tag == NT_OP && host.ext0(LU_IS_DISTINCT_NE, n, 0, 0)?[0] != 0 {
        let op = host.op_fields(n)?;
        if expr == 0
            || expr_matches_vatt(host, host.nth_ptr(op[0], 0)?, expr)?
            || expr_matches_vatt(host, host.nth_ptr(op[0], 1)?, expr)?
        {
            *found = true;
        }
        return Ok(true);
    }
    if let Some(arg) = host.not_arg(n)? {
        if expr == 0 || expr_matches_vatt(host, arg, expr)? {
            *found = true;
        }
        return Ok(true);
    }
    let nd = host.ext0(LU_EXPR_KIND_DATA, n, 0, 0)?;
    // BooleanTest (kind 11): nd[2] = arg
    if nd[0] == 11 {
        if expr == 0 || expr_matches_vatt(host, nd[2], expr)? {
            *found = true;
        }
        return Ok(true);
    }
    if (expr == 0 && nd[0] == 1 && nd[1] as u32 == BOOLOID)
        || (expr != 0 && expr_matches_vatt(host, n, expr)?)
    {
        *found = true;
        return Ok(true);
    }
    // AND / OR BoolExpr: nd[0] == 6, nd[1] in {0=AND, 1=OR}, nd[2]=args
    if nd[0] == 6 && (nd[1] == 0 || nd[1] == 1) {
        let len = host.len_of(nd[2])?;
        for i in 0..len {
            if !distinct_tree_has_expr(host, host.nth_ptr(nd[2], i)?, expr, found)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    Ok(false)
}

/// Top-level safe-Rust entry point for `sift_agg_is_lateral_arm_case`.
pub fn run_is_lateral_arm_case<H: PlanHost>(
    host: &H,
    root: u64,
    cx: u64,
) -> Result<bool, H::Error> {
    if root == 0 {
        return Ok(false);
    }
    let Some((rti, n)) = matches_arms_case(host, cx)? else {
        return Ok(false);
    };
    let rr = host.ext0(LU_ROOT_RTE_REL, root, u64::from(rti), 0)?;
    if rr[0] == 0 {
        return Ok(false);
    }
    let (rte_ptr, joininfo) = (rr[1], rr[2]);
    let rte = host.rte_head(rte_ptr)?;
    if rte.kind != RTE_K_VALUES || (rr[3] & 1) == 0 {
        return Ok(false);
    }
    let vals = rte.payload;
    if host.len_of(vals)? != n {
        return Ok(false);
    }
    for k in 0..n {
        let row = host.nth_ptr(vals, k)?;
        if host.len_of(row)? != 1 {
            return Ok(false);
        }
        let cell = host.nth_ptr(row, 0)?;
        if host.node_tag(cell)? != NT_CONST {
            return Ok(false);
        }
        let c = host.const_head(cell)?;
        if c.is_null || c.typid != INT4OID || (c.datum as i32) != (k as i32) + 1 {
            return Ok(false);
        }
    }
    if host.ext0(LU_EC_HAS_VAR, root, u64::from(rti), 0)?[0] != 0 {
        return Ok(false);
    }
    if joininfo != 0 {
        let jcx = host.ext0(LU_ROOT_RTE_REL, joininfo, 0, 1)?[0];
        let Some((jrti, jn)) = matches_arms_case(host, jcx)? else {
            return Ok(false);
        };
        if jrti != rti || jn != n {
            return Ok(false);
        }
        let jci = host.br0(BR_READ_NODE, jcx, 1, 0)?;
        let cci = host.br0(BR_READ_NODE, cx, 1, 0)?;
        let w0 = host.br0(BR_READ_NODE, host.nth_ptr(jci[2], 0)?, 2, 0)?;
        if !is_true_const(host, w0[1])? {
            return Ok(false);
        }
        let is_keep = host.nodes_equal(jcx, cx)?;
        for m in 1..n {
            let keep_m = if m < n - 1 {
                host.br0(BR_READ_NODE, host.nth_ptr(jci[2], m)?, 2, 0)?[1]
            } else {
                jci[3]
            };
            let arm_m = if is_keep {
                0
            } else if m < n - 1 {
                host.br0(BR_READ_NODE, host.nth_ptr(cci[2], m)?, 2, 0)?[1]
            } else {
                cci[3]
            };
            if !is_true_const(host, keep_m)? {
                let mut found = false;
                if !distinct_tree_has_expr(host, keep_m, arm_m, &mut found)? || !found {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn collect_uncond<H: PlanHost>(host: &H, n: u64, out: &mut Vec<u64>) -> Result<(), H::Error> {
    if n == 0 {
        return Ok(());
    }
    let si = host.ext0(LU_SHORT_INFO, n, 0, 0)?;
    match si[0] {
        SK_SKIP_UNCOND | SK_MINMAX | SK_LEAF => Ok(()),
        SK_CASE => {
            out.push(n);
            collect_uncond(host, si[1], out)?;
            if si[1] == 0 && si[2] != 0 && host.len_of(si[2])? > 0 {
                let w0 = host.br0(BR_READ_NODE, host.nth_ptr(si[2], 0)?, 2, 0)?;
                collect_uncond(host, w0[0], out)?;
            }
            Ok(())
        }
        SK_COALESCE | SK_AND_OR => {
            if si[1] != 0 && host.len_of(si[1])? > 0 {
                collect_uncond(host, host.nth_ptr(si[1], 0)?, out)?;
            }
            Ok(())
        }
        SK_ROWCOMPARE => {
            if si[1] != 0 && host.len_of(si[1])? > 0 {
                collect_uncond(host, host.nth_ptr(si[1], 0)?, out)?;
            }
            if si[2] != 0 && host.len_of(si[2])? > 0 {
                collect_uncond(host, host.nth_ptr(si[2], 0)?, out)?;
            }
            Ok(())
        }
        SK_JSON => collect_uncond(host, si[1], out),
        _ => {
            if !matches!(host.node_tag(n)?, NT_VAR | NT_CONST | NT_LIST) {
                out.push(n);
            }
            let children = host.br0(BR_WALK_COLLECT, n, 3, 0)?[0];
            let len = host.len_of(children)?;
            for i in 0..len {
                collect_uncond(host, host.nth_ptr(children, i)?, out)?;
            }
            host.drop_list(children)?;
            Ok(())
        }
    }
}

fn branch_needs_short<H: PlanHost>(
    host: &H,
    branch: u64,
    uncond: &[u64],
) -> Result<bool, H::Error> {
    if branch == 0 || !host.may_raise(branch)? {
        return Ok(false);
    }
    if uncond.is_empty() {
        return Ok(true);
    }
    Ok(host.ext(LU_MASK_RAISES, branch, 0, 0, uncond, &[], &mut [])?[0] != 0)
}

fn call_short_branch<H: PlanHost>(
    host: &H,
    branch: u64,
    in_short: i32,
    uncond: &[u64],
) -> Result<u64, H::Error> {
    let inc = if in_short == 0 && !branch_needs_short(host, branch, uncond)? {
        0
    } else {
        1
    };
    Ok(host.ext0(LU_CALL_FN, branch, 0, inc)?[0])
}

fn walk_short_list<H: PlanHost>(
    host: &H,
    list: u64,
    first_uncond: bool,
    in_short: i32,
    uncond: &[u64],
) -> Result<u64, H::Error> {
    let n = host.len_of(list)?;
    let mut out = 0u64;
    for i in 0..n {
        let a = host.nth_ptr(list, i)?;
        let m = if first_uncond && i == 0 {
            host.ext0(LU_CALL_FN, a, 0, 0)?[0]
        } else {
            call_short_branch(host, a, in_short, uncond)?
        };
        out = host.push_ptr(out, m)?;
    }
    Ok(out)
}

/// Top-level safe-Rust entry point for `sift_agg_short_mutator`.
pub fn run_short_mutator<H: PlanHost>(
    host: &H,
    node: u64,
    root: u64,
    in_short: i32,
) -> Result<u64, H::Error> {
    let si = host.ext0(LU_SHORT_INFO, node, 0, 0)?;
    match si[0] {
        SK_CASE => {
            let arm_dispatch = run_is_lateral_arm_case(host, root, node)?;
            let mut uncond = Vec::new();
            if !arm_dispatch && in_short == 0 {
                collect_uncond(host, si[1], &mut uncond)?;
                if si[1] == 0 && si[2] != 0 && host.len_of(si[2])? > 0 {
                    let w0 = host.br0(BR_READ_NODE, host.nth_ptr(si[2], 0)?, 2, 0)?;
                    collect_uncond(host, w0[0], &mut uncond)?;
                }
            }
            let new_arg = host.ext0(LU_CALL_FN, si[1], 0, 0)?[0];
            let nw = host.len_of(si[2])?;
            let mut when_pairs = Vec::with_capacity(nw * 2);
            for i in 0..nw {
                let w = host.nth_ptr(si[2], i)?;
                let wf = host.br0(BR_READ_NODE, w, 2, 0)?;
                let (ne, nr) = if arm_dispatch {
                    (
                        host.ext0(LU_CALL_FN, wf[0], 0, 0)?[0],
                        host.ext0(LU_CALL_FN, wf[1], 0, 0)?[0],
                    )
                } else {
                    let e = if si[1] == 0 && i == 0 {
                        host.ext0(LU_CALL_FN, wf[0], 0, 0)?[0]
                    } else {
                        call_short_branch(host, wf[0], in_short, &uncond)?
                    };
                    let r = call_short_branch(host, wf[1], in_short, &uncond)?;
                    (e, r)
                };
                when_pairs.push(ne);
                when_pairs.push(nr);
            }
            let new_def = if arm_dispatch {
                host.ext0(LU_CALL_FN, si[3], 0, 0)?[0]
            } else {
                call_short_branch(host, si[3], in_short, &uncond)?
            };
            let mut payload = Vec::with_capacity(2 + when_pairs.len());
            payload.push(new_arg);
            payload.push(new_def);
            payload.extend_from_slice(&when_pairs);
            Ok(host.ext(
                LU_BUILD_SHORT_NODE,
                node,
                0,
                SK_CASE as i32,
                &payload,
                &[],
                &mut [],
            )?[0])
        }
        SK_COALESCE | SK_AND_OR => {
            let mut uncond = Vec::new();
            if in_short == 0 && si[1] != 0 && host.len_of(si[1])? > 0 {
                collect_uncond(host, host.nth_ptr(si[1], 0)?, &mut uncond)?;
            }
            let args = walk_short_list(host, si[1], true, in_short, &uncond)?;
            Ok(host.ext0(LU_BUILD_SHORT_NODE, node, args, si[0] as i32)?[0])
        }
        SK_MINMAX => Ok(host.ext0(LU_CALL_FN, node, 1, 1)?[0]),
        SK_ROWCOMPARE => {
            let mut uncond = Vec::new();
            if in_short == 0 {
                if si[1] != 0 && host.len_of(si[1])? > 0 {
                    collect_uncond(host, host.nth_ptr(si[1], 0)?, &mut uncond)?;
                }
                if si[2] != 0 && host.len_of(si[2])? > 0 {
                    collect_uncond(host, host.nth_ptr(si[2], 0)?, &mut uncond)?;
                }
            }
            let la = walk_short_list(host, si[1], true, in_short, &uncond)?;
            let ra = walk_short_list(host, si[2], true, in_short, &uncond)?;
            Ok(host.ext(
                LU_BUILD_SHORT_NODE,
                node,
                0,
                SK_ROWCOMPARE as i32,
                &[la, ra],
                &[],
                &mut [],
            )?[0])
        }
        SK_JSON => {
            let mut uncond = Vec::new();
            if in_short == 0 {
                collect_uncond(host, si[1], &mut uncond)?;
            }
            let jextra = host.ext0(LU_SHORT_INFO, node, 0, 2)?;
            let fmt = host.ext0(LU_CALL_FN, si[1], 0, 0)?[0];
            let pspec = call_short_branch(host, si[2], in_short, &uncond)?;
            let pvals = walk_short_list(host, si[3], false, in_short, &uncond)?;
            let on_empty = if jextra[0] != 0 {
                call_short_branch(host, jextra[1], in_short, &uncond)?
            } else {
                0
            };
            let on_error = if jextra[2] != 0 {
                call_short_branch(host, jextra[3], in_short, &uncond)?
            } else {
                0
            };
            Ok(host.ext(
                LU_BUILD_SHORT_NODE,
                node,
                0,
                SK_JSON as i32,
                &[fmt, pspec, pvals, on_empty, on_error],
                &[],
                &mut [],
            )?[0])
        }
        _ => Ok(host.ext0(LU_CALL_FN, node, 1, 0)?[0]),
    }
}
