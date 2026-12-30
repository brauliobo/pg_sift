use super::two_level::{
    AP_RTE_CTE, AP_RTE_RELATION, InnerCol, KIND_PERIOD, SLC_FLT_ROLLUP_ARM, SLC_FLT_VAL_NOT_NULL, ST_BOOLEXPR,
    ST_NULLTEST, ST_RTREF, ST_SETOP, ST_VAR, addr_ptr, ptr_addr, query_plain_agg_shape, query_plain_select_shape,
    strip_oj_relids, two_level_summary_covered,
};
use super::two_level_mat_cte_arm::{
    build_member_subquery_path, compile_member_arm, detect_outer_ad_and_sub, find_var_in_tlist,
};
use super::two_level_outer::walk_outer_expr_ex;
use super::two_level_periods::walk_union_all_rtrefs;
use super::two_level_union::non_resjunk_tlist;
use crate::plan::abi::scope::{
    CScopeListCubeFilter, CScopePlan, CSiftScopeLeg, CSiftScopeOpsPrefix, SCOPE_LAYOUT_LC_STR, SCOPE_MAX_LC_FILTERS_C,
};
use crate::plan::scope::compile::{KIND_LC_STR, KIND_LOOKUP, scope_col_slot};
use crate::plan::scope::keys_cube::keys::any_sublink_lhs;
use crate::plan::scope::matching::pairs::{cte_query, joined_by_member};
use crate::plan::scope::periods::cover::table_col_is_unique;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, expr_eq, lappend, list_len, list_make1, list_nth, pg_alloc_typed, rel_at, rte_fetch, strip_relabel, tag,
};
use crate::plan::scope::plan_driver::{sift_rs_scope_plan_add_col, sift_rs_scope_plan_order_target_plan};
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::fact_attno;
use crate::plan::scope::union_probe::sift_agg_scope_match_union_probe;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_scope_plan::spec::SCOPE_COL_MONTH;
use sift_vec::scope_plan::cube_dim_engine::lc_assign_group_slot;

pub(super) const ST_SUBLINK: u64 = 8;
const ST_LIST: u64 = 28;

pub(super) fn flatten_and_quals(q: u64, out: &mut Vec<u64>) -> Result<(), SiftError> {
    if q == 0 {
        return Ok(());
    }
    let t = tag(q)?;
    if t == ST_LIST {
        for i in 0..list_len(q)? {
            flatten_and_quals(list_nth(q, i)?, out)?;
        }
        return Ok(());
    }
    if t == ST_BOOLEXPR {
        let be = nodes::boolexpr_args_fields(q)?;
        if be.1 == 0 {
            for i in 0..list_len(be.0)? {
                flatten_and_quals(list_nth(be.0, i)?, out)?;
            }
            return Ok(());
        }
    }
    out.push(q);
    Ok(())
}

pub(super) fn plain_single_rel_select(q: *mut sift_abi::PgNode) -> Result<Option<(i32, u32, u64)>, SiftError> {
    if q.is_null()
        || nodes::query_reads_rls(q)? != 0
        || nodes::volatile(q)? != 0
        || !query_plain_select_shape(q, false)?
    {
        return Ok(None);
    }
    let shape = scope_pg::query_shape(q)?;
    let fl = nodes::fromexpr_fromlist_fields(shape[2])?;
    let fromlist = ptr_addr(fl.0);
    if list_len(fromlist)? != 1 {
        return Ok(None);
    }
    let f0 = list_nth(fromlist, 0)?;
    if tag(f0)? != ST_RTREF {
        return Ok(None);
    }
    let rti = nodes::rangetblref_rtindex(f0)? as i32;
    let rtable = shape[1];
    if rti < 1 || rti > list_len(rtable)? {
        return Ok(None);
    }
    let rte: *mut sift_abi::PgNode = addr_ptr(list_nth(rtable, rti - 1)?);
    let r0 = scope_pg::range_entry(rte)?;
    if (r0.0 & 0xF) != AP_RTE_RELATION || (r0.0 & (16 | 32 | 64 | 256)) != 0 {
        return Ok(None);
    }
    let oid = scope_pg::range_relation(rte)?.0 as u32;
    Ok(Some((rti, oid, ptr_addr(fl.1))))
}

