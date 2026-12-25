//! Safe-Rust planner engines for `src/agg/scope/route_match.c` and
//! `src/agg/scope/route_plan.c`:
//! query/CTE/EXISTS/member routing, share decision logic, candidate dedup/eviction,
//! and route attachment/pricing orchestration.

use crate::cte_plan_ops::pg_host::PgAstHost;

use super::{
    SE_CONTAIN_SUBPLANS, SE_CONTAIN_VAR, SE_CONTAIN_VARS_LVL1, SE_CONTAIN_VOLATILE,
    SE_ELEM_ARRAY_TYPE, SE_PLAIN_VAR, ST_OPEXPR, ST_PARAM, ST_SUBLINK, ST_VAR, ScopeHostExt,
    is_int_type,
};
use super::{SN_OPEXPR, SN_PARAM, SN_SUBLINK, SN_TLE};

/// Route-max share threshold matching `ROUTE_SHARE_MAX` in `route_plan.c`.
pub const ROUTE_SHARE_MAX: f64 = 0.60;

/// Maximum route candidates kept per `AggPlan`.
pub const ROUTE_CANDS_MAX: usize = 8;

/// Route-why reason strings indexed by code `1..=6`.
pub const fn route_why_str(code: u8) -> Option<&'static str> {
    match code {
        1 => Some("no_router"),
        2 => Some("no_card_stats"),
        3 => Some("est_share >= 1"),
        4 => Some("est_share > 0.60"),
        5 => Some("no_keys"),
        6 => Some("ord != 0"),
        _ => None,
    }
}

/// Inverse mapping of [`route_why_str`].
pub fn route_why_to_code(why: Option<&str>) -> u8 {
    match why {
        Some("no_router") => 1,
        Some("no_card_stats") => 2,
        Some("est_share >= 1") => 3,
        Some("est_share > 0.60") => 4,
        Some("no_keys") => 5,
        Some("ord != 0") => 6,
        _ => 0,
    }
}

/// Pure predicate matching `routing_key` in `src/agg/scope/route_plan.c`.
pub const fn routing_key_ok(
    is_inner_or_semi: bool,
    is_src_attr: bool,
    kx: i32,
    kres: i32,
    first_row: bool,
    probed: bool,
) -> bool {
    is_inner_or_semi && is_src_attr && kx == 0 && kres == 0 && !first_row && !probed
}

/// Pure candidate comparison matching `sift_rs_route_cand_better` / `route_better`.
pub fn route_cand_better(share_a: f64, once_a: bool, share_b: f64, once_b: bool) -> bool {
    let a_prunes = share_a < 1.0;
    let b_prunes = share_b < 1.0;
    if a_prunes != b_prunes {
        return a_prunes;
    }
    if share_a != share_b {
        return share_a < share_b;
    }
    once_a && !once_b
}

/// Pure combined route share across a chain of scope routes (`sift_agg_scope_plan_route_share`).
pub fn combine_route_chain_shares(
    head_share: f64,
    head_why_code: u8,
    next_shares: &[f64],
) -> (f64, u8) {
    let mut share = head_share;
    let mut why = head_why_code;
    for &ns in next_shares {
        if ns < 1.0 {
            share = if share < 1.0 { share * ns } else { ns };
            why = 0;
        }
    }
    (share, why)
}

/// Pure `sift_agg_scope_route_price` decision: returns `Some(rshare)` if `key_share` updates.
pub fn route_price_join_share(input_rows: f64, rel_rows: f64, elem_tuples: Option<f64>) -> f64 {
    let mult = elem_tuples.map_or(1.0, |t| t.max(1.0));
    let denom = (rel_rows * mult).max(1.0);
    (input_rows / denom).min(1.0)
}

/// Route-match extension opcodes (`ext_cb`).
pub const RM_FLATTEN: u32 = 100;
pub const RM_INT_EQ_OP: u32 = 101;
pub const RM_PLAIN_REL_RTE: u32 = 102;
pub const RM_PRED_COVERS: u32 = 103;
pub const RM_KEY_CLAUSE: u32 = 104;
pub const RM_QUERY_RLS: u32 = 105;
pub const RM_MATCH_TWO_PATHS: u32 = 106;
pub const RM_LEG_INFO: u32 = 107;
pub const RM_RTE_JOIN_VAR: u32 = 108;
pub const RM_QUERY_SUB_OK: u32 = 109;
pub const RM_PLAN_MATCH_PREP: u32 = 110;
pub const RM_MEMBER_MATCHES: u32 = 111;
pub const RM_ROUTE_FIND_SCAN: u32 = 112;
pub const RM_ROUTE_MEMBERS_SCAN: u32 = 113;

