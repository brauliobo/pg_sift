//! Safe-Rust orchestration for `src/agg/scope/cover.c`:
//! nested-IN indirect arms, materialized CTE unique-dim covering, member-array
//! cover compilation, Top-N window reach, covering semi-join selection, and
//! outer/semi join checks.

use crate::cte_plan::pg::PgAstHost;

use crate::scope_plan::BT_EQUAL;
use crate::scope_plan::SE_ACT_STRAT;
use crate::scope_plan::SE_CONTAIN_SUBPLANS;
use crate::scope_plan::SE_CONTAIN_VAR;
use crate::scope_plan::SE_CONTAIN_VARS_LVL1;
use crate::scope_plan::SE_CONTAIN_VOLATILE;
use crate::scope_plan::SE_ELEM_ARRAY_TYPE;
use crate::scope_plan::SN_NULLTEST;
use crate::scope_plan::SN_OPEXPR;
use crate::scope_plan::SN_PARAM;
use crate::scope_plan::SN_SCALAR_ARRAY_OP;
use crate::scope_plan::SN_SUBLINK;
use crate::scope_plan::SN_TLE;
use crate::scope_plan::ST_CONST;
use crate::scope_plan::ST_NULLTEST;
use crate::scope_plan::ST_OPEXPR;
use crate::scope_plan::ST_PARAM;
use crate::scope_plan::ST_SCALAR_ARRAY_OP;
use crate::scope_plan::ST_SUBLINK;
use crate::scope_plan::ST_VAR;
use crate::scope_plan::ScopeHostExt;
use crate::scope_plan::is_int_type;
use crate::scope_plan::periods_math::const_hi_micros;

pub(crate) const CV_PLAIN_SELECT: u32 = 101;
pub(crate) const CV_PLAIN_REL_RTE: u32 = 102;
pub(crate) const CV_INT_EQ_OP: u32 = 103;
pub(crate) const CV_IS_VAR_ATT: u32 = 104;
pub(crate) const CV_IS_NOT_NULL: u32 = 105;
pub(crate) const CV_ONLY_VARNO: u32 = 106;
pub(crate) const CV_KEY_CLAUSE: u32 = 107;
pub(crate) const CV_PRED_EXACT: u32 = 108;
pub(crate) const CV_TABLE_COL_UNIQUE: u32 = 109;
pub(crate) const CV_ANY_SUBLINK_LHS: u32 = 110;
pub(crate) const CV_MATCH_TWO_PATHS: u32 = 111;
pub(crate) const CV_MAT_CTE_INFO: u32 = 112;
pub(crate) const CV_MAT_CTE_FINISH: u32 = 113;
pub(crate) const CV_QUERY_RLS: u32 = 114;
pub(crate) const CV_MEMBER_COVER_INFO: u32 = 115;
pub(crate) const CV_MEMBER_COVER_CHECK_CONST: u32 = 116;
pub(crate) const CV_MEMBER_COVER_SET: u32 = 117;
pub(crate) const CV_TOPK_REACH_CALL: u32 = 118;
pub(crate) const CV_COVER_SEMI_CTX: u32 = 119;
pub(crate) const CV_COVER_SEMI_REL_OK: u32 = 120;
pub(crate) const CV_REL_HAS_PAIRS_IDX: u32 = 121;

const SN_SPECIAL_JOIN: i32 = 21;

/// Pure selection comparison for `cover_semi`: prefers unindexed rel, then larger rows, then lower varno.
pub fn cover_semi_cand_better(
    has_idx: bool,
    rows: f64,
    varno: u32,
    best_varno: u32,
    best_indexed: bool,
    best_rows: f64,
) -> bool {
    best_varno == 0
        || (!has_idx && best_indexed)
        || (has_idx == best_indexed
            && (rows > best_rows || (rows == best_rows && varno < best_varno)))
}

/// Pure EC-level best comparison for `cover_semi`.
pub fn cover_semi_ec_better(
    ec_indexed: bool,
    ec_rows: f64,
    best_varno: u32,
    best_indexed: bool,
    best_rows: f64,
) -> bool {
    best_varno == 0
        || (!ec_indexed && best_indexed)
        || (ec_indexed == best_indexed && ec_rows > best_rows)
}

