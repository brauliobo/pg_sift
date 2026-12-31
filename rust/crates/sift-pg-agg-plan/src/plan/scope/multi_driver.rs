use crate::guard::opt_slice;
use crate::plan::abi::scope::{CScopeDimRel, CScopeLookupRel, ScopePlan, plain_agg_col};
use crate::plan::scope::dim_compose::dimension_groups::scope_facts_joininfo_ok;
use crate::plan::scope::dim_compose::{add_dim_rel, dim_compose_setup, dim_match_arr_filter, pack_special_joins};
use crate::plan::scope::dim_map::sift_agg_scope_compile_dim_filter;
use crate::plan::scope::keys_cube::keys::{case_count, distinct_count};
use crate::plan::scope::lookup_graph::sift_agg_scope_lookup_out_col;
use crate::plan::scope::lookup_map::map_each::{map_agg_inspect, map_each_setup, map_fact_ji_check};
use crate::plan::scope::lookup_map::{
    lookup_find_and_reg_group, lookup_setup, lookup_try_pair_rels, period_rel_ok_lookup,
};
use crate::plan::scope::map_summary::map_bin_filter;
use crate::plan::scope::matching::pairs::joined_pairs;
use crate::plan::scope::periods::cover::outer_join;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg_leaf::{
    TryAuxCtx, bms_add, bms_free, bms_is_member, guc_snapshot, init_aux_scope_plan, pg_alloc_typed, raw, rel_at,
    scope_pg_call,
};
use crate::plan::scope::plan_driver::compile_summary;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::fact_ok;
use core::ffi::c_int;
use core::{ptr, slice};
use sift_abi::agg::{SAGG_COUNT, SAGG_COUNT_STAR};
use sift_abi::{HostPlannerInfo, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_base::pg::borrow::PgRef;
use sift_scope_plan::dim::make_arr_fclause;
use sift_scope_plan::map_each::map_val_type_ok;
const FCLAUSE_DIST_NOTNULL: i32 = 0x0800;
use crate::plan::consts::OID_INT8;
#[inline]
fn map_fact_lateral_ok(fact: *const sift_abi::PgNode, map_rel: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let fact_rti = scope_pg::relation_base(fact.cast_mut())?.0 as i32;
    let lat = scope_pg::relation_base(map_rel.cast_mut())?.2;
    bms_is_member(fact_rti, lat)
}
fn attach_dim_rels_and_check_ji(
    tc: &TryAuxCtx<'_>,
    plan: &mut ScopePlan<'_>,
    rtis: &[i32],
    pair: (i32, i32),
    require_nonzero: bool,
) -> Result<bool, SiftError> {
    let (root, fact, period_rel) = (
        tc.query.root().as_ptr().cast::<sift_abi::HostPlannerInfo>(),
        plan.fact.as_ptr().cast::<PgNode>(),
        raw::<_, PgNode>(plan.period_rel),
    );
    let n = rtis.len().saturating_sub(2);
    plan.dim_rels = pg_alloc_typed::<CScopeDimRel>(n, true)?;
    let (mut dim_relids, mut dims_ok) = (ptr::null_mut(), true);
    if !period_rel.is_null() {
        let f_id = scope_pg::relation_base(fact)?.0 as u32;
        let (pool, sjs) = pack_special_joins(scope_pg::planner_join_info(root.cast())?.1)?;
        if !period_rel_ok_lookup(root.cast(), period_rel, f_id, &pool, &sjs)? {
            return Ok(false);
        }
    }
    for &rti in rtis.iter().filter(|&&rti| rti != pair.0 && rti != pair.1) {
        let dr = rel_at(root.cast(), rti)?;
        if !add_dim_rel(plan, dr, tc.out, tc.extra, &mut dim_relids)? {
            dims_ok = false;
            break;
        }
    }
    let ji_relids = if dims_ok && !period_rel.is_null() {
        let p_id = scope_pg::relation_base(period_rel)?.0 as i32;
        bms_add(dim_relids as usize as u64, p_id)?
    } else {
        dim_relids as usize as u64
    };
    let ndims = plan.ndim_rels;
    let ok = dims_ok && (!require_nonzero || ndims > 0) && scope_facts_joininfo_ok(root.cast(), fact, ji_relids)?;
    bms_free(ji_relids)?;
    Ok(ok)
}
fn add_summary_path(tc: &TryAuxCtx<'_>, plan: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    if !compile_summary(plan, tc.extra, tc.out)? {
        return Ok(false);
    }
    add_path_parts(slice::from_mut(plan), tc.input_rel.as_ptr().cast(), tc.out, tc.extra)?;
    Ok(true)
}
/// Tries each table that can be summarized with each other relation as its pairs, until one adds a path.
fn try_each_pair(
    root: *mut HostPlannerInfo,
    rtis: &[i32],
    mut is_fact: impl FnMut(*mut PgNode) -> Result<bool, SiftError>,
    mut try_pair: impl FnMut(i32, i32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    for &fact in rtis {
        let rel = rel_at(root.cast(), fact)?;
        if rel.is_null() || !fact_ok(root, rel.cast())? || !is_fact(rel)? {
            continue;
        }
        for &pairs in rtis.iter().filter(|&&rti| rti != fact) {
            if try_pair(fact, pairs)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub fn try_dim_compose(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    let (mut period_rel, mut rtis, mut nr) = (ptr::null_mut(), ptr::null_mut(), 0);
    if !dim_compose_setup(
        tc.query.root().as_ptr().cast(),
        tc.input_rel.as_ptr().cast(),
        &mut period_rel,
        &mut rtis,
        &mut nr,
    )? {
        return Ok(false);
    }
    // SAFETY: the setup gives relations of the query and `nr` positions.
    let (rtis, period_rel) = unsafe { (opt_slice(rtis, nr.max(0) as usize), PgRef::from_raw(period_rel.cast())) };
    try_each_pair(
        tc.query.root().as_ptr().cast(),
        rtis,
        |_| Ok(true),
        |fact, pairs| {
            let (Some(fact_rel), Some(pairs_rel)) =
                (tc.query.root().rel(fact as u32), tc.query.root().rel(pairs as u32))
            else {
                return Ok(false);
            };
            if !rel_joininfo_empty(pairs_rel.as_ptr().cast())? {
                return Ok(false);
            }
            let mut plan = Box::new(ScopePlan::new(tc.scope, tc.query.root(), fact_rel));
            plan.pairs = Some(pairs_rel);
            plan.period_rel = period_rel;
            Ok(joined_pairs(&mut plan)?
                && !plan.outer
                && attach_dim_rels_and_check_ji(tc, &mut plan, rtis, (fact, pairs), true)?
                && add_summary_path(tc, &mut plan)?)
        },
    )
}
fn mapped_plan<'p>(
    tc: &TryAuxCtx<'p>,
    (fact, pairs): (i32, i32),
    outer: bool,
    map_rel: *mut PgNode,
    period_rel: *mut PgNode,
) -> Result<Option<Box<ScopePlan<'p>>>, SiftError> {
    let Some(mut plan) = init_aux_scope_plan(tc, fact, pairs, outer) else {
        return Ok(None);
    };
    // SAFETY: both are relations of the query of `tc`.
    (plan.period_rel, plan.map_rel) = unsafe { (PgRef::from_raw(period_rel.cast()), PgRef::from_raw(map_rel.cast())) };
    Ok((joined_pairs(&mut plan)? && !plan.outer).then_some(plan))
}
pub fn try_map_each(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    let (mut map_rel, mut period_rel, mut rtis) = (ptr::null_mut(), ptr::null_mut(), Vec::new());
    if !map_each_setup(tc.query.root().as_ptr().cast(), tc.semi, &mut map_rel, &mut period_rel, &mut rtis)? {
        return Ok(false);
    }
    try_each_pair(
        tc.query.root().as_ptr().cast(),
        &rtis,
        |fact| map_fact_lateral_ok(fact, map_rel),
        |fact, pairs| {
            let pairs_rel = rel_at(tc.query.root().as_ptr().cast(), pairs)?;
            if pairs_rel.is_null() || !rel_joininfo_empty(pairs_rel)? {
                return Ok(false);
            }
            let outer = rtis.len() == 2 && outer_join(tc.query.root().as_ptr().cast())?;
            let Some(mut plan) = mapped_plan(tc, (fact, pairs), outer, map_rel, period_rel)? else {
                return Ok(false);
            };
            let joined = if rtis.len() > 2 {
                attach_dim_rels_and_check_ji(tc, &mut plan, &rtis, (fact, pairs), false)?
            } else {
                map_fact_ji_check(
                    tc.query.root().as_ptr().cast(),
                    plan.fact.as_ptr().cast(),
                    raw(plan.pairs),
                    period_rel,
                )?
            };
            Ok(joined && add_summary_path(tc, &mut plan)?)
        },
    )
}
pub fn try_deferred_lookup(tc: &TryAuxCtx<'_>) -> Result<bool, SiftError> {
    let (mut map_rel, mut period_rel, mut rtis, mut joins) = (ptr::null_mut(), ptr::null_mut(), Vec::new(), None);
    if !lookup_setup(tc.query.root().as_ptr().cast(), tc.semi, &mut map_rel, &mut period_rel, &mut rtis, &mut joins)? {
        return Ok(false);
    }
    let Some(joins) = joins else {
        return Ok(false);
    };
    let is_fact = |fact: *mut PgNode| Ok(map_rel.is_null() || map_fact_lateral_ok(fact, map_rel)?);
    try_each_pair(tc.query.root().as_ptr().cast(), &rtis, is_fact, |fact, pairs| {
        let Some(mut plan) = mapped_plan(tc, (fact, pairs), false, map_rel, period_rel)? else {
            return Ok(false);
        };
        plan.lookup_rels = pg_alloc_typed::<CScopeLookupRel>(rtis.len().saturating_sub(2), true)?;
        Ok(lookup_try_pair_rels(&mut plan, tc.semi, &rtis, &joins)? && add_summary_path(tc, &mut plan)?)
    })
}
pub unsafe fn sift_agg_scope_compile_arr_filter(
    plan: &mut ScopePlan<'_>,
    filter: *const sift_abi::PgNode,
    fclause_out: *mut c_int,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let Some(fc_slot) = fclause_out.as_mut() else {
                return Ok(false);
            };
            let (mut d, mut bit, mut neg) = (-1, -1, false);
            if dim_match_arr_filter(plan, filter, &mut d, &mut bit, &mut neg)? {
                if (0..32).contains(&d) {
                    plan.spec.dim_mask |= 1u32 << (d as u32);
                }
                *fc_slot = make_arr_fclause(d, neg, bit);
                return Ok(true);
            }
            Ok(false)
        })
    }
}
pub unsafe fn sift_agg_scope_map_each_agg(
    plan: &mut ScopePlan<'_>,
    written: *mut sift_abi::PgNode,
    a: *mut sift_abi::PgNode,
    g: *mut CSiftAggCall,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let Some(call) = g.as_mut() else {
                return Ok(false);
            };
            if !plan.spec.map_each || plan.spec.naggs >= 32 {
                return Ok(false);
            }
            let rep = i32::from(plan.spec.map_slots[0]);
            let (
                mut is_star,
                mut restype,
                mut filter,
                mut kind,
                mut arg_expr,
                mut arg_is_mvar,
                mut arg_typid,
                mut plain_ok,
            ) = (false, 0u32, ptr::null(), 0u32, ptr::null(), false, 0u32, false);
            map_agg_inspect(
                plan,
                written,
                a,
                &mut is_star,
                &mut restype,
                &mut filter,
                &mut kind,
                &mut arg_expr,
                &mut arg_is_mvar,
                &mut arg_typid,
                &mut plain_ok,
            )?;
            if is_star {
                if !filter.is_null() {
                    let dim_ok = sift_agg_scope_compile_arr_filter(plan, filter, &mut call.fclause)
                        || sift_agg_scope_compile_dim_filter(plan, filter, &mut call.fclause);
                    if dim_ok {
                        call.kind = SAGG_COUNT_STAR;
                    } else {
                        let Some(bmask) = map_bin_filter(plan, filter.cast())? else {
                            return Ok(false);
                        };
                        call.kind = SAGG_COUNT;
                        call.fclause = (bmask & 31) + 1;
                    }
                } else {
                    call.kind = SAGG_COUNT;
                }
                call.arg = plain_agg_col(rep, OID_INT8, 0);
                call.restype = restype;
                plan.spec.map_agg_mask |= 1u32 << (plan.spec.naggs as u32);
                if written != a {
                    plan.has_map_distinct_id = true;
                }
                return Ok(true);
            }
            if distinct_count(plan, a, g)? {
                if call.fclause != 0 {
                    return Ok(false);
                }
                call.arg.attno = rep;
                call.fclause = FCLAUSE_DIST_NOTNULL;
                plan.spec.map_agg_mask |= 1u32 << (plan.spec.naggs as u32);
                plan.has_map_distinct_ent = true;
                return Ok(true);
            }
            if !plain_ok {
                return Ok(false);
            }
            let case_pred = case_count(a, kind)?;
            if !case_pred.is_null() {
                let Some(bmask) = map_bin_filter(plan, case_pred.cast())? else {
                    return Ok(false);
                };
                call.kind = kind;
                call.arg = plain_agg_col(rep, OID_INT8, 0);
                call.restype = restype;
                call.fclause = (bmask & 31) + 1;
                plan.spec.map_agg_mask |= 1u32 << (plan.spec.naggs as u32);
                return Ok(true);
            }
            let _ = arg_expr;
            let typid = if kind == SAGG_COUNT && arg_is_mvar {
                OID_INT8
            } else if arg_typid != 0 {
                arg_typid
            } else {
                return Ok(false);
            };
            if !filter.is_null() {
                let dim_ok = sift_agg_scope_compile_arr_filter(plan, filter, &mut call.fclause)
                    || sift_agg_scope_compile_dim_filter(plan, filter, &mut call.fclause);
                if !dim_ok {
                    if kind == SAGG_COUNT
                        && let Some(bmask) = map_bin_filter(plan, filter.cast())?
                    {
                        call.fclause = (bmask & 31) + 1;
                    } else {
                        return Ok(false);
                    }
                }
            }
            let rep_u = rep as usize;
            let is_f8 = ((plan.layout.float_meas.w[rep_u >> 6] >> (rep_u & 63)) & 1) != 0;
            let exact = scan_exact_float()?;
            if !map_val_type_ok(is_f8, typid, kind, exact) {
                return Ok(false);
            }
            call.kind = kind;
            call.arg = plain_agg_col(rep, typid, i32::from(plan.layout.meas_scale[rep_u]));
            call.restype = restype;
            plan.spec.map_agg_mask |= 1u32 << (plan.spec.naggs as u32);
            Ok(true)
        })
    }
}
pub unsafe fn sift_agg_scope_compile_lookup_group(
    plan: &mut ScopePlan<'_>,
    g: *mut sift_abi::PgNode,
    slot_out: *mut c_int,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let Some(slot_ref) = slot_out.as_mut() else {
                return Ok(false);
            };
            if plan.nlookup_rels == 0 || g.is_null() {
                return Ok(false);
            }
            let existing = sift_agg_scope_lookup_out_col(plan, g);
            if existing >= 0 {
                *slot_ref = existing;
                return Ok(true);
            }
            lookup_find_and_reg_group(plan, g, slot_ref)
        })
    }
}
fn rel_joininfo_empty(rel: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(scope_pg::relation_shape(rel.cast_mut())?.2 == 0)
}
fn scan_exact_float() -> Result<bool, SiftError> {
    Ok((guc_snapshot()?.0 & 16) != 0)
}
