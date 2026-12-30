use super::two_level::{
    AP_RTE_CTE, InnerCol, RTE_KIND_SUBQUERY, SLC_FLT_VAL_NOT_NULL, ST_AGGREF, ST_OPEXPR, ST_VAR, addr_ptr,
    cand_has_unsupported_features, classify_inner_aggref, compile_lc_pred_on, init_base_scope_plan,
    open_scope_candidate, ptr_addr, resolve_inner_folded, strip_oj_relids, union_period_col,
};
use super::two_level_lookup::{find_lmap_subquery, match_lookup_case_str, verify_lmap_not_null_filter};
use super::two_level_mat_cte::{
    MemberArmResult, MemberCol, MemberMappedArm, ST_SUBLINK, flatten_and_quals, match_single_leg_subquery,
    plain_single_rel_select,
};
use super::two_level_periods::{compile_union_period_quals, eval_to_const, extract_const_rows, find_period_rel};
use super::two_level_union::non_resjunk_tlist;
use super::{lc_prepare_schema_ex, lc_var_col_idx};
use crate::plan::abi::scope::{CScopePlan, CSiftScopeLeg, CSiftScopeOpsPrefix};
use crate::plan::host::client::fd_get;
use crate::plan::host::fields::FD_SPECIALJOININFO_OJRELID;
use crate::plan::host::pg as host_pg;
use crate::plan::scope::compile::compile_fact_quals_rs;
use crate::plan::scope::keys_cube::keys::{any_sublink_lhs, key_filter};
use crate::plan::scope::lookup_map::map_each::fn_rel_path;
use crate::plan::scope::matching::pairs::cte_query;
use crate::plan::scope::periods::cover::{semi_ok, table_col_is_unique};
use crate::plan::scope::periods::window::month_group;
use crate::plan::scope::periods::{period_col, periods_begin};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_copy, bms_count, bms_del, bms_is_member, bms_is_subset, copy_obj, expr_eq, expr_type_mod_coll,
    list_len, list_nth, rel_at, rte_fetch, strip_relabel, tag,
};
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{fact_attno, fact_ok, index_col};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{JOIN_LEFT, JOIN_SEMI};

const PG_RTE_SUBQUERY: u64 = 1;
const SLC_COMPLETE_MEMBER_LC_BIT: u8 = 16;

fn bms_vec(bms: u64) -> Vec<i32> {
    unsafe { sift_pg_base::pg::ast::bms_iter(bms as *const _).collect() }
}

pub(super) fn find_var_in_tlist(q: *mut sift_abi::PgNode, rti: i32, att: i16) -> Result<Option<(i16, u32)>, SiftError> {
    let tlist = scope_pg::query_shape(q)?[3];
    for i in 0..list_len(tlist)? {
        let tf = nodes::target_entry_fields(list_nth(tlist, i)?)?;
        if tf.1 != 0 {
            continue;
        }
        let (t, bare) = strip_relabel(tf.0)?;
        if t == ST_VAR {
            let v = scope_pg::variable(bare, 0)?;
            if v[0] as i32 == rti && v[2] == 0 && v[1] as i16 == att {
                return Ok(Some(((i + 1) as i16, scope_pg::variable(bare, 1)?[0] as u32)));
            }
        }
    }
    Ok(None)
}

fn extract_mat_cte_sublinks(
    subroot: *mut sift_abi::HostPlannerInfo,
    p_rti: i32,
) -> Result<Option<(i16, u32, Vec<*mut sift_abi::PgNode>)>, SiftError> {
    let p_rte = rte_fetch(subroot.cast(), p_rti as u32)?;
    let r0 = scope_pg::range_entry(p_rte)?;
    if (r0.0 & 0xF) != AP_RTE_CTE || (r0.0 & (16 | 32 | 64 | 256)) != 0 {
        return Ok(None);
    }
    let cte_q = cte_query(subroot, p_rte)?;
    let Some((dim_rti, dim_oid, raw_quals)) = plain_single_rel_select(cte_q)? else {
        return Ok(None);
    };
    let mut quals = Vec::new();
    flatten_and_quals(raw_quals, &mut quals)?;
    let mut cand_att = 0i16;
    let mut sublinks: Vec<*mut sift_abi::PgNode> = Vec::new();
    for &q in &quals {
        if tag(q)? != ST_SUBLINK {
            continue;
        }
        let (lt, lb) = strip_relabel(any_sublink_lhs(q)?)?;
        if lt != ST_VAR {
            continue;
        }
        let lv = scope_pg::variable(lb, 0)?;
        let att = lv[1] as i16;
        if lv[0] as i32 != dim_rti || lv[2] != 0 || att <= 0 {
            continue;
        }
        let sl = scope_pg::node_fields(q, 0, 16)?;
        if sl[3] == 0 || sl[1] == 0 {
            continue;
        }
        if cand_att == 0 {
            cand_att = att;
        }
        if att == cand_att {
            sublinks.push(addr_ptr(sl[1]));
        }
    }
    if cand_att <= 0 || sublinks.is_empty() || !table_col_is_unique(dim_oid, cand_att)? {
        return Ok(None);
    }
    let Some((cand_d_att, member_id_type)) = find_var_in_tlist(cte_q, dim_rti, cand_att)? else {
        return Ok(None);
    };
    if member_id_type == 0 {
        return Ok(None);
    }
    Ok(Some((cand_d_att, member_id_type, sublinks)))
}

