//! Rewrites of scope memberships and the search for scopes in finished plans.

use sift_abi::pg::ARRAY_SUBLINK;
use std::collections::HashSet;

use crate::scope_plan::ScopeHost;

use crate::scope_plan::{
    SE_ANDS_EXPLICIT, SE_ANDS_IMPLICIT, SE_CONTAIN_VARS_LVL1, SE_CONTAIN_VOLATILE, SE_ELEM_ARRAY_TYPE, SN_FROMEXPR,
    SN_OPEXPR, SN_SCALAR_ARRAY_OP, SN_SUBLINK, SN_TLE, ST_OPEXPR, ST_PARAM, ST_SCALAR_ARRAY_OP, ST_SUBLINK, ST_VAR,
    ScopeHostExt,
};

#[derive(Debug, Default)]
pub struct ScopeKeys {
    pub columns: Vec<(u32, i32)>,
    pub relations: HashSet<u32>,
}

pub trait ScopeRewrite: ScopeHost {
    fn collect_scopes(&self, root: *mut sift_abi::PgNode) -> Result<ScopeKeys, Self::Error>;
    fn queries(&self, root: *mut sift_abi::PgNode) -> Result<Vec<*mut sift_abi::PgNode>, Self::Error>;
    fn reads_relations(&self, query: u64, relations: &HashSet<u32>) -> Result<bool, Self::Error>;
    fn make_in(&self, clause: u64, target: u64) -> Result<u64, Self::Error>;
    fn make_array_test(&self, clause: u64, var: u64) -> Result<u64, Self::Error>;
    fn set_quals(&self, jointree: u64, quals: u64);
}

/// Host extension opcodes (`ext_cb`).
pub(crate) const HO_PLAN_STEP: u32 = 300;
pub(crate) const HO_COLLECT_SCOPE_RELS: u32 = 301;
pub(crate) const HO_SUBLINK_IN_PLAN: u32 = 303;

fn plain_subselect<H: ScopeHost>(h: &H, q: u64) -> Result<bool, H::Error> {
    if q == 0 {
        return Ok(false);
    }
    let qi = h.squery(q, 0)?;
    // qi[0] bit 2: plain_subselect_flags (CMD_SELECT & !hasAggs & !hasWindowFuncs & !hasTargetSRFs &
    // !hasModifyingCTE & groupClause==NIL & groupingSets==NIL & havingQual==NULL & distinctClause==NIL &
    // sortClause==NIL & limitCount==NULL & limitOffset==NULL & rowMarks==NIL)
    if (qi[0] & (1 << 2)) == 0 {
        return Ok(false);
    }
    let tlist = qi[3];
    let mut nonjunk = 0i32;
    for item in h.slist_items(tlist)? {
        if h.snode(item, SN_TLE)?[2] == 0 {
            nonjunk += 1;
        }
    }
    if nonjunk != 1 {
        return Ok(false);
    }
    Ok(!h.sexpr_bool(SE_CONTAIN_VARS_LVL1, q, 0)? && !h.sexpr_bool(SE_CONTAIN_VOLATILE, q, 0)?)
}

fn output_of<H: ScopeHost>(h: &H, q: u64) -> Result<u64, H::Error> {
    let tlist = h.squery(q, 0)?[3];
    for te in h.slist_items(tlist)? {
        if h.snode(te, SN_TLE)?[2] == 0 {
            return Ok(te);
        }
    }
    Ok(0)
}

