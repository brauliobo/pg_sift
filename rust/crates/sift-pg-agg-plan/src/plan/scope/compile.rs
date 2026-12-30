use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::abi::scope::{
    CScopeKeyGroup, CScopePlan, CScopeSpec, CSiftScopeOpsPrefix, SCOPE_GSET_BAND_ROLLUP,
    SCOPE_GSET_GRAND_TOTAL, pg_regrow_array, plain_agg_col,
};
use crate::plan::scope::dim_map::{
    sift_agg_scope_compile_dim_filter, sift_agg_scope_compile_dim_group,
    sift_agg_scope_compile_dim_joins, sift_agg_scope_compile_dim_out_group,
    sift_agg_scope_compile_dim_qual, sift_agg_scope_finalize_dims, sift_agg_scope_is_dim_col,
};
use crate::plan::scope::dimension_filters::sift_agg_scope_add_dim_out_exprs;
use crate::plan::scope::keys_cube::keys::{
    bin_filter, case_count, distinct_count, key_bound, key_count, key_count_ok, key_filter,
    key_var, runtime_stable_expr, scan_by_key_ok,
};
use crate::plan::scope::keys_cube::{
    list_cube_agg, list_cube_finalize, list_cube_group, list_cube_prepare,
};
use crate::plan::scope::lookup_graph::{
    sift_agg_scope_add_lookup_out_exprs, sift_agg_scope_compile_lookups,
    sift_agg_scope_finalize_lookups,
};
use crate::plan::scope::map_summary::{
    sift_agg_scope_map_each_finalize, sift_agg_scope_map_each_group,
    sift_agg_scope_map_each_prepare,
};
use crate::plan::scope::multi_driver::{
    sift_agg_scope_compile_arr_filter, sift_agg_scope_compile_lookup_group,
    sift_agg_scope_map_each_agg,
};
use crate::plan::scope::periods::cover::compile_member_cover;
use crate::plan::scope::periods::window::{compile_window_qual, month_group};
use crate::plan::scope::periods::{compile_periods, period_col, periods_begin};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    bms_add, expr_eq, expr_type_mod_coll, guc_snapshot, list_len, p2u, pg_alloc_typed, u2p,
};
use crate::plan::scope::plan_driver::{
    sift_rs_scope_plan_add_col, sift_rs_scope_plan_order_target_plan,
    sift_rs_scope_plan_validate_target_plan,
};
use crate::plan::scope::plan_path::path::compile_scan_fact;
use crate::plan::scope::plan_path::{
    measure_col, measure_of, member_var, plan_agg_prep, plan_fact_rinfo_clause, plan_inspect_qual,
    plan_out_walk_and_exprs,
};
use core::ffi::c_int;
use core::ptr;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_scope_plan::plan_core::{compile_agg_arg_ok, is_int_oid};
use sift_scope_plan::scan::{
    SAGG_AVG_DISTINCT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_SUM_DISTINCT,
};
use sift_scope_plan::spec::{SCOPE_COL_KEY, SCOPE_COL_KEYS, SCOPE_COL_MONTH};
const SCOPE_COL_MEMBER: c_int = -5;
const SCOPE_COL_KIND_COUNT: c_int = 8;
const KIND_DIM: c_int = 0;
const KIND_KEY_REL_GROUP: c_int = 1;
const KIND_MAP_KEY: c_int = 3;
const KIND_LOOKUP: c_int = 5;
const KIND_BIN_BAND: c_int = 6;
pub(crate) const KIND_LC_STR: c_int = 7;
use crate::plan::consts::OID_INT8;
const SCAN_FACT_FALLBACK_WHY: &core::ffi::CStr = c"the scan of the facts of the members does not compute a condition or an output of the facts (the arm single of the statement over the facts alone names it)";
#[inline]
pub(crate) fn unwrap_phv(mut n: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    while !n.is_null() && crate::plan::pb::node_tag(n) == crate::plan::pb::PB_TAG_PHV {
        n = crate::plan::pb::backend::query::node_fields::placeholder_expr(n);
    }
    n
}
#[inline]
pub(crate) fn strip_nulling_ptr(
    n: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    Ok(u2p(
        crate::plan::scope::dim_compose::dimension_groups::strip_nullingrels(p2u(n))?,
    ))
}
unsafe fn distinct_member_phv(
    p: *mut CScopePlan,
    a: *const sift_abi::PgNode,
    single_arg: *const sift_abi::PgNode,
    aggfilter: *const sift_abi::PgNode,
    has_distinct: bool,
    restype: u32,
    g: &mut CSiftAggCall,
) -> Result<bool, sift_host::SiftError> {
    let plan = unsafe { &*p };
    if !has_distinct || single_arg.is_null() || !aggfilter.is_null() || !plan.layout.has_dsets {
        return Ok(false);
    }
    let kr = tail::unfiltered_aggregate_kind(a.cast_mut())?;
    if kr.0 == 0 || kr.1 as u32 != SAGG_COUNT_DISTINCT {
        return Ok(false);
    }
    let base = unwrap_phv(single_arg.cast_mut());
    if base.is_null()
        || crate::plan::pb::node_tag(base) != crate::plan::consts::TAG_VAR
        || crate::plan::scope::plan_path::index_col(p, base)? != plan.layout.member_col
    {
        return Ok(false);
    }
    let vt = crate::plan::pb::backend::query::var_info(base).typid as u32;
    *g = sift_pg_base::zero::FromZeros::new_zeroed();
    g.kind = SAGG_COUNT_DISTINCT;
    g.arg = plain_agg_col(0, vt, 0);
    g.restype = restype;
    g.fclause = 0;
    Ok(true)
}
#[inline]
pub(crate) const fn scope_col_slot(kind: c_int, idx: c_int) -> c_int {
    -6 - kind - idx * SCOPE_COL_KIND_COUNT
}
#[inline]
const fn is_distinct_kind(kind: u32) -> bool {
    kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT
}
unsafe fn compile_agg_arg_rs(
    p: *mut CScopePlan,
    arg: *const sift_abi::PgNode,
    g: &mut CSiftAggCall,
) -> bool {
    if arg.is_null() {
        return false;
    }
    let arg_u = unwrap_phv(arg.cast_mut());
    if arg_u.is_null() {
        return false;
    }
    let mut is_f8_leaf = false;
    let Ok(m) = measure_col(p, arg_u, &mut is_f8_leaf) else {
        return false;
    };
    if m < 0 {
        return false;
    }
    let plan = unsafe { &mut *p };
    let Ok((typid, _, _)) = expr_type_mod_coll(p2u(arg_u)) else {
        return false;
    };
    let is_f64_class = nodes::type_class(u64::from(typid)).is_ok_and(|r| r[0] == 3);
    let scale = i32::from(plan.layout.meas_scale[m as usize]);
    g.arg = plain_agg_col(m, typid, scale);
    if g.kind != SAGG_COUNT && is_f8_leaf {
        if let Ok(nb) = bms_add((plan.f8_aggs) as usize as u64, plan.spec.naggs) {
            plan.f8_aggs = u2p(nb);
        }
    }
    let exact_float = guc_snapshot().is_ok_and(|g| (g.0 & 16) != 0);
    compile_agg_arg_ok(g.kind, is_f8_leaf, is_f64_class, exact_float, typid)
}
pub unsafe fn sift_rs_scope_plan_compile_agg(
    p: *mut CScopePlan,
    written: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            let mut star_buf = [0u64; 32];
            let (a, restype, has_distinct, aggfilter, single_arg) =
                plan_agg_prep(&*p, written, star_buf.as_mut_ptr())?;
            plan.has_distinct_agg |= has_distinct;
            let is_star_folded = a.is_null();
            if !is_star_folded && key_count(p, a)? {
                sift_rs_scope_plan_add_col(p, written, SCOPE_COL_KEYS);
                ok = true;
                return Ok(());
            }
            let mut g: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
            g.restype = restype;
            let handled_map = plan.spec.map_each
                && sift_agg_scope_map_each_agg(p, written.cast(), a.cast(), &mut g);
            if !handled_map {
                if plan.spec.list_cube {
                    if is_star_folded || !list_cube_agg(p, written, a, &mut g)? {
                        return Ok(());
                    }
                } else if is_star_folded {
                    g.kind = SAGG_COUNT_STAR;
                    if !aggfilter.is_null() {
                        let is_arr_or_dim =
                            sift_agg_scope_compile_arr_filter(p, aggfilter.cast(), &mut g.fclause)
                                || sift_agg_scope_compile_dim_filter(
                                    p,
                                    aggfilter.cast(),
                                    &mut g.fclause,
                                );
                        if !is_arr_or_dim {
                            let (mut m, mut bmask) = (0, 0);
                            if !bin_filter(p, aggfilter, &mut m, &mut bmask)? {
                                return Ok(());
                            }
                            g.kind = SAGG_COUNT;
                            g.arg = plain_agg_col(m, OID_INT8, 0);
                            g.fclause = bmask + 1;
                        }
                    }
                } else {
                    let kr0 = tail::aggregate_kind(a)?;
                    let plain_ok = kr0.0 != 0;
                    if plain_ok {
                        g.kind = kr0.1 as u32;
                    }
                    let case_arg = if plain_ok {
                        case_count(a, g.kind)?
                    } else {
                        ptr::null()
                    };
                    if !case_arg.is_null() {
                        let (mut m, mut bmask) = (0, 0);
                        if !bin_filter(p, case_arg, &mut m, &mut bmask)? {
                            return Ok(());
                        }
                        g.arg = plain_agg_col(m, OID_INT8, 0);
                        g.fclause = bmask + 1;
                    } else if distinct_count(p, a, &mut g)?
                        || distinct_member_phv(
                            p,
                            a,
                            single_arg,
                            aggfilter,
                            has_distinct,
                            restype,
                            &mut g,
                        )?
                    {
                    } else if !aggfilter.is_null() {
                        let kr1 = tail::unfiltered_aggregate_kind(a)?;
                        if kr1.0 == 0 {
                            return Ok(());
                        }
                        g.kind = kr1.1 as u32;
                        if is_distinct_kind(g.kind) {
                            return Ok(());
                        }
                        let is_arr_or_dim =
                            sift_agg_scope_compile_arr_filter(p, aggfilter.cast(), &mut g.fclause)
                                || sift_agg_scope_compile_dim_filter(
                                    p,
                                    aggfilter.cast(),
                                    &mut g.fclause,
                                );
                        if is_arr_or_dim {
                            if g.kind != SAGG_COUNT_STAR
                                && !compile_agg_arg_rs(p, single_arg, &mut g)
                            {
                                return Ok(());
                            }
                        } else {
                            let (mut m, mut bmask) = (0, 0);
                            if (g.kind != SAGG_COUNT_STAR && g.kind != SAGG_COUNT)
                                || !bin_filter(p, aggfilter, &mut m, &mut bmask)?
                            {
                                return Ok(());
                            }
                            if g.kind == SAGG_COUNT {
                                if single_arg.is_null() || measure_of(p, single_arg)? != m {
                                    return Ok(());
                                }
                                bmask &= 31;
                            }
                            g.kind = SAGG_COUNT;
                            g.arg = plain_agg_col(m, OID_INT8, 0);
                            g.fclause = bmask + 1;
                        }
                    } else if !plain_ok
                        || is_distinct_kind(g.kind)
                        || (g.kind != SAGG_COUNT_STAR && !compile_agg_arg_rs(p, single_arg, &mut g))
                    {
                        return Ok(());
                    }
                }
            }
            pg_regrow_array(&mut plan.spec.agg, plan.spec.naggs, &mut plan.cap_aggs, 16);
            let idx = plan.spec.naggs;
            opt_slice_mut(plan.spec.agg, (idx + 1).max(0) as usize)[idx as usize] = g;
            plan.spec.naggs += 1;
            sift_rs_scope_plan_add_col(p, written, idx);
            ok = true;
            Ok(())
        })();
        ok
    }
}
pub unsafe fn compile_fact_quals_rs(p: *mut CScopePlan) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            if nodes::rel_security_ok(plan.root.cast(), plan.fact.cast())? == 0 {
                return Ok(());
            }
            let fbr = scope_pg::relation_base(plan.fact.cast())?.1;
            let n = list_len(fbr)?;
            for i in 0..n {
                let (clause, skip) = plan_fact_rinfo_clause(&*p, i)?;
                if skip {
                    continue;
                }
                if clause.is_null() {
                    return Ok(());
                }
                if clause == plan.period_or.cast() {
                    continue;
                }
                let (is_nt, is_null_op, col, is_op) =
                    plan_inspect_qual(&*p, clause as usize as u64)?;
                let q_ok = if is_nt {
                    let mut sd_ok = false;
                    if col > 0
                        && !sift_agg_scope_is_dim_col(p, col)
                        && plan.summary.is_null()
                        && is_null_op
                        && plan.spec.excl_col == 0
                    {
                        let ops = plan.scope.cast::<CSiftScopeOpsPrefix>();
                        if let Some(excl_fn) = ops.as_ref().and_then(|o| o.excl_ok)
                            && excl_fn(plan.irel.cast(), plan.spec.ord, col)
                        {
                            plan.spec.excl_col = col;
                            sd_ok = true;
                        }
                    }
                    sd_ok
                        || { sift_agg_scope_compile_dim_qual(p, clause) }
                        || crate::plan::pb::scope::scope_compile_bin_qual_rs(
                            p.cast(),
                            clause.cast_const().cast(),
                        )
                        .unwrap_or(false)
                } else {
                    (is_op && compile_window_qual(p, clause)?)
                        || { sift_agg_scope_compile_dim_qual(p, clause) }
                        || compile_member_cover(p, clause.cast())?
                        || crate::plan::pb::scope::scope_compile_bin_qual_rs(
                            p.cast(),
                            clause.cast_const().cast(),
                        )
                        .unwrap_or(false)
                };
                if !q_ok {
                    return Ok(());
                }
            }
            if !compile_periods(p)? {
                return Ok(());
            }
            fill_bound_strats(plan)?;
            ok = true;
            Ok(())
        })();
        ok
    }
}
pub(crate) unsafe fn fill_bound_strats(plan: &mut CScopePlan) -> Result<(), sift_host::SiftError> {
    unsafe {
        let lo_iter = sift_pg_base::pg::ast::list_iter_int(plan.lo_strats.cast());
        let hi_iter = sift_pg_base::pg::ast::list_iter_int(plan.hi_strats.cast());
        let (nlo, nhi) = (lo_iter.len() as c_int, hi_iter.len() as c_int);
        plan.spec.nlo = nlo;
        plan.spec.nhi = nhi;
        let total = (nlo + nhi).max(0) as usize;
        if total > 0 {
            let buf = pg_alloc_typed::<c_int>(total, false)?;
            let dst = opt_slice_mut(buf, total);
            for (slot, val) in dst.iter_mut().zip(lo_iter.chain(hi_iter)) {
                *slot = val;
            }
            plan.spec.bound_strat = buf;
        }
        plan.spec.ranged = nlo > 0 || nhi > 0;
        Ok(())
    }
}
unsafe fn compile_groups_rs(p: *mut CScopePlan) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            let mut grouped = false;
            let r6 = scope_pg::planner_query(plan.root.cast())?;
            let tlist_ptr: *mut sift_abi::PgNode = u2p(scope_pg::query_shape(r6.0)?[3]);
            let kr_iter = sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(
                plan.key_rel_group_exprs.cast(),
            );
            let nkr = kr_iter.len() as c_int;
            for sgc in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(r6.2.cast()) {
                let g = crate::plan::host::pg::sort_expression(sgc, tlist_ptr)?;
                let mut kr_idx = -1;
                for (ki, ke) in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(
                    plan.key_rel_group_exprs.cast(),
                )
                .enumerate()
                {
                    if expr_eq(g, ke)? {
                        kr_idx = ki as c_int;
                        break;
                    }
                }
                let mut slot_idx = 0;
                if key_var(p, g)? && !plan.spec.by_key {
                    plan.spec.by_key = true;
                    sift_rs_scope_plan_add_col(p, g, SCOPE_COL_KEY);
                } else if month_group(p, g)? {
                    sift_rs_scope_plan_add_col(p, g, SCOPE_COL_MONTH);
                } else if !plan.spec.by_member
                    && member_var(p, g)?
                    && is_int_oid(expr_type_mod_coll((g) as usize as u64)?.0)
                {
                    plan.spec.by_member = true;
                    sift_rs_scope_plan_add_col(p, g, SCOPE_COL_MEMBER);
                } else if sift_agg_scope_compile_dim_group(p, g)
                    || sift_agg_scope_compile_dim_out_group(p, g)
                {
                    let mut slot = plan.spec.ngroup_dims - 1;
                    for (i, dg) in crate::plan::views::ScopePlanView::new(plan)
                        .dim_groups()
                        .iter()
                        .enumerate()
                    {
                        if expr_eq(g, dg.expr.cast())? {
                            slot = i as c_int;
                        }
                    }
                    sift_rs_scope_plan_add_col(p, g, scope_col_slot(KIND_DIM, slot));
                } else if kr_idx >= 0 {
                    sift_rs_scope_plan_add_col(p, g, scope_col_slot(KIND_KEY_REL_GROUP, kr_idx));
                } else {
                    let g_base = unwrap_phv(g);
                    let g_clean = strip_nulling_ptr(g_base)?;
                    let pcol = period_col(p, g_clean)?;
                    if pcol != 0 {
                        sift_rs_scope_plan_add_col(p, g, pcol);
                    } else if plan.spec.map_each && sift_agg_scope_map_each_group(p, g) {
                        let s = plan.spec.nmap_groups - 1;
                        sift_rs_scope_plan_add_col(p, g, scope_col_slot(KIND_MAP_KEY, s));
                    } else if plan.spec.list_cube && list_cube_group(p, g, &mut slot_idx)? {
                        sift_rs_scope_plan_add_col(p, g, scope_col_slot(KIND_LC_STR, slot_idx));
                    } else if plan.nlookup_rels > 0
                        && sift_agg_scope_compile_lookup_group(p, g, &mut slot_idx)
                    {
                        sift_rs_scope_plan_add_col(p, g, scope_col_slot(KIND_LOOKUP, slot_idx));
                    } else if crate::plan::pb::scope::scope_compile_bin_band_rs(p.cast(), g_base)
                        .unwrap_or(false)
                    {
                        sift_rs_scope_plan_add_col(p, g, scope_col_slot(KIND_BIN_BAND, 0));
                    } else if runtime_stable_expr(g)? {
                        continue;
                    } else {
                        return Ok(());
                    }
                }
                grouped = true;
            }
            plan.spec.nkey_rel_groups = nkr;
            plan.spec.nkey_rel_key_groups = nkr;
            if nkr > 0 {
                let kgs = pg_alloc_typed::<CScopeKeyGroup>(nkr as usize, false)?;
                let dst = opt_slice_mut(kgs, nkr.max(0) as usize);
                for (slot, ke) in dst.iter_mut().zip(kr_iter) {
                    let (ty, _, coll) = expr_type_mod_coll(p2u(ke))?;
                    *slot = CScopeKeyGroup { r#type: ty, coll };
                }
                plan.spec.key_rel_groups = kgs.cast();
            }
            let q2 = scope_pg::query_features(r6.0)?;
            plan.spec.grouped_const = !grouped && q2.1 != 0;
            if q2.2 != 0
                && crate::plan::host::scope::summary::scope_compile_member_rollup(
                    p.cast(),
                    tlist_ptr,
                )? == 0
                && !compile_band_period_gsets(p, q2.2, r6.2, tlist_ptr)?
            {
                return Ok(());
            }
            ok = true;
            Ok(())
        })();
        ok
    }
}
unsafe fn compile_band_period_gsets(
    p: *mut CScopePlan,
    gsets: u64,
    proc_gc: *mut sift_abi::PgNode,
    tlist_ptr: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let plan = unsafe { &mut *p };
    let gsets_iter = crate::plan::scope::pg_leaf::list_ptrs(gsets);
    let ngsets = gsets_iter.len();
    if !matches!(ngsets, 2 | 3) {
        return Ok(false);
    }
    let mut band_ref = 0i32;
    let mut period_refs = sift_host::StackVec::<i32, 32>::new();
    for sgc in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(proc_gc.cast()) } {
        let g = crate::plan::host::pg::sort_expression(sgc, tlist_ptr)?;
        let sref = crate::plan::pb::backend::query::tail::sgc_info(sgc).sort_ref as i32;
        let g_base = unwrap_phv(g);
        let g_clean = strip_nulling_ptr(g_base)?;
        if !plan.bin_band_expr.is_null() && expr_eq(g_base, plan.bin_band_expr.cast())? {
            if band_ref != 0 && band_ref != sref {
                return Ok(false);
            }
            band_ref = sref;
        } else if period_col(p, g_clean)? != 0 {
            if !period_refs.contains(&sref) {
                period_refs.push(sref);
            }
        } else {
            return Ok(false);
        }
    }
    period_refs.sort_unstable();
    let (mut has_band_period, mut has_period, mut has_empty) = (false, false, false);
    let mut refs = Vec::new();
    for set in gsets_iter {
        refs.clear();
        refs.extend(crate::plan::scope::pg_leaf::list_ints(set));
        refs.sort_unstable();
        refs.dedup();
        if refs.is_empty() {
            has_empty = true;
        } else if !period_refs.is_empty() && refs.as_slice() == period_refs.as_slice() {
            has_period = true;
        } else if band_ref != 0 {
            let Some(pos) = refs.iter().position(|&r| r == band_ref) else {
                return Ok(false);
            };
            refs.remove(pos);
            if refs.as_slice() == period_refs.as_slice() {
                has_band_period = true;
            } else {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
    }
    let flags =
        if band_ref != 0 && period_refs.is_empty() && ngsets == 2 && has_band_period && has_empty {
            SCOPE_GSET_BAND_ROLLUP | SCOPE_GSET_GRAND_TOTAL
        } else if band_ref != 0
            && !period_refs.is_empty()
            && ngsets == 2
            && has_band_period
            && has_period
        {
            SCOPE_GSET_BAND_ROLLUP
        } else if band_ref != 0
            && !period_refs.is_empty()
            && ngsets == 3
            && has_band_period
            && has_period
            && has_empty
        {
            SCOPE_GSET_BAND_ROLLUP | SCOPE_GSET_GRAND_TOTAL
        } else if band_ref == 0 && !period_refs.is_empty() && ngsets == 2 && has_period && has_empty
        {
            SCOPE_GSET_GRAND_TOTAL
        } else {
            return Ok(false);
        };
    plan.spec.gset_flags = flags;
    Ok(true)
}
unsafe fn has_keys_col(plan: &CScopePlan) -> bool {
    let cols = unsafe { opt_slice(plan.spec.col, plan.spec.ncols.max(0) as usize) };
    cols.contains(&SCOPE_COL_KEYS)
}
unsafe fn simple_gset_shape_ok(plan: &CScopePlan) -> bool {
    plan.spec.key_given
        && !plan.spec.key_array
        && !plan.spec.by_key
        && !plan.spec.by_member
        && !plan.spec.by_month
        && !plan.spec.map_each
        && !plan.spec.list_cube
        && !plan.spec.has_dim_usage
        && plan.spec.nlookups == 0
        && plan.spec.nkey_rel_groups == 0
        && plan.leaf.is_null()
        && !plan.spec.has_member_subset
        && !unsafe { has_keys_col(plan) }
}
unsafe fn finalize_bin_bands_rs(p: *mut CScopePlan) -> bool {
    let plan = unsafe { &mut *p };
    if plan.spec.nbin_bands == 0 || !plan.has_distinct_agg {
        return crate::plan::pb::scope::scope_finalize_bin_bands_rs(p.cast()).unwrap_or(false);
    }
    if !plan.layout.has_entity_month
        || !plan.layout.has_dsets
        || !unsafe { simple_gset_shape_ok(plan) }
    {
        return false;
    }
    let nbb = (plan.spec.nbin_bands.max(0) as usize).min(plan.spec.bin_band_masks.len());
    if plan.bin_qual_meas >= 0 {
        if plan.bin_qual_meas != plan.spec.bin_band_meas {
            return false;
        }
        let qm = plan.bin_qual_mask as u8;
        for m in &mut plan.spec.bin_band_masks[..nbb] {
            *m &= qm;
        }
    }
    let aggs = unsafe { opt_slice(plan.spec.agg, plan.spec.naggs.max(0) as usize) };
    for a in aggs {
        match a.kind {
            SAGG_COUNT_STAR if a.fclause <= 64 => {}
            SAGG_COUNT if a.arg.attno == plan.spec.bin_band_meas && a.fclause <= 64 => {}
            SAGG_COUNT_DISTINCT if a.fclause == 0 => {}
            _ => return false,
        }
    }
    true
}
unsafe fn gset_flags_ok(plan: &CScopePlan) -> bool {
    if plan.spec.gset_flags == 0 {
        return true;
    }
    if !unsafe { simple_gset_shape_ok(plan) } {
        return false;
    }
    if (plan.spec.gset_flags & SCOPE_GSET_GRAND_TOTAL) != 0
        && plan.spec.nperiods > 0
        && plan.has_distinct_agg
    {
        if !plan.layout.has_dsets {
            return false;
        }
        let aggs = unsafe { opt_slice(plan.spec.agg, plan.spec.naggs.max(0) as usize) };
        if aggs
            .iter()
            .any(|a| a.kind == SAGG_COUNT_DISTINCT && a.fclause != 0)
        {
            return false;
        }
    }
    true
}
pub unsafe fn compile_target_rs(
    p: *mut CScopePlan,
    extra: *mut sift_abi::PgGroupPathExtra,
    out: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            periods_begin(p)?;
            let mut out_exprs: *const sift_abi::PgNode = ptr::null();
            let step_ok = (plan.map_rel.is_null() || sift_agg_scope_map_each_prepare(p))
                && (plan.lc_rel.is_null() || list_cube_prepare(p)?)
                && compile_groups_rs(p)
                && sift_agg_scope_add_dim_out_exprs(p, out.cast(), extra)
                && sift_agg_scope_add_lookup_out_exprs(p, out.cast(), extra)
                && key_filter(p)?
                && compile_fact_quals_rs(p)
                && sift_agg_scope_compile_dim_joins(p)
                && sift_agg_scope_compile_lookups(p)
                && {
                    let (w_ok, oe) = plan_out_walk_and_exprs(p, out, extra)?;
                    out_exprs = oe;
                    w_ok
                }
                && sift_agg_scope_finalize_dims(p)
                && (!plan.spec.map_each || sift_agg_scope_map_each_finalize(p))
                && (!plan.spec.list_cube || list_cube_finalize(p)?)
                && sift_agg_scope_finalize_lookups(p)
                && finalize_bin_bands_rs(p)
                && gset_flags_ok(plan)
                && key_count_ok(p, 1)?
                && sift_rs_scope_plan_validate_target_plan(p);
            if !step_ok {
                return Ok(());
            }
            sift_rs_scope_plan_order_target_plan(p, out_exprs.cast());
            ok = true;
            Ok(())
        })();
        ok
    }
}
pub unsafe fn compile_scan_rs(
    p: *mut CScopePlan,
    extra: *mut sift_abi::PgGroupPathExtra,
    out: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            let q2 = scope_pg::query_features(scope_pg::planner_query(plan.root.cast())?.0)?;
            let (mut by_key, mut key_var_ptr) = (false, ptr::null_mut());
            let pre_ok = q2.2 == 0
                && key_filter(p)?
                && key_bound(p)?
                && scan_by_key_ok(p, out, extra, &mut by_key, &mut key_var_ptr)?;
            if !pre_ok {
                return Ok(());
            }
            let (relid, is_table, ord, key_type, key_array, member_col) = (
                plan.spec.relid,
                plan.spec.is_table,
                plan.spec.ord,
                plan.spec.key_type,
                plan.spec.key_array,
                plan.layout.member_col,
            );
            let mut sp: CScopeSpec = sift_pg_base::zero::FromZeros::new_zeroed();
            sp.relid = relid;
            sp.is_table = is_table;
            sp.ord = ord;
            sp.key_type = key_type;
            sp.by_key = by_key;
            sp.key_given = true;
            sp.key_array = key_array;
            sp.scan = true;
            sp.member_col = member_col;
            plan.spec = sp;
            plan.scan_key_var = key_var_ptr.cast();
            if compile_scan_fact(p, extra, out)? {
                ok = true;
                return Ok(());
            }
            if plan.why.is_null() {
                plan.why = SCAN_FACT_FALLBACK_WHY.as_ptr();
            }
            Ok(())
        })();
        ok
    }
}