fn outer_joins_ok_for_member(
    subroot: *mut sift_abi::HostPlannerInfo,
    lmap_rti: i32,
    member_relids: u64,
) -> Result<bool, SiftError> {
    let jinfo = scope_pg::planner_join_info(subroot.cast())?.1;
    let mut saw_lmap = lmap_rti <= 0;
    for item in crate::plan::scope::pg_leaf::list_ptrs(jinfo) {
        let sj = nodes::specialjoininfo_jointype_fields(item)?;
        if sj.0 == JOIN_SEMI {
            continue;
        }
        if sj.0 == JOIN_LEFT && lmap_rti > 0 && bms_count(sj.2)? == 1 && bms_is_member(lmap_rti, sj.2)? {
            saw_lmap = true;
            continue;
        }
        if sj.0 == JOIN_LEFT && bms_is_subset(sj.1, member_relids)? && bms_is_subset(sj.2, member_relids)? {
            continue;
        }
        return Ok(false);
    }
    Ok(saw_lmap)
}

fn member_joined_to_fact(
    subroot: *mut sift_abi::HostPlannerInfo,
    f_rti: i32,
    fk: i16,
    p_rti: i32,
    cand_d_att: i16,
    member_relids: u64,
) -> Result<bool, SiftError> {
    let ecs = scope_pg::planner_join_info(subroot.cast())?.0;
    let mem_vec = bms_vec(member_relids);
    let mut found = false;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        if (e0[0] & (2 | 4)) != 0 {
            continue;
        }
        let ec_rels = strip_oj_relids(subroot, e0[2])?;
        if !bms_is_member(f_rti, ec_rels)? || !mem_vec.iter().any(|&r| bms_is_member(r, ec_rels).unwrap_or(false)) {
            continue;
        }
        let (mut ok_fact, mut ok_pair, mut all_ok) = (false, false, true);
        for mem in crate::plan::scope::pg_leaf::list_ptrs(e0[1]) {
            let (t, bare) = strip_relabel(scope_pg::equivalence(mem, 2)?[0])?;
            if t != ST_VAR {
                all_ok = false;
                break;
            }
            let v0 = scope_pg::variable(bare, 0)?;
            if v0[2] != 0 {
                all_ok = false;
                break;
            }
            if v0[0] as i32 == f_rti && v0[1] as i16 == fk {
                ok_fact = true;
            } else if v0[0] as i32 == p_rti && v0[1] as i16 == cand_d_att {
                ok_pair = true;
            } else {
                all_ok = false;
                break;
            }
        }
        if all_ok && ok_fact && ok_pair {
            found = true;
        } else {
            return Ok(false);
        }
    }
    Ok(found)
}

