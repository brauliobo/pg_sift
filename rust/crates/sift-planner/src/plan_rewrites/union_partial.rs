//! Safe-Rust rewrite engine for `src/agg/plan/union_partial.c`:
//! rewrites an aggregate (or `SELECT DISTINCT`) over a `UNION ALL` subquery or
//! single-ref CTE into partial aggregates pushed into each arm and combined above.

use sift_abi::pg::BOOLOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::VARCHAROID;
use std::collections::{BTreeSet, HashSet};

use super::{
    BR_CATALOG, BR_MAKE_EXPR, BR_NODE_META, BR_READ_NODE, BR_WALK_COLLECT, DATEOID, FN_NUMERIC_DIV,
    NT_CONST, NT_REF, NT_VAR, PlanHost, PlanHostOps, QF_HAS_AGGS, QF_HAS_CTES, QF_HAS_DISTINCT,
    QF_HAS_GROUP, QF_HAS_GSETS, QF_HAS_HAVING, QF_HAS_LIMIT, QF_HAS_OFFSET, QF_HAS_ROWMARKS,
    QF_HAS_SETOPS, QF_HAS_SORT, QF_HAS_SRFS, QF_HAS_SUBLINKS, QF_HAS_WINDOW, QF_ONE_FROM_REF,
    QF_SELECT, RTE_F_LATERAL, RTE_F_SEC_BARRIER, RTE_F_SELF_REF, RTE_K_CTE, RTE_K_SUBQUERY,
};

/// Module-local extension opcodes handled by `src/agg/plan/union_partial.c`.
pub(crate) const UP_Q_CLAUSES: u32 = 100;
pub(crate) const UP_COLLECT_ARMS: u32 = 101;
pub(crate) const UP_SGC_KEY: u32 = 102;
pub(crate) const UP_SET_COMBINE_INFO: u32 = 103;
pub(crate) const UP_KEY_IN_ALL_SETS: u32 = 105;
pub(crate) const UP_AGG_INFO: u32 = 107;
pub(crate) const UP_HAS_CTE_REF: u32 = 110;
pub(crate) const UP_CTE_CHECK: u32 = 111;
pub(crate) const UP_PART_OF: u32 = 112;
pub(crate) const UP_BUILD_COMBINED: u32 = 113;
pub(crate) const UP_APPLY_COMBINED: u32 = 114;
pub(crate) const UP_INLINE_CTE: u32 = 115;
pub(crate) const UP_SET_COMBINE_SET_COLS: u32 = 116;
pub(crate) const UP_FINISH_REWRITE: u32 = 117;

/// Partial-aggregation strategy for a single `Aggref`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum PartialKind {
    None = 0,
    Sum = 1,
    Same = 2,
    Avg = 3,
    Distinct = 4,
}

#[derive(Eq, PartialEq, Hash, Debug)]
enum ConstKey {
    Int(i64),
    Bytes(Vec<u8>),
}

/// Decoded `Aggref` metadata for [`classify_partial_agg`].
#[derive(Copy, Clone, Debug)]
pub struct AggMeta<'a> {
    pub name: &'a str,
    pub arg_type: u32,
    pub n_arg_types: usize,
    pub n_args: usize,
    pub n_distinct: usize,
    pub normal_catalog_ok: bool,
    pub has_filter: bool,
}

