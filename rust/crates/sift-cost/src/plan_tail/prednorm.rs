//! Safe-Rust predicate implication and OR-membership normalization engine
//! for `src/agg/plan/prednorm.c`.

use super::host::*;

/// Extension ops in `prednorm.c`.
pub const PN_EXT_NEVER_NULL: u32 = 1;
pub const PN_EXT_LIKE_RUN: u32 = 2;
pub const PN_EXT_BUILD_SAOP: u32 = 3;

const BT_LE_STRAT: u64 = 2;
const BT_GE_STRAT: u64 = 4;

/// Pure-Rust LIKE wildcard escaper: wraps `run` as `%...%`, escaping `%`, `_`, `\`.
pub fn escape_like_infix(run: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(run.len() + 2);
    out.push(b'%');
    for &b in run {
        if matches!(b, b'%' | b'_' | b'\\') {
            out.push(b'\\');
        }
        out.push(b);
    }
    out.push(b'%');
    out
}

fn row_compare_lead<H: PlanTailHost>(h: &H, rc: u64) -> Result<u64, H::Error> {
    let r = h.pg(PT_OP_NODE_GET, rc, 0, 0, PT_NG_ROWCMP)?;
    let (kind, opfams, largs, rargs) = (r[0], r[1], r[2], r[3]);
    let strat = match kind {
        1 | 2 => BT_LE_STRAT,
        3 | 4 => BT_GE_STRAT,
        _ => return Ok(0),
    };
    let l = h.list_nth(largs, 0)?;
    let r0 = h.list_nth(rargs, 0)?;
    let lt = h.expr_type_info(l)?.0;
    let rt = h.expr_type_info(r0)?.0;
    let opfam = h.list_nth_oid(opfams, 0)?;
    let opno = h.pg(
        PT_OP_EXPR,
        opfam,
        lt,
        (rt & 0xFFFF_FFFF) | (strat << 32),
        PT_EX_OPFAM_MEMBER,
    )?[0];
    if opno == PT_OID_INVALID {
        return Ok(0);
    }
    let colls = h.pg(PT_OP_NODE_GET, rc, 0, 0, PT_NG_ROWCMP_COLL)?[0];
    let coll = h.list_nth_oid(colls, 0)?;
    let lc = h.copy_obj(l)?;
    let rcopy = h.copy_obj(r0)?;
    Ok(h.pg(
        PT_OP_BUILD,
        (opno & 0xFFFF_FFFF) | ((coll & 0xFFFF_FFFF) << 32),
        lc,
        rcopy,
        PT_BLD_OPCLAUSE,
    )?[0])
}

fn default_passes<H: PlanTailHost>(
    h: &H,
    root: u64,
    op: u64,
    dflt: u64,
    other: u64,
    dflt_left: bool,
) -> Result<bool, H::Error> {
    let test = h.copy_obj(op)?;
    let args = if dflt_left {
        h.list_make2(dflt, other)?
    } else {
        h.list_make2(other, dflt)?
    };
    let _ = h.pg(PT_OP_SET, test, args, 0, PT_SET_OP_ARGS)?;
    let v = h.pg(PT_OP_EXPR, root, test, 0, PT_EX_EVAL_CONST)?[0];
    if h.tag(v)? != PT_TAG_CONST {
        return Ok(true);
    }
    let ci = h.const_info(v)?;
    Ok(!ci.isnull && ci.value != 0)
}

fn with_operand<H: PlanTailHost>(h: &H, op: u64, side: usize, n: u64) -> Result<u64, H::Error> {
    let q = h.copy_obj(op)?;
    let qa = h.op_info(q)?.args;
    let nc = h.copy_obj(n)?;
    let args = if side == 0 {
        h.list_make2(nc, h.list_nth(qa, 1)?)?
    } else {
        h.list_make2(h.list_nth(qa, 0)?, nc)?
    };
    let _ = h.pg(PT_OP_SET, q, args, 0, PT_SET_OP_ARGS)?;
    Ok(q)
}

fn coalesce_column<H: PlanTailHost>(
    h: &H,
    root: u64,
    op: u64,
    side: usize,
) -> Result<u64, H::Error> {
    let oa = h.op_info(op)?.args;
    let ce = h.list_nth(oa, side)?;
    let other = h.list_nth(oa, 1 - side)?;
    let cea = h.pg(PT_OP_NODE_GET, ce, 0, 0, PT_NG_ARGS)?[0];
    if h.list_len(cea)? != 2 {
        return Ok(0);
    }
    let ce0 = h.list_nth(cea, 0)?;
    let ce1 = h.list_nth(cea, 1)?;
    let (ct, col) = h.strip_relabel(ce0, 4)?;
    let ot = h.tag(other)?;
    if ct != PT_TAG_VAR || h.tag(ce1)? != PT_TAG_CONST || (ot != PT_TAG_CONST && ot != PT_TAG_PARAM)
    {
        return Ok(0);
    }
    let nn = h.ext(PN_EXT_NEVER_NULL, root, col, 0, 0, &[], &[])?[0] != 0;
    if !nn && default_passes(h, root, op, ce1, other, side == 0)? {
        return Ok(0);
    }
    with_operand(h, op, side, ce0)
}