pub(super) fn match_single_leg_subquery(sub: *mut sift_abi::PgNode, leg: CSiftScopeLeg) -> Result<bool, SiftError> {
    let Some((rti, oid, _)) = plain_single_rel_select(sub)? else {
        return Ok(false);
    };
    if oid != leg.rel {
        return Ok(false);
    }
    let tlist = scope_pg::query_shape(sub)?[3];
    if list_len(tlist)? != 1 {
        return Ok(false);
    }
    let tf = nodes::target_entry_fields(list_nth(tlist, 0)?)?;
    if tf.1 != 0 {
        return Ok(false);
    }
    let (t, bare) = strip_relabel(tf.0)?;
    if t != ST_VAR {
        return Ok(false);
    }
    let v = scope_pg::variable(bare, 0)?;
    Ok(v[0] as i32 == rti && v[2] == 0 && v[1] as i16 == leg.member)
}

/// Match a `MATERIALIZED` member CTE whose `WHERE` clause intersects two scope
/// `IN` sublinks (one matching `cand`'s single-leg scope `ord` and the other
/// matching a sibling scope cover probe via `sift_agg_scope_match_union_probe`).
pub(super) unsafe fn try_match_twoscope_mat_cte(cand: *mut CScopePlan, ord: i32) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *cand;
        if pl.pairs.is_null() {
            return Ok(false);
        }
        let p_rti = scope_pg::relation_base(pl.pairs.cast())?.0 as u32;
        let p_rte = rte_fetch(pl.root.cast(), p_rti)?;
        let r0 = scope_pg::range_entry(p_rte)?;
        if (r0.0 & 0xF) != AP_RTE_CTE || (r0.0 & (16 | 32 | 64 | 256)) != 0 {
            return Ok(false);
        }
        let cte_q = cte_query(pl.root, p_rte)?;
        let Some((dim_rti, dim_oid, raw_quals)) = plain_single_rel_select(cte_q)? else {
            return Ok(false);
        };
        let mut quals = Vec::new();
        flatten_and_quals(raw_quals, &mut quals)?;
        let mut sublinks: Vec<(i16, *mut sift_abi::PgNode)> = Vec::new();
        let mut other_nn_atts: Vec<i16> = Vec::new();
        for &q in &quals {
            if tag(q)? == ST_SUBLINK {
                let lhs = any_sublink_lhs(q)?;
                let (lt, lb) = strip_relabel(lhs)?;
                if lt != ST_VAR {
                    return Ok(false);
                }
                let lv = scope_pg::variable(lb, 0)?;
                let att = lv[1] as i16;
                if lv[0] as i32 != dim_rti || lv[2] != 0 || att <= 0 {
                    return Ok(false);
                }
                let sl = scope_pg::node_fields(q, 0, 16)?;
                if sl[3] == 0 || sl[1] == 0 {
                    return Ok(false);
                }
                sublinks.push((att, addr_ptr(sl[1])));
            } else if tag(q)? == ST_NULLTEST {
                let nt = nodes::nulltest_arg_fields(q)?;
                if nt.1 != 1 || nt.2 != 0 {
                    return Ok(false);
                }
                let (at, ab) = strip_relabel(nt.0)?;
                if at != ST_VAR {
                    return Ok(false);
                }
                let av = scope_pg::variable(ab, 0)?;
                if av[0] as i32 != dim_rti || av[2] != 0 || (av[1] as i16) <= 0 {
                    return Ok(false);
                }
                other_nn_atts.push(av[1] as i16);
            } else {
                return Ok(false);
            }
        }
        if sublinks.len() != 2 {
            return Ok(false);
        }
        let cand_att = sublinks[0].0;
        if sublinks[1].0 != cand_att
            || other_nn_atts.iter().any(|&a| a != cand_att)
            || !table_col_is_unique(dim_oid, cand_att)?
        {
            return Ok(false);
        }
        let Some((cand_d_att, _)) = find_var_in_tlist(cte_q, dim_rti, cand_att)? else {
            return Ok(false);
        };
        let owner = if pl.summary.is_null() { pl.irel } else { pl.summary };
        let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
        let nlegs = crate::plan::pb::core::scope_legs_rs(owner.cast(), ord, legs.as_mut_ptr().cast()).unwrap_or(0);
        if nlegs != 1
            || crate::plan::host::scope::summary::spec_pairs_multiset(owner.cast(), ord as u64).map_or(true, |r| r != 0)
        {
            return Ok(false);
        }
        let mut matched: Option<(*mut sift_abi::PgNode, u32, i32, i64)> = None;
        for idx in 0..2 {
            let primary_sub = sublinks[idx].1;
            let cover_sub = sublinks[1 - idx].1;
            if !match_single_leg_subquery(primary_sub, legs[0])? {
                continue;
            }
            let (mut cix, mut ckt) = (0u32, 0u32);
            let (mut cord, mut ckey) = (0i32, 0i64);
            if sift_agg_scope_match_union_probe(cover_sub, &mut cix, &mut cord, &mut ckey, &mut ckt, ptr::null_mut()) {
                matched = Some((primary_sub, cix, cord, ckey));
                break;
            }
        }
        let Some((primary_sub, cix, cord, ckey)) = matched else {
            return Ok(false);
        };
        let ops = &*pl.scope.cast::<CSiftScopeOpsPrefix>();
        let lay_ok = if !pl.summary.is_null() {
            ops.derived_layout.is_some_and(|f| f(pl.irel.cast(), pl.summary.cast(), &mut pl.layout))
        } else {
            ops.layout.is_some_and(|f| f(pl.irel.cast(), ord, &mut pl.layout))
        };
        if !lay_ok {
            return Ok(false);
        }
        pl.spec.summary_gen = pl.layout.summary_gen;
        pl.leg = legs[0];
        pl.spec.key_type = cat::tail::attribute_type(u64::from(pl.leg.rel), pl.leg.key as u64)?[0] as u32;
        if !ops.key_codes.is_some_and(|f| f(pl.spec.key_type, pl.spec.key_type)) {
            return Ok(false);
        }
        pl.pairs_query = primary_sub.cast();
        pl.pairs_member_att = cand_d_att;
        pl.once = true;
        pl.spec.has_cover_probe = true;
        pl.spec.has_member_subset = true;
        pl.spec.cover_scope_ix = cix;
        pl.spec.cover_scope_ord = cord;
        pl.spec.cover_key = ckey;
        let fk = fact_attno(cand, pl.layout.member_col)?;
        if !joined_by_member(cand, fk)? {
            return Ok(false);
        }
        Ok(true)
    }
}