/// Pure classifier matching `partial_kind()` in `union_partial.c`.
pub fn classify_partial_agg(disjoint: bool, has_gsets: bool, a: AggMeta<'_>) -> PartialKind {
    if !a.normal_catalog_ok || a.name.is_empty() {
        return PartialKind::None;
    }
    let exact_arg = matches!(a.arg_type, INT2OID | INT4OID | INT8OID | NUMERICOID);
    let is_count = a.name == "count";
    let is_exact_sum = a.name == "sum" && a.n_arg_types == 1 && exact_arg;
    let is_minmax = a.name == "min" || a.name == "max";
    let is_exact_avg = a.name == "avg" && a.n_arg_types == 1 && exact_arg;

    if a.n_distinct > 0 {
        if disjoint {
            if is_count || is_exact_sum {
                return PartialKind::Sum;
            }
            if is_minmax {
                return PartialKind::Same;
            }
            if is_exact_avg {
                return PartialKind::Avg;
            }
        }
        if a.n_distinct == 1 && (is_count || is_exact_sum) && !a.has_filter && a.n_args == 1 {
            return PartialKind::Distinct;
        }
        return PartialKind::None;
    }
    if is_minmax {
        return PartialKind::Same;
    }
    if is_count
        || is_exact_sum
        || (disjoint
            && a.name == "sum"
            && a.n_arg_types == 1
            && matches!(a.arg_type, FLOAT4OID | FLOAT8OID))
    {
        return PartialKind::Sum;
    }
    if is_exact_avg {
        return PartialKind::Avg;
    }
    if disjoint && !has_gsets && a.name == "avg" && a.n_arg_types == 1 && a.arg_type == FLOAT8OID {
        return PartialKind::Same;
    }
    PartialKind::None
}

/// Returns whether a column type is eligible as a constant arm discriminator.
pub fn is_const_key_scalar(typid: u32) -> bool {
    matches!(typid, INT2OID | INT4OID | INT8OID | BOOLOID | DATEOID)
}

fn arm_output_exprs<H: PlanHost>(
    host: &H,
    setop_rtable: u64,
    arm_ref: u64,
) -> Result<Vec<u64>, H::Error> {
    let rti = host.ref_rtindex(arm_ref)?;
    let Some((_, rte)) = host.fetch_rte(setop_rtable, rti)? else {
        return Ok(Vec::new());
    };
    let sub = rte.payload;
    let tlist = host.query_head(sub)?.tlist;
    let n = host.len_of(tlist)?;
    let mut cols = Vec::with_capacity(n);
    for i in 0..n {
        let tle = host.tle_head(host.nth_ptr(tlist, i)?)?;
        if !tle.resjunk {
            cols.push(tle.expr);
        }
    }
    Ok(cols)
}