fn nullif_column<H: PlanTailHost>(h: &H, op: u64, side: usize) -> Result<u64, H::Error> {
    let oi = h.op_info(op)?;
    let ni = h.list_nth(oi.args, side)?;
    let nia = h.pg(PT_OP_NODE_GET, ni, 0, 0, PT_NG_ARGS)?[0];
    let ni0 = h.list_nth(nia, 0)?;
    if h.strip_relabel(ni0, 4)?.0 == PT_TAG_VAR
        && h.pg(PT_OP_EXPR, oi.opno, 0, 0, PT_EX_OP_PROPS)?[0] != 0
    {
        with_operand(h, op, side, ni0)
    } else {
        Ok(0)
    }
}

fn not_distinct_equal<H: PlanTailHost>(h: &H, root: u64, b: u64) -> Result<u64, H::Error> {
    let bi = h.pg(PT_OP_NODE_GET, b, 0, 0, PT_NG_BOOL)?;
    if bi[0] != PT_BOOL_NOT {
        return Ok(0);
    }
    let d = h.list_nth(bi[1], 0)?;
    if h.tag(d)? != PT_TAG_DISTINCT {
        return Ok(0);
    }
    let di = h.pg(PT_OP_NODE_GET, d, 0, 0, PT_NG_DIST_SAOP)?;
    let (opno, coll, args) = (di[0], di[1], di[2]);
    let mut l = h.list_nth(args, 0)?;
    let mut r = h.list_nth(args, 1)?;
    let flip = h.strip_relabel(r, 4)?.0 == PT_TAG_VAR;
    let resolved_op = if flip {
        let cm = h.pg(PT_OP_EXPR, opno, 0, 0, PT_EX_OP_META)?[1];
        if cm == PT_OID_INVALID {
            return Ok(0);
        }
        core::mem::swap(&mut l, &mut r);
        cm
    } else {
        opno
    };
    if h.strip_relabel(l, 4)?.0 != PT_TAG_VAR {
        return Ok(0);
    }
    if h.tag(r)? == PT_TAG_PARAM {
        r = h.pg(PT_OP_EXPR, root, r, 0, PT_EX_EVAL_CONST)?[0];
    }
    if h.tag(r)? != PT_TAG_CONST || h.const_info(r)?.isnull {
        return Ok(0);
    }
    let lc = h.copy_obj(l)?;
    let rc = h.copy_obj(r)?;
    Ok(h.pg(
        PT_OP_BUILD,
        (resolved_op & 0xFFFF_FFFF) | ((coll & 0xFFFF_FFFF) << 32),
        lc,
        rc,
        PT_BLD_OPCLAUSE,
    )?[0])
}

/// Entrypoint for `sift_agg_implied_qual`.
pub fn run_implied_qual<H: PlanTailHost>(h: &H, root: u64, clause: u64) -> Result<u64, H::Error> {
    let q = match h.tag(clause)? {
        PT_TAG_ROWCMP => row_compare_lead(h, clause)?,
        PT_TAG_OP => {
            let oi = h.op_info(clause)?;
            if h.list_len(oi.args)? != 2 {
                0
            } else {
                let mut found = 0u64;
                for side in 0..2 {
                    let arg = h.list_nth(oi.args, side)?;
                    match h.tag(arg)? {
                        PT_TAG_COALESCE => {
                            found = coalesce_column(h, root, clause, side)?;
                            break;
                        }
                        PT_TAG_NULLIF => {
                            found = nullif_column(h, clause, side)?;
                            break;
                        }
                        _ => {}
                    }
                }
                if found == 0 && oi.opno == PT_OID_TEXT_LIKE_OP {
                    h.ext(PN_EXT_LIKE_RUN, clause, 0, 0, 0, &[], &[])?[0]
                } else {
                    found
                }
            }
        }
        PT_TAG_BOOL => not_distinct_equal(h, root, clause)?,
        _ => 0,
    };
    if q != 0 {
        let _ = h.pg(PT_OP_EXPR, q, 0, 0, PT_EX_FIX_OPFUNCIDS)?;
    }
    Ok(q)
}

