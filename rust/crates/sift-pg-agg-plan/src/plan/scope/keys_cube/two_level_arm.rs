use super::two_level::{
    InnerCol, SLC_FLT_VAL_NOT_NULL, ST_AGGREF, ST_VAR, addr_ptr, cand_has_unsupported_features,
    classify_inner_aggref, compile_lc_pred_on, init_base_scope_plan, open_scope_candidate,
    ptr_addr, resolve_inner_folded, strip_oj_relids, union_period_col,
};
use super::two_level_lookup::{
    find_lmap_subquery, make_lookup_rel_slot, match_lookup_case_str, outer_join_ok_for_lookup,
    pairs_joined_for_lmap_rti, verify_lmap_not_null_filter,
};
use super::two_level_periods::{compile_union_period_quals, find_period_rel};
use super::two_level_union::{MappedArm, eval_to_const, extract_const_rows, non_resjunk_tlist};
use super::{lc_prepare_schema_ex, lc_var_col_idx};
use crate::plan::abi::scope::{CScopePlan, CSiftScopeOpsPrefix};
use crate::plan::scope::compile::compile_fact_quals_rs;
use crate::plan::scope::keys_cube::keys::key_filter;
use crate::plan::scope::lookup_map::map_each::fn_rel_path;
use crate::plan::scope::match_driver::{
    sift_agg_scope_matches, sift_agg_scope_pairs_joined, sift_agg_scope_pairs_ok,
};
use crate::plan::scope::periods::cover::{semi_ok, table_col_is_unique};
use crate::plan::scope::periods::{period_col, periods_begin};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_copy, bms_count, bms_del, bms_is_member, list_len, list_nth, rel_at, rte_fetch,
    strip_relabel,
};
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{fact_attno, fact_ok, index_col, plan_pairs_groups_ok};
use core::ptr;
use sift_host::SiftError;

use super::two_level::AP_RTE_RELATION;