pub(super) struct MemberMappedArm {
    pub(super) root: *mut sift_abi::HostPlannerInfo,
    pub(super) outer_rti: i32,
    pub(super) col_map: Vec<i16>,
}

#[derive(Copy, Clone, Debug)]
pub(super) enum MemberCol {
    Base(InnerCol),
    MemberDim(usize),
}

pub(super) struct MemberArmResult {
    pub(super) cand: CScopePlan,
    pub(super) subroot: *mut sift_abi::HostPlannerInfo,
    pub(super) p_rti: i32,
    pub(super) cand_d_att: i16,
    pub(super) member_id_type: u32,
    pub(super) member_rel: *mut sift_abi::PgNode,
    pub(super) dim_exprs: Vec<u64>,
    pub(super) gi: u8,
    pub(super) inner_mask: u8,
    pub(super) val_nn_mask: u8,
    pub(super) cols: Vec<MemberCol>,
    pub(super) period_rows: Vec<Vec<u64>>,
    pub(super) period_rel_rti: u64,
}

fn single_var_att(expr: u64, want_rti: i32) -> Result<Option<i16>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t != ST_VAR {
        return Ok(None);
    }
    let v = scope_pg::variable(bare, 0)?;
    Ok((v[0] as i32 == want_rti && v[2] == 0 && (v[1] as i16) > 0).then_some(v[1] as i16))
}