/// Pure predicate matching `sift_agg_scope_semi_ok`.
pub const fn semi_ok_check(
    semi: bool,
    once: bool,
    key_bound: bool,
    key_array: bool,
    scan: bool,
    topk: bool,
    by_key: bool,
) -> bool {
    !(semi || once) || (key_bound && (!key_array || scan || topk) && !by_key)
}

fn is_var_att<H: PgAstHost>(h: &H, n: u64, rti: i32, att: i16) -> Result<bool, H::Error> {
    Ok(h.ext(CV_IS_VAR_ATT, n, 0, rti, &[], &[i32::from(att)], &mut [])?[0] != 0)
}

fn is_not_null<H: PgAstHost>(h: &H, n: u64, rti: i32, att: i16) -> Result<bool, H::Error> {
    Ok(h.ext(CV_IS_NOT_NULL, n, 0, rti, &[], &[i32::from(att)], &mut [])?[0] != 0)
}

fn check_sublink_eq<H: PgAstHost>(
    h: &H,
    testexpr: u64,
    outer_rti: i32,
    outer_att: i16,
    paramid: i32,
) -> Result<bool, H::Error> {
    if testexpr == 0
        || h.stag(testexpr)? != ST_OPEXPR
        || h.ext0(CV_INT_EQ_OP, testexpr, 0, 0)?[0] == 0
    {
        return Ok(false);
    }
    let args = h.snode(testexpr, SN_OPEXPR)?[0];
    let (_, l) = h.strip_relabel(h.slist_nth(args, 0)?)?;
    let (_, r) = h.strip_relabel(h.slist_nth(args, 1)?)?;
    let l_match = is_var_att(h, l, outer_rti, outer_att)?;
    let r_match = is_var_att(h, r, outer_rti, outer_att)?;
    let p_node = if l_match && h.stag(r)? == ST_PARAM {
        r
    } else if r_match && h.stag(l)? == ST_PARAM {
        l
    } else {
        return Ok(false);
    };
    let pi = h.snode(p_node, SN_PARAM)?;
    // PARAM_SUBLINK == 2
    Ok(pi[0] == 2 && pi[1] as i32 == paramid)
}