fn key_column<H: ScopeHost>(h: &H, key_pairs: &[(u32, i32)], q: u64, rti: i32, attno: i16) -> Result<bool, H::Error> {
    let rtable = h.squery(q, 0)?[1];
    let rte = h.slist_nth(rtable, rti - 1)?;
    let ri = h.srte(rte, 0)?;
    let rkind = ri[0] & 0xF;
    if rkind == 5 {
        let relid = h.srte(rte, 1)?[0] as u32;
        return Ok(key_pairs.iter().any(|&(r, a)| r == relid && a == i32::from(attno)));
    }
    let sq = if rkind == 2 { ri[1] } else { 0 };
    if sq == 0 {
        return Ok(false);
    }
    let sqi = h.squery(sq, 0)?;
    let sq_tlist = sqi[3];
    if attno < 1 || i32::from(attno) > h.slist_len(sq_tlist)? {
        return Ok(false);
    }
    let setop = h.squery(sq, 1)?[0];
    if setop != 0 {
        let srt = sqi[1];
        let mut all = true;
        let mut arms = 0i32;
        for arm in h.slist_items(srt)? {
            let ai = h.srte(arm, 0)?;
            if (ai[0] & 0xF) == 2 && ai[1] != 0 {
                let arm_q = ai[1];
                let arm_tl = h.squery(arm_q, 0)?[3];
                let te_e = h.snode(h.slist_nth(arm_tl, i32::from(attno) - 1)?, SN_TLE)?[0];
                if h.stag(te_e)? != ST_VAR {
                    all = false;
                } else {
                    let vf = h.svar(te_e)?;
                    if vf[2] != 0 || !key_column(h, key_pairs, arm_q, vf[0] as i32, vf[1] as i16)? {
                        all = false;
                    }
                }
                arms += 1;
            }
        }
        return Ok(all && arms > 0);
    }
    let te_e = h.snode(h.slist_nth(sq_tlist, i32::from(attno) - 1)?, SN_TLE)?[0];
    if h.stag(te_e)? != ST_VAR {
        return Ok(false);
    }
    let vf = h.svar(te_e)?;
    Ok(vf[2] == 0 && key_column(h, key_pairs, sq, vf[0] as i32, vf[1] as i16)?)
}

pub fn run_scope_rewrite<H: ScopeRewrite>(h: &H, root: *mut sift_abi::PgNode) -> Result<bool, H::Error> {
    let ScopeKeys { columns: key_pairs, relations } = h.collect_scopes(root)?;
    if relations.is_empty() {
        return Ok(false);
    }
    let mut found = 0i32;
    for query in h.queries(root)? {
        let q = query as u64;
        let jt = h.squery(q, 0)?[2];
        if jt == 0 {
            continue;
        }
        let jt_quals = h.snode(jt, SN_FROMEXPR)?[1];
        if jt_quals == 0 {
            continue;
        }
        let conj = h.sexpr_u64(SE_ANDS_IMPLICIT, jt_quals, 0)?;
        let mut out_quals = 0u64;
        let mut any = false;
        for c in h.slist_items(conj)? {
            let tag = h.stag(c)?;
            let mut repl = 0u64;
            if tag == ST_SCALAR_ARRAY_OP {
                let sa = h.snode(c, SN_SCALAR_ARRAY_OP)?;
                let use_or = sa[2] != 0;
                if use_or && let Some((_, a1)) = h.slist_pair(sa[0])? {
                    if h.stag(a1)? == ST_SUBLINK {
                        let slf = h.snode(a1, SN_SUBLINK)?;
                        if slf[0] == u64::from(ARRAY_SUBLINK)
                            && plain_subselect(h, slf[1])?
                            && h.reads_relations(slf[1], &relations)?
                        {
                            let te = output_of(h, slf[1])?;
                            let te_expr = h.snode(te, SN_TLE)?[0];
                            let arr_t = h.sexpr_type(a1)?.0;
                            let arr_elem = h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(arr_t), 0)? as u32;
                            if h.sexpr_type(te_expr)?.0 == arr_elem {
                                repl = h.make_in(c, te)?;
                            }
                        }
                    }
                }
            } else if tag == ST_SUBLINK {
                let slf = h.snode(c, SN_SUBLINK)?;
                // ANY_SUBLINK == 2
                if slf[0] == 2 && slf[2] != 0 && h.stag(slf[2])? == ST_OPEXPR {
                    let op = h.snode(slf[2], SN_OPEXPR)?;
                    if let Some((v, p2)) = h.slist_pair(op[0])? {
                        if h.stag(v)? == ST_VAR && h.stag(p2)? == ST_PARAM {
                            let vf = h.svar(v)?;
                            if vf[2] == 0
                                && plain_subselect(h, slf[1])?
                                && key_column(h, &key_pairs, q, vf[0] as i32, vf[1] as i16)?
                            {
                                let te = output_of(h, slf[1])?;
                                let te_expr = h.snode(te, SN_TLE)?[0];
                                let te_t = h.sexpr_type(te_expr)?.0;
                                if h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(te_t), 2)? != 0 {
                                    repl = h.make_array_test(c, v)?;
                                }
                            }
                        }
                    }
                }
            }
            if repl != 0 {
                any = true;
                found += 1;
                out_quals = h.slist_append(out_quals, repl)?;
            } else {
                out_quals = h.slist_append(out_quals, c)?;
            }
        }
        if any {
            let expl = h.sexpr_u64(SE_ANDS_EXPLICIT, out_quals, 0)?;
            h.set_quals(jt, expl);
        }
    }
    Ok(found > 0)
}

