use super::two_level::{ST_VAR, addr_ptr, init_base_scope_plan, open_scope_candidate, ptr_addr, strip_oj_relids};
use super::two_level_arm::{ArmBody, DirectArmResult, compile_arm_body};
use super::two_level_lookup::{find_lmap_subquery, outer_join_ok_for_lookup_ex};
use super::two_level_mat_cte::{extract_mat_cte_sublinks_ex, match_single_leg_subquery};
use super::two_level_union::MappedArm;
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::host::client::fd_get;
use crate::plan::host::fields::FD_SPECIALJOININFO_OJRELID;
use crate::plan::host::pg as host_pg;
use crate::plan::scope::lookup_map::document::document_rel;
use crate::plan::scope::match_driver::{bind_leg, open_legs, single_pairs};
use crate::plan::scope::periods::cover::folded_rel;
use crate::plan::scope::periods::{ConstRows, find_period_rel};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_copy, bms_count, bms_del, bms_is_member, bms_is_subset, bms_members, copy_obj, expr_type_mod_coll,
    rel_at, strip_relabel,
};
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{fact_attno, fact_ok};
use core::ptr;
use sift_abi::{HostPlannerInfo, PgNode};
use sift_host::SiftError;
use sift_host::pg_consts::RTE_SUBQUERY;
use sift_pg_base::abi::consts::JOIN_LEFT;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{mem, pg_try_call, planner};
use sift_pg_sys::pg::{IndexOptInfo, PlannerInfo};

pub(super) struct MemberArmMeta {
    pub(super) subroot: *mut HostPlannerInfo,
    pub(super) p_rti: i32,
    pub(super) cand_d_att: i16,
    pub(super) member_id_type: u32,
    pub(super) member_rel: *mut PgNode,
    pub(super) dim_exprs: Vec<u64>,
}

fn bms_vec(bms: u64) -> Vec<i32> {
    unsafe { sift_pg_base::pg::ast::bms_iter(bms as *const _).collect() }
}