pub(super) struct DirectArmResult {
    pub(super) cand: CScopePlan,
    pub(super) gi: u8,
    pub(super) inner_mask: u8,
    pub(super) val_nn_mask: u8,
    pub(super) cols: Vec<InnerCol>,
    pub(super) period_col_atts: Vec<i16>,
    pub(super) period_rows: Vec<Vec<u64>>,
    pub(super) period_rel_rti: u64,
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn compile_direct_arm(
    tc: &TryAuxCtx,
    arm: &MappedArm,
    target_sum_oid: u32,
    target_ord: i32,
    sub_ncols: usize,
) -> Result<Option<DirectArmResult>, SiftError> {
    unsafe {
        let subroot = arm.root;
        let inner_base = strip_oj_relids(
            subroot,
            ptr_addr(scope_pg::planner_query(subroot.cast())?.1),
        )?;
        let (inner_folded, inner_folded_att) = resolve_inner_folded(tc, subroot, inner_base)?;
        let inner_rels = bms_del(bms_copy(inner_base)?, inner_folded as i32)?;
        let nrels = bms_count(inner_rels)?;
        if !(3..=6).contains(&nrels) {
            return Ok(None);
        }
        let mut lc_rel: *mut sift_abi::PgNode = ptr::null_mut();
        let mut lc_rti = 0i32;
        for r in sift_pg_base::pg::ast::bms_iter(inner_rels as *const _) {
            let rel = rel_at(subroot.cast(), r)?;
            if !rel.is_null()
                && fn_rel_path(
                    subroot,
                    rel.cast(),
                    ptr::null(),
                    true,
                    true,
                    None,
                    None,
                    None,
                    None,
                )?
            {
                if !lc_rel.is_null() {
                    return Ok(None);
                }
                lc_rel = rel;
                lc_rti = r;
            }
        }
        if lc_rel.is_null() {
            return Ok(None);
        }
        let lc_lat = scope_pg::relation_base(lc_rel)?.2;
        let mut rem = bms_del(bms_copy(inner_rels)?, lc_rti)?;

        let lmap = find_lmap_subquery(subroot, lc_rti, rem)?;
        let mut entity_rel: *mut sift_abi::PgNode = ptr::null_mut();
        if let Some((_, lmap_rti, lmap_lat)) = lmap {
            if !outer_join_ok_for_lookup(subroot, lmap_rti)? {
                return Ok(None);
            }
            rem = bms_del(rem, lmap_rti)?;
            if bms_count(rem)? >= 4 {
                for er in sift_pg_base::pg::ast::bms_iter(rem as *const _) {
                    if !bms_is_member(er, lmap_lat)? || bms_is_member(er, lc_lat)? {
                        continue;
                    }
                    let rel = rel_at(subroot.cast(), er)?;
                    if rel.is_null() {
                        continue;
                    }
                    let rte = rte_fetch(subroot.cast(), er as u32)?;
                    let r0 = scope_pg::range_entry(rte)?;
                    if (r0.0 & 0xF) == AP_RTE_RELATION && (r0.0 & (16 | 32 | 256)) == 0 {
                        entity_rel = rel;
                        rem = bms_del(rem, er)?;
                        break;
                    }
                }
            }
        }

        let mut period_rel: *mut sift_abi::PgNode = ptr::null_mut();
        let mut period_rows: Vec<Vec<u64>> = Vec::new();
        let mut union_rows: Option<Vec<Vec<u64>>> = None;
        if bms_count(rem)? == 3 {
            let Some((pr, ur)) = find_period_rel(subroot, rem)? else {
                return Ok(None);
            };
            period_rel = pr;
            if let Some(urows) = ur {
                period_rows = urows.clone();
                union_rows = Some(urows);
            } else if let Some(rows) = extract_const_rows(subroot, pr)? {
                period_rows = rows;
            } else {
                return Ok(None);
            }
            rem = bms_del(rem, scope_pg::relation_base(period_rel)?.0 as i32)?;
        }
        if bms_count(rem)? != 2 {
            return Ok(None);
        }
        let mut it = sift_pg_base::pg::ast::bms_iter(rem as *const _);
        let a = it.next().unwrap_or(-1);
        let b = it.next().unwrap_or(-1);
        let period_rel_rti = if period_rel.is_null() {
            0
        } else {
            scope_pg::relation_base(period_rel)?.0
        };

        for swap in 0..2 {
            let (f_rti, p_rti) = if swap == 0 { (a, b) } else { (b, a) };
            let fact = rel_at(subroot.cast(), f_rti)?;
            let pairs = rel_at(subroot.cast(), p_rti)?;
            if fact.is_null()
                || pairs.is_null()
                || !bms_is_member(f_rti, lc_lat)?
                || !fact_ok(subroot, fact.cast())?
                || scope_pg::relation_shape(pairs)?.2 != 0
            {
                continue;
            }
            let mut p = init_base_scope_plan(
                tc,
                subroot,
                fact,
                pairs,
                lc_rel.cast(),
                period_rel,
                union_rows.is_some(),
                lmap.is_some(),
                inner_folded,
                inner_folded_att,
            )?;
            let joined_ok = if let Some((_, lmap_rti, _)) = lmap {
                pairs_joined_for_lmap_rti(&mut p, lmap_rti, false)?
            } else {
                sift_agg_scope_pairs_joined(&mut p)
            };
            if p.outer || !sift_agg_scope_pairs_ok(&mut p) || !joined_ok {
                continue;
            }
            let ixs = scope_pg::relation_size(fact)?[2];
            for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
                let ixinfo = item as usize as *mut sift_abi::PgNode;
                let Some((mut cand, nscopes)) = open_scope_candidate(&p, fact, ixinfo)? else {
                    continue;
                };
                for ord in 0..nscopes {
                    if target_ord >= 0 && ord != target_ord {
                        continue;
                    }
                    reset_plan_spec(&mut cand, ord);
                    if target_sum_oid != 0 && cand.spec.summary_oid != target_sum_oid {
                        continue;
                    }
                    let mut lk_rel_slot = make_lookup_rel_slot(entity_rel);
                    if !entity_rel.is_null() {
                        cand.lookup_rels = &raw mut lk_rel_slot;
                        cand.nlookup_rels = 1;
                    }
                    let mut matches = sift_agg_scope_matches(&mut cand, ord);
                    cand.lookup_rels = ptr::null_mut();
                    cand.nlookup_rels = 0;
                    if !matches {
                        reset_plan_spec(&mut cand, ord);
                        matches =
                            super::two_level_mat_cte::try_match_twoscope_mat_cte(&mut cand, ord)?;
                    }
                    if !matches {
                        continue;
                    }
                    let s = cand.scope.cast::<CSiftScopeOpsPrefix>();
                    if s.is_null()
                        || (*s).exec.is_null()
                        || cand.summary.is_null()
                        || !plan_pairs_groups_ok(&mut cand).unwrap_or(false)
                        || !cand.member_cover_path.is_null()
                    {
                        continue;
                    }
                    periods_begin(&mut cand)?;
                    let fid = f_rti as u64;
                    let mut arm_uses_lookup = false;
                    let mut matched_gi = -1i32;
                    if let Some((lmap_rel, lmap_rti, _)) = lmap
                        && let Some(mgi) = lc_prepare_schema_ex(&mut cand, true, true)?
                        && verify_lmap_not_null_filter(&cand, fid, lmap_rel, lmap_rti as u64)?
                    {
                        arm_uses_lookup = true;
                        matched_gi = mgi;
                    }
                    if !arm_uses_lookup {
                        let Some(rgi) = lc_prepare_schema_ex(&mut cand, false, true)? else {
                            continue;
                        };
                        matched_gi = rgi;
                    }
                    let lc_br = scope_pg::relation_base(lc_rel)?.1;
                    let mut val_nn_mask = 0u8;
                    let mut br_ok = true;
                    for br_item in crate::plan::scope::pg_leaf::list_ptrs(lc_br) {
                        let ri = nodes::restrict_info_fields(br_item)?;
                        if ri.1 != 0 {
                            br_ok = false;
                            break;
                        }
                        let Some(fidx) = compile_lc_pred_on(&mut cand, ri.0, true)? else {
                            br_ok = false;
                            break;
                        };
                        let flt = cand.spec.lc_filters[fidx as usize];
                        if flt.op == SLC_FLT_VAL_NOT_NULL {
                            val_nn_mask |= 1u8 << flt.str_idx;
                        }
                    }
                    if !br_ok {
                        continue;
                    }
                    cand.spec.list_cube = true;
                    cand.spec.lc_group_idx = matched_gi as u8;

                    let r6 = scope_pg::planner_query(subroot.cast())?;
                    let tlist = scope_pg::query_shape(r6.0)?[3];
                    let ng = list_len(ptr_addr(r6.2))?;
                    if ng == 0 {
                        continue;
                    }
                    let fact_relid =
                        scope_pg::range_relation(rte_fetch(subroot.cast(), f_rti as u32)?)?.0
                            as u32;
                    let fnn = scope_pg::relation_paths(cand.fact.cast())?.2;
                    let mut id_attno = 0i16;
                    let mut id_notnull = false;
                    let mut inner_mask = 0u8;
                    let mut union_period_atts = Vec::new();
                    let up_relid = if union_rows.is_some() {
                        period_rel_rti
                    } else {
                        0
                    };
                    let mut grp_ok = true;
                    for gi in 0..ng {
                        let expr = cat::sort_expression(list_nth(ptr_addr(r6.2), gi)?, tlist)?;
                        if arm_uses_lookup {
                            let (_, lmap_rti, _) = lmap.unwrap();
                            if let Some(sidx) = match_lookup_case_str(
                                &cand,
                                ptr_addr(expr),
                                fid,
                                lmap_rti as u64,
                            )? {
                                inner_mask |= 1u8 << sidx;
                                continue;
                            }
                        } else if let Some(sidx) = lc_var_col_idx(&cand, expr, false)? {
                            inner_mask |= 1u8 << (sidx as u8);
                            continue;
                        }
                        if eval_to_const(ptr_addr(expr))?.is_some() {
                            continue;
                        }
                        if !cand.period_rel.is_null() && period_col(&mut cand, expr)? != 0 {
                            continue;
                        }
                        if union_period_col(up_relid, ptr_addr(expr), &mut union_period_atts)? != 0
                        {
                            continue;
                        }
                        let (t, bare) = strip_relabel(ptr_addr(expr))?;
                        if t != ST_VAR {
                            grp_ok = false;
                            break;
                        }
                        let v0 = scope_pg::variable(bare, 0)?;
                        let att = v0[1] as i16;
                        if v0[0] != fid || v0[2] != 0 || att <= 0 {
                            grp_ok = false;
                            break;
                        }
                        if index_col(&cand, addr_ptr(bare))? == cand.layout.member_col
                            || att == fact_attno(&cand, cand.layout.member_col)?
                        {
                            continue;
                        }
                        if table_col_is_unique(fact_relid, att)? {
                            id_attno = att;
                            id_notnull = bms_is_member(i32::from(att), fnn)?;
                            continue;
                        }
                        grp_ok = false;
                        break;
                    }
                    if !grp_ok
                        || id_attno <= 0
                        || !matches!(inner_mask, 0b000 | 0b001 | 0b011 | 0b111)
                    {
                        continue;
                    }

                    let arm_exprs = non_resjunk_tlist(tlist)?;
                    let mut cols = vec![InnerCol::Other; sub_ncols];
                    let mut period_col_atts = vec![0i16; sub_ncols];
                    for (sub_i, &arm_att) in arm.col_map.iter().enumerate() {
                        if sub_i >= sub_ncols {
                            break;
                        }
                        let Some(&e) = arm_exprs.get((arm_att - 1) as usize) else {
                            continue;
                        };
                        if arm_uses_lookup {
                            let (_, lmap_rti, _) = lmap.unwrap();
                            if let Some(sidx) =
                                match_lookup_case_str(&cand, e, fid, lmap_rti as u64)?
                            {
                                cols[sub_i] = InnerCol::LcStr(sidx);
                                continue;
                            }
                        } else if let Some(sidx) = lc_var_col_idx(&cand, addr_ptr(e), false)? {
                            cols[sub_i] = InnerCol::LcStr(sidx as u8);
                            continue;
                        }
                        if let Some(c) = eval_to_const(e)? {
                            cols[sub_i] = InnerCol::Const(c);
                            continue;
                        }
                        if !cand.period_rel.is_null() {
                            let pcol = period_col(&mut cand, addr_ptr(e))?;
                            if pcol != 0 {
                                cols[sub_i] = InnerCol::Period(pcol);
                                let (pt, pb) = strip_relabel(e)?;
                                if pt == ST_VAR {
                                    period_col_atts[sub_i] = scope_pg::variable(pb, 0)?[1] as i16;
                                }
                                continue;
                            }
                        }
                        if up_relid != 0 {
                            let pcol = union_period_col(up_relid, e, &mut union_period_atts)?;
                            if pcol != 0 {
                                cols[sub_i] = InnerCol::Period(pcol);
                                let (pt, pb) = strip_relabel(e)?;
                                if pt == ST_VAR {
                                    period_col_atts[sub_i] = scope_pg::variable(pb, 0)?[1] as i16;
                                }
                                continue;
                            }
                        }
                        let (t, bare) = strip_relabel(e)?;
                        if t == ST_VAR {
                            let v0 = scope_pg::variable(bare, 0)?;
                            let att = v0[1] as i16;
                            if v0[0] == fid && v0[2] == 0 {
                                if att == id_attno {
                                    cols[sub_i] = InnerCol::FactId;
                                } else if index_col(&cand, addr_ptr(bare))?
                                    == cand.layout.member_col
                                    || att == fact_attno(&cand, cand.layout.member_col)?
                                {
                                    cols[sub_i] = InnerCol::MemberId;
                                }
                            }
                            continue;
                        }
                        if t == ST_AGGREF
                            && let Some(ic) = classify_inner_aggref(
                                &mut cand,
                                bare,
                                fid,
                                id_attno,
                                id_notnull,
                                val_nn_mask,
                            )?
                        {
                            cols[sub_i] = ic;
                        }
                    }

                    if !key_filter(&mut cand)?
                        || !compile_fact_quals_rs(&mut cand)
                        || !semi_ok(&mut cand)?
                    {
                        continue;
                    }
                    if let Some(ref urows) = union_rows
                        && !compile_union_period_quals(
                            &mut cand,
                            period_rel,
                            urows,
                            &union_period_atts,
                        )?
                    {
                        continue;
                    }
                    if cand_has_unsupported_features(&cand) {
                        continue;
                    }
                    return Ok(Some(DirectArmResult {
                        cand,
                        gi: matched_gi as u8,
                        inner_mask,
                        val_nn_mask,
                        cols,
                        period_col_atts,
                        period_rows,
                        period_rel_rti,
                    }));
                }
                let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
            }
        }
        Ok(None)
    }
}
