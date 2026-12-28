//! Safe-Rust planner and runtime engines for `src/agg/scope/rewrite.c`,
//! `src/agg/scope/key_rels.c`, and `src/agg/scope/host.c`.

use sift_abi::pg::ARRAY_SUBLINK;
use std::collections::HashSet;

use crate::scope_plan::ScopeHost;

use crate::scope_plan::SE_ANDS_EXPLICIT;
use crate::scope_plan::SE_ANDS_IMPLICIT;
use crate::scope_plan::SE_CONTAIN_VARS_LVL1;
use crate::scope_plan::SE_CONTAIN_VOLATILE;
use crate::scope_plan::SE_ELEM_ARRAY_TYPE;
use crate::scope_plan::SE_HASHABLE_DET;
use crate::scope_plan::SE_NODE_QUIET;
use crate::scope_plan::SE_PLAIN_VAR;
use crate::scope_plan::SE_PULL_VARNOS;
use crate::scope_plan::SN_FROMEXPR;
use crate::scope_plan::SN_OPEXPR;
use crate::scope_plan::SN_SCALAR_ARRAY_OP;
use crate::scope_plan::SN_SUBLINK;
use crate::scope_plan::SN_TLE;
use crate::scope_plan::ST_OPEXPR;
use crate::scope_plan::ST_PARAM;
use crate::scope_plan::ST_SCALAR_ARRAY_OP;
use crate::scope_plan::ST_SUBLINK;
use crate::scope_plan::ST_VAR;
use crate::scope_plan::ScopeHostExt;
use crate::scope_plan::is_int_type;

/// Pure graph tree verification matching `side_is_tree` in `src/agg/scope/key_rels.c`.
///
/// Each edge is `(a_varno, b_varno, b_is_null, unique_a_ok, unique_b_ok)`.
pub fn verify_key_side_tree(
    root_varno: u32,
    root_unique_ok: bool,
    side_rels: &[u32],
    edges: &[(u32, u32, bool, bool, bool)],
) -> bool {
    if edges.len() != side_rels.len() || root_varno == 0 || !root_unique_ok {
        return false;
    }
    let mut reached: HashSet<u32> = HashSet::with_capacity(side_rels.len());
    reached.insert(root_varno);
    let mut used: Vec<bool> = edges.iter().map(|e| e.2).collect();
    let mut grew = true;
    while grew {
        grew = false;
        for (i, &(a, b, _, uniq_a, uniq_b)) in edges.iter().enumerate() {
            if used[i] {
                continue;
            }
            let has_a = reached.contains(&a);
            let has_b = reached.contains(&b);
            if has_a == has_b {
                if has_a {
                    return false;
                }
                continue;
            }
            let (child, uniq_ok) = if has_a { (b, uniq_b) } else { (a, uniq_a) };
            if !uniq_ok {
                return false;
            }
            reached.insert(child);
            used[i] = true;
            grew = true;
        }
    }
    if used.iter().any(|&u| !u) || reached.len() != side_rels.len() {
        return false;
    }
    side_rels.iter().all(|r| reached.contains(r))
}

#[derive(Debug)]
pub struct SideKeysScopeOkArgs {
    pub pairs_att_matches: bool,
    pub root_type: u32,
    pub key_type: u32,
    pub semi: bool,
    pub once: bool,
    pub by_month: bool,
    pub by_key: bool,
    pub nkey_rel_groups: i32,
    pub keys_listed: bool,
    pub key_count_ok: bool,
}
/// Pure eligibility check matching `side_keys_scope` in `src/agg/scope/key_rels.c`.
pub const fn side_keys_scope_ok(
    SideKeysScopeOkArgs {
        pairs_att_matches,
        root_type,
        key_type,
        semi,
        once,
        by_month,
        by_key,
        nkey_rel_groups,
        keys_listed,
        key_count_ok,
    }: SideKeysScopeOkArgs,
) -> bool {
    let type_ok = root_type == key_type || (is_int_type(root_type) && is_int_type(key_type));
    if !pairs_att_matches || !type_ok || semi || once {
        return false;
    }
    (!by_month || by_key || nkey_rel_groups > 0 || !keys_listed) && key_count_ok
}

#[derive(Debug, Default)]
pub struct ScopeKeys {
    pub columns: Vec<(u32, i32)>,
    pub relations: HashSet<u32>,
}