fn extra_member_rels_isolated(
    subroot: *mut sift_abi::HostPlannerInfo,
    member_relids: u64,
    p_rti: i32,
    f_rti: i32,
) -> Result<bool, SiftError> {
    let mem_vec = bms_vec(member_relids);
    for &r in &mem_vec {
        if r == p_rti {
            continue;
        }
        let rel = rel_at(subroot.cast(), r)?;
        if rel.is_null() {
            return Ok(false);
        }
        let lat = scope_pg::relation_base(rel)?.2;
        if lat != 0 && !bms_is_subset(lat, member_relids)? {
            return Ok(false);
        }
        for ri in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::relation_shape(rel)?.2) {
            let vnos = strip_oj_relids(subroot, nodes::varnos(subroot.cast(), nodes::restrict_info_fields(ri)?.0)?)?;
            if !bms_is_subset(vnos, member_relids)? {
                return Ok(false);
            }
        }
    }
    let fact_rel = rel_at(subroot.cast(), f_rti)?;
    let extra = bms_vec(bms_del(bms_copy(member_relids)?, p_rti)?);
    if !fact_rel.is_null() && !extra.is_empty() {
        for ri in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::relation_shape(fact_rel)?.2) {
            let vnos = nodes::varnos(subroot.cast(), nodes::restrict_info_fields(ri)?.0)?;
            if extra.iter().any(|&er| bms_is_member(er, vnos).unwrap_or(false)) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn resolve_member_join_rel(
    subroot: *mut sift_abi::HostPlannerInfo,
    pairs: *mut sift_abi::PgNode,
    p_rti: i32,
    member_relids: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mem_vec = bms_vec(member_relids);
    if mem_vec.len() <= 1 {
        return Ok(pairs);
    }
    let mut outer = pairs;
    let mut jids = host_pg::bms_singleton(i64::from(p_rti))?;
    let sj_list = scope_pg::planner_join_info(subroot.cast())?.1;
    let mut ok = true;
    for &r in &mem_vec {
        if r == p_rti {
            continue;
        }
        let drel = rel_at(subroot.cast(), r)?;
        if drel.is_null() {
            ok = false;
            break;
        }
        jids = host_pg::bms_add_member(jids, i64::from(r))?;
        let mut sj_ptr: *mut sift_abi::PgNode = ptr::null_mut();
        for item in crate::plan::scope::pg_leaf::list_ptrs(sj_list) {
            let sj = nodes::specialjoininfo_jointype_fields(item)?;
            if sj.0 == JOIN_LEFT && bms_count(sj.1)? == 1 && bms_is_member(r, sj.1)? {
                sj_ptr = addr_ptr(item);
                let oj = fd_get(sj_ptr.cast(), FD_SPECIALJOININFO_OJRELID) as i64;
                if oj > 0 {
                    jids = host_pg::bms_add_member(jids, oj)?;
                }
                break;
            }
        }
        let mut next = host_pg::join_rel(subroot.cast(), jids)?;
        if next.is_null() && !sj_ptr.is_null() {
            host_pg::left_join_paths(subroot.cast(), outer, drel, sj_ptr, jids)?;
            next = host_pg::join_rel(subroot.cast(), jids)?;
        }
        if next.is_null() {
            ok = false;
            break;
        }
        outer = next;
    }
    let _ = host_pg::bms_free(jids);
    Ok(if ok { outer } else { ptr::null_mut() })
}

fn fact_var_att(expr: u64, fid: u64) -> Result<Option<(u64, i16)>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t != ST_VAR {
        return Ok(None);
    }
    let v0 = scope_pg::variable(bare, 0)?;
    let att = v0[1] as i16;
    Ok((v0[0] == fid && v0[2] == 0 && att > 0).then_some((bare, att)))
}