/// Entrypoint for `sift_agg_distinct_tests`.
pub fn run_distinct_tests<H: PlanTailHost>(h: &H, d: u64) -> Result<u64, H::Error> {
    let di = h.pg(PT_OP_NODE_GET, d, 0, 0, PT_NG_DIST_SAOP)?;
    let (opno, coll, args) = (di[0], di[1], di[2]);
    let a0 = h.list_nth(args, 0)?;
    let a1 = h.list_nth(args, 1)?;
    let flip = h.tag(a0)? == PT_TAG_CONST;
    let a_raw = if flip { a1 } else { a0 };
    let c_raw = if flip { a0 } else { a1 };
    if h.tag(c_raw)? != PT_TAG_CONST || h.tag(a_raw)? == PT_TAG_CONST {
        return Ok(0);
    }
    let ci = h.const_info(c_raw)?;
    let eff_op = if flip {
        h.pg(PT_OP_EXPR, opno, 0, 0, PT_EX_OP_META)?[1]
    } else {
        opno
    };
    let ne = h.pg(PT_OP_EXPR, eff_op, 0, 0, PT_EX_OP_META)?[0];
    if !ci.isnull && ne == PT_OID_INVALID {
        return Ok(0);
    }
    let a = h.copy_obj(a_raw)?;
    let nt_type = if ci.isnull {
        PT_NT_IS_NOT_NULL
    } else {
        PT_NT_IS_NULL
    };
    let nt = h.pg(PT_OP_BUILD, nt_type, a, 0, PT_BLD_NULLTEST)?[0];
    if ci.isnull {
        return Ok(nt);
    }
    let ac = h.copy_obj(a)?;
    let cc = h.copy_obj(c_raw)?;
    let neq = h.pg(
        PT_OP_BUILD,
        (ne & 0xFFFF_FFFF) | ((coll & 0xFFFF_FFFF) << 32),
        ac,
        cc,
        PT_BLD_OPCLAUSE,
    )?[0];
    let or_q = h.pg(PT_OP_EXPR, h.list_make2(neq, nt)?, 0, 0, PT_EX_OR_CLAUSE)?[0];
    let _ = h.pg(PT_OP_EXPR, or_q, 0, 0, PT_EX_FIX_OPFUNCIDS)?;
    Ok(or_q)
}

#[derive(Copy, Clone, Debug)]
struct OrEqTerm {
    key: u64,
    val: u64,
    opno: u64,
    inputcollid: u64,
    arrtype: u64,
    val_type: u64,
    val_typmod: i32,
    val_coll: u64,
}

fn extract_or_eq<H: PlanTailHost>(h: &H, n: u64) -> Result<Option<OrEqTerm>, H::Error> {
    if h.tag(n)? != PT_TAG_OP {
        return Ok(None);
    }
    let oi = h.op_info(n)?;
    let opretset = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_OP_FLAGS)?[0] != 0;
    if oi.resulttype != PT_OID_BOOL || opretset || h.list_len(oi.args)? != 2 {
        return Ok(None);
    }
    let l = h.list_nth(oi.args, 0)?;
    let r = h.list_nth(oi.args, 1)?;
    let lt = h.tag(l)?;
    let rt = h.tag(r)?;
    let (key, val, opno) = if rt == PT_TAG_CONST && lt != PT_TAG_CONST {
        (l, r, oi.opno)
    } else if lt == PT_TAG_CONST && rt != PT_TAG_CONST {
        let cm = h.pg(PT_OP_EXPR, oi.opno, 0, 0, PT_EX_OP_META)?[1];
        if cm == PT_OID_INVALID {
            return Ok(None);
        }
        (r, l, cm)
    } else {
        return Ok(None);
    };
    if h.strip_relabel(key, 4)?.0 != PT_TAG_VAR || opno >= PT_OID_FIRST_NORMAL {
        return Ok(None);
    }
    let opfuncid = h.pg(PT_OP_EXPR, opno, 0, 0, PT_EX_OP_META)?[2];
    if opfuncid == PT_OID_INVALID {
        return Ok(None);
    }
    let fstrict = h.pg(PT_OP_EXPR, 0, 0, opfuncid, PT_EX_OP_PROPS)?[3] != 0;
    let fvol = h.pg(PT_OP_EXPR, opfuncid, 0, 0, PT_EX_FUNC_PROPS)?[0];
    if !fstrict || fvol != 1 {
        return Ok(None);
    }
    let kt = h.expr_type_info(key)?.0;
    let op_p = h.pg(PT_OP_EXPR, opno, kt, 0, PT_EX_OP_PROPS)?;
    if op_p[1] == 0 && op_p[2] == 0 {
        return Ok(None);
    }
    let ci = h.const_info(val)?;
    let arrtype = h.pg(PT_OP_EXPR, ci.consttype, 0, 0, PT_EX_FUNC_PROPS)?[3];
    if arrtype == PT_OID_INVALID {
        return Ok(None);
    }
    Ok(Some(OrEqTerm {
        key,
        val,
        opno,
        inputcollid: oi.inputcollid,
        arrtype,
        val_type: ci.consttype,
        val_typmod: ci.consttypmod,
        val_coll: ci.constcollid,
    }))
}