/// Route-plan extension opcodes (`ext_cb`).
pub const RP_EQUAL_ATT_CHECK: u32 = 200;
pub const RP_ATTACH_PREP: u32 = 201;
pub const RP_ATTACH_DIM_KEY: u32 = 202;
pub const RP_CONSIDER_ONE: u32 = 203;
pub const RP_ATTACH_COMMIT: u32 = 204;
pub const RP_ATTACH_MEMBERS: u32 = 205;
pub const RP_ATTACH_ADVICE: u32 = 206;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VarRef {
    rti: i32,
    att: i16,
}

fn var_in(eq: &[VarRef], rti: i32, att: i16) -> bool {
    eq.iter().any(|v| v.rti == rti && v.att == att)
}

fn resolve_join_var<H: PgAstHost>(h: &H, d: u64, mut n: u64) -> Result<Option<VarRef>, H::Error> {
    let rtable = h.squery(d, 0)?[1];
    let rlen = h.slist_len(rtable)?;
    for _ in 0..8 {
        let (tag, inner) = h.strip_relabel(n)?;
        if inner == 0 || tag != ST_VAR {
            return Ok(None);
        }
        let vf = h.svar(inner)?;
        let varno = vf[0] as i32;
        let att = vf[1] as i16;
        if vf[2] != 0 || att <= 0 || varno < 1 || varno > rlen {
            return Ok(None);
        }
        let rte = h.slist_nth(rtable, varno - 1)?;
        let jr = h.ext0(RM_RTE_JOIN_VAR, rte, 0, i32::from(att))?;
        // jr[0] == 0: not RTE_JOIN -> return (varno, att)
        // jr[0] == 1: invalid join var -> None
        // jr[0] == 2: next alias var in jr[1]
        if jr[0] == 0 {
            return Ok(Some(VarRef { rti: varno, att }));
        }
        if jr[0] == 1 {
            return Ok(None);
        }
        n = jr[1];
    }
    Ok(None)
}

fn resolve_outer_var<H: PgAstHost>(h: &H, outer: u64, n: u64) -> Result<Option<VarRef>, H::Error> {
    let (tag, inner) = h.strip_relabel(n)?;
    if inner == 0 || tag != ST_VAR {
        return Ok(None);
    }
    let vf = h.svar(inner)?;
    if vf[2] != 1 {
        return Ok(None);
    }
    let varno = vf[0] as i32;
    let att = vf[1] as i16;
    let rtable = h.squery(outer, 0)?[1];
    let rlen = h.slist_len(rtable)?;
    if att <= 0 || varno < 1 || varno > rlen {
        return Ok(None);
    }
    let rte = h.slist_nth(rtable, varno - 1)?;
    let jr = h.ext0(RM_RTE_JOIN_VAR, rte, 0, i32::from(att))?;
    if jr[0] == 0 {
        return Ok(Some(VarRef { rti: varno, att }));
    }
    if jr[0] == 1 {
        return Ok(None);
    }
    resolve_join_var(h, outer, jr[1])
}

/// Matches `scope_any_sublink_lhs` in `src/agg/scope/route_match.c`.
pub fn run_any_sublink_lhs<H: PgAstHost>(h: &H, sl: u64) -> Result<u64, H::Error> {
    if sl == 0 {
        return Ok(0);
    }
    let slf = h.snode(sl, SN_SUBLINK)?;
    // ANY_SUBLINK == 2, slf[1] = subselect, slf[2] = testexpr, slf[3] = subselect is Query
    if slf[0] != 2 || slf[1] == 0 || slf[3] == 0 || slf[2] == 0 || h.stag(slf[2])? != ST_OPEXPR {
        return Ok(0);
    }
    if h.ext0(RM_INT_EQ_OP, slf[2], 0, 0)?[0] == 0 {
        return Ok(0);
    }
    let args = h.snode(slf[2], SN_OPEXPR)?[0];
    let (ltag, l) = h.strip_relabel(h.slist_nth(args, 0)?)?;
    let (rtag, r) = h.strip_relabel(h.slist_nth(args, 1)?)?;
    // PARAM_SUBLINK == 2
    if r != 0 && rtag == ST_PARAM && h.snode(r, SN_PARAM)?[0] == 2 {
        return Ok(l);
    }
    if l != 0 && ltag == ST_PARAM && h.snode(l, SN_PARAM)?[0] == 2 {
        return Ok(r);
    }
    Ok(0)
}

