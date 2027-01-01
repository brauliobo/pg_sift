//! Rewrites of scope memberships.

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
    type Query<'a>: Copy;
    fn query_parts(&self, query: Self::Query<'_>) -> (u64, u64);
    fn collect_scopes(&self, root: Self::Query<'_>) -> Result<ScopeKeys, Self::Error>;
    fn queries<'a>(&self, root: Self::Query<'a>) -> Result<Vec<Self::Query<'a>>, Self::Error>;
    fn reads_relations(&self, query: u64, relations: &HashSet<u32>) -> Result<bool, Self::Error>;
    fn make_in(&self, clause: u64, target: u64) -> Result<u64, Self::Error>;
    fn make_array_test(&self, clause: u64, var: u64) -> Result<u64, Self::Error>;
    fn set_quals(&self, jointree: u64, quals: u64);
}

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

fn key_column<H: ScopeHost>(
    h: &H,
    key_pairs: &[(u32, i32)],
    rtable: u64,
    rti: i32,
    attno: i16,
) -> Result<bool, H::Error> {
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
                let arm = h.squery(arm_q, 0)?;
                let arm_tl = arm[3];
                let te_e = h.snode(h.slist_nth(arm_tl, i32::from(attno) - 1)?, SN_TLE)?[0];
                if h.stag(te_e)? != ST_VAR {
                    all = false;
                } else {
                    let vf = h.svar(te_e)?;
                    if vf[2] != 0 || !key_column(h, key_pairs, arm[1], vf[0] as i32, vf[1] as i16)? {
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
    Ok(vf[2] == 0 && key_column(h, key_pairs, sqi[1], vf[0] as i32, vf[1] as i16)?)
}

pub fn run_scope_rewrite<H: ScopeRewrite>(h: &H, root: H::Query<'_>) -> Result<bool, H::Error> {
    let ScopeKeys { columns: key_pairs, relations } = h.collect_scopes(root)?;
    if relations.is_empty() {
        return Ok(false);
    }
    let mut found = 0i32;
    for query in h.queries(root)? {
        let (rtable, jt) = h.query_parts(query);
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
                                && key_column(h, &key_pairs, rtable, vf[0] as i32, vf[1] as i16)?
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
