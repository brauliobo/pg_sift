//! Safe-Rust rewrite engine for `src/agg/plan/left_partials.c`:
//! pushes partial aggregation into the nullable subquery/CTE of a `LEFT JOIN`
//! when the outer query groups by the join key(s) and aggregates only the right side.

use super::{
    BR_CATALOG, BR_MAKE_EXPR, BR_NODE_META, FN_AVG_FLOAT4, FN_AVG_FLOAT8, FN_COUNT_ANY,
    FN_COUNT_STAR, FN_INT8_NUMERIC, FN_MAX_FLOAT8, FN_MIN_INT8, FN_SUM_INT2, FN_SUM_INT4,
    FN_SUM_INT8, FN_SUM_NUMERIC, NT_CONST, NT_REF, NT_VAR, OP_CTE, PlanHost, PlanHostOps,
    QF_HAS_AGGS, QF_HAS_CTES, QF_HAS_DISTINCT, QF_HAS_GROUP, QF_HAS_GSETS, QF_HAS_HAVING,
    QF_HAS_LIMIT, QF_HAS_MOD_CTE, QF_HAS_OFFSET, QF_HAS_ROWMARKS, QF_HAS_SETOPS, QF_HAS_SORT,
    QF_HAS_SRFS, QF_HAS_SUBLINKS, QF_HAS_WINDOW, QF_ONE_FROM_JOIN, QF_SELECT, RTE_F_HAS_SEC,
    RTE_F_LATERAL, RTE_F_SEC_BARRIER, RTE_F_SELF_REF, RTE_K_CTE, RTE_K_RELATION, RTE_K_SUBQUERY,
    RTE_K_VALUES,
};
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;

/// Module-local extension opcodes handled by `src/agg/plan/left_partials.c`.
pub const LP_GROUP_CLAUSES: u32 = 300;
pub const LP_UNGROUP_SGC: u32 = 301;
pub const LP_JOIN_MERGED: u32 = 302;
pub const LP_SUB_MAY_RAISE: u32 = 303;
pub const LP_HAS_VAR_SPEC: u32 = 304;
pub const LP_DEEP_SUB: u32 = 305;
pub const LP_KEY_TIE_OK: u32 = 306;
pub const LP_SCAN_AGGS: u32 = 307;
pub const LP_AGG_INFO: u32 = 308;
pub const LP_RTE_REL_INFO: u32 = 309;
pub const LP_UNIQUE_LEFT: u32 = 310;
pub const LP_CTE_ELIGIBLE: u32 = 311;
pub const LP_APPLY_REWRITE: u32 = 312;

/// Partial aggregate rewrite mode (`PartKind` in `left_partials.c`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum LeftPartKind {
    Rows = 0,
    Add = 1,
    One = 2,
    Distinct = 3,
    Avg = 4,
    Mean = 5,
}

/// Decoded `Aggref` info for [`classify_left_agg`].
#[derive(Copy, Clone, Debug)]
pub struct LeftAggMeta<'a> {
    pub fnoid: u32,
    pub name: &'a str,
    pub arg_type: u32,
    pub has_filter: bool,
    pub has_distinct: bool,
    pub normal_catalog_ok: bool,
}

/// Pure classifier matching `part_kind()` in `left_partials.c`.
pub fn classify_left_agg(a: LeftAggMeta<'_>) -> Option<(LeftPartKind, bool, bool)> {
    if !a.normal_catalog_ok || a.name.is_empty() {
        return None;
    }
    let number = matches!(a.arg_type, INT2OID | INT4OID | INT8OID | NUMERICOID);
    if a.fnoid == FN_COUNT_STAR {
        return Some((
            if a.has_filter {
                LeftPartKind::Add
            } else {
                LeftPartKind::Rows
            },
            false,
            false,
        ));
    }
    if a.fnoid == FN_COUNT_ANY {
        return Some((
            if a.has_distinct {
                LeftPartKind::Distinct
            } else {
                LeftPartKind::Add
            },
            false,
            false,
        ));
    }
    if a.name == "min" || a.name == "max" {
        return Some((LeftPartKind::One, false, false));
    }
    if a.name == "sum" && !a.has_distinct && number {
        return Some((LeftPartKind::Add, false, false));
    }
    if a.name == "avg" && !a.has_distinct && number {
        return Some((LeftPartKind::Avg, false, false));
    }
    if a.fnoid == FN_AVG_FLOAT8 || a.fnoid == FN_AVG_FLOAT4 {
        return Some((LeftPartKind::Mean, true, !a.has_distinct));
    }
    None
}