fn compile_lc_br_quals(cand: &mut CScopePlan, lc_rel: *mut sift_abi::PgNode) -> Result<Option<u8>, SiftError> {
    let mut val_nn_mask = 0u8;
    for item in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::relation_base(lc_rel)?.1) {
        let ri = nodes::restrict_info_fields(item)?;
        if ri.1 != 0 {
            return Ok(None);
        }
        let Some(fidx) = compile_lc_pred_on(cand, ri.0, true)? else {
            return Ok(None);
        };
        let flt = cand.spec.lc_filters[fidx as usize];
        if flt.op == SLC_FLT_VAL_NOT_NULL {
            val_nn_mask |= 1u8 << flt.str_idx;
        }
    }
    Ok(Some(val_nn_mask))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_member_arm(
    tc: &TryAuxCtx,
    arm: &MemberMappedArm,
    target_sum_oid: u32,
    target_ord: i32,
    sub_ncols: usize,
) -> Result<Option<MemberArmResult>, SiftError> {
    unsafe {
        let subroot = arm.root;
        let base_raw = ptr_addr(scope_pg::planner_query(subroot.cast())?.1);
        let base = strip_oj_relids(subroot, base_raw)?;
        let (inner_folded, inner_folded_att) = resolve_inner_folded(tc, subroot, base)?;
        let inner_rels = bms_del(bms_copy(base)?, inner_folded as i32)?;
        let rel_cnt = bms_count(inner_rels)?;
        if !(3..=8).contains(&rel_cnt) {
            return Ok(None);
        }
        let mut lc_found: Option<(*mut sift_abi::PgNode, i32)> = None;
        for r in bms_vec(inner_rels) {
            let rel = rel_at(subroot.cast(), r)?;
            let is_lc =
                !rel.is_null() && fn_rel_path(subroot, rel.cast(), ptr::null(), true, true, None, None, None, None)?;
            if is_lc {
                if lc_found.replace((rel, r)).is_some() {
                    return Ok(None);
                }
            }
        }
        let Some((lc_rel, lc_rti)) = lc_found else {
            return Ok(None);
        };
        let lc_lat = scope_pg::relation_base(lc_rel)?.2;
        let mut rem = bms_del(bms_copy(inner_rels)?, lc_rti)?;

        let lmap = find_lmap_subquery(subroot, lc_rti, rem)?;
        let lmap_rti = lmap.map_or(0, |(_, r, _)| r);
        if lmap_rti > 0 {
            rem = bms_del(rem, lmap_rti)?;
        }

        let mut period_rel: *mut sift_abi::PgNode = ptr::null_mut();
        let mut period_rows: Vec<Vec<u64>> = Vec::new();
        let mut union_rows: Option<Vec<Vec<u64>>> = None;
        if bms_count(rem)? >= 3
            && let Some((pr, ur)) = find_period_rel(subroot, rem)?
        {
            period_rel = pr;
            period_rows = match ur {
                Some(u) => {
                    union_rows = Some(u.clone());
                    u
                }
                None => match extract_const_rows(subroot, pr)? {
                    Some(rows) => rows,
                    None => return Ok(None),
                },
            };
            rem = bms_del(rem, scope_pg::relation_base(period_rel)?.0 as i32)?;
        }

        let mut fact_found: Option<(*mut sift_abi::PgNode, i32)> = None;
        for r in bms_vec(rem) {
            let rel = rel_at(subroot.cast(), r)?;
            if !rel.is_null() && bms_is_member(r, lc_lat)? && fact_ok(subroot, rel.cast())? {
                if fact_found.is_some() {
                    return Ok(None);
                }
                fact_found = Some((rel, r));
            }
        }
        let Some((fact, f_rti)) = fact_found else {
            return Ok(None);
        };
        let member_relids = bms_del(bms_copy(rem)?, f_rti)?;
        let nmem_rels = bms_count(member_relids)?;
        if nmem_rels < 1 || !outer_joins_ok_for_member(subroot, lmap_rti, member_relids)? {
            return Ok(None);
        }

        let mut cte_found: Option<(i32, i16, u32, Vec<*mut sift_abi::PgNode>)> = None;
        for r in bms_vec(member_relids) {
            if let Some((d_att, mty, subs)) = extract_mat_cte_sublinks(subroot, r)? {
                if cte_found.is_some() {
                    return Ok(None);
                }
                cte_found = Some((r, d_att, mty, subs));
            }
        }
        let Some((p_rti, cand_d_att, member_id_type, sublinks)) = cte_found else {
            return Ok(None);
        };
        if !extra_member_rels_isolated(subroot, member_relids, p_rti, f_rti)? {
            return Ok(None);
        }
        let pairs = rel_at(subroot.cast(), p_rti)?;
        if pairs.is_null() {
            return Ok(None);
        }
        let member_rel = resolve_member_join_rel(subroot, pairs, p_rti, member_relids)?;
        if member_rel.is_null() || scope_pg::relation_shape(member_rel)?.3 == 0 {
            return Ok(None);
        }

        let period_rel_rti = if period_rel.is_null() { 0 } else { scope_pg::relation_base(period_rel)?.0 };
        let p = init_base_scope_plan(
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
        let ixs = scope_pg::relation_size(fact)?[2];
        for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
            let Some((mut cand, nscopes)) = open_scope_candidate(&p, fact, addr_ptr(item))? else {
                continue;
            };
            for ord in 0..nscopes {
                if target_ord >= 0 && ord != target_ord {
                    continue;
                }
                reset_plan_spec(&mut cand, ord);
                let s = cand.scope.cast::<CSiftScopeOpsPrefix>();
                if (target_sum_oid != 0 && cand.spec.summary_oid != target_sum_oid)
                    || s.is_null()
                    || (*s).exec.is_null()
                    || cand.summary.is_null()
                {
                    continue;
                }
                let owner = cand.summary;
                let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
                let nlegs =
                    crate::plan::pb::core::scope_legs_rs(owner.cast(), ord, legs.as_mut_ptr().cast()).unwrap_or(0);
                if nlegs != 1
                    || crate::plan::host::scope::summary::spec_pairs_multiset(owner.cast(), ord as u64)
                        .map_or(true, |r| r != 0)
                {
                    continue;
                }
                let Some(&matched_sub) =
                    sublinks.iter().find(|&&sq| match_single_leg_subquery(sq, legs[0]).unwrap_or(false))
                else {
                    continue;
                };
                let ops = &*s;
                if !ops.derived_layout.is_some_and(|f| f(cand.irel.cast(), cand.summary.cast(), &mut cand.layout)) {
                    continue;
                }
                cand.spec.summary_gen = cand.layout.summary_gen;
                cand.leg = legs[0];
                cand.spec.key_type = cat::tail::attribute_type(u64::from(cand.leg.rel), cand.leg.key as u64)?[0] as u32;
                if !ops.key_codes.is_some_and(|f| f(cand.spec.key_type, cand.spec.key_type)) {
                    continue;
                }
                cand.pairs_query = matched_sub.cast();
                cand.pairs_member_att = cand_d_att;
                cand.once = true;
                let fk = fact_attno(&mut cand, cand.layout.member_col)?;
                if !member_joined_to_fact(subroot, f_rti, fk, p_rti, cand_d_att, member_relids)? {
                    continue;
                }

                periods_begin(&mut cand)?;
                let fid = f_rti as u64;
                let (arm_uses_lookup, matched_gi) = match lmap {
                    Some((lmap_rel, lr, _)) => match lc_prepare_schema_ex(&mut cand, true, true)? {
                        Some(mgi) if verify_lmap_not_null_filter(&cand, fid, lmap_rel, lr as u64)? => (true, mgi),
                        _ => match lc_prepare_schema_ex(&mut cand, false, true)? {
                            Some(rgi) => (false, rgi),
                            None => continue,
                        },
                    },
                    None => match lc_prepare_schema_ex(&mut cand, false, true)? {
                        Some(rgi) => (false, rgi),
                        None => continue,
                    },
                };
                if matched_gi < 0
                    || (matched_gi as usize) >= usize::from(cand.layout.nlist_cubes)
                    || (cand.layout.list_cubes[matched_gi as usize].complete & SLC_COMPLETE_MEMBER_LC_BIT) == 0
                {
                    continue;
                }
                let Some(val_nn_mask) = compile_lc_br_quals(&mut cand, lc_rel)? else {
                    continue;
                };
                cand.spec.list_cube = true;
                cand.spec.lc_group_idx = matched_gi as u8;
                let (q_node, _, grp_node, _) = scope_pg::planner_query(subroot.cast())?;
                let (tlist, ng) = (scope_pg::query_shape(q_node)?[3], list_len(ptr_addr(grp_node))?);
                if ng == 0 {
                    continue;
                }
                let fact_relid = scope_pg::range_relation(rte_fetch(subroot.cast(), f_rti as u32)?)?.0 as u32;
                let fnn = scope_pg::relation_paths(fact)?.2;
                let (mut id_attno, mut id_notnull, mut inner_mask) = (0i16, false, 0u8);
                let (mut period_col_atts, mut dim_exprs) = (Vec::new(), Vec::<u64>::new());
                let mut grp_ok = true;
                for gi in 0..ng {
                    let gexpr = cat::sort_expression(list_nth(ptr_addr(grp_node), gi)?, tlist)?;
                    let ga = ptr_addr(gexpr);
                    let lc_hit = if arm_uses_lookup {
                        match_lookup_case_str(&cand, ga, fid, lmap_rti as u64)?
                    } else {
                        lc_var_col_idx(&cand, gexpr, false)?.map(|s| s as u8)
                    };
                    if let Some(sidx) = lc_hit {
                        inner_mask |= 1u8 << sidx;
                        continue;
                    }
                    if (!cand.period_rel.is_null() && period_col(&mut cand, gexpr)? != 0)
                        || union_period_col(period_rel_rti, ga, &mut period_col_atts)? != 0
                        || month_group(&mut cand, gexpr)?
                        || eval_to_const(ga)?.is_some()
                    {
                        continue;
                    }
                    if let Some((bare, att)) = fact_var_att(ga, fid)? {
                        let is_mem = index_col(&cand, addr_ptr(bare))? == cand.layout.member_col
                            || att == fact_attno(&mut cand, cand.layout.member_col)?;
                        if is_mem {
                            continue;
                        }
                        if table_col_is_unique(fact_relid, att)? {
                            id_attno = att;
                            id_notnull = bms_is_member(i32::from(att), fnn)?;
                            continue;
                        }
                    }
                    let vnos = strip_oj_relids(subroot, nodes::varnos(subroot.cast(), ga)?)?;
                    if vnos != 0 && bms_is_subset(vnos, member_relids)? && nodes::volatile(gexpr)? == 0 {
                        if !dim_exprs.iter().any(|&de| expr_eq(addr_ptr(de), gexpr).unwrap_or(false)) {
                            dim_exprs.push(ga);
                        }
                        continue;
                    }
                    grp_ok = false;
                    break;
                }
                let mask_valid = matches!(inner_mask, 0b000 | 0b001 | 0b011 | 0b111);
                if !(grp_ok && id_attno > 0 && mask_valid) {
                    continue;
                }
                let exprs = non_resjunk_tlist(tlist)?;
                let mut cols = vec![MemberCol::Base(InnerCol::Other); sub_ncols];
                for (out_idx, &att) in arm.col_map.iter().take(sub_ncols).enumerate() {
                    let Some(&e) = (att >= 1).then(|| exprs.get((att - 1) as usize)).flatten() else {
                        continue;
                    };
                    if let Some(pos) =
                        dim_exprs.iter().position(|&de| expr_eq(addr_ptr(de), addr_ptr(e)).unwrap_or(false))
                    {
                        cols[out_idx] = MemberCol::MemberDim(pos);
                        continue;
                    }
                    let lc_hit = if arm_uses_lookup {
                        match_lookup_case_str(&cand, e, fid, lmap_rti as u64)?
                    } else {
                        lc_var_col_idx(&cand, addr_ptr(e), false)?.map(|s| s as u8)
                    };
                    if let Some(sidx) = lc_hit {
                        cols[out_idx] = MemberCol::Base(InnerCol::LcStr(sidx));
                        continue;
                    }
                    let pcol = if !cand.period_rel.is_null() {
                        period_col(&mut cand, addr_ptr(e))?
                    } else if period_rel_rti != 0 {
                        union_period_col(period_rel_rti, e, &mut period_col_atts)?
                    } else {
                        0
                    };
                    if pcol != 0 {
                        cols[out_idx] = MemberCol::Base(InnerCol::Period(pcol));
                        continue;
                    }
                    if month_group(&mut cand, addr_ptr(e))? {
                        cols[out_idx] = MemberCol::Base(InnerCol::Month);
                        continue;
                    }
                    if let Some((bare, vatt)) = fact_var_att(e, fid)? {
                        if vatt == id_attno {
                            cols[out_idx] = MemberCol::Base(InnerCol::FactId);
                        } else if index_col(&cand, addr_ptr(bare))? == cand.layout.member_col
                            || vatt == fact_attno(&mut cand, cand.layout.member_col)?
                        {
                            cols[out_idx] = MemberCol::Base(InnerCol::MemberId);
                        }
                        continue;
                    }
                    let (t, bare) = strip_relabel(e)?;
                    if t == ST_AGGREF
                        && let Some(ic) =
                            classify_inner_aggref(&mut cand, bare, fid, id_attno, id_notnull, val_nn_mask)?
                    {
                        cols[out_idx] = MemberCol::Base(ic);
                    } else if let Some(c) = eval_to_const(e)? {
                        cols[out_idx] = MemberCol::Base(InnerCol::Const(c));
                    }
                }

                // Extra member-side joins (e.g. `LEFT JOIN dim_a`) live in `pairs->joininfo`,
                // which `extra_member_rels_isolated` already verified are strictly member-local.
                if nmem_rels > 1 {
                    cand.route = true;
                }
                let kf_ok = key_filter(&mut cand)?;
                cand.route = false;
                if !kf_ok
                    || !compile_fact_quals_rs(&mut cand)
                    || !semi_ok(&mut cand)?
                    || cand_has_unsupported_features(&cand)
                {
                    continue;
                }
                if let Some(ref urows) = union_rows
                    && !compile_union_period_quals(&mut cand, period_rel, urows, &period_col_atts)?
                {
                    continue;
                }
                return Ok(Some(MemberArmResult {
                    cand,
                    subroot,
                    p_rti,
                    cand_d_att,
                    member_id_type,
                    member_rel,
                    dim_exprs,
                    gi: matched_gi as u8,
                    inner_mask,
                    val_nn_mask,
                    cols,
                    period_rows,
                    period_rel_rti,
                }));
            }
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
        }
        Ok(None)
    }
}

