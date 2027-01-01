use super::list_cube::{bind_lists, text_column};
use super::two_level::{
    AP_RTE_RELATION, InnerCol, NotNullColumns, ST_AGGREF, ST_VAR, add_list_clauses, addr_ptr, classify_inner_aggregate,
    init_base_scope_plan, match_fact_id_or_member_var, open_scope_candidate, ptr_addr, strip_oj_relids,
};
use super::two_level_lookup::{
    LookupRels, find_lmap_subquery, mapped_text_column, not_null_texts, outer_join_ok_for_lookup,
    pairs_joined_for_lmap_rti, verify_lookup_entity_join,
};
use super::two_level_union::{MappedArm, non_resjunk_tlist};
use crate::pg::PlanRootOpt;
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::pb::sys_ref;
use crate::plan::scope::compile::compile_fact_quals;
use crate::plan::scope::keys_cube::given_keys::key_filter;
use crate::plan::scope::lookup_map::document::document_rel;
use crate::plan::scope::match_driver::scope_matches;
use crate::plan::scope::matching::pairs::{join_pairs, readable_pairs};
use crate::plan::scope::periods::cover::{folded_rel, semi_ok};
use crate::plan::scope::periods::{ConstRows, Periods, constant, find_period_rel};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_copy, bms_count, bms_del, bms_is_member, bms_is_subset, bms_members, expr_eq, list_len, list_nth,
    raw, strip_relabel,
};
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{fact_attno, fact_ok, index_col, plan_pairs_groups_ok};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::abi::consts::JOIN_SEMI;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg::IndexOptInfo;

const SLC_COMPLETE_MEMBER_LC_BIT: u8 = 16;

pub(super) struct DirectArmResult<'p> {
    pub(super) cand: Box<ScopePlan<'p>>,
    pub(super) gi: u8,
    pub(super) inner_mask: u8,
    pub(super) val_nn_mask: u8,
    pub(super) arm_str_nn_mask: u8,
    pub(super) cols: Vec<InnerCol>,
    pub(super) period_col_atts: Vec<i16>,
    pub(super) period_rows: Vec<Vec<u64>>,
    pub(super) period_rel_rti: u64,
    pub(super) fact_dim: Option<super::two_level_dim::FactDimMatch>,
    pub(super) member_meta: Option<super::two_level_mat_cte_arm::MemberArmMeta<'p>>,
}

fn arm_has_unsupported_features(cand: &ScopePlan<'_>) -> bool {
    cand.spec.has_dim_usage
        || cand.spec.ndim_filters > 0
        || cand.spec.ngroup_dims > 0
        || cand.spec.ndim_joins > 0
        || cand.spec.by_member
        || cand.spec.by_key
        || cand.spec.nlookups > 0
        || cand.spec.nbin_bands > 0
        || cand.spec.nkey_rel_groups > 0
        || (cand.spec.month_shifted && !cand.spec.by_month)
        || cand.spec.map_each
}

fn find_unmapped_entity_rel(
    subroot: PlanRootOpt<'_>,
    rem: u64,
    lc_lat: u64,
) -> Result<Option<(*mut PgNode, i32)>, SiftError> {
    let jinfo = scope_pg::planner_join_info(crate::plan::pb::sys_ref(subroot)).1;
    for er in unsafe { sift_pg_base::pg::ast::bms_iter(rem as *const _) } {
        if bms_is_member(er, lc_lat)? {
            continue;
        }
        let rel = opt_abi(sys_ref(subroot).and_then(|root| root.rel(er as u32))).as_ptr();
        if rel.is_null() || list_len(scope_pg::relation_base(planner_node(&rel)).1)? != 0 {
            continue;
        }
        let rte = opt_abi(sys_ref(subroot).and_then(|root| root.rte(er as u32))).as_ptr();
        let r0 = scope_pg::range_entry(planner_node(&rte));
        if (r0.0 & 0xF) != AP_RTE_RELATION || (r0.0 & (16 | 32 | 256)) != 0 {
            continue;
        }
        let mut is_semi_rhs = false;
        for item in crate::plan::scope::pg_leaf::list_ptrs(jinfo) {
            let sj = nodes::specialjoininfo_jointype_fields(item)?;
            if sj.0 == JOIN_SEMI && bms_is_member(er, sj.1)? {
                is_semi_rhs = true;
                break;
            }
        }
        if !is_semi_rhs {
            return Ok(Some((rel, er)));
        }
    }
    Ok(None)
}