fn pullable_sub<H: PlanHost>(host: &H, s: u64) -> Result<bool, H::Error> {
    if s == 0 {
        return Ok(false);
    }
    let sh = host.query_head(s)?;
    let bad = QF_HAS_AGGS
        | QF_HAS_GROUP
        | QF_HAS_GSETS
        | QF_HAS_HAVING
        | QF_HAS_WINDOW
        | QF_HAS_SRFS
        | QF_HAS_DISTINCT
        | QF_HAS_LIMIT
        | QF_HAS_OFFSET
        | QF_HAS_SETOPS
        | QF_HAS_ROWMARKS
        | QF_HAS_MOD_CTE;
    Ok((sh.flags & QF_SELECT) != 0 && (sh.flags & bad) == 0 && !host.is_volatile(s)?)
}

fn deep_may_raise<H: PlanHost>(host: &H, q: u64, n: u64) -> Result<bool, H::Error> {
    let e = host.ext0(LP_DEEP_SUB, q, n, 0)?[0];
    Ok(e == 0 || host.may_raise(e)?)
}

fn null_with_r<H: PlanHost>(host: &H, q: u64, rti: u32, n: u64) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(true);
    }
    if host.is_nonstrict(n)? {
        return Ok(false);
    }
    let deep = host.ext0(LP_DEEP_SUB, q, n, 0)?[0];
    if deep == 0 || host.is_nonstrict(deep)? {
        return Ok(false);
    }
    let rels = host.pull_varnos(n)?;
    let has = host.bms_member(rels, rti as i32)?;
    host.drop_bms(rels)?;
    Ok(has)
}

fn unmovable<H: PlanHost>(host: &H, n: u64, rti: u32) -> Result<bool, H::Error> {
    Ok(host.is_volatile(n)? || host.ext0(LP_HAS_VAR_SPEC, n, u64::from(rti), 0)?[0] != 0)
}

fn values_list<H: PlanHost>(host: &H, rte_ptr: u64) -> Result<bool, H::Error> {
    let rte = host.rte_head(rte_ptr)?;
    if rte.kind != RTE_K_SUBQUERY || (rte.flags & RTE_F_LATERAL) != 0 || rte.payload == 0 {
        return Ok(false);
    }
    let s = rte.payload;
    let sh = host.query_head(s)?;
    if (sh.flags & (QF_HAS_SUBLINKS | QF_HAS_CTES)) != 0 || host.len_of(sh.rtable)? != 1 {
        return Ok(false);
    }
    let r0 = host.rte_head(host.nth_ptr(sh.rtable, 0)?)?;
    Ok(r0.kind == RTE_K_VALUES && !host.is_volatile(s)?)
}

fn mk_r_col<H: PlanHost>(
    host: &H,
    rti: u32,
    jrti: u32,
    at: i32,
    typid: u32,
    typmod: i32,
    coll: u32,
) -> Result<u64, H::Error> {
    Ok(host.br(
        BR_MAKE_EXPR,
        0,
        0,
        jrti as i32,
        &[u64::from(typid), u64::from(coll)],
        &[rti as i32, at, typmod, 0],
        &mut [],
    )?[0])
}

fn mk_lp_agg<H: PlanHost>(
    host: &H,
    fnoid: u32,
    rettype: u32,
    arg: u64,
    filter: u64,
) -> Result<u64, H::Error> {
    Ok(host.ext(
        LP_APPLY_REWRITE,
        arg,
        filter,
        2,
        &[u64::from(fnoid), u64::from(rettype)],
        &[],
        &mut [],
    )?[0])
}

fn mk_lp_sum<H: PlanHost>(host: &H, col: u64) -> Result<u64, H::Error> {
    if host.br0(BR_NODE_META, col, 0, 0)?[0] as u32 == INT8OID {
        let s = mk_lp_agg(host, FN_SUM_INT8, NUMERICOID, col, 0)?;
        Ok(host.br(
            BR_MAKE_EXPR,
            0,
            4,
            0,
            &[u64::from(FN_INT8_NUMERIC), u64::from(INT8OID), s],
            &[],
            &mut [],
        )?[0])
    } else {
        mk_lp_agg(host, FN_SUM_NUMERIC, NUMERICOID, col, 0)
    }
}