fn member_joined_to_fact(
    subroot: PlanRootOpt<'_>,
    f_rti: i32,
    fk: i16,
    p_rti: i32,
    cand_d_att: i16,
    member_relids: u64,
) -> Result<bool, SiftError> {
    let ecs = scope_pg::planner_join_info(subroot.as_ptr().cast())?.0;
    let mem_vec = bms_vec(member_relids);
    let mut found = false;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        if (e0[0] & (2 | 4)) != 0 {
            continue;
        }
        let ec_rels = strip_oj_relids(subroot.as_ptr(), e0[2])?;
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
    subroot: PlanRootOpt<'_>,
    member_relids: u64,
    p_rti: i32,
    f_rti: i32,
) -> Result<bool, SiftError> {
    let mem_vec = bms_vec(member_relids);
    for &r in &mem_vec {
        if r == p_rti {
            continue;
        }
        let rel = rel_at(subroot.as_ptr().cast(), r)?;
        if rel.is_null() {
            return Ok(false);
        }
        let lat = scope_pg::relation_base(rel)?.2;
        if lat != 0 && !bms_is_subset(lat, member_relids)? {
            return Ok(false);
        }
        for ri in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::relation_shape(rel)?.2) {
            let vnos = strip_oj_relids(
                subroot.as_ptr(),
                nodes::varnos(subroot.as_ptr().cast(), nodes::restrict_info_fields(ri)?.0)?,
            )?;
            if !bms_is_subset(vnos, member_relids)? {
                return Ok(false);
            }
        }
    }
    let fact_rel = rel_at(subroot.as_ptr().cast(), f_rti)?;
    let extra = bms_vec(bms_del(bms_copy(member_relids)?, p_rti)?);
    if !fact_rel.is_null() && !extra.is_empty() {
        for ri in crate::plan::scope::pg_leaf::list_ptrs(scope_pg::relation_shape(fact_rel)?.2) {
            let vnos = nodes::varnos(subroot.as_ptr().cast(), nodes::restrict_info_fields(ri)?.0)?;
            if extra.iter().any(|&er| bms_is_member(er, vnos).unwrap_or(false)) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn resolve_member_join_rel(
    subroot: PlanRootOpt<'_>,
    pairs: NodeOpt<'_>,
    p_rti: i32,
    member_relids: u64,
) -> Result<*mut PgNode, SiftError> {
    let mem_vec = bms_vec(member_relids);
    if mem_vec.len() <= 1 {
        return Ok(pairs.as_ptr());
    }
    let mut outer = pairs.as_ptr();
    let mut jids = host_pg::bms_singleton(i64::from(p_rti))?;
    let sj_list = scope_pg::planner_join_info(subroot.as_ptr().cast())?.1;
    let mut ok = true;
    for &r in &mem_vec {
        if r == p_rti {
            continue;
        }
        let drel = rel_at(subroot.as_ptr().cast(), r)?;
        if drel.is_null() {
            ok = false;
            break;
        }
        jids = host_pg::bms_add_member(jids, i64::from(r))?;
        let mut sj_ptr: *mut PgNode = ptr::null_mut();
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
        let mut next = host_pg::join_rel(subroot.as_ptr().cast(), jids)?;
        if next.is_null() && !sj_ptr.is_null() {
            host_pg::left_join_paths(subroot.as_ptr().cast(), outer, drel, sj_ptr, jids)?;
            next = host_pg::join_rel(subroot.as_ptr().cast(), jids)?;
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
pub(super) fn compile_member_arm<'p>(
    tc: &TryAuxCtx<'p>,
    arm: &MappedArm,
    target_sum_oid: u32,
    target_ord: i32,
    sub_ncols: usize,
) -> Result<Option<DirectArmResult<'p>>, SiftError> {
    unsafe {
        let subroot = arm.root;
        let base_raw = ptr_addr(scope_pg::planner_query(subroot.cast())?.1);
        let base = strip_oj_relids(subroot, base_raw)?;
        let (inner_folded, inner_folded_att) =
            folded_rel(PgRef::from_raw(ptr::from_ref(tc.scope).cast()), PgRef::from_raw(subroot), base)?;
        let inner_rels = bms_del(bms_copy(base)?, inner_folded as i32)?;
        let rel_cnt = bms_count(inner_rels)?;
        if !(3..=8).contains(&rel_cnt) {
            return Ok(None);
        }
        let Some(query) = tc.query.given::<PlannerInfo>(subroot.cast()) else { return Ok(None) };
        let mut lc_found: Option<(*mut PgNode, i32)> = None;
        for r in bms_vec(inner_rels) {
            let Some(rel) = query.rel(r as u32) else { continue };
            let is_lc = document_rel(query, rel, true, true)?.is_some();
            if is_lc && lc_found.replace((rel.as_ptr().cast(), r)).is_some() {
                return Ok(None);
            }
        }
        let Some((lc_rel, lc_rti)) = lc_found else {
            return Ok(None);
        };
        let lc_lat = scope_pg::relation_base(lc_rel)?.2;
        let mut rem = bms_del(bms_copy(inner_rels)?, lc_rti)?;

        let lmap = find_lmap_subquery(PgRef::from_raw(subroot), lc_rti, rem)?;
        let lmap_rti = lmap.map_or(0, |(_, r, _)| r);
        if lmap_rti > 0 {
            rem = bms_del(rem, lmap_rti)?;
        }

        let mut period_rel: *mut PgNode = ptr::null_mut();
        let mut period_rows = ConstRows::new();
        if bms_count(rem)? >= 3
            && let Some((rel, rows)) = find_period_rel(PgRef::from_raw(subroot), bms_members(rem))?
        {
            period_rel = rel;
            period_rows = rows;
            rem = bms_del(rem, scope_pg::relation_base(period_rel)?.0 as i32)?;
        }

        let mut fact_found: Option<(*mut PgNode, i32)> = None;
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
        if nmem_rels < 1 || !outer_join_ok_for_lookup_ex(PgRef::from_raw(subroot), lmap_rti, member_relids)? {
            return Ok(None);
        }

        let mut cte_found = None;
        for r in bms_vec(member_relids) {
            if let Some((d_att, mty, subs)) = extract_mat_cte_sublinks_ex(query, r, true)? {
                if cte_found.is_some() {
                    return Ok(None);
                }
                cte_found = Some((r, d_att, mty, subs));
            }
        }
        let Some((p_rti, cand_d_att, member_id_type, sublinks)) = cte_found else {
            return Ok(None);
        };
        if !extra_member_rels_isolated(PgRef::from_raw(subroot), member_relids, p_rti, f_rti)? {
            return Ok(None);
        }
        let pairs = rel_at(subroot.cast(), p_rti)?;
        if pairs.is_null() {
            return Ok(None);
        }
        let member_rel =
            resolve_member_join_rel(PgRef::from_raw(subroot), PgRef::from_raw(pairs), p_rti, member_relids)?;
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
            lmap.is_some(),
            inner_folded,
            inner_folded_att,
        )?;
        for index in p.fact.indexlist().of::<IndexOptInfo>() {
            let Some((mut cand, nscopes)) = open_scope_candidate(&p, index)? else {
                continue;
            };
            for ord in 0..nscopes {
                if target_ord >= 0 && ord != target_ord {
                    continue;
                }
                reset_plan_spec(&mut cand, ord);
                if (target_sum_oid != 0 && cand.spec.summary_oid != target_sum_oid)
                    || !cand.has_exec()
                    || cand.summary.is_null()
                {
                    continue;
                }
                let (legs, nlegs) = open_legs(&cand, ord)?;
                if nlegs != 1 || !single_pairs(&cand, ord)? {
                    continue;
                }
                let Some(&matched_sub) =
                    sublinks.iter().find(|&&sq| match_single_leg_subquery(sq, legs[0]).unwrap_or(false))
                else {
                    continue;
                };
                if !bind_leg(&mut cand, &legs[0], ord)? {
                    continue;
                }
                cand.pairs_query = Some(matched_sub);
                cand.pairs_member_att = cand_d_att;
                cand.once = true;
                let fk = fact_attno(&cand, cand.layout.member_col)?;
                if !member_joined_to_fact(PgRef::from_raw(subroot), f_rti, fk, p_rti, cand_d_att, member_relids)? {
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
                        lmap,
                        period_rel_rti,
                        period_rows: period_rows.clone(),
                        sub_ncols,
                        member_ctx: Some((meta, member_relids, nmem_rels)),
                    },
                )? {
                    return Ok(Some(res));
                }
            }
            cand.close()?;
        }
        Ok(None)
    }
}

pub(super) fn build_member_subquery_path(meta: &MemberArmMeta, scan_rti: i32) -> Result<*mut PgNode, SiftError> {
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
    // create_plan labels this projection, not the aggregate output of the full arm.
    // SAFETY: the arm and projection live in planner memory, as does the private copy.
    let (child, proj_cost) = unsafe {
        let path = planner::live::<sift_pg_sys::pg::Path, _>(proj)?;
        let mut child = *meta.subroot.cast::<PlannerInfo>();
        child.processed_tlist = pg_try_call(|| sift_pg_sys::pg::make_tlist_from_pathtarget(inner_pt.cast()))?;
        (mem::alloc_slice_current(&[child])?, path.total_cost().to_bits())
    };
    let subq_path = crate::ile::make_subquery_scan_path(
        scan_rti as u64,
        u64::from(RTE_SUBQUERY),
        ptr_addr(outer_pt),
        child.cast(),
        ptr_addr(proj),
        proj_cost,
    )?;
    Ok(addr_ptr(subq_path))
}