pub(super) unsafe fn compile_direct_arm<'p>(
    tc: &TryAuxCtx<'p>,
    arm: &MappedArm<'p>,
    target_sum_oid: u32,
    target_ord: i32,
    sub_ncols: usize,
) -> Result<Option<DirectArmResult<'p>>, SiftError> {
    unsafe {
        let subroot = arm.root.as_ptr().cast::<sift_abi::HostPlannerInfo>();
        let inner_base = strip_oj_relids(
            arm.root,
            ptr_addr(scope_pg::planner_query(planner_node(&subroot.cast())).1.as_ptr().cast::<sift_abi::PgNode>()),
        )?;
        let (inner_folded, inner_folded_att) =
            folded_rel(PgRef::from_raw(ptr::from_ref(tc.scope).cast()), PgRef::from_raw(subroot), inner_base)?;
        let inner_rels = bms_del(bms_copy(inner_base)?, inner_folded as i32)?;
        let nrels = bms_count(inner_rels)?;
        if !(3..=6).contains(&nrels) {
            return Ok(None);
        }
        let query = arm.root;
        let mut lc_rel: *mut PgNode = ptr::null_mut();
        let mut lc_rti = 0i32;
        for r in sift_pg_base::pg::ast::bms_iter(inner_rels as *const _) {
            let Some(rel) = query.rel(r as u32) else { continue };
            if document_rel(query, rel, true, true)?.is_some() {
                if !lc_rel.is_null() {
                    return Ok(None);
                }
                lc_rel = rel.as_ptr().cast();
                lc_rti = r;
            }
        }
        if lc_rel.is_null() {
            return Ok(None);
        }
        let lc_lat = scope_pg::relation_base(planner_node(&lc_rel)).2;
        let mut rem = bms_del(bms_copy(inner_rels)?, lc_rti)?;

        let lmap = find_lmap_subquery(PgRef::from_raw(subroot), lc_rti, rem)?;
        let mut entity_rel: *mut PgNode = ptr::null_mut();
        let mut entity_rti = 0i32;
        if let Some((_, lmap_rti, lmap_lat)) = lmap {
            if !outer_join_ok_for_lookup(PgRef::from_raw(subroot), lmap_rti)? {
                return Ok(None);
            }
            rem = bms_del(rem, lmap_rti)?;
            if bms_count(rem)? >= 4 {
                for er in sift_pg_base::pg::ast::bms_iter(rem as *const _) {
                    if !bms_is_member(er, lmap_lat)? || bms_is_member(er, lc_lat)? {
                        continue;
                    }
                    let rel = opt_abi(arm.root.rel(er as u32)).as_ptr();
                    if rel.is_null() {
                        continue;
                    }
                    let rte = opt_abi(arm.root.rte(er as u32)).as_ptr();
                    let r0 = scope_pg::range_entry(planner_node(&rte));
                    if (r0.0 & 0xF) == AP_RTE_RELATION && (r0.0 & (16 | 32 | 256)) == 0 {
                        entity_rel = rel;
                        entity_rti = er;
                        rem = bms_del(rem, er)?;
                        break;
                    }
                }
            }
        }

        let mut period_rel: *mut PgNode = ptr::null_mut();
        let mut period_rows = ConstRows::new();
        if bms_count(rem)? >= 3
            && let Some((rel, rows)) = find_period_rel(PgRef::from_raw(subroot), bms_members(rem))?
        {
            period_rel = rel;
            period_rows = rows;
            rem = bms_del(rem, scope_pg::relation_base(planner_node(&period_rel)).0 as i32)?;
        }
        if bms_count(rem)? == 3
            && entity_rel.is_null()
            && let Some((erel, erti)) = find_unmapped_entity_rel(PgRef::from_raw(subroot), rem, lc_lat)?
        {
            entity_rel = erel;
            entity_rti = erti;
            rem = bms_del(rem, erti)?;
        }
        if bms_count(rem)? != 2 {
            return Ok(None);
        }
        let mut it = sift_pg_base::pg::ast::bms_iter(rem as *const _);
        let a = it.next().unwrap_or(-1);
        let b = it.next().unwrap_or(-1);
        let period_rel_rti =
            if period_rel.is_null() { 0 } else { scope_pg::relation_base(planner_node(&period_rel)).0 };

        for swap in 0..2 {
            let (f_rti, p_rti) = if swap == 0 { (a, b) } else { (b, a) };
            let Some(fact) = arm.root.rel(f_rti as u32) else { continue };
            let pairs = opt_abi(arm.root.rel(p_rti as u32)).as_ptr();
            if pairs.is_null()
                || !bms_is_member(f_rti, lc_lat)?
                || !fact_ok(arm.root, fact)
                || scope_pg::relation_shape(planner_node(&pairs)).2 != 0
            {
                continue;
            }
            if !entity_rel.is_null()
                && !verify_lookup_entity_join(
                    PgRef::from_raw(subroot),
                    f_rti,
                    LookupRels { entity_rel, lmap_rel: ptr::null_mut(), entity_rti, lmap_rti: 0 },
                )?
            {
                continue;
            }
            let mut p = init_base_scope_plan(
                tc,
                subroot,
                fact.as_ptr().cast(),
                pairs,
                lc_rel.cast(),
                period_rel,
                lmap.is_some(),
                inner_folded,
                inner_folded_att,
            )?;
            let joined_ok = if let Some((_, lmap_rti, _)) = lmap {
                pairs_joined_for_lmap_rti(&mut p, lmap_rti, false)?
            } else {
                join_pairs(&mut p)?;
                true
            };
            let pok = readable_pairs(&mut p)?;
            if p.outer || !pok || !joined_ok {
                continue;
            }
            for index in p.fact.indexlist().of::<IndexOptInfo>() {
                let Some((mut cand, nscopes)) = open_scope_candidate(&p, index)? else {
                    continue;
                };
                for ord in 0..nscopes {
                    if target_ord >= 0 && ord != target_ord {
                        continue;
                    }
                    reset_plan_spec(&mut cand, ord)?;
                    if target_sum_oid != 0 && cand.spec.summary_oid != target_sum_oid {
                        continue;
                    }
                    if !entity_rel.is_null() {
                        cand.lookup_rels.push(crate::plan::abi::scope::LookupRelation::new(
                            sift_pg_base::pg::planner::live(entity_rel)?,
                            false,
                        ));
                    }
                    let mut matches = scope_matches(&mut cand, ord)?;
                    if !matches {
                        reset_plan_spec(&mut cand, ord)?;
                        matches = super::two_level_mat_cte::try_match_twoscope_mat_cte(&mut cand, ord)?;
                    }
                    cand.lookup_rels.clear();
                    if !matches {
                        continue;
                    }
                    if !cand.has_exec()
                        || cand.summary_index.is_none()
                        || !plan_pairs_groups_ok(&mut cand)?
                        || cand.member_cover_path.is_some()
                    {
                        continue;
                    }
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
                            member_ctx: None,
                        },
                    )? {
                        return Ok(Some(res));
                    }
                }
            }
        }
        Ok(None)
    }
}