fn mk_lp_coalesce<H: PlanHost>(host: &H, e: u64, cval: i64) -> Result<u64, H::Error> {
    let k = host.br0(BR_MAKE_EXPR, cval as u64, 1, 1)?[0];
    Ok(host.br(BR_MAKE_EXPR, e, 2, 0, &[k], &[], &mut [])?[0])
}

fn add_part_col<H: PlanHost>(
    host: &H,
    parts: &mut Vec<u64>,
    base_at: usize,
    rti: u32,
    jrti: u32,
    part_agg: u64,
) -> Result<u64, H::Error> {
    let mut pos = None;
    for (idx, &have) in parts.iter().enumerate() {
        if host.nodes_equal(have, part_agg)? {
            pos = Some(idx);
            break;
        }
    }
    let idx = match pos {
        Some(i) => i,
        None => {
            parts.push(part_agg);
            parts.len() - 1
        }
    };
    let meta = host.br0(BR_NODE_META, part_agg, 0, 0)?;
    mk_r_col(
        host,
        rti,
        jrti,
        (base_at + idx + 1) as i32,
        meta[0] as u32,
        -1,
        meta[2] as u32,
    )
}

fn check_values_unique<H: PlanHost>(
    host: &H,
    l_ptr: u64,
    lv_ptr: u64,
    tie_ptr: u64,
) -> Result<bool, H::Error> {
    let s = host.rte_head(l_ptr)?.payload;
    let sh = host.query_head(s)?;
    let bad =
        QF_HAS_AGGS | QF_HAS_GROUP | QF_HAS_HAVING | QF_HAS_DISTINCT | QF_HAS_LIMIT | QF_HAS_OFFSET;
    if sh.jointree == 0 || (sh.flags & bad) != 0 || host.len_of(sh.rtable)? != 1 {
        return Ok(false);
    }
    if host.jointree_from_fields(sh.jointree)?.1 != 0 {
        return Ok(false);
    }
    let vrte = host.rte_head(host.nth_ptr(sh.rtable, 0)?)?;
    if vrte.kind != RTE_K_VALUES {
        return Ok(false);
    }
    let vals = vrte.payload;
    let nrows = host.len_of(vals)?;
    if nrows > 256 {
        return Ok(false);
    }
    let lvh = host.var_head(lv_ptr)?;
    let lv_type = host.br0(BR_NODE_META, lv_ptr, 0, 0)?[0] as u32;
    let te = host.pg(
        super::OP_EXPR,
        sh.tlist,
        lvh.attno as u64,
        super::EX_OP_GET_TLE,
    )?[0];
    if te == 0 {
        return Ok(false);
    }
    let te_expr = host.tle_head(te)?.expr;
    let is_relabel = host.node_tag(te_expr)? == super::NT_RELABEL;
    let vptr = host.br0(BR_NODE_META, te_expr, 15, 0)?[0];
    if vptr == 0 || host.node_tag(vptr)? != NT_VAR {
        return Ok(false);
    }
    let vh = host.var_head(vptr)?;
    if vh.varno != 1 || vh.levelsup != 0 || vh.attno < 1 {
        return Ok(false);
    }
    let v_type = host.br0(BR_NODE_META, vptr, 0, 0)?[0] as u32;
    let opf = host.op_fields(tie_ptr)?;
    let eqfn = host.br0(BR_CATALOG, opf[1], 1, 0)?[0];
    let mut seen: Vec<u64> = Vec::with_capacity(nrows);
    for r in 0..nrows {
        let row = host.nth_ptr(vals, r)?;
        let cell = host.br0(
            BR_NODE_META,
            host.nth_ptr(row, (vh.attno - 1) as usize)?,
            15,
            0,
        )?[0];
        if cell == 0 || host.node_tag(cell)? != NT_CONST {
            return Ok(false);
        }
        let ch = host.const_head(cell)?;
        if ch.is_null {
            continue;
        }
        if ch.typid != lv_type && !(is_relabel && ch.typid == v_type) {
            return Ok(false);
        }
        for &prev in &seen {
            if host.ext(
                LP_UNIQUE_LEFT,
                tie_ptr,
                eqfn,
                1,
                &[prev, cell],
                &[],
                &mut [],
            )?[0]
                != 0
            {
                return Ok(false);
            }
        }
        seen.push(cell);
    }
    Ok(true)
}