pub(super) fn build_member_subquery_path(
    arm0: &MemberArmResult,
    scan_rti: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let inner_pt = cat::empty_target()?;
    let mem_var =
        cat::make_var(arm0.p_rti as u64, u64::from(arm0.member_id_type), u64::MAX, 0, arm0.cand_d_att as u64)?;
    let _ = cat::add_column(inner_pt, mem_var)?;
    let mut dim_types: Vec<(u32, i32, u32)> = Vec::with_capacity(arm0.dim_exprs.len());
    for &de in &arm0.dim_exprs {
        let pe = copy_obj(de)?;
        dim_types.push(expr_type_mod_coll(pe)?);
        let _ = cat::add_column(inner_pt, addr_ptr(pe))?;
    }
    let _ = cat::cost_target(arm0.subroot.cast(), inner_pt)?;
    let ch = scope_pg::relation_shape(arm0.member_rel)?.3;
    let proj = cat::project_path(arm0.subroot.cast(), arm0.member_rel, ch, inner_pt)?;

    let outer_pt = cat::empty_target()?;
    let ov0 = cat::make_var(scan_rti as u64, u64::from(arm0.member_id_type), u64::MAX, 0, 1)?;
    let _ = cat::add_column(outer_pt, ov0)?;
    for (j, &(ty, tm, coll)) in dim_types.iter().enumerate() {
        let ov = cat::make_var(scan_rti as u64, u64::from(ty), tm as i64 as u64, u64::from(coll), (j + 2) as u64)?;
        let _ = cat::add_column(outer_pt, ov)?;
    }
    let proj_cost = nodes::path_startup_cost_fields(ptr_addr(proj))?.1;
    let subq_path = crate::ile::make_subquery_scan_path(
        scan_rti as u64,
        PG_RTE_SUBQUERY,
        ptr_addr(outer_pt),
        arm0.subroot.cast(),
        ptr_addr(proj),
        proj_cost,
    )?;
    Ok(addr_ptr(subq_path))
}