fn walk_plan_tree<H: ScopeHost, T, F>(h: &H, seeds: &[u64], mut visit: F) -> Result<Option<T>, H::Error>
where
    F: FnMut(&H, u64) -> Result<(Option<T>, [u64; 3]), H::Error>,
{
    let mut stack: Vec<u64> = seeds.iter().copied().filter(|&p| p != 0).collect();
    while let Some(p) = stack.pop() {
        let (hit, [left, right, kids]) = visit(h, p)?;
        if hit.is_some() {
            return Ok(hit);
        }
        if right != 0 {
            stack.push(right);
        }
        if left != 0 {
            stack.push(left);
        }
        for k in h.slist_items(kids)? {
            if k != 0 {
                stack.push(k);
            }
        }
    }
    Ok(None)
}

/// Matches `plan_has` + `stmt_has` in `src/agg/scope/host.c`.
///
/// `test_kind`: `0` = `reads_scope`, `1` = `sift_is_scope_scan`, `2` = `sift_is_agg_scan_excl_join_filter`.
pub fn run_stmt_has<H: ScopeHost>(h: &H, ps: u64, test_kind: i32) -> Result<bool, H::Error> {
    let info = h.ext0(HO_PLAN_STEP, ps, 0, 0)?;
    let mut seeds = vec![info[0]];
    for item in h.slist_items(info[1])? {
        seeds.push(item);
    }
    Ok(walk_plan_tree(h, &seeds, |host, plan| {
        let s = host.ext0(HO_PLAN_STEP, plan, 0, 1 + test_kind)?;
        Ok(((s[0] != 0).then_some(()), [s[1], s[2], s[3]]))
    })?
    .is_some())
}

fn plan_scans_scope<H: ScopeHost>(h: &H, ps: u64, rels: u64, root_plan: u64) -> Result<bool, H::Error> {
    Ok(walk_plan_tree(h, &[root_plan], |host, p| {
        let s = host.ext(HO_PLAN_STEP, p, ps, 10, &[rels], &[], &mut [])?;
        Ok(((s[0] != 0).then_some(()), [s[1], s[2], s[3]]))
    })?
    .is_some())
}

fn plan_has_lateral_scope<H: ScopeHost>(h: &H, ps: u64, rels: u64, root_plan: u64) -> Result<bool, H::Error> {
    Ok(walk_plan_tree(h, &[root_plan], |host, p| {
        let s = host.ext0(HO_PLAN_STEP, p, ps, 11)?;
        let hit = s[0] != 0 && plan_scans_scope(host, ps, rels, s[0])?;
        Ok((hit.then_some(()), [s[1], s[2], s[3]]))
    })?
    .is_some())
}

fn find_sublink_type<H: ScopeHost>(h: &H, root_plan: u64, plan_id: i32) -> Result<i32, H::Error> {
    Ok(walk_plan_tree(h, &[root_plan], |host, p| {
        let r = host.ext0(HO_SUBLINK_IN_PLAN, p, 0, plan_id)?;
        let st = r[0] as i32;
        Ok(((st >= 0).then_some(st), [r[1], r[2], r[3]]))
    })?
    .unwrap_or(-1))
}

/// Matches `sift_agg_scope_placed` returning `0` = NULL, `1` = lateral, `2` = array_sublink, `3` = other_subplan.
pub fn run_scope_placed<H: ScopeHost>(h: &H, ps: u64) -> Result<i32, H::Error> {
    if run_stmt_has(h, ps, 0)? {
        return Ok(0);
    }
    let rels = h.ext1(HO_COLLECT_SCOPE_RELS, ps)?;
    if rels == 0 {
        return Ok(0);
    }
    let info = h.ext0(HO_PLAN_STEP, ps, 0, 0)?;
    let plan_tree = info[0];
    let subplans = info[1];
    if plan_has_lateral_scope(h, ps, rels, plan_tree)? {
        return Ok(1);
    }
    if plan_scans_scope(h, ps, rels, plan_tree)? {
        return Ok(0);
    }
    let sub_items = h.slist_items(subplans)?;
    for (i, &sub) in sub_items.iter().enumerate() {
        let id = (i + 1) as i32;
        if !plan_scans_scope(h, ps, rels, sub)? {
            continue;
        }
        let mut st = find_sublink_type(h, plan_tree, id)?;
        for &item in &sub_items {
            if st >= 0 {
                break;
            }
            st = find_sublink_type(h, item, id)?;
        }
        return Ok(if st == ARRAY_SUBLINK as i32 { 2 } else { 3 });
    }
    Ok(0)
}