fn route_int_keys<H: PgAstHost>(h: &H, keys: u64) -> Result<bool, H::Error> {
    let t = h.sexpr_type(keys)?.0;
    let is_arr = h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(t), 1)? != 0;
    let base = if is_arr {
        h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(t), 0)? as u32
    } else {
        t
    };
    Ok(is_int_type(base))
}

fn route_exists_key<H: PgAstHost>(
    h: &H,
    outer: u64,
    outer_eq: &[VarRef],
    sub: u64,
    legs: u64,
    nlegs: i32,
    depth: i32,
) -> Result<Option<u64>, H::Error> {
    if depth >= 4 {
        return Ok(None);
    }
    let jt = h.squery(sub, 0)?[2];
    let mut rtis = 0u64;
    let mut quals = 0u64;
    if !flatten_route_node(h, jt, &mut rtis, &mut quals)? {
        return Ok(None);
    }
    let mut seeds: Vec<VarRef> = Vec::new();
    let nq = h.slist_len(quals)?;
    for i in 0..nq {
        let q = h.slist_nth(quals, i)?;
        if h.stag(q)? != ST_OPEXPR || h.ext0(RM_INT_EQ_OP, q, 0, 0)?[0] == 0 {
            continue;
        }
        let args = h.snode(q, SN_OPEXPR)?[0];
        let a0 = h.slist_nth(args, 0)?;
        let a1 = h.slist_nth(args, 1)?;
        let (ov, iv) = if let Some(o) = resolve_outer_var(h, outer, a0)? {
            (o, resolve_join_var(h, sub, a1)?)
        } else if let Some(o) = resolve_outer_var(h, outer, a1)? {
            (o, resolve_join_var(h, sub, a0)?)
        } else {
            continue;
        };
        if let Some(iv) = iv
            && h.slist_member_int(rtis, iv.rti)?
            && var_in(outer_eq, ov.rti, ov.att)
            && !var_in(&seeds, iv.rti, iv.att)
            && seeds.len() < 8
        {
            seeds.push(iv);
        }
    }
    if seeds.is_empty() {
        return Ok(None);
    }
    route_query_key_vars(h, sub, rtis, quals, &seeds, legs, nlegs, depth)
}

fn route_query_key<H: PgAstHost>(
    h: &H,
    d: u64,
    out_att: i16,
    legs: u64,
    nlegs: i32,
    depth: i32,
) -> Result<Option<u64>, H::Error> {
    if depth >= 4 || d == 0 || h.ext0(RM_QUERY_SUB_OK, d, 0, 0)?[0] == 0 {
        return Ok(None);
    }
    let qi = h.squery(d, 0)?;
    let tlist = qi[3];
    let nt = h.slist_len(tlist)?;
    let mut te_expr = 0u64;
    for i in 0..nt {
        let tf = h.snode(h.slist_nth(tlist, i)?, SN_TLE)?;
        if tf[2] == 0 && tf[1] as i16 == out_att {
            te_expr = tf[0];
            break;
        }
    }
    if te_expr == 0 {
        return Ok(None);
    }
    let Some(tv) = resolve_join_var(h, d, te_expr)? else {
        return Ok(None);
    };
    let mut rtis = 0u64;
    let mut quals = 0u64;
    if !flatten_route_node(h, qi[2], &mut rtis, &mut quals)? || !h.slist_member_int(rtis, tv.rti)? {
        return Ok(None);
    }
    route_query_key_vars(h, d, rtis, quals, &[tv], legs, nlegs, depth)
}