/// Top-level safe-Rust entry point for `sift_agg_left_join_partials`.
pub fn run_left_join_partials<H: PlanHost>(host: &H, q: u64) -> Result<bool, H::Error> {
    let qh = host.query_head(q)?;
    let bad_q = QF_HAS_GSETS
        | QF_HAS_WINDOW
        | QF_HAS_SRFS
        | QF_HAS_SUBLINKS
        | QF_HAS_SETOPS
        | QF_HAS_ROWMARKS;
    if (qh.flags & QF_SELECT) == 0
        || (qh.flags & QF_HAS_AGGS) == 0
        || (qh.flags & QF_HAS_GROUP) == 0
        || (qh.flags & bad_q) != 0
        || (qh.flags & QF_ONE_FROM_JOIN) == 0
    {
        return Ok(false);
    }

    // volatile_per_row(q)
    let group_clause = host.ext0(LP_GROUP_CLAUSES, q, 0, 0)?[0];
    let ng = host.len_of(group_clause)?;
    let mut group_exprs = Vec::with_capacity(ng);
    let mut group_sgcs = Vec::with_capacity(ng);
    for i in 0..ng {
        let sgc = host.nth_ptr(group_clause, i)?;
        let e = host.ext0(LP_UNGROUP_SGC, q, sgc, 0)?[0];
        if host.is_volatile(e)? {
            return Ok(false);
        }
        group_exprs.push(e);
        group_sgcs.push(sgc);
    }
    if host.is_volatile(qh.jointree)? {
        return Ok(false);
    }

    let (fromlist, outer_where) = host.jointree_from_fields(qh.jointree)?;
    let join_ptr = host.nth_ptr(fromlist, 0)?;
    let jh = host.join_head(join_ptr)?;
    let jrti = host.pg(super::OP_FIELDS, join_ptr, 1, 2)?[0] as u32;
    if jh.kind != 1
        || host.node_tag(jh.rarg)? != NT_REF
        || host.ext0(LP_JOIN_MERGED, q, u64::from(jrti), 0)?[0] != 0
    {
        return Ok(false);
    }
    let rti = host.ref_rtindex(jh.rarg)?;
    let Some((rte_ptr, rte)) = host.fetch_rte(qh.rtable, rti)? else {
        return Ok(false);
    };

    // sub_of(p, rte)
    let qt = host.query_tail(q)?;
    let mut cte_ptr = 0u64;
    let mut sub = 0u64;
    if rte.kind == RTE_K_SUBQUERY {
        if (rte.flags & (RTE_F_LATERAL | RTE_F_SEC_BARRIER)) == 0 {
            sub = rte.payload;
        }
    } else if rte.kind == RTE_K_CTE && rte.ctelevelsup == 0 && (rte.flags & RTE_F_SELF_REF) == 0 {
        let nc = host.len_of(qt.ctes)?;
        for i in 0..nc {
            let c = host.nth_ptr(qt.ctes, i)?;
            if (host.pg(OP_CTE, c, rte_ptr, 0)?[0] & 8) != 0 {
                cte_ptr = c;
                let chk = host.ext0(LP_CTE_ELIGIBLE, c, 0, 0)?;
                if chk[0] != 0 {
                    sub = chk[1];
                }
                break;
            }
        }
    }
    if sub == 0
        || !pullable_sub(host, sub)?
        || (host.query_head(sub)?.flags & QF_HAS_SORT) != 0
        || host.ext0(LP_SUB_MAY_RAISE, q, sub, rti as i32)?[0] != 0
    {
        return Ok(false);
    }

    // split_on(p)
    if unmovable(host, jh.quals, rti)? {
        return Ok(false);
    }
    let on_conds = host.ands_implicit(jh.quals)?;
    let n_on = host.len_of(on_conds)?;
    let mut key_vars = Vec::new();
    let mut ties = Vec::new();
    let mut pushed = Vec::new();
    let mut left_conds = Vec::new();
    for i in 0..n_on {
        let c = host.nth_ptr(on_conds, i)?;
        let rels = host.pull_varnos(c)?;
        let has_jrti = host.bms_member(rels, jrti as i32)?;
        let has_rti = host.bms_member(rels, rti as i32)?;
        let n_rels = host.bms_count(rels)?;
        host.drop_bms(rels)?;
        if host.has_sublink(c)? || has_jrti {
            return Ok(false);
        }
        let kt = host.ext0(LP_KEY_TIE_OK, c, u64::from(rti), jrti as i32)?;
        if kt[0] != 0 {
            let (rv, lv) = (kt[1], kt[2]);
            let lvh = host.var_head(lv)?;
            let mut grouped = false;
            for &ge in &group_exprs {
                if host.node_tag(ge)? == NT_VAR {
                    let gv = host.var_head(ge)?;
                    if gv.varno == lvh.varno && gv.attno == lvh.attno && gv.levelsup == 0 {
                        grouped = true;
                        break;
                    }
                }
            }
            if !grouped || host.may_raise(c)? || deep_may_raise(host, q, lv)? {
                return Ok(false);
            }
            key_vars.push(rv);
            ties.push(c);
        } else if deep_may_raise(host, q, c)? {
            return Ok(false);
        } else if has_rti {
            if n_rels != 1 {
                return Ok(false);
            }
            pushed.push(c);
        } else {
            left_conds.push(c);
        }
    }
    if key_vars.is_empty() {
        return Ok(false);
    }

    // groups_of_r(p)
    let mut r_groups = Vec::new();
    let mut r_group_clauses = Vec::new();
    for (&ge, &sgc) in group_exprs.iter().zip(group_sgcs.iter()) {
        let rels = host.pull_varnos(ge)?;
        let has_rti = host.bms_member(rels, rti as i32)?;
        let has_jrti = host.bms_member(rels, jrti as i32)?;
        let cnt = host.bms_count(rels)?;
        host.drop_bms(rels)?;
        if !has_rti && !has_jrti {
            continue;
        }
        let only_rti = has_rti && cnt == 1 + usize::from(has_jrti);
        if !only_rti
            || host.ext0(LP_HAS_VAR_SPEC, ge, u64::from(jrti), 1)?[0] != 0
            || deep_may_raise(host, q, ge)?
        {
            return Ok(false);
        }
        r_groups.push(ge);
        r_group_clauses.push(sgc);
    }

    // aggs_walker over jointree->quals, ungroup(targetList), ungroup(havingQual)
    let scan = host.ext(
        LP_SCAN_AGGS,
        q,
        u64::from(rti),
        jrti as i32,
        &r_groups,
        &[],
        &mut [],
    )?;
    if scan[0] == 0 {
        return Ok(false);
    }
    let aggs_list = scan[1];
    let n_aggs = host.len_of(aggs_list)?;
    let mut left_only = false;
    let mut need_unique_left = false;
    let mut agg_kinds: Vec<i32> = Vec::with_capacity(n_aggs);
    let mut name_buf = [0u8; 64];
    for i in 0..n_aggs {
        let a = host.nth_ptr(aggs_list, i)?;
        if unmovable(host, a, rti)? {
            return Ok(false);
        }
        let rels = host.pull_varnos(a)?;
        let has_rti = host.bms_member(rels, rti as i32)?;
        let has_jrti = host.bms_member(rels, jrti as i32)?;
        let cnt = host.bms_count(rels)?;
        host.drop_bms(rels)?;
        if cnt > usize::from(has_rti) + usize::from(has_jrti) {
            return Ok(false);
        }
        let ai = host.ext(LP_AGG_INFO, a, 0, 0, &[], &[], &mut name_buf)?;
        let filter = ai[2];
        let args = ai[3];
        if !null_with_r(host, q, rti, filter)? {
            return Ok(false);
        }
        let n_args = host.len_of(args)?;
        for j in 0..n_args {
            let te = host.tle_head(host.nth_ptr(args, j)?)?;
            if !null_with_r(host, q, rti, te.expr)? {
                return Ok(false);
            }
        }
        let nlen = (name_buf[0] as usize).min(name_buf.len() - 1);
        let name = core::str::from_utf8(&name_buf[1..1 + nlen]).unwrap_or("");
        let meta = LeftAggMeta {
            fnoid: ai[0] as u32,
            name,
            arg_type: (ai[0] >> 32) as u32,
            has_filter: filter != 0,
            has_distinct: (ai[1] & 2) != 0,
            normal_catalog_ok: (ai[1] & 1) != 0,
        };
        let Some((kind, force_lo, force_uniq)) = classify_left_agg(meta) else {
            return Ok(false);
        };
        left_only |= force_lo || deep_may_raise(host, q, a)?;
        need_unique_left |= force_uniq;
        agg_kinds.push(kind as i32);
    }

    if left_only {
        if (qh.flags & QF_HAS_HAVING) != 0 || ties.len() != 1 || host.node_tag(jh.larg)? != NT_REF {
            return Ok(false);
        }
        let lrti = host.ref_rtindex(jh.larg)?;
        let Some((l_ptr, l_rte)) = host.fetch_rte(qh.rtable, lrti)? else {
            return Ok(false);
        };
        if (l_rte.flags & RTE_F_HAS_SEC) != 0 {
            return Ok(false);
        }
        let is_plain_rel =
            l_rte.kind == RTE_K_RELATION && host.ext0(LP_RTE_REL_INFO, l_ptr, 0, 0)?[0] != 0;
        if !is_plain_rel && !values_list(host, l_ptr)? {
            return Ok(false);
        }
        let mut all_conds = 0u64;
        for &lc in &left_conds {
            all_conds = host.push_ptr(all_conds, lc)?;
        }
        if outer_where != 0 {
            let ow = host.ands_implicit(outer_where)?;
            let now = host.len_of(ow)?;
            for i in 0..now {
                all_conds = host.push_ptr(all_conds, host.nth_ptr(ow, i)?)?;
            }
        }
        if host.ext0(LP_HAS_VAR_SPEC, all_conds, 0, 2)?[0] != 0 || host.may_raise(all_conds)? {
            return Ok(false);
        }
        let crels = host.pull_varnos(all_conds)?;
        let has_l = host.bms_member(crels, lrti as i32)?;
        let ccnt = host.bms_count(crels)?;
        host.drop_bms(crels)?;
        if ccnt > usize::from(has_l) {
            return Ok(false);
        }
    }

    if need_unique_left {
        let opf = host.op_fields(ties[0])?;
        if host.br0(BR_CATALOG, opf[1], 1, 0)?[1] == 0 {
            return Ok(false);
        }
        let a0 = host.nth_ptr(opf[0], 0)?;
        let a1 = host.nth_ptr(opf[0], 1)?;
        let lv = if host.var_head(a0)?.varno == rti {
            a1
        } else {
            a0
        };
        let lvh = host.var_head(lv)?;
        let Some((l_ptr, l_rte)) = host.fetch_rte(qh.rtable, lvh.varno)? else {
            return Ok(false);
        };
        let uniq_ok = if l_rte.kind == RTE_K_SUBQUERY {
            check_values_unique(host, l_ptr, lv, ties[0])?
        } else {
            let mut lc_list = 0u64;
            for &lc in &left_conds {
                lc_list = host.push_ptr(lc_list, lc)?;
            }
            host.ext(
                LP_UNIQUE_LEFT,
                q,
                ties[0],
                rti as i32,
                &[lc_list],
                &[],
                &mut [],
            )?[0]
                != 0
        };
        if !uniq_ok {
            return Ok(false);
        }
    }

    let k0_meta = host.br0(BR_NODE_META, key_vars[0], 0, 0)?;
    let k0_col = mk_r_col(
        host,
        rti,
        jrti,
        1,
        k0_meta[0] as u32,
        k0_meta[1] as i32,
        k0_meta[2] as u32,
    )?;
    let mut group_repls = Vec::with_capacity(r_groups.len());
    for (i, &g) in r_groups.iter().enumerate() {
        let nt = host.br0(BR_MAKE_EXPR, k0_col, 6, 1)?[0];
        let nr = host.ext0(LP_APPLY_REWRITE, g, u64::from(rti), 3)?[0];
        let gm = host.br0(BR_NODE_META, g, 0, 0)?;
        let def = mk_r_col(
            host,
            rti,
            jrti,
            (key_vars.len() + i + 1) as i32,
            gm[0] as u32,
            gm[1] as i32,
            gm[2] as u32,
        )?;
        let cx = host.br(
            BR_MAKE_EXPR,
            0,
            5,
            0,
            &[gm[0], gm[2], def, nt, nr],
            &[],
            &mut [],
        )?[0];
        group_repls.push(cx);
    }

    let base_at = key_vars.len() + r_groups.len();
    let mut parts: Vec<u64> = Vec::new();
    let mut agg_repls = Vec::with_capacity(n_aggs);
    let mut uniq_aggs = Vec::with_capacity(n_aggs);
    for (i, &kind_i) in agg_kinds.iter().enumerate() {
        let a = host.nth_ptr(aggs_list, i)?;
        uniq_aggs.push(a);
        let ai = host.ext(LP_AGG_INFO, a, 0, 0, &[], &[], &mut name_buf)?;
        let (fnoid, argt, filter, args_l) = (ai[0] as u32, (ai[0] >> 32) as u32, ai[2], ai[3]);
        let repl = if kind_i == LeftPartKind::Avg as i32 {
            let x = host.tle_head(host.nth_ptr(args_l, 0)?)?.expr;
            let sfn = match argt {
                INT2OID => FN_SUM_INT2,
                INT4OID => FN_SUM_INT4,
                INT8OID => FN_SUM_INT8,
                _ => FN_SUM_NUMERIC,
            };
            let sty = if matches!(argt, INT2OID | INT4OID) {
                INT8OID
            } else {
                NUMERICOID
            };
            let mut mk_part_col = |fnid: u32, ty: u32| -> Result<u64, H::Error> {
                let xc = host.br0(BR_NODE_META, x, 1, 0)?[0];
                let fc = host.br0(BR_NODE_META, filter, 1, 0)?[0];
                let pa = mk_lp_agg(host, fnid, ty, xc, fc)?;
                add_part_col(host, &mut parts, base_at, rti, jrti, pa)
            };
            let cs = mk_part_col(sfn, sty)?;
            let cc = mk_part_col(FN_COUNT_ANY, INT8OID)?;
            let sums_fn = if sty == INT8OID {
                FN_SUM_INT8
            } else {
                FN_SUM_NUMERIC
            };
            let sums = mk_lp_agg(host, sums_fn, NUMERICOID, cs, 0)?;
            let cnts = mk_lp_agg(host, FN_SUM_INT8, NUMERICOID, cc, 0)?;
            host.ext0(LP_APPLY_REWRITE, sums, cnts, 4)?[0]
        } else {
            let part = host.ext0(LP_APPLY_REWRITE, a, 0, 5)?[0];
            let col = add_part_col(host, &mut parts, base_at, rti, jrti, part)?;
            match kind_i {
                0 => {
                    let s = mk_lp_agg(
                        host,
                        FN_SUM_INT8,
                        NUMERICOID,
                        mk_lp_coalesce(host, col, 1)?,
                        0,
                    )?;
                    host.br(
                        BR_MAKE_EXPR,
                        0,
                        4,
                        0,
                        &[u64::from(FN_INT8_NUMERIC), u64::from(INT8OID), s],
                        &[],
                        &mut [],
                    )?[0]
                }
                3 => mk_lp_coalesce(host, mk_lp_agg(host, FN_MIN_INT8, INT8OID, col, 0)?, 0)?,
                2 => {
                    let atype = host.br0(BR_NODE_META, a, 0, 0)?[0] as u32;
                    mk_lp_agg(host, fnoid, atype, col, 0)?
                }
                5 => mk_lp_agg(host, FN_MAX_FLOAT8, FLOAT8OID, col, 0)?,
                _ => {
                    let s = mk_lp_sum(host, col)?;
                    if fnoid == FN_COUNT_STAR || fnoid == FN_COUNT_ANY {
                        mk_lp_coalesce(host, s, 0)?
                    } else {
                        s
                    }
                }
            }
        };
        agg_repls.push(repl);
    }

    let payload = [
        join_ptr,
        u64::from(rti),
        sub,
        cte_ptr,
        host.build_ptr_list(&key_vars)?,
        host.build_ptr_list(&ties)?,
        host.build_ptr_list(&pushed)?,
        host.build_ptr_list(&left_conds)?,
        host.build_ptr_list(&r_groups)?,
        host.build_ptr_list(&r_group_clauses)?,
        host.build_ptr_list(&group_repls)?,
        host.build_ptr_list(&uniq_aggs)?,
        host.build_ptr_list(&agg_repls)?,
        host.build_ptr_list(&parts)?,
    ];
    let _ = host.ext(
        LP_APPLY_REWRITE,
        q,
        0,
        i32::from(left_only),
        &payload,
        &[],
        &mut [],
    )?;
    Ok(true)
}
