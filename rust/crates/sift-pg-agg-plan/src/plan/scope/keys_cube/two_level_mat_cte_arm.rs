use super::two_level::{
    ST_VAR, addr_ptr, init_base_scope_plan, open_scope_candidate, ptr_addr, resolve_inner_folded, strip_oj_relids,
};
use super::two_level_arm::{ArmBody, DirectArmResult, compile_arm_body};
use super::two_level_lookup::{find_lmap_subquery, outer_join_ok_for_lookup_ex};
use super::two_level_mat_cte::{extract_mat_cte_sublinks_ex, match_single_leg_subquery};
use super::two_level_periods::{extract_const_rows, find_period_rel};
use super::two_level_union::MappedArm;
use crate::plan::abi::scope::{CSiftScopeLeg, CSiftScopeOpsPrefix};
use crate::plan::host::client::fd_get;
use crate::plan::host::fields::FD_SPECIALJOININFO_OJRELID;
use crate::plan::host::pg as host_pg;
use crate::plan::scope::lookup_map::map_each::fn_rel_path;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_copy, bms_count, bms_del, bms_is_member, bms_is_subset, copy_obj, expr_type_mod_coll, rel_at,
    strip_relabel,
};
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{fact_attno, fact_ok};
use core::ptr;
use sift_host::SiftError;
use sift_host::pg_consts::RTE_SUBQUERY;
use sift_pg_base::abi::consts::JOIN_LEFT;

pub(super) struct MemberArmMeta {
    pub(super) subroot: *mut sift_abi::HostPlannerInfo,
    pub(super) p_rti: i32,
    pub(super) cand_d_att: i16,
    pub(super) member_id_type: u32,
    pub(super) member_rel: *mut sift_abi::PgNode,
    pub(super) dim_exprs: Vec<u64>,
}

fn bms_vec(bms: u64) -> Vec<i32> {
    unsafe { sift_pg_base::pg::ast::bms_iter(bms as *const _).collect() }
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

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_member_arm(
    tc: &TryAuxCtx,
    arm: &MappedArm,
    target_sum_oid: u32,
    target_ord: i32,
    sub_ncols: usize,
) -> Result<Option<DirectArmResult>, SiftError> {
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
            if is_lc && lc_found.replace((rel, r)).is_some() {
                return Ok(None);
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
        if nmem_rels < 1 || !outer_join_ok_for_lookup_ex(subroot, lmap_rti, member_relids)? {
            return Ok(None);
        }

        let mut cte_found: Option<(i32, i16, u32, Vec<*mut sift_abi::PgNode>)> = None;
        for r in bms_vec(member_relids) {
            if let Some((d_att, mty, subs)) = extract_mat_cte_sublinks_ex(subroot, r, true)? {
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
                let fk = fact_attno(&cand, cand.layout.member_col)?;
                if !member_joined_to_fact(subroot, f_rti, fk, p_rti, cand_d_att, member_relids)? {
                    continue;
                }
                let meta =
                    MemberArmMeta { subroot, p_rti, cand_d_att, member_id_type, member_rel, dim_exprs: Vec::new() };
                if let Some(res) = compile_arm_body(
                    &mut cand,
                    ArmBody {
                        subroot,
                        arm,
                        f_rti,
                        lc_rel,
                        lmap,
                        period_rel,
                        period_rel_rti,
                        period_rows: period_rows.clone(),
                        union_rows: union_rows.as_deref(),
                        sub_ncols,
                        member_ctx: Some((meta, member_relids, nmem_rels)),
                    },
                )? {
                    return Ok(Some(res));
                }
            }
            let _ = crate::plan::host::scope::summary::scope_close((&raw mut cand).cast());
        }
        Ok(None)
    }
}

pub(super) fn build_member_subquery_path(
    meta: &MemberArmMeta,
    scan_rti: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let inner_pt = cat::empty_target()?;
    let mem_var =
        cat::make_var(meta.p_rti as u64, u64::from(meta.member_id_type), u64::MAX, 0, meta.cand_d_att as u64)?;
    let _ = cat::add_column(inner_pt, mem_var)?;
    let mut dim_types: Vec<(u32, i32, u32)> = Vec::with_capacity(meta.dim_exprs.len());
    for &de in &meta.dim_exprs {
        let pe = copy_obj(de)?;
        dim_types.push(expr_type_mod_coll(pe)?);
        let _ = cat::add_column(inner_pt, addr_ptr(pe))?;
    }
    let _ = cat::cost_target(meta.subroot.cast(), inner_pt)?;
    let ch = scope_pg::relation_shape(meta.member_rel)?.3;
    let proj = cat::project_path(meta.subroot.cast(), meta.member_rel, ch, inner_pt)?;

    let outer_pt = cat::empty_target()?;
    let ov0 = cat::make_var(scan_rti as u64, u64::from(meta.member_id_type), u64::MAX, 0, 1)?;
    let _ = cat::add_column(outer_pt, ov0)?;
    for (j, &(ty, tm, coll)) in dim_types.iter().enumerate() {
        let ov = cat::make_var(scan_rti as u64, u64::from(ty), tm as i64 as u64, u64::from(coll), (j + 2) as u64)?;
        let _ = cat::add_column(outer_pt, ov)?;
    }
    let proj_cost = nodes::path_startup_cost_fields(ptr_addr(proj))?.1;
    let subq_path = crate::ile::make_subquery_scan_path(
        scan_rti as u64,
        u64::from(RTE_SUBQUERY),
        ptr_addr(outer_pt),
        meta.subroot.cast(),
        ptr_addr(proj),
        proj_cost,
    )?;
    Ok(addr_ptr(subq_path))
}