fn same_or_eq_group<H: PlanTailHost>(h: &H, a: &OrEqTerm, b: &OrEqTerm) -> Result<bool, H::Error> {
    if a.opno != b.opno
        || a.inputcollid != b.inputcollid
        || a.val_type != b.val_type
        || a.val_typmod != b.val_typmod
        || a.val_coll != b.val_coll
    {
        return Ok(false);
    }
    h.equal(a.key, b.key)
}

fn flatten_or_terms<H: PlanTailHost>(h: &H, root: u64) -> Result<Vec<u64>, H::Error> {
    let mut stack = vec![root];
    let mut terms = Vec::new();
    while let Some(cur) = stack.pop() {
        if h.tag(cur)? == PT_TAG_BOOL {
            let bi = h.pg(PT_OP_NODE_GET, cur, 0, 0, PT_NG_BOOL)?;
            if bi[0] == PT_BOOL_OR {
                let args = h.list_collect(bi[1])?;
                for &a in args.iter().rev() {
                    stack.push(a);
                }
                continue;
            }
        }
        terms.push(cur);
    }
    Ok(terms)
}

fn normalize_or_clause<H: PlanTailHost>(h: &H, root: u64) -> Result<u64, H::Error> {
    let terms = flatten_or_terms(h, root)?;
    if terms.len() < 2 {
        if terms.len() == 1 {
            let _ = normalize_or_node(h, terms[0])?;
        }
        return Ok(root);
    }
    let mut eqs: Vec<Option<OrEqTerm>> = Vec::with_capacity(terms.len());
    for &t in &terms {
        let e = extract_or_eq(h, t)?;
        if e.is_none() {
            let _ = normalize_or_node(h, t)?;
        }
        eqs.push(e);
    }
    let mut out = Vec::new();
    let mut collapsed = false;
    let mut i = 0usize;
    while i < terms.len() {
        let mut j = i + 1;
        if let Some(ref ei) = eqs[i] {
            while j < terms.len() {
                if let Some(ref ej) = eqs[j]
                    && same_or_eq_group(h, ei, ej)?
                {
                    j += 1;
                    continue;
                }
                break;
            }
        }
        if j - i >= 2
            && let Some(ei) = eqs[i]
        {
            let vals: Vec<u64> = eqs[i..j].iter().filter_map(|o| o.map(|t| t.val)).collect();
            let saop = h.ext(
                PN_EXT_BUILD_SAOP,
                ei.key,
                (ei.opno & 0xFFFF_FFFF) | ((ei.inputcollid & 0xFFFF_FFFF) << 32),
                ei.arrtype,
                0,
                &vals,
                &[],
            )?[0];
            out.push(saop);
            collapsed = true;
        } else {
            out.push(terms[i]);
        }
        i = j;
    }
    if !collapsed {
        return Ok(root);
    }
    if out.len() == 1 {
        return Ok(out[0]);
    }
    let mut ol = 0u64;
    for item in out {
        ol = h.lappend(ol, item)?;
    }
    Ok(h.pg(PT_OP_EXPR, ol, 0, 0, PT_EX_OR_CLAUSE)?[0])
}

fn normalize_or_list<H: PlanTailHost>(h: &H, list: u64) -> Result<(), H::Error> {
    let n = h.list_len(list)?;
    for i in 0..n {
        let cur = h.list_nth(list, i)?;
        let nxt = normalize_or_node(h, cur)?;
        if nxt != cur {
            let _ = h.pg(PT_OP_LIST, list, i as u64, nxt, PT_LS_SET_NTH)?;
        }
    }
    Ok(())
}

fn norm_pair<H: PlanTailHost>(h: &H, n: u64, a: u64, b: u64, set_op: i32) -> Result<(), H::Error> {
    let na = normalize_or_node(h, a)?;
    let nb = normalize_or_node(h, b)?;
    if na != a || nb != b {
        let _ = h.pg(PT_OP_SET, n, na, nb, set_op)?;
    }
    Ok(())
}