fn unwrap_pass_through(
    root: *mut sift_abi::HostPlannerInfo,
    col_map: &[i16],
) -> Result<Option<(*mut sift_abi::HostPlannerInfo, Vec<i16>)>, SiftError> {
    let q = scope_pg::planner_query(root.cast())?.0;
    if !query_plain_select_shape(q, true)? {
        return Ok(None);
    }
    let sh = scope_pg::query_shape(q)?;
    let fl = nodes::fromexpr_fromlist_fields(sh[2])?;
    if !fl.1.is_null() || list_len(ptr_addr(fl.0))? != 1 {
        return Ok(None);
    }
    let f0 = list_nth(ptr_addr(fl.0), 0)?;
    if tag(f0)? != ST_RTREF {
        return Ok(None);
    }
    let crti = nodes::rangetblref_rtindex(f0)? as i32;
    let crel = rel_at(root.cast(), crti)?;
    if crel.is_null() || list_len(scope_pg::relation_base(crel)?.1)? != 0 {
        return Ok(None);
    }
    let csr: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(crel)?[3]);
    if csr.is_null() {
        return Ok(None);
    }
    let exprs = non_resjunk_tlist(sh[3])?;
    let mut mapped = Vec::with_capacity(col_map.len());
    for &att in col_map {
        let Some(&e) = exprs.get((att - 1) as usize) else {
            return Ok(None);
        };
        let Some(a) = single_var_att(e, crti)? else {
            return Ok(None);
        };
        mapped.push(a);
    }
    Ok(Some((csr, mapped)))
}

