//! Safe lateral key-query construction, scope/filter-dimension reachability,
//! index-order matching, row estimation, and join-tie collection moved out of
//! `src/agg/lateral_keys.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::ast::EK_VAR;
use crate::ast::PgAstHost;
use crate::ast::PgPtr;
use crate::ast::RTEK_CTE;
use crate::ast::RTEK_FUNCTION;
use crate::ast::RTEK_RELATION;
use crate::ast::RTEK_SUBQUERY;
use crate::ast::RTEK_VALUES;
use crate::pipe::JMODE_INNER_EQUI;
use crate::pipe::JMODE_RANGE_SEMI;
use crate::pipe::JMODE_RANGE_SMALL;
use crate::pipe::JMODE_SEMI_EQUI;
use crate::pipe::mode_preserves_dim;

pub(crate) const DEFAULT_NUM_DISTINCT: f64 = 200.0;
pub(crate) const ROLE_FACT: i32 = -2;
pub(crate) const ROLE_ELEM: i32 = -1;

#[derive(Copy, Clone, Debug, Default)]
pub struct RelSnap {
    pub relid: u32,
    pub relids: PgPtr,
    pub is_baserel: bool,
    pub has_lateral: bool,
    pub rtekind: u32,
    pub baserestrictinfo: PgPtr,
    pub joininfo: PgPtr,
    pub tuples: f64,
    pub rows: f64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct JoinDimSnap {
    pub rel: PgPtr,
    pub rels: PgPtr,
    pub mode: i32,
    pub lateral: bool,
}

/// Host callbacks specific to `src/agg/lateral_keys.c` on top of `PgAstHost`.
pub trait LateralKeysHost: PgAstHost {
    fn root_rel_array_size(&mut self, root: PgPtr) -> Result<usize, Self::Err>;
    fn root_simple_rel(&mut self, root: PgPtr, r: usize) -> Result<PgPtr, Self::Err>;
    fn root_rtable_len(&mut self, root: PgPtr) -> Result<usize, Self::Err>;
    fn root_outer_join_rels(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err>;
    fn root_join_info_list(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err>;
    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err>;
    fn root_parse_ctelist(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err>;
    fn planner_rt_fetch(&mut self, root: PgPtr, r: u32) -> Result<PgPtr, Self::Err>;
    fn rel_snap(&mut self, rel: PgPtr) -> Result<RelSnap, Self::Err>;
    fn shape_meta(&mut self, sh: PgPtr) -> Result<(PgPtr, usize), Self::Err>;
    fn shape_dim(&mut self, sh: PgPtr, d: usize) -> Result<JoinDimSnap, Self::Err>;
    fn shape_elem_key_rel(&mut self, sh: PgPtr, relid: u32) -> Result<PgPtr, Self::Err>;
    fn join_role(&mut self, sh: PgPtr, var: PgPtr) -> Result<i32, Self::Err>;

    fn bms_is_member(&mut self, x: u32, a: PgPtr) -> Result<bool, Self::Err>;
    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err>;
    fn bms_overlap(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err>;
    fn bms_num_members(&mut self, a: PgPtr) -> Result<usize, Self::Err>;
    fn bms_singleton(&mut self, a: PgPtr) -> Result<Option<u32>, Self::Err>;
    fn bms_members(&mut self, a: PgPtr) -> Result<Vec<u32>, Self::Err>;
    fn bms_add_member(&mut self, a: PgPtr, x: u32) -> Result<PgPtr, Self::Err>;
    fn bms_add_members(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err>;
    fn bms_difference(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err>;
    fn bms_copy(&mut self, a: PgPtr) -> Result<PgPtr, Self::Err>;
    fn bms_free(&mut self, a: PgPtr) -> Result<(), Self::Err>;

    fn sj_info(&mut self, sj: PgPtr) -> Result<(i32, PgPtr, PgPtr, PgPtr, u32), Self::Err>;
    fn rinfo_info(&mut self, ri: PgPtr) -> Result<(PgPtr, PgPtr, bool), Self::Err>;
    fn gen_join_implied_eqs(
        &mut self,
        root: PgPtr,
        all: PgPtr,
        outer: PgPtr,
        rel: PgPtr,
    ) -> Result<PgPtr, Self::Err>;
    fn pull_var_clause(&mut self, node: PgPtr) -> Result<PgPtr, Self::Err>;

    fn rinfos_may_raise(&mut self, l: PgPtr) -> Result<bool, Self::Err>;
    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn node_volatile(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn node_has_subplans(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn node_has_param(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn node_has_vars_lvl1(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn node_has_var_clause(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn rel_has_subclass(&mut self, relid: u32) -> Result<bool, Self::Err>;
    fn query_has_mod_or_rowmarks(&mut self, q: PgPtr) -> Result<bool, Self::Err>;
    fn remap_columns_ok(&mut self, n: PgPtr, map: &[u32]) -> Result<(PgPtr, bool), Self::Err>;

    fn filter_dim_keys_unique(
        &mut self,
        root: PgPtr,
        rel: PgPtr,
        have: PgPtr,
        semi_mode: bool,
        is_plain_rel: bool,
    ) -> Result<bool, Self::Err>;

    fn keys_query_build(
        &mut self,
        root: PgPtr,
        rels: PgPtr,
        quals: PgPtr,
        cols: PgPtr,
        map: &[u32],
    ) -> Result<PgPtr, Self::Err>;

    fn keys_order_apply(
        &mut self,
        q: PgPtr,
        cols: PgPtr,
        keys: PgPtr,
        probes: PgPtr,
        scan: PgPtr,
    ) -> Result<(), Self::Err>;

    fn fact_filtered_rows(&mut self, root: PgPtr, fact: PgPtr) -> Result<f64, Self::Err>;
    fn var_num_distinct(&mut self, root: PgPtr, var: PgPtr) -> Result<f64, Self::Err>;
}

const JOIN_INNER: i32 = 0;
const JOIN_FULL: i32 = 2;
const JOIN_SEMI: i32 = 4;

/// Implements `sift_agg_outer_cols_match`.
pub fn outer_cols_match<H: PgAstHost>(
    h: &mut H,
    cols: PgPtr,
    probes: PgPtr,
) -> Result<bool, H::Err> {
    let nc = h.list_len(cols)?;
    if nc == 0 {
        return Ok(false);
    }
    let np = h.list_len(probes)?;
    let mut pvars = Vec::with_capacity(np);
    for i in 0..np {
        let p = h.list_nth(probes, i)?;
        if h.expr_kind(p)? != EK_VAR {
            return Ok(false);
        }
        let vi = h.var_info(p)?;
        pvars.push((vi.varno, vi.varattno));
    }
    for i in 0..nc {
        let c = h.list_nth(cols, i)?;
        let vi = h.var_info(c)?;
        if !pvars
            .iter()
            .any(|&(vn, va)| vn == vi.varno && va == vi.varattno)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn filter_rte_ok<H: LateralKeysHost>(h: &mut H, root: PgPtr, rte: PgPtr) -> Result<bool, H::Err> {
    let ri = h.rte_info(root, rte)?;
    if ri.has_tablesample || ri.has_sec_quals || ri.has_rls {
        return Ok(false);
    }
    match ri.kind {
        RTEK_RELATION => Ok(true),
        RTEK_CTE => {
            if ri.self_reference {
                return Ok(false);
            }
            let mut owner = root;
            for _ in 0..ri.ctelevelsup {
                if owner == 0 {
                    break;
                }
                owner = h.root_parent(owner)?;
            }
            if owner == 0 {
                return Ok(false);
            }
            let ctes = h.root_parse_ctelist(owner)?;
            let n = h.list_len(ctes)?;
            let mut found = 0u64;
            for i in 0..n {
                let c = h.list_nth(ctes, i)?;
                let (cname, _, _) = h.cte_info(c)?;
                if h.cstr_eq(cname, ri.ctename)? {
                    found = c;
                }
            }
            if found == 0 {
                return Ok(false);
            }
            let (_, recursive, cq) = h.cte_info(found)?;
            Ok(!recursive && cq != 0 && !h.node_volatile(cq)? && !h.node_may_raise(cq)?)
        }
        RTEK_SUBQUERY => {
            if ri.subquery == 0
                || ri.security_barrier
                || ri.lateral
                || h.query_has_mod_or_rowmarks(ri.subquery)?
            {
                return Ok(false);
            }
            Ok(!h.node_volatile(ri.subquery)?
                && !h.node_has_vars_lvl1(ri.subquery)?
                && !h.node_may_raise(ri.subquery)?)
        }
        RTEK_VALUES => Ok(!h.node_volatile(ri.values_lists)?
            && !h.node_may_raise(ri.values_lists)?
            && !h.node_has_vars_lvl1(ri.values_lists)?
            && !h.node_has_subplans(ri.values_lists)?
            && !h.node_has_param(ri.values_lists)?),
        _ => Ok(false),
    }
}

fn filter_rel_ok<H: LateralKeysHost>(h: &mut H, root: PgPtr, rel: PgPtr) -> Result<bool, H::Err> {
    if rel == 0 {
        return Ok(false);
    }
    let rs = h.rel_snap(rel)?;
    if !rs.is_baserel || rs.has_lateral {
        return Ok(false);
    }
    let rte = h.planner_rt_fetch(root, rs.relid)?;
    Ok(filter_rte_ok(h, root, rte)?
        && !h.rinfos_may_raise(rs.baserestrictinfo)?
        && !h.node_volatile(rs.baserestrictinfo)?)
}

fn tie_ok<H: LateralKeysHost>(
    h: &mut H,
    all: PgPtr,
    rel_ids: PgPtr,
    ri: PgPtr,
) -> Result<bool, H::Err> {
    let (clause, req, _) = h.rinfo_info(ri)?;
    if !h.bms_is_subset(req, all)?
        || !h.bms_overlap(req, rel_ids)?
        || h.bms_num_members(req)? < 2
        || h.node_may_raise(clause)?
        || h.node_volatile(clause)?
        || h.node_has_subplans(clause)?
        || h.node_has_param(clause)?
    {
        return Ok(false);
    }
    let joins = h.pull_var_clause(clause)?;
    let n = h.list_len(joins)?;
    for i in 0..n {
        let v = h.list_nth(joins, i)?;
        let vi = h.var_info(v)?;
        if vi.varlevelsup != 0 || !h.bms_is_member(vi.varno, all)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Implements `sift_agg_keys_add_scope_rel`.
pub(crate) fn keys_add_scope_rel<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    r: i32,
    rels: &mut PgPtr,
) -> Result<(), H::Err> {
    let sz = h.root_rel_array_size(root)?;
    if r <= 0 || (r as usize) >= sz {
        return Ok(());
    }
    let rel = h.root_simple_rel(root, r as usize)?;
    if rel == 0 {
        return Ok(());
    }
    let rs = h.rel_snap(rel)?;
    if !rs.is_baserel || rs.has_lateral || h.list_member_ptr(*rels, rel)? {
        return Ok(());
    }
    let sjs = h.root_join_info_list(root)?;
    for i in 0..h.list_len(sjs)? {
        let sj = h.list_nth(sjs, i)?;
        let (jtype, syn_rh, _, _, _) = h.sj_info(sj)?;
        if jtype != JOIN_INNER && jtype != JOIN_SEMI && h.bms_is_member(r as u32, syn_rh)? {
            return Ok(());
        }
    }
    let rte = h.planner_rt_fetch(root, r as u32)?;
    let ri = h.rte_info(root, rte)?;
    let kind_ok = ri.kind == RTEK_RELATION
        || (ri.kind == RTEK_CTE && !ri.self_reference)
        || ri.kind == RTEK_VALUES
        || ri.kind == RTEK_SUBQUERY;
    if !kind_ok {
        return Ok(());
    }
    if ri.kind == RTEK_SUBQUERY
        && (ri.subquery == 0
            || ri.security_barrier
            || ri.lateral
            || h.query_has_mod_or_rowmarks(ri.subquery)?
            || h.node_volatile(ri.subquery)?
            || h.node_has_vars_lvl1(ri.subquery)?
            || h.node_may_raise(ri.subquery)?)
    {
        return Ok(());
    }
    if h.rinfos_may_raise(rs.baserestrictinfo)? {
        return Ok(());
    }
    for i in 0..h.list_len(rs.baserestrictinfo)? {
        let rinfo = h.list_nth(rs.baserestrictinfo, i)?;
        let (cl, _, _) = h.rinfo_info(rinfo)?;
        if h.node_volatile(cl)? || h.node_has_subplans(cl)? || h.node_has_param(cl)? {
            return Ok(());
        }
    }
    if ri.kind == RTEK_RELATION && (ri.has_rls || h.rel_has_subclass(ri.relid)?) {
        return Ok(());
    }
    if ri.kind == RTEK_VALUES
        && (h.node_volatile(ri.values_lists)?
            || h.node_may_raise(ri.values_lists)?
            || h.node_has_var_clause(ri.values_lists)?
            || h.node_has_subplans(ri.values_lists)?
            || h.node_has_param(ri.values_lists)?)
    {
        return Ok(());
    }
    let mut all = 0u64;
    for i in 0..h.list_len(*rels)? {
        let prev = h.list_nth(*rels, i)?;
        let prs = h.rel_snap(prev)?;
        if (prs.relid as usize) < sz && h.root_simple_rel(root, prs.relid as usize)? != 0 {
            all = h.bms_add_members(all, prs.relids)?;
        }
    }
    all = h.bms_add_members(all, rs.relids)?;
    let diff = h.bms_difference(all, rs.relids)?;
    let eqs = h.gen_join_implied_eqs(root, all, diff, rel)?;
    let ties = h.list_concat(eqs, rs.joininfo)?;
    let mut has_tie = false;
    for i in 0..h.list_len(ties)? {
        let rinfo = h.list_nth(ties, i)?;
        if tie_ok(h, all, rs.relids, rinfo)? {
            has_tie = true;
            break;
        }
    }
    if has_tie {
        *rels = h.list_append(*rels, rel)?;
    }
    Ok(())
}

fn clause_connects_rel<H: LateralKeysHost>(
    h: &mut H,
    ri: PgPtr,
    relid: u32,
    reached: PgPtr,
    with_rel: PgPtr,
    map: &[u32],
) -> Result<bool, H::Err> {
    let (clause, req, pseudo) = h.rinfo_info(ri)?;
    if pseudo
        || !h.bms_is_member(relid, req)?
        || !h.bms_overlap(req, reached)?
        || !h.bms_is_subset(req, with_rel)?
        || h.node_may_raise(clause)?
        || h.node_volatile(clause)?
    {
        return Ok(false);
    }
    let (_, ok) = h.remap_columns_ok(clause, map)?;
    Ok(ok)
}

fn rel_connects_to_reached<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    cand: PgPtr,
    cand_relid: u32,
    cand_joininfo: PgPtr,
    reached: PgPtr,
    map: &mut [u32],
) -> Result<bool, H::Err> {
    let copied = h.bms_copy(reached)?;
    let with_rel = h.bms_add_member(copied, cand_relid)?;
    map[cand_relid as usize] = 1;
    let eqs = h.gen_join_implied_eqs(root, with_rel, reached, cand)?;
    let mut connected = false;
    for i in 0..h.list_len(eqs)? {
        let ri = h.list_nth(eqs, i)?;
        if clause_connects_rel(h, ri, cand_relid, reached, with_rel, map)? {
            connected = true;
        }
    }
    if !connected {
        for i in 0..h.list_len(cand_joininfo)? {
            let ri = h.list_nth(cand_joininfo, i)?;
            if clause_connects_rel(h, ri, cand_relid, reached, with_rel, map)? {
                connected = true;
            }
        }
    }
    map[cand_relid as usize] = 0;
    h.bms_free(with_rel)?;
    Ok(connected)
}

/// Implements `sift_agg_key_filter_rels`.
pub(crate) fn key_filter_rels<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    sh: PgPtr,
    at: usize,
    mut rels: PgPtr,
) -> Result<PgPtr, H::Err> {
    let sz = h.root_rel_array_size(root)?;
    let mut map = vec![0u32; sz.max(1)];
    let mut reached = 0u64;
    for i in 0..h.list_len(rels)? {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        let rid = rs.relid as usize;
        if rid > 0 && rid < sz && h.root_simple_rel(root, rid)? != 0 {
            reached = h.bms_add_members(reached, rs.relids)?;
            map[rid] = 1;
        }
    }
    let sjs = h.root_join_info_list(root)?;
    let nsj = h.list_len(sjs)?;
    let oj_rels = h.root_outer_join_rels(root)?;
    for d in 0..at {
        let dim = h.shape_dim(sh, d)?;
        if dim.lateral
            || dim.rel == 0
            || (dim.mode != JMODE_INNER_EQUI && dim.mode != JMODE_SEMI_EQUI)
        {
            continue;
        }
        let mut unsafe_sj = false;
        for j in 0..nsj {
            let sj = h.list_nth(sjs, j)?;
            let (jtype, _, min_rh, min_lh, ojrelid) = h.sj_info(sj)?;
            if jtype != JOIN_SEMI
                && (h.bms_overlap(min_rh, dim.rels)?
                    || (jtype == JOIN_FULL && h.bms_overlap(min_lh, dim.rels)?)
                    || (ojrelid != 0 && h.bms_is_member(ojrelid, dim.rels)?))
            {
                unsafe_sj = true;
                break;
            }
        }
        if unsafe_sj {
            continue;
        }
        let d_base = h.bms_difference(dim.rels, oj_rels)?;
        let members = h.bms_members(d_base)?;
        let mut has_filter = dim.mode == JMODE_SEMI_EQUI || members.len() > 1;
        let mut dim_ok = true;
        let mut cands: Vec<(PgPtr, u32, PgPtr)> = Vec::new();
        for r in members {
            let rel = if (r as usize) < sz {
                h.root_simple_rel(root, r as usize)?
            } else {
                0
            };
            if rel == 0 || !filter_rel_ok(h, root, rel)? {
                dim_ok = false;
                break;
            }
            let rs = h.rel_snap(rel)?;
            if rs.baserestrictinfo != 0 {
                has_filter = true;
            }
            cands.push((rel, rs.relid, rs.joininfo));
        }
        if !dim_ok || !has_filter || cands.is_empty() {
            h.bms_free(d_base)?;
            continue;
        }
        let mut d_reached = h.bms_copy(reached)?;
        let mut progress = true;
        while progress {
            progress = false;
            for &(cand, rid, joininfo) in &cands {
                if h.bms_is_member(rid, d_reached)? {
                    continue;
                }
                if rel_connects_to_reached(h, root, cand, rid, joininfo, d_reached, &mut map)? {
                    d_reached = h.bms_add_member(d_reached, rid)?;
                    map[rid as usize] = 1;
                    progress = true;
                }
            }
        }
        if h.bms_is_subset(d_base, d_reached)? {
            h.bms_free(reached)?;
            reached = d_reached;
            for &(cand, _, _) in &cands {
                rels = h.list_append_unique_ptr(rels, cand)?;
            }
        } else {
            for &(_, rid, _) in &cands {
                if !h.bms_is_member(rid, reached)? {
                    map[rid as usize] = 0;
                }
            }
            h.bms_free(d_reached)?;
        }
        h.bms_free(d_base)?;
    }
    h.bms_free(reached)?;
    Ok(rels)
}

/// Implements `sift_agg_keys_rows`.
pub fn keys_rows<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    rels: PgPtr,
    cols: PgPtr,
) -> Result<f64, H::Err> {
    let fact = h.list_nth(rels, 0)?;
    let mut rows = h.fact_filtered_rows(root, fact)?;
    for i in 1..h.list_len(rels)? {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        if rs.has_lateral || rs.rtekind == RTEK_FUNCTION {
            rows *= rs.rows.max(1.0);
        } else if rs.rtekind == RTEK_RELATION && rs.tuples > 0.0 {
            rows *= (rs.rows.max(1.0) / rs.tuples).min(1.0);
        }
    }
    let sz = h.root_rel_array_size(root)?;
    let mut keys = 1.0f64;
    for i in 0..h.list_len(cols)? {
        let c = h.list_nth(cols, i)?;
        let vi = h.var_info(c)?;
        if (vi.varno as usize) >= sz || h.root_simple_rel(root, vi.varno as usize)? == 0 {
            keys *= DEFAULT_NUM_DISTINCT;
        } else {
            keys *= h.var_num_distinct(root, c)?;
        }
    }
    Ok(rows.min(keys))
}

fn filter_dim_ok<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    dim: &JoinDimSnap,
    have: PgPtr,
) -> Result<bool, H::Err> {
    let Some(r) = h.bms_singleton(dim.rels)? else {
        return Ok(false);
    };
    let sz = h.root_rel_array_size(root)?;
    if r == 0 || (r as usize) >= sz {
        return Ok(false);
    }
    let rel = h.root_simple_rel(root, r as usize)?;
    if rel == 0 {
        return Ok(false);
    }
    let rs = h.rel_snap(rel)?;
    if !rs.is_baserel || rs.has_lateral {
        return Ok(false);
    }
    let rte = h.planner_rt_fetch(root, rs.relid)?;
    if !filter_rte_ok(h, root, rte)? {
        return Ok(false);
    }
    for i in 0..h.list_len(rs.baserestrictinfo)? {
        let ri = h.list_nth(rs.baserestrictinfo, i)?;
        let (cl, _, _) = h.rinfo_info(ri)?;
        if h.node_may_raise(cl)? || h.node_volatile(cl)? {
            return Ok(false);
        }
    }
    let rinfo = h.rte_info(root, rte)?;
    h.filter_dim_keys_unique(
        root,
        rel,
        have,
        dim.mode == JMODE_SEMI_EQUI,
        rinfo.kind == RTEK_RELATION,
    )
}

/// Implements `sift_agg_keys_filter_dims`.
pub(crate) fn keys_filter_dims<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    sh: PgPtr,
    at: usize,
    mut rels: PgPtr,
) -> Result<PgPtr, H::Err> {
    let (_, nd) = h.shape_meta(sh)?;
    for j in 0..nd {
        let dim = h.shape_dim(sh, j)?;
        if mode_preserves_dim(dim.mode) {
            return Ok(rels);
        }
    }
    let mut have = 0u64;
    for i in 0..h.list_len(rels)? {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        have = h.bms_add_members(have, rs.relids)?;
    }
    let sz = h.root_rel_array_size(root)?;
    let mut added = true;
    while added {
        added = false;
        for i in 0..nd {
            if i == at {
                continue;
            }
            let dim = h.shape_dim(sh, i)?;
            if dim.lateral {
                continue;
            }
            let mode_ok = dim.mode == JMODE_SEMI_EQUI || (i < at && dim.mode == JMODE_INNER_EQUI);
            if !mode_ok {
                continue;
            }
            let Some(r) = h.bms_singleton(dim.rels)? else {
                continue;
            };
            if r == 0 || (r as usize) >= sz {
                continue;
            }
            let rel = h.root_simple_rel(root, r as usize)?;
            if rel == 0 || h.list_member_ptr(rels, rel)? || !filter_dim_ok(h, root, &dim, have)? {
                continue;
            }
            let rs = h.rel_snap(rel)?;
            rels = h.list_append(rels, rel)?;
            have = h.bms_add_members(have, rs.relids)?;
            added = true;
        }
    }
    Ok(rels)
}

fn key_rel<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    sh: PgPtr,
    at: usize,
    col: PgPtr,
) -> Result<PgPtr, H::Err> {
    let role = h.join_role(sh, col)?;
    let vi = h.var_info(col)?;
    let rte = h.planner_rt_fetch(root, vi.varno)?;
    let rinfo = h.rte_info(root, rte)?;
    if role == ROLE_ELEM {
        let rel = h.shape_elem_key_rel(sh, vi.varno)?;
        return Ok(if rel != 0 && rinfo.kind == RTEK_FUNCTION {
            rel
        } else {
            0
        });
    }
    let sz = h.root_rel_array_size(root)?;
    if (vi.varno as usize) >= sz {
        return Ok(0);
    }
    let rel = h.root_simple_rel(root, vi.varno as usize)?;
    if rel == 0 {
        return Ok(0);
    }
    if role == ROLE_FACT {
        return Ok(rel);
    }
    if role >= 0 && (role as usize) < at {
        let dim = h.shape_dim(sh, role as usize)?;
        let rs = h.rel_snap(rel)?;
        let ok_kind = matches!(
            rinfo.kind,
            RTEK_RELATION | RTEK_SUBQUERY | RTEK_CTE | RTEK_VALUES
        );
        if !dim.lateral && !rs.has_lateral && ok_kind {
            return Ok(rel);
        }
    }
    Ok(0)
}

/// Implements `sift_agg_key_rels`.
pub fn key_rels<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    sh: PgPtr,
    at: usize,
    cols: PgPtr,
) -> Result<PgPtr, H::Err> {
    let (fact, _) = h.shape_meta(sh)?;
    let mut rels = h.list_append(0, fact)?;
    for i in 0..h.list_len(cols)? {
        let c = h.list_nth(cols, i)?;
        let rel = key_rel(h, root, sh, at, c)?;
        if rel == 0 {
            return Ok(0);
        }
        rels = h.list_append_unique_ptr(rels, rel)?;
    }
    rels = keys_filter_dims(h, root, sh, at, rels)?;
    rels = key_filter_rels(h, root, sh, at, rels)?;
    for d in 0..at {
        let jd = h.shape_dim(sh, d)?;
        if !jd.lateral
            && matches!(
                jd.mode,
                JMODE_INNER_EQUI | JMODE_SEMI_EQUI | JMODE_RANGE_SMALL | JMODE_RANGE_SEMI
            )
        {
            for r in h.bms_members(jd.rels)? {
                keys_add_scope_rel(h, root, r as i32, &mut rels)?;
            }
        }
    }
    Ok(rels)
}

/// Implements `sift_agg_key_ties`.
pub fn key_ties<H: LateralKeysHost>(h: &mut H, root: PgPtr, rels: PgPtr) -> Result<PgPtr, H::Err> {
    let sz = h.root_rel_array_size(root)?;
    let mut all = 0u64;
    let n = h.list_len(rels)?;
    for i in 0..n {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        if (rs.relid as usize) < sz && h.root_simple_rel(root, rs.relid as usize)? != 0 {
            all = h.bms_add_members(all, rs.relids)?;
        }
    }
    let mut ties = 0u64;
    for i in 0..n {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        if (rs.relid as usize) >= sz || h.root_simple_rel(root, rs.relid as usize)? == 0 {
            continue;
        }
        let diff = h.bms_difference(all, rs.relids)?;
        let eqs = h.gen_join_implied_eqs(root, all, diff, rel)?;
        let joins = h.list_concat(eqs, rs.joininfo)?;
        for j in 0..h.list_len(joins)? {
            let ri = h.list_nth(joins, j)?;
            let (clause, req, _) = h.rinfo_info(ri)?;
            if h.bms_is_subset(req, all)?
                && !h.node_may_raise(clause)?
                && !h.node_volatile(clause)?
            {
                ties = h.list_append_unique_ptr(ties, clause)?;
            }
        }
    }
    Ok(ties)
}

/// Implements `sift_agg_keys_query`.
pub fn keys_query<H: LateralKeysHost>(
    h: &mut H,
    root: PgPtr,
    rels: PgPtr,
    quals: PgPtr,
    cols: PgPtr,
) -> Result<PgPtr, H::Err> {
    let sz = h
        .root_rel_array_size(root)?
        .max(h.root_rtable_len(root)? + 1);
    let mut map = vec![0u32; sz.max(1)];
    let n = h.list_len(rels)?;
    for i in 0..n {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        if (rs.relid as usize) < map.len() {
            map[rs.relid as usize] = (i + 1) as u32;
        }
    }
    h.keys_query_build(root, rels, quals, cols, &map)
}

/// Implements `sift_agg_keys_order`.
pub fn keys_order<H: LateralKeysHost>(
    h: &mut H,
    q: PgPtr,
    cols: PgPtr,
    keys: PgPtr,
    probes: PgPtr,
    scan: PgPtr,
) -> Result<(), H::Err> {
    h.keys_order_apply(q, cols, keys, probes, scan)
}