/// Matches `sift_agg_scope_nested_arm` in `src/agg/scope/cover.c`.
pub fn run_nested_arm<H: PgAstHost>(h: &H, b: u64, leg: u64) -> Result<Option<u64>, H::Error> {
    if h.ext0(CV_PLAIN_SELECT, b, 1, 0)?[0] == 0 {
        return Ok(None);
    }
    let qi = h.squery(b, 0)?;
    let tlist = qi[3];
    if h.slist_len(tlist)? != 1 {
        return Ok(None);
    }
    let mut rtis = 0u64;
    let mut quals = 0u64;
    let mut semi_rhs = 0i32;
    if !flatten_cover_node(h, qi[2], true, &mut rtis, &mut quals, &mut semi_rhs)? {
        return Ok(None);
    }
    let te_expr = h.snode(h.slist_nth(tlist, 0)?, SN_TLE)?[0];
    let leg_info = h.ext0(CV_PLAIN_REL_RTE, leg, 0, -1)?;
    let leg_rel = leg_info[0] as u32;
    let leg_via_rel = leg_info[1] as u32;
    let leg_member = (leg_info[2] & 0xFFFF) as i16;
    let leg_key = ((leg_info[2] >> 16) & 0xFFFF) as i16;
    let leg_via_join = ((leg_info[2] >> 32) & 0xFFFF) as i16;
    let leg_via_member = ((leg_info[2] >> 48) & 0xFFFF) as i16;
    let leg_preds = h.ext0(CV_PLAIN_REL_RTE, leg, 0, -2)?;
    let (leg_pred, leg_via_pred) = (leg_preds[0], leg_preds[1]);

    let mut on_via = 0u64;
    let mut on_group = 0u64;
    let m: i32;
    let g: i32;

    if semi_rhs != 0 {
        if h.slist_len(rtis)? != 2 {
            return Ok(None);
        }
        g = semi_rhs;
        let r0 = h.slist_nth_int(rtis, 0)?;
        m = if r0 == g {
            h.slist_nth_int(rtis, 1)?
        } else {
            r0
        };
        if h.ext0(CV_PLAIN_REL_RTE, b, u64::from(leg_via_rel), m)?[0] == 0
            || h.ext0(CV_PLAIN_REL_RTE, b, u64::from(leg_rel), g)?[0] == 0
            || !is_var_att(h, te_expr, m, leg_via_member)?
        {
            return Ok(None);
        }
        let mut joined = false;
        let nq = h.slist_len(quals)?;
        for i in 0..nq {
            let q = h.slist_nth(quals, i)?;
            let qtag = h.stag(q)?;
            if qtag == ST_SUBLINK || h.sexpr_bool(SE_CONTAIN_SUBPLANS, q, 0)? {
                return Ok(None);
            }
            if qtag == ST_OPEXPR && h.ext0(CV_INT_EQ_OP, q, 0, 0)?[0] != 0 {
                let args = h.snode(q, SN_OPEXPR)?[0];
                let a0 = h.slist_nth(args, 0)?;
                let a1 = h.slist_nth(args, 1)?;
                let fwd = is_var_att(h, a0, g, leg_member)? && is_var_att(h, a1, m, leg_via_join)?;
                let rev = is_var_att(h, a0, m, leg_via_join)? && is_var_att(h, a1, g, leg_member)?;
                if fwd || rev {
                    joined = true;
                    continue;
                }
            }
            if is_not_null(h, q, g, leg_member)?
                || is_not_null(h, q, m, leg_via_join)?
                || is_not_null(h, q, m, leg_via_member)?
            {
                continue;
            }
            if h.ext0(CV_ONLY_VARNO, q, 0, m)?[0] != 0 {
                on_via = h.slist_append(on_via, q)?;
            } else if h.ext0(CV_ONLY_VARNO, q, 0, g)?[0] != 0 {
                on_group = h.slist_append(on_group, q)?;
            } else {
                return Ok(None);
            }
        }
        if !joined {
            return Ok(None);
        }
    } else {
        if h.slist_len(rtis)? != 1 {
            return Ok(None);
        }
        m = h.slist_nth_int(rtis, 0)?;
        if h.ext0(CV_PLAIN_REL_RTE, b, u64::from(leg_via_rel), m)?[0] == 0
            || !is_var_att(h, te_expr, m, leg_via_member)?
        {
            return Ok(None);
        }
        let mut sl = 0u64;
        let nq = h.slist_len(quals)?;
        for i in 0..nq {
            let q = h.slist_nth(quals, i)?;
            if h.stag(q)? == ST_SUBLINK {
                if sl != 0 {
                    return Ok(None);
                }
                sl = q;
            } else if is_not_null(h, q, m, leg_via_join)? || is_not_null(h, q, m, leg_via_member)? {
                continue;
            } else if h.ext0(CV_ONLY_VARNO, q, 0, m)?[0] != 0
                && !h.sexpr_bool(SE_CONTAIN_SUBPLANS, q, 0)?
            {
                on_via = h.slist_append(on_via, q)?;
            } else {
                return Ok(None);
            }
        }
        if sl == 0 {
            return Ok(None);
        }
        let slf = h.snode(sl, SN_SUBLINK)?;
        if slf[0] != 2 || slf[1] == 0 || slf[3] == 0 {
            return Ok(None);
        }
        let sub = slf[1];
        if h.sexpr_bool(SE_CONTAIN_VARS_LVL1, sub, 0)? {
            return Ok(None);
        }
        let Some((srti, s_quals, ste_resno)) =
            match_single_rel_subquery(h, sub, leg_rel, leg_member)?
        else {
            return Ok(None);
        };
        g = srti;
        if !check_sublink_eq(h, slf[2], m, leg_via_join, ste_resno)? {
            return Ok(None);
        }
        let nsq = h.slist_len(s_quals)?;
        for i in 0..nsq {
            let q = h.slist_nth(s_quals, i)?;
            if !is_not_null(h, q, g, leg_member)? {
                on_group = h.slist_append(on_group, q)?;
            }
        }
    }

    let mut kexpr = 0u64;
    let mut kclause = 0u64;
    let mut group_rest = 0u64;
    let nog = h.slist_len(on_group)?;
    for i in 0..nog {
        let q = h.slist_nth(on_group, i)?;
        let kc = h.ext(CV_KEY_CLAUSE, q, 0, g, &[], &[i32::from(leg_key)], &mut [])?;
        if kc[0] != 0 {
            if kexpr != 0 && h.sexpr_eq(q, kclause)? {
                continue;
            }
            if kexpr != 0 {
                return Ok(None);
            }
            kexpr = kc[1];
            kclause = q;
        } else {
            group_rest = h.slist_append(group_rest, q)?;
        }
    }
    if kexpr == 0 {
        return Ok(None);
    }
    if h.ext(
        CV_PRED_EXACT,
        leg_pred,
        group_rest,
        g,
        &[],
        &[i32::from(leg_member), 0],
        &mut [],
    )?[0]
        == 0
        || h.ext(
            CV_PRED_EXACT,
            leg_via_pred,
            on_via,
            m,
            &[],
            &[i32::from(leg_via_join), i32::from(leg_via_member)],
            &mut [],
        )?[0]
            == 0
    {
        return Ok(None);
    }
    Ok(Some(kexpr))
}