pub(super) struct ArmBody<'a, 'p> {
    pub(super) subroot: *mut sift_abi::HostPlannerInfo,
    pub(super) arm: &'a MappedArm<'p>,
    pub(super) f_rti: i32,
    pub(super) lmap: Option<(*mut PgNode, i32, u64)>,
    pub(super) period_rel_rti: u64,
    pub(super) period_rows: Vec<Vec<u64>>,
    pub(super) sub_ncols: usize,
    pub(super) member_ctx: Option<(super::two_level_mat_cte_arm::MemberArmMeta<'p>, u64, i32)>,
}

pub(super) fn compile_arm_body<'p>(
    cand: &mut ScopePlan<'p>,
    body: ArmBody<'_, 'p>,
) -> Result<Option<DirectArmResult<'p>>, SiftError> {
    let ArmBody { subroot, arm, f_rti, lmap, period_rel_rti, period_rows, sub_ncols, member_ctx } = body;
    unsafe {
        let mut periods = Periods::with_arms(cand)?;
        let fid = f_rti as u64;
        let is_member = member_ctx.is_some();
        let mut arm_uses_lookup = false;
        let mut matched_gi = -1i32;
        let mut arm_str_nn_mask = 0u8;
        if let Some((lmap_rel, ..)) = lmap
            && let Some(lookup) = PgRef::from_raw(lmap_rel.cast())
            && let Some(mgi) = bind_lists(cand, true, true)?
        {
            let texts = not_null_texts(cand, lookup);
            if texts & 1 != 0 {
                arm_uses_lookup = true;
                matched_gi = mgi;
                if !is_member {
                    arm_str_nn_mask = texts;
                }
            }
        }
        if !arm_uses_lookup {
            let Some(rgi) = bind_lists(cand, false, true)? else {
                return Ok(None);
            };
            matched_gi = rgi;
        }
        if is_member
            && (matched_gi < 0
                || (matched_gi as usize) >= usize::from(cand.layout.nlist_cubes)
                || (cand.layout.list_cubes[matched_gi as usize].complete & SLC_COMPLETE_MEMBER_LC_BIT) == 0)
        {
            return Ok(None);
        }
        let Some(NotNullColumns { numbers: val_nn_mask, texts }) = add_list_clauses(cand)? else { return Ok(None) };
        if !arm_uses_lookup && !is_member {
            arm_str_nn_mask = texts;
        }
        cand.spec.list_cube = true;
        cand.spec.lc_group_idx = matched_gi as u8;

        let planner = subroot.cast();
        let r6 = scope_pg::planner_query(planner_node(&planner));
        let tlist = scope_pg::query_shape(r6.0)[3];
        let ng = list_len(ptr_addr(r6.2.as_ptr().cast::<sift_abi::PgNode>()))?;
        if ng == 0 {
            return Ok(None);
        }
        let fact_relid = arm.root.rte(f_rti as u32).map_or(0, |rte| rte.relid());
        let fnn = scope_pg::relation_paths(Some(cand.fact)).2;
        let mut id_attno = 0i16;
        let mut id_notnull = false;
        let mut inner_mask = 0u8;
        let mut fact_dim: Option<super::two_level_dim::FactDimMatch> = None;
        let mut dim_exprs: Vec<u64> = Vec::new();
        let member_relids = member_ctx.as_ref().map_or(0, |(_, r, _)| *r);
        let mut grp_ok = true;
        for gi in 0..ng {
            let expr = cat::sort_expression(list_nth(ptr_addr(r6.2.as_ptr().cast::<sift_abi::PgNode>()), gi)?, tlist)?;
            if let Some((_, lmap_rti, _)) = lmap.filter(|_| arm_uses_lookup) {
                if let Some(sidx) = mapped_text_column(cand, PgRef::from_raw(expr.cast()), lmap_rti as u32) {
                    inner_mask |= 1u8 << sidx;
                    continue;
                }
            } else if let Some(sidx) = text_column(cand, PgRef::from_raw(expr.cast())) {
                inner_mask |= 1u8 << (sidx as u8);
                continue;
            }
            if constant(ptr_addr(expr))?.is_some() {
                continue;
            }
            let node = PgRef::from_raw(expr.cast());
            if periods.time_group(cand, node)? || (cand.period_rel.is_some() && periods.label(cand, node)?.is_some()) {
                continue;
            }
            if match_fact_id_or_member_var(cand, ptr_addr(expr), fid, fact_relid, fnn, &mut id_attno, &mut id_notnull)?
            {
                continue;
            }
            if is_member {
                let ga = ptr_addr(expr);
                let vnos = strip_oj_relids(arm.root, nodes::varnos(crate::pg::planner_node(&subroot.cast()), ga)?)?;
                if vnos != 0 && bms_is_subset(vnos, member_relids)? && nodes::volatile(expr)? == 0 {
                    if !dim_exprs.iter().any(|&de| expr_eq(addr_ptr(de), expr).unwrap_or(false)) {
                        dim_exprs.push(ga);
                    }
                    continue;
                }
            }
            if let Some(fd) = super::two_level_dim::match_fact_dim_expr(cand, ptr_addr(expr))? {
                if fact_dim.is_none() {
                    fact_dim = Some(fd);
                    continue;
                }
                if super::two_level_dim::fact_dim_compatible(fact_dim.as_ref(), Some(&fd))? {
                    continue;
                }
            }
            grp_ok = false;
            break;
        }
        if !grp_ok || id_attno <= 0 || !matches!(inner_mask, 0b000 | 0b001 | 0b011 | 0b111) {
            return Ok(None);
        }

        let arm_exprs = non_resjunk_tlist(tlist)?;
        let mut cols = vec![InnerCol::Other; sub_ncols];
        let mut period_col_atts = vec![0i16; sub_ncols];
        for (sub_i, &arm_att) in arm.col_map.iter().enumerate() {
            if sub_i >= sub_ncols {
                break;
            }
            if arm_att == 0 {
                if let Some(c) = arm.const_cols.get(sub_i).copied().flatten() {
                    cols[sub_i] = InnerCol::Const(c);
                }
                continue;
            }
            let Some(&e) = arm_exprs.get((arm_att - 1) as usize) else {
                continue;
            };
            if is_member
                && let Some(pos) = dim_exprs.iter().position(|&de| expr_eq(addr_ptr(de), addr_ptr(e)).unwrap_or(false))
            {
                cols[sub_i] = InnerCol::MemberDim(pos);
                continue;
            }
            if let Some((_, lmap_rti, _)) = lmap.filter(|_| arm_uses_lookup) {
                if let Some(sidx) = mapped_text_column(cand, PgRef::from_raw(addr_ptr(e)), lmap_rti as u32) {
                    cols[sub_i] = InnerCol::LcStr(sidx);
                    continue;
                }
            } else if let Some(sidx) = text_column(cand, PgRef::from_raw(addr_ptr(e))) {
                cols[sub_i] = InnerCol::LcStr(sidx as u8);
                continue;
            }
            if let Some(c) = constant(e)? {
                cols[sub_i] = InnerCol::Const(c);
                continue;
            }
            if (cand.month_expr.is_some() && expr_eq(addr_ptr(e), raw(cand.month_expr))?)
                || periods.time_group(cand, PgRef::from_raw(addr_ptr(e)))?
            {
                cols[sub_i] = InnerCol::Month;
                continue;
            }
            if cand.period_rel.is_some()
                && let Some(pcol) = periods.label(cand, PgRef::from_raw(addr_ptr(e)))?
            {
                cols[sub_i] = InnerCol::Period(pcol);
                let (pt, pb) = strip_relabel(e)?;
                if pt == ST_VAR {
                    period_col_atts[sub_i] = scope_pg::variable(pb, 0)?[1] as i16;
                }
                continue;
            }
            let (t, bare) = strip_relabel(e)?;
            if t == ST_VAR {
                let v0 = scope_pg::variable(bare, 0)?;
                let att = v0[1] as i16;
                if v0[0] == fid && v0[2] == 0 {
                    if att == id_attno {
                        cols[sub_i] = InnerCol::FactId;
                        continue;
                    } else if index_col(cand, crate::pg::planner_node(&crate::pg::node_ptr(bare)))?
                        == cand.layout.member_col
                        || att == fact_attno(cand, cand.layout.member_col)?
                    {
                        cols[sub_i] = InnerCol::MemberId;
                        continue;
                    }
                }
            }
            if t != ST_AGGREF
                && let Some(fd) = super::two_level_dim::match_fact_dim_expr(cand, e)?
            {
                if fact_dim.is_none() {
                    fact_dim = Some(fd);
                    cols[sub_i] = InnerCol::FactDim(fd.dim_idx);
                    continue;
                }
                if super::two_level_dim::fact_dim_compatible(fact_dim.as_ref(), Some(&fd))? {
                    cols[sub_i] = InnerCol::FactDim(fd.dim_idx);
                    continue;
                }
            }
            if t == ST_AGGREF
                && let Some(call) = PgRef::from_raw(addr_ptr(bare))
                && let Some(ic) = classify_inner_aggregate(cand, call, id_notnull.then_some(id_attno), val_nn_mask)?
            {
                cols[sub_i] = ic;
            }
        }

        let nmem_rels = member_ctx.as_ref().map_or(0, |(_, _, n)| *n);
        if nmem_rels > 1 {
            cand.route = true;
        }
        let kf_ok = key_filter(cand)?;
        cand.route = false;
        if !kf_ok || !compile_fact_quals(cand, periods)? || !semi_ok(cand)? {
            return Ok(None);
        }
        if arm_has_unsupported_features(cand) {
            return Ok(None);
        }
        let member_meta = member_ctx.map(|(mut m, _, _)| {
            m.dim_exprs = dim_exprs;
            m
        });
        Ok(Some(DirectArmResult {
            cand: cand.boxed_copy(),
            gi: matched_gi as u8,
            inner_mask,
            val_nn_mask,
            arm_str_nn_mask,
            cols,
            period_col_atts,
            period_rows,
            period_rel_rti,
            fact_dim,
            member_meta,
        }))
    }
}