pub(super) struct MemberOuterAd {
    pub(super) ad_rti: i32,
    pub(super) ad_join_att: i16,
    pub(super) sub_join_att: i16,
    pub(super) rows: Vec<Vec<u64>>,
    pub(super) left_join: bool,
}

fn match_var_eq_pair(clause: u64, r1: i32, r2: i32) -> Result<Option<(i16, i16)>, SiftError> {
    let (t, bare) = strip_relabel(clause)?;
    if t != ST_OPEXPR {
        return Ok(None);
    }
    let args = nodes::op_expr_fields(bare)?.0;
    if list_len(args)? != 2 {
        return Ok(None);
    }
    let a0 = strip_relabel(list_nth(args, 0)?)?;
    let a1 = strip_relabel(list_nth(args, 1)?)?;
    if a0.0 != ST_VAR || a1.0 != ST_VAR {
        return Ok(None);
    }
    let v0 = scope_pg::variable(a0.1, 0)?;
    let v1 = scope_pg::variable(a1.1, 0)?;
    let (att0, att1) = (v0[1] as i16, v1[1] as i16);
    if v0[2] != 0 || v1[2] != 0 || att0 <= 0 || att1 <= 0 {
        return Ok(None);
    }
    match (v0[0] as i32, v1[0] as i32) {
        (x, y) if x == r1 && y == r2 => Ok(Some((att0, att1))),
        (x, y) if x == r2 && y == r1 => Ok(Some((att1, att0))),
        _ => Ok(None),
    }
}