fn norm_one<H: PlanTailHost>(
    h: &H,
    n: u64,
    a: u64,
    extra: u64,
    set_op: i32,
) -> Result<(), H::Error> {
    let na = normalize_or_node(h, a)?;
    if na != a {
        let _ = h.pg(PT_OP_SET, n, na, extra, set_op)?;
    }
    Ok(())
}

fn normalize_or_node<H: PlanTailHost>(h: &H, n: u64) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    h.check_interrupts()?;
    match h.tag(n)? {
        PT_TAG_BOOL => {
            let bi = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_BOOL)?;
            if bi[0] == PT_BOOL_OR {
                return normalize_or_clause(h, n);
            }
            normalize_or_list(h, bi[1])?;
        }
        PT_TAG_BOOLTEST => {
            norm_one(
                h,
                n,
                h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_BOOLTEST)?[1],
                0,
                PT_SET_TLE_EXPR,
            )?;
        }
        PT_TAG_LIST => normalize_or_list(h, n)?,
        PT_TAG_FROM => {
            let f = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_FROM)?;
            normalize_or_list(h, f[0])?;
            norm_one(h, n, f[1], 1, PT_SET_JOIN_QUALS)?;
        }
        PT_TAG_JOIN => {
            let j = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_JOIN)?;
            norm_pair(h, n, j[1], j[2], PT_SET_JOIN_LARG)?;
            norm_one(h, n, j[3], 0, PT_SET_JOIN_QUALS)?;
        }
        PT_TAG_TLE => norm_one(h, n, h.tle_info(n)?.expr, 0, PT_SET_TLE_EXPR)?,
        PT_TAG_AGGREF => {
            let a = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_AGGREF)?;
            normalize_or_list(h, a[2])?;
            norm_one(h, n, a[3], 0, PT_SET_AGG_FILTER)?;
        }
        PT_TAG_CASE => {
            let c = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_CASE)?;
            normalize_or_list(h, c[1])?;
            norm_pair(h, n, c[0], c[2], PT_SET_TLE_EXPR)?;
        }
        PT_TAG_CASEWHEN => {
            let c = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_CASEWHEN)?;
            norm_pair(h, n, c[0], c[1], PT_SET_TLE_EXPR)?;
        }
        PT_TAG_COALESCE => normalize_or_list(h, h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_ARGS)?[0])?,
        PT_TAG_OP => normalize_or_list(h, h.op_info(n)?.args)?,
        PT_TAG_FUNC => normalize_or_list(h, h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_FUNC)?[3])?,
        PT_TAG_SUBLINK => {
            let s = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_SUBLINK)?;
            let nt = normalize_or_node(h, s[1])?;
            if nt != s[1] {
                let _ = h.pg(PT_OP_SET, n, s[2], nt, PT_SET_SL_FIELDS)?;
            }
            if s[2] != 0 && h.tag(s[2])? == PT_TAG_QUERY {
                normalize_or_query(h, s[2])?;
            }
        }
        PT_TAG_QUERY => normalize_or_query(h, n)?,
        _ => {}
    }
    Ok(n)
}

fn normalize_or_query<H: PlanTailHost>(h: &H, q: u64) -> Result<(), H::Error> {
    if q == 0 {
        return Ok(());
    }
    h.check_interrupts()?;
    let qi = h.query_info(q)?;
    let ctes = h.query_part(q, 3)?[0];
    for cte in h.list_collect(ctes)? {
        let cq = h.pg(PT_OP_NODE_GET, cte, 0, 0, PT_NG_CTE)?[1];
        if cq != 0 && h.tag(cq)? == PT_TAG_QUERY {
            normalize_or_query(h, cq)?;
        }
    }
    for rte in h.list_collect(qi.rtable)? {
        if h.rte_info(rte)?.kind() == PT_RK_SUBQUERY {
            let sq = h.rte_part(rte, 1)?[0];
            if sq != 0 {
                normalize_or_query(h, sq)?;
            }
        }
    }
    if qi.jointree != 0 {
        let _ = normalize_or_node(h, qi.jointree)?;
    }
    let hav = h.query_part(q, 1)?[2];
    let nhav = normalize_or_node(h, hav)?;
    if nhav != hav {
        let _ = h.pg(PT_OP_SET, q, nhav, 0, PT_SET_Q_HAVING)?;
    }
    normalize_or_list(h, qi.target_list)?;
    Ok(())
}

/// Entrypoint for `sift_agg_normalize_or_membership`.
pub fn run_normalize_or_membership<H: PlanTailHost>(h: &H, q: u64) -> Result<(), H::Error> {
    normalize_or_query(h, q)
}
