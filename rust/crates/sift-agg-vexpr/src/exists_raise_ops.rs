//! Safe keyed lookup dimension raise-safety analysis for EXISTS subplans
//! moved out of `src/agg/exists_raise.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::ast_host::{
    F_JSONB_TO_RECORDSET, OID_JSONB, OID_TEXT, PgAstHost, PgPtr, RTEK_FUNCTION, RTEK_RELATION,
};
use crate::jsonb_check_ops::jsonb_srf_want_type;
use crate::lateral_keys_ops::LateralKeysHost;
use crate::pipe_ops::{
    JMODE_RANGE_SMALL, JMODE_RIGHT_EQUI, mode_anti, mode_keeps_fact, mode_preserves_dim,
};

#[derive(Copy, Clone, Debug, Default)]
pub struct ExistsShapeSnap {
    pub fact: PgPtr,
    pub fact_relid: u32,
    pub elem: PgPtr,
    pub elem_relid: u32,
    pub semi: bool,
    pub elem_left: bool,
    pub has_splits: bool,
    pub has_test_dims: bool,
    pub nmain: usize,
    pub resid: PgPtr,
    pub same_srf: bool,
    pub elem_has_quals: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct ExistsDimSnap {
    pub rels: PgPtr,
    pub mode: i32,
    pub lateral: bool,
    pub closing: bool,
    pub on: PgPtr,
    pub nkeys: usize,
}

/// Host callbacks for `sift_agg_keyed_dim_may_raise` on top of `LateralKeysHost`.
pub trait ExistsRaiseHost: LateralKeysHost {
    fn kld_subroots(
        &mut self,
        kld_subroot: PgPtr,
    ) -> Result<(PgPtr, PgPtr, PgPtr, PgPtr), Self::Err>;
    fn planned_query_raises(&mut self, subroot: PgPtr) -> Result<bool, Self::Err>;
    fn planned_expr_raises(&mut self, subroot: PgPtr, node: PgPtr) -> Result<bool, Self::Err>;
    fn keys_copy_without_fn_raises(
        &mut self,
        keys_root: PgPtr,
        fn_rti: u32,
        fn_rte: PgPtr,
    ) -> Result<bool, Self::Err>;
    fn expr_typeof_checked(
        &mut self,
        root: PgPtr,
        fact: PgPtr,
        arg: PgPtr,
        want: &str,
    ) -> Result<bool, Self::Err>;
    fn elem_last_in_keys_plan(&mut self, keys_root: PgPtr, fn_rti: u32) -> Result<bool, Self::Err>;
    fn exists_shape_snap(&mut self, root: PgPtr, sh: PgPtr) -> Result<ExistsShapeSnap, Self::Err>;
    fn exists_dim_snap(&mut self, sh: PgPtr, d: usize) -> Result<ExistsDimSnap, Self::Err>;
    fn dim_probe_overlaps(
        &mut self,
        root: PgPtr,
        sh: PgPtr,
        d: usize,
        left_rels: PgPtr,
    ) -> Result<bool, Self::Err>;
    fn is_union_collapse_values(
        &mut self,
        root: PgPtr,
        d: &ExistsDimSnap,
    ) -> Result<bool, Self::Err>;
    fn is_test_dim_elem(&mut self, sh: PgPtr, rel: PgPtr) -> Result<bool, Self::Err>;
    fn ri_extra(
        &mut self,
        root: PgPtr,
        fact: PgPtr,
        ri: PgPtr,
        this_sp: PgPtr,
    ) -> Result<(bool, bool, bool, PgPtr), Self::Err>;
    fn root_eq_classes(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err>;
    fn ec_info(&mut self, ec: PgPtr) -> Result<(bool, PgPtr, PgPtr, bool, PgPtr), Self::Err>;
    fn em_info(&mut self, em: PgPtr) -> Result<(bool, PgPtr, PgPtr), Self::Err>;
    fn mark_outer_covered(&mut self, sh: PgPtr) -> Result<(), Self::Err>;
}

/// Checks whether two `SiftAggElemRte` recordset contracts match (`same_srf_contract`).
pub fn same_recordset_contract<H: PgAstHost>(
    h: &mut H,
    outer_names: PgPtr,
    outer_types: PgPtr,
    inner_names: PgPtr,
    inner_types: PgPtr,
) -> Result<bool, H::Err> {
    let ni = h.list_len(inner_names)?;
    let no = h.list_len(outer_names)?;
    for i in 0..ni {
        let itype = h.list_nth_oid(inner_types, i)?;
        if itype == OID_TEXT || itype == OID_JSONB {
            continue;
        }
        let iname = h.list_nth(inner_names, i)?;
        let mut found = false;
        for j in 0..no {
            if h.list_nth_oid(outer_types, j)? == itype {
                let oname = h.list_nth(outer_names, j)?;
                if h.equal_nodes(iname, oname)? {
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

fn clause_in_keys<H: LateralKeysHost>(
    h: &mut H,
    ri: PgPtr,
    map: &[u32],
    included: PgPtr,
) -> Result<bool, H::Err> {
    let (clause, req, _) = h.rinfo_info(ri)?;
    if !h.bms_is_subset(req, included)? || h.node_may_raise(clause)? || h.node_volatile(clause)? {
        return Ok(false);
    }
    let (_, ok) = h.remap_columns_ok(clause, map)?;
    Ok(ok)
}

fn left_dim_referenced_by_emptying<H: ExistsRaiseHost>(
    h: &mut H,
    root: PgPtr,
    sh: PgPtr,
    nmain: usize,
    left_rels: PgPtr,
) -> Result<bool, H::Err> {
    for d in 0..nmain {
        let jd = h.exists_dim_snap(sh, d)?;
        if mode_keeps_fact(jd.mode) || mode_preserves_dim(jd.mode) || mode_anti(jd.mode) {
            continue;
        }
        if h.dim_probe_overlaps(root, sh, d, left_rels)? {
            return Ok(true);
        }
        for i in 0..h.list_len(jd.on)? {
            let ri = h.list_nth(jd.on, i)?;
            let (_, _, _, clause_relids) = h.ri_extra(root, 0, ri, 0)?;
            if h.bms_overlap(clause_relids, left_rels)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn keys_covers_outer_filters<H: ExistsRaiseHost>(
    h: &mut H,
    root: PgPtr,
    sh: PgPtr,
    at: usize,
    rels: PgPtr,
    keys_root: PgPtr,
    fn_rti: u32,
    this_sp: PgPtr,
    outer_resid_len: usize,
) -> Result<bool, H::Err> {
    if !h.elem_last_in_keys_plan(keys_root, fn_rti)? {
        return Ok(false);
    }
    let ss = h.exists_shape_snap(root, sh)?;
    let frte = h.planner_rt_fetch(root, ss.fact_relid)?;
    let fri = h.rte_info(root, frte)?;
    if fri.kind != RTEK_RELATION
        || (fri.inh && h.rel_has_subclass(fri.relid)?)
        || fri.has_rls
        || fri.has_sec_quals
        || fri.has_tablesample
    {
        return Ok(false);
    }
    if ss.has_splits || (ss.semi && ss.has_test_dims) {
        return Ok(false);
    }
    if !ss.semi && ss.elem != 0 && !ss.same_srf && ss.elem_has_quals {
        return Ok(false);
    }

    let sz = h
        .root_rel_array_size(root)?
        .max(h.root_rtable_len(root)? + 1);
    let mut map = vec![0u32; sz.max(1)];
    let mut included = 0u64;
    let nrels = h.list_len(rels)?;
    for i in 0..nrels {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        map[rs.relid as usize] = (i + 1) as u32;
        if rs.rtekind != RTEK_FUNCTION {
            included = h.bms_add_member(included, rs.relid)?;
        }
    }

    if outer_resid_len > 0 {
        let rlen = h.list_len(ss.resid)?;
        for i in 0..outer_resid_len.min(rlen) {
            let ri = h.list_nth(ss.resid, i)?;
            let (_, _, _, crelids) = h.ri_extra(root, ss.fact, ri, this_sp)?;
            let (_, _, pseudo) = h.rinfo_info(ri)?;
            if ss.same_srf && !pseudo && h.bms_is_member(ss.elem_relid, crelids)? {
                continue;
            }
            if !clause_in_keys(h, ri, &map, included)? {
                return Ok(false);
            }
        }
    }

    for i in 0..nrels {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        if rs.rtekind == RTEK_FUNCTION {
            continue;
        }
        let rte = h.planner_rt_fetch(root, rs.relid)?;
        let rinfo = h.rte_info(root, rte)?;
        if rinfo.has_tablesample
            || rinfo.has_sec_quals
            || (rinfo.kind == RTEK_RELATION
                && (rinfo.has_rls || h.rel_has_subclass(rinfo.relid)?))
        {
            return Ok(false);
        }
        for j in 0..h.list_len(rs.baserestrictinfo)? {
            let ri = h.list_nth(rs.baserestrictinfo, j)?;
            let (is_this_or_clone, _, _, _) = h.ri_extra(root, ss.fact, ri, this_sp)?;
            if is_this_or_clone {
                continue;
            }
            let (clause, _, _) = h.rinfo_info(ri)?;
            let (_, ok) = h.remap_columns_ok(clause, &map)?;
            if !ok {
                return Ok(false);
            }
        }
    }

    let oj_rels = h.root_outer_join_rels(root)?;
    let mut ub_rels = 0u64;
    for d in 0..at.min(ss.nmain) {
        let jd = h.exists_dim_snap(sh, d)?;
        if mode_preserves_dim(jd.mode) {
            if jd.closing && jd.mode == JMODE_RIGHT_EQUI && d + 1 == ss.nmain {
                ub_rels = h.bms_add_members(ub_rels, jd.rels)?;
                continue;
            }
            return Ok(false);
        }
        if mode_anti(jd.mode) {
            return Ok(false);
        }
        if mode_keeps_fact(jd.mode) {
            if left_dim_referenced_by_emptying(h, root, sh, ss.nmain, jd.rels)? {
                return Ok(false);
            }
            continue;
        }
        if jd.mode == JMODE_RANGE_SMALL && h.is_union_collapse_values(root, &jd)? {
            ub_rels = h.bms_add_members(ub_rels, jd.rels)?;
            continue;
        }
        let d_base = h.bms_difference(jd.rels, oj_rels)?;
        if jd.lateral || !h.bms_is_subset(d_base, included)? {
            return Ok(false);
        }
        for j in 0..h.list_len(jd.on)? {
            let ri = h.list_nth(jd.on, j)?;
            if !clause_in_keys(h, ri, &map, included)? {
                return Ok(false);
            }
        }
    }

    let arr_sz = h.root_rel_array_size(root)?;
    for r in 1..arr_sz {
        let rel = h.root_simple_rel(root, r)?;
        if rel == 0 {
            continue;
        }
        let rs = h.rel_snap(rel)?;
        if !rs.is_baserel {
            continue;
        }
        if !h.bms_is_member(rs.relid, included)?
            && !h.bms_is_member(rs.relid, ub_rels)?
            && rel != ss.elem
            && !h.is_test_dim_elem(sh, rel)?
        {
            for j in 0..h.list_len(rs.baserestrictinfo)? {
                let ri = h.list_nth(rs.baserestrictinfo, j)?;
                let (_, is_pushed, is_this, _) = h.ri_extra(root, ss.fact, ri, this_sp)?;
                if is_pushed && !is_this {
                    return Ok(false);
                }
            }
        }
        for j in 0..h.list_len(rs.joininfo)? {
            let ri = h.list_nth(rs.joininfo, j)?;
            let (is_this_or_clone, is_pushed, _, crelids) =
                h.ri_extra(root, ss.fact, ri, this_sp)?;
            if is_this_or_clone {
                continue;
            }
            let (_, req, pseudo) = h.rinfo_info(ri)?;
            if ss.same_srf && !pseudo && h.bms_is_member(ss.elem_relid, crelids)? {
                continue;
            }
            if h.bms_overlap(crelids, ub_rels)? {
                let diff = h.bms_difference(crelids, ub_rels)?;
                if h.bms_is_subset(diff, included)? {
                    continue;
                }
            }
            let need_check = is_pushed
                || h.bms_overlap(req, oj_rels)?
                || (!pseudo && h.bms_is_subset(req, included)?);
            if need_check
                && ((pseudo && !h.bms_is_member(rs.relid, included)?)
                    || !clause_in_keys(h, ri, &map, included)?)
            {
                return Ok(false);
            }
        }
    }

    let ecs = h.root_eq_classes(root)?;
    for i in 0..h.list_len(ecs)? {
        let ec = h.list_nth(ecs, i)?;
        let (skip, ec_relids, ec_sources, has_vol, ec_members) = h.ec_info(ec)?;
        if skip || h.bms_is_subset(ec_relids, ub_rels)? {
            continue;
        }
        if has_vol {
            return Ok(false);
        }
        for j in 0..h.list_len(ec_sources)? {
            let ri = h.list_nth(ec_sources, j)?;
            let (is_this_or_clone, _, _, _) = h.ri_extra(root, ss.fact, ri, this_sp)?;
            if is_this_or_clone {
                continue;
            }
            let (_, _, pseudo) = h.rinfo_info(ri)?;
            if (pseudo && !h.bms_is_subset(ec_relids, included)?)
                || !clause_in_keys(h, ri, &map, included)?
            {
                return Ok(false);
            }
        }
        for j in 0..h.list_len(ec_members)? {
            let em = h.list_nth(ec_members, j)?;
            let (is_child, em_relids, em_expr) = h.em_info(em)?;
            if is_child {
                continue;
            }
            if !h.bms_is_subset(em_relids, included)?
                || h.node_may_raise(em_expr)?
                || h.node_volatile(em_expr)?
            {
                return Ok(false);
            }
            let (_, ok) = h.remap_columns_ok(em_expr, &map)?;
            if !ok {
                return Ok(false);
            }
        }
    }

    for i in 0..nrels {
        let rel = h.list_nth(rels, i)?;
        let rs = h.rel_snap(rel)?;
        if rs.rtekind == RTEK_FUNCTION
            || (rs.relid as usize) >= arr_sz
            || h.root_simple_rel(root, rs.relid as usize)? == 0
        {
            continue;
        }
        let outer = h.bms_difference(included, rs.relids)?;
        let eqs = h.gen_join_implied_eqs(root, included, outer, rel)?;
        h.bms_free(outer)?;
        for j in 0..h.list_len(eqs)? {
            let ri = h.list_nth(eqs, j)?;
            if !clause_in_keys(h, ri, &map, included)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Implements `sift_agg_keyed_dim_may_raise` (`src/agg/exists_raise.c`).
#[allow(clippy::too_many_arguments)]
pub fn keyed_dim_may_raise<H: ExistsRaiseHost>(
    h: &mut H,
    root: PgPtr,
    sh: PgPtr,
    at: usize,
    rels: PgPtr,
    kld_subroot: PgPtr,
    this_sp: PgPtr,
    outer_resid_len: usize,
) -> Result<bool, H::Err> {
    if kld_subroot == 0 {
        return Ok(false);
    }
    let (keys_root, probe_subroot, keys_parse, kld_parse_tlist) = h.kld_subroots(kld_subroot)?;
    if keys_root == 0 || probe_subroot == 0 {
        return h.planned_query_raises(kld_subroot);
    }
    let rt = h.query_rtable(keys_parse)?;
    let mut fn_rte = 0u64;
    let mut fn_rti = 0u32;
    let mut n_fn = 0usize;
    for i in 0..h.list_len(rt)? {
        let rte = h.list_nth(rt, i)?;
        let info = h.rte_info(0, rte)?;
        if info.kind == RTEK_FUNCTION {
            fn_rte = rte;
            fn_rti = (i + 1) as u32;
            n_fn += 1;
        }
    }
    if n_fn != 1 {
        return h.planned_query_raises(kld_subroot);
    }
    let fn_info = h.rte_info(0, fn_rte)?;
    if fn_info.has_sec_quals {
        return h.planned_query_raises(kld_subroot);
    }
    let fe = h.rtf_single_funcexpr(fn_info.functions)?;
    if fe == 0 {
        return h.planned_query_raises(kld_subroot);
    }
    let fi = h.op_or_func_info(fe)?;
    let want = jsonb_srf_want_type(fi.funcid);
    if (want.is_none() && fi.funcid != F_JSONB_TO_RECORDSET) || fi.nargs != 1 {
        return h.planned_query_raises(kld_subroot);
    }
    let arg = h.list_nth(fi.args, 0)?;
    if h.planned_expr_raises(keys_root, arg)?
        || h.planned_query_raises(probe_subroot)?
        || h.planned_expr_raises(kld_subroot, kld_parse_tlist)?
        || h.node_volatile(keys_parse)?
    {
        return Ok(true);
    }
    if h.keys_copy_without_fn_raises(keys_root, fn_rti, fn_rte)? {
        return Ok(true);
    }
    let ss = h.exists_shape_snap(root, sh)?;
    if let Some(w) = want
        && h.expr_typeof_checked(root, ss.fact, arg, w)?
    {
        return Ok(false);
    }
    if keys_covers_outer_filters(
        h,
        root,
        sh,
        at,
        rels,
        keys_root,
        fn_rti,
        this_sp,
        outer_resid_len,
    )? {
        h.mark_outer_covered(sh)?;
        return Ok(false);
    }
    Ok(true)
}