fn discriminates<H: PlanHost>(
    host: &H,
    setop_rtable: u64,
    arms: &[u64],
    col_types: u64,
    col_colls: u64,
    attno: i16,
) -> Result<bool, H::Error> {
    if attno <= 0 {
        return Ok(false);
    }
    let idx = (attno - 1) as usize;
    let typid = host.nth_oid(col_types, idx)?;
    let collid = host.nth_oid(col_colls, idx)?;
    let type_ok = if is_const_key_scalar(typid) {
        true
    } else if matches!(typid, TEXTOID | VARCHAROID) {
        host.br0(BR_CATALOG, u64::from(collid), 4, 0)?[0] != 0
    } else {
        false
    };
    if !type_ok {
        return Ok(false);
    }
    let mut seen = HashSet::with_capacity(arms.len());
    let mut buf = [0u8; 256];
    for &arm_ref in arms {
        let cols = arm_output_exprs(host, setop_rtable, arm_ref)?;
        let Some(&k) = cols.get(idx) else {
            return Ok(false);
        };
        if host.node_tag(k)? != NT_CONST {
            return Ok(false);
        }
        let ch = host.const_head(k)?;
        if ch.is_null || ch.typid != typid {
            return Ok(false);
        }
        let key = if matches!(typid, TEXTOID | VARCHAROID) {
            let r = host.br(BR_READ_NODE, k, 6, 0, &[], &[], &mut buf)?;
            let blen = r[1] as usize;
            if blen <= buf.len() {
                ConstKey::Bytes(buf[..blen].to_vec())
            } else {
                let mut big = vec![0u8; blen];
                let _ = host.br(BR_READ_NODE, k, 6, 0, &[], &[], &mut big)?;
                ConstKey::Bytes(big)
            }
        } else {
            let v = match typid {
                INT2OID => i64::from(ch.datum as i16),
                INT4OID | DATEOID => i64::from(ch.datum as i32),
                BOOLOID => i64::from((ch.datum & 0xFF) != 0),
                _ => ch.datum as i64,
            };
            ConstKey::Int(v)
        };
        if !seen.insert(key) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn collect_reads<H: PlanHost>(
    host: &H,
    node: u64,
    rti: u32,
    read: &mut BTreeSet<i16>,
) -> Result<bool, H::Error> {
    if node == 0 {
        return Ok(true);
    }
    let vars = host.br0(BR_WALK_COLLECT, node, 2, 0)?[0];
    let n = host.len_of(vars)?;
    let mut ok = true;
    for i in 0..n {
        let v = host.var_head(host.nth_ptr(vars, i)?)?;
        if v.levelsup != 0 || v.varno != rti || v.attno <= 0 {
            ok = false;
            break;
        }
        read.insert(v.attno);
    }
    host.drop_list(vars)?;
    Ok(ok)
}

fn read_agg_kind<H: PlanHost>(
    host: &H,
    agg: u64,
    disjoint: bool,
    has_gsets: bool,
) -> Result<(PartialKind, u64), H::Error> {
    let mut name_buf = [0u8; 64];
    let r = host.br(BR_READ_NODE, agg, 0, 0, &[], &[], &mut name_buf)?;
    let flags = r[1];
    let nlen = (name_buf[0] as usize).min(name_buf.len() - 1);
    let name = core::str::from_utf8(&name_buf[1..1 + nlen]).unwrap_or("");
    let ok = (flags & 1) != 0
        && (flags & 2) != 0
        && (flags & 8) == 0
        && (flags & 16) == 0
        && (flags & 32) != 0
        && (flags & 128) == 0;
    let extra = host.ext0(UP_AGG_INFO, agg, 0, 0)?;
    let meta = AggMeta {
        name,
        arg_type: (r[0] >> 32) as u32,
        n_arg_types: extra[0] as usize,
        n_args: host.len_of(r[3])?,
        n_distinct: extra[1] as usize,
        normal_catalog_ok: ok,
        has_filter: (flags & 64) != 0,
    };
    let arg0 = if meta.n_args > 0 {
        host.tle_head(host.nth_ptr(r[3], 0)?)?.expr
    } else {
        0
    };
    Ok((classify_partial_agg(disjoint, has_gsets, meta), arg0))
}

fn set_grouped_columns<H: PlanHost>(host: &H, node: u64, cols_list: u64) -> Result<(), H::Error> {
    if node == 0 || host.node_tag(node)? == NT_REF {
        return Ok(());
    }
    let (left, right) = host.set_children(node)?;
    set_grouped_columns(host, left, cols_list)?;
    set_grouped_columns(host, right, cols_list)?;
    let _ = host.ext0(UP_SET_COMBINE_SET_COLS, node, cols_list, 0)?;
    Ok(())
}

fn rewrite_level<H: PlanHost>(host: &H, q: u64) -> Result<bool, H::Error> {
    let qh = host.query_head(q)?;
    let bad_flags = QF_HAS_SUBLINKS | QF_HAS_SRFS | QF_HAS_ROWMARKS | QF_HAS_WINDOW | QF_HAS_SETOPS;
    if (qh.flags & QF_SELECT) == 0
        || (qh.flags & bad_flags) != 0
        || (qh.flags & QF_ONE_FROM_REF) == 0
    {
        return Ok(false);
    }
    let qcl = host.ext0(UP_Q_CLAUSES, q, 0, 0)?;
    let has_distinct_on = (qcl[0] & 1) != 0;
    if has_distinct_on {
        return Ok(false);
    }
    let distinct_clause = qcl[1];
    let group_clause = qcl[2];
    let has_aggs = (qh.flags & QF_HAS_AGGS) != 0;
    let has_gsets = (qh.flags & QF_HAS_GSETS) != 0;
    let has_having = (qh.flags & QF_HAS_HAVING) != 0;
    let distinct = (qh.flags & QF_HAS_DISTINCT) != 0
        && !has_aggs
        && (qh.flags & QF_HAS_GROUP) == 0
        && !has_gsets
        && !has_having;
    if !distinct && ((!has_aggs && group_clause == 0) || distinct_clause != 0) {
        return Ok(false);
    }

    let (fromlist, where_qual) = host.jointree_from_fields(qh.jointree)?;
    let from0 = host.nth_ptr(fromlist, 0)?;
    let rti = host.ref_rtindex(from0)?;
    let Some((rte_ptr, rte)) = host.fetch_rte(qh.rtable, rti)? else {
        return Ok(false);
    };
    if (rte.flags & (RTE_F_LATERAL | RTE_F_SEC_BARRIER)) != 0 {
        return Ok(false);
    }

    let qt = host.query_tail(q)?;
    let mut cte_ptr = 0u64;
    let mut setop = 0u64;
    if rte.kind == RTE_K_SUBQUERY {
        setop = rte.payload;
    } else if rte.kind == RTE_K_CTE && (rte.flags & RTE_F_SELF_REF) == 0 && rte.ctelevelsup == 0 {
        let nctes = host.len_of(qt.ctes)?;
        for i in 0..nctes {
            let c = host.nth_ptr(qt.ctes, i)?;
            if host.cte_matches(c, rte_ptr)? {
                let chk = host.ext0(UP_CTE_CHECK, c, 0, 0)?;
                if chk[0] != 0 {
                    cte_ptr = c;
                    setop = chk[1];
                }
                break;
            }
        }
        if setop == 0 || host.ext0(UP_HAS_CTE_REF, setop, 0, 0)?[0] != 0 {
            return Ok(false);
        }
    } else {
        return Ok(false);
    }

    let sh = host.query_head(setop)?;
    let st = host.query_tail(setop)?;
    let bad_setop = QF_HAS_SORT | QF_HAS_LIMIT | QF_HAS_OFFSET | QF_HAS_ROWMARKS | QF_HAS_CTES;
    if (sh.flags & QF_HAS_SETOPS) == 0 || (sh.flags & bad_setop) != 0 {
        return Ok(false);
    }
    let ar = host.ext0(UP_COLLECT_ARMS, setop, 0, 0)?;
    if ar[0] == 0 {
        return Ok(false);
    }
    let mut arms_list = ar[1];
    let n_arms = host.len_of(arms_list)?;
    let mut arms = Vec::with_capacity(n_arms);
    for i in 0..n_arms {
        arms.push(host.nth_ptr(arms_list, i)?);
    }

    let clauses = if distinct {
        distinct_clause
    } else {
        group_clause
    };
    let n_clauses = host.len_of(clauses)?;
    let mut keys = Vec::with_capacity(n_clauses);
    let mut key_refs = Vec::with_capacity(n_clauses);
    for i in 0..n_clauses {
        let sgc = host.nth_ptr(clauses, i)?;
        let kr = host.ext0(UP_SGC_KEY, q, sgc, 0)?;
        keys.push(kr[0]);
        key_refs.push(kr[1] as u32);
    }

    let si = host.ext0(UP_SET_COMBINE_INFO, st.setops, 0, 0)?;
    let (col_types, col_colls, n_setop_cols) = (si[0], si[2], si[3] as usize);

    let mut disjoint = false;
    for (&k, &sgref) in keys.iter().zip(key_refs.iter()) {
        if host.node_tag(k)? == NT_VAR {
            let v = host.var_head(k)?;
            if v.levelsup == 0
                && v.varno == rti
                && v.attno > 0
                && discriminates(host, sh.rtable, &arms, col_types, col_colls, v.attno)?
                && host.ext0(UP_KEY_IN_ALL_SETS, q, u64::from(sgref), 0)?[0] != 0
            {
                disjoint = true;
                break;
            }
        }
    }

    let mut aggs: Vec<u64> = Vec::new();
    let mut agg_kinds: Vec<PartialKind> = Vec::new();
    let mut dist_expr: u64 = 0;
    for src in [qh.tlist, qt.having] {
        if src == 0 {
            continue;
        }
        let found = host.br0(BR_WALK_COLLECT, src, 1, 0)?[0];
        let nf = host.len_of(found)?;
        for i in 0..nf {
            let a = host.nth_ptr(found, i)?;
            let (kind, arg0) = read_agg_kind(host, a, disjoint, has_gsets)?;
            if kind == PartialKind::None {
                host.drop_list(found)?;
                return Ok(false);
            }
            if kind == PartialKind::Distinct {
                if dist_expr == 0 {
                    dist_expr = arg0;
                } else if !host.nodes_equal(dist_expr, arg0)? {
                    host.drop_list(found)?;
                    return Ok(false);
                }
            }
            let mut dup = false;
            for &prev in &aggs {
                if host.nodes_equal(prev, a)? {
                    dup = true;
                    break;
                }
            }
            if !dup {
                aggs.push(a);
                agg_kinds.push(kind);
            }
        }
        host.drop_list(found)?;
    }

    let mut read = BTreeSet::new();
    for &a in &aggs {
        if !collect_reads(host, a, rti, &mut read)? || host.is_volatile(a)? {
            return Ok(false);
        }
    }
    for &k in &keys {
        if !collect_reads(host, k, rti, &mut read)? || host.is_volatile(k)? {
            return Ok(false);
        }
    }
    if dist_expr != 0
        && (!collect_reads(host, dist_expr, rti, &mut read)? || host.is_volatile(dist_expr)?)
    {
        return Ok(false);
    }
    if where_qual != 0
        && (!collect_reads(host, where_qual, rti, &mut read)? || host.is_volatile(where_qual)?)
    {
        return Ok(false);
    }

    for &arm_ref in &arms {
        let cols = arm_output_exprs(host, sh.rtable, arm_ref)?;
        if cols.len() != n_setop_cols {
            return Ok(false);
        }
        for &c in &read {
            let Some(&e) = cols.get((c - 1) as usize) else {
                return Ok(false);
            };
            let meta = host.br0(BR_NODE_META, e, 0, 0)?;
            let etype = meta[0] as u32;
            let ecoll = meta[2] as u32;
            let want_type = host.nth_oid(col_types, (c - 1) as usize)?;
            let want_coll = host.nth_oid(col_colls, (c - 1) as usize)?;
            if etype != want_type
                || (ecoll != want_coll && ecoll != 0 && want_coll != 0)
                || host.is_volatile(e)?
                || host.has_sublink(e)?
            {
                return Ok(false);
            }
        }
    }

    let mut parts: Vec<u64> = Vec::new();
    let mut part_at: Vec<i32> = Vec::with_capacity(aggs.len());
    for (&a, &kind) in aggs.iter().zip(agg_kinds.iter()) {
        if kind == PartialKind::Distinct {
            part_at.push(-1);
        } else if kind == PartialKind::Avg {
            part_at.push(parts.len() as i32);
            parts.push(host.ext0(UP_PART_OF, a, 0, 0)?[0]);
            parts.push(host.ext0(UP_PART_OF, a, 0, 1)?[0]);
        } else {
            part_at.push(parts.len() as i32);
            parts.push(a);
        }
    }

    let nkeycols = keys.len() + usize::from(dist_expr != 0);
    let mut keys_list = 0u64;
    for &k in &keys {
        keys_list = host.push_ptr(keys_list, k)?;
    }
    let mut aggs_list = 0u64;
    let mut comb_list = 0u64;
    for (idx, (&a, &kind)) in aggs.iter().zip(agg_kinds.iter()).enumerate() {
        let at = part_at[idx];
        let attno = if at >= 0 {
            (nkeycols + at as usize + 1) as i32
        } else {
            0
        };
        let comb = match kind {
            PartialKind::Distinct => {
                let dm = host.br0(BR_NODE_META, dist_expr, 0, 0)?;
                let v = host.br(
                    BR_MAKE_EXPR,
                    0,
                    0,
                    0,
                    &[dm[0], dm[2]],
                    &[rti as i32, (keys.len() + 1) as i32, dm[1] as i32, 0],
                    &mut [],
                )?[0];
                host.ext0(UP_BUILD_COMBINED, a, v, 0)?[0]
            }
            PartialKind::Avg => {
                let s0 = host.ext0(UP_BUILD_COMBINED, parts[at as usize], u64::from(rti), attno)?;
                let s1 = host.ext0(
                    UP_BUILD_COMBINED,
                    parts[at as usize + 1],
                    u64::from(rti),
                    attno + 1,
                )?;
                host.br(
                    BR_MAKE_EXPR,
                    0,
                    4,
                    0,
                    &[
                        u64::from(FN_NUMERIC_DIV),
                        u64::from(NUMERICOID),
                        s0[0],
                        s1[0],
                    ],
                    &[],
                    &mut [],
                )?[0]
            }
            PartialKind::Same => host.ext0(UP_BUILD_COMBINED, a, u64::from(rti), -attno)?[0],
            PartialKind::Sum => {
                let ov = host.ext0(UP_BUILD_COMBINED, a, u64::from(rti), attno)?;
                let atype = host.br0(BR_NODE_META, a, 0, 0)?[0];
                let coerced = host.br(BR_MAKE_EXPR, ov[0], 7, 1, &[atype], &[-1], &mut [])?[0];
                if ov[1] != 0 {
                    let z = host.br0(BR_MAKE_EXPR, 0, 1, 1)?[0];
                    host.br(BR_MAKE_EXPR, coerced, 2, 0, &[z], &[], &mut [])?[0]
                } else {
                    coerced
                }
            }
            PartialKind::None => 0,
        };
        aggs_list = host.push_ptr(aggs_list, a)?;
        comb_list = host.push_ptr(comb_list, comb)?;
    }

    let app = host.ext(
        UP_APPLY_COMBINED,
        q,
        u64::from(rti),
        0,
        &[keys_list, aggs_list, comb_list],
        &[],
        &mut [],
    )?;
    if app[0] == 0 {
        return Ok(false);
    }
    let (new_tlist, new_having, new_grouped) = (app[1], app[2], app[3]);

    if cte_ptr != 0 {
        let inl = host.ext0(UP_INLINE_CTE, q, cte_ptr, rti as i32)?;
        setop = inl[0];
        arms_list = inl[1];
    }

    let mut parts_list = 0u64;
    for &pt in &parts {
        parts_list = host.push_ptr(parts_list, pt)?;
    }
    let mut cols_list = 0u64;
    for &k in &keys {
        cols_list = host.push_ptr(cols_list, k)?;
    }
    if dist_expr != 0 {
        cols_list = host.push_ptr(cols_list, dist_expr)?;
    }
    for &pt in &parts {
        cols_list = host.push_ptr(cols_list, pt)?;
    }
    let setop_stmt = host.query_tail(setop)?.setops;
    set_grouped_columns(host, setop_stmt, cols_list)?;

    let fin = [
        u64::from(rti),
        arms_list,
        keys_list,
        dist_expr,
        parts_list,
        cols_list,
        new_tlist,
        new_having,
        new_grouped,
    ];
    let _ = host.ext(
        UP_FINISH_REWRITE,
        q,
        setop,
        i32::from(distinct),
        &fin,
        &[],
        &mut [],
    )?;
    Ok(true)
}

fn walk_queries<H: PlanHost>(host: &H, q: u64) -> Result<bool, H::Error> {
    if q == 0 {
        return Ok(false);
    }
    let mut found = rewrite_level(host, q)?;
    let children = host.br0(BR_WALK_COLLECT, q, 0, 0)?[0];
    let n = host.len_of(children)?;
    for i in 0..n {
        let child = host.nth_ptr(children, i)?;
        found |= walk_queries(host, child)?;
    }
    host.drop_list(children)?;
    Ok(found)
}

/// Top-level safe-Rust entry point for `sift_agg_union_partials`.
pub(crate) fn run_union_partials<H: PlanHost>(host: &H, q: u64) -> Result<bool, H::Error> {
    if q == 0 || (host.query_head(q)?.flags & QF_SELECT) == 0 {
        return Ok(false);
    }
    walk_queries(host, q)
}