fn collect_arms_tree(
    root: *mut sift_abi::HostPlannerInfo,
    outer_rti: i32,
    col_map: &[i16],
    out: &mut Vec<MemberMappedArm>,
) -> Result<bool, SiftError> {
    if out.len() >= 8 {
        return Ok(false);
    }
    let q = scope_pg::planner_query(root.cast())?.0;
    if q.is_null() || nodes::volatile(q)? != 0 {
        return Ok(false);
    }
    let setop = scope_pg::query_clauses(q)?.0;
    if !setop.is_null() {
        let mut rtis = Vec::new();
        if !walk_union_all_rtrefs(ptr_addr(setop), &mut |r| {
            rtis.push(r);
            Ok(true)
        })? || rtis.is_empty()
        {
            return Ok(false);
        }
        for r in rtis {
            let rel = rel_at(root.cast(), r)?;
            let sr: *mut sift_abi::HostPlannerInfo =
                if rel.is_null() { ptr::null_mut() } else { addr_ptr(scope_pg::relation_size(rel)?[3]) };
            if sr.is_null() || !collect_arms_tree(sr, 0, col_map, out)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let Some((csr, nmap)) = unwrap_pass_through(root, col_map)? {
        return collect_arms_tree(csr, 0, &nmap, out);
    }
    if !query_plain_agg_shape(root)? {
        return Ok(false);
    }
    out.push(MemberMappedArm { root, outer_rti, col_map: col_map.to_vec() });
    Ok(true)
}

fn collect_append_arms(
    root: *mut sift_abi::HostPlannerInfo,
    parent_rti: i32,
    col_map: &[i16],
    out: &mut Vec<MemberMappedArm>,
) -> Result<bool, SiftError> {
    let nrt = list_len(scope_pg::query_shape(scope_pg::planner_query(root.cast())?.0)?[1])?;
    let mut nfound = 0usize;
    for rti in 1..=nrt {
        let app = crate::plan::host::inspect::append_rel(root.cast(), rti as u64);
        if app.is_null() {
            continue;
        }
        let info = crate::plan::host::rewrite::append_relation(app);
        if info[0] != parent_rti as u64 {
            continue;
        }
        let crel = rel_at(root.cast(), rti)?;
        let tv_len = list_len(info[2])?;
        if crel.is_null() || col_map.iter().any(|&a| a < 1 || i32::from(a) > tv_len) {
            return Ok(false);
        }
        let mut cmap = Vec::with_capacity(col_map.len());
        for &att in col_map {
            let Some(a) = single_var_att(list_nth(info[2], i32::from(att) - 1)?, rti)? else {
                return Ok(false);
            };
            cmap.push(a);
        }
        let csr: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(crel)?[3]);
        let branch_ok = if csr.is_null() {
            collect_append_arms(root, rti, &cmap, out)?
        } else {
            collect_arms_tree(csr, rti, &cmap, out)?
        };
        if !branch_ok {
            return Ok(false);
        }
        nfound += 1;
    }
    Ok(nfound > 0)
}

fn count_subquery_cols(mut cur: *mut sift_abi::HostPlannerInfo) -> Result<usize, SiftError> {
    for _ in 0..16u8 {
        if cur.is_null() {
            break;
        }
        let q = scope_pg::planner_query(cur.cast())?.0;
        if q.is_null() {
            break;
        }
        let setop = scope_pg::query_clauses(q)?.0;
        if setop.is_null() {
            return Ok(non_resjunk_tlist(scope_pg::query_shape(q)?[3])?.len());
        }
        let mut nd = ptr_addr(setop);
        while nd != 0 && tag(nd)? == ST_SETOP {
            nd = nodes::setoperationstmt_op_fields(addr_ptr(nd))?[1];
        }
        if nd == 0 || tag(nd)? != ST_RTREF {
            break;
        }
        let rel = rel_at(cur.cast(), nodes::rangetblref_rtindex(nd)? as i32)?;
        cur = if rel.is_null() { ptr::null_mut() } else { addr_ptr(scope_pg::relation_size(rel)?[3]) };
    }
    Ok(0)
}

fn merge_arm_columns(arms: &[MemberArmResult], sub_ncols: usize) -> Result<Option<Vec<MemberCol>>, SiftError> {
    if arms.is_empty() {
        return Ok(None);
    }
    let mut merged = arms[0].cols.clone();
    for ci in 0..sub_ncols {
        let mut str_slot: Option<u8> = None;
        let mut str_or_null = true;
        for a in arms {
            match a.cols[ci] {
                MemberCol::Base(InnerCol::LcStr(s)) if str_slot.is_none_or(|p| p == s) => {
                    str_slot = Some(s);
                }
                MemberCol::Base(InnerCol::Const(c)) if scope_pg::constant(c, 0)?[0] != 0 => {}
                _ => {
                    str_or_null = false;
                    break;
                }
            }
        }
        if str_or_null && let Some(s) = str_slot {
            merged[ci] = MemberCol::Base(InnerCol::LcStr(s));
            continue;
        }
        for a in &arms[1..] {
            let eq = match (merged[ci], a.cols[ci]) {
                (MemberCol::MemberDim(x), MemberCol::MemberDim(y)) => x == y,
                (MemberCol::Base(InnerCol::FactId), MemberCol::Base(InnerCol::FactId))
                | (MemberCol::Base(InnerCol::MemberId), MemberCol::Base(InnerCol::MemberId))
                | (MemberCol::Base(InnerCol::Period(_)), MemberCol::Base(InnerCol::Period(_)))
                | (MemberCol::Base(InnerCol::Month), MemberCol::Base(InnerCol::Month))
                | (MemberCol::Base(InnerCol::Other), MemberCol::Base(InnerCol::Other)) => true,
                (MemberCol::Base(InnerCol::FactAvg(x)), MemberCol::Base(InnerCol::FactAvg(y))) => x == y,
                (
                    MemberCol::Base(InnerCol::ElemCount { fclause: x }),
                    MemberCol::Base(InnerCol::ElemCount { fclause: y }),
                ) => x == y,
                (MemberCol::Base(InnerCol::Const(x)), MemberCol::Base(InnerCol::Const(y))) => {
                    expr_eq(addr_ptr(x), addr_ptr(y))?
                }
                _ => false,
            };
            if !eq {
                merged[ci] = MemberCol::Base(InnerCol::Other);
                break;
            }
        }
    }
    Ok(Some(merged))
}

fn resolve_member_var(expr: u64, sub_rti: u64, cols: &[MemberCol]) -> Result<Option<MemberCol>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t != ST_VAR {
        return Ok(None);
    }
    let v0 = scope_pg::variable(bare, 0)?;
    let att = v0[1] as i16 as i32;
    if v0[0] != sub_rti || v0[2] != 0 || att < 1 || (att as usize) > cols.len() {
        return Ok(None);
    }
    Ok(Some(cols[(att - 1) as usize]))
}

