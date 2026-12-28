use crate::guard::opt_slice;
use crate::plan::abi::scope::{
    CScopeDimRel, CScopeLookupRel, CScopePlan, CSiftScopeSemi, plain_agg_col,
};
use crate::plan::scope::dim_compose::dimension_groups::scope_facts_joininfo_ok;
use crate::plan::scope::dim_compose::{add_dim_rel, dim_compose_setup, dim_match_arr_filter};
use crate::plan::scope::dim_map::sift_agg_scope_compile_dim_filter;
use crate::plan::scope::keys_cube::keys::{case_count, distinct_count};
use crate::plan::scope::lookup_graph::sift_agg_scope_lookup_out_col;
use crate::plan::scope::lookup_map::map_each::{
    MapAggInspectArgs, map_agg_inspect, map_each_setup, map_fact_ji_check,
};
use crate::plan::scope::lookup_map::{
    LookupTryPairRelsArgs, lookup_find_and_reg_group, lookup_setup, lookup_try_pair_rels,
};
use crate::plan::scope::map_summary::sift_agg_scope_map_bin_filter;
use crate::plan::scope::match_driver::{sift_agg_scope_pairs_joined, sift_agg_scope_pairs_ok};
use crate::plan::scope::periods::cover::outer_join;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg_leaf::{
    bms_free, bms_is_member, guc_snapshot, lappend, list_free, pg_alloc_typed, pg_free, rel_at,
    scope_pg_call,
};
use crate::plan::scope::plan_driver::sift_agg_scope_compile_summary_rel;
use crate::plan::scope::plan_path::emit::add_path_parts;
use crate::plan::scope::plan_path::fact_ok;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_COUNT, SAGG_COUNT_STAR};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_scope_plan::dim::make_arr_fclause;
use sift_scope_plan::map_each::map_val_type_ok;
use sift_scope_plan::scope_drivers::{MultiRelTryHost, drive_multi_rel_pair_search};
const FCLAUSE_DIST_NOTNULL: i32 = 0x0800;
use crate::plan::consts::OID_INT8;
#[inline]
fn rel_joininfo_empty(rel: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(scope_pg::relation_shape(rel.cast_mut())?.2 == 0)
}
#[inline]
fn map_fact_lateral_ok(
    fact: *const sift_abi::PgNode,
    map_rel: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let fact_rti = scope_pg::relation_base(fact.cast_mut())?.0 as i32;
    let lat = scope_pg::relation_base(map_rel.cast_mut())?.2;
    bms_is_member(fact_rti, lat)
}
#[inline]
fn scan_exact_float() -> Result<bool, SiftError> {
    Ok((guc_snapshot()?.0 & 16) != 0)
}
struct ScratchPlan(*mut CScopePlan);
impl ScratchPlan {
    const fn empty() -> Self {
        Self(ptr::null_mut())
    }
    fn acquire_zeroed(&mut self) -> Result<*mut CScopePlan, SiftError> {
        if self.0.is_null() {
            self.0 = pg_alloc_typed::<CScopePlan>(1, true)?;
        } else {
            unsafe { ptr::write_bytes(self.0, 0, 1) };
        }
        Ok(self.0)
    }
}
impl Drop for ScratchPlan {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = pg_free(self.0.cast());
        }
    }
}
struct AttachDimRelsAndCheckJiArgs<'a0> {
    p: *mut CScopePlan,
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
    rs: &'a0 [i32],
    fi: i32,
    pi: i32,
    require_nonzero: bool,
}
fn attach_dim_rels_and_check_ji(
    AttachDimRelsAndCheckJiArgs {
        p,
        root,
        fact,
        out,
        extra,
        rs,
        fi,
        pi,
        require_nonzero,
    }: AttachDimRelsAndCheckJiArgs<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let n = rs.len().saturating_sub(2);
        (*p).dim_rels = pg_alloc_typed::<CScopeDimRel>(n, true)?;
        let (mut dim_relids, mut dims_ok) = (ptr::null_mut(), true);
        for (di, &rti) in rs.iter().enumerate() {
            if (di as i32) != fi && (di as i32) != pi {
                let dr = rel_at(root.cast(), rti)?;
                if !add_dim_rel(p, dr, out, extra, &mut dim_relids)? {
                    dims_ok = false;
                    break;
                }
            }
        }
        let ndims = (*p).ndim_rels;
        let ok = dims_ok
            && (!require_nonzero || ndims > 0)
            && scope_facts_joininfo_ok(root.cast(), fact, (dim_relids) as usize as u64)?;
        bms_free((dim_relids) as usize as u64)?;
        Ok(ok)
    }
}
fn compile_and_emit_summary(
    p: *mut CScopePlan,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> Result<bool, SiftError> {
    if !unsafe { sift_agg_scope_compile_summary_rel(p, extra, out) } {
        return Ok(false);
    }
    let list = lappend(0, (p.cast::<c_void>()) as usize as u64)?;
    let res = add_path_parts(list, input_rel, out, extra);
    let _ = list_free(list);
    res?;
    Ok(true)
}
fn init_pair_plan(
    scratch: &mut ScratchPlan,
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    rs: &[i32],
    fi: i32,
    pi: i32,
) -> Result<
    Option<(
        *mut CScopePlan,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    )>,
    SiftError,
> {
    let fact = rel_at(root.cast(), rs[fi as usize])?;
    let pairs = rel_at(root.cast(), rs[pi as usize])?;
    if fact.is_null() || pairs.is_null() || !rel_joininfo_empty(pairs)? {
        return Ok(None);
    }
    let p = scratch.acquire_zeroed()?;
    unsafe {
        (*p).scope = scope.cast();
        (*p).root = root;
        (*p).fact = fact.cast();
        (*p).pairs = pairs.cast();
    }
    Ok(Some((p, fact, pairs)))
}
struct InitSemiPairPlanArgs<'a0> {
    rs: &'a0 [i32],
    fi: i32,
    pi: i32,
    check_outer: bool,
}
fn init_semi_pair_plan(
    scratch: &mut ScratchPlan,
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    semi: &CSiftScopeSemi,
    map_rel: *mut sift_abi::PgNode,
    period_rel: *mut sift_abi::PgNode,
    InitSemiPairPlanArgs {
        rs,
        fi,
        pi,
        check_outer,
    }: InitSemiPairPlanArgs<'_>,
) -> Result<
    Option<(
        *mut CScopePlan,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    )>,
    SiftError,