/// Matches `sift_agg_scope_match_mat_cte` in `src/agg/scope/cover.c`.
pub fn run_match_mat_cte<H: PgAstHost>(
    h: &H,
    p: u64,
    legs: u64,
    nlegs: i32,
) -> Result<Option<u64>, H::Error> {
    let info = h.ext0(CV_MAT_CTE_INFO, p, 0, 0)?;
    if info[0] == 0 {
        return Ok(None);
    }
    let d = info[1];
    if h.ext0(CV_PLAIN_SELECT, d, 1, 0)?[0] == 0 || h.ext0(CV_QUERY_RLS, d, 0, 0)?[0] != 0 {
        return Ok(None);
    }
    let dqi = h.squery(d, 0)?;
    let mut fl_rtis = 0u64;
    let mut quals = 0u64;
    let mut fl_semi = 0i32;
    if !flatten_cover_node(h, dqi[2], false, &mut fl_rtis, &mut quals, &mut fl_semi)?
        || h.slist_len(fl_rtis)? != 1
    {
        return Ok(None);
    }
    let dim_rti = h.slist_nth_int(fl_rtis, 0)?;
    if h.ext0(CV_PLAIN_REL_RTE, d, 0, dim_rti)?[0] == 0
        || h.sexpr_bool(SE_CONTAIN_VOLATILE, quals, 0)?
    {
        return Ok(None);
    }
    let dim_rte = h.slist_nth(dqi[1], dim_rti - 1)?;
    let dim_oid = h.srte(dim_rte, 1)?[0] as u32;
    let nq = h.slist_len(quals)?;
    for i in 0..nq {
        let q = h.slist_nth(quals, i)?;
        let qtag = h.stag(q)?;
        if qtag == ST_SUBLINK {
            continue;
        }
        if qtag == ST_NULLTEST {
            let nt = h.snode(q, SN_NULLTEST)?;
            // IS_NOT_NULL == 1, !argisrow
            if nt[1] == 1 && nt[2] == 0 {
                continue;
            }
        }
        return Ok(None);
    }
    let leg0_info = h.ext0(CV_PLAIN_REL_RTE, legs, 0, -1)?;
    let leg0_rel = leg0_info[0] as u32;
    let leg0_member = (leg0_info[2] & 0xFFFF) as i16;
    let tlist = dqi[3];
    let nt = h.slist_len(tlist)?;

    for i in 0..nq {
        let q = h.slist_nth(quals, i)?;
        if h.stag(q)? != ST_SUBLINK {
            continue;
        }
        let lhs = h.ext0(CV_ANY_SUBLINK_LHS, q, 0, 0)?[0];
        if lhs == 0 || h.stag(lhs)? != ST_VAR {
            continue;
        }
        let cv = h.svar(lhs)?;
        let cand_att = cv[1] as i16;
        if cv[0] as i32 != dim_rti || cv[2] != 0 || cand_att <= 0 {
            continue;
        }
        let mut nt_ok = true;
        for j in 0..nq {
            let nq_node = h.slist_nth(quals, j)?;
            if h.stag(nq_node)? == ST_NULLTEST
                && h.ext(
                    CV_IS_NOT_NULL,
                    nq_node,
                    0,
                    dim_rti,
                    &[],
                    &[i32::from(cand_att)],
                    &mut [],
                )?[0]
                    == 0
            {
                nt_ok = false;
                break;
            }
        }
        if !nt_ok
            || h.ext0(
                CV_TABLE_COL_UNIQUE,
                u64::from(dim_oid),
                0,
                i32::from(cand_att),
            )?[0]
                == 0
        {
            continue;
        }
        let mut cand_d_att = 0i16;
        for ti in 0..nt {
            let te = h.snode(h.slist_nth(tlist, ti)?, SN_TLE)?;
            if te[2] == 0
                && h.ext(
                    CV_IS_VAR_ATT,
                    te[0],
                    0,
                    dim_rti,
                    &[],
                    &[i32::from(cand_att)],
                    &mut [],
                )?[0]
                    != 0
            {
                cand_d_att = te[1] as i16;
                break;
            }
        }
        if cand_d_att == 0 {
            continue;
        }
        let sub = h.snode(q, SN_SUBLINK)?[1];
        if h.sexpr_bool(SE_CONTAIN_VARS_LVL1, sub, 0)? || h.ext0(CV_QUERY_RLS, sub, 0, 1)?[0] != 0 {
            continue;
        }
        let cand_matched = if nlegs == 1 {
            if match_single_rel_subquery(h, sub, leg0_rel, leg0_member)?.is_none() {
                continue;
            }
            sub
        } else if nlegs == 2 {
            let m = h.ext0(CV_MATCH_TWO_PATHS, sub, legs, 0)?[0];
            if m == 0 {
                continue;
            }
            m
        } else {
            return Ok(None);
        };
        let _ = h.ext(
            CV_MAT_CTE_FINISH,
            p,
            lhs,
            i32::from(cand_d_att),
            &[],
            &[],
            &mut [],
        )?;
        return Ok(Some(cand_matched));
    }
    Ok(None)
}