pub(super) fn try_two_level_member_list_cube(tc: &TryAuxCtx) -> Result<bool, SiftError> {
    unsafe {
        if !query_plain_agg_shape(tc.root)? {
            return Ok(false);
        }
        let rels = strip_oj_relids(tc.root, ptr_addr((*tc.semi).rels))?;
        let Some((sub_rti, outer_ad)) = detect_outer_ad_and_sub(tc.root, rels)? else {
            return Ok(false);
        };
        let sub_rel = rel_at(tc.root.cast(), sub_rti)?;
        let subroot: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(sub_rel)?[3]);
        let (sub_ncols, arms) = if !subroot.is_null() {
            let nc = count_subquery_cols(subroot)?;
            if nc == 0 {
                return Ok(false);
            }
            let init_map: Vec<i16> = (1..=nc as i16).collect();
            let mut a = Vec::new();
            if !collect_arms_tree(subroot, sub_rti, &init_map, &mut a)? || a.is_empty() {
                return Ok(false);
            }
            (nc, a)
        } else {
            let nrt = list_len(scope_pg::query_shape(scope_pg::planner_query(tc.root.cast())?.0)?[1])?;
            let mut nc = 0usize;
            for rti in 1..=nrt {
                let app = crate::plan::host::inspect::append_rel(tc.root.cast(), rti as u64);
                if !app.is_null() {
                    let a0 = crate::plan::host::rewrite::append_relation(app);
                    if a0[0] == sub_rti as u64 {
                        nc = list_len(a0[2])?.max(0) as usize;
                        break;
                    }
                }
            }
            if nc == 0 {
                return Ok(false);
            }
            let init_map: Vec<i16> = (1..=nc as i16).collect();
            let mut a = Vec::new();
            if !collect_append_arms(tc.root, sub_rti, &init_map, &mut a)? || a.is_empty() {
                return Ok(false);
            }
            (nc, a)
        };

        let Some(arm0) = compile_member_arm(tc, &arms[0], 0, -1, sub_ncols)? else {
            return Ok(false);
        };
        let mut compiled = vec![arm0];
        let mut arms_ok = true;
        for arm in arms.iter().skip(1) {
            let Some(mut ar) =
                compile_member_arm(tc, arm, compiled[0].cand.spec.summary_oid, compiled[0].cand.spec.ord, sub_ncols)?
            else {
                arms_ok = false;
                break;
            };
            let same = ar.cand.spec.relid == compiled[0].cand.spec.relid
                && ar.cand.spec.nperiods == compiled[0].cand.spec.nperiods
                && ar.dim_exprs.len() == compiled[0].dim_exprs.len()
                && expr_eq(ar.cand.key_expr.cast(), compiled[0].cand.key_expr.cast())?
                && expr_eq(ar.cand.lo_exprs.cast(), compiled[0].cand.lo_exprs.cast())?
                && expr_eq(ar.cand.hi_exprs.cast(), compiled[0].cand.hi_exprs.cast())?
                && expr_eq(ar.cand.lo_strats.cast(), compiled[0].cand.lo_strats.cast())?
                && expr_eq(ar.cand.hi_strats.cast(), compiled[0].cand.hi_strats.cast())?;
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut ar.cand).cast());
            if !same {
                arms_ok = false;
                break;
            }
            compiled.push(ar);
        }
        if !arms_ok {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
            return Ok(false);
        }

        let nperiods = compiled[0].cand.spec.nperiods.max(0) as usize;
        if let Some(ref ad) = outer_ad {
            let aligned = (|| -> Result<bool, SiftError> {
                if nperiods == 0 || ad.rows.len() != nperiods || compiled[0].period_rows.len() != nperiods {
                    return Ok(false);
                }
                let arm0_exprs =
                    non_resjunk_tlist(scope_pg::query_shape(scope_pg::planner_query(arms[0].root.cast())?.0)?[3])?;
                let arm0_att = arms[0].col_map[(ad.sub_join_att - 1) as usize];
                let Some(&pe) = arm0_exprs.get((arm0_att - 1) as usize) else {
                    return Ok(false);
                };
                let (pt, pbare) = strip_relabel(pe)?;
                if pt != ST_VAR {
                    return Ok(false);
                }
                let pv = scope_pg::variable(pbare, 0)?;
                let p_att = pv[1] as i16;
                if pv[0] != compiled[0].period_rel_rti || pv[2] != 0 || p_att <= 0 {
                    return Ok(false);
                }
                let (pa, ja) = ((p_att - 1) as usize, (ad.ad_join_att - 1) as usize);
                for i in 0..nperiods {
                    if pa >= compiled[0].period_rows[i].len()
                        || !expr_eq(addr_ptr(compiled[0].period_rows[i][pa]), addr_ptr(ad.rows[i][ja]))?
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            })()?;
            if !aligned {
                let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
                return Ok(false);
            }
        }

        let Some(merged_cols) = merge_arm_columns(&compiled, sub_ncols)? else {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
            return Ok(false);
        };
        let val_nn_mask = compiled[0].val_nn_mask;
        if compiled.iter().any(|a| a.val_nn_mask != val_nn_mask) {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
            return Ok(false);
        }

        let scan_rti = arms[0].outer_rti;
        let scan_rel = if scan_rti > 0 { rel_at(tc.root.cast(), scan_rti)? } else { ptr::null_mut() };
        if scan_rel.is_null()
            || addr_ptr::<sift_abi::HostPlannerInfo>(scope_pg::relation_size(scan_rel)?[3]) != compiled[0].subroot
        {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut compiled[0].cand).cast());
            return Ok(false);
        }

        let arm_specs: Vec<(u8, u8)> = compiled.iter().map(|a| (a.gi, a.inner_mask)).collect();
        let mask_union = arm_specs.iter().fold(0u8, |acc, &(_, m)| acc | m);
        let subq_path = build_member_subquery_path(&compiled[0], scan_rti)?;
        let mut cand = compiled.swap_remove(0).cand;
        if arm_specs.len() > 1 {
            let mut seen_masks = 0u8;
            for &(agi, im) in &arm_specs {
                let bit = 1u8 << (im & 7);
                if (seen_masks & bit) != 0 || usize::from(cand.spec.lc_nfilters) >= SCOPE_MAX_LC_FILTERS_C {
                    let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
                    return Ok(false);
                }
                seen_masks |= bit;
                let fidx = cand.spec.lc_nfilters as usize;
                cand.spec.lc_filters[fidx] =
                    CScopeListCubeFilter { str_idx: im, op: SLC_FLT_ROLLUP_ARM, is_where: 0, val_idx: agi as i16 };
                cand.spec.lc_nfilters += 1;
            }
        }

        let outer_r6 = scope_pg::planner_query(tc.root.cast())?;
        let outer_tl = scope_pg::query_shape(outer_r6.0)?[3];
        let ong = list_len(ptr_addr(outer_r6.2))?;
        let mut outer_mask = 0u8;
        let mut label_cols: Vec<(u64, Vec<u64>)> = Vec::new();
        let mut extra_group_exprs: Vec<u64> = Vec::new();
        let mut grp_ok = true;
        for gi in 0..ong {
            let gexpr = cat::sort_expression(list_nth(ptr_addr(outer_r6.2), gi)?, outer_tl)?;
            let gaddr = ptr_addr(gexpr);
            if let Some(mc) = resolve_member_var(gaddr, sub_rti as u64, &merged_cols)? {
                match mc {
                    MemberCol::Base(InnerCol::LcStr(sidx)) => {
                        let Some(slot) = lc_assign_group_slot(
                            &mut cand.spec.lc_group_str[..SCOPE_LAYOUT_LC_STR],
                            &mut cand.spec.lc_ngroup_strs,
                            sidx,
                        ) else {
                            grp_ok = false;
                            break;
                        };
                        sift_rs_scope_plan_add_col(&mut cand, gexpr, scope_col_slot(KIND_LC_STR, slot))?;
                        outer_mask |= 1u8 << sidx;
                        continue;
                    }
                    MemberCol::MemberDim(didx) => {
                        sift_rs_scope_plan_add_col(&mut cand, gexpr, scope_col_slot(KIND_LOOKUP, didx as i32))?;
                        extra_group_exprs.push(gaddr);
                        continue;
                    }
                    MemberCol::Base(InnerCol::Month) => {
                        cand.spec.by_month = true;
                        sift_rs_scope_plan_add_col(&mut cand, gexpr, SCOPE_COL_MONTH)?;
                        continue;
                    }
                    MemberCol::Base(InnerCol::Const(c)) if nperiods > 0 => {
                        let vals = vec![c; nperiods];
                        let pos = label_cols.iter().position(|(e, _)| expr_eq(addr_ptr(*e), gexpr).unwrap_or(false));
                        if pos.is_none() {
                            let idx = label_cols.len() as i32;
                            label_cols.push((gaddr, vals));
                            sift_rs_scope_plan_add_col(&mut cand, gexpr, scope_col_slot(KIND_PERIOD, idx))?;
                        }
                        extra_group_exprs.push(gaddr);
                        continue;
                    }
                    _ => {}
                }
            }
            if let Some(ref ad) = outer_ad {
                let (t, bare) = strip_relabel(gaddr)?;
                if t == ST_VAR {
                    let v = scope_pg::variable(bare, 0)?;
                    let att = v[1] as i16;
                    if v[0] as i32 == ad.ad_rti && v[2] == 0 && att >= 1 {
                        let ai = (att - 1) as usize;
                        if ad.rows.len() == nperiods && ad.rows.iter().all(|r| ai < r.len()) {
                            let vals: Vec<u64> = ad.rows.iter().map(|r| r[ai]).collect();
                            let pos =
                                label_cols.iter().position(|(e, _)| expr_eq(addr_ptr(*e), gexpr).unwrap_or(false));
                            if pos.is_none() {
                                let idx = label_cols.len() as i32;
                                label_cols.push((gaddr, vals));
                                sift_rs_scope_plan_add_col(&mut cand, gexpr, scope_col_slot(KIND_PERIOD, idx))?;
                            }
                            extra_group_exprs.push(gaddr);
                            continue;
                        }
                    }
                }
            }
            grp_ok = false;
            break;
        }

        let mut where_mask = 0u8;
        for f in 0..usize::from(cand.spec.lc_nfilters) {
            let flt = cand.spec.lc_filters[f];
            if flt.is_where != 0 && flt.op != SLC_FLT_VAL_NOT_NULL && flt.str_idx < 3 {
                where_mask |= 1u8 << flt.str_idx;
            }
        }
        if !grp_ok || (outer_mask | where_mask) != mask_union {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
            return Ok(false);
        }

        if !label_cols.is_empty() {
            let mut llist = 0u64;
            for p in 0..nperiods {
                let mut row = 0u64;
                for (_, vals) in &label_cols {
                    row = lappend(row, vals[p])?;
                }
                llist = lappend(llist, row)?;
            }
            cand.spec.nlabels = label_cols.len() as i32;
            cand.spec.period_labels = addr_ptr(llist);
        }
        if let Some(ref ad) = outer_ad {
            cand.spec.grouped_const = !ad.left_join;
        }

        let base_cols: Vec<InnerCol> = merged_cols
            .iter()
            .map(|&mc| match mc {
                MemberCol::Base(ic) => ic,
                MemberCol::MemberDim(_) => InnerCol::Const(0),
            })
            .collect();
        let out_exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(tc.out)?.0)?;
        let mut out_ok = true;
        for ei in 0..list_len(out_exprs)? {
            if !walk_outer_expr_ex(
                &mut cand,
                list_nth(out_exprs, ei)?,
                sub_rti as u64,
                &base_cols,
                val_nn_mask,
                &mut |var_node| {
                    for &ge in &extra_group_exprs {
                        if expr_eq(addr_ptr(ge), addr_ptr(var_node))? {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                },
            )? {
                out_ok = false;
                break;
            }
        }
        if !out_ok || cand.spec.naggs == 0 || !two_level_summary_covered(&cand)? {
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
            return Ok(false);
        }

        cand.member_cover_path = subq_path.cast();
        cand.spec.has_member_rel = true;
        cand.spec.has_member_subset = true;
        cand.root = tc.root;
        sift_rs_scope_plan_order_target_plan(&mut cand, addr_ptr(out_exprs))?;
        let copy = pg_alloc_typed::<CScopePlan>(1, false)?;
        sift_pg_base::guard::copy_opt(&cand, copy, 1);
        add_path_parts(list_make1(ptr_addr(copy.cast::<c_void>()))?, tc.input_rel, tc.out, tc.extra)?;
        let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
        Ok(true)
    }
}