> {
    let Some((p, fact, pairs)) = init_pair_plan(scratch, scope, root, rs, fi, pi)? else {
        return Ok(None);
    };
    let is_outer = if check_outer {
        rs.len() == 2 && outer_join(root)?
    } else {
        false
    };
    unsafe {
        if check_outer {
            (*p).outer = is_outer;
        }
        (*p).folded = semi.folded;
        (*p).folded_member_att = semi.folded_att;
        (*p).period_rel = period_rel.cast();
        (*p).map_rel = map_rel.cast();
        if !sift_agg_scope_pairs_ok(p) || !sift_agg_scope_pairs_joined(p) || (*p).outer {
            return Ok(None);
        }
    }
    Ok(Some((p, fact, pairs)))
}
#[inline]
fn try_bool(err: &mut Option<SiftError>, f: impl FnOnce() -> Result<bool, SiftError>) -> bool {
    if err.is_some() {
        return false;
    }
    match f() {
        Ok(v) => v,
        Err(e) => {
            *err = Some(e);
            false
        }
    }
}
struct PairSearchHost<'a, FFact, FPair> {
    rtis: &'a [i32],
    scratch: ScratchPlan,
    err: Option<SiftError>,
    fact_fn: FFact,
    pair_fn: FPair,
}
impl<FFact, FPair> MultiRelTryHost for PairSearchHost<'_, FFact, FPair>
where
    FFact: FnMut(i32) -> Result<bool, SiftError>,
    FPair: FnMut(&mut ScratchPlan, i32, i32) -> Result<bool, SiftError>,
{
    fn rel_count(&self) -> i32 {
        self.rtis.len() as i32
    }
    fn fact_ok(&mut self, fi: i32) -> bool {
        let rti = self.rtis[fi as usize];
        try_bool(&mut self.err, || (self.fact_fn)(rti))
    }
    fn try_pair(&mut self, fi: i32, pi: i32) -> bool {
        let scratch = &mut self.scratch;
        let pair_fn = &mut self.pair_fn;
        try_bool(&mut self.err, || pair_fn(scratch, fi, pi))
    }
}
fn run_pair_search(
    rtis: &[i32],
    fact_fn: impl FnMut(i32) -> Result<bool, SiftError>,
    pair_fn: impl FnMut(&mut ScratchPlan, i32, i32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut host = PairSearchHost {
        rtis,
        scratch: ScratchPlan::empty(),
        err: None,
        fact_fn,
        pair_fn,
    };
    let ok = drive_multi_rel_pair_search(&mut host);
    if let Some(e) = host.err.take() {
        return Err(e);
    }
    Ok(ok)
}
pub unsafe fn sift_agg_scope_try_dim_compose(
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let (mut rtis, mut nr) = (ptr::null_mut(), 0);
            if !dim_compose_setup(root, input_rel.cast(), &mut rtis, &mut nr)? {
                return Ok(false);
            }
            let rs = opt_slice(rtis, nr.max(0) as usize);
            run_pair_search(
                rs,
                |rti| {
                    let fp = rel_at(root.cast(), rti)?;
                    Ok(!fp.is_null() && fact_ok(root, fp.cast())?)
                },
                |scratch, fi, pi| {
                    let Some((p, fact, _)) = init_pair_plan(scratch, scope, root, rs, fi, pi)?
                    else {
                        return Ok(false);
                    };
                    let joined =
                        sift_agg_scope_pairs_ok(p) && sift_agg_scope_pairs_joined(p) && !(*p).outer;
                    if !joined
                        || !attach_dim_rels_and_check_ji(AttachDimRelsAndCheckJiArgs {
                            p,
                            root,
                            fact,
                            out,
                            extra,
                            rs,
                            fi,
                            pi,
                            require_nonzero: true,
                        })?
                    {
                        return Ok(false);
                    }
                    compile_and_emit_summary(p, input_rel, out, extra)
                },
            )
        })
    }
}
pub unsafe fn sift_agg_scope_compile_arr_filter(
    p: *mut CScopePlan,
    filter: *const sift_abi::PgNode,
    fclause_out: *mut c_int,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let (Some(plan), Some(fc_slot)) = (p.as_mut(), fclause_out.as_mut()) else {
                return Ok(false);
            };
            let (mut d, mut bit, mut neg) = (-1, -1, false);
            if dim_match_arr_filter(p, filter, &mut d, &mut bit, &mut neg)? {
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
pub unsafe fn sift_agg_scope_try_map_each(
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
    semi: *const CSiftScopeSemi,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let (mut map_rel, mut period_rel, mut rtis) =
                (ptr::null_mut(), ptr::null_mut(), Vec::new());
            if !map_each_setup(root, semi, &mut map_rel, &mut period_rel, &mut rtis)? {
                return Ok(false);
            }
            run_pair_search(
                &rtis,
                |rti| {
                    let fact = rel_at(root.cast(), rti)?;
                    Ok(!fact.is_null()
                        && fact_ok(root, fact.cast())?
                        && map_fact_lateral_ok(fact, map_rel)?)
                },
                |scratch, fi, pi| {
                    let Some((p, fact, pairs)) = init_semi_pair_plan(
                        scratch,
                        scope,
                        root,
                        &*(semi),
                        map_rel,
                        period_rel,
                        InitSemiPairPlanArgs {
                            rs: &rtis,
                            fi,
                            pi,
                            check_outer: true,
                        },
                    )?
                    else {
                        return Ok(false);
                    };
                    if period_rel.is_null() && rtis.len() > 2 {
                        if !attach_dim_rels_and_check_ji(AttachDimRelsAndCheckJiArgs {
                            p,
                            root,
                            fact,
                            out,
                            extra,
                            rs: &rtis,
                            fi,
                            pi,
                            require_nonzero: false,
                        })? {
                            return Ok(false);
                        }
                    } else if !map_fact_ji_check(root, fact, pairs, period_rel)? {
                        return Ok(false);
                    }
                    compile_and_emit_summary(p, input_rel, out, extra)
                },
            )
        })
    }
}
pub unsafe fn sift_agg_scope_map_each_agg(
    p: *mut CScopePlan,
    written: *mut sift_abi::PgNode,
    a: *mut sift_abi::PgNode,
    g: *mut CSiftAggCall,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let (Some(plan), Some(call)) = (p.as_mut(), g.as_mut()) else {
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
            ) = (
                false,
                0u32,
                ptr::null(),
                0u32,
                ptr::null(),
                false,
                0u32,
                false,
            );
            map_agg_inspect(MapAggInspectArgs {
                p: &*p,
                written_raw: written,
                a_raw: a,
                is_star_out: &mut is_star,
                restype_out: &mut restype,
                filter_out: &mut filter,
                kind_out: &mut kind,
                arg_expr_out: &mut arg_expr,
                arg_is_map_var_out: &mut arg_is_mvar,
                arg_typid_out: &mut arg_typid,
                plain_valid_out: &mut plain_ok,
            })?;
            let mut bmask = 0i32;
            if is_star {
                if !filter.is_null() {
                    let dim_ok = sift_agg_scope_compile_arr_filter(p, filter, &mut call.fclause)
                        || sift_agg_scope_compile_dim_filter(p, filter, &mut call.fclause);
                    if dim_ok {
                        call.kind = SAGG_COUNT_STAR;
                    } else {
                        if !sift_agg_scope_map_bin_filter(p, filter.cast(), &mut bmask) {
                            return Ok(false);
                        }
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
            if distinct_count(p, a, g)? {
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
                if !sift_agg_scope_map_bin_filter(p, case_pred.cast(), &mut bmask) {
                    return Ok(false);
                }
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
                let dim_ok = sift_agg_scope_compile_arr_filter(p, filter, &mut call.fclause)
                    || sift_agg_scope_compile_dim_filter(p, filter, &mut call.fclause);
                if !dim_ok {
                    let bin_ok = kind == SAGG_COUNT
                        && sift_agg_scope_map_bin_filter(p, filter.cast(), &mut bmask);
                    if bin_ok {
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
pub unsafe fn sift_agg_scope_try_deferred_lookup(
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
    semi: *const CSiftScopeSemi,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let (mut map_rel, mut period_rel, mut rtis, mut sj_ctx) =
                (ptr::null_mut(), ptr::null_mut(), Vec::new(), None);
            if !lookup_setup(
                root,
                semi,
                &mut map_rel,
                &mut period_rel,
                &mut rtis,
                &mut sj_ctx,
            )? {
                return Ok(false);
            }
            let Some(sj) = sj_ctx else {
                return Ok(false);
            };
            run_pair_search(
                &rtis,
                |rti| {
                    let fact = rel_at(root.cast(), rti)?;
                    Ok(!fact.is_null()
                        && fact_ok(root, fact.cast())?
                        && (map_rel.is_null() || map_fact_lateral_ok(fact, map_rel)?))
                },
                |scratch, fi, pi| {
                    let Some((p, _, _)) = init_semi_pair_plan(
                        scratch,
                        scope,
                        root,
                        &*(semi),
                        map_rel,
                        period_rel,
                        InitSemiPairPlanArgs {
                            rs: &rtis,
                            fi,
                            pi,
                            check_outer: false,
                        },
                    )?
                    else {
                        return Ok(false);
                    };
                    let n = rtis.len().saturating_sub(2);
                    (*p).lookup_rels = pg_alloc_typed::<CScopeLookupRel>(n, true)?;
                    if !lookup_try_pair_rels(LookupTryPairRelsArgs {
                        p: &mut *p,
                        semi,
                        map_rel,
                        period_rel,
                        rtis: &rtis,
                        fi: fi as usize,
                        pi: pi as usize,
                        sj: &sj,
                    })? {
                        return Ok(false);
                    }
                    compile_and_emit_summary(p, input_rel, out, extra)
                },
            )
        })
    }
}
pub unsafe fn sift_agg_scope_compile_lookup_group(
    p: *mut CScopePlan,
    g: *mut sift_abi::PgNode,
    slot_out: *mut c_int,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            let (Some(plan), Some(slot_ref)) = (p.as_ref(), slot_out.as_mut()) else {
                return Ok(false);
            };
            if plan.nlookup_rels == 0 || g.is_null() {
                return Ok(false);
            }
            let existing = sift_agg_scope_lookup_out_col(p, g);
            if existing >= 0 {
                *slot_ref = existing;
                return Ok(true);
            }
            lookup_find_and_reg_group(&mut *p, g, slot_ref)
        })
    }
}