/// Matches `sift_agg_scope_compile_member_cover`.
pub fn run_compile_member_cover<H: PgAstHost>(
    h: &H,
    p: u64,
    clause: u64,
) -> Result<bool, H::Error> {
    if clause == 0 || h.stag(clause)? != ST_SCALAR_ARRAY_OP {
        return Ok(false);
    }
    let sa = h.snode(clause, SN_SCALAR_ARRAY_OP)?;
    let args = sa[0];
    let opno = sa[1] as u32;
    let use_or = sa[2] != 0;
    if !use_or || h.slist_len(args)? != 2 {
        return Ok(false);
    }
    let mi = h.ext0(CV_MEMBER_COVER_INFO, p, 0, 0)?;
    if mi[0] == 0 {
        return Ok(false);
    }
    let member_col = mi[1] as i32;
    let member_opf = mi[2] as u32;
    let (ltag, lhs) = h.strip_relabel(h.slist_nth(args, 0)?)?;
    let rhs = h.slist_nth(args, 1)?;
    if lhs == 0 || ltag != ST_VAR {
        return Ok(false);
    }
    if h.ext0(CV_MEMBER_COVER_INFO, p, lhs, 1)?[0] as i32 != member_col {
        return Ok(false);
    }
    if !is_int_type(h.sexpr_type(lhs)?.0)
        || h.sexpr_u64(SE_ACT_STRAT, u64::from(opno), u64::from(member_opf))? as i32 != BT_EQUAL
    {
        return Ok(false);
    }
    let rhs_type = h.sexpr_type(rhs)?.0;
    let elem_type = h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(rhs_type), 0)? as u32;
    if !is_int_type(elem_type)
        || h.sexpr_bool(SE_CONTAIN_VAR, rhs, 0)?
        || h.sexpr_bool(SE_CONTAIN_VOLATILE, rhs, 0)?
        || h.sexpr_bool(SE_CONTAIN_SUBPLANS, rhs, 0)?
    {
        return Ok(false);
    }
    if h.stag(rhs)? == ST_CONST && h.ext0(CV_MEMBER_COVER_CHECK_CONST, p, rhs, 0)?[0] == 0 {
        return Ok(false);
    }
    let _ = h.ext0(CV_MEMBER_COVER_SET, p, rhs, 0)?;
    Ok(true)
}