pub trait ScopeRewrite: ScopeHost {
    fn collect_scopes(&self, root: *mut sift_abi::PgNode) -> Result<ScopeKeys, Self::Error>;
    fn queries(
        &self,
        root: *mut sift_abi::PgNode,
    ) -> Result<Vec<*mut sift_abi::PgNode>, Self::Error>;
    fn reads_relations(&self, query: u64, relations: &HashSet<u32>) -> Result<bool, Self::Error>;
    fn make_in(&self, clause: u64, target: u64) -> Result<u64, Self::Error>;
    fn make_array_test(&self, clause: u64, var: u64) -> Result<u64, Self::Error>;
    fn set_quals(&self, jointree: u64, quals: u64);
}

/// Key-rels extension opcodes (`ext_cb`).
pub(crate) const KR_SIDE_REL_OK: u32 = 200;
pub(crate) const KR_EC_EQ_UNIQUE: u32 = 201;
pub(crate) const KR_OUT_WALK: u32 = 202;
pub(crate) const KR_TRY_PAIR: u32 = 203;
pub(crate) const KR_GROUP_EXPRS: u32 = 204;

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
    let nt = h.slist_len(tlist)?;
    let mut nonjunk = 0i32;
    for i in 0..nt {
        if h.snode(h.slist_nth(tlist, i)?, SN_TLE)?[2] == 0 {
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
    let nt = h.slist_len(tlist)?;
    for i in 0..nt {
        let te = h.slist_nth(tlist, i)?;
        if h.snode(te, SN_TLE)?[2] == 0 {
            return Ok(te);
        }
    }
    Ok(0)
}

fn key_column<H: ScopeHost>(
    h: &H,
    key_pairs: &[(u32, i32)],
    q: u64,
    rti: i32,
    attno: i16,
) -> Result<bool, H::Error> {
    let rtable = h.squery(q, 0)?[1];
    let rte = h.slist_nth(rtable, rti - 1)?;
    let ri = h.srte(rte, 0)?;
    let rkind = ri[0] & 0xF;
    if rkind == 5 {
        let relid = h.srte(rte, 1)?[0] as u32;
        return Ok(key_pairs
            .iter()
            .any(|&(r, a)| r == relid && a == i32::from(attno)));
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
        let nr = h.slist_len(srt)?;
        let mut all = true;
        let mut arms = 0i32;
        for i in 0..nr {
            let arm = h.slist_nth(srt, i)?;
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

pub fn run_scope_rewrite<H: ScopeRewrite>(
    h: &H,
    root: *mut sift_abi::PgNode,
) -> Result<bool, H::Error> {
    let ScopeKeys {
        columns: key_pairs,
        relations,
    } = h.collect_scopes(root)?;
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
        let nc = h.slist_len(conj)?;
        let mut out_quals = 0u64;
        let mut any = false;
        for ci in 0..nc {
            let c = h.slist_nth(conj, ci)?;
            let tag = h.stag(c)?;
            let mut repl = 0u64;
            if tag == ST_SCALAR_ARRAY_OP {
                let sa = h.snode(c, SN_SCALAR_ARRAY_OP)?;
                let use_or = sa[2] != 0;
                if use_or && h.slist_len(sa[0])? == 2 {
                    let a1 = h.slist_nth(sa[0], 1)?;
                    if h.stag(a1)? == ST_SUBLINK {
                        let slf = h.snode(a1, SN_SUBLINK)?;
                        if slf[0] == u64::from(ARRAY_SUBLINK)
                            && plain_subselect(h, slf[1])?
                            && h.reads_relations(slf[1], &relations)?
                        {
                            let te = output_of(h, slf[1])?;
                            let te_expr = h.snode(te, SN_TLE)?[0];
                            let arr_t = h.sexpr_type(a1)?.0;
                            let arr_elem =
                                h.sexpr_u64(SE_ELEM_ARRAY_TYPE, u64::from(arr_t), 0)? as u32;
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
                    if h.slist_len(op[0])? == 2 {
                        let v = h.slist_nth(op[0], 0)?;
                        let p2 = h.slist_nth(op[0], 1)?;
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

/// Result of [`run_key_rels_side`]: `(krels, pairs_col, root_var, grp_exprs)`.
pub(crate) type KeySideOut = (u64, u64, u64, u64);

/// Matches `side_of` + `side_is_tree` + `side_outputs_ok` in `src/agg/scope/key_rels.c`.
pub(crate) fn run_key_rels_side<H: ScopeHost>(
    h: &H,
    root: u64,
    fact_rti: i32,
    pairs_rti: i32,
    rels: u64,
    out_rel: u64,
    having: u64,
) -> Result<Option<KeySideOut>, H::Error> {
    let krels = h.sbms_del(h.sbms_del(h.sbms_copy(rels)?, fact_rti)?, pairs_rti)?;
    let mut side_vec = Vec::new();
    let mut r = -1i32;
    loop {
        r = h.sbms_next(krels, r)?;
        if r < 0 {
            break;
        }
        if h.ext0(KR_SIDE_REL_OK, root, 0, r)?[0] == 0 {
            return Ok(None);
        }
        side_vec.push(r as u32);
    }
    let nrels = side_vec.len();
    let ecs = h.srel(root, 1)?[0];
    let nec = h.slist_len(ecs)?;
    let mut edges: Vec<(u32, u32, bool, bool, bool)> = Vec::new();
    let mut pairs_col = 0u64;
    let mut root_var = 0u64;
    let mut root_unique = false;

    for i in 0..nec {
        let (ec, flags, members) = h.eclass(ecs, i)?;
        let nm = h.slist_len(members)?;
        let mut ec_rels = 0u64;
        for mi in 0..nm {
            let em = h.slist_nth(members, mi)?;
            let vnos = h.sexpr_u64(SE_PULL_VARNOS, root, h.sec(em, 2)?[0])?;
            ec_rels = h.sbms_union(ec_rels, vnos)?;
        }
        if !h.sbms_overlap(ec_rels, krels)? {
            continue;
        }
        // bit 2: ec_has_volatile, bit 1: ec_has_const
        if flags & 4 != 0 {
            return Ok(None);
        }
        if flags & 2 != 0 {
            if h.sbms_count(ec_rels)? != 1 {
                return Ok(None);
            }
            continue;
        }
        if nm == 1 {
            if !h.sbms_subset(ec_rels, krels)? {
                return Ok(None);
            }
            continue;
        }
        if nm != 2 || edges.len() == nrels {
            return Ok(None);
        }
        let mut vs = [0u64; 2];
        for (idx, slot) in vs.iter_mut().enumerate() {
            let em = h.slist_nth(members, idx as i32)?;
            let pv = h.sexpr_u64(SE_PLAIN_VAR, h.sec(em, 2)?[0], 0)?;
            if pv == 0 || !h.sbms_empty(h.svar(pv)?[3])? {
                return Ok(None);
            }
            *slot = pv;
        }
        let v0t = h.svar_type(vs[0])?[0] as u32;
        if h.ext0(KR_EC_EQ_UNIQUE, ec, u64::from(v0t), 0)?[0] == 0 {
            return Ok(None);
        }
        let v0f = h.svar(vs[0])?;
        let v1f = h.svar(vs[1])?;
        let (va, vb_opt) = if v1f[0] as i32 == pairs_rti {
            (vs[0], None)
        } else if v0f[0] as i32 == pairs_rti {
            (vs[1], None)
        } else {
            (vs[0], Some(vs[1]))
        };
        let check_unique = |v: u64| -> Result<Option<(u32, bool)>, H::Error> {
            let vf = h.svar(v)?;
            if !h.sbms_has(krels, vf[0] as i32)? {
                return Ok(None);
            }
            let u = h.ext(
                KR_EC_EQ_UNIQUE,
                root,
                ec,
                1,
                &[],
                &[vf[0] as i32, vf[1] as i32],
                &mut [],
            )?[0]
                != 0;
            Ok(Some((vf[0] as u32, u)))
        };
        let Some((va_no, ua)) = check_unique(va)? else {
            return Ok(None);
        };
        if let Some(vb) = vb_opt {
            let Some((vb_no, ub)) = check_unique(vb)? else {
                return Ok(None);
            };
            edges.push((va_no, vb_no, false, ua, ub));
        } else {
            if pairs_col != 0 {
                return Ok(None);
            }
            pairs_col = if v0f[0] as i32 == pairs_rti {
                vs[0]
            } else {
                vs[1]
            };
            root_var = va;
            root_unique = ua;
            edges.push((va_no, 0, true, ua, false));
        }
    }
    if root_var == 0 {
        return Ok(None);
    }
    let root_varno = h.svar(root_var)?[0] as u32;
    if !verify_key_side_tree(root_varno, root_unique, &side_vec, &edges) {
        return Ok(None);
    }
    let gexprs_all = h.ext0(KR_GROUP_EXPRS, root, 0, 0)?[0];
    let ng = h.slist_len(gexprs_all)?;
    let mut grp_exprs = 0u64;
    for i in 0..ng {
        let g = h.slist_nth(gexprs_all, i)?;
        let vnos = h.sexpr_u64(SE_PULL_VARNOS, root, g)?;
        let ov = h.sbms_overlap(vnos, krels)?;
        if !ov {
            h.sbms_free(vnos)?;
            continue;
        }
        let ok = h.sbms_subset(vnos, krels)?
            && h.sexpr_bool(SE_NODE_QUIET, g, 0)?
            && h.sexpr_bool(SE_HASHABLE_DET, g, 0)?;
        h.sbms_free(vnos)?;
        if !ok {
            return Ok(None);
        }
        if !h.slist_member(grp_exprs, g)? {
            grp_exprs = h.slist_append(grp_exprs, g)?;
        }
    }
    if h.ext(
        KR_OUT_WALK,
        root,
        krels,
        0,
        &[out_rel, having, grp_exprs],
        &[],
        &mut [],
    )?[0]
        == 0
    {
        return Ok(None);
    }
    Ok(Some((krels, pairs_col, root_var, grp_exprs)))
}

/// Matches `sift_agg_scope_try_key_rels` outer loop.
pub fn run_try_key_rels<H: ScopeHost>(
    h: &H,
    root: u64,
    rels: u64,
    out_rel: u64,
    having: u64,
) -> Result<bool, H::Error> {
    if h.srel(root, 2)?[0] != 0 || h.sbms_count(rels)? < 3 {
        return Ok(false);
    }
    let mut f = -1i32;
    loop {
        f = h.sbms_next(rels, f)?;
        if f < 0 {
            break;
        }
        if h.ext0(KR_TRY_PAIR, root, 0, f)?[0] == 0 {
            continue;
        }
        let mut s = -1i32;
        loop {
            s = h.sbms_next(rels, s)?;
            if s < 0 {
                break;
            }
            if s == f || h.ext(KR_TRY_PAIR, root, 1, f, &[], &[s], &mut [])?[0] == 0 {
                continue;
            }
            let Some((krels, pairs_col, root_var, grp_exprs)) =
                run_key_rels_side(h, root, f, s, rels, out_rel, having)?
            else {
                continue;
            };
            if h.ext(
                KR_TRY_PAIR,
                root,
                2,
                f,
                &[krels, pairs_col, root_var, grp_exprs],
                &[s],
                &mut [],
            )?[0]
                != 0
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn walk_plan_tree<H: ScopeHost, T, F>(
    h: &H,
    seeds: &[u64],
    mut visit: F,
) -> Result<Option<T>, H::Error>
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
        let nk = h.slist_len(kids)?;
        for i in 0..nk {
            let k = h.slist_nth(kids, i)?;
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
    let ns = h.slist_len(info[1])?;
    for i in 0..ns {
        seeds.push(h.slist_nth(info[1], i)?);
    }
    Ok(walk_plan_tree(h, &seeds, |host, plan| {
        let s = host.ext0(HO_PLAN_STEP, plan, 0, 1 + test_kind)?;
        Ok(((s[0] != 0).then_some(()), [s[1], s[2], s[3]]))
    })?
    .is_some())
}

fn plan_scans_scope<H: ScopeHost>(
    h: &H,
    ps: u64,
    rels: u64,
    root_plan: u64,
) -> Result<bool, H::Error> {
    Ok(walk_plan_tree(h, &[root_plan], |host, p| {
        let s = host.ext(HO_PLAN_STEP, p, ps, 10, &[rels], &[], &mut [])?;
        Ok(((s[0] != 0).then_some(()), [s[1], s[2], s[3]]))
    })?
    .is_some())
}

fn plan_has_lateral_scope<H: ScopeHost>(
    h: &H,
    ps: u64,
    rels: u64,
    root_plan: u64,
) -> Result<bool, H::Error> {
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
    let rels = h.ext0(HO_COLLECT_SCOPE_RELS, ps, 0, 0)?[0];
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
    let ns = h.slist_len(subplans)?;
    for i in 0..ns {
        let sub = h.slist_nth(subplans, i)?;
        let id = i + 1;
        if !plan_scans_scope(h, ps, rels, sub)? {
            continue;
        }
        let mut st = find_sublink_type(h, plan_tree, id)?;
        for j in 0..ns {
            if st >= 0 {
                break;
            }
            st = find_sublink_type(h, h.slist_nth(subplans, j)?, id)?;
        }
        return Ok(if st == ARRAY_SUBLINK as i32 { 2 } else { 3 });
    }
    Ok(0)
}