#[allow(clippy::too_many_arguments)]
fn route_query_key_vars<H: PgAstHost>(
    h: &H,
    d: u64,
    rtis: u64,
    quals: u64,
    seeds: &[VarRef],
    legs: u64,
    nlegs: i32,
    depth: i32,
) -> Result<Option<u64>, H::Error> {
    let mut eq: Vec<VarRef> = seeds.iter().copied().take(32).collect();
    let nq = h.slist_len(quals)?;
    loop {
        let mut changed = false;
        for i in 0..nq {
            let q = h.slist_nth(quals, i)?;
            if h.stag(q)? != ST_OPEXPR || h.ext0(RM_INT_EQ_OP, q, 0, 0)?[0] == 0 {
                continue;
            }
            let args = h.snode(q, SN_OPEXPR)?[0];
            let Some(lv) = resolve_join_var(h, d, h.slist_nth(args, 0)?)? else {
                continue;
            };
            let Some(rv) = resolve_join_var(h, d, h.slist_nth(args, 1)?)? else {
                continue;
            };
            if !h.slist_member_int(rtis, lv.rti)? || !h.slist_member_int(rtis, rv.rti)? {
                continue;
            }
            if var_in(&eq, lv.rti, lv.att) && !var_in(&eq, rv.rti, rv.att) && eq.len() < 32 {
                eq.push(rv);
                changed = true;
            } else if var_in(&eq, rv.rti, rv.att) && !var_in(&eq, lv.rti, lv.att) && eq.len() < 32 {
                eq.push(lv);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if nlegs == 1 {
        let li = h.ext0(RM_LEG_INFO, legs, 0, 0)?;
        let leg0_rel = li[0] as u32;
        let leg0_member = (li[1] & 0xFFFF) as i16;
        let leg0_key = ((li[1] >> 16) & 0xFFFF) as i16;
        let leg0_pred = li[2];
        for v in &eq {
            if h.ext0(RM_PLAIN_REL_RTE, d, u64::from(leg0_rel), v.rti)?[0] == 0
                || v.att != leg0_member
                || h.ext0(RM_PRED_COVERS, leg0_pred, quals, v.rti)?[0] == 0
            {
                continue;
            }
            for i in 0..nq {
                let q = h.slist_nth(quals, i)?;
                let kc = h.ext(
                    RM_KEY_CLAUSE,
                    q,
                    0,
                    v.rti,
                    &[],
                    &[i32::from(leg0_key)],
                    &mut [],
                )?;
                if kc[0] != 0
                    && kc[1] != 0
                    && !h.sexpr_bool(SE_CONTAIN_VAR, kc[1], 0)?
                    && !h.sexpr_bool(SE_CONTAIN_VOLATILE, kc[1], 0)?
                    && !h.sexpr_bool(SE_CONTAIN_SUBPLANS, kc[1], 0)?
                    && route_int_keys(h, kc[1])?
                {
                    return Ok(Some(kc[1]));
                }
            }
        }
    }
    for i in 0..nq {
        let q = h.slist_nth(quals, i)?;
        if h.stag(q)? != ST_SUBLINK {
            continue;
        }
        let slf = h.snode(q, SN_SUBLINK)?;
        // EXISTS_SUBLINK == 0
        if slf[0] == 0 {
            if slf[1] == 0 || slf[3] == 0 || h.ext0(RM_QUERY_SUB_OK, slf[1], 0, 1)?[0] == 0 {
                continue;
            }
            if let Some(k) = route_exists_key(h, d, &eq, slf[1], legs, nlegs, depth + 1)? {
                return Ok(Some(k));
            }
            continue;
        }
        let lhs = run_any_sublink_lhs(h, q)?;
        if lhs == 0 {
            continue;
        }
        let Some(v) = resolve_join_var(h, d, lhs)? else {
            continue;
        };
        if !var_in(&eq, v.rti, v.att) {
            continue;
        }
        let sub = slf[1];
        if h.sexpr_bool(SE_CONTAIN_VARS_LVL1, sub, 0)? || h.ext0(RM_QUERY_RLS, sub, 0, 0)?[0] != 0 {
            continue;
        }
        if nlegs == 1 {
            if let Some(k) = route_query_key(h, sub, 1, legs, nlegs, depth + 1)? {
                return Ok(Some(k));
            }
        } else if nlegs == 2 {
            let matched = h.ext0(RM_MATCH_TWO_PATHS, sub, legs, 0)?[0];
            if matched != 0
                && let Some(k) = route_query_key(h, matched, 1, legs, 1, depth + 1)?
            {
                return Ok(Some(k));
            }
        }
    }
    Ok(None)
}

/// Matches `sift_agg_scope_route_match_query` in `src/agg/scope/route_match.c`.
pub fn run_route_match_query<H: PgAstHost>(
    h: &H,
    p: u64,
    ord: i32,
    fact_att: i16,
    pairs_att: i16,
) -> Result<Option<u64>, H::Error> {
    let prep = h.ext(
        RM_PLAN_MATCH_PREP,
        p,
        0,
        ord,
        &[],
        &[i32::from(fact_att)],
        &mut [],
    )?;
    if prep[0] == 0 {
        return Ok(None);
    }
    let (pairs_raw, legs_ptr, nlegs) = (prep[1], prep[2], prep[3] as i32);
    route_query_key(h, pairs_raw, pairs_att, legs_ptr, nlegs, 0)
}

/// Matches `equal_att` in `src/agg/scope/route_plan.c`.
pub fn run_equal_att<H: PgAstHost>(
    h: &H,
    root: u64,
    fact_rti: u32,
    att: i16,
    target_r: i32,
) -> Result<i16, H::Error> {
    let ecs = h.srel(root, 1)?[0];
    let nec = h.slist_len(ecs)?;
    for i in 0..nec {
        let (ec, flags, members) = h.eclass(ecs, i)?;
        // bit 1: ec_has_const, bit 2: ec_has_volatile
        if flags & 6 != 0 {
            continue;
        }
        let nm = h.slist_len(members)?;
        let mut found_var = 0u64;
        let mut has_fact = false;
        for mi in 0..nm {
            let em = h.slist_nth(members, mi)?;
            let pv = h.sexpr_u64(SE_PLAIN_VAR, h.sec(em, 2)?[0], 0)?;
            if pv == 0 {
                continue;
            }
            let vf = h.svar(pv)?;
            if !h.sbms_empty(vf[3])? {
                continue;
            }
            if vf[0] as u32 == fact_rti && vf[1] as i16 == att {
                has_fact = true;
            }
            if vf[0] as i32 == target_r {
                found_var = pv;
            }
        }
        if has_fact && found_var != 0 {
            let vt = h.svar_type(found_var)?[0] as u32;
            if h.ext0(RP_EQUAL_ATT_CHECK, ec, u64::from(vt), 0)?[0] != 0 {
                return Ok(h.svar(found_var)?[1] as i16);
            }
        }
    }
    Ok(0)
}

/// Matches `sift_agg_scope_route_attach` candidate loop + dedup/eviction.
pub fn run_route_attach<H: PgAstHost>(h: &H, p: u64) -> Result<(), H::Error> {
    let prep = h.ext0(RP_ATTACH_PREP, p, 0, 0)?;
    if prep[0] == 0 {
        return Ok(());
    }
    let ndims = prep[1] as i32;
    let fact_rti = prep[2] as u32;
    let root = prep[3];
    let mut ncands = 0i32;
    let mut cand_dim = 0u64;
    let mut cand_fact = 0i16;
    let mut cand_member = 0i16;

    for d in 0..ndims {
        let dk0 = h.ext0(RP_ATTACH_DIM_KEY, p, 0, d)?;
        let nkeys = dk0[0] as i32;
        let dim = dk0[1];
        let dim_is_base = (dk0[2] & 1) != 0;
        let dim_relids = dk0[3];
        for k in 0..nkeys {
            let ki = h.ext(RP_ATTACH_DIM_KEY, p, 1, d, &[], &[k], &mut [])?;
            if ki[0] == 0 {
                continue;
            }
            let fatt = ki[1] as i16;
            let kcol = ki[2] as i16;
            let mut consider_one = |rel: u64, att: i16| -> Result<(), H::Error> {
                let r = h.ext(
                    RP_CONSIDER_ONE,
                    p,
                    dim,
                    d,
                    &[rel],
                    &[k, i32::from(fatt), i32::from(att), ncands],
                    &mut [],
                )?;
                ncands = r[0] as i32;
                Ok(())
            };
            if dim_is_base {
                consider_one(dim, kcol)?;
            } else {
                let mut rti = -1i32;
                loop {
                    rti = h.sbms_next(dim_relids, rti)?;
                    if rti < 0 {
                        break;
                    }
                    let rel = h.srel(root, 100 + rti)?[0];
                    if rel == 0 {
                        continue;
                    }
                    let att = run_equal_att(h, root, fact_rti, fatt, rti)?;
                    if att != 0 {
                        consider_one(rel, att)?;
                    }
                }
            }
            if ncands == 0 && cand_dim == 0 && dim_is_base && nkeys == 1 {
                cand_dim = dim;
                cand_fact = fatt;
                cand_member = kcol;
            }
        }
    }
    if ncands > 0 {
        let _ = h.ext0(RP_ATTACH_COMMIT, p, 0, ncands)?;
        return Ok(());
    }
    if h.ext0(RP_ATTACH_MEMBERS, p, 0, ndims)?[0] != 0 {
        return Ok(());
    }
    if cand_dim != 0 {
        let _ = h.ext(
            RP_ATTACH_ADVICE,
            p,
            cand_dim,
            0,
            &[],
            &[i32::from(cand_fact), i32::from(cand_member)],
            &mut [],
        )?;
    }
    Ok(())
}

/// Safe-Rust replacement for `route_join` + `sift_agg_scope_flatten` in `route_match.c`.
pub fn flatten_route_node<H: PgAstHost>(
    h: &H,
    n: u64,
    rtis: &mut u64,
    quals: &mut u64,
) -> Result<bool, H::Error> {
    super::flatten_join_tree(h, n, rtis, quals, &mut |host, jf, r, q| {
        let jt = jf[0] & 0xFF;
        if jt == 1 || jt == 5 {
            return flatten_route_node(host, jf[1], r, q);
        }
        if jt != 0 && jt != 4 {
            return Ok(false);
        }
        if jf[3] != 0 {
            let qs = host.sexpr_u64(super::SE_ANDS_IMPLICIT, jf[3], 0)?;
            *q = host.slist_concat(*q, qs)?;
        }
        Ok(flatten_route_node(host, jf[1], r, q)? && flatten_route_node(host, jf[2], r, q)?)
    })
}

/// Safe-Rust replacement for `route_member_matches` + `sift_agg_scope_route_members`.
pub fn run_route_members<H: PgAstHost>(
    h: &H,
    fact: u64,
    dim: u64,
    ix: u64,
    fact_att: i16,
    cap: i32,
) -> Result<i32, H::Error> {
    if cap <= 0 {
        return Ok(0);
    }
    let init = h.ext(
        RM_ROUTE_MEMBERS_SCAN,
        fact,
        dim,
        0,
        &[ix],
        &[i32::from(fact_att), cap],
        &mut [],
    )?;
    if init[0] == 0 {
        return Ok(0);
    }
    let mut n = init[1] as i32;
    let idxlist = init[2];
    if n >= cap {
        return Ok(n);
    }
    let ni = h.slist_len(idxlist)?;
    for i in 0..ni {
        let cand = h.slist_nth(idxlist, i)?;
        let r = h.ext(
            RM_ROUTE_MEMBERS_SCAN,
            cand,
            dim,
            1,
            &[ix],
            &[i32::from(fact_att), n],
            &mut [],
        )?;
        if r[0] != 0 {
            n += 1;
            if n >= cap {
                break;
            }
        }
    }
    Ok(n)
}

/// Pure dedup/eviction insertion into a fixed-size candidate table (for `route_plan.c`).
///
/// Returns `(action, slot, new_len)` where `action`: `0` = skip, `1` = write at `slot`.
pub fn route_cand_insert_slot(
    shares: &[f64],
    onces: &[bool],
    dup_idx: i32,
    cand_share: f64,
    cand_once: bool,
) -> (u8, usize, usize) {
    let n = shares.len().min(onces.len());
    if dup_idx >= 0 && (dup_idx as usize) < n {
        let idx = dup_idx as usize;
        if route_cand_better(cand_share, cand_once, shares[idx], onces[idx]) {
            return (1, idx, n);
        }
        return (0, idx, n);
    }
    if n < ROUTE_CANDS_MAX {
        return (1, n, n + 1);
    }
    let mut worst = 0usize;
    for i in 1..n {
        if route_cand_better(shares[worst], onces[worst], shares[i], onces[i]) {
            worst = i;
        }
    }
    if route_cand_better(cand_share, cand_once, shares[worst], onces[worst]) {
        (1, worst, n)
    } else {
        (0, worst, n)
    }
}