/// Matches `sift_agg_scope_topk_in_reach`.
pub fn run_topk_in_reach<H: PgAstHost>(h: &H, p: u64) -> Result<bool, H::Error> {
    let info = h.ext0(CV_TOPK_REACH_CALL, p, 0, 0)?;
    if info[0] == 0 {
        return Ok(true);
    }
    let nhi = info[1] as i32;
    let time_type = info[2] as u32;
    let hi_exprs = info[3];
    let mut hi = i64::MAX;
    let mut have_hi = false;
    for i in 0..nhi {
        let e = h.slist_nth(hi_exprs, i)?;
        if h.stag(e)? != ST_CONST {
            continue;
        }
        let ci = h.sconst(e)?;
        let strat = h.ext0(CV_TOPK_REACH_CALL, p, 0, 1 + i)?[0] as i32;
        if let Some(b) = const_hi_micros(time_type, ci[1] as u32, ci[0] != 0, ci[2] as i64, strat) {
            if !have_hi || b < hi {
                hi = b;
            }
            have_hi = true;
        }
    }
    if !have_hi {
        return Ok(true);
    }
    Ok(h.ext0(CV_TOPK_REACH_CALL, p, hi as u64, -1)?[0] != 0)
}

#[derive(Clone, Copy)]
struct CoverBest {
    varno: u32,
    att: i16,
    rows: f64,
    indexed: bool,
}

impl CoverBest {
    const fn empty() -> Self {
        Self {
            varno: 0,
            att: 0,
            rows: -1.0,
            indexed: true,
        }
    }
}

/// Matches `cover_semi` in `src/agg/scope/cover.c`.
pub fn run_cover_semi<H: PgAstHost>(h: &H, root: u64, rels: u64) -> Result<(u32, i16), H::Error> {
    let ctx = h.ext0(CV_COVER_SEMI_CTX, root, 0, 0)?;
    let (used, eq_classes, join_info_list) = (ctx[0], ctx[1], ctx[2]);
    let nec = h.slist_len(eq_classes)?;
    let nsj = h.slist_len(join_info_list)?;
    let mut best = CoverBest::empty();

    for eci in 0..nec {
        let (ec, flags, members) = h.eclass(eq_classes, eci)?;
        if flags & 7 != 0 {
            continue;
        }
        let nm = h.slist_len(members)?;
        if nm < 3 {
            continue;
        }
        let mut ncand = 0i32;
        let mut nother = 0i32;
        let mut cur = CoverBest::empty();

        for mi in 0..nm {
            let em = h.slist_nth(members, mi)?;
            let em_expr = h.sec(em, 2)?[0];
            let pv = h.sexpr_u64(crate::scope_plan::SE_PLAIN_VAR, em_expr, 0)?;
            if pv == 0 {
                ncand = 0;
                break;
            }
            let vf = h.svar(pv)?;
            let varno = vf[0] as u32;
            let varattno = vf[1] as i16;
            if !h.sbms_empty(vf[3])? || !h.sbms_has(rels, varno as i32)? {
                ncand = 0;
                break;
            }
            let vt = h.svar_type(pv)?[0] as u32;
            if h.sbms_has(used, varno as i32)? || !is_int_type(vt) {
                nother += 1;
                continue;
            }
            let rok = h.ext(
                CV_COVER_SEMI_REL_OK,
                root,
                ec,
                varno as i32,
                &[],
                &[vt as i32],
                &mut [],
            )?;
            if rok[0] == 0 {
                nother += 1;
                continue;
            }
            let rel_relids = rok[1];
            let rel_rows = f64::from_bits(rok[2]);

            let mut other_ec = false;
            for oei in 0..nec {
                let oec = h.slist_nth(eq_classes, oei)?;
                if oec == ec {
                    continue;
                }
                let oecf = h.sec(oec, 0)?;
                let has_const_unbroken = (oecf[0] & 2) != 0 && (oecf[0] & 1) == 0;
                if !has_const_unbroken && h.sbms_overlap(oecf[2], rel_relids)? {
                    other_ec = true;
                    break;
                }
            }
            if !other_ec {
                for sji in 0..nsj {
                    let sj = h.slist_nth(join_info_list, sji)?;
                    let sjf = h.snode(sj, SN_SPECIAL_JOIN)?;
                    if h.sbms_has(sjf[1], varno as i32)?
                        && (sjf[0] != 4 || h.sbms_count(sjf[1])? != 1)
                    {
                        other_ec = true;
                        break;
                    }
                }
            }
            if other_ec {
                nother += 1;
                continue;
            }
            let has_idx = h.ext0(CV_REL_HAS_PAIRS_IDX, root, rels, varno as i32)?[0] != 0;
            ncand += 1;
            if cover_semi_cand_better(has_idx, rel_rows, varno, cur.varno, cur.indexed, cur.rows) {
                cur = CoverBest {
                    varno,
                    att: varattno,
                    rows: rel_rows,
                    indexed: has_idx,
                };
            }
        }
        if ncand >= 2
            && nother >= 1
            && cur.varno != 0
            && cover_semi_ec_better(cur.indexed, cur.rows, best.varno, best.indexed, best.rows)
        {
            best = cur;
        }
    }
    h.sbms_free(used)?;
    Ok((best.varno, best.att))
}