fn find_outer_ad_ec_pair(
    root: *mut sift_abi::HostPlannerInfo,
    ad_rti: i32,
    sub_rti: i32,
) -> Result<Option<(i16, i16)>, SiftError> {
    for ec in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::planner_join_info(root.cast())?.0) {
        if (scope_pg::equivalence(ec, 0)?[0] & 1) != 0 {
            continue;
        }
        let (mut a_att, mut s_att) = (0i16, 0i16);
        for em in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::equivalence(ec, 1)?[1]) {
            let (t, bare) = strip_relabel(scope_pg::equivalence(em, 2)?[0])?;
            if t != ST_VAR {
                continue;
            }
            let v = scope_pg::variable(bare, 0)?;
            if v[2] == 0 {
                if v[0] as i32 == ad_rti {
                    a_att = v[1] as i16;
                } else if v[0] as i32 == sub_rti {
                    s_att = v[1] as i16;
                }
            }
        }
        if a_att > 0 && s_att > 0 {
            return Ok(Some((a_att, s_att)));
        }
    }
    Ok(None)
}

fn check_outer_ad_pair(
    root: *mut sift_abi::HostPlannerInfo,
    ad_rti: i32,
    sub_rti: i32,
) -> Result<Option<MemberOuterAd>, SiftError> {
    let ad_rel = rel_at(root.cast(), ad_rti)?;
    let sub_rel = rel_at(root.cast(), sub_rti)?;
    if ad_rel.is_null() || sub_rel.is_null() {
        return Ok(None);
    }
    let sub_rte = rte_fetch(root.cast(), sub_rti as u32)?;
    let sub_ok = (scope_pg::range_entry(sub_rte)?.0 & 0xF) == RTE_KIND_SUBQUERY
        && list_len(scope_pg::relation_base(sub_rel)?.1)? == 0;
    if !sub_ok {
        return Ok(None);
    }
    let Some(rows) = extract_const_rows(root, ad_rel)? else {
        return Ok(None);
    };
    let jinfo = scope_pg::planner_join_info(root.cast())?.1;
    let left_join = match list_len(jinfo)? {
        0 => false,
        1 => {
            let sj = nodes::specialjoininfo_jointype_fields(list_nth(jinfo, 0)?)?;
            let is_sub_left = sj.0 == JOIN_LEFT
                && bms_count(sj.1)? == 1
                && bms_count(sj.2)? == 1
                && bms_is_member(sub_rti, sj.1)?
                && bms_is_member(sub_rti, sj.2)?;
            if !is_sub_left {
                return Ok(None);
            }
            true
        }
        _ => return Ok(None),
    };
    let mut join_pair: Option<(i16, i16)> = None;
    for ri in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::relation_shape(sub_rel)?.2) {
        let Some(pair) = match_var_eq_pair(nodes::restrict_info_fields(ri)?.0, ad_rti, sub_rti)? else {
            return Ok(None);
        };
        if join_pair.replace(pair).is_some() {
            return Ok(None);
        }
    }
    let Some((ad_join_att, sub_join_att)) = (match join_pair {
        Some(p) => Some(p),
        None if !left_join => find_outer_ad_ec_pair(root, ad_rti, sub_rti)?,
        None => None,
    }) else {
        return Ok(None);
    };
    if rows.iter().any(|r| ((ad_join_att - 1) as usize) >= r.len()) {
        return Ok(None);
    }
    Ok(Some(MemberOuterAd { ad_rti, ad_join_att, sub_join_att, rows, left_join }))
}

pub(super) fn detect_outer_ad_and_sub(
    root: *mut sift_abi::HostPlannerInfo,
    rels: u64,
) -> Result<Option<(i32, Option<MemberOuterAd>)>, SiftError> {
    let rvec = bms_vec(rels);
    if rvec.len() == 1 {
        let sub_rti = rvec[0];
        let sub_rel = rel_at(root.cast(), sub_rti)?;
        let ok = !sub_rel.is_null()
            && list_len(scope_pg::relation_base(sub_rel)?.1)? == 0
            && (scope_pg::range_entry(rte_fetch(root.cast(), sub_rti as u32)?)?.0 & 0xF) == RTE_KIND_SUBQUERY;
        return Ok(ok.then_some((sub_rti, None)));
    }
    if rvec.len() != 2 {
        return Ok(None);
    }
    for &(ad_rti, sub_rti) in &[(rvec[0], rvec[1]), (rvec[1], rvec[0])] {
        if let Some(ad) = check_outer_ad_pair(root, ad_rti, sub_rti)? {
            return Ok(Some((sub_rti, Some(ad))));
        }
    }
    Ok(None)
}