/// Matches `sift_agg_scope_outer_join`.
pub fn run_outer_join<H: PgAstHost>(h: &H, join_info_list: u64) -> Result<bool, H::Error> {
    let n = h.slist_len(join_info_list)?;
    for i in 0..n {
        let sj = h.slist_nth(join_info_list, i)?;
        let jt = h.snode(sj, SN_SPECIAL_JOIN)?[0];
        // JOIN_INNER == 0, JOIN_SEMI == 4
        if jt != 0 && jt != 4 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn match_single_rel_subquery<H: PgAstHost>(
    h: &H,
    sub: u64,
    expected_rel: u32,
    expected_member: i16,
) -> Result<Option<(i32, u64, i32)>, H::Error> {
    if h.ext0(CV_PLAIN_SELECT, sub, 0, 0)?[0] == 0 {
        return Ok(None);
    }
    let sqi = h.squery(sub, 0)?;
    if h.slist_len(sqi[3])? != 1 {
        return Ok(None);
    }
    let mut s_rtis = 0u64;
    let mut s_quals = 0u64;
    let mut s_semi = 0i32;
    if !flatten_cover_node(h, sqi[2], false, &mut s_rtis, &mut s_quals, &mut s_semi)?
        || h.slist_len(s_rtis)? != 1
    {
        return Ok(None);
    }
    let srti = h.slist_nth_int(s_rtis, 0)?;
    let ste = h.snode(h.slist_nth(sqi[3], 0)?, SN_TLE)?;
    if h.ext0(CV_PLAIN_REL_RTE, sub, u64::from(expected_rel), srti)?[0] == 0
        || !is_var_att(h, ste[0], srti, expected_member)?
    {
        return Ok(None);
    }
    Ok(Some((srti, s_quals, ste[1] as i32)))
}

/// Safe-Rust replacement for `cover_join` + `flatten_tree` using `SN_FROMEXPR`/`SN_JOINEXPR`/`SN_RTREF`.
pub(crate) fn flatten_cover_node<H: PgAstHost>(
    h: &H,
    n: u64,
    allow_semi: bool,
    rtis: &mut u64,
    quals: &mut u64,
    semi_rhs: &mut i32,
) -> Result<bool, H::Error> {
    crate::scope_plan::flatten_join_tree(h, n, rtis, quals, &mut |host, jf, r, q| {
        let has_alias = (jf[0] & 256) != 0;
        let jt = jf[0] & 0xFF;
        if has_alias {
            return Ok(false);
        }
        if jt == 0 {
            if jf[3] != 0 {
                let qs = host.sexpr_u64(crate::scope_plan::SE_ANDS_IMPLICIT, jf[3], 0)?;
                *q = host.slist_concat(*q, qs)?;
            }
            return Ok(flatten_cover_node(host, jf[1], allow_semi, r, q, semi_rhs)?
                && flatten_cover_node(host, jf[2], allow_semi, r, q, semi_rhs)?);
        }
        if !allow_semi || jt != 4 || *semi_rhs != 0 {
            return Ok(false);
        }
        if jf[3] != 0 {
            let qs = host.sexpr_u64(crate::scope_plan::SE_ANDS_IMPLICIT, jf[3], 0)?;
            *q = host.slist_concat(*q, qs)?;
        }
        let mut rhs_rtis = 0u64;
        if !flatten_cover_node(host, jf[1], false, r, q, semi_rhs)?
            || !flatten_cover_node(host, jf[2], false, &mut rhs_rtis, q, semi_rhs)?
            || host.slist_len(rhs_rtis)? != 1
        {
            return Ok(false);
        }
        *semi_rhs = host.slist_nth_int(rhs_rtis, 0)?;
        *r = host.slist_concat(*r, rhs_rtis)?;
        Ok(true)
    })
}
